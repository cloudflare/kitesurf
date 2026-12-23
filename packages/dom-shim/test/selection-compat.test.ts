// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Selection API compatibility: tri-state direction and type, bidi word and
// character movement, composed-range validation, coalesced selectionchange and
// the Document.open() lifecycle. The wasm tree is faked the way
// test/range-selection-compat.test.ts fakes it, so the real SelectionImpl runs.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  DOCTYPE_NODE,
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
import { DocumentFragmentImpl, makeNodeList, mintShadowRoot } from "../src/collections.js";
import { RangeImpl, SelectionImpl, getSelection } from "../src/range.js";
import {
  setDocumentId,
  setDocumentImpl,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
} from "../src/state.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
import {
  computeSelectionDirection,
  computeSelectionType,
  handleDocumentOpenForSelection,
  installSelectionCompat,
  resolveBidiCharacterStep,
  resolveBidiCharacterStepWithVisual,
  resolveWordBoundary,
  scheduleCoalescedSelectionChange,
  validateComposedRangeOptions,
  type ModifyDirection,
  type SelectionCompatHandle,
} from "../src/selection-compat.js";
import type { FakeNode } from "./fake-node.js";

const holder = vi.hoisted(() => ({
  dom: null as FakeDom | null,
  document: null as DocumentImpl | null,
  selectionChanges: 0,
}));

// The document wrapper's id is not the fake document id, so a trusted dispatch
// to it throws inside Selection's own try/catch. Count the dispatch attempt,
// which is what "the Selection reported a change" means.
vi.mock("../src/events/dispatch.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/events/dispatch.js")>();
  return {
    ...actual,
    dispatchTrustedEvent: (target: object | null, event: unknown): boolean => {
      if (event !== null && typeof event === "object") {
        if (Reflect.get(event, "type") === "selectionchange") holder.selectionChanges += 1;
      }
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
    // range.ts reads the document binding directly, and the spread above
    // snapshots a `let` export, so keep it live for the tests.
    get documentImpl() {
      return holder.document;
    },
  };
});

// The wasm DOM surface ranges and selection touch: identities, child links,
// shadow attachment, and named slot assignment. Node ids are never reused, so
// one test's assignment cannot answer for the next.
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
  // document.body and document.documentElement look their tags up by selector.
  querySelector(selector: string): number {
    const wanted = selector.toLowerCase();
    const ids = [this.documentId, ...this.descendantsOf(this.documentId)];
    for (const id of ids) {
      const node = this.nodes[id];
      if (node.nodeType !== ELEMENT_NODE) continue;
      if (node.localName.toLowerCase() === wanted) return id;
    }
    return -1;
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
  assign(slotId: number, nodeIds: number[]): void {
    this.slotAssignments.set(slotId, nodeIds);
    for (const id of nodeIds) this.nodeSlots.set(id, slotId);
  }
}

const fakeDom = new FakeDom();
let page: DocumentImpl;
let body: Element;
let documentId = -1;
let compat: SelectionCompatHandle;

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
  // nodeFor answers the document id with the page document, as index.ts does.
  wrapperCache.set(documentId, page);
  compat = installSelectionCompat(SelectionImpl.prototype, { getDocument: () => holder.document });
  // index.ts pins the IDL arities and brand checks right after installing.
  finalizeInterface(
    SelectionImpl,
    idlInterfaceMeta("Selection", { brandOps: true, brandAttrs: true }),
  );
  compat.reset();
  holder.selectionChanges = 0;
  body = page.createElement("body");
  fakeDom.appendChildNode(documentId, body._id);
});

