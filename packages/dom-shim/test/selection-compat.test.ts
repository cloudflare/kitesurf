// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Selection and Range compatibility: direction/type, bidi and word modify,
// composed-range validation, coalesced selectionchange, Document.open, Attr
// boundary points, cross-tree ranges, normalize rescoping and the flattened tree.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  DOCTYPE_NODE,
  ELEMENT_NODE,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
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
  SelectionImpl,
  getSelection,
  handleDocumentOpenForSelection,
  rangeBeforeNormalizeAbsorb,
  resetSelectionCompatState,
} from "../src/range.js";
import {
  setDocumentId,
  setDocumentImpl,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
} from "../src/state.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
import type { FakeNode } from "./fake-node.js";

const holder = vi.hoisted(() => ({
  dom: null as FakeDom | null,
  document: null as DocumentImpl | null,
  selectionChanges: 0,
}));

vi.mock("../src/events/dispatch.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/events/dispatch.js")>();
  return {
    ...actual,
    dispatchTrustedEvent: (target: object | null, event: unknown): boolean => {
      if (
        event !== null &&
        typeof event === "object" &&
        Reflect.get(event, "type") === "selectionchange"
      )
        holder.selectionChanges += 1;
      return actual.dispatchTrustedEvent(target, event);
    },
  };
});

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
    get documentImpl() {
      return holder.document;
    },
  };
});

class FakeDom {
  nodes: FakeNode[] = [];
  shadowHosts = new Map<number, number>();
  hostRoots = new Map<number, number>();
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
    for (let cur = nodeId; cur >= 0; cur = this.nodes[cur]?.parent ?? -1)
      if (cur === ancestorId) return true;
    return false;
  }

  descendantsOf(id: number): number[] {
    return (this.nodes[id]?.childIds ?? []).flatMap((child) => [
      child,
      ...this.descendantsOf(child),
    ]);
  }

  querySelectorAllInSubtree(): number[] {
    return [];
  }

  querySelector(selector: string): number {
    const wanted = selector.toLowerCase();
    return (
      [this.documentId, ...this.descendantsOf(this.documentId)].find(
        (id) =>
          this.nodes[id].nodeType === ELEMENT_NODE &&
          this.nodes[id].localName.toLowerCase() === wanted,
      ) ?? -1
    );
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
    const node = this.nodes[id];
    if (!node) return "";
    return node.nodeType === TEXT_NODE
      ? node.nodeValue
      : node.childIds.map((child) => this.textContent(child)).join("");
  }

  appendChildNode(parent: number, child: number): void {
    const p = this.nodes[parent],
      c = this.nodes[child];
    if (!p || !c) return;
    this.detach(child);
    p.childIds.push(child);
    c.parent = parent;
  }

  insertBeforeNode(parent: number, child: number, reference: number): void {
    const p = this.nodes[parent],
      c = this.nodes[child];
    if (!p || !c) return;
    this.detach(child);
    const index = reference > 0 ? p.childIds.indexOf(reference) : -1;
    if (index >= 0) p.childIds.splice(index, 0, child);
    else p.childIds.push(child);
    c.parent = parent;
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
    for (const child of source.childIds) this.appendChildNode(copyId, this.deepCloneNode(child));
    return copyId;
  }

  nodeSubtree(): null {
    return null;
  }

  attachShadow(hostId: number, mode: string): number {
    if ((mode !== "open" && mode !== "closed") || !this.nodes[hostId] || this.hostRoots.has(hostId))
      return -1;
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
    for (let cur = nodeId; cur >= 0; cur = this.nodes[cur]?.parent ?? -1) {
      const parent = this.nodes[cur]?.parent ?? -1;
      if (parent < 0) return -1;
      if (this.shadowHosts.has(parent)) return parent;
    }
    return -1;
  }

  assignedNodesOf(slotId: number): number[] {
    return this.slotAssignments.get(slotId) ?? [];
  }

  assignedSlotOf(nodeId: number): number {
    return this.nodeSlots.get(nodeId) ?? -1;
  }

  assign(slotId: number, nodeIds: number[]): void {
    this.slotAssignments.set(slotId, nodeIds);
    for (const id of nodeIds) this.nodeSlots.set(id, slotId);
  }
}

const fakeDom = new FakeDom();

let page: DocumentImpl;

let body: Element;

