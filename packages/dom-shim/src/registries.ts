// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Holds the shared node, form, collection, and mutation registries used by the shim.

import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { HTML_NS } from "./constants.js";
import type { MutationHint } from "./mutations/seq.js";
import type { MutationObserverImpl } from "./mutations/observer.js";
import type { NodeBase } from "./node-base.js";
import type {
  AttrCls,
  CSSStyleSheetCtor,
  DOMTokenListCls,
  DocumentFragmentImpl,
  HtmlCollectionCls,
  HTMLOptionsCollectionCls,
  NamedNodeMapCls,
  NodeListCls,
} from "./collections.js";
import type { DetachedDocument, DocumentImpl } from "./document.js";
import type { ParsedDocument, ParsedElement, ParsedFragment } from "./parser.js";

export interface InputControlState {
  valueDirty: boolean;
  value: string;
  userEdited: boolean;
  checkedDirty: boolean;
  checked: boolean;
  indeterminate?: boolean;
  defaultValueAttr?: string;
}

export const cache = new Map<number, NodeBase>();

export const weakWrappers = new Map<number, WeakRef<NodeBase>>();

// The parser's wrappers of page nodes: adopted ones, and those their members return. nodeFor can
// replace an adopted one in `cache`, so only this map tells the sweep that a script may hold it.
export const adoptedWrappers = new Map<number, ParsedElement>();

export const weakAdoptedWrappers = new Map<number, WeakRef<ParsedElement>>();

function heldOrWeak<T extends object>(
  held: Map<number, T>,
  weak: Map<number, WeakRef<T>>,
  nodeId: number,
): T | undefined {
  const strong = held.get(nodeId);
  if (strong) return strong;
  const ref = weak.get(nodeId);
  if (!ref) return undefined;
  const w = ref.deref();
  if (w === undefined) weak.delete(nodeId);
  return w;
}

export function liveWrapper(nodeId: number): NodeBase | undefined {
  return heldOrWeak(cache, weakWrappers, nodeId);
}

export function liveAdoptedWrapper(nodeId: number): ParsedElement | undefined {
  return heldOrWeak(adoptedWrappers, weakAdoptedWrappers, nodeId);
}

export function hasLiveWrapper(nodeId: number): boolean {
  return liveWrapper(nodeId) !== undefined || liveAdoptedWrapper(nodeId) !== undefined;
}

// What other modules keep by the id of a page node. No later node gets the id, so it only matters
// for a node that lives on elsewhere.
export const tablesByNodeId: Array<{ delete(id: number): unknown }> = [];

export function forgetNodeIds(ids: Iterable<number>): void {
  for (const id of ids) {
    weakWrappers.delete(id);
    weakAdoptedWrappers.delete(id);
    formState.delete(id);
    inputState.delete(id);
    optionSelected.delete(id);
    selectionState.delete(id);
    customValidity.delete(id);
    elemNs.delete(id);
    xmlOwned.delete(id);
    elementOwnerIsHtml.delete(id);
    attrNs.delete(id);
    fragmentIds.delete(id);
    const contents = templateContentFragment.get(id);
    if (contents) templateOfContent.delete(contents._id);
    templateContentFragment.delete(id);
    templateOfContent.delete(id);
    stampedPiIds.delete(id);
    commentData.delete(id);
    linkLoadFired.delete(id);
    elementScrollendSeq.delete(id);
    activationListenerIds.delete(id);
  }
}

// Nodes that took a listener for an event a click fires; a superset, since removing one does not
// update it. `activationListenerNodeIds` re-checks each id against the live listener registry.
export const activationListenerIds = new Set<number>();

// The URL whose event a link fired, and the load it was for: 0 if it fired before the sheet came.
// The same URL loads again after the link was disabled, and then the event is due again.
export const linkLoadFired = new Map<number, { href: string; load: number }>();

export const formState = new Map<number, { value?: string; checked?: boolean }>();

// A form's page-facing proxy lets named controls override its members. The engine's form
// algorithms read members off the form behind it, as a browser's own steps never see named
// properties, and keep the proxy as `this` and event target so listeners see the page's form.
const formProxyTargets = new WeakMap<object, object>();
const formPageProxies = new WeakMap<object, object>();

export function registerFormProxy(proxy: object, form: object): void {
  formProxyTargets.set(proxy, form);
  formPageProxies.set(form, proxy);
}

