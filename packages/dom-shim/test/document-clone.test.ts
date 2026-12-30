// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  Element,
  HTML_ELEMENT_INTERFACES,
  InternalElementCtorToken,
  resolveElementClass,
} from "../src/element/index.js";
import {
  CommentNode,
  GenericNode,
  type NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import { elemNs, resetRegistries } from "../src/registries.js";
import { setDocumentImpl, setNodeFor, setNodePeek } from "../src/state.js";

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

interface FakeNode {
  nodeType: number;
  nodeName: string;
  localName: string;
  nodeValue: string;
  namespaceURI?: string;
  parent: number;
  childIds: number[];
  attributes: string[];
}

// A minimal wasm DOM: ids, identity, child links and the create/clone calls the
// shim makes. It mirrors blitz's HTML lowercasing and XML case preservation.
class FakeDom {
  nodes: FakeNode[] = [];
  constructor() {
    this.nodes.push(this.node(DOCUMENT_NODE, "#document", ""));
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
  documentNodeId(): number {
    return 0;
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
  firstElementChildId(id: number): number {
    for (const cid of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[cid]?.nodeType === ELEMENT_NODE) return cid;
    }
    return -1;
  }
  lastElementChildId(id: number): number {
    const kids = this.nodes[id]?.childIds ?? [];
    for (let i = kids.length - 1; i >= 0; i--) {
      if (this.nodes[kids[i]]?.nodeType === ELEMENT_NODE) return kids[i];
    }
    return -1;
  }
  childElementCount(id: number): number {
    let count = 0;
    for (const cid of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[cid]?.nodeType === ELEMENT_NODE) count++;
    }
    return count;
  }
  elementChildIds(id: number): Uint32Array {
    const out: number[] = [];
    for (const cid of this.nodes[id]?.childIds ?? []) {
      if (this.nodes[cid]?.nodeType === ELEMENT_NODE) out.push(cid);
    }
    return new Uint32Array(out);
  }
  adjacentElementSiblingId(id: number, forward: boolean): number {
    const pid = this.nodes[id]?.parent ?? -1;
    const kids = this.nodes[pid]?.childIds ?? [];
    const idx = kids.indexOf(id);
    if (idx < 0) return -1;
    if (forward) {
      for (let i = idx + 1; i < kids.length; i++) {
        if (this.nodes[kids[i]]?.nodeType === ELEMENT_NODE) return kids[i];
      }
    } else {
      for (let i = idx - 1; i >= 0; i--) {
        if (this.nodes[kids[i]]?.nodeType === ELEMENT_NODE) return kids[i];
      }
    }
    return -1;
  }
  lastChildId(id: number): number {
    return this.nodes[id]?.childIds.at(-1) ?? -1;
  }
  elementChildIdAt(id: number, index: number): number {
    return this.elementChildIds(id)[index] ?? -1;
  }
  adjacentSiblingId(id: number, forward: boolean): number {
    const siblings = this.nodes[this.parentId(id)]?.childIds ?? [];
    const index = siblings.indexOf(id);
    return index < 0 ? -1 : (siblings[index + (forward ? 1 : -1)] ?? -1);
  }
  subtreeContent(): number {
    return 0;
  }
  isInclusiveAncestor(ancestor: number, id: number): boolean {
    let current = id;
    while (current >= 0 && current !== ancestor) current = this.parentId(current);
    return current >= 0;
  }
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }
  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
  }
  createElementNS(ns: string, localName: string): number {
    const isHtml = ns === HTML_NS;
    return this.push(
      this.node(
        ELEMENT_NODE,
        isHtml ? localName.toUpperCase() : localName,
        localName,
        "",
        ns || undefined,
      ),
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
  replaceChildInParent(
    parentId: number,
    child: number,
    old: number,
    wantNewContent: boolean,
    wantOldContent: boolean,
    checkDetached: boolean,
  ): number {
    const childNode = this.nodes[child];
    const oldNode = this.nodes[old];
    if (!childNode || !oldNode) return -1;
    let parent = parentId;
    if (parentId >= 0) {
      const parentNode = this.nodes[parentId];
      if (!parentNode || oldNode.parent !== parentId) return -1;
      if (parentNode.nodeType !== ELEMENT_NODE && parentNode.nodeType !== DOCUMENT_NODE) {
        return -1;
      }
    } else {
      if (oldNode.parent < 0) return -2;
      parent = oldNode.parent;
      const parentNode = this.nodes[parent];
      if (!parentNode || parentNode.nodeType !== ELEMENT_NODE) return -1;
      if (parentNode.localName === "template") return -1;
      if (parentNode.parent === 0) return -1;
    }
    if (childNode.nodeType === DOCUMENT_NODE) return -1;
    const isLeaf = childNode.childIds.length === 0;
    const isSelf = child === old;
    if (parent === child || (!isLeaf && this.isInclusiveAncestor(child, parent))) return -1;
    const oldContent = wantOldContent ? this.subtreeContent() : 0;
    if (!isSelf && wantOldContent && (oldContent & 2) !== 0) return -1;
    const oldParent = childNode.parent;
    const wasMoved = oldParent >= 0;
    const inDetachedParent =
      checkDetached && oldParent >= 0 && !this.isInclusiveAncestor(0, oldParent);
    const oldInDetachedParent = !isSelf && checkDetached && !this.isInclusiveAncestor(0, parent);
    if (!isSelf) {
      this.detach(child);
      const siblings = this.nodes[parent].childIds;
      const at = siblings.indexOf(old);
      siblings.splice(at < 0 ? siblings.length : at, 0, child);
      childNode.parent = parent;
      this.detach(old);
    }
    const newContent = wantNewContent ? this.subtreeContent() : 0;
    let flags = newContent;
    if (wasMoved) flags |= 4;
    if (inDetachedParent) flags |= 8;
    if (!isSelf && (oldContent & 1) !== 0) flags |= 16;
    if (oldInDetachedParent) flags |= 32;
    const oldParentField =
      oldParent < 0 || (oldParent === parent && parentId < 0) ? 0 : oldParent + 1;
    return oldParentField * 64 + flags;
  }
  insertChildNode(
    parent: number,
    child: number,
    reference: number,
    wantContent: boolean,
    checkDetached: boolean,
  ): number {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return -1;
    if (
      parentNode.nodeType !== ELEMENT_NODE &&
      parentNode.nodeType !== DOCUMENT_NODE &&
      parentNode.nodeType !== DOCUMENT_FRAGMENT_NODE
    ) {
      return -1;
    }
    if (parent === child || this.isInclusiveAncestor(child, parent)) return -1;
    let effectiveReference = reference;
    if (reference >= 0) {
      if (!this.nodes[reference]) return -1;
      if (this.parentId(reference) !== parent) return -1;
      if (reference === child) effectiveReference = this.adjacentSiblingId(child, true);
    }
    const oldParent = childNode.parent;
    const wasMoved = oldParent >= 0;
    const inDetachedParent =
      checkDetached && oldParent >= 0 && !this.isInclusiveAncestor(0, oldParent);
    this.detach(child);
    if (effectiveReference < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(parentNode.childIds.indexOf(effectiveReference), 0, child);
    childNode.parent = parent;
    const content = wantContent ? this.subtreeContent() : 0;
    let flags = content;
    if (wasMoved) flags |= 4;
    if (inDetachedParent) flags |= 8;
    const oldParentField = oldParent < 0 ? 0 : oldParent + 1;
    return oldParentField * 16 + flags;
  }
  removeChildNode(
    parent: number,
    child: number,
    wantContent: boolean,
    checkDetached: boolean,
  ): number {
    if (!this.nodes[parent] || !this.nodes[child]) return -1;
    if (this.parentId(child) !== parent) return -1;
    const content = wantContent ? this.subtreeContent() : 0;
    if ((content & 2) !== 0) return -1;
    const inDetachedParent = checkDetached && !this.isInclusiveAncestor(0, parent);
    this.detach(child);
    let flags = content;
    if (inDetachedParent) flags |= 8;
    return flags;
  }
  clearChildren(
    parent: number,
    wantNames: boolean,
    forbidIframes: boolean,
    checkDetached: boolean,
  ): number[] {
    const parentNode = this.nodes[parent];
    if (!parentNode) return [];
    if (parentNode.nodeType !== ELEMENT_NODE && parentNode.nodeType !== DOCUMENT_NODE) return [];
    if (forbidIframes && this.nodes.some((node) => node.localName === "iframe")) return [];
    const descendants = this.descendantsOf(parent);
    const hasNames =
      wantNames &&
      descendants.some((id) =>
        (this.nodes[id]?.attributes ?? []).some(
          (entry, index) => index % 2 === 0 && entry === "id",
        ),
      );
    const inDetachedParent = checkDetached && !this.isInclusiveAncestor(0, parent);
    const detached = parentNode.childIds.slice();
    for (const child of detached) this.detach(child);
    const flags = (hasNames ? 1 : 0) | (inDetachedParent ? 8 : 0);
    return [flags, ...detached];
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
  cloneSubtree(id: number): number {
    const source = this.nodes[id];
    if (!source) return 0;
    const copyId = this.deepCloneNode(id);
    let flags = source.childIds.length > 0 ? 1 : 0;
    const scan = (nodeId: number): void => {
      const node = this.nodes[nodeId];
      if (node.nodeType === COMMENT_NODE) flags |= 2;
      else if (node.nodeType === ELEMENT_NODE) {
        const local = node.localName.toLowerCase();
        if (local === "template") flags |= 16;
        else if (local === "script") flags |= 4;
        else if (local === "input" || local === "textarea") flags |= 8;
      }
      for (const child of node.childIds) scan(child);
    };
    scan(copyId);
    return copyId * 256 + flags;
  }
  querySelectorInSubtree(): number {
    return -1;
  }
  querySelectorAllInSubtree(): number[] {
    return [];
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  querySelectorAll(): number[] {
    return [];
  }
  descendantsOf(id: number): number[] {
    const out: number[] = [];
    const walk = (nodeId: number) => {
      for (const child of this.nodes[nodeId]?.childIds ?? []) {
        out.push(child);
        walk(child);
      }
    };
    walk(id);
    return out;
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
}

let dom: FakeDom;
let page: DocumentImpl;
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = dom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    const entry = elemNs.get(id);
    const Cls = resolveElementClass(info.localName, entry ? entry.ns : HTML_NS);
    node = new Cls(id, info, InternalElementCtorToken);
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  return node;
}

beforeEach(() => {
  resetRegistries();
  dom = new FakeDom();
  holder.dom = dom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  page = new DocumentImpl();
  setDocumentImpl(page);
});

interface CloneableDocument {
  cloneNode(deep?: boolean): CloneableDocument;
  createElement(tag: string): Element;
}

function asCloneableDocument(doc: object): CloneableDocument {
  if (!("cloneNode" in doc) || typeof doc.cloneNode !== "function") {
    throw new Error("expected detached document with cloneNode");
  }
  return doc as CloneableDocument;
}

function cloneElement(el: unknown, deep: boolean): Element {
  if (!(el instanceof Element)) {
    throw new Error("expected Element");
  }
  const cloned = el.cloneNode(deep);
  if (!(cloned instanceof Element)) {
    throw new Error("expected cloned Element");
  }
  return cloned;
}

it("keeps an HTML document's element mode across a clone", () => {
  const doc = asCloneableDocument(page.implementation.createHTMLDocument("")).cloneNode();
  const div = doc.createElement("div");
  expect(div).toBeInstanceOf(HTML_ELEMENT_INTERFACES.HTMLDivElement);
  expect(div.namespaceURI).toBe(HTML_NS);
  expect(div.style).toBeDefined();
});

it("keeps createDocument's HTML namespace across a clone", () => {
  const doc = asCloneableDocument(page.implementation.createDocument(HTML_NS, "html")).cloneNode();
  expect(doc.createElement("div")).toBeInstanceOf(HTML_ELEMENT_INTERFACES.HTMLDivElement);
});

it.each([false, true])("preserves an XHTML element's case across a clone (deep: %s)", (deep) => {
  const doc = page.implementation.createDocument(HTML_NS, "html");
  expect(cloneElement(doc.createElement("Foo"), deep).localName).toBe("Foo");
});

it("leaves a null-namespace document's elements in no namespace", () => {
  const doc = asCloneableDocument(page.implementation.createDocument(null, "root")).cloneNode();
  expect(doc.createElement("div").namespaceURI).toBeNull();
});

it("still lowercases names in an HTML document", () => {
  expect(cloneElement(page.createElement("Foo"), false).localName).toBe("foo");
});
