// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements DOM collections, scoped query results, and the CSSOM wrappers used by the shim.

import type * as Idl from "./idl/types.generated.js";
import { markPageProxy } from "./page-proxy-hooks.js";
import {
  CSSStyleDeclarationCls,
  EditableStyle,
  IN_FONT_FACE_RULE,
  IN_PAGE_RULE,
  IN_STYLE_RULE,
  type StyleDeclaration,
} from "./style-declaration.js";
import {
  ksGlobal,
  dom,
  pageUrl,
  liveDocument,
  windowObj,
  hitTestViaPaint,
  hitTestElementsViaPaint,
  elementFor,
  elementDocument,
  setCollectionsClasses,
  shadowRootModes,
  shadowRootOptions,
  DOCUMENT_ID,
  getExternalSheetRules,
  opts,
  parseCounterStyleRule,
  createElementInternal,
  createDocumentFragmentInternal,
  type RuleStyleDeclarationStore,
  nodeFor,
  isElementNode,
  type CollectionSeqKind,
} from "./state.js";
import { recordOp } from "./record.js";
import {
  cache,
  elemNs,
  elementOwnerIsHtml,
  hasParsedHandle,
  fragmentIds,
  nodeListSources,
  type NodeListSource,
  pinnedChildren,
  pinnedNodeLists,
  sheetCache,
  hasLiveWrapper,
  nodeOwnerDoc,
  registerFinalizationHeld,
  type NodeOwnerDocument,
  classListCache,
  relListCache,
  htmlForCache,
  sandboxCache,
  sizesCache,
  weakMapLookup,
  weakMapStore,
} from "./registries.js";
import { getInternalState, getInternals } from "./internal-state.js";
import { ATTRIBUTE_NODE, ELEMENT_NODE, DOCUMENT_FRAGMENT_NODE, HTML_NS } from "./constants.js";
import {
  asciiLowercase,
  cssPropCamelToKebab,
  cssPropToCamel,
  parseCssTextInto,
  serializeStyleData,
  cssEscape,
  cssString,
} from "./util/strings.js";
import { bumpMutationSeq, collectionSeq, exposedNamesSeq } from "./mutations/seq.js";
import {
  hasChildListObserver,
  queueEngineMicrotask,
  recordAttributeMutation,
} from "./mutations/observer.js";
import { scrollOffset } from "./layout/scroll.js";
import { cheapHit, layoutMode } from "./layout/cheap.js";
import {
  Element,
  getHTMLOf,
  HTMLInputElement,
  selectOptionAt,
  setHTMLUnsafeOn,
} from "./element/index.js";
import type {
  HTMLOptGroupElement,
  HTMLOptionElement,
  HTMLSelectElement,
} from "./element/forms/select.js";
import type { HTMLElement } from "./element/html-element.js";
import type { NodeBase, WrapperInfo } from "./node-base.js";
import type { ParsedElement } from "./parser.js";
import {
  cloneSubtreeNode,
  cloneWrapper,
  dropUnwrappedSubtrees,
  stampOwnerDocument,
} from "./node-base.js";
import { makeStylePropertyMap } from "./css-typed-om.js";

// Captured once so a page that replaces Object.create/Object.assign cannot change how the
// Proxy handlers below are built.
const objCreate = Object.create;
const objAssign = Object.assign;

function ksState() {
  return getInternalState();
}

type AttrOwnNodeMembers =
  | "nodeValue"
  | "textContent"
  | "nodeName"
  | "nodeType"
  | "baseURI"
  | "isSameNode"
  | "isEqualNode"
  | "cloneNode";
interface AttrCls extends Omit<Idl.Node, AttrOwnNodeMembers> {}
class AttrCls implements Idl.Attr {
  declare _value: string;
  declare _name: string;
  declare _namespaceURI: string | null;
  declare _prefix: string | null;
  declare _localName: string;
  declare _nodeValue: string;
  declare _textContent: string;
  declare _ownerElement: Element | null;
  get value() {
    return this._value;
  }
  set value(v) {
    const next = v == null ? "" : String(v);
    const oldValue = this._value;
    this._value = next;
    this._nodeValue = next;
    this._textContent = next;
    const owner = this._ownerElement;
    if (owner && typeof owner.setAttribute === "function") {
      recordOp({
        kind: "setAttribute",
        node: owner._id,
        name: this._name,
        value: next,
      });
      recordAttributeMutation(owner._id, this._name, this._namespaceURI || null, oldValue);
    }
  }
  get nodeValue() {
    return this._nodeValue;
  }
  set nodeValue(v) {
    this.value = v;
  }
  get textContent() {
    return this._textContent;
  }
  set textContent(v) {
    this.value = v;
  }
  get name() {
    return this._name;
  }
  get nodeName() {
    return this._name;
  }
  get namespaceURI() {
    return this._namespaceURI;
  }
  get prefix() {
    return this._prefix;
  }
  get localName() {
    return this._localName;
  }
  get specified() {
    return true;
  }
  get ownerElement() {
    return this._ownerElement;
  }
  get nodeType() {
    return 2;
  }
  isSameNode(other: Idl.Node | null) {
    if (!other) return false;
    return this === other;
  }
  isEqualNode(other: Idl.Node | null) {
    if (!other || other.nodeType !== ATTRIBUTE_NODE) return false;
    // Any ATTRIBUTE_NODE object compares by these slots, as an Attr does.
    const o = other as Partial<Pick<AttrCls, "_namespaceURI" | "_localName" | "_value">>;
    return (
      this._namespaceURI === o._namespaceURI &&
      this._localName === o._localName &&
      this._value === o._value
    );
  }
  get baseURI(): string {
    const owner = this._ownerElement;
    if (owner && typeof owner.baseURI === "string") return owner.baseURI;
    try {
      if (windowObj && windowObj.document) {
        const u = windowObj.document.baseURI;
        if (typeof u === "string") return u;
      }
    } catch {}
    // Attrs exist only once buildDocument has built the window, so this
    // is unreachable from page code; it answers what the document would.
    return pageUrl;
  }
  get ownerDocument(): NodeOwnerDocument | null {
    const owner = this._ownerElement;
    if (owner) return owner.ownerDocument;
    return nodeOwnerDoc.get(this) ?? liveDocument();
  }
  cloneNode(_deep?: boolean): AttrCls {
    const a: AttrCls = Object.create(AttrCls.prototype);
    a._name = this._name;
    a._value = this._value;
    a._nodeValue = this._nodeValue;
    a._textContent = this._textContent;
    a._namespaceURI = this._namespaceURI;
    a._prefix = this._prefix;
    a._localName = this._localName;
    a._ownerElement = null;
    stampOwnerDocument(a, this.ownerDocument);
    return a;
  }
  lookupNamespaceURI(prefix: string | null) {
    const owner = this._ownerElement;
    if (!owner) return null;
    return owner.lookupNamespaceURI(prefix);
  }
  lookupPrefix(namespace: string | null) {
    const owner = this._ownerElement;
    if (!owner) return null;
    return owner.lookupPrefix(namespace);
  }
  isDefaultNamespace(namespace: string | null) {
    const ns = namespace === "" ? null : namespace;
    return this.lookupNamespaceURI(null) === ns;
  }
}

// ----- NodeList -----------------------------------------------------------
// Live per-wrapper list; the proxy reflects current tree state. WPT checks
// Array.prototype method identity, and internal callers use aliases like findIndex.
// T is the item type: NodeBase for the shim's own lists, Element for selector matches.
class NodeListCls<T extends Idl.Node = Idl.Node> implements Idl.NodeList {
  readonly [index: number]: T;
  declare readonly length: number;
  declare [Symbol.iterator]: () => ArrayIterator<T>;
  declare keys: T[]["keys"];
  declare values: T[]["values"];
  declare entries: T[]["entries"];
  declare forEach: T[]["forEach"];
  declare findIndex: T[]["findIndex"];
  declare find: T[]["find"];
  declare indexOf: T[]["indexOf"];
  declare includes: T[]["includes"];
  declare map: T[]["map"];
  declare filter: T[]["filter"];
  declare slice: T[]["slice"];
  declare some: T[]["some"];
  declare every: T[]["every"];
  declare reduce: T[]["reduce"];
  declare concat: T[]["concat"];
  item(index: number): Idl.Node | null {
    const src = nodeListSources.get(this);
    if (!src) return null;
    const idx = Number(index) >>> 0;
    return src.itemAt ? (src.itemAt(idx) ?? null) : (src.items()[idx] ?? null);
  }
}
NodeListCls.prototype[Symbol.iterator] = Array.prototype[Symbol.iterator];
NodeListCls.prototype.keys = Array.prototype.keys;
NodeListCls.prototype.values = Array.prototype.values;
NodeListCls.prototype.entries = Array.prototype.entries;
NodeListCls.prototype.forEach = Array.prototype.forEach;
NodeListCls.prototype.findIndex = Array.prototype.findIndex;
NodeListCls.prototype.find = Array.prototype.find;
NodeListCls.prototype.indexOf = Array.prototype.indexOf;
NodeListCls.prototype.includes = Array.prototype.includes;
NodeListCls.prototype.map = Array.prototype.map;
NodeListCls.prototype.filter = Array.prototype.filter;
NodeListCls.prototype.slice = Array.prototype.slice;
NodeListCls.prototype.some = Array.prototype.some;
NodeListCls.prototype.every = Array.prototype.every;
NodeListCls.prototype.reduce = Array.prototype.reduce;
NodeListCls.prototype.concat = Array.prototype.concat;

// No array has this index or a greater one. Wasm would take a greater one modulo 2^32 and answer
// with some other child.
const MAX_ARRAY_LENGTH = 4294967295;

// Wasm just named the child, so a wrapper of that id is still the right one. nodeFor would ask for
// the parent again to make sure.
function childFor(id: number): NodeBase | undefined {
  return id < 0 ? undefined : (cache.get(id) ?? nodeFor(id) ?? undefined);
}

const ownHas = (obj: object, prop: PropertyKey): boolean =>
  Object.prototype.hasOwnProperty.call(obj, prop);

function indexOfKey(prop: PropertyKey): number {
  if (typeof prop !== "string") return -1;
  const len = prop.length;
  if (len === 0) return -1;
  let value = 0;
  for (let i = 0; i < len; i++) {
    const digit = prop.charCodeAt(i) - 48;
    if (digit < 0 || digit > 9) return -1;
    value = value * 10 + digit;
  }
  return value;
}

// A property key naming an array index. Live collections report these as read-only elements.
function isIndexKey(prop: PropertyKey): prop is string {
  return indexOfKey(prop) >= 0;
}

// A live collection property: read-only and configurable, re-reported on every read.
// Indexes enumerate; `length` and named properties do not.
function indexDescriptor(value: unknown): PropertyDescriptor {
  return { value, writable: false, enumerable: true, configurable: true };
}
function hiddenDescriptor(value: unknown): PropertyDescriptor {
  return { value, writable: false, enumerable: false, configurable: true };
}

// A loop that inserts and reads in turn would list all children again after every insertion. The
// first reads after a change therefore ask the tree, and only a loop over the children lists them.
const MAX_TREE_READS = 4;
interface TreeReads {
  treeReadsSeq: number;
  treeReads: number;
}
function takeTreeRead(reads: TreeReads, seq: number): boolean {
  if (reads.treeReadsSeq !== seq) {
    reads.treeReadsSeq = seq;
    reads.treeReads = 0;
  }
  return reads.treeReads++ < MAX_TREE_READS;
}

function pinNodeList(owner: object, proxy: NodeListCls): void {
  let set = pinnedNodeLists.get(owner);
  if (!set) {
    set = new Set();
    pinnedNodeLists.set(owner, set);
  }
  set.add(proxy as NodeListCls<NodeBase>);
}

// What a live NodeList lists, and the traps of its proxy. Frameworks read `childNodes` of every
// element, so one object does both and there is no closure for each list.
abstract class LiveNodeListBase implements NodeListSource, ProxyHandler<NodeListCls> {
  readonly owner: object | null;
  proxy: NodeListCls | null = null;
  cachedList: NodeBase[] | null = null;
  cachedSeq = -1;
  constructor(owner: object | null = null) {
    this.owner = owner;
  }
  abstract items(): NodeBase[];
  length(): number {
    return this.items().length;
  }
  itemAt(index: number): NodeBase | undefined {
    return this.items()[index];
  }
  pin(): void {
    if (this.owner !== null && this.proxy !== null) pinNodeList(this.owner, this.proxy);
  }
  get(target: NodeListCls, prop: string | symbol, receiver: unknown): unknown {
    if (prop === "length") return this.length();
    const index = indexOfKey(prop);
    if (index < 0) return Reflect.get(target, prop, receiver);
    return index < MAX_ARRAY_LENGTH ? this.itemAt(index) : undefined;
  }
  has(target: NodeListCls, prop: string | symbol): boolean {
    if (prop === "length") return true;
    const index = indexOfKey(prop);
    return index >= 0 ? index < this.length() : prop in target;
  }
  set(target: NodeListCls, prop: string | symbol, value: unknown, receiver: unknown): boolean {
    if (prop === "length" || indexOfKey(prop) >= 0) return false;
    return Reflect.set(target, prop, value, receiver);
  }
  defineProperty(
    target: NodeListCls,
    prop: string | symbol,
    descriptor: PropertyDescriptor,
  ): boolean {
    if (prop === "length" || indexOfKey(prop) >= 0) return false;
    const ok = Reflect.defineProperty(target, prop, descriptor);
    if (ok) this.pin();
    return ok;
  }
  setPrototypeOf(target: NodeListCls, proto: object | null): boolean {
    const ok = Reflect.setPrototypeOf(target, proto);
    if (ok) this.pin();
    return ok;
  }
  preventExtensions(target: NodeListCls): boolean {
    const ok = Reflect.preventExtensions(target);
    if (ok) this.pin();
    return ok;
  }
  // The target's own keys are the page's expandos. A Proxy must list them,
  // since Object.defineProperty makes them non-configurable by default.
  ownKeys(target: NodeListCls): Array<string | symbol> {
    const list = this.items();
    const keys: (string | symbol)[] = [];
    for (let i = 0; i < list.length; i++) keys.push(String(i));
    keys.push("length");
    const seen = new Set(keys);
    for (const key of Reflect.ownKeys(target)) {
      if (!seen.has(key)) keys.push(key);
    }
    return keys;
  }
  getOwnPropertyDescriptor(
    target: NodeListCls,
    prop: string | symbol,
  ): PropertyDescriptor | undefined {
    if (prop === "length") return hiddenDescriptor(this.length());
    const index = indexOfKey(prop);
    if (index >= 0 && index < MAX_ARRAY_LENGTH) {
      const item = this.itemAt(index);
      if (item !== undefined) return indexDescriptor(item);
    }
    return Reflect.getOwnPropertyDescriptor(target, prop);
  }
}

class ChildNodeList extends LiveNodeListBase implements TreeReads {
  readonly parentId: number;
  treeReadsSeq = -1;
  treeReads = 0;
  constructor(parentId: number, owner: object | null = null) {
    super(owner);
    this.parentId = parentId;
  }
  private refresh(seq: number): NodeBase[] {
    if (this.cachedList === null || this.cachedSeq !== seq) {
      this.cachedList = childrenOf(this.parentId);
      this.cachedSeq = seq;
    }
    return this.cachedList;
  }
  items(): NodeBase[] {
    const seq = ksState().childSeq | 0;
    if (this.cachedList !== null && this.cachedSeq === seq) return this.cachedList;
    return this.refresh(seq);
  }
  override length(): number {
    const seq = ksState().childSeq | 0;
    if (this.cachedList !== null && this.cachedSeq === seq) return this.cachedList.length;
    if (takeTreeRead(this, seq)) return dom.childCount(this.parentId);
    return this.refresh(seq).length;
  }
  override itemAt(index: number): NodeBase | undefined {
    const seq = ksState().childSeq | 0;
    if (this.cachedList !== null && this.cachedSeq === seq) return this.cachedList[index];
    if (takeTreeRead(this, seq)) return childFor(dom.childIdAt(this.parentId, index));
    return this.refresh(seq)[index];
  }
}

class LiveNodeList extends LiveNodeListBase {
  readonly source: () => NodeBase[];
  constructor(source: () => NodeBase[], owner: object | null = null) {
    super(owner);
    this.source = source;
  }
  currentSeq(): number {
    return ksState().mutationSeq | 0;
  }
  items(): NodeBase[] {
    const seq = this.currentSeq();
    if (this.cachedList === null || this.cachedSeq !== seq) {
      this.cachedList = this.source();
      this.cachedSeq = seq;
    }
    return this.cachedList;
  }
}

class ScopedNodeList extends LiveNodeList {
  readonly seqKind: CollectionSeqKind;
  constructor(source: () => NodeBase[], seqKind: CollectionSeqKind, owner: object | null = null) {
    super(source, owner);
    this.seqKind = seqKind;
  }
  override currentSeq(): number {
    return collectionSeq(this.seqKind);
  }
}

function childrenOf(id: number): NodeBase[] {
  const children: NodeBase[] = [];
  for (const childId of dom.childIds(id)) {
    const child = childFor(childId);
    if (child) children.push(child);
  }
  return children;
}

// `source` is the id of the node whose children to list, or a function that makes the list.
function makeNodeList<T extends NodeBase = NodeBase>(
  source: number | (() => T[]),
  owner: object | null = null,
  seqKind?: CollectionSeqKind,
): NodeListCls<T> {
  const live =
    typeof source === "number"
      ? new ChildNodeList(source, owner)
      : seqKind !== undefined
        ? new ScopedNodeList(source, seqKind, owner)
        : new LiveNodeList(source, owner);
  const target: NodeListCls<T> = Object.create(NodeListCls.prototype);
  const proxy = markPageProxy(new Proxy<NodeListCls<T>>(target, live));
  live.proxy = proxy;
  nodeListSources.set(proxy, live);
  return proxy;
}

function makeRadioNodeList(source: () => NodeBase[], seqKind: CollectionSeqKind): RadioNodeListCls {
  const live = new ScopedNodeList(source, seqKind, null);
  const target: RadioNodeListCls = Object.create(RadioNodeListCls.prototype);
  const proxy = new Proxy<RadioNodeListCls>(target, live);
  live.proxy = proxy;
  nodeListSources.set(proxy, live);
  return proxy;
}

// DocumentFragment wrappers use a detached div as backing storage and track
// its ID so nodeFor recreates the fragment wrapper.
class DocumentFragmentImpl extends Element implements Idl.DocumentFragment {
  static [Symbol.hasInstance](v: unknown): boolean {
    if (typeof v !== "object" || v === null) return false;
    if (this.prototype.isPrototypeOf(v)) return true;
    return this === DocumentFragmentImpl && Reflect.get(v, "__ks_isParsedFragment") === true;
  }
  // A page-created fragment needs its own backing div. Without this
  // constructor, Element's `(nodeId, info)` setup reads node 0 (`<html>`) as
  // its first child instead of the fragment child.
  // The constructor WPT checks that an appended Text becomes `firstChild`.
  constructor(nodeId?: number, info?: WrapperInfo) {
    if (typeof nodeId === "number" && info) {
      super(nodeId, info);
    } else {
      const id = dom.createElement("div");
      fragmentIds.add(id);
      // A node created a line above always has a snapshot.
      const created = dom.nodeInfo(id);
      if (!created) throw new TypeError("dom-shim: new fragment node has no info");
      super(id, created);
    }
  }
  get nodeType() {
    return DOCUMENT_FRAGMENT_NODE;
  }
  get nodeName() {
    return "#document-fragment";
  }
  cloneNode(deep?: boolean): DocumentFragmentImpl {
    if (!deep) return createDocumentFragmentInternal();
    if (this._id >= 0) {
      const copy = cloneSubtreeNode(this, false);
      if (copy instanceof DocumentFragmentImpl) return copy;
    }
    const clone = createDocumentFragmentInternal();
    for (const child of Array.from(this.childNodes)) {
      if (child && typeof child.cloneNode === "function") {
        clone.appendChild(cloneWrapper(child, true));
      }
    }
    return clone;
  }
  getElementById(elementId: string): Idl.Element | null {
    const key = String(elementId);
    if (key === "") return null;
    try {
      const matches = scopedQuerySelectorAll(this._id, `[id="${cssEscape(key)}"]`);
      for (const n of matches) {
        if (n && n.nodeType === ELEMENT_NODE) {
          // SAFETY: the wasm selector returns only element IDs.
          return n as Idl.Element;
        }
      }
    } catch {}
    return null;
  }
}

// tagName is not defined on DocumentFragment per spec — it's inherited
// from Element which reads from wasm. Force undefined. Defined here, not
// as a class getter, because Element types tagName as a string.
Object.defineProperty(DocumentFragmentImpl.prototype, "tagName", {
  get: function tagName() {
    return undefined;
  },
  enumerable: false,
  configurable: true,
});
Object.defineProperty(DocumentFragmentImpl.prototype, "attachShadow", {
  value: undefined,
  writable: true,
  enumerable: false,
  configurable: true,
});

export function rawElementFromPoint(x: number, y: number): Element | null {
  const px = Number(x);
  const py = Number(y);
  if (!Number.isFinite(px) || !Number.isFinite(py)) return null;
  if (hitTestViaPaint) {
    try {
      const id = hitTestViaPaint(px, py);
      if (id >= 0) return elementFor(id);
    } catch {}
  }
  const scroll = scrollOffset();
  const dx = px + scroll.x;
  const dy = py + scroll.y;
  if (layoutMode() === "off") {
    const id = cheapHit(dx, dy);
    if (id < 0) return null;
    return elementFor(id);
  }
  // A wasm panic unwinds and the DOM survives, so fall back to the cheap walker.
  // Returning null would route the click to body and the input would never focus.
  try {
    const id = dom.elementFromPoint(dx, dy);
    if (id >= 0) return elementFor(id);
    // A clean miss: the cheap walker would just guess body.
    return null;
  } catch {
    // wasm panic.
  }
  try {
    const id = cheapHit(dx, dy);
    if (id >= 0) return elementFor(id);
  } catch {}
  return null;
}

function isShadowIncludingInclusiveAncestor(ancestor: NodeBase, node: NodeBase): boolean {
  let cur: NodeBase | null = node;
  while (cur) {
    if (cur === ancestor) return true;
    const parent: NodeBase["parentNode"] = cur.parentNode;
    if (parent && "_id" in parent) {
      cur = parent;
    } else if (cur instanceof ShadowRootImpl) {
      cur = cur.host;
    } else {
      break;
    }
  }
  return false;
}

export function retargetToRoot(el: Element, contextRoot: NodeBase): Element {
  let cur: Element = el;
  while (true) {
    const root = cur.getRootNode();
    if (root === contextRoot || !(root instanceof ShadowRootImpl)) return cur;
    if (isShadowIncludingInclusiveAncestor(root, contextRoot)) return cur;
    const host = root.host;
    if (!host) return cur;
    cur = host;
  }
}

export function elementsFromPointForRoot(x: number, y: number, contextRoot: NodeBase): Element[] {
  const px = Number(x);
  const py = Number(y);
  if (!Number.isFinite(px) || !Number.isFinite(py)) return [];
  const scroll = scrollOffset();
  const dx = px + scroll.x;
  const dy = py + scroll.y;
  const out: Element[] = [];
  const seen = new Set<Element>();
  const pushRetargeted = (el: Element | null) => {
    if (!el) return;
    const retargeted = retargetToRoot(el, contextRoot);
    if (!seen.has(retargeted)) {
      seen.add(retargeted);
      out.push(retargeted);
    }
  };
  if (layoutMode() !== "off" && hitTestElementsViaPaint) {
    try {
      const ids = hitTestElementsViaPaint(px, py);
      if (ids !== null) {
        for (let i = 0; i < ids.length; i++) {
          pushRetargeted(elementFor(ids[i]));
        }
        return out;
      }
    } catch {}
  }
  if (layoutMode() !== "off") {
    try {
      const ids = dom.elementsFromPoint(dx, dy);
      for (let i = 0; i < ids.length; i++) {
        const el = elementFor(ids[i]);
        if (el) pushRetargeted(el);
      }
      return out;
    } catch {}
  }
  const raw = rawElementFromPoint(x, y);
  if (!raw) return out;
  let cur: Element | null = raw;
  while (cur) {
    pushRetargeted(cur);
    const parent: Element | null = cur.parentElement;
    if (parent) {
      cur = parent;
    } else {
      const root = cur.getRootNode();
      cur = root instanceof ShadowRootImpl ? root.host : null;
    }
  }
  return out;
}