afterEach(() => {
  vi.runAllTimers();
  vi.useRealTimers();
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

function appendText(parent: Element, text: string): TextNode {
  const node = page.createTextNode(text);
  parent.appendChild(node);
  return node;
}

function makeText(content: string): TextNode {
  const div = page.createElement("div");
  body.appendChild(div);
  return appendText(div, content);
}

function countSelectionChanges(): { readonly count: number } {
  holder.selectionChanges = 0;
  return {
    get count(): number {
      return holder.selectionChanges;
    },
  };
}

// getComposedRanges takes dictionary input, so the tests reach it through the
// same loose boundary the WebIDL layer uses for page arguments.
function callGetComposedRanges(selection: object, value: unknown): unknown {
  const fn: unknown = Reflect.get(selection, "getComposedRanges");
  if (typeof fn !== "function")
    throw new TypeError("Selection.getComposedRanges is not a function");
  return Reflect.apply(fn, selection, [value]);
}

interface ShadowText {
  host: Element;
  shadowRoot: Element;
  text: TextNode;
}

function makeShadowText(): ShadowText {
  const host = page.createElement("div");
  body.appendChild(host);
  const shadowRoot = host.attachShadow({ mode: "open" });
  if (!(shadowRoot instanceof Element)) throw new Error("expected a ShadowRoot wrapper");
  const span = page.createElement("span");
  shadowRoot.appendChild(span);
  const text = appendText(span, "Inner");
  return { host, shadowRoot, text };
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

// ----- pure helpers ------------------------------------------------------

describe("computeSelectionType and computeSelectionDirection", () => {
  it("reports None, Caret and Range for the three range states", () => {
    expect(computeSelectionType(0, true)).toBe("None");
    expect(computeSelectionType(1, true)).toBe("Caret");
    expect(computeSelectionType(1, false)).toBe("Range");
  });

  it("reports none for an empty or collapsed selection and keeps the tracked direction", () => {
    expect(computeSelectionDirection(0, true, "forward")).toBe("none");
    expect(computeSelectionDirection(1, true, "backward")).toBe("none");
    expect(computeSelectionDirection(1, false, "forward")).toBe("forward");
    expect(computeSelectionDirection(1, false, "backward")).toBe("backward");
  });
});

describe("resolveWordBoundary", () => {
  it("splits a Hangul to Latin transition, as move-by-word-korean.html expects", () => {
    expect(resolveWordBoundary("\ud6a1\uc9c4DJ", 0, true)).toBe(2);
    expect(resolveWordBoundary("\ud6a1\uc9c4DJ", 4, false)).toBe(2);
  });

  it("keeps a symbol run together, as move-by-word-with-symbol.html expects", () => {
    expect(resolveWordBoundary("~>>>>>p+++", 6, false)).toBe(0);
    expect(resolveWordBoundary("~>>>>>p+++", 7, true)).toBe(10);
  });

  it("skips leading whitespace and stops at the next class change", () => {
    expect(resolveWordBoundary("ab cd", 2, true)).toBe(5);
    expect(resolveWordBoundary("ab cd", 3, false)).toBe(0);
    expect(resolveWordBoundary("\u6f22\u5b57abc", 0, true)).toBe(2);
  });

  it("clamps out-of-range offsets and handles empty text", () => {
    expect(resolveWordBoundary("", 0, true)).toBe(0);
    expect(resolveWordBoundary("", 0, false)).toBe(0);
    expect(resolveWordBoundary("abc", 99, true)).toBe(3);
    expect(resolveWordBoundary("abc", -4, false)).toBe(0);
  });

  it("never splits a surrogate pair", () => {
    expect(resolveWordBoundary("\ud83d\ude00ab", 0, true)).toBe(2);
    expect(resolveWordBoundary("\ud83d\ude00ab", 4, false)).toBe(2);
  });
});

type BidiBaseDir = "ltr" | "rtl" | "auto";

interface BidiFixture {
  readonly text: string;
  readonly dir: BidiBaseDir;
}

const BIDI_FIXTURES: Record<string, BidiFixture> = {
  "pure-ltr": { text: "Hello World", dir: "ltr" },
  "pure-rtl": { text: "\u0645\u0631\u062d\u0628\u0627 \u0639\u0627\u0644\u0645", dir: "rtl" },
  "rtl-in-ltr": { text: "\u05d0\u05d1\u05d2\u05d3\u05d4\u05d5", dir: "ltr" },
  "ltr-in-rtl": { text: "Hello World", dir: "rtl" },
  "mixed-ltr": { text: "Hello \u05d0\u05d1\u05d2\u05d3\u05d4\u05d5 World", dir: "ltr" },
  "mixed-auto": { text: "\u05d0\u05d1\u05d2\u05d3\u05d4\u05d5 Hello World", dir: "auto" },
};

interface BidiVector {
  readonly id: string;
  readonly count: number;
  readonly direction: ModifyDirection;
  readonly start: number;
  readonly end: number;
}

// /selection/bidi/selection-modify-bidi-data.js, copied verbatim.
const LOGICAL_VECTORS: readonly BidiVector[] = [
  { id: "pure-ltr", count: 2, direction: "forward", start: 3, end: 5 },
  { id: "pure-ltr", count: 2, direction: "backward", start: 5, end: 3 },
  { id: "pure-rtl", count: 2, direction: "forward", start: 2, end: 4 },
  { id: "pure-rtl", count: 2, direction: "backward", start: 4, end: 2 },
  { id: "rtl-in-ltr", count: 2, direction: "forward", start: 2, end: 4 },
  { id: "rtl-in-ltr", count: 2, direction: "backward", start: 4, end: 2 },
  { id: "ltr-in-rtl", count: 2, direction: "forward", start: 3, end: 5 },
  { id: "ltr-in-rtl", count: 2, direction: "backward", start: 5, end: 3 },
  { id: "mixed-ltr", count: 3, direction: "forward", start: 4, end: 7 },
  { id: "mixed-ltr", count: 3, direction: "backward", start: 11, end: 8 },
  { id: "mixed-ltr", count: 3, direction: "forward", start: 7, end: 10 },
  { id: "mixed-ltr", count: 3, direction: "backward", start: 14, end: 11 },
  { id: "mixed-auto", count: 3, direction: "forward", start: 5, end: 8 },
  { id: "mixed-auto", count: 3, direction: "backward", start: 17, end: 14 },
];

const VISUAL_VECTORS: readonly BidiVector[] = [
  { id: "pure-ltr", count: 2, direction: "right", start: 3, end: 5 },
  { id: "pure-ltr", count: 2, direction: "left", start: 5, end: 3 },
  { id: "pure-rtl", count: 2, direction: "right", start: 4, end: 2 },
  { id: "pure-rtl", count: 2, direction: "left", start: 2, end: 4 },
  { id: "rtl-in-ltr", count: 2, direction: "right", start: 4, end: 2 },
  { id: "rtl-in-ltr", count: 2, direction: "left", start: 2, end: 4 },
  { id: "ltr-in-rtl", count: 2, direction: "right", start: 3, end: 5 },
  { id: "ltr-in-rtl", count: 2, direction: "left", start: 5, end: 3 },
  { id: "mixed-ltr", count: 3, direction: "right", start: 4, end: 11 },
  { id: "mixed-ltr", count: 3, direction: "left", start: 11, end: 4 },
  { id: "mixed-ltr", count: 3, direction: "right", start: 7, end: 14 },
  { id: "mixed-ltr", count: 3, direction: "left", start: 14, end: 7 },
  { id: "mixed-auto", count: 3, direction: "right", start: 17, end: 5 },
  { id: "mixed-auto", count: 3, direction: "left", start: 5, end: 17 },
];

function bidiFixture(id: string): BidiFixture {
  const fixture = BIDI_FIXTURES[id];
  if (fixture === undefined) throw new Error(`unknown bidi fixture ${id}`);
  return fixture;
}

describe("resolveBidiCharacterStep", () => {
  it("steps one logical character for forward and backward", () => {
    const { text, dir } = bidiFixture("pure-ltr");
    expect(resolveBidiCharacterStep(text, 3, "forward", dir)).toBe(4);
    expect(resolveBidiCharacterStep(text, 3, "backward", dir)).toBe(2);
  });

  it("walks the visual direction of a single-direction run without a hint", () => {
    for (const id of ["pure-ltr", "pure-rtl", "rtl-in-ltr", "ltr-in-rtl"]) {
      const { text, dir } = bidiFixture(id);
      for (const vector of VISUAL_VECTORS) {
        if (vector.id !== id) continue;
        let offset = vector.start;
        for (let step = 0; step < vector.count; step++) {
          offset = resolveBidiCharacterStep(text, offset, vector.direction, dir);
        }
        expect(offset, `${id} ${vector.direction}`).toBe(vector.end);
      }
    }
  });

  it("resolves every visual vector with the reported caret slot", () => {
    for (const vector of VISUAL_VECTORS) {
      const { text, dir } = bidiFixture(vector.id);
      let offset = vector.start;
      let hint: number | undefined;
      for (let step = 0; step < vector.count; step++) {
        const next = resolveBidiCharacterStepWithVisual(text, offset, vector.direction, dir, hint);
        expect(next.offset).toBeGreaterThanOrEqual(0);
        expect(next.offset).toBeLessThanOrEqual(text.length);
        offset = next.offset;
        hint = next.visualIndex >= 0 ? next.visualIndex : undefined;
      }
      expect(offset, `${vector.id} ${vector.direction} from ${vector.start}`).toBe(vector.end);
    }
  });

  it("never splits a surrogate pair for a visual step", () => {
    expect(resolveBidiCharacterStep("a\ud83d\ude00b", 1, "right", "ltr")).toBe(3);
    expect(resolveBidiCharacterStep("a\ud83d\ude00b", 3, "left", "ltr")).toBe(1);
    expect(resolveBidiCharacterStep("a\ud83d\ude00b", 1, "forward", "ltr")).toBe(3);
    expect(resolveBidiCharacterStep("a\ud83d\ude00b", 3, "backward", "ltr")).toBe(1);
  });

  it("falls back to a logical step past the run-length cap", () => {
    const huge = "a".repeat(70_000);
    const step = resolveBidiCharacterStepWithVisual(huge, 5, "right", "ltr");
    expect(step.offset).toBe(6);
    expect(step.visualIndex).toBe(-1);
  });
});

describe("validateComposedRangeOptions", () => {
  it("accepts missing options and an empty dictionary", () => {
    expect(validateComposedRangeOptions(undefined, () => false)).toEqual([]);
    expect(validateComposedRangeOptions(null, () => false)).toEqual([]);
    expect(validateComposedRangeOptions({}, () => false)).toEqual([]);
  });

  it("rejects primitive options and non-iterable shadowRoots", () => {
    expect(() => validateComposedRangeOptions(123, () => false)).toThrow(TypeError);
    expect(() => validateComposedRangeOptions("x", () => false)).toThrow(TypeError);
    expect(() => validateComposedRangeOptions({ shadowRoots: 42 }, () => false)).toThrow(TypeError);
  });

  it("rejects entries that are not ShadowRoots", () => {
    const div = page.createElement("div");
    expect(() => validateComposedRangeOptions({ shadowRoots: [div] }, () => false)).toThrow(
      TypeError,
    );
    expect(() => validateComposedRangeOptions({ shadowRoots: [null] }, () => true)).toThrow(
      TypeError,
    );
  });

  it("returns the validated roots", () => {
    const { shadowRoot } = makeShadowText();
    const roots = validateComposedRangeOptions({ shadowRoots: [shadowRoot] }, (value) => {
      return value === shadowRoot;
    });
    expect(roots).toEqual([shadowRoot]);
  });
});

describe("scheduleCoalescedSelectionChange", () => {
  it("dispatches once for many schedules against one document", () => {
    const dispatched: object[] = [];
    const deps = {
      dispatchSelectionChange: (doc: object): void => {
        dispatched.push(doc);
      },
    };
    scheduleCoalescedSelectionChange(page, deps);
    scheduleCoalescedSelectionChange(page, deps);
    expect(dispatched).toHaveLength(0);
    vi.runAllTimers();
    expect(dispatched).toHaveLength(1);
    expect(dispatched[0]).toBe(page);
  });

  it("keeps a separate notification per document", () => {
    const other = {};
    const dispatched: object[] = [];
    const deps = {
      dispatchSelectionChange: (doc: object): void => {
        dispatched.push(doc);
      },
    };
    scheduleCoalescedSelectionChange(page, deps);
    scheduleCoalescedSelectionChange(other, deps);
    vi.runAllTimers();
    expect(dispatched).toHaveLength(2);
  });

  it("is cancelled by the compat handle reset", () => {
    const dispatched: object[] = [];
    const deps = {
      dispatchSelectionChange: (doc: object): void => {
        dispatched.push(doc);
      },
    };
    scheduleCoalescedSelectionChange(page, deps);
    compat.reset();
    vi.runAllTimers();
    expect(dispatched).toHaveLength(0);
  });
});

// ----- direction and type ------------------------------------------------

describe("Selection.direction and Selection.type", () => {
  it("reports None and none for an empty selection", () => {
    const selection = getSelection();
    expect(selection.rangeCount).toBe(0);
    expect(selection.type).toBe("None");
    expect(selection.direction).toBe("none");
  });

  it("reports Caret and none for a collapsed selection", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    selection.collapse(text, 2);
    expect(selection.type).toBe("Caret");
    expect(selection.isCollapsed).toBe(true);
    expect(selection.direction).toBe("none");
  });

  it("reports Range with forward or backward from setBaseAndExtent", () => {
    const text = makeText("abcdef");
    const selection = getSelection();

    selection.setBaseAndExtent(text, 0, text, 5);
    expect(selection.type).toBe("Range");
    expect(selection.direction).toBe("forward");

    selection.setBaseAndExtent(text, 5, text, 2);
    expect(selection.type).toBe("Range");
    expect(selection.direction).toBe("backward");
  });

  it("reports Caret and none when the anchor and focus are the same point", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    selection.setBaseAndExtent(text, 3, text, 3);
    expect(selection.type).toBe("Caret");
    expect(selection.direction).toBe("none");
  });

  it("flips direction as extend crosses the anchor and clears it on the anchor", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    selection.collapse(text, 2);

    selection.extend(text, 4);
    expect(selection.direction).toBe("forward");
    selection.extend(text, 0);
    expect(selection.direction).toBe("backward");
    selection.extend(text, 2);
    expect(selection.isCollapsed).toBe(true);
    expect(selection.direction).toBe("none");
  });

  it("clears direction on collapseToStart and collapseToEnd", () => {
    const text = makeText("abcdef");
    const selection = getSelection();

    selection.setBaseAndExtent(text, 0, text, 5);
    selection.collapseToStart();
    expect(selection.direction).toBe("none");
    expect(selection.focusOffset).toBe(0);

    selection.setBaseAndExtent(text, 0, text, 5);
    selection.collapseToEnd();
    expect(selection.direction).toBe("none");
    expect(selection.focusOffset).toBe(5);
  });

  it("reports forward for selectAllChildren and for addRange of a range", () => {
    const text = makeText("abcdef");
    const div = text.parentNode;
    if (!(div instanceof Element)) throw new Error("expected the text's parent element");
    const selection = getSelection();

    selection.selectAllChildren(div);
    expect(selection.type).toBe("Range");
    expect(selection.direction).toBe("forward");

    selection.removeAllRanges();
    const range = new RangeImpl();
    range.setStart(text, 1);
    range.setEnd(text, 3);
    selection.addRange(range);
    expect(selection.direction).toBe("forward");
  });

  it("reports none for addRange of a collapsed range", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    const range = new RangeImpl();
    range.setStart(text, 2);
    range.setEnd(text, 2);
    selection.addRange(range);
    expect(selection.direction).toBe("none");
    expect(selection.type).toBe("Caret");
  });
});

