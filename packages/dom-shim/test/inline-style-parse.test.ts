// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import type { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { liveDocument } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

let page: FakeDom;

beforeAll(() => {
  page = new FakeDom();
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  buildDocument(page as unknown as Parameters<typeof buildDocument>[0], {
    pageUrl: "https://example.test/page",
    initialCookieString: "",
  });
});

beforeEach(() => {
  vi.stubGlobal("document", liveDocument());
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function makeElement(): Element {
  return liveDocument().createElement("div");
}

it("writes properties and changes one in place", () => {
  const el = makeElement();
  const properties: Array<[string, string]> = [
    ["color", "red"],
    ["width", "10px"],
    ["height", "20px"],
    ["top", "1px"],
    ["left", "2px"],
    ["transform", "scale(2)"],
    ["float", "left"],
    ["margin-top", "1px"],
    ["--x", "a b"],
  ];
  for (const [name, value] of properties) el.style.setProperty(name, value);

  const expectedKeys = [
    "color",
    "width",
    "height",
    "top",
    "left",
    "transform",
    "float",
    "marginTop",
    "--x",
  ];
  const expectedText =
    "color: red; width: 10px; height: 20px; top: 1px; left: 2px; " +
    "transform: scale(2); float: left; margin-top: 1px; --x: a b;";
  expect(Object.keys(el.style)).toEqual(expectedKeys);
  expect(el.style.cssText).toBe(expectedText);
  expect(el.getAttribute("style")).toBe(expectedText);

  for (const value of ["green", "yellow", "black", "white", "gray"]) {
    el.style.setProperty("color", value);
    expect(el.style.getPropertyValue("color")).toBe(value);
    expect(Object.keys(el.style)).toEqual(expectedKeys);
  }
  const finalText = expectedText.replace("color: red", "color: gray");
  expect(el.style.cssText).toBe(finalText);
  expect(el.getAttribute("style")).toBe(finalText);
});

it("keeps the old value when the handle rejects a value", () => {
  const el = makeElement();
  el.style.setProperty("color", "red");
  el.style.setProperty("color", "[");
  el.style.setProperty("nonsense", "red");
  expect(el.style.getPropertyValue("color")).toBe("red");
  expect(el.style.cssText).toBe("color: red;");
  expect(el.getAttribute("style")).toBe("color: red;");
});

it("stores the value the handle keeps in the declaration and the attribute", () => {
  const el = makeElement();
  el.style.setProperty("width", "1.0px");
  expect(el.style.getPropertyValue("width")).toBe("1.0px");
  expect(el.style.cssText).toBe("width: 1.0px;");
  expect(el.getAttribute("style")).toBe("width: 1.0px;");

  el.style.setProperty("width", "2.0px");
  expect(el.style.cssText).toBe("width: 2.0px;");
  expect(el.getAttribute("style")).toBe("width: 2.0px;");
});

it("re-reads the block after setAttribute between two writes", () => {
  const el = makeElement();
  el.style.setProperty("color", "red");
  el.setAttribute("style", "color: blue; width: 5px");
  expect(el.style.cssText).toBe("color: blue; width: 5px;");
  expect(el.getAttribute("style")).toBe("color: blue; width: 5px");

  el.style.setProperty("color", "green");
  expect(Object.keys(el.style)).toEqual(["color", "width"]);
  expect(el.style.cssText).toBe("color: green; width: 5px;");
  expect(el.getAttribute("style")).toBe("color: green; width: 5px;");
});

it("handles a removal followed by a write", () => {
  const el = makeElement();
  el.style.setProperty("color", "red");
  el.style.setProperty("width", "10px");
  expect(el.style.removeProperty("color")).toBe("red");
  expect(el.style.cssText).toBe("width: 10px;");
  expect(el.getAttribute("style")).toBe("width: 10px;");

  el.style.setProperty("color", "blue");
  expect(Object.keys(el.style)).toEqual(["width", "color"]);
  expect(el.style.cssText).toBe("width: 10px; color: blue;");
  expect(el.getAttribute("style")).toBe("width: 10px; color: blue;");

  el.style.setProperty("color", "");
  expect(el.style.cssText).toBe("width: 10px;");
  expect(el.getAttribute("style")).toBe("width: 10px;");
  el.style.setProperty("color", "green");
  expect(el.style.cssText).toBe("width: 10px; color: green;");
  expect(el.getAttribute("style")).toBe("width: 10px; color: green;");
});
