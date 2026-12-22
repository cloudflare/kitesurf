// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Bazel test that loads public pages, one shard of web-sites.json at a time. It profiles them,
// or with `compare` it times them in the saved engine and in this one. A page that does not load
// is a result, not a failure of the test.

import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { resolve } from "node:path";

const here = import.meta.dirname;
const built = resolve(here, "../engine/dist");
const [part, parts, mode] = process.argv.slice(2);
const PAGE_TIMEOUT_MS = mode === "compare" ? 100_000 : 400_000;
const command =
  mode === "compare"
    ? [resolve(here, "web-compare.mjs"), resolve(here, "baseline-engine/dist"), built]
    : [resolve(here, "web-run.mjs"), built];
const { TEST_SHARD_INDEX = "0", TEST_TOTAL_SHARDS = "1", TEST_SHARD_STATUS_FILE } = process.env;
if (TEST_SHARD_STATUS_FILE) writeFileSync(TEST_SHARD_STATUS_FILE, "");

const sites = JSON.parse(readFileSync(resolve(here, "web-sites.json"), "utf8"));
// Bazel allows 50 shards per test, so several tests share the list.
const machines = Number(TEST_TOTAL_SHARDS) * Number(parts);
const machine = Number(TEST_SHARD_INDEX) * Number(parts) + Number(part);
const mine = sites.filter((_, index) => index % machines === machine);
for (const origin of mine) {
  const child = spawnSync(process.execPath, [...command, origin], {
    encoding: "utf8",
    maxBuffer: 1 << 28,
    timeout: PAGE_TIMEOUT_MS,
    killSignal: "SIGKILL",
  });
  const line = child.stdout.split("\n").find((text) => text.startsWith("{"));
  const reason = child.error?.code ?? child.stderr.match(/^\w*Error: .*/m)?.[0] ?? child.signal;
  const result = line ?? JSON.stringify({ origin, failed: String(reason).slice(0, 300) });
  console.log(`WEB_RESULT:${result}`);
}
