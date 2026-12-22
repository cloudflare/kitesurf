// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { DOMImplementationCls } from "../src/document.js";
import type { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { getInternals, getInternalState } from "../src/internal-state.js";
import { MutationObserverImpl } from "../src/mutations/observer.js";
import type { NodeBase } from "../src/node-base.js";
import { liveWrapper } from "../src/registries.js";
import { elementFor, liveDocument } from "../src/state.js";
import { FakeDom, FIRST_ID } from "./fake-dom.js";

const LIST_ID = FIRST_ID;
const [A, B, C] = [FIRST_ID + 1, FIRST_ID + 2, FIRST_ID + 3];

let page: PageDom;
let list: Element;

class PageDom extends FakeDom {
  dropped: number[] = [];
  // The shim binds the attribute calls to the first document of the process, so they go on from
  // there to the page of the running test.
  override setAttribute(id: number, name: string, value: string): boolean {
    return FakeDom.prototype.setAttribute.call(page, id, name, value);
  }
  override removeAttribute(id: number, name: string): boolean {
    return FakeDom.prototype.removeAttribute.call(page, id, name);
  }
  override dropNode(id: number): boolean {
    this.dropped.push(id);
    return super.dropNode(id);
  }
}

function pageElement(id: number): Element {
  const element = elementFor(id);
  if (!element) throw new Error(`no page element ${id}`);
  return element;
}

const make = (name: string): Element => liveDocument().createElement(name);
const label = (node: NodeBase | null | undefined): string => node?.nodeName.toLowerCase() ?? "none";
const labels = (nodes: Iterable<NodeBase>): string => Array.from(nodes, label).join(" ");

function errorName(run: () => unknown): string {
  try {
    run();
  } catch (error) {
    return String(Reflect.get(Object(error), "name"));
  }
  return "no error";
}

beforeEach(() => {
  page = new PageDom("<ul><a></a><b></b><i></i></ul>");
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = page as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, { pageUrl: "https://example.test/", initialCookieString: "" });
  vi.stubGlobal("document", liveDocument());
  list = pageElement(LIST_ID);
});

afterEach(() => {
  getInternals().notifyConnected = undefined;
  getInternalState().afterIframeInsert = null;
  getInternalState().afterIframeRemove = null;
  vi.unstubAllGlobals();
});

it("the lists of children answer the first reads after a change like the later ones", () => {
  const { childNodes, children } = list;
  list.insertBefore(liveDocument().createTextNode("t"), list.firstChild);
  for (let read = 0; read < 8; read++) {
    expect(childNodes[0].nodeName).toBe("#text");
    expect(children[0]).toBe(pageElement(A));
    expect(children.item(2)).toBe(pageElement(C));
    expect([childNodes.length, children.length]).toEqual([4, 3]);
  }
  list.appendChild(make("u"));
  expect(label(childNodes[4])).toBe("u");
  expect(label(children[3])).toBe("u");
  list.append(make("s"));
  expect(labels(childNodes)).toBe("#text a b i u s");
  expect(labels(children)).toBe("a b i u s");
});

it.each([4, 2 ** 32 - 1, 2 ** 32, 2 ** 32 + 1])("no list of children has an item %i", (index) => {
  const { childNodes, children } = list;
  list.appendChild(make("u"));
  expect(childNodes[index]).toBeUndefined();
  expect(children[index]).toBeUndefined();
});

it("an attribute write leaves the children alone but not their names", () => {
  const { children } = list;
  expect(labels(children)).toBe("a b i");
  expect(Reflect.get(children, "second")).toBeUndefined();
  children[1].setAttribute("id", "second");
  expect(children[1]).toBe(pageElement(B));
  expect(Reflect.get(children, "second")).toBe(pageElement(B));
});

it("siblings follow every move and removal", () => {
  const [a, b, c] = [A, B, C].map(pageElement);
  list.insertBefore(c, a);
  expect([c.previousSibling, c.nextSibling, b.nextSibling]).toEqual([null, a, null]);
  list.removeChild(a);
  expect([a.nextSibling, a.previousSibling, c.nextSibling]).toEqual([null, null, b]);
  expect([list.firstChild, list.lastChild]).toEqual([c, b]);
  list.append("t");
  expect(b.nextSibling?.nodeName).toBe("#text");
  expect([list.hasChildNodes(), b.hasChildNodes()]).toEqual([true, false]);
});

it("afterend is the place before the next sibling, or the end", () => {
  pageElement(A).insertAdjacentElement("afterend", make("u"));
  pageElement(C).insertAdjacentElement("afterend", make("s"));
  pageElement(B).insertAdjacentText("afterend", "t");
  expect(labels(list.childNodes)).toBe("a u b #text i s");
});

it("a move makes no wrapper for a sibling unless a record names it", () => {
  list.appendChild(pageElement(A));
  expect([B, C].map(liveWrapper)).toEqual([undefined, undefined]);
  const observer = new MutationObserverImpl(() => {});
  observer.observe(list, { childList: true });
  list.removeChild(pageElement(C));
  const [record] = observer.takeRecords();
  observer.disconnect();
  expect([label(record.previousSibling), label(record.nextSibling)]).toEqual(["b", "a"]);
});

