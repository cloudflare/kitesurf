// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shadow DOM depth: currentScript guards, hit-test retargeting, declarative serialization,
// clonable roots, imperative slotting, and attachShadow's host allowlist.

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  MATHML_NS,
  SVG_NS,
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
import { Element } from "../src/element/element.js";
import { HTMLTemplateElement } from "../src/element/html-classes.js";
import { InternalElementCtorToken } from "../src/element/html-element.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import { resolveElementClass } from "../src/element/resolve.js";
import {
  HTMLSlotElement,
  SHADOW_HOST_SAFELIST,
  applyDeclarativeShadowRoots,
  cloneClonableShadowRoot,
  formatDeclarativeShadowTemplateOpenTag,
  getHTMLOf,
  installShadowRootIdlGaps,
  installTemplateIdlGaps,
  isInShadowTree,
  isValidShadowHostName,
  manualAssignedSlotFor,
  resolveCurrentScriptForDocument,
  resolvedAssignedSlotFor,
  retargetHitTestElement,
  retargetHitTestElements,
} from "../src/element/shadow.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  CommentNode,
  GenericNode,
  NodeBase,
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

// The wasm DOM surface shadow roots, slots, cloning and serialization touch. A shadow root keeps
// its host as the traversal parent, as blitz does. Node ids are never reused, so one test's
// assignment cannot answer for the next.
class FakeDom {
  nodes: FakeNode[] = [];
  // Shadow root id -> host id, and the reverse, as attachShadow records them.
  shadowHosts = new Map<number, number>();
  hostRoots = new Map<number, number>();
  // Named-slot answers the manual-slot tests set explicitly; the real algorithm is Rust's.
  namedSlotOf = new Map<number, number>();
  getHTMLCalls: Array<{ nodeId: number; roots: number[]; flags: number[] }> = [];
  bodyId = -1;
  private documentId = -1;
  constructor() {
    this.reset();
  }
  reset(): number {
    this.documentId = this.push(this.node(DOCUMENT_NODE, "#document", ""));
    this.shadowHosts.clear();
    this.hostRoots.clear();
    this.namedSlotOf.clear();
    this.getHTMLCalls = [];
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
  assignedNodesOf(_slotId: number): number[] {
    return [];
  }
  assignedSlotOf(nodeId: number): number {
    return this.namedSlotOf.get(nodeId) ?? -1;
  }
  // Every shadow root whose host sits in `id`'s subtree, for serializableShadowRoots.
  shadowRootsIn(id: number): number[] {
    const within = new Set<number>([id, ...this.descendants(id)]);
    const out: number[] = [];
    for (const [rootId, hostId] of this.shadowHosts) {
      if (within.has(hostId)) out.push(rootId);
    }
    return out;
  }
  // The wasm fast path, stubbed: the fallback serializer is what these tests exercise.
  getHTML(nodeId: number, roots: Uint32Array, flags: Uint8Array): string {
    this.getHTMLCalls.push({ nodeId, roots: Array.from(roots), flags: Array.from(flags) });
    return `fast:${nodeId}`;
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

interface Attached {
  host: Element;
  root: Idl.ShadowRoot;
  node: NodeBase;
}

function attach(
  mode: "open" | "closed",
  slotAssignment: Idl.SlotAssignmentMode = "named",
  extra: { delegatesFocus?: boolean; serializable?: boolean; clonable?: boolean } = {},
): Attached {
  const host = page.createElement("div");
  fakeDom.appendChildNode(documentId, host._id);
  const root = host.attachShadow({ mode, slotAssignment, ...extra });
  return { host, root, node: asNode(root) };
}

function attachManual(mode: "open" | "closed" = "open"): Attached & { slot: HTMLSlotElement } {
  const attached = attach(mode, "manual");
  const slot = createSlot();
  attached.node.appendChild(slot);
  return { ...attached, slot };
}

function asNode(value: unknown): NodeBase {
  if (!(value instanceof NodeBase)) throw new Error("expected a node wrapper");
  return value;
}

function pageBody(): Element {
  const body = page.body;
  if (!body) throw new Error("expected a body element");
  return body;
}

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

function cloneShallow(element: Element): Element {
  const clone = element.cloneNode(false);
  if (!(clone instanceof Element)) throw new Error("expected an element clone");
  return clone;
}

// The host clone step: deep-clone each shadow child, then recurse into clonable hosts.
function cloneTree(node: NodeBase): NodeBase | null {
  const clone = node.cloneNode(true);
  if (!(clone instanceof NodeBase)) return null;
  cloneClonableShadowRoot(node, clone, cloneTree);
  return clone;
}

async function nextTask(): Promise<void> {
  await new Promise((resolve) => setTimeout(resolve, 0));
}

describe("isInShadowTree and document.currentScript", () => {
  it("reports only nodes that currently sit inside a shadow tree", () => {
    const { host, node: root } = attach("open");
    const inside = page.createElement("span");
    root.appendChild(inside);

    expect(isInShadowTree(host)).toBe(false);
    expect(isInShadowTree(inside)).toBe(true);
    expect(isInShadowTree(root)).toBe(false);
    expect(isInShadowTree(null)).toBe(false);
    expect(isInShadowTree(undefined)).toBe(false);

    root.removeChild(inside);
    expect(isInShadowTree(inside)).toBe(false);
  });

  it("returns null for a script in an open or closed shadow tree", () => {
    for (const mode of ["open", "closed"] as const) {
      const { node: root } = attach(mode);
      const script = page.createElement("script");
      root.appendChild(script);
      expect(resolveCurrentScriptForDocument(script), mode).toBeNull();
    }
  });

  it("returns a script in the document tree", () => {
    const script = page.createElement("script");
    pageBody().appendChild(script);
    expect(resolveCurrentScriptForDocument(script)).toBe(script);
  });

  it("returns a script that left its shadow tree before executing", () => {
    const { node: root } = attach("open");
    const script = page.createElement("script");
    root.appendChild(script);
    expect(resolveCurrentScriptForDocument(script)).toBeNull();

    // Removed before execution: its root is no longer a shadow root.
    root.removeChild(script);
    pageBody().appendChild(script);
    expect(resolveCurrentScriptForDocument(script)).toBe(script);
  });

  it("returns null for a missing candidate", () => {
    expect(resolveCurrentScriptForDocument(null)).toBeNull();
  });
});

describe("hit-test retargeting", () => {
  it("retargets a direct text child of a shadow root to its host", () => {
    const { host, node: root } = attach("closed");
    const text = page.createTextNode("hello");
    root.appendChild(text);

    expect(retargetHitTestElement(text, page)).toBe(host);
    expect(retargetHitTestElement(text, root)).toBe(host);
  });

  it("retargets text assigned to a slot to the host in both contexts", () => {
    const { host, node: root } = attach("closed");
    const slot = createSlot();
    root.appendChild(slot);
    const text = page.createTextNode("text");
    host.appendChild(text);

    expect(retargetHitTestElement(text, page)).toBe(host);
    expect(retargetHitTestElement(text, root)).toBe(host);
  });

  it("keeps a slotted element in the light tree for both contexts", () => {
    const { host, node: root } = attach("closed");
    const slot = createSlot();
    root.appendChild(slot);
    const span = page.createElement("span");
    const text = page.createTextNode("text");
    span.appendChild(text);
    host.appendChild(span);

    expect(retargetHitTestElement(text, page)).toBe(span);
    expect(retargetHitTestElement(text, root)).toBe(span);
    expect(retargetHitTestElement(span, page)).toBe(span);
    expect(retargetHitTestElement(span, root)).toBe(span);
  });

  it("retargets an element inside a shadow root to the host only for the document", () => {
    const { host, node: root } = attach("closed");
    const span = page.createElement("span");
    root.appendChild(span);

    expect(retargetHitTestElement(span, page)).toBe(host);
    expect(retargetHitTestElement(span, root)).toBe(span);
  });

  it("retargets slot fallback text to the host, and to the slot inside the root", () => {
    const { host, node: root } = attach("closed");
    const slot = createSlot();
    root.appendChild(slot);
    const text = page.createTextNode("fallback");
    slot.appendChild(text);

    expect(retargetHitTestElement(text, page)).toBe(host);
    expect(retargetHitTestElement(text, root)).toBe(slot);
  });

  it("retargets a nested slotted host to itself for all three contexts", () => {
    const outer = attach("closed");
    const outerSlot = createSlot();
    outer.node.appendChild(outerSlot);

    const innerHost = page.createElement("inner-host");
    outer.host.appendChild(innerHost);
    const text = page.createTextNode("hello");
    innerHost.appendChild(text);
    const innerRoot = asNode(innerHost.attachShadow({ mode: "closed" }));
    const innerSlot = createSlot();
    innerRoot.appendChild(innerSlot);

    expect(retargetHitTestElement(text, page)).toBe(innerHost);
    expect(retargetHitTestElement(text, outer.node)).toBe(innerHost);
    expect(retargetHitTestElement(text, innerRoot)).toBe(innerHost);
  });

  it("returns null for a missing hit or a node that is not an element tree", () => {
    expect(retargetHitTestElement(null, page)).toBeNull();
    const detachedText = page.createTextNode("x");
    expect(retargetHitTestElement(detachedText, page)).toBeNull();
  });

  it("deduplicates the element stack in order", () => {
    const { host, node: root } = attach("closed");
    const shadowSpan = page.createElement("span");
    root.appendChild(shadowSpan);
    const lightSpan = page.createElement("span");
    host.appendChild(lightSpan);

    expect(retargetHitTestElements([shadowSpan, lightSpan, host, shadowSpan], page)).toEqual([
      host,
      lightSpan,
    ]);
    expect(retargetHitTestElements([shadowSpan, lightSpan], root)).toEqual([shadowSpan, lightSpan]);
  });
});

describe("declarative shadow root serialization", () => {
  it("orders the template attributes per the HTML serialization algorithm", () => {
    const { node } = attach("open", "manual", {
      delegatesFocus: true,
      serializable: true,
      clonable: true,
    });
    expect(formatDeclarativeShadowTemplateOpenTag(node._id)).toBe(
      '<template shadowrootmode="open" shadowrootdelegatesfocus="" shadowrootserializable=""' +
        ' shadowrootslotassignment="manual" shadowrootclonable="">',
    );
  });

  it("omits shadowrootslotassignment for a named root", () => {
    const { node } = attach("open", "named", { serializable: true });
    expect(formatDeclarativeShadowTemplateOpenTag(node._id)).toBe(
      '<template shadowrootmode="open" shadowrootserializable="">',
    );
  });

  it("serializes a manual root with shadowrootslotassignment", () => {
    const { host, root } = attach("open", "manual");
    const inner = page.createElement("span");
    host.appendChild(inner);

    expect(getHTMLOf(host, { shadowRoots: [root] })).toBe(
      '<template shadowrootmode="open" shadowrootslotassignment="manual"></template><span></span>',
    );
    // The wasm fast path cannot express the attribute, so it must not run.
    expect(fakeDom.getHTMLCalls).toHaveLength(0);
  });

  it("serializes a serializable manual root without listing it", () => {
    const { host } = attach("open", "manual", { serializable: true });
    expect(getHTMLOf(host, { serializableShadowRoots: true })).toBe(
      '<template shadowrootmode="open" shadowrootserializable=""' +
        ' shadowrootslotassignment="manual"></template>',
    );
  });

  it("omits a root that is neither serializable nor listed", () => {
    const other = attach("open", "manual");
    const { host } = attach("open", "named");

    // The listed manual root forces the fallback walk, which must still skip the host's own root.
    expect(getHTMLOf(host, { shadowRoots: [other.root] })).toBe("");
    expect(getHTMLOf(host, {})).toBe(`fast:${host._id}`);
  });

  it("keeps using the wasm fast path for named roots only", () => {
    const { host, root } = attach("open", "named");
    expect(getHTMLOf(host, { shadowRoots: [root] })).toBe(`fast:${host._id}`);
    expect(fakeDom.getHTMLCalls).toHaveLength(1);
  });

  it("escapes text and attribute values", () => {
    const { host, root } = attach("open", "manual");
    const child = page.createElement("span");
    child.setAttribute("title", 'a&b"<c>\u00a0d');
    child.appendChild(page.createTextNode("x&<>\u00a0y"));
    host.appendChild(child);

    expect(getHTMLOf(host, { shadowRoots: [root] })).toBe(
      '<template shadowrootmode="open" shadowrootslotassignment="manual"></template>' +
        '<span title="a&amp;b&quot;&lt;c&gt;&nbsp;d">x&amp;&lt;&gt;&nbsp;y</span>',
    );
  });

  it("rejects invalid options, non-iterable roots and forged roots", () => {
    const { host, root } = attach("open", "manual");
    const invalidOptions = () => Reflect.apply(getHTMLOf, undefined, [host, "options"]);
    expect(invalidOptions).toThrow(TypeError);

    const nonIterable = () => Reflect.apply(getHTMLOf, undefined, [host, { shadowRoots: 5 }]);
    expect(nonIterable).toThrow(TypeError);

    const forged = () => Reflect.apply(getHTMLOf, undefined, [host, { shadowRoots: [{ _id: 1 }] }]);
    expect(forged).toThrow(TypeError);

    expect(getHTMLOf(host, { shadowRoots: [root] })).toContain("shadowrootmode");
  });
});

describe("clonable shadow roots", () => {
  it("clones options and deep shadow children on a shallow host clone", () => {
    const { host, node: root } = attach("open", "manual", {
      delegatesFocus: true,
      serializable: true,
      clonable: true,
    });
    const input = page.createElement("input");
    root.appendChild(input);
    const nestedHost = page.createElement("div");
    root.appendChild(nestedHost);
    const nestedRoot = asNode(nestedHost.attachShadow({ mode: "open", clonable: true }));
    nestedRoot.appendChild(page.createElement("span"));

    const clone = cloneShallow(host);
    expect(cloneClonableShadowRoot(host, clone, cloneTree)).toBe(true);

    const clonedRoot = clone.shadowRoot;
    expect(clonedRoot).not.toBeNull();
    expect(clonedRoot?.mode).toBe("open");
    expect(clonedRoot?.delegatesFocus).toBe(true);
    expect(clonedRoot?.serializable).toBe(true);
    expect(clonedRoot?.clonable).toBe(true);
    expect(clonedRoot?.slotAssignment).toBe("manual");
    expect(clonedRoot?.children.length).toBe(2);
    expect(clonedRoot?.children[0]?.localName).toBe("input");
    expect(clonedRoot?.children[1]?.localName).toBe("div");

    // The nested clonable host was cloned recursively.
    const nestedClone = clonedRoot?.children[1];
    expect(nestedClone?.shadowRoot?.clonable).toBe(true);
    expect(nestedClone?.shadowRoot?.children[0]?.localName).toBe("span");
  });

  it("does not clone a root that is not clonable", () => {
    for (const clonable of [false, undefined] as const) {
      const { host } = attach("open", "named", { clonable });
      const clone = cloneShallow(host);
      expect(cloneClonableShadowRoot(host, clone, cloneTree), String(clonable)).toBe(false);
      expect(clone.shadowRoot).toBeNull();
    }
  });

  it("does not clone a declarative root without shadowrootclonable", () => {
    const host = page.createElement("div");
    fakeDom.appendChildNode(documentId, host._id);
    const template = createTemplate();
    template.setAttribute("shadowrootmode", "open");
    host.appendChild(template);
    applyDeclarativeShadowRoots(page);

    expect(host.shadowRoot).not.toBeNull();
    expect(host.shadowRoot?.clonable).toBe(false);
    const clone = cloneShallow(host);
    expect(cloneClonableShadowRoot(host, clone, cloneTree)).toBe(false);
    expect(clone.shadowRoot).toBeNull();
  });

  it("leaves an already-cloned host alone", () => {
    const { host } = attach("open", "named", { clonable: true });
    const clone = cloneShallow(host);
    expect(cloneClonableShadowRoot(host, clone, cloneTree)).toBe(true);
    expect(cloneClonableShadowRoot(host, clone, cloneTree)).toBe(false);
  });
});

describe("imperative slotting and nested fallback", () => {
  it("reassigns to a disconnected slot and fires slotchange on the previous slot", async () => {
    const { host, slot: slot1 } = attachManual();
    const div = page.createElement("div");
    host.appendChild(div);

    slot1.assign(div);
    expect(slot1.assignedNodes()).toEqual([div]);
    await nextTask();

    let fired = 0;
    slot1.addEventListener("slotchange", () => {
      fired += 1;
    });

    const slot2 = createSlot();
    slot2.assign(div);
    expect(slot1.assignedNodes()).toEqual([]);
    expect(slot2.assignedNodes()).toEqual([]);
    expect(resolvedAssignedSlotFor(div._id)).toBeNull();
    await nextTask();
    expect(fired).toBe(1);
  });

  it("activates an assignment recorded before the nodes were appended", () => {
    const { host, slot } = attachManual();
    const a = page.createElement("span");
    const b = page.createElement("span");

    slot.assign(b, a);
    expect(slot.assignedNodes()).toEqual([]);

    host.append(a, b);
    expect(slot.assignedNodes()).toEqual([b, a]);
  });

  it("activates an assignment recorded while the slot was disconnected", () => {
    const { host, node: root } = attach("open", "manual");
    const slot = createSlot();
    const child = page.createElement("span");
    host.appendChild(child);

    slot.assign(child);
    expect(slot.assignedNodes()).toEqual([]);

    // Moving the slot into a manual root activates the recorded assignment.
    root.appendChild(slot);
    expect(slot.assignedNodes()).toEqual([child]);
  });

  it("flattens multi-level nested slot fallback without leaking across branches", () => {
    const { node: root } = attach("open", "manual");
    const outer = createSlot();
    root.appendChild(outer);
    const inner = createSlot();
    outer.appendChild(inner);
    const fallback = page.createElement("span");
    inner.appendChild(fallback);

    expect(outer.assignedNodes({ flatten: true })).toEqual([fallback]);
    expect(outer.assignedNodes()).toEqual([]);
    expect(inner.assignedNodes({ flatten: true })).toEqual([fallback]);

    // A sibling branch expands its own fallback after the first one unwinds.
    const sibling = createSlot();
    root.appendChild(sibling);
    const siblingInner = createSlot();
    sibling.appendChild(siblingInner);
    const siblingFallback = page.createElement("em");
    siblingInner.appendChild(siblingFallback);
    expect(sibling.assignedNodes({ flatten: true })).toEqual([siblingFallback]);
    expect(outer.assignedNodes({ flatten: true })).toEqual([fallback]);
  });

  it("flattens multi-level nested slot fallback in a named root", () => {
    const { node: root } = attach("open", "named");
    const outer = createSlot();
    root.appendChild(outer);
    const inner = createSlot();
    outer.appendChild(inner);
    const fallback = page.createElement("span");
    inner.appendChild(fallback);

    expect(outer.assignedNodes({ flatten: true })).toEqual([fallback]);
    expect(outer.assignedNodes()).toEqual([]);
  });

  it("does not leak the named-slot result inside a manual root", () => {
    const { host, slot } = attachManual();
    const child = page.createElement("span");
    host.appendChild(child);
    // Pretend the wasm algorithm still holds a named assignment for the node.
    fakeDom.namedSlotOf.set(child._id, slot._id);

    slot.assign(child);
    expect(resolvedAssignedSlotFor(child._id)).toBe(slot);

    slot.assign();
    expect(resolvedAssignedSlotFor(child._id)).toBeNull();
  });

  it("resolves a named assignment in a named root", () => {
    const { host, node: root } = attach("open", "named");
    const slot = createSlot();
    root.appendChild(slot);
    const child = page.createElement("span");
    host.appendChild(child);
    fakeDom.namedSlotOf.set(child._id, slot._id);

    expect(resolvedAssignedSlotFor(child._id)).toBe(slot);
    expect(manualAssignedSlotFor(child._id)).toBeNull();
  });

  it("returns null for a closed manual root", () => {
    const { host, slot } = attachManual("closed");
    const child = page.createElement("span");
    host.appendChild(child);
    slot.assign(child);

    expect(resolvedAssignedSlotFor(child._id)).toBeNull();
    expect(manualAssignedSlotFor(child._id)).toBeNull();
  });

  it("returns null for a node with no parent", () => {
    expect(resolvedAssignedSlotFor(page.createElement("span")._id)).toBeNull();
  });
});

describe("attachShadow host allowlist and disabledFeatures", () => {
  it("allows every safelisted built-in", () => {
    expect(SHADOW_HOST_SAFELIST.size).toBe(18);
    for (const tag of SHADOW_HOST_SAFELIST) {
      const host = page.createElement(tag);
      expect(isValidShadowHostName(tag), tag).toBe(true);
      expect(() => host.attachShadow({ mode: "open" }), tag).not.toThrow();
    }
  });

  it("rejects built-ins outside the safelist", () => {
    for (const tag of ["input", "button", "table", "img", "textarea", "select"]) {
      const host = page.createElement(tag);
      expect(isValidShadowHostName(tag), tag).toBe(false);
      expect(() => host.attachShadow({ mode: "open" }), tag).toThrow(
        "This element does not support attachShadow",
      );
    }
  });

  it("validates custom element names with the full PCENChar grammar", () => {
    // createElement lowercases an HTML name, so the uppercase rejection is a validator contract.
    expect(isValidShadowHostName("A-b")).toBe(false);
    for (const name of ["a-!", "a-:", "font-face", "nohyphen"]) {
      expect(isValidShadowHostName(name), name).toBe(false);
      const host = page.createElement(name);
      expect(() => host.attachShadow({ mode: "open" }), name).toThrow(DOMException);
    }
    for (const name of ["my-el", "a-\u00e9"]) {
      expect(isValidShadowHostName(name), name).toBe(true);
      const host = page.createElement(name);
      expect(() => host.attachShadow({ mode: "open" }), name).not.toThrow();
    }
  });

  it("throws for a definition with disabledFeatures ['shadow']", () => {
    class ShadowDisabledElement {
      static disabledFeatures = ["shadow"];
    }
    withCustomElements(
      {
        get: (name: string) => (name === "shadow-disabled-element" ? ShadowDisabledElement : null),
      },
      () => {
        const host = page.createElement("shadow-disabled-element");
        expect(() => host.attachShadow({ mode: "open" })).toThrow(DOMException);
        expect(() => host.attachShadow({ mode: "open" })).toThrow(
          "Shadow root is disabled for this custom element",
        );
      },
    );
  });

  it("does not throw for disabledFeatures ['SHADOW']", () => {
    class CapitalShadowDisabledElement {
      static disabledFeatures = ["SHADOW"];
    }
    withCustomElements(
      {
        get: (name: string) =>
          name === "capital-shadow-disabled-element" ? CapitalShadowDisabledElement : null,
      },
      () => {
        const host = page.createElement("capital-shadow-disabled-element");
        expect(() => host.attachShadow({ mode: "open" })).not.toThrow();
      },
    );
  });

  it("throws for a customized built-in whose definition disables shadow", () => {
    class ShadowDisabledHeadingElement {
      static disabledFeatures = ["shadow"];
    }
    withCustomElements(
      {
        get: (name: string) =>
          name === "shadow-disabled-heading-element" ? ShadowDisabledHeadingElement : null,
      },
      () => {
        const host = page.createElement("h2");
        host.setAttribute("is", "shadow-disabled-heading-element");
        expect(() => host.attachShadow({ mode: "open" })).toThrow(DOMException);
      },
    );
  });

  it("honours the legacy disabledFeatures hook on the registry", () => {
    const check = (localName: string, _is: string, feature: string): boolean =>
      feature === "shadow" && localName === "legacy-disabled";
    withCustomElements({ [Symbol.for("kitesurf.customElementDisabledFeatures")]: check }, () => {
      expect(() => page.createElement("legacy-disabled").attachShadow({ mode: "open" })).toThrow(
        DOMException,
      );
      expect(() => page.createElement("div").attachShadow({ mode: "open" })).not.toThrow();
    });
  });

  it("still rejects a non-HTML namespace host", () => {
    for (const ns of [SVG_NS, MATHML_NS]) {
      const host = page.createElementNS(ns, "div");
      expect(host.namespaceURI).toBe(ns);
      expect(() => host.attachShadow({ mode: "open" })).toThrow(DOMException);
    }
    // A plain HTML element is unaffected.
    expect(page.createElement("div").namespaceURI).toBe(HTML_NS);
  });
});

describe("declarative hydration negative controls", () => {
  it("returns and empties an existing declarative root with the same mode", () => {
    const host = page.createElement("div");
    fakeDom.appendChildNode(documentId, host._id);
    const template = createTemplate();
    template.setAttribute("shadowrootmode", "open");
    host.appendChild(template);
    const inner = page.createElement("span");
    template.content.appendChild(inner);
    applyDeclarativeShadowRoots(page);

    const declared = host.shadowRoot;
    expect(declared).not.toBeNull();
    expect(declared?.firstChild).toBe(inner);

    const hydrated = host.attachShadow({ mode: "open" });
    expect(hydrated).toBe(declared);
    expect(hydrated.firstChild).toBeNull();
  });

  it("throws for a declarative root with a different mode", () => {
    const host = page.createElement("div");
    fakeDom.appendChildNode(documentId, host._id);
    const template = createTemplate();
    template.setAttribute("shadowrootmode", "open");
    host.appendChild(template);
    applyDeclarativeShadowRoots(page);

    expect(() => host.attachShadow({ mode: "closed" })).toThrow(
      "Shadow root cannot be created on a host which already hosts a shadow root",
    );
  });
});

function withCustomElements(registry: object, run: () => void): void {
  const previous: unknown = Reflect.get(globalThis, "customElements");
  Reflect.set(globalThis, "customElements", registry);
  try {
    run();
  } finally {
    Reflect.set(globalThis, "customElements", previous);
  }
}
