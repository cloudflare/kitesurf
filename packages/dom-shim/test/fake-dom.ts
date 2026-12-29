// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  TEXT_NODE,
} from "../src/constants.js";

interface FakeNode {
  nodeType: number;
  nodeName: string;
  localName: string;
  nodeValue: string;
  attributes: string[];
  is?: string;
  parent: number;
  children: number[];
}

// Every document starts with #document, <html> and <body>; the ids of the nodes in the markup
// follow in tree order.
export const BODY_ID = 2;
export const FIRST_ID = 3;

// What the fake core knows of CSS, with the bits of the rules that have a name. A value with a "["
// is invalid, and what shorthands do is for the tests of the core.
const STYLE_NAMES: Record<string, number> = {
  color: 1,
  float: 1,
  height: 1,
  left: 1,
  "margin-top": 3,
  size: 2,
  src: 4,
  top: 1,
  transform: 1,
  "-webkit-transform": 1,
  width: 1,
};
const IMPORTANT = /\s*!important$/;
type Declarations = Map<string, { value: string; important: boolean }>;

const isValidDeclaration = (name: string, value: string): boolean =>
  (name.startsWith("--") || (STYLE_NAMES[name] & 1) === 1) && value !== "" && !value.includes("[");

function parseDeclarations(cssText: string): Declarations {
  const found: Declarations = new Map();
  for (const declaration of cssText.split(";")) {
    const colon = declaration.indexOf(":");
    const name = declaration.slice(0, colon).trim();
    const text = declaration.slice(colon + 1).trim();
    const important = IMPORTANT.test(text);
    const value = text.replace(IMPORTANT, "");
    if (colon > 0 && isValidDeclaration(name, value)) found.set(name, { value, important });
  }
  return found;
}

const serializeDeclarations = (declarations: Declarations): string =>
  Array.from(
    declarations,
    ([name, { value, important }]) => `${name}: ${value}${important ? " !important" : ""};`,
  ).join(" ");

