// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it } from "vitest";
import { buildDocument } from "../src/index.js";
import { DOMParser, type ParsedDocument, type ParsedElement } from "../src/parser.js";
import type { NodeBase } from "../src/node-base.js";
import { dom, liveDocument, nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

// The page's p, b, i and u have the ids 3 to 6, and the parsed em, s and text have 3 to 5. Reading
// the parsed s's id as one of the page's names b, which must never move.
const PAGE = "<p></p><b></b><i></i><u></u>";
const PARSED = "<em></em><s>text</s>";
const [P, B, I] = [FIRST_ID, FIRST_ID + 1, FIRST_ID + 2];

let parsed: ParsedDocument;

beforeEach(() => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new FakeDom(PAGE) as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  parsed = new DOMParser().parseFromString(PARSED, "text/html");
});

function pageNode(id: number): NodeBase {
  const node = nodeFor(id);
  if (!node) throw new Error(`no page node ${id}`);
  return node;
}

function parsedNode(name: string, from = parsed): ParsedElement {
  const node = from.querySelector(name);
  if (!node) throw new Error(`no parsed ${name}`);
  return node;
}

// Pages pass either document's nodes to any method, which the shim's own types do not allow.
// Calling by name keeps the test on that footing.
function call(target: object, method: string, ...args: unknown[]): unknown {
  const fn: unknown = Reflect.get(target, method);
  if (typeof fn !== "function") throw new Error(`no method ${method}`);
  return Reflect.apply(fn, target, args);
}

function errorOf(run: () => unknown): unknown {
  try {
    run();
  } catch (error) {
    return Reflect.get(Object(error), "name");
  }
  return "no error";
}

function pageChildren(id = BODY_ID): string {
  return Array.from(dom.childIds(id), (child) => pageNode(child).nodeName.toLowerCase()).join(" ");
}

function parsedChildren(from = parsed): string {
  const nodes = Array.from(parsedNode("body", from).childNodes);
  return nodes.map((node) => String(node?.nodeName).toLowerCase()).join(" ");
}

const fragmentOf = (node: ParsedElement): object => {
  const fragment = parsed.createDocumentFragment();
  fragment.appendChild(node);
  return fragment;
};

const insertions: Array<[string, (node: ParsedElement) => unknown, string]> = [
  ["appendChild", (s) => call(pageNode(BODY_ID), "appendChild", s), "p b i u s"],
  ["insertBefore", (s) => call(pageNode(BODY_ID), "insertBefore", s, pageNode(I)), "p b s i u"],
  ["replaceChild", (s) => call(pageNode(BODY_ID), "replaceChild", s, pageNode(I)), "p b s u"],
  ["before", (s) => call(pageNode(I), "before", s), "p b s i u"],
  ["after", (s) => call(pageNode(I), "after", s), "p b i s u"],
  ["replaceWith", (s) => call(pageNode(I), "replaceWith", s), "p b s u"],
  ["append of two nodes", (s) => call(pageNode(BODY_ID), "append", s, "x"), "p b i u s #text"],
  ["prepend", (s) => call(pageNode(BODY_ID), "prepend", s), "s p b i u"],
  ["replaceChildren", (s) => call(pageNode(BODY_ID), "replaceChildren", s), "s"],
  [
    "insertAdjacentElement",
    (s) => call(pageNode(I), "insertAdjacentElement", "beforebegin", s),
    "p b s i u",
  ],
  [
    "Range.insertNode",
    (s) => {
      const range = liveDocument().createRange();
      range.setStart(pageNode(BODY_ID), 2);
      call(range, "insertNode", s);
    },
    "p b s i u",
  ],
  [
    "insertBefore of a parsed fragment",
    (s) => call(pageNode(BODY_ID), "insertBefore", fragmentOf(s), pageNode(I)),
    "p b s i u",
  ],
  [
    "replaceChild with a parsed fragment",
    (s) => call(pageNode(BODY_ID), "replaceChild", fragmentOf(s), pageNode(I)),
    "p b s u",
  ],
];

