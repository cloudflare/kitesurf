// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { attrInstances, attributesCache } from "../src/registries.js";
import { liveDocument } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

type Dataset = Record<PropertyKey, unknown>;

beforeAll(() => {
  const page = new FakeDom();
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
});

beforeEach(() => {
  vi.stubGlobal("document", liveDocument());
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function make(tag = "div", ns?: string): Element {
  return ns === undefined
    ? liveDocument().createElement(tag)
    : liveDocument().createElementNS(ns, tag);
}

function datasetOf(element: Element): Dataset {
  const dataset = element.dataset as Dataset | undefined;
  if (!dataset) throw new Error("element has no dataset");
  return dataset;
}

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return String(Reflect.get(Object(error), "name"));
  }
  return "no error";
}

it("dataset keeps identity for HTML, SVG, and MathML elements only", () => {
  const html = make("div");
  expect(html.dataset).toBe(html.dataset);
  expect(html.dataset).toBeDefined();
  const svg = make("svg", "http://www.w3.org/2000/svg");
  expect(svg.dataset).toBe(svg.dataset);
  expect(svg.dataset).toBeDefined();
  const math = make("math", "http://www.w3.org/1998/Math/MathML");
  expect(math.dataset).toBe(math.dataset);
  expect(math.dataset).toBeDefined();
  const other = make("x", "urn:other");
  expect(other.dataset).toBeUndefined();
});

it("dataset enumeration reads attribute names without minting Attr or NamedNodeMap objects", () => {
  const el = make("div");
  el.setAttribute("data-a", "1");
  el.setAttribute("title", "t");
  el.setAttribute("data-b-c", "2");
  el.setAttribute("data-d", "");
  const dataset = datasetOf(el);
  expect(Object.keys(dataset)).toEqual(["a", "bC", "d"]);
  expect(Object.entries(dataset)).toEqual([
    ["a", "1"],
    ["bC", "2"],
    ["d", ""],
  ]);
  expect(Object.getOwnPropertyDescriptor(dataset, "d")).toEqual({
    value: "",
    writable: true,
    enumerable: true,
    configurable: true,
  });
  expect(attrInstances.has(el)).toBe(false);
  expect(attributesCache.has(el)).toBe(false);
});

it("dataset enumeration keeps order and deletion moves re-added keys", () => {
  const el = make("div");
  el.setAttribute("data-a", "1");
  el.setAttribute("data-b-c", "2");
  el.setAttribute("data-d", "");
  const dataset = datasetOf(el);
  expect(Object.keys(dataset)).toEqual(["a", "bC", "d"]);
  dataset.a = "9";
  expect(el.getAttribute("data-a")).toBe("9");
  expect(Object.keys(dataset)).toEqual(["a", "bC", "d"]);
  expect(Reflect.deleteProperty(dataset, "bC")).toBe(true);
  expect(el.hasAttribute("data-b-c")).toBe(false);
  expect(Object.keys(dataset)).toEqual(["a", "d"]);
  dataset.bC = "3";
  expect(Object.keys(dataset)).toEqual(["a", "d", "bC"]);
  expect(Reflect.deleteProperty(dataset, "missing")).toBe(true);
});

it("dataset skips uppercase names, round-trips dashes, and rejects invalid names", () => {
  const el = make("div");
  const dataset = datasetOf(el);
  dataset.Foo = "1";
  dataset["a-"] = "2";
  dataset["a-B"] = "3";
  dataset[""] = "4";
  expect(el.getAttribute("data--foo")).toBe("1");
  expect(el.getAttribute("data-a-")).toBe("2");
  expect(el.getAttribute("data-a--b")).toBe("3");
  expect(el.getAttribute("data-")).toBe("4");
  expect(Object.keys(dataset)).toEqual(["Foo", "a-", "a-B", ""]);
  expect([
    Reflect.get(dataset, "Foo"),
    Reflect.get(dataset, "a-"),
    Reflect.get(dataset, "a-B"),
    Reflect.get(dataset, ""),
  ]).toEqual(["1", "2", "3", "4"]);
  expect(["Foo" in dataset, "a-" in dataset, "a-B" in dataset, "" in dataset]).toEqual([
    true,
    true,
    true,
    true,
  ]);
  expect(Reflect.deleteProperty(dataset, "Foo")).toBe(true);
  expect(Reflect.deleteProperty(dataset, "a-")).toBe(true);
  expect(Reflect.deleteProperty(dataset, "a-B")).toBe(true);
  expect(Reflect.deleteProperty(dataset, "")).toBe(true);
  expect(Object.keys(dataset)).toEqual([]);

  const upper = make("div");
  upper.setAttributeNS(null, "data-Cap", "5");
  const upperDataset = datasetOf(upper);
  expect(Object.keys(upperDataset)).toEqual([]);
  for (const key of ["cap", "Cap"]) {
    expect(Reflect.get(upperDataset, key)).toBeUndefined();
    expect(key in upperDataset).toBe(false);
    expect(Object.getOwnPropertyDescriptor(upperDataset, key)).toBeUndefined();
  }

  const invalid = make("div");
  invalid.setAttribute("data-a-b", "keep");
  const invalidDataset = datasetOf(invalid);
  for (const key of ["a-b", "-a"]) {
    expect(errorName(() => Reflect.set(invalidDataset, key, "x"))).toBe("SyntaxError");
    expect(errorName(() => Reflect.defineProperty(invalidDataset, key, { value: "x" }))).toBe(
      "SyntaxError",
    );
    expect(Reflect.get(invalidDataset, key)).toBeUndefined();
    expect(key in invalidDataset).toBe(false);
    expect(Reflect.deleteProperty(invalidDataset, key)).toBe(true);
  }
  expect(invalid.hasAttribute("data-a-b")).toBe(true);
});