// A shadow root backed by the wasm ShadowRoot node (attachShadow). It
// extends the fragment class so nodeType, nodeName and the queries fit.
// ShadowRoot has no constructor, so `new ShadowRoot()` throws; internal
// mints flip a one-shot token (mintShadowRoot).
let __shadowRootAllowConstruct = false;
// root.styleSheets is [SameObject].
const shadowStyleSheets = new WeakMap<ShadowRootImpl, EmptyStyleSheetList>();
const shadowAdoptedStyleSheets = new WeakMap<ShadowRootImpl, AdoptedStyleSheets>();
class ShadowRootImpl extends DocumentFragmentImpl implements Idl.ShadowRoot {
  constructor(nodeId: number, info: WrapperInfo) {
    if (!__shadowRootAllowConstruct) {
      throw new TypeError("Illegal constructor");
    }
    __shadowRootAllowConstruct = false;
    super(nodeId, info);
  }
  get host(): Element | null {
    const hostId = dom.shadowHostId(this._id);
    return hostId >= 0 ? elementFor(hostId) : null;
  }
  get mode() {
    return shadowRootModes.get(this._id) || "open";
  }
  // wasm keeps the host as the parent for traversal; the DOM shows none.
  get parentNode() {
    return null;
  }
  get parentElement() {
    return null;
  }
  // https://dom.spec.whatwg.org/#concept-node-clone
  cloneNode(_deep?: boolean): never {
    throw new DOMException("ShadowRoot nodes are not clonable", "NotSupportedError");
  }
  // Only named slot assignment is implemented. clonable is reported, but cloning a host does
  // not clone its shadow root yet.
  get delegatesFocus() {
    return shadowRootOptions.get(this._id)?.delegatesFocus ?? false;
  }
  get slotAssignment(): Idl.SlotAssignmentMode {
    return "named";
  }
  get clonable() {
    return shadowRootOptions.get(this._id)?.clonable ?? false;
  }
  get serializable() {
    return shadowRootOptions.get(this._id)?.serializable ?? false;
  }
  getHTML(options: unknown = undefined): string {
    return getHTMLOf(this, options);
  }
  setHTMLUnsafe(html: unknown): void {
    setHTMLUnsafeOn(this, html);
  }
  // Focus inside shadow trees is not modelled.
  get activeElement() {
    return null;
  }
  elementFromPoint(x: number, y: number): Element | null {
    if (this.getRootNode({ composed: true }) !== liveDocument()) return null;
    const raw = rawElementFromPoint(x, y);
    return raw ? retargetToRoot(raw, this) : null;
  }
  elementsFromPoint(x: number, y: number): Element[] {
    if (this.getRootNode({ composed: true }) !== liveDocument()) return [];
    return elementsFromPointForRoot(x, y, this);
  }
  // Per-shadow-root sheets are not enumerated, so the list is always empty.
  get styleSheets(): EmptyStyleSheetList {
    let sheets = shadowStyleSheets.get(this);
    if (!sheets) {
      sheets = new EmptyStyleSheetList();
      shadowStyleSheets.set(this, sheets);
    }
    return sheets;
  }
  get adoptedStyleSheets(): Idl.CSSStyleSheet[] {
    return this._adopted().sheets;
  }
  set adoptedStyleSheets(value: Idl.CSSStyleSheet[]) {
    const sheets = toAdoptedSheets(value);
    const adopted = this.adoptedStyleSheets;
    adopted.splice(0, adopted.length, ...sheets);
  }
  // Replacing the root's children removes the adopted-sheet mirrors with them.
  get innerHTML(): string {
    return super.innerHTML;
  }
  set innerHTML(value: string) {
    super.innerHTML = value;
    shadowAdoptedStyleSheets.get(this)?.reattach();
  }
  get textContent(): string | null {
    return super.textContent;
  }
  set textContent(value: string | null) {
    super.textContent = value;
    shadowAdoptedStyleSheets.get(this)?.reattach();
  }
  replaceChildren(...nodes: Array<NodeBase | string>): void {
    super.replaceChildren(...nodes);
    shadowAdoptedStyleSheets.get(this)?.reattach();
  }
  private _adopted(): AdoptedStyleSheets {
    let adopted = shadowAdoptedStyleSheets.get(this);
    if (!adopted) {
      adopted = makeAdoptedStyleSheets(this);
      shadowAdoptedStyleSheets.set(this, adopted);
    }
    return adopted;
  }
}

// The minimal StyleSheetList shape a shadow root's styleSheets needs.
class EmptyStyleSheetList implements Idl.StyleSheetList {
  readonly length = 0;
  readonly [index: number]: Idl.CSSStyleSheet;
  item(_i: number): Idl.CSSStyleSheet | null {
    return null;
  }
  [Symbol.iterator](): Iterator<Idl.CSSStyleSheet> {
    return [][Symbol.iterator]();
  }
}

function mintShadowRoot(nodeId: number, info: WrapperInfo): ShadowRootImpl {
  __shadowRootAllowConstruct = true;
  return new ShadowRootImpl(nodeId, info);
}

// ----- scoped query helpers ---------------------------------------------

// HTMLCollection exposes IDs for all elements and names for HTML elements.
// Its live state stays in a WeakMap so proxy reflection never exposes it.
function htmlCollectionState(target: object, name: string): LiveHtmlCollection {
  const state = htmlCollectionStates.get(target);
  if (!state) {
    throw new TypeError(
      "Illegal invocation: HTMLCollection." + name + " called on incompatible receiver",
    );
  }
  return state;
}
function htmlCollectionList(target: object, name: string): Element[] {
  return htmlCollectionState(target, name).list();
}
// The proxy in makeHtmlCollection serves the indexed and named reads.
class HtmlCollectionCls implements Idl.HTMLCollection {
  readonly [index: number]: Element;
  item(index: number): Element | null {
    // WebIDL unsigned long: NaN and other non-numbers become 0.
    return htmlCollectionState(this, "item").itemAt(Number(index) >>> 0) ?? null;
  }
  // The first element whose id is name, else the first exposing that name.
  // The empty string is never a supported name.
  namedItem(name: string): Element | null {
    const key = String(name);
    if (key === "") return null;
    return namedElement(htmlCollectionState(this, "namedItem").list(), key);
  }
  get length() {
    return htmlCollectionState(this, "length").length();
  }
  [Symbol.iterator](): ArrayIterator<Element> {
    return htmlCollectionList(this, "@@iterator")[Symbol.iterator]();
  }
  get [Symbol.toStringTag](): string {
    return "HTMLCollection";
  }
}
// The elements whose id, or name where the element exposes one, is key,
// in tree order.
function namedMatches(list: Element[], key: string): Element[] {
  const out: Element[] = [];
  const seen = new Set<Element>();
  for (const el of list) {
    if (!el || !el.getAttribute) continue;
    const isMatch =
      el.getAttribute("id") === key ||
      (htmlCollectionExposesName(el) && el.getAttribute("name") === key);
    if (isMatch && !seen.has(el)) {
      seen.add(el);
      out.push(el);
    }
  }
  return out;
}

// Repeated form-control names produce a live RadioNodeList whose value reads
// or sets the checked radio, even when other members are not radios.
class HTMLFormControlsCollectionCls
  extends HtmlCollectionCls
  implements Idl.HTMLFormControlsCollection
{
  get [Symbol.toStringTag](): string {
    return "HTMLFormControlsCollection";
  }
  // https://html.spec.whatwg.org/#dom-htmlformcontrolscollection-nameditem
  // The IDL widens HTMLCollection's return type, which a TypeScript override
  // can't do; the first signature repeats the base one so the class still
  // extends it.
  namedItem(name: string): Element | null;
  namedItem(name: string): Idl.RadioNodeList | Element | null;
  namedItem(name: string): Idl.RadioNodeList | Element | null {
    return formControlsNamedValue(htmlCollectionState(this, "namedItem"), String(name));
  }
}

// select.options stores its owner under a hidden symbol; length and indexed
// writes resize, replace, or remove options through the capped setter.
const OPTIONS_OWNER_SYM = Symbol("optionsOwner");
class HTMLOptionsCollectionCls extends HtmlCollectionCls implements Idl.HTMLOptionsCollection {
  declare readonly [OPTIONS_OWNER_SYM]?: HTMLSelectElement;
  // The owner <select>'s list holds only its options.
  readonly [index: number]: HTMLOptionElement;
  get [Symbol.toStringTag](): string {
    return "HTMLOptionsCollection";
  }
  // The IDL redeclares length with a setter. The proxy's traps answer
  // reads and writes on a collection; these serve the prototype.
  get length() {
    return htmlCollectionState(this, "length").length();
  }
  set length(v: number) {
    const select = this[OPTIONS_OWNER_SYM];
    if (select)
      optionsCollectionSet(select, "length", v, htmlCollectionState(this, "length").list());
  }
  get selectedIndex(): number {
    const select = this[OPTIONS_OWNER_SYM];
    return select ? select.selectedIndex : -1;
  }
  set selectedIndex(v: number) {
    const select = this[OPTIONS_OWNER_SYM];
    if (select) select.selectedIndex = v;
  }
  // Keep the WebIDL signature; runtime compatibility is based on tagName, not a brand check.
  add(item: HTMLOptionElement | HTMLOptGroupElement, before?: HTMLElement | number | null): void {
    const select = this[OPTIONS_OWNER_SYM];
    if (!select) {
      throw new TypeError("HTMLOptionsCollection.add: missing owner select");
    }
    const tag = item && typeof item.tagName === "string" ? item.tagName.toLowerCase() : "";
    if (tag !== "option" && tag !== "optgroup") {
      throw new TypeError(
        "HTMLOptionsCollection.add: argument must be HTMLOptionElement or HTMLOptGroupElement",
      );
    }
    if (before === item) return;
    let refNode: Idl.Element | null = null;
    if (before == null) {
      refNode = null;
    } else if (typeof before === "number") {
      const idx = Number(before) | 0;
      refNode = idx >= 0 ? selectOptionAt(select, idx) : null;
    } else {
      refNode = before;
    }
    if (refNode) {
      let p = refNode.parentNode;
      let isDesc = false;
      while (p) {
        if (p === select) {
          isDesc = true;
          break;
        }
        p = p.parentNode;
      }
      if (!isDesc) {
        const DEx = ksGlobal.DOMException || Error;
        throw new DEx(
          "HTMLOptionsCollection.add: before is not a descendant of the select",
          "NotFoundError",
        );
      }
      // SAFETY: the ancestor walk validates normal nodes; keep the second read
      // so page-overridden parentNode getters retain their behavior.
      (refNode.parentNode as Idl.Node).insertBefore(item, refNode);
    } else {
      select.appendChild(item);
    }
  }
  remove(index: number): void {
    const select = this[OPTIONS_OWNER_SYM];
    if (!select) return;
    const o = selectOptionAt(select, Number(index) | 0);
    if (o && o.parentNode) o.parentNode.removeChild(o);
  }
}

const OPTIONS_COLLECTION_MAX = 100_000;
function optionsCollectionSet(
  select: HTMLSelectElement,
  prop: string,
  value: unknown,
  list: Element[],
) {
  const doc = elementDocument(select);
  if (prop === "length") {
    const n = Math.min(OPTIONS_COLLECTION_MAX, Number(value) >>> 0);
    const cur = list.length;
    if (n > cur) {
      for (let i = cur; i < n; i++) {
        select.appendChild(doc.createElement("option"));
      }
    } else if (n < cur) {
      for (let i = cur - 1; i >= n; i--) {
        const o = list[i];
        if (o && o.parentNode) o.parentNode.removeChild(o);
      }
    }
    return true;
  }
  const idx = Number(prop) >>> 0;
  if (value === null || value === undefined) {
    const o = list[idx];
    if (o && o.parentNode) o.parentNode.removeChild(o);
    return true;
  }
  const tagName: unknown = value ? Reflect.get(Object(value), "tagName") : undefined;
  const tag = typeof tagName === "string" ? tagName.toLowerCase() : "";
  if (tag !== "option") {
    throw new TypeError("HTMLOptionsCollection: indexed value must be an HTMLOptionElement");
  }
  // SAFETY: the existing tag-name check accepts option-shaped values without branding them.
  const option = value as HTMLOptionElement;
  if (idx < list.length) {
    const o = list[idx];
    if (o && o.parentNode) o.parentNode.replaceChild(option, o);
  } else {
    const capped = Math.min(OPTIONS_COLLECTION_MAX, idx);
    for (let i = list.length; i < capped; i++) {
      select.appendChild(doc.createElement("option"));
    }
    if (idx <= OPTIONS_COLLECTION_MAX) select.appendChild(option);
  }
  return true;
}

// RadioNodeList is returned for repeated form-control names. Its value reads
// or sets the checked radio, even if other collection members are not radios.
function isRadio(node: Idl.Node): node is HTMLInputElement {
  return node instanceof HTMLInputElement && node.type === "radio";
}

class RadioNodeListCls extends NodeListCls implements Idl.RadioNodeList {
  get value() {
    try {
      for (const node of this) {
        if (isRadio(node) && node.checked) return node.value || "on";
      }
    } catch {}
    return "";
  }
  set value(v: string) {
    try {
      for (const node of this) {
        if (isRadio(node) && (node.value || "on") === String(v)) {
          node.checked = true;
          return;
        }
      }
    } catch {}
  }
  get [Symbol.toStringTag](): "RadioNodeList" {
    return "RadioNodeList";
  }
}

function htmlCollectionExposesName(el: Element | null | undefined) {
  if (!el) return false;
  return el.namespaceURI === HTML_NS;
}
// The proxy maps live indexed and named properties and reports the same
// surface to enumeration and reflection traps.
type HtmlCollectionProxyTarget = HtmlCollectionCls & {
  [OPTIONS_OWNER_SYM]?: HTMLSelectElement;
};
type HtmlCollectionConstructor =
  | typeof HTMLFormControlsCollectionCls
  | typeof HTMLOptionsCollectionCls;
type HtmlCollectionProto = { prototype: HtmlCollectionProxyTarget } | HtmlCollectionConstructor;

function exposedNames(list: Element[]): string[] {
  const names: string[] = [];
  const seen = new Set();
  for (const el of list) {
    if (!el || !el.getAttribute) continue;
    const id = el.getAttribute("id");
    if (id && !seen.has(id)) {
      seen.add(id);
      names.push(id);
    }
    if (htmlCollectionExposesName(el)) {
      const nm = el.getAttribute("name");
      if (nm && !seen.has(nm)) {
        seen.add(nm);
        names.push(nm);
      }
    }
  }
  return names;
}

/**
 * Creates a live HTMLCollection; contents refresh when the DOM mutation sequence changes.
 */
function makeHtmlCollection(
  getList: () => Element[],
  protoCls?: undefined,
  extras?: Record<string | symbol, unknown>,
  seqKind?: CollectionSeqKind,
): HtmlCollectionProxyTarget;
function makeHtmlCollection<T extends HtmlCollectionProxyTarget>(
  getList: () => Element[],
  protoCls: { prototype: T },
  extras?: Record<string | symbol, unknown>,
  seqKind?: CollectionSeqKind,
): T;
function makeHtmlCollection(
  getList: () => Element[],
  protoCls?: HtmlCollectionProto,
  extras?: Record<string | symbol, unknown>,
  seqKind: CollectionSeqKind = "mutation",
): HtmlCollectionProxyTarget {
  return makeQueryHtmlCollection(getList, seqKind, protoCls, extras);
}

// For a list that only the tree decides. Pages write attributes of its items in a loop by index,
// and each write would make the next read search the tree again.
function makeTreeCollection(
  getList: () => Element[],
  owner: object | null = null,
): HtmlCollectionProxyTarget {
  return makeQueryHtmlCollection(getList, "tree", undefined, undefined, owner);
}

const htmlCollectionStates = new WeakMap<object, LiveHtmlCollection>();

// A named id lookup returns the first id match, else the first HTML name match.
function namedElement(list: Element[], key: string): Element | null {
  for (const el of list) {
    if (el.getAttribute && el.getAttribute("id") === key) return el;
  }
  for (const el of list) {
    if (!htmlCollectionExposesName(el)) continue;
    if (el.getAttribute && el.getAttribute("name") === key) return el;
  }
  return null;
}

interface CollectionExtra {
  shadow: Record<PropertyKey, unknown> | null;
  cachedNames: string[] | null;
  cachedNamesSeq: number;
}

// Lean per-collection handler for live HTMLCollections; the proxy is its only registry key.
abstract class LiveHtmlCollection implements ProxyHandler<HtmlCollectionProxyTarget> {
  readonly owner: object | null;
  proxy: HtmlCollectionProxyTarget | null = null;
  cachedList: Element[] | null = null;
  cachedSeq = -1;
  extra: CollectionExtra | null = null;
  constructor(owner: object | null = null) {
    this.owner = owner;
  }
  abstract list(): Element[];
  abstract namesSeq(): number;
  length(): number {
    return this.list().length;
  }
  itemAt(index: number): Element | undefined {
    return this.list()[index];
  }
  namedValue(name: string): Idl.RadioNodeList | Element | null {
    return namedElement(this.list(), name);
  }
  pin(): void {
    if (this.owner !== null && this.proxy !== null) pinnedChildren.set(this.owner, this.proxy);
  }
  hasShadowProp(prop: PropertyKey): boolean {
    return this.extra?.shadow != null && ownHas(this.extra.shadow, prop);
  }
  exposedNames(): string[] {
    const extra = (this.extra ??= { shadow: null, cachedNames: null, cachedNamesSeq: -1 });
    const curSeq = this.namesSeq();
    if (extra.cachedNames !== null && extra.cachedNamesSeq === curSeq) return extra.cachedNames;
    extra.cachedNames = exposedNames(this.list());
    extra.cachedNamesSeq = curSeq;
    return extra.cachedNames;
  }
  isVisibleName(t: object, prop: PropertyKey): prop is string {
    if (typeof prop !== "string") return false;
    const index = indexOfKey(prop);
    if (index >= 0 && index < MAX_ARRAY_LENGTH) return false;
    if (this.hasShadowProp(prop) || prop in t) return false;
    return this.exposedNames().includes(prop);
  }
  get(t: HtmlCollectionProxyTarget, prop: string | symbol, receiver: unknown): unknown {
    const isOwn = receiver === this.proxy;
    if (isOwn && this.extra?.shadow != null && ownHas(this.extra.shadow, prop)) {
      return this.extra.shadow[prop];
    }
    if (isOwn) {
      if (prop === "length") return this.length();
      const index = indexOfKey(prop);
      if (index >= 0 && index < MAX_ARRAY_LENGTH) return this.itemAt(index);
    }
    if (isOwn && typeof prop !== "symbol" && ownHas(t, prop)) {
      return Reflect.get(t, prop, receiver);
    }
    if (this.isVisibleName(t, prop)) {
      const found = this.namedValue(prop);
      if (found) return found;
    }
    return Reflect.get(t, prop, receiver);
  }
  set(
    t: HtmlCollectionProxyTarget,
    prop: string | symbol,
    value: unknown,
    receiver: unknown,
  ): boolean {
    if (receiver !== this.proxy) return Reflect.set(t, prop, value, receiver);
    if (prop === "length" || indexOfKey(prop) >= 0) return false;
    if (typeof prop === "string" && this.exposedNames().includes(prop)) return false;
    if (!this.hasShadowProp(prop) && !Reflect.isExtensible(t)) return false;
    const extra = (this.extra ??= { shadow: null, cachedNames: null, cachedNamesSeq: -1 });
    if (extra.shadow === null) extra.shadow = Object.create(null) as Record<PropertyKey, unknown>;
    extra.shadow[prop] = value;
    this.pin();
    return true;
  }
  has(t: HtmlCollectionProxyTarget, prop: string | symbol): boolean {
    if (this.hasShadowProp(prop)) return true;
    if (prop === "length") return true;
    const index = indexOfKey(prop);
    if (index >= 0) return index < this.length();
    if (typeof prop === "string" && this.exposedNames().includes(prop)) return true;
    return prop in t;
  }
  deleteProperty(t: HtmlCollectionProxyTarget, prop: string | symbol): boolean {
    if (this.extra?.shadow != null && ownHas(this.extra.shadow, prop)) {
      delete this.extra.shadow[prop];
      return true;
    }
    const index = indexOfKey(prop);
    if (index >= 0 && index < this.length()) return false;
    if (this.isVisibleName(t, prop)) return false;
    return Reflect.deleteProperty(t, prop);
  }
  defineProperty(
    t: HtmlCollectionProxyTarget,
    prop: string | symbol,
    desc: PropertyDescriptor,
  ): boolean {
    if (typeof prop === "string") {
      const index = indexOfKey(prop);
      if (index >= 0 && index < MAX_ARRAY_LENGTH) return false;
      if (this.exposedNames().includes(prop)) return false;
    }
    const ok = Reflect.defineProperty(t, prop, desc);
    if (ok) this.pin();
    return ok;
  }
  setPrototypeOf(t: HtmlCollectionProxyTarget, proto: object | null): boolean {
    const ok = Reflect.setPrototypeOf(t, proto);
    if (ok) this.pin();
    return ok;
  }
  preventExtensions(t: HtmlCollectionProxyTarget): boolean {
    const ok = Reflect.preventExtensions(t);
    if (ok) this.pin();
    return ok;
  }
  ownKeys(t: HtmlCollectionProxyTarget): Array<string | symbol> {
    const list = this.list();
    const keys: (string | symbol)[] = [];
    for (let i = 0; i < list.length; i++) keys.push(String(i));
    for (const n of this.exposedNames()) {
      if (this.isVisibleName(t, n)) keys.push(n);
    }
    const seen = new Set(keys);
    const shadow = this.extra?.shadow ?? null;
    const extras = shadow
      ? [...Object.keys(shadow), ...Object.getOwnPropertyNames(t)]
      : Object.getOwnPropertyNames(t);
    for (const k of extras) {
      if (!seen.has(k)) {
        seen.add(k);
        keys.push(k);
      }
    }
    return keys;
  }
  getOwnPropertyDescriptor(
    t: HtmlCollectionProxyTarget,
    prop: string | symbol,
  ): PropertyDescriptor | undefined {
    const shadow = this.extra?.shadow;
    if (shadow != null && ownHas(shadow, prop)) {
      return { value: shadow[prop], writable: true, enumerable: true, configurable: true };
    }
    if (prop === "length") return hiddenDescriptor(this.length());
    if (typeof prop === "string") {
      const index = indexOfKey(prop);
      if (index >= 0) {
        const list = this.list();
        if (index < list.length) return indexDescriptor(list[index]);
      }
      if (this.isVisibleName(t, prop)) {
        const named = this.namedValue(prop);
        if (named) return hiddenDescriptor(named);
      }
    }
    return Reflect.getOwnPropertyDescriptor(t, prop);
  }
}

function formControlsNamedValue(
  collection: LiveHtmlCollection,
  name: string,
): Idl.RadioNodeList | Element | null {
  if (name === "") return null;
  const matches = namedMatches(collection.list(), name);
  if (matches.length === 0) return null;
  if (matches.length === 1) return matches[0];
  // A RadioNodeList even when the matches aren't all radios.
  return makeRadioNodeList(() => namedMatches(collection.list(), name), "form");
}

class QueryHtmlCollection extends LiveHtmlCollection {
  readonly getList: () => Element[];
  readonly seqKind: CollectionSeqKind;
  readonly isFormControls: boolean;
  constructor(
    getList: () => Element[],
    seqKind: CollectionSeqKind,
    isFormControls: boolean,
    owner: object | null = null,
  ) {
    super(owner);
    this.getList = getList;
    this.seqKind = seqKind;
    this.isFormControls = isFormControls;
  }
  override list(): Element[] {
    const curSeq = collectionSeq(this.seqKind);
    if (this.cachedList !== null && this.cachedSeq === curSeq) return this.cachedList;
    this.cachedList = this.getList();
    this.cachedSeq = curSeq;
    return this.cachedList;
  }
  override namesSeq(): number {
    return exposedNamesSeq(this.seqKind);
  }
  override namedValue(name: string): Idl.RadioNodeList | Element | null {
    if (this.isFormControls) return formControlsNamedValue(this, name);
    return super.namedValue(name);
  }
  override set(
    t: HtmlCollectionProxyTarget,
    prop: string | symbol,
    value: unknown,
    receiver: unknown,
  ): boolean {
    if (receiver === this.proxy) {
      const optionsOwner = t[OPTIONS_OWNER_SYM];
      if (optionsOwner && isIndexKey(prop) && (value === null || value === undefined)) {
        const o = selectOptionAt(optionsOwner, Number(prop) >>> 0);
        if (o && o.parentNode) o.parentNode.removeChild(o);
        return true;
      }
      if (optionsOwner && (prop === "length" || isIndexKey(prop))) {
        // Only makeHtmlCollection's extras put a <select> under this symbol.
        return optionsCollectionSet(optionsOwner, prop, value, this.list());
      }
      // selectedIndex is the prototype's setter, not an expando.
      if (optionsOwner && prop === "selectedIndex") {
        return Reflect.set(t, prop, value, receiver);
      }
    }
    return super.set(t, prop, value, receiver);
  }
}

function makeQueryHtmlCollection(
  getList: () => Element[],
  seqKind: CollectionSeqKind,
  protoCls?: HtmlCollectionProto,
  extras?: Record<string | symbol, unknown>,
  owner: object | null = null,
): HtmlCollectionProxyTarget {
  // The selected prototype preserves subclass `instanceof`. Keep the live
  // state in the WeakMap; a target property would leak into `ownKeys`.
  const target = Object.create(
    (protoCls || HtmlCollectionCls).prototype,
  ) as HtmlCollectionProxyTarget;
  if (extras) {
    for (const key of Reflect.ownKeys(extras)) {
      Object.defineProperty(target, key, {
        value: extras[key],
        writable: false,
        enumerable: false,
        configurable: true,
      });
    }
  }
  const isFormControls = protoCls?.prototype === HTMLFormControlsCollectionCls.prototype;
  const handler = new QueryHtmlCollection(getList, seqKind, isFormControls, owner);
  const proxy = markPageProxy(new Proxy(target, handler));
  handler.proxy = proxy;
  htmlCollectionStates.set(proxy, handler);
  return proxy;
}

