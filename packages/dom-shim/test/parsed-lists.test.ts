// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, beforeEach, expect, it } from "vitest";
import { buildDocument } from "../src/index.js";
import { DOMParser, type ParsedDocument, type ParsedElement } from "../src/parser.js";
import { parsedHandle } from "../src/registries.js";
import { nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

let parsed: ParsedDocument;

beforeAll(() => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new FakeDom("<p></p>") as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
});

beforeEach(() => {
  parsed = new DOMParser().parseFromString("", "text/html");
});

function pageNode(id: number): object {
  const found = nodeFor(id);
  if (!found) throw new Error(`no page node ${id}`);
  return found;
}

const move = (node: ParsedElement): unknown =>
  Reflect.apply(Reflect.get(pageNode(BODY_ID), "appendChild"), pageNode(BODY_ID), [node]);

it("lists of a parsed node are live, and go with it into the page", () => {
  const list = parsed.createElement("ul");
  const { childNodes, children } = list;
  const items = list.getElementsByTagName("li");
  list.append(parsed.createElement("li"), "t", parsed.createElement("li"));
  expect([childNodes.length, children.length, items.length]).toEqual([3, 2, 2]);
  expect([list.childNodes === childNodes, list.children === children]).toEqual([true, true]);
  items[0]?.remove();
  expect([childNodes.length, children.item(0), items.item(1)]).toEqual([2, items[0], null]);
  move(list);
  expect([childNodes.length, children.length, items.length]).toEqual([2, 1, 1]);
  list.lastChild?.remove();
  expect([childNodes.length, children.length, items.length]).toEqual([1, 0, 0]);
});

it("an element has one map of its attributes", () => {
  const link = parsed.createElement("a");
  link.setAttribute("title", "t");
  const { attributes } = link;
  const title = link.getAttributeNode("title");
  if (!title) throw new Error("the element has no title");
  link.setAttribute("rel", "r");
  expect([link.attributes === attributes, attributes.length]).toEqual([true, 2]);
  title.value = "u";
  expect(link.getAttribute("title")).toBe("u");
  expect(link.getAttributeNode("title")).toBe(title);
  expect(link.removeAttributeNode(title)).toBe(title);
  expect([attributes.length, title.ownerElement]).toEqual([1, null]);
  expect(() => link.removeAttributeNode(title)).toThrow("not an attribute");
  const page = pageNode(FIRST_ID);
  expect(Reflect.get(page, "attributes")).toBe(Reflect.get(page, "attributes"));
});

// XML keeps the capitals of a name, and an element can take it into an HTML document. A removal by
// name folds them.
it("an attribute with capitals can be removed as a node", () => {
  const image = parsed.createElement("img");
  parsedHandle(image)?.setAttribute(image._id, "ONERROR", "x");
  image.removeAttribute("ONERROR");
  expect(image.attributes).toHaveLength(1);
  for (const attribute of image.attributes) image.removeAttributeNode(attribute);
  expect(image.attributes).toHaveLength(0);
});