it("dataset supports defineProperty, preventExtensions, receivers, symbols, and setPrototypeOf", () => {
  const el = make("div");
  el.setAttribute("data-x", "1");
  const dataset = datasetOf(el);
  expect(Reflect.defineProperty(dataset, "x", { value: "7" })).toBe(true);
  expect(el.getAttribute("data-x")).toBe("7");
  expect(Reflect.defineProperty(dataset, "x", { value: "8", writable: false })).toBe(true);
  expect(el.getAttribute("data-x")).toBe("8");
  expect(Reflect.defineProperty(dataset, "x", { value: "9", enumerable: false })).toBe(true);
  expect(el.getAttribute("data-x")).toBe("9");
  expect(Reflect.defineProperty(dataset, "x", {})).toBe(true);
  expect(el.getAttribute("data-x")).toBe("undefined");
  expect(Reflect.defineProperty(dataset, "fresh", {})).toBe(true);
  expect(el.getAttribute("data-fresh")).toBe("undefined");

  el.setAttribute("data-x", "before");
  // A proxy cannot return true for a non-configurable property absent from its target.
  expect(Reflect.defineProperty(dataset, "x", { value: "keep", configurable: false })).toBe(false);
  expect(el.getAttribute("data-x")).toBe("before");
  expect(
    Reflect.defineProperty(dataset, "x", {
      get() {
        return "g";
      },
    }),
  ).toBe(false);
  expect(el.getAttribute("data-x")).toBe("before");

  expect(Reflect.preventExtensions(dataset)).toBe(false);
  expect(() => Object.preventExtensions(dataset)).toThrow(TypeError);
  expect(() => Object.freeze(dataset)).toThrow(TypeError);
  expect(() => Object.seal(dataset)).toThrow(TypeError);
  expect(Object.isExtensible(dataset)).toBe(true);
  expect(Object.keys(dataset)).toContain("x");

  const sym = Symbol("keep");
  expect(Reflect.set(dataset, sym, 9)).toBe(true);
  expect(Object.getOwnPropertySymbols(dataset)).toEqual([sym]);
  expect(Reflect.get(dataset, sym)).toBe(9);
  expect(Reflect.deleteProperty(dataset, sym)).toBe(true);
  expect(Object.getOwnPropertySymbols(dataset)).toEqual([]);

  const defaultProto = Object.getPrototypeOf(dataset);
  const customProto = { marker: "custom" };
  Object.setPrototypeOf(dataset, customProto);
  expect(Object.getPrototypeOf(dataset)).toBe(customProto);
  expect(Reflect.get(dataset, "marker")).toBe("custom");
  expect(Reflect.set(dataset, sym, 1)).toBe(true);
  expect(Reflect.deleteProperty(dataset, sym)).toBe(true);
  expect(Object.getPrototypeOf(dataset)).toBe(customProto);
  Object.setPrototypeOf(dataset, defaultProto);
  expect(Object.getPrototypeOf(dataset)).toBe(defaultProto);

  const child: Record<string, string> = Object.create(dataset);
  child.k = "v";
  expect(child.k).toBe("v");
  expect(el.hasAttribute("data-k")).toBe(false);
  const other: Record<string, string> = {};
  expect(Reflect.set(dataset, "m", "n", other)).toBe(true);
  expect(other.m).toBe("n");
  expect(el.hasAttribute("data-m")).toBe(false);
});

it("dataset data attributes shadow prototype members", () => {
  const el = make("div");
  const dataset = datasetOf(el);
  const inherited = Reflect.get(dataset, "toString");
  expect(typeof inherited).toBe("function");
  el.setAttribute("data-to-string", "override");
  expect(Reflect.get(dataset, "toString")).toBe("override");
  expect(Reflect.deleteProperty(dataset, "toString")).toBe(true);
  expect(Reflect.get(dataset, "toString")).toBe(inherited);
});