class ChildrenCollection extends LiveHtmlCollection implements TreeReads {
  readonly parentId: number;
  treeReadsSeq = -1;
  treeReads = 0;
  constructor(parentId: number, owner: object | null = null) {
    super(owner);
    this.parentId = parentId;
  }
  private refresh(seq: number): Element[] {
    if (this.cachedList === null || this.cachedSeq !== seq) {
      this.cachedList = elementChildrenList(this.parentId);
      this.cachedSeq = seq;
    }
    return this.cachedList;
  }
  list(): Element[] {
    const seq = ksState().childSeq | 0;
    if (this.cachedList !== null && this.cachedSeq === seq) return this.cachedList;
    return this.refresh(seq);
  }
  override length(): number {
    const seq = ksState().childSeq | 0;
    if (this.cachedList !== null && this.cachedSeq === seq) return this.cachedList.length;
    if (takeTreeRead(this, seq)) return dom.childElementCount(this.parentId);
    return this.refresh(seq).length;
  }
  override itemAt(index: number): Element | undefined {
    const seq = ksState().childSeq | 0;
    if (this.cachedList !== null && this.cachedSeq === seq) return this.cachedList[index];
    if (takeTreeRead(this, seq)) {
      const child = childFor(dom.elementChildIdAt(this.parentId, index));
      return isElementNode(child) ? child : undefined;
    }
    return this.refresh(seq)[index];
  }
  namesSeq(): number {
    return exposedNamesSeq("tree");
  }
}

// Element and Document `.children` share this id-based path so thousands of cached collections
// do not allocate a closure and V8 context each.
function makeChildrenCollection(
  parentId: number,
  owner: object | null = null,
): HtmlCollectionProxyTarget {
  const target = Object.create(HtmlCollectionCls.prototype) as HtmlCollectionProxyTarget;
  const handler = new ChildrenCollection(parentId, owner);
  const proxy = new Proxy(target, handler);
  handler.proxy = proxy;
  htmlCollectionStates.set(proxy, handler);
  return proxy;
}

function elementChildrenList(parentId: number): Element[] {
  const ids = dom.elementChildIds(parentId);
  const out: Element[] = [];
  for (let i = 0; i < ids.length; i++) {
    const n = childFor(ids[i]);
    if (isElementNode(n)) out.push(n);
  }
  return out;
}

// ----- DOMTokenList: live tokenized view for classList and reflected attributes.
// Empty removals preserve absent attributes; expandos pin the list to its element.
const pinnedTokenLists = new WeakMap<object, Set<DOMTokenListCls>>();

function tokenListCacheFor(attr: string): WeakMap<object, WeakRef<DOMTokenListCls>> | null {
  switch (attr) {
    case "class":
      return classListCache;
    case "rel":
      return relListCache;
    case "for":
      return htmlForCache;
    case "sandbox":
      return sandboxCache;
    case "sizes":
      return sizesCache;
    default:
      return null;
  }
}

function pinTokenList(el: Element, proxy: DOMTokenListCls): void {
  let set = pinnedTokenLists.get(el);
  if (!set) {
    set = new Set();
    pinnedTokenLists.set(el, set);
  }
  set.add(proxy);
}

// One-field handler for classList; reflected lists subclass to store attribute and tokens.
class TokenListHandler implements ProxyHandler<DOMTokenListCls> {
  readonly el: Element;
  constructor(el: Element) {
    this.el = el;
  }
  get attr(): string {
    return "class";
  }
  get supported(): ReadonlySet<string> | undefined {
    return undefined;
  }
  readAttr(): string | null {
    const value = this.el.getAttribute(this.attr);
    return value == null ? null : value;
  }
  writeAttr(value: string): void {
    this.el.setAttribute(this.attr, value);
  }
  tokens(): string[] {
    return parseTokens(this.readAttr());
  }
  get(t: DOMTokenListCls, prop: string | symbol, receiver: unknown): unknown {
    if (prop === "length") return this.tokens().length;
    // WPT DOMTokenList-iteration checks these are Array.prototype's own functions.
    if (prop === "values") return Array.prototype.values;
    if (prop === "keys") return Array.prototype.keys;
    if (prop === "entries") return Array.prototype.entries;
    if (prop === "forEach") return Array.prototype.forEach;
    if (isIndexKey(prop)) {
      const index = Number(prop);
      const tokens = this.tokens();
      return index < tokens.length ? tokens[index] : undefined;
    }
    return Reflect.get(t, prop, receiver);
  }
  set(t: DOMTokenListCls, prop: string | symbol, value: unknown, receiver: unknown): boolean {
    if (isIndexKey(prop)) return false;
    return Reflect.set(t, prop, value, receiver);
  }
  pin(): void {
    const proxy = tokenListCacheFor(this.attr)?.get(this.el)?.deref();
    if (proxy) pinTokenList(this.el, proxy);
  }
  defineProperty(
    t: DOMTokenListCls,
    prop: string | symbol,
    descriptor: PropertyDescriptor,
  ): boolean {
    if (prop === "length" || isIndexKey(prop)) return false;
    const ok = Reflect.defineProperty(t, prop, descriptor);
    if (ok) this.pin();
    return ok;
  }
  setPrototypeOf(t: DOMTokenListCls, proto: object | null): boolean {
    const ok = Reflect.setPrototypeOf(t, proto);
    if (ok) this.pin();
    return ok;
  }
  preventExtensions(t: DOMTokenListCls): boolean {
    const ok = Reflect.preventExtensions(t);
    if (ok) this.pin();
    return ok;
  }
  has(t: DOMTokenListCls, prop: string | symbol): boolean {
    if (prop === "length") return true;
    if (prop === "values" || prop === "keys" || prop === "entries" || prop === "forEach") {
      return true;
    }
    if (isIndexKey(prop)) return Number(prop) < this.tokens().length;
    return prop in t;
  }
  ownKeys(t: DOMTokenListCls): Array<string | symbol> {
    const tokens = this.tokens();
    const keys: Array<string | symbol> = [];
    for (let i = 0; i < tokens.length; i++) keys.push(String(i));
    keys.push("length");
    for (const key of Reflect.ownKeys(t)) {
      if (key !== "length" && !(isIndexKey(key) && Number(key) < tokens.length)) {
        keys.push(key);
      }
    }
    return keys;
  }
  getOwnPropertyDescriptor(
    t: DOMTokenListCls,
    prop: string | symbol,
  ): PropertyDescriptor | undefined {
    if (prop === "length") return hiddenDescriptor(this.tokens().length);
    if (isIndexKey(prop)) {
      const index = Number(prop);
      const tokens = this.tokens();
      if (index < tokens.length) return indexDescriptor(tokens[index]);
    }
    return Reflect.getOwnPropertyDescriptor(t, prop);
  }
}

class ReflectedTokenListHandler extends TokenListHandler {
  readonly #attr: string;
  readonly #supported: ReadonlySet<string> | undefined;
  constructor(el: Element, attr: string, supported?: ReadonlySet<string>) {
    super(el);
    this.#attr = attr;
    this.#supported = supported;
  }
  override get attr(): string {
    return this.#attr;
  }
  override get supported(): ReadonlySet<string> | undefined {
    return this.#supported;
  }
}

const tokenListStates = new WeakMap<object, TokenListHandler>();

function tokenListState(list: object): TokenListHandler {
  const state = tokenListStates.get(list);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

function tokensOf(list: object): string[] {
  return tokenListStates.get(list)?.tokens() ?? [];
}

function writeTokens(state: TokenListHandler, tokens: string[]): void {
  state.writeAttr(tokens.join(" "));
}

const ASCII_WHITESPACE = /[\u0009\u000a\u000c\u000d\u0020]/;

// The proxy in makeDOMTokenList serves the indexed reads and length.
class DOMTokenListCls implements Idl.DOMTokenList {
  readonly [index: number]: string;
  declare [Symbol.iterator]: () => ArrayIterator<string>;
  item(index: number) {
    const tokens = tokensOf(this);
    const idx = Number(index) >>> 0;
    return idx >= 0 && idx < tokens.length ? tokens[idx] : null;
  }
  contains(token: string) {
    return tokensOf(this).includes(String(token));
  }
  get length() {
    return tokensOf(this).length;
  }
  get value() {
    return tokenListState(this).readAttr() || "";
  }
  set value(v: string) {
    tokenListState(this).writeAttr(String(v ?? ""));
  }
  add(...tokens: string[]) {
    const state = tokenListState(this);
    const validated = tokens.map((t) => validateToken(t, "add"));
    const cur = state.tokens();
    const seen = new Set(cur);
    for (const t of validated) {
      if (!seen.has(t)) {
        seen.add(t);
        cur.push(t);
      }
    }
    writeTokens(state, cur);
  }
  remove(...tokens: string[]) {
    const state = tokenListState(this);
    const validated = new Set(tokens.map((t) => validateToken(t, "remove")));
    const before = state.readAttr();
    const after = parseTokens(before).filter((t) => !validated.has(t));
    // An absent attribute stays absent when no tokens remain; otherwise the write normalizes it.
    // https://dom.spec.whatwg.org/#concept-dtl-update
    if (before === null && after.length === 0) return;
    writeTokens(state, after);
  }
  toggle(token: string, force?: boolean) {
    const state = tokenListState(this);
    const v = validateToken(token, "toggle");
    const cur = state.tokens();
    const has = cur.includes(v);
    const want = typeof force === "boolean" ? force : !has;
    if (want && !has) {
      cur.push(v);
      writeTokens(state, cur);
    } else if (!want && has) {
      writeTokens(
        state,
        cur.filter((t) => t !== v),
      );
    }
    return want;
  }
  replace(token: string, newToken: string) {
    const state = tokenListState(this);
    // Both tokens are checked for emptiness before either is checked for
    // whitespace, so replace(" ", "") throws SyntaxError.
    const o = String(token);
    const n = String(newToken);
    if (o.length === 0 || n.length === 0) {
      throw new DOMException("replace: tokens cannot be the empty string", "SyntaxError");
    }
    if (ASCII_WHITESPACE.test(o) || ASCII_WHITESPACE.test(n)) {
      throw new DOMException(
        "replace: tokens cannot contain ASCII whitespace",
        "InvalidCharacterError",
      );
    }
    const cur = state.tokens();
    const idx = cur.indexOf(o);
    if (idx < 0) return false;
    // Replace in place; a later copy of newToken is dropped.
    cur[idx] = n;
    writeTokens(state, [...new Set(cur)]);
    return true;
  }
  supports(token: string) {
    const { supported } = tokenListState(this);
    if (!supported) {
      throw new TypeError("supports() is not supported on this DOMTokenList");
    }
    return supported.has(String(token).toLowerCase());
  }
  toString() {
    return tokenListState(this).readAttr() || "";
  }
}
// WebIDL iterable<DOMString>: WPT DOMTokenList-iteration checks that
// @@iterator is Array.prototype's. finalizeInterface does not wrap symbols.
DOMTokenListCls.prototype[Symbol.iterator] = Array.prototype[Symbol.iterator];
// ----- CSSOM: stylesheet wrappers and rule mirrors -----------------------
// Stylo paints from `<style>` text; this module owns the page-visible CSSOM.

// CSSRule + subclass interface objects. Real prototype-chain IDL:
// accessors live on the prototypes, state in a WeakMap side table.
// One chunk from splitStylesheetRules: prelude text, block body.
// Blockless statements carry only cssText (selector/decl empty).
interface ParsedRuleChunk {
  cssText?: string;
  selectorText?: string;
  declText?: string;
}

interface ParsedRuleList extends Array<ParsedRuleChunk> {
  trailingGarbage: string;
  unbalanced: boolean;
}

// A rule's declaration object (ruleStyleOf). Its rule keeps it, and it finds the declarations
// through the rule.
type RuleStyleDecl = StyleDeclaration;

interface FeatureValuesMap {
  get(k: string): number[] | undefined;
  set(k: string, v: number | number[]): FeatureValuesMap;
  delete(k: string): boolean;
  clear(): void;
  has(k: string): boolean;
  readonly size: number;
  forEach(cb: (v: number[], k: string, m: FeatureValuesMap) => void, thisArg?: unknown): void;
  entries(): IterableIterator<[string, number[]]>;
  keys(): IterableIterator<string>;
  values(): IterableIterator<number[]>;
  [Symbol.iterator](): IterableIterator<[string, number[]]>;
}

type AnyCssRule = CSSRuleInterface & { keyText?: unknown };
type ItemList<T extends object> = T[] & { item(index: number): T | null };
type RuleList = ItemList<AnyCssRule>;

type RuleStyleContext = "style" | "keyframe" | "font-face" | "page";

type RuleListener = (changed: CSSRuleInterface) => void;

// What a rule takes from where it was parsed. The base URL has to be the one of that moment: the
// page can read the rule much later, after a `<base>` changed.
interface RuleOwner {
  parentRule: CSSRuleInterface | null;
  parentSheet: CSSStyleSheetCtor | null;
  onMutate: RuleListener | null;
  baseUrl: string;
}

interface RuleState extends RuleOwner {
  kind: string;
  typeNum: number;
  // Work that waits until something looks inside the rule. Scripts often want only the length of
  // a large sheet, or a few of its rules.
  build?: ((rule: CSSRuleInterface, state: RuleState) => void) | null;
  serialize(this: RuleState, rule: CSSRuleInterface): string;
  serializeForCascade?(this: RuleState, rule: CSSRuleInterface): string;
  selectorText?: string;
  conditionText?: string;
  containerName?: string;
  containerQuery?: string;
  name?: string;
  keyText?: string;
  href?: string;
  layerName?: string | null;
  supportsText?: string | null;
  prefix?: string;
  namespaceURI?: string;
  nameList?: readonly string[];
  declText?: string;
  declContext?: RuleStyleContext;
  style?: RuleStyleDecl;
  media?: MediaListCls;
  styleSheet?: CSSStyleSheetCtor | null;
  childRules?: RuleList;
  declBag?: Record<string, string>;
  features?: Record<string, FeatureValuesMap>;
  descriptors?: Map<string, string>;
}
const ruleState = new WeakMap<object, RuleState>();
// Style rules whose declText still holds unsplit nested syntax; counter skips WeakSet probes.
const unsplitStyleBodies = new WeakSet<RuleState>();
let unsplitBodyCount = 0;

// Ordered cascade entries kept only when a block holds unexposed at-rules or rejected items.
type CascadeEntry = AnyCssRule | string | { readonly lead: string };
const cascadeEntries = new WeakMap<RuleState, CascadeEntry[]>();

const RULE_TOKEN = Symbol("ks-rule-internal");
type RuleStateWith<K extends keyof RuleState> = RuleState & Required<Pick<RuleState, K>>;
function unbuiltRuleState(self: object): RuleState {
  const s = ruleState.get(self);
  if (!s) throw new TypeError("Illegal invocation");
  return s;
}
function isNestedInStyleRule(s: RuleState): boolean {
  let parent = s.parentRule;
  while (parent) {
    const ps = unbuiltRuleState(parent);
    if (ps.kind === "style") return true;
    parent = ps.parentRule;
  }
  return false;
}
function rs<K extends keyof RuleState = never>(self: object): RuleStateWith<K> {
  const s = unbuiltRuleState(self);
  const { build } = s;
  if (build) {
    s.build = null;
    build(self as CSSRuleInterface, s);
  }
  return s as RuleStateWith<K>;
}

interface SelectorCanonicalizer {
  canonicalizeSelector(selector: string): string | undefined;
  canonicalizeSelectorNs?(selector: string, prefixes: Record<string, string>): string | undefined;
}
function matchingSupportsParen(raw: string, open: number): number {
  let depth = 0;
  let quote: string | null = null;
  for (let i = open; i < raw.length; i++) {
    const c = raw[i];
    if (quote) {
      if (c === "\\") i++;
      else if (c === quote) quote = null;
      continue;
    }
    if (c === '"' || c === "'") {
      quote = c;
      continue;
    }
    if (c === "(") depth++;
    else if (c === ")") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function extractImportSupports(raw: string): { rest: string; supportsText: string | null } {
  let quote: string | null = null;
  for (let i = 0; i < raw.length; i++) {
    const c = raw[i];
    if (quote) {
      if (c === "\\") i++;
      else if (c === quote) quote = null;
      continue;
    }
    if (c === '"' || c === "'") {
      quote = c;
      continue;
    }
    if ((c === "s" || c === "S") && /^supports\(/i.test(raw.slice(i, i + 9))) {
      const prev = i > 0 ? raw[i - 1] : " ";
      if (!/[\s)]/.test(prev)) continue;
      const open = i + 8;
      const close = matchingSupportsParen(raw, open);
      if (close >= 0) {
        return {
          rest: raw.slice(0, i) + raw.slice(close + 1),
          supportsText: raw.slice(open + 1, close).trim(),
        };
      }
      return { rest: raw, supportsText: null };
    }
  }
  return { rest: raw, supportsText: null };
}

function selectorCanonicalizer(d: unknown): SelectorCanonicalizer | null {
  if (d && typeof (d as SelectorCanonicalizer).canonicalizeSelector === "function") {
    return d as SelectorCanonicalizer;
  }
  return null;
}

function sheetNamespacePrefixes(sheet: unknown): Record<string, string> | null {
  try {
    const rules = (sheet as { cssRules?: { length: number; item(i: number): unknown } })?.cssRules;
    if (!rules) return null;
    let out: Record<string, string> | null = null;
    for (let i = 0; i < rules.length; i++) {
      const rule = rules.item(i) as { type?: number; prefix?: string; namespaceURI?: string };
      if (rule && rule.type === 10 && typeof rule.namespaceURI === "string") {
        out = out || Object.create(null);
        Object.defineProperty(out, typeof rule.prefix === "string" ? rule.prefix : "", {
          value: rule.namespaceURI,
          writable: true,
          enumerable: true,
          configurable: true,
        });
      }
    }
    return out;
  } catch {
    return null;
  }
}
function canonicalizeSelectorOrNull(sel: unknown, sheet?: unknown): string | null {
  const s = String(sel);
  try {
    const cap = selectorCanonicalizer(dom);
    if (cap) {
      const prefixes = sheet ? sheetNamespacePrefixes(sheet) : null;
      if (prefixes && typeof cap.canonicalizeSelectorNs === "function") {
        const v = cap.canonicalizeSelectorNs(s, prefixes);
        return typeof v === "string" ? v : null;
      }
      const v = cap.canonicalizeSelector(s);
      return typeof v === "string" ? v : null;
    }
  } catch {
    return null;
  }
  return s;
}

function skipWsAndComments(text: string, i: number, skipSemicolons: boolean): number {
  let pos = i;
  while (pos < text.length) {
    const ch = text[pos];
    if (
      ch === " " ||
      ch === "\t" ||
      ch === "\n" ||
      ch === "\r" ||
      ch === "\f" ||
      (skipSemicolons && ch === ";")
    ) {
      pos++;
      continue;
    }
    if (ch === "/" && text[pos + 1] === "*") {
      const close = text.indexOf("*/", pos + 2);
      if (close < 0) return text.length;
      pos = close + 2;
      continue;
    }
    break;
  }
  return pos;
}

function hasParentSelectorToken(selector: string): boolean {
  let bracket = 0;
  let quote = "";
  for (let i = 0; i < selector.length; i++) {
    const ch = selector[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
      continue;
    }
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (ch === "/" && selector[i + 1] === "*") {
      const close = selector.indexOf("*/", i + 2);
      if (close < 0) return false;
      i = close + 1;
      continue;
    }
    if (ch === "[") bracket++;
    else if (ch === "]" && bracket > 0) bracket--;
    else if (ch === "&" && bracket === 0) return true;
  }
  return false;
}

function canonicalizeNestedSelectorOrNull(
  sel: string,
  sheet?: CSSStyleSheetCtor | null,
): string | null {
  const parts: string[] = [];
  let start = 0;
  let paren = 0;
  let bracket = 0;
  let quote = "";
  for (let i = 0; i < sel.length; i++) {
    const ch = sel[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
      continue;
    }
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (ch === "/" && sel[i + 1] === "*") {
      const close = sel.indexOf("*/", i + 2);
      if (close < 0) return null;
      i = close + 1;
      continue;
    }
    if (ch === "(") paren++;
    else if (ch === ")") {
      if (paren === 0) return null;
      paren--;
    } else if (ch === "[") bracket++;
    else if (ch === "]") {
      if (bracket === 0) return null;
      bracket--;
    } else if (ch === "," && paren === 0 && bracket === 0) {
      parts.push(sel.slice(start, i));
      start = i + 1;
    }
  }
  if (quote || paren !== 0 || bracket !== 0) return null;
  parts.push(sel.slice(start));
  const rewritten: string[] = [];
  for (const part of parts) {
    const trimmed = part.trim();
    if (!trimmed) return null;
    const first = skipWsAndComments(trimmed, 0, false);
    if (first >= trimmed.length) return null;
    const ch = trimmed[first];
    if (ch === ">" || ch === "+" || ch === "~" || !hasParentSelectorToken(trimmed)) {
      rewritten.push("& " + trimmed);
    } else {
      rewritten.push(trimmed);
    }
  }
  return canonicalizeSelectorOrNull(rewritten.join(", "), sheet);
}

type StyleBlockItem =
  | { kind: "decl"; text: string }
  | { kind: "at"; prelude: string; block: string; raw: string }
  | { kind: "qualified"; prelude: string; block: string; raw: string };

// Sticky regex tests at offset i without slicing the rest of the body.
const CUSTOM_PROP_START = /--(?:\\.|[^\s:;{}()[\]"'/])+[\t\n\r\f ]*:/y;
const BLOCK_VALUE_NAME = /^[-\w]+\s*:$/;

function scanBraceBlockEnd(text: string, braceOpen: number): number {
  let depth = 0;
  let quote = "";
  for (let i = braceOpen; i < text.length; i++) {
    const ch = text[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
      continue;
    }
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (ch === "/" && text[i + 1] === "*") {
      const close = text.indexOf("*/", i + 2);
      if (close < 0) return text.length;
      i = close + 1;
      continue;
    }
    if (ch === "{") depth++;
    else if (ch === "}") {
      depth--;
      if (depth === 0) return i;
    }
  }
  return text.length;
}

function scanCustomPropertyEnd(body: string, start: number): number {
  let depth = 0;
  let paren = 0;
  let bracket = 0;
  let quote = "";
  for (let i = start; i < body.length; i++) {
    const ch = body[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
      continue;
    }
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (ch === "/" && body[i + 1] === "*") {
      const close = body.indexOf("*/", i + 2);
      if (close < 0) return body.length;
      i = close + 1;
      continue;
    }
    if (ch === "{") depth++;
    else if (ch === "}" && depth > 0) depth--;
    else if (ch === "(") paren++;
    else if (ch === ")" && paren > 0) paren--;
    else if (ch === "[") bracket++;
    else if (ch === "]" && bracket > 0) bracket--;
    else if (ch === ";" && depth === 0 && paren === 0 && bracket === 0) return i;
  }
  return body.length;
}

function scanStatementEnd(
  body: string,
  start: number,
): { end: number; braceOpen: number; endedBySemi: boolean } {
  let paren = 0;
  let bracket = 0;
  let quote = "";
  for (let i = start; i < body.length; i++) {
    const ch = body[i];
    if (quote) {
      if (ch === "\\") i++;
      else if (ch === quote) quote = "";
      continue;
    }
    if (ch === "\\") {
      i++;
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      continue;
    }
    if (ch === "/" && body[i + 1] === "*") {
      const close = body.indexOf("*/", i + 2);
      if (close < 0) return { end: body.length, braceOpen: -1, endedBySemi: false };
      i = close + 1;
      continue;
    }
    if (ch === "(") {
      paren++;
      continue;
    }
    if (ch === ")" && paren > 0) {
      paren--;
      continue;
    }
    if (ch === "[") {
      bracket++;
      continue;
    }
    if (ch === "]" && bracket > 0) {
      bracket--;
      continue;
    }
    if (paren === 0 && bracket === 0) {
      if (ch === ";") return { end: i, braceOpen: -1, endedBySemi: true };
      if (ch === "{") return { end: i, braceOpen: i, endedBySemi: false };
    }
  }
  return { end: body.length, braceOpen: -1, endedBySemi: false };
}

function scanStyleBlockItems(body: string): StyleBlockItem[] {
  const items: StyleBlockItem[] = [];
  const n = body.length;
  let i = 0;
  while (i < n) {
    i = skipWsAndComments(body, i, true);
    if (i >= n) break;
    const start = i;
    if (body[i] === "-" && body[i + 1] === "-") {
      CUSTOM_PROP_START.lastIndex = i;
      const m = CUSTOM_PROP_START.exec(body);
      if (m) {
        const end = scanCustomPropertyEnd(body, CUSTOM_PROP_START.lastIndex);
        const text = body.slice(start, end).trim();
        if (text) items.push({ kind: "decl", text });
        i = body[end] === ";" ? end + 1 : end;
        continue;
      }
    }
    const stmt = scanStatementEnd(body, start);
    if (stmt.braceOpen >= 0) {
      const braceClose = scanBraceBlockEnd(body, stmt.braceOpen);
      const prelude = body.slice(start, stmt.braceOpen).trim();
      // `color: {var(--x)}` is a declaration whose whole value is a block; `color:` is no selector.
      if (BLOCK_VALUE_NAME.test(prelude)) {
        const after = skipWsAndComments(body, braceClose + 1, false);
        if (after >= n || body[after] === ";" || body[after] === "!") {
          const { end } = scanStatementEnd(body, after);
          items.push({ kind: "decl", text: body.slice(start, end).trim() });
          i = end;
          continue;
        }
      }
      const block = body.slice(stmt.braceOpen + 1, braceClose < n ? braceClose : n).trim();
      const raw =
        braceClose < n ? body.slice(start, braceClose + 1).trim() : body.slice(start).trim() + "}";
      items.push({ kind: body[start] === "@" ? "at" : "qualified", prelude, block, raw });
      i = braceClose < n ? braceClose + 1 : n;
      continue;
    }
    const text = body.slice(start, stmt.end).trim();
    if (body[start] === "@") {
      items.push({ kind: "at", prelude: "", block: "", raw: stmt.endedBySemi ? text + ";" : text });
    } else {
      items.push({ kind: "decl", text });
    }
    i = stmt.endedBySemi ? stmt.end + 1 : stmt.end;
  }
  return items;
}

function canonicalizePageSelectorListOrNull(prelude: unknown): string | null {
  const s = String(prelude == null ? "" : prelude);
  const cap =
    opts && typeof opts.canonicalizePageSelectors === "function"
      ? opts.canonicalizePageSelectors
      : null;
  if (!cap) return null;
  try {
    const v = cap(s);
    return typeof v === "string" ? v : null;
  } catch {
    return null;
  }
}

class CSSRuleInterface implements Idl.CSSRule {
  constructor(tok?: unknown) {
    if (tok !== RULE_TOKEN) throw new TypeError("Illegal constructor");
  }
  get type() {
    return unbuiltRuleState(this).typeNum;
  }
  get cssText() {
    return rs(this).serialize(this);
  }
  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_v: string) {}
  get parentRule(): CSSRuleInterface | null {
    return unbuiltRuleState(this).parentRule || null;
  }
  get parentStyleSheet() {
    return unbuiltRuleState(this).parentSheet || null;
  }
}
const RULE_CONSTANTS: Record<string, number> = {
  STYLE_RULE: 1,
  CHARSET_RULE: 2,
  IMPORT_RULE: 3,
  MEDIA_RULE: 4,
  FONT_FACE_RULE: 5,
  PAGE_RULE: 6,
  KEYFRAMES_RULE: 7,
  KEYFRAME_RULE: 8,
  MARGIN_RULE: 9,
  NAMESPACE_RULE: 10,
  COUNTER_STYLE_RULE: 11,
  SUPPORTS_RULE: 12,
  FONT_FEATURE_VALUES_RULE: 14,
};
for (const [k, v] of Object.entries(RULE_CONSTANTS)) {
  for (const target of [CSSRuleInterface, CSSRuleInterface.prototype]) {
    Object.defineProperty(target, k, {
      value: v,
      writable: false,
      enumerable: true,
      configurable: false,
    });
  }
}

// A comma-split list of media queries; there is no media-query algebra.
// The indexes are own properties kept in step with the list. Only the
// public mutators call onMutate: the construction-time parse must never
// remirror a sheet that is mid-reparse.
const MEDIA_LIST_TOKEN = Symbol("kitesurfMediaList");
// A sheet reflects its owner's `media` attribute lazily; that refresh must not
// write the attribute back, so it resets the text through this registry instead
// of the public setter, which notifies onMutate.
const mediaListResync = new WeakMap<MediaListCls, (text: unknown) => void>();
class MediaListCls implements Idl.MediaList {
  readonly [index: number]: string;
  #media: string[] = [];
  readonly #onMutate: (() => void) | null;
  constructor(token?: symbol, initialText?: unknown, onMutate: (() => void) | null = null) {
    if (token !== MEDIA_LIST_TOKEN) throw new TypeError("Illegal constructor");
    this.#onMutate = onMutate;
    mediaListResync.set(this, (text) => this.#setText(text));
    if (initialText) this.#setText(initialText);
  }
  #setText(text: unknown) {
    const old = this.#media.length;
    this.#media = String(text == null ? "" : text)
      .split(",")
      .map((m) => m.trim())
      .filter(Boolean);
    this.#sync(old);
  }
  #sync(oldLength: number) {
    for (let i = this.#media.length; i < oldLength; i++) Reflect.deleteProperty(this, i);
    Object.assign(this, this.#media);
  }
  #notify() {
    if (this.#onMutate) this.#onMutate();
  }
  get length() {
    return this.#media.length;
  }
  get mediaText() {
    return this.#media.join(", ");
  }
  set mediaText(v: string) {
    this.#setText(v);
    this.#notify();
  }
  item(index: number) {
    const m = this.#media[Number(index) | 0];
    return m != null ? m : null;
  }
  appendMedium(medium: string) {
    const m = String(medium).trim();
    if (m && !this.#media.includes(m)) {
      this.#media.push(m);
      this.#sync(this.#media.length - 1);
      this.#notify();
    }
  }
  deleteMedium(medium: string) {
    const target = String(medium).trim();
    const i = this.#media.indexOf(target);
    if (i < 0) {
      throw new DOMException(
        "Failed to execute 'deleteMedium': '" + target + "' is not in the media list",
        "NotFoundError",
      );
    }
    const old = this.#media.length;
    this.#media.splice(i, 1);
    this.#sync(old);
    this.#notify();
  }
  toString() {
    return this.mediaText;
  }
}
// WebIDL gives an interface with an indexed getter and a length
// Array.prototype.values as its @@iterator, so `[...rule.media]` keeps
// working now that the list is no longer an array.
Object.defineProperty(MediaListCls.prototype, Symbol.iterator, {
  value: Array.prototype.values,
  writable: true,
  enumerable: false,
  configurable: true,
});

function makeRuleList(arr: AnyCssRule[]): RuleList {
  Object.defineProperty(arr, "item", {
    value: function item(index: unknown) {
      const i = typeof index === "number" ? index : 0;
      return arr[i] || null;
    },
    configurable: true,
    enumerable: false,
    writable: true,
  });
  // SAFETY: defineProperty above installs item on this same Array.
  return arr as RuleList;
}

// Only a few style rules ever get children, so the empty list waits for the first use. Once made
// it stays: `cssRules` is the same object on every read.
function childRulesOf(rule: object): RuleList {
  const s = rs(rule);
  ensureStyleBodyParsed(rule as CSSRuleInterface, s);
  return (s.childRules ??= makeRuleList([]));
}

class CSSGroupingRuleCls extends CSSRuleInterface implements Idl.CSSGroupingRule {
  get cssRules(): RuleList | undefined {
    return childRulesOf(this);
  }
  insertRule(text: string, index?: number) {
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'insertRule': 1 argument required, but only 0 present.",
      );
    }
    const s = rs(this);
    const rules = childRulesOf(this);
    const i = index === undefined ? 0 : Number(index) >>> 0;
    if (i > rules.length) {
      throw new DOMException("Index out of bounds", "IndexSizeError");
    }
    const parsed = parseSingleRuleOrThrow(text);
    const kind = classifyRuleKind(parsed);
    if (kind === "import" || kind === "namespace") {
      throw new DOMException("Rule not allowed inside a grouping rule", "HierarchyRequestError");
    }
    const rule = constructRule(parsed, ruleOwner(s.parentSheet, this, s.onMutate));
    if (!rule) throw ruleSyntaxError(text);
    rules.splice(i, 0, rule);
    if (s.onMutate) s.onMutate(this);
    return i;
  }
  deleteRule(index: number) {
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'deleteRule': 1 argument required, but only 0 present.",
      );
    }
    const s = rs(this);
    const rules = childRulesOf(this);
    const i = Number(index) >>> 0;
    if (i >= rules.length) {
      throw new DOMException("Index out of bounds", "IndexSizeError");
    }
    rules.splice(i, 1);
    if (s.onMutate) s.onMutate(this);
  }
}

function ruleSyntaxError(text: unknown): DOMException {
  return new DOMException(
    "Failed to parse CSS rule: " + JSON.stringify(String(text == null ? "" : text)).slice(0, 80),
    "SyntaxError",
  );
}

class CSSConditionRuleCls extends CSSGroupingRuleCls {
  get conditionText(): string {
    return rs(this).conditionText || "";
  }
}
class CSSMediaRuleCls extends CSSConditionRuleCls {
  get media(): MediaListCls {
    return rs<"media">(this).media;
  }
  set media(v: string) {
    rs<"media">(this).media.mediaText = v == null ? "" : String(v);
  }
  get conditionText(): string {
    return rs<"media">(this).media.mediaText;
  }
}
class CSSSupportsRuleCls extends CSSConditionRuleCls {}
class CSSContainerRuleCls extends CSSConditionRuleCls {
  get containerName(): string {
    return rs(this).containerName || "";
  }
  get containerQuery(): string {
    return rs(this).containerQuery || "";
  }
}
class CSSLayerBlockRuleCls extends CSSGroupingRuleCls {
  get name(): string {
    return rs(this).name || "";
  }
}
class CSSLayerStatementRuleCls extends CSSRuleInterface {
  get nameList(): readonly string[] {
    return rs<"nameList">(this).nameList;
  }
}
const MARGIN_RULE_NAMES = new Set([
  "top-left-corner",
  "top-left",
  "top-center",
  "top-right",
  "top-right-corner",
  "bottom-left-corner",
  "bottom-left",
  "bottom-center",
  "bottom-right",
  "bottom-right-corner",
  "left-top",
  "left-middle",
  "left-bottom",
  "right-top",
  "right-middle",
  "right-bottom",
]);

function atKeywordNameOf(text: unknown): string | null {
  const s = String(text || "").trim();
  if (s[0] !== "@") return null;
  let name = "";
  for (let i = 1; i < s.length;) {
    const ch = s[i];
    if (/[a-zA-Z0-9_-]/.test(ch)) {
      name += ch;
      i++;
      continue;
    }
    if (ch !== "\\" || i + 1 >= s.length || /[\n\r\f]/.test(s[i + 1])) return null;
    i++;
    const hex = s.slice(i).match(/^[0-9a-fA-F]{1,6}/)?.[0];
    if (hex) {
      const cp = Number.parseInt(hex, 16);
      name +=
        cp === 0 || cp > 0x10ffff || (cp >= 0xd800 && cp <= 0xdfff)
          ? "\ufffd"
          : String.fromCodePoint(cp);
      i += hex.length;
      if (/[\t\n\f\r ]/.test(s[i] || "")) {
        i += s[i] === "\r" && s[i + 1] === "\n" ? 2 : 1;
      }
    } else {
      name += s[i++];
    }
  }
  return name ? name.toLowerCase() : null;
}

function marginRuleNameOf(selectorText: unknown): string | null {
  const name = atKeywordNameOf(selectorText);
  if (!name) return null;
  return MARGIN_RULE_NAMES.has(name) ? name : null;
}

class CSSPageRuleCls extends CSSGroupingRuleCls implements Idl.CSSPageRule {
  get selectorText() {
    return rs(this).selectorText || "";
  }
  // CSSOM: an invalid assignment is ignored outright (no throw); the
  // empty string is always valid (matches every page).
  set selectorText(v: string) {
    const canon = canonicalizePageSelectorListOrNull(v);
    if (canon === null) return;
    const s = rs(this);
    s.selectorText = canon;
    if (s.onMutate) s.onMutate(this);
  }
  get style() {
    return ruleStyleOf(this);
  }
  // [PutForwards=cssText]: the page assigns a string, typed here as the
  // attribute's type; String() converts whatever arrives.
  set style(v: Idl.CSSPageDescriptors) {
    ruleStyleOf(this).cssText = String(v == null ? "" : v);
  }
  // @page can only ever contain margin at-rules (css-page-3 §4.3) —
  // not the generic grouping-rule grammar CSSGroupingRuleCls.insertRule
  // implements, so this overrides rather than extends it. Duplicates
  // are allowed and document order is kept (WPT cssom/margin-003.html).
  insertRule(text: string, index?: number) {
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'insertRule': 1 argument required, but only 0 present.",
      );
    }
    const s = rs(this);
    const rules = childRulesOf(this);
    const i = index === undefined ? 0 : Number(index) >>> 0;
    if (i > rules.length) {
      throw new DOMException("Index out of bounds", "IndexSizeError");
    }
    const split = splitStylesheetRules(text);
    if (split.unbalanced || split.length !== 1 || split.trailingGarbage) {
      throw ruleSyntaxError(text);
    }
    const name = marginRuleNameOf(split[0].selectorText);
    if (!name) {
      throw new DOMException(
        "Only margin at-rules may be inserted into a @page rule",
        "SyntaxError",
      );
    }
    const owner = ruleOwner(s.parentSheet, this, s.onMutate);
    const rule = constructMarginRule(split[0], name, owner);
    rules.splice(i, 0, rule);
    if (s.onMutate) s.onMutate(this);
    return i;
  }
}

