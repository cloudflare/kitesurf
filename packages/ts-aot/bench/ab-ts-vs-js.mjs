// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Controlled A/B experiment isolating the causal effect of TypeScript static types
// on Visit-0 Wasm compilation (Backend A `.gale.wasm` and Backend B `.gc.wasm`).
//
// Always runs with production-matching explicit Wasm bounds checks:
//   node --no-flush-liftoff-code --disable-wasm-trap-handler packages/ts-aot/bench/ab-ts-vs-js.mjs

import { spawnSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

import {
  ALL_FUNCTIONS,
  DEFAULT_BITS,
  Engine,
  NEVER_LAZY,
  buildOf,
  compile,
  load,
} from "../../gale-bench/lib/engine.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const REPO_ROOT = path.resolve(HERE, "../../..");
const WORKLOADS_JSON =
  process.env.WORKLOADS_JSON ??
  path.join(REPO_ROOT, "bazel-bin/packages/ts-aot/workloads.json");
const ENGINE_WASM =
  process.env.ENGINE_WASM ?? path.join(REPO_ROOT, "packages/gale-bench/dist/gale.wasm");
const WASMGC_DEMO =
  process.env.WASMGC_DEMO ??
  path.join(REPO_ROOT, "bazel-out/k8-fastbuild/bin/packages/ts-aot-wasmgc/demo.gc.wasm");

const ROUNDS = Number(process.env.ROUNDS ?? 15);
const WARMUP = Number(process.env.WARMUP ?? 3);
const DUMP_BIT = 1 << 5;

// Re-exec with Cloudflare Workers production-matching explicit Wasm bounds checks.
if (!process.env.TS_AOT_AB_EXPLICIT_CHECKS) {
  const res = spawnSync(
    process.execPath,
    ["--no-flush-liftoff-code", "--disable-wasm-trap-handler", fileURLToPath(import.meta.url)],
    {
      stdio: "inherit",
      env: { ...process.env, TS_AOT_AB_EXPLICIT_CHECKS: "1" },
    },
  );
  process.exit(res.status ?? 1);
}

const median = (xs) => {
  const s = [...xs].sort((a, b) => a - b);
  return s[s.length >> 1];
};

const geomean = (xs) => Math.exp(xs.reduce((a, x) => a + Math.log(x), 0) / xs.length);

/** Arm 2: Untyped JS Visit-0 (Syntax-Only Gale) — zero types, shapes, maps, targets, hints. */
function buildSyntaxOnlyProfile(typedProfile) {
  const out = ["wind-profile 1"];
  for (const line of typedProfile.split("\n")) {
    if (!line || line.startsWith("wind-profile") || line.startsWith("S ")) continue;
    if (line.startsWith("F ")) {
      out.push(line);
    } else {
      const parts = line.split(" ");
      out.push(`${parts[0]} ${parts[1]} 0 0 0`);
    }
  }
  return out.join("\n") + "\n";
}

function startEngine(module, build, opts = {}) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm({ lazy: NEVER_LAZY, ...opts });
  return engine;
}

function compileAot(module, build, js, profile, hintsText, bits) {
  const engine = startEngine(module, build, { lazy: NEVER_LAZY });
  engine.x.gale_source(...engine.put(js));
  if (hintsText) engine.x.gale_hints(...engine.put(hintsText));
  const input = engine.put(profile);
  const t0 = performance.now();
  if (engine.x.gale_compile(...input, bits)) {
    throw new Error(`AOT compile failed: ${engine.reply()}`);
  }
  const ms = performance.now() - t0;
  const part = (which) => {
    engine.x.gale_result(which);
    return engine.bytes();
  };
  return {
    build,
    wasm: part(0),
    link: part(1),
    log: new TextDecoder().decode(part(2)),
    ms,
  };
}