// The page-facing proxy for a form, for registries keyed by the wrapper the page sees.
export function formPageProxy<T extends object>(form: T): T {
  const proxy = formPageProxies.get(form);
  return proxy === undefined ? form : (proxy as T);
}

export function formBehindProxy<T extends object>(form: T): T {
  const behind = formProxyTargets.get(form);
  return behind === undefined ? form : (behind as T);
}

export const inputState = new Map<number, InputControlState>();

// The visible text of a text control, for the selection stringifier.
export function visibleInputValue(el: { _id: number; value: string | number }): string {
  return String(el.value);
}

export let selectSeq = 0;
export function bumpSelectSeq(): void {
  selectSeq = (selectSeq + 1) | 0;
}
export class SelectednessMap<K, V> extends Map<K, V> {
  override set(key: K, value: V): this {
    bumpSelectSeq();
    return super.set(key, value);
  }
  override delete(key: K): boolean {
    bumpSelectSeq();
    return super.delete(key);
  }
  override clear(): void {
    bumpSelectSeq();
    super.clear();
  }
}
export class SelectednessWeakMap<K extends object, V> extends WeakMap<K, V> {
  override set(key: K, value: V): this {
    bumpSelectSeq();
    return super.set(key, value);
  }
  override delete(key: K): boolean {
    bumpSelectSeq();
    return super.delete(key);
  }
}

export interface Selectedness {
  selected: boolean;
  dirty: boolean;
}
export const optionSelected = new SelectednessMap<number, Selectedness>();

// The same for parsed controls. They are their own keys, as a page node can have the id of one, and
// the state must not keep their document.
export const parsedInputState = new WeakMap<object, InputControlState>();
export const parsedOptionSelected = new SelectednessWeakMap<object, Selectedness>();

export const selectionState = new Map<number, { start: number; end: number; direction: string }>();

export const customValidity = new Map<number, string>();

export const elemNs = new Map<number, { qname: string; ns: string | null; viaNS?: boolean }>();

export const xmlOwned = new Set<number>();

// XML fragments go through the HTML parser, and nodes from another document through createElement.
// Both leave a prefix inside the wasm local name, which hides the local name the page sees.
let wasmNamesHoldPrefix = false;

export function noteWasmNameHoldsPrefix(): void {
  wasmNamesHoldPrefix = true;
}

const PLAIN_TAG_NAME = /^[A-Za-z_][A-Za-z0-9_-]*$/;

// A selector that finds every element the page may know by `name`, and possibly others. The wasm
// node holds the name as given or in lower case, and `*` covers what a type selector cannot.
export function tagNameSelector(name: string): string {
  if (wasmNamesHoldPrefix || !PLAIN_TAG_NAME.test(name)) return "*";
  const lower = name.replace(/[A-Z]/g, (c) => c.toLowerCase());
  return lower === name ? name : name + "," + lower;
}

// The same for a local name, which counts as it is written. No type selector finds an HTML element
// with an upper case name.
export function localNameSelector(namespace: string | null, name: string): string {
  const canBeHtml = namespace === "*" || namespace === HTML_NS;
  return canBeHtml && /[A-Z]/.test(name) ? "*" : tagNameSelector(name);
}

export const hostIdToDoc = new Map<number, DetachedDocument>();

// Every document of the page but `document` itself, by its wrapper. The map above finds them by
// the id of their host.
export const detachedDocuments = new WeakSet<object>();

// Handed-out Attrs stay with their owner wrapper; weak keys let dropped trees go.
export const attrInstances = new WeakMap<object, Map<string, AttrCls>>();

export const elementOwnerIsHtml = new Map<number, boolean>();

// A node's document, when it isn't the live page document. DOMParser
// documents count: a node can be adopted into one.
export type NodeOwnerDocument = DocumentImpl | DetachedDocument | ParsedDocument;
export const nodeOwnerDoc = new WeakMap<object, NodeOwnerDocument>();

export const syntheticParent = new WeakMap<object, DocumentImpl | DetachedDocument>();

export const attrNs = new Map<
  number,
  Map<
    string,
    { ns: string | null; prefix: string | null; localName: string; qname: string; parsed?: boolean }
  >
>();

const MAX_XML_BYTES = 64 * 1024 * 1024;
const RealmRangeError = globalThis.RangeError;

