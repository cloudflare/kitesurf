// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { buildDocument } from "../src/index.js";
import { getInternals, getInternalState } from "../src/internal-state.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import type { NodeBase } from "../src/node-base.js";
import { liveDocument, nodeFor } from "../src/state.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

const HTML_ID = 1;
const [B, I] = [FIRST_ID + 1, FIRST_ID + 2];

function pageNode(id: number): NodeBase {
  const node = nodeFor(id);
  if (!node) throw new Error(`no page node ${id}`);
  return node;
}

const make = (name: string): NodeBase => liveDocument().createElement(name);
const names = (nodes: Iterable<NodeBase>): string =>
  Array.from(nodes, (node) => node.nodeName.toLowerCase()).join(" ");
const bodyNames = (): string => names(pageNode(BODY_ID).childNodes);

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return String(Reflect.get(Object(error), "name"));
  }
  return "no error";
}

beforeEach(() => {
  const fake = new FakeDom("<p></p><b></b><i></i><u></u>");
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = fake as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
});

afterEach(() => {
  getInternals().notifyConnected = undefined;
  getInternalState().afterScriptInsert = null;
  getInternalState().afterIframeInsert = null;
  vi.unstubAllGlobals();
});

const replacements: Array<[string, () => unknown, string]> = [
  ["replaceWith of one node", () => pageNode(B).replaceWith(make("q")), "p q i u"],
  ["replaceWith of two nodes", () => pageNode(B).replaceWith(make("q"), make("s")), "p q s i u"],
  ["replaceWith of nothing", () => pageNode(B).replaceWith(), "p i u"],
  ["replaceWith of the next sibling", () => pageNode(B).replaceWith(pageNode(I)), "p i u"],
  [
    "replaceChild with a fragment",
    () => {
      const fragment = liveDocument().createDocumentFragment();
      fragment.append(make("q"), make("s"));
      pageNode(BODY_ID).replaceChild(fragment, pageNode(B));
    },
    "p q s i u",
  ],
];

// A range that starts after the replaced node starts where that node was: its removal moves the
// range back, and what is then inserted there goes behind it.
it.each(replacements)("%s removes before it inserts, in one record", (_, replace, order) => {
  const range = liveDocument().createRange();
  range.setStart(pageNode(BODY_ID), 2);
  const observer = new MutationObserverImpl(() => {});
  observer.observe(pageNode(BODY_ID), { childList: true });
  replace();
  const records = observer
    .takeRecords()
    .filter(({ removedNodes }) => removedNodes[0] !== nodeFor(I));
  expect(bodyNames()).toBe(order);
  expect(range.startOffset).toBe(1);
  expect(records.map(({ removedNodes }) => names(removedNodes))).toEqual(["b"]);
});

it("replaceChild moves a node iterator off the node that it removes", () => {
  const iterator = liveDocument().createNodeIterator(pageNode(BODY_ID));
  while (iterator.nextNode() && iterator.referenceNode !== pageNode(B));
  pageNode(BODY_ID).replaceChild(make("q"), pageNode(B));
  expect(iterator.referenceNode?.nodeName).toBe("P");
});

it("replaceChild connects the new node and loads its script or frame", () => {
  const seen: string[] = [];
  getInternals().notifyConnected = (node) => {
    seen.push(`connected ${Reflect.get(node, "nodeName")}`);
  };
  getInternalState().afterScriptInsert = (info) => {
    seen.push(`script ${Reflect.get(Object(info), "source")}`);
  };
  getInternalState().afterIframeInsert = (frame) => {
    seen.push(`frame ${Reflect.get(Object(frame), "nodeName")}`);
  };
  const script = make("script");
  script.append("run()");
  seen.length = 0;
  pageNode(BODY_ID).replaceChild(script, pageNode(B));
  pageNode(BODY_ID).replaceChild(make("iframe"), pageNode(I));
  expect(seen.sort()).toEqual([
    "connected IFRAME",
    "connected SCRIPT",
    "frame IFRAME",
    "script run()",
  ]);
});

it("a document takes no second root, and a refused replacement changes nothing", () => {
  const doc = liveDocument();
  const comment = doc.createComment("");
  doc.appendChild(comment);
  const text = doc.createDocumentFragment();
  text.append("text");
  expect(errorName(() => doc.replaceChild(make("q"), comment))).toBe("HierarchyRequestError");
  expect(errorName(() => comment.replaceWith(make("q")))).toBe("HierarchyRequestError");
  expect(errorName(() => doc.replaceChild(text, comment))).toBe("HierarchyRequestError");
  expect(comment.parentNode).toBe(doc);

  const root = make("html");
  pageNode(HTML_ID).replaceWith(root);
  expect(root.parentNode).toBe(doc);
  expect(pageNode(HTML_ID).parentNode).toBeNull();
});

it("Range.deleteContents leaves the removed nodes without a parent", () => {
  const range = liveDocument().createRange();
  range.setStart(pageNode(BODY_ID), 1);
  range.setEnd(pageNode(BODY_ID), 3);
  range.deleteContents();
  expect(bodyNames()).toBe("p u");
  expect([pageNode(B).parentNode, pageNode(I).parentNode]).toEqual([null, null]);
});

const siblingReplacements: Array<[string, () => void, string]> = [
  [
    "replaceChild with the next sibling",
    () => pageNode(BODY_ID).replaceChild(pageNode(I), pageNode(B)),
    "p i u",
  ],
  [
    "replaceChild with the previous sibling",
    () => pageNode(BODY_ID).replaceChild(pageNode(B), pageNode(I)),
    "p b u",
  ],
  ["replaceWith with the next sibling", () => pageNode(B).replaceWith(pageNode(I)), "p i u"],
  ["replaceWith with the previous sibling", () => pageNode(I).replaceWith(pageNode(B)), "p b u"],
  [
    "replaceChild with itself",
    () => pageNode(BODY_ID).replaceChild(pageNode(B), pageNode(B)),
    "p b i u",
  ],
  ["replaceWith with itself", () => pageNode(B).replaceWith(pageNode(B)), "p b i u"],
];

it.each(siblingReplacements)("%s keeps the expected order", (_, run, order) => {
  run();
  expect(bodyNames()).toBe(order);
});

it("replaceWith on a detached node is a no-op", () => {
  const detached = make("div");
  const fresh = make("span");
  detached.replaceWith(fresh);
  expect(detached.parentNode).toBeNull();
  expect(fresh.parentNode).toBeNull();
  expect(bodyNames()).toBe("p b i u");
});

it("replacing text next to text keeps both text nodes", () => {
  const body = pageNode(BODY_ID);
  const old = liveDocument().createTextNode("old");
  const left = liveDocument().createTextNode("left");
  const right = liveDocument().createTextNode("right");
  body.replaceChildren(left, old, right);
  const fresh = liveDocument().createTextNode("new");
  body.replaceChild(fresh, old);
  expect(body.childNodes.length).toBe(3);
  expect(body.textContent).toBe("leftnewright");
  expect(old.parentNode).toBeNull();
  body.replaceChild(old, fresh);
  expect(body.childNodes.length).toBe(3);
  expect(body.textContent).toBe("leftoldright");
  const another = liveDocument().createTextNode("!");
  right.replaceWith(another);
  expect(body.childNodes.length).toBe(3);
  expect(body.textContent).toBe("leftold!");
});

it("replaceWith of a throwing object on a detached node does nothing", () => {
  const detached = make("div");
  const bad = {
    toString(): string {
      throw new Error("toString should not run");
    },
  };
  expect(() => Reflect.apply(detached.replaceWith, detached, [bad])).not.toThrow();
});