/** Extracts static compiled guard, fallback stub, and helper call counts from a dump compile log. */
function parseCompileMetrics(dumpLog) {
  let fallbackStubs = 0;
  let inlinedOps = 0;
  let compiledChecks = 0;
  let staticHOp = 0;
  let staticHCall = 0;
  let staticHCallMethod = 0;
  for (const line of dumpLog.split("\n")) {
    const fnMatch = /fallbacks\s+(\d+)\s+inlined\s+(\d+)/.exec(line);
    if (fnMatch) {
      fallbackStubs += Number(fnMatch[1]);
      inlinedOps += Number(fnMatch[2]);
    }
    const madeMatch = /^\s+made\s+(\{.*\})/.exec(line);
    if (madeMatch) {
      const made = JSON.parse(madeMatch[1]);
      for (const [k, v] of Object.entries(made)) {
        if (k.startsWith("check:")) compiledChecks += v;
        if (k === "h_op") staticHOp += v;
        if (k === "h_call") staticHCall += v;
        if (k === "h_call_method") staticHCallMethod += v;
      }
    }
  }
  return {
    fallbackStubs,
    inlinedOps,
    compiledChecks,
    staticHOp,
    staticHCall,
    staticHCallMethod,
  };
}

/** Extracts runtime deopt / fallback / helper counts from `eng.stats()`. */
function parseRuntimeStats(text) {
  const first = text.split("\n")[0] ?? "";
  const entered = Number(/entered (\d+)/.exec(first)?.[1] ?? 0);
  const fallbacks = Number(/fallbacks (\d+)/.exec(first)?.[1] ?? 0);
  const helperMatch = /helpers \[([^\]]+)\]/.exec(text);
  const helpers = helperMatch
    ? helperMatch[1].split(",").map((x) => Number(x.trim()))
    : new Array(24).fill(0);
  return {
    entered,
    fallbacks,
    hCall: helpers[0] ?? 0,
    hConstruct: helpers[1] ?? 0,
    hOp: helpers[2] ?? 0,
    hCallMethod: helpers[11] ?? 0,
    hGetElem: helpers[20] ?? 0,
    hSetElem: helpers[21] ?? 0,
    helpersTotal: helpers.reduce((a, b) => a + b, 0),
  };
}

function runV8Warm(js) {
  const lines = js.trim().split("\n");
  const entry = (lines.pop() ?? "").replace(/;\s*$/, "");
  const fn = new Function(
    `${lines.join("\n")}\nreturn function __tsAotAbBench() { return ${entry}; };`,
  )();
  let out = "";
  for (let i = 0; i < WARMUP + 10; i++) out = String(fn());
  const times = [];
  for (let i = 0; i < ROUNDS; i++) {
    const t0 = performance.now();
    out = String(fn());
    times.push(performance.now() - t0);
  }
  return { ms: median(times), out };
}

function runV8Cold(js) {
  const lines = js.trim().split("\n");
  const entry = (lines.pop() ?? "").replace(/;\s*$/, "");
  const body = `${lines.join("\n")}\nreturn ${entry};`;
  const times = [];
  let out = "";
  for (let i = 0; i < ROUNDS; i++) {
    const t0 = performance.now();
    out = String(new Function(body)());
    times.push(performance.now() - t0);
  }
  return { ms: median(times), out };
}