let documentId = -1;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrapperCache.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE)
    node = fragmentIds.has(id)
      ? new DocumentFragmentImpl(id, info)
      : new (resolveElementClass(info.localName, declaredElementNamespace(id, info)))(
          id,
          info,
          InternalElementCtorToken,
        );
  else if (info.nodeType === TEXT_NODE) node = new TextNode(id, info);
  else if (info.nodeType === COMMENT_NODE) node = new CommentNode(id, info);
  else if (info.nodeType === DOCUMENT_FRAGMENT_NODE) node = mintShadowRoot(id, info);
  else node = new GenericNode(id, info);
  wrapperCache.set(id, node);
  if (info.nodeType !== DOCUMENT_NODE) nodeOwnerDoc.set(node, page);
  return node;
}

beforeEach(() => {
  vi.useFakeTimers();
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
  wrapperCache.set(documentId, page);
  finalizeInterface(
    SelectionImpl,
    idlInterfaceMeta("Selection", { brandOps: true, brandAttrs: true }),
  );
  resetSelectionCompatState();
  holder.selectionChanges = 0;
  body = page.createElement("body");
  fakeDom.appendChildNode(documentId, body._id);
});

afterEach(() => {
  vi.runAllTimers();
  vi.useRealTimers();
});

function expectDomException(run: () => void, name: string): void {
  let thrown: unknown = null;
  try {
    run();
  } catch (error) {
    thrown = error;
  }
  if (!(thrown instanceof DOMException))
    throw new Error(`expected a ${name} DOMException, got ${String(thrown)}`);

  expect(thrown.name).toBe(name);
}

function callRange(range: RangeImpl, method: string, ...args: unknown[]): unknown {
  const fn: unknown = Reflect.get(range, method);
  if (typeof fn !== "function") throw new TypeError(`Range.${method} is not a function`);
  return Reflect.apply(fn, range, args);
}

function callGetComposedRanges(selection: object, value: unknown): unknown {
  const fn: unknown = Reflect.get(selection, "getComposedRanges");
  if (typeof fn !== "function")
    throw new TypeError("Selection.getComposedRanges is not a function");
  return Reflect.apply(fn, selection, [value]);
}

function appendText(parent: Element, text: string): TextNode {
  const node = page.createTextNode(text);
  parent.appendChild(node);
  return node;
}

function attachToDocument(node: Element): void {
  fakeDom.appendChildNode(documentId, node._id);
}

function makeText(content: string): TextNode {
  const div = page.createElement("div");
  body.appendChild(div);
  return appendText(div, content);
}

function countSelectionChanges() {
  holder.selectionChanges = 0;
  return {
    get count() {
      return holder.selectionChanges;
    },
  };
}

function makeShadowText() {
  const host = page.createElement("div");
  body.appendChild(host);
  const shadowRoot = host.attachShadow({ mode: "open" });
  if (!(shadowRoot instanceof Element)) throw new Error("expected a ShadowRoot wrapper");
  const span = page.createElement("span");
  shadowRoot.appendChild(span);
  return { host, shadowRoot, text: appendText(span, "Inner") };
}

function makeDoctype(): NodeBase {
  const id = fakeDom.nodes.length;
  fakeDom.nodes.push({
    nodeType: DOCTYPE_NODE,
    nodeName: "html",
    localName: "html",
    nodeValue: "",
    parent: documentId,
    childIds: [],
    attributes: [],
  });
  fakeDom.nodes[documentId].childIds.push(id);
  const node = nodeFor(id);
  if (!node) throw new Error("expected a doctype wrapper");
  return node;
}

function makeAttr(value: string): AttrCls {
  const attr: AttrCls = Object.create(AttrCls.prototype);
  Object.assign(attr, {
    _name: "x",
    _value: value,
    _nodeValue: value,
    _textContent: value,
    _namespaceURI: null,
    _prefix: null,
    _localName: "x",
    _ownerElement: null,
  });
  return attr;
}

function attrRootedRange(attr: AttrCls): RangeImpl {
  const range = new RangeImpl();
  callRange(range, "selectNodeContents", attr);
  return range;
}

function makeRange(startNode: NodeBase, startOffset: number): RangeImpl {
  const range = new RangeImpl();
  range.setStart(startNode, startOffset);
  range.setEnd(startNode, startOffset);
  return range;
}

