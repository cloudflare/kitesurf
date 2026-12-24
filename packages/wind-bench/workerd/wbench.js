// workerd bench entrypoint: runs one Wind Wasm workload per invocation with explicit warmup=0
// so every timed sample comes from workerd bench's nanosecond clock without hidden warmups.
import { Buffer } from "node:buffer";
import { gunzipSync } from "node:zlib";
import * as wind from "./wind_zoo.js";
import * as windWarm from "./wind_zoo_warm.js";
import wasmMod from "./wind_zoo_bg.wasm";
import rawMeta from "./meta.json";
import payload from "./payload";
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

const meta = JSON.parse(rawMeta);
const EXACT_ONE = { warmup: 0, samples: 1, batch: 1, minTime: 0 };
const EMPTY_RESOURCES = { bytes: new Map(), texts: new Map() };

// V8 --prof includes session setup before the first timed case; a named function compiled here
// marks the boundary so the profile parser can drop those samples, as it already does for calibration.
function markTimedStart() {
  if (globalThis.__zoo_timed_started__) return;
  globalThis.__zoo_timed_started__ = true;
  const marker = function __zoo_profile_start__() { return 1; };
  marker();
}

function createRuntime(mod, host) {
  globalThis.benchHost = host;
  const { memory } = mod.initSync({ module: wasmMod });
  const session = new mod.Session();
  const evalChecked = (code, url) => {
    let err;
    try {
      err = session.eval(code, url);
    } catch (trap) {
      throw new Error("MEMORY " + (memory.buffer.byteLength >> 20) + " MiB " + (trap?.stack ?? trap));
    }
    if (err) throw new Error(url + ": " + err);
  };
  const stats = () => {
    const raw = JSON.parse(mod.ks_swap_alloc_stats?.() ?? "{}");
    const out = { memMiB: memory.buffer.byteLength / 1048576 };
    if (session.collections) out.gc = session.collections();
    if ("lifetimePeakLiveBytes" in raw) out.lifetimePeakLiveBytes = raw.lifetimePeakLiveBytes;
    if ("slabPageBytes" in raw) out.slabPageBytes = raw.slabPageBytes;
    return out;
  };
  return { memory, session, evalChecked, stats };
}

function makeStepRunner(rt, state) {
  return (expr, url) => {
    state.stepDone = false;
    state.stepErr = null;
    state.timers = 0;
    const wrapped =
      `globalThis.__stepDone = false; globalThis.__stepErr = null;\n` +
      `function __stepReport() { __print(JSON.stringify({ stepDone: __stepDone, stepErr: __stepErr, timers: typeof __timers !== "undefined" ? __timers.length : 0 })); }\n` +
      `try { var __r = (${expr});\n` +
      `  if (__r && typeof __r.then === "function") {\n` +
      `    __r.then(function(){ __stepDone = true; __stepReport(); }, function(e){ __stepErr = String(e) + "\\n" + (e && e.stack || ""); __stepDone = true; __stepReport(); });\n` +
      `    __stepReport();\n` +
      `  } else { __stepDone = true; __stepReport(); }\n` +
      `} catch (e) { __stepErr = String(e) + "\\n" + (e && e.stack || ""); __stepDone = true; __stepReport(); }`;
    rt.evalChecked(wrapped, url);
    if (state.stepErr) throw new Error(url + ": " + state.stepErr);
    while (state.timers > 0) {
      rt.evalChecked(
        `__tick(); __print(JSON.stringify({ stepDone: __stepDone, stepErr: __stepErr, timers: __timers.length }));`,
        "timers.js",
      );
      if (state.stepErr) throw new Error(url + ": " + state.stepErr);
    }
    if (!state.stepDone) throw new Error(url + ": unfinished promise with no pending timers");
  };
}

function unpackJetStream() {
  const bytes = payload instanceof ArrayBuffer ? new Uint8Array(payload) : new Uint8Array(payload.buffer);
  const data = JSON.parse(gunzipSync(bytes).toString("utf8"));
  const runner = data.scripts.at(-1).text;
  const isWsl = runner.includes("benchmark.buildStdlib()");
  const ctorMatch = /new Benchmark\(([^)]*)\)/.exec(runner);
  const iterMatch = /for\s*\(\s*let\s+i\s*=\s*0\s*;\s*i\s*<\s*(\d+)/.exec(runner);
  return {
    data,
    isWsl,
    ctorArgs: ctorMatch ? ctorMatch[1] : "",
    iterCount: iterMatch ? Number(iterMatch[1]) : 3,
    resetSeed: runner.includes("Math.random.__resetSeed()"),
  };
}