function measureWorkloadAB(module, build, item) {
  const { name, category, js, profile: tsProfile, hints: tsHints, untyped_profile } = item;
  if (!untyped_profile) {
    throw new Error(`Missing untyped_profile in workloads.json for ${name}; rebuild workloads_json`);
  }
  const bits = DEFAULT_BITS | ALL_FUNCTIONS;
  const syntaxOnlyProfile = buildSyntaxOnlyProfile(tsProfile);
  const localOnlyProfile = untyped_profile;

  const v8Warm = runV8Warm(js);
  const v8Cold = runV8Cold(js);
  const expectedOut = v8Warm.out;

  const buildArm = (label, profile, hints) => {
    const built = compileAot(module, build, js, profile, hints, bits);
    const dumpBuilt = compileAot(module, build, js, profile, hints, bits | DUMP_BIT);
    const t0 = performance.now();
    const loaded = load(built);
    const wasmModMs = performance.now() - t0;
    return {
      label,
      wasmBytes: built.wasm.length,
      galeCompileMs: built.ms,
      wasmModMs,
      loaded,
      staticMetrics: parseCompileMetrics(dumpBuilt.log),
    };
  };

  // Arm 6: RT-Gale (Visit-1 learn + runtime compile + Visit-2).
  const learnTimes = [];
  let record = null;
  let learnOut = "";
  for (let i = 0; i < 5; i++) {
    const t0 = performance.now();
    const learner = startEngine(module, build, { learn: true });
    learnOut = learner.eval(js);
    learnTimes.push(performance.now() - t0);
    if (i === 0) record = learner.record();
  }
  const rtLearnMs = median(learnTimes);
  const rtBuilt = compile(module, build, [record], bits, NEVER_LAZY);
  const rtDumpBuilt = compile(module, build, [record], bits | DUMP_BIT, NEVER_LAZY);
  const rtModT0 = performance.now();
  const rtLoaded = load(rtBuilt);
  const rtModMs = performance.now() - rtModT0;

  const arms = [
    { key: "wind", label: "Wind Interp", loaded: null, wasmBytes: 0, wasmModMs: 0, staticMetrics: null },
    { key: "jsSyntax", ...buildArm("JS Visit-0 (Syntax)", syntaxOnlyProfile, null) },
    { key: "jsLocal", ...buildArm("JS Visit-0 (Local)", localOnlyProfile, null) },
    { key: "tsProf", ...buildArm("TS Visit-0 (Prof)", tsProfile, null) },
    { key: "tsHints", ...buildArm("TS Visit-0 (+Hints)", tsProfile, tsHints) },
    {
      key: "rtGale",
      label: "RT-Gale (V1+V2)",
      wasmBytes: rtBuilt.wasm.length,
      galeCompileMs: rtBuilt.ms,
      rtLearnMs,
      wasmModMs: rtModMs,
      loaded: rtLoaded,
      staticMetrics: parseCompileMetrics(rtDumpBuilt.log),
    },
  ];

  for (let w = 0; w < WARMUP; w++) {
    for (const arm of arms) {
      const eng = startEngine(module, build, { code: arm.loaded });
      eng.eval(js);
    }
  }

  const samples = new Map(
    arms.map((a) => [a.key, { exec: [], setup: [], link: [], out: "", stats: null }]),
  );
  for (let r = 0; r < ROUNDS; r++) {
    const order = arms.map((_, i) => arms[(i + r) % arms.length]);
    if (r % 2 === 1) order.reverse();
    for (const arm of order) {
      const t0 = performance.now();
      const eng = startEngine(module, build, { code: arm.loaded });
      const t1 = performance.now();
      const out = eng.eval(js);
      const t2 = performance.now();
      if (eng.refused) {
        throw new Error(`Engine refused code for ${name} / ${arm.key}: ${eng.refused}`);
      }
      const bucket = samples.get(arm.key);
      bucket.setup.push(t1 - t0);
      bucket.exec.push(t2 - t1);
      bucket.link.push(eng.linkMs);
      bucket.out = out;
      if (r === 0 && arm.loaded) {
        bucket.stats = parseRuntimeStats(eng.stats());
      }
    }
  }

  const byKey = {};
  let parityOk = learnOut === expectedOut && v8Cold.out === expectedOut;
  for (const arm of arms) {
    const bucket = samples.get(arm.key);
    const execMs = median(bucket.exec);
    const setupMs = median(bucket.setup);
    const linkMs = median(bucket.link);
    const coldMs =
      arm.key === "rtGale"
        ? arm.rtLearnMs + arm.galeCompileMs + arm.wasmModMs + linkMs + execMs
        : arm.key === "wind"
          ? execMs
          : arm.wasmModMs + linkMs + execMs;
    if (bucket.out !== expectedOut) parityOk = false;
    byKey[arm.key] = {
      execMs,
      setupMs,
      linkMs,
      coldMs,
      wasmBytes: arm.wasmBytes,
      wasmModMs: arm.wasmModMs,
      galeCompileMs: arm.galeCompileMs ?? 0,
      rtLearnMs: arm.rtLearnMs ?? 0,
      staticMetrics: arm.staticMetrics,
      runtimeStats: bucket.stats,
      out: bucket.out,
    };
  }

  return {
    name,
    category,
    parityOk,
    expectedOut,
    v8WarmMs: v8Warm.ms,
    v8ColdMs: v8Cold.ms,
    arms: byKey,
  };
}