function makeTextRun() {
  const parent = page.createElement("div");
  attachToDocument(parent);
  const first = appendText(parent, "ab");
  const second = appendText(parent, "cd");
  appendText(parent, "ef");
  return { parent, first, second };
}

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

describe("Selection.direction and Selection.type", () => {
  it("reports type and direction across empty, caret and range states", () => {
    const text = makeText("abcdef"),
      s = getSelection();
    expect([s.type, s.direction]).toEqual(["None", "none"]);
    s.collapse(text, 2);
    expect([s.type, s.isCollapsed, s.direction]).toEqual(["Caret", true, "none"]);
    s.setBaseAndExtent(text, 0, text, 5);
    expect([s.type, s.direction]).toEqual(["Range", "forward"]);
    s.setBaseAndExtent(text, 5, text, 2);
    expect([s.type, s.direction]).toEqual(["Range", "backward"]);
    s.setBaseAndExtent(text, 3, text, 3);
    expect([s.type, s.direction]).toEqual(["Caret", "none"]);
    s.collapse(text, 2);
    s.extend(text, 4);
    expect(s.direction).toBe("forward");
    s.extend(text, 0);
    expect(s.direction).toBe("backward");
    s.extend(text, 2);
    expect([s.isCollapsed, s.direction]).toEqual([true, "none"]);
    s.setBaseAndExtent(text, 0, text, 5);
    s.collapseToStart();
    expect([s.direction, s.focusOffset]).toEqual(["none", 0]);
    s.setBaseAndExtent(text, 0, text, 5);
    s.collapseToEnd();
    expect([s.direction, s.focusOffset]).toEqual(["none", 5]);
  });

  it("reports forward for selectAllChildren and addRange", () => {
    const text = makeText("abcdef"),
      div = text.parentNode;
    if (!(div instanceof Element)) throw new Error("expected the text's parent element");
    const s = getSelection(),
      range = new RangeImpl(),
      collapsed = new RangeImpl();
    s.selectAllChildren(div);
    expect([s.type, s.direction]).toEqual(["Range", "forward"]);
    s.removeAllRanges();
    range.setStart(text, 1);
    range.setEnd(text, 3);
    s.addRange(range);
    expect(s.direction).toBe("forward");
    s.removeAllRanges();
    collapsed.setStart(text, 2);
    collapsed.setEnd(text, 2);
    s.addRange(collapsed);
    expect([s.direction, s.type]).toEqual(["none", "Caret"]);
  });
});

const BIDI_FIXTURES: Record<string, { text: string; dir: "ltr" | "rtl" | "auto" }> = {
  "pure-ltr": { text: "Hello World", dir: "ltr" },
  "pure-rtl": { text: "\u0645\u0631\u062d\u0628\u0627 \u0639\u0627\u0644\u0645", dir: "rtl" },
  "rtl-in-ltr": { text: "\u05d0\u05d1\u05d2\u05d3\u05d4\u05d5", dir: "ltr" },
  "ltr-in-rtl": { text: "Hello World", dir: "rtl" },
  "mixed-ltr": { text: "Hello \u05d0\u05d1\u05d2\u05d3\u05d4\u05d5 World", dir: "ltr" },
  "mixed-auto": { text: "\u05d0\u05d1\u05d2\u05d3\u05d4\u05d5 Hello World", dir: "auto" },
};

type BidiVector = [
  id: string,
  count: number,
  direction: "forward" | "backward" | "left" | "right",
  start: number,
  end: number,
];