function decodeResources(resources) {
  const decoded = { bytes: new Map(), texts: new Map() };
  for (const path of Object.keys(resources)) {
    decoded.bytes.set(path, Buffer.from(resources[path], "base64"));
    delete resources[path];
  }
  return decoded;
}

function makeJetStreamHost(decoded, state) {
  const { bytes, texts } = decoded;
  const raw = (path) => {
    const value = bytes.get(path);
    if (value === undefined) throw new Error("missing resource " + path);
    return value;
  };
  return {
    print: (line) => {
      try {
        Object.assign(state, JSON.parse(line));
      } catch {
        console.log(line);
      }
    },
    read_text: (path) => {
      let text = texts.get(path);
      if (text === undefined) {
        text = raw(path).toString("utf8");
        texts.set(path, text);
      }
      return text;
    },
    read_bytes: (path) => raw(path),
  };
}

function makePrintHost(onLine) {
  return {
    print: (line) => onLine(line),
    read_text: () => "",
    read_bytes: () => new Uint8Array(),
  };
}

function parseOctaneSource(src) {
  const cut = src.lastIndexOf("BenchmarkSuite.RunSuites(");
  return cut >= 0 ? src.slice(0, cut) : src;
}

const SPLAY_SETUP_FN = `function __zoo_splay_setup_chunk() {
  for (var __k = 0; __k < ${SPLAY_CHUNK_SIZE}; __k++) InsertNewNode();
}`;
const SPLAY_RUN_FN = `function __zoo_splay_run() {
  for (var __i = 0; __i < kSplayTreeModifications; __i++) {
    var __key = InsertNewNode();
    var __g = splayTree.findGreatestLessThan(__key);
    if (__g == null) splayTree.remove(__key);
    else splayTree.remove(__g.key);
  }
}`;

function parseBuiltins(src) {
  const cut = src.indexOf("for (var name of ");
  const prefix = src.slice(0, cut);
  const rest = src.slice(cut);
  const explicit = /for \(var name of (\[[^\]]+\])\)/.exec(rest);
  return { prefix, explicitOps: explicit ? JSON.parse(explicit[1]) : null };
}

function parseSingle(src, kernel) {
  if (kernel === "n_pagedata") {
    const cut = src.indexOf("var best = 1e9");
    return {
      subkind: "pagedata",
      prefix: src.slice(0, cut),
      op: "pagedata",
      body: `for (var __k = 0; __k < 4; __k++) { var __res = (0, eval)(src); if (__res !== window.__STATE__ || __res.items.length !== 6000) throw new Error("bad state"); }`,
    };
  }
  if (kernel === "micro") {
    const cut = src.indexOf("function time(");
    return {
      subkind: "micro",
      prefix: src.slice(0, cut),
      cases: [
        { name: "mapStr(100)", code: "if (mapStr(100) !== 4950) throw new Error('WRONG');" },
        { name: "mapStr(1000)", code: "if (mapStr(1000) !== 499500) throw new Error('WRONG');" },
        { name: "mapInt(100)", code: "if (mapInt(100) !== 4950) throw new Error('WRONG');" },
        { name: "mapInt(1000)", code: "if (mapInt(1000) !== 499500) throw new Error('WRONG');" },
        { name: "setInt(1000)", code: "if (setInt(1000) !== 1000) throw new Error('WRONG');" },
        { name: "mat(100)", code: "if (mat(100) !== 14.5) throw new Error('WRONG');" },
      ],
    };
  }
  const m = /var f = cases\.(\w+)[\s\S]*?f\((\d+)\)/.exec(src);
  const cut = src.indexOf("var f = cases.");
  return {
    subkind: "ncase",
    prefix: src.slice(0, cut),
    op: m[1],
    n: Number(m[2]),
    body: `cases[${JSON.stringify(m[1])}](${Number(m[2])});`,
  };
}

