// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it } from "vitest";
import { buildDocument } from "../src/index.js";
import { DOMRectList } from "../src/element/rect.js";
import { DOMParser } from "../src/parser.js";
import { liveDocument, nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

const [P, TEXT] = [FIRST_ID, FIRST_ID + 1];

let calls: number[][] = [];
let numbers: number[] = [];

beforeEach(() => {
  calls = [];
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new FakeDom("<p>text</p>") as unknown as Parameters<typeof buildDocument>[0];
  const read = (...args: number[]) => {
    calls.push(args);
    return numbers;
  };
  buildDocument(handle, {
    pageUrl: "https://example.test/",
    initialCookieString: "",
    getClientRectsByAuthId: read,
    getRangeRects: read,
  });
});

// Calling by name lets a test pass nodes that the shim's own types do not allow.
// A page is on the same footing.
function call(target: object, method: string, ...args: unknown[]): unknown {
  const fn: unknown = Reflect.get(target, method);
  if (typeof fn !== "function") throw new Error(`no method ${method}`);
  return Reflect.apply(fn, target, args);
}

function fromTextToBody(): object {
  const range = liveDocument().createRange();
  call(range, "setStart", nodeFor(TEXT), 1);
  call(range, "setEnd", nodeFor(BODY_ID), 1);
  return range;
}

function plain(value: unknown): number[][] {
  const rects = value instanceof DOMRectList ? [...value] : [value];
  const keys = ["x", "y", "width", "height"];
  return rects.map((rect) => keys.map((key) => Reflect.get(Object(rect), key)));
}

it("reads a range in one call, whatever is in it", () => {
  numbers = [0, 3, 12, 24, 0, 33, 48, 24];
  expect(plain(call(fromTextToBody(), "getClientRects"))).toEqual([
    [0, 3, 12, 24],
    [0, 33, 48, 24],
  ]);
  expect(calls).toEqual([[TEXT, 1, BODY_ID, 1]]);
});

it("bounds the rects that are not empty, or gives the first one", () => {
  const bounds = () => plain(call(fromTextToBody(), "getBoundingClientRect"));
  numbers = [36, 3, 0, 24, 0, 33, 12, 24, 20, 40, 10, 30];
  expect(bounds()).toEqual([[0, 33, 30, 37]]);
  numbers = [36, 3, 0, 24, 12, 33, 0, 24];
  expect(bounds()).toEqual([[36, 3, 0, 24]]);
  numbers = [];
  expect(bounds()).toEqual([[0, 0, 0, 0]]);
});

it("does not look for the nodes of a parsed document in the page", () => {
  numbers = [1, 2, 3, 4];
  const parsed = new DOMParser().parseFromString("<b>text</b>", "text/html");
  const range = liveDocument().createRange();
  call(range, "selectNode", parsed.querySelector("b"));
  expect(plain(call(range, "getClientRects"))).toEqual([]);
  expect(plain(call(range, "getBoundingClientRect"))).toEqual([[0, 0, 0, 0]]);
  expect(calls).toEqual([]);
});

it("lists every rect of an element", () => {
  const paragraph = nodeFor(P);
  if (!paragraph) throw new Error("no paragraph");
  numbers = [36, 3, 48, 24, 0, 33, 108, 24];
  expect(plain(call(paragraph, "getClientRects"))).toEqual([
    [36, 3, 48, 24],
    [0, 33, 108, 24],
  ]);
  numbers = [];
  expect(plain(call(paragraph, "getClientRects"))).toEqual([]);
  expect(calls).toEqual([[P], [P]]);
});