it.each(insertions)("%s moves the parsed node and no page node", (_, insert, order) => {
  const moved = parsedNode("s");
  const text = moved.firstChild;
  expect(moved._id).toBe(B);
  Reflect.set(moved, "note", "kept");

  insert(moved);
  expect(pageChildren()).toBe(order);
  expect(parsedChildren()).toBe("em");
  expect(Reflect.get(moved, "note")).toBe("kept");
  expect(nodeFor(moved._id) === Object(moved)).toBe(true);
  expect(Reflect.get(moved, "parentNode") === pageNode(BODY_ID)).toBe(true);
  expect(Reflect.get(moved, "ownerDocument") === liveDocument()).toBe(true);
  expect(moved.firstChild === text && text?.parentNode === moved).toBe(true);
  expect(Reflect.get(text ?? {}, "ownerDocument") === liveDocument()).toBe(true);
});

it("a page node is no ancestor of a parsed node with its id", () => {
  const em = parsedNode("em");
  expect(em._id).toBe(P);
  call(pageNode(P), "replaceChildren", em);
  expect(pageChildren(P)).toBe("em");
});

it("a parsed node is no child of the page node that has its parent's id", () => {
  const em = parsedNode("em");
  const body = pageNode(BODY_ID);
  const fresh = liveDocument().createElement("q");
  expect(errorOf(() => call(body, "insertBefore", fresh, em))).toBe("NotFoundError");
  expect(errorOf(() => call(body, "replaceChild", fresh, em))).toBe("NotFoundError");
  expect(errorOf(() => call(body, "removeChild", em))).toBe("NotFoundError");
  expect(errorOf(() => call(parsedNode("body"), "removeChild", pageNode(P)))).toBe("NotFoundError");
  expect(pageChildren()).toBe("p b i u");
  expect(parsedChildren()).toBe("em s");
});

it("comparisons do not take equal ids of two documents for one node", () => {
  const em = parsedNode("em");
  expect(call(pageNode(BODY_ID), "contains", em)).toBe(false);
  expect(call(pageNode(P), "isSameNode", em)).toBe(false);
  const position = Number(call(pageNode(P), "compareDocumentPosition", em));
  expect(position & 1).toBe(1);
});

it("adoptNode moves a parsed node into the page before it is inserted", () => {
  const moved = parsedNode("s");
  expect(call(liveDocument(), "adoptNode", moved) === moved).toBe(true);
  expect(Reflect.get(moved, "ownerDocument") === liveDocument()).toBe(true);
  expect(Reflect.get(moved, "parentNode")).toBeNull();
  expect([pageChildren(), parsedChildren()]).toEqual(["p b i u", "em"]);
  call(pageNode(BODY_ID), "insertBefore", moved, pageNode(I));
  expect(pageChildren()).toBe("p b s i u");
});

it("a parsed document takes a page node by content, not by id", () => {
  call(pageNode(B), "appendChild", liveDocument().createTextNode("bold"));
  call(parsedNode("body"), "appendChild", pageNode(P));
  call(parsedNode("body"), "appendChild", pageNode(B));
  expect(pageChildren()).toBe("i u");
  expect(parsedChildren()).toBe("em s p b");
  expect(parsedNode("b").textContent).toBe("bold");
});

it("a parsed document takes a node of another parsed document", () => {
  const other = new DOMParser().parseFromString("<q>quote</q>", "text/html");
  const quote = parsedNode("q", other);
  expect(quote._id).toBe(parsedNode("em")._id);
  call(parsedNode("body"), "appendChild", quote);
  expect(parsedChildren()).toBe("em s q");
  expect(parsedChildren(other)).toBe("");
  expect(parsedNode("q") === quote && quote.parentNode === parsedNode("body")).toBe(true);
  expect(quote.ownerDocument === parsed).toBe(true);
});