// One @top-left / @bottom-center / … margin at-rule nested in a
// CSSPageRule's cssRules (CSSOM type 9). `name` is the margin box name,
// lowercase, without the `@`.
class CSSMarginRuleCls extends CSSRuleInterface implements Idl.CSSMarginRule {
  get name() {
    return rs(this).name || "";
  }
  get style() {
    return ruleStyleOf(this);
  }
  set style(v: Idl.CSSStyleDeclaration) {
    ruleStyleOf(this).cssText = String(v == null ? "" : v);
  }
}
function constructMarginRule(parsed: ParsedRuleChunk, name: string, owner: RuleOwner): AnyCssRule {
  const rule: CSSMarginRuleCls = Object.create(CSSMarginRuleCls.prototype);
  ruleState.set(rule, {
    kind: "margin",
    typeNum: 9,
    ...owner,
    name,
    declText: parsed.declText || "",
    declContext: "style",
    serialize: serializeDeclarationRule,
    serializeForCascade: serializeDeclarationRuleForCascade,
  });
  return rule;
}

class CSSStyleRuleCls extends CSSGroupingRuleCls implements Idl.CSSStyleRule {
  get selectorText() {
    return rs<"selectorText">(this).selectorText;
  }
  set selectorText(v: string) {
    const s = rs(this);
    const canon = isNestedInStyleRule(s)
      ? canonicalizeNestedSelectorOrNull(String(v), s.parentSheet)
      : canonicalizeSelectorOrNull(v, s.parentSheet);
    if (canon === null) return;
    s.selectorText = canon;
    if (s.onMutate) s.onMutate(this);
  }
  get style() {
    return ruleStyleOf(this);
  }
  get styleMap() {
    let map = ruleStyleMaps.get(this);
    if (!map) {
      map = makeStylePropertyMap(ruleStyleOf(this));
      ruleStyleMaps.set(this, map);
    }
    return map;
  }
  // [PutForwards=cssText]: `rule.style = "a: b"` writes cssText.
  set style(v: Idl.CSSStyleProperties) {
    ruleStyleOf(this).cssText = String(v == null ? "" : v);
  }
}

class CSSNestedDeclarationsCls extends CSSRuleInterface {
  get style(): RuleStyleDecl {
    return ruleStyleOf(this);
  }
  set style(v: string) {
    ruleStyleOf(this).cssText = String(v == null ? "" : v);
  }
}

const ruleStyleMaps = new WeakMap<object, ReturnType<typeof makeStylePropertyMap>>();

class CSSImportRuleCls extends CSSRuleInterface implements Idl.CSSImportRule {
  get href() {
    return rs<"href">(this).href;
  }
  get media() {
    return rs<"media">(this).media;
  }
  // [PutForwards=mediaText]
  set media(v: Idl.MediaList) {
    rs<"media">(this).media.mediaText = v == null ? "" : String(v);
  }
  get styleSheet() {
    return rs(this).styleSheet || null;
  }
  get layerName() {
    return rs<"layerName">(this).layerName;
  }
  get supportsText() {
    return rs<"supportsText">(this).supportsText;
  }
}
class CSSFontFaceRuleCls extends CSSRuleInterface {
  get style(): RuleStyleDecl {
    return ruleStyleOf(this);
  }
  set style(v: string) {
    ruleStyleOf(this).cssText = String(v == null ? "" : v);
  }
}
class CSSFontPaletteValuesRuleCls extends CSSRuleInterface {
  get name(): string {
    return rs(this).name || "";
  }
  get fontFamily(): string {
    return rs<"declBag">(this).declBag.fontFamily || "";
  }
  get basePalette(): string {
    return rs<"declBag">(this).declBag.basePalette || "";
  }
  get overrideColors(): string {
    return rs<"declBag">(this).declBag.overrideColors || "";
  }
}
class CSSFontFeatureValuesRuleCls extends CSSRuleInterface {
  get fontFamily(): string {
    return rs(this).name || "";
  }
  set fontFamily(v: string) {
    const s = rs(this);
    s.name = String(v == null ? "" : v);
    if (s.onMutate) s.onMutate(this);
  }
  get annotation(): FeatureValuesMap {
    return rs<"features">(this).features.annotation;
  }
  get ornaments(): FeatureValuesMap {
    return rs<"features">(this).features.ornaments;
  }
  get stylistic(): FeatureValuesMap {
    return rs<"features">(this).features.stylistic;
  }
  get swash(): FeatureValuesMap {
    return rs<"features">(this).features.swash;
  }
  get characterVariant(): FeatureValuesMap {
    return rs<"features">(this).features["character-variant"];
  }
  get styleset(): FeatureValuesMap {
    return rs<"features">(this).features.styleset;
  }
}
class CSSNamespaceRuleCls extends CSSRuleInterface implements Idl.CSSNamespaceRule {
  get namespaceURI() {
    return rs(this).namespaceURI || "";
  }
  get prefix() {
    return rs(this).prefix || "";
  }
}
class CSSKeyframeRuleCls extends CSSRuleInterface implements Idl.CSSKeyframeRule {
  get keyText() {
    return rs(this).keyText || "";
  }
  set keyText(v: string) {
    const s = rs(this);
    s.keyText = String(v == null ? "" : v);
    if (s.onMutate) s.onMutate(this);
  }
  get style() {
    return ruleStyleOf(this);
  }
  set style(v: Idl.CSSStyleProperties) {
    ruleStyleOf(this).cssText = String(v == null ? "" : v);
  }
}
class CSSKeyframesRuleCls extends CSSRuleInterface implements Idl.CSSKeyframesRule {
  get name() {
    return rs(this).name || "";
  }
  set name(v: string) {
    const s = rs(this);
    s.name = String(v == null ? "" : v);
    if (s.onMutate) s.onMutate(this);
  }
  get cssRules(): RuleList {
    return rs<"childRules">(this).childRules;
  }
  get length() {
    return rs<"childRules">(this).childRules.length;
  }
  appendRule(text: string) {
    const s = rs<"childRules">(this);
    const split = splitStylesheetRules(String(text == null ? "" : text));
    // A keyframe block is `<keyframe-selector> { declarations }`, not a style
    // rule, so it must bypass selector canonicalization. Invalid text is
    // ignored, as CSSOM specifies.
    if (split.unbalanced || split.length !== 1 || split.trailingGarbage) return;
    const parsed = split[0];
    if (!parsed.selectorText) return;
    s.childRules.push(constructKeyframe(parsed, ruleOwner(s.parentSheet, this, s.onMutate)));
    syncKeyframeIndexes(this, s.childRules);
    if (s.onMutate) s.onMutate(this);
  }
  deleteRule(select: string) {
    const s = rs<"childRules">(this);
    const i = findKeyframeIndex(s.childRules, select);
    if (i >= 0) {
      s.childRules.splice(i, 1);
      syncKeyframeIndexes(this, s.childRules);
      if (s.onMutate) s.onMutate(this);
    }
  }
  findRule(select: string) {
    const s = rs<"childRules">(this);
    const i = findKeyframeIndex(s.childRules, select);
    const rule = i >= 0 ? s.childRules[i] : null;
    return rule instanceof CSSKeyframeRuleCls ? rule : null;
  }
}
function findKeyframeIndex(rules: AnyCssRule[], select: unknown): number {
  const want = String(select == null ? "" : select).replace(/\s+/g, "");
  for (let i = rules.length - 1; i >= 0; i--) {
    if (String(rules[i].keyText).replace(/\s+/g, "") === want) return i;
  }
  return -1;
}

// CSSKeyframesRule has an indexed getter over cssRules. The instances are
// plain objects, so the indexes are own getters kept in step with the list.
const keyframeIndexCounts = new WeakMap<object, number>();

function syncKeyframeIndexes(rule: CSSKeyframesRuleCls, rules: AnyCssRule[]): void {
  const previous = keyframeIndexCounts.get(rule) ?? 0;
  for (let i = rules.length; i < previous; i++) Reflect.deleteProperty(rule, String(i));
  // Existing getters read `rules[i]` on access, so appends only need getters
  // for the new indexes.
  for (let i = previous; i < rules.length; i++) {
    Object.defineProperty(rule, String(i), {
      get: () => rules[i],
      enumerable: true,
      configurable: true,
    });
  }
  keyframeIndexCounts.set(rule, rules.length);
}
class CSSUnknownRuleCls extends CSSRuleInterface {}

interface CounterStyleRuleDto {
  name: string;
  descriptors: Array<{ name: string; value: string }>;
}

function counterStyleDto(value: unknown): CounterStyleRuleDto | null {
  if (!value || typeof value !== "object") return null;
  const dto = value as Partial<CounterStyleRuleDto>;
  if (typeof dto.name !== "string" || !Array.isArray(dto.descriptors)) return null;
  for (const descriptor of dto.descriptors) {
    if (
      !descriptor ||
      typeof descriptor.name !== "string" ||
      typeof descriptor.value !== "string"
    ) {
      return null;
    }
  }
  return dto as CounterStyleRuleDto;
}

function parseCounterStyle(css: string, field = "", value = ""): CounterStyleRuleDto | null {
  if (!parseCounterStyleRule) return null;
  try {
    return counterStyleDto(parseCounterStyleRule(css, field, value));
  } catch {
    return null;
  }
}
const COUNTER_STYLE_IDL_TO_DESC: Record<string, string> = {
  system: "system",
  symbols: "symbols",
  additiveSymbols: "additive-symbols",
  negative: "negative",
  prefix: "prefix",
  suffix: "suffix",
  range: "range",
  pad: "pad",
  speakAs: "speak-as",
  fallback: "fallback",
};

class CSSCounterStyleRuleCls extends CSSRuleInterface {}
function defineCounterStyleAttribute(
  idlName: string,
  get: (self: CSSCounterStyleRuleCls) => string,
  set: (self: CSSCounterStyleRuleCls, v: unknown) => void,
) {
  const getter = function (this: CSSCounterStyleRuleCls) {
    return get(this);
  };
  const setter = function (this: CSSCounterStyleRuleCls, v: unknown) {
    set(this, v);
  };
  Object.defineProperty(getter, "name", { value: "get " + idlName, configurable: true });
  Object.defineProperty(setter, "name", { value: "set " + idlName, configurable: true });
  Object.defineProperty(CSSCounterStyleRuleCls.prototype, idlName, {
    configurable: true,
    enumerable: true,
    get: getter,
    set: setter,
  });
}
defineCounterStyleAttribute(
  "name",
  (self) => rs(self).name || "",
  (self, v) => {
    const st = rs(self);
    const parsed = parseCounterStyle(st.serialize(self), "name", String(v));
    if (!parsed) return;
    st.name = parsed.name;
    if (st.onMutate) st.onMutate(self);
  },
);
for (const idlName of Object.keys(COUNTER_STYLE_IDL_TO_DESC)) {
  const descName = COUNTER_STYLE_IDL_TO_DESC[idlName];
  defineCounterStyleAttribute(
    idlName,
    (self) => {
      const descriptors = rs(self).descriptors;
      if (!descriptors) throw new TypeError("Illegal invocation");
      return descriptors.get(descName) || "";
    },
    (self, v) => {
      const st = rs(self);
      const descriptors = st.descriptors;
      if (!descriptors) throw new TypeError("Illegal invocation");
      const parsed = parseCounterStyle(st.serialize(self), descName, String(v));
      if (!parsed) return;
      const next = parsed.descriptors.find((descriptor) => descriptor.name === descName);
      if (!next) return;
      descriptors.clear();
      for (const descriptor of parsed.descriptors) {
        descriptors.set(descriptor.name, descriptor.value);
      }
      if (st.onMutate) st.onMutate(self);
    },
  );
}