const MODIFY_VECTORS: BidiVector[] = [
  ["pure-ltr", 2, "forward", 3, 5],
  ["pure-ltr", 2, "backward", 5, 3],
  ["pure-rtl", 2, "forward", 2, 4],
  ["pure-rtl", 2, "backward", 4, 2],
  ["rtl-in-ltr", 2, "forward", 2, 4],
  ["rtl-in-ltr", 2, "backward", 4, 2],
  ["ltr-in-rtl", 2, "forward", 3, 5],
  ["ltr-in-rtl", 2, "backward", 5, 3],
  ["mixed-ltr", 3, "forward", 4, 7],
  ["mixed-ltr", 3, "backward", 11, 8],
  ["mixed-ltr", 3, "forward", 7, 10],
  ["mixed-ltr", 3, "backward", 14, 11],
  ["mixed-auto", 3, "forward", 5, 8],
  ["mixed-auto", 3, "backward", 17, 14],
  ["pure-ltr", 2, "right", 3, 5],
  ["pure-ltr", 2, "left", 5, 3],
  ["pure-rtl", 2, "right", 4, 2],
  ["pure-rtl", 2, "left", 2, 4],
  ["rtl-in-ltr", 2, "right", 4, 2],
  ["rtl-in-ltr", 2, "left", 2, 4],
  ["ltr-in-rtl", 2, "right", 3, 5],
  ["ltr-in-rtl", 2, "left", 5, 3],
  ["mixed-ltr", 3, "right", 4, 11],
  ["mixed-ltr", 3, "left", 11, 4],
  ["mixed-ltr", 3, "right", 7, 14],
  ["mixed-ltr", 3, "left", 14, 7],
  ["mixed-auto", 3, "right", 17, 5],
  ["mixed-auto", 3, "left", 5, 17],
];

for (const [id, count, direction, start, end] of MODIFY_VECTORS) {
  for (const alter of ["move", "extend"] as const) {
    it(`${alter} ${direction} ${count} in ${id} from ${start} reaches ${end}`, () => {
      const fixture = BIDI_FIXTURES[id];
      if (!fixture) throw new Error(`unknown bidi fixture ${id}`);
      const div = page.createElement("div");
      body.appendChild(div);
      fakeDom.nodes[div._id].attributes = ["dir", fixture.dir];
      const text = appendText(div, fixture.text),
        s = getSelection();
      s.collapse(text, start);
      for (let step = 0; step < count; step++) s.modify(alter, direction, "character");
      if (alter === "extend") expect([s.anchorNode, s.anchorOffset]).toEqual([text, start]);
      expect([s.focusNode, s.focusOffset]).toEqual([text, end]);
    });
  }
}

describe("Selection.modify word and character depth", () => {
  it("moves by word across script, symbol, whitespace and surrogate boundaries", () => {
    const cases: Array<[string, number, "forward" | "backward", number]> = [
      ["\ud6a1\uc9c4DJ", 0, "forward", 2],
      ["\ud6a1\uc9c4DJ", 4, "backward", 2],
      ["~>>>>>p+++", 6, "backward", 0],
      ["~>>>>>p+++", 7, "forward", 10],
      ["ab cd", 2, "forward", 5],
      ["ab cd", 3, "backward", 0],
      ["\u6f22\u5b57abc", 0, "forward", 2],
      ["\ud83d\ude00ab", 0, "forward", 2],
      ["\ud83d\ude00ab", 4, "backward", 2],
    ];
    for (const [content, start, direction, end] of cases) {
      const text = makeText(content),
        s = getSelection();
      s.collapse(text, start);
      s.modify("move", direction, "word");
      expect([s.focusNode, s.focusOffset], `${content} ${direction}`).toEqual([text, end]);
    }
  });

  it("falls back to the text run to cross into a sibling element", () => {
    const div = page.createElement("div"),
      first = appendText(div, "ab"),
      span = page.createElement("span");
    body.appendChild(div);
    div.appendChild(span);
    const second = appendText(span, "cd"),
      s = getSelection();
    s.collapse(first, 2);
    s.modify("move", "forward", "word");
    expect([s.focusNode, s.focusOffset]).toEqual([second, 2]);
  });

  it("steps characters without splitting surrogate pairs", () => {
    const text = makeText("a\ud83d\ude00b"),
      s = getSelection();
    for (const [start, direction, end] of [
      [1, "forward", 3],
      [3, "backward", 1],
      [1, "right", 3],
      [3, "left", 1],
    ] as const) {
      s.collapse(text, start);
      s.modify("move", direction, "character");
      expect(s.focusOffset, direction).toBe(end);
    }
  });

  it("steps characters by grapheme cluster", () => {
    const combining = makeText("e\u0301x");
    const s = getSelection();
    for (const [start, direction, end] of [
      [0, "forward", 2],
      [2, "backward", 0],
      [1, "forward", 3],
      [1, "backward", 0],
      [0, "right", 2],
      [2, "left", 0],
    ] as const) {
      s.collapse(combining, start);
      s.modify("move", direction, "character");
      expect(s.focusOffset, `${start} ${direction}`).toBe(end);
    }
    const family = makeText("a\u{1F468}\u200D\u{1F469}\u200D\u{1F467}b");
    for (const [start, direction, end] of [
      [1, "forward", 9],
      [9, "backward", 1],
      [2, "forward", 10],
      [2, "backward", 1],
    ] as const) {
      s.collapse(family, start);
      s.modify("move", direction, "character");
      expect(s.focusOffset, `${start} ${direction}`).toBe(end);
    }
  });

  it("collapses a non-collapsed move and walks line and document boundaries", () => {
    const text = makeText("abcdef"),
      s = getSelection();
    s.setBaseAndExtent(text, 1, text, 4);
    s.modify("move", "forward", "character");
    expect([s.isCollapsed, s.focusOffset, s.direction]).toEqual([true, 4, "none"]);
    s.setBaseAndExtent(text, 1, text, 4);
    s.modify("move", "backward", "character");
    expect([s.isCollapsed, s.focusOffset]).toEqual([true, 1]);
    const firstDiv = page.createElement("div"),
      secondDiv = page.createElement("div");
    body.appendChild(firstDiv);
    body.appendChild(secondDiv);
    const first = appendText(firstDiv, "ab"),
      second = appendText(secondDiv, "cd");
    s.collapse(first, 1);
    s.modify("move", "forward", "lineboundary");
    expect([s.focusNode, s.focusOffset]).toEqual([first, 2]);
    s.collapse(second, 1);
    s.modify("move", "backward", "lineboundary");
    expect([s.focusNode, s.focusOffset]).toEqual([second, 0]);
    s.collapse(second, 1);
    s.modify("move", "forward", "documentboundary");
    expect([s.focusNode, s.focusOffset]).toEqual([second, 2]);
    s.modify("move", "backward", "documentboundary");
    expect([s.focusNode, s.focusOffset]).toEqual([text, 0]);
    s.collapse(second, 1);
    s.modify("jump", "forward", "character");
    s.modify("move", "sideways", "character");
    s.modify("move", "forward", "glyph");
    expect(s.focusOffset).toBe(1);
  });

  it("falls back to a logical step past the bidi run-length cap", () => {
    const text = makeText("a".repeat(70_000)),
      s = getSelection();
    s.collapse(text, 5);
    s.modify("move", "right", "character");
    expect(s.focusOffset).toBe(6);
  });
});

