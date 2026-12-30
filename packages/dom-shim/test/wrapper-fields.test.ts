// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterAll, beforeAll, expect, it, vi } from "vitest";
import { bumpMutationSeq } from "../src/mutations/seq.js";
import { DOMParser } from "../src/parser.js";
import { liveDocument, nodeFor, nodePeek } from "../src/state.js";
import { openPage, pageElement } from "./custom-element-page.js";
import type { FakeDom } from "./fake-dom.js";

const PAGE = "<section><p></p><span></span></section>";

let fake: FakeDom;

beforeAll(() => {
  ({ fake } = openPage(PAGE));
});
afterAll(() => vi.unstubAllGlobals());

const get = (node: object, name: string): unknown => Reflect.get(node, name);

const call = (target: object, method: string, ...args: unknown[]): unknown =>
  Reflect.apply(Reflect.get(target, method), target, args);

it("own properties of Element, TextNode, and CommentNode stay minimal", () => {
  const doc = liveDocument();
  const div = doc.createElement("div");
  const tr = doc.createElement("tr");
  const text = doc.createTextNode("hi");
  const comment = doc.createComment("c");
  expect(Reflect.ownKeys(div)).toEqual(["_id", "_info"]);
  expect(Reflect.ownKeys(tr)).toEqual(["_id", "_info"]);
  expect(Reflect.ownKeys(text)).toEqual(["_id", "_textData", "_textDataSeq"]);
  expect(text.nodeType).toBe(3);
  expect(text.nodeName).toBe("#text");
  expect(text.data).toBe("hi");
  expect(Reflect.ownKeys(comment)).toEqual(["_id", "_info"]);
  expect(comment.data).toBe("c");
});

it("parsed document and page with equal ids do not mix parent or attribute caches, including adoption both ways", () => {
  const pageSection = pageElement(3);
  const pageP = pageElement(4);
  const pageSpan = pageElement(5);
  const parsedDoc = new DOMParser().parseFromString(
    "<section><p></p><span></span></section>",
    "text/html",
  );
  const parsedSection = parsedDoc.querySelector("section");
  const parsedP = parsedDoc.querySelector("p");
  const parsedSpan = parsedDoc.querySelector("span");
  if (!parsedSection || !parsedP || !parsedSpan) throw new Error("missing parsed nodes");
  expect(parsedP._id).toBe(pageP._id);
  parsedP.setAttribute("title", "parsed-a");
  parsedSpan.setAttribute("title", "parsed-b");

  pageP.setAttribute("title", "page-only");
  expect(get(pageP, "parentNode") === pageSection).toBe(true);
  expect(get(parsedP, "parentNode") === parsedSection).toBe(true);
  expect(get(pageP, "nextSibling") === pageSpan).toBe(true);
  expect(get(parsedP, "nextSibling") === parsedSpan).toBe(true);
  expect(pageP.getAttribute("title")).toBe("page-only");
  expect(parsedP.getAttribute("title")).toBe("parsed-a");
  expect(pageP.attributes.length).toBe(1);
  expect(parsedP.attributes.length).toBe(1);

  pageP.setAttribute("title", "page-mutated");
  expect(parsedP.getAttribute("title")).toBe("parsed-a");
  expect(pageP.getAttribute("title")).toBe("page-mutated");
  parsedP.setAttribute("title", "parsed-mutated");
  expect(pageP.getAttribute("title")).toBe("page-mutated");
  expect(parsedP.getAttribute("title")).toBe("parsed-mutated");

  const body = liveDocument().body;
  if (!body) throw new Error("no page body");
  call(liveDocument(), "adoptNode", parsedP);
  call(body, "appendChild", parsedP);
  const parsedBody = parsedDoc.body;
  if (!parsedBody) throw new Error("no parsed body");
  call(parsedDoc, "adoptNode", pageP);
  call(parsedBody, "appendChild", pageP);

  expect(get(parsedP, "parentNode") === body).toBe(true);
  expect(get(parsedP, "nextSibling")).toBe(null);
  expect(parsedP.getAttribute("title")).toBe("parsed-mutated");
  expect(get(pageP, "parentNode") === parsedBody).toBe(true);
  expect(get(pageP, "nextSibling")).toBe(null);
  expect(pageP.getAttribute("title")).toBe("page-mutated");
  expect(get(pageSection, "nextSibling") === parsedP).toBe(true);
  expect(get(parsedSection, "nextSibling") === pageP).toBe(true);
  expect(get(pageSpan, "parentNode") === pageSection).toBe(true);
  expect(get(parsedSpan, "parentNode") === parsedSection).toBe(true);
});