function runWarmup(jsInfo) {
  const savedLog = console.log;
  console.log = () => {};
  let rt;
  try {
    if (meta.kind === "jetstream") {
      const state = {};
      rt = createRuntime(windWarm, makeJetStreamHost(jsInfo.resources, state));
      const step = makeStepRunner(rt, state);
      for (const { url, text } of jsInfo.data.scripts.slice(0, -1)) rt.evalChecked(text, url);
      if (jsInfo.isWsl) {
        rt.evalChecked(`globalThis.__b = new Benchmark(${jsInfo.ctorArgs});`, "init.js");
        step("__b.buildStdlib()", "buildStdlib.js");
        step("__b.run()", "run.js");
      } else {
        rt.evalChecked(`globalThis.__b = new Benchmark(${jsInfo.ctorArgs});`, "init.js");
        step("__b.init?.()", "init.js");
        for (let i = 0; i < jsInfo.iterCount; i++) {
          step("__b.prepareForNextIteration?.()", "prep.js");
          if (jsInfo.resetSeed) rt.evalChecked("Math.random.__resetSeed();", "seed.js");
          step(`__b.runIteration(${i})`, `iter_${i}.js`);
        }
        step(`__b.validate?.(${jsInfo.iterCount})`, "validate.js");
      }
    } else if (meta.kind === "octane") {
      let suiteInfo = null;
      rt = createRuntime(windWarm, makePrintHost((line) => {
        if (line.startsWith("__SUITE__")) suiteInfo = JSON.parse(line.slice(9));
      }));
      rt.evalChecked("var print = __print;", "init.js");
      rt.evalChecked(parseOctaneSource(payload), meta.kernel + ".js");
      rt.evalChecked(
        `__print("__SUITE__" + JSON.stringify(BenchmarkSuite.suites.map(s => ({ name: s.name, ref: s.reference, bms: s.benchmarks.map(bm => ({ name: bm.name, minIter: bm.minIterations })) }))));`,
        "inspect.js",
      );
      const suite = suiteInfo[0];
      rt.evalChecked("BenchmarkSuite.ResetRNG();", "rng.js");
      if (suite.name === "Splay") {
        rt.evalChecked(SPLAY_SETUP_FN + "\n" + SPLAY_RUN_FN, "splay_fns.js");
        rt.evalChecked("splayTree = new SplayTree();", "splay_init.js");
        for (let c = 0; c < SPLAY_SETUP_CHUNKS; c++) {
          rt.evalChecked("__zoo_splay_setup_chunk();", "splay_setup.js");
        }
        for (let i = 0; i < OCTANE_ITERS.Splay; i++) rt.evalChecked("__zoo_splay_run();", "splay_run.js");
        rt.evalChecked("SplayTearDown();", "splay_td.js");
      } else if (suite.name === "Mandreel") {
        rt.evalChecked("setupMandreel();", "mandreel_setup.js");
        for (let it = 0; it < OCTANE_ITERS.Mandreel; it++) rt.evalChecked("runMandreel();", "mandreel_run.js");
        rt.evalChecked("tearDownMandreel();", "mandreel_td.js");
      } else {
        for (let bi = 0; bi < suite.bms.length; bi++) {
          const bm = suite.bms[bi];
          const iters = OCTANE_ITERS[bm.name] ?? bm.minIter ?? 32;
          rt.evalChecked(`globalThis.__bm = BenchmarkSuite.suites[0].benchmarks[${bi}]; __bm.Setup();`, "setup.js");
          rt.evalChecked(`for (var __zoo_i = 0; __zoo_i < ${iters}; __zoo_i++) __bm.run();`, bm.name + ".js");
          rt.evalChecked("__bm.TearDown();", "teardown.js");
        }
      }
    } else if (meta.kind === "builtins") {
      let ops = null;
      rt = createRuntime(windWarm, makePrintHost((line) => {
        if (line.startsWith("__OPS__")) ops = JSON.parse(line.slice(7));
      }));
      const { prefix, explicitOps } = parseBuiltins(payload);
      rt.evalChecked("var print = __print;", "init.js");
      rt.evalChecked(prefix, meta.kernel + ".js");
      if (explicitOps) ops = explicitOps;
      else rt.evalChecked(`__print("__OPS__" + JSON.stringify(Object.keys(cases)));`, "ops.js");
      for (const op of ops) {
        const n = BUILTIN_N[op] ?? 64000;
        try {
          rt.evalChecked(`cases[${JSON.stringify(op)}](${n});`, op + ".js");
        } catch {}
      }
    } else if (meta.kind === "async") {
      const state = {};
      rt = createRuntime(windWarm, makeJetStreamHost(EMPTY_RESOURCES, state));
      const step = makeStepRunner(rt, state);
      const cut = payload.indexOf("(async () => {");
      rt.evalChecked("var print = __print;", "init.js");
      rt.evalChecked(payload.slice(0, cut), "async.js");
      for (const [op, n] of Object.entries(ASYNC_N)) {
        try {
          step(`later[${JSON.stringify(op)}](${n})`, op + ".js");
        } catch {}
      }
    } else if (meta.kind === "n_single") {
      rt = createRuntime(windWarm, makePrintHost(() => {}));
      const info = parseSingle(payload, meta.kernel);
      rt.evalChecked("var print = __print;", "init.js");
      rt.evalChecked(info.prefix, meta.kernel + ".js");
      if (info.subkind === "micro") {
        for (const c of info.cases) rt.evalChecked(c.code, c.name + ".js");
      } else {
        rt.evalChecked(info.body, info.op + ".js");
      }
    } else {
      rt = createRuntime(windWarm, makePrintHost(() => {}));
      rt.evalChecked("var print = __print;", "init.js");
      if (payload.length > 0) rt.evalChecked(payload, meta.kernel + ".js");
    }
  } finally {
    try {
      rt?.session?.free();
    } catch {}
    windWarm.__zoo_release__?.();
    console.log = savedLog;
  }
}