// The attribute names the XML writer cannot read from the tree: one line per setAttributeNS
// attribute with element id, stored name, prefix, local name and namespace, tab-separated.
export function xmlScriptedNames(): string {
  let out = "";
  for (const [elementId, attributes] of attrNs) {
    for (const [stored, info] of attributes) {
      if (info.parsed || !info.ns) continue;
      const fields = [String(elementId), stored, info.prefix ?? "", info.localName, info.ns];
      if (fields.some((field) => /[\t\n]/.test(field))) continue;
      const line = `${fields.join("\t")}\n`;
      if (out.length + line.length > MAX_XML_BYTES) {
        throw new RealmRangeError("Invalid string length");
      }
      out += line;
    }
  }
  return out;
}

export const fragmentIds = new Set<number>();

export const templateContentFragment = new Map<number, DocumentFragmentImpl>();

// The template each content fragment belongs to, so an ancestor walk can step from the
// fragment to its template.
export const templateOfContent = new Map<number, number>();

export const stampedPiIds = new Set<number>();

export const commentData = new Map<number, string>();

// Weak refs keep identity while held; page mutations pin a list to its owner.
export const nodeListCache = new WeakMap<object, WeakRef<NodeListCls<NodeBase>>>();
export const childrenCache = new WeakMap<object, WeakRef<HtmlCollectionCls>>();
export const pinnedNodeLists = new WeakMap<object, Set<NodeListCls<NodeBase>>>();
export const pinnedChildren = new WeakMap<object, HtmlCollectionCls>();

// An element has one map of its attributes for as long as a script can tell. Pages that compare
// trees read it from every element once, so the shim does not hold it.
export const attributesCache = new WeakMap<object, WeakRef<NamedNodeMapCls>>();
export const optionsCache = new WeakMap<object, HTMLOptionsCollectionCls>();

// Weak refs keep identity while held; expandos pin a list via pinnedTokenLists in collections.ts.
export const classListCache = new WeakMap<object, WeakRef<DOMTokenListCls>>();

export const relListCache = new WeakMap<object, WeakRef<DOMTokenListCls>>();
export const htmlForCache = new WeakMap<object, WeakRef<DOMTokenListCls>>();
export const sandboxCache = new WeakMap<object, WeakRef<DOMTokenListCls>>();
export const sizesCache = new WeakMap<object, WeakRef<DOMTokenListCls>>();

// What a NodeList lists now, by the list that the page holds. Reads by index through the list
// itself would each go through its proxy.
export interface NodeListSource {
  items(): NodeBase[];
  itemAt?(index: number): NodeBase | undefined;
}
export const nodeListSources = new WeakMap<object, NodeListSource>();

// A sheet holds its owner, so its cache must not outlive the owner's wrapper.
export const sheetCache = new WeakMap<object, CSSStyleSheetCtor>();

// Canvas node ID to weak wrapper reference. The wrapper holds its
// context identity; finalization releases the wasm surface without
// pinning the wrapper. Keep this cache through unrelated DOM resets.
export const canvas2dCache = new Map<number, { deref(): object | undefined }>();

export const postMutationHooks: Array<(hint?: MutationHint) => void> = [];

export const moPendingObservers = new Set<MutationObserverImpl>();

export const parsedHandleXml = new WeakSet<object>();
// XML handles whose elements carry their namespace and prefix (core's XmlDocument), where the
// other XML handles hold HTML-parsed elements whose namespace the shim infers from xmlns.
export const parsedHandleExactNames = new WeakSet<object>();

// Registries keyed by a DomHandle keep the handle off the page-visible object, but
// the collection prototypes are shared with the page: a replaced method must never
// receive the handle. Every such call goes through a method bound here at module
// load, so it allocates no argument list and ignores later page replacements.
const nativeCall = Function.prototype.call;
const nativeBind = Function.prototype.bind;

// `bind.call(bind, call)` with all three intrinsics captured at module load: the
// result invokes a method with its first argument as `this`, so later page
// replacements of `call`, `bind` or a prototype method cannot intercept the call.
const uncurriedBinder = Reflect.apply(nativeBind, nativeBind, [nativeCall]) as (
  fn: unknown,
) => unknown;
function bindCall<T>(fn: unknown): T {
  return uncurriedBinder(fn) as T;
}

const weakMapGet = bindCall<<K extends object, V>(map: WeakMap<K, V>, key: K) => V | undefined>(
  WeakMap.prototype.get,
);
const weakMapSet = bindCall<<K extends object, V>(map: WeakMap<K, V>, key: K, value: V) => void>(
  WeakMap.prototype.set,
);
const weakMapRemove = bindCall<<K extends object, V>(map: WeakMap<K, V>, key: K) => boolean>(
  WeakMap.prototype.delete,
);
const weakSetHas = bindCall<(set: WeakSet<object>, key: object) => boolean>(WeakSet.prototype.has);
const weakSetAdd = bindCall<(set: WeakSet<object>, key: object) => void>(WeakSet.prototype.add);

