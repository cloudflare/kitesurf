// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// What a selection costs may not depend on how long the page is. Every read of the core counts,
// and a list of nodes counts once for each of them.

import { beforeEach, expect, it } from "vitest";
import { buildDocument } from "../src/index.js";
import { getSelection } from "../src/range.js";
import { liveDocument, nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

type Point = [paragraph: number, offset: number];

const TEXT = "one two";
let reads = 0;

function counted(dom: FakeDom): Parameters<typeof buildDocument>[0] {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  return new Proxy(dom, {
    get(target, name) {
      const value: unknown = Reflect.get(target, name);
      if (typeof value !== "function") return value;
      return (...args: unknown[]) => {
        const result: unknown = Reflect.apply(value, target, args);
        reads += 1 + (Array.isArray(result) ? result.length : 0);
        return result;
      };
    },
  }) as unknown as Parameters<typeof buildDocument>[0];
}

// A paragraph and its text have ids next to each other.
const textId = (paragraph: number) => FIRST_ID + 1 + 2 * paragraph;

// Every text has one line, and they are below each other.
function open(count: number): void {
  buildDocument(counted(new FakeDom(`<p>${TEXT}</p>`.repeat(count))), {
    pageUrl: "https://example.test/",
    initialCookieString: "",
    getCaretBeside: (id, offset, lines, goal) => {
      const column = Number.isNaN(goal) ? offset : goal;
      return [id + 2 * lines, column, column];
    },
    getCaretLine: (id) => [id, 0, TEXT.length, 0],
  });
}

function select([paragraph, offset]: Point, [end, endOffset]: Point): void {
  const [from, to] = [nodeFor(textId(paragraph)), nodeFor(textId(end))];
  if (!from || !to) throw new Error("no such text");
  getSelection().setBaseAndExtent(from, offset, to, endOffset);
}

function place(): Point {
  const { focusNode, focusOffset } = getSelection();
  const id: unknown = focusNode && Reflect.get(focusNode, "_id");
  return [(Number(id) - FIRST_ID - 1) / 2, focusOffset];
}

function countReads(run: () => void): number {
  const before = reads;
  run();
  return reads - before;
}

beforeEach(() => {
  reads = 0;
});

it.each<[string, Point, Point]>([
  ["character", [20, 4], [20, 2]],
  ["word", [21, 3], [19, 4]],
  ["line", [21, 3], [19, 3]],
  ["lineboundary", [20, 7], [20, 0]],
  ["paragraph", [21, 3], [19, 3]],
  ["paragraphboundary", [20, 7], [20, 0]],
  ["sentence", [20, 7], [20, 0]],
  ["documentboundary", [-1, 7], [0, 0]],
])("moves by a %s without reading the page", (granularity, next, previous) => {
  const start: Point = granularity === "word" ? [20, 7] : [20, 3];
  const costs = [2_000, 8_000].map((count) => {
    open(count);
    select(start, start);
    getSelection().modify("move", "forward", granularity);
    const last = next[0] < 0 ? count - 1 : next[0];
    expect(place()).toEqual([last, next[1]]);
    const back: Point = granularity === "word" ? [20, 0] : start;
    return ["move", "extend"].map((alter) => {
      select(back, back);
      return countReads(() => {
        getSelection().modify(alter, "backward", granularity);
        expect(place()).toEqual(previous);
      });
    });
  });
  expect(costs[0]).toEqual(costs[1]);
  expect(costs[0][0]).toBeGreaterThan(0);
});

it("gives the text of a short range without reading the page", () => {
  const [short, long] = [2_000, 8_000].map((count) => {
    open(count);
    select([22, 3], [20, 4]);
    return countReads(() => {
      expect(getSelection().toString()).toBe("two\n\none two\n\none");
    });
  });
  expect(short).toBeGreaterThan(0);
  expect(short).toBe(long);
});

it("selects from either end, and in elements by the index of a child", () => {
  open(5);
  const body = nodeFor(BODY_ID);
  if (!body) throw new Error("no body");
  const texts = [
    [body, 1, body, 3],
    [body, 3, body, 1],
  ] as const;
  for (const [from, start, to, end] of texts) {
    getSelection().setBaseAndExtent(from, start, to, end);
    expect(getSelection().toString()).toBe(`${TEXT}\n\n${TEXT}`);
  }
  const range = liveDocument().createRange();
  range.setStart(body, 4);
  range.setEnd(body, 5);
  getSelection().removeAllRanges();
  getSelection().addRange(range);
  expect(getSelection().toString()).toBe(TEXT);
});
