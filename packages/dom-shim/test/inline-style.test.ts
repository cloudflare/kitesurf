// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { Element } from "../src/element/index.js";
import { KsEvent } from "../src/events/event.js";
import { buildDocument } from "../src/index.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import { elementFor, liveDocument } from "../src/state.js";
import { BODY_ID, FakeDom } from "./fake-dom.js";

type Style = Element["style"] &
  Record<"color" | "height" | "left" | "top" | "transform" | "width", string>;

// The types of the shim leave the CSS properties out, which are names of a proxy.
const styleOf = (element: Element): Style => element.style as Style;

const FRAMES = 5;

// The names of the calls into wasm. The shim binds the attribute calls to the first document of
// the process, so the file has one page and each test makes its own elements.
let calls: string[] = [];
let page: FakeDom;
let observer: MutationObserverImpl | null = null;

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
  observer?.disconnect();
  observer = null;
  vi.unstubAllGlobals();
});

function make(style?: string): Element {
  const element = liveDocument().createElement("p");
  elementFor(BODY_ID)?.appendChild(element);
  if (style !== undefined) element.setAttribute("style", style);
  return element;
}

const read = (style: Style, name: string): unknown => Reflect.get(style, name);
const write = (style: Style, name: string, value: unknown): boolean =>
  Reflect.set(style, name, value);

const clickHandler = (row: Element): unknown => Reflect.get(row, "onclick");
const setClickHandler = (row: Element, handler: (() => void) | null): boolean =>
  Reflect.set(row, "onclick", handler);

function observe(target: Element): MutationObserverImpl {
  observer = new MutationObserverImpl(() => {});
  observer.observe(target, { attributes: true, attributeOldValue: true });
  return observer;
}

const steps: Array<[name: string, call: string, step: (style: Style, frame: number) => void]> = [
  ["a property", "setInlineStyleProperty", (style, i) => (style.left = `${i}px`)],
  ["the transform", "setInlineStyleProperty", (style, i) => (style.transform = `scale(${i})`)],
  [
    "a custom property",
    "setInlineStyleProperty",
    (style, i) => style.setProperty("--x", String(i)),
  ],
  ["cssText", "setInlineStyleText", (style, i) => (style.cssText = `left: ${i}px; top: 1px`)],
];

it.each(steps)("%s costs one call per element and frame", (_, call, step) => {
  for (const count of [200, 800]) {
    const styles = Array.from({ length: count }, () => styleOf(make("color: red; width: 1px")));
    // The first use of a name asks the core what it is. That is once for the page, so it is not
    // part of the cost of a write.
    step(styleOf(make()), 0);
    calls = [];
    for (let frame = 1; frame <= FRAMES; frame++) {
      for (const style of styles) step(style, frame);
    }
    expect(calls.length).toBe(count * FRAMES);
    expect(new Set(calls)).toEqual(new Set([call]));
  }
});

it("repeated reads are cached without more wasm calls", () => {
  const styles = Array.from({ length: 200 }, () => styleOf(make("color: red; width: 1px")));
  const probe = styleOf(make());
  void ("width" in probe);
  void ("height" in probe);
  calls = [];
  for (let frame = 1; frame <= FRAMES; frame++) {
    for (const style of styles) {
      expect(style.width).toBe("1px");
      expect(style.height).toBe("");
      expect(style.getPropertyValue("color")).toBe("red");
    }
  }
  expect(calls.length).toBe(200 * 3);
  expect(new Set(calls)).toEqual(new Set(["inlineStyleValue"]));
});

it("descriptor lookups query the property and reuse the read cache", () => {
  const style = styleOf(make("color: red; width: 1px; top: 2px; left: 3px; --x: 4"));
  void ("width" in style);
  void ("height" in style);
  void ("--x" in style);
  write(style, "mark", 7);
  calls = [];
  const declared = { value: "1px", writable: true, enumerable: true, configurable: true };
  expect(Object.getOwnPropertyDescriptor(style, "width")).toEqual(declared);
  expect(Object.getOwnPropertyDescriptor(style, "width")).toEqual(declared);
  expect(calls).toEqual(["inlineStyleValue"]);
  expect(Object.getOwnPropertyDescriptor(style, "height")).toBeUndefined();
  expect(Object.getOwnPropertyDescriptor(style, "height")).toBeUndefined();
  expect(calls).toEqual(["inlineStyleValue", "inlineStyleValue"]);
  const custom = { value: "4", writable: true, enumerable: true, configurable: true };
  expect(Object.getOwnPropertyDescriptor(style, "--x")).toEqual(custom);
  expect(Object.getOwnPropertyDescriptor(style, "--x")).toEqual(custom);
  expect(calls).toEqual(["inlineStyleValue", "inlineStyleValue", "inlineStyleValue"]);
  expect(Object.getOwnPropertyDescriptor(style, "length")).toBeUndefined();
  expect(Object.getOwnPropertyDescriptor(style, "mark")?.value).toBe(7);
  expect(calls.length).toBe(3);
});