it("parentNode and sibling walks invalidate on tree mutation", () => {
  const doc = liveDocument();
  const a = doc.createElement("div");
  const b = doc.createElement("div");
  const c1 = doc.createElement("span");
  const c2 = doc.createElement("span");
  a.append(c1, c2);
  doc.body?.append(a, b);
  expect(a.firstChild === c1).toBe(true);
  expect(c1.nextSibling === c2).toBe(true);
  expect(c1.parentNode === a).toBe(true);
  b.appendChild(c1);
  expect(c1.parentNode === b).toBe(true);
  expect(c1.nextSibling).toBe(null);
  expect(a.firstChild === c2).toBe(true);
  expect(c2.parentNode === a).toBe(true);
  expect(c2.previousSibling).toBe(null);
});

it("attrFlat side cache invalidates per node and bounds retention at 128", () => {
  const elements = Array.from({ length: 200 }, (_, i) => {
    const el = liveDocument().createElement("div");
    el.setAttribute("title", `a${i}`);
    return el;
  });
  elements.forEach((el, i) => {
    expect(el.getAttribute("title")).toBe(`a${i}`);
    el.setAttribute("title", `b${i}`);
    expect(el.getAttribute("title")).toBe(`b${i}`);
    el.removeAttribute("title");
    expect(el.getAttribute("title")).toBe(null);
    el.setAttribute("title", `c${i}`);
    fake.setAttribute(el._id, "title", `d${i}`);
    bumpMutationSeq({ attribute: "title", node: el._id });
    expect(el.getAttribute("title")).toBe(`d${i}`);
  });
  elements.forEach((el, i) => {
    expect(el.getAttribute("title")).toBe(`d${i}`);
    el.removeAttribute("title");
    expect(el.getAttribute("title")).toBe(null);
  });
});

it("empty attribute caches invalidate for plain elements and named-access proxies", () => {
  const div = liveDocument().createElement("div");
  const form = liveDocument().createElement("form");
  expect(div.getAttribute("title")).toBe(null);
  expect(form.getAttribute("title")).toBe(null);

  fake.setAttribute(div._id, "title", "x");
  bumpMutationSeq({ attribute: "title", node: div._id });
  expect(div.getAttribute("title")).toBe("x");
  fake.setAttribute(form._id, "title", "x");
  bumpMutationSeq({ attribute: "title", node: form._id });
  expect(form.getAttribute("title")).toBe("x");

  div.setAttribute("title", "y");
  expect(div.getAttribute("title")).toBe("y");
  form.setAttribute("title", "y");
  expect(form.getAttribute("title")).toBe("y");
});

it("empty attribute cache misses do not evict non-empty entries", () => {
  const cached = liveDocument().createElement("div");
  cached.setAttribute("title", "keep");
  expect(cached.getAttribute("title")).toBe("keep");

  for (let i = 0; i < 200; i++) {
    const empty = liveDocument().createElement("div");
    expect(empty.getAttribute("title")).toBe(null);
  }

  fake.setAttribute(cached._id, "title", "backing");
  expect(cached.getAttribute("title")).toBe("keep");
});

it("nodeFor and nodePeek keep wrapper identity across mutations without _typeCheckSeq", () => {
  const el = liveDocument().createElement("div");
  liveDocument().body?.appendChild(el);
  Reflect.set(el, "note", "kept");
  bumpMutationSeq("text");
  expect(nodeFor(el._id) === el).toBe(true);
  const peeked = nodePeek(el._id, 0);
  expect(Array.isArray(peeked) && (peeked as unknown[])[0] === el).toBe(true);
  expect(Reflect.get(el, "note")).toBe("kept");

  const text = liveDocument().createTextNode("hi");
  text.data = "local";
  expect(text.data).toBe("local");
  fake.setNodeText(text._id, "external");
  bumpMutationSeq("data");
  expect(text.data).toBe("external");
});
