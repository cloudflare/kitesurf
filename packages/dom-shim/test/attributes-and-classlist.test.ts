// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { attrInstances } from "../src/registries.js";
import { elementFor, liveDocument } from "../src/state.js";
import { BODY_ID, FakeDom } from "./fake-dom.js";

let calls: string[] = [];
let page: FakeDom;

beforeAll(() => {
  page = new FakeDom();
  const handle = new Proxy(page, {
    get(_, name) {
      const member: unknown = Reflect.get(page, name);
      if (typeof member !== "function") return member;
      return (...args: unknown[]): unknown => {
        calls.push(String(name));
        return Reflect.apply(member, page, args);
      };
    },
  });
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  buildDocument(handle as unknown as Parameters<typeof buildDocument>[0], {
    pageUrl: "https://example.test/",
    initialCookieString: "",
  });
});

beforeEach(() => {
  vi.stubGlobal("document", liveDocument());
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function make(tag = "p"): Element {
  const element = liveDocument().createElement(tag);
  elementFor(BODY_ID)?.appendChild(element);
  return element;
}

it("reading attributes asks the core for nothing until it is used", () => {
  const reads: Array<(map: Element["attributes"]) => void> = [
    (map) => void map.length,
    (map) => void map[0],
    (map) => void map.getNamedItem("id"),
  ];
  for (const read of reads) {
    const element = make();
    element.setAttribute("id", "a");
    calls = [];
    const map = element.attributes;
    expect(element.attributes).toBe(map);
    expect(calls).toEqual([]);
    read(map);
    expect(calls).toContain("attributeList");
  }
});

it("attribute names and counts stay live without minting Attr objects", () => {
  const element = make();
  element.setAttribute("id", "a");
  const map = element.attributes;
  expect(map.length).toBe(1);
  expect("id" in map).toBe(true);
  expect(Reflect.ownKeys(map)).toEqual(["0", "id"]);
  expect(attrInstances.has(element)).toBe(false);
  element.setAttribute("title", "b");
  expect(map.length).toBe(2);
  expect(Reflect.ownKeys(map)).toEqual(["0", "1", "id", "title"]);
  element.removeAttribute("id");
  expect(map.length).toBe(1);
  expect("id" in map).toBe(false);
  element.setAttributeNS("urn:x", "x:y", "c");
  expect("x:y" in map).toBe(true);
  expect(Reflect.ownKeys(map)).toContain("x:y");
  expect(attrInstances.has(element)).toBe(false);
});

it("keeps Attr identity across writes and releases removed Attrs", () => {
  const element = make();
  element.setAttribute("id", "a");
  const map = element.attributes;
  const attr = map.getNamedItem("id");
  if (!attr) throw new Error("missing id attribute");
  expect(map[0]).toBe(attr);
  expect(element.getAttributeNode("id")).toBe(attr);
  element.setAttribute("id", "b");
  expect(attr.value).toBe("b");
  attr.value = "c";
  expect(element.getAttribute("id")).toBe("c");
  element.removeAttribute("id");
  expect(attr.ownerElement).toBeNull();
  element.setAttribute("id", "d");
  const next = element.getAttributeNode("id");
  expect(next).not.toBe(attr);
  expect(next?.value).toBe("d");
});

it("replaces Attr nodes without changing the previous value", () => {
  const element = make();
  element.setAttribute("id", "old");
  const map = element.attributes;
  const previous = map.getNamedItem("id");
  if (!previous) throw new Error("missing id attribute");
  const next = liveDocument().createAttribute("id");
  next.value = "new";
  expect(map.setNamedItem(next)).toBe(previous);
  expect(previous.ownerElement).toBeNull();
  expect(previous.value).toBe("old");
  expect(map.getNamedItem("id")).toBe(next);
  const replacement = liveDocument().createAttribute("id");
  replacement.value = "other";
  expect(element.setAttributeNode(replacement)).toBe(next);
  expect(next.ownerElement).toBeNull();
  expect(next.value).toBe("new");
  expect(element.getAttributeNode("id")).toBe(replacement);
});

it("iterating attributes snapshots so removing each visits all of them", () => {
  const element = make();
  element.setAttribute("a", "1");
  element.setAttribute("b", "2");
  const map = element.attributes;
  const names: string[] = [];
  for (const attr of map) {
    names.push(attr.name);
    element.removeAttributeNode(attr);
  }
  expect(names).toEqual(["a", "b"]);
  expect(map.length).toBe(0);
});

it("prototype members win over same-named attributes and detached methods fail safely", () => {
  const element = make();
  element.setAttribute("item", "x");
  element.setAttribute("length", "y");
  element.setAttribute("toString", "z");
  const map = element.attributes;
  expect(typeof map.item).toBe("function");
  expect(map.length).toBe(3);
  expect(typeof map.toString).toBe("function");
  expect(map.getNamedItem("item")?.value).toBe("x");
  expect(map.getNamedItem("length")?.value).toBe("y");
  expect(map.getNamedItem("toString")?.value).toBe("z");
  const proto = Object.getPrototypeOf(map);
  const attr = liveDocument().createAttribute("x");
  expect(() => proto.setNamedItem(attr)).toThrow(TypeError);
  expect(() => proto.getNamedItem("x")).toThrow(TypeError);
  expect(() => Reflect.apply(Reflect.get(proto, "item"), proto, [0])).toThrow(TypeError);
  expect(() => Reflect.get(proto, "length")).toThrow(TypeError);
  expect(() => Reflect.apply(Reflect.get(proto, "setNamedItem"), {}, [attr])).toThrow(TypeError);
  expect(() => Reflect.get(Object.create(map), "length")).toThrow(TypeError);
});

it("getNamedItem and removeNamedItem fold HTML attribute names", () => {
  const element = make();
  element.setAttribute("data-x", "1");
  const map = element.attributes;
  expect(map.getNamedItem("DATA-X")?.value).toBe("1");
  expect(map.removeNamedItem("DATA-X")?.value).toBe("1");
  expect(map.length).toBe(0);
});

it("hides uppercase attribute names only for HTML elements in HTML documents", () => {
  const html = make();
  html.setAttributeNS(null, "Foo", "x");
  expect(Reflect.ownKeys(html.attributes)).toEqual(["0"]);
  expect(Reflect.getOwnPropertyDescriptor(html.attributes, "Foo")).toBeUndefined();
  const svg = liveDocument().createElementNS("http://www.w3.org/2000/svg", "svg");
  elementFor(BODY_ID)?.appendChild(svg);
  svg.setAttributeNS(null, "Foo", "x");
  expect(Reflect.ownKeys(svg.attributes)).toContain("Foo");
});

it("classList reflects the class attribute and keeps identity", () => {
  const element = make();
  const list = element.classList;
  expect(element.classList).toBe(list);
  element.setAttribute("class", "x y");
  expect(list.value).toBe("x y");
  list.value = "a b";
  expect(element.getAttribute("class")).toBe("a b");
  expect([list.length, list.item(0), list.contains("a")]).toEqual([2, "a", true]);
  list.add("c");
  expect(list.value).toBe("a b c");
  list.remove("a");
  expect(list.value).toBe("b c");
  expect(list.toggle("b")).toBe(false);
  expect(list.replace("c", "d")).toBe(true);
  expect(list.value).toBe("d");
  expect(list.contains("d")).toBe(true);
  expect(list.item(5)).toBeNull();
});

it("removing tokens leaves an absent class attribute absent", () => {
  const element = make();
  element.classList.remove("a");
  expect(element.hasAttribute("class")).toBe(false);
});

it("classList iteration, expandos, and brand checks follow the proxy contract", () => {
  const element = make();
  element.setAttribute("class", "a b");
  const list = element.classList;
  expect(Reflect.get(list, "values")).toBe(Array.prototype.values);
  expect(Reflect.get(list, "keys")).toBe(Array.prototype.keys);
  expect(Reflect.get(list, "entries")).toBe(Array.prototype.entries);
  expect(Reflect.get(list, "forEach")).toBe(Array.prototype.forEach);
  expect(Reflect.get(list, Symbol.iterator)).toBe(Array.prototype[Symbol.iterator]);
  expect(Array.from(list)).toEqual(["a", "b"]);
  expect(Reflect.set(list, "expando", 1)).toBe(true);
  expect(Reflect.get(list, "expando")).toBe(1);
  expect(Reflect.ownKeys(list)).toContain("expando");
  Object.defineProperty(list, "defined", { value: 2, configurable: true });
  expect(Reflect.get(list, "defined")).toBe(2);
  expect(() => Object.defineProperty(list, "0", { value: "x" })).toThrow(TypeError);
  expect(Reflect.set(list, "0", "x")).toBe(false);
  expect(() => list.supports("x")).toThrow(TypeError);
  expect(() => Reflect.set(Object.create(list), "value", "x")).toThrow(TypeError);
  const anchor = liveDocument().createElement("a");
  expect(anchor.relList?.supports("noopener")).toBe(true);
  expect(anchor.relList?.supports("bogus")).toBe(false);
  void element.attributes;
  void element.classList;
  expect(Reflect.ownKeys(element)).not.toContain("_attrFlatCacheSeq");
});
