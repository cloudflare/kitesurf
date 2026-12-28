// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// One visit to a workload in a thread of its own, like a page isolate. Loaded as a worker.

import fs from "node:fs";
import vm from "node:vm";
import { isMainThread, parentPort, Worker, workerData } from "node:worker_threads";

import { enginePath, read } from "./files.mjs";
import { mustBeOffline } from "./offline.mjs";
import { Page } from "./page.mjs";
import { Sampler } from "./split.mjs";
import { fetcherFor, find } from "./workloads.mjs";

// Timers for the next moments belong to a step, but the time spent waiting for them does not.
const SETTLE_MS = { load: 700, step: 400 };
const SNAPSHOT = read("lib/snapshot.js");

/** @returns {WebAssembly.Module} */
export const engineModule = (path = enginePath()) => new WebAssembly.Module(fs.readFileSync(path));

// `options`: `workload`, `visit` ("learn" or "run"), `kind` ("wind" or "v8"), `module`, and for
// Wind `build`, `learn`, `code` and `stress`. `sample` splits the time, `virtual` replaces the
// clock, `until` names the moment of the workload to stop at, and `snapshot` adds the document to
// the checks.

/** Resolves to times, checks and, when learning, the record. @returns {Promise<any>} */
export async function visit(options) {
  if (find(options.workload).recording) await mustBeOffline();
  return new Promise((resolve, reject) => {
    const worker = new Worker(new URL(import.meta.url), {
      workerData: { visit: options },
      resourceLimits: { stackSizeMb: 32, maxOldGenerationSizeMb: 4096 },
    });
    worker.on("message", resolve);
    worker.on("error", reject);
  });
}

async function run(options) {
  const {
    workload: name,
    visit: which,
    kind,
    module,
    build,
    learn,
    code,
    stress,
    files,
    snapshot,
    virtual,
  } = options;
  const time = performance.now.bind(performance);
  const workload = find(name);
  const { url, fetcher, missing } = fetcherFor(workload);
  const env = {
    base: read("env/base.js"),
    dom: read(kind === "v8" ? "env/v8.js" : "env/wind.js"),
    page: read("env/page.js"),
  };
  const html = (await fetcher(url)).text;
  const rejected = [];
  if (kind === "v8") {
    // A rejected promise of the page is not an error of this program.
    process.on("unhandledRejection", (reason) => rejected.push(String(reason?.stack ?? reason)));
    // Page scripts share this global object in V8, so take away the way into Node.
    for (const key of ["process", "global"]) {
      Object.defineProperty(globalThis, key, {
        value: undefined,
        configurable: true,
        writable: true,
      });
    }
  }
  const sampler = options.sample ? new Sampler() : null;
  const splits = {};
  sampler?.start();
  const start = time();
  const page = new Page({
    kind,
    module,
    build,
    env,
    url,
    fetcher,
    learn,
    code,
    stress,
    files,
    virtual,
    until: options.until ? workload.ready[options.until] : undefined,
    run: (file, source) => new vm.Script(source, { filename: file }).runInThisContext(),
  });
  await page.load(html);
  await page.settle(SETTLE_MS.load);
  const times = { load: time() - start - page.idle };
  // Wasm memory never shrinks, so this is the most that the page needed so far.
  const loadMemory = page.engine.x.memory.buffer.byteLength;
  if (sampler) splits.load = sampler.stop();
  const checks = {};
  // Only checks look at the document: learning would record this, and it leaves garbage behind.
  const see = (step, value = "") => {
    checks[step] = snapshot ? `${page.call(SNAPSHOT)}\n${value}` : value;
  };
  if (options.until && !page.reached) throw new Error(`${name} never got to ${options.until}`);
  see("load");
  for (const [step, source] of options.until ? [] : workload.visits[which]) {
    sampler?.start();
    const from = time() - page.idle;
    const value = page.call(source);
    await page.settle(SETTLE_MS.step);
    times[step] = time() - page.idle - from;
    if (sampler) splits[step] = sampler.stop();
    see(step, value);
  }
  const { engine } = page;
  const result = {
    times,
    checks,
    marks: page.marks,
    errors: page.errors,
    rejected,
    log: page.log,
    missing,
    memory: engine.x.memory.buffer.byteLength,
    loadMemory,
    lazy: kind === "wind" ? engine.lazyStats() : undefined,
    filesMs: engine.filesMs,
    collections: kind === "wind" ? engine.x.js_gc_count() : 0,
  };
  if (sampler) result.splits = splits;
  if (code)
    Object.assign(result, {
      linkMs: engine.linkMs,
      refused: engine.refused,
      stats: engine.stats(),
    });
  if (files) {
    engine.x.stored_stats();
    result.stored = engine.reply();
  }
  if (learn || options.record) {
    const record = { ...engine.record(), scripts: [...page.scripts] };
    Object.assign(result, { stats: engine.stats(), record });
  }
  return result;
}

if (!isMainThread && workerData?.visit) parentPort.postMessage(await run(workerData.visit));
