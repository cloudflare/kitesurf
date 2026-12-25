// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Bazel test of one workload. Both sides of a comparison run on the same executor.

import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync } from "node:fs";
import { cpus, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { compare } from "../../scripts/hotpath/compare.mjs";

const [driver, candidateWasm, memoryWasm, workload, mode = "quick", against = "v8", invocation] =
  process.argv.slice(2);
const root = dirname(resolve(driver));
const candidate = candidateWasm === "-" ? null : dirname(resolve(candidateWasm));
const memoryDirectory = memoryWasm === "-" ? null : dirname(resolve(memoryWasm));
// V8 runs without its JIT, which is how it compares to an interpreter in Wasm. By default it also
// collects garbage on helper threads, which `cpuMs` does not see. workerd allows it one thread.
const V8_FLAGS = new Map([
  ["v8", ["--jitless"]],
  ["v8-single-gc", ["--jitless", "--single-threaded-gc"]],
]);
const baseline = V8_FLAGS.has(against) ? against : resolve(import.meta.dirname, "baseline");

function argsFor(engine, { flags = [], mode = "" } = {}) {
  const v8Flags = V8_FLAGS.get(engine);
  const engineFlags = v8Flags ?? ["--experimental-wasm-exnref"];
  const script = resolve(import.meta.dirname, "run.mjs");
  return [...engineFlags, ...flags, script, root, workload, v8Flags ? "v8" : engine, mode];
}

function run(engine, options = {}) {
  const child = spawnSync(process.execPath, argsFor(engine, options), {
    encoding: "utf8",
    maxBuffer: 1 << 28,
  });
  if (child.status !== 0) {
    throw new Error(`${workload} on ${engine}: ${child.signal ?? ""} ${child.stderr.slice(-3000)}`);
  }
  return JSON.parse(child.stdout.trim().split("\n").at(-1));
}

function runAsync(engine, options = {}) {
  const args = argsFor(engine, options);
  return new Promise((resolvePromise, reject) => {
    const child = spawn(process.execPath, args, { stdio: ["ignore", "pipe", "pipe"] });
    let stdout = "",
      stderr = "";
    child.stdout.setEncoding("utf8").on("data", (chunk) => (stdout += chunk));
    child.stderr.setEncoding("utf8").on("data", (chunk) => (stderr += chunk));
    child.on("error", reject);
    child.on("close", (status, signal) => {
      if (status !== 0) {
        reject(new Error(`${workload} on ${engine}: ${signal ?? ""} ${stderr.slice(-3000)}`));
        return;
      }
      resolvePromise(JSON.parse(stdout.trim().split("\n").at(-1)));
    });
  });
}

function measure() {
  const memory = { baseline: [], candidate: [] };
  const details = {};
  const environment = { cpu: cpus()[0].model, node: process.version };
  const report = compare((side) => {
    const result = run(side === "baseline" ? baseline : candidate);
    memory[side].push(result.memoryBytes);
    details[side] = { times: result.times, collections: result.collections };
    const nanoseconds = (ms) => ({ median: ms * 1e6 });
    const wallNs = nanoseconds(result.wallMs);
    const row = { name: workload, status: "ok", wallNs, cpuNs: nanoseconds(result.cpuMs) };
    // A group of small operations has one time for each, measured inside the script.
    const operations = Object.entries(result.ops ?? {}).map(([name, median]) => {
      const time = { median };
      return { name: `${workload}: ${name}`, status: "ok", wallNs: time, cpuNs: time };
    });
    return { environment, groups: [{ cases: operations.length ? operations : [row] }] };
  }, mode === "quick");
  return { ...report, memory, details };
}

function memorySummary(hooked, summarize) {
  const { allocations, memoryBytes } = hooked;
  return {
    peakBytes: allocations.peakBytes,
    memoryBytes,
    total: summarize(allocations.total),
    peak: summarize(allocations.peak),
    endLive: summarize(allocations.endLive ?? []),
    reallocs: summarize(allocations.reallocs ?? []),
    shrinkMoves: summarize(allocations.shrinkMoves ?? []),
    smallSites: allocations.smallSites ?? [],
    lifetimeBuckets: allocations.lifetimeBuckets ?? [],
    exact: allocations.exact ?? null,
  };
}

async function profile() {
  const { cpuSamples, summarize } = await import("./profile.mjs");
  const directory = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "cpu-"));
  const flags = ["--cpu-prof", "--cpu-prof-interval=500", "--cpu-prof-dir=" + directory];
  const [candidateRun, hooked] = await Promise.all([
    runAsync(candidate, { flags }),
    runAsync(memoryDirectory, { mode: "--memory" }),
  ]);
  const [file] = readdirSync(directory);
  const cpu = summarize(cpuSamples(JSON.parse(readFileSync(join(directory, file), "utf8"))));
  const { times, cpuMs } = candidateRun;
  const memory = memorySummary(hooked, summarize);
  return { name: workload, times, cpuMs, collections: hooked.collections, cpu, memory };
}

async function memory() {
  const { summarize } = await import("./profile.mjs");
  const hooked = await runAsync(memoryDirectory, { mode: "--memory" });
  const summary = memorySummary(hooked, summarize);
  return { name: workload, collections: hooked.collections, cpu: null, memory: summary };
}

const result =
  mode === "profile" ? await profile() : mode === "memory" ? await memory() : measure();
console.log(`WIND_RESULT:${invocation}:${JSON.stringify(result)}`);
