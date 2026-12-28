// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Phase 0 Typed-AOT benchmark and 100% parity harness.
// Run with explicit Wasm bounds checks (matching production workerd):
//   node --no-flush-liftoff-code --disable-wasm-trap-handler packages/ts-aot/bench/bench.mjs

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
const ROUNDS = Number(process.env.ROUNDS ?? 7);
const WARMUP = Number(process.env.WARMUP ?? 3);

// Re-exec with production-matching explicit Wasm bounds checks if invoked directly.
if (!process.env.TS_AOT_EXPLICIT_CHECKS) {
  const res = spawnSync(
    process.execPath,
    ["--no-flush-liftoff-code", "--disable-wasm-trap-handler", fileURLToPath(import.meta.url)],
    {
      stdio: "inherit",
      env: { ...process.env, TS_AOT_EXPLICIT_CHECKS: "1" },
    },
  );
  process.exit(res.status ?? 1);
}

const median = (xs) => {
  const s = [...xs].sort((a, b) => a - b);
  return s[s.length >> 1];
};

function startEngine(module, build, opts = {}) {
  const engine = new Engine(module, {}, build);
  engine.page();
  engine.realm({ lazy: NEVER_LAZY, ...opts });
  return engine;
}

function compileAot(module, build, js, profile, hintsText, bits) {
  const engine = startEngine(module, build, { lazy: NEVER_LAZY });
  engine.x.gale_source(...engine.put(js));
  if (hintsText) {
    engine.x.gale_hints(...engine.put(hintsText));
  }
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

function parseStats(text) {
  const first = text.split("\n")[0] ?? "";
  const entered = Number(/entered (\d+)/.exec(first)?.[1] ?? 0);
  const fallbacks = Number(/fallbacks (\d+)/.exec(first)?.[1] ?? 0);
  const topLines = text.split("\n").slice(1, 8).filter(Boolean);
  return { entered, fallbacks, first, topLines };
}

function runV8Cold(js) {
  const t0 = performance.now();
  const out = String(new Function(`return (function(){ ${js}\n })();`)());
  return { ms: performance.now() - t0, out };
}

function benchV8Warm(js) {
  // Compile once in a lexical closure (no node:vm global proxy or re-parse per iteration) so
  // V8 TurboFan warms to true native steady-state speed.
  const lines = js.trim().split("\n");
  const entry = (lines.pop() ?? "").replace(/;\s*$/, "");
  const fn = new Function(
    `${lines.join("\n")}\nreturn function __tsAotBench() { return ${entry}; };`,
  )();
  let out = "";
  for (let i = 0; i < WARMUP + 8; i++) {
    out = String(fn());
  }
  const times = [];
  for (let i = 0; i < ROUNDS; i++) {
    const t0 = performance.now();
    out = String(fn());
    times.push(performance.now() - t0);
  }
  return { ms: median(times), out };
}

function benchEngine(module, build, js, loadedCode, rounds) {
  let out = "";
  let stats = null;
  let refused = null;
  for (let i = 0; i < WARMUP; i++) {
    const eng = startEngine(module, build, { code: loadedCode });
    out = eng.eval(js);
    refused = eng.refused;
  }
  const totalTimes = [];
  const execTimes = [];
  const linkTimes = [];
  for (let i = 0; i < rounds; i++) {
    const t0 = performance.now();
    const eng = startEngine(module, build, { code: loadedCode });
    const t1 = performance.now();
    out = eng.eval(js);
    const t2 = performance.now();
    totalTimes.push(t2 - t0);
    execTimes.push(t2 - t1);
    linkTimes.push(eng.linkMs);
    if (i === 0 && loadedCode) {
      stats = parseStats(eng.stats());
    }
  }
  return {
    ms: median(execTimes),
    totalMs: median(totalTimes),
    linkMs: median(linkTimes),
    out,
    stats,
    refused,
  };
}

function measureWorkload(module, build, item) {
  const { name, category, js, profile, hints, report } = item;
  const bits = DEFAULT_BITS | ALL_FUNCTIONS;

  // 1. V8 Cold & True Warm (TurboFan, no node:vm global proxy)
  const v8ColdRuns = [];
  for (let i = 0; i < ROUNDS; i++) {
    v8ColdRuns.push(runV8Cold(js).ms);
  }
  const v8ColdMs = median(v8ColdRuns);
  const v8Warm = benchV8Warm(js);
  const v8Out = v8Warm.out;

  // 2. Wind Interpreter
  const wind = benchEngine(module, build, js, null, ROUNDS);

  // 3. Visit-1 Learning + Runtime-Profiled Gale (Visit-2)
  const learnT0 = performance.now();
  const learner = startEngine(module, build, { learn: true });
  const learnOut = learner.eval(js);
  const learnMs = performance.now() - learnT0;
  const record = learner.record();
  const rtBuilt = compile(module, build, [record], bits, NEVER_LAZY);
  const rtModT0 = performance.now();
  const rtLoaded = load(rtBuilt);
  const rtModMs = performance.now() - rtModT0;
  const rtGale = benchEngine(module, build, js, rtLoaded, ROUNDS);

  // 4. Visit-0 Typed-AOT Gale (Profile Only, no Hints)
  const aotNoHintsBuilt = compileAot(module, build, js, profile, null, bits);
  const aotNHModT0 = performance.now();
  const aotNHLoaded = load(aotNoHintsBuilt);
  const aotNHModMs = performance.now() - aotNHModT0;
  const aotNoHints = benchEngine(module, build, js, aotNHLoaded, ROUNDS);

  // 5. Visit-0 Typed-AOT Gale (Profile + Per-Site Tier 1 Hints)
  const aotHintsBuilt = compileAot(module, build, js, profile, hints, bits);
  const aotHModT0 = performance.now();
  const aotHLoaded = load(aotHintsBuilt);
  const aotHModMs = performance.now() - aotHModT0;
  const aotHints = benchEngine(module, build, js, aotHLoaded, ROUNDS);

  // Parity verification (must be 100% identical across all 5 engines)
  const results = {
    v8: v8Out,
    wind: wind.out,
    learn: learnOut,
    rtGale: rtGale.out,
    aotProfileOnly: aotNoHints.out,
    aotTypedHints: aotHints.out,
  };
  const parityOk = Object.values(results).every((v) => v === v8Out);

  return {
    name,
    category,
    parityOk,
    results,
    v8ColdMs,
    v8WarmMs: v8Warm.ms,
    windMs: wind.ms,
    rtLearnMs: learnMs,
    rtCompileMs: rtBuilt.ms,
    rtColdTotalMs: learnMs + rtBuilt.ms + rtModMs + rtGale.ms,
    rtWarmMs: rtGale.ms,
    rtWasmBytes: rtBuilt.wasm.length,
    rtStats: rtGale.stats,
    aotProfileOnlyColdMs: aotNHModMs + aotNoHints.ms,
    aotProfileOnlyWarmMs: aotNoHints.ms,
    aotProfileOnlyWasmBytes: aotNoHintsBuilt.wasm.length,
    aotProfileOnlyStats: aotNoHints.stats,
    aotHintsCompileMs: aotHintsBuilt.ms,
    aotHintsColdMs: aotHModMs + aotHints.ms,
    aotHintsWarmMs: aotHints.ms,
    aotHintsWasmBytes: aotHintsBuilt.wasm.length,
    aotHintsStats: aotHints.stats,
    report,
  };
}

const wasmBytes = fs.readFileSync(ENGINE_WASM);
const build = buildOf(wasmBytes);
const module = new WebAssembly.Module(wasmBytes);
const items = JSON.parse(fs.readFileSync(WORKLOADS_JSON, "utf8"));

const rows = [];
let allParity = true;
for (const item of items) {
  const row = measureWorkload(module, build, item);
  rows.push(row);
  if (!row.parityOk) allParity = false;
}

const f = (n) => `${n.toFixed(2)}ms`;
const kb = (b) => `${(b / 1024).toFixed(1)}KB`;

console.log("\n=== Phase 0 Typed-AOT Benchmark (explicit Wasm bounds checks, median of " + ROUNDS + " runs) ===\n");
console.log(
  [
    "Workload".padEnd(17),
    "Parity".padEnd(7),
    "Wind".padStart(9),
    "RT-Gale".padStart(9),
    "AOT-Prof".padStart(9),
    "AOT+Hint".padStart(9),
    "V8-Warm".padStart(9),
    "V8-Cold".padStart(9),
    "AOT/Wind".padStart(9),
    "AOT/RT".padStart(8),
  ].join(" "),
);
console.log("-".repeat(104));
for (const r of rows) {
  const vsWind = (r.windMs / r.aotHintsWarmMs).toFixed(2) + "x";
  const vsRt = (r.rtWarmMs / r.aotHintsWarmMs).toFixed(2) + "x";
  console.log(
    [
      r.name.padEnd(17),
      (r.parityOk ? "OK" : "FAIL").padEnd(7),
      f(r.windMs).padStart(9),
      f(r.rtWarmMs).padStart(9),
      f(r.aotProfileOnlyWarmMs).padStart(9),
      f(r.aotHintsWarmMs).padStart(9),
      f(r.v8WarmMs).padStart(9),
      f(r.v8ColdMs).padStart(9),
      vsWind.padStart(9),
      vsRt.padStart(8),
    ].join(" "),
  );
}

console.log("\n=== Cold-Start Total & Wasm Size & Deopt Counts ===\n");
console.log(
  [
    "Workload".padEnd(17),
    "RT-Cold*".padStart(10),
    "AOT-Cold".padStart(10),
    "RT-Wasm".padStart(9),
    "Prof-Wasm".padStart(10),
    "Hint-Wasm".padStart(10),
    "RT-Deopt".padStart(9),
    "Prof-Deopt".padStart(11),
    "Hint-Deopt".padStart(11),
  ].join(" "),
);
console.log("-".repeat(104));
for (const r of rows) {
  console.log(
    [
      r.name.padEnd(17),
      f(r.rtColdTotalMs).padStart(10),
      f(r.aotHintsColdMs).padStart(10),
      kb(r.rtWasmBytes).padStart(9),
      kb(r.aotProfileOnlyWasmBytes).padStart(10),
      kb(r.aotHintsWasmBytes).padStart(10),
      String(r.rtStats?.fallbacks ?? 0).padStart(9),
      String(r.aotProfileOnlyStats?.fallbacks ?? 0).padStart(11),
      String(r.aotHintsStats?.fallbacks ?? 0).padStart(11),
    ].join(" "),
  );
}
console.log("* RT-Cold = Visit-1 learn + Gale compile + Wasm compile + Visit-2 run; AOT-Cold = Wasm compile + Visit-0 run.\n");

for (const r of rows) {
  if (!r.parityOk) {
    console.error(`PARITY MISMATCH on ${r.name}:`, r.results);
  }
  if (r.aotHintsStats?.fallbacks > 0) {
    console.log(`[${r.name}] AOT+Hints stats: ${r.aotHintsStats.first}`);
    for (const line of r.aotHintsStats.topLines) {
      console.log(`  ${line}`);
    }
  }
}

if (process.env.OUT_JSON) {
  fs.writeFileSync(process.env.OUT_JSON, JSON.stringify(rows, null, 2));
}

if (!allParity) {
  process.exit(1);
}
