// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ARIA element reflection, shadow scope, enumerated defaults, HTML-AAM roles and Accname.

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import {
  DocumentFragmentImpl,
  makeDOMTokenList,
  makeHtmlCollection,
  makeNamedNodeMap,
  makeNodeList,
  mintShadowRoot,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "../src/collections.js";
import { DocumentImpl } from "../src/document.js";
import {
  type AccnameOptions,
  computeAccessibleName,
  computeAccessibleRole,
  computeImplicitRole,
  getEnumeratedAriaValue,
  isAriaElementInValidScope,
} from "../src/element/aria.js";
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

function addChild(parent: Element, tag: string, attributes: Record<string, string> = {}): Element {
  const element = page.createElement(tag);
  for (const [name, value] of Object.entries(attributes)) element.setAttribute(name, value);
  parent.appendChild(element);
  return element;
}

function addText(parent: Element, text: string): void {
  parent.appendChild(page.createTextNode(text));
}

function nameOf(element: Element, options?: AccnameOptions): string {
  return computeAccessibleName(element, options);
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
    expect(isAriaElementInValidScope(host, inner)).toBe(false);
  });

  it("accepts a shadow reference to a light-DOM ancestor", () => {
    const host = add("div");
    const root = host.attachShadow({ mode: "open" });
    const inner = page.createElement("input");
    root.appendChild(inner);
    const light = add("div", { id: "light" });
    inner.ariaLabelledByElements = [light];
    expect(inner.ariaLabelledByElements).toEqual([light]);
    expect(isAriaElementInValidScope(inner, light)).toBe(true);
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

  it("resolves the w3c/aria#2484 defaults", () => {
    const element = add("div");
    expect(getEnumeratedAriaValue(element, "ariaAutoComplete")).toBe("none");
    expect(getEnumeratedAriaValue(element, "ariaBusy")).toBe("false");
    expect(getEnumeratedAriaValue(element, "ariaLive")).toBe("off");
    expect(getEnumeratedAriaValue(element, "ariaChecked")).toBeNull();
    expect(getEnumeratedAriaValue(element, "ariaExpanded")).toBeNull();
    element.setAttribute("aria-autocomplete", "INLINE");
    expect(getEnumeratedAriaValue(element, "ariaAutoComplete")).toBe("inline");
    element.setAttribute("aria-busy", "");
    expect(getEnumeratedAriaValue(element, "ariaBusy")).toBe("false");
    element.setAttribute("aria-sort", "bogus");
    expect(getEnumeratedAriaValue(element, "ariaSort")).toBe("none");
  });
});