describe("Selection.deleteFromDocument and getComposedRanges", () => {
  it("deletes a range, ignores collapsed or empty selections, and validates composed-range options", () => {
    const text = makeText("abcdef"),
      s = getSelection();
    s.setBaseAndExtent(text, 1, text, 4);
    vi.runAllTimers();
    const events = countSelectionChanges();
    s.deleteFromDocument();
    expect([text.data, s.isCollapsed, s.direction]).toEqual(["aef", true, "none"]);
    vi.runAllTimers();
    expect(events.count).toBe(1);
    s.collapse(text, 1);
    vi.runAllTimers();
    const quiet = countSelectionChanges();
    s.deleteFromDocument();
    vi.runAllTimers();
    expect([quiet.count, text.data]).toEqual([0, "aef"]);
    s.removeAllRanges();
    s.deleteFromDocument();
    expect(text.data).toBe("aef");
    const div = page.createElement("div");
    for (const options of [123, "x", { shadowRoots: 42 }, { shadowRoots: [div] }])
      expect(() => callGetComposedRanges(s, options)).toThrow(TypeError);
    expect(callGetComposedRanges(s, undefined)).toEqual([]);
    expect(callGetComposedRanges(s, {})).toEqual([]);
    const { shadowRoot, text: shadowText } = makeShadowText();
    s.setBaseAndExtent(shadowText, 0, shadowText, 2);
    const composed = s.getComposedRanges({ shadowRoots: [shadowRoot] });
    expect([
      composed.length,
      composed[0]?.startContainer,
      composed[0]?.startOffset,
      composed[0]?.endOffset,
    ]).toEqual([1, shadowText, 0, 2]);
  });
});