export function weakMapLookup<K extends object, V>(map: WeakMap<K, V>, key: K): V | undefined {
  return weakMapGet(map, key);
}

export function weakMapStore<K extends object, V>(map: WeakMap<K, V>, key: K, value: V): void {
  weakMapSet(map, key, value);
}

export function weakSetContains(set: WeakSet<object>, key: object): boolean {
  return weakSetHas(set, key);
}

export function weakSetInsert(set: WeakSet<object>, key: object): void {
  weakSetAdd(set, key);
}

const finalizationRegister =
  typeof FinalizationRegistry !== "undefined"
    ? bindCall<(registry: FinalizationRegistry<unknown>, target: object, held: unknown) => void>(
        FinalizationRegistry.prototype.register,
      )
    : null;

// Register a held value without resolving `register` off the prototype again.
export function registerFinalizationHeld(
  registry: FinalizationRegistry<unknown>,
  target: object,
  held: unknown,
): void {
  if (finalizationRegister) finalizationRegister(registry, target, held);
}

// A wasm handle and the parser wrappers of its nodes. Only those wrappers and the document's lead
// here, so it is unreachable, and the handle free to go, once a script holds none of them.
export interface ParsedSource {
  readonly handle: DomHandle;
  readonly wrappers: Map<number, ParsedElement | ParsedFragment>;
  // The custom elements of the page that scripts moved here. Only they have callbacks, and a
  // document without one never looks for any.
  custom?: Set<object>;
}

// A parser wrapper's source, kept off the page-visible object: page code can
// read and replace any property it can see.
const parsedSources = new WeakMap<object, ParsedSource>();

export function parsedSource(node: object): ParsedSource | undefined {
  return weakMapLookup(parsedSources, node);
}

export function parsedHandle(node: object): DomHandle | undefined {
  return parsedSource(node)?.handle;
}

export function hasParsedHandle(node: object): boolean {
  return parsedHandle(node) !== undefined;
}

export function registerParsedSource(node: object, source: ParsedSource): void {
  weakMapStore(parsedSources, node, source);
}

export function unregisterParsedSource(node: object): void {
  weakMapRemove(parsedSources, node);
}

// The classes of parsed elements, by the page interface that each stands for. Their prototypes are
// not the page's, so `instanceof` finds a parsed element here.
export const parsedClasses = new Map<object, { readonly prototype: object }>();

// A custom element in a parsed document has the members of its class before those of a parsed
// element. `members` are the latter, and `page` is the prototype that it had in the page.
export const customShapes = new WeakMap<
  object,
  { readonly page: object; readonly members: object }
>();

// The id of a node in the page, or -1. A script can move a node into a parsed document while an
// observer still has it, and the id that it has there is another node's in the page.
export function pageNodeId(node: unknown): number {
  if (typeof node !== "object" || node === null || hasParsedHandle(node)) return -1;
  const id: unknown = Reflect.get(node, "_id");
  return typeof id === "number" ? id : -1;
}

export const boundFromGlobal = new WeakMap<object, Function>();

export const elementScrollendSeq = new Map<number, number>();

export let scrollendSeq = 0;
export let localScrollX = 0;
export let localScrollY = 0;

export function bumpScrollendSeq(): number {
  scrollendSeq++;
  return scrollendSeq;
}

export function setLocalScroll(x: number, y: number): void {
  localScrollX = x;
  localScrollY = y;
}

export function resetRegistries(): void {
  cache.clear();
  weakWrappers.clear();
  adoptedWrappers.clear();
  weakAdoptedWrappers.clear();
  formState.clear();
  inputState.clear();
  optionSelected.clear();
  selectionState.clear();
  customValidity.clear();
  elemNs.clear();
  xmlOwned.clear();
  wasmNamesHoldPrefix = false;
  hostIdToDoc.clear();
  elementOwnerIsHtml.clear();
  attrNs.clear();
  fragmentIds.clear();
  templateContentFragment.clear();
  templateOfContent.clear();
  stampedPiIds.clear();
  commentData.clear();
  linkLoadFired.clear();
  moPendingObservers.clear();
  elementScrollendSeq.clear();
  activationListenerIds.clear();
  scrollendSeq = 0;
  localScrollX = 0;
  localScrollY = 0;
}
