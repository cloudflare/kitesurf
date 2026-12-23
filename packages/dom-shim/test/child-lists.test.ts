// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { HtmlCollectionCls, NodeListCls } from "../src/collections.js";
import { sweepDetachedWrappers } from "../src/detached-wrappers.js";
import type { Element } from "../src/element/index.js";
import { buildDocument } from "../src/index.js";
import { DOMParser, type ParsedElement } from "../src/parser.js";
import { elementFor, liveDocument, makeNodeList } from "../src/state.js";
import { collectGarbage } from "./collect-garbage.js";
import { BODY_ID, FakeDom, FIRST_ID } from "./fake-dom.js";

let calls: string[] = [];
let page: TrackingDom;

class TrackingDom extends FakeDom {
  // The shim binds the attribute calls to the first document of the process, so they go on from
  // there to the page of the running test.
  override setAttribute(id: number, name: string, value: string): boolean {
    return FakeDom.prototype.setAttribute.call(page, id, name, value);
  }
  override removeAttribute(id: number, name: string): boolean {
    return FakeDom.prototype.removeAttribute.call(page, id, name);
  }
  detachedRoots(ids: Uint32Array): number[] {
    return Array.from(ids, (id) => {
      if (!this.nodes[id]) return -2;
      let root = id;
      while (this.parentId(root) >= 0) root = this.parentId(root);
      return root === 0 ? -1 : root;
    });
  }
}

