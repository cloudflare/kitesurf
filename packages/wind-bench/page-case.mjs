// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Bazel test of one page. Both engines run in turns on the same executor. Without a baseline
// it compares scripts that run in V8 with the same scripts in Wind.

import { spawnSync } from "node:child_process";
import { cpus } from "node:os";
import { dirname, resolve } from "node:path";
import { compare, median } from "../../scripts/hotpath/compare.mjs";

const [license, page, mode = "quick", against = "v8", invocation] = process.argv.slice(2);
const root = dirname(resolve(license));
const built = resolve(import.meta.dirname, "../engine");
const saved = resolve(import.meta.dirname, "baseline-engine");
const ROUNDS = mode === "quick" ? 3 : 6;

function run(engine, scripts, ...options) {
  const args = [resolve(import.meta.dirname, "page-run.mjs"), root, resolve(engine, "dist")];
  const child = spawnSync(process.execPath, [...args, page, scripts, String(ROUNDS), ...options], {
    encoding: "utf8",
    maxBuffer: 1 << 28,
  });
  const line = child.stdout.split("\n").find((text) => text.startsWith("{"));
  if (child.status !== 0 || !line) {
    throw new Error(`${page} (${scripts}): ${child.signal ?? ""} ${child.stderr.slice(-3000)}`);
  }
  return JSON.parse(line);
}

if (mode === "profile") {
  const { profiles } = run(built, "insert", "--profile");
  console.log(`WIND_RESULT:${invocation}:${JSON.stringify({ name: page, profiles })}`);
  process.exit(0);
}

const environment = { cpu: cpus()[0].model, node: process.version };
const memory = { baseline: [], candidate: [] };
const report = compare((side) => {
  const baseline = side === "baseline";
  const kinds = against === "v8" ? [baseline ? "load" : "insert"] : ["load", "insert"];
  const engine = baseline && against !== "v8" ? saved : built;
  const cases = kinds.flatMap((scripts) => {
    const { phases, memoryBytes } = run(engine, scripts);
    memory[side].push(memoryBytes);
    return Object.entries(phases).map(([phase, { wall, cpu }]) => ({
      name: against === "v8" ? `${page} ${phase}` : `${page} ${scripts} ${phase}`,
      status: "ok",
      wallNs: { median: median(wall) * 1e6 },
      // The clock ticks every 10 ms, so the average over all rounds is more exact.
      cpuNs: { median: (cpu.reduce((sum, ms) => sum + ms, 0) / cpu.length) * 1e6 },
    }));
  });
  return { environment, groups: [{ cases }] };
}, mode === "quick");
console.log(`WIND_RESULT:${invocation}:${JSON.stringify({ ...report, memory })}`);
