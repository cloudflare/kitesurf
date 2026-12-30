// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Bazel test of one workload. Both sides of a comparison run on the same executor.

import { spawn, spawnSync } from "node:child_process";
import { mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { cpus, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { pairCountFor } from "./stats.mjs";

const [driver, candidateWasm, memoryWasm, workload, mode = "quick", against = "v8", invocation] =
  process.argv.slice(2);
const root = dirname(resolve(driver));
const candidate = candidateWasm === "-" ? null : dirname(resolve(candidateWasm));
const memoryDirectory = memoryWasm === "-" ? null : dirname(resolve(memoryWasm));
let baseline = "v8";
if (against === "self") baseline = candidate;
else if (against !== "v8") baseline = resolve(import.meta.dirname, "baseline");

function argsFor(engine, { flags = [], mode = "" } = {}) {
  // V8 runs without its JIT, which is how it compares to an interpreter in Wasm.
  const engineFlags = engine === "v8" ? ["--jitless"] : ["--experimental-wasm-exnref"];
  const script = resolve(import.meta.dirname, "run.mjs");
  return [...engineFlags, ...flags, script, root, workload, engine, mode];
}

const counterPath = process.env.WIND_COUNT ? resolve(process.env.WIND_COUNT) : null;
let countDirectory = null;
let countSequence = 0;

function runOnce(engine, options = {}) {
  const args = argsFor(engine, options);
  let command = process.execPath;
  let commandArgs = args;
  let jsonPath = null;
  if (counterPath) {
    if (!countDirectory) {
      countDirectory = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "count-"));
    }
    jsonPath = join(countDirectory, `run-${countSequence++}.json`);
    command = counterPath;
    commandArgs = [jsonPath, process.execPath, ...args];
  }
  const child = spawnSync(command, commandArgs, { encoding: "utf8", maxBuffer: 1 << 28 });
  if (child.error) throw child.error;
  if (child.status !== 0) {
    throw new Error(`${workload} on ${engine}: ${child.signal ?? ""} ${child.stderr.slice(-3000)}`);
  }
  const output = JSON.parse(child.stdout.trim().split("\n").at(-1));
  if (!jsonPath) return { output, instructions: null, reason: "no counter configured" };
  let counted;
  try {
    counted = JSON.parse(readFileSync(jsonPath, "utf8"));
  } catch (error) {
    return { output, instructions: null, reason: `counter output unreadable: ${error.message}` };
  }
  if (!Number.isFinite(counted.instructions)) {
    const reason = counted.unavailable ?? "counter returned no instructions";
    return { output, instructions: null, reason };
  }
  if (counted.running < counted.enabled) {
    const reason = `counter ran ${counted.running} of ${counted.enabled} ns`;
    return { output, instructions: null, reason };
  }
  return { output, instructions: counted.instructions, reason: null };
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

// The pair count is fixed from the discarded warm-up pair, never from the results, so
// the interval has no optional stopping. Baseline runs first in even pairs.
function measure() {
  const environment = { cpu: cpus()[0].model, node: process.version };
  const memory = { baseline: [], candidate: [] };
  const runPair = (index) => {
    let order = ["baseline", "candidate"];
    if (index % 2 !== 0) order = ["candidate", "baseline"];
    const sides = {};
    for (const side of order) {
      let engine = candidate;
      if (side === "baseline") engine = baseline;
      sides[side] = runOnce(engine);
    }
    return [sides.baseline, sides.candidate];
  };
  const quick = mode === "quick";
  let pairCount = 2;
  if (!quick) {
    const [warmBaseline, warmCandidate] = runPair(0);
    pairCount = pairCountFor(warmBaseline.output.wallMs + warmCandidate.output.wallMs, 600000);
  }
  const wallMs = [];
  const cpuMs = [];
  const instructions = [];
  let instructionsReason = null;
  for (let index = 0; index < pairCount; index++) {
    const [before, after] = runPair(index);
    memory.baseline.push(before.output.memoryBytes);
    memory.candidate.push(after.output.memoryBytes);
    wallMs.push([before.output.wallMs, after.output.wallMs]);
    cpuMs.push([before.output.cpuMs, after.output.cpuMs]);
    if (before.instructions !== null && after.instructions !== null) {
      instructions.push([before.instructions, after.instructions]);
    } else if (instructionsReason === null) {
      instructionsReason = before.reason ?? after.reason;
    }
  }
  const sameBuild =
    candidate !== null &&
    baseline !== "v8" &&
    (baseline === candidate ||
      readFileSync(join(candidate, "wind_bench_bg.wasm")).equals(
        readFileSync(join(baseline, "wind_bench_bg.wasm")),
      ));
  const result = {
    name: workload,
    quick,
    pairCount,
    environment,
    wallMs,
    cpuMs,
    memory,
    sameBuild,
  };
  if (instructionsReason === null && instructions.length === pairCount) {
    result.instructions = instructions;
  } else {
    result.instructionsReason = instructionsReason ?? "instructions unavailable";
  }
  if (countDirectory) rmSync(countDirectory, { recursive: true, force: true });
  return result;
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
