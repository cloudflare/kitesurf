// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { test } from "node:test";
import { plan } from "./plan.mjs";

const workloads = plan(dirname(resolve(process.argv[2])));
const listed = readFileSync(import.meta.dirname + "/workloads.bzl", "utf8");
function names(list) {
  const [, body] = listed.match(new RegExp(`^${list} = \\[(.*?)\\]`, "ms"));
  return [...body.matchAll(/"([^"]+)"/g)].map((match) => match[1]);
}

test("Bazel has one target for each workload of the pinned JetStream", () => {
  assert.deepEqual(names("WORKLOADS"), [...workloads.keys()].sort());
});

test("the subset only names workloads that exist", () => {
  for (const name of names("SUBSET")) assert.ok(workloads.has(name), name);
});