it("style mutations invalidate only the element they change", () => {
  const a = make("width: 1px; color: red");
  const b = make("width: 2px");
  expect(styleOf(a).width).toBe("1px");
  expect(styleOf(b).width).toBe("2px");
  a.setAttribute("class", "hot");
  styleOf(b).width = "9px";
  calls = [];
  expect(styleOf(a).width).toBe("1px");
  expect(calls).toEqual([]);
  expect(styleOf(b).width).toBe("9px");
  expect(calls).toEqual(["inlineStyleValue"]);
  const style = styleOf(a);
  style.width = "3px";
  expect(style.width).toBe("3px");
  style.setProperty("width", "4px");
  expect(style.width).toBe("4px");
  style.removeProperty("width");
  expect(style.width).toBe("");
  style.cssText = "width: 5px";
  expect(style.width).toBe("5px");
  a.setAttribute("style", "width: 6px");
  expect(style.width).toBe("6px");
  a.removeAttribute("style");
  expect(style.width).toBe("");
  a.setAttributeNS(null, "style", "width: 7px");
  expect(style.width).toBe("7px");
  a.removeAttributeNS(null, "style");
  expect(style.width).toBe("");
  a.setAttribute("style", "width: 8px");
  const attr = a.getAttributeNode("style");
  if (attr === null) throw new Error("missing style attribute");
  attr.value = "width: 9px";
  expect(style.width).toBe("9px");
  const clone = a.cloneNode(true) as Element;
  expect(styleOf(clone).width).toBe("9px");
  styleOf(clone).width = "10px";
  expect(style.width).toBe("9px");
  expect(styleOf(clone).width).toBe("10px");
  a.innerHTML = "<span style='width: 11px'></span>";
  expect(style.width).toBe("9px");
});

it("an element that gave out its style asks the core for nothing until it is used", () => {
  const element = make("color: red");
  calls = [];
  const style = styleOf(element);
  expect(element.style).toBe(style);
  expect(calls).toEqual([]);
});

it("the core is asked once what a name is, whichever element has it", () => {
  const styles = [make(), make(), make()].map(styleOf);
  calls = [];
  for (const style of styles) {
    const state = { of: style };
    write(style, "someLibraryState", state);
    // A deep comparison would read the names of the style itself.
    expect(read(style, "someLibraryState")).toBe(state);
  }
  expect(calls).toEqual(["styleNameKinds"]);
});

it("only the names of properties reach the declarations", () => {
  const element = make();
  const style = styleOf(element);
  for (const name of ["marginTop", "height", "cssFloat", "webkitTransform", "-webkit-transform"]) {
    expect(write(style, name, "1px")).toBe(true);
    expect(name in style).toBe(true);
  }
  const text = "margin-top: 1px; height: 1px; float: 1px; -webkit-transform: 1px;";
  expect(element.getAttribute("style")).toBe(text);
  // `size` is one of a page rule, `src` of a font face, and no object has the dashed form without
  // its first dash.
  const others = ["mark", "size", "src", "webkit-transform", "msTransform", "Color", "_gsap", "7"];
  for (const name of others) {
    expect([name in style, read(style, name)]).toEqual([false, undefined]);
    write(style, name, 1);
    expect([name in style, read(style, name)]).toEqual([true, 1]);
  }
  expect(element.getAttribute("style")).toBe(text);
  expect(style.length).toBe(4);
});

