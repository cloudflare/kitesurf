// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Visit-0 ts-aot JS conformance verification across:
//   1. All 217 cases in `packages/gale-bench/cases/scripts.mjs` (vs Wind & V8)
//   2. 500 diverse Test262 tests (sloppy + strict) from `@test262//file` (vs Wind)

import assert from "node:assert/strict";
import { execFileSync, spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import vm from "node:vm";

import { cases, windDiffers } from "../../gale-bench/cases/scripts.mjs";
import {
  ALL_FUNCTIONS,
  DEFAULT_BITS,
  Engine,
  NEVER_LAZY,
  buildOf,
  load,
} from "../../gale-bench/lib/engine.mjs";

const HERE = path.dirname(fileURLToPath(import.meta.url));
const resolveRunfile = (raw) => {
  if (!raw) return "";
  if (fs.existsSync(raw)) return path.resolve(raw);
  const fromRoot = path.resolve(HERE, "../../..", raw);
  if (fs.existsSync(fromRoot)) return fromRoot;
  // External runfiles (e.g. `../+http_file+test262/file/file`)
  const fromExternal = path.resolve(HERE, "../../../..", raw.replace(/^\.\.\//, ""));
  if (fs.existsSync(fromExternal)) return fromExternal;
  return fromRoot;
};

const ENGINE_WASM = resolveRunfile(process.env.GALE_ENGINE_WASM);
const TS_AOT_CLI = resolveRunfile(process.env.TS_AOT_CLI);
const TEST262_ARCHIVE = resolveRunfile(process.env.TEST262_ARCHIVE);

const engineBytes = fs.readFileSync(ENGINE_WASM);
const ENGINE_BUILD = buildOf(engineBytes);
const ENGINE_MOD = new WebAssembly.Module(engineBytes);

function startEngine(opts = {}) {
  const eng = new Engine(ENGINE_MOD, {}, ENGINE_BUILD);
  eng.page();
  eng.realm({ lazy: NEVER_LAZY, ...opts });
  return eng;
}

function synthBatch(items) {
  const chunks = [];
  for (const { id, source } of items) {
    const bytes = Buffer.from(source, "utf8");
    chunks.push(Buffer.from(`${id}\t${bytes.length}\n`, "utf8"));
    chunks.push(bytes);
  }
  const res = spawnSync(TS_AOT_CLI, ["--synth-batch"], {
    input: Buffer.concat(chunks),
    maxBuffer: 256 * 1024 * 1024,
  });
  if (res.status !== 0) {
    throw new Error(
      `ts_aot_cli --synth-batch failed (exit ${res.status}): ${res.stderr?.toString("utf8")}`,
    );
  }
  const map = new Map();
  const lines = res.stdout.toString("utf8").split("\n").filter(Boolean);
  for (const line of lines) {
    const parsed = JSON.parse(line);
    map.set(parsed.id, parsed);
  }
  return map;
}

function compileVisit0(js, profile, hints) {
  const eng = startEngine();
  eng.x.gale_source(...eng.put(js));
  if (hints) {
    eng.x.gale_hints(...eng.put(hints));
  }
  if (eng.x.gale_compile(...eng.put(profile), DEFAULT_BITS | ALL_FUNCTIONS)) {
    throw new Error(`gale_compile: ${eng.reply()}`);
  }
  const part = (w) => {
    eng.x.gale_result(w);
    return eng.bytes();
  };
  return {
    build: ENGINE_BUILD,
    wasm: part(0),
    link: part(1),
    log: new TextDecoder().decode(part(2)),
  };
}

function parseStats(text) {
  const first = text.split("\n")[0] ?? "";
  return {
    entered: Number(/entered (\d+)/.exec(first)?.[1] ?? 0),
    fallbacks: Number(/fallbacks (\d+)/.exec(first)?.[1] ?? 0),
    first,
  };
}

const attempt = (fn) => {
  try {
    return { ok: true, value: fn() };
  } catch (err) {
    return { ok: false, error: err?.message ?? String(err) };
  }
};

function firstDiffSnippet(a, b) {
  let i = 0;
  const len = Math.min(a.length, b.length);
  while (i < len && a[i] === b[i]) i++;
  const lo = Math.max(0, i - 25);
  return `diff@${i}: orig=${JSON.stringify(a.slice(lo, i + 45))} vs stripped=${JSON.stringify(b.slice(lo, i + 45))}`;
}

test("Sweep #1: Visit-0 ts-aot conformance on all gale-bench/cases/scripts.mjs", () => {
  const names = Object.keys(cases);
  const batchItems = names.map((name) => ({
    id: name,
    source: [cases[name]].flat()[0],
  }));

  const t0 = performance.now();
  const synthMap = synthBatch(batchItems);
  const synthMs = performance.now() - t0;

  let windAgreeV8 = 0;
  let aotAgreeWind = 0;
  let aotAgreeV8 = 0;
  let synthFailures = 0;
  let compileFailures = 0;
  let stripModified = 0;
  let casesEntered = 0;
  let totalEntered = 0;
  let totalFallbacks = 0;
  const regressions = [];

  for (const name of names) {
    const scripts = [cases[name]].flat();
    const v8Res = attempt(() => {
      const ctx = vm.createContext({}, { microtaskMode: "afterEvaluate" });
      return String(scripts.map((s) => vm.runInContext(s, ctx)).at(-1));
    });
    const v8Out = v8Res.ok ? v8Res.value : `throws ${v8Res.error.slice(0, 300)}`;

    const windEng = startEngine();
    const windRes = attempt(() => scripts.map((s) => windEng.eval(s)).at(-1));
    const windOut = windRes.ok ? windRes.value : `throws ${windRes.error.slice(0, 300)}`;
    if (windOut === v8Out || Object.hasOwn(windDiffers, name)) {
      windAgreeV8++;
    }

    const syn = synthMap.get(name);
    if (!syn || !syn.ok) {
      synthFailures++;
      regressions.push({
        name,
        kind: "synth-error",
        detail: syn?.error ?? "missing synth output",
        stripDiff: syn?.js && syn.js !== scripts[0] ? firstDiffSnippet(scripts[0], syn.js) : null,
      });
      continue;
    }
    if (syn.js !== scripts[0]) {
      stripModified++;
    }

    const aotRun = attempt(() => {
      const built = compileVisit0(syn.js, syn.profile, syn.hints);
      const loaded = load(built);
      const eng = startEngine({ code: loaded });
      if (eng.refused) throw new Error(`refused: ${eng.refused}`);
      const aotScripts = [syn.js, ...scripts.slice(1)];
      const value = aotScripts.map((s) => eng.eval(s)).at(-1);
      const stats = parseStats(eng.stats());
      return { value, stats, log: built.log };
    });

    if (!aotRun.ok) {
      if (aotRun.error.startsWith("gale_compile:")) compileFailures++;
      const aotOut = `throws ${aotRun.error.slice(0, 300)}`;
      if (aotOut === windOut) {
        aotAgreeWind++;
        if (aotOut === v8Out) aotAgreeV8++;
      } else {
        regressions.push({
          name,
          kind: aotRun.error.startsWith("gale_compile:") ? "compile-error" : "runtime-throw",
          got: aotOut.slice(0, 200),
          want: windOut.slice(0, 200),
          stripDiff: syn.js !== scripts[0] ? firstDiffSnippet(scripts[0], syn.js) : null,
        });
      }
      continue;
    }

    const { value, stats } = aotRun.value;
    if (stats.entered > 0) casesEntered++;
    totalEntered += stats.entered;
    totalFallbacks += stats.fallbacks;
    if (value === windOut) {
      aotAgreeWind++;
    } else {
      regressions.push({
        name,
        kind: "mismatch",
        got: value.slice(0, 200),
        want: windOut.slice(0, 200),
        stats: stats.first,
        stripDiff: syn.js !== scripts[0] ? firstDiffSnippet(scripts[0], syn.js) : null,
      });
    }
    if (value === v8Out) {
      aotAgreeV8++;
    }
  }

  console.log(
    `\n[Sweep #1 scripts.mjs] total=${names.length} synthMs=${synthMs.toFixed(1)} ` +
      `wind==V8=${windAgreeV8}/${names.length} aot==Wind=${aotAgreeWind}/${names.length} ` +
      `aot==V8=${aotAgreeV8}/${names.length} synthFail=${synthFailures} compileFail=${compileFailures} ` +
      `stripModified=${stripModified} casesEntered=${casesEntered} entered=${totalEntered} deopts=${totalFallbacks}`,
  );
  if (regressions.length > 0) {
    console.log(`[Sweep #1] Regressions (${regressions.length}):`);
    for (const r of regressions.slice(0, 35)) {
      console.log(`  - [${r.kind}] ${r.name}: ${JSON.stringify(r)}`);
    }
  }
  assert.equal(regressions.length, 0, `Sweep #1 had ${regressions.length} regressions vs Wind`);
});

function parseMeta(source) {
  const meta = { flags: [], includes: [], negative: false, negativePhase: "", negativeType: null };
  const start = source.indexOf("/*---");
  if (start < 0) return meta;
  const end = source.indexOf("---*/", start + 5);
  if (end < 0) return meta;
  const block = source.slice(start + 5, end);
  let listKey = null;
  for (const rawLine of block.split(/\r?\n|\r/)) {
    const line = rawLine.trim();
    if (!line) continue;
    if (line.startsWith("-")) {
      const item = line.slice(1).trim().replace(/^['"]|['"]$/g, "");
      if (item && listKey === "flags") meta.flags.push(item);
      if (item && listKey === "includes") meta.includes.push(item);
      continue;
    }
    listKey = null;
    if (line.startsWith("flags:")) {
      const rest = line.slice(6).trim();
      if (!rest) listKey = "flags";
      else parseInlineList(rest, meta.flags);
    } else if (line.startsWith("includes:")) {
      const rest = line.slice(9).trim();
      if (!rest) listKey = "includes";
      else parseInlineList(rest, meta.includes);
    } else if (line.startsWith("negative:")) {
      meta.negative = true;
    } else if (line.startsWith("phase:")) {
      meta.negativePhase = line.slice(6).trim();
    } else if (line.startsWith("type:") && (!meta.negative || meta.negativeType === null)) {
      meta.negativeType = line.slice(5).trim();
    }
  }
  return meta;
}

function parseInlineList(rest, into) {
  const inner = rest.startsWith("[") && rest.endsWith("]") ? rest.slice(1, -1) : rest;
  for (const part of inner.split(",")) {
    const item = part.trim().replace(/^['"]|['"]$/g, "");
    if (item) into.push(item);
  }
}

function classifyTest262(res, meta) {
  if (res.ok) {
    return meta.negative ? "F" : "O";
  }
  if (!meta.negative) return "F";
  if (!meta.negativeType) return "O";
  const msg = res.error ?? "";
  if (
    msg.startsWith(`${meta.negativeType}:`) ||
    msg === meta.negativeType ||
    msg.includes(`${meta.negativeType}:`) ||
    msg.includes(meta.negativeType)
  ) {
    return "O";
  }
  return "F";
}

function walkJs(dir, root, out) {
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) {
      walkJs(full, root, out);
    } else if (ent.name.endsWith(".js") && !ent.name.endsWith("FIXTURE.js")) {
      out.push(path.relative(root, full).replace(/\\/g, "/"));
    }
  }
}

test("Sweep #2: Visit-0 ts-aot conformance on 500 diverse Test262 tests (sloppy + strict)", () => {
  assert.ok(fs.existsSync(TEST262_ARCHIVE), `TEST262_ARCHIVE not found: ${TEST262_ARCHIVE}`);
  const tmpDir = fs.mkdtempSync(path.join(os.tmpdir(), "ts-aot-test262-"));
  try {
    execFileSync("tar", ["-xzf", TEST262_ARCHIVE, "-C", tmpDir]);
    const topDirs = fs.readdirSync(tmpDir);
    const rootDir = path.join(tmpDir, topDirs[0]);
    const harnessDir = path.join(rootDir, "harness");
    const testDir = path.join(rootDir, "test");

    const harnessCache = new Map();
    const readHarness = (name) => {
      if (!harnessCache.has(name)) {
        const p = path.join(harnessDir, name);
        harnessCache.set(name, fs.existsSync(p) ? fs.readFileSync(p, "utf8") : null);
      }
      return harnessCache.get(name);
    };

    const quotas = [
      ["language/expressions", 80],
      ["language/statements", 80],
      ["language/types", 40],
      ["language/literals", 40],
      ["language/identifiers", 30],
      ["built-ins/Array", 60],
      ["built-ins/Object", 60],
      ["built-ins/JSON", 40],
      ["built-ins/Proxy", 40],
      ["built-ins/RegExp", 30],
    ];

    const selected = [];
    for (const [cat, quota] of quotas) {
      const catDir = path.join(testDir, cat);
      if (!fs.existsSync(catDir)) continue;
      const all = [];
      walkJs(catDir, testDir, all);
      all.sort();
      const eligible = [];
      for (const rel of all) {
        const src = fs.readFileSync(path.join(testDir, rel), "utf8");
        const meta = parseMeta(src);
        if (
          meta.flags.includes("module") ||
          meta.flags.includes("async") ||
          meta.flags.includes("CanBlockIsFalse") ||
          src.includes("$262")
        ) {
          continue;
        }
        let harnessOk = true;
        for (const inc of meta.includes) {
          if (readHarness(inc) === null) {
            harnessOk = false;
            break;
          }
        }
        if (!harnessOk) continue;
        eligible.push({ rel, cat, src, meta });
      }
      const take = Math.min(quota, eligible.length);
      for (let i = 0; i < take; i++) {
        const idx = Math.floor((i * eligible.length) / take);
        selected.push(eligible[idx]);
      }
    }

    const variants = [];
    for (const item of selected) {
      const raw = item.meta.flags.includes("raw");
      const strictList =
        raw || item.meta.flags.includes("noStrict")
          ? [false]
          : item.meta.flags.includes("onlyStrict")
            ? [true]
            : [false, true];
      let prefix = "";
      if (!raw) {
        const parts = [readHarness("sta.js") ?? "", readHarness("assert.js") ?? ""];
        for (const inc of item.meta.includes) {
          parts.push(readHarness(inc) ?? "");
        }
        prefix = `${parts.join("\n")}\n`;
      }
      for (const strict of strictList) {
        const testSrc = strict ? `"use strict";\n${item.src}` : item.src;
        variants.push({
          id: `${item.rel}#${strict ? "strict" : "sloppy"}`,
          rel: item.rel,
          cat: item.cat,
          strict,
          prefix,
          source: testSrc,
          meta: item.meta,
        });
      }
    }

    const t0 = performance.now();
    const synthMap = synthBatch(variants.map((v) => ({ id: v.id, source: v.source })));
    const synthMs = performance.now() - t0;

    let windPass = 0;
    let aotPass = 0;
    let synthFailures = 0;
    let compileFailures = 0;
    let stripModified = 0;
    let totalEntered = 0;
    let totalFallbacks = 0;
    const byCat = new Map();
    const regressions = [];

    for (const v of variants) {
      let stat = byCat.get(v.cat);
      if (!stat) {
        stat = { total: 0, windPass: 0, aotPass: 0, regressions: 0, deopts: 0 };
        byCat.set(v.cat, stat);
      }
      stat.total++;

      // 1. Wind interpreter baseline
      const windRes = attempt(() => {
        const eng = startEngine();
        if (v.prefix) eng.eval(v.prefix);
        return eng.eval(v.source);
      });
      const windStatus = classifyTest262(windRes, v.meta);
      if (windStatus === "O") {
        windPass++;
        stat.windPass++;
      }

      // 2. Visit-0 ts-aot + gale.wasm
      const syn = synthMap.get(v.id);
      if (syn && syn.js !== v.source) {
        stripModified++;
      }

      let aotStatus = "F";
      let failKind = "";
      let failDetail = "";

      if (!syn) {
        synthFailures++;
        failKind = "synth-missing";
        failDetail = "missing synth entry";
      } else if (!syn.ok) {
        // Negative parse tests fail compilation in Wind by design; verify stripped JS still fails
        // with the expected error in Wind fallback.
        if (v.meta.negative && v.meta.negativePhase === "parse") {
          const fbRes = attempt(() => {
            const eng = startEngine();
            if (v.prefix) eng.eval(v.prefix);
            return eng.eval(syn.js);
          });
          aotStatus = classifyTest262(fbRes, v.meta);
          if (aotStatus !== "O") {
            failKind = "neg-parse-mismatch";
            failDetail = fbRes.ok ? "unexpectedly succeeded" : fbRes.error.slice(0, 200);
          }
        } else {
          synthFailures++;
          failKind = "synth-error";
          failDetail = syn.error.slice(0, 200);
        }
      } else {
        const builtRes = attempt(() => compileVisit0(syn.js, syn.profile, syn.hints));
        if (!builtRes.ok) {
          compileFailures++;
          failKind = "compile-error";
          failDetail = builtRes.error.slice(0, 200);
        } else {
          const runRes = attempt(() => {
            const loaded = load(builtRes.value);
            const eng = startEngine({ code: loaded });
            if (eng.refused) throw new Error(`refused: ${eng.refused}`);
            if (v.prefix) eng.eval(v.prefix);
            const out = eng.eval(syn.js);
            const st = parseStats(eng.stats());
            totalEntered += st.entered;
            totalFallbacks += st.fallbacks;
            stat.deopts += st.fallbacks;
            return out;
          });
          aotStatus = classifyTest262(runRes, v.meta);
          if (aotStatus !== "O") {
            failKind = "runtime-fail";
            failDetail = runRes.ok ? "expected throw but succeeded" : runRes.error.slice(0, 200);
          }
        }
      }

      if (aotStatus === "O") {
        aotPass++;
        stat.aotPass++;
      }

      if (windStatus === "O" && aotStatus !== "O") {
        stat.regressions++;
        regressions.push({
          id: v.id,
          kind: failKind,
          detail: failDetail,
          stripDiff: syn?.js && syn.js !== v.source ? firstDiffSnippet(v.source, syn.js) : null,
        });
      }
    }

    console.log(
      `\n[Sweep #2 Test262] files=${selected.length} variants=${variants.length} synthMs=${synthMs.toFixed(1)} ` +
        `windPass=${windPass}/${variants.length} aotPass=${aotPass}/${variants.length} ` +
        `regressions=${regressions.length} synthFail=${synthFailures} compileFail=${compileFailures} ` +
        `stripModified=${stripModified} entered=${totalEntered} deopts=${totalFallbacks}`,
    );
    for (const [cat, s] of byCat) {
      console.log(
        `  ${cat.padEnd(22)} total=${String(s.total).padStart(3)} wind=${String(s.windPass).padStart(3)} ` +
          `aot=${String(s.aotPass).padStart(3)} reg=${String(s.regressions).padStart(2)} deopts=${s.deopts}`,
      );
    }
    if (regressions.length > 0) {
      console.log(`[Sweep #2] Regressions (${regressions.length}):`);
      for (const r of regressions.slice(0, 40)) {
        console.log(`  - [${r.kind}] ${r.id}: ${r.detail}${r.stripDiff ? ` | ${r.stripDiff}` : ""}`);
      }
    }
    assert.equal(regressions.length, 0, `Sweep #2 had ${regressions.length} regressions vs Wind`);
  } finally {
    fs.rmSync(tmpDir, { recursive: true, force: true });
  }
});
