// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everything that must hold, as one command: `node check.mjs [WORKLOAD...]`. Small scripts, saved
// code that does not fit, and every workload in V8, in Wind and compiled, also with fallbacks at
// random points. Exits with an error when anything differs.

import { spawnSync } from "node:child_process";

import { compare } from "./lib/compare.mjs";
import { ALL_FUNCTIONS, DEFAULT_BITS, RANDOM_FALLBACKS } from "./lib/engine.mjs";
import { root } from "./lib/files.mjs";
import { runJob } from "./lib/run-job.mjs";
import { available, workloads } from "./lib/workloads.mjs";

const SEEDS = [0, 1, 2];
const names = process.argv.slice(2);
let failures = 0;

if (!names.length) {
  for (const file of [
    "cases/run.mjs",
    "cases/mismatch.mjs",
    "cases/statics.mjs",
    "cases/sizes.mjs",
  ]) {
    const env = { ...process.env, STRESS: SEEDS.join() };
    const run = spawnSync(process.execPath, [root + file], { stdio: "inherit", env });
    if (run.status !== 0) failures++;
  }
}

for (const workload of workloads) {
  const { name } = workload;
  if (names.length && !names.includes(name)) continue;
  if (!available(workload)) {
    console.log(`${name}: skipped, no recording (see record.mjs)`);
    continue;
  }
  let problems;
  try {
    const first = {
      job: "first",
      workload: name,
      visit: "learn",
      learn: true,
      as: `check-${name}`,
    };
    runJob(first);
    const from = [first.as];
    runJob({ job: "compile", from, as: first.as });
    const bits = DEFAULT_BITS | RANDOM_FALLBACKS | ALL_FUNCTIONS;
    runJob({ job: "compile", from, as: `${first.as}.stress`, bits });
    problems = compare(name, { code: first.as, seeds: SEEDS });
  } catch (error) {
    problems = [`${name}: ${error.message}`];
  }
  failures += problems.length;
  console.log(problems.length ? problems.join("\n") : `${name}: equal in V8, Wind and Gale`);
}
console.log(failures ? `${failures} failures` : "all checks passed");
process.exit(failures ? 1 : 0);