describe("selectionchange coalescing and Document.open", () => {
  it("fires one event for many mutations and none for empty removeAllRanges", () => {
    const text = makeText("abcdef"),
      s = getSelection(),
      events = countSelectionChanges();
    s.removeAllRanges();
    s.empty();
    vi.runAllTimers();
    expect(events.count).toBe(0);
    s.collapse(text, 0);
    s.collapse(text, 2);
    s.collapse(text, 4);
    expect(events.count).toBe(0);
    vi.runAllTimers();
    expect(events.count).toBe(1);
    const dropped = countSelectionChanges();
    s.removeAllRanges();
    vi.runAllTimers();
    expect([dropped.count, s.rangeCount]).toEqual([1, 0]);
  });

  it("keeps the Selection object on Document.open and resets clear mode once", () => {
    const text = makeText("abc"),
      s = getSelection();
    s.setBaseAndExtent(text, 0, text, 3);
    vi.runAllTimers();
    const events = countSelectionChanges();
    handleDocumentOpenForSelection(s, page);
    expect(getSelection()).toBe(s);
    expect([s.rangeCount, s.anchorNode, s.anchorOffset, s.isCollapsed, s.direction]).toEqual([
      1,
      page,
      0,
      true,
      "none",
    ]);
    vi.runAllTimers();
    expect(events.count).toBe(1);
    s.setBaseAndExtent(text, 0, text, 3);
    vi.runAllTimers();
    const clear = countSelectionChanges();
    handleDocumentOpenForSelection(s, page, true);
    expect([s.rangeCount, s.direction]).toEqual([0, "none"]);
    vi.runAllTimers();
    expect(clear.count).toBe(1);
    const emptyReset = countSelectionChanges();
    handleDocumentOpenForSelection(s, page, true);
    vi.runAllTimers();
    expect(emptyReset.count).toBe(1);
    const { text: shadowText } = makeShadowText();
    s.setBaseAndExtent(shadowText, 0, shadowText, 2);
    vi.runAllTimers();
    handleDocumentOpenForSelection(s, page);
    expect(s.rangeCount).toBe(0);
  });

  it("keeps a separate clear-mode notification per document and cancels on reset", () => {
    const s = getSelection(),
      events = countSelectionChanges(),
      other = page.createElement("div");
    handleDocumentOpenForSelection(s, page, true);
    handleDocumentOpenForSelection(s, other, true);
    vi.runAllTimers();
    expect(events.count).toBe(2);
    const cancelled = countSelectionChanges();
    handleDocumentOpenForSelection(s, page, true);
    resetSelectionCompatState();
    vi.runAllTimers();
    expect(cancelled.count).toBe(0);
  });
});

describe("Selection negative controls", () => {
  it("keeps WebIDL arities and error semantics", () => {
    const proto = SelectionImpl.prototype;
    expect([
      proto.setBaseAndExtent.length,
      proto.extend.length,
      proto.collapse.length,
      proto.deleteFromDocument.length,
      proto.getComposedRanges.length,
      proto.modify.length,
      proto.addRange.length,
      proto.removeRange.length,
      proto.getRangeAt.length,
    ]).toEqual([4, 1, 1, 0, 0, 0, 1, 1, 1]);
    const text = makeText("abc"),
      s = getSelection();
    expectDomException(() => s.collapseToStart(), "InvalidStateError");
    expectDomException(() => s.collapseToEnd(), "InvalidStateError");
    expectDomException(() => s.extend(text, 0), "InvalidStateError");
    expectDomException(() => s.collapse(text, 99), "IndexSizeError");
    s.setBaseAndExtent(text, 0, text, 1);
    expectDomException(() => s.setBaseAndExtent(text, 0, text, 99), "IndexSizeError");
    expectDomException(() => s.extend(text, 99), "IndexSizeError");
    const doctype = makeDoctype();
    expectDomException(() => s.collapse(doctype, 0), "InvalidNodeTypeError");
    expectDomException(() => s.extend(doctype, 0), "InvalidNodeTypeError");
  });

  it("keeps a detached node a silent no-op", () => {
    const host = page.createElement("div"),
      detached = appendText(host, "xy"),
      s = getSelection();
    s.setBaseAndExtent(detached, 0, detached, 1);
    expect(s.rangeCount).toBe(0);
    const range = new RangeImpl();
    range.setStart(detached, 0);
    range.setEnd(detached, 1);
    s.addRange(range);
    expect(s.rangeCount).toBe(0);
  });
});