export default {
  async bench(b) {
    const jsInfo = meta.kind === "jetstream" ? unpackJetStream() : null;
    if (jsInfo) jsInfo.resources = decodeResources(jsInfo.data.resources);
    if (meta.warm) {
      runWarmup(jsInfo);
      await new Promise((r) => setTimeout(r, 200));
    }

    if (meta.kind === "jetstream") {
      const state = {};
      const rt = createRuntime(wind, makeJetStreamHost(jsInfo.resources, state));
      const step = makeStepRunner(rt, state);
      const emit = () => {
        console.log("__ZOO_META__" + JSON.stringify({
          kind: "jetstream",
          name: jsInfo.data.name,
          isWsl: jsInfo.isWsl,
          iterCount: jsInfo.iterCount,
          ...rt.stats(),
        }));
      };
      b.run("load", () => {
        for (const { url, text } of jsInfo.data.scripts.slice(0, -1)) rt.evalChecked(text, url);
      }, { ...EXACT_ONE, setup: markTimedStart });
      if (jsInfo.isWsl) {
        b.run("buildStdlib", () => step("__b.buildStdlib()", "buildStdlib.js"), {
          ...EXACT_ONE,
          setup: () => rt.evalChecked(`globalThis.__b = new Benchmark(${jsInfo.ctorArgs});`, "init.js"),
        });
        b.run("run", () => step("__b.run()", "run.js"), { ...EXACT_ONE, teardown: emit });
      } else {
        for (let i = 0; i < jsInfo.iterCount; i++) {
          b.run("iter_" + i, () => step(`__b.runIteration(${i})`, `iter_${i}.js`), {
            ...EXACT_ONE,
            setup: () => {
              if (i === 0) {
                rt.evalChecked(`globalThis.__b = new Benchmark(${jsInfo.ctorArgs});`, "init.js");
                step("__b.init?.()", "init.js");
              }
              step("__b.prepareForNextIteration?.()", "prep.js");
              if (jsInfo.resetSeed) rt.evalChecked("Math.random.__resetSeed();", "seed.js");
            },
            teardown: () => {
              if (i === jsInfo.iterCount - 1) {
                step(`__b.validate?.(${jsInfo.iterCount})`, "validate.js");
                emit();
              }
            },
          });
        }
      }
      return;
    }

    if (meta.kind === "octane") {
      let suiteInfo = null;
      rt_octane: {
        const rt = createRuntime(wind, makePrintHost((line) => {
          if (line.startsWith("__SUITE__")) suiteInfo = JSON.parse(line.slice(9));
          else console.log(line);
        }));
        rt.evalChecked("var print = __print;", "init.js");
        rt.evalChecked(parseOctaneSource(payload), meta.kernel + ".js");
        rt.evalChecked(
          `__print("__SUITE__" + JSON.stringify(BenchmarkSuite.suites.map(s => ({ name: s.name, ref: s.reference, bms: s.benchmarks.map(bm => ({ name: bm.name, minIter: bm.minIterations })) }))));`,
          "inspect.js",
        );
        const suite = suiteInfo[0];
        const emit = () => {
          console.log("__ZOO_META__" + JSON.stringify({ kind: "octane", suite, ...rt.stats() }));
        };
        if (suite.name === "Splay") {
          rt.evalChecked(SPLAY_SETUP_FN + "\n" + SPLAY_RUN_FN, "splay_fns.js");
          let sDone = 0;
          b.run("Splay_setup", () => {
            rt.evalChecked("__zoo_splay_setup_chunk();", "splay_setup.js");
          }, {
            warmup: 0,
            samples: SPLAY_SETUP_CHUNKS,
            batch: 1,
            minTime: 0,
            setup: () => {
              if (sDone++ === 0) {
                rt.evalChecked("BenchmarkSuite.ResetRNG(); splayTree = new SplayTree();", "splay_init.js");
                markTimedStart();
              }
            },
          });
          const iters = OCTANE_ITERS.Splay;
          let rDone = 0;
          b.run("Splay", () => rt.evalChecked("__zoo_splay_run();", "splay_run.js"), {
            warmup: 0,
            samples: iters,
            batch: 1,
            minTime: 0,
            teardown: () => {
              if (++rDone === iters) {
                rt.evalChecked("SplayTearDown();", "splay_td.js");
                emit();
              }
            },
          });
          break rt_octane;
        }
        if (suite.name === "Mandreel") {
          const iters = OCTANE_ITERS.Mandreel;
          let mStarted = 0;
          let mDone = 0;
          let mandreelRms = 0;
          const prevPrint = globalThis.benchHost.print;
          globalThis.benchHost.print = (line) => {
            if (line.startsWith("__RMS__")) mandreelRms = Number(line.slice(7));
            else prevPrint(line);
          };
          b.run("Mandreel", () => rt.evalChecked("runMandreel();", "mandreel_run.js"), {
            warmup: 0,
            samples: iters,
            batch: 1,
            minTime: 0,
            setup: () => {
              if (mStarted++ === 0) {
                rt.evalChecked("BenchmarkSuite.ResetRNG(); setupMandreel();", "mandreel_setup.js");
                markTimedStart();
              }
            },
            teardown: () => {
              if (++mDone === iters) {
                rt.evalChecked('__print("__RMS__" + RMSMandreel()); tearDownMandreel();', "mandreel_td.js");
                console.log("__ZOO_META__" + JSON.stringify({ kind: "octane", suite, mandreelRms, ...rt.stats() }));
              }
            },
          });
          break rt_octane;
        }
        let rngDone = false;
        for (let bi = 0; bi < suite.bms.length; bi++) {
          const bm = suite.bms[bi];
          const iters = OCTANE_ITERS[bm.name] ?? bm.minIter ?? 32;
          let started = 0;
          let finished = 0;
          b.run(bm.name, () => rt.evalChecked(`for (var __zoo_i = 0; __zoo_i < ${iters}; __zoo_i++) __bm.run();`, bm.name + ".js"), {
            ...EXACT_ONE,
            setup: () => {
              if (started++ === 0) {
                if (!rngDone) {
                  rt.evalChecked("BenchmarkSuite.ResetRNG();", "rng.js");
                  rngDone = true;
                }
                rt.evalChecked(`globalThis.__bm = BenchmarkSuite.suites[0].benchmarks[${bi}]; __bm.Setup();`, "setup.js");
                markTimedStart();
              }
            },
            teardown: () => {
              if (++finished === 1) {
                rt.evalChecked("__bm.TearDown();", "teardown.js");
                if (bi === suite.bms.length - 1) emit();
              }
            },
          });
        }
      }
      return;
    }

    if (meta.kind === "builtins") {
      let ops = null;
      const opErrors = {};
      const rt = createRuntime(wind, makePrintHost((line) => {
        if (line.startsWith("__OPS__")) ops = JSON.parse(line.slice(7));
        else if (line.startsWith("__OP_ERR__")) {
          const [op, ...rest] = line.slice(10).split("\t");
          opErrors[op] = rest.join("\t");
        } else console.log(line);
      }));
      const { prefix, explicitOps } = parseBuiltins(payload);
      rt.evalChecked("var print = __print;", "init.js");
      rt.evalChecked(prefix, meta.kernel + ".js");
      if (explicitOps) ops = explicitOps;
      else rt.evalChecked(`__print("__OPS__" + JSON.stringify(Object.keys(cases)));`, "ops.js");
      const samples = ops.length > 1 ? BUILTIN_SAMPLES : NOP_SAMPLES;
      const opN = {};
      for (let oi = 0; oi < ops.length; oi++) {
        const op = ops[oi];
        const n = BUILTIN_N[op] ?? 64000;
        opN[op] = n;
        let done = 0;
        b.run(op, () => {
          rt.evalChecked(
            `try { cases[${JSON.stringify(op)}](${n}); } catch (e) { __print("__OP_ERR__" + ${JSON.stringify(op)} + "\\t" + e); }`,
            op + ".js",
          );
        }, {
          warmup: 0,
          samples,
          batch: 1,
          minTime: 0,
          setup: markTimedStart,
          teardown: () => {
            if (++done === samples && oi === ops.length - 1) {
              console.log("__ZOO_META__" + JSON.stringify({ kind: "builtins", ops, opN, opErrors, ...rt.stats() }));
            }
          },
        });
      }
      return;
    }

    if (meta.kind === "async") {
      const state = {};
      const opErrors = {};
      const rt = createRuntime(wind, makeJetStreamHost(EMPTY_RESOURCES, state));
      const step = makeStepRunner(rt, state);
      const cut = payload.indexOf("(async () => {");
      rt.evalChecked("var print = __print;", "init.js");
      rt.evalChecked(payload.slice(0, cut), "async.js");
      const ops = Object.keys(ASYNC_N);
      for (let oi = 0; oi < ops.length; oi++) {
        const op = ops[oi];
        const n = ASYNC_N[op];
        let done = 0;
        b.run(op, () => {
          try {
            step(`later[${JSON.stringify(op)}](${n})`, op + ".js");
          } catch (e) {
            opErrors[op] = String(e?.message ?? e);
          }
        }, {
          warmup: 0,
          samples: ASYNC_SAMPLES,
          batch: 1,
          minTime: 0,
          setup: markTimedStart,
          teardown: () => {
            if (++done === ASYNC_SAMPLES && oi === ops.length - 1) {
              console.log("__ZOO_META__" + JSON.stringify({ kind: "async", ops, opN: ASYNC_N, opErrors, ...rt.stats() }));
            }
          },
        });
      }
      return;
    }

    if (meta.kind === "n_single") {
      const rt = createRuntime(wind, makePrintHost((line) => console.log(line)));
      const info = parseSingle(payload, meta.kernel);
      rt.evalChecked("var print = __print;", "init.js");
      rt.evalChecked(info.prefix, meta.kernel + ".js");
      if (info.subkind === "micro") {
        for (let ci = 0; ci < info.cases.length; ci++) {
          const c = info.cases[ci];
          let done = 0;
          b.run(c.name, () => rt.evalChecked(c.code, c.name + ".js"), {
            warmup: 0,
            samples: SINGLE_SAMPLES,
            batch: 1,
            minTime: 0,
            setup: markTimedStart,
            teardown: () => {
              if (++done === SINGLE_SAMPLES && ci === info.cases.length - 1) {
                console.log("__ZOO_META__" + JSON.stringify({
                  kind: "micro",
                  cases: info.cases.map((x) => x.name),
                  ...rt.stats(),
                }));
              }
            },
          });
        }
      } else {
        let done = 0;
        b.run(info.op, () => rt.evalChecked(info.body, info.op + ".js"), {
          warmup: 0,
          samples: SINGLE_SAMPLES,
          batch: 1,
          minTime: 0,
          setup: markTimedStart,
          teardown: () => {
            if (++done === SINGLE_SAMPLES) {
              console.log("__ZOO_META__" + JSON.stringify({ kind: "n_single", op: info.op, ...rt.stats() }));
            }
          },
        });
      }
      return;
    }

    const lines = [];
    const rt = createRuntime(wind, makePrintHost((line) => lines.push(line)));
    rt.evalChecked("var print = __print;", "init.js");
    b.run("run", () => {
      if (payload.length > 0) rt.evalChecked(payload, meta.kernel + ".js");
    }, {
      ...EXACT_ONE,
      setup: markTimedStart,
      teardown: () => {
        for (const l of lines) console.log(l);
        console.log("__ZOO_META__" + JSON.stringify({ kind: "raw", ...rt.stats() }));
      },
    });
  },
};
