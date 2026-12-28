// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Work in what a function calls belongs to the line that calls, also when a trace has gaps.

import assert from "node:assert/strict";
import { test } from "node:test";

import { attribute } from "../attribute.mjs";
import { PURPOSE } from "../purposes.mjs";
import { Regions, WINDOW_MARK } from "../trace.mjs";

// A function at 100 that calls a helper at 200, which calls another one at 300.
const TEXTS = ["movq rax,[rbx+0x7]", "call 0xc8", "addl rax,0x1", "retl"];
const BLOCKS = [
  { times: 10, addresses: [100, 101] },
  { times: 10, addresses: [200, 201, 202] },
  { times: 20, addresses: [300] },
  { times: 10, addresses: [102, 103] },
  { times: 1, addresses: [400, 401] },
];
const ONE_CALL = [0, 1, 2, 2, 3];
const REGIONS = new Regions([
  { from: 100, size: 4, name: "page" },
  { from: 200, size: 9, name: "old helper" },
  { from: 200, size: 9, name: "helper,1" },
  { from: 300, size: 9, name: "inner" },
  { from: 400, size: 9, name: "cold" },
]);

function attributed(steps) {
  const counts = new Map();
  for (const { times, addresses } of BLOCKS) for (const at of addresses) counts.set(at, times);
  const lines = TEXTS.map((text, i) => ({ text, address: 100 + i }));
  const code = { name: "page", start: 100, lines };
  code.classify = () => lines.map(() => ({ purpose: PURPOSE.work, again: 0.5 }));
  const isPage = ({ name }) => name === "cold";
  return attribute({ blocks: BLOCKS, steps, counts }, [code], REGIONS, isPage);
}

const ALL = [4, ...Array(10).fill(ONE_CALL).flat()];

test("a complete trace", () => {
  const { functions, others } = attributed([WINDOW_MARK, ...ALL]);
  const [page] = functions;
  assert.equal(page.calls, 10);
  assert.equal(page.own, 4);
  assert.deepEqual(page.helpers, { helper: 3, inner: 2 });
  assert.equal(page.outside, 5);
  assert.equal(page.total, 9);
  assert.deepEqual(page.by, { [PURPOSE.work]: 4 });
  assert.deepEqual(page.again, { [PURPOSE.work]: 2 });
  assert.deepEqual([page.effects.load, page.effects.call], [1, 1]);
  assert.deepEqual(others, [{ name: "cold", own: 2, outside: 0 }]);
});

test("windows of a trace give the same", () => {
  // The first window begins inside of a helper: it is not known who called that.
  const windows = [WINDOW_MARK, 2, 2, 3, ...ONE_CALL, WINDOW_MARK, 1, ...ONE_CALL, ...ONE_CALL];
  const [page] = attributed(windows).functions;
  assert.equal(page.own, 4);
  // 51 steps of which 16 are known, and in these there are three whole calls of the helper.
  const scale = 51 / 16;
  assert.ok(Math.abs(page.helpers.helper - (3 * 3 * scale) / 10) < 1e-9);
  assert.ok(Math.abs(page.helpers.inner - (6 * scale) / 10) < 1e-9);
});