describe("Range with Attr nodes", () => {
  it("accepts Attr boundary points and keeps content methods no-ops", () => {
    const attr = makeAttr("abc"),
      start = new RangeImpl(),
      end = new RangeImpl(),
      range = attrRootedRange(attr);
    callRange(start, "setStart", attr, 0);
    callRange(end, "setEnd", attr, 0);
    expect([start.startContainer, start.startOffset, end.endContainer, end.endOffset]).toEqual([
      attr,
      0,
      attr,
      0,
    ]);
    expect([
      range.startContainer,
      range.endContainer,
      range.endOffset,
      range.collapsed,
      range.commonAncestorContainer,
    ]).toEqual([attr, attr, 0, true, attr]);
    expect([
      callRange(range, "comparePoint", attr, 0),
      callRange(range, "isPointInRange", attr, 0),
      callRange(range, "intersectsNode", attr),
    ]).toEqual([0, true, true]);
    const second = attrRootedRange(attr);
    for (const how of [
      RangeImpl.START_TO_START,
      RangeImpl.START_TO_END,
      RangeImpl.END_TO_END,
      RangeImpl.END_TO_START,
    ])
      expect(range.compareBoundaryPoints(how, second)).toBe(0);
    range.deleteContents();
    expect([range.startContainer, range.startOffset, range.collapsed]).toEqual([attr, 0, true]);
    expect([
      range.extractContents().childNodes.length,
      range.cloneContents().childNodes.length,
    ]).toEqual([0, 0]);
    const copy = range.cloneRange();
    expect([copy.startContainer, copy.startOffset, copy.endContainer, copy.endOffset]).toEqual([
      attr,
      0,
      attr,
      0,
    ]);
    expect([range.toString(), String(range)]).toEqual(["", ""]);
    const documentRange = new RangeImpl();
    expectDomException(
      () => callRange(documentRange, "comparePoint", attr, 0),
      "WrongDocumentError",
    );
    expect([
      callRange(documentRange, "isPointInRange", attr, 0),
      callRange(documentRange, "intersectsNode", attr),
    ]).toEqual([false, false]);
  });

  it("rejects invalid Attr operations and still splits a Text start container", () => {
    const attr = makeAttr("abc");
    expectDomException(() => callRange(new RangeImpl(), "setStart", attr, 1), "IndexSizeError");
    expectDomException(() => callRange(new RangeImpl(), "setEnd", attr, 1), "IndexSizeError");
    for (const method of ["setStartBefore", "setStartAfter", "setEndBefore", "setEndAfter"])
      expectDomException(() => callRange(new RangeImpl(), method, attr), "InvalidNodeTypeError");
    expectDomException(
      () => callRange(new RangeImpl(), "selectNode", attr),
      "InvalidNodeTypeError",
    );
    expectDomException(
      () => callRange(attrRootedRange(attr), "comparePoint", attr, 1),
      "IndexSizeError",
    );
    expectDomException(
      () => callRange(attrRootedRange(attr), "isPointInRange", attr, 1),
      "IndexSizeError",
    );
    expectDomException(
      () => attrRootedRange(attr).compareBoundaryPoints(RangeImpl.START_TO_START, new RangeImpl()),
      "WrongDocumentError",
    );
    const range = attrRootedRange(attr);
    expectDomException(() => range.insertNode(page.createElement("span")), "HierarchyRequestError");
    expectDomException(
      () => range.surroundContents(page.createElement("span")),
      "HierarchyRequestError",
    );
    const container = page.createElement("div"),
      containerRange = new RangeImpl();
    attachToDocument(container);
    const existing = appendText(container, "ab");
    containerRange.setStart(container, 0);
    containerRange.setEnd(container, 0);
    expectDomException(
      () => callRange(containerRange, "insertNode", attr),
      "HierarchyRequestError",
    );
    expect([container.childNodes.length, container.firstChild]).toEqual([1, existing]);
    expectDomException(() => {
      Reflect.construct(StaticRangeImpl, [
        { startContainer: attr, startOffset: 0, endContainer: attr, endOffset: 0 },
      ]);
    }, "InvalidNodeTypeError");
    const splitContainer = page.createElement("div"),
      span = page.createElement("span"),
      split = new RangeImpl();
    attachToDocument(splitContainer);
    const text = appendText(splitContainer, "abcdef");
    split.setStart(text, 3);
    split.setEnd(text, 3);
    split.insertNode(span);
    expect([
      text.data,
      splitContainer.childNodes.length,
      splitContainer.childNodes[1],
      splitContainer.childNodes[2]?.textContent,
      split.endContainer,
      split.endOffset,
    ]).toEqual(["abc", 3, span, "def", splitContainer, 2]);
  });
});