it("replaceChildren frees the children that no script has seen and detaches the others", () => {
  const b = pageElement(B);
  list.replaceChildren(make("u"), "t");
  expect(page.dropped).toEqual([A, C]);
  expect(labels(list.childNodes)).toBe("u #text");
  expect(b.parentNode).toBeNull();
});

it("replaceChildren reports every child to an observer", () => {
  const observer = new MutationObserverImpl(() => {});
  observer.observe(list, { childList: true });
  list.replaceChildren(make("u"));
  const records = observer.takeRecords();
  observer.disconnect();
  expect(records.map((record) => labels(record.removedNodes))).toEqual(["a b i"]);
  expect(records.map((record) => labels(record.addedNodes))).toEqual(["u"]);
  expect(page.dropped).toEqual([]);
});

it("replaceChildren takes a node that is given twice at its last place", () => {
  const [a, b] = [A, B].map(pageElement);
  list.replaceChildren(a, b, a);
  expect(labels(list.childNodes)).toBe("b a");
});

it("a range counts the siblings before a removed child", () => {
  const range = liveDocument().createRange();
  range.setStart(list, 1);
  range.setEnd(list, 3);
  list.removeChild(pageElement(B));
  expect([range.startOffset, range.endOffset]).toEqual([1, 2]);
  list.insertBefore(make("u"), list.firstChild);
  expect([range.startOffset, range.endOffset]).toEqual([2, 3]);
});

it("an observer hears of its own kinds of change only, and from below only if it asks", () => {
  const observers = [
    { attributes: true, subtree: true },
    { childList: true, subtree: true },
    { childList: true },
  ].map((options) => {
    const observer = new MutationObserverImpl(() => {});
    observer.observe(liveDocument(), options);
    return observer;
  });
  list.appendChild(make("u"));
  pageElement(A).setAttribute("title", "x");
  const seen = observers.map((observer) => observer.takeRecords().map(({ type }) => type));
  for (const observer of observers) observer.disconnect();
  expect(seen).toEqual([["attributes"], ["childList"], []]);
});

it("frames load after all children of a fragment are connected, and hear when they go", () => {
  const seen: string[] = [];
  const note = (kind: string) => (node: unknown) => {
    seen.push(`${kind} ${String(Reflect.get(Object(node), "nodeName"))}`);
  };
  getInternals().notifyConnected = note("connected");
  getInternalState().afterIframeInsert = note("frame");
  getInternalState().afterIframeRemove = note("gone");
  const fragment = liveDocument().createDocumentFragment();
  const frame = make("iframe");
  fragment.append(frame);
  fragment.append(make("p"));
  seen.length = 0;
  list.append(fragment);
  frame.remove();
  expect(seen).toEqual(["connected IFRAME", "connected P", "frame IFRAME", "gone IFRAME"]);
});

it("no node goes into itself or below itself", () => {
  const [a, b] = [A, B].map(pageElement);
  a.append(b);
  const attempts = [() => b.append(a), () => b.append(b), () => b.insertBefore(list, null)];
  expect(attempts.map(errorName)).toEqual(attempts.map(() => "HierarchyRequestError"));
  expect(b.parentNode).toBe(a);
});

it("isConnected knows shadow trees, created documents and detached trees", () => {
  const host = make("div");
  const inShadow = make("p");
  list.append(host);
  host.attachShadow({ mode: "open" }).append(inShadow);
  const created = new DOMImplementationCls(liveDocument()).createHTMLDocument("");
  const parts = [list, inShadow, created.body, make("p")];
  expect(parts.map((node) => node?.isConnected)).toEqual([true, true, true, false]);
  host.remove();
  expect(inShadow.isConnected).toBe(false);
});

it("elements of one name share what wasm told about it and nothing else", () => {
  const [first, second] = [make("em"), make("em")];
  first.setAttribute("title", "x");
  first.append("t");
  expect(second.getAttribute("title")).toBeNull();
  expect([second.localName, second.tagName, second.nodeType]).toEqual(["em", "EM", 1]);
  expect(second.childNodes.length).toBe(0);
  expect(second.isSameNode(first)).toBe(false);
});

it("each dataset stands for its own element", () => {
  const names = (id: number) =>
    pageElement(id).dataset as Record<string, string | undefined> | undefined;
  const [a, b] = [A, B].map(names);
  if (!a || !b) throw new Error("no dataset");
  a.rowIndex = "1";
  b.rowIndex = "2";
  b.name = "n";
  delete a.rowIndex;
  expect(pageElement(B).getAttribute("data-row-index")).toBe("2");
  expect([a.rowIndex, Object.keys(a), { ...b }]).toEqual([
    undefined,
    [],
    { rowIndex: "2", name: "n" },
  ]);
  expect(() => Reflect.set(b, "a-b", "x")).toThrow(DOMException);
  expect(["rowIndex" in b, "rowIndex" in a]).toEqual([true, false]);
});
