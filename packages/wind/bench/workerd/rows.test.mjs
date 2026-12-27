// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { test } from "node:test";
import { compare, rows, total, verdict } from "./rows.mjs";

const run = (before, after) => ({
  kind: "operations",
  baseline: { rows: [{ name: "call", ns: before }] },
  candidate: { rows: [{ name: "call", ns: after }] },
});

test("a change is taken within each pair, not between machines", () => {
  const [row] = compare([run(10, 5), run(100, 50), run(30, 15)]);
  assert.equal(row.change, 1);
  assert.equal(row.wins, 3);
  assert.ok(Math.abs(total([row]).change - 1) < 1e-9);
});

test("ties count half", () => {
  assert.equal(compare([run(10, 10), run(10, 10)])[0].wins, 1);
});

test("a verdict needs the size, the pairs and their agreement", () => {
  assert.equal(verdict({ change: 0.06, wins: 18, pairs: 24 }), "faster");
  assert.equal(verdict({ change: 0.06, wins: 17, pairs: 24 }), "");
  assert.equal(verdict({ change: 0.04, wins: 24, pairs: 24 }), "");
  assert.equal(verdict({ change: -0.06, wins: 6, pairs: 24 }), "SLOWER");
  assert.equal(verdict({ change: 0.5, wins: 8, pairs: 8 }), "");
});

test("Octane's score follows from its reference time", () => {
  const suite = {
    name: "Richards",
    reference: [35302],
    parts: ["Richards"],
    runs: { Richards: 2 },
  };
  const samples = new Map([["Richards", [2 * 35_302_000]]]);
  const [row] = rows({ kind: "octane", samples, reports: { suite } }).rows;
  assert.equal(Math.round(row.score), 100);
});
