// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, beforeEach, expect, it } from "vitest";
import { activationListenerNodeIds } from "../src/events/dispatch.js";
import { KsEvent } from "../src/events/event.js";
import { buildDocument } from "../src/index.js";
import { KsEventTarget, type NodeBase } from "../src/node-base.js";
import { DOMParser, type ParsedDocument, type ParsedElement } from "../src/parser.js";
import { nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

let parsed: ParsedDocument;
let node: ParsedElement;

function pageNode(id: number): NodeBase {
  const found = nodeFor(id);
  if (!found) throw new Error(`no page node ${id}`);
  return found;
}

// Moves the parsed node into the page. The shim's types keep the two documents apart, which pages
// do not, so the call goes by name.
const move = (): unknown =>
  Reflect.apply(Reflect.get(pageNode(BODY_ID), "appendChild"), pageNode(BODY_ID), [node]);

function parsedNode(name: string): ParsedElement {
  const found = parsed.querySelector(name);
  if (!found) throw new Error(`no parsed ${name}`);
  return found;
}

// The shim binds the attribute writes of its first document, so the file has one page. Its first
// node has the id of each parsed section, and what is stored for one could reach the other.
beforeAll(() => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new FakeDom("<p></p>") as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
});

beforeEach(() => {
  parsed = new DOMParser().parseFromString("<section><i>text</i></section>", "text/html");
  node = parsedNode("section");
});

// Each row takes the member's object from the node once and returns what writes through it.
// The last column is the attribute that this leaves.
const members: Array<[string, (node: ParsedElement) => () => void, string]> = [
  [
    "classList",
    ({ classList }) =>
      () => {
        classList.add("a", "b", "c");
        classList.remove("a");
        classList.toggle("b");
        classList.toggle("d", true);
        classList.replace("c", "e");
      },
    "class=e d",
  ],
  [
    "dataset",
    ({ dataset = {} }) =>
      () => {
        Object.assign(dataset, { iconName: "x", old: "y" });
        Reflect.deleteProperty(dataset, "old");
      },
    "data-icon-name=x",
  ],
  [
    "style",
    ({ style }) =>
      () => {
        style.setProperty("color", "red");
      },
    "style=color: red;",
  ],
];

const attributesOf = (element: ParsedElement): string =>
  Array.from(element.attributes, ({ name, value }) => `${name}=${value}`).join(" ");

it.each(members)("%s of a parsed node writes to it, also after the move", (_, take, text) => {
  const write = take(node);
  write();
  expect(attributesOf(node)).toBe(text);
  node.removeAttribute(text.slice(0, text.indexOf("=")));
  move();
  expect(attributesOf(node)).toBe("");
  write();
  expect(attributesOf(node)).toBe(text);
});

it("a style declaration follows the attribute that the parsed node gets", () => {
  const { style } = node;
  style.setProperty("color", "red");
  node.setAttribute("style", "width: 1px");
  style.setProperty("height", "2px");
  expect(attributesOf(node)).toBe("style=width: 1px; height: 2px;");
  expect([node.style === style, node.classList === node.classList]).toEqual([true, true]);
});

it("an event goes through the parsed tree and no page node", () => {
  const log: string[] = [];
  const listen = (target: KsEventTarget, name: string) => {
    target.addEventListener("click", () => log.push(`${name} capture`), true);
    target.addEventListener("click", (event) => log.push(`${name} ${event.eventPhase}`));
  };
  listen(parsed, "document");
  listen(node, "section");
  listen(parsedNode("i"), "i");
  listen(pageNode(FIRST_ID), "page");
  let path: unknown[] = [];
  parsed.addEventListener("click", (event) => (path = event.composedPath()));

  const event = new KsEvent("click", { bubbles: true });
  expect(parsedNode("i").dispatchEvent(event)).toBe(true);
  expect(log).toEqual([
    "document capture",
    "section capture",
    "i capture",
    "i 2",
    "section 3",
    "document 3",
  ]);
  expect(path.map((target) => Reflect.get(Object(target), "nodeName"))).toEqual([
    "I",
    "SECTION",
    "BODY",
    "HTML",
    "#document",
  ]);
  expect(event.target).toBe(parsedNode("i"));
});

it("a listener moves with its node, and leaves as it would have before", () => {
  const log: string[] = [];
  const removed = () => log.push("removed");
  const abort = new AbortController();
  node.addEventListener("click", () => log.push("kept"));
  node.addEventListener("click", () => log.push("once"), { once: true });
  node.addEventListener("click", removed);
  node.addEventListener("click", () => log.push("aborted"), { signal: abort.signal as never });
  move();
  node.removeEventListener("click", removed);
  abort.abort();
  expect(activationListenerNodeIds()).toContain(node._id);

  node.dispatchEvent(new KsEvent("click"));
  node.dispatchEvent(new KsEvent("click"));
  expect(log).toEqual(["kept", "once", "kept"]);
});

it("a listener can cancel an event of a parsed node", () => {
  node.addEventListener("click", (event) => event.preventDefault());
  const event = new KsEvent("click", { bubbles: true, cancelable: true });
  expect(parsedNode("i").dispatchEvent(event)).toBe(false);
  for (const target of [parsed, node, parsed.createDocumentFragment()]) {
    expect(target).toBeInstanceOf(KsEventTarget);
  }
});