describe("cross-tree Range content methods", () => {
  it("clones, extracts and deletes nothing across a shadow boundary but works inside one", () => {
    const container = page.createElement("div"),
      paragraph = page.createElement("p"),
      host = page.createElement("div");
    attachToDocument(container);
    container.appendChild(paragraph);
    const lightText = appendText(paragraph, "abcdef");
    container.appendChild(host);
    const shadowRoot = host.attachShadow({ mode: "open" });
    if (!(shadowRoot instanceof Element)) throw new Error("expected a ShadowRoot wrapper");
    const shadowSpan = page.createElement("span"),
      s = getSelection();
    shadowRoot.appendChild(shadowSpan);
    const shadowText = appendText(shadowSpan, "InnerText");
    s.setBaseAndExtent(lightText, 3, shadowText, 5);
    const range = s.getRangeAt(0);
    expect([
      range.cloneContents().childNodes.length,
      range.extractContents().childNodes.length,
    ]).toEqual([0, 0]);
    range.deleteContents();
    expect([lightText.data, shadowText.data]).toEqual(["abcdef", "InnerText"]);
    s.setBaseAndExtent(shadowText, 0, shadowText, 5);
    const inner = s.getRangeAt(0);
    expect([
      inner.cloneContents().firstChild?.textContent,
      inner.extractContents().firstChild?.textContent,
      shadowText.data,
    ]).toEqual(["Inner", "Inner", "Text"]);
  });
});

describe("rangeBeforeNormalizeAbsorb", () => {
  it("remaps absorbed endpoints and leaves earlier endpoints alone", () => {
    const { parent, first, second } = makeTextRun();
    const inside = makeRange(second, 1),
      atIndex = makeRange(parent, 1),
      after = makeRange(parent, 2),
      before = makeRange(parent, 0),
      earlier = makeRange(first, 1);
    absorbSibling(parent, first, second, 1);
    expect([
      inside.startContainer,
      inside.startOffset,
      inside.endContainer,
      inside.endOffset,
    ]).toEqual([first, 3, first, 3]);
    expect([
      atIndex.startContainer,
      atIndex.startOffset,
      after.startContainer,
      after.startOffset,
    ]).toEqual([first, 2, parent, 1]);
    expect([
      earlier.startContainer,
      earlier.startOffset,
      before.startContainer,
      before.startOffset,
    ]).toEqual([first, 1, parent, 0]);
  });
});

describe("Selection.containsNode in the flattened tree", () => {
  it("excludes unassigned light children and slot fallback, including slotted content", () => {
    for (const mode of ["open", "closed"] as const) {
      const host = page.createElement("div"),
        unassigned = page.createElement("span");
      attachToDocument(host);
      host.appendChild(unassigned);
      const text = appendText(unassigned, "not assigned"),
        shadowRoot = host.attachShadow({ mode }),
        shadowSpan = page.createElement("span");
      shadowRoot.appendChild(shadowSpan);
      appendText(shadowSpan, "in shadow");
      const s = getSelection();
      s.selectAllChildren(host);
      expect([s.containsNode(unassigned), s.containsNode(text)], mode).toEqual([false, false]);
      expect(
        [s.getRangeAt(0).comparePoint(unassigned, 0), s.getRangeAt(0).comparePoint(text, 0)],
        mode,
      ).toEqual([0, 0]);
    }
    const host = page.createElement("div"),
      slot = page.createElement("slot"),
      fallback = page.createElement("span"),
      assigned = page.createElement("span");
    attachToDocument(host);
    const shadowRoot = host.attachShadow({ mode: "open" });
    shadowRoot.appendChild(slot);
    slot.appendChild(fallback);
    const fallbackText = appendText(fallback, "default");
    host.appendChild(assigned);
    const assignedText = appendText(assigned, "assigned");
    fakeDom.assign(slot._id, [assigned._id]);
    const s = getSelection();
    s.selectAllChildren(host);
    expect([
      s.containsNode(assigned),
      s.containsNode(assignedText),
      s.containsNode(fallback),
      s.containsNode(fallbackText),
    ]).toEqual([true, true, false, false]);
  });
});