// ----- modify ------------------------------------------------------------

function runModifyVector(vector: BidiVector, alter: "move" | "extend"): void {
  const fixture = bidiFixture(vector.id);
  const div = page.createElement("div");
  body.appendChild(div);
  fakeDom.nodes[div._id].attributes = ["dir", fixture.dir];
  const text = appendText(div, fixture.text);
  const selection = getSelection();
  selection.collapse(text, vector.start);
  for (let step = 0; step < vector.count; step++) {
    selection.modify(alter, vector.direction, "character");
  }
  if (alter === "extend") {
    expect(selection.anchorNode).toBe(text);
    expect(selection.anchorOffset).toBe(vector.start);
  }
  expect(selection.focusNode).toBe(text);
  expect(selection.focusOffset).toBe(vector.end);
}

for (const alter of ["move", "extend"] as const) {
  for (const vector of LOGICAL_VECTORS) {
    it(`${alter} ${vector.direction} ${vector.count} in ${vector.id} from ${vector.start} reaches ${vector.end}`, () => {
      runModifyVector(vector, alter);
    });
  }
  for (const vector of VISUAL_VECTORS) {
    it(`${alter} ${vector.direction} ${vector.count} in ${vector.id} from ${vector.start} reaches ${vector.end}`, () => {
      runModifyVector(vector, alter);
    });
  }
}

