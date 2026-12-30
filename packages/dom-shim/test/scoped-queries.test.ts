// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it, vi } from "vitest";

const fake = vi.hoisted(() => ({
  // The local name of each node by id. Node 0 is the queried element and the others are below it,
  // so the ids double as document order.
  names: ["section", "p", "b", "p", "linearGradient"],
  queries: [] as string[],
  wrapped: [] as number[],
}));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  const matches = (selector: string): number[] => {
    if (selector === "!") throw new Error("bad selector");
    const names = selector.split(",");
    return [1, 2, 3, 4].filter((id) => names.includes("*") || names.includes(fake.names[id]));
  };
  const dom = {
    querySelectorInSubtree(_root: number, selector: string): number {
      fake.queries.push(`first ${selector}`);
      return matches(selector)[0] ?? -1;
    },
    querySelectorAllInSubtree(_root: number, selector: string): number[] {
      fake.queries.push(`all ${selector}`);
      return matches(selector);
    },
  };
  return {
    ...actual,
    get filterByQualifiedName() {
      return actual.filterByQualifiedName;
    },
    get dom() {
      return dom;
    },
  };
});

import { ELEMENT_NODE, HTML_NS } from "../src/constants.js";
import { Element, InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import {
  makeHtmlCollection,
  makeTreeCollection,
  scopedQueryElements,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import type { NodeBase } from "../src/node-base.js";
import { noteWasmNameHoldsPrefix, resetRegistries, tagNameSelector } from "../src/registries.js";
import {
  setMakeHtmlCollection,
  setMakeTreeCollection,
  setNodeFor,
  setScopedQueries,
} from "../src/state.js";

let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  const cached = wrappers.get(id);
  if (cached) return cached;
  const localName = fake.names[id];
  if (localName === undefined) return null;
  fake.wrapped.push(id);
  const Cls = resolveElementClass(localName, HTML_NS);
  const info = {
    nodeType: ELEMENT_NODE,
    nodeName: localName.toUpperCase(),
    localName,
    nodeValue: "",
  };
  const node = new Cls(id, info, InternalElementCtorToken);
  wrappers.set(id, node);
  return node;
}

function scope(): Element {
  const node = nodeFor(0);
  if (!(node instanceof Element)) throw new Error("expected Element wrapper");
  fake.wrapped.length = 0;
  return node;
}

beforeEach(() => {
  resetRegistries();
  wrappers = new Map();
  fake.queries.length = 0;
  fake.wrapped.length = 0;
  setNodeFor(nodeFor);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeTreeCollection(makeTreeCollection);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll, scopedQueryElements);
});

it("querySelector asks for the first match and wraps nothing else", () => {
  const found = scope().querySelector("p");
  expect(found).toBe(nodeFor(1));
  expect(fake.wrapped).toEqual([1]);
  expect(fake.queries).toEqual(["first p"]);
  expect(scope().querySelector("i")).toBeNull();
});

it("querySelector validates a pseudo-element selector but matches nothing", () => {
  expect(scope().querySelector("*,p::before")).toBeNull();
  expect(fake.queries).toEqual(["first *,p::before"]);
  expect(fake.wrapped).toEqual([]);
});

it.each(["!", { toString: () => "!" }])("querySelector reports a rejected selector", (selector) => {
  const root = scope();
  let thrown: unknown;
  try {
    Reflect.apply(root.querySelector, root, [selector]);
  } catch (error) {
    thrown = error;
  }
  expect(thrown).toBeInstanceOf(DOMException);
  expect(thrown).toHaveProperty("name", "SyntaxError");
});

it.each([
  ["p", "all p"],
  ["P", "all P,p"],
])("getElementsByTagName(%s) wraps only elements of that name", (name, query) => {
  const list = scope().getElementsByTagName(name);
  expect(fake.queries).toEqual([]);
  expect(list.length).toBe(2);
  expect(list[0]).toBe(nodeFor(1));
  expect(list[1]).toBe(nodeFor(3));
  expect(fake.queries).toEqual([query]);
  expect(fake.wrapped).toEqual([1, 3]);
});

it("getElementsByTagNameNS wraps only elements of that local name", () => {
  const list = scope().getElementsByTagNameNS(HTML_NS, "b");
  expect(list.length).toBe(1);
  expect(list[0]).toBe(nodeFor(2));
  expect(fake.wrapped).toEqual([2]);
});

it("falls back to every element for a name no type selector covers", () => {
  expect(tagNameSelector("linearGradient")).toBe("linearGradient,lineargradient");
  expect(tagNameSelector("my-element_2")).toBe("my-element_2");
  for (const name of ["*", "", "1a", "-a", "a:b", "a,b", "a b", " a", "a\n", "\u212a", "\u00e9"]) {
    expect(tagNameSelector(name)).toBe("*");
  }
  noteWasmNameHoldsPrefix();
  expect(tagNameSelector("p")).toBe("*");
  resetRegistries();
  expect(tagNameSelector("p")).toBe("p");
});
