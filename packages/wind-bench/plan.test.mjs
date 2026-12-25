// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { readFileSync, readdirSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { test } from "node:test";
import { PAGES, insertScripts } from "./pages.mjs";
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

test("Bazel has one target for each group of small operations", () => {
  const files = readdirSync(import.meta.dirname + "/micro").filter((file) => file !== "harness.js");
  const groups = files.map((file) => "micro-" + file.replace(".js", ""));
  assert.deepEqual(names("MICRO"), groups.sort());
});

test("the subset only names workloads that exist", () => {
  for (const name of names("SUBSET")) assert.ok(workloads.has(name), name);
});

test("Bazel has one target for each page", () => {
  assert.deepEqual(names("PAGES"), Object.keys(PAGES).sort());
  for (const name of names("PAGE_SUBSET")) assert.ok(name in PAGES, name);
});

test("only scripts that run move into the loader", () => {
  const data = `<script id="data" type="application/json">{}</script>`;
  const html = insertScripts(`<body>${data}<script src="app.js"></script></body>`);
  assert.ok(html.includes(data));
  assert.ok(!html.includes("app.js"));
});
