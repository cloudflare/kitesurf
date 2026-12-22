// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { decodeHistoryState, encodeHistoryState } from "../src/util/history-state.js";

const roundTrip = (state: unknown) => decodeHistoryState(encodeHistoryState(state));

const sparse = new Array<number>(3);
sparse[1] = 1;
const ownProto = JSON.parse('{"__proto__":{"admin":true},"plain":1}') as object;

it.each<[string, unknown]>([
  ["null", null],
  ["undefined", undefined],
  ["a string with a lone surrogate", "a\ud800b"],
  ["numbers JSON has no form for", [NaN, Infinity, -Infinity, -0]],
  ["a bigint", { id: 12345678901234567890n }],
  ["a nested object", { a: [{ b: undefined }, "", false], c: { d: null } }],
  ["an array with a hole", sparse],
  ["a member named __proto__", ownProto],
  ["dates", [new Date(5), new Date(NaN)]],
  ["a regular expression", /a\/b/giu],
  ["a map with object keys", new Map<unknown, unknown>([[{ k: 1 }, new Set([1, "x"])]])],
  ["a buffer", Uint8Array.of(0, 255, 7).buffer],
  ["a view on part of a buffer", new Uint16Array(Uint16Array.of(1, 2, 3, 4).buffer, 2, 2)],
  ["a data view", new DataView(Uint8Array.of(9, 8, 7).buffer, 1, 1)],
])("keeps %s", (_name, state) => {
  expect(roundTrip(state)).toStrictEqual(state);
});

it("keeps shared and circular references", () => {
  const shared = { n: 1 };
  const state: Record<string, unknown> = { a: shared, b: shared };
  state.self = state;
  const back = roundTrip(state) as typeof state;
  expect(back.a).toBe(back.b);
  expect(back.self).toBe(back);
});

it("gives no state for a type it cannot carry or text that is not its own", () => {
  expect(encodeHistoryState({ error: new Error("x") })).toBe(null);
  expect(decodeHistoryState("{")).toBe(null);
  expect(decodeHistoryState('[["map",5]]')).toBe(null);
});
