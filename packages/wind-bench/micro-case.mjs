// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Bazel test of the microbenchmarks, one shard at a time. It profiles the engine, or with
// `compare` it times the saved engine and this one in turns. Names after that, or `all`, replace
// the short list. A case that fails is a result, so that the others still run.

import { spawnSync } from "node:child_process";
import { writeFileSync } from "node:fs";
import { resolve } from "node:path";
import { LOADS } from "./micro-loads.mjs";
import { OPS } from "./micro-ops.mjs";

// Speedometer and these run the functions that take about 85% of the engine's CPU time on 96 public
// sites. They were picked one by one, each for the most time that the ones before it left out.
const SHORT_LIST = `load-css-linked load-scripts-inserted load-fonts style-class-reflow
load-modules-dynamic load-scripts-markup js-compile style-inline load-scripts-small-inserted
observers load-modules load-images dom-inner-html style-sheets load-scripts-inline load-css-motion
canvas dom-properties load-fetch load-frames messages-objects load-svg layout-insert dom-query`;

const here = import.meta.dirname;
const built = resolve(here, "../engine/dist");
const mode = process.argv[2] === "compare" ? "compare" : "profile";
const dists = mode === "compare" ? [resolve(here, "baseline-engine/dist"), built] : [built];
const { TEST_SHARD_INDEX = "0", TEST_TOTAL_SHARDS = "1", TEST_SHARD_STATUS_FILE } = process.env;
if (TEST_SHARD_STATUS_FILE) writeFileSync(TEST_SHARD_STATUS_FILE, "");

const everything = [...Object.keys(LOADS), ...Object.keys(OPS)];
const asked = process.argv.slice(3);
const chosen = asked.length ? asked : SHORT_LIST.split(/\s+/);
const names = asked[0] === "all" ? everything : chosen;
const mine = names.filter((_, i) => i % Number(TEST_TOTAL_SHARDS) === Number(TEST_SHARD_INDEX));
for (const name of mine) {
  const args = [resolve(here, "micro-run.mjs"), name, mode, ...dists];
  const child = spawnSync(process.execPath, args, {
    encoding: "utf8",
    maxBuffer: 1 << 28,
    timeout: 120_000,
    killSignal: "SIGKILL",
  });
  const line = child.stdout.split("\n").find((text) => text.startsWith("{"));
  const reason = child.error?.code ?? child.stderr.match(/^\w*Error: .*/m)?.[0] ?? child.signal;
  const result = line ?? JSON.stringify({ name, failed: String(reason).slice(0, 400) });
  console.log(`MICRO_RESULT:${result}`);
}