function measureBackendB() {
  function jsDotSum(n) {
    let acc = 0.0;
    for (let i = 0; i < n; i++) {
      const a = { x: i * 0.5, y: i * 1.5 };
      const b = { x: 2.0, y: 3.0 };
      acc = acc + (a.x * b.x + a.y * b.y);
    }
    return Math.round(acc);
  }
  function jsSieveCount(limit) {
    const flags = new Int32Array(limit);
    let count = 0;
    for (let i = 2; i < limit; i++) {
      if (flags[i] === 0) {
        count = count + 1;
        let j = i + i;
        while (j < limit) {
          flags[j] = 1;
          j = j + i;
        }
      }
    }
    return count;
  }
  function jsHashAscii(s) {
    const n = s.length;
    let h = 216613626;
    for (let i = 0; i < n; i++) {
      h = (Math.imul(h, 31) + s.charCodeAt(i)) | 0;
    }
    return h;
  }

  const bytes = fs.readFileSync(WASMGC_DEMO);
  const tCompile0 = performance.now();
  const mod = new WebAssembly.Module(bytes, { builtins: ["js-string"] });
  const { dotSum, sieveCount, hashAscii } = new WebAssembly.Instance(mod).exports;
  const compileMs = performance.now() - tCompile0;
  const bigAscii = '{"id":1042,"name":"kitesurf_aot","active":true,"score":9876}'.repeat(200);

  const cases = [
    { name: "dotSum (WasmGC structs, n=50k)", js: () => jsDotSum(50_000), gc: () => dotSum(50_000) },
    { name: "sieveCount (WasmGC i32[], n=80k)", js: () => jsSieveCount(80_000), gc: () => sieveCount(80_000) },
    { name: "hashAscii (wasm:js-string, 12KB)", js: () => jsHashAscii(bigAscii), gc: () => hashAscii(bigAscii) },
  ];

  const results = [];
  let allOk = true;
  for (const c of cases) {
    const jsRes = c.js();
    const gcRes = c.gc();
    const parityOk = jsRes === gcRes;
    if (!parityOk) allOk = false;
    for (let i = 0; i < 10; i++) {
      c.js();
      c.gc();
    }
    const jsT = [];
    const gcT = [];
    for (let r = 0; r < ROUNDS; r++) {
      if (r % 2 === 0) {
        const t0 = performance.now();
        c.js();
        jsT.push(performance.now() - t0);
        const t1 = performance.now();
        c.gc();
        gcT.push(performance.now() - t1);
      } else {
        const t1 = performance.now();
        c.gc();
        gcT.push(performance.now() - t1);
        const t0 = performance.now();
        c.js();
        jsT.push(performance.now() - t0);
      }
    }
    const v8Ms = median(jsT);
    const gcMs = median(gcT);
    results.push({ name: c.name, parityOk, v8Ms, gcMs, speedup: v8Ms / gcMs });
  }
  return { wasmBytes: bytes.length, compileMs, allOk, results };
}

const wasmBytes = fs.readFileSync(ENGINE_WASM);
const build = buildOf(wasmBytes);
const module = new WebAssembly.Module(wasmBytes);
const items = JSON.parse(fs.readFileSync(WORKLOADS_JSON, "utf8"));

const rows = [];
let allParity = true;
for (const item of items) {
  const row = measureWorkloadAB(module, build, item);
  rows.push(row);
  if (!row.parityOk) allParity = false;
}
const backendB = measureBackendB();
if (!backendB.allOk) allParity = false;

const ms = (n) => `${n.toFixed(2)}ms`;
const kb = (b) => `${(b / 1024).toFixed(1)}KB`;
const x = (n) => `${n.toFixed(2)}x`;

