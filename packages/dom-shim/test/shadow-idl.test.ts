// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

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
  ShadowRootImpl,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
  mintShadowRoot,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { DocumentImpl } from "../src/document.js";
import type { Element } from "../src/element/element.js";
import { HTMLTemplateElement } from "../src/element/html-classes.js";
import { InternalElementCtorToken } from "../src/element/html-element.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import { resolveElementClass } from "../src/element/resolve.js";
import {
  HTMLSlotElement,
  applyDeclarativeShadowRoots,
  installShadowRootIdlGaps,
  installTemplateIdlGaps,
  manualAssignedSlotFor,
} from "../src/element/shadow.js";
import { KsEvent } from "../src/events/event.js";
import type * as Idl from "../src/idl/types.generated.js";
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
  setMakeDOMTokenList,
  setMakeHtmlCollection,
  setMakeNamedNodeMap,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setScopedQueries,
} from "../src/state.js";
import { finalizeInterface, idlInterfaceMeta } from "../src/webidl.js";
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

// The wasm DOM surface shadow roots and slots touch: identities, child links, attributes, shadow
// attachment, and the two template hooks. A shadow root keeps its host as the traversal parent,
// as blitz does. Node ids are never reused, so one test's assignment cannot answer for the next.
class FakeDom {
  nodes: FakeNode[] = [];
  // Shadow root id -> host id, and the reverse, as attachShadow records them.
  shadowHosts = new Map<number, number>();
  hostRoots = new Map<number, number>();
  bodyId = -1;
  private documentId = -1;
  constructor() {
    this.reset();
  }
  reset(): number {
    this.documentId = this.push(this.node(DOCUMENT_NODE, "#document", ""));
    this.shadowHosts.clear();
    this.hostRoots.clear();
    this.bodyId = -1;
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
  private hasAttribute(id: number, name: string): boolean {
    return (this.nodes[id]?.attributes.indexOf(name) ?? -1) >= 0;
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
  private matching(ids: number[], selector: string): number[] {
    const wantSlot = selector === "slot";
    const wantTemplate = selector === "template[shadowrootmode]";
    if (!wantSlot && !wantTemplate) return [];
    const out: number[] = [];
    for (const id of ids) {
      const node = this.nodes[id];
      if (!node || node.nodeType !== ELEMENT_NODE) continue;
      if (wantSlot && node.localName === "slot") out.push(id);
      if (
        wantTemplate &&
        node.localName === "template" &&
        this.hasAttribute(id, "shadowrootmode")
      ) {
        out.push(id);
      }
    }
    return out;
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
  descendantsOf(id: number): number[] {
    return this.descendants(id);
  }
  querySelector(selector: string): number {
    return selector === "body" ? this.bodyId : -1;
  }
  querySelectorAll(selector: string): number[] {
    return this.matching(this.descendants(this.documentId), selector);
  }
  querySelectorAllInSubtree(id: number, selector: string): number[] {
    return this.matching(this.descendants(id), selector);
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
    // blitz keeps the host as the root's traversal parent.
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
  // Named slot assignment is not modelled: these tests cover manual assignment, and the named
  // path keeps reading this source.
  assignedNodesOf(_slotId: number): number[] {
    return [];
  }
  assignedSlotOf(_nodeId: number): number {
    return -1;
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
  // Every wrapper belongs to the page document, so ownerDocument never needs a window.
  if (info.nodeType !== DOCUMENT_NODE) nodeOwnerDoc.set(node, page);
  return node;
}

// Mirrors the finalization index.ts performs before the installers run there.
const BRANDED_NODE = { brandOps: true, brandDuck: true, brandAttrs: true };
installShadowRootIdlGaps(ShadowRootImpl.prototype);
finalizeInterface(ShadowRootImpl, idlInterfaceMeta("ShadowRoot", BRANDED_NODE));
installTemplateIdlGaps(HTMLTemplateElement.prototype);
finalizeInterface(HTMLTemplateElement, idlInterfaceMeta("HTMLTemplateElement", BRANDED_NODE));
finalizeInterface(HTMLSlotElement, idlInterfaceMeta("HTMLSlotElement", BRANDED_NODE));

beforeEach(() => {
  resetRegistries();
  documentId = fakeDom.reset();
  holder.dom = fakeDom;
  setDocumentId(documentId);
  setNodeFor(nodeFor);
  setNodePeek((id) => wrapperCache.get(id) ?? null);
  // index.ts wires the collection factories and the scoped queries during install.
  setMakeNodeList(makeNodeList);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNamedNodeMap(makeNamedNodeMap);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);
  page = new DocumentImpl();
  setDocumentImpl(page);
  wrapperCache.set(documentId, page);
  const body = page.createElement("body");
  fakeDom.bodyId = body._id;
  fakeDom.appendChildNode(documentId, body._id);
});

// Members the pinned IDL still comments out are read and written through Reflect.
function read(target: object, name: string): unknown {
  return Reflect.get(target, name);
}

function write(target: object, name: string, value: unknown): void {
  Reflect.set(target, name, value);
}

function attach(
  mode: "open" | "closed",
  slotAssignment: Idl.SlotAssignmentMode,
): { host: Element; root: Idl.ShadowRoot } {
  const host = page.createElement("div");
  fakeDom.appendChildNode(documentId, host._id);
  const root = host.attachShadow({ mode, slotAssignment });
  return { host, root };
}

// createElement returns the Element base type; these narrow to the interface under test.
function createSlot(): HTMLSlotElement {
  const slot = page.createElement("slot");
  if (!(slot instanceof HTMLSlotElement)) throw new Error("expected an HTMLSlotElement");
  return slot;
}

function createTemplate(): InstanceType<typeof HTMLTemplateElement> {
  const template = page.createElement("template");
  if (!(template instanceof HTMLTemplateElement))
    throw new Error("expected an HTMLTemplateElement");
  return template;
}

function attachManual(mode: "open" | "closed" = "open"): {
  host: Element;
  root: Idl.ShadowRoot;
  slot: HTMLSlotElement;
} {
  const { host, root } = attach(mode, "manual");
  const slot = createSlot();
  root.appendChild(slot);
  return { host, root, slot };
}

// Calls assign() with values its signature rejects, as page code can.
function assignRaw(slot: HTMLSlotElement, ...values: unknown[]): void {
  Reflect.apply(slot.assign, slot, values);
}

async function nextTask(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("ShadowRoot IDL gaps", () => {
  it("installs the four gaps and slotAssignment as own enumerable members", () => {
    const proto = ShadowRootImpl.prototype;
    for (const name of ["slotAssignment", "customElementRegistry", "fullscreenElement"]) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, name);
      expect(descriptor, name).toBeDefined();
      expect(descriptor?.get, name).toBeTypeOf("function");
      expect(descriptor?.enumerable, name).toBe(true);
      expect(descriptor?.configurable, name).toBe(true);
    }
    // Only the lenient fullscreenElement takes a setter; the others are readonly.
    expect(Object.getOwnPropertyDescriptor(proto, "slotAssignment")?.set).toBeUndefined();
    expect(Object.getOwnPropertyDescriptor(proto, "customElementRegistry")?.set).toBeUndefined();
    expect(Object.getOwnPropertyDescriptor(proto, "fullscreenElement")?.set).toBeTypeOf("function");

    const getAnimations = Object.getOwnPropertyDescriptor(proto, "getAnimations");
    const animationMethod: unknown = getAnimations?.value;
    expect(typeof animationMethod).toBe("function");
    if (typeof animationMethod !== "function") throw new Error("expected a getAnimations method");
    expect(animationMethod.length).toBe(0);
    expect(getAnimations?.enumerable).toBe(true);
    expect(getAnimations?.writable).toBe(true);
    expect(getAnimations?.configurable).toBe(true);

    const onslotchange = Object.getOwnPropertyDescriptor(proto, "onslotchange");
    expect(onslotchange?.get).toBeTypeOf("function");
    expect(onslotchange?.set).toBeTypeOf("function");
    expect(onslotchange?.enumerable).toBe(true);
  });

  it("reports the slot assignment the root was attached with", () => {
    expect(attach("open", "named").root.slotAssignment).toBe("named");
    expect(attach("open", "manual").root.slotAssignment).toBe("manual");
    // An omitted member takes the named default.
    const host = page.createElement("div");
    expect(host.attachShadow({ mode: "open" }).slotAssignment).toBe("named");
  });

  it("reads the global customElements by default and the explicit registry otherwise", () => {
    const registry: { define?: unknown } = { define() {} };
    Reflect.set(globalThis, "customElements", registry);
    try {
      expect(read(attach("open", "named").root, "customElementRegistry")).toBe(registry);

      const explicit = { define() {} };
      const host = page.createElement("div");
      const root = host.attachShadow({ mode: "open", customElementRegistry: explicit });
      expect(read(root, "customElementRegistry")).toBe(explicit);

      const detachedHost = page.createElement("div");
      const detached = detachedHost.attachShadow({ mode: "open", customElementRegistry: null });
      expect(read(detached, "customElementRegistry")).toBeNull();
    } finally {
      Reflect.set(globalThis, "customElements", undefined);
    }
  });

  it("returns null from fullscreenElement and accepts the lenient setter", () => {
    const { host, root } = attach("open", "named");
    expect(read(root, "fullscreenElement")).toBeNull();
    expect(() => write(root, "fullscreenElement", host)).not.toThrow();
    expect(read(root, "fullscreenElement")).toBeNull();
  });

  it("installs getAnimations as an own zero-argument method", () => {
    const { root } = attach("open", "named");
    expect(typeof root.getAnimations).toBe("function");
    expect(root.getAnimations.length).toBe(0);
    expect(root.getAnimations()).toEqual([]);
  });

  it("defaults onslotchange to null and registers the handler as a listener", () => {
    const { root } = attach("open", "named");
    expect(root.onslotchange).toBeNull();

    let calls = 0;
    const handler = () => {
      calls += 1;
    };
    root.onslotchange = handler;
    expect(root.onslotchange).toBe(handler);

    root.dispatchEvent(new KsEvent("slotchange"));
    expect(calls).toBe(1);

    root.onslotchange = null;
    expect(root.onslotchange).toBeNull();
    root.dispatchEvent(new KsEvent("slotchange"));
    expect(calls).toBe(1);
  });

  it("rejects an invalid slotAssignment and a non-object registry", () => {
    const host = page.createElement("div");
    const invalidAssignment = () =>
      Reflect.apply(host.attachShadow, host, [{ mode: "open", slotAssignment: "invalid" }]);
    expect(invalidAssignment).toThrow(TypeError);
    expect(invalidAssignment).toThrow(
      "Failed to execute 'attachShadow' on 'Element': The provided value 'invalid' is not a valid enum value of type SlotAssignmentMode.",
    );
    expect(() =>
      Reflect.apply(host.attachShadow, host, [{ mode: "open", customElementRegistry: "registry" }]),
    ).toThrow(TypeError);
    // Neither failure left a root behind.
    expect(host.shadowRoot).toBeNull();
  });

  it("leaves the HTML Sanitizer methods to their own track", () => {
    const sanitizerMembers = [
      "setHTML",
      "appendHTML",
      "appendHTMLUnsafe",
      "prependHTML",
      "prependHTMLUnsafe",
      "streamHTML",
      "streamHTMLUnsafe",
      "streamAppendHTML",
      "streamAppendHTMLUnsafe",
      "streamPrependHTML",
      "streamPrependHTMLUnsafe",
    ];
    for (const name of sanitizerMembers) {
      expect(Object.getOwnPropertyDescriptor(ShadowRootImpl.prototype, name), name).toBeUndefined();
    }
  });
});

describe("HTMLSlotElement.assign and manual slot assignment", () => {
  it("is an own enumerable zero-argument method", () => {
    const descriptor = Object.getOwnPropertyDescriptor(HTMLSlotElement.prototype, "assign");
    const method: unknown = descriptor?.value;
    expect(typeof method).toBe("function");
    if (typeof method !== "function") throw new Error("expected an assign method");
    expect(method.length).toBe(0);
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.writable).toBe(true);
    expect(descriptor?.configurable).toBe(true);
  });

  it("assigns elements and text to a manual slot", () => {
    const { host, slot } = attachManual();
    const element = page.createElement("span");
    const text = page.createTextNode("hi");
    host.appendChild(element);
    host.appendChild(text);

    slot.assign(element, text);
    expect(slot.assignedNodes()).toEqual([element, text]);
    expect(slot.assignedElements()).toEqual([element]);
  });

  it("moves a node to the slot that claims it last", () => {
    const { host, root, slot } = attachManual();
    const second = createSlot();
    root.appendChild(second);
    const element = page.createElement("span");
    host.appendChild(element);

    slot.assign(element);
    expect(slot.assignedNodes()).toEqual([element]);

    second.assign(element);
    expect(slot.assignedNodes()).toEqual([]);
    expect(second.assignedNodes()).toEqual([element]);
  });

  it("deduplicates repeated arguments in first-seen order", () => {
    const { host, slot } = attachManual();
    const first = page.createElement("span");
    const second = page.createElement("span");
    host.appendChild(first);
    host.appendChild(second);

    slot.assign(first, second, first);
    expect(slot.assignedNodes()).toEqual([first, second]);
  });

  it("only shows a node that is a direct child of the shadow host", () => {
    const { host, slot } = attachManual();
    const detached = page.createElement("span");
    slot.assign(detached);
    expect(slot.assignedNodes()).toEqual([]);

    host.appendChild(detached);
    expect(slot.assignedNodes()).toEqual([detached]);
  });

  it("clears the assignment when called with no arguments", () => {
    const { host, slot } = attachManual();
    const element = page.createElement("span");
    host.appendChild(element);
    slot.assign(element);
    expect(slot.assignedNodes()).toEqual([element]);

    slot.assign();
    expect(slot.assignedNodes()).toEqual([]);
  });

  it("flattens nested slots and falls back to the slot's own children", () => {
    const { host, root, slot } = attachManual();
    const inner = createSlot();
    slot.appendChild(inner);
    const element = page.createElement("span");
    host.appendChild(element);

    inner.assign(element);
    expect(slot.assignedNodes({ flatten: true })).toEqual([element]);

    const plain = page.createElement("span");
    const empty = createSlot();
    empty.appendChild(plain);
    root.appendChild(empty);
    expect(empty.assignedNodes({ flatten: true })).toEqual([plain]);
  });

  it("fires slotchange asynchronously and only on an effective change", async () => {
    const { host, slot } = attachManual();
    const element = page.createElement("span");
    host.appendChild(element);
    let calls = 0;
    slot.addEventListener("slotchange", () => {
      calls += 1;
    });

    slot.assign(element);
    expect(calls).toBe(0);
    await nextTask();
    expect(calls).toBe(1);

    // The same assignment again changes nothing.
    slot.assign(element);
    await nextTask();
    expect(calls).toBe(1);

    slot.assign();
    await nextTask();
    expect(calls).toBe(2);
  });

  it("reports the slot of a manual assignment only for an open root", () => {
    const open = attachManual();
    const openChild = page.createElement("span");
    open.host.appendChild(openChild);
    open.slot.assign(openChild);
    expect(manualAssignedSlotFor(openChild._id)).toBe(open.slot);

    const closed = attachManual("closed");
    const closedChild = page.createElement("span");
    closed.host.appendChild(closedChild);
    closed.slot.assign(closedChild);
    expect(closed.host.shadowRoot).toBeNull();
    expect(manualAssignedSlotFor(closedChild._id)).toBeNull();

    // An unassigned node has no slot at all.
    expect(manualAssignedSlotFor(page.createElement("span")._id)).toBeNull();
  });

  it("does not override named assignment in a named root", () => {
    const { host, root } = attach("open", "named");
    const slot = createSlot();
    root.appendChild(slot);
    const element = page.createElement("span");
    host.appendChild(element);

    slot.assign(element);
    // The named path still reads the wasm slot assignment, which holds no node here.
    expect(slot.assignedNodes()).toEqual([]);
    expect(manualAssignedSlotFor(element._id)).toBeNull();
  });

  it("rejects anything that is not an Element or Text and keeps the assignment", () => {
    const { host, slot } = attachManual();
    const element = page.createElement("span");
    host.appendChild(element);
    slot.assign(element);

    const invalid: unknown[] = [
      page.createComment("x"),
      page.createDocumentFragment(),
      page,
      {},
      null,
      undefined,
      "text",
      42,
    ];
    for (const value of invalid) {
      expect(() => assignRaw(slot, value)).toThrow(TypeError);
      expect(() => assignRaw(slot, value)).toThrow(
        "Failed to execute 'assign' on 'HTMLSlotElement': parameter is not of type 'Element' or 'Text'.",
      );
    }
    expect(slot.assignedNodes()).toEqual([element]);
  });
});

describe("HTMLTemplateElement IDL gaps", () => {
  it("installs all eight gaps as own enumerable accessors", () => {
    const proto = HTMLTemplateElement.prototype;
    const members = [
      "content",
      "htmlFor",
      "shadowRootMode",
      "shadowRootDelegatesFocus",
      "shadowRootClonable",
      "shadowRootSerializable",
      "shadowRootSlotAssignment",
      "shadowRootCustomElementRegistry",
    ];
    for (const name of members) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, name);
      expect(descriptor, name).toBeDefined();
      expect(descriptor?.get, name).toBeTypeOf("function");
      expect(descriptor?.enumerable, name).toBe(true);
      expect(descriptor?.configurable, name).toBe(true);
    }
    // content is readonly; the rest reflect a writable content attribute.
    expect(Object.getOwnPropertyDescriptor(proto, "content")?.set).toBeUndefined();
    for (const name of members.slice(1)) {
      expect(Object.getOwnPropertyDescriptor(proto, name)?.set, name).toBeTypeOf("function");
    }
  });

  it("returns the template's content fragment", () => {
    const template = createTemplate();
    const content = template.content;
    expect(content).toBeInstanceOf(DocumentFragmentImpl);
    expect(content.nodeType).toBe(DOCUMENT_FRAGMENT_NODE);
    // [SameObject]: a second read returns the same fragment.
    expect(template.content).toBe(content);
  });

  it("reflects htmlFor from the for attribute", () => {
    const template = createTemplate();
    expect(template.htmlFor).toBe("");
    template.htmlFor = "target-id";
    expect(template.getAttribute("for")).toBe("target-id");
    template.setAttribute("for", "other");
    expect(template.htmlFor).toBe("other");
  });

  it("reflects shadowRootMode as an enumerated attribute", () => {
    const template = createTemplate();
    expect(read(template, "shadowRootMode")).toBe("");
    template.setAttribute("shadowrootmode", "OPEN");
    expect(read(template, "shadowRootMode")).toBe("open");
    template.setAttribute("shadowrootmode", "closed");
    expect(read(template, "shadowRootMode")).toBe("closed");
    template.setAttribute("shadowrootmode", "bogus");
    expect(read(template, "shadowRootMode")).toBe("");
    // The setter preserves the raw input; the getter canonicalizes it.
    write(template, "shadowRootMode", "Open");
    expect(template.getAttribute("shadowrootmode")).toBe("Open");
    expect(read(template, "shadowRootMode")).toBe("open");
  });

  it("reflects the three boolean shadow root attributes", () => {
    const template = createTemplate();
    expect(read(template, "shadowRootDelegatesFocus")).toBe(false);
    expect(read(template, "shadowRootClonable")).toBe(false);
    expect(read(template, "shadowRootSerializable")).toBe(false);

    write(template, "shadowRootDelegatesFocus", true);
    write(template, "shadowRootClonable", true);
    write(template, "shadowRootSerializable", true);
    expect(template.hasAttribute("shadowrootdelegatesfocus")).toBe(true);
    expect(template.hasAttribute("shadowrootclonable")).toBe(true);
    expect(template.hasAttribute("shadowrootserializable")).toBe(true);
    expect(template.getAttribute("shadowrootclonable")).toBe("");

    write(template, "shadowRootDelegatesFocus", false);
    write(template, "shadowRootClonable", false);
    write(template, "shadowRootSerializable", false);
    expect(template.hasAttribute("shadowrootdelegatesfocus")).toBe(false);
    expect(template.hasAttribute("shadowrootclonable")).toBe(false);
    expect(template.hasAttribute("shadowrootserializable")).toBe(false);
  });

  it("reflects shadowRootSlotAssignment as an enumerated attribute", () => {
    const template = createTemplate();
    expect(read(template, "shadowRootSlotAssignment")).toBe("");
    template.setAttribute("shadowrootslotassignment", "MANUAL");
    expect(read(template, "shadowRootSlotAssignment")).toBe("manual");
    template.setAttribute("shadowrootslotassignment", "named");
    expect(read(template, "shadowRootSlotAssignment")).toBe("named");
    template.setAttribute("shadowrootslotassignment", "bogus");
    expect(read(template, "shadowRootSlotAssignment")).toBe("");
    write(template, "shadowRootSlotAssignment", "MANUAL");
    expect(template.getAttribute("shadowrootslotassignment")).toBe("MANUAL");
  });

  it("reflects shadowRootCustomElementRegistry as a string attribute", () => {
    const template = createTemplate();
    expect(read(template, "shadowRootCustomElementRegistry")).toBe("");
    write(template, "shadowRootCustomElementRegistry", "registry-name");
    expect(template.getAttribute("shadowrootcustomelementregistry")).toBe("registry-name");
    expect(read(template, "shadowRootCustomElementRegistry")).toBe("registry-name");
  });

  it("attaches a declarative manual shadow root", () => {
    const host = page.createElement("div");
    fakeDom.appendChildNode(documentId, host._id);
    const template = createTemplate();
    template.setAttribute("shadowrootmode", "open");
    template.setAttribute("shadowrootslotassignment", "manual");
    host.appendChild(template);
    const inner = page.createElement("span");
    template.content.appendChild(inner);
    expect(page.querySelectorAll("template[shadowrootmode]").length).toBe(1);

    applyDeclarativeShadowRoots(page);

    const root = host.shadowRoot;
    expect(root).not.toBeNull();
    expect(root?.slotAssignment).toBe("manual");
    expect(root?.mode).toBe("open");
    // The template's content moved into the root and the template itself is gone.
    expect(host.querySelector("template")).toBeNull();
    expect(root?.firstChild).toBe(inner);
  });
});