describe("HTML-AAM implicit roles", () => {
  it("maps the direct table", () => {
    const cases: Array<[string, string]> = [
      ["address", "group"],
      ["article", "article"],
      ["blockquote", "blockquote"],
      ["button", "button"],
      ["caption", "caption"],
      ["code", "code"],
      ["dd", "definition"],
      ["del", "deletion"],
      ["details", "group"],
      ["dfn", "term"],
      ["dialog", "dialog"],
      ["dt", "term"],
      ["em", "emphasis"],
      ["fieldset", "group"],
      ["figure", "figure"],
      ["h1", "heading"],
      ["h6", "heading"],
      ["hgroup", "group"],
      ["hr", "separator"],
      ["li", "listitem"],
      ["main", "main"],
      ["mark", "mark"],
      ["menu", "list"],
      ["meter", "meter"],
      ["nav", "navigation"],
      ["ol", "list"],
      ["optgroup", "group"],
      ["option", "option"],
      ["output", "status"],
      ["p", "paragraph"],
      ["progress", "progressbar"],
      ["search", "search"],
      ["strong", "strong"],
      ["sub", "subscript"],
      ["summary", "button"],
      ["sup", "superscript"],
      ["table", "table"],
      ["tbody", "rowgroup"],
      ["tfoot", "rowgroup"],
      ["thead", "rowgroup"],
      ["textarea", "textbox"],
      ["time", "time"],
      ["tr", "row"],
      ["ul", "list"],
    ];
    for (const [tag, role] of cases) {
      expect(computeImplicitRole(page.createElement(tag)), tag).toBe(role);
    }
  });

  it("maps generic and unmapped tags", () => {
    for (const tag of [
      "b",
      "bdi",
      "bdo",
      "data",
      "div",
      "i",
      "pre",
      "q",
      "samp",
      "small",
      "span",
      "u",
    ]) {
      expect(computeImplicitRole(page.createElement(tag)), tag).toBe("generic");
    }
    for (const tag of [
      "base",
      "br",
      "col",
      "colgroup",
      "head",
      "link",
      "meta",
      "noscript",
      "param",
      "script",
      "slot",
      "source",
      "style",
      "template",
      "title",
      "track",
      "wbr",
      "unknown-widget",
    ]) {
      expect(computeImplicitRole(page.createElement(tag)), tag).toBe("");
    }
  });

  it("maps links by their href", () => {
    const anchor = page.createElement("a");
    expect(computeImplicitRole(anchor)).toBe("generic");
    anchor.setAttribute("href", "/x");
    expect(computeImplicitRole(anchor)).toBe("link");
    const area = page.createElement("area");
    expect(computeImplicitRole(area)).toBe("generic");
    area.setAttribute("href", "/x");
    expect(computeImplicitRole(area)).toBe("link");
  });

  it("narrows aside to generic inside sectioning content without a name", () => {
    const bare = page.createElement("aside");
    expect(computeImplicitRole(bare)).toBe("complementary");
    for (const parentTag of ["article", "aside", "nav", "section"]) {
      const parent = page.createElement(parentTag);
      const aside = addChild(parent, "aside");
      expect(computeImplicitRole(aside), parentTag).toBe("generic");
      aside.setAttribute("aria-label", "Related");
      expect(computeImplicitRole(aside), parentTag).toBe("complementary");
    }
  });

  it("narrows header and footer inside landmark sectioning", () => {
    expect(computeImplicitRole(page.createElement("header"))).toBe("banner");
    expect(computeImplicitRole(page.createElement("footer"))).toBe("contentinfo");
    for (const parentTag of ["article", "aside", "main", "nav", "section"]) {
      const parent = page.createElement(parentTag);
      expect(computeImplicitRole(addChild(parent, "header")), parentTag).toBe("generic");
      expect(computeImplicitRole(addChild(parent, "footer")), parentTag).toBe("generic");
    }
  });

  it("needs a name for section and form", () => {
    const section = page.createElement("section");
    expect(computeImplicitRole(section)).toBe("generic");
    section.setAttribute("aria-label", "News");
    expect(computeImplicitRole(section)).toBe("region");

    const form = page.createElement("form");
    expect(computeImplicitRole(form)).toBe("generic");
    form.setAttribute("aria-label", "Search");
    expect(computeImplicitRole(form)).toBe("form");

    const labelled = page.createElement("section");
    const heading = addChild(labelled, "h2", { id: "section-heading" });
    addText(heading, "Heading");
    expect(computeImplicitRole(labelled)).toBe("generic");
    labelled.setAttribute("aria-labelledby", "section-heading");
    expect(computeImplicitRole(labelled)).toBe("region");
  });

  it("turns a decorative img into none unless it has an ARIA name", () => {
    expect(computeImplicitRole(page.createElement("img"))).toBe("image");
    const decorative = page.createElement("img");
    decorative.setAttribute("alt", "");
    expect(computeImplicitRole(decorative)).toBe("none");
    decorative.setAttribute("aria-label", "Logo");
    expect(computeImplicitRole(decorative)).toBe("image");
    const titled = page.createElement("img");
    titled.setAttribute("alt", "");
    titled.setAttribute("title", "Logo");
    expect(computeImplicitRole(titled)).toBe("none");
    const described = page.createElement("img");
    described.setAttribute("alt", "A cat");
    expect(computeImplicitRole(described)).toBe("image");
  });

  it("maps input types", () => {
    const cases: Array<[Record<string, string>, string]> = [
      [{ type: "hidden" }, ""],
      [{ type: "submit" }, "button"],
      [{ type: "reset" }, "button"],
      [{ type: "button" }, "button"],
      [{ type: "image" }, "button"],
      [{ type: "checkbox" }, "checkbox"],
      [{ type: "checkbox", switch: "" }, "switch"],
      [{ type: "radio" }, "radio"],
      [{ type: "range" }, "slider"],
      [{ type: "number" }, "spinbutton"],
      [{ type: "search" }, "searchbox"],
      [{ type: "search", list: "ids" }, "combobox"],
      [{ type: "text" }, "textbox"],
      [{ type: "text", list: "ids" }, "combobox"],
      [{ type: "bogus" }, "textbox"],
      [{}, "textbox"],
    ];
    for (const [attributes, role] of cases) {
      const element = page.createElement("input");
      for (const [attribute, value] of Object.entries(attributes)) {
        element.setAttribute(attribute, value);
      }
      expect(computeImplicitRole(element), JSON.stringify(attributes)).toBe(role);
    }
  });

  it("maps select and table cells", () => {
    expect(computeImplicitRole(page.createElement("select"))).toBe("combobox");
    const multiple = page.createElement("select");
    multiple.setAttribute("multiple", "");
    expect(computeImplicitRole(multiple)).toBe("listbox");
    const sized = page.createElement("select");
    sized.setAttribute("size", "3");
    expect(computeImplicitRole(sized)).toBe("listbox");
    const single = page.createElement("select");
    single.setAttribute("size", "1");
    expect(computeImplicitRole(single)).toBe("combobox");

    const table = page.createElement("table");
    const row = addChild(table, "tr");
    const cell = addChild(row, "td");
    expect(computeImplicitRole(cell)).toBe("cell");
    const header = addChild(row, "th");
    expect(computeImplicitRole(header)).toBe("columnheader");
    header.setAttribute("scope", "row");
    expect(computeImplicitRole(header)).toBe("rowheader");
    table.setAttribute("role", "grid");
    expect(computeImplicitRole(cell)).toBe("gridcell");
  });

  it("returns no role for a foreign element", () => {
    expect(computeImplicitRole(page.createElementNS(SVG_NS, "rect"))).toBe("");
  });
});

