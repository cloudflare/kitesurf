// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The fake wasm DOM handle the form-control suites share, plus the wrapper factory that turns
// its node ids into shim wrappers the way production does.

import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  TEXT_NODE,
} from "../src/constants.js";
import type { DocumentImpl } from "../src/document.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import { InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import {
  CommentNode,
  GenericNode,
  TextNode,
  type NodeBase,
  type WrapperInfo,
} from "../src/node-base.js";
import { cache as wrapperCache } from "../src/registries.js";
import type { FakeNode } from "./fake-node.js";

// The CSS Color serializations of the exact colours the form tests sanitize: legacy colours as
// #rrggbb or rgba(), system colours resolved, modern ones in their own space.
const COLOR_SERIALIZATIONS: Readonly<Record<string, string>> = {
  red: "#ff0000",
  "#f00": "#ff0000",
  "#fff": "#ffffff",
  "rgb(1,2,3)": "#010203",
  "rgb(1 2 3 / 50%)": "#010203",
  "hsl(120 100% 50%)": "#00ff00",
  "rgba(0, 0, 0, 0.5)": "rgba(0, 0, 0, 0.5)",
  "color(display-p3 1 0 0)": "color(display-p3 1 0 0)",
  "color(srgb 1 0 0)": "color(srgb 1 0 0)",
  "lab(50 0 0)": "lab(50 0 0)",
  "oklch(0.7 0.1 200)": "oklch(0.7 0.1 200)",
  canvastext: "#000000",
  buttonface: "#efefef",
  transparent: "rgba(0, 0, 0, 0)",
  currentcolor: "#000000",
};

// The wasm DOM surface these tests touch: identities, child links, attributes, the ID lookup and,
// when selector matching is on, a tag/attribute selector subset. It mirrors blitz's HTML
// lowercasing and namespace reporting. The shim binds its attribute functions to the handle once
// per module, so a suite builds one instance and resets it per test.
export class FakeDom {
  nodes: FakeNode[] = [];
  special = new Set<number>();
  bodyId = -1;
  focusId = -1;
  private readonly selectorMatching: boolean;

