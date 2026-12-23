// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Range and Selection compatibility with Attr boundary points, cross-tree
// endpoints, normalize() rescoping, and the flattened tree. The wasm tree is
// faked the way test/shadow-idl.test.ts fakes it: the shim classes are real, so
// the assertions run against the same code the page reaches.

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  TEXT_NODE,
} from "../src/constants.js";
// Document, Element and node-base come first: they seed the module graph in the
// order index.ts uses, so element/index.ts sees html-element.ts initialized.
import { DocumentImpl } from "../src/document.js";
// html-element seeds HTMLElement before element/index pulls dialog.ts, which
// reaches form-data.ts at module scope.
import "../src/element/html-element.js";
import { Element, InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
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
import { AttrCls, DocumentFragmentImpl, makeNodeList, mintShadowRoot } from "../src/collections.js";
import {
  RangeImpl,
  StaticRangeImpl,
  getSelection,
  rangeBeforeNormalizeAbsorb,
} from "../src/range.js";
import {
  setDocumentId,
  setDocumentImpl,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
} from "../src/state.js";
import type { FakeNode } from "./fake-node.js";

const holder = vi.hoisted(() => ({
  dom: null as FakeDom | null,
  document: null as DocumentImpl | null,
}));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    // range.ts reads the document binding directly, and the spread above
    // snapshots a `let` export, so keep it live for the tests.
    get documentImpl() {
      return holder.document;
    },
  };
});

// The wasm DOM surface ranges and selection touch: identities, child links,
// shadow attachment, and named slot assignment. A shadow root keeps its host as
// the traversal parent, as blitz does. Node ids are never reused, so one test's
// assignment cannot answer for the next.
class FakeDom {
  nodes: FakeNode[] = [];
  // Shadow root id -> host id, and the reverse, as attachShadow records them.
  shadowHosts = new Map<number, number>();
  hostRoots = new Map<number, number>();
  // Named slot assignment: slot id -> assigned node ids, and the reverse.
  slotAssignments = new Map<number, number[]>();
  nodeSlots = new Map<number, number>();
  private documentId = -1;

  constructor() {
    this.reset();
  }

