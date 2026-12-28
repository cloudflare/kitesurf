// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The origins add up to the difference between both sides, whatever the numbers are.

import assert from "node:assert/strict";
import { test } from "node:test";

import { ORIGINS, splitByOrigin } from "../origins.mjs";
import { PURPOSE } from "../purposes.mjs";

const sum = (table) => Object.values(table).reduce((total, value) => total + value, 0);
const near = (a, b, what) => assert.ok(Math.abs(a - b) < 1e-6, `${what}: ${a} and ${b}`);

/** The same numbers in each run. */
function makeRandom(seed) {
  let state = seed;
  return () => {
    state = (Math.imul(state, 1103515245) + 12345) & 0x7fffffff;
    return state / 0x80000000;
  };
}

function makeSide(random) {
  const side = { by: {}, again: {}, checks: {}, outside: Math.floor(random() * 5000) };
  for (const purpose of Object.values(PURPOSE)) {
    if (random() < 0.3) continue;
    side.by[purpose] = Math.floor(random() * 400) / 4;
    if (random() < 0.5) side.again[purpose] = side.by[purpose] * random();
    // Now and then a check has no jump of its own, or there is only the jump.
    if (random() < 0.7) side.checks[purpose] = Math.floor(random() * 20);
  }
  return side;
}

test("the parts add up", () => {
  const random = makeRandom(7);
  for (let i = 0; i < 2000; i++) {
    const gale = makeSide(random);
    const v8 = { ...makeSide(random), again: {} };
    const { origins, causes } = splitByOrigin(gale, v8);
    const difference = sum(gale.by) + gale.outside - sum(v8.by) - v8.outside;
    near(sum(origins), difference, "all origins");
    for (const origin of Object.keys(ORIGINS)) {
      near(sum(causes[origin] ?? {}), origins[origin], `causes of ${origin}`);
    }
  }
});

test("more checks and dearer checks are different causes", () => {
  const side = (work, checks, again = 0) => ({
    by: { [PURPOSE.shapeCheck]: work },
    again: { [PURPOSE.shapeCheck]: again },
    checks: { [PURPOSE.shapeCheck]: checks },
    outside: 0,
  });
  // Four checks of 5 instructions, one of them done before, against two of 3.
  const { causes } = splitByOrigin(side(20, 4, 5), side(6, 2));
  assert.deepEqual(causes, {
    a: { "shape checks that V8 does not need": 5 },
    b: { "shape checks, the same again": 5 },
    d: { "shape checks cost more each": 4 },
  });
});

test("every purpose has an origin", () => {
  const empty = { by: {}, again: {}, checks: {}, outside: 0 };
  for (const purpose of Object.values(PURPOSE)) {
    const { origins } = splitByOrigin({ ...empty, by: { [purpose]: 8 } }, empty);
    assert.equal(sum(origins), 8, purpose);
  }
});