describe("explicit role resolution", () => {
  it("falls back through invalid and abstract tokens", () => {
    const element = page.createElement("div");
    element.setAttribute("role", "invalid abstract button");
    expect(computeAccessibleRole(element)).toBe("button");
    element.setAttribute("role", "img");
    expect(computeAccessibleRole(element)).toBe("image");
    element.setAttribute("role", "directory");
    expect(computeAccessibleRole(element)).toBe("list");
    element.setAttribute("role", "BUTTON");
    expect(computeAccessibleRole(element)).toBe("button");
    element.setAttribute("role", "");
    expect(computeAccessibleRole(element)).toBe("generic");
  });

  it("resolves none and presentation against the conflict rules", () => {
    const button = page.createElement("button");
    button.setAttribute("role", "none");
    expect(computeAccessibleRole(button)).toBe("button");

    const labelled = page.createElement("div");
    labelled.setAttribute("role", "none");
    labelled.setAttribute("aria-label", "x");
    expect(computeAccessibleRole(labelled)).toBe("generic");

    const decorative = page.createElement("img");
    decorative.setAttribute("role", "none");
    decorative.setAttribute("alt", "x");
    expect(computeAccessibleRole(decorative)).toBe("none");

    const plain = page.createElement("div");
    plain.setAttribute("role", "presentation");
    expect(computeAccessibleRole(plain)).toBe("none");

    const focusable = page.createElement("div");
    focusable.setAttribute("role", "none");
    focusable.setAttribute("tabindex", "0");
    expect(computeAccessibleRole(focusable)).toBe("generic");

    const anchor = page.createElement("a");
    anchor.setAttribute("role", "none");
    anchor.setAttribute("href", "/x");
    expect(computeAccessibleRole(anchor)).toBe("link");
  });
});

