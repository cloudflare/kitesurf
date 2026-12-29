// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node packages/wind/bench/workerd/bench.mjs [suite | suite-name ...] [--warm] [--native [--v8]]
//   [--pairs n] [--all (ignores names)] [--save-baseline] [--json file] [--bazel flag].

import { spawn, spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { parseArgs } from "node:util";
import { compare, median, total } from "./rows.mjs";

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    warm: { type: "boolean" },
    native: { type: "boolean" },
    v8: { type: "boolean" },
    pairs: { type: "string", default: "24" },
    all: { type: "boolean" },
    "save-baseline": { type: "boolean" },
    json: { type: "string" },
    bazel: { type: "string", multiple: true, default: [] },
  },
});
if (values.native && values.warm) {
  console.error("--warm does not apply to --native (native builds have no compiler to warm up)");
  process.exit(1);
}
if (values.v8 && !values.native) {
  console.error("--v8 only applies to --native");
  process.exit(1);
}
if (values.v8 && values["save-baseline"]) {
  console.error("--v8 cannot be combined with --save-baseline");
  process.exit(1);
}
const root = resolve(import.meta.dirname, "../../../..");
const config = ["--config=bazelflare", ...values.bazel];

if (values["save-baseline"]) {
  const target = values.native
    ? "//packages/wind/bench:wind_bench_native"
    : "//packages/wind/bench:pkg";
  const args = ["build", ...config, "--remote_download_outputs=toplevel", target];
  if (spawnSync("bazel", args, { cwd: root, stdio: "inherit" }).status !== 0) process.exit(1);
  if (values.native) {
    const directory = resolve(import.meta.dirname, "../native/baseline");
    mkdirSync(directory, { recursive: true });
    const dest = join(directory, "wind_bench_native");
    writeFileSync(
      dest,
      readFileSync(join(root, "bazel-bin/packages/wind/bench/wind_bench_native")),
    );
    chmodSync(dest, 0o755);
  } else {
    const directory = join(import.meta.dirname, "baseline");
    mkdirSync(directory, { recursive: true });
    for (const file of ["wind_bench.js", "wind_bench_bg.wasm"]) {
      const built = readFileSync(join(root, "bazel-bin/packages/wind/bench/pkg", file));
      writeFileSync(join(directory, file), built);
    }
  }
  console.log("Saved this build as the baseline");
  process.exit(0);
}

async function measure(targets) {
  const pkg = values.native ? "//packages/wind/bench/native:" : "//packages/wind/bench/workerd:";
  const args = [
    "test",
    ...config,
    "--keep_going",
    "--nocache_test_results",
    "--test_output=all",
    "--runs_per_test=" + values.pairs,
    ...(values.native
      ? values.v8
        ? ["--test_arg=v8"]
        : []
      : ["--test_arg=" + (values.warm ? "warm" : "cold")]),
    ...targets.map((target) => pkg + target),
  ];
  const child = spawn("bazel", args, { cwd: root, stdio: ["ignore", "pipe", "inherit"] });
  const closed = new Promise((done) => child.on("close", done));
  const results = [];
  for await (const line of createInterface({ input: child.stdout })) {
    if (line.startsWith("WIND_BENCH:")) results.push(JSON.parse(line.slice("WIND_BENCH:".length)));
    else if (/^Error: |FAILED|TIMEOUT/.test(line)) console.error(line.slice(0, 300));
  }
  return { results, status: await closed };
}

const number = (value) => (value >= 1e7 ? (value / 1e6).toFixed(0) + " ms" : value.toFixed(0));
const percent = (change) => `${change >= 0 ? "+" : ""}${(change * 100).toFixed(1)}%`;
const mib = (bytes) => (bytes / 1048576).toFixed(1);

function printSuite(kind, comparison, labels) {
  const unit = kind === "octane" ? "score, higher is better" : "time, lower is better";
  console.log(`\n${kind} (${unit}); + is faster`);
  if (labels) {
    const header = [labels[0].padStart(10), labels[1].padStart(10), "change".padStart(8)].join(" ");
    console.log("".padEnd(36) + header);
  }
  const line = (name, row, end) => {
    const before = row.before === undefined ? "" : number(row.before);
    const change = row.change === undefined ? "" : percent(row.change);
    const columns = [before.padStart(10), number(row.after).padStart(10), change.padStart(8), end];
    console.log(name.padEnd(36) + columns.join(" ").trimEnd());
  };
  for (const row of comparison.toSorted((a, b) => (b.change ?? 0) - (a.change ?? 0))) {
    line(row.name, row, row.pairs ? `${row.wins}/${row.pairs} ${row.verdict}` : "");
  }
  line("geometric mean", total(comparison), "");
}

function printMemory(results) {
  const hasNative = results.some((run) => run.candidate.memory.peakRssBytes !== undefined);
  const hasWasm = results.some((run) => run.candidate.memory.wasmBytes !== undefined);
  if (!hasNative && !hasWasm) return;
  const hasV8 = results.some((run) => run.v8);
  const header = hasNative
    ? hasV8
      ? "\nPeak resident memory (VmHWM) of Wind, in MiB (V8 omitted: includes Node)"
      : "\nPeak resident memory (VmHWM), in MiB"
    : "\nWasm memory, and live bytes at the peak, in MiB";
  console.log(header);
  const workloads = Map.groupBy(results, ({ kind, name }) => `${kind}-${name}`);
  for (const [name, runs] of [...workloads].sort()) {
    const middle = (side, key) => mib(median(runs.map((run) => run[side].memory[key] ?? 0)));
    const column = (key) => {
      const sides = ["baseline", "candidate"].filter(
        (side) => runs[0][side] && runs.some((run) => run[side].memory[key] !== undefined),
      );
      return sides.map((side) => middle(side, key)).join(" -> ");
    };
    const columns = hasNative
      ? [column("peakRssBytes")]
      : [column("wasmBytes"), column("peakLiveBytes")];
    console.log(`${name.padEnd(36)} ${columns.map((value) => value.padStart(16)).join(" ")}`);
  }
}

const suites = ["octane", "jetstream", "operations"];
const { results, status } = await measure(positionals.length && !values.all ? positionals : suites);
if (values.json) writeFileSync(values.json, JSON.stringify(results));
const v8Versions = [...new Set(results.map(({ v8 }) => v8).filter(Boolean))];
const labels = values.v8 || v8Versions.length ? ["v8", "wind"] : null;
for (const kind of suites) {
  const part = results.filter((result) => result.kind === kind);
  if (part.length) printSuite(kind, compare(part), labels);
}
if (results.length) printMemory(results);
if (v8Versions.length) console.log(`\nv8 (--jitless): ${v8Versions.join(", ")}`);
const machines = Object.entries(Object.groupBy(results, ({ cpu }) => cpu));
console.log("\nmachines: " + machines.map(([cpu, runs]) => `${runs.length}x ${cpu}`).join(", "));
const missingSide =
  values.v8 &&
  (results.length === 0 || results.some((run) => !run.baseline || !run.candidate || !run.v8));
if (missingSide) console.error("\nError: missing V8 or Wind side in benchmark results");
if (status !== 0) {
  console.error(`\nError: bazel test exited with status ${status}; results may be incomplete.`);
}
process.exitCode = status || (missingSide ? 1 : 0);
