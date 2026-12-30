// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements DOM collections, scoped query results, and the CSSOM wrappers used by the shim.

import type * as Idl from "./idl/types.generated.js";
import {
  CSSStyleDeclarationCls,
  makeStyleDeclaration,
  type StyleDeclaration,
  type StyleDeclarationBackend,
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
  type NodeListSeqKey,
} from "./state.js";
import { recordOp } from "./record.js";
import {
  elemNs,
  elementOwnerIsHtml,
  fragmentIds,
  nodeListGetters,
  sheetCache,
  hasLiveWrapper,
  nodeOwnerDoc,
  type NodeOwnerDocument,
} from "./registries.js";
import { getInternalState, getInternals } from "./internal-state.js";
import { ATTRIBUTE_NODE, ELEMENT_NODE, DOCUMENT_FRAGMENT_NODE, HTML_NS } from "./constants.js";
import {
  cssPropCamelToKebab,
  cssPropToCamel,
  styleDeclKey,
  parseCssTextInto,
  serializeStyleData,
  cssEscape,
  cssString,
} from "./util/strings.js";
import { bumpMutationSeq } from "./mutations/seq.js";
import { recordAttributeMutation } from "./mutations/observer.js";
import { scrollOffset } from "./layout/scroll.js";
import { cheapHit, layoutMode } from "./layout/cheap.js";
import { Element, getHTMLOf, HTMLInputElement, setHTMLUnsafeOn } from "./element/index.js";
import type {
  HTMLOptGroupElement,
  HTMLOptionElement,
  HTMLSelectElement,
} from "./element/forms/select.js";
import type { HTMLElement } from "./element/html-element.js";
import type { NodeBase, WrapperInfo } from "./node-base.js";
import type { ParsedElement } from "./parser.js";
import { cloneWrapper, dropUnwrappedSubtrees, stampOwnerDocument } from "./node-base.js";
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
    const list = nodeListGetters.get(this);
    if (!list) return null;
    const arr = list();
    const idx = Number(index) >>> 0;
    return idx >= 0 && idx < arr.length ? arr[idx] : null;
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

function readNodeList(target: NodeListCls): NodeBase[] {
  const getList = nodeListGetters.get(target);
  if (getList === undefined) throw new TypeError("dom-shim: NodeList target has no getter");
  return getList();
}

// A property key naming an array index. Live collections report these as read-only elements.
function isIndexKey(prop: PropertyKey): prop is string {
  return typeof prop === "string" && /^\d+$/.test(prop);
}

// A live collection property: read-only and configurable, re-reported on every read.
// Indexes enumerate; `length` and named properties do not.
function indexDescriptor(value: unknown): PropertyDescriptor {
  return { value, writable: false, enumerable: true, configurable: true };
}
function hiddenDescriptor(value: unknown): PropertyDescriptor {
  return { value, writable: false, enumerable: false, configurable: true };
}

const nodeListHandler: ProxyHandler<NodeListCls> = {
  // The indexes and length are read-only; false makes a strict-mode write
  // throw. Any other write is an ordinary set, so RadioNodeList's value
  // setter runs and an expando lands on the target.
  set(t, prop, value, receiver) {
    if (prop === "length" || isIndexKey(prop)) return false;
    return Reflect.set(t, prop, value, receiver);
  },
  // The target's own keys are the page's expandos. A Proxy must list them,
  // since Object.defineProperty makes them non-configurable by default.
  ownKeys(t) {
    const list = readNodeList(t);
    const keys: (string | symbol)[] = [];
    for (let i = 0; i < list.length; i++) keys.push(String(i));
    keys.push("length");
    const seen = new Set(keys);
    for (const key of Reflect.ownKeys(t)) {
      if (!seen.has(key)) keys.push(key);
    }
    return keys;
  },
  getOwnPropertyDescriptor(t, prop) {
    if (prop === "length") return hiddenDescriptor(readNodeList(t).length);
    if (isIndexKey(prop)) {
      const index = Number(prop);
      const list = readNodeList(t);
      if (index < list.length) return indexDescriptor(list[index]);
    }
    return Reflect.getOwnPropertyDescriptor(t, prop);
  },
};

// Child lists pass seqKey "childSeq" so attribute writes do not force a rebuild.
// cls picks the list's interface: NodeList, or a subclass such as
// RadioNodeList.
/**
 * Creates a live NodeList; contents refresh when the selected mutation sequence changes.
 */
function makeNodeList<T extends NodeBase = NodeBase>(
  getList: () => T[],
  seqKey?: NodeListSeqKey,
): NodeListCls<T>;
function makeNodeList<L extends NodeListCls>(
  getList: () => NodeBase[],
  seqKey: NodeListSeqKey,
  cls: { prototype: L },
): L;
function makeNodeList(
  getList: () => NodeBase[],
  seqKey: NodeListSeqKey = "mutationSeq",
  cls: { prototype: NodeListCls } = NodeListCls,
): NodeListCls {
  const target: NodeListCls = Object.create(cls.prototype);
  // Cache contents per mutation sequence so `.length` plus indexed reads
  // share one wasm call and wrapper walk; the next mutation invalidates it.
  let cachedList: NodeBase[] | null = null;
  let cachedSeq = -1;
  // Concise methods avoid esbuild keepNames name redefinitions and the property
  // array each redefined closure would retain.
  const { memoGetList } = {
    memoGetList() {
      const curSeq = ksState()[seqKey] | 0;
      if (cachedList !== null && cachedSeq === curSeq) return cachedList;
      cachedList = getList();
      cachedSeq = curSeq;
      return cachedList;
    },
  };
  // Keep frequent reads closure-local; only reflection needs a registry lookup.
  const proxy = new Proxy(target, {
    ...nodeListHandler,
    get(t, prop, receiver) {
      if (prop === "length") return memoGetList().length;
      if (typeof prop === "string" && /^\d+$/.test(prop)) {
        const i = +prop;
        const list = memoGetList();
        return i < list.length ? list[i] : undefined;
      }
      return Reflect.get(t, prop, receiver);
    },
    has(t, prop) {
      if (prop === "length") return true;
      if (typeof prop === "string" && /^\d+$/.test(prop)) {
        return +prop < memoGetList().length;
      }
      return prop in t;
    },
  });
  nodeListGetters.set(target, memoGetList);
  nodeListGetters.set(proxy, memoGetList);
  return proxy;
}

