// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Two engines against each other: `node ab.mjs OLD.wasm [NAME...]` compares OLD.wasm with
// dist/gale.wasm. Both run in the same jobs on bazelflare, in turns, because its machines differ by
// a factor of two. JOBS is the number of jobs (5), ROUNDS that of repetitions inside each (3), and
// COUNT compiles only that many of the hottest functions.

// HERE=1 measures on this machine instead, where recorded sites work too.

import { spawnSync } from "node:child_process";
import fs from "node:fs";

import { DEFAULT_BITS, top } from "./lib/engine.mjs";
import { root } from "./lib/files.mjs";
import { median, runJob, sum } from "./lib/run-job.mjs";
import { ms, table } from "./lib/table.mjs";
import { available, workloads } from "./lib/workloads.mjs";

const TARGET = "//packages/gale-bench:ab_job";
const MARK = "AB-RESULT ";
const ROUNDS = Number(process.env.ROUNDS ?? 3);
const JOBS = Number(process.env.JOBS ?? 5);
const PAGES = 4;
const LATER = -2;
const KINDS = ["wind", "gale"];
const BITS = DEFAULT_BITS | top(Number(process.env.COUNT ?? 0));
const ENGINES = { old: `${root}base.wasm`, new: `${root}dist/gale.wasm` };

const times = ({ times }) => sum(Object.values(times));

/** Medians of both engines for one workload, by what was measured. */
function measureOne(name, results) {
  const samples = {};
  const codeOf = (side) => `${name}.${side}`;
  for (const [side, engine] of Object.entries(ENGINES)) {
    const as = codeOf(side);
    runJob({ job: "first", engine, workload: name, visit: "learn", learn: true, as });
    const { ms: compile } = runJob({ job: "compile", engine, from: [as], as, bits: BITS });
    samples[`compile ${side}`] = [compile];
  }
  const page = (kind, side) => {
    const options = { job: "pages", workload: name, kind, engine: ENGINES[side], pages: PAGES };
    const { pages, moduleMs = 0 } = runJob({ ...options, code: codeOf(side) });
    (samples[`${kind} later ${side}`] ??= []).push(...pages.slice(LATER).map(times));
    (samples[`${kind} first ${side}`] ??= []).push(times(pages[0]) + moduleMs);
  };
  for (let round = 0; round < ROUNDS; round++) {
    const order = round % 2 ? ["new", "old"] : ["old", "new"];
    for (const kind of KINDS) for (const side of order) page(kind, side);
  }
  for (const [key, list] of Object.entries(samples)) {
    const split = key.lastIndexOf(" ");
    (results[`${name} ${key.slice(0, split)}`] ??= {})[key.slice(split + 1)] = median(list);
  }
}

/** One job: every workload, or the named ones. */
function measure(names) {
  const results = {};
  for (const workload of workloads) {
    const { name, recording } = workload;
    if (names.length ? !names.includes(name) : recording) continue;
    if (available(workload)) measureOne(name, results);
  }
  return results;
}

/** Runs the jobs on bazelflare and reads what each of them printed. */
function remote(names) {
  const { stdout, status } = spawnSync(
    "bazel",
    [
      "test",
      "--config=bazelflare",
      "--jobs=60",
      `--runs_per_test=${JOBS}`,
      "--test_output=all",
      "--nocache_test_results",
      `--test_env=ROUNDS=${ROUNDS}`,
      `--test_env=COUNT=${process.env.COUNT ?? 0}`,
      ...names.map((n) => `--test_arg=${n}`),
      TARGET,
    ],
    { cwd: root, encoding: "utf8", maxBuffer: 1 << 28, stdio: ["ignore", "pipe", "inherit"] },
  );
  const lines = stdout.split("\n").filter((line) => line.startsWith(MARK));
  if (status !== 0 || !lines.length) throw new Error(stdout.slice(-3000));
  return lines.map((line) => JSON.parse(line.slice(MARK.length)));
}

if (process.env.AB_JOB) {
  console.log(MARK + JSON.stringify(measure(process.argv.slice(2))));
} else {
  const [old, ...names] = process.argv.slice(2);
  if (!old) throw new Error("usage: node ab.mjs OLD.wasm [NAME...]");
  fs.copyFileSync(old, `${root}base.wasm`);
  const jobs = process.env.HERE ? [measure(names)] : remote(names);
  const rows = Object.keys(jobs[0]).map((row) => {
    const ratios = jobs.map((job) => job[row].new / job[row].old);
    const percent = (ratio) => `${((ratio - 1) * 100).toFixed(1)}%`;
    const middle = (side) => ms(median(jobs.map((job) => job[row][side])));
    const range = `${percent(Math.min(...ratios))} to ${percent(Math.max(...ratios))}`;
    return [row, middle("old"), middle("new"), percent(median(ratios)), range];
  });
  console.log(table(["ms", "old", "new", "change", `${jobs.length} jobs`], rows));
}