function constructCounterStyleRule(
  parsed: ParsedRuleChunk,
  owner: RuleOwner,
): CSSCounterStyleRuleCls | null {
  const parsedRule = parseCounterStyle(String(parsed.cssText || ""));
  if (!parsedRule) return null;

  const rule = Object.create(CSSCounterStyleRuleCls.prototype) as CSSCounterStyleRuleCls;
  const descriptors = new Map<string, string>();
  for (const descriptor of parsedRule.descriptors) {
    descriptors.set(descriptor.name, descriptor.value);
  }
  const st: RuleState = {
    kind: "counter-style",
    typeNum: 11,
    ...owner,
    name: parsedRule.name,
    descriptors,
    serialize() {
      const parts: string[] = [];
      for (const [k, v] of descriptors) parts.push(k + ": " + v + ";");
      return "@counter-style " + st.name + (parts.length ? " { " + parts.join(" ") + " }" : " { }");
    },
  };
  ruleState.set(rule, st);
  return rule;
}
function splitStylesheetRules(src: unknown): ParsedRuleList {
  const out = Object.assign([] as ParsedRuleChunk[], {
    trailingGarbage: "",
    unbalanced: false,
  });
  const text = String(src).replace(/\/\*[\s\S]*?\*\//g, "");
  const n = text.length;
  let i = 0;
  let chunkStart = 0;
  let depth = 0;
  let parenDepth = 0;
  let braceOpenAt = -1;
  let inStr = "";
  while (i < n) {
    const ch = text[i];
    if (inStr) {
      if (ch === "\\") {
        i += 2;
        continue;
      }
      if (ch === inStr) inStr = "";
      i++;
      continue;
    }
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === '"' || ch === "'") {
      inStr = ch;
      i++;
      continue;
    }
    if (ch === "(") {
      parenDepth++;
      i++;
      continue;
    }
    if (ch === ")" && parenDepth > 0) {
      parenDepth--;
      i++;
      continue;
    }
    if (ch === "{") {
      if (depth === 0) braceOpenAt = i;
      depth++;
      i++;
      continue;
    }
    if (ch === "}") {
      depth--;
      if (depth === 0 && braceOpenAt >= 0) {
        const selectorText = text.slice(chunkStart, braceOpenAt).trim();
        const declText = text.slice(braceOpenAt + 1, i).trim();
        const cssText = selectorText
          ? selectorText + " { " + declText + " }"
          : text.slice(chunkStart, i + 1).trim();
        out.push({ cssText, selectorText, declText });
        chunkStart = i + 1;
        braceOpenAt = -1;
      }
      i++;
      continue;
    }
    if (depth === 0 && parenDepth === 0 && ch === ";") {
      const raw = text.slice(chunkStart, i + 1).trim();
      if (raw) out.push({ cssText: raw, selectorText: "", declText: "" });
      chunkStart = i + 1;
    }
    i++;
  }
  // CSS Syntax closes every open block at EOF. Emit the trailing rule so a
  // stylesheet still exposes it (cssRules[0]), but keep `unbalanced` so strict
  // insertRule/appendRule callers reject the text.
  if (depth > 0 && braceOpenAt >= 0) {
    const selectorText = text.slice(chunkStart, braceOpenAt).trim();
    const declText = text.slice(braceOpenAt + 1).trim();
    const cssText = selectorText
      ? selectorText + " { " + declText + " }"
      : text.slice(chunkStart).trim() + "}";
    out.push({ cssText, selectorText, declText });
    chunkStart = n;
  }
  const tail = text.slice(chunkStart).trim();
  out.trailingGarbage = tail.length > 0 ? tail : "";
  out.unbalanced = depth !== 0 || parenDepth !== 0 || inStr !== "";
  return out;
}

function parseSingleRuleOrThrow(text: unknown): ParsedRuleChunk {
  const t = String(text == null ? "" : text);
  const split = splitStylesheetRules(t);
  if (split.unbalanced || split.length !== 1 || split.trailingGarbage) {
    throw ruleSyntaxError(t);
  }
  const parsed = split[0];
  const kind = classifyRuleKind(parsed);
  if (kind === "charset" || kind === "invalid" || kind === "margin") {
    throw ruleSyntaxError(t);
  }
  if (kind === "style" && canonicalizeSelectorOrNull(parsed.selectorText) === null) {
    throw new DOMException(
      "Failed to parse CSS rule: invalid selector '" + parsed.selectorText + "'",
      "SyntaxError",
    );
  }
  if (kind === "page" && canonicalizePageSelectorListOrNull(pagePreludeOf(parsed)) === null) {
    throw new DOMException(
      "Failed to parse CSS rule: invalid @page selector '" + parsed.selectorText + "'",
      "SyntaxError",
    );
  }
  return parsed;
}

function pagePreludeOf(parsed: ParsedRuleChunk): string {
  return String(parsed.selectorText || "")
    .replace(/^@page/i, "")
    .trim();
}

function ruleStyleStoreFactory() {
  return opts && typeof opts.createRuleStyleDeclaration === "function"
    ? opts.createRuleStyleDeclaration
    : null;
}

