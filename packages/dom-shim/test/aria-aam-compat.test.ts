// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ARIA element reflection, shadow scope, and enumerated ARIA attributes.

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  TEXT_NODE,
} from "../src/constants.js";
import {
  DocumentFragmentImpl,
  makeChildrenCollection,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
  mintShadowRoot,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { DocumentImpl } from "../src/document.js";
import { InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import type { Element } from "../src/element/element.js";
import {
  CommentNode,
  GenericNode,
  type NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import {
  cache as wrapperCache,
  fragmentIds,
  nodeOwnerDoc,
  resetRegistries,
} from "../src/registries.js";
import {
  setDocumentId,
  setDocumentImpl,
  setMakeChildrenCollection,
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNamedNodeMap,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setScopedQueries,
} from "../src/state.js";
import type { FakeNode } from "./fake-node.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
  };
});

// The wasm DOM surface these tests touch: identities, child links, attributes, shadow
// attachment, ID lookup, subtree text and the element-list selector.
class FakeDom {
  nodes: FakeNode[] = [];
  shadowHosts = new Map<number, number>();
  hostRoots = new Map<number, number>();
  private documentId = -1;

  constructor() {
    this.reset();
  }

  reset(): number {
    this.documentId = this.push(this.node(DOCUMENT_NODE, "#document", ""));
    this.shadowHosts.clear();
    this.hostRoots.clear();
    return this.documentId;
  }

  private node(
    nodeType: number,
    nodeName: string,
    localName: string,
    nodeValue = "",
    namespaceURI?: string,
  ): FakeNode {
    return {
      nodeType,
      nodeName,
      localName,
      nodeValue,
      namespaceURI,
      parent: -1,
      childIds: [],
      attributes: [],
    };
  }

  private push(node: FakeNode): number {
    this.nodes.push(node);
    return this.nodes.length - 1;
  }

  private detach(id: number): void {
    const node = this.nodes[id];
    if (!node || node.parent < 0) return;
    const siblings = this.nodes[node.parent]?.childIds;
    if (siblings) {
      const index = siblings.indexOf(id);
      if (index >= 0) siblings.splice(index, 1);
    }
    node.parent = -1;
  }

  private descendants(id: number): number[] {
    const out: number[] = [];
    const walk = (nodeId: number): void => {
      for (const child of this.nodes[nodeId]?.childIds ?? []) {
        out.push(child);
        walk(child);
      }
    };
    walk(id);
    return out;
  }

  // Attribute selectors are limited to the forms the shim emits: `label[for]`,
  // `[id="x"]`, `tag[attr="value"]`, `tag[attr]` and `*`.
  private matchesSelector(id: number, selector: string): boolean {
    const node = this.nodes[id];
    if (!node || node.nodeType !== ELEMENT_NODE) return false;
    if (selector === "*") return true;
    const parts = /^([a-zA-Z0-9-]+)?\[([a-zA-Z0-9-]+)(?:="([^"]*)")?\]$/.exec(selector);
    if (parts) {
      const tag = parts[1];
      if (tag && node.localName.toLowerCase() !== tag.toLowerCase()) return false;
      const at = node.attributes.indexOf(parts[2]);
      if (at < 0) return false;
      const value = parts[3];
      return typeof value === "string" ? node.attributes[at + 1] === value : true;
    }
    return node.localName.toLowerCase() === selector.toLowerCase();
  }

  private matching(ids: number[], selector: string): number[] {
    return ids.filter((id) => this.matchesSelector(id, selector));
  }

