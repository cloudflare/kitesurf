// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Attribute tree order, parentless outerHTML and attribute-node argument checks.

import { beforeEach, describe, expect, it, vi } from "vitest";
import type { DocumentImpl } from "../src/document.js";
import { HTMLElement } from "../src/element/index.js";
import { FakeDom, resetTestDom } from "./media-dom-harness.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    // The collection classes are assigned after this snapshot is taken.
    get AttrCls() {
      return actual.AttrCls;
    },
    get filterByQualifiedName() {
      return actual.filterByQualifiedName;
    },
    get makeStyleSheetStub() {
      return actual.makeStyleSheetStub;
    },
  };
});

const fakeDom = new FakeDom();
let page: DocumentImpl;
let body: HTMLElement;

beforeEach(() => {
  const dom = resetTestDom(fakeDom, { holder, scopedQueries: true });
  page = dom.page;
  body = dom.makeElement("body");
  fakeDom.appendChildNode(0, body._id);
});

function makeElement(tag: string): HTMLElement {
  const element = page.createElement(tag);
  if (!(element instanceof HTMLElement)) throw new Error("expected an HTMLElement");
  return element;
}

// Page code can pass arguments of the wrong type, which the signature forbids.
function call(target: object, method: string, args: unknown[]): unknown {
  const fn: unknown = Reflect.get(target, method);
  if (typeof fn !== "function") throw new Error(method + " is missing");
  return Reflect.apply(fn, target, args);
}

describe("compareDocumentPosition", () => {
  it("places attributes after their element and before its children", () => {
    const element = body.appendChild(makeElement("div"));
    const child = element.appendChild(makeElement("p"));
    element.setAttribute("a", "1");
    element.setAttribute("b", "2");
    const first = element.getAttributeNode("a");
    const second = element.getAttributeNode("b");
    if (!first || !second) throw new Error("expected both attributes");
    expect(element.compareDocumentPosition(first)).toBe(20);
    expect(first.compareDocumentPosition(element)).toBe(10);
    expect(child.compareDocumentPosition(first)).toBe(2);
    expect(first.compareDocumentPosition(child)).toBe(4);
    expect(first.compareDocumentPosition(second)).toBe(36);
    expect(second.compareDocumentPosition(first)).toBe(34);
  });
});

describe("outerHTML", () => {
  it("ignores an element with no parent", () => {
    const lone = makeElement("div");
    expect(() => {
      lone.outerHTML = "<b></b>";
    }).not.toThrow();
    expect(lone.childNodes.length).toBe(0);
  });
});

describe("attribute node methods", () => {
  it("reject anything that is not an Attr", () => {
    const element = makeElement("div");
    for (const bad of [makeElement("span"), {}, null, undefined]) {
      expect(() => call(element, "setAttributeNode", [bad])).toThrow(TypeError);
      expect(() => call(element, "removeAttributeNode", [bad])).toThrow(TypeError);
    }
    const attr = page.createAttribute("k");
    attr.value = "1";
    expect(element.setAttributeNode(attr)).toBeNull();
    expect(element.getAttribute("k")).toBe("1");
    expect(element.removeAttributeNode(attr)).toBe(attr);
    expect(attr.ownerElement).toBeNull();
  });
});