// Stands in for the engine's parsed block where that is missing or cannot read the text. It splits
// the declarations and checks no value.
class PlainBlock implements RuleStyleDeclarationStore {
  #data: Record<string, string> = Object.create(null);
  constructor(text: string) {
    this.setCssText(text);
  }
  setCssText(text: string): void {
    this.#data = Object.create(null);
    parseCssTextInto(text, this.#data);
  }
  cssText(): string {
    return serializeStyleData(this.#data);
  }
  cascadeText(): string {
    return this.cssText();
  }
  getPropertyValue(name: string): string {
    return this.#data[cssPropToCamel(name)] ?? "";
  }
  getPropertyPriority(): string {
    return "";
  }
  hasProperty(name: string): boolean {
    return cssPropToCamel(name) in this.#data;
  }
  setProperty(name: string, value: string): boolean {
    if (value === "") delete this.#data[cssPropToCamel(name)];
    else this.#data[cssPropToCamel(name)] = value;
    return true;
  }
  removeProperty(name: string): string {
    const old = this.getPropertyValue(name);
    delete this.#data[cssPropToCamel(name)];
    return old;
  }
  length(): number {
    return Object.keys(this.#data).length;
  }
  item(index: number): string {
    const key = Object.keys(this.#data)[index];
    return key === undefined ? "" : cssPropCamelToKebab(key);
  }
  free(): void {}
}

// Scripts that look at all rules read many properties of one and go on to the next. The blocks of
// the last few stay parsed, and none outlives the task, as each would keep its whole sheet.
const OPEN_BLOCKS_MAX = 32;
const openBlocks = new Map<RuleState, RuleStyleDeclarationStore>();
// The blocks that the page changed. They cannot come from the text again: a block writes its
// declarations in another order than it lists them.
const changedBlocks = new WeakMap<RuleState, RuleStyleDeclarationStore>();

function closeBlocks(): void {
  for (const block of openBlocks.values()) block.free();
  openBlocks.clear();
}

function parsedBlock(s: RuleState): RuleStyleDeclarationStore | undefined {
  return changedBlocks.get(s) ?? openBlocks.get(s);
}

function ruleBlock(rule: CSSRuleInterface): RuleStyleDeclarationStore {
  const s = unbuiltRuleState(rule);
  ensureStyleBodyParsed(rule, s);
  const parsed = parsedBlock(s);
  if (parsed) return parsed;
  if (openBlocks.size === 0) queueEngineMicrotask?.(closeBlocks);
  for (const [oldest, block] of openBlocks) {
    if (openBlocks.size < OPEN_BLOCKS_MAX) break;
    openBlocks.delete(oldest);
    block.free();
  }
  const block = openRuleStyleStore(s) ?? new PlainBlock(s.declText || "");
  openBlocks.set(s, block);
  return block;
}

function changeRuleBlock(
  rule: CSSRuleInterface,
  change: (block: RuleStyleDeclarationStore) => boolean,
): void {
  const s = unbuiltRuleState(rule);
  const block = ruleBlock(rule);
  if (!change(block)) return;
  changedBlocks.set(s, block);
  openBlocks.delete(s);
  if (s.onMutate) s.onMutate(rule);
}

// What `rule.style` shows. A page can hold one for each of thousands of rules, so it only knows its
// rule and looks up the rest.
class RuleStyle extends EditableStyle {
  readonly #rule: CSSRuleInterface;
  constructor(rule: CSSRuleInterface) {
    super();
    this.#rule = rule;
  }
  kind(): number {
    const { declContext } = unbuiltRuleState(this.#rule);
    if (declContext === "font-face") return IN_FONT_FACE_RULE;
    return declContext === "page" ? IN_PAGE_RULE : IN_STYLE_RULE;
  }
  cssText(): string {
    return ruleBlock(this.#rule).cssText();
  }
  setCssText(text: unknown): void {
    changeRuleBlock(this.#rule, (block) => {
      block.setCssText(String(text == null ? "" : text));
      return true;
    });
  }
  length(): number {
    return ruleBlock(this.#rule).length();
  }
  item(index: number): string {
    return ruleBlock(this.#rule).item(index);
  }
  getPropertyValue(name: unknown): string {
    return ruleBlock(this.#rule).getPropertyValue(String(name));
  }
  getPropertyPriority(name: unknown): string {
    return ruleBlock(this.#rule).getPropertyPriority(String(name));
  }
  setProperty(name: unknown, value: unknown, priority?: unknown): void {
    const text = value == null ? "" : String(value);
    const flag = priority == null ? "" : String(priority);
    changeRuleBlock(this.#rule, (block) => block.setProperty(String(name), text, flag));
  }
  removeProperty(name: unknown): string {
    let old = "";
    changeRuleBlock(this.#rule, (block) => {
      const had = block.hasProperty(String(name));
      old = block.removeProperty(String(name));
      return had;
    });
    return old;
  }
  parentRule(): CSSRuleInterface {
    return this.#rule;
  }
}

// The rule keeps the object, so expandos and maps keyed by it last as long as the rule. It is
// small, and a rule has none until the page reads `rule.style`.
function ruleStyleOf(rule: CSSRuleInterface): RuleStyleDecl {
  const s = rs(rule);
  if (!s.style) s.style = new RuleStyle(rule).declaration();
  return s.style;
}

function openRuleStyleStore(s: RuleState): RuleStyleDeclarationStore | null {
  const createStore = ruleStyleStoreFactory();
  if (!createStore) return null;
  try {
    return createStore(s.declContext || "style", s.declText || "", s.baseUrl);
  } catch {
    return null;
  }
}

// Scripts that copy a page read the text of every rule once, so a block that is parsed for it goes
// right away.
function declarationCssText(s: RuleState): string {
  const parsed = parsedBlock(s);
  if (parsed) return parsed.cssText();
  if (!s.declText) return "";
  const block = openRuleStyleStore(s) ?? new PlainBlock(s.declText || "");
  const text = block.cssText();
  block.free();
  return text;
}

// The author text is current until the page changes a declaration. Without the engine's parser the
// cascade gets the same reading of it that the page has.
function declarationCascadeText(s: RuleState): string {
  const changed = changedBlocks.get(s);
  if (changed) return changed.cascadeText();
  const text = s.declText || "";
  return ruleStyleStoreFactory() ? text : new PlainBlock(text).cascadeText();
}

function declarationRuleText(s: RuleState, declarations: string): string {
  let prelude = s.selectorText || "";
  if (s.kind === "keyframe") prelude = s.keyText || "";
  else if (s.kind === "margin") prelude = "@" + s.name;
  else if (s.kind === "font-face") prelude = "@font-face";
  return prelude + (declarations ? " { " + declarations + " }" : " { }");
}

// Shared by all rules through `this`: a closure per rule would keep the whole parsed chunk and
// cost more than the rule's own text.
function serializeDeclarationRule(this: RuleState): string {
  return declarationRuleText(this, declarationCssText(this));
}
function serializeDeclarationRuleForCascade(this: RuleState): string {
  return declarationRuleText(this, declarationCascadeText(this));
}

function ensureTrailingSemicolon(text: string): string {
  const trimmed = text.trim();
  if (!trimmed) return "";
  return trimmed.endsWith(";") ? trimmed : trimmed + ";";
}

function serializeNestedDeclarations(this: RuleState): string {
  return declarationCssText(this);
}
function serializeNestedDeclarationsForCascade(this: RuleState): string {
  return ensureTrailingSemicolon(declarationCascadeText(this));
}

function serializeStyleRule(this: RuleState, rule: CSSRuleInterface): string {
  ensureStyleBodyParsed(rule, this);
  const decls = declarationCssText(this);
  const lines: string[] = [];
  for (const c of this.childRules ?? []) {
    const text = String(c.cssText);
    if (text) lines.push(text);
  }
  const selector = this.selectorText || "";
  if (lines.length > 0) {
    const body = decls ? decls + "\n  " + lines.join("\n  ") : lines.join("\n  ");
    return selector + " {\n  " + body + "\n}";
  }
  return selector + (decls ? " { " + decls + " }" : " { }");
}

function serializeStyleRuleForCascade(this: RuleState): string {
  const selector = this.selectorText || "";
  if (unsplitBodyCount > 0 && unsplitStyleBodies.has(this)) {
    return selector + (this.declText ? " { " + this.declText + " }" : " { }");
  }
  const entries = cascadeEntries.get(this);
  if (entries) return serializeCascadeBlock(selector, this, entries, false);
  const decls = declarationCascadeText(this);
  const lines: string[] = [];
  for (const c of this.childRules ?? []) {
    const text = ruleTextForCascade(c);
    if (text) lines.push(text);
  }
  if (lines.length > 0) {
    const lead = ensureTrailingSemicolon(decls);
    const body = lead ? lead + "\n  " + lines.join("\n  ") : lines.join("\n  ");
    return selector + " {\n  " + body + "\n}";
  }
  return selector + (decls ? " { " + decls + " }" : " { }");
}

function serializeCascadeBlock(
  header: string,
  s: RuleState,
  entries: CascadeEntry[],
  isGroup: boolean,
): string {
  const mutatedLead = !isGroup && changedBlocks.has(s);
  let emittedLead = false;
  const lines: string[] = [];
  for (const entry of entries) {
    let text = "";
    if (typeof entry === "string") {
      text = entry;
    } else if ("lead" in entry) {
      if (!mutatedLead) text = entry.lead;
      else if (!emittedLead) {
        emittedLead = true;
        text = ensureTrailingSemicolon(declarationCascadeText(s));
      }
    } else {
      text = ruleTextForCascade(entry);
    }
    if (text) lines.push(text);
  }
  if (mutatedLead && !emittedLead) {
    const text = ensureTrailingSemicolon(declarationCascadeText(s));
    if (text) lines.unshift(text);
  }
  if (lines.length === 0) return header + (isGroup ? " {\n}" : " { }");
  return header + " {\n  " + lines.join("\n  ") + "\n}";
}

const KNOWN_AT_RULES = new Set([
  "media",
  "supports",
  "layer",
  "import",
  "namespace",
  "font-face",
  "font-palette-values",
  "font-feature-values",
  "keyframes",
  "-webkit-keyframes",
  "page",
  "charset",
  "scope",
  "property",
  "counter-style",
  "starting-style",
  "view-transition",
  "position-try",
  "document",
]);

function classifyRuleKind(parsed: ParsedRuleChunk): string {
  const sel = String(parsed.selectorText || "");
  const raw = String(parsed.cssText || "");
  if (marginRuleNameOf(sel)) return "margin";
  const at = (sel || raw).match(/^@([a-zA-Z-]+)/);
  if (!at) return sel ? "style" : "invalid";
  const name = at[1].toLowerCase();
  switch (name) {
    case "media":
      return "media";
    case "supports":
      return "supports";
    case "layer":
      return sel ? "layer-block" : "layer-statement";
    case "import":
      return "import";
    case "namespace":
      return "namespace";
    case "font-face":
      return "font-face";
    case "font-palette-values":
      return "font-palette-values";
    case "font-feature-values":
      return "font-feature-values";
    case "keyframes":
    case "-webkit-keyframes":
      return "keyframes";
    case "page":
      return "page";
    case "charset":
      return "charset";
    case "counter-style":
      return "counter-style";
    case "container":
      return "container";
    default:
      return KNOWN_AT_RULES.has(name) ? "unknown" : "invalid";
  }
}

function ruleTextForCascade(rule: AnyCssRule): string {
  const state = rs(rule);
  return state.serializeForCascade ? state.serializeForCascade(rule) : state.serialize(rule);
}

function serializeChildBlock(children: AnyCssRule[] | undefined, forCascade = false): string {
  if (!children || children.length === 0) return " {\n}";
  const lines: string[] = [];
  for (const c of children) {
    const text = forCascade ? ruleTextForCascade(c) : String(c.cssText);
    if (text) lines.push(text);
  }
  if (lines.length === 0) return " {\n}";
  return " {\n  " + lines.join("\n  ") + "\n}";
}

function parseChildRules(declText: string | undefined, owner: RuleOwner): RuleList {
  const out = makeRuleList([]);
  for (const p of splitStylesheetRules(declText || "")) {
    if (!isConstructibleRuleKind(classifyRuleKind(p))) continue;
    const rule = constructRule(p, owner);
    if (rule) out.push(rule);
  }
  return out;
}

function parseStyleBlockItems(
  body: string,
  childOwner: RuleOwner,
  declarationsAsNestedRules: boolean,
): { leadingDeclText: string; childRules: RuleList; cascade: CascadeEntry[] | null } {
  const leadingDecls: string[] = [];
  const pendingDecls: string[] = [];
  const childRules = makeRuleList([]);
  const cascade: CascadeEntry[] = [];
  let hasNested = declarationsAsNestedRules;
  let hasUnexposed = false;
  let pendingCascadeAt = -1;
  const flushLeading = () => {
    if (pendingDecls.length === 0) return;
    leadingDecls.push(...pendingDecls);
    cascade.push({ lead: ensureTrailingSemicolon(pendingDecls.join("; ")) });
    pendingDecls.length = 0;
    pendingCascadeAt = -1;
  };
  const flushPending = () => {
    if (pendingDecls.length === 0) return;
    if (!hasNested) {
      flushLeading();
      return;
    }
    const joined = pendingDecls.join("; ");
    pendingDecls.length = 0;
    const nd = constructNestedDeclarations(joined, childOwner);
    if (nd) childRules.push(nd);
    else hasUnexposed = true;
    const entry: CascadeEntry = nd ?? ensureTrailingSemicolon(joined);
    if (pendingCascadeAt >= 0 && pendingCascadeAt < cascade.length) {
      cascade.splice(pendingCascadeAt, 0, entry);
    } else {
      cascade.push(entry);
    }
    pendingCascadeAt = -1;
  };
  for (const item of scanStyleBlockItems(body)) {
    if (item.kind === "decl") {
      if (pendingDecls.length === 0) pendingCascadeAt = cascade.length;
      pendingDecls.push(item.text);
      continue;
    }
    let child: AnyCssRule | null = null;
    if (item.kind === "qualified") {
      const canon = canonicalizeNestedSelectorOrNull(item.prelude, childOwner.parentSheet);
      if (canon !== null) child = constructNestedStyleRule(canon, item.block, childOwner);
    } else {
      const chunk: ParsedRuleChunk = {
        cssText: item.raw,
        selectorText: item.prelude,
        declText: item.block,
      };
      const kind = classifyRuleKind(chunk);
      const group = GROUP_RULES[kind];
      if (group) child = constructGroupRule(group, chunk, { ...childOwner, kind });
    }
    if (!child) {
      if (!hasNested) flushLeading();
      hasUnexposed = true;
      cascade.push(item.raw);
      continue;
    }
    flushPending();
    hasNested = true;
    childRules.push(child);
    cascade.push(child);
  }
  flushPending();
  return {
    leadingDeclText: leadingDecls.join("; "),
    childRules,
    cascade: hasUnexposed ? cascade : null,
  };
}

function ensureStyleBodyParsed(rule: CSSRuleInterface, s: RuleState): void {
  if (unsplitBodyCount === 0 || !unsplitStyleBodies.delete(s)) return;
  unsplitBodyCount--;
  const childOwner: RuleOwner = {
    parentRule: rule,
    parentSheet: s.parentSheet,
    onMutate: s.onMutate,
    baseUrl: s.baseUrl,
  };
  const parsed = parseStyleBlockItems(s.declText || "", childOwner, false);
  s.declText = parsed.leadingDeclText;
  if (parsed.childRules.length > 0) s.childRules = parsed.childRules;
  if (parsed.cascade !== null) cascadeEntries.set(s, parsed.cascade);
}

function isConstructibleRuleKind(kind: string): boolean {
  return kind !== "charset" && kind !== "invalid" && kind !== "margin";
}

function ruleStyleBaseUrl(parentSheet: CSSStyleSheetCtor | null): string {
  // A constructed sheet's own base URL wins over its (null) href.
  const baseUrl = parentSheet ? sheetRecords.get(parentSheet)?.fields.baseUrl : null;
  if (baseUrl) return baseUrl;
  const href = parentSheet && (parentSheet as { href?: unknown }).href;
  if (typeof href === "string" && href) return href;
  return documentBaseUrl() || "about:blank";
}

function ruleOwner(
  parentSheet: CSSStyleSheetCtor | null,
  parentRule: CSSRuleInterface | null,
  onMutate: RuleListener | null,
): RuleOwner {
  return { parentRule, parentSheet, onMutate, baseUrl: ruleStyleBaseUrl(parentSheet) };
}

function documentBaseUrl(): string | undefined {
  const documentBase = ksGlobal.document && ksGlobal.document.baseURI;
  if (typeof documentBase === "string" && documentBase) return documentBase;
  return opts?.pageUrl || undefined;
}

// CSSStyleSheetInit.baseURL is parsed against the constructor document's
// base URL; a failure is a NotAllowedError, not a TypeError.
function resolveConstructedBaseUrl(raw: unknown): string | null {
  if (raw == null) return null;
  try {
    return new URL(String(raw), documentBaseUrl()).href;
  } catch {
    throw new DOMException(
      "Failed to construct 'CSSStyleSheet': the base URL is invalid",
      "NotAllowedError",
    );
  }
}

const CSS_WHITESPACE = /[ \t\n\r\f]/;

// The index just past the CSS string that starts at `start`.
function cssStringEnd(text: string, start: number): number {
  const quote = text[start];
  let i = start + 1;
  while (i < text.length) {
    if (text[i] === "\\") {
      i += 2;
      continue;
    }
    if (text[i] === quote) return i + 1;
    i++;
  }
  return text.length;
}

// The index of the `)` that closes a url( token whose argument starts at
// `start`, or null when the token is malformed.
function cssUrlTokenEnd(text: string, start: number): number | null {
  let i = start;
  while (i < text.length && CSS_WHITESPACE.test(text[i])) i++;
  const quote = text[i];
  if (quote === '"' || quote === "'") {
    const end = cssStringEnd(text, i);
    if (text[end - 1] !== quote) return null;
    let j = end;
    while (j < text.length && CSS_WHITESPACE.test(text[j])) j++;
    return text[j] === ")" ? j : null;
  }
  const close = text.indexOf(")", i);
  return close < 0 ? null : close;
}

// The absolute URL for a url() argument, or null when it is already absolute,
// is a same-document reference, or cannot be resolved (the author text stays).
function resolveCssUrl(argument: string, baseUrl: string): string | null {
  let value = argument.trim();
  const quote = value[0];
  if (quote === '"' || quote === "'") {
    if (value.length < 2 || value[value.length - 1] !== quote) return null;
    value = value.slice(1, -1);
  }
  // An escape can hide characters, so leave that value to the parser.
  if (value === "" || value.includes("\\") || value.startsWith("#")) return null;
  if (/^[a-z][a-z0-9+.-]*:/i.test(value) || value.startsWith("//")) return null;
  try {
    return new URL(value, baseUrl).href;
  } catch {
    return null;
  }
}

// CSSOM keeps a relative url() in cssText as authored, but the cascade resolves
// it against the sheet's base URL. A constructed sheet reaches the cascade as
// the text of a hidden <style>, which the engine parses against the document's
// base URL, so the sheet's own baseURL has to be applied to that text here.
function cssTextWithResolvedUrls(cssText: string, baseUrl: string): string {
  let out = "";
  let i = 0;
  while (i < cssText.length) {
    const ch = cssText[i];
    // Strings and comments keep their text verbatim, including any url( inside.
    if (ch === '"' || ch === "'") {
      const end = cssStringEnd(cssText, i);
      out += cssText.slice(i, end);
      i = end;
      continue;
    }
    if (ch === "/" && cssText[i + 1] === "*") {
      const close = cssText.indexOf("*/", i + 2);
      const end = close < 0 ? cssText.length : close + 2;
      out += cssText.slice(i, end);
      i = end;
      continue;
    }
    if (
      (ch === "u" || ch === "U") &&
      cssText.slice(i, i + 4).toLowerCase() === "url(" &&
      !/[\w-]/.test(i > 0 ? cssText[i - 1] : "")
    ) {
      const end = cssUrlTokenEnd(cssText, i + 4);
      if (end !== null) {
        const resolved = resolveCssUrl(cssText.slice(i + 4, end), baseUrl);
        if (resolved !== null) {
          out += 'url("' + resolved.replace(/["\\\n\r\f]/g, (c) => "\\" + c) + '")';
          i = end + 1;
          continue;
        }
      }
    }
    out += ch;
    i++;
  }
  return out;
}

// Whether author text can stand between other rules: a bracket, string or comment it leaves open
// would take in the rules behind it. Unsure cases count as open, which only costs a parse.
function closesWhatItOpens(text: string): boolean {
  const closers: string[] = [];
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "\\") i++;
    else if (ch === '"' || ch === "'") {
      const end = cssStringEnd(text, i);
      if (end === text.length || /[\n\r\f]/.test(text.slice(i, end))) return false;
      i = end - 1;
    } else if (ch === "/" && text[i + 1] === "*") return false;
    else if (ch === "(") closers.push(")");
    else if (ch === "[") closers.push("]");
    else if (ch === "{") closers.push("}");
    else if ((ch === ")" || ch === "]" || ch === "}") && closers.pop() !== ch) return false;
  }
  return closers.length === 0;
}

// Canonical text parses the rule, so it is only for text that cannot stand alone, or that hides a
// URL from cssTextWithResolvedUrls: behind an escape, or as a plain string in image-set().
function ruleTextForMirror(rule: AnyCssRule, baseUrl: string | null): string {
  const text = ruleTextForCascade(rule);
  const hidesUrl = baseUrl !== null && /\\|image-set\(/i.test(text);
  const own = hidesUrl || !closesWhatItOpens(text) ? rule.cssText : text;
  return baseUrl === null ? own : cssTextWithResolvedUrls(own, baseUrl);
}

function constructKeyframe(parsed: ParsedRuleChunk, owner: RuleOwner): CSSKeyframeRuleCls {
  const rule: CSSKeyframeRuleCls = Object.create(CSSKeyframeRuleCls.prototype);
  ruleState.set(rule, {
    kind: "keyframe",
    typeNum: 8,
    ...owner,
    keyText: String(parsed.selectorText || "").trim(),
    declText: parsed.declText || "",
    declContext: "keyframe",
    serialize: serializeDeclarationRule,
    serializeForCascade: serializeDeclarationRuleForCascade,
  });
  return rule;
}

function canonicalizeRuleSelector(_rule: CSSRuleInterface, s: RuleState): void {
  s.selectorText = canonicalizeSelectorOrNull(s.selectorText) ?? s.selectorText;
}

function constructNestedDeclarations(
  declText: string,
  owner: RuleOwner,
): CSSNestedDeclarationsCls | null {
  const trimmed = declText.trim();
  if (!trimmed) return null;
  const st: RuleState = {
    kind: "nested-declarations",
    typeNum: 0,
    ...owner,
    declText: trimmed,
    declContext: "style",
    style: undefined,
    serialize: serializeNestedDeclarations,
    serializeForCascade: serializeNestedDeclarationsForCascade,
  };
  const block = openRuleStyleStore(st) ?? new PlainBlock(trimmed);
  const count = block.length();
  block.free();
  if (count === 0) return null;
  const rule: CSSNestedDeclarationsCls = Object.create(CSSNestedDeclarationsCls.prototype);
  ruleState.set(rule, st);
  return rule;
}

// Spelled out, not spread: a sheet has thousands of these, and an object made with a spread
// keeps its fields in a second allocation.
function constructStyleRule(parsed: ParsedRuleChunk, owner: RuleOwner): CSSStyleRuleCls {
  const rule: CSSStyleRuleCls = Object.create(CSSStyleRuleCls.prototype);
  const body = parsed.declText || "";
  const state: RuleState = {
    kind: "style",
    typeNum: 1,
    parentRule: owner.parentRule,
    parentSheet: owner.parentSheet,
    onMutate: owner.onMutate,
    baseUrl: owner.baseUrl,
    build: canonicalizeRuleSelector,
    selectorText: parsed.selectorText || "",
    declText: body,
    declContext: "style",
    style: undefined,
    childRules: undefined,
    serialize: serializeStyleRule,
    serializeForCascade: serializeStyleRuleForCascade,
  };
  ruleState.set(rule, state);
  if (body.indexOf("{") >= 0) {
    unsplitStyleBodies.add(state);
    unsplitBodyCount++;
  }
  return rule;
}

function constructNestedStyleRule(
  selector: string,
  body: string,
  owner: RuleOwner,
): CSSStyleRuleCls {
  const rule: CSSStyleRuleCls = Object.create(CSSStyleRuleCls.prototype);
  const state: RuleState = {
    kind: "style",
    typeNum: 1,
    parentRule: owner.parentRule,
    parentSheet: owner.parentSheet,
    onMutate: owner.onMutate,
    baseUrl: owner.baseUrl,
    build: null,
    selectorText: selector,
    declText: body,
    declContext: "style",
    style: undefined,
    childRules: undefined,
    serialize: serializeStyleRule,
    serializeForCascade: serializeStyleRuleForCascade,
  };
  ruleState.set(rule, state);
  if (body.indexOf("{") >= 0) {
    unsplitStyleBodies.add(state);
    unsplitBodyCount++;
  }
  return rule;
}

interface GroupRuleClass {
  cls: { prototype: CSSGroupingRuleCls };
  typeNum: number;
}
const GROUP_RULES: Partial<Record<string, GroupRuleClass>> = {
  media: { cls: CSSMediaRuleCls, typeNum: 4 },
  supports: { cls: CSSSupportsRuleCls, typeNum: 12 },
  container: { cls: CSSContainerRuleCls, typeNum: 0 },
  "layer-block": { cls: CSSLayerBlockRuleCls, typeNum: 0 },
};

function groupRuleText(s: RuleState, forCascade: boolean): string {
  const prelude = s.media ? s.media.mediaText : s.conditionText;
  const keyword = s.kind === "layer-block" ? "layer" : s.kind;
  if (forCascade) {
    const entries = cascadeEntries.get(s);
    if (entries) {
      return serializeCascadeBlock(
        "@" + keyword + (prelude ? " " + prelude : ""),
        s,
        entries,
        true,
      );
    }
  }
  const children = serializeChildBlock(s.childRules, forCascade);
  return "@" + keyword + (prelude ? " " + prelude : "") + children;
}
function serializeGroupRule(this: RuleState): string {
  return groupRuleText(this, false);
}
function serializeGroupRuleForCascade(this: RuleState): string {
  return groupRuleText(this, true);
}

function buildGroupRule(rule: CSSRuleInterface, s: RuleState): void {
  const prelude = s.conditionText || "";
  const { parentSheet, onMutate, baseUrl } = s;
  if (s.kind === "media") s.media = makeMediaList(prelude, onMutate && (() => onMutate(rule)));
  if (s.kind === "container") {
    // An optional container name precedes the query, which starts with "(". Without a name, the
    // whole prelude is the query.
    const named = prelude.match(/^([_a-zA-Z-][\w-]*)\s+(?=\()/);
    s.containerName = named ? named[1] : "";
    s.containerQuery = named ? prelude.slice(named[0].length).trim() : prelude;
  }
  const childOwner = { parentRule: rule, parentSheet, onMutate, baseUrl };
  if (isNestedInStyleRule(s)) {
    const parsed = parseStyleBlockItems(s.declText || "", childOwner, true);
    s.childRules = parsed.childRules;
    if (parsed.cascade) cascadeEntries.set(s, parsed.cascade);
  } else {
    s.childRules = parseChildRules(s.declText, childOwner);
  }
  s.declText = undefined;
}

function constructGroupRule(
  group: GroupRuleClass,
  parsed: ParsedRuleChunk,
  base: RuleOwner & { kind: string },
): AnyCssRule {
  const rule: CSSGroupingRuleCls = Object.create(group.cls.prototype);
  const prelude = String(parsed.selectorText || "")
    .replace(/^@[a-z-]+/i, "")
    .trim();
  ruleState.set(rule, {
    ...base,
    typeNum: group.typeNum,
    build: buildGroupRule,
    conditionText: prelude,
    name: prelude,
    declText: parsed.declText,
    serialize: serializeGroupRule,
    serializeForCascade: serializeGroupRuleForCascade,
  });
  return rule;
}

function makeFeatureValuesMap(onMutateRef: { fn: (() => void) | null }) {
  const m = new Map<string, number[]>();
  const api: FeatureValuesMap = {
    get(k: string) {
      return m.get(String(k));
    },
    set(k: string, v: number | number[]) {
      const arr = Array.isArray(v) ? v.map(Number) : [Number(v)];
      m.set(String(k), arr);
      if (onMutateRef.fn) onMutateRef.fn();
      return api;
    },
    delete(k: string) {
      const deleted = m.delete(String(k));
      if (onMutateRef.fn) onMutateRef.fn();
      return deleted;
    },
    clear() {
      m.clear();
      if (onMutateRef.fn) onMutateRef.fn();
    },
    has(k: string) {
      return m.has(String(k));
    },
    get size() {
      return m.size;
    },
    forEach(cb, thisArg?: unknown) {
      m.forEach((v, k) => cb.call(thisArg, v, k, api));
    },
    entries() {
      return m.entries();
    },
    keys() {
      return m.keys();
    },
    values() {
      return m.values();
    },
    [Symbol.iterator]() {
      return m.entries();
    },
  };
  return { api, map: m };
}

const FEATURE_TYPES = [
  "annotation",
  "ornaments",
  "stylistic",
  "swash",
  "character-variant",
  "styleset",
];

// A keyframes name that is a CSS-wide keyword (or a reserved animation name)
// must serialize as a quoted string.
const RESERVED_KEYFRAMES_NAMES = new Set([
  "initial",
  "inherit",
  "unset",
  "revert",
  "revert-layer",
  "default",
  "none",
]);

function serializeKeyframesName(name: string): string {
  return RESERVED_KEYFRAMES_NAMES.has(name.toLowerCase()) ? cssString(name) : name;
}

function constructRule(parsed: ParsedRuleChunk, owner: RuleOwner): AnyCssRule | null {
  const kind = classifyRuleKind(parsed);
  if (kind === "style") return constructStyleRule(parsed, owner);
  const base = { kind, ...owner };
  const group = GROUP_RULES[kind];
  if (group) return constructGroupRule(group, parsed, base);

  const { parentSheet, onMutate } = owner;
  const sel = String(parsed.selectorText || "");
  const raw = String(parsed.cssText || "");
  const mk = <T extends object>(cls: { prototype: T }): T => Object.create(cls.prototype);

  if (kind === "layer-statement") {
    const rule = mk(CSSLayerStatementRuleCls);
    const names = raw
      .replace(/^@layer/i, "")
      .replace(/;\s*$/, "")
      .trim();
    const list = names
      ? names
          .split(",")
          .map((s: string) => s.trim())
          .filter(Boolean)
      : [];
    const st: RuleState = {
      ...base,
      typeNum: 0,
      nameList: Object.freeze(list.slice()),
      serialize() {
        return "@layer " + list.join(", ") + ";";
      },
    };
    ruleState.set(rule, st);
    return rule;
  }

  if (kind === "import") {
    const sup = extractImportSupports(raw);
    const m = sup.rest.match(
      /^@import\s+(?:url\(\s*(?:"([^"]*)"|'([^']*)'|([^)"']*))\s*\)|"([^"]*)"|'([^']*)')\s*(layer(?:\(([^)]*)\))?)?\s*(?:supports\(([\s\S]*?)\))?\s*([^;]*);?\s*$/i,
    );
    if (m) {
      const href =
        m[1] ?? m[2] ?? (m[3] !== undefined ? m[3].trim() : undefined) ?? m[4] ?? m[5] ?? "";
      const layerName = m[6] ? (m[7] !== undefined ? m[7].trim() : "") : null;
      const supportsText = sup.supportsText ?? (m[8] !== undefined ? m[8].trim() : null);
      const rule = mk(CSSImportRuleCls);
      const media = makeMediaList((m[9] || "").trim(), onMutate && (() => onMutate(rule)));
      // An @import rule's styleSheet is not constructable: replace() and
      // replaceSync() must reject with NotAllowedError even though the sheet
      // can still be inspected and mutated through insertRule.
      const importedSheet = makeImportedSheet(parentSheet, href, rule);
      const st: RuleState = {
        ...base,
        typeNum: 3,
        href,
        layerName,
        supportsText,
        media,
        styleSheet: importedSheet,
        serialize() {
          let out = "@import url(" + cssString(href) + ")";
          if (st.layerName !== null)
            out += st.layerName === "" ? " layer" : " layer(" + st.layerName + ")";
          if (st.supportsText !== null) out += " supports(" + st.supportsText + ")";
          const mt = media.mediaText;
          if (mt) out += " " + mt;
          return out + ";";
        },
      };
      ruleState.set(rule, st);
      return rule;
    }
  }

  if (kind === "namespace") {
    const m = raw.match(
      /^@namespace\s+(?:([a-zA-Z_][\w-]*)\s+)?(?:url\(\s*(?:"([^"]*)"|'([^']*)'|([^)"']*))\s*\)|"([^"]*)"|'([^']*)')\s*;?\s*$/i,
    );
    if (m) {
      const rule = mk(CSSNamespaceRuleCls);
      const uri =
        m[2] ?? m[3] ?? (m[4] !== undefined ? m[4].trim() : undefined) ?? m[5] ?? m[6] ?? "";
      const st: RuleState = {
        ...base,
        typeNum: 10,
        prefix: m[1] || "",
        namespaceURI: uri,
        serialize() {
          return "@namespace " + (st.prefix ? st.prefix + " " : "") + 'url("' + uri + '");';
        },
      };
      ruleState.set(rule, st);
      return rule;
    }
  }

  if (kind === "font-face") {
    const rule = mk(CSSFontFaceRuleCls);
    ruleState.set(rule, {
      ...base,
      typeNum: 5,
      declText: parsed.declText || "",
      declContext: "font-face",
      serialize: serializeDeclarationRule,
      serializeForCascade: serializeDeclarationRuleForCascade,
    });
    return rule;
  }

  if (kind === "font-palette-values") {
    const rule = mk(CSSFontPaletteValuesRuleCls);
    const declBag: Record<string, string> = Object.create(null);
    parseCssTextInto(parsed.declText || "", declBag);
    const st: RuleState = {
      ...base,
      typeNum: 0,
      name: sel.replace(/^@font-palette-values/i, "").trim(),
      declBag,
      serialize() {
        const parts: string[] = [];
        for (const k of Object.keys(declBag)) {
          parts.push(cssPropCamelToKebab(k) + ": " + declBag[k] + ";");
        }
        return (
          "@font-palette-values " +
          st.name +
          (parts.length ? " { " + parts.join(" ") + " }" : " { }")
        );
      },
    };
    ruleState.set(rule, st);
    return rule;
  }

  if (kind === "font-feature-values") {
    const rule = mk(CSSFontFeatureValuesRuleCls);
    const onMutateRef: { fn: (() => void) | null } = { fn: null };
    const features: Record<string, FeatureValuesMap> = {};
    for (const t of FEATURE_TYPES) features[t] = makeFeatureValuesMap(onMutateRef).api;
    for (const p of splitStylesheetRules(String(parsed.declText || ""))) {
      const fm = String(p.selectorText || "").match(/^@([a-zA-Z-]+)$/);
      if (!fm || !FEATURE_TYPES.includes(fm[1].toLowerCase())) continue;
      const target = features[fm[1].toLowerCase()];
      for (const decl of String(p.declText || "").split(";")) {
        const colon = decl.indexOf(":");
        if (colon <= 0) continue;
        const name = decl.slice(0, colon).trim();
        const nums = decl
          .slice(colon + 1)
          .trim()
          .split(/\s+/)
          .map(Number)
          .filter((n: number) => !Number.isNaN(n));
        if (name && nums.length) target.set(name, nums);
      }
    }
    onMutateRef.fn = onMutate && (() => onMutate(rule));
    const st: RuleState = {
      ...base,
      typeNum: 14,
      name: sel.replace(/^@font-feature-values/i, "").trim(),
      features,
      serialize() {
        const blocks: string[] = [];
        for (const t of FEATURE_TYPES) {
          const map = features[t];
          if (!map.size) continue;
          const entries: string[] = [];
          map.forEach((v: number[], k: string) => entries.push(k + ": " + v.join(" ") + ";"));
          blocks.push("@" + t + " { " + entries.join(" ") + " }");
        }
        return (
          "@font-feature-values " +
          st.name +
          (blocks.length ? " { " + blocks.join(" ") + " }" : " { }")
        );
      },
    };
    ruleState.set(rule, st);
    return rule;
  }

  if (kind === "keyframes") {
    const rule = mk(CSSKeyframesRuleCls);
    const st: RuleStateWith<"childRules"> = {
      ...base,
      typeNum: 7,
      name: sel.replace(/^@(-webkit-)?keyframes/i, "").trim(),
      childRules: makeRuleList([]),
      serialize() {
        return (
          "@keyframes " + serializeKeyframesName(st.name || "") + serializeChildBlock(st.childRules)
        );
      },
      serializeForCascade() {
        return (
          "@keyframes " +
          serializeKeyframesName(st.name || "") +
          serializeChildBlock(st.childRules, true)
        );
      },
    };
    ruleState.set(rule, st);
    for (const p of splitStylesheetRules(String(parsed.declText || ""))) {
      if (!p.selectorText) continue;
      st.childRules.push(constructKeyframe(p, { ...owner, parentRule: rule }));
    }
    syncKeyframeIndexes(rule, st.childRules);
    return rule;
  }

  if (kind === "page") {
    const canonSel = canonicalizePageSelectorListOrNull(pagePreludeOf(parsed));
    if (canonSel === null) return null;
    const rule = mk(CSSPageRuleCls);
    const declParts: string[] = [];
    const childRules = makeRuleList([]);
    const pageBody = splitStylesheetRules(parsed.declText || "");
    for (const part of pageBody) {
      const marginName = marginRuleNameOf(part.selectorText);
      if (marginName) {
        childRules.push(constructMarginRule(part, marginName, { ...owner, parentRule: rule }));
      } else if (!part.selectorText && !/^@/.test(String(part.cssText || "").trim())) {
        declParts.push(String(part.cssText));
      }
    }
    if (pageBody.trailingGarbage && !/^@/.test(pageBody.trailingGarbage)) {
      declParts.push(pageBody.trailingGarbage);
    }
    const pageText = (declText: string, forCascade: boolean): string => {
      const parts: string[] = [];
      if (declText) parts.push(declText);
      for (const c of childRules)
        parts.push(forCascade ? ruleTextForCascade(c) : String(c.cssText));
      const body = parts.join(" ");
      return (
        "@page" +
        (st.selectorText ? " " + st.selectorText : "") +
        (body ? " { " + body + " }" : " { }")
      );
    };
    const st: RuleState = {
      ...base,
      typeNum: 6,
      selectorText: canonSel,
      declText: declParts.join(" "),
      declContext: "page",
      childRules,
      serialize() {
        return pageText(declarationCssText(st), false);
      },
      serializeForCascade() {
        return pageText(declarationCascadeText(st), true);
      },
    };
    ruleState.set(rule, st);
    return rule;
  }

  if (kind === "counter-style") {
    return constructCounterStyleRule(parsed, owner);
  }

  const rule = mk(CSSUnknownRuleCls);
  const st: RuleState = {
    ...base,
    typeNum: 0,
    serialize() {
      if (sel) {
        const d = String(parsed.declText || "")
          .replace(/\s+/g, " ")
          .trim();
        return sel + (d ? " { " + d + " }" : " { }");
      }
      return raw.replace(/\s+/g, " ").trim();
    },
  };
  ruleState.set(rule, st);
  return rule;
}

function makeMediaList(initialText?: unknown, onMutate?: (() => void) | null): MediaListCls {
  return new MediaListCls(MEDIA_LIST_TOKEN, initialText, onMutate ?? null);
}
function securityError(message: string): Error {
  try {
    return new ksGlobal.DOMException(message, "SecurityError");
  } catch {
    return Object.assign(new Error(message), { name: "SecurityError" });
  }
}

// Returns the first rule kind before `end` that forbids inserting `kind`
// there, or null when the position is valid.
function ruleKindBefore(rules: AnyCssRule[], end: number, kind: string): string | null {
  for (let j = 0; j < end; j++) {
    const k = ruleState.get(rules[j])?.kind;
    if (!k) continue;
    if (kind === "import" && (k === "import" || k === "charset" || k === "layer-statement")) {
      continue;
    }
    if (
      kind === "namespace" &&
      (k === "import" || k === "charset" || k === "layer-statement" || k === "namespace")
    ) {
      continue;
    }
    return k;
  }
  return null;
}

// CSSOM "insert a CSS rule": @import must precede every rule except @charset
// and @layer statements; @namespace must precede every rule except those and
// other @namespace rules.
// https://drafts.csswg.org/cssom/#insert-a-css-rule
function assertRuleOrder(
  rules: AnyCssRule[],
  i: number,
  kind: string,
  rejectImport: boolean,
): void {
  // An imported sheet has no document of its own, so it cannot import another.
  if (rejectImport && kind === "import") {
    throw new DOMException(
      "@import rules are not allowed inside an imported sheet",
      "HierarchyRequestError",
    );
  }
  if ((kind === "import" || kind === "namespace") && ruleKindBefore(rules, i, kind)) {
    throw new DOMException(
      "@" + kind + " rules must precede other rules in the sheet",
      "HierarchyRequestError",
    );
  }
}

function insertSheetRule(
  rules: AnyCssRule[],
  sheet: CSSStyleSheetCtor,
  text: unknown,
  index: unknown,
  rejectImport: boolean,
  onMutate: (() => void) | null,
): number {
  // index defaults to 0, not the length.
  const i = index === undefined ? 0 : Number(index) >>> 0;
  if (i > rules.length) {
    throw new DOMException("Index out of bounds", "IndexSizeError");
  }
  const parsed = parseSingleRuleOrThrow(text);
  assertRuleOrder(rules, i, classifyRuleKind(parsed), rejectImport);
  const rule = constructRule(parsed, ruleOwner(sheet, null, onMutate));
  if (!rule) throw ruleSyntaxError(text);
  rules.splice(i, 0, rule);
  if (onMutate) onMutate();
  return i;
}

function deleteSheetRule(rules: AnyCssRule[], index: unknown, onMutate: (() => void) | null): void {
  const i = Number(index) >>> 0;
  if (i >= rules.length) {
    throw new DOMException("Index out of bounds", "IndexSizeError");
  }
  rules.splice(i, 1);
  if (onMutate) onMutate();
}

function makeStyleSheetStub(ownerNode: Element | ParsedElement | null): CSSStyleSheetCtor {
  const id = ownerNode && typeof ownerNode._id === "number" ? ownerNode._id : -1;
  if (ownerNode && id >= 0) {
    const cached = sheetCache.get(ownerNode);
    if (cached && !isReplacedSheet(cached)) return cached;
  }
  const isStyleEl = !!(ownerNode && ownerNode.tagName === "STYLE");
  const isLinkEl = !!(ownerNode && ownerNode.tagName === "LINK");
  const rules: AnyCssRule[] = [];
  Object.defineProperty(rules, "item", {
    value: function item(index: unknown) {
      const i = typeof index === "number" ? index : 0;
      return rules[i] || null;
    },
    configurable: true,
    enumerable: false,
    writable: true,
  });
  // SAFETY: the non-enumerable item method above completes this Array's RuleList view.
  const cssRules = rules as RuleList;

  let lastParsedText: string | null = null;
  let lastStyleEpoch = -1;
  let mirrorTextId = -1;
  function readStyleEpoch() {
    return typeof dom.styleTextEpoch === "function" ? dom.styleTextEpoch() : -1;
  }
  function readNodeText() {
    if (!isStyleEl || id < 0) return "";
    try {
      return String(dom.textContent(id) || "");
    } catch {
      return "";
    }
  }
  // Made from the rules when an edit needs it: a text kept per rule would build every rule of a
  // sheet that is only read.
  function rulesText() {
    return rules.map((rule) => ruleTextForCascade(rule)).join("\n");
  }
  // Stylo reads <style> text, so CSSOM edits must be mirrored into the wasm child. The rules are
  // read outside the try block, so an error in one of them is not lost.
  function mirrorRules() {
    if (!(isStyleEl && id >= 0)) return;
    const text = rulesText();
    const wasDisabled = disabledToKeep();
    try {
      writeMirrorText(text);
      lastParsedText = text;
      lastStyleEpoch = readStyleEpoch();
      bumpMutationSeq();
    } catch {}
    keepDisabled(wasDisabled);
  }
  function writeMirrorText(text: string) {
    // Reuse the unwrapped mirror node to avoid leaving detached nodes in Blitz's slab.
    const children = dom.childIds(id);
    const reusable =
      mirrorTextId >= 0 &&
      children.length === 1 &&
      children[0] === mirrorTextId &&
      !hasLiveWrapper(mirrorTextId);
    if (reusable) {
      if (text) {
        dom.setNodeText(mirrorTextId, text);
      } else {
        dom.removeNode(mirrorTextId);
        dropUnwrappedSubtrees([mirrorTextId]);
        mirrorTextId = -1;
      }
      return;
    }
    for (const cid of children) dom.removeNode(cid);
    dropUnwrappedSubtrees(children);
    mirrorTextId = -1;
    if (text) {
      mirrorTextId = dom.createTextNode(text);
      dom.appendChildNode(id, mirrorTextId);
    }
  }
  function writeDisabled(disabled: boolean) {
    if (id < 0 || typeof dom.setStyleSheetDisabled !== "function") return;
    try {
      if (dom.setStyleSheetDisabled(id, disabled)) bumpMutationSeq("style");
    } catch {}
  }
  function readDisabled(): boolean | undefined {
    if (id < 0 || typeof dom.styleSheetDisabled !== "function") return undefined;
    try {
      return dom.styleSheetDisabled(id);
    } catch {
      return undefined;
    }
  }
  // To the engine a new text is a new sheet with a state of its own, but an edit through the CSSOM
  // changes this one. Null for most sheets: asking makes the engine parse, which edits put off.
  function disabledToKeep(): boolean | null {
    const { disabled, title } = styleSheetFields(sheet);
    return disabled || title ? (readDisabled() ?? disabled) : null;
  }
  function keepDisabled(state: boolean | null) {
    if (state !== null) writeDisabled(state);
  }
  function readLinkLoad() {
    return typeof dom.linkedSheetLoad === "function" ? dom.linkedSheetLoad(id) : 0;
  }
  function readStyleGeneration() {
    return typeof dom.styleSheetGeneration === "function" ? dom.styleSheetGeneration(id) : 0;
  }
  let ownLoad = isLinkEl ? readLinkLoad() : 0;
  const ownGeneration = isStyleEl ? readStyleGeneration() : 0;
  // Every load of a link makes a new sheet, and the link has none before the first and while it is
  // disabled. The page can hold the old one, which then is out of use. A detached `<style>` gets
  // another generation too, and its old sheet is out of use the same way.
  function isReplaced(): boolean {
    if (isStyleEl) return readStyleGeneration() !== ownGeneration;
    if (!isLinkEl) return false;
    const load = readLinkLoad();
    if (ownLoad === 0) ownLoad = load;
    return load !== 0 && load !== ownLoad;
  }
  let hasLinkRules = false;
  // The page has no text of a linked sheet to write to, so the engine gets the one rule that
  // changed. It asks for all rules on the first edit, because it keeps none until then. A
  // `<style>` sends its edits the same way and keeps its text as the author wrote it.
  function sendRuleEdit(index: number, removed: number, rule: AnyCssRule | null): boolean {
    const text = rule ? ruleTextForMirror(rule, null) : undefined;
    let isSent = false;
    try {
      isSent = dom.spliceLinkedRule(id, index, removed, text);
    } catch {}
    if (!isSent && typeof dom.setLinkedRules === "function") {
      const texts = rules.map((each) => ruleTextForMirror(each, null));
      try {
        isSent = dom.setLinkedRules(id, texts);
      } catch {}
    }
    if (isSent) bumpMutationSeq("style");
    return isSent;
  }
  function sendLinkedEdit(index: number, removed: number, rule: AnyCssRule | null) {
    // The list belongs to a sheet that is out of use, or is empty as its text never arrived. Both
    // would replace the rules that the link has now.
    if (!hasLinkRules || isReplaced()) return;
    sendRuleEdit(index, removed, rule);
  }
  // Whether the engine took the edit. A `<style>` without one falls back to writing its text.
  function sendStyleEdit(index: number, removed: number, rule: AnyCssRule | null): boolean {
    if (id < 0) return false;
    if (isReplaced()) return true;
    const wasDisabled = disabledToKeep();
    if (!sendRuleEdit(index, removed, rule)) return false;
    keepDisabled(wasDisabled);
    // The engine counts its own edits of the sheet, not a change of the text node.
    lastStyleEpoch = readStyleEpoch();
    return true;
  }
  function linkedRuleChanged(changed: CSSRuleInterface) {
    let top = changed;
    let parent = unbuiltRuleState(top).parentRule;
    while (parent) {
      top = parent;
      parent = unbuiltRuleState(top).parentRule;
    }
    const index = rules.indexOf(top);
    if (index < 0) return;
    if (isLinkEl) sendLinkedEdit(index, 1, top);
    else if (!sendStyleEdit(index, 1, top)) mirrorRules();
  }
  const onRuleChange: RuleListener = isLinkEl || isStyleEl ? linkedRuleChanged : mirrorRules;
  function reparseFromText(text: string) {
    rules.length = 0;
    mirrorTextId = -1;
    const owner = ruleOwner(sheet, null, onRuleChange);
    for (const p of splitStylesheetRules(text)) {
      if (!isConstructibleRuleKind(classifyRuleKind(p))) continue;
      const rule = constructRule(p, owner);
      if (rule) rules.push(rule);
    }
    lastParsedText = text;
  }
  function syncFromLink(strict: boolean) {
    if (id < 0 || !getExternalSheetRules || hasLinkRules || isReplaced()) return;
    let res;
    try {
      res = getExternalSheetRules(id);
    } catch {
      return;
    }
    if (!res) return;
    if (res.state === "denied") {
      if (strict) {
        throw securityError(
          "Failed to access rules of 'CSSStyleSheet': the stylesheet is " +
            "cross-origin and was not fetched with CORS",
        );
      }
      return;
    }
    if (res.state !== "clean") return;
    reparseFromText(String(res.text || ""));
    hasLinkRules = true;
  }
  function syncFromDom(strict = false) {
    if (isLinkEl) return syncFromLink(strict);
    if (!isStyleEl) return;
    const epoch = readStyleEpoch();
    if (lastStyleEpoch >= 0 && epoch === lastStyleEpoch) return;
    const cur = readNodeText();
    const expected = lastParsedText ?? rulesText();
    if (cur !== expected) {
      reparseFromText(cur);
    } else {
      lastParsedText = cur;
    }
    lastStyleEpoch = readStyleEpoch();
  }
  // href is the <link>'s resolved URL, or the raw attribute when it doesn't
  // resolve; an inline <style> has none.
  const href = (() => {
    if (!isLinkEl || typeof ownerNode.getAttribute !== "function") return null;
    const raw = ownerNode.getAttribute("href");
    if (!raw) return null;
    try {
      const g = ksGlobal;
      const base = (g.document && g.document.baseURI) || (g.location ? g.location.href : "");
      return new URL(raw, base || undefined).href;
    } catch {
      return raw;
    }
  })();
  // Mutators write all rules to the text of a `<style>`, and send the changed one of a `<link>`.
  // They sync first, to see direct text edits and to keep the SecurityError of opaque sheets.
  const backend: CSSStyleSheetBackend = {
    cssRules() {
      syncFromDom();
      return cssRules;
    },
    insertRule(text, index) {
      // Synchronizing first also preserves SecurityError for opaque linked sheets.
      syncFromDom(true);
      // index defaults to 0, not the length.
      const i = index === undefined ? 0 : Number(index) >>> 0;
      if (i > rules.length) {
        throw new DOMException("Index out of bounds", "IndexSizeError");
      }
      const parsed = parseSingleRuleOrThrow(text);
      assertRuleOrder(rules, i, classifyRuleKind(parsed), false);
      const rule = constructRule(parsed, ruleOwner(sheet, null, onRuleChange));
      if (!rule) throw ruleSyntaxError(text);
      const isAppend = i === rules.length;
      rules.splice(i, 0, rule);
      if (isLinkEl) {
        sendLinkedEdit(i, 0, rule);
        return i;
      }
      if (isStyleEl && sendStyleEdit(i, 0, rule)) return i;
      if (
        isAppend &&
        isStyleEl &&
        id >= 0 &&
        mirrorTextId >= 0 &&
        !hasLiveWrapper(mirrorTextId) &&
        typeof dom.appendNodeText === "function"
      ) {
        const serialized = ruleTextForCascade(rule);
        const wasDisabled = disabledToKeep();
        try {
          const suffix = rules.length > 1 ? "\n" + serialized : serialized;
          if (dom.appendNodeText(mirrorTextId, suffix)) {
            lastParsedText = null;
            lastStyleEpoch = readStyleEpoch();
            bumpMutationSeq();
            keepDisabled(wasDisabled);
            return i;
          }
        } catch {}
      }
      mirrorRules();
      return i;
    },
    deleteRule(index) {
      syncFromDom(true);
      const i = Number(index) >>> 0;
      if (i >= rules.length) {
        throw new DOMException("Index out of bounds", "IndexSizeError");
      }
      rules.splice(i, 1);
      if (isLinkEl) sendLinkedEdit(i, 1, null);
      else if (!isStyleEl || !sendStyleEdit(i, 1, null)) mirrorRules();
    },
    disabledChanged() {
      if (!isReplaced()) writeDisabled(styleSheetFields(sheet).disabled);
    },
    isDisabled: () => (isReplaced() ? undefined : readDisabled()),
    isReplaced,
    // CSSOM: replaceSync() and replace() are only allowed on constructed stylesheets.
    // https://drafts.csswg.org/cssom/#dom-cssstylesheet-replacesync
    replaceSync(_text) {
      throw new DOMException(
        "Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.",
        "NotAllowedError",
      );
    },
    replace(_text) {
      return Promise.reject(
        new DOMException(
          "Failed to execute 'replace' on 'CSSStyleSheet': Can't call replace on non-constructed CSSStyleSheets.",
          "NotAllowedError",
        ),
      );
    },
  };
  // The sheet's media list starts from the owner's `media` attribute and
  // writes mutations back to it. Attribute writes made elsewhere are picked up
  // lazily by `sheet.media`, so the attribute and MediaList stay live both ways.
  const readMediaAttr = () =>
    ownerNode && typeof ownerNode.getAttribute === "function"
      ? ownerNode.getAttribute("media") || ""
      : "";
  let lastMediaAttr = readMediaAttr();
  const media = makeMediaList(lastMediaAttr, () => {
    if (!ownerNode || typeof ownerNode.setAttribute !== "function") return;
    try {
      lastMediaAttr = media.mediaText;
      ownerNode.setAttribute("media", media.mediaText);
    } catch {}
  });
  const syncMedia = () => {
    const next = readMediaAttr();
    if (next === lastMediaAttr) return;
    lastMediaAttr = next;
    mediaListResync.get(media)?.(next);
  };
  // The backing state is in sheetRecords; this stub uses the public prototype.
  const sheet = Object.create(CSSStyleSheetCtor.prototype) as CSSStyleSheetCtor;
  sheetRecords.set(sheet, {
    fields: {
      ownerNode: ownerNode || null,
      href,
      title:
        ownerNode && typeof ownerNode.getAttribute === "function"
          ? ownerNode.getAttribute("title") || null
          : null,
      media,
      disabled: false,
      ownerRule: null,
      parentStyleSheet: null,
      baseUrl: null,
    },
    backend,
    syncMedia,
  });
  if (ownerNode && id >= 0) sheetCache.set(ownerNode, sheet);
  return sheet;
}

// StyleSheet's attributes for one sheet. The code that builds a sheet
// fills them in (styleSheetFields); the page only reads them, except
// disabled.
interface StyleSheetFields {
  ownerNode: Element | ParsedElement | null;
  href: string | null;
  title: string | null;
  media: MediaListCls;
  disabled: boolean;
  ownerRule: CSSRuleInterface | null;
  parentStyleSheet: CSSStyleSheetCtor | null;
  // The base URL for a constructed sheet's relative URLs; null for document sheets.
  baseUrl: string | null;
}
// Where a CSSStyleSheet's rule operations go: a document sheet mirrors
// its rules into the owning <style>, a constructed sheet into the hidden
// <style>s of the documents that adopt it.
interface CSSStyleSheetBackend {
  cssRules(): RuleList;
  insertRule(text: unknown, index: unknown): number;
  deleteRule(index: unknown): void;
  replaceSync(text: unknown): void;
  replace(text: unknown): Promise<Idl.CSSStyleSheet>;
  attachMirror?(styleEl: Element): void;
  detachMirror?(styleEl: Element): void;
  disabledChanged?(): void;
  // The state that the engine has, undefined while the owner has no sheet there. It is not always
  // the one that a script set: a sheet can start out disabled.
  isDisabled?(): boolean | undefined;
  // Whether the owner has another sheet by now, which only happens to links. Each load gives them
  // a new one.
  isReplaced?(): boolean;
}
interface SheetRecord {
  fields: StyleSheetFields;
  backend: CSSStyleSheetBackend;
  // Re-reads the owner element's `media` attribute before `sheet.media` is read,
  // so an attribute write shows up without recreating the sheet.
  syncMedia?: () => void;
}
const sheetRecords = new WeakMap<object, SheetRecord>();

function sheetRecord(sheet: object): SheetRecord {
  const record = sheetRecords.get(sheet);
  if (!record) throw new TypeError("Illegal invocation");
  return record;
}

function styleSheetFields(sheet: object): StyleSheetFields {
  return sheetRecord(sheet).fields;
}

function isReplacedSheet(sheet: object): boolean {
  return sheetRecord(sheet).backend.isReplaced?.() ?? false;
}

// The sheet of a link that was disabled is no longer associated with the document. The page may
// hold it, but its ownerNode is null, and the link gets a new one when it is enabled again.
interface DisabledLinkOwner {
  tagName: string;
  hasAttribute(name: string): boolean;
}
function isDisabledLinkOwner(owner: unknown): boolean {
  if (!owner || typeof owner !== "object") return false;
  const el = owner as Partial<DisabledLinkOwner>;
  return (
    el.tagName === "LINK" && typeof el.hasAttribute === "function" && el.hasAttribute("disabled")
  );
}

// The adoptedStyleSheets binding mirrors a constructed sheet's rules into a
// hidden <style> per adopting document or shadow root.
// https://drafts.csswg.org/cssom/#dom-documentorshadowroot-adoptedstylesheets
// Only constructed sheets can be adopted; each is checked before any is set.
function assertAdoptableSheet(value: unknown): asserts value is Idl.CSSStyleSheet {
  const record = value && typeof value === "object" ? sheetRecords.get(value) : undefined;
  if (!record) {
    throw new TypeError("Failed to set 'adoptedStyleSheets': an entry is not a CSSStyleSheet");
  }
  if (!record.backend.attachMirror) {
    throw new DOMException(
      "Failed to set 'adoptedStyleSheets': can't adopt a non-constructed stylesheet",
      "NotAllowedError",
    );
  }
}

export function toAdoptedSheets(value: unknown): Idl.CSSStyleSheet[] {
  if (value == null || typeof (value as Iterable<unknown>)[Symbol.iterator] !== "function") {
    throw new TypeError("Failed to set 'adoptedStyleSheets': the value is not iterable");
  }
  const sheets = Array.from(value as Iterable<unknown>);
  for (const sheet of sheets) assertAdoptableSheet(sheet);
  // SAFETY: assertAdoptableSheet narrows every entry to a CSSStyleSheet.
  return sheets as Idl.CSSStyleSheet[];
}

function attachSheetMirror(sheet: object, styleEl: Element): void {
  sheetRecords.get(sheet)?.backend.attachMirror?.(styleEl);
}
function detachSheetMirror(sheet: object, styleEl: Element): void {
  sheetRecords.get(sheet)?.backend.detachMirror?.(styleEl);
}

// StyleSheet has no constructor; CSSStyleSheet passes this.
const STYLE_SHEET_TOKEN = Symbol("kitesurfStyleSheet");

class StyleSheetCls implements Idl.StyleSheet {
  constructor(token?: symbol) {
    if (token !== STYLE_SHEET_TOKEN) throw new TypeError("Illegal constructor");
  }
  get type() {
    return "text/css";
  }
  get href() {
    return styleSheetFields(this).href;
  }
  get ownerNode(): StyleSheetFields["ownerNode"] {
    const owner = styleSheetFields(this).ownerNode;
    return isDisabledLinkOwner(owner) || isReplacedSheet(this) ? null : owner;
  }
  get parentStyleSheet() {
    return styleSheetFields(this).parentStyleSheet;
  }
  get title() {
    return styleSheetFields(this).title;
  }
  get media() {
    const record = sheetRecord(this);
    record.syncMedia?.();
    return record.fields.media;
  }
  // [PutForwards=mediaText]
  set media(v: Idl.MediaList) {
    styleSheetFields(this).media.mediaText = String(v == null ? "" : v);
  }
  get disabled() {
    const { backend, fields } = sheetRecord(this);
    return backend.isDisabled?.() ?? fields.disabled;
  }
  set disabled(v: boolean) {
    const record = sheetRecord(this);
    if (this.disabled === !!v) return;
    record.fields.disabled = !!v;
    record.backend.disabledChanged?.();
  }
}

interface SheetMirror {
  element: WeakRef<Element>;
  // The text node that the sheet wrote, or -1 while the mirror is empty. A tail insert appends to
  // it, so the rules that are there do not cross to the engine again.
  textId: number;
}
type SheetMirrors = Map<number, SheetMirror>;

// A sheet outlives the components that adopt it. Holding a mirror would keep the removed tree
// around it, so a sheet only knows the mirrors that something else keeps.
const mirrorFinalizer =
  typeof FinalizationRegistry !== "undefined"
    ? new FinalizationRegistry(({ mirrors, id }: { mirrors: SheetMirrors; id: number }) => {
        mirrors.delete(id);
      })
    : null;

function writeMirror(mirror: SheetMirror, text: string, mediaText: string): void {
  const styleEl = mirror.element.deref();
  if (!styleEl) return;
  try {
    styleEl.textContent = text;
    mirror.textId = text ? (dom.childIds(styleEl._id)[0] ?? -1) : -1;
    if ((styleEl.getAttribute("media") ?? "") === mediaText) return;
    if (mediaText) styleEl.setAttribute("media", mediaText);
    else styleEl.removeAttribute("media");
  } catch {}
}

// Whether the text could go behind the mirror's own. A page that changed the mirror, holds its
// text node or observes it gets the full write instead, with the nodes and records it had before.
function appendToMirror(mirror: SheetMirror, text: string): boolean {
  const styleEl = mirror.element.deref();
  if (!styleEl) return true;
  const { textId } = mirror;
  if (textId < 0 || typeof dom.appendNodeText !== "function") return false;
  if (hasLiveWrapper(textId) || hasChildListObserver(styleEl._id)) return false;
  try {
    const children = dom.childIds(styleEl._id);
    if (children.length !== 1 || children[0] !== textId) return false;
    if (!dom.appendNodeText(textId, text)) return false;
  } catch {
    return false;
  }
  bumpMutationSeq("text");
  return true;
}

// Constructed sheets have no owner; adoption mirrors them into hidden
// `<style>` elements. `replace()` drops `@import`. The mirror's `media`
// attribute carries the sheet's MediaList so the cascade gates it, and
// relative `url()` tokens resolve against `baseURL`.
class CSSStyleSheetCtor extends StyleSheetCls implements Idl.CSSStyleSheet {
  constructor(options?: Idl.CSSStyleSheetInit) {
    super(STYLE_SHEET_TOKEN);
    const rules = makeRuleList([]);
    const ruleTexts: string[] = [];
    const mirrors: SheetMirrors = new Map();
    const fields: StyleSheetFields = {
      ownerNode: null,
      href: null,
      title: null,
      // A media mutation re-gates every adopting mirror. The callback runs only
      // from the public MediaList mutators, never from the initial parse.
      media: makeMediaList(options && options.media != null ? String(options.media) : "", () =>
        syncMirrors(),
      ),
      disabled: !!(options && options.disabled),
      ownerRule: null,
      parentStyleSheet: null,
      baseUrl: resolveConstructedBaseUrl(options && options.baseURL),
    };
    // A disabled sheet stays adopted but leaves the cascade, so its mirrors hold no rules. The rule
    // texts have absolute URLs: a mirror is parsed against the document's base URL, not baseURL.
    const mirrorText = () => (fields.disabled ? "" : ruleTexts.join("\n"));
    const syncMirrors = () => {
      if (mirrors.size === 0) return;
      const text = mirrorText();
      for (const mirror of mirrors.values()) writeMirror(mirror, text, fields.media.mediaText);
    };
    const appendToMirrors = (ruleText: string) => {
      if (fields.disabled) return;
      let text: string | null = null;
      for (const mirror of mirrors.values()) {
        if (appendToMirror(mirror, "\n" + ruleText)) continue;
        text ??= mirrorText();
        writeMirror(mirror, text, fields.media.mediaText);
      }
    };
    const rerender = () => {
      for (let idx = 0; idx < rules.length; idx++) {
        ruleTexts[idx] = ruleTextForMirror(rules[idx], fields.baseUrl);
      }
      ruleTexts.length = rules.length;
      syncMirrors();
    };
    const backend: CSSStyleSheetBackend = {
      cssRules: () => rules,
      insertRule: (text, index) => {
        const i = index === undefined ? 0 : Number(index) >>> 0;
        if (i > rules.length) {
          throw new DOMException("Index out of bounds", "IndexSizeError");
        }
        const parsed = parseSingleRuleOrThrow(text);
        // Constructed sheets reject @import outright per CSSOM.
        if (classifyRuleKind(parsed) === "import") {
          throw new DOMException(
            "@import rules are not allowed in constructed stylesheets",
            "SyntaxError",
          );
        }
        const rule = constructRule(parsed, ruleOwner(this, null, rerender));
        if (!rule) throw ruleSyntaxError(text);
        const ruleText = ruleTextForMirror(rule, fields.baseUrl);
        const isAppend = i === rules.length;
        rules.splice(i, 0, rule);
        ruleTexts.splice(i, 0, ruleText);
        if (isAppend) appendToMirrors(ruleText);
        else syncMirrors();
        return i;
      },
      deleteRule: (index) => {
        const i = Number(index) >>> 0;
        if (i >= rules.length) {
          throw new DOMException("Index out of bounds", "IndexSizeError");
        }
        rules.splice(i, 1);
        ruleTexts.splice(i, 1);
        syncMirrors();
      },
      replaceSync: (text) => {
        rules.length = 0;
        ruleTexts.length = 0;
        const owner = ruleOwner(this, null, rerender);
        for (const p of splitStylesheetRules(String(text == null ? "" : text))) {
          const k = classifyRuleKind(p);
          // @import is disallowed in constructed sheets; drop it (and
          // non-rules) during replace instead of throwing mid-way.
          if (k === "import" || !isConstructibleRuleKind(k)) continue;
          const rule = constructRule(p, owner);
          if (rule) {
            rules.push(rule);
            ruleTexts.push(ruleTextForMirror(rule, fields.baseUrl));
          }
        }
        syncMirrors();
      },
      replace: (text) => {
        try {
          backend.replaceSync(text);
        } catch (e) {
          return Promise.reject(e);
        }
        return Promise.resolve(this);
      },
      attachMirror(styleEl) {
        const id = styleEl._id;
        const mirror = { element: new WeakRef(styleEl), textId: -1 };
        mirrors.set(id, mirror);
        if (mirrorFinalizer) registerFinalizationHeld(mirrorFinalizer, styleEl, { mirrors, id });
        // Push the current rules now so the cascade sees them on the next paint,
        // gated by the sheet's media list.
        writeMirror(mirror, mirrorText(), fields.media.mediaText);
      },
      detachMirror(styleEl) {
        mirrors.delete(styleEl._id);
      },
      disabledChanged: rerender,
    };
    sheetRecords.set(this, { fields, backend });
  }
  get ownerRule() {
    return styleSheetFields(this).ownerRule;
  }
  // [SameObject]: the list keeps its identity across reads.
  get cssRules(): RuleList {
    return sheetRecord(this).backend.cssRules();
  }
  get rules(): RuleList {
    return this.cssRules;
  }
  insertRule(rule: string, index?: number) {
    return sheetRecord(this).backend.insertRule(rule, index);
  }
  deleteRule(index: number) {
    sheetRecord(this).backend.deleteRule(index);
  }
  replace(text: string) {
    return sheetRecord(this).backend.replace(text);
  }
  replaceSync(text: string) {
    sheetRecord(this).backend.replaceSync(text);
  }
  // Legacy aliases: addRule returns -1, and removeRule's index defaults
  // to 0 instead of being required.
  addRule(selector?: string, style?: string, index?: number) {
    const sel = selector === undefined ? "undefined" : String(selector);
    const body = style === undefined || style === null ? "" : String(style);
    const i =
      index === undefined ? sheetRecord(this).backend.cssRules().length : Number(index) >>> 0;
    this.insertRule(sel + " { " + body + " }", i);
    return -1;
  }
  removeRule(index?: number) {
    this.deleteRule(index === undefined ? 0 : index);
  }
}

// The styleSheet of an @import rule is a normal, non-constructed sheet. It has
// no owner node, but it is associated with the importing document, so the
// constructable-sheet-only replace()/replaceSync() reject it.
function makeImportedSheet(
  parentSheet: CSSStyleSheetCtor | null,
  href: string,
  ownerRule: CSSRuleInterface,
): CSSStyleSheetCtor {
  const rules = makeRuleList([]);
  const fields: StyleSheetFields = {
    ownerNode: null,
    href,
    title: null,
    media: makeMediaList(""),
    disabled: false,
    ownerRule,
    parentStyleSheet: parentSheet || null,
    baseUrl: null,
  };
  const sheet = Object.create(CSSStyleSheetCtor.prototype) as CSSStyleSheetCtor;
  const backend: CSSStyleSheetBackend = {
    cssRules: () => rules,
    insertRule(text, index) {
      return insertSheetRule(rules, sheet, text, index, true, null);
    },
    deleteRule(index) {
      deleteSheetRule(rules, index, null);
    },
    replaceSync() {
      throw new DOMException(
        "Failed to execute 'replaceSync' on 'CSSStyleSheet': Can't call replaceSync on non-constructed CSSStyleSheets.",
        "NotAllowedError",
      );
    },
    replace() {
      return Promise.reject(
        new DOMException(
          "Failed to execute 'replace' on 'CSSStyleSheet': Can't call replace on non-constructed CSSStyleSheets.",
          "NotAllowedError",
        ),
      );
    },
  };
  sheetRecords.set(sheet, { fields, backend });
  return sheet;
}

const CSSOM_GLOBALS = {
  CSSRule: CSSRuleInterface,
  CSSGroupingRule: CSSGroupingRuleCls,
  CSSConditionRule: CSSConditionRuleCls,
  CSSMediaRule: CSSMediaRuleCls,
  CSSSupportsRule: CSSSupportsRuleCls,
  CSSContainerRule: CSSContainerRuleCls,
  CSSStyleRule: CSSStyleRuleCls,
  CSSNestedDeclarations: CSSNestedDeclarationsCls,
  CSSImportRule: CSSImportRuleCls,
  CSSFontFaceRule: CSSFontFaceRuleCls,
  CSSFontPaletteValuesRule: CSSFontPaletteValuesRuleCls,
  CSSFontFeatureValuesRule: CSSFontFeatureValuesRuleCls,
  CSSLayerBlockRule: CSSLayerBlockRuleCls,
  CSSLayerStatementRule: CSSLayerStatementRuleCls,
  CSSNamespaceRule: CSSNamespaceRuleCls,
  CSSPageRule: CSSPageRuleCls,
  CSSMarginRule: CSSMarginRuleCls,
  CSSKeyframesRule: CSSKeyframesRuleCls,
  CSSKeyframeRule: CSSKeyframeRuleCls,
  CSSCounterStyleRule: CSSCounterStyleRuleCls,
  CSSStyleDeclaration: CSSStyleDeclarationCls,
  MediaList: MediaListCls,
  StyleSheet: StyleSheetCls,
  CSSStyleSheet: CSSStyleSheetCtor,
} as const;
for (const [n, C] of Object.entries(CSSOM_GLOBALS) as Array<[string, { prototype: object }]>) {
  Object.defineProperty(C, "name", { value: n, configurable: true });
  Object.defineProperty(C.prototype, Symbol.toStringTag, {
    value: n,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

interface AdoptedStyleSheets {
  sheets: Idl.CSSStyleSheet[];
  hasSheets(): boolean;
  isMirror(node: unknown): boolean;
  // Put every mirror back at the end of its root, in array order.
  reattach(): void;
}

// adoptedStyleSheets is an ObservableArray. Its proxy reconciles membership
// changes by creating/removing hidden `<style>` mirrors in the adopting root;
// those real nodes appear in styleSheets and participate in the paint cascade,
// after the root's own sheets and in array order.
function makeAdoptedStyleSheets(root?: ShadowRootImpl): AdoptedStyleSheets {
  const arr: Idl.CSSStyleSheet[] = [];
  const mirrors = new WeakMap<object, Element>();
  const mirrorNodes = new WeakSet<object>();
  let reattaching = false;
  function mirrorParent(): NodeBase | null {
    if (root) return root;
    const doc = liveDocument();
    // The document's mirrors sit at the end of <body> so adopted sheets come
    // after regular <style>/<link> sheets in cascade order.
    return doc.body || doc.documentElement;
  }
  function ensureMirror(sheet: Idl.CSSStyleSheet) {
    if (!sheet || typeof sheet !== "object") return;
    if (mirrors.has(sheet)) return;
    const wasReattaching = reattaching;
    reattaching = true;
    try {
      const styleEl = createElementInternal("style");
      styleEl.setAttribute("data-ks-adopted", "");
      mirrorNodes.add(styleEl);
      mirrors.set(sheet, styleEl);
      const parent = mirrorParent();
      if (parent) parent.appendChild(styleEl);
      attachSheetMirror(sheet, styleEl);
    } catch {
    } finally {
      reattaching = wasReattaching;
    }
  }
  // A child-list replacement (innerHTML, textContent, replaceChildren) on the
  // root removes its mirrors; a removed one is replaced by a fresh mirror. The
  // mirrors are real children, visible in childNodes, until blitz-dom can feed
  // a shadow root's cascade without a node.
  function reattach() {
    if (arr.length === 0 || reattaching) return;
    const parent = mirrorParent();
    if (!parent) return;
    reattaching = true;
    try {
      const orderedSheets = new Set<Idl.CSSStyleSheet>();
      const ordered = new Set<Element>();
      for (const sheet of arr) {
        if (mirrors.get(sheet)?.parentNode !== parent) {
          dropMirror(sheet);
          ensureMirror(sheet);
        }
        // Duplicate entries take their last position in the adoptedStyleSheets cascade.
        orderedSheets.delete(sheet);
        orderedSheets.add(sheet);
        const styleEl = mirrors.get(sheet);
        if (styleEl) {
          ordered.delete(styleEl);
          ordered.add(styleEl);
        }
      }
      // Recreate mirrors on reorder so core registers stylesheets in cascade order.
      if (endsWith(parent, ordered)) return;
      for (const sheet of orderedSheets) dropMirror(sheet);
      for (const sheet of orderedSheets) ensureMirror(sheet);
    } finally {
      reattaching = false;
    }
  }
  function dropMirror(sheet: Idl.CSSStyleSheet) {
    const styleEl = mirrors.get(sheet);
    if (!styleEl) return;
    mirrors.delete(sheet);
    try {
      detachSheetMirror(sheet, styleEl);
      if (styleEl.parentNode) styleEl.parentNode.removeChild(styleEl);
    } catch {}
  }
  function reconcile(prevSet: Set<Idl.CSSStyleSheet>, nextSet: Set<Idl.CSSStyleSheet>) {
    for (const s of prevSet) if (!nextSet.has(s)) dropMirror(s);
    for (const s of nextSet) if (!prevSet.has(s)) ensureMirror(s);
    reattach();
  }
  function snapshotSet(a: readonly Idl.CSSStyleSheet[]) {
    const s = new Set<Idl.CSSStyleSheet>();
    for (const x of a) if (x != null) s.add(x);
    return s;
  }
  // ObservableArray elements are own data properties of the backing array:
  // writes never go through [[Set]], so an Array.prototype numeric accessor
  // installed by the page is never invoked (WebIDL observable array).
  function copyOwnElements(target: Idl.CSSStyleSheet[], source: readonly Idl.CSSStyleSheet[]) {
    target.length = 0;
    for (let i = 0; i < source.length; i++) {
      const desc = Object.getOwnPropertyDescriptor(source, i);
      if (!desc || !("value" in desc)) continue;
      Object.defineProperty(target, i, {
        value: desc.value,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }
    target.length = source.length;
  }
  function ownCopy(a: readonly Idl.CSSStyleSheet[]): Idl.CSSStyleSheet[] {
    const copy: Idl.CSSStyleSheet[] = [];
    copyOwnElements(copy, a);
    return copy;
  }
  function assertAdoptableEntries(a: readonly Idl.CSSStyleSheet[]) {
    for (let i = 0; i < a.length; i++) {
      const desc = Object.getOwnPropertyDescriptor(a, i);
      if (desc && "value" in desc) assertAdoptableSheet(desc.value);
    }
  }
  // Hoisted so the mutators below can return the observable proxy itself, which
  // is the receiver the page sees, instead of the raw backing array.
  let proxy: Idl.CSSStyleSheet[];
  proxy = new Proxy(
    arr,
    objAssign(objCreate(null), {
      get(t, prop, recv) {
        const mut = [
          "push",
          "pop",
          "shift",
          "unshift",
          "splice",
          "reverse",
          "sort",
          "fill",
          "copyWithin",
        ];
        if (typeof prop === "string" && mut.indexOf(prop) >= 0) {
          return function (...args: unknown[]) {
            const prev = snapshotSet(t);
            // The mutator runs on a prototype-less copy: applying it to `t`
            // would write indexes through [[Set]] and could run an
            // Array.prototype setter instead of defining an element.
            const next = ownCopy(t);
            Object.setPrototypeOf(next, null);
            // SAFETY: the allowlist above restricts this lookup to Array mutators.
            const mutator = Reflect.get(Array.prototype, prop) as Function;
            const out: unknown = mutator.apply(next, args);
            // In-place mutation still has to reject non-constructed sheets; the
            // backing array stays untouched when it does.
            assertAdoptableEntries(next);
            copyOwnElements(t, next);
            reconcile(prev, snapshotSet(t));
            // reverse/sort/fill/copyWithin return their receiver: hand back the
            // proxy, not the prototype-less copy or the raw backing array.
            return out === next ? proxy : out;
          };
        }
        return Reflect.get(t, prop, recv);
      },
      set(t, prop, value, recv) {
        const prev = snapshotSet(t);
        if (isIndexKey(prop)) {
          assertAdoptableSheet(value);
          // Define the element rather than assign it, so Array.prototype's
          // numeric setters are bypassed.
          Object.defineProperty(t, prop, {
            value,
            writable: true,
            enumerable: true,
            configurable: true,
          });
          reconcile(prev, snapshotSet(t));
          return true;
        }
        const ok = Reflect.set(t, prop, value, recv);
        if (ok) reconcile(prev, snapshotSet(t));
        return ok;
      },
      deleteProperty(t, prop) {
        const prev = snapshotSet(t);
        const ok = Reflect.deleteProperty(t, prop);
        if (ok) reconcile(prev, snapshotSet(t));
        return ok;
      },
    } satisfies ProxyHandler<Idl.CSSStyleSheet[]>),
  );
  markPageProxy(proxy);
  return {
    sheets: proxy,
    hasSheets: () => arr.length > 0,
    isMirror: (node: unknown) => typeof node === "object" && node !== null && mirrorNodes.has(node),
    reattach,
  };
}

function endsWith(parent: NodeBase, tail: Set<Element>): boolean {
  const children = parent.childNodes;
  let index = children.length - tail.size;
  if (index < 0) return false;
  for (const node of tail) {
    if (children[index++] !== node) return false;
  }
  return true;
}
const documentAdoptedStyleSheets = makeAdoptedStyleSheets();
export const adoptedStyleSheets = documentAdoptedStyleSheets.sheets;
// The document's mirrors are real children of <body> (or the root), so a child-list replacement
// there removes them. Rebuild them after the replacement that removed them.
getInternals().documentChildrenReplaced = (node) => {
  if (!documentAdoptedStyleSheets.hasSheets()) return;
  const doc = liveDocument();
  if (node === doc.body || node === doc.documentElement) {
    documentAdoptedStyleSheets.reattach();
  }
};
// Replacing or removing <body> on documentElement drops the mirrors that lived inside it.
getInternals().documentRootChildrenChanged = (node, removed) => {
  if (!documentAdoptedStyleSheets.hasSheets()) return;
  if (documentAdoptedStyleSheets.isMirror(removed)) return;
  const target = node as NodeBase;
  if (target.nodeType === 1 && target.parentNode === liveDocument()) {
    documentAdoptedStyleSheets.reattach();
  }
};

// A live list, as browsers return: a reference taken before a sheet is inserted sees it, so a
// loader polling a saved `document.styleSheets` for its link ends. Contents refresh per mutation.
function makeStyleSheetList(): ItemList<CSSStyleSheetCtor> {
  let cached: CSSStyleSheetCtor[] | null = null;
  let cachedSeq = -1;
  const current = (): CSSStyleSheetCtor[] => {
    const seq = ksState().mutationSeq | 0;
    if (cached === null || cachedSeq !== seq) {
      cached = collectStyleSheets();
      cachedSeq = seq;
    }
    return cached;
  };
  const target: CSSStyleSheetCtor[] = [];
  Object.defineProperty(target, "item", {
    value: function item(index: unknown) {
      const i = typeof index === "number" ? index : 0;
      return current()[i] || null;
    },
    configurable: true,
    enumerable: false,
    writable: true,
  });
  const proxy = new Proxy(target, {
    get(t, prop, receiver) {
      if (prop === "length") return current().length;
      if (typeof prop === "string" && /^\d+$/.test(prop)) return current()[+prop];
      return Reflect.get(t, prop, receiver);
    },
    has(t, prop) {
      if (typeof prop === "string" && /^\d+$/.test(prop)) return +prop < current().length;
      return Reflect.has(t, prop);
    },
    set(t, prop, value, receiver) {
      if (prop === "length" || (typeof prop === "string" && /^\d+$/.test(prop))) return false;
      return Reflect.set(t, prop, value, receiver);
    },
    ownKeys(t) {
      return Array.from(new Set([...current().map((_, i) => String(i)), ...Reflect.ownKeys(t)]));
    },
    getOwnPropertyDescriptor(t, prop) {
      if (typeof prop === "string" && /^\d+$/.test(prop)) {
        const sheet = current()[+prop];
        return sheet === undefined
          ? undefined
          : { value: sheet, writable: false, enumerable: true, configurable: true };
      }
      return Reflect.getOwnPropertyDescriptor(t, prop);
    },
  });
  markPageProxy(proxy);
  // SAFETY: item is installed on the proxied Array. Verified by cssom-rule-interfaces.e2e.test.ts.
  return proxy as ItemList<CSSStyleSheetCtor>;
}

function collectStyleSheets(): CSSStyleSheetCtor[] {
  const list: CSSStyleSheetCtor[] = [];
  try {
    const ids = Array.from(dom.querySelectorAll("style, link"));
    for (const nid of ids) {
      const node = elementFor(nid);
      if (!node) continue;
      // styleSheetOfNode omits adopted-sheet mirrors, which are real <style>
      // children exposed only through adoptedStyleSheets.
      const sheet = styleSheetOfNode(node);
      if (sheet) list.push(sheet);
    }
  } catch {}
  return list;
}

// A <style>, or a <link> whose rel tokens include stylesheet. Adopted-sheet
// mirrors are real <style> children of the root but are not its own sheets.
function styleSheetOfNode(node: Element): CSSStyleSheetCtor | null {
  if (node.tagName === "STYLE") {
    return node.hasAttribute("data-ks-adopted") ? null : makeStyleSheetStub(node);
  }
  if (node.tagName === "LINK") {
    const rel = (node.getAttribute("rel") || "").toLowerCase();
    if (!rel.split(/\s+/).includes("stylesheet")) return null;
    // A disabled link's sheet is not associated with the document, so it is
    // absent from styleSheets until the attribute is removed again.
    return node.hasAttribute("disabled") ? null : makeStyleSheetStub(node);
  }
  return null;
}

function validateToken(token: unknown, fnName: string): string {
  const s = String(token);
  if (s.length === 0) {
    throw new DOMException(fnName + ": token cannot be the empty string", "SyntaxError");
  }
  if (ASCII_WHITESPACE.test(s)) {
    throw new DOMException(
      fnName + ": token contains ASCII whitespace ('" + s + "')",
      "InvalidCharacterError",
    );
  }
  return s;
}
// The spec's ordered set parser: split on ASCII whitespace, drop empty
// tokens and later duplicates.
function parseTokens(serialized: string | null): string[] {
  if (typeof serialized !== "string" || serialized.length === 0) return [];
  const out: string[] = [];
  const seen = new Set<string>();
  for (const t of serialized.split(/[\u0009\u000a\u000c\u000d\u0020]+/)) {
    if (t.length === 0) continue;
    if (seen.has(t)) continue;
    seen.add(t);
    out.push(t);
  }
  return out;
}
function makeDOMTokenList(
  el: Element,
  attr: string,
  supported?: ReadonlySet<string>,
): DOMTokenListCls {
  const handler =
    attr === "class" && supported === undefined
      ? new TokenListHandler(el)
      : new ReflectedTokenListHandler(el, attr, supported);
  const target: DOMTokenListCls = Object.create(DOMTokenListCls.prototype);
  const proxy = markPageProxy(new Proxy(target, handler));
  tokenListStates.set(proxy, handler);
  return proxy;
}

// ----- NamedNodeMap -------------------------------------------------------
// Prototype methods keep own keys limited to indexes and attribute names.

// Skip uppercase attribute names only for an HTML element in an HTML document.
// https://dom.spec.whatwg.org/#ref-for-dfn-supported-property-names
function hidesUppercaseNames(owner: Element): boolean {
  if (hasParsedHandle(owner)) return false;
  const ownerNsEntry = elemNs.get(owner._id);
  const isHtmlElement = !ownerNsEntry || ownerNsEntry.ns === HTML_NS;
  const isHtmlDoc = elementOwnerIsHtml.get(owner._id) !== false;
  return isHtmlElement && isHtmlDoc;
}

// HTML elements in HTML documents match attribute names ASCII case-insensitively.
function attrLookupName(owner: Element, name: string): string {
  if (owner.namespaceURI !== HTML_NS) return name;
  return owner.ownerDocument?.contentType === "text/html" ? asciiLowercase(name) : name;
}

// One small handler per element; attributes are read from the owner without a snapshot.
class LiveNamedNodeMap implements ProxyHandler<NamedNodeMapCls> {
  readonly owner: Element;
  constructor(owner: Element) {
    this.owner = owner;
  }
  get(t: NamedNodeMapCls, prop: string | symbol, receiver: unknown): unknown {
    if (typeof prop !== "string") return Reflect.get(t, prop, receiver);
    if (isIndexKey(prop)) return this.owner._attrAt(Number(prop)) ?? undefined;
    // Prototype members (`item`, `length`, `toString`) win over same-named attributes.
    if (prop in t) return Reflect.get(t, prop, receiver);
    return this.owner._attrByName(prop) ?? undefined;
  }
  set(): boolean {
    return false;
  }
  has(t: NamedNodeMapCls, prop: string | symbol): boolean {
    if (typeof prop !== "string") return prop in t;
    if (isIndexKey(prop)) return Number(prop) < this.owner._attrCount();
    return prop in t || this.owner._hasExposedAttr(prop);
  }
  ownKeys(): Array<string | symbol> {
    const names = this.owner._attrExposedNames();
    const keys: Array<string | symbol> = [];
    const seen = new Set<string>();
    for (let i = 0; i < names.length; i++) {
      const idx = String(i);
      keys.push(idx);
      seen.add(idx);
    }
    const hideUppercase = hidesUppercaseNames(this.owner);
    for (let i = 0; i < names.length; i++) {
      const k = names[i];
      if (seen.has(k)) continue;
      seen.add(k);
      if (hideUppercase && /[A-Z]/.test(k)) continue;
      keys.push(k);
    }
    return keys;
  }
  getOwnPropertyDescriptor(
    t: NamedNodeMapCls,
    prop: string | symbol,
  ): PropertyDescriptor | undefined {
    if (typeof prop === "string") {
      if (isIndexKey(prop)) {
        const attr = this.owner._attrAt(Number(prop));
        if (attr) return indexDescriptor(attr);
      }
      if (!(hidesUppercaseNames(this.owner) && /[A-Z]/.test(prop))) {
        const attr = this.owner._attrByName(prop);
        if (attr) return hiddenDescriptor(attr);
      }
    }
    return Reflect.getOwnPropertyDescriptor(t, prop);
  }
}

const namedNodeMapStates = new WeakMap<object, LiveNamedNodeMap>();

function namedNodeMapOwner(map: object): Element {
  const live = namedNodeMapStates.get(map);
  if (!live) throw new TypeError("Illegal invocation");
  return live.owner;
}

// The proxy in makeNamedNodeMap serves the indexed and named reads.
class NamedNodeMapCls implements Idl.NamedNodeMap {
  readonly [index: number]: AttrCls | null;
  item(index: number) {
    return namedNodeMapOwner(this)._attrAt(Number(index) >>> 0);
  }
  getNamedItem(name: string) {
    const owner = namedNodeMapOwner(this);
    if (typeof name !== "string") return null;
    return owner._attrByName(attrLookupName(owner, name));
  }
  getNamedItemNS(ns: string | null, localName: string) {
    const owner = namedNodeMapOwner(this);
    if (typeof localName !== "string") return null;
    const targetNs = ns === null || ns === undefined || ns === "" ? null : String(ns);
    return owner._attrByNS(targetNs, localName);
  }
  setNamedItem(attr: Idl.Attr) {
    const owner = namedNodeMapOwner(this);
    // SAFETY: page-visible Attr objects are created by this DOM shim as AttrCls.
    return owner.setAttributeNode(attr as AttrCls) || null;
  }
  setNamedItemNS(attr: Idl.Attr) {
    const owner = namedNodeMapOwner(this);
    // SAFETY: page-visible Attr objects are created by this DOM shim as AttrCls.
    return owner.setAttributeNode(attr as AttrCls) || null;
  }
  removeNamedItem(name: string) {
    const owner = namedNodeMapOwner(this);
    const key = attrLookupName(owner, String(name));
    const attr: AttrCls | null = owner._attrByName(key) || owner.getAttributeNode(key);
    if (!attr) {
      throw new DOMException(`removeNamedItem: no attribute named '${name}'`, "NotFoundError");
    }
    owner.removeAttributeNode(attr);
    return attr;
  }
  removeNamedItemNS(ns: string | null, localName: string) {
    const owner = namedNodeMapOwner(this);
    const targetNs = ns === null || ns === undefined || ns === "" ? null : String(ns);
    const attr = typeof localName === "string" ? owner._attrByNS(targetNs, localName) : null;
    if (!attr) {
      throw new DOMException(
        `removeNamedItemNS: no attribute (${ns}, ${localName})`,
        "NotFoundError",
      );
    }
    owner.removeAttributeNode(attr);
    return attr;
  }
  get length() {
    return namedNodeMapOwner(this)._attrCount();
  }
  [Symbol.iterator](): ArrayIterator<AttrCls> {
    return namedNodeMapOwner(this)._attrSnapshot()[Symbol.iterator]();
  }
}

function makeNamedNodeMap(owner: Element): NamedNodeMapCls {
  const live = new LiveNamedNodeMap(owner);
  const target: NamedNodeMapCls = Object.create(NamedNodeMapCls.prototype);
  const proxy = markPageProxy(new Proxy(target, live));
  namedNodeMapStates.set(proxy, live);
  return proxy;
}

function filterByQualifiedName(candidates: Element[], qname: string): Element[] {
  const asciiLower = asciiLowercase(qname);
  const out: Element[] = [];
  for (const el of candidates) {
    const ns = el.namespaceURI || HTML_NS;
    const elNsEntry = elemNs.get(el._id);
    const elQname = elNsEntry ? elNsEntry.qname : el.localName || "";
    if (ns === HTML_NS) {
      if (elQname === asciiLower) out.push(el);
    } else {
      if (elQname === qname) out.push(el);
    }
  }
  return out;
}

function selectorText(selectorArg: unknown): string {
  if (typeof selectorArg === "string") return selectorArg;
  try {
    return String(selectorArg);
  } catch {
    throw new DOMException(
      "Failed to execute 'querySelectorAll': selector argument is not a valid string",
      "SyntaxError",
    );
  }
}

function invalidSelectorError(selector: string, err: unknown): DOMException {
  // The wasm selector parser may throw any value, not just an Error, and the page must see the same
  // SyntaxError for all of them.
  const e = err as { message?: unknown } | null | undefined;
  return new DOMException(
    "Failed to execute 'querySelectorAll': '" +
      selector +
      "' is not a valid selector. " +
      (e && e.message ? e.message : String(e)),
    "SyntaxError",
  );
}

function scopedQuerySelector(rootId: number, selectorArg: unknown): Element | null {
  const selector = selectorText(selectorArg);
  let id: number;
  try {
    id =
      rootId === DOCUMENT_ID
        ? dom.querySelector(selector)
        : dom.querySelectorInSubtree(rootId, selector);
  } catch (err) {
    throw invalidSelectorError(selector, err);
  }
  // A selector with a pseudo-element names no element, but an invalid one must still throw, so
  // this is checked only after the wasm parser has accepted it.
  if (id < 0 || selectorHasPseudoElement(selector)) return null;
  return elementFor(id);
}

const pseudoElementRegex =
  /(?<!:)::(?:first-line|first-letter|before|after|placeholder|selection|backdrop|marker|file-selector-button|cue|cue-region|target-text|spelling-error|grammar-error|highlight|part|slotted|view-transition|view-transition-group|view-transition-image-pair|view-transition-old|view-transition-new)(?![a-zA-Z0-9_-])|(?<!:):(?:first-line|first-letter|before|after)(?![a-zA-Z0-9_-])(?!\s*\()/;
export function selectorHasPseudoElement(selector: string): boolean {
  if (selector.indexOf(":") < 0) return false;
  return pseudoElementRegex.test(selector);
}

function scopedQueryElements(rootId: number, selectorArg: unknown): Element[] {
  let selector: string;
  if (typeof selectorArg === "string") {
    selector = selectorArg;
  } else {
    try {
      selector = String(selectorArg);
    } catch {
      throw new DOMException(
        "Failed to execute 'querySelectorAll': selector argument is not a valid string",
        "SyntaxError",
      );
    }
  }
  if (selectorHasPseudoElement(selector)) {
    try {
      dom.querySelectorAll(selector);
    } catch (err) {
      throw invalidSelectorError(selector, err);
    }
    return [];
  }
  let ids: ArrayLike<number>;
  try {
    ids =
      rootId === DOCUMENT_ID
        ? dom.querySelectorAll(selector)
        : dom.querySelectorAllInSubtree(rootId, selector);
  } catch (err) {
    throw invalidSelectorError(selector, err);
  }
  const matches: Element[] = [];
  for (let i = 0; i < ids.length; i++) {
    const el = elementFor(ids[i]);
    if (el) matches.push(el);
  }
  return matches;
}

function scopedQuerySelectorAll(rootId: number, selectorArg: unknown): NodeListCls<Element> {
  return makeStaticNodeListFromArray(scopedQueryElements(rootId, selectorArg));
}

const nodeListLengths = new WeakMap<object, number>();
Object.defineProperty(NodeListCls.prototype, "length", {
  configurable: true,
  enumerable: false,
  get() {
    return weakMapLookup(nodeListLengths, this) ?? 0;
  },
});

function makeStaticNodeListFromArray<T extends NodeBase>(snapshot: T[]): NodeListCls<T> {
  // SAFETY: every numeric index is installed before return.
  type WritableNodeList = {
    -readonly [K in keyof NodeListCls<T>]: NodeListCls<T>[K];
  };
  const writable = Object.create(NodeListCls.prototype) as WritableNodeList;
  const n = snapshot.length;
  for (let i = 0; i < n; i++) writable[i] = snapshot[i];
  weakMapStore(nodeListLengths, writable, n);
  // item() reads the list through this getter, so give the static list one.
  nodeListSources.set(writable, { items: () => snapshot });
  return writable;
}

/** Creates a NodeList snapshot whose contents do not track later DOM changes. */
function makeStaticNodeList<T extends NodeBase>(items: ArrayLike<T>): NodeListCls<T> {
  return makeStaticNodeListFromArray(Array.from(items));
}

export {
  AttrCls,
  NodeListCls,
  DocumentFragmentImpl,
  ShadowRootImpl,
  mintShadowRoot,
  HtmlCollectionCls,
  HTMLFormControlsCollectionCls,
  HTMLOptionsCollectionCls,
  OPTIONS_OWNER_SYM,
  RadioNodeListCls,
  DOMTokenListCls,
  CSSRuleInterface,
  CSSStyleSheetCtor,
  CSSContainerRuleCls,
  CSSNestedDeclarationsCls,
  styleSheetFields,
  CSSOM_GLOBALS,
  NamedNodeMapCls,
  makeNodeList,
  makeHtmlCollection,
  makeTreeCollection,
  makeChildrenCollection,
  makeDOMTokenList,
  makeNamedNodeMap,
  makeStyleSheetStub,
  makeStyleSheetList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
  scopedQueryElements,
  makeStaticNodeList,
  filterByQualifiedName,
};

setCollectionsClasses(
  AttrCls,
  HTMLFormControlsCollectionCls,
  filterByQualifiedName,
  makeStyleSheetStub,
  HTMLOptionsCollectionCls,
  OPTIONS_OWNER_SYM,
);
