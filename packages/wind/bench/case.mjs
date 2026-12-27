// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Bazel test of one workload. Machines differ more than two builds of the engine do,
// so every run of it measures both builds on the same one.

import { spawnSync } from "node:child_process";
import { copyFileSync, existsSync, mkdtempSync, readFileSync, writeFileSync } from "node:fs";
import { cpus, tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { plan, readResource } from "../../wind-bench/plan.mjs";
import { rows } from "./rows.mjs";

const [workerdPath, wasmPath, sourcePath, kind, name, files, mode = "cold"] = process.argv.slice(2);
const workerd = resolve(workerdPath);
const root = dirname(resolve(sourcePath));
const candidate = dirname(resolve(wasmPath));
const baseline = join(import.meta.dirname, "baseline");

function readWorkload() {
  if (kind !== "jetstream") {
    const list = files.split(",");
    const scripts = list.map((url) => ({ url, text: readFileSync(join(root, url), "utf8") }));
    return { scripts, resources: {} };
  }
  const scripts = plan(root).get(name);
  const { benchmark } = scripts.pop();
  const paths = Object.values(benchmark.preload ?? {}).map((file) => resolve(root, file));
  return {
    benchmark,
    scripts: scripts.map(({ url, source }) => ({ url, text: source() })),
    resources: Object.fromEntries(
      paths.map((path) => [path, readResource(path).toString("base64")]),
    ),
  };
}

// The glue keeps its instance in variables, so the run before the timed one needs glue of
// its own, and has to let go of the instance for its memory to be freed.
const RELEASE = `
export function release() {
  wasm = wasmInstance = wasmModule = undefined;
  cachedDataViewMemory0 = cachedUint8ArrayMemory0 = null;
}
`;

// Bounds are checked in code, as in every host where V8 cannot use its trap handler. With
// the handler these checks cost nothing, and the times would look better than they are.
const CONFIG = `using Workerd = import "/workerd/workerd.capnp";
const config :Workerd.Config = (
  services = [(name = "main", worker = .worker)],
  v8Flags = ["--wasm-enforce-bounds-checks"],
);
const worker :Workerd.Worker = (
  modules = [
    (name = "worker.mjs", esModule = embed "worker.mjs"),
    (name = "steps.mjs", esModule = embed "steps.mjs"),
    (name = "engine.js", esModule = embed "engine.js"),
    (name = "first-engine.js", esModule = embed "first-engine.js"),
    (name = "engine.wasm", wasm = embed "engine.wasm"),
    (name = "workload.json", text = embed "workload.json"),
  ],
  compatibilityDate = "2026-12-17",
  limits = (memoryMb = 0),
);
`;

function measure(engine, workload) {
  const directory = mkdtempSync(join(process.env.TEST_TMPDIR ?? tmpdir(), "wind-"));
  const write = (file, text) => writeFileSync(join(directory, file), text);
  for (const file of ["worker.mjs", "steps.mjs"]) {
    copyFileSync(join(import.meta.dirname, file), join(directory, file));
  }
  const glue = readFileSync(join(engine, "wind_bench.js"), "utf8");
  copyFileSync(join(engine, "wind_bench_bg.wasm"), join(directory, "engine.wasm"));
  write("engine.js", glue);
  write("first-engine.js", glue + RELEASE);
  write("workload.json", JSON.stringify({ ...workload, kind, name, warm: mode === "warm" }));
  write("bench.capnp", CONFIG);
  const output = join(directory, "result.json");
  const args = ["bench", "--no-startup", "--format", "json", "--output", output];
  const child = spawnSync(workerd, [...args, join(directory, "bench.capnp")], {
    encoding: "utf8",
    maxBuffer: 1 << 28,
  });
  const cases = existsSync(output) ? JSON.parse(readFileSync(output, "utf8")).groups[0].cases : [];
  const failed = cases.find((entry) => entry.status !== "ok");
  const report = child.stdout.split("\n").find((line) => line.startsWith("WIND_WORKLOAD:"));
  if (failed || !report) {
    const reason = failed ? `${failed.name}: ${failed.error}` : child.stderr.slice(-3000);
    throw new Error(`${kind} ${name}: ${reason}`);
  }
  const samples = new Map(cases.map((entry) => [entry.name, entry.wallNs.samples]));
  return rows({ kind, name, samples, ...JSON.parse(report.slice("WIND_WORKLOAD:".length)) });
}

const workload = readWorkload();
const engines = [["candidate", candidate]];
if (existsSync(join(baseline, "wind_bench_bg.wasm"))) engines.unshift(["baseline", baseline]);
// The second engine finds a warmer machine, which would count as a gain for it. So the
// order changes with every run.
if (Number(process.env.TEST_RUN_NUMBER ?? 1) % 2 === 0) engines.reverse();
const sides = Object.fromEntries(engines.map(([side, path]) => [side, measure(path, workload)]));
const result = { kind, name, mode, cpu: cpus()[0].model, ...sides };
console.log("WIND_BENCH:" + JSON.stringify(result));
