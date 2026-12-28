// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `measure.mjs JOBS.json` runs in Linux under QEMU with the plugin `blocks.c`. It loads each
// script, calls its `run()` until that no longer gets faster, and has the plugin trace a few more
// calls. JOBS holds the `side`, "v8" or "gale", the `engine` file for Gale, and the `scripts`.

import fs from "node:fs";
import v8 from "node:v8";
import vm from "node:vm";

import { buildOf, Engine, load } from "../../lib/engine.mjs";

// The plugin counts between closing these two files, which do not exist.
const BEGIN_MARK = 987654;
const END_MARK = 987655;

const TRACES = 3;
const MIN_MS = 500;
const MAX_MS = 20_000;
const FEWER_CALLS = 60;
const MAX_WAIT_MS = 5000;
const RESULT = "JSON.stringify(run())";

const pause = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
const median = (list) => [...list].sort((a, b) => a - b)[list.length >> 1];

function signal(mark) {
  try {
    fs.closeSync(mark);
  } catch {
    // The file never exists.
  }
}

// ---- V8 ----

// The page's own functions that a script can reach by name, without `run` when it has no code.
const PAGE_FUNCTIONS = `Object.getOwnPropertyNames(globalThis).flatMap((name) => {
  try {
    const value = globalThis[name];
    const text = typeof value === "function" ? Function.prototype.toString.call(value) : "";
    const own = /^(async )?function/.test(text) && !text.includes("[native code]");
    return own && value !== globalThis.__side_interpreted ? [value] : [];
  } catch {
    return [];
  }
})`;

class V8Page {
  constructor({ key, source, compileRun }) {
    this.context = vm.createContext(vm.constants.DONT_CONTEXTIFY);
    this.context.__side_signal = signal;
    vm.runInContext(source, this.context, { filename: key });
    if (!compileRun) {
      this.#evalWithNatives(
        "%NeverOptimizeFunction(run); globalThis.__side_interpreted = run; void 0",
      );
    }
    this.traced = this.#eval(`(function () {
      __side_signal(${BEGIN_MARK});
      try { var result = run(); } finally { __side_signal(${END_MARK}); }
      return JSON.stringify(result);
    })`);
  }

  #eval(source) {
    return vm.runInContext(source, this.context);
  }

  #evalWithNatives(source) {
    v8.setFlagsFromString("--allow-natives-syntax");
    try {
      return this.#eval(source);
    } finally {
      v8.setFlagsFromString("--no-allow-natives-syntax");
    }
  }

  /** @returns {string} */
  run() {
    return this.#eval(RESULT);
  }

  /** @returns {string} */
  trace() {
    return this.traced();
  }

  // V8 waits for 500 calls after a function last learned something new. What still waits when the
  // page has become steady needs fewer. Then V8 compiles again what it left with a wrong guess.

  /** @returns {void} */
  settle() {
    const until = performance.now() + MAX_WAIT_MS;
    v8.setFlagsFromString(`--minimum-invocations-after-ic-update=${FEWER_CALLS}`);
    for (let i = 0; i < 2 * FEWER_CALLS && performance.now() < until; i++) this.run();
    v8.setFlagsFromString("--minimum-invocations-after-ic-update=500");
    this.#evalWithNatives(`for (const f of ${PAGE_FUNCTIONS}) %PrepareFunctionForOptimization(f)`);
    this.run();
    this.#evalWithNatives(`for (const f of ${PAGE_FUNCTIONS}) %OptimizeFunctionOnNextCall(f)`);
  }

  /** @returns {any} */
  about() {
    return {};
  }
}

// ---- Gale ----

let engineModule;
let engineBuild;

class GalePage {
  constructor({ source, code }, engineFile) {
    if (!engineModule) {
      const bytes = fs.readFileSync(engineFile);
      engineModule = new WebAssembly.Module(bytes);
      engineBuild = buildOf(bytes);
    }
    // The page asks its host twice for each trace.
    let asked = 0;
    const host = {
      host_call: () => {
        signal(asked++ % 2 ? END_MARK : BEGIN_MARK);
        return 0;
      },
    };
    // What only the start needs gets quick code. From then on, the first call of a function
    // compiles it with TurboFan, so all of the page's functions have their final code.
    v8.setFlagsFromString("--liftoff");
    this.engine = new Engine(engineModule, host, engineBuild);
    this.engine.page();
    const [wasm, link] = [".wasm", ".link"].map((ending) => fs.readFileSync(code + ending));
    this.engine.realm({ code: load({ build: engineBuild, wasm, link }) });
    this.engine.x.js_budget?.();
    if (this.engine.refused) throw new Error(this.engine.refused);
    v8.setFlagsFromString("--no-liftoff");
    this.engine.eval(`${source}\nvoid 0;`);
    this.engine.eval(`var __side_host = __dom.dom_host;
      function __side_trace() {
        __side_host("begin", "");
        try { var result = run(); } finally { __side_host("end", ""); }
        return JSON.stringify(result);
      }
      void 0;`);
  }

  /** @returns {string} */
  run() {
    return this.engine.eval(RESULT);
  }

  /** @returns {string} */
  trace() {
    return this.engine.eval("__side_trace()");
  }

  /** @returns {any} */
  about() {
    return {
      stats: this.engine.stats().split("\n").slice(0, 14),
      collections: this.engine.x.js_gc_count?.() ?? 0,
    };
  }
}

// ---- both ----

// Few calls are too few whatever they take, and more are needed the shorter they are.
const hasRunEnough = (runs, last, passed) =>
  runs >= 8 && (runs >= 40 || last >= 100) && (runs >= 150 || last >= 10) && passed >= MIN_MS;

/** Calls `run()` until the last four calls were not faster than the four before. */
async function warmUp(page) {
  const began = performance.now();
  const times = [];
  for (;;) {
    const start = performance.now();
    page.run();
    const now = performance.now();
    times.push(now - start);
    if (times.length % 8 === 0) await pause(1);
    if (now - began > MAX_MS) return;
    if (!hasRunEnough(times.length, times.at(-1), now - began)) continue;
    if (median(times.slice(-4)) > 0.95 * median(times.slice(-8, -4))) return;
  }
}

let traces = 0;

async function measure(script, side, engine) {
  fs.mkdirSync(script.folder, { recursive: true });
  process.chdir(script.folder);
  const page = side === "gale" ? new GalePage(script, engine) : new V8Page(script);
  await pause(1);
  const first = page.run();
  await warmUp(page);
  if (page.settle) {
    page.settle();
    for (let i = 0; i < 4; i++) page.run();
  }
  // Code that V8 compiles in the background needs time to arrive.
  for (let i = 0; i < 3; i++) {
    await pause(60);
    page.run();
  }
  const collections = page.about().collections ?? 0;
  const traced = [];
  let last;
  for (let i = 0; i < TRACES; i++) {
    traced.push(traces++);
    last = page.trace();
    await pause(20);
    page.run();
    page.run();
  }
  const about = page.about();
  const { v8: version } = process.versions;
  return {
    version,
    first,
    last,
    traced,
    ...about,
    collections: (about.collections ?? 0) - collections,
  };
}

const jobs = process.argv[2];
const { side, engine, scripts } = JSON.parse(fs.readFileSync(jobs, "utf8"));
const answers = [];
for (const script of scripts) {
  try {
    answers.push({ key: script.key, ...(await measure(script, side, engine)) });
  } catch (error) {
    answers.push({ key: script.key, error: String(error.stack ?? error).slice(0, 600) });
  }
}
fs.writeFileSync(`${jobs}.answers`, JSON.stringify(answers));
process.exit(0);