  documentNodeId(): number {
    return this.documentId;
  }
  nodeInfo(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }
  nodeIdentity(id: number): WrapperInfo | null {
    return this.nodes[id] ?? null;
  }
  attributeList(id: number): { attributes: string[]; attributeNamespaces: string[] } {
    return { attributes: this.nodes[id]?.attributes ?? [], attributeNamespaces: [] };
  }
  childIds(id: number): number[] {
    return this.nodes[id]?.childIds.slice() ?? [];
  }
  childCount(id: number): number {
    return this.nodes[id]?.childIds.length ?? 0;
  }
  childIdAt(id: number, index: number): number {
    return this.nodes[id]?.childIds[index] ?? -1;
  }
  elementChildIds(id: number): Uint32Array {
    const out: number[] = [];
    for (const childId of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[childId]?.nodeType === ELEMENT_NODE) out.push(childId);
    }
    return new Uint32Array(out);
  }
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }
  descendantsOf(id: number): number[] {
    return this.descendants(id);
  }
  querySelector(selector: string): number {
    return this.matching(this.descendants(this.documentId), selector)[0] ?? -1;
  }
  querySelectorAll(selector: string): number[] {
    return this.matching(this.descendants(this.documentId), selector);
  }
  querySelectorAllInSubtree(id: number, selector: string): number[] {
    return this.matching(this.descendants(id), selector);
  }
  getElementById(id: string): number {
    const matches = this.matching(this.descendants(this.documentId), `[id="${id}"]`);
    return matches[0] ?? -1;
  }
  textContent(id: number): string {
    const node = this.nodes[id];
    if (!node) return "";
    if (node.nodeType === TEXT_NODE || node.nodeType === COMMENT_NODE) return node.nodeValue;
    let text = "";
    for (const child of node.childIds) text += this.textContent(child);
    return text;
  }
  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
  }
  createElementNS(ns: string, localName: string): number {
    return this.push(
      this.node(ELEMENT_NODE, localName.toUpperCase(), localName, "", ns === "" ? undefined : ns),
    );
  }
  createTextNode(text: string): number {
    return this.push(this.node(TEXT_NODE, "#text", "", text));
  }
  createComment(data: string): number {
    return this.push(this.node(COMMENT_NODE, "#comment", "", data));
  }
  createDocumentFragment(): number {
    return this.push(this.node(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""));
  }
  setAttribute(id: number, name: string, value: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    const at = node.attributes.indexOf(name);
    if (at < 0) node.attributes.push(name, value);
    else node.attributes[at + 1] = value;
    return true;
  }
  removeAttribute(id: number, name: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    const at = node.attributes.indexOf(name);
    if (at < 0) return true;
    node.attributes.splice(at, 2);
    return true;
  }
  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
    childNode.parent = parent;
  }
  removeNode(id: number): void {
    this.detach(id);
  }
  setTemplateContents(_templateId: number, _fragId: number): void {}
  nodeSubtree(_id: number, _depth: number, _computed: boolean): null {
    return null;
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  deepCloneNode(id: number): number {
    const source = this.nodes[id];
    if (!source) return 0;
    const copy = this.node(
      source.nodeType,
      source.nodeName,
      source.localName,
      source.nodeValue,
      source.namespaceURI,
    );
    copy.attributes = source.attributes.slice();
    const copyId = this.push(copy);
    for (const child of source.childIds) {
      this.appendChildNode(copyId, this.deepCloneNode(child));
    }
    return copyId;
  }
  fastpathMarkSpecial(_id: number): void {}
  attachShadow(hostId: number, mode: string): number {
    if (mode !== "open" && mode !== "closed") return -1;
    if (!this.nodes[hostId]) return -1;
    if (this.hostRoots.has(hostId)) return -1;
    const rootId = this.push(this.node(DOCUMENT_FRAGMENT_NODE, "#document-fragment", ""));
    this.shadowHosts.set(rootId, hostId);
    this.hostRoots.set(hostId, rootId);
    this.nodes[rootId].parent = hostId;
    return rootId;
  }
  shadowRootId(hostId: number): number {
    return this.hostRoots.get(hostId) ?? -1;
  }
  shadowHostId(rootId: number): number {
    return this.shadowHosts.get(rootId) ?? -1;
  }
  containingShadowRootId(nodeId: number): number {
    let cur = nodeId;
    for (let hops = 0; hops < 1024; hops++) {
      const parent = this.nodes[cur]?.parent ?? -1;
      if (parent < 0) return -1;
      if (this.shadowHosts.has(parent)) return parent;
      cur = parent;
    }
    return -1;
  }
  assignedNodesOf(_slotId: number): number[] {
    return [];
  }
  assignedSlotOf(_nodeId: number): number {
    return -1;
  }
}

