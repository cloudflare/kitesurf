// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node run.mjs <jetstream> <workload> <v8 | package directory>: one workload in a fresh process.
// Prints one line of JSON. With --memory it reports which functions allocated the memory.

import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { pathToFileURL } from "node:url";
import { setImmediate } from "node:timers/promises";
import vm from "node:vm";
import { allocationSampler } from "./memory.mjs";
import { micro, plan, readResource } from "./plan.mjs";

const [root, name, engine, mode] = process.argv.slice(2);
const scripts = name.startsWith("micro-")
  ? micro(name, process.env.WIND_BENCH_OP)
  : plan(root).get(name);
if (!scripts) throw new Error("unknown workload: " + name);

let result = {};
const host = {
  print: (line) => void (result = { ...result, ...JSON.parse(line) }),
  read_text: (path) => readResource(path).toString(),
  read_bytes: (path) => readResource(path),
};

function v8() {
  const context = vm.createContext(vm.constants.DONT_CONTEXTIFY);
  context.__print = host.print;
  context.__now = () => performance.now();
  context.__readText = host.read_text;
  context.__readBytes = (path) => host.read_bytes(path).toString("latin1");
  return {
    eval: (source, filename) => void vm.runInContext(source, context, { filename }),
    finish: () => ({}),
  };
}

async function wind(directory) {
  globalThis.benchHost = host;
  const sampler = mode === "--memory" ? allocationSampler() : undefined;
  const { Instance } = WebAssembly;
  if (sampler) {
    WebAssembly.Instance = function (module, imports) {
      return new Instance(module, { ...imports, wmprof: sampler.imports });
    };
  }
  const glue = await import(pathToFileURL(resolve(directory, "wind_bench.js")).href);
  const module = new WebAssembly.Module(readFileSync(resolve(directory, "wind_bench_bg.wasm")));
  const { memory } = glue.initSync({ module });
  WebAssembly.Instance = Instance;
  const session = new glue.Session();
  return {
    eval: (source, url) => session.eval(source, url),
    finish: () => ({
      memoryBytes: memory.buffer.byteLength,
      collections: session.collections(),
      allocations: sampler?.report(),
    }),
  };
}

const target = engine === "v8" ? v8() : await wind(engine);
const sources = scripts.map(({ url, source }) => ({ url, text: source() }));
const cpu = process.threadCpuUsage();
const start = performance.now();
async function evaluate(text, url) {
  const error = target.eval(text, url);
  if (error) throw new Error(`${name}: ${url}: ${error}`);
  await setImmediate();
}
for (const { url, text } of sources) await evaluate(text, url);
do await evaluate("__tick()", "timers.js");
while (result.timers > 0);
const wallMs = performance.now() - start;
const { user, system } = process.threadCpuUsage(cpu);
if (result.error || !result.times) throw new Error(`${name}: ${result.error ?? "no result"}`);
const { times, ops } = result;
console.log(
  JSON.stringify({ times, ops, wallMs, cpuMs: (user + system) / 1000, ...target.finish() }),
);