console.log(
  `\n# Controlled A/B Experiment: Typed TypeScript vs Untyped JavaScript Wasm AOT\n` +
    `- Flags: \`--no-flush-liftoff-code --disable-wasm-trap-handler\` (explicit Wasm bounds checks, production workerd parity)\n` +
    `- Trials: median of **${ROUNDS} runs** (alternating arm order per round, ${WARMUP} warmup runs)\n` +
    `- Untyped JS baseline: compiled directly by the **same Rust \`ts_aot\` binary** on stripped JS (\`untyped_profile\`)\n` +
    `- V8 Parity: **${allParity ? "100% PASS across all 6x6 Backend A + 3 Backend B cells" : "FAIL"}**\n`,
);

console.log("## 1. Pure Kernel Execution Time (ms) — Isolating Fresh Realm+Link Setup from `eval`\n");
console.log(
  "| Workload | Parity | Wind Interp | JS Visit-0 (Syntax) | JS Visit-0 (Local) | TS Visit-0 (Profile) | TS Visit-0 (+Hints) | RT-Gale (V2) | V8 Warm | TS+Hints / JS-Syntax | TS+Hints / JS-Local | TS+Hints / Wind |",
);
console.log("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
const rSyntax = [];
const rLocal = [];
const rWind = [];
const rProfVsLocal = [];
const rHintsVsProf = [];
for (const r of rows) {
  const a = r.arms;
  const vsSyntax = a.jsSyntax.execMs / a.tsHints.execMs;
  const vsLocal = a.jsLocal.execMs / a.tsHints.execMs;
  const vsWind = a.wind.execMs / a.tsHints.execMs;
  rSyntax.push(vsSyntax);
  rLocal.push(vsLocal);
  rWind.push(vsWind);
  rProfVsLocal.push(a.jsLocal.execMs / a.tsProf.execMs);
  rHintsVsProf.push(a.tsProf.execMs / a.tsHints.execMs);
  console.log(
    `| ${r.name} | ${r.parityOk ? "OK" : "FAIL"} | ${ms(a.wind.execMs)} | ${ms(a.jsSyntax.execMs)} | ${ms(a.jsLocal.execMs)} | ${ms(a.tsProf.execMs)} | ${ms(a.tsHints.execMs)} | ${ms(a.rtGale.execMs)} | ${ms(r.v8WarmMs)} | **${x(vsSyntax)}** | **${x(vsLocal)}** | ${x(vsWind)} |`,
  );
}
console.log(
  `| **GeoMean** | **${rows.every((r) => r.parityOk) ? "OK" : "FAIL"}** | — | — | — | — | — | — | — | **${x(geomean(rSyntax))}** | **${x(geomean(rLocal))}** | **${x(geomean(rWind))}** |`,
);

console.log("\n## 2. Cold-Start Total Time (ms) & Fresh Realm+Link Setup (ms) & Wasm Binary Size (KB)\n");
console.log(
  "| Workload | Setup (TS+Hints) | JS-Syntax Cold | JS-Local Cold | TS-Prof Cold | TS+Hints Cold | RT-Gale Cold (V1+JIT+V2) | TS+Hints / RT-Cold | JS-Syntax Wasm | JS-Local Wasm | TS-Prof Wasm | TS+Hints Wasm | Hints Size Δ vs Prof |",
);
console.log("|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
const rRtCold = [];
for (const r of rows) {
  const a = r.arms;
  const vsRtCold = a.rtGale.coldMs / a.tsHints.coldMs;
  rRtCold.push(vsRtCold);
  const sizeDelta = (((a.tsHints.wasmBytes - a.tsProf.wasmBytes) / a.tsProf.wasmBytes) * 100).toFixed(1);
  console.log(
    `| ${r.name} | ${ms(a.tsHints.setupMs)} | ${ms(a.jsSyntax.coldMs)} | ${ms(a.jsLocal.coldMs)} | ${ms(a.tsProf.coldMs)} | **${ms(a.tsHints.coldMs)}** | ${ms(a.rtGale.coldMs)} | **${x(vsRtCold)}** | ${kb(a.jsSyntax.wasmBytes)} | ${kb(a.jsLocal.wasmBytes)} | ${kb(a.tsProf.wasmBytes)} | ${kb(a.tsHints.wasmBytes)} | ${sizeDelta}% |`,
  );
}
console.log(`| **GeoMean** | — | — | — | — | — | — | **${x(geomean(rRtCold))}** | — | — | — | — | — |`);

console.log("\n## 3. Compiled Guards / Static Helpers vs Runtime Deopts & Helper Calls\n");
console.log(
  "| Workload | Mode | Static Fallbacks | Static Checks | Static `h_op` | Static `h_call`/`method` | Inlined Ops | Runtime Fallbacks | Runtime `h_op` | Runtime `h_get`/`set_elem` | Total Runtime Helpers |",
);
console.log("|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|");
for (const r of rows) {
  for (const [key, label] of [
    ["jsSyntax", "JS Visit-0 (Syntax)"],
    ["jsLocal", "JS Visit-0 (Local)"],
    ["tsProf", "TS Visit-0 (Profile)"],
    ["tsHints", "TS Visit-0 (+Hints)"],
    ["rtGale", "RT-Gale (V2)"],
  ]) {
    const arm = r.arms[key];
    const sm = arm.staticMetrics;
    const rt = arm.runtimeStats;
    console.log(
      `| ${r.name} | ${label} | ${sm.fallbackStubs} | ${sm.compiledChecks} | ${sm.staticHOp} | ${sm.staticHCall + sm.staticHCallMethod} | ${sm.inlinedOps} | ${rt.fallbacks} | ${rt.hOp} | ${rt.hGetElem + rt.hSetElem} | ${rt.helpersTotal} |`,
    );
  }
}

console.log(
  `\n## 4. Backend B: Typed TS -> WasmGC + JS String Builtins vs True V8 Warm TurboFan (\`${backendB.wasmBytes}B\` \`.gc.wasm\`, compile \`${backendB.compileMs.toFixed(2)}ms\`)\n`,
);
console.log("| Workload | Parity | True V8 Warm TurboFan | Typed TS WasmGC | WasmGC / V8 |");
console.log("|---|---:|---:|---:|---:|");
for (const c of backendB.results) {
  console.log(
    `| ${c.name} | ${c.parityOk ? "OK" : "FAIL"} | ${c.v8Ms.toFixed(3)}ms | ${c.gcMs.toFixed(3)}ms | **${x(c.speedup)}** |`,
  );
}
console.log(
  `| **GeoMean** | **${backendB.allOk ? "OK" : "FAIL"}** | — | — | **${x(geomean(backendB.results.map((c) => c.speedup)))}** |`,
);

console.log("\n## 5. Causal Decomposition Summary (GeoMean across 6 Backend A Workloads)\n");
console.log(`- **Typed TS (+Hints) vs Untyped JS Visit-0 (Syntax-Only)**: **${x(geomean(rSyntax))}** faster pure kernel execution`);
console.log(`- **Typed TS (+Hints) vs Untyped JS Visit-0 (Local-Only)**: **${x(geomean(rLocal))}** faster pure kernel execution`);
console.log(`  - Pure TS type annotations (Profile vs Local-Only): **${x(geomean(rProfVsLocal))}**`);
console.log(`  - Tier 1 Soundness Proofs (Profile+Hints vs Profile-Only): **${x(geomean(rHintsVsProf))}**`);
console.log(`- **Typed TS (+Hints) vs Wind Interpreter**: **${x(geomean(rWind))}** faster pure kernel execution`);
console.log(`- **Typed TS (+Hints) Visit-0 Cold-Start vs RT-Gale Cold-Start (V1+JIT+V2)**: **${x(geomean(rRtCold))}** faster`);

if (process.env.OUT_JSON) {
  fs.writeFileSync(process.env.OUT_JSON, JSON.stringify({ backendA: rows, backendB }, null, 2));
}

if (!allParity) {
  for (const r of rows) {
    if (!r.parityOk) {
      console.error(
        `PARITY MISMATCH on ${r.name} (expected=${r.expectedOut}):`,
        Object.fromEntries(Object.entries(r.arms).map(([k, v]) => [k, v.out])),
      );
    }
  }
  console.error("\nERROR: Parity mismatch detected!");
  process.exit(1);
}
