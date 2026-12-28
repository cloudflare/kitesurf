// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The whole way, for a script with known counts. It needs Docker, so Bazel runs it only when asked.

import assert from "node:assert/strict";
import { after, before, test } from "node:test";

import { enginePath } from "../../lib/files.mjs";
import { compare } from "../compare.mjs";
import { PURPOSE } from "../purposes.mjs";
import { describe, numbers } from "../report.mjs";
import { removeFolder, stopContainers, V8_VERSIONS } from "../setup.mjs";
import { SCRIPT_FILE } from "./compiled.mjs";

/** `run()` calls `sum` once for a list of this length. */
const LENGTH = 1000;
/** Instructions of V8's code for `sum` in one call. They change only with V8's version. */
const SUM_IN_V8 = { "16.0.141": 8534 };

const PURPOSES = new Set(Object.values(PURPOSE));
const [VERSION] = Object.keys(V8_VERSIONS);
const sum = (table) => Object.values(table).reduce((total, value) => total + value, 0);
const near = (a, b) => assert.ok(Math.abs(a - b) < 1e-3 * Math.max(1, b), `${a} and ${b}`);

let folder;
let result;
before(async () => {
  const compared = await compare([SCRIPT_FILE], { builds: [enginePath()] });
  folder = compared.folder;
  [result] = compared.results;
});
after(() => {
  stopContainers();
  if (folder) removeFolder(folder);
});

const pairOf = (name) => result.builds[0].pairs.find(({ gale }) => gale.name === name);

test("both sides give the same result", () => {
  assert.deepEqual(result.errors, []);
  assert.ok(result.v8.answer.version.startsWith(VERSION));
});

test("V8's counts are the known ones", () => {
  const { v8 } = pairOf("sum");
  assert.equal(v8.calls, 1);
  assert.equal(v8.outside, 0);
  // One load for each element and two for the list, and all additions but the first are checked.
  assert.equal(v8.by[PURPOSE.load], LENGTH + 2);
  assert.equal(v8.by[PURPOSE.overflowCheck], LENGTH - 1);
  assert.equal(v8.own, SUM_IN_V8[VERSION]);
});

test("Gale's counts fit the script", () => {
  const { gale } = pairOf("sum");
  assert.equal(gale.calls, 1);
  assert.ok(gale.own > 5 * LENGTH && gale.own < 500 * LENGTH, String(gale.own));
  assert.equal(pairOf("addAll").gale.calls, 2);
});

test("purposes and origins add up", () => {
  for (const { gale, v8, origins } of result.builds[0].pairs) {
    for (const side of [gale, v8]) {
      near(sum(side.by), side.own);
      near(sum(side.helpers), side.outside);
      assert.equal(side.purposes.length, side.lines.length);
      for (const { purpose } of side.purposes) assert.ok(PURPOSES.has(purpose), purpose);
    }
    near(sum(origins), gale.total - v8.total);
  }
});

test("the report names the causes", () => {
  const text = describe(result, { code: true });
  assert.match(text, /^--- sum, calls: V8 1, gale 1$/m);
  assert.match(text, /^why gale needs \d+ more:$/m);
  assert.equal(numbers(result).builds[0].functions.length, result.builds[0].pairs.length);
});