describe("Selection.modify word and character depth", () => {
  it("stops at a Hangul to Latin word boundary", () => {
    const text = makeText("\ud6a1\uc9c4DJ");
    const selection = getSelection();

    selection.collapse(text, 0);
    selection.modify("move", "forward", "word");
    expect(selection.focusNode).toBe(text);
    expect(selection.focusOffset).toBe(2);

    selection.collapse(text, 4);
    selection.modify("move", "backward", "word");
    expect(selection.focusOffset).toBe(2);
  });

  it("keeps a symbol run together", () => {
    const text = makeText("~>>>>>p+++");
    const selection = getSelection();

    selection.collapse(text, 6);
    selection.modify("move", "backward", "word");
    expect(selection.focusOffset).toBe(0);

    selection.collapse(text, 7);
    selection.modify("move", "forward", "word");
    expect(selection.focusOffset).toBe(10);
  });

  it("falls back to the text run to cross into a sibling element", () => {
    const div = page.createElement("div");
    body.appendChild(div);
    const first = appendText(div, "ab");
    const span = page.createElement("span");
    div.appendChild(span);
    const second = appendText(span, "cd");
    const selection = getSelection();

    selection.collapse(first, 2);
    selection.modify("move", "forward", "word");
    expect(selection.focusNode).toBe(second);
    expect(selection.focusOffset).toBe(2);
  });

  it("does not split a surrogate pair when stepping a character", () => {
    const text = makeText("a\ud83d\ude00b");
    const selection = getSelection();

    selection.collapse(text, 1);
    selection.modify("move", "forward", "character");
    expect(selection.focusOffset).toBe(3);
    selection.modify("move", "backward", "character");
    expect(selection.focusOffset).toBe(1);

    selection.collapse(text, 1);
    selection.modify("move", "right", "character");
    expect(selection.focusOffset).toBe(3);
    selection.modify("move", "left", "character");
    expect(selection.focusOffset).toBe(1);
  });

  it("collapses a non-collapsed move to the logical edge without overshooting", () => {
    const text = makeText("abcdef");
    const selection = getSelection();

    selection.setBaseAndExtent(text, 1, text, 4);
    selection.modify("move", "forward", "character");
    expect(selection.isCollapsed).toBe(true);
    expect(selection.focusOffset).toBe(4);
    expect(selection.direction).toBe("none");

    selection.setBaseAndExtent(text, 1, text, 4);
    selection.modify("move", "backward", "character");
    expect(selection.isCollapsed).toBe(true);
    expect(selection.focusOffset).toBe(1);
  });

  it("walks line boundaries and the document boundary", () => {
    const firstDiv = page.createElement("div");
    body.appendChild(firstDiv);
    const first = appendText(firstDiv, "ab");
    const secondDiv = page.createElement("div");
    body.appendChild(secondDiv);
    const second = appendText(secondDiv, "cd");
    const selection = getSelection();

    selection.collapse(first, 1);
    selection.modify("move", "forward", "lineboundary");
    expect(selection.focusNode).toBe(first);
    expect(selection.focusOffset).toBe(2);

    selection.collapse(second, 1);
    selection.modify("move", "backward", "lineboundary");
    expect(selection.focusNode).toBe(second);
    expect(selection.focusOffset).toBe(0);

    selection.collapse(second, 1);
    selection.modify("move", "forward", "documentboundary");
    expect(selection.focusNode).toBe(second);
    expect(selection.focusOffset).toBe(2);

    selection.modify("move", "backward", "documentboundary");
    expect(selection.focusNode).toBe(first);
    expect(selection.focusOffset).toBe(0);
  });

  it("ignores an unsupported alter, direction or granularity", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    selection.collapse(text, 2);
    selection.modify("jump", "forward", "character");
    selection.modify("move", "sideways", "character");
    selection.modify("move", "forward", "glyph");
    expect(selection.focusOffset).toBe(2);
  });
});

