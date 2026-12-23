// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import {
  DocumentFragmentImpl,
  makeChildrenCollection,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { DOCUMENT_FRAGMENT_NODE, ELEMENT_NODE } from "../src/constants.js";
import * as ce from "../src/custom-element-registry-idl.js";
import { DocumentImpl } from "../src/document.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import { DOMParser } from "../src/parser.js";
import { cache, fragmentIds, nodeOwnerDoc } from "../src/registries.js";
import { installTreeMutationHooks } from "../src/index.js";
import * as state from "../src/state.js";
import { installWindow } from "../src/window.js";
import { FakeDom, createNodeFactory } from "./forms-fake-dom.js";

class MoveDom extends FakeDom {
  removed = 0;
  // The parser builds an independent handle from `dom.constructor`; a string argument parses
  // the one document shape this test moves nodes in.
  constructor(selectorMatching: boolean | string = false) {
    // A parsed handle answers queries too: ParsedDocument.body looks the body up.
    super(selectorMatching === true || typeof selectorMatching === "string");
    if (typeof selectorMatching === "string") {
      const html = this.createElement("html");
      const body = this.createElement("body");
      const comment = this.createComment("c");
      this.appendChildNode(0, html);
      this.appendChildNode(html, body);
      this.appendChildNode(body, comment);
    }
  }
  removeNode(id: number): void {
    this.removed++;
    super.removeNode(id);
  }
  customElementCandidates(rootId: number, includeRoot: boolean, _name: string): number[] {
    const ids = includeRoot ? [rootId, ...this.descendantsOf(rootId)] : this.descendantsOf(rootId);
    return ids.filter((id) => this.nodes[id]?.localName.includes("-") ?? false);
  }
}

const fake = new MoveDom(true);
let page: DocumentImpl;
let body: ReturnType<DocumentImpl["createElement"]>;
const opts = { registerWrappers: true };
const raw = createNodeFactory(
  fake,
  () => page,
  () => cache,
  opts,
);
const makeNode = (id: number) => {
  const cached = cache.get(id);
  if (cached) return cached;
  const info = fake.nodeIdentity(id);
  // Fragments wrap as DocumentFragmentImpl, as the live factory does: a real fragment node
  // or the <div> createDocumentFragment() mints and marks.
  if (
    info &&
    (info.nodeType === DOCUMENT_FRAGMENT_NODE ||
      (info.nodeType === ELEMENT_NODE && fragmentIds.has(id)))
  ) {
    const fragment = new DocumentFragmentImpl(id, info);
    cache.set(id, fragment);
    nodeOwnerDoc.set(fragment, page);
    return fragment;
  }
  const node = raw(id);
  if (node && node !== page) nodeOwnerDoc.set(node, page);
  return node;
};

function asHandle(stub: object): DomHandle {
  const value: unknown = stub;
  return value as DomHandle;
}

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return error instanceof DOMException ? error.name : "";
  }
  return "";
}

function move(parent: object, ...args: unknown[]): void {
  const fn = Reflect.get(parent, "moveBefore");
  if (typeof fn !== "function") throw new TypeError("moveBefore missing");
  Reflect.apply(fn, parent, args);
}

const docId = fake.documentNodeId();
state.initState(asHandle(fake), "about:blank", "");
state.setDocumentId(docId);
state.setNodeFor(makeNode);
state.setMakeNodeList(makeNodeList);
state.setMakeChildrenCollection(makeChildrenCollection);
state.setMakeHtmlCollection(makeHtmlCollection);
state.setMakeDOMTokenList(makeDOMTokenList);
state.setMakeNamedNodeMap(makeNamedNodeMap);
state.setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
page = new DocumentImpl();
state.setDocumentImpl(page);
const built = installWindow(page);
state.setWindowObj(built.windowObj);
state.setWindowProxy(built.window);
installTreeMutationHooks(asHandle(fake), makeNode);
body = page.createElement("body");
fake.appendChildNode(docId, body._id);

it("validates arguments, roots, ancestors and reference children", () => {
  const oldParent = body.appendChild(page.createElement("div"));
  const target = oldParent.appendChild(page.createElement("p"));
  const other = body.appendChild(page.createElement("div"));
  const hierarchy = "HierarchyRequestError";
  expect(() => move(body, null, null)).toThrow(TypeError);
  expect(() => move(body, target)).toThrow(TypeError);
  expect(() => move(body, target, {})).toThrow(TypeError);
  expect(errorName(() => move(other, page.createElement("div"), null))).toBe(hierarchy);
  expect(errorName(() => move(target, oldParent, null))).toBe(hierarchy);
  expect(errorName(() => move(other, target, other))).toBe("NotFoundError");
  expect(errorName(() => move(other, page.createDocumentFragment(), null))).toBe(hierarchy);
});