it("the declared properties are the first keys and what the page added follows", () => {
  const style = styleOf(make("margin-top: 1px; --x: 2; color: red"));
  const mark = Symbol("mark");
  write(style, "mark", 1);
  Reflect.set(style, mark, 2);
  expect(Reflect.ownKeys(style)).toEqual(["marginTop", "--x", "color", "mark", mark]);
  expect({ ...style }).toMatchObject({ marginTop: "1px", color: "red", mark: 1 });
  expect(["color" in style, "width" in style, "--x" in style]).toEqual([true, true, false]);
  expect(Array.from(style)).toEqual(["margin-top", "--x", "color"]);
  expect([style[0], style[3], style.item(3)]).toEqual(["margin-top", undefined, ""]);
  expect(Reflect.deleteProperty(style, "color")).toBe(true);
  expect(Reflect.deleteProperty(style, "mark")).toBe(true);
  expect(Reflect.ownKeys(style)).toEqual(["marginTop", "--x", mark]);
});

it("the attribute and the declarations follow each other", () => {
  const element = make("color:red");
  const style = styleOf(element);
  expect(element.getAttribute("style")).toBe("color:red");
  style.top = "1px";
  expect(element.getAttribute("style")).toBe("color: red; top: 1px;");
  element.setAttribute("style", "left: 2px");
  expect([style.cssText, style.color, style.left]).toEqual(["left: 2px;", "", "2px"]);
  element.removeAttribute("style");
  expect([style.length, style.cssText, element.style === style]).toEqual([0, "", true]);
  style.setProperty("color", "red", "important");
  expect(element.getAttribute("style")).toBe("color: red !important;");
  expect(style.getPropertyPriority("color")).toBe("important");
  expect(style.getPropertyValue("color")).toBe("red");
  style.color = "";
  expect(element.getAttribute("style")).toBe("");
});

it("each change is one record with the text before it, and other writes are none", () => {
  const element = make("color:red");
  const style = styleOf(element);
  const records = observe(element);
  const oldValues = (): unknown[] => records.takeRecords().map(({ oldValue }) => oldValue);
  style.top = "1px";
  style.removeProperty("color");
  style.cssText = "left: 1px";
  expect(oldValues()).toEqual(["color:red", "color: red; top: 1px;", "top: 1px;"]);
  style.left = "1px";
  style.left = "[";
  style.setProperty("left", "2px", "urgent");
  style.removeProperty("color");
  write(style, "mark", 1);
  expect(oldValues()).toEqual([]);
  expect(style.left).toBe("1px");
});

it("a record that needs no text before it does not make one", () => {
  const element = make("color: red");
  observer = new MutationObserverImpl(() => {});
  observer.observe(element, { attributes: true });
  const style = styleOf(element);
  style.top = "0";
  calls = [];
  style.top = "1px";
  // The record needs the wrapper of the element, which asks for the parent. Nothing reads text.
  expect(calls).toEqual(["setInlineStyleProperty", "parentId"]);
  expect(observer.takeRecords().map(({ oldValue }) => oldValue)).toEqual([null, null]);
});

it("elements share the listener behind an event handler, and each calls its own", () => {
  const rows = [make(), make()];
  const seen: unknown[] = [];
  const click = (row: Element): boolean => row.dispatchEvent(new KsEvent("click"));
  rows.forEach((row, index) => {
    setClickHandler(row, function (this: unknown) {
      seen.push([index, this === row]);
    });
  });
  rows.forEach(click);
  expect(seen.splice(0)).toEqual([
    [0, true],
    [1, true],
  ]);
  const second = (): void => void seen.push("second");
  setClickHandler(rows[0], second);
  expect(clickHandler(rows[0])).toBe(second);
  setClickHandler(rows[1], null);
  expect(clickHandler(rows[1])).toBe(null);
  rows.forEach(click);
  expect(seen).toEqual(["second"]);
});

it("a handler that the page took away does not come back from the attribute", () => {
  const row = make();
  const seen: string[] = [];
  vi.stubGlobal("fromAttribute", () => seen.push("attribute"));
  // As the parser leaves it, for the first event to install. setAttribute would do that at once,
  // before the page has its say.
  page.nodes[row._id].attributes.push("onclick", "fromAttribute()");
  setClickHandler(row, () => void seen.push("own"));
  setClickHandler(row, null);
  row.addEventListener("click", () => seen.push("listener"));
  row.dispatchEvent(new KsEvent("click"));
  expect(seen).toEqual(["listener"]);
  expect(clickHandler(row)).toBe(null);
});