// ----- deleteFromDocument and getComposedRanges --------------------------

describe("Selection.deleteFromDocument", () => {
  it("deletes the selected text, collapses and reports none", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    selection.setBaseAndExtent(text, 1, text, 4);
    vi.runAllTimers();
    const events = countSelectionChanges();

    selection.deleteFromDocument();
    expect(text.data).toBe("aef");
    expect(selection.isCollapsed).toBe(true);
    expect(selection.direction).toBe("none");
    vi.runAllTimers();
    expect(events.count).toBe(1);
  });

  it("does nothing for a collapsed selection", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    selection.collapse(text, 2);
    vi.runAllTimers();
    const events = countSelectionChanges();

    selection.deleteFromDocument();
    vi.runAllTimers();
    expect(text.data).toBe("abcdef");
    expect(events.count).toBe(0);
  });

  it("does nothing for an empty selection", () => {
    const selection = getSelection();
    const events = countSelectionChanges();

    selection.deleteFromDocument();
    selection.removeAllRanges();
    vi.runAllTimers();
    expect(events.count).toBe(0);
  });
});

describe("Selection.getComposedRanges validation", () => {
  it("rejects primitive options, non-iterable roots and non-ShadowRoot entries", () => {
    const selection = getSelection();
    const div = page.createElement("div");
    expect(() => callGetComposedRanges(selection, 123)).toThrow(TypeError);
    expect(() => callGetComposedRanges(selection, "x")).toThrow(TypeError);
    expect(() => callGetComposedRanges(selection, { shadowRoots: 42 })).toThrow(TypeError);
    expect(() => callGetComposedRanges(selection, { shadowRoots: [div] })).toThrow(TypeError);
  });

  it("accepts missing options and an empty dictionary", () => {
    const selection = getSelection();
    expect(callGetComposedRanges(selection, undefined)).toEqual([]);
    expect(callGetComposedRanges(selection, {})).toEqual([]);
  });
});