it("moves nodes and queues removal then insertion records", () => {
  const oldParent = body.appendChild(page.createElement("div"));
  const newParent = body.appendChild(page.createElement("div"));
  const target = oldParent.appendChild(page.createElement("p"));
  const observer = new MutationObserverImpl(() => {});
  observer.observe(oldParent, { childList: true });
  observer.observe(newParent, { childList: true });
  move(newParent, target, null);
  const records = observer.takeRecords();
  expect(records.map((r) => [r.type, r.target, r.removedNodes[0], r.addedNodes[0]])).toEqual([
    ["childList", oldParent, target, undefined],
    ["childList", newParent, undefined, target],
  ]);
});

it("reorders in place without detaching the moved node", () => {
  const parent = body.appendChild(page.createElement("div"));
  const a = parent.appendChild(page.createElement("p"));
  const b = parent.appendChild(page.createElement("p"));
  const before = fake.removed;
  move(parent, b, a);
  expect(Array.from(parent.childNodes)).toEqual([b, a]);
  expect(fake.removed).toBe(before);
  Reflect.apply(Reflect.get(parent, "insertBefore"), parent, [a, b, true]);
  expect(fake.removed).toBe(before + 1);
});

it("moves into a Document and reorders a DocumentFragment", () => {
  const comment = body.appendChild(page.createComment("c"));
  move(page, comment, null);
  const fragment = new DocumentFragmentImpl();
  cache.set(fragment._id, fragment);
  fragment.appendChild(page.createElement("p"));
  const b = fragment.appendChild(page.createElement("p"));
  move(fragment, b, fragment.firstChild);
  expect(fragment.firstChild).toBe(b);
});

it("runs connectedMoveCallback or disconnect/connect for custom elements", () => {
  const calls: string[] = [];
  const proto = Object.assign(Object.create(Object.getPrototypeOf(page.createElement("x-a"))), {
    connectedMoveCallback: () => calls.push("move"),
    disconnectedCallback: () => calls.push("disconnected"),
    connectedCallback: () => calls.push("connected"),
  });
  const registry = new ce.CustomElementRegistry();
  // CustomElementRegistry.get returns the constructor, whose prototype is the definition's.
  const ctor = function (): void {};
  Object.defineProperty(ctor, "prototype", { value: proto, writable: true });
  Object.defineProperty(registry, "get", { value: () => ctor });
  const element = page.createElement("x-a");
  Object.setPrototypeOf(element, proto);
  ce.setNodeCustomElementRegistry(element, registry);
  body.appendChild(element);
  move(body, element, null);
  Reflect.deleteProperty(proto, "connectedMoveCallback");
  move(body, element, null);
  expect(calls).toEqual(["move", "disconnected", "connected"]);
});

it("updates selects, form owners and radio groups on move", () => {
  const select1 = body.appendChild(page.createElement("select"));
  const select2 = body.appendChild(page.createElement("select"));
  const opt1 = select1.appendChild(page.createElement("option"));
  opt1.setAttribute("value", "a");
  opt1.setAttribute("selected", "");
  const opt2 = select1.appendChild(page.createElement("option"));
  opt2.setAttribute("value", "b");
  const opt3 = select2.appendChild(page.createElement("option"));
  opt3.setAttribute("value", "c");
  opt3.setAttribute("selected", "");
  move(select2, opt1, null);
  expect([Reflect.get(select1, "value"), Reflect.get(select2, "value")]).toEqual(["b", "a"]);
  const form1 = body.appendChild(page.createElement("form"));
  const form2 = body.appendChild(page.createElement("form"));
  const input = form1.appendChild(page.createElement("input"));
  move(form2, input, null);
  expect(Reflect.get(input, "form")).toBe(form2);
  const radio1 = form1.appendChild(page.createElement("input"));
  radio1.setAttribute("type", "radio");
  radio1.setAttribute("name", "g");
  radio1.setAttribute("checked", "");
  const radio2 = form2.appendChild(page.createElement("input"));
  radio2.setAttribute("type", "radio");
  radio2.setAttribute("name", "g");
  radio2.setAttribute("checked", "");
  move(form2, radio1, null);
  expect([Reflect.get(radio1, "checked"), Reflect.get(radio2, "checked")]).toEqual([true, false]);
});

it("moves nodes in ParsedDocument with live validation", () => {
  const parsed = new DOMParser().parseFromString("<html><body><!--c--></body></html>", "text/html");
  const bodyEl = parsed.body;
  const html = parsed.documentElement;
  const comment = bodyEl?.firstChild;
  if (!bodyEl || !html || !comment) throw new Error("parse failed");
  move(parsed, comment, html);
  expect(parsed.firstChild).toBe(comment);
  expect(errorName(() => move(parsed, bodyEl, null))).toBe("HierarchyRequestError");
});
