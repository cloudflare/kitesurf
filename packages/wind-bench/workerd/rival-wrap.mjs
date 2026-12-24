// Generates fixed-iteration wrappers for QuickJS and JavaScriptCore so native rivals run
// the exact same iteration counts and scoring formulas as Wind in workerd bench.
import { readFileSync, writeFileSync } from "node:fs";
import { basename, join } from "node:path";
import {
  ASYNC_N,
  ASYNC_SAMPLES,
  BUILTIN_N,
  BUILTIN_SAMPLES,
  NOP_SAMPLES,
  OCTANE_ITERS,
  SINGLE_SAMPLES,
  SPLAY_CHUNK_SIZE,
  SPLAY_SETUP_CHUNKS,
} from "./workload-config.mjs";

export function wrapRivalScript(scriptPath, tmpDir, tag) {
  const kernel = basename(scriptPath, ".js");
  if (kernel.startsWith("js_") || kernel === "empty" || kernel === "dbg") return scriptPath;
  const src = readFileSync(scriptPath, "utf8");
  if (!src.trim()) return scriptPath;

  if (src.includes("BenchmarkSuite.RunSuites(")) {
    const prefix = src.slice(0, src.lastIndexOf("BenchmarkSuite.RunSuites("));
    const tail = `
(function () {
  const __now = globalThis.performance.now.bind(globalThis.performance);
  const __iters = ${JSON.stringify(OCTANE_ITERS)};
  const __fmt = (v) => (v > 100 ? v.toFixed(0) : v.toPrecision(3));
  const __gm = (xs) => Math.exp(xs.reduce((a, b) => a + Math.log(b), 0) / xs.length);
  const __suite = BenchmarkSuite.suites[0];
  BenchmarkSuite.ResetRNG();
  if (__suite.name === "Splay") {
    splayTree = new SplayTree();
    const setupMs = [];
    for (let c = 0; c < ${SPLAY_SETUP_CHUNKS}; c++) {
      const t0 = __now();
      for (let k = 0; k < ${SPLAY_CHUNK_SIZE}; k++) InsertNewNode();
      setupMs.push(__now() - t0);
    }
    const runMs = [];
    for (let r = 0; r < __iters.Splay; r++) {
      const t0 = __now();
      for (let i = 0; i < kSplayTreeModifications; i++) {
        const key = InsertNewNode();
        const g = splayTree.findGreatestLessThan(key);
        if (g == null) splayTree.remove(key);
        else splayTree.remove(g.key);
      }
      runMs.push(__now() - t0);
    }
    SplayTearDown();
    const usec = (runMs.reduce((a, b) => a + b, 0) * 1000) / runMs.length;
    print("Splay: " + __fmt(100 * (__suite.reference[0] / usec)));
    const allMs = setupMs.concat(runMs);
    const rms = Math.round(Math.sqrt(allMs.reduce((a, t) => a + t * t, 0) / allMs.length) * 10000);
    print("SplayLatency: " + __fmt(100 * (__suite.reference[1] / rms)));
    return;
  }
  if (__suite.name === "Mandreel") {
    setupMandreel();
    let totalMs = 0;
    for (let it = 0; it < __iters.Mandreel; it++) {
      const t0 = __now();
      runMandreel();
      totalMs += __now() - t0;
    }
    const rms = RMSMandreel();
    tearDownMandreel();
    const usec = (totalMs * 1000) / __iters.Mandreel;
    print("Mandreel: " + __fmt(100 * (__suite.reference[0] / usec)));
    if (rms > 0) print("MandreelLatency: " + __fmt(100 * (__suite.reference[1] / rms)));
    return;
  }
  const usecs = [];
  for (const bm of __suite.benchmarks) {
    const iters = __iters[bm.name] ?? bm.minIterations ?? 32;
    bm.Setup();
    let sumMs = 0;
    for (let r = 0; r < iters; r++) {
      const t0 = __now();
      bm.run();
      sumMs += __now() - t0;
    }
    bm.TearDown();
    usecs.push((sumMs * 1000) / iters);
  }
  print(__suite.name + ": " + __fmt(100 * (__suite.reference[0] / __gm(usecs))));
})();
`;
    const out = join(tmpDir, `${tag}-${kernel}.js`);
    writeFileSync(out, prefix + tail);
    return out;
  }

  if (src.includes("for (var name of ") && src.includes("cases[")) {
    const cut = src.indexOf("for (var name of ");
    const prefix = src.slice(0, cut);
    const explicit = /for \(var name of (\[[^\]]+\])\)/.exec(src.slice(cut));
    const listExpr = explicit ? explicit[1] : "Object.keys(cases)";
    const samples = explicit ? NOP_SAMPLES : BUILTIN_SAMPLES;
    const tail = `
(function () {
  const __now = globalThis.performance.now.bind(globalThis.performance);
  const __N = ${JSON.stringify(BUILTIN_N)};
  for (const name of ${listExpr}) {
    const f = cases[name], n = __N[name] ?? 64000;
    let best = 1e9;
    try {
      for (let r = 0; r < ${samples}; r++) {
        const t0 = __now();
        f(n);
        const dt = __now() - t0;
        if (dt < best) best = dt;
      }
      print(name + ": " + ((best * 1e6) / n).toFixed(0));
    } catch (e) { print(name + ": failed " + e); }
  }
})();
`;
    const out = join(tmpDir, `${tag}-${kernel}.js`);
    writeFileSync(out, prefix + tail);
    return out;
  }

  if (kernel === "async") {
    const cut = src.indexOf("(async () => {");
    const prefix = src.slice(0, cut);
    const tail = `
(async () => {
  const __now = globalThis.performance.now.bind(globalThis.performance);
  const __N = ${JSON.stringify(ASYNC_N)};
  for (const name of Object.keys(later)) {
    const n = __N[name] ?? 64000;
    let best = 1e9;
    try {
      for (let r = 0; r < ${ASYNC_SAMPLES}; r++) {
        const t0 = __now();
        await later[name](n);
        const dt = __now() - t0;
        if (dt < best) best = dt;
      }
      print(name + ": " + ((best * 1e6) / n).toFixed(0));
    } catch (e) { print(name + ": failed " + e); }
  }
})();
`;
    const out = join(tmpDir, `${tag}-${kernel}.js`);
    writeFileSync(out, prefix + tail);
    return out;
  }

  if (kernel === "n_pagedata") {
    const cut = src.indexOf("var best = 1e9");
    const prefix = src.slice(0, cut);
    const tail = `
(function () {
  const __now = globalThis.performance.now.bind(globalThis.performance);
  let best = 1e9;
  for (let r = 0; r < ${SINGLE_SAMPLES}; r++) {
    const t0 = __now();
    for (let k = 0; k < 4; k++) {
      const res = (0, eval)(src);
      if (res !== window.__STATE__ || res.items.length !== 6000) throw new Error("bad state");
    }
    const dt = __now() - t0;
    if (dt < best) best = dt;
  }
  print("pagedata: " + best.toFixed(2));
})();
`;
    const out = join(tmpDir, `${tag}-${kernel}.js`);
    writeFileSync(out, prefix + tail);
    return out;
  }

  const m = /var f = cases\.(\w+)[\s\S]*?f\((\d+)\)/.exec(src);
  if (m) {
    const cut = src.indexOf("var f = cases.");
    const prefix = src.slice(0, cut);
    const tail = `
(function () {
  const __now = globalThis.performance.now.bind(globalThis.performance);
  let best = 1e9;
  for (let r = 0; r < ${SINGLE_SAMPLES}; r++) {
    const t0 = __now();
    cases[${JSON.stringify(m[1])}](${Number(m[2])});
    const dt = __now() - t0;
    if (dt < best) best = dt;
  }
  print(${JSON.stringify(m[1])} + ": " + best.toFixed(2));
})();
`;
    const out = join(tmpDir, `${tag}-${kernel}.js`);
    writeFileSync(out, prefix + tail);
    return out;
  }

  return scriptPath;
}