// ----- coalesced selectionchange and Document.open -----------------------

describe("selectionchange coalescing", () => {
  it("fires exactly one event for many mutations in one task", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    const events = countSelectionChanges();

    selection.collapse(text, 0);
    selection.collapse(text, 2);
    selection.collapse(text, 4);
    expect(events.count).toBe(0);
    vi.runAllTimers();
    expect(events.count).toBe(1);
  });

  it("fires no event when removeAllRanges is called on an empty selection", () => {
    const selection = getSelection();
    const events = countSelectionChanges();

    selection.removeAllRanges();
    selection.empty();
    vi.runAllTimers();
    expect(events.count).toBe(0);
  });

  it("fires one event when removeAllRanges drops a live range", () => {
    const text = makeText("abcdef");
    const selection = getSelection();
    selection.collapse(text, 2);
    vi.runAllTimers();
    const events = countSelectionChanges();

    selection.removeAllRanges();
    vi.runAllTimers();
    expect(events.count).toBe(1);
    expect(selection.rangeCount).toBe(0);
  });
});

describe("Document.open selection lifecycle", () => {
  it("keeps the Selection object and collapses a document-rooted range to (doc, 0)", () => {
    const text = makeText("abc");
    const selection = getSelection();
    selection.setBaseAndExtent(text, 0, text, 3);
    vi.runAllTimers();
    const events = countSelectionChanges();

    const before = getSelection();
    compat.onDocumentOpen(before, page);

    expect(getSelection()).toBe(before);
    expect(selection.rangeCount).toBe(1);
    expect(selection.anchorNode).toBe(page);
    expect(selection.anchorOffset).toBe(0);
    expect(selection.isCollapsed).toBe(true);
    expect(selection.direction).toBe("none");
    vi.runAllTimers();
    expect(events.count).toBe(1);
  });

  it("clears every range in clear mode", () => {
    const text = makeText("abc");
    const selection = getSelection();
    selection.setBaseAndExtent(text, 0, text, 3);
    vi.runAllTimers();
    const events = countSelectionChanges();

    handleDocumentOpenForSelection(selection, page, { clearRanges: true });
    expect(selection.rangeCount).toBe(0);
    expect(selection.direction).toBe("none");
    vi.runAllTimers();
    expect(events.count).toBe(1);
  });

  it("reports the clear-mode reset once even when nothing was selected", () => {
    const selection = getSelection();
    const events = countSelectionChanges();

    handleDocumentOpenForSelection(selection, page, { clearRanges: true });
    vi.runAllTimers();
    expect(events.count).toBe(1);
  });

  it("clears a shadow-rooted range", () => {
    const { text } = makeShadowText();
    const selection = getSelection();
    selection.setBaseAndExtent(text, 0, text, 2);
    expect(selection.rangeCount).toBe(1);
    vi.runAllTimers();

    handleDocumentOpenForSelection(selection, page);
    expect(selection.rangeCount).toBe(0);
  });
});

