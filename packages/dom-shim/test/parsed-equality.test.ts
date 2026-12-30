// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { buildDocument } from "../src/index.js";
import { DOMParser, type ParsedDocument } from "../src/parser.js";
import { nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

const MARKUP = "<p>one</p><b></b>";

// Pages pass either document's nodes to any method, which the shim's own types do not allow.
// Calling by name keeps the test on that footing.
function isEqual(a: object | null, b: object | null): unknown {
  return Reflect.apply(Reflect.get(Object(a), "isEqualNode"), a, [b]);
}

function openPage(html: string): FakeDom {
  const fake = new FakeDom(html);
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = fake as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  return fake;
}

const parse = (html: string): ParsedDocument => new DOMParser().parseFromString(html, "text/html");

const trees: Array<[string, string, boolean]> = [
  ["the same tree", MARKUP, true],
  ["another text", "<p>two</p><b></b>", false],
  ["no text", "<p></p><b></b>", false],
  ["another element", "<p>one</p><i></i>", false],
  ["one element more", "<p>one</p><b></b><b></b>", false],
];

it.each(trees)("isEqualNode compares %s in a page and in parsed documents", (_, other, equal) => {
  openPage(MARKUP);
  const page = nodeFor(BODY_ID);
  const parsed = parse(other).body;
  expect(isEqual(page, parsed)).toBe(equal);
  expect(isEqual(parsed, page)).toBe(equal);
  expect(isEqual(parse(MARKUP).body, parsed)).toBe(equal);
});

const attributes: Array<[string, string, boolean]> = [
  ["the same attributes", "id=a class=b", true],
  ["the same attributes in another order", "class=b id=a", true],
  ["another value", "id=a class=c", false],
  ["another name", "id=a title=b", false],
  ["one attribute less", "id=a", false],
];

it.each(attributes)("isEqualNode compares %s", (_, list, equal) => {
  const fake = openPage("<p></p>");
  fake.setAttribute(FIRST_ID, "id", "a");
  fake.setAttribute(FIRST_ID, "class", "b");
  const parsed = parse("<p></p>").querySelector("p");
  for (const attribute of list.split(" ")) {
    const [name, value] = attribute.split("=");
    parsed?.setAttribute(name, value);
  }
  expect(isEqual(nodeFor(FIRST_ID), parsed)).toBe(equal);
  expect(isEqual(parsed, nodeFor(FIRST_ID))).toBe(equal);
});

it("isEqualNode compares parsed documents with their doctypes, and fragments", () => {
  openPage("");
  const html = parse("<!doctype html><p>one</p>");
  expect(isEqual(html, parse("<!doctype html><p>one</p>"))).toBe(true);
  expect(isEqual(html, parse("<!doctype svg><p>one</p>"))).toBe(false);
  expect(isEqual(html, parse("<p>one</p>"))).toBe(false);
  expect(isEqual(html, parse("<!doctype html><p>two</p>"))).toBe(false);
  expect(isEqual(html, null)).toBe(false);

  const [one, two] = [html.createDocumentFragment(), html.createDocumentFragment()];
  expect(isEqual(one, two)).toBe(true);
  two.appendChild(html.createTextNode("x"));
  expect(isEqual(one, two)).toBe(false);
});

it("a parsed text node has data, which a page can also set", () => {
  openPage("");
  const paragraph = parse("<p>one</p>").querySelector("p");
  const text = paragraph?.firstChild;
  expect(text?.data).toBe("one");
  if (text) text.data = "two";
  expect(paragraph?.textContent).toBe("two");
  expect(paragraph?.data).toBeUndefined();
});