  constructor(selectorMatching = false) {
    this.selectorMatching = selectorMatching;
    this.reset();
  }

  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
    this.special.clear();
    this.bodyId = -1;
    this.focusId = -1;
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
  getElementById(id: string): number {
    for (let i = 0; i < this.nodes.length; i++) {
      const node = this.nodes[i];
      if (!node) continue;
      const at = node.attributes.indexOf("id");
      if (at >= 0 && node.attributes[at + 1] === id) return i;
    }
    return -1;
  }
  shadowRootId(): number {
    return -1;
  }
  containingShadowRootId(): number {
    return -1;
  }
  assignedSlotOf(): number {
    return -1;
  }
  textContent(id: number): string {
    const node = this.nodes[id];
    if (!node) return "";
    if (node.nodeType === TEXT_NODE) return node.nodeValue;
    if (node.nodeType === COMMENT_NODE) return "";
    let out = "";
    for (const child of node.childIds) out += this.textContent(child);
    return out;
  }
  querySelector(selector: string): number {
    if (!this.selectorMatching) return selector === "body" ? this.bodyId : -1;
    const matches = this.querySelectorAll(selector);
    return matches.length > 0 ? matches[0] : -1;
  }
  querySelectorAll(selector: string): number[] {
    if (!this.selectorMatching) return [];
    return this.descendantsOf(0).filter((id) => matchesSelector(this.nodes[id], selector));
  }
  querySelectorAllInSubtree(rootId: number, selector: string): number[] {
    if (!this.selectorMatching) return [];
    return this.descendantsOf(rootId).filter((id) => matchesSelector(this.nodes[id], selector));
  }
  closestInTree(id: number, selector: string): number {
    if (!this.selectorMatching) return -1;
    for (let cur = id; cur >= 0; cur = this.nodes[cur]?.parent ?? -1) {
      if (matchesSelector(this.nodes[cur], selector)) return cur;
    }
    return -1;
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
        ns === "" || isHtml ? undefined : ns,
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
    if (!node) return true;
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
  insertBeforeNode(parent: number, child: number, ref: number): boolean {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return false;
    this.detach(child);
    const at = ref >= 0 ? parentNode.childIds.indexOf(ref) : -1;
    if (at < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(at, 0, child);
    childNode.parent = parent;
    return true;
  }
  removeNode(id: number): void {
    this.detach(id);
  }
  dropNode(id: number): boolean {
    this.detach(id);
    return true;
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
  insertedResourceDescendants(): number[] {
    return [];
  }
  canvasSerializeColor(css: string): string {
    return COLOR_SERIALIZATIONS[css.toLowerCase()] ?? "";
  }
  applyOps(json: string): number {
    const parsed: unknown = JSON.parse(json);
    if (!Array.isArray(parsed)) return 0;
    let applied = 0;
    for (const entry of parsed) {
      if (typeof entry !== "object" || entry === null) continue;
      if (Reflect.get(entry, "kind") !== "setNodeText") continue;
      const nodeId: unknown = Reflect.get(entry, "node");
      if (typeof nodeId !== "number") continue;
      const node = this.nodes[nodeId];
      if (!node) continue;
      const text: unknown = Reflect.get(entry, "text");
      node.nodeValue = text === null || text === undefined ? "" : String(text);
      applied += 1;
    }
    return applied;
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
  fastpathMarkSpecial(id: number): void {
    this.special.add(id);
  }
  setInputText(): boolean {
    return false;
  }
  setCheckboxChecked(): boolean {
    return false;
  }
  setInputSelection(): boolean {
    return false;
  }
  setSelectLabel(): boolean {
    return false;
  }
  setFocus(id: number): void {
    this.focusId = id;
  }
  clearFocus(): void {
    this.focusId = -1;
  }
  baseURL(): string {
    return "about:blank";
  }
  baseEpoch(): number {
    return 0;
  }
  documentBaseURL(): string {
    return "about:blank";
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

// A comma-separated list of `tag`, `[attr]` and `tag[attr=value]` selectors is all the form,
// label and radio-group code queries.
function matchesSelector(node: FakeNode | undefined, selector: string): boolean {
  if (!node || node.nodeType !== ELEMENT_NODE) return false;
  return selector.split(",").some((simple) => matchesSimple(node, simple.trim()));
}

function matchesSimple(node: FakeNode, selector: string): boolean {
  let rest = selector;
  const tag = /^[a-zA-Z][a-zA-Z0-9-]*/.exec(rest);
  if (tag) {
    if (node.localName.toLowerCase() !== tag[0].toLowerCase()) return false;
    rest = rest.slice(tag[0].length);
  }
  while (rest.length > 0) {
    const attribute =
      /^\[\s*([a-zA-Z_:][-a-zA-Z0-9_:.]*)\s*(?:=\s*(?:"([^"]*)"|'([^']*)'|([^\]\s]*)))?\s*\]/.exec(
        rest,
      );
    if (!attribute) return false;
    rest = rest.slice(attribute[0].length);
    const at = node.attributes.indexOf(attribute[1]);
    if (at < 0) return false;
    const expected = attribute[2] ?? attribute[3] ?? attribute[4];
    if (expected !== undefined && node.attributes[at + 1] !== expected) return false;
  }
  return true;
}

interface NodeFactoryOptions {
  // Production registers every live wrapper, and listener lookups read that registry only.
  registerWrappers?: boolean;
  markSpecialForeign?: boolean;
}

// One wrapper per node id, built from the class resolveElementClass picks for the node's tag and
// namespace, exactly as the shim does.
export function createNodeFactory(
  dom: FakeDom,
  getPage: () => DocumentImpl,
  getWrappers: () => Map<number, NodeBase>,
  opts: NodeFactoryOptions = {},
): (id: number) => NodeBase | null {
  return (id) => {
    if (id < 0) return null;
    const page = getPage();
    if (id === 0) {
      if (opts.registerWrappers) wrapperCache.set(0, page);
      return page;
    }
    const wrappers = getWrappers();
    const cached = wrappers.get(id);
    if (cached) return cached;
    const info = dom.nodeIdentity(id);
    if (!info) return null;
    let node: NodeBase;
    if (info.nodeType === ELEMENT_NODE) {
      const elemNs = declaredElementNamespace(id, info);
      const Cls = resolveElementClass(info.localName, elemNs);
      node = new Cls(id, info, InternalElementCtorToken);
      if (opts.markSpecialForeign && elemNs !== HTML_NS) dom.fastpathMarkSpecial(id);
    } else if (info.nodeType === TEXT_NODE) {
      node = new TextNode(id, info);
    } else if (info.nodeType === COMMENT_NODE) {
      node = new CommentNode(id, info);
    } else {
      node = new GenericNode(id, info);
    }
    wrappers.set(id, node);
    if (opts.registerWrappers) wrapperCache.set(id, node);
    return node;
  };
}