// ----- negative controls -------------------------------------------------

describe("negative controls", () => {
  it("installs idempotently without double-firing", () => {
    const second = installSelectionCompat(SelectionImpl.prototype);
    expect(second).toBe(compat);

    const text = makeText("ab");
    const selection = getSelection();
    const events = countSelectionChanges();
    selection.collapse(text, 1);
    selection.collapse(text, 2);
    vi.runAllTimers();
    expect(events.count).toBe(1);
  });

  it("keeps the WebIDL arities of every wrapped member", () => {
    const proto = SelectionImpl.prototype;
    expect(proto.setBaseAndExtent.length).toBe(4);
    expect(proto.extend.length).toBe(1);
    expect(proto.collapse.length).toBe(1);
    expect(proto.deleteFromDocument.length).toBe(0);
    expect(proto.getComposedRanges.length).toBe(0);
    expect(proto.modify.length).toBe(0);
    expect(proto.addRange.length).toBe(1);
    expect(proto.removeRange.length).toBe(1);
    expect(proto.getRangeAt.length).toBe(1);
  });

  it("keeps the error semantics of the empty-selection methods", () => {
    const text = makeText("abc");
    const selection = getSelection();
    expectDomException(() => selection.collapseToStart(), "InvalidStateError");
    expectDomException(() => selection.collapseToEnd(), "InvalidStateError");
    expectDomException(() => selection.extend(text, 0), "InvalidStateError");
  });

  it("keeps the index and node-type errors", () => {
    const text = makeText("abc");
    const selection = getSelection();
    expectDomException(() => selection.collapse(text, 99), "IndexSizeError");

    selection.setBaseAndExtent(text, 0, text, 1);
    expectDomException(() => selection.setBaseAndExtent(text, 0, text, 99), "IndexSizeError");
    expectDomException(() => selection.extend(text, 99), "IndexSizeError");

    const doctype = makeDoctype();
    expectDomException(() => selection.collapse(doctype, 0), "InvalidNodeTypeError");
    expectDomException(() => selection.extend(doctype, 0), "InvalidNodeTypeError");
  });

  it("keeps a detached node a silent no-op", () => {
    const host = page.createElement("div");
    const detached = appendText(host, "xy");
    const selection = getSelection();

    selection.setBaseAndExtent(detached, 0, detached, 1);
    expect(selection.rangeCount).toBe(0);

    const range = new RangeImpl();
    range.setStart(detached, 0);
    range.setEnd(detached, 1);
    selection.addRange(range);
    expect(selection.rangeCount).toBe(0);
  });
});
