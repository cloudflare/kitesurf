// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it } from "vitest";
import { buildDocument } from "../src/index.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import type { NodeBase } from "../src/node-base.js";
import { DOMParser, type ParsedDocument, type ParsedElement } from "../src/parser.js";
import { liveDocument, nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

let observer: MutationObserverImpl;
let parsed: ParsedDocument;

function pageNode(id: number): NodeBase {
  const node = nodeFor(id);
  if (!node) throw new Error(`no page node ${id}`);
  return node;
}

function parsedDiv(): ParsedElement {
  const node = parsed.querySelector("div");
  if (!node) throw new Error("no parsed div");
  return node;
}

// Pages pass either document's nodes to any method, which the shim's own types do not allow.
// Calling by name keeps the test on that footing.
function call(target: object, method: string, ...args: unknown[]): unknown {
  return Reflect.apply(Reflect.get(target, method), target, args);
}

const observe = (target: object): unknown =>
  call(observer, "observe", target, { childList: true, subtree: true });

const recorded = (): string[] =>
  observer.takeRecords().map(({ target }) => target.nodeName.toLowerCase());

// The first node of the page's body and the first of the parsed one have the same id.
// Reading one for the other is what must not happen.
beforeEach(() => {
  const fake = new FakeDom("<p></p>");
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = fake as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  parsed = new DOMParser().parseFromString("<div></div>", "text/html");
  observer = new MutationObserverImpl(() => {});
});

afterEach(() => {
  observer.disconnect();
});

it("an observer of a parsed node hears nothing about the page node with its id", () => {
  expect(parsedDiv()._id).toBe(FIRST_ID);
  observe(parsedDiv());
  observe(parsed);
  pageNode(FIRST_ID).appendChild(liveDocument().createElement("b"));
  expect(recorded()).toEqual([]);
});

it("an observer follows a parsed node into the page, and can leave it there", () => {
  const div = parsedDiv();
  observe(div);
  observe(div);
  call(pageNode(BODY_ID), "appendChild", div);
  expect(recorded()).toEqual([]);
  call(div, "appendChild", liveDocument().createElement("b"));
  expect(recorded()).toEqual(["div"]);
  observe(div);
  call(div, "appendChild", liveDocument().createElement("i"));
  expect(recorded()).toEqual(["div"]);
  observer.disconnect();
  call(div, "appendChild", liveDocument().createElement("u"));
  expect(recorded()).toEqual([]);
});

it("only a node can be observed", () => {
  for (const target of [{}, null]) expect(() => observe(Object(target))).toThrow(TypeError);
});