const fakeDom = new FakeDom();
let page: DocumentImpl;
let tree: Element;
let documentId = -1;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrapperCache.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    if (fragmentIds.has(id)) {
      node = new DocumentFragmentImpl(id, info);
    } else {
      const elemNsValue = declaredElementNamespace(id, info);
      const Cls = resolveElementClass(info.localName, elemNsValue);
      node = new Cls(id, info, InternalElementCtorToken);
    }
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else if (info.nodeType === DOCUMENT_FRAGMENT_NODE) {
    node = mintShadowRoot(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrapperCache.set(id, node);
  if (info.nodeType !== DOCUMENT_NODE) nodeOwnerDoc.set(node, page);
  return node;
}

beforeEach(() => {
  resetRegistries();
  documentId = fakeDom.reset();
  holder.dom = fakeDom;
  setDocumentId(documentId);
  setNodeFor(nodeFor);
  setNodePeek((id) => wrapperCache.get(id) ?? null);
  // index.ts wires the collection factories and the scoped queries during install.
  setMakeNodeList(makeNodeList);
  setMakeChildrenCollection(makeChildrenCollection);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNamedNodeMap(makeNamedNodeMap);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
  page = new DocumentImpl();
  setDocumentImpl(page);
  wrapperCache.set(documentId, page);
  // A detached container keeps the trees small; no connected callbacks run.
  tree = page.createElement("div");
});

function add(tag: string, attributes: Record<string, string> = {}): Element {
  const element = page.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
  tree.appendChild(element);
  return element;
}

describe("ARIA element reflection", () => {
  it("looks up a single element by its exact ID", () => {
    const first = add("div", { id: "first" });
    const second = add("div", { id: "second" });
    const referrer = add("div");
    referrer.setAttribute("aria-activedescendant", "first second");
    expect(referrer.ariaActiveDescendantElement).toBeNull();
    referrer.setAttribute("aria-activedescendant", "first");
    expect(referrer.ariaActiveDescendantElement).toBe(first);
    referrer.setAttribute("aria-activedescendant", "second");
    expect(referrer.ariaActiveDescendantElement).toBe(second);
    referrer.setAttribute("aria-activedescendant", "");
    expect(referrer.ariaActiveDescendantElement).toBeNull();
  });

  it("writes and clears a single element reference", () => {
    const target = add("div");
    const referrer = add("div");
    referrer.ariaActiveDescendantElement = target;
    expect(referrer.getAttribute("aria-activedescendant")).toBe("");
    expect(referrer.ariaActiveDescendantElement).toBe(target);
    referrer.ariaActiveDescendantElement = null;
    expect(referrer.hasAttribute("aria-activedescendant")).toBe(false);
    expect(referrer.ariaActiveDescendantElement).toBeNull();
    referrer.ariaActiveDescendantElement = target;
    Reflect.set(referrer, "ariaActiveDescendantElement", undefined);
    expect(referrer.hasAttribute("aria-activedescendant")).toBe(false);
    expect(referrer.ariaActiveDescendantElement).toBeNull();
    expect(() => Reflect.set(referrer, "ariaActiveDescendantElement", "first")).toThrow(TypeError);
  });

  it("reflects element lists from IDREFs with a frozen identity", () => {
    const first = add("div", { id: "first" });
    const second = add("div", { id: "second" });
    const referrer = add("div", { "aria-controls": "first second" });
    const list = referrer.ariaControlsElements;
    expect(list).toEqual([first, second]);
    expect(Object.isFrozen(list)).toBe(true);
    expect(referrer.ariaControlsElements).toBe(list);
    referrer.setAttribute("aria-controls", "second");
    expect(referrer.ariaControlsElements).not.toBe(list);
    expect(referrer.ariaControlsElements).toEqual([second]);
  });

  it("distinguishes an empty list from a cleared one", () => {
    const referrer = add("div");
    referrer.ariaActionsElements = [];
    expect(referrer.ariaActionsElements).toEqual([]);
    expect(referrer.getAttribute("aria-actions")).toBe("");
    referrer.ariaActionsElements = null;
    expect(referrer.ariaActionsElements).toBeNull();
    expect(referrer.hasAttribute("aria-actions")).toBe(false);
    referrer.ariaActionsElements = [];
    Reflect.set(referrer, "ariaActionsElements", undefined);
    expect(referrer.ariaActionsElements).toBeNull();
    expect(referrer.hasAttribute("aria-actions")).toBe(false);
  });

  it("reflects aria-actions from its content attribute", () => {
    const target = add("div", { id: "action-target" });
    const referrer = add("div", { "aria-actions": "action-target" });
    expect(referrer.ariaActionsElements).toEqual([target]);
  });

  it("rejects non-iterables and non-Element items", () => {
    const referrer = add("div");
    expect(() => Reflect.set(referrer, "ariaOwnsElements", 5)).toThrow(TypeError);
    expect(() => Reflect.set(referrer, "ariaOwnsElements", {})).toThrow(TypeError);
    expect(() => Reflect.set(referrer, "ariaOwnsElements", [referrer, {}])).toThrow(TypeError);
  });
});

describe("ARIA element reflection scope", () => {
  it("rejects a light-DOM reference into a shadow tree", () => {
    const host = add("div");
    const root = host.attachShadow({ mode: "open" });
    const inner = page.createElement("span");
    inner.setAttribute("id", "inner");
    root.appendChild(inner);
    host.ariaLabelledByElements = [inner];
    expect(host.ariaLabelledByElements).toEqual([]);
  });

  it("accepts a shadow reference to a light-DOM ancestor", () => {
    const host = add("div");
    const root = host.attachShadow({ mode: "open" });
    const inner = page.createElement("input");
    root.appendChild(inner);
    const light = add("div", { id: "light" });
    inner.ariaLabelledByElements = [light];
    expect(inner.ariaLabelledByElements).toEqual([light]);
  });

  it("resolves a reference after its target moves into the referrer's tree", () => {
    const host = add("div");
    const root = host.attachShadow({ mode: "open" });
    const label = page.createElement("span");
    label.setAttribute("id", "moving-label");
    root.appendChild(label);
    const input = add("input");
    input.ariaLabelledByElements = [label];
    expect(input.ariaLabelledByElements).toEqual([]);
    tree.appendChild(label);
    expect(input.ariaLabelledByElements).toEqual([label]);
    root.appendChild(label);
    expect(input.ariaLabelledByElements).toEqual([]);
  });

  it("keeps a detached reference until it joins the tree", () => {
    const target = page.createElement("div");
    target.setAttribute("id", "detached-target");
    const referrer = add("div");
    referrer.ariaControlsElements = [target];
    expect(referrer.ariaControlsElements).toEqual([]);
    tree.appendChild(target);
    expect(referrer.ariaControlsElements).toEqual([target]);
  });

  it("filters out-of-scope aria-actions targets", () => {
    const host = add("div");
    const root = host.attachShadow({ mode: "open" });
    const inner = page.createElement("div");
    root.appendChild(inner);
    host.ariaActionsElements = [inner];
    expect(host.ariaActionsElements).toEqual([]);
  });
});

describe("enumerated ARIA attributes", () => {
  it("keeps nullable reflection for a missing attribute", () => {
    const element = add("div");
    expect(element.ariaAutoComplete).toBeNull();
    expect(element.ariaBusy).toBeNull();
    expect(element.ariaDisabled).toBeNull();
    expect(element.ariaHidden).toBeNull();
    expect(element.ariaLive).toBeNull();
  });

  it("canonicalizes keywords and maps the fallbacks", () => {
    const element = add("div");
    element.setAttribute("aria-autocomplete", "INLINE");
    expect(element.ariaAutoComplete).toBe("inline");
    element.setAttribute("aria-autocomplete", "");
    expect(element.ariaAutoComplete).toBe("none");
    element.setAttribute("aria-busy", "");
    expect(element.ariaBusy).toBe("false");
    element.setAttribute("aria-checked", "");
    expect(element.ariaChecked).toBeNull();
    element.setAttribute("aria-sort", "bogus");
    expect(element.ariaSort).toBe("none");
    element.setAttribute("aria-invalid", "SPELLING");
    expect(element.ariaInvalid).toBe("spelling");
  });
});
