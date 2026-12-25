// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node packages/wind-bench/bench.mjs [name ...] [--pages] [--micro] [--all] [--quick] [--profile]
//   [--memory] [--exact-mem] [--local] [--against v8|v8-single-gc|baseline]
//   [--save-baseline] [--json file] [--analyze] [--bazel flag]. Measures on Bazelflare; --pages
//   loads real pages, --bazel --test_env=WIND_BENCH_OP=<name> runs one --micro operation alone,
//   --local runs case.mjs directly. No names: the subset in workloads.bzl.

import { execFile, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { readdirSync } from "node:fs";
import { availableParallelism } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs, promisify } from "node:util";
import { outputComparison } from "../../scripts/hotpath/compare.mjs";
import { formatAnalysis } from "./analyze.mjs";
import { average } from "./profile.mjs";

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    all: { type: "boolean" },
    pages: { type: "boolean" },
    micro: { type: "boolean" },
    quick: { type: "boolean" },
    profile: { type: "boolean" },
    memory: { type: "boolean" },
    "exact-mem": { type: "boolean" },
    local: { type: "boolean" },
    against: { type: "string", default: "v8" },
    "save-baseline": { type: "boolean" },
    json: { type: "string" },
    analyze: { type: "boolean" },
    bazel: { type: "string", multiple: true, default: [] },
  },
});
if (!["v8", "v8-single-gc", "baseline"].includes(values.against)) {
  throw new Error("--against must be v8, v8-single-gc or baseline, not " + values.against);
}
if (values.pages && values.against === "v8-single-gc") {
  throw new Error("--against v8-single-gc does not support --pages");
}
const here = import.meta.dirname;
const root = resolve(here, "../..");
const extraFlags = (process.env.WIND_BENCH_FLAGS ?? "").split(" ").filter(Boolean);
const bazelFlags = ["--config=bazelflare", ...extraFlags, ...values.bazel];
const execFileAsync = promisify(execFile);

function bazel(command, args) {
  const options = { cwd: root, stdio: ["ignore", "inherit", "inherit"] };
  return spawnSync("bazel", [command, ...bazelFlags, ...args], options).status;
}

function localDriver() {
  const info = spawnSync("bazel", ["info", "output_base"], { cwd: root, encoding: "utf8" });
  if (info.status !== 0) throw new Error("bazel info failed: " + info.stderr.trim());
  const external = join(info.stdout.trim(), "external");
  const known = [
    join(external, "+_repo_rules+jetstream/JetStreamDriver.js"),
    join(external, "jetstream/JetStreamDriver.js"),
  ].find(existsSync);
  if (known) return known;
  const files = readdirSync(external, { recursive: true });
  const found = files.find((path) => path.endsWith("JetStreamDriver.js"));
  if (!found) throw new Error("JetStreamDriver.js not found under " + external);
  return join(external, found);
}

async function runLocal() {
  console.log("[local mode — use Bazelflare for authoritative x86_64 numbers]");
  const driver = localDriver();
  const pkg = join(root, "bazel-bin/packages/wind-bench/pkg/wind_bench_bg.wasm");
  const mem = join(root, "bazel-bin/packages/wind-bench/memory_pkg/wind_bench_bg.wasm");
  const wasms = values.memory ? ["-", mem] : values.profile ? [pkg, mem] : [pkg, "-"];
  const env = { ...process.env };
  if (values["exact-mem"]) env.WIND_MEMPROF_INTERVAL = "1";
  const script = join(here, "case.mjs");
  const prefix = `WIND_RESULT:${invocation}:`;
  const options = { cwd: root, env, maxBuffer: 1 << 28 };
  const pending = [...selected];
  const results = new Map();
  const concurrency = Math.min(selected.length, Math.max(1, availableParallelism() - 1));
  const worker = async () => {
    while (pending.length) {
      const name = pending.shift();
      const args = [script, driver, ...wasms, name, mode, values.against, invocation];
      try {
        const { stdout } = await execFileAsync(process.execPath, args, options);
        const line = stdout.split("\n").find((entry) => entry.startsWith(prefix));
        results.set(name, line ? JSON.parse(line.slice(prefix.length)) : null);
      } catch (error) {
        const reason = error.stderr?.match(/^Error: .*/m)?.[0]?.slice(0, 300) ?? String(error);
        console.log(`FAILED ${name}: ${reason}`);
      }
    }
  };
  await Promise.all(Array.from({ length: concurrency }, worker));
  return selected.map((name) => results.get(name)).filter(Boolean);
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

if (values.pages && (values.profile || values.memory)) {
  throw new Error("--profile/--memory do not work with --pages yet");
}
if (values.pages && values.local) throw new Error("--local does not work with --pages yet");
const known = values.pages ? names("PAGES") : [...names("WORKLOADS"), ...names("MICRO")];
const all = values.pages ? "PAGES" : "WORKLOADS";
let list = values.pages ? "PAGE_SUBSET" : "SUBSET";
if (values.all) list = all;
if (values.micro) list = "MICRO";
const selected = positionals.length ? positionals : names(list);
const kind = values.memory ? "mem-" : values.profile ? "profile-" : values.pages ? "page-" : "";
const target = (name) => kind + name;
const unknown = selected.filter((name) => !known.includes(name));
if (unknown.length) throw new Error("unknown workloads: " + unknown.join(" "));
let mode = "full";
if (values.quick) mode = "quick";
if (values.profile) mode = "profile";
if (values.memory) mode = "memory";
const invocation = `${process.pid}-${Date.now()}`;
const results = values.local ? await runLocal() : [];
if (!values.local) {
  bazel("test", [
    "--keep_going",
    "--nocache_test_results",
    "--test_summary=none",
    ...(values["exact-mem"] ? ["--test_env=WIND_MEMPROF_INTERVAL=1"] : []),
    `--test_arg=${mode}`,
    `--test_arg=${values.against}`,
    `--test_arg=${invocation}`,
    ...selected.map((name) => `//packages/wind-bench:${target(name)}`),
  ]);

  for (const name of selected) {
    const log = join(root, "bazel-testlogs/packages/wind-bench", target(name), "test.log");
    const text = existsSync(log) ? readFileSync(log, "utf8") : "";
    // A test that did not run leaves the log of an earlier invocation behind.
    const prefix = `WIND_RESULT:${invocation}:`;
    const line = text.split("\n").find((line) => line.startsWith(prefix));
    if (line) results.push(JSON.parse(line.slice(prefix.length)));
    else console.log(`FAILED ${name}: ${text.match(/^Error: .*/m)?.[0].slice(0, 300) ?? log}`);
  }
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
if (values.profile || values.memory) {
  if (values.profile && !values.memory) {
    const cpu = results.map((result) => result.cpu);
    table("CPU time by part", cpu, "areas", 30);
    table("CPU time by function", cpu, "self", 40);
  }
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
  const pkgPath = join(root, "bazel-bin/packages/wind-bench/pkg/wind_bench_bg.wasm");
  const memPath = join(root, "bazel-bin/packages/wind-bench/memory_pkg/wind_bench_bg.wasm");
  const wasmPath = existsSync(pkgPath) || !existsSync(memPath) ? pkgPath : memPath;
  const current = readFileSync(wasmPath);
  const baselinePath = join(here, "baseline/wind_bench_bg.wasm");
  const baseline = existsSync(baselinePath) ? readFileSync(baselinePath) : null;
  const profileResults = values.profile || values.memory ? results : null;
  console.log(formatAnalysis({ current, baseline, profileResults }));
}
if (results.length < selected.length) process.exitCode = 1;
