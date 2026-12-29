// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// node packages/wind/bench/bench.mjs [name ...] [--pages] [--all] [--quick] [--profile]
//   [--memory] [--exact-mem] [--local] [--against v8|baseline|self] [--save-baseline]
//   [--json file] [--analyze] [--bazel flag]. Builds and measures on Bazelflare; --pages loads
//   real pages, --local runs case.mjs directly. Without names it runs a subset in workloads.bzl.

import { execFile, spawnSync } from "node:child_process";
import { cpSync, existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { readdirSync } from "node:fs";
import { availableParallelism } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs, promisify } from "node:util";
import { median, outputComparison } from "../../../scripts/hotpath/compare.mjs";
import { formatAnalysis } from "./analyze.mjs";
import { average } from "./profile.mjs";
import { confirmedRegression, flaggedMeasures, medianInterval } from "./stats.mjs";
import { instructionVerdict, summarizeRows, verdict } from "./stats.mjs";

const { values, positionals } = parseArgs({
  allowPositionals: true,
  options: {
    all: { type: "boolean" },
    pages: { type: "boolean" },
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
const here = import.meta.dirname;
const root = resolve(here, "../../..");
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

async function runLocal(list, runInvocation) {
  console.log("[local mode — use Bazelflare for authoritative x86_64 numbers]");
  const driver = localDriver();
  const pkg = join(root, "bazel-bin/packages/wind/bench/pkg/wind_bench_bg.wasm");
  const mem = join(root, "bazel-bin/packages/wind/bench/memory_pkg/wind_bench_bg.wasm");
  const wasms = values.memory ? ["-", mem] : values.profile ? [pkg, mem] : [pkg, "-"];
  const env = { ...process.env };
  if (values["exact-mem"]) env.WIND_MEMPROF_INTERVAL = "1";
  const script = join(here, "case.mjs");
  const prefix = `WIND_RESULT:${runInvocation}:`;
  const options = { cwd: root, env, maxBuffer: 1 << 28 };
  const pending = [...list];
  const results = new Map();
  const concurrency = Math.min(list.length, Math.max(1, availableParallelism() - 1));
  const worker = async () => {
    while (pending.length) {
      const name = pending.shift();
      const args = [script, driver, ...wasms, name, mode, values.against, runInvocation];
      try {
        const { stdout } = await execFileAsync(process.execPath, args, options);
        const line = stdout.split("\n").find((entry) => entry.startsWith(prefix));
        if (line) results.set(name, JSON.parse(line.slice(prefix.length)));
      } catch (error) {
        const reason = error.stderr?.match(/^Error: .*/m)?.[0]?.slice(0, 300) ?? String(error);
        console.log(`FAILED ${name}: ${reason}`);
      }
    }
  };
  await Promise.all(Array.from({ length: concurrency }, worker));
  return results;
}

function collectBazel(list, runInvocation) {
  bazel("test", [
    "--keep_going",
    "--nocache_test_results",
    "--test_summary=none",
    ...(values["exact-mem"] ? ["--test_env=WIND_MEMPROF_INTERVAL=1"] : []),
    `--test_arg=${mode}`,
    `--test_arg=${values.against}`,
    `--test_arg=${runInvocation}`,
    ...list.map((name) => `//packages/wind/bench:${target(name)}`),
  ]);
  const results = new Map();
  const prefix = `WIND_RESULT:${runInvocation}:`;
  for (const name of list) {
    const log = join(root, "bazel-testlogs/packages/wind/bench", target(name), "test.log");
    const text = existsSync(log) ? readFileSync(log, "utf8") : "";
    // A test that did not run leaves the log of an earlier invocation behind.
    const line = text.split("\n").find((entry) => entry.startsWith(prefix));
    if (line) results.set(name, JSON.parse(line.slice(prefix.length)));
    else console.log(`FAILED ${name}: ${text.match(/^Error: .*/m)?.[0].slice(0, 300) ?? log}`);
  }
  return results;
}

async function collect(list, runInvocation) {
  if (!list.length) return new Map();
  if (values.local) return runLocal(list, runInvocation);
  return collectBazel(list, runInvocation);
}

function change([before, after]) {
  return 100 * (after / before - 1);
}

function measureStats(pairs, tolerancePct = 3) {
  const interval = medianInterval(pairs.map(change));
  const ratio = median(pairs.map(([before, after]) => after / before));
  return { interval, ratio, verdict: verdict(interval, tolerancePct) };
}

function instructionStats(pairs) {
  const measure = measureStats(pairs, 1);
  const medianPct = 100 * (measure.ratio - 1);
  return { ...measure, verdict: instructionVerdict(measure.interval, medianPct) };
}

function timingRow(name, result) {
  if (!result) return { name, cpu: null, instructions: null, pairCount: 0 };
  const row = {
    name,
    pairCount: result.pairCount,
    cpu: measureStats(result.cpuMs),
    wallInterval: medianInterval(result.wallMs.map(change)),
    instructions: null,
  };
  if (Array.isArray(result.instructions) && result.instructions.length === result.cpuMs.length) {
    row.instructions = instructionStats(result.instructions);
  } else if (result.instructionsReason) {
    row.instructionsReason = result.instructionsReason;
  }
  return row;
}

function verdicts(row) {
  if (!row.cpu) return { cpu: "no result", instructions: null };
  if (!row.instructions) return { cpu: row.cpu.verdict, instructions: null };
  return { cpu: row.cpu.verdict, instructions: row.instructions.verdict };
}

function pct(value) {
  if (value > 0) return "+" + value.toFixed(1) + "%";
  return value.toFixed(1) + "%";
}

function factor(value) {
  if (value == null) return "—";
  return value.toFixed(3) + "×";
}

function metrics(row) {
  const text = (label, measure) => {
    if (!measure) return `${label} n/a`;
    const change = pct(100 * (measure.ratio - 1));
    const range = `${pct(measure.interval.low)} to ${pct(measure.interval.high)}`;
    return `${label} ${change} (${range}) [${measure.verdict}]`;
  };
  let instructions = text("instructions", row.instructions);
  if (!row.instructions && row.instructionsReason) {
    instructions = `instructions n/a (${row.instructionsReason})`;
  }
  const wall = `${pct(row.wallInterval.low)} to ${pct(row.wallInterval.high)}`;
  return `${text("CPU", row.cpu)} | ${instructions} | wall (${wall}) | ${row.pairCount} pairs`;
}

function flag(row) {
  return flaggedMeasures(verdicts(row)).join(" + ") || "none";
}

function summarizeMeasure(rows, key) {
  const measured = rows.filter((row) => row[key]);
  const summary = summarizeRows(measured.map((row) => ({ name: row.name, ...row[key] })));
  const counts = summary.counts;
  const text =
    `${counts.unresolved ?? 0} unresolved, ${counts.unchanged ?? 0} unchanged, ` +
    `geometric mean ${factor(summary.geomean)}`;
  return { summary, text, missing: rows.length - measured.length };
}

function printTiming(rows, secondRows, againstSelf) {
  const groups = { confirmed: [], notConfirmed: [], unresolved: [], noResult: [], improved: [] };
  for (const row of rows) {
    if (!row.cpu) {
      groups.noResult.push(row);
      continue;
    }
    const rowVerdicts = verdicts(row);
    if (flaggedMeasures(rowVerdicts).length) {
      const second = secondRows.get(row.name) ?? null;
      if (!againstSelf && second && confirmedRegression(rowVerdicts, verdicts(second))) {
        groups.confirmed.push([row, second]);
      } else {
        groups.notConfirmed.push([row, second]);
      }
      continue;
    }
    if (rowVerdicts.cpu === "unresolved" || rowVerdicts.instructions === "unresolved") {
      groups.unresolved.push(row);
    } else if (rowVerdicts.cpu === "improved" || rowVerdicts.instructions === "improved") {
      groups.improved.push(row);
    }
  }
  if (againstSelf) {
    const regressed = groups.notConfirmed.map(([row]) => row.name);
    const improved = groups.improved.map((row) => row.name);
    const names = (list) => (list.length ? ` (${list.join(", ")})` : "");
    console.log(
      `A/A: ${regressed.length} of ${rows.length} rows wrongly called regressed` +
        `${names(regressed)}, ${improved.length} wrongly called improved${names(improved)}`,
    );
  }
  const passPair = (title, entries, skipped) => {
    if (!entries.length) return;
    console.log(`\n${title}`);
    for (const [row, second] of entries) {
      console.log(`  ${row.name}`);
      console.log(`    pass 1  ${metrics(row)}  flagged by ${flag(row)}`);
      if (skipped) console.log("    pass 2  skipped for --against self");
      else if (second) console.log(`    pass 2  ${metrics(second)}  flagged by ${flag(second)}`);
      else console.log("    pass 2  no result");
    }
  };
  passPair("Confirmed regressed (both passes say regressed):", groups.confirmed, false);
  passPair(
    "Not confirmed regressed (the second pass did not say regressed):",
    groups.notConfirmed,
    againstSelf,
  );
  const section = (title, items, describe) => {
    if (!items.length) return;
    console.log(`\n${title}`);
    for (const row of items) console.log(`  ${describe(row)}`);
  };
  section(
    "Unresolved (NOT cleared: the interval does not settle the change):",
    groups.unresolved,
    (row) => `${row.name}  ${metrics(row)}`,
  );
  section("No result:", groups.noResult, (row) => row.name);
  section("Improved:", groups.improved, (row) => `${row.name}  ${metrics(row)}`);
  const cpu = summarizeMeasure(rows, "cpu");
  const instructions = summarizeMeasure(rows, "instructions");
  const c = {
    "confirmed regressed": groups.confirmed.length,
    "not confirmed": groups.notConfirmed.length,
    unresolved: groups.unresolved.length,
    "no result": groups.noResult.length,
    improved: groups.improved.length,
    unchanged: cpu.summary.counts.unchanged ?? 0,
    flagged: groups.confirmed.length + groups.notConfirmed.length,
  };
  console.log(
    `\n${rows.length} workloads, ${c["confirmed regressed"]} confirmed regressed, ` +
      `${c["not confirmed"]} not confirmed, ${c.unresolved} unresolved, ` +
      `${c["no result"]} no result, ${c.improved} improved`,
  );
  console.log(
    `CPU: ${cpu.text}; instructions: ${instructions.text}, ` +
      `${instructions.missing} without a count`,
  );
  if (c.unresolved > 0) console.log(`${c.unresolved} unresolved rows are NOT cleared.`);
  return c;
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
  if (bazel("build", ["//packages/wind/bench:pkg"]) !== 0) process.exit(1);
  mkdirSync(join(here, "baseline"), { recursive: true });
  for (const file of ["wind_bench.js", "wind_bench_bg.wasm"]) {
    const built = readFileSync(join(root, "bazel-bin/packages/wind/bench/pkg", file));
    writeFileSync(join(here, "baseline", file), built);
  }
  console.log("Saved this build as the baseline");
  process.exit(0);
}

if (values.pages && (values.profile || values.memory)) {
  throw new Error("--profile/--memory do not work with --pages yet");
}
if (values.pages && values.local) throw new Error("--local does not work with --pages yet");
const known = names(values.pages ? "PAGES" : "WORKLOADS");
const subset = values.pages ? "PAGE_SUBSET" : "SUBSET";
const selected = positionals.length ? positionals : values.all ? known : names(subset);
const kind = values.memory ? "mem-" : values.profile ? "profile-" : values.pages ? "page-" : "";
const target = (name) => kind + name;
const unknown = selected.filter((name) => !known.includes(name));
if (unknown.length) throw new Error("unknown workloads: " + unknown.join(" "));
let mode = "full";
if (values.quick) mode = "quick";
if (values.profile) mode = "profile";
if (values.memory) mode = "memory";
const invocation = `${process.pid}-${Date.now()}`;
const firstResults = await collect(selected, invocation);
const againstSelf =
  values.against === "self" ||
  [...firstResults.values()].some((result) => result.sameBuild === true);
const timing = !values.pages && !values.profile && !values.memory;
let rows = [];
let secondRows = new Map();
let secondResults = new Map();
if (timing && !values.quick) {
  rows = selected.map((name) => timingRow(name, firstResults.get(name)));
  const regressed = rows
    .filter((row) => flaggedMeasures(verdicts(row)).length > 0)
    .map((row) => row.name);
  if (regressed.length && !againstSelf) {
    secondResults = await collect(regressed, `${invocation}-second`);
    for (const name of regressed) {
      const result = secondResults.get(name);
      if (result) secondRows.set(name, timingRow(name, result));
    }
  }
}
const firstList = selected.map((name) => firstResults.get(name)).filter(Boolean);
const second = [...secondResults.values()];
if (values.json) writeFileSync(values.json, JSON.stringify({ first: firstList, second }));
if (!firstList.length && !(timing && !values.quick)) process.exit(1);

const mib = (bytes) => (bytes / 1048576).toFixed(1);
function table(title, summaries, key, rows) {
  console.log(`\n${title}`);
  for (const [name, percent] of average(summaries, key).slice(0, rows)) {
    console.log(`${percent.toFixed(2).padStart(6)}%  ${name.slice(0, 140)}`);
  }
}
if (values.profile || values.memory) {
  if (values.profile && !values.memory) {
    const cpu = firstList.map((result) => result.cpu);
    table("CPU time by part", cpu, "areas", 30);
    table("CPU time by function", cpu, "self", 40);
  }
  const memory = firstList.map((result) => result.memory);
  const total = memory.map((entry) => entry.total);
  const peak = memory.map((entry) => entry.peak);
  table("Allocated bytes by function", total, "owner", 30);
  table("Live bytes at the peak by function", peak, "owner", 30);
  for (const { name, memory, collections } of firstList) {
    const { peakBytes, memoryBytes, total } = memory;
    const sizes = `peak ${mib(peakBytes)} MiB, allocated ${mib(total.total)} MiB`;
    console.log(`${name.padEnd(30)} ${sizes}, Wasm ${mib(memoryBytes)} MiB, ${collections} GCs`);
  }
} else {
  if (values.pages || values.quick) {
    if (values.pages) {
      const cases = firstList.flatMap((result) => result.cases);
      const { pairCount, confidence } = firstList[0];
      outputComparison({ pairCount, confidence, cases }, false);
    } else {
      const toNs = (pairs) => pairs.map(([before, after]) => [before * 1e6, after * 1e6]);
      const cases = firstList.map((result) => ({
        name: result.name,
        flags: [],
        wallNs: { pairs: toNs(result.wallMs) },
        cpuNs: { pairs: toNs(result.cpuMs) },
      }));
      outputComparison({ pairCount: 2, confidence: null, cases }, false);
    }
  } else {
    const counts = printTiming(rows, secondRows, againstSelf);
    const bad = (counts["confirmed regressed"] ?? 0) > 0 || (counts["no result"] ?? 0) > 0;
    // A flagged row whose second pass gave no result is not cleared.
    const expected = againstSelf ? 0 : counts.flagged;
    if (bad || secondRows.size < expected) process.exitCode = 1;
  }
  for (const result of values.pages ? [] : firstList) {
    const [before] = result.memory.baseline;
    let change = "";
    if (before) change = `${mib(before)} -> `;
    const after = mib(result.memory.candidate[0]);
    console.log(`${result.name.padEnd(30)} Wasm memory ${change}${after} MiB`);
  }
}
if (values.analyze) {
  const pkgPath = join(root, "bazel-bin/packages/wind/bench/pkg/wind_bench_bg.wasm");
  const memPath = join(root, "bazel-bin/packages/wind/bench/memory_pkg/wind_bench_bg.wasm");
  const wasmPath = existsSync(pkgPath) || !existsSync(memPath) ? pkgPath : memPath;
  const current = readFileSync(wasmPath);
  const baselinePath = join(here, "baseline/wind_bench_bg.wasm");
  const baseline = existsSync(baselinePath) ? readFileSync(baselinePath) : null;
  const profileResults = values.profile || values.memory ? firstList : null;
  console.log(formatAnalysis({ current, baseline, profileResults }));
}
if (!(timing && !values.quick) && firstList.length < selected.length) process.exitCode = 1;