beforeEach(() => {
  calls = [];
  page = new TrackingDom("<ul><a></a><b></b><i></i></ul>");
  const handle = new Proxy(page, {
    get(target, name) {
      if (name === "constructor") return FakeDom;
      const member: unknown = Reflect.get(target, name);
      if (typeof member !== "function") return member;
      return (...args: unknown[]): unknown => {
        calls.push(String(name));
        return Reflect.apply(member, target, args);
      };
    },
  });
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  buildDocument(handle as unknown as Parameters<typeof buildDocument>[0], {
    pageUrl: "https://example.test/",
    initialCookieString: "",
  });
  vi.stubGlobal("document", liveDocument());
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function pageElement(id: number): Element {
  const element = elementFor(id);
  if (!element) throw new Error(`missing page element ${id}`);
  return element;
}

function listElement(): Element {
  return pageElement(FIRST_ID);
}

function bodyElement(): Element {
  return pageElement(BODY_ID);
}

function make(tag = "p"): Element {
  const element = liveDocument().createElement(tag);
  bodyElement().appendChild(element);
  return element;
}

function parsedListElement(): ParsedElement {
  const parsed = new DOMParser().parseFromString("<ul><li></li><li></li></ul>", "text/html");
  const list = parsed.body?.firstChild;
  if (!list) throw new Error("missing parsed list element");
  return list;
}

function withObject(getList: () => object, setup: (list: object) => void): void {
  setup(getList());
}

function rejectedWrites(
  el: Element,
  getList: (el: Element) => object,
  exposed?: string,
): WeakRef<object> {
  const list = getList(el);
  const weak = new WeakRef(list);
  const derived: object = Object.create(list);
  expect(Reflect.set(derived, "x", 1)).toBe(true);
  expect(Reflect.get(derived, "x")).toBe(1);
  expect(Reflect.set(list, "length", 1)).toBe(false);
  expect(Reflect.set(list, "0", 1)).toBe(false);
  if (exposed !== undefined) expect(Reflect.set(list, exposed, 1)).toBe(false);
  return weak;
}

async function gone(...weaks: WeakRef<object>[]): Promise<void> {
  for (let i = 0; i < 3 && weaks.some((w) => w.deref() !== undefined); i++) {
    await collectGarbage();
  }
  for (const weak of weaks) expect(weak.deref()).toBeUndefined();
}

it("keeps list identity and answers first reads from the tree", () => {
  const el = listElement();
  const [a, b] = [pageElement(FIRST_ID + 1), pageElement(FIRST_ID + 2)];
  calls = [];
  const kids = el.children;
  const nodes = el.childNodes;
  const docKids = liveDocument().children;
  expect(el.children).toBe(kids);
  expect(el.childNodes).toBe(nodes);
  expect(liveDocument().children).toBe(docKids);
  expect(calls).toEqual([]);
  calls = [];
  expect(kids.length).toBe(3);
  expect(calls).toContain("childElementCount");
  expect(calls).not.toContain("elementChildIds");
  calls = [];
  expect(kids[0]).toBe(a);
  expect(calls).toContain("elementChildIdAt");
  expect(calls).not.toContain("elementChildIds");
  calls = [];
  expect(kids.item(1)).toBe(b);
  expect(calls).toContain("elementChildIdAt");
  expect(calls).not.toContain("elementChildIds");
  calls = [];
  expect(nodes.length).toBe(3);
  expect(calls).toContain("childCount");
  expect(calls).not.toContain("childIds");
  calls = [];
  expect(nodes[0]).toBe(a);
  expect(calls).toContain("childIdAt");
  expect(calls).not.toContain("childIds");
  calls = [];
  expect(nodes.item(0)).toBe(a);
  expect(calls).toContain("childIdAt");
  expect(calls).not.toContain("childIds");
});

it("held lists follow tree changes but not attribute writes", () => {
  const el = listElement();
  const [a, b] = [pageElement(FIRST_ID + 1), pageElement(FIRST_ID + 2)];
  const kids = el.children;
  const nodes = el.childNodes;
  expect(kids.length).toBe(3);
  expect(nodes.length).toBe(3);
  const added = make("u");
  el.appendChild(added);
  expect(kids.length).toBe(4);
  expect(kids[3]).toBe(added);
  expect(nodes.length).toBe(4);
  expect(nodes[3]).toBe(added);
  el.insertBefore(added, a);
  expect(kids[0]).toBe(added);
  expect(nodes[0]).toBe(added);
  el.removeChild(added);
  expect(kids.length).toBe(3);
  expect(nodes.length).toBe(3);
  for (let i = 0; i < 6; i++) {
    expect(kids.length).toBe(3);
    expect(nodes.length).toBe(3);
  }
  calls = [];
  b.setAttribute("data-v", "1");
  b.setAttribute("title", "t");
  expect(kids.length).toBe(3);
  expect(nodes.length).toBe(3);
  expect(calls).not.toContain("elementChildIds");
  expect(calls).not.toContain("childIds");
  calls = [];
  b.setAttribute("id", "hit");
  expect(Reflect.get(kids, "hit")).toBe(b);
  expect(kids.namedItem("hit")).toBe(b);
  expect(calls).not.toContain("elementChildIds");
});

it("resolves named properties, prototypes, derived objects, and brand checks", () => {
  const el = make("div");
  const htmlId = make("span");
  htmlId.setAttribute("id", "first");
  el.appendChild(htmlId);
  const htmlName = make("span");
  htmlName.setAttribute("name", "second");
  el.appendChild(htmlName);
  const numeric = make("span");
  numeric.setAttribute("id", "4294967295");
  el.appendChild(numeric);
  const svg = liveDocument().createElementNS("http://www.w3.org/2000/svg", "svg");
  el.appendChild(svg);
  svg.setAttribute("id", "svg-id");
  svg.setAttribute("name", "svg-name");
  const kids = el.children;
  expect(Reflect.get(kids, "first")).toBe(htmlId);
  expect(kids.namedItem("first")).toBe(htmlId);
  expect(Reflect.get(kids, "second")).toBe(htmlName);
  expect(kids.namedItem("second")).toBe(htmlName);
  expect(Reflect.get(kids, "4294967295")).toBe(numeric);
  expect(kids.namedItem("4294967295")).toBe(numeric);
  expect(Reflect.get(el.childNodes, "4294967295")).toBeUndefined();
  expect(Reflect.get(kids, "svg-id")).toBe(svg);
  expect(Reflect.get(kids, "svg-name")).toBeUndefined();
  expect(kids.namedItem("svg-name")).toBeNull();
  const itemId = make("span");
  itemId.setAttribute("id", "item");
  el.appendChild(itemId);
  const lengthId = make("span");
  lengthId.setAttribute("id", "length");
  el.appendChild(lengthId);
  const toStringId = make("span");
  toStringId.setAttribute("id", "toString");
  el.appendChild(toStringId);
  expect(typeof kids.item).toBe("function");
  expect(typeof kids.length).toBe("number");
  expect(typeof kids.toString).toBe("function");
  const derived: object = Object.create(kids);
  expect(Reflect.get(derived, "first")).toBe(htmlId);
  expect(() => Reflect.get(derived, "length")).toThrow(TypeError);
  const nodes = el.childNodes;
  expect(Reflect.apply(HtmlCollectionCls.prototype.item, kids, [0])).toBe(htmlId);
  expect(Reflect.apply(NodeListCls.prototype.item, nodes, [0])).toBe(htmlId);
  expect(() => Reflect.apply(HtmlCollectionCls.prototype.item, {}, [0])).toThrow(TypeError);
});

it("pins expandos, prototypes, and non-extensibility across GC", async () => {
  const getters: Array<(el: Element) => object> = [(el) => el.children, (el) => el.childNodes];
  for (const getList of getters) {
    const expandedEl = make("div");
    const sym = Symbol("s");
    withObject(
      () => getList(expandedEl),
      (list) => {
        Reflect.set(list, "x", 1);
        Reflect.set(list, sym, 2);
        Object.defineProperty(list, "d", { value: 3, configurable: true });
      },
    );
    const protoEl = make("div");
    const customProto = { marker: true };
    withObject(
      () => getList(protoEl),
      (list) => {
        Reflect.set(list, "temp", 1);
        Reflect.deleteProperty(list, "temp");
        Object.setPrototypeOf(list, customProto);
      },
    );
    const frozenEl = make("div");
    withObject(
      () => getList(frozenEl),
      (list) => {
        Reflect.set(list, "temp", 1);
        Reflect.deleteProperty(list, "temp");
        Object.preventExtensions(list);
      },
    );
    await collectGarbage();
    const expanded = getList(expandedEl);
    expect(Reflect.get(expanded, "x")).toBe(1);
    expect(Reflect.get(expanded, sym)).toBe(2);
    expect(Reflect.get(expanded, "d")).toBe(3);
    expect(Object.getPrototypeOf(getList(protoEl))).toBe(customProto);
    const frozen = getList(frozenEl);
    expect(Object.isExtensible(frozen)).toBe(false);
    expect(Reflect.set(frozen, "after", 1)).toBe(false);
  }
});

it("lets a children expando shadow a later child id", () => {
  const el = make("div");
  const kids = el.children;
  Reflect.set(kids, "hit", "shadow");
  const child = make("span");
  child.setAttribute("id", "hit");
  el.appendChild(child);
  expect(Reflect.get(kids, "hit")).toBe("shadow");
  expect(kids.namedItem("hit")).toBe(child);
  expect(Reflect.deleteProperty(kids, "hit")).toBe(true);
  expect(Reflect.get(kids, "hit")).toBe(child);
});

it("derived objects and rejected writes do not pin lists", async () => {
  const el = make("div");
  const child = make("span");
  child.setAttribute("id", "hit");
  el.appendChild(child);
  const kidsRef = rejectedWrites(el, (e) => e.children, "hit");
  const nodesRef = rejectedWrites(el, (e) => e.childNodes);
  await gone(kidsRef, nodesRef);
  expect(el.children.length).toBe(1);
  expect(el.childNodes.length).toBe(1);
});

it("collects unheld lists while their owner lives", async () => {
  const el = make("div");
  const child = make("span");
  el.appendChild(child);
  const kidsRef = new WeakRef(el.children);
  const nodesRef = new WeakRef(el.childNodes);
  await gone(kidsRef, nodesRef);
  const kids = el.children;
  const nodes = el.childNodes;
  expect(kids.length).toBe(1);
  expect(nodes.length).toBe(1);
  expect(kids[0]).toBe(child);
  expect(nodes[0]).toBe(child);
});

it("collects a dropped owner with its pinned lists", async () => {
  const refs: Array<WeakRef<object>> = (() => {
    const el = liveDocument().createElement("div");
    const kids = el.children;
    const nodes = el.childNodes;
    Reflect.set(kids, "x", 1);
    Object.setPrototypeOf(nodes, { marker: true });
    return [new WeakRef<object>(el), new WeakRef<object>(kids), new WeakRef<object>(nodes)];
  })();
  sweepDetachedWrappers();
  await gone(...refs);
});

it("scoped node lists refresh on form changes and pin alongside childNodes", async () => {
  const el = make("div");
  const child = make("span");
  el.appendChild(child);
  let sourceCalls = 0;
  const source = (): Element[] => {
    sourceCalls++;
    return [child];
  };
  const list = makeNodeList(source, el, "form");
  expect(list.length).toBe(1);
  expect(sourceCalls).toBe(1);
  child.setAttribute("title", "t");
  expect(list.length).toBe(1);
  expect(sourceCalls).toBe(1);
  child.setAttribute("name", "n");
  expect(list.length).toBe(1);
  expect(sourceCalls).toBe(2);
  el.appendChild(make("b"));
  expect(list.length).toBe(1);
  expect(sourceCalls).toBe(3);
  child.setAttribute("form", "f");
  expect(list.length).toBe(1);
  expect(sourceCalls).toBe(4);
  let nodesRef: WeakRef<object> | null = null;
  let listRef: WeakRef<object> | null = null;
  (() => {
    const nodes = el.childNodes;
    const scoped = makeNodeList(source, el, "form");
    nodesRef = new WeakRef(nodes);
    listRef = new WeakRef(scoped);
    Reflect.set(nodes, "nodesExpando", 1);
    Reflect.set(scoped, "scopedExpando", 2);
  })();
  await collectGarbage();
  if (!nodesRef || !listRef) throw new Error("missing weak refs");
  expect(nodesRef.deref()).toBeDefined();
  expect(listRef.deref()).toBeDefined();
  expect(el.childNodes).toBe(nodesRef.deref());
  expect(Reflect.get(nodesRef.deref() ?? {}, "nodesExpando")).toBe(1);
  expect(Reflect.get(listRef.deref() ?? {}, "scopedExpando")).toBe(2);
});

it("iterates live lists while they change", () => {
  const el = make("div");
  const [a, b] = [make("a"), make("b")];
  el.append(a, b);
  const visited: string[] = [];
  let appended = false;
  for (const node of el.childNodes) {
    visited.push(node.nodeName);
    if (!appended) {
      appended = true;
      el.appendChild(make("i"));
    }
  }
  expect(visited).toEqual(["A", "B", "I"]);
  const removed: string[] = [];
  const [x, y, z] = [make("x"), make("y"), make("z")];
  el.replaceChildren(x, y, z);
  let removedFirst = false;
  for (const node of el.childNodes) {
    removed.push(node.nodeName);
    if (!removedFirst) {
      removedFirst = true;
      el.removeChild(x);
    }
  }
  expect(removed).toEqual(["X", "Z"]);
  const kids = el.children;
  for (const child of kids) child.remove();
  expect(kids.length).toBe(0);
});

it("parsed lists keep identity and pin mutations across GC", async () => {
  const parsedEl = parsedListElement();
  {
    const kids = parsedEl.children;
    const nodes = parsedEl.childNodes;
    expect(parsedEl.children).toBe(kids);
    expect(parsedEl.childNodes).toBe(nodes);
  }
  const customProto = { marker: true };
  withObject(
    () => parsedEl.children,
    (list) => {
      Reflect.set(list, "k", 1);
      Object.setPrototypeOf(list, customProto);
    },
  );
  withObject(
    () => parsedEl.childNodes,
    (list) => {
      Reflect.set(list, "n", 2);
      Object.preventExtensions(list);
    },
  );
  await collectGarbage();
  const afterKids = parsedEl.children;
  const afterNodes = parsedEl.childNodes;
  expect(Reflect.get(afterKids, "k")).toBe(1);
  expect(Object.getPrototypeOf(afterKids)).toBe(customProto);
  expect(Reflect.get(afterNodes, "n")).toBe(2);
  expect(Object.isExtensible(afterNodes)).toBe(false);
});

it("collects unheld parsed lists and updates them after adoption", async () => {
  const unheld = parsedListElement();
  const kidsRef = new WeakRef(unheld.children);
  const nodesRef = new WeakRef(unheld.childNodes);
  await gone(kidsRef, nodesRef);
  expect(unheld.children.length).toBe(2);
  expect(unheld.childNodes.length).toBe(2);

  const adopted = parsedListElement();
  const kids = adopted.children;
  const nodes = adopted.childNodes;
  expect(kids.length).toBe(2);
  const body = bodyElement();
  Reflect.apply(Reflect.get(body, "appendChild"), body, [adopted]);
  adopted.append(liveDocument().createElement("p"));
  expect(kids.length).toBe(3);
  expect(nodes.length).toBe(3);
  adopted.lastChild?.remove();
  expect(kids.length).toBe(2);
  expect(nodes.length).toBe(2);
});
