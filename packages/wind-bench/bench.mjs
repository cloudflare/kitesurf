// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node packages/wind-bench/bench.mjs [name ...] [--pages] [--all] [--quick] [--profile]
//   [--against v8|baseline] [--save-baseline] [--json file] [--analyze] [--bazel flag]
// Builds and measures on Bazelflare; without names it runs a subset in workloads.bzl. --pages
// loads real pages in the engine; v8 then means the same scripts in V8 instead of Wind.

import { spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { outputComparison } from "../../scripts/hotpath/compare.mjs";
import { formatAnalysis } from "./analyze.mjs";
import { average } from "./profile.mjs";

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    all: { type: "boolean" },
    pages: { type: "boolean" },
    quick: { type: "boolean" },
    profile: { type: "boolean" },
    against: { type: "string", default: "v8" },
    "save-baseline": { type: "boolean" },
    json: { type: "string" },
    analyze: { type: "boolean" },
    bazel: { type: "string", multiple: true, default: [] },
  },
});
const here = import.meta.dirname;
const root = resolve(here, "../..");
const extraFlags = (process.env.WIND_BENCH_FLAGS ?? "").split(" ").filter(Boolean);
const bazelFlags = ["--config=bazelflare", ...extraFlags, ...values.bazel];

function bazel(command, args) {
  const options = { cwd: root, stdio: ["ignore", "inherit", "inherit"] };
  return spawnSync("bazel", [command, ...bazelFlags, ...args], options).status;
}

function names(list) {
  const text = readFileSync(join(here, "workloads.bzl"), "utf8");
  const [, body] = text.match(new RegExp(`^${list} = \\[(.*?)\\]`, "ms"));
  return [...body.matchAll(/"([^"]+)"/g)].map((match) => match[1]);
}

if (values["save-baseline"] && values.pages) {
  const targets = ["//packages/engine:dist", "//packages/engine:public"];
  if (bazel("build", ["--remote_download_outputs=toplevel", ...targets]) !== 0) process.exit(1);
  const saved = join(here, "baseline-engine");
  rmSync(saved, { recursive: true, force: true });
  // The engine looks for its fonts in the folder next to its bundle.
  for (const folder of ["dist", "public"]) {
    const from = join(root, "bazel-bin/packages/engine", folder);
    cpSync(from, join(saved, folder), { recursive: true, dereference: true });
  }
  console.log("Saved this engine as the baseline");
  process.exit(0);
}
if (values["save-baseline"]) {
  if (bazel("build", ["//packages/wind-bench:pkg"]) !== 0) process.exit(1);
  mkdirSync(join(here, "baseline"), { recursive: true });
  for (const file of ["wind_bench.js", "wind_bench_bg.wasm"]) {
    const built = readFileSync(join(root, "bazel-bin/packages/wind-bench/pkg", file));
    writeFileSync(join(here, "baseline", file), built);
  }
  console.log("Saved this build as the baseline");
  process.exit(0);
}

if (values.pages && values.profile) throw new Error("--profile does not work with --pages yet");
const known = names(values.pages ? "PAGES" : "WORKLOADS");
const subset = values.pages ? "PAGE_SUBSET" : "SUBSET";
const selected = positionals.length ? positionals : values.all ? known : names(subset);
const target = (name) => (values.pages ? "page-" + name : name);
const unknown = selected.filter((name) => !known.includes(name));
if (unknown.length) throw new Error("unknown workloads: " + unknown.join(" "));
const mode = values.profile ? "profile" : values.quick ? "quick" : "full";
const invocation = `${process.pid}-${Date.now()}`;
bazel("test", [
  "--keep_going",
  "--nocache_test_results",
  "--test_summary=none",
  `--test_arg=${mode}`,
  `--test_arg=${values.against}`,
  `--test_arg=${invocation}`,
  ...selected.map((name) => `//packages/wind-bench:${target(name)}`),
]);

const results = [];
for (const name of selected) {
  const log = join(root, "bazel-testlogs/packages/wind-bench", target(name), "test.log");
  const text = existsSync(log) ? readFileSync(log, "utf8") : "";
  // A test that did not run leaves the log of an earlier invocation behind.
  const prefix = `WIND_RESULT:${invocation}:`;
  const line = text.split("\n").find((line) => line.startsWith(prefix));
  if (line) results.push(JSON.parse(line.slice(prefix.length)));
  else console.log(`FAILED ${name}: ${text.match(/^Error: .*/m)?.[0].slice(0, 300) ?? log}`);
}
if (values.json) writeFileSync(values.json, JSON.stringify(results));
if (!results.length) process.exit(1);

const mib = (bytes) => (bytes / 1048576).toFixed(1);
function table(title, summaries, key, rows) {
  console.log(`\n${title}`);
  for (const [name, percent] of average(summaries, key).slice(0, rows)) {
    console.log(`${percent.toFixed(2).padStart(6)}%  ${name.slice(0, 140)}`);
  }
}
if (values.profile) {
  const cpu = results.map((result) => result.cpu);
  table("CPU time by part", cpu, "areas", 30);
  table("CPU time by function", cpu, "self", 40);
  const memory = results.map((result) => result.memory);
  const total = memory.map((entry) => entry.total);
  const peak = memory.map((entry) => entry.peak);
  table("Allocated bytes by function", total, "owner", 30);
  table("Live bytes at the peak by function", peak, "owner", 30);
  for (const { name, memory, collections } of results) {
    const { peakBytes, memoryBytes, total } = memory;
    const sizes = `peak ${mib(peakBytes)} MiB, allocated ${mib(total.total)} MiB`;
    console.log(`${name.padEnd(30)} ${sizes}, Wasm ${mib(memoryBytes)} MiB, ${collections} GCs`);
  }
} else {
  const cases = results.flatMap((result) => result.cases);
  const { pairCount, confidence } = results[0];
  outputComparison({ pairCount, confidence, cases }, false);
  for (const { cases, memory } of values.pages ? [] : results) {
    const [before] = memory.baseline;
    const change = before ? `${mib(before)} -> ` : "";
    console.log(`${cases[0].name.padEnd(30)} Wasm memory ${change}${mib(memory.candidate[0])} MiB`);
  }
}
if (values.analyze) {
  const wasmPath = join(root, "bazel-bin/packages/wind-bench/pkg/wind_bench_bg.wasm");
  const current = readFileSync(wasmPath);
  const baselinePath = join(here, "baseline/wind_bench_bg.wasm");
  const baseline = existsSync(baselinePath) ? readFileSync(baselinePath) : null;
  const profileResults = values.profile ? results : null;
  console.log(formatAnalysis({ current, baseline, profileResults }));
}
if (results.length < selected.length) process.exitCode = 1;
