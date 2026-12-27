// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runs one workload inside `workerd bench`. The command takes the time of every step from
// outside, in nanoseconds, so nothing here reads a clock.

import * as engine from "./engine.js";
import * as firstEngine from "./first-engine.js";
import module from "./engine.wasm";
import text from "./workload.json";
import { STEPS } from "./steps.mjs";

const workload = JSON.parse(text);

function start(glue) {
  const reports = {};
  const read = (path) => {
    if (!(path in workload.resources)) throw new Error("missing file " + path);
    return Uint8Array.from(atob(workload.resources[path]), (char) => char.charCodeAt(0));
  };
  globalThis.benchHost = {
    print: (line) => Object.assign(reports, JSON.parse(line)),
    read_text: (path) => new TextDecoder().decode(read(path)),
    read_bytes: read,
  };
  const { memory } = glue.initSync({ module });
  const session = new glue.Session();
  function run(source, url = "bench.js") {
    const error = session.eval(source, url);
    if (error) throw new Error(`${url}: ${error}`);
  }
  // A step ends with its promises. They may wait for timers of the workload, which never
  // fire by themselves here.
  function finish(expression) {
    Object.assign(reports, { done: false, error: null });
    run(`(function () {
      const report = (error) => __print(JSON.stringify({ done: true, error }));
      const fail = (error) => report(String(error) + "\\n" + (error && error.stack));
      try {
        const result = ${expression};
        if (result && result.then) result.then(() => report(null), fail);
        else report(null);
      } catch (error) { fail(error); }
    })()`);
    for (;;) {
      run(
        '__print(JSON.stringify({ timers: typeof __timers === "undefined" ? 0 : __timers.length }))',
      );
      if (reports.timers === 0) break;
      run("__tick()");
    }
    if (reports.error || !reports.done) throw new Error(reports.error ?? "a promise never settled");
  }
  function memoryStats() {
    const { lifetimePeakLiveBytes } = JSON.parse(glue.ks_swap_alloc_stats?.() ?? "{}");
    const collections = session.collections();
    return {
      wasmBytes: memory.buffer.byteLength,
      peakLiveBytes: lifetimePeakLiveBytes,
      collections,
    };
  }
  return { run, finish, reports, memoryStats, session };
}

// Isolates of one process share compiled code, so most sessions find code that V8 has optimized.
// A first run in another instance creates that state; its memory is freed before the timed run.
async function warmUp() {
  const vm = start(firstEngine);
  for (const step of STEPS[workload.kind](vm, workload)) {
    step.setup?.();
    for (let i = 0; i < (step.warmSamples ?? step.samples); i++) step.run();
    step.teardown?.();
  }
  vm.session.free();
  firstEngine.release();
  await new Promise((resolve) => setTimeout(resolve, 200));
}

export default {
  /** @param {{run: Function}} bench
   * @returns {Promise<void>} */
  async bench(bench) {
    if (workload.warm) await warmUp();
    const vm = start(engine);
    const steps = STEPS[workload.kind](vm, workload);
    for (const step of steps) {
      let started = 0;
      let finished = 0;
      bench.run(step.name, step.run, {
        warmup: 0,
        batch: 1,
        minTime: 0,
        samples: step.samples,
        setup: () => {
          if (started++ === 0) step.setup?.();
        },
        teardown: () => {
          if (++finished < step.samples) return;
          step.teardown?.();
          if (step !== steps.at(-1)) return;
          const { reports } = vm;
          console.log("WIND_WORKLOAD:" + JSON.stringify({ ...vm.memoryStats(), reports }));
        },
      });
    }
  },
};
