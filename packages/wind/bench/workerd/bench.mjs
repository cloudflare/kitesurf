// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node packages/wind/bench/workerd/bench.mjs [suite | suite-name ...] [--warm] [--pairs n] [--all]
//   [--save-baseline] [--json file] [--bazel flag]. README.md explains the suites and the rule.

import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { createInterface } from "node:readline";
import { parseArgs } from "node:util";
import { compare, median, total } from "./rows.mjs";

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    warm: { type: "boolean" },
    pairs: { type: "string", default: "24" },
    all: { type: "boolean" },
    "save-baseline": { type: "boolean" },
    json: { type: "string" },
    bazel: { type: "string", multiple: true, default: [] },
  },
});
const root = resolve(import.meta.dirname, "../../../..");
const config = ["--config=bazelflare", ...values.bazel];

if (values["save-baseline"]) {
  const args = [
    "build",
    ...config,
    "--remote_download_outputs=toplevel",
    "//packages/wind/bench:pkg",
  ];
  if (spawnSync("bazel", args, { cwd: root, stdio: "inherit" }).status !== 0) process.exit(1);
  const directory = join(import.meta.dirname, "baseline");
  mkdirSync(directory, { recursive: true });
  for (const file of ["wind_bench.js", "wind_bench_bg.wasm"]) {
    const built = readFileSync(join(root, "bazel-bin/packages/wind/bench/pkg", file));
    writeFileSync(join(directory, file), built);
  }
  console.log("Saved this build as the baseline");
  process.exit(0);
}

async function measure(targets) {
  const args = [
    "test",
    ...config,
    "--keep_going",
    "--nocache_test_results",
    "--test_output=all",
    "--runs_per_test=" + values.pairs,
    "--test_arg=" + (values.warm ? "warm" : "cold"),
    ...targets.map((target) => "//packages/wind/bench/workerd:" + target),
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

function printSuite(kind, comparison) {
  const unit = kind === "octane" ? "score, higher is better" : "time, lower is better";
  console.log(`\n${kind} (${unit}); + is faster`);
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
  console.log("\nWasm memory, and live bytes at the peak, in MiB");
  const workloads = Map.groupBy(results, ({ kind, name }) => `${kind}-${name}`);
  for (const [name, runs] of [...workloads].sort()) {
    const middle = (side, key) => mib(median(runs.map((run) => run[side].memory[key] ?? 0)));
    const sides = ["baseline", "candidate"].filter((side) => runs[0][side]);
    const column = (key) => sides.map((side) => middle(side, key)).join(" -> ");
    console.log(
      `${name.padEnd(36)} ${column("wasmBytes").padStart(16)} ${column("peakLiveBytes").padStart(16)}`,
    );
  }
}

const suites = ["octane", "jetstream", "operations"];
const { results, status } = await measure(positionals.length && !values.all ? positionals : suites);
if (values.json) writeFileSync(values.json, JSON.stringify(results));
for (const kind of suites) {
  const part = results.filter((result) => result.kind === kind);
  if (part.length) printSuite(kind, compare(part));
}
if (results.length) printMemory(results);
const machines = Object.entries(Object.groupBy(results, ({ cpu }) => cpu));
console.log("\nmachines: " + machines.map(([cpu, runs]) => `${runs.length}x ${cpu}`).join(", "));
process.exitCode = status;