// DocumentFragment wrappers use a detached div as backing storage and track
// its ID so nodeFor recreates the fragment wrapper.
class DocumentFragmentImpl extends Element implements Idl.DocumentFragment {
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
  cloneNode(deep?: boolean) {
    const clone = createDocumentFragmentInternal();
    if (deep) {
      for (const child of Array.from(this.childNodes)) {
        if (child && typeof child.cloneNode === "function") {
          clone.appendChild(cloneWrapper(child, true));
        }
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
function htmlCollectionState(target: object, name: string): HtmlCollectionState {
  const state = htmlCollectionStates.get(target);
  if (!state) {
    throw new TypeError(
      "Illegal invocation: HTMLCollection." + name + " called on incompatible receiver",
    );
  }
  return state;
}
function htmlCollectionList(target: object, name: string): Element[] {
  return memoGetList(htmlCollectionState(target, name));
}
// The proxy in makeHtmlCollection serves the indexed and named reads.
class HtmlCollectionCls implements Idl.HTMLCollection {
  readonly [index: number]: Element;
  item(index: number): Element | null {
    const list = htmlCollectionList(this, "item");
    // WebIDL unsigned long: NaN and other non-numbers become 0.
    const idx = Number(index) >>> 0;
    return idx >= 0 && idx < list.length ? list[idx] : null;
  }
  // The first element whose id is name, else the first exposing that name.
  // The empty string is never a supported name.
  namedItem(name: string): Element | null {
    const key = String(name);
    if (key === "") return null;
    const list = htmlCollectionList(this, "namedItem");
    for (const el of list) {
      if (el.getAttribute && el.getAttribute("id") === key) return el;
    }
    for (const el of list) {
      if (!htmlCollectionExposesName(el)) continue;
      if (el.getAttribute && el.getAttribute("name") === key) return el;
    }
    return null;
  }
  get length() {
    return htmlCollectionList(this, "length").length;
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
    const key = String(name);
    if (key === "") return null;
    const state = htmlCollectionState(this, "namedItem");
    const matches = namedMatches(memoGetList(state), key);
    if (matches.length === 0) return null;
    if (matches.length === 1) return matches[0];
    // A RadioNodeList even when the matches aren't all radios.
    return makeNodeList(
      () => namedMatches(memoGetList(state), key),
      "mutationSeq",
      RadioNodeListCls,
    );
  }
}
// The named property read uses this even if the page replaces the method.
const formControlsNamedItem = HTMLFormControlsCollectionCls.prototype.namedItem;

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
    return htmlCollectionList(this, "length").length;
  }
  set length(v: number) {
    const select = this[OPTIONS_OWNER_SYM];
    if (select) optionsCollectionSet(select, "length", v, htmlCollectionList(this, "length"));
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
      let idx = Number(before) | 0;
      const state = htmlCollectionStates.get(this);
      const list = state ? memoGetList(state) : undefined;
      if (Array.isArray(list) && idx >= 0 && idx < list.length) {
        refNode = list[idx];
      }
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
    const i = Number(index) | 0;
    const state = htmlCollectionStates.get(this);
    const list = state ? memoGetList(state) : undefined;
    if (Array.isArray(list) && i >= 0 && i < list.length) {
      const o = list[i];
      if (o && o.parentNode) o.parentNode.removeChild(o);
    }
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

// form.elements shares named RadioNodeLists; other collections prefer an id match.
function namedValue(
  target: object,
  name: string,
  list: Element[],
  protoCls: HtmlCollectionProto | undefined,
) {
  if (protoCls?.prototype === HTMLFormControlsCollectionCls.prototype)
    return formControlsNamedItem.call(target, name);
  for (const el of list) {
    if (el.getAttribute && el.getAttribute("id") === name) return el;
  }
  for (const el of list) {
    if (!htmlCollectionExposesName(el)) continue;
    if (el.getAttribute && el.getAttribute("name") === name) return el;
  }
  return null;
}

function makeHtmlCollectionFromState(
  getList: (() => Element[]) | null,
  childrenParentId: number,
  protoCls?: HtmlCollectionProto,
  extras?: Record<string | symbol, unknown>,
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
  const state: HtmlCollectionState = {
    getList,
    childrenParentId,
    protoCls,
    shadow: null,
    proxy: null,
    cachedList: null,
    cachedSeq: -1,
    cachedNames: null,
    cachedNamesSeq: -1,
  };
  htmlCollectionStates.set(target, state);
  const proxy = new Proxy(target, htmlCollectionHandler);
  state.proxy = proxy;
  htmlCollectionStates.set(proxy, state);
  return proxy;
}

/**
 * Creates a live HTMLCollection; contents refresh when the DOM mutation sequence changes.
 */
function makeHtmlCollection(
  getList: () => Element[],
  protoCls?: undefined,
  extras?: Record<string | symbol, unknown>,
): HtmlCollectionProxyTarget;
function makeHtmlCollection<T extends HtmlCollectionProxyTarget>(
  getList: () => Element[],
  protoCls: { prototype: T },
  extras?: Record<string | symbol, unknown>,
): T;
function makeHtmlCollection(
  getList: () => Element[],
  protoCls?: HtmlCollectionProto,
  extras?: Record<string | symbol, unknown>,
): HtmlCollectionProxyTarget {
  return makeHtmlCollectionFromState(getList, -1, protoCls, extras);
}

// Element and Document `.children` share this id-based path so thousands of cached collections
// do not allocate a closure and V8 context each.
function makeChildrenCollection(parentId: number): HtmlCollectionProxyTarget {
  return makeHtmlCollectionFromState(null, parentId);
}

// One record per collection, read by a handler every collection shares: a handler and its
// trap closures per collection cost about 400 bytes, and pages keep thousands of `children`.
interface HtmlCollectionState {
  getList: (() => Element[]) | null;
  childrenParentId: number;
  protoCls: HtmlCollectionProto | undefined;
  // Expandos live apart so a property can shadow a live name added later; allocated on first write.
  shadow: Record<PropertyKey, unknown> | null;
  proxy: HtmlCollectionProxyTarget | null;
  // Reused per mutation sequence so reads do not rerun childIds and the nodeFor wrapper walk.
  cachedList: Element[] | null;
  cachedSeq: number;
  cachedNames: string[] | null;
  cachedNamesSeq: number;
}
const htmlCollectionStates = new WeakMap<object, HtmlCollectionState>();

function collectionState(target: object): HtmlCollectionState {
  const state = htmlCollectionStates.get(target);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

function hasShadowProp(s: HtmlCollectionState, prop: PropertyKey): boolean {
  return s.shadow !== null && Object.prototype.hasOwnProperty.call(s.shadow, prop);
}

function elementChildrenList(parentId: number): Element[] {
  const ids = dom.elementChildIds(parentId);
  const out: Element[] = [];
  for (let i = 0; i < ids.length; i++) {
    const n = elementFor(ids[i]);
    if (n) out.push(n);
  }
  return out;
}

function memoGetList(s: HtmlCollectionState): Element[] {
  const curSeq = ksState().mutationSeq | 0;
  if (s.cachedList !== null && s.cachedSeq === curSeq) return s.cachedList;
  s.cachedList = s.getList !== null ? s.getList() : elementChildrenList(s.childrenParentId);
  s.cachedSeq = curSeq;
  return s.cachedList;
}

function memoExposedNames(s: HtmlCollectionState, list: Element[]): string[] {
  const curSeq = ksState().mutationSeq | 0;
  if (s.cachedNames !== null && s.cachedNamesSeq === curSeq) return s.cachedNames;
  s.cachedNames = exposedNames(list);
  s.cachedNamesSeq = curSeq;
  return s.cachedNames;
}

// Supported names exclude indexes and own/prototype properties, as WebIDL
// specifies for named-property visibility:
// https://webidl.spec.whatwg.org/#legacy-platform-object-named-property-visibility
function isVisibleName(s: HtmlCollectionState, t: object, prop: PropertyKey): prop is string {
  if (typeof prop !== "string") return false;
  if (isIndexKey(prop) && Number(prop) < 4294967295) return false;
  if (hasShadowProp(s, prop) || prop in t) return false;
  return memoExposedNames(s, memoGetList(s)).includes(prop);
}

const htmlCollectionHandler: ProxyHandler<HtmlCollectionProxyTarget> = {
  get(t, prop, receiver) {
    const s = collectionState(t);
    const isOwn = receiver === s.proxy;
    if (isOwn && s.shadow !== null && Object.prototype.hasOwnProperty.call(s.shadow, prop)) {
      return s.shadow[prop];
    }
    if (isOwn) {
      if (prop === "length") return memoGetList(s).length;
      if (isIndexKey(prop)) {
        const index = Number(prop);
        if (index < 4294967295) {
          const list = memoGetList(s);
          return index < list.length ? list[index] : undefined;
        }
      }
    }
    if (isOwn && typeof prop !== "symbol" && Object.prototype.hasOwnProperty.call(t, prop)) {
      return Reflect.get(t, prop, receiver);
    }
    // Named lookup: visible names act as own properties, and they also
    // answer reads through a derived object (`Object.create(coll).named`,
    // WPT HTMLCollection-as-prototype). Anything else falls through to the
    // prototype.
    if (isVisibleName(s, t, prop)) {
      const found = namedValue(t, prop, memoGetList(s), s.protoCls);
      if (found) return found;
    }
    return Reflect.get(t, prop, receiver);
  },
  set(t, prop, value, receiver) {
    const s = collectionState(t);
    if (receiver !== s.proxy) {
      return Reflect.set(t, prop, value, receiver);
    }
    const optionsOwner = t[OPTIONS_OWNER_SYM];
    if (optionsOwner && (prop === "length" || isIndexKey(prop))) {
      // Only makeHtmlCollection's extras put a <select> under this symbol.
      return optionsCollectionSet(optionsOwner, prop, value, memoGetList(s));
    }
    // selectedIndex is the prototype's setter, not an expando.
    if (optionsOwner && prop === "selectedIndex") {
      return Reflect.set(t, prop, value, receiver);
    }
    // Numeric indexes are read-only. Returning false causes strict-mode
    // assignment to throw and sloppy-mode assignment to fail silently.
    // Other names may shadow unless they resolve to a named property,
    // whose WebIDL descriptor is non-configurable.
    if (isIndexKey(prop)) return false;
    if (typeof prop === "string" && memoExposedNames(s, memoGetList(s)).includes(prop)) {
      return false;
    }
    if (s.shadow === null) s.shadow = Object.create(null) as Record<PropertyKey, unknown>;
    s.shadow[prop] = value;
    return true;
  },
  has(t, prop) {
    const s = collectionState(t);
    if (hasShadowProp(s, prop)) return true;
    if (prop === "length") return true;
    if (isIndexKey(prop)) return Number(prop) < memoGetList(s).length;
    if (typeof prop === "string" && memoExposedNames(s, memoGetList(s)).includes(prop)) return true;
    return prop in t;
  },
  deleteProperty(t, prop) {
    const s = collectionState(t);
    if (s.shadow !== null && Object.prototype.hasOwnProperty.call(s.shadow, prop)) {
      delete s.shadow[prop];
      return true;
    }
    if (isIndexKey(prop) && Number(prop) < memoGetList(s).length) return false;
    if (isVisibleName(s, t, prop)) return false;
    return Reflect.deleteProperty(t, prop);
  },
  defineProperty(t, prop, desc) {
    const s = collectionState(t);
    if (typeof prop === "string") {
      if (isIndexKey(prop) && Number(prop) < 4294967295) {
        return false;
      }
      if (memoExposedNames(s, memoGetList(s)).includes(prop)) return false;
    }
    return Reflect.defineProperty(t, prop, desc);
  },
  ownKeys(t) {
    const s = collectionState(t);
    // Expose indexes, visible names, and string expandos, but omit `length`,
    // prototype methods, and hidden symbols. Live-key descriptors stay
    // configurable so the proxy can report the current collection.
    const list = memoGetList(s);
    const keys: (string | symbol)[] = [];
    for (let i = 0; i < list.length; i++) keys.push(String(i));
    for (const n of memoExposedNames(s, list)) {
      if (isVisibleName(s, t, n)) keys.push(n);
    }
    const seen = new Set(keys);
    const extras = s.shadow
      ? [...Object.keys(s.shadow), ...Object.getOwnPropertyNames(t)]
      : Object.getOwnPropertyNames(t);
    for (const k of extras) {
      if (!seen.has(k)) {
        seen.add(k);
        keys.push(k);
      }
    }
    return keys;
  },
  getOwnPropertyDescriptor(t, prop) {
    const s = collectionState(t);
    if (s.shadow !== null && Object.prototype.hasOwnProperty.call(s.shadow, prop)) {
      return {
        value: s.shadow[prop],
        writable: true,
        enumerable: true,
        configurable: true,
      };
    }
    if (prop === "length") return hiddenDescriptor(memoGetList(s).length);
    if (typeof prop === "string") {
      if (isIndexKey(prop)) {
        const index = Number(prop);
        const list = memoGetList(s);
        if (index < list.length) return indexDescriptor(list[index]);
      }
      if (isVisibleName(s, t, prop)) {
        const named = namedValue(t, prop, memoGetList(s), s.protoCls);
        if (named) return hiddenDescriptor(named);
      }
    }
    return Reflect.getOwnPropertyDescriptor(t, prop);
  },
};

// ----- DOMTokenList -------------------------------------------------------
// Live tokenized view for classList and reflected attributes:
// https://dom.spec.whatwg.org/#interface-domtokenlist
// Empty removals preserve an absent backing attribute.
interface TokenListState {
  el: Element;
  attr: string;
  // Undefined for lists without supported tokens (classList), whose
  // supports() throws.
  supported: ReadonlySet<string> | undefined;
}
const tokenListStates = new WeakMap<object, TokenListState>();

function tokenListState(list: object): TokenListState {
  const state = tokenListStates.get(list);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

function readTokenAttr(state: TokenListState): string | null {
  return state.el.hasAttribute(state.attr) ? state.el.getAttribute(state.attr) || "" : null;
}

function writeTokenAttr(state: TokenListState, value: string): void {
  state.el.setAttribute(state.attr, value);
}

function tokensOf(list: object): string[] {
  const state = tokenListStates.get(list);
  return state ? parseTokens(readTokenAttr(state)) : [];
}

function writeTokens(state: TokenListState, tokens: string[]): void {
  writeTokenAttr(state, tokens.join(" "));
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
    return readTokenAttr(tokenListState(this)) || "";
  }
  set value(v: string) {
    writeTokenAttr(tokenListState(this), String(v ?? ""));
  }
  add(...tokens: string[]) {
    const state = tokenListState(this);
    const validated = tokens.map((t) => validateToken(t, "add"));
    const cur = parseTokens(readTokenAttr(state));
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
    const before = readTokenAttr(state);
    const after = parseTokens(before).filter((t) => !validated.has(t));
    // An absent attribute stays absent when no tokens remain; otherwise
    // the write also normalizes the serialization.
    // https://dom.spec.whatwg.org/#concept-dtl-update
    if (readTokenAttr(state) === null && after.length === 0) return;
    writeTokens(state, after);
  }
  toggle(token: string, force?: boolean) {
    const state = tokenListState(this);
    const v = validateToken(token, "toggle");
    const cur = parseTokens(readTokenAttr(state));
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
    const cur = parseTokens(readTokenAttr(state));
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
    return readTokenAttr(tokenListState(this)) || "";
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

// A rule's declaration object (makeRuleStyleDeclaration).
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

interface RuleState {
  kind: string;
  typeNum: number;
  parentRule: CSSRuleInterface | null;
  parentSheet: CSSStyleSheetCtor | null;
  onMutate: (() => void) | null;
  serialize(): string;
  serializeForCascade?(): string;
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
  style?: RuleStyleDecl;
  media?: MediaListCls;
  styleSheet?: CSSStyleSheetCtor | null;
  childRules?: RuleList;
  declBag?: Record<string, string>;
  features?: Record<string, FeatureValuesMap>;
  descriptors?: Map<string, string>;
}
const ruleState = new WeakMap<object, RuleState>();
const RULE_TOKEN = Symbol("ks-rule-internal");
type RuleStateWith<K extends keyof RuleState> = RuleState & Required<Pick<RuleState, K>>;
function rs<K extends keyof RuleState = never>(self: object): RuleStateWith<K> {
  const s = ruleState.get(self);
  if (!s) throw new TypeError("Illegal invocation");
  return s as RuleStateWith<K>;
}

interface SelectorCanonicalizer {
  canonicalizeSelector(selector: string): string | undefined;
  canonicalizeSelectorNs?(selector: string, prefixes: Record<string, string>): string | undefined;
}
// An escaped paren (`a\)b`) is text, inside a string or not.
function matchingSupportsParen(raw: string, open: number): number {
  let depth = 0;
  let quote: string | null = null;
  for (let i = open; i < raw.length; i++) {
    const c = raw[i];
    if (c === "\\") {
      i++;
      continue;
    }
    if (quote) {
      if (c === quote) quote = null;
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
    if (c === "\\") {
      i++;
      continue;
    }
    if (quote) {
      if (c === quote) quote = null;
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
          supportsText: trimCss(raw.slice(open + 1, close)),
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
        out = out || {};
        out[typeof rule.prefix === "string" ? rule.prefix : ""] = rule.namespaceURI;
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
    return rs(this).typeNum;
  }
  get cssText() {
    return rs(this).serialize();
  }
  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_v: string) {}
  get parentRule(): CSSRuleInterface | null {
    return rs(this).parentRule || null;
  }
  get parentStyleSheet() {
    return rs(this).parentSheet || null;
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
// One media query as MediaList stores it: comments become spaces and CSS whitespace collapses,
// so equal queries compare equal. EOF closes an open `(`, as in Chrome.
// A query unsafe for the mirror (see preludeClosers: an unbalanced or top-level brace, a bad or
// open string, an open url or `[`, a top-level `;`) is `not all`, as in Chrome.
function normalizeMedium(text: string): string {
  const m = trimCss(collapseCssSpace(stripCssComments(text, " ")));
  if (!m) return m;
  const closers = preludeClosers(m, false);
  return closers === null || closers.includes("]") ? "not all" : m + closers;
}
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
    this.#media = splitCssList(String(text == null ? "" : text))
      .map(normalizeMedium)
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
    // An argument holding more than one query parses to no single medium: Chrome ignores it.
    const parts = splitCssList(String(medium));
    if (parts.length !== 1) return;
    const m = normalizeMedium(parts[0]);
    if (m && !this.#media.includes(m)) {
      this.#media.push(m);
      this.#sync(this.#media.length - 1);
      this.#notify();
    }
  }
  deleteMedium(medium: string) {
    // An argument holding more than one query parses to no single medium: Chrome ignores it.
    const parts = splitCssList(String(medium));
    if (parts.length !== 1) return;
    const target = normalizeMedium(parts[0]);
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

class CSSGroupingRuleCls extends CSSRuleInterface implements Idl.CSSGroupingRule {
  get cssRules(): RuleList | undefined {
    return rs<"childRules">(this).childRules;
  }
  insertRule(text: string, index?: number) {
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'insertRule': 1 argument required, but only 0 present.",
      );
    }
    const s = rs<"childRules">(this);
    const rules = s.childRules;
    const i = index === undefined ? 0 : Number(index) >>> 0;
    if (i > rules.length) {
      throw new DOMException("Index out of bounds", "IndexSizeError");
    }
    const parsed = parseSingleRuleOrThrow(text);
    const kind = classifyRuleKind(parsed);
    if (kind === "import" || kind === "namespace") {
      throw new DOMException("Rule not allowed inside a grouping rule", "HierarchyRequestError");
    }
    const rule = constructRule(parsed, s.parentSheet, this, s.onMutate);
    if (!rule) throw ruleSyntaxError(text);
    rules.splice(i, 0, rule);
    if (s.onMutate) s.onMutate();
    return i;
  }
  deleteRule(index: number) {
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'deleteRule': 1 argument required, but only 0 present.",
      );
    }
    const s = rs<"childRules">(this);
    const rules = s.childRules;
    const i = Number(index) >>> 0;
    if (i >= rules.length) {
      throw new DOMException("Index out of bounds", "IndexSizeError");
    }
    rules.splice(i, 1);
    if (s.onMutate) s.onMutate();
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
    if (s.onMutate) s.onMutate();
  }
  get style() {
    return rs<"style">(this).style;
  }
  // [PutForwards=cssText]: the page assigns a string, typed here as the
  // attribute's type; String() converts whatever arrives.
  set style(v: Idl.CSSPageDescriptors) {
    rs<"style">(this).style.cssText = String(v == null ? "" : v);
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
    const s = rs<"childRules">(this);
    const rules = s.childRules;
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
    const rule = constructMarginRule(split[0], name, s.parentSheet, this, s.onMutate);
    rules.splice(i, 0, rule);
    if (s.onMutate) s.onMutate();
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
    return rs<"style">(this).style;
  }
  set style(v: Idl.CSSStyleDeclaration) {
    rs<"style">(this).style.cssText = String(v == null ? "" : v);
  }
}
function constructMarginRule(
  parsed: ParsedRuleChunk,
  name: string,
  parentSheet: CSSStyleSheetCtor | null,
  parentRule: CSSRuleInterface | null,
  onMutate: (() => void) | null,
): AnyCssRule {
  const rule: CSSMarginRuleCls = Object.create(CSSMarginRuleCls.prototype);
  const style = makeRuleStyleDeclaration(
    parsed.declText || "",
    "style",
    ruleStyleBaseUrl(parentSheet),
  );
  const st: RuleState = {
    kind: "margin",
    typeNum: 9,
    parentRule: parentRule || null,
    parentSheet: parentSheet || null,
    onMutate: onMutate || null,
    name,
    style,
    serialize() {
      const d = style.cssText;
      return "@" + name + (d ? " { " + d + " }" : " { }");
    },
    serializeForCascade() {
      const d = ruleStyleCascadeText(style);
      return "@" + name + (d ? " { " + d + " }" : " { }");
    },
  };
  attachRuleStyle(style, rule, () => {
    if (st.onMutate) st.onMutate();
  });
  ruleState.set(rule, st);
  return rule;
}

class CSSStyleRuleCls extends CSSGroupingRuleCls implements Idl.CSSStyleRule {
  get selectorText() {
    return rs<"selectorText">(this).selectorText;
  }
  set selectorText(v: string) {
    // CSSOM: parse the new selector; on failure leave the rule
    // untouched (no throw). Canonical text comes from stylo.
    const canon = canonicalizeSelectorOrNull(v, rs(this).parentSheet);
    if (canon === null) return;
    const s = rs(this);
    s.selectorText = canon;
    if (s.onMutate) s.onMutate();
  }
  get style() {
    return rs<"style">(this).style;
  }
  get styleMap() {
    let map = ruleStyleMaps.get(this);
    if (!map) {
      map = makeStylePropertyMap(rs<"style">(this).style);
      ruleStyleMaps.set(this, map);
    }
    return map;
  }
  // [PutForwards=cssText]: `rule.style = "a: b"` writes cssText.
  set style(v: Idl.CSSStyleProperties) {
    rs<"style">(this).style.cssText = String(v == null ? "" : v);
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
    return rs<"style">(this).style;
  }
  set style(v: string) {
    rs<"style">(this).style.cssText = String(v == null ? "" : v);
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
// Names Chrome will not leave bare as a family: CSS-wide keywords, `default` and the generic
// families it reserves (`emoji`, `fangsong` and the `ui-*` names stay bare in Chrome).
const RESERVED_FAMILY = new Set([
  ...["inherit", "initial", "unset", "revert", "revert-layer", "default"],
  ...["serif", "sans-serif", "cursive", "fantasy", "monospace", "system-ui", "math"],
]);
class CSSFontFeatureValuesRuleCls extends CSSRuleInterface {
  get fontFamily(): string {
    return rs(this).name || "";
  }
  set fontFamily(v: string) {
    const s = rs(this);
    // Like Chrome, the value is a plain comma list and empty items are dropped. A family that is
    // one plain identifier stays bare; any other text, a CSS-wide keyword or a generic family
    // becomes a string, so nothing reaches the mirror unescaped.
    s.name = String(v == null ? "" : v)
      .split(",")
      .map(trimCssSpace)
      .filter(Boolean)
      .map((f) =>
        isCssIdent(f) && !f.includes("\\") && !RESERVED_FAMILY.has(f.toLowerCase())
          ? f
          : serializeCssString(f),
      )
      .join(", ");
    if (s.onMutate) s.onMutate();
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
    if (s.onMutate) s.onMutate();
  }
  get style() {
    return rs<"style">(this).style;
  }
  set style(v: Idl.CSSStyleProperties) {
    rs<"style">(this).style.cssText = String(v == null ? "" : v);
  }
}
class CSSKeyframesRuleCls extends CSSRuleInterface implements Idl.CSSKeyframesRule {
  get name() {
    return rs(this).name || "";
  }
  set name(v: string) {
    const s = rs(this);
    s.name = String(v == null ? "" : v);
    if (s.onMutate) s.onMutate();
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
    s.childRules.push(constructKeyframe(parsed, s.parentSheet, this, s.onMutate));
    syncKeyframeIndexes(this, s.childRules);
    if (s.onMutate) s.onMutate();
  }
  deleteRule(select: string) {
    const s = rs<"childRules">(this);
    const i = findKeyframeIndex(s.childRules, select);
    if (i >= 0) {
      s.childRules.splice(i, 1);
      syncKeyframeIndexes(this, s.childRules);
      if (s.onMutate) s.onMutate();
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
    const parsed = parseCounterStyle(st.serialize(), "name", String(v));
    if (!parsed) return;
    st.name = parsed.name;
    if (st.onMutate) st.onMutate();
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
      const parsed = parseCounterStyle(st.serialize(), descName, String(v));
      if (!parsed) return;
      const next = parsed.descriptors.find((descriptor) => descriptor.name === descName);
      if (!next) return;
      descriptors.clear();
      for (const descriptor of parsed.descriptors) {
        descriptors.set(descriptor.name, descriptor.value);
      }
      if (st.onMutate) st.onMutate();
    },
  );
}

function constructCounterStyleRule(
  parsed: ParsedRuleChunk,
  parentSheet: CSSStyleSheetCtor | null,
  parentRule: CSSRuleInterface | null,
  onMutate: (() => void) | null,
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
    parentRule: parentRule || null,
    parentSheet: parentSheet || null,
    onMutate: onMutate || null,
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
// Drops comments outside strings. `/*/` is still open, and an unclosed comment runs to the end.
// `gap` replaces each comment: a space where the comment separates tokens (media queries).
function stripCssComments(src: string, gap = ""): string {
  let out = "";
  let from = 0;
  let inStr = "";
  // An escaped code point right before `url(` is part of the same name.
  let escapeEnd = -1;
  for (let i = 0; i < src.length; i++) {
    const ch = src[i];
    if (ch === "\\") {
      // Outside a string, `\` before a newline is not an escape.
      if (!inStr && isStringBreak(src[i + 1])) {
        escapeEnd = -1;
        continue;
      }
      i += escapeLength(src, i) - 1;
      escapeEnd = i + 1;
      continue;
    }
    if (inStr) {
      if (ch === inStr || isStringBreak(ch)) inStr = "";
      continue;
    }
    if (ch === '"' || ch === "'") {
      inStr = ch;
      continue;
    }
    // An unquoted url(...) is one token: a `/*` inside it is not a comment.
    const urlEnd = urlTokenEnd(src, i, escapeEnd);
    if (urlEnd >= 0) {
      i = urlEnd - 1;
      continue;
    }
    if (ch === "/" && src[i + 1] === "*") {
      let end = src.indexOf("*/", i + 2);
      // Adjacent comments are one boundary.
      while (end >= 0 && src[end + 2] === "/" && src[end + 3] === "*") {
        end = src.indexOf("*/", end + 4);
      }
      // After a hex escape the comment still ends the escape and the token: `onl\79/**/all`
      // is `only all`, not `\79a`. With a gap, one space terminates the escape and the gap
      // separates. Without one, an empty comment keeps the boundary exactly: a space would
      // turn `#u\31/**/span` (invalid) into the descendant selector `#u1 span`.
      const afterEscape = escapeEnd === i && isHexDigit(src[i - 1]);
      // Without a gap, an empty comment also stays where removing it would join a name to the
      // next name or `(`: `all/**/and` is not `alland`, `#u1/**/span` is not `#u1span`, and
      // `rgb/**/(` is no function. After an at-keyword a space is the same boundary, and the
      // prelude reads as usual: `@media/**/all` is `@media all`.
      const prev = i > from ? src[i - 1] : out[out.length - 1];
      const next = src[end + 2];
      const nameJoins =
        (escapeEnd === i || isNameChar(prev) || prev === "#" || prev === "@") &&
        (isNameChar(next) || next === "\\" || next === "(");
      // A number takes a `.` or `%` after it, and a `.` takes digits: `0/**/.5em` and
      // `1./**/5em` are not `0.5em` and `1.5em`.
      const numberJoins =
        (isDigit(prev) && (next === "." || next === "%")) || (prev === "." && isDigit(next));
      // Removing the comment in `//**/*` would leave `/*`, a new comment opener.
      const opensComment = prev === "/" && next === "*";
      const joins = !gap && end >= 0 && (nameJoins || numberJoins || opensComment);
      let sep = gap;
      if (afterEscape) sep = gap ? " " + gap : "/**/";
      else if (joins) sep = afterAtKeyword(src, from, i) ? " " : "/**/";
      out += src.slice(from, i) + sep;
      if (end < 0) return out;
      i = end + 1;
      from = end + 2;
    }
  }
  return out + src.slice(from);
}
// Whether src[from..i) ends in an at-keyword (`@media`), not an escaped `@` in a name.
function afterAtKeyword(src: string, from: number, i: number): boolean {
  let j = i - 1;
  while (j >= from && isNameChar(src[j])) j--;
  return j >= from && j < i - 1 && src[j] === "@" && !isEscapedAt(src, j);
}
// Whether a `\` in s comes before a line break.
function hasBrokenEscape(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    if (s[i] !== "\\") continue;
    if (isStringBreak(s[i + 1])) return true;
    i += escapeLength(s, i) - 1;
  }
  return false;
}
// Whether the character at i follows an odd run of backslashes.
function isEscapedAt(s: string, i: number): boolean {
  let n = 0;
  while (i - n - 1 >= 0 && s[i - n - 1] === "\\") n++;
  return n % 2 === 1;
}
function isUnquotedUrlAt(src: string, i: number): boolean {
  // Runs on every character outside strings: rule most out before slicing.
  if (src[i] !== "u" && src[i] !== "U") return false;
  // `url` must start the identifier: a name character, `\`, non-ASCII or NUL (read as U+FFFD)
  // before it extends it, and after `#` or `@` it is a hash or at-keyword.
  if (
    !/^url\($/i.test(src.slice(i, i + 4)) ||
    /[\w\\\-#@\u0000\u0080-\uffff]/.test(src[i - 1] ?? "")
  ) {
    return false;
  }
  let j = i + 4;
  while (src[j] === " " || src[j] === "\t" || isStringBreak(src[j])) j++;
  return src[j] !== '"' && src[j] !== "'";
}
// If an unquoted url token starts at i, the index after it; otherwise -1. escapeEnd is where
// the last escape ended: an escaped code point right before `url(` is part of the same name.
function urlTokenEnd(src: string, i: number, escapeEnd: number): number {
  return escapeEnd !== i && isUnquotedUrlAt(src, i) ? unquotedUrlEnd(src, i) : -1;
}
// Index after the `)` that closes the url (a bad url runs to `)` too), or one past the end of
// the text when the url is still open there.
function unquotedUrlEnd(src: string, i: number): number {
  let j = i + 4;
  while (j < src.length && src[j] !== ")") j += src[j] === "\\" ? escapeLength(src, j) : 1;
  return j < src.length ? j + 1 : src.length + 1;
}
// CSSOM "serialize an identifier" and "serialize a string".
function serializeCssIdent(s: string): string {
  let out = "";
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    const c = ch.charCodeAt(0);
    const digit = c >= 0x30 && c <= 0x39;
    if (c === 0) out += "\ufffd";
    else if (c < 0x20 || c === 0x7f || (digit && (i === 0 || (i === 1 && s[0] === "-"))))
      out += "\\" + c.toString(16) + " ";
    else if (i === 0 && ch === "-" && s.length === 1) out += "\\-";
    else if (c >= 0x80 || ch === "-" || ch === "_" || digit || /[A-Za-z]/.test(ch)) out += ch;
    else out += "\\" + ch;
  }
  return out;
}
// The code points of an identifier, string body or url, with each escape decoded. A `\\` before
// a line break (a string's line continuation) or at the end is dropped.
function decodeCssEscapes(s: string): string {
  let out = "";
  for (let i = 0; i < s.length;) {
    if (s[i] !== "\\") {
      out += s[i++];
      continue;
    }
    const len = escapeLength(s, i);
    if (isHexDigit(s[i + 1])) {
      const cp = parseInt(s.slice(i + 1, i + len).trim(), 16);
      const bad = cp === 0 || (cp >= 0xd800 && cp <= 0xdfff) || cp > 0x10ffff;
      out += bad ? "\ufffd" : String.fromCodePoint(cp);
    } else if (i + 1 < s.length && !isStringBreak(s[i + 1])) out += s[i + 1];
    i += len;
  }
  return out;
}
function serializeCssString(s: string): string {
  let out = '"';
  for (const ch of s) {
    const c = ch.charCodeAt(0);
    if (c === 0) out += "\ufffd";
    else if (c < 0x20 || c === 0x7f) out += "\\" + c.toString(16) + " ";
    else if (ch === '"' || ch === "\\") out += "\\" + ch;
    else out += ch;
  }
  return out + '"';
}
// An identifier, with CSS escapes: `--` or an optional `-` and a name start, then name chars.
// A forward scan that reads each escape once, so a crafted name cannot make it backtrack.
function isCssIdent(s: string): boolean {
  let i = 0;
  if (s[0] === "-" && s[1] === "-") i = 2;
  else {
    if (s[0] === "-") i = 1;
    if (!isNameStart(s[i]) && !isIdentEscape(s, i)) return false;
  }
  while (i < s.length) {
    const ch = s[i];
    if (isNameStart(ch) || ch === "-" || (ch >= "0" && ch <= "9")) i++;
    else if (isIdentEscape(s, i)) i += escapeLength(s, i);
    else return false;
  }
  return true;
}
// A dashed identifier (`--x`): its first two code points, after escapes, are both `-`.
function isDashedIdent(s: string): boolean {
  if (!isCssIdent(s)) return false;
  let i = 0;
  for (let n = 0; n < 2; n++) {
    if (s[i] === "-") {
      i++;
      continue;
    }
    if (s[i] !== "\\") return false;
    const len = escapeLength(s, i);
    const hex = s.slice(i + 1, i + len).trim();
    if (!(isHexDigit(s[i + 1]) ? parseInt(hex, 16) === 0x2d : s[i + 1] === "-")) return false;
    i += len;
  }
  return true;
}
function isNameChar(ch: string | undefined): boolean {
  return isNameStart(ch) || ch === "-" || isDigit(ch);
}
function isDigit(ch: string | undefined): boolean {
  return ch !== undefined && ch >= "0" && ch <= "9";
}
function isNameStart(ch: string | undefined): boolean {
  if (ch === undefined) return false;
  return ch === "_" || (ch >= "a" && ch <= "z") || (ch >= "A" && ch <= "Z") || ch >= "\u0080";
}
// A `\` that starts a valid escape: not at the end and not before a line break.
function isIdentEscape(s: string, i: number): boolean {
  return s[i] === "\\" && i + 1 < s.length && !isStringBreak(s[i + 1]);
}
// Splits a list on `sep` outside strings, comments, url tokens and (, [ and { blocks.
function splitCssList(text: string, sep = ","): string[] {
  const parts: string[] = [];
  const stack: string[] = [];
  let from = 0;
  let q = "";
  let escapeEnd = -1;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "\\") {
      if (q || !isStringBreak(text[i + 1])) {
        i += escapeLength(text, i) - 1;
        escapeEnd = i + 1;
      }
      continue;
    }
    if (q) {
      if (ch === q || isStringBreak(ch)) q = "";
      continue;
    }
    const urlEnd = urlTokenEnd(text, i, escapeEnd);
    if (urlEnd >= 0) {
      i = urlEnd - 1;
    } else if (ch === "/" && text[i + 1] === "*") {
      const end = text.indexOf("*/", i + 2);
      i = end < 0 ? text.length : end + 1;
    } else if (ch === '"' || ch === "'") {
      q = ch;
    } else if (ch === "(" || ch === "[" || ch === "{") {
      stack.push(ch === "(" ? ")" : ch === "[" ? "]" : "}");
    } else if (ch === stack[stack.length - 1]) {
      stack.pop();
    } else if (ch === sep && stack.length === 0) {
      parts.push(text.slice(from, i));
      from = i + 1;
    }
  }
  parts.push(text.slice(from));
  return parts;
}
// An unescaped newline ends a string as a bad-string token.
function isStringBreak(ch: string | undefined): boolean {
  return ch === "\n" || ch === "\r" || ch === "\f";
}
// Rules are rebuilt as `prelude { body }`. A trimmed piece that ends in a string broken by a
// newline must keep that newline, or the rebuilt text puts the next brace inside the string.
// A trailing escape lost what trim cut: the space after a lone `\`, or the terminator of a hex
// escape in a string (the added newline would become that terminator).
function keepStringBreak(t: string): string {
  let q = "";
  let pad = "";
  for (let i = 0; i < t.length; i++) {
    const ch = t[i];
    if (ch === "\\") {
      const len = escapeLength(t, i);
      const atEnd = i + len >= t.length;
      pad = atEnd && (i + 1 === t.length || (q && isHexDigit(t[i + 1]))) ? " " : "";
      i += len - 1;
    } else if (q) {
      if (ch === q || isStringBreak(ch)) q = "";
    } else if (ch === '"' || ch === "'") {
      q = ch;
    }
  }
  return t + pad + (q ? "\n" : "");
}
// CSS whitespace is space, tab, LF, CR and FF. NBSP and other JS whitespace are name characters.
function isCssSpace(ch: string | undefined): boolean {
  return ch === " " || ch === "\t" || isStringBreak(ch);
}
// Trims CSS whitespace, but keeps an escaped space or tab at the end (`a\<tab>`) as written.
// A `\` before a line break escapes nothing.
function trimCss(s: string): string {
  let a = 0;
  let b = s.length;
  while (a < b && isCssSpace(s[a])) a++;
  const escapedSpace = (k: number) => isEscapedAt(s, k) && !isStringBreak(s[k]);
  while (b > a && isCssSpace(s[b - 1]) && !escapedSpace(b - 1)) b--;
  return keepStringBreak(s.slice(a, b));
}
// A trimmed name. stripCssComments keeps an empty comment after a hex escape to end it
// (`--p\79/**/` is `--py`). At the end of a name it ends nothing else, so it is dropped.
function trimCssName(s: string): string {
  const t = trimCss(s);
  return t.endsWith("/**/") ? t.slice(0, -4) : t;
}
// Trims CSS whitespace only, for plain text that is not parsed as CSS.
function trimCssSpace(s: string): string {
  let a = 0;
  let b = s.length;
  while (a < b && isCssSpace(s[a])) a++;
  while (b > a && isCssSpace(s[b - 1])) b--;
  return s.slice(a, b);
}
// Collapses CSS whitespace runs (space, tab, newline, CR, FF; not NBSP) to one space, but keeps a
// newline that ends a string and the terminator of a hex escape.
function collapseCssSpace(s: string): string {
  let out = "";
  let q = "";
  let gap = "";
  for (let i = 0; i < s.length; i++) {
    const ch = s[i];
    if (q && isStringBreak(ch)) {
      q = "";
      gap = "\n";
      continue;
    }
    if (!q && isCssSpace(ch)) {
      if (!gap) gap = " ";
      continue;
    }
    if (gap) {
      if (out) out += gap;
      gap = "";
    }
    if (ch === "\\") {
      const esc = s.slice(i, i + escapeLength(s, i));
      i += esc.length - 1;
      // A hex escape's whitespace terminator is part of the escape: keep it as one space, and
      // let whitespace after it collapse to a separator of its own.
      out += !q && isHexDigit(esc[1]) && /[ \t\n\r\f]$/.test(esc) ? esc.trimEnd() + " " : esc;
      continue;
    }
    if (q ? ch === q : ch === '"' || ch === "'") q = q ? "" : ch;
    out += ch;
  }
  return gap === "\n" ? out + gap : out;
}
function isHexDigit(ch: string | undefined): boolean {
  return ch !== undefined && /^[0-9a-fA-F]$/.test(ch);
}
// A backslash escapes the next character, or a whole CRLF line break. A hex escape takes up
// to six hex digits and one whitespace terminator, so a newline after it does not end a string.
function escapeLength(text: string, i: number): number {
  let j = i + 1;
  while (j < i + 7 && isHexDigit(text[j])) j++;
  if (j === i + 1) return text[j] === "\r" && text[j + 1] === "\n" ? 3 : 2;
  if (text[j] === "\r" && text[j + 1] === "\n") return j + 2 - i;
  const ws = text[j] === " " || text[j] === "\t" || isStringBreak(text[j]);
  return ws ? j + 1 - i : j - i;
}
// A prelude that is safe to paste into the mirror: no brace outside a balanced function, no bad
// string (one a line break ends), and no string, url, `(` or `[` left open. A stray `)` or `]`
// is allowed, as eofClosers allows it.
function isClosedPrelude(text: string): boolean {
  return preludeClosers(text, true) === "";
}
// What closes a prelude's open `(` and `[` blocks at EOF, innermost first, or null when the
// prelude is unsafe for the mirror: a `{` outside `(`/`[`, an unmatched or unclosed brace, a bad
// string (unless `badStrings`), a string or url left open, or (when `semicolon` is false) a `;`
// outside every block. Braces balanced inside a function (`future({})`) are safe, as in Chrome.
function preludeClosers(text: string, semicolon: boolean, badStrings = false): string | null {
  const stack: string[] = [];
  let q = "";
  let escapeEnd = -1;
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    if (ch === "\\") {
      if (!q && isStringBreak(text[i + 1])) {
        escapeEnd = -1;
        continue;
      }
      i += escapeLength(text, i) - 1;
      escapeEnd = i + 1;
      continue;
    }
    if (q) {
      if (isStringBreak(ch)) {
        if (!badStrings) return null;
        q = "";
      } else if (ch === q) q = "";
      continue;
    }
    if (ch === '"' || ch === "'") {
      q = ch;
      continue;
    }
    const urlEnd = urlTokenEnd(text, i, escapeEnd);
    if (urlEnd > text.length) return null;
    if (urlEnd >= 0) {
      i = urlEnd - 1;
    } else if (ch === "{") {
      if (stack.length === 0) return null;
      stack.push("}");
    } else if (ch === ";" && !semicolon && stack.length === 0) {
      return null;
    } else if (ch === "(" || ch === "[") {
      stack.push(ch === "(" ? ")" : "]");
    } else if (ch === stack[stack.length - 1]) {
      stack.pop();
    } else if (ch === "}") {
      return null;
    }
  }
  return q || stack.includes("}") ? null : stack.reverse().join("");
}
// What EOF closes in an unclosed rule body: the open string or url, then each open (, [ and {
// block, innermost first.
function eofClosers(body: string): string {
  const stack: string[] = [];
  let q = "";
  let escapeEnd = -1;
  for (let i = 0; i < body.length; i++) {
    const ch = body[i];
    if (ch === "\\") {
      if (!q && isStringBreak(body[i + 1])) {
        escapeEnd = -1;
        continue;
      }
      i += escapeLength(body, i) - 1;
      escapeEnd = i + 1;
      continue;
    }
    if (q) {
      if (ch === q || isStringBreak(ch)) q = "";
      continue;
    }
    if (ch === '"' || ch === "'") {
      q = ch;
      continue;
    }
    const urlEnd = urlTokenEnd(body, i, escapeEnd);
    if (urlEnd > body.length) return ")" + stack.reverse().join("");
    if (urlEnd >= 0) {
      i = urlEnd - 1;
    } else if (ch === "(" || ch === "[" || ch === "{") {
      stack.push(ch === "(" ? ")" : ch === "[" ? "]" : "}");
    } else if (ch === stack[stack.length - 1]) {
      stack.pop();
    }
  }
  return q + stack.reverse().join("");
}
// Splits a rule list into rule chunks. A top-level `;` ends only an at-rule statement: before
// any other rule it is prelude text, so that rule runs to its `{` and is invalid. Declaration
// lists (an @page body) pass `declarations` so each `;` ends a declaration chunk.
function splitStylesheetRules(src: unknown, declarations = false): ParsedRuleList {
  const out = Object.assign([] as ParsedRuleChunk[], {
    trailingGarbage: "",
    unbalanced: false,
  });
  const text = stripCssComments(String(src));
  const n = text.length;
  let i = 0;
  let chunkStart = 0;
  // Closers of the open (, [ and { blocks. Inside a block only its own closer ends it, so a `}`
  // inside an open `(` or `[` is plain text, as in CSS Syntax.
  const stack: string[] = [];
  // The `{` that opened the current rule's block, at the top level only.
  let braceOpenAt = -1;
  let inStr = "";
  let escapeEnd = -1;
  // First non-space character of the chunk at leadFor, found when a `;` needs it.
  let leadFor = -1;
  let lead = "";
  while (i < n) {
    const ch = text[i];
    if (inStr) {
      if (ch === "\\") {
        i += escapeLength(text, i);
        continue;
      }
      if (ch === inStr || isStringBreak(ch)) inStr = "";
      i++;
      continue;
    }
    if (ch === "\\") {
      // Outside a string, `\` before a newline is not an escape.
      if (isStringBreak(text[i + 1])) {
        escapeEnd = -1;
        i++;
        continue;
      }
      i += escapeLength(text, i);
      escapeEnd = i;
      continue;
    }
    if (ch === '"' || ch === "'") {
      inStr = ch;
      i++;
      continue;
    }
    // An unquoted url(...) is one token: a brace or `;` inside it does not end the rule.
    const urlEnd = urlTokenEnd(text, i, escapeEnd);
    if (urlEnd >= 0) {
      i = urlEnd;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") {
      // A `{` inside a prelude's `(` or `[` is part of that block, not a rule block.
      if (ch === "{" && stack.length === 0) braceOpenAt = i;
      stack.push(ch === "(" ? ")" : ch === "[" ? "]" : "}");
      i++;
      continue;
    }
    // Only the innermost block's closer ends it. A stray `}` at the top level is prelude text:
    // the rule it starts is invalid.
    if (ch === stack[stack.length - 1]) {
      stack.pop();
      if (stack.length === 0 && ch === "}") {
        const selectorText = trimCss(text.slice(chunkStart, braceOpenAt));
        const declText = trimCss(text.slice(braceOpenAt + 1, i));
        const cssText = selectorText
          ? selectorText + " { " + declText + " }"
          : trimCss(text.slice(chunkStart, i + 1));
        out.push({ cssText, selectorText, declText });
        chunkStart = i + 1;
        braceOpenAt = -1;
      }
      i++;
      continue;
    }
    if (stack.length === 0 && ch === ";") {
      if (leadFor !== chunkStart) {
        let j = chunkStart;
        while (j < i && isCssSpace(text[j])) j++;
        leadFor = chunkStart;
        lead = text[j];
      }
      if (declarations || lead === "@") {
        const raw = trimCss(text.slice(chunkStart, i + 1));
        if (raw) out.push({ cssText: raw, selectorText: "", declText: "" });
        chunkStart = i + 1;
      }
    }
    i++;
  }
  // EOF closes an open string, url, function and block (CSS Syntax), so an unclosed last rule
  // still counts. Emit it closed, or a rule appended after it would land inside it.
  if (stack[0] === "}" && braceOpenAt >= 0) {
    let body = text.slice(braceOpenAt + 1);
    // A lone trailing `\` would escape the closer.
    if (/(^|[^\\])(\\\\)*\\$/.test(body)) body += " ";
    body += eofClosers(body);
    const selectorText = trimCss(text.slice(chunkStart, braceOpenAt));
    const declText = trimCss(body);
    const cssText = selectorText
      ? selectorText + " { " + declText + " }"
      : trimCss(text.slice(chunkStart, braceOpenAt + 1)) + " " + declText + " }";
    out.push({ cssText, selectorText, declText });
    chunkStart = n;
    stack.length = 0;
    inStr = "";
  }
  const tail = trimCss(text.slice(chunkStart));
  out.trailingGarbage = tail.length > 0 ? tail : "";
  out.unbalanced = stack.length !== 0 || inStr !== "";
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

// Rule declarations use PageScript's wasm store when available, otherwise a
// plain camel-case bag. Hooks connect writes to parentRule and cascade text.
interface RuleStyleHooks {
  onChange: (() => void) | null;
  parentRule: CSSRuleInterface | null;
  cascadeText(): string;
}
const ruleStyleHooks = new WeakMap<object, RuleStyleHooks>();

function ruleStyleHooksOf(style: RuleStyleDecl): RuleStyleHooks {
  const hooks = ruleStyleHooks.get(style);
  if (!hooks) throw new TypeError("not a rule style declaration");
  return hooks;
}

// Ties a rule's declaration to the rule: its parentRule, and the callback
// a write through it runs.
function attachRuleStyle(style: RuleStyleDecl, rule: CSSRuleInterface, onChange: () => void): void {
  const hooks = ruleStyleHooksOf(style);
  hooks.parentRule = rule;
  hooks.onChange = onChange;
}

function ruleStyleCascadeText(style: RuleStyleDecl): string {
  return ruleStyleHooksOf(style).cascadeText();
}

function makeRuleStyleDeclaration(
  initialDeclText: string,
  context: "style" | "keyframe" | "font-face" | "page" = "style",
  baseUrl = opts?.pageUrl || "about:blank",
): RuleStyleDecl {
  const data: Record<string, string> = Object.create(null);
  // wasm-bindgen's FinalizationRegistry owns the store. The handler keeps it
  // alive while detached rules remain readable through `.style`; never free it
  // eagerly in deleteRule. Creation waits for the first read or write.
  let made: RuleStyleDeclarationStore | null = null;
  const createStore =
    opts && typeof opts.createRuleStyleDeclaration === "function"
      ? opts.createRuleStyleDeclaration
      : null;
  let pending = createStore !== null;
  function storeFor(): RuleStyleDeclarationStore | null {
    if (pending) {
      pending = false;
      if (createStore) {
        try {
          made = createStore(context, String(initialDeclText || ""), baseUrl);
        } catch {}
      }
      if (!made && initialDeclText) parseCssTextInto(initialDeclText, data);
    }
    return made;
  }
  if (!pending && initialDeclText) parseCssTextInto(initialDeclText, data);
  // Hooks live beside the data bag, not in it: bag keys serialize as CSS
  // declarations and count toward length, item and iteration.
  const hooks: RuleStyleHooks = {
    onChange: null,
    parentRule: null,
    // Untouched rules keep their author text without allocating a declaration store.
    cascadeText() {
      if (pending) return String(initialDeclText || "");
      return storeFor()?.cascadeText() ?? serializeStyleData(data);
    },
  };
  function notify() {
    if (hooks.onChange) hooks.onChange();
  }
  const backend: StyleDeclarationBackend = {
    cssText: () => storeFor()?.cssText() ?? serializeStyleData(data),
    setCssText(text) {
      const store = storeFor();
      if (store) {
        store.setCssText(String(text == null ? "" : text));
        notify();
        return;
      }
      for (const k of Object.keys(data)) delete data[k];
      parseCssTextInto(String(text == null ? "" : text), data);
      notify();
    },
    length: () => storeFor()?.length() ?? Object.keys(data).length,
    item(idx) {
      const store = storeFor();
      if (store) return store.item(idx);
      const k = Object.keys(data)[idx];
      return k != null ? cssPropCamelToKebab(k) : "";
    },
    getPropertyValue(name) {
      const store = storeFor();
      if (store) return store.getPropertyValue(String(name));
      const key = cssPropToCamel(String(name));
      return data[key] != null ? String(data[key]) : "";
    },
    getPropertyPriority: (name) => storeFor()?.getPropertyPriority(String(name)) ?? "",
    setProperty(name, value, priority = "") {
      const store = storeFor();
      if (store) {
        if (store.setProperty(String(name), value == null ? "" : String(value), String(priority))) {
          notify();
        }
        return;
      }
      const key = cssPropToCamel(String(name));
      const v = value == null ? "" : String(value);
      if (v === "") delete data[key];
      else data[key] = v;
      notify();
    },
    removeProperty(name) {
      const store = storeFor();
      if (store) {
        const had = store.hasProperty(String(name));
        const prev = store.removeProperty(String(name));
        if (had) notify();
        return prev;
      }
      const key = cssPropToCamel(String(name));
      const prev = data[key] != null ? String(data[key]) : "";
      delete data[key];
      notify();
      return prev;
    },
    parentRule: () => hooks.parentRule,
    *names() {
      const store = storeFor();
      if (store) {
        for (let i = 0; i < store.length(); i++) yield store.item(i);
        return;
      }
      for (const k of Object.keys(data)) yield cssPropCamelToKebab(k);
    },
  };
  // The CSS properties, camelCase or kebab-case.
  const handler: ProxyHandler<object> = {
    get(_t, prop) {
      const key = styleDeclKey(prop);
      if (typeof key !== "string") return undefined;
      const store = storeFor();
      if (store) return store.getPropertyValue(cssPropCamelToKebab(key));
      return data[key] !== undefined ? data[key] : "";
    },
    set(_t, prop, value) {
      const key = styleDeclKey(prop);
      if (typeof key !== "string") return false;
      const v = value == null ? "" : String(value);
      const store = storeFor();
      if (store) {
        if (store.setProperty(cssPropCamelToKebab(key), v, "")) notify();
        return true;
      }
      if (v === "") delete data[key];
      else data[key] = v;
      notify();
      return true;
    },
    has(_t, prop) {
      const key = styleDeclKey(prop);
      if (typeof key !== "string") return false;
      const store = storeFor();
      if (store) return store.hasProperty(cssPropCamelToKebab(key));
      return key in data;
    },
    deleteProperty(_t, prop) {
      const key = styleDeclKey(prop);
      if (typeof key !== "string") return Reflect.deleteProperty(_t, prop);
      const store = storeFor();
      if (store) {
        const name = cssPropCamelToKebab(key);
        const had = store.hasProperty(name);
        store.removeProperty(name);
        if (had) notify();
        return true;
      }
      const had = key in data;
      delete data[key];
      if (had) notify();
      return true;
    },
    // The bag's keys stay the declaration's own keys.
    ownKeys: () => (storeFor() ? [] : Object.keys(data)),
    getOwnPropertyDescriptor(_t, prop) {
      if (storeFor() || typeof prop !== "string" || !(prop in data)) return undefined;
      return { value: data[prop], writable: true, enumerable: true, configurable: true };
    },
  };
  const style = makeStyleDeclaration(backend, handler);
  ruleStyleHooks.set(style, hooks);
  return style;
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
  const state = ruleState.get(rule);
  return state?.serializeForCascade ? state.serializeForCascade() : String(rule.cssText);
}

function serializeChildBlock(children: AnyCssRule[] | undefined, forCascade = false): string {
  if (!children || children.length === 0) return " {\n}";
  return (
    " {\n  " +
    children.map((c) => (forCascade ? ruleTextForCascade(c) : String(c.cssText))).join("\n  ") +
    "\n}"
  );
}

function parseChildRules(
  declText: unknown,
  parentSheet: CSSStyleSheetCtor | null,
  parentRule: CSSRuleInterface | null,
  onMutate: (() => void) | null,
): RuleList {
  const out = makeRuleList([]);
  for (const p of splitStylesheetRules(String(declText || ""))) {
    if (!isConstructibleRuleKind(classifyRuleKind(p))) continue;
    const rule = constructRule(p, parentSheet, parentRule, onMutate);
    if (rule) out.push(rule);
  }
  return out;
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

function constructKeyframe(
  parsed: ParsedRuleChunk,
  parentSheet: CSSStyleSheetCtor | null,
  parentRule: CSSRuleInterface | null,
  onMutate: (() => void) | null,
): CSSKeyframeRuleCls {
  const rule: CSSKeyframeRuleCls = Object.create(CSSKeyframeRuleCls.prototype);
  const style = makeRuleStyleDeclaration(
    parsed.declText || "",
    "keyframe",
    ruleStyleBaseUrl(parentSheet),
  );
  const st: RuleState = {
    kind: "keyframe",
    typeNum: 8,
    parentRule: parentRule || null,
    parentSheet: parentSheet || null,
    onMutate: onMutate || null,
    keyText: String(parsed.selectorText || "").trim(),
    style,
    serialize() {
      const d = style.cssText;
      return st.keyText + (d ? " { " + d + " }" : " { }");
    },
    serializeForCascade() {
      const d = ruleStyleCascadeText(style);
      return st.keyText + (d ? " { " + d + " }" : " { }");
    },
  };
  attachRuleStyle(style, rule, () => {
    if (st.onMutate) st.onMutate();
  });
  ruleState.set(rule, st);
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

function constructRule(
  parsed: ParsedRuleChunk,
  parentSheet: CSSStyleSheetCtor | null,
  parentRule: CSSRuleInterface | null,
  onMutate: (() => void) | null,
): AnyCssRule | null {
  const kind = classifyRuleKind(parsed);
  const sel = String(parsed.selectorText || "");
  const raw = String(parsed.cssText || "");
  const base = {
    kind,
    parentRule: parentRule || null,
    parentSheet: parentSheet || null,
    onMutate: onMutate || null,
  };
  const mk = <T extends object>(cls: { prototype: T }): T => Object.create(cls.prototype);
  // An at-rule prelude is pasted into the mirror as written, or ignored. A bad string or stray
  // `}` in it would take the rules after it, and Chrome drops such a rule. MediaList makes
  // media text safe (`not all`), and @import checks its own clauses.
  if (kind !== "style" && kind !== "media" && kind !== "import" && !isClosedPrelude(sel || raw)) {
    return null;
  }

  if (kind === "style") {
    const rule = mk(CSSStyleRuleCls);
    const style = makeRuleStyleDeclaration(
      parsed.declText || "",
      "style",
      ruleStyleBaseUrl(parentSheet),
    );
    const canon = canonicalizeSelectorOrNull(sel);
    const st: RuleState = {
      ...base,
      typeNum: 1,
      selectorText: canon !== null ? canon : sel,
      style,
      childRules: makeRuleList([]),
      serialize() {
        const d = style.cssText;
        return st.selectorText + (d ? " { " + d + " }" : " { }");
      },
      serializeForCascade() {
        const d = ruleStyleCascadeText(style);
        return st.selectorText + (d ? " { " + d + " }" : " { }");
      },
    };
    attachRuleStyle(style, rule, () => {
      if (st.onMutate) st.onMutate();
    });
    ruleState.set(rule, st);
    return rule;
  }

  if (kind === "media" || kind === "supports") {
    const rule = mk(kind === "media" ? CSSMediaRuleCls : CSSSupportsRuleCls);
    const cond = trimCss(sel.replace(/^@(media|supports)/i, ""));
    const st: RuleState = {
      ...base,
      typeNum: kind === "media" ? 4 : 12,
      conditionText: cond,
      media: kind === "media" ? makeMediaList(cond, onMutate) : undefined,
      childRules: undefined,
      serialize() {
        const c = st.media ? st.media.mediaText : st.conditionText;
        return "@" + kind + (c ? " " + c : "") + serializeChildBlock(st.childRules);
      },
      serializeForCascade() {
        const c = st.media ? st.media.mediaText : st.conditionText;
        return "@" + kind + (c ? " " + c : "") + serializeChildBlock(st.childRules, true);
      },
    };
    ruleState.set(rule, st);
    st.childRules = parseChildRules(parsed.declText, parentSheet, rule, onMutate);
    return rule;
  }

  if (kind === "container") {
    const rule = mk(CSSContainerRuleCls);
    const prelude = trimCss(sel.replace(/^@container/i, ""));
    // An optional container name precedes the query, which starts with "(".
    const named = prelude.match(/^([_a-zA-Z-][\w-]*)\s+(?=\()/);
    const containerName = named ? named[1] : "";
    const containerQuery = named ? trimCss(prelude.slice(named[0].length)) : prelude;
    const st: RuleState = {
      ...base,
      typeNum: 0,
      conditionText: prelude,
      containerName,
      containerQuery,
      childRules: undefined,
      serialize() {
        return "@container" + (prelude ? " " + prelude : "") + serializeChildBlock(st.childRules);
      },
      serializeForCascade() {
        return (
          "@container" + (prelude ? " " + prelude : "") + serializeChildBlock(st.childRules, true)
        );
      },
    };
    ruleState.set(rule, st);
    st.childRules = parseChildRules(parsed.declText, parentSheet, rule, onMutate);
    return rule;
  }

  if (kind === "layer-block") {
    const rule = mk(CSSLayerBlockRuleCls);
    const st: RuleState = {
      ...base,
      typeNum: 0,
      name: trimCss(sel.replace(/^@layer/i, "")),
      childRules: undefined,
      serialize() {
        return "@layer" + (st.name ? " " + st.name : "") + serializeChildBlock(st.childRules);
      },
      serializeForCascade() {
        return "@layer" + (st.name ? " " + st.name : "") + serializeChildBlock(st.childRules, true);
      },
    };
    ruleState.set(rule, st);
    st.childRules = parseChildRules(parsed.declText, parentSheet, rule, onMutate);
    return rule;
  }

  if (kind === "layer-statement") {
    const rule = mk(CSSLayerStatementRuleCls);
    const names = trimCss(raw.replace(/^@layer/i, "").replace(/;[ \t\n\r\f]*$/, ""));
    const list = names ? splitCssList(names).map(trimCss).filter(Boolean) : [];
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
    // An @import has no block, so a brace in its text makes it invalid (Chrome drops it). Kept,
    // the brace would be pasted into the mirror. A bad string is fine in the media list, where
    // MediaList turns its query into `not all`, but not in the url or the clauses before it.
    if (preludeClosers(raw, true, true) !== "") return null;
    const sup = extractImportSupports(raw);
    const m = sup.rest.match(
      /^@import\s+(?:url\(\s*(?:"((?:[^"\\]|\\[\s\S])*)"|'((?:[^'\\]|\\[\s\S])*)'|((?:[^)"'\\]|\\[\s\S])*))\s*\)|"((?:[^"\\]|\\[\s\S])*)"|'((?:[^'\\]|\\[\s\S])*)')\s*(layer(?:\(((?:[^)\\]|\\[\s\S])*)\))?)?\s*(?:supports\(([\s\S]*?)\))?\s*([^;]*);?\s*$/i,
    );
    const mediaAt = m && m[9] ? sup.rest.lastIndexOf(m[9]) : sup.rest.length;
    if (!isClosedPrelude(sup.rest.slice(0, mediaAt))) return null;
    // extractImportSupports took the supports() clause out of `rest`: check it inside its parens,
    // so a brace balanced in it stays allowed (`supports(--foo: {a})`). An empty clause is
    // invalid. Both as in Chrome.
    const st = sup.supportsText;
    if (st != null && (st === "" || !isClosedPrelude("(" + st + ")"))) return null;
    // In an unquoted url a `\` before a line break makes a bad url: Chrome drops the rule.
    if (m && m[3] !== undefined && hasBrokenEscape(m[3])) return null;
    if (m) {
      // The url text is held decoded (`a\)b.css` is `a)b.css`), as in Chrome.
      const href = decodeCssEscapes(
        m[1] ?? m[2] ?? (m[3] !== undefined ? trimCss(m[3]) : undefined) ?? m[4] ?? m[5] ?? "",
      );
      // trimCss keeps an escaped trailing space (`foo\)\ `): cut, its `\` would escape the `)`.
      const layerName = m[6] ? (m[7] !== undefined ? trimCss(m[7]) : "") : null;
      const supportsText = sup.supportsText ?? (m[8] !== undefined ? trimCss(m[8]) : null);
      const media = makeMediaList(trimCss(m[9] || ""), onMutate);
      const rule = mk(CSSImportRuleCls);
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
    const style = makeRuleStyleDeclaration(
      parsed.declText || "",
      "font-face",
      ruleStyleBaseUrl(parentSheet),
    );
    const st: RuleState = {
      ...base,
      typeNum: 5,
      style,
      serialize() {
        const d = style.cssText;
        return "@font-face" + (d ? " { " + d + " }" : " { }");
      },
      serializeForCascade() {
        const d = ruleStyleCascadeText(style);
        return "@font-face" + (d ? " { " + d + " }" : " { }");
      },
    };
    attachRuleStyle(style, rule, () => {
      if (st.onMutate) st.onMutate();
    });
    ruleState.set(rule, st);
    return rule;
  }

  if (kind === "font-palette-values") {
    // The name is a dashed identifier, as Chrome requires; anything else (a brace, say) would
    // be pasted into the mirror raw.
    const paletteName = trimCssName(sel.replace(/^@font-palette-values/i, ""));
    if (!isDashedIdent(paletteName)) return null;
    const rule = mk(CSSFontPaletteValuesRuleCls);
    const declBag: Record<string, string> = Object.create(null);
    // A `;` inside a block or url is part of the value: splitting there would leave the
    // serialized value with an open block that swallows the rules after it.
    for (const decl of splitCssList(String(parsed.declText || ""), ";")) {
      const colon = decl.indexOf(":");
      const name = colon > 0 ? trimCssName(decl.slice(0, colon)) : "";
      // A descriptor name is an identifier; anything else (an open string, say) is dropped.
      if (isCssIdent(name)) {
        declBag[cssPropToCamel(name)] = decl.slice(colon + 1).trim();
      }
    }
    const st: RuleState = {
      ...base,
      typeNum: 0,
      name: paletteName,
      declBag,
      serialize() {
        const parts: string[] = [];
        for (const k of Object.keys(declBag)) {
          parts.push(cssPropCamelToKebab(k) + ": " + keepStringBreak(declBag[k]) + ";");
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
    const family = trimCss(sel.replace(/^@font-feature-values/i, ""));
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
        // A feature name is an identifier; anything else would be pasted into the mirror raw.
        const raw = trimCssName(decl.slice(0, colon));
        if (!isCssIdent(raw)) continue;
        // Store the name decoded, as Chrome does (`fam\69 ly` is `family`).
        const name = decodeCssEscapes(raw);
        const nums = decl
          .slice(colon + 1)
          .trim()
          .split(/\s+/)
          .map(Number)
          .filter((n: number) => !Number.isNaN(n));
        if (name && nums.length) target.set(name, nums);
      }
    }
    onMutateRef.fn = onMutate || null;
    const st: RuleState = {
      ...base,
      typeNum: 14,
      name: family,
      features,
      serialize() {
        const blocks: string[] = [];
        for (const t of FEATURE_TYPES) {
          const map = features[t];
          if (!map.size) continue;
          const entries: string[] = [];
          map.forEach((v: number[], k: string) => {
            // Parsed keys are stored decoded and script keys may be any text, so every key is
            // escaped on the way out, as in Chrome. An empty key has no name to write.
            if (k) entries.push(serializeCssIdent(k) + ": " + v.join(" ") + ";");
          });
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
      name: trimCss(sel.replace(/^@(-webkit-)?keyframes/i, "")),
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
      st.childRules.push(constructKeyframe(p, parentSheet, rule, onMutate));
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
    const pageBody = splitStylesheetRules(parsed.declText || "", true);
    for (const part of pageBody) {
      const marginName = marginRuleNameOf(part.selectorText);
      if (marginName) {
        childRules.push(constructMarginRule(part, marginName, parentSheet, rule, onMutate));
      } else if (!part.selectorText && !/^@/.test(String(part.cssText || "").trim())) {
        declParts.push(String(part.cssText));
      }
    }
    if (pageBody.trailingGarbage && !/^@/.test(pageBody.trailingGarbage)) {
      declParts.push(pageBody.trailingGarbage);
    }
    const style = makeRuleStyleDeclaration(
      declParts.join(" "),
      "page",
      ruleStyleBaseUrl(parentSheet),
    );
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
      style,
      childRules,
      serialize() {
        return pageText(style.cssText, false);
      },
      serializeForCascade() {
        return pageText(ruleStyleCascadeText(style), true);
      },
    };
    attachRuleStyle(style, rule, () => {
      if (st.onMutate) st.onMutate();
    });
    ruleState.set(rule, st);
    return rule;
  }

  if (kind === "counter-style") {
    return constructCounterStyleRule(parsed, parentSheet, parentRule, onMutate);
  }

  const rule = mk(CSSUnknownRuleCls);
  const st: RuleState = {
    ...base,
    typeNum: 0,
    serialize() {
      if (sel) {
        const d = collapseCssSpace(String(parsed.declText || ""));
        return sel + (d ? " { " + d + " }" : " { }");
      }
      return collapseCssSpace(raw);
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
  const rule = constructRule(parsed, sheet, null, onMutate);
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
    if (cached) return cached;
  }
  const isStyleEl = !!(ownerNode && ownerNode.tagName === "STYLE");
  const isLinkEl = !!(ownerNode && ownerNode.tagName === "LINK");
  const rules: AnyCssRule[] = [];
  const ruleTexts: string[] = [];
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
  // Stylo reads <style> text, so CSSOM edits must be mirrored into the wasm child.
  function mirrorRuleTexts() {
    if (!(isStyleEl && id >= 0)) return;
    try {
      const joined = ruleTexts.join("\n");
      writeMirrorText(joined);
      lastParsedText = joined;
      lastStyleEpoch = readStyleEpoch();
      bumpMutationSeq();
    } catch {}
  }
  function remirror() {
    if (!(isStyleEl && id >= 0)) return;
    for (let idx = 0; idx < rules.length; idx++) {
      ruleTexts[idx] = ruleTextForCascade(rules[idx]);
    }
    ruleTexts.length = rules.length;
    mirrorRuleTexts();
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
  function reparseFromText(text: string) {
    rules.length = 0;
    ruleTexts.length = 0;
    mirrorTextId = -1;
    for (const p of splitStylesheetRules(text)) {
      if (!isConstructibleRuleKind(classifyRuleKind(p))) continue;
      const rule = constructRule(p, sheet, null, remirror);
      if (rule) {
        rules.push(rule);
        ruleTexts.push(ruleTextForCascade(rule));
      }
    }
    lastParsedText = text;
  }
  let linkRulesLoaded = false;
  function syncFromLink(strict: boolean) {
    if (linkRulesLoaded || id < 0 || !getExternalSheetRules) return;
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
    linkRulesLoaded = true;
  }
  function syncFromDom(strict = false) {
    if (isLinkEl) return syncFromLink(strict);
    if (!isStyleEl) return;
    const epoch = readStyleEpoch();
    if (lastStyleEpoch >= 0 && epoch === lastStyleEpoch) return;
    const cur = readNodeText();
    const expected = lastParsedText ?? ruleTexts.join("\n");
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
  // Mutators mirror all rules into `<style>` text; `<link>` remains network-backed.
  // Sync first to see direct style-text edits and preserve SecurityError for
  // opaque linked sheets.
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
      const rule = constructRule(parsed, sheet, null, remirror);
      if (!rule) throw ruleSyntaxError(text);
      const serialized = ruleTextForCascade(rule);
      const isAppend = i === rules.length;
      rules.splice(i, 0, rule);
      ruleTexts.splice(i, 0, serialized);
      if (
        isAppend &&
        isStyleEl &&
        id >= 0 &&
        mirrorTextId >= 0 &&
        !hasLiveWrapper(mirrorTextId) &&
        typeof dom.appendNodeText === "function"
      ) {
        try {
          const suffix = rules.length > 1 ? "\n" + serialized : serialized;
          if (dom.appendNodeText(mirrorTextId, suffix)) {
            lastParsedText = null;
            lastStyleEpoch = readStyleEpoch();
            bumpMutationSeq();
            return i;
          }
        } catch {}
      }
      mirrorRuleTexts();
      return i;
    },
    deleteRule(index) {
      syncFromDom(true);
      const i = Number(index) >>> 0;
      if (i >= rules.length) {
        throw new DOMException("Index out of bounds", "IndexSizeError");
      }
      rules.splice(i, 1);
      ruleTexts.splice(i, 1);
      mirrorRuleTexts();
    },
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

// A <link disabled> keeps its sheet object but is no longer associated with
// the document, so StyleSheet.ownerNode reports null until it is re-enabled.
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
    return isDisabledLinkOwner(owner) ? null : owner;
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
    return styleSheetFields(this).disabled;
  }
  set disabled(v: boolean) {
    const record = sheetRecord(this);
    if (record.fields.disabled === !!v) return;
    record.fields.disabled = !!v;
    record.backend.disabledChanged?.();
  }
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
    const mirrors = new Set<Element>();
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
    // A disabled sheet stays adopted but leaves the cascade, so its mirrors hold no rules.
    // Relative url() tokens are made absolute against the sheet's baseURL because
    // the mirror is parsed against the document base URL.
    const mirrorText = () =>
      fields.disabled
        ? ""
        : fields.baseUrl
          ? cssTextWithResolvedUrls(ruleTexts.join("\n"), fields.baseUrl)
          : ruleTexts.join("\n");
    const syncMirrors = () => {
      const text = mirrorText();
      const mediaText = fields.media.mediaText;
      for (const styleEl of mirrors) {
        try {
          styleEl.textContent = text;
          if (mediaText) styleEl.setAttribute("media", mediaText);
          else styleEl.removeAttribute("media");
        } catch {}
      }
    };
    const rerender = () => {
      for (let idx = 0; idx < rules.length; idx++) {
        ruleTexts[idx] = rules[idx].cssText;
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
        const rule = constructRule(parsed, this, null, rerender);
        if (!rule) throw ruleSyntaxError(text);
        rules.splice(i, 0, rule);
        ruleTexts.splice(i, 0, rule.cssText);
        syncMirrors();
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
        for (const p of splitStylesheetRules(String(text == null ? "" : text))) {
          const k = classifyRuleKind(p);
          // @import is disallowed in constructed sheets; drop it (and
          // non-rules) during replace instead of throwing mid-way.
          if (k === "import" || !isConstructibleRuleKind(k)) continue;
          const rule = constructRule(p, this, null, rerender);
          if (rule) {
            rules.push(rule);
            ruleTexts.push(rule.cssText);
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
        mirrors.add(styleEl);
        // Push the current rules now so the cascade sees them on the next paint,
        // gated by the sheet's media list.
        try {
          styleEl.textContent = mirrorText();
          const mediaText = fields.media.mediaText;
          if (mediaText) styleEl.setAttribute("media", mediaText);
          else styleEl.removeAttribute("media");
        } catch {}
      },
      detachMirror(styleEl) {
        mirrors.delete(styleEl);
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
function readTokenList(target: DOMTokenListCls): string[] {
  return parseTokens(readTokenAttr(tokenListState(target)));
}

const tokenListHandler: ProxyHandler<DOMTokenListCls> = {
  get(t, prop, receiver) {
    if (prop === "length") return readTokenList(t).length;
    // WebIDL iterable<DOMString>: WPT DOMTokenList-iteration checks that
    // these are Array.prototype's own functions. finalizeInterface would
    // wrap them on the prototype, so the proxy serves them.
    if (prop === "values") return Array.prototype.values;
    if (prop === "keys") return Array.prototype.keys;
    if (prop === "entries") return Array.prototype.entries;
    if (prop === "forEach") return Array.prototype.forEach;
    if (isIndexKey(prop)) {
      const index = Number(prop);
      const tokens = readTokenList(t);
      return index < tokens.length ? tokens[index] : undefined;
    }
    return Reflect.get(t, prop, receiver);
  },
  set(t, prop, value) {
    // Indexed writes are rejected.
    if (isIndexKey(prop)) return false;
    return Reflect.set(t, prop, value);
  },
  has(t, prop) {
    if (prop === "length") return true;
    if (prop === "values" || prop === "keys" || prop === "entries" || prop === "forEach")
      return true;
    if (isIndexKey(prop)) return Number(prop) < readTokenList(t).length;
    return prop in t;
  },
  ownKeys(t) {
    const tokens = readTokenList(t);
    const keys: (string | symbol)[] = [];
    for (let i = 0; i < tokens.length; i++) keys.push(String(i));
    keys.push("length");
    return keys;
  },
  getOwnPropertyDescriptor(t, prop) {
    if (prop === "length") return hiddenDescriptor(readTokenList(t).length);
    if (isIndexKey(prop)) {
      const index = Number(prop);
      const tokens = readTokenList(t);
      if (index < tokens.length) return indexDescriptor(tokens[index]);
    }
    return Reflect.getOwnPropertyDescriptor(t, prop);
  },
};

function makeDOMTokenList(
  el: Element,
  attr: string,
  supported?: ReadonlySet<string>,
): DOMTokenListCls {
  const target: DOMTokenListCls = Object.create(DOMTokenListCls.prototype);
  const proxy = new Proxy(target, tokenListHandler);
  // Both are registered: a prototype method runs on the proxy, and the
  // set trap runs the value setter on the target.
  const state: TokenListState = { el, attr, supported };
  tokenListStates.set(target, state);
  tokenListStates.set(proxy, state);
  return proxy;
}

// ----- NamedNodeMap -------------------------------------------------------
// Prototype methods keep own keys limited to indexes and attribute names.

// The map's backing state. list and byName are the owner's attribute
// snapshot, mutated in place so a held map sees setNamedItem and
// removeNamedItem. refresh re-syncs them when the document has mutated
// since the last read, which keeps the map live.
interface NamedNodeMapState {
  list: AttrCls[];
  byName: Record<string, AttrCls>;
  owner: Element | null;
  refresh: (() => void) | null;
}
const namedNodeMapStates = new WeakMap<object, NamedNodeMapState>();

// Syncs the map and returns its state, or undefined for a map that
// makeNamedNodeMap didn't create (NamedNodeMap.prototype itself).
function syncedNamedNodeMap(map: object): NamedNodeMapState | undefined {
  const state = namedNodeMapStates.get(map);
  state?.refresh?.();
  return state;
}

function ownerOrThrow(map: object, method: string): { state: NamedNodeMapState; owner: Element } {
  const state = namedNodeMapStates.get(map);
  if (!state?.owner) {
    throw new DOMException(
      method + ": NamedNodeMap is detached from an Element",
      "InvalidStateError",
    );
  }
  return { state, owner: state.owner };
}

function forgetAttr(state: NamedNodeMapState, attr: AttrCls): void {
  const idx = state.list.indexOf(attr);
  if (idx >= 0) state.list.splice(idx, 1);
  if (state.byName[attr.name] === attr) delete state.byName[attr.name];
}

// The supported property names skip names with uppercase letters only
// for an HTML element in an HTML document.
// https://dom.spec.whatwg.org/#ref-for-dfn-supported-property-names
function hidesUppercaseNames(list: AttrCls[]): boolean {
  const owner = list[0] && list[0]._ownerElement;
  const ownerNsEntry = owner && elemNs.get(owner._id);
  const isHtmlElement = !ownerNsEntry || ownerNsEntry.ns === "http://www.w3.org/1999/xhtml";
  const isHtmlDoc = !owner || elementOwnerIsHtml.get(owner._id) !== false;
  return isHtmlElement && isHtmlDoc;
}

// The proxy in makeNamedNodeMap serves the indexed and named reads.
class NamedNodeMapCls implements Idl.NamedNodeMap {
  readonly [index: number]: AttrCls | null;
  item(index: number) {
    const list = syncedNamedNodeMap(this)?.list;
    if (!list) return null;
    const idx = Number(index) >>> 0;
    return idx >= 0 && idx < list.length ? list[idx] : null;
  }
  getNamedItem(name: string) {
    const byName = syncedNamedNodeMap(this)?.byName;
    if (!byName || typeof name !== "string") return null;
    return byName[name] || null;
  }
  getNamedItemNS(ns: string | null, localName: string) {
    const list = syncedNamedNodeMap(this)?.list;
    if (!list || typeof localName !== "string") return null;
    const targetNs = ns === null || ns === undefined || ns === "" ? null : String(ns);
    for (const a of list) {
      const aNs = a.namespaceURI || null;
      if (aNs === targetNs && a.localName === localName) return a;
    }
    return null;
  }
  // The owner element does the work; the snapshot is then patched so a
  // held map sees the change without a re-read (WPT attributes.html).
  setNamedItem(attr: Idl.Attr) {
    const { state, owner } = ownerOrThrow(this, "setNamedItem");
    // SAFETY: page-visible Attr objects are created by this DOM shim as AttrCls.
    const localAttr = attr as AttrCls;
    const previous: AttrCls | null = owner.setAttributeNode(localAttr);
    if (previous && previous !== localAttr) forgetAttr(state, previous);
    if (state.list.indexOf(localAttr) === -1) state.list.push(localAttr);
    state.byName[localAttr.name] = localAttr;
    return previous || null;
  }
  setNamedItemNS(attr: Idl.Attr) {
    return this.setNamedItem(attr);
  }
  removeNamedItem(name: string) {
    const { state, owner } = ownerOrThrow(this, "removeNamedItem");
    const attr: AttrCls | null = state.byName[String(name)] || owner.getAttributeNode(String(name));
    if (!attr) {
      throw new DOMException(`removeNamedItem: no attribute named '${name}'`, "NotFoundError");
    }
    owner.removeAttributeNode(attr);
    forgetAttr(state, attr);
    return attr;
  }
  removeNamedItemNS(ns: string | null, localName: string) {
    const { state, owner } = ownerOrThrow(this, "removeNamedItemNS");
    const attr = this.getNamedItemNS(ns, localName);
    if (!attr) {
      throw new DOMException(
        `removeNamedItemNS: no attribute (${ns}, ${localName})`,
        "NotFoundError",
      );
    }
    owner.removeAttributeNode(attr);
    forgetAttr(state, attr);
    return attr;
  }
  get length() {
    return syncedNamedNodeMap(this)?.list.length ?? 0;
  }
  [Symbol.iterator](): ArrayIterator<AttrCls> {
    return (syncedNamedNodeMap(this)?.list ?? [])[Symbol.iterator]();
  }
}

function makeNamedNodeMap(
  list: AttrCls[],
  byName: Record<string, AttrCls>,
  owner: Element | null = null,
  refresh: (() => void) | null = null,
): NamedNodeMapCls {
  const target: NamedNodeMapCls = Object.create(NamedNodeMapCls.prototype);
  // Without an explicit owner, take the first attribute's owner element.
  if (!owner && list.length > 0 && list[0]._ownerElement) {
    owner = list[0]._ownerElement;
  }
  const state: NamedNodeMapState = { list, byName, owner, refresh };
  const sync = () => {
    refresh?.();
  };
  const proxy = new Proxy(target, {
    get(t, prop, receiver) {
      sync();
      if (typeof prop === "string" && /^\d+$/.test(prop)) {
        const i = +prop;
        return i < list.length ? list[i] : undefined;
      }
      // An attribute named like a prototype member (`item`, `length`,
      // `toString`) doesn't shadow it (WPT attributes-namednodemap.html).
      if (typeof prop === "string" && byName[prop] !== undefined && !(prop in t)) {
        return byName[prop];
      }
      return Reflect.get(t, prop, receiver);
    },
    set() {
      return false;
    },
    has(t, prop) {
      sync();
      if (typeof prop === "string" && /^\d+$/.test(prop)) {
        return +prop < list.length;
      }
      if (typeof prop === "string" && prop in byName) return true;
      return prop in t;
    },
    ownKeys() {
      sync();
      const keys: (string | symbol)[] = [];
      for (let i = 0; i < list.length; i++) keys.push(String(i));
      const hideUppercase = hidesUppercaseNames(list);
      for (const k of Object.keys(byName)) {
        if (hideUppercase && /[A-Z]/.test(k)) continue;
        keys.push(k);
      }
      return keys;
    },
    getOwnPropertyDescriptor(t, prop) {
      sync();
      if (typeof prop === "string" && /^\d+$/.test(prop)) {
        const i = +prop;
        if (i < list.length) {
          return {
            value: list[i],
            writable: false,
            enumerable: true,
            configurable: true,
          };
        }
      }
      // Agree with ownKeys on which names are own.
      if (
        typeof prop === "string" &&
        byName[prop] !== undefined &&
        !(hidesUppercaseNames(list) && /[A-Z]/.test(prop))
      ) {
        return {
          value: byName[prop],
          writable: false,
          enumerable: false,
          configurable: true,
        };
      }
      return Reflect.getOwnPropertyDescriptor(t, prop);
    },
  });
  // Prototype methods run with the proxy as `this`; internal code may
  // hold the target.
  namedNodeMapStates.set(target, state);
  namedNodeMapStates.set(proxy, state);
  return proxy;
}

function filterByQualifiedName(candidates: Element[], qname: string): Element[] {
  const asciiLower = qname.replace(/[A-Z]/g, (c) => c.toLowerCase());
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

function scopedQuerySelector(rootId: number, selector: unknown): Element | null {
  const all = scopedQuerySelectorAll(rootId, selector);
  return all.length > 0 ? all[0] : null;
}

const pseudoElementRegex =
  /(?<!:)::(?:first-line|first-letter|before|after|placeholder|selection|backdrop|marker|file-selector-button|cue|cue-region|target-text|spelling-error|grammar-error|highlight|part|slotted|view-transition|view-transition-group|view-transition-image-pair|view-transition-old|view-transition-new)(?![a-zA-Z0-9_-])|(?<!:):(?:first-line|first-letter|before|after)(?![a-zA-Z0-9_-])(?!\s*\()/;
export function selectorHasPseudoElement(selector: string): boolean {
  return pseudoElementRegex.test(selector);
}

function scopedQuerySelectorAll(rootId: number, selectorArg: unknown): NodeListCls<Element> {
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
      // The wasm selector parser may throw any value, not just an Error.
      const e = err as { message?: unknown } | null | undefined;
      throw new DOMException(
        "Failed to execute 'querySelectorAll': '" +
          selector +
          "' is not a valid selector. " +
          (e && e.message ? e.message : String(e)),
        "SyntaxError",
      );
    }
    return makeStaticNodeList([]);
  }
  let ids: number[];
  try {
    ids = Array.from<number>(
      rootId === DOCUMENT_ID
        ? dom.querySelectorAll(selector)
        : dom.querySelectorAllInSubtree(rootId, selector),
    );
  } catch (err) {
    throw new DOMException(
      "Failed to execute 'querySelectorAll': '" +
        selector +
        "' is not a valid selector. " +
        (err && (err as Error).message ? (err as Error).message : String(err)),
      "SyntaxError",
    );
  }
  const matches: Element[] = [];
  for (const id of ids) {
    const el = elementFor(id);
    if (el) matches.push(el);
  }
  return makeStaticNodeList(matches);
}

const nodeListLenSym = Symbol.for("kitesurf.nodeListLength");
Object.defineProperty(NodeListCls.prototype, "length", {
  configurable: true,
  enumerable: false,
  get() {
    const v = this[nodeListLenSym];
    return typeof v === "number" ? v : 0;
  },
});

/** Creates a NodeList snapshot whose contents do not track later DOM changes. */
function makeStaticNodeList<T extends NodeBase>(items: ArrayLike<T>): NodeListCls<T> {
  // SAFETY: every numeric index and the length slot are installed before return.
  type WritableNodeList = {
    -readonly [K in keyof NodeListCls<T>]: NodeListCls<T>[K];
  } & { [nodeListLenSym]: number };
  const writable = Object.create(NodeListCls.prototype) as WritableNodeList;
  const snapshot = Array.from(items);
  const n = snapshot.length;
  for (let i = 0; i < n; i++) writable[i] = snapshot[i];
  writable[nodeListLenSym] = n;
  // item() reads the list through this getter, so give the static list one.
  nodeListGetters.set(writable, () => snapshot);
  return writable;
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
  styleSheetFields,
  CSSOM_GLOBALS,
  NamedNodeMapCls,
  makeNodeList,
  makeHtmlCollection,
  makeChildrenCollection,
  makeDOMTokenList,
  makeNamedNodeMap,
  makeStyleSheetStub,
  makeStyleSheetList,
  scopedQuerySelector,
  scopedQuerySelectorAll,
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