  reset(): number {
    this.documentId = this.push(this.node(DOCUMENT_NODE, "#document", ""));
    this.shadowHosts.clear();
    this.hostRoots.clear();
    this.slotAssignments.clear();
    this.nodeSlots.clear();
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
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
  }
  isInclusiveAncestor(ancestorId: number, nodeId: number): boolean {
    let cur = nodeId;
    for (let hops = 0; hops < 1024; hops++) {
      if (cur === ancestorId) return true;
      const parent = this.nodes[cur]?.parent ?? -1;
      if (parent < 0) return false;
      cur = parent;
    }
    return false;
  }
  descendantsOf(id: number): number[] {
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
  querySelectorAllInSubtree(): number[] {
    return [];
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  createElement(tag: string): number {
    return this.push(this.node(ELEMENT_NODE, tag.toUpperCase(), tag));
  }
  createElementNS(ns: string, localName: string): number {
    return this.push(this.node(ELEMENT_NODE, localName.toUpperCase(), localName, "", ns));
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
  setNodeText(id: number, text: string): void {
    const node = this.nodes[id];
    if (node) node.nodeValue = text;
  }
  textContent(id: number): string {
    let out = "";
    const walk = (nodeId: number): void => {
      const node = this.nodes[nodeId];
      if (!node) return;
      if (node.nodeType === TEXT_NODE) {
        out += node.nodeValue;
        return;
      }
      for (const child of node.childIds) walk(child);
    };
    walk(id);
    return out;
  }
  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
    childNode.parent = parent;
  }
  insertBeforeNode(parent: number, child: number, reference: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    // A reference of 0 means "append": node ids start at the document.
    const index = reference > 0 ? parentNode.childIds.indexOf(reference) : -1;
    if (index >= 0) parentNode.childIds.splice(index, 0, child);
    else parentNode.childIds.push(child);
    childNode.parent = parent;
  }
  removeNode(id: number): void {
    this.detach(id);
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
  nodeSubtree(): null {
    return null;
  }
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
  assignedNodesOf(slotId: number): number[] {
    return this.slotAssignments.get(slotId) ?? [];
  }
  assignedSlotOf(nodeId: number): number {
    return this.nodeSlots.get(nodeId) ?? -1;
  }
  // Named slot assignment as the core computes it: the slot records the node and
  // the node records the slot.
  assign(slotId: number, nodeIds: number[]): void {
    this.slotAssignments.set(slotId, nodeIds);
    for (const id of nodeIds) this.nodeSlots.set(id, slotId);
  }
}

const fakeDom = new FakeDom();
let page: DocumentImpl;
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
  setMakeNodeList(makeNodeList);
  page = new DocumentImpl();
  setDocumentImpl(page);
  holder.document = page;
  // nodeFor answers the document id with the page document, as index.ts does.
  wrapperCache.set(documentId, page);
});

// ----- helpers -----------------------------------------------------------

function expectDomException(run: () => void, name: string): void {
  let thrown: unknown = null;
  try {
    run();
  } catch (error) {
    thrown = error;
  }
  if (thrown === null) throw new Error(`expected a ${name} DOMException, nothing was thrown`);
  if (!(thrown instanceof DOMException)) {
    throw new Error(`expected a ${name} DOMException, got ${String(thrown)}`);
  }
  expect(thrown.name).toBe(name);
}

// An Attr is an Idl.Node but not one of the shim's BoundaryNodes, so the tests
// reach the Range methods through the same loose boundary the WebIDL layer uses
// for page arguments.
function callRange(range: RangeImpl, method: string, ...args: unknown[]): unknown {
  const fn: unknown = Reflect.get(range, method);
  if (typeof fn !== "function") throw new TypeError(`Range.${method} is not a function`);
  return Reflect.apply(fn, range, args);
}

// DocumentImpl.createAttribute builds the same object; this keeps the test free
// of the attribute-mutation recording a real setAttribute would queue.
function makeAttr(value: string): AttrCls {
  const attr: AttrCls = Object.create(AttrCls.prototype);
  attr._name = "x";
  attr._value = value;
  attr._nodeValue = value;
  attr._textContent = value;
  attr._namespaceURI = null;
  attr._prefix = null;
  attr._localName = "x";
  attr._ownerElement = null;
  return attr;
}

function attrRootedRange(attr: AttrCls): RangeImpl {
  const range = new RangeImpl();
  callRange(range, "selectNodeContents", attr);
  return range;
}

function appendText(parent: Element, text: string): TextNode {
  const node = page.createTextNode(text);
  parent.appendChild(node);
  return node;
}

function attachToDocument(node: Element): void {
  fakeDom.appendChildNode(documentId, node._id);
}

interface TextRun {
  parent: Element;
  first: TextNode;
  second: TextNode;
  third: TextNode;
}

function makeTextRun(): TextRun {
  const parent = page.createElement("div");
  attachToDocument(parent);
  const first = appendText(parent, "ab");
  const second = appendText(parent, "cd");
  const third = appendText(parent, "ef");
  return { parent, first, second, third };
}

// Node.normalize() merges `absorbed` into `primary`: the hub calls the hook with
// the primary Text's length, then removes the sibling. The merged data write is
// the hub's, and must not fire range updates of its own.
function absorbSibling(
  parent: Element,
  primary: TextNode,
  absorbed: TextNode,
  absorbedIndex: number,
): void {
  const merged = primary.data + absorbed.data;
  rangeBeforeNormalizeAbsorb(parent, primary, absorbed, absorbedIndex, primary.data.length);
  parent.removeChild(absorbed);
  fakeDom.setNodeText(primary._id, merged);
}

function makeRange(startNode: NodeBase, startOffset: number): RangeImpl {
  const range = new RangeImpl();
  range.setStart(startNode, startOffset);
  range.setEnd(startNode, startOffset);
  return range;
}

// ----- Attr boundary points ----------------------------------------------

describe("Range with Attr nodes", () => {
  it("accepts an Attr at offset 0 and reports its DOM length as 0", () => {
    const attr = makeAttr("abc");

    const start = new RangeImpl();
    callRange(start, "setStart", attr, 0);
    expect(start.startContainer).toBe(attr);
    expect(start.startOffset).toBe(0);

    const end = new RangeImpl();
    callRange(end, "setEnd", attr, 0);
    expect(end.endContainer).toBe(attr);
    expect(end.endOffset).toBe(0);

    const contents = attrRootedRange(attr);
    expect(contents.startContainer).toBe(attr);
    expect(contents.endContainer).toBe(attr);
    expect(contents.endOffset).toBe(0);
    expect(contents.collapsed).toBe(true);
    expect(contents.commonAncestorContainer).toBe(attr);
  });

  it("rejects offsets past an Attr's length of 0", () => {
    const attr = makeAttr("abc");
    expectDomException(() => callRange(new RangeImpl(), "setStart", attr, 1), "IndexSizeError");
    expectDomException(() => callRange(new RangeImpl(), "setEnd", attr, 1), "IndexSizeError");
  });

  it("rejects the parent-based setters and selectNode on an Attr", () => {
    const attr = makeAttr("abc");
    for (const method of ["setStartBefore", "setStartAfter", "setEndBefore", "setEndAfter"]) {
      expectDomException(() => callRange(new RangeImpl(), method, attr), "InvalidNodeTypeError");
    }
    expectDomException(
      () => callRange(new RangeImpl(), "selectNode", attr),
      "InvalidNodeTypeError",
    );
  });

  it("separates an Attr root from the document root in the point queries", () => {
    const attr = makeAttr("abc");
    const documentRange = new RangeImpl();
    expectDomException(
      () => callRange(documentRange, "comparePoint", attr, 0),
      "WrongDocumentError",
    );
    expect(callRange(documentRange, "isPointInRange", attr, 0)).toBe(false);
    expect(callRange(documentRange, "intersectsNode", attr)).toBe(false);

    const attrRange = attrRootedRange(attr);
    expect(callRange(attrRange, "comparePoint", attr, 0)).toBe(0);
    expectDomException(() => callRange(attrRange, "comparePoint", attr, 1), "IndexSizeError");
    expect(callRange(attrRange, "isPointInRange", attr, 0)).toBe(true);
    expectDomException(() => callRange(attrRange, "isPointInRange", attr, 1), "IndexSizeError");
    expect(callRange(attrRange, "intersectsNode", attr)).toBe(true);
  });

  it("compares boundary points within one Attr root and rejects a foreign root", () => {
    const attr = makeAttr("abc");
    const first = attrRootedRange(attr);
    const second = attrRootedRange(attr);
    for (const how of [
      RangeImpl.START_TO_START,
      RangeImpl.START_TO_END,
      RangeImpl.END_TO_END,
      RangeImpl.END_TO_START,
    ]) {
      expect(first.compareBoundaryPoints(how, second)).toBe(0);
    }
    expectDomException(
      () => first.compareBoundaryPoints(RangeImpl.START_TO_START, new RangeImpl()),
      "WrongDocumentError",
    );
  });

  it("treats the content methods on an Attr-rooted range as no-ops", () => {
    const attr = makeAttr("abc");
    const range = attrRootedRange(attr);

    range.deleteContents();
    expect(range.startContainer).toBe(attr);
    expect(range.startOffset).toBe(0);
    expect(range.collapsed).toBe(true);

    const extracted = range.extractContents();
    expect(extracted.childNodes.length).toBe(0);
    expect(range.startContainer).toBe(attr);

    const cloned = range.cloneContents();
    expect(cloned.childNodes.length).toBe(0);

    const copy = range.cloneRange();
    expect(copy.startContainer).toBe(attr);
    expect(copy.startOffset).toBe(0);
    expect(copy.endContainer).toBe(attr);
    expect(copy.endOffset).toBe(0);

    expect(range.toString()).toBe("");
    expect(String(range)).toBe("");
  });

  it("throws HierarchyRequestError when an Attr would receive or be inserted as content", () => {
    const attr = makeAttr("abc");
    const range = attrRootedRange(attr);
    const span = page.createElement("span");
    expectDomException(() => range.insertNode(span), "HierarchyRequestError");
    expect(span.parentNode).toBeNull();
    expectDomException(
      () => range.surroundContents(page.createElement("span")),
      "HierarchyRequestError",
    );

    const container = page.createElement("div");
    attachToDocument(container);
    const existing = appendText(container, "ab");
    const containerRange = new RangeImpl();
    containerRange.setStart(container, 0);
    containerRange.setEnd(container, 0);
    expectDomException(
      () => callRange(containerRange, "insertNode", attr),
      "HierarchyRequestError",
    );
    expect(container.childNodes.length).toBe(1);
    expect(container.firstChild).toBe(existing);
  });

  // Negative control: StaticRange keeps rejecting Attr boundary points, so the
  // live Range support above did not widen the static constructor.
  it("keeps rejecting an Attr as a StaticRange boundary", () => {
    const attr = makeAttr("abc");
    expectDomException(() => {
      Reflect.construct(StaticRangeImpl, [
        { startContainer: attr, startOffset: 0, endContainer: attr, endOffset: 0 },
      ]);
    }, "InvalidNodeTypeError");
  });

  // Negative control: the insertNode rewrite still splits a Text start
  // container and inserts the node between the halves.
  it("still splits a Text start container and inserts in place", () => {
    const container = page.createElement("div");
    attachToDocument(container);
    const text = appendText(container, "abcdef");
    const span = page.createElement("span");
    const range = new RangeImpl();
    range.setStart(text, 3);
    range.setEnd(text, 3);
    range.insertNode(span);
    expect(text.data).toBe("abc");
    expect(container.childNodes.length).toBe(3);
    expect(container.childNodes[1]).toBe(span);
    expect(container.childNodes[2]?.textContent).toBe("def");
    expect(range.endContainer).toBe(container);
    expect(range.endOffset).toBe(2);
  });
});

// ----- cross-tree ranges -------------------------------------------------

interface ShadowFixture {
  container: Element;
  lightText: TextNode;
  shadowRoot: Element;
  shadowText: TextNode;
}

function makeShadowFixture(mode: "open" | "closed" = "open"): ShadowFixture {
  const container = page.createElement("div");
  attachToDocument(container);
  const paragraph = page.createElement("p");
  container.appendChild(paragraph);
  const lightText = appendText(paragraph, "abcdef");

  const host = page.createElement("div");
  container.appendChild(host);
  const shadowRoot = host.attachShadow({ mode });
  if (!(shadowRoot instanceof Element)) throw new Error("expected a ShadowRoot wrapper");
  const shadowSpan = page.createElement("span");
  shadowRoot.appendChild(shadowSpan);
  const shadowText = appendText(shadowSpan, "InnerText");
  return { container, lightText, shadowRoot, shadowText };
}

describe("cross-tree Range content methods", () => {
  it("clones, extracts and deletes nothing for a selection across a shadow boundary", () => {
    const { lightText, shadowText } = makeShadowFixture();
    const selection = getSelection();
    selection.setBaseAndExtent(lightText, 3, shadowText, 5);
    const range = selection.getRangeAt(0);

    const cloned = range.cloneContents();
    expect(cloned.childNodes.length).toBe(0);

    const extracted = range.extractContents();
    expect(extracted.childNodes.length).toBe(0);
    expect(lightText.data).toBe("abcdef");
    expect(shadowText.data).toBe("InnerText");

    range.deleteContents();
    expect(lightText.data).toBe("abcdef");
    expect(shadowText.data).toBe("InnerText");
  });

  // Negative control: both endpoints inside one shadow tree keep cloning and
  // extracting their text normally.
  it("still clones and extracts a same-tree range inside a shadow root", () => {
    const { shadowText } = makeShadowFixture();
    const selection = getSelection();
    selection.setBaseAndExtent(shadowText, 0, shadowText, 5);
    const range = selection.getRangeAt(0);

    const cloned = range.cloneContents();
    expect(cloned.childNodes.length).toBe(1);
    expect(cloned.firstChild?.textContent).toBe("Inner");

    const extracted = range.extractContents();
    expect(extracted.childNodes.length).toBe(1);
    expect(extracted.firstChild?.textContent).toBe("Inner");
    expect(shadowText.data).toBe("Text");
  });
});

// ----- normalize() rescoping ---------------------------------------------

describe("rangeBeforeNormalizeAbsorb", () => {
  it("remaps an endpoint inside the absorbed Text onto the primary Text", () => {
    const { parent, first, second } = makeTextRun();
    const range = makeRange(second, 1);
    absorbSibling(parent, first, second, 1);
    expect(range.startContainer).toBe(first);
    expect(range.startOffset).toBe(3);
    expect(range.endContainer).toBe(first);
    expect(range.endOffset).toBe(3);
  });

  it("remaps an endpoint at the absorbed index onto the primary Text", () => {
    const { parent, first, second } = makeTextRun();
    const range = makeRange(parent, 1);
    absorbSibling(parent, first, second, 1);
    expect(range.startContainer).toBe(first);
    expect(range.startOffset).toBe(2);
  });

  it("lets rangeBeforeRemove shift an endpoint after the absorbed index", () => {
    const { parent, first, second } = makeTextRun();
    const range = makeRange(parent, 2);
    absorbSibling(parent, first, second, 1);
    expect(range.startContainer).toBe(parent);
    expect(range.startOffset).toBe(1);
  });

  // Negative control: endpoints before the merge point are untouched.
  it("leaves endpoints before the absorbed sibling alone", () => {
    const { parent, first, second } = makeTextRun();
    const inside = makeRange(first, 1);
    const before = makeRange(parent, 0);
    absorbSibling(parent, first, second, 1);
    expect(inside.startContainer).toBe(first);
    expect(inside.startOffset).toBe(1);
    expect(before.startContainer).toBe(parent);
    expect(before.startOffset).toBe(0);
  });
});

// ----- flattened tree ----------------------------------------------------

describe("Selection.containsNode in the flattened tree", () => {
  it("reports an unassigned light child of a shadow host as not contained", () => {
    for (const mode of ["open", "closed"] as const) {
      const host = page.createElement("div");
      attachToDocument(host);
      const unassigned = page.createElement("span");
      host.appendChild(unassigned);
      const text = appendText(unassigned, "not assigned");

      const shadowRoot = host.attachShadow({ mode });
      const shadowSpan = page.createElement("span");
      shadowRoot.appendChild(shadowSpan);
      appendText(shadowSpan, "in shadow");

      const selection = getSelection();
      selection.selectAllChildren(host);
      expect(selection.containsNode(unassigned), mode).toBe(false);
      expect(selection.containsNode(text), mode).toBe(false);
      // Negative control: Range points keep DOM-tree semantics.
      expect(selection.getRangeAt(0).comparePoint(unassigned, 0), mode).toBe(0);
      expect(selection.getRangeAt(0).comparePoint(text, 0), mode).toBe(0);
    }
  });

  it("reports a slotted light child as contained and its slot fallback as not", () => {
    const host = page.createElement("div");
    attachToDocument(host);
    const shadowRoot = host.attachShadow({ mode: "open" });
    const slot = page.createElement("slot");
    shadowRoot.appendChild(slot);
    const fallback = page.createElement("span");
    slot.appendChild(fallback);
    const fallbackText = appendText(fallback, "default");

    const assigned = page.createElement("span");
    host.appendChild(assigned);
    const assignedText = appendText(assigned, "assigned");
    fakeDom.assign(slot._id, [assigned._id]);

    const selection = getSelection();
    selection.selectAllChildren(host);
    expect(selection.containsNode(assigned)).toBe(true);
    expect(selection.containsNode(assignedText)).toBe(true);
    expect(selection.containsNode(fallback)).toBe(false);
    expect(selection.containsNode(fallbackText)).toBe(false);
  });
});
