// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Bazel test of one workload. Both sides of a comparison run on the same executor.

import { spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync } from "node:fs";
import { cpus, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { compare } from "../../scripts/hotpath/compare.mjs";
import { cpuSamples, summarize } from "./profile.mjs";

const [driver, candidateWasm, memoryWasm, workload, mode = "quick", against = "v8", invocation] =
  process.argv.slice(2);
const root = dirname(resolve(driver));
const candidate = dirname(resolve(candidateWasm));
const baseline = against === "v8" ? "v8" : resolve(import.meta.dirname, "baseline");

function run(engine, { flags = [], mode = "" } = {}) {
  // V8 runs without its JIT, which is how it compares to an interpreter in Wasm.
  const engineFlags = engine === "v8" ? ["--jitless"] : ["--experimental-wasm-exnref"];
  const script = resolve(import.meta.dirname, "run.mjs");
  const args = [...engineFlags, ...flags, script, root, workload, engine, mode];
  const child = spawnSync(process.execPath, args, { encoding: "utf8", maxBuffer: 1 << 28 });
  if (child.status !== 0) {
    throw new Error(`${workload} on ${engine}: ${child.signal ?? ""} ${child.stderr.slice(-3000)}`);
  }
  return JSON.parse(child.stdout.trim().split("\n").at(-1));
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
    return { environment, groups: [{ cases: [row] }] };
  }, mode === "quick");
  return { ...report, memory, details };
}

function profile() {
  const directory = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "cpu-"));
  const flags = ["--cpu-prof", "--cpu-prof-interval=500", "--cpu-prof-dir=" + directory];
  const { times, cpuMs } = run(candidate, { flags });
  const [file] = readdirSync(directory);
  const cpu = summarize(cpuSamples(JSON.parse(readFileSync(join(directory, file), "utf8"))));
  const hooked = run(dirname(resolve(memoryWasm)), { mode: "--memory" });
  const { allocations, collections, memoryBytes } = hooked;
  const memory = {
    peakBytes: allocations.peakBytes,
    memoryBytes,
    total: summarize(allocations.total),
    peak: summarize(allocations.peak),
  };
  return { name: workload, times, cpuMs, collections, cpu, memory };
}

const result = mode === "profile" ? profile() : measure();
console.log(`WIND_RESULT:${invocation}:${JSON.stringify(result)}`);