// A wasm DOM of well-formed tags and text, which drops a leading doctype. Like the core, each
// document counts its ids from zero, so nodes of two documents have equal ids.
export class FakeDom {
  static live = 0;
  nodes: FakeNode[] = [];
  shadowRoots = new Map<number, number>();
  droppedNodes = new Set<number>();
  freed = false;
  constructor(html = "") {
    FakeDom.live++;
    this.add(DOCUMENT_NODE, "#document");
    this.appendChildNode(0, this.createElement("html"));
    this.appendChildNode(1, this.createElement("body"));
    this.parse(html.replace(/^<!doctype[^>]*>/, ""), BODY_ID);
  }
  private parse(html: string, root: number): void {
    let parent = root;
    for (const [, close, name, text] of html.matchAll(/<(\/?)([a-z][a-z0-9-]*)>|([^<]+)/g)) {
      if (close) {
        parent = this.parentId(parent);
        continue;
      }
      const id = name ? this.createElement(name) : this.createTextNode(text);
      this.appendChildNode(parent, id);
      if (name) parent = id;
    }
  }
  private add(nodeType: number, nodeName: string, localName = "", nodeValue = ""): number {
    const node = { nodeType, nodeName, localName, nodeValue, attributes: [], parent: -1 };
    return this.nodes.push({ ...node, children: [] }) - 1;
  }
  private detach(id: number): void {
    const node = this.nodes[id];
    if (node.parent < 0) return;
    const parent = this.nodes[node.parent];
    parent.children = parent.children.filter((child) => child !== id);
    node.parent = -1;
  }
  free(): void {
    if (!this.freed) FakeDom.live--;
    this.freed = true;
  }
  documentNodeId(): number {
    return 0;
  }
  baseEpoch(): number {
    return 0;
  }
  templateContents(): undefined {
    return undefined;
  }
  setTemplateContents(_templateId: number, _contentsId: number): boolean {
    return true;
  }
  startupScan(): { namedIds: string; shadowTemplates: number[] } {
    return { namedIds: "", shadowTemplates: [] };
  }
  nodeInfo(id: number): (Omit<FakeNode, "parent" | "children"> & { namespaceURI: string }) | null {
    const node = this.nodes[id];
    if (!node || this.droppedNodes.has(id)) return null;
    const { nodeType, nodeName, localName, nodeValue, attributes } = node;
    const namespaceURI = nodeType === ELEMENT_NODE ? HTML_NS : "";
    return { nodeType, nodeName, localName, nodeValue, attributes, namespaceURI };
  }
  nodeIdentity(id: number): ReturnType<FakeDom["nodeInfo"]> {
    return this.nodeInfo(id);
  }
  attributeList(id: number): { attributes: string[]; attributeNamespaces: string[] } {
    const attributes = this.droppedNodes.has(id) ? [] : (this.nodes[id]?.attributes.slice() ?? []);
    return { attributes, attributeNamespaces: [] };
  }
  setAttribute(id: number, name: string, value: string): boolean {
    const at = this.attributeIndex(id, name);
    if (at >= 0) {
      this.nodes[id].attributes[at + 1] = value;
      return true;
    }
    return this.nodes[id].attributes.push(name, value) > 0;
  }
  setNodeText(id: number, text: string): boolean {
    this.nodes[id].nodeValue = text;
    return true;
  }
  setSelectLabel(_id: number, _text: string | null): boolean {
    return true;
  }
  getElementById(id: string): number {
    if (id === "") return -1;
    return (
      this.descendantsOf(0).find((nodeId) => {
        if (this.nodes[nodeId].nodeType !== ELEMENT_NODE) return false;
        const at = this.attributeIndex(nodeId, "id");
        return at >= 0 && this.nodes[nodeId].attributes[at + 1] === id;
      }) ?? -1
    );
  }
  private attributeIndex(id: number, name: string): number {
    return this.nodes[id].attributes.findIndex((entry, i) => i % 2 === 0 && entry === name);
  }
  removeAttribute(id: number, name: string): boolean {
    const at = this.attributeIndex(id, name);
    if (at >= 0) this.nodes[id].attributes.splice(at, 2);
    return at >= 0;
  }
  styleNameKinds(name: string): number {
    return STYLE_NAMES[name] ?? 0;
  }
  private declarations(id: number): Declarations {
    const at = this.attributeIndex(id, "style");
    return parseDeclarations(at < 0 ? "" : this.nodes[id].attributes[at + 1]);
  }
  private storeDeclarations(id: number, declarations: Declarations): boolean {
    const text = serializeDeclarations(declarations);
    const at = this.attributeIndex(id, "style");
    if (at < 0) this.nodes[id].attributes.push("style", text);
    else this.nodes[id].attributes[at + 1] = text;
    return true;
  }
  inlineStyleText(id: number): string {
    return serializeDeclarations(this.declarations(id));
  }
  inlineStyleLength(id: number): number {
    return this.declarations(id).size;
  }
  inlineStyleItem(id: number, index: number): string {
    return Array.from(this.declarations(id).keys())[index] ?? "";
  }
  inlineStyleValue(id: number, name: string): string {
    return this.declarations(id).get(name)?.value ?? "";
  }
  inlineStyleIsImportant(id: number, name: string): boolean {
    return this.declarations(id).get(name)?.important ?? false;
  }
  setInlineStyleProperty(id: number, name: string, value: string, important: boolean): boolean {
    const declarations = this.declarations(id);
    const old = declarations.get(name);
    const isSame = old?.value === value && old.important === important;
    if (isSame || !isValidDeclaration(name, value)) return false;
    declarations.set(name, { value, important });
    return this.storeDeclarations(id, declarations);
  }
  removeInlineStyleProperty(id: number, name: string): string | undefined {
    const declarations = this.declarations(id);
    const old = declarations.get(name);
    if (!old) return undefined;
    declarations.delete(name);
    this.storeDeclarations(id, declarations);
    return old.value;
  }
  setInlineStyleText(id: number, text: string): boolean {
    return this.storeDeclarations(id, parseDeclarations(text));
  }
  textContent(id: number): string {
    const node = this.nodes[id];
    return node.nodeValue + node.children.map((child) => this.textContent(child)).join("");
  }
  parentId(id: number): number {
    return this.droppedNodes.has(id) ? -1 : (this.nodes[id]?.parent ?? -1);
  }
  childIds(id: number): number[] {
    return this.droppedNodes.has(id) ? [] : (this.nodes[id]?.children.slice() ?? []);
  }
  elementChildIds(id: number): number[] {
    return this.childIds(id).filter((child) => this.nodes[child].nodeType === ELEMENT_NODE);
  }
  firstElementChildId(id: number): number {
    return (
      this.nodes[id]?.children.find((child) => this.nodes[child].nodeType === ELEMENT_NODE) ?? -1
    );
  }
  childCount(id: number): number {
    return this.childIds(id).length;
  }
  childIdAt(id: number, index: number): number {
    return this.childIds(id)[index] ?? -1;
  }
  lastChildId(id: number): number {
    return this.nodes[id]?.children.at(-1) ?? -1;
  }
  childElementCount(id: number): number {
    return this.elementChildIds(id).length;
  }
  elementChildIdAt(id: number, index: number): number {
    return this.elementChildIds(id)[index] ?? -1;
  }
  childIndex(id: number): number {
    return this.nodes[this.parentId(id)]?.children.indexOf(id) ?? -1;
  }
  adjacentSiblingId(id: number, forward: boolean): number {
    const index = this.childIndex(id);
    if (index < 0) return -1;
    return this.nodes[this.parentId(id)].children[index + (forward ? 1 : -1)] ?? -1;
  }
  adjacentElementSiblingId(id: number, forward: boolean): number {
    const kids = this.nodes[this.parentId(id)]?.children ?? [];
    const index = kids.indexOf(id);
    if (index < 0) return -1;
    for (let i = index + (forward ? 1 : -1); i >= 0 && i < kids.length; i += forward ? 1 : -1) {
      if (this.nodes[kids[i]].nodeType === ELEMENT_NODE) return kids[i];
    }
    return -1;
  }
  isInclusiveAncestor(ancestor: number, id: number): boolean {
    let current = id;
    while (current >= 0 && current !== ancestor) current = this.parentId(current);
    return current >= 0;
  }
  descendantsOf(id: number): number[] {
    if (this.droppedNodes.has(id)) return [];
    const found: number[] = [];
    const pending = [...this.childIds(id)].reverse();
    for (let next = pending.pop(); next !== undefined; next = pending.pop()) {
      found.push(next);
      if (!this.droppedNodes.has(next)) pending.push(...[...this.childIds(next)].reverse());
    }
    return found;
  }
  private withShadowTrees(id: number): number[] {
    const below = this.childIds(id);
    const shadow = this.shadowRoots.get(id);
    if (shadow !== undefined) below.unshift(shadow);
    return [id, ...below.flatMap((child) => this.withShadowTrees(child))];
  }
  customElementCandidates(root: number, includeRoot: boolean, name: string, is: string): number[] {
    return this.withShadowTrees(root).filter((id) => {
      if (!includeRoot && id === root) return false;
      const { localName } = this.nodes[id];
      const value = this.isValue(id);
      if (name === "") return localName.includes("-") || (is === "*" && value !== undefined);
      return localName === name && (is === "" || value === is);
    });
  }
  setIsValue(id: number, is: string): boolean {
    this.nodes[id].is = is;
    return true;
  }
  isValue(id: number): string | undefined {
    const at = this.attributeIndex(id, "is");
    return this.nodes[id].is ?? (at >= 0 ? this.nodes[id].attributes[at + 1] : undefined);
  }
  attachShadow(host: number): number {
    const root = this.add(DOCUMENT_FRAGMENT_NODE, "#document-fragment");
    this.nodes[root].parent = host;
    this.shadowRoots.set(host, root);
    return root;
  }
  shadowRootsIn(root: number): number[] {
    return this.withShadowTrees(root).filter((id) => this.shadowHostId(id) >= 0);
  }
  shadowRootId(host: number): number {
    return this.shadowRoots.get(host) ?? -1;
  }
  shadowHostId(root: number): number {
    const host = this.parentId(root);
    return this.shadowRoots.get(host) === root ? host : -1;
  }
  containingShadowRootId(id: number): number {
    let root = this.parentId(id);
    while (root >= 0 && this.shadowHostId(root) < 0) root = this.parentId(root);
    return root;
  }
  affectedShadowRootId(id: number): number {
    if (this.shadowHostId(id) >= 0) return id;
    const own = this.shadowRootId(id);
    if (own >= 0) return own;
    let root = this.parentId(id);
    while (root >= 0 && this.shadowHostId(root) < 0) root = this.parentId(root);
    return root;
  }
  // The bits of the core: 1 for an element with an id, and 2 for one that loads or runs something
  // or has to hear that it left.
  subtreeContent(root: number, ifConnected: boolean): number {
    const isListed = !ifConnected || this.isInclusiveAncestor(0, root);
    let content = 0;
    for (const id of isListed ? this.withShadowTrees(root) : [root]) {
      if (isListed && this.attributeIndex(id, "id") >= 0) content |= 1;
      if (/^(?:iframe|script|link|track)$/.test(this.nodes[id].localName)) content |= 2;
    }
    return content;
  }
  applyOps(json: string): number {
    const ops: Array<{ node: number; html: string }> = JSON.parse(json);
    for (const { node, html } of ops) {
      for (const child of this.childIds(node)) this.detach(child);
      this.parse(html, node);
    }
    return ops.length;
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  // Simple selectors: optional tag, .class tokens, and [attr] or [attr="value"].
  querySelectorAllInSubtree(root: number, selector: string): number[] {
    const selectors = selector
      .split(",")
      .map((part) => part.trim())
      .filter(Boolean);
    const matches = (id: number, part: string): boolean => {
      const node = this.nodes[id];
      if (node.nodeType !== ELEMENT_NODE) return false;
      let rest = part;
      const tag = /^[a-zA-Z][a-zA-Z0-9-]*|^\*/.exec(rest);
      if (tag) {
        if (tag[0] !== "*" && node.localName !== tag[0].toLowerCase()) return false;
        rest = rest.slice(tag[0].length);
      }
      while (rest.length > 0) {
        if (rest.startsWith(".")) {
          const cls = /^\.([a-zA-Z0-9_-]+)/.exec(rest);
          if (!cls) return false;
          const at = this.attributeIndex(id, "class");
          const classes = at < 0 ? [] : this.nodes[id].attributes[at + 1].split(/[\t\n\f\r ]+/);
          if (!classes.includes(cls[1])) return false;
          rest = rest.slice(cls[0].length);
        } else if (rest.startsWith("[")) {
          const attr = /^\[([a-zA-Z0-9_:-]+)(?:="([^"]*)")?\]/.exec(rest);
          if (!attr) return false;
          const at = this.attributeIndex(id, attr[1].toLowerCase());
          if (at < 0) return false;
          if (attr[2] !== undefined && this.nodes[id].attributes[at + 1] !== attr[2]) return false;
          rest = rest.slice(attr[0].length);
        } else {
          return false;
        }
      }
      return true;
    };
    return this.descendantsOf(root).filter((id) => selectors.some((part) => matches(id, part)));
  }
  querySelectorInSubtree(root: number, name: string): number {
    return this.querySelectorAllInSubtree(root, name)[0] ?? -1;
  }
  querySelectorAll(name: string): number[] {
    return this.querySelectorAllInSubtree(0, name);
  }
  querySelector(name: string): number {
    return this.querySelectorInSubtree(0, name);
  }
  deepCloneNode(id: number): number {
    const node = this.nodes[id];
    const copy = this.nodes.push({ ...node, parent: -1, children: [] }) - 1;
    this.nodes[copy].attributes = node.attributes.slice();
    for (const child of node.children) this.appendChildNode(copy, this.deepCloneNode(child));
    return copy;
  }
  cloneSubtree(id: number): number {
    const source = this.nodes[id];
    if (!source || (source.nodeType === DOCUMENT_FRAGMENT_NODE && this.shadowHostId(id) >= 0)) {
      return 0;
    }
    const copy = this.deepCloneNode(id);
    let flags = source.children.length > 0 ? 1 : 0;
    const scan = (nodeId: number): void => {
      const node = this.nodes[nodeId];
      if (node.nodeType === COMMENT_NODE) flags |= 2;
      else if (node.nodeType === ELEMENT_NODE) {
        const local = node.localName.toLowerCase();
        if (local === "template") flags |= 16;
        else if (local === "script") flags |= 4;
        else if (local === "input" || local === "textarea") flags |= 8;
      }
      for (const child of node.children) scan(child);
    };
    scan(copy);
    return copy * 256 + flags;
  }
  setCommentData(id: number, text: string): boolean {
    const node = this.nodes[id];
    if (!node || node.nodeType !== COMMENT_NODE) return false;
    node.nodeValue = text;
    return true;
  }
  createElementNS(_ns: string, name: string): number {
    const colon = name.indexOf(":");
    const local = colon >= 0 ? name.slice(colon + 1) : name;
    return this.add(ELEMENT_NODE, name, local);
  }
  createElement(name: string): number {
    return this.add(ELEMENT_NODE, name.toUpperCase(), name);
  }
  createTextNode(text: string): number {
    return this.add(TEXT_NODE, "#text", "", text);
  }
  createComment(text: string): number {
    return this.add(COMMENT_NODE, "#comment", "", text);
  }
  appendChildNode(parent: number, child: number): boolean {
    return this.insertBeforeNode(parent, child, 0);
  }
  insertBeforeNode(parent: number, child: number, reference: number): boolean {
    if (!this.nodes[parent] || !this.nodes[child]) return false;
    this.detach(child);
    const { children } = this.nodes[parent];
    children.splice(reference === 0 ? children.length : children.indexOf(reference), 0, child);
    this.nodes[child].parent = parent;
    return true;
  }
  replaceChildNode(child: number, old: number): boolean {
    if (child === old) return true;
    this.insertBeforeNode(this.parentId(old), child, old);
    this.detach(old);
    return true;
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
      if (
        parentNode.nodeType !== ELEMENT_NODE &&
        parentNode.nodeType !== DOCUMENT_NODE &&
        this.shadowHostId(parentId) < 0
      ) {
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
    if (childNode.nodeType === DOCUMENT_NODE || this.shadowHostId(child) >= 0) return -1;
    const isLeaf = childNode.children.length === 0 && this.shadowRootId(child) < 0;
    const isSelf = child === old;
    if (parent === child || (!isLeaf && this.isInclusiveAncestor(child, parent))) return -1;
    const oldContent = wantOldContent ? this.subtreeContent(old, false) : 0;
    if (!isSelf && wantOldContent && (oldContent & 2) !== 0) return -1;
    const oldParent = childNode.parent;
    const wasMoved = oldParent >= 0;
    const inDetachedParent =
      checkDetached && oldParent >= 0 && !this.isInclusiveAncestor(0, oldParent);
    const oldInDetachedParent = !isSelf && checkDetached && !this.isInclusiveAncestor(0, parent);
    if (!isSelf) {
      this.insertBeforeNode(parent, child, old);
      this.detach(old);
    }
    const newContent = wantNewContent ? this.subtreeContent(child, !wasMoved) : 0;
    let flags = newContent;
    if (wasMoved) flags |= 4;
    if (inDetachedParent) flags |= 8;
    if (!isSelf && (oldContent & 1) !== 0) flags |= 16;
    if (oldInDetachedParent) flags |= 32;
    const oldParentField =
      oldParent < 0 || (oldParent === parent && parentId < 0) ? 0 : oldParent + 1;
    return oldParentField * 64 + flags;
  }
  removeNode(id: number): boolean {
    if (!this.nodes[id]) return false;
    this.detach(id);
    return true;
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
      this.shadowHostId(parent) < 0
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
    const { children } = parentNode;
    if (effectiveReference < 0) children.push(child);
    else children.splice(children.indexOf(effectiveReference), 0, child);
    childNode.parent = parent;
    const content = wantContent ? this.subtreeContent(child, !wasMoved) : 0;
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
    const content = wantContent ? this.subtreeContent(child, false) : 0;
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
    if (
      parentNode.nodeType !== ELEMENT_NODE &&
      parentNode.nodeType !== DOCUMENT_NODE &&
      this.shadowHostId(parent) < 0
    ) {
      return [];
    }
    if (forbidIframes && this.nodes.some((node) => node.localName.toLowerCase() === "iframe")) {
      return [];
    }
    const descendants = this.descendantsOf(parent);
    const hasNames = wantNames && descendants.some((id) => this.attributeIndex(id, "id") >= 0);
    const inDetachedParent = checkDetached && !this.isInclusiveAncestor(0, parent);
    const detached = parentNode.children.slice();
    for (const child of detached) this.detach(child);
    const flags = (hasNames ? 1 : 0) | (inDetachedParent ? 8 : 0);
    return [flags, ...detached];
  }
  dropNode(id: number): boolean {
    return this.removeNode(id);
  }
  private isDetachedRoot(id: number): boolean {
    if (id === 0 || !this.nodes[id] || this.droppedNodes.has(id)) return false;
    if (this.nodes[id].parent >= 0) return false;
    for (const shadow of this.shadowRoots.values()) if (shadow === id) return false;
    return true;
  }
  private pushSubtreeChildren(id: number, stack: number[]): void {
    for (const child of this.childIds(id)) stack.push(child);
    const shadow = this.shadowRoots.get(id);
    if (shadow !== undefined) stack.push(shadow);
  }
  private hasUnprefixedId(id: number): boolean {
    const at = this.attributeIndex(id, "id");
    return at >= 0 && this.nodes[id].attributes[at + 1] !== "";
  }
  reclaimCandidates(roots: Uint32Array, maxIds: number): Uint32Array {
    const out = [0];
    if (roots.length === 0) return Uint32Array.from(out);
    const flagGone = 1 << 29;
    const flagHasNames = 1 << 30;
    const flagOverflow = 0x8000_0000;
    const maxVisit = 16_384;
    let emitted = 0;
    let visited = 0;
    let processed = 0;
    for (let index = 0; index < roots.length; index++) {
      if (index > 0 && (emitted >= maxIds || visited >= maxVisit)) break;
      const extRoot = roots[index];
      if (!this.isDetachedRoot(extRoot)) {
        out.push(extRoot, flagGone);
        processed++;
        continue;
      }
      const stack = [extRoot];
      const rootIds: number[] = [];
      let hasNames = false;
      let overflowed = false;
      let rootVisited = 0;
      while (stack.length > 0) {
        const id = stack.pop()!;
        rootVisited++;
        if (this.hasUnprefixedId(id)) hasNames = true;
        if (rootIds.length >= maxIds) {
          overflowed = true;
          break;
        }
        rootIds.push(id);
        this.pushSubtreeChildren(id, stack);
      }
      if (overflowed) {
        if (index > 0) break;
        out.push(extRoot, flagOverflow);
        processed++;
        break;
      }
      if (index > 0 && emitted + rootIds.length > maxIds) break;
      let meta = rootIds.length;
      if (hasNames) meta |= flagHasNames;
      out.push(extRoot, meta, ...rootIds);
      emitted += rootIds.length;
      visited += rootVisited;
      processed++;
    }
    out[0] = processed;
    return Uint32Array.from(out);
  }
  dropDetachedRoots(roots: Uint32Array): Uint32Array {
    const seen = new Set<number>();
    const resolved: number[] = [];
    for (const ext of roots) {
      if (this.nodes[ext] && !this.droppedNodes.has(ext) && !seen.has(ext)) {
        seen.add(ext);
        resolved.push(ext);
      }
    }
    const dropped: number[] = [];
    for (const root of resolved) {
      if (!this.isDetachedRoot(root)) continue;
      const stack = [root];
      while (stack.length > 0) {
        const id = stack.pop()!;
        this.pushSubtreeChildren(id, stack);
        this.droppedNodes.add(id);
        this.pendingDroppedCleanup(id);
      }
      dropped.push(root);
    }
    return Uint32Array.from(dropped);
  }
  private pendingDroppedCleanup(id: number): void {
    this.shadowRoots.delete(id);
  }
}