describe("accessible name", () => {
  it("computes area names in HTML-AAM order", () => {
    const area = add("area");
    const first = add("span", { id: "area-one" });
    addText(first, "First");
    const second = add("span", { id: "area-two" });
    addText(second, "Second");
    area.setAttribute("aria-labelledby", "area-one area-two");
    expect(nameOf(area)).toBe("First Second");
    area.setAttribute("aria-labelledby", "area-one");
    expect(nameOf(area)).toBe("First");
    area.removeAttribute("aria-labelledby");
    area.setAttribute("aria-label", "Labelled");
    area.setAttribute("alt", "Alt text");
    expect(nameOf(area)).toBe("Labelled");
    area.removeAttribute("aria-label");
    expect(nameOf(area)).toBe("Alt text");
    area.setAttribute("alt", "");
    area.setAttribute("title", "Title text");
    expect(nameOf(area)).toBe("");
    area.removeAttribute("alt");
    expect(nameOf(area)).toBe("Title text");
    area.removeAttribute("title");
    expect(nameOf(area)).toBe("");
  });

  it("computes button names from associated and encapsulating labels", () => {
    const first = add("label", { for: "button-one" });
    addText(first, "First");
    const second = add("label", { for: "button-one" });
    addText(second, "Second");
    const button = add("button", { id: "button-one" });
    expect(nameOf(button)).toBe("First Second");
    second.remove();
    expect(nameOf(button)).toBe("First");
    first.remove();
    expect(nameOf(button)).toBe("");

    const wrapping = add("label");
    addText(wrapping, "Wrapped");
    const inner = addChild(wrapping, "button");
    expect(nameOf(inner)).toBe("Wrapped");
  });

  it("computes button names from content and title", () => {
    const button = add("button");
    addText(button, "  Save\n  draft ");
    expect(nameOf(button)).toBe("Save draft");
    button.textContent = "";
    expect(nameOf(button)).toBe("");
    button.setAttribute("title", "Title");
    expect(nameOf(button)).toBe("Title");
  });

  it("computes img names in HTML-AAM order", () => {
    const image = add("img", { alt: "A cat" });
    expect(nameOf(image)).toBe("A cat");
    image.setAttribute("aria-label", "Labelled");
    expect(nameOf(image)).toBe("Labelled");
    const external = add("span", { id: "img-name" });
    addText(external, "External");
    image.setAttribute("aria-labelledby", "img-name");
    expect(nameOf(image)).toBe("External");
    image.removeAttribute("aria-labelledby");
    image.removeAttribute("aria-label");
    image.setAttribute("alt", "");
    image.setAttribute("title", "Title");
    expect(nameOf(image)).toBe("");
    image.removeAttribute("alt");
    expect(nameOf(image)).toBe("Title");
  });

  it("falls back to an ancestor figure caption", () => {
    const figure = add("figure");
    const image = addChild(figure, "img");
    const caption = addChild(figure, "figcaption");
    addText(caption, "Figure caption");
    expect(nameOf(image)).toBe("Figure caption");
    image.setAttribute("alt", "");
    expect(nameOf(image)).toBe("");
  });

  it("uses the first fieldset legend", () => {
    const fieldset = add("fieldset");
    const first = addChild(fieldset, "legend");
    addText(first, "First");
    const second = addChild(fieldset, "legend");
    addText(second, "Second");
    expect(nameOf(fieldset)).toBe("First");
    first.remove();
    expect(nameOf(fieldset)).toBe("Second");
    second.remove();
    fieldset.setAttribute("title", "Title");
    expect(nameOf(fieldset)).toBe("Title");
  });

  it("uses the figure and table captions", () => {
    const figure = add("figure");
    const figcaption = addChild(figure, "figcaption");
    addText(figcaption, "Caption");
    expect(nameOf(figure)).toBe("Caption");
    figcaption.remove();
    figure.setAttribute("title", "Figure title");
    expect(nameOf(figure)).toBe("Figure title");

    const table = add("table");
    const caption = addChild(table, "caption");
    addText(caption, "Data");
    expect(nameOf(table)).toBe("Data");
    caption.remove();
    table.setAttribute("title", "Table title");
    expect(nameOf(table)).toBe("Table title");
  });

  it("labels form controls with title before placeholder", () => {
    const label = add("label", { for: "field" });
    addText(label, "Name");
    const input = add("input", { id: "field", type: "text" });
    input.setAttribute("placeholder", "Placeholder");
    input.setAttribute("title", "Title");
    expect(nameOf(input)).toBe("Name");
    label.remove();
    expect(nameOf(input)).toBe("Title");
    input.removeAttribute("title");
    expect(nameOf(input)).toBe("Placeholder");

    const textarea = add("textarea");
    textarea.setAttribute("placeholder", "Placeholder");
    textarea.setAttribute("title", "Title");
    expect(nameOf(textarea)).toBe("Title");
    textarea.removeAttribute("title");
    expect(nameOf(textarea)).toBe("Placeholder");

    const select = add("select");
    select.setAttribute("title", "Choice");
    expect(nameOf(select)).toBe("Choice");

    const output = add("output");
    addText(output, "Ignored");
    expect(nameOf(output)).toBe("");
    output.setAttribute("title", "Result");
    expect(nameOf(output)).toBe("Result");
  });

  it("computes the input button defaults", () => {
    const submit = add("input", { type: "submit" });
    expect(nameOf(submit)).toBe("Submit");
    submit.setAttribute("value", "Go");
    expect(nameOf(submit)).toBe("Go");
    const reset = add("input", { type: "reset" });
    expect(nameOf(reset)).toBe("Reset");
    const button = add("input", { type: "button" });
    expect(nameOf(button)).toBe("");
    button.setAttribute("value", "Press");
    expect(nameOf(button)).toBe("Press");
    const image = add("input", { type: "image" });
    expect(nameOf(image)).toBe("Submit");
    image.setAttribute("alt", "Search");
    expect(nameOf(image)).toBe("Search");
    image.removeAttribute("alt");
    image.setAttribute("value", "Go");
    expect(nameOf(image)).toBe("Go");
    image.setAttribute("title", "Title");
    expect(nameOf(image)).toBe("Go");
    image.removeAttribute("value");
    expect(nameOf(image)).toBe("Title");
  });

  it("names labels, headings, and sectioning elements", () => {
    const label = add("label");
    addText(label, "Text");
    expect(nameOf(label)).toBe("Text");

    const heading = add("h2");
    addText(heading, "Title");
    expect(nameOf(heading)).toBe("Title");

    const section = add("section");
    addText(section, "Ignored");
    expect(nameOf(section)).toBe("");
    section.setAttribute("title", "Section title");
    expect(nameOf(section)).toBe("Section title");

    const div = add("div");
    addText(div, "Ignored");
    expect(nameOf(div)).toBe("");
  });

  it("skips hidden subtree nodes but includes a hidden labelledby target", () => {
    const button = add("button");
    addText(button, "Visible ");
    const hidden = addChild(button, "span");
    hidden.setAttribute("hidden", "");
    addText(hidden, "Hidden");
    const ariaHidden = addChild(button, "span");
    ariaHidden.setAttribute("aria-hidden", "true");
    addText(ariaHidden, "Aria hidden");
    const styled = addChild(button, "span");
    styled.setAttribute("style", "display: none");
    addText(styled, "Styled");
    expect(nameOf(button)).toBe("Visible");

    const target = add("span", { id: "hidden-target" });
    target.setAttribute("hidden", "");
    addText(target, "Referenced");
    const referrer = add("div", { "aria-labelledby": "hidden-target" });
    expect(nameOf(referrer)).toBe("Referenced");
  });

  it("terminates cyclic labelledby", () => {
    const first = add("div", { id: "cycle-a", "aria-labelledby": "cycle-b" });
    add("div", { id: "cycle-b", "aria-labelledby": "cycle-a" });
    expect(nameOf(first)).toBe("");

    const self = add("div", { id: "self", "aria-labelledby": "self" });
    self.setAttribute("aria-label", "Fallback");
    expect(nameOf(self)).toBe("Fallback");
  });

  it("uses explicit ariaLabelledByElements and tracks updates", () => {
    const input = add("input");
    const first = add("span", { id: "name-one" });
    addText(first, "First");
    const second = add("span", { id: "name-two" });
    addText(second, "Second");
    input.ariaLabelledByElements = [first];
    expect(nameOf(input)).toBe("First");
    input.ariaLabelledByElements = [second, first];
    expect(nameOf(input)).toBe("Second First");
    input.ariaLabelledByElements = null;
    expect(nameOf(input)).toBe("");
  });

  it("ignores a labelledby reference outside the referrer's tree", () => {
    const host = add("div");
    const root = host.attachShadow({ mode: "open" });
    const inner = page.createElement("span");
    inner.setAttribute("id", "shadow-name");
    root.appendChild(inner);
    addText(inner, "Shadow");
    host.setAttribute("aria-labelledby", "shadow-name");
    expect(nameOf(host)).toBe("");
  });

  it("honors a custom visibility predicate", () => {
    const button = add("button");
    const skipped = addChild(button, "span");
    addText(skipped, "Skip");
    addText(button, "Keep");
    expect(nameOf(button, { isHidden: (element) => element === skipped })).toBe("Keep");
  });
});
