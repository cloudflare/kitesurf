// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the XML/DOM node interfaces the wasm tree has no wrapper for and
// installs the core non-sanitizer IDL gaps on the existing prototypes. The install
// patches prototypes because the owning classes live in modules this one must not
// edit; every member is own, enumerable and configurable, so repeats are no-ops.

import type * as Idl from "./idl/types.generated.js";
import { KsDocumentTimeline } from "./animations.js";
import {
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  MAX_NODE_ANCESTOR_HOPS,
  PROCESSING_INSTRUCTION_NODE,
  TEXT_NODE,
} from "./constants.js";
import { installIdlHandlersOn } from "./element/event-handlers.js";
import type { EventHandlerName } from "./event-handler-names.js";
import { CharacterDataNode, TextNode } from "./node-base.js";
import { liveWindow, nextSyntheticId } from "./state.js";
import { validatePIArgs } from "./util/validation.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

// An interface object: a constructor, so its prototype is an object.
type InterfaceObject = Function & { readonly prototype: object };

// The install targets the parent wires from index.ts. Each entry is the
// constructor whose prototype receives the patch.
export interface CoreDomInstallTargets {
  Node: Function & { readonly prototype: object };
  CharacterData: Function & { readonly prototype: object };
  Text: Function & { readonly prototype: object };
  DocumentType: Function & { readonly prototype: object };
  DocumentFragment: Function & { readonly prototype: object };
  Element: Function & { readonly prototype: object };
  Document: Function & { readonly prototype: object };
  DocumentImpl?: Function & { readonly prototype: object };
  ShadowRoot: Function & { readonly prototype: object };
  createCaretPosition?: (offsetNode: unknown, offset: number) => unknown;
  createDocumentTimeline?: () => unknown;
}

export interface CoreDomInterfaces {
  ProcessingInstruction: typeof ProcessingInstructionNode;
  CDATASection: typeof CDATASectionNode;
  DOMStringList: typeof DOMStringListImpl;
  HTMLAllCollection: typeof HTMLAllCollectionImpl;
}

const hasOwn = Object.prototype.hasOwnProperty;

// The prototype swap retypes a wasm-backed wrapper; no runtime check can express
// that, so the assertion stays inside this one helper.
function asInterface<T>(value: object): T {
  return value as T;
}

// --- Descriptor plumbing ---------------------------------------------------

function findDescriptor(
  source: object | null | undefined,
  name: PropertyKey,
): PropertyDescriptor | undefined {
  for (let cur: object | null = source ?? null; cur !== null; cur = Object.getPrototypeOf(cur)) {
    const desc = Object.getOwnPropertyDescriptor(cur, name);
    if (desc) return desc;
  }
  return undefined;
}

/** Makes `name` own on `target` from the descriptor on `source`'s chain; a member
 * `target` already owns is left alone, so the install stays idempotent. */
function copyOwnDescriptor(
  target: object,
  source: object | null | undefined,
  name: string,
): boolean {
  if (hasOwn.call(target, name)) return false;
  const desc = findDescriptor(source, name);
  if (!desc) return false;
  const copy: PropertyDescriptor = { enumerable: true, configurable: true };
  if (desc.get || desc.set) {
    copy.get = desc.get;
    copy.set = desc.set;
  } else {
    copy.value = desc.value;
    copy.writable = true;
  }
  Object.defineProperty(target, name, copy);
  return true;
}

function defineMethod(target: object, name: string, fn: Function, length: number): void {
  Object.defineProperty(fn, "length", {
    value: length,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(target, name, {
    value: fn,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

function defineMethodIfAbsent(target: object, name: string, fn: Function, length: number): boolean {
  if (hasOwn.call(target, name)) return false;
  defineMethod(target, name, fn, length);
  return true;
}

function defineAccessor(
  target: object,
  name: string,
  get: (this: object) => unknown,
  set?: (this: object, value: unknown) => void,
): void {
  Object.defineProperty(target, name, {
    get,
    set,
    enumerable: true,
    configurable: true,
  });
}

function defineAccessorIfAbsent(
  target: object,
  name: string,
  get: (this: object) => unknown,
  set?: (this: object, value: unknown) => void,
): boolean {
  if (hasOwn.call(target, name)) return false;
  defineAccessor(target, name, get, set);
  return true;
}

function callMethod(receiver: object, name: string, args: readonly unknown[]): unknown {
  const fn: unknown = Reflect.get(receiver, name);
  if (typeof fn !== "function") return undefined;
  return fn.apply(receiver, args);
}

// The handler installer accepts any `on*` name; the EventHandlerName union only
// lists the ones another module already declares.
function handlerNames(...names: string[]): readonly EventHandlerName[] {
  return names as readonly EventHandlerName[];
}

// --- ProcessingInstruction ------------------------------------------------

const piTargets = new WeakMap<object, string>();
const piSheets = new WeakMap<object, Idl.CSSStyleSheet | null>();
const piData = new WeakMap<object, string>();
const piAttrs = new WeakMap<object, Map<string, string>>();

// TextNode's own `data` accessor. A wrapped processing instruction keeps the
// wasm-backed text, so it delegates here instead of copying the write path.
const textDataDescriptor: PropertyDescriptor | undefined = Object.getOwnPropertyDescriptor(
  TextNode.prototype,
  "data",
);
const textRefreshDescriptor: PropertyDescriptor | undefined = Object.getOwnPropertyDescriptor(
  TextNode.prototype,
  "_refreshTextInfo",
);

function piText(receiver: object): string {
  const stored = piData.get(receiver);
  if (stored !== undefined) return stored;
  if (typeof Reflect.get(receiver, "_refreshTextInfo") === "function") {
    const read = textDataDescriptor?.get;
    if (read) return String(read.call(receiver) ?? "");
  }
  const info: unknown = Reflect.get(receiver, "_info");
  if (info && typeof info === "object") {
    const value: unknown = Reflect.get(info, "nodeValue");
    if (typeof value === "string") return value;
  }
  return "";
}

function writePiText(receiver: object, next: string): void {
  const stored = piData.get(receiver);
  const isWasmBacked = typeof Reflect.get(receiver, "_refreshTextInfo") === "function";
  if (stored === undefined && isWasmBacked) {
    const write = textDataDescriptor?.set;
    if (write) {
      write.call(receiver, next);
      return;
    }
  }
  piData.set(receiver, next);
  const info: unknown = Reflect.get(receiver, "_info");
  if (info && typeof info === "object") Reflect.set(info, "nodeValue", next);
}

function setPiData(receiver: object, value: unknown): void {
  piAttrs.delete(receiver);
  writePiText(receiver, String(value));
}

function isPseudoAttributeSpace(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d;
}

// Single pass over the data, so a hostile `<?pi ...?>` cannot backtrack.
function parsePseudoAttributes(data: string): Map<string, string> {
  const out = new Map<string, string>();
  const length = data.length;
  let i = 0;
  while (i < length) {
    while (i < length && isPseudoAttributeSpace(data.charCodeAt(i))) i++;
    if (i >= length) break;
    const nameStart = i;
    while (i < length) {
      const code = data.charCodeAt(i);
      if (isPseudoAttributeSpace(code) || code === 0x3d) break;
      i++;
    }
    const name = data.slice(nameStart, i);
    while (i < length && isPseudoAttributeSpace(data.charCodeAt(i))) i++;
    let value = "";
    if (i < length && data.charCodeAt(i) === 0x3d) {
      i++;
      while (i < length && isPseudoAttributeSpace(data.charCodeAt(i))) i++;
      const quote = i < length ? data.charCodeAt(i) : -1;
      if (quote === 0x22 || quote === 0x27) {
        i++;
        const valueStart = i;
        while (i < length && data.charCodeAt(i) !== quote) i++;
        value = data.slice(valueStart, i);
        if (i < length) i++;
      } else {
        const valueStart = i;
        while (i < length && !isPseudoAttributeSpace(data.charCodeAt(i))) i++;
        value = data.slice(valueStart, i);
      }
    }
    if (name.length > 0) out.set(name, value);
  }
  return out;
}

function serializePseudoAttributes(attrs: Map<string, string>): string {
  const parts: string[] = [];
  for (const [name, value] of attrs) {
    parts.push(name + '="' + value.replace(/"/g, "&quot;") + '"');
  }
  return parts.join(" ");
}

function pseudoAttrs(receiver: object): Map<string, string> {
  const cached = piAttrs.get(receiver);
  if (cached) return cached;
  const parsed = parsePseudoAttributes(piText(receiver));
  piAttrs.set(receiver, parsed);
  return parsed;
}

function validatePseudoAttributeName(name: string): void {
  if (name.length === 0 || /[\s=>/]/.test(name)) {
    throw new DOMException("'" + name + "' is not a valid attribute name", "InvalidCharacterError");
  }
}

class ProcessingInstructionNode extends CharacterDataNode {
  // The pinned IDL makes ProcessingInstruction constructible with length 1, even
  // though a browser only mints one through createProcessingInstruction().
  constructor(target: string, data?: string) {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to construct 'ProcessingInstruction': 1 argument required, but only 0 present.",
      );
    }
    const nodeTarget = String(target);
    const nodeData = data === undefined ? "" : String(data);
    validatePIArgs(nodeTarget, nodeData);
    // A page-constructed instruction has no wasm node: it is a synthetic node
    // with a negative id, the way a created doctype is.
    super(nextSyntheticId(), {
      nodeType: PROCESSING_INSTRUCTION_NODE,
      nodeName: nodeTarget,
      localName: "",
      nodeValue: nodeData,
    });
    piTargets.set(this, nodeTarget);
    piData.set(this, nodeData);
  }
  get nodeType(): number {
    return PROCESSING_INSTRUCTION_NODE;
  }
  get nodeName(): string {
    return piTargets.get(this) ?? "";
  }
  get target(): string {
    return piTargets.get(this) ?? "";
  }
  // No stylesheet is ever attached to an instruction in this sandbox.
  get sheet(): Idl.CSSStyleSheet | null {
    return piSheets.get(this) ?? null;
  }
  get data(): string {
    return piText(this);
  }
  set data(value: unknown) {
    setPiData(this, value);
  }
  get nodeValue(): string {
    return piText(this);
  }
  set nodeValue(value: string | null) {
    setPiData(this, value == null ? "" : value);
  }
  get textContent(): string {
    return piText(this);
  }
  set textContent(value: string | null) {
    setPiData(this, value == null ? "" : value);
  }
  get length(): number {
    return piText(this).length;
  }
  substringData(offset: number, count: number): string {
    const s = piText(this);
    const o = offset >>> 0;
    if (o > s.length) throw new DOMException("Index out of range", "IndexSizeError");
    return s.slice(o, o + (count >>> 0));
  }
  appendData(data: string): void {
    setPiData(this, piText(this) + String(data));
  }
  insertData(offset: number, data: string): void {
    const s = piText(this);
    const o = offset >>> 0;
    if (o > s.length) throw new DOMException("Index out of range", "IndexSizeError");
    setPiData(this, s.slice(0, o) + String(data) + s.slice(o));
  }
  deleteData(offset: number, count: number): void {
    const s = piText(this);
    const o = offset >>> 0;
    if (o > s.length) throw new DOMException("Index out of range", "IndexSizeError");
    setPiData(this, s.slice(0, o) + s.slice(o + (count >>> 0)));
  }
  replaceData(offset: number, count: number, data: string): void {
    const s = piText(this);
    const o = offset >>> 0;
    if (o > s.length) throw new DOMException("Index out of range", "IndexSizeError");
    setPiData(this, s.slice(0, o) + String(data) + s.slice(o + (count >>> 0)));
  }
  hasAttributes(): boolean {
    return pseudoAttrs(this).size > 0;
  }
  getAttributeNames(): string[] {
    return Array.from(pseudoAttrs(this).keys());
  }
  getAttribute(name: string): string | null {
    return pseudoAttrs(this).get(String(name)) ?? null;
  }
  hasAttribute(name: string): boolean {
    return pseudoAttrs(this).has(String(name));
  }
  setAttribute(name: string, value: string): void {
    const key = String(name);
    validatePseudoAttributeName(key);
    const attrs = pseudoAttrs(this);
    attrs.set(key, String(value));
    writePiText(this, serializePseudoAttributes(attrs));
  }
  removeAttribute(name: string): void {
    const key = String(name);
    const attrs = pseudoAttrs(this);
    if (!attrs.delete(key)) return;
    writePiText(this, serializePseudoAttributes(attrs));
  }
  toggleAttribute(name: string, force?: boolean): boolean {
    const key = String(name);
    validatePseudoAttributeName(key);
    const attrs = pseudoAttrs(this);
    const present = attrs.has(key);
    const add = force === undefined ? !present : Boolean(force);
    if (add && !present) {
      attrs.set(key, "");
      writePiText(this, serializePseudoAttributes(attrs));
      return true;
    }
    if (!add && present) {
      attrs.delete(key);
      writePiText(this, serializePseudoAttributes(attrs));
      return false;
    }
    return present;
  }
}

finalizeInterface(
  ProcessingInstructionNode,
  idlInterfaceMeta("ProcessingInstruction", {
    parent: CharacterDataNode,
    brandOps: true,
    brandAttrs: true,
    brandDuck: true,
    strictInstance: true,
  }),
);

/**
 * Retypes a wasm-backed text wrapper as a processing instruction. document.ts
 * keeps the text node (wasm has no PI nodes) and only swaps the interface.
 */
export function wrapProcessingInstruction(
  node: TextNode,
  target: string,
): ProcessingInstructionNode {
  const nodeTarget = String(target);
  Object.setPrototypeOf(node, ProcessingInstructionNode.prototype);
  piTargets.set(node, nodeTarget);
  // TextNode.prototype leaves the chain with the swap, so the refresh the data
  // accessor delegates to has to travel with the wrapper.
  if (textRefreshDescriptor && !hasOwn.call(node, "_refreshTextInfo")) {
    Object.defineProperty(node, "_refreshTextInfo", {
      ...textRefreshDescriptor,
      enumerable: false,
    });
  }
  return asInterface<ProcessingInstructionNode>(node);
}

// --- CDATASection ---------------------------------------------------------

const CDATA_INTERNAL = Symbol("ks-cdata-section");

class CDATASectionNode extends TextNode {
  constructor(token?: unknown) {
    if (token !== CDATA_INTERNAL) throw new TypeError("Illegal constructor");
    super();
  }
  get nodeType(): number {
    return CDATA_SECTION_NODE;
  }
  get nodeName(): string {
    return "#cdata-section";
  }
}

finalizeInterface(
  CDATASectionNode,
  idlInterfaceMeta("CDATASection", {
    parent: TextNode,
    brandOps: true,
    brandAttrs: true,
    brandDuck: true,
    strictInstance: true,
  }),
);

/** Retypes a wasm-backed text wrapper as a CDATA section. */
export function wrapCDATASection(node: TextNode): CDATASectionNode {
  Object.setPrototypeOf(node, CDATASectionNode.prototype);
  return asInterface<CDATASectionNode>(node);
}

// --- DOMStringList --------------------------------------------------------

const LIST_INTERNAL = Symbol("ks-dom-string-list");
const listItems = new WeakMap<object, readonly string[]>();

function listItemsOf(receiver: object): readonly string[] {
  return listItems.get(receiver) ?? [];
}

const CANONICAL_INDEX_RE = /^(0|[1-9]\d*)$/;

function isCanonicalIndex(key: string): boolean {
  return CANONICAL_INDEX_RE.test(key);
}

class DOMStringListImpl {
  constructor(token?: unknown, items?: readonly string[]) {
    if (token !== LIST_INTERNAL) throw new TypeError("Illegal constructor");
    listItems.set(this, items ?? []);
  }
  get length(): number {
    return listItemsOf(this).length;
  }
  item(index: number): string | null {
    return listItemsOf(this)[Number(index) >>> 0] ?? null;
  }
  contains(value: string): boolean {
    return listItemsOf(this).includes(String(value));
  }
  [Symbol.iterator](): IterableIterator<string> {
    return listItemsOf(this)[Symbol.iterator]();
  }
}

finalizeInterface(
  DOMStringListImpl,
  idlInterfaceMeta("DOMStringList", { brandOps: true, brandAttrs: true }),
);

// --- HTMLAllCollection ----------------------------------------------------

const COLLECTION_INTERNAL = Symbol("ks-html-all-collection");
const collectionSource = new WeakMap<object, () => readonly Idl.Element[]>();

function collectionElements(receiver: object): readonly Idl.Element[] {
  const source = collectionSource.get(receiver);
  return source ? source() : [];
}

// The HTML elements whose `name` content attribute is nameable.
const NAMEABLE_TAGS = new Set([
  "a",
  "applet",
  "area",
  "embed",
  "form",
  "frame",
  "frameset",
  "iframe",
  "img",
  "object",
]);

function elementId(element: Idl.Element): string {
  const id: unknown = Reflect.get(element, "id");
  return typeof id === "string" ? id : "";
}

function elementLocalName(element: Idl.Element): string {
  const localName: unknown = Reflect.get(element, "localName");
  return typeof localName === "string" ? localName : "";
}

function elementNameAttribute(element: Idl.Element): string {
  const name: unknown = Reflect.get(element, "name");
  return typeof name === "string" ? name : "";
}

function matchesName(element: Idl.Element, key: string): boolean {
  if (elementId(element) === key) return true;
  if (!NAMEABLE_TAGS.has(elementLocalName(element))) return false;
  return elementNameAttribute(element) === key;
}

/** An HTMLCollection-shaped view over an element list, used for multi-match results. */
function makeElementCollection(elements: readonly Idl.Element[]): Idl.HTMLCollection {
  const collection: Idl.HTMLCollection = {
    length: elements.length,
    item(index: number) {
      return elements[Number(index) >>> 0] ?? null;
    },
    namedItem(name: string) {
      const key = String(name);
      if (key.length === 0) return null;
      for (const element of elements) {
        if (matchesName(element, key)) return element;
      }
      return null;
    },
  };
  for (let i = 0; i < elements.length; i++) {
    Object.defineProperty(collection, i, {
      value: elements[i],
      enumerable: true,
      configurable: true,
    });
  }
  return collection;
}

function namedItemIn(
  elements: readonly Idl.Element[],
  key: string,
): Idl.Element | Idl.HTMLCollection | null {
  if (key.length === 0) return null;
  const matches = elements.filter((element) => matchesName(element, key));
  if (matches.length === 0) return null;
  if (matches.length === 1) return matches[0];
  return makeElementCollection(matches);
}

class HTMLAllCollectionImpl {
  constructor(token?: unknown, getElements?: () => readonly Idl.Element[]) {
    if (token !== COLLECTION_INTERNAL) throw new TypeError("Illegal constructor");
    collectionSource.set(this, getElements ?? (() => []));
  }
  get length(): number {
    return collectionElements(this).length;
  }
  namedItem(name: string): Idl.Element | Idl.HTMLCollection | null {
    return namedItemIn(collectionElements(this), String(name));
  }
  item(nameOrIndex?: string): Idl.Element | Idl.HTMLCollection | null {
    if (arguments.length === 0 || nameOrIndex === undefined) return null;
    const key = String(nameOrIndex);
    const elements = collectionElements(this);
    if (isCanonicalIndex(key)) {
      const index = Number(key);
      if (index < 2 ** 32 - 1) return elements[index] ?? null;
    }
    return namedItemIn(elements, key);
  }
  [Symbol.iterator](): IterableIterator<Idl.Element> {
    return collectionElements(this).slice()[Symbol.iterator]();
  }
}

finalizeInterface(
  HTMLAllCollectionImpl,
  idlInterfaceMeta("HTMLAllCollection", { brandOps: true, brandAttrs: true }),
);

// --- GeometryUtils (CSSOM View §8) ----------------------------------------

interface GeometryRect {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
  readonly top: number;
  readonly right: number;
  readonly bottom: number;
  readonly left: number;
}

const ZERO_RECT: GeometryRect = {
  x: 0,
  y: 0,
  width: 0,
  height: 0,
  top: 0,
  right: 0,
  bottom: 0,
  left: 0,
};

const BOX_TYPES = new Set(["margin", "border", "padding", "content"]);

function readNumber(source: object, key: string, fallback: number): number {
  const value: unknown = Reflect.get(source, key);
  if (typeof value === "number" && Number.isFinite(value)) return value;
  return fallback;
}

function normalizeRect(source: unknown): GeometryRect {
  if (!source || typeof source !== "object") return ZERO_RECT;
  const x = readNumber(source, "x", readNumber(source, "left", 0));
  const y = readNumber(source, "y", readNumber(source, "top", 0));
  const width = readNumber(source, "width", 0);
  const height = readNumber(source, "height", 0);
  const left = readNumber(source, "left", x);
  const top = readNumber(source, "top", y);
  return {
    x,
    y,
    width,
    height,
    left,
    top,
    right: readNumber(source, "right", left + width),
    bottom: readNumber(source, "bottom", top + height),
  };
}

function isGeometryNode(value: unknown): value is object {
  if (value === null || typeof value !== "object") return false;
  const nodeType: unknown = Reflect.get(value, "nodeType");
  return (
    nodeType === ELEMENT_NODE ||
    nodeType === TEXT_NODE ||
    nodeType === CDATA_SECTION_NODE ||
    nodeType === DOCUMENT_NODE
  );
}

function requireGeometryNode(value: unknown, operation: string): object {
  if (!isGeometryNode(value)) {
    throw new TypeError(
      "Failed to execute '" + operation + "': parameter 2 is not of type 'GeometryNode'.",
    );
  }
  return value;
}

// The box a node occupies, or null when it has no CSS layout box (a disconnected
// node outside a document). Text nodes report the zero rect: the shim has no
// Range-backed text geometry.
function layoutRect(node: object): GeometryRect | null {
  const nodeType: unknown = Reflect.get(node, "nodeType");
  if (nodeType === DOCUMENT_NODE) return ZERO_RECT;
  if (Reflect.get(node, "isConnected") === false) return null;
  const getRect: unknown = Reflect.get(node, "getBoundingClientRect");
  if (typeof getRect === "function") return normalizeRect(getRect.call(node));
  if (nodeType === TEXT_NODE || nodeType === CDATA_SECTION_NODE) return ZERO_RECT;
  return null;
}

function validateBoxValue(value: unknown, operation: string): void {
  if (value === undefined || value === null) return;
  const box = String(value);
  if (!BOX_TYPES.has(box)) {
    throw new TypeError(
      "Failed to execute '" +
        operation +
        "': The provided value '" +
        box +
        "' is not a valid enum value of type CSSBoxType.",
    );
  }
}

function validateGeometryOptions(options: unknown, operation: string): object | null {
  if (options === undefined || options === null) return null;
  if (typeof options !== "object") {
    throw new TypeError(
      "Failed to execute '" + operation + "': The provided value is not of type 'object'.",
    );
  }
  return options;
}

function makePoint(x: number, y: number, z: number, w: number): Idl.DOMPoint {
  const ctor: unknown = Reflect.get(globalThis, "DOMPoint");
  if (typeof ctor === "function") {
    try {
      return Reflect.construct(ctor, [x, y, z, w]) as Idl.DOMPoint;
    } catch {}
  }
  const point = {
    x,
    y,
    z,
    w,
    toJSON() {
      return { x, y, z, w };
    },
  };
  return point;
}

function rectObject(x: number, y: number, width: number, height: number): Idl.DOMRect {
  return {
    x,
    y,
    width,
    height,
    top: y,
    right: x + width,
    bottom: y + height,
    left: x,
    toJSON() {
      return { x, y, width, height, top: y, right: x + width, bottom: y + height, left: x };
    },
  };
}

function makeQuad(
  p1: Idl.DOMPoint,
  p2: Idl.DOMPoint,
  p3: Idl.DOMPoint,
  p4: Idl.DOMPoint,
): Idl.DOMQuad {
  const ctor: unknown = Reflect.get(globalThis, "DOMQuad");
  if (typeof ctor === "function") {
    try {
      return Reflect.construct(ctor, [p1, p2, p3, p4]) as Idl.DOMQuad;
    } catch {}
  }
  const points = [p1, p2, p3, p4];
  const xs = points.map((point) => readNumber(point, "x", 0));
  const ys = points.map((point) => readNumber(point, "y", 0));
  const left = Math.min(...xs);
  const top = Math.min(...ys);
  const right = Math.max(...xs);
  const bottom = Math.max(...ys);
  const quad = {
    p1,
    p2,
    p3,
    p4,
    getBounds() {
      return rectObject(left, top, right - left, bottom - top);
    },
    toJSON() {
      return {
        p1: p1.toJSON(),
        p2: p2.toJSON(),
        p3: p3.toJSON(),
        p4: p4.toJSON(),
      };
    },
  };
  return quad;
}

function quadFromRect(rect: GeometryRect, dx: number, dy: number): Idl.DOMQuad {
  const left = rect.left + dx;
  const top = rect.top + dy;
  const right = left + rect.width;
  const bottom = top + rect.height;
  return makeQuad(
    makePoint(left, top, 0, 1),
    makePoint(right, top, 0, 1),
    makePoint(right, bottom, 0, 1),
    makePoint(left, bottom, 0, 1),
  );
}

function readQuadPoint(quad: unknown, key: string, operation: string): Idl.DOMPoint {
  if (quad === null || typeof quad !== "object") {
    throw new TypeError(
      "Failed to execute '" + operation + "': parameter 1 is not of type 'DOMQuadInit'.",
    );
  }
  const raw: unknown = Reflect.get(quad, key);
  if (raw === null || raw === undefined) return makePoint(0, 0, 0, 1);
  if (typeof raw !== "object") {
    throw new TypeError(
      "Failed to execute '" + operation + "': " + key + " is not of type 'DOMPointInit'.",
    );
  }
  return makePoint(
    readNumber(raw, "x", 0),
    readNumber(raw, "y", 0),
    readNumber(raw, "z", 0),
    readNumber(raw, "w", 1),
  );
}

function readPointValue(point: unknown, operation: string): Idl.DOMPoint {
  if (point === null || typeof point !== "object") {
    throw new TypeError(
      "Failed to execute '" + operation + "': parameter 1 is not of type 'DOMPointInit'.",
    );
  }
  return makePoint(
    readNumber(point, "x", 0),
    readNumber(point, "y", 0),
    readNumber(point, "z", 0),
    readNumber(point, "w", 1),
  );
}

function readRectValue(rect: unknown, operation: string): Idl.DOMRect {
  if (rect === null || typeof rect !== "object") {
    throw new TypeError(
      "Failed to execute '" + operation + "': parameter 1 is not of type 'DOMRectReadOnly'.",
    );
  }
  return rectObject(
    readNumber(rect, "x", 0),
    readNumber(rect, "y", 0),
    readNumber(rect, "width", 0),
    readNumber(rect, "height", 0),
  );
}

function originOf(node: object): GeometryRect {
  return layoutRect(node) ?? ZERO_RECT;
}

// getBoxQuads(options?)
function getBoxQuads(this: object, ...rest: unknown[]): Idl.DOMQuad[] {
  const options = validateGeometryOptions(rest[0], "getBoxQuads");
  if (options) validateBoxValue(Reflect.get(options, "box"), "getBoxQuads");
  const rect = layoutRect(this);
  if (!rect) return [];
  const relativeTo: unknown = options ? Reflect.get(options, "relativeTo") : undefined;
  let dx = 0;
  let dy = 0;
  if (relativeTo !== undefined && relativeTo !== null) {
    const target = requireGeometryNode(relativeTo, "getBoxQuads");
    // The quads are in the viewport's space, so relativeTo shifts them by the
    // negation of its own origin.
    const relativeRect = originOf(target);
    dx = -relativeRect.left;
    dy = -relativeRect.top;
  }
  return [quadFromRect(rect, dx, dy)];
}

// convertQuadFromNode(quad, from, options?)
function convertQuadFromNode(
  this: object,
  quad: unknown,
  from: unknown,
  ...rest: unknown[]
): Idl.DOMQuad {
  if (arguments.length < 2) {
    throw new TypeError(
      "Failed to execute 'convertQuadFromNode': 2 arguments required, but only " +
        arguments.length +
        " present.",
    );
  }
  const options = validateGeometryOptions(rest[0], "convertQuadFromNode");
  if (options) {
    validateBoxValue(Reflect.get(options, "fromBox"), "convertQuadFromNode");
    validateBoxValue(Reflect.get(options, "toBox"), "convertQuadFromNode");
  }
  const source = requireGeometryNode(from, "convertQuadFromNode");
  const fromRect = originOf(source);
  const thisRect = originOf(this);
  const dx = fromRect.left - thisRect.left;
  const dy = fromRect.top - thisRect.top;
  const move = (point: Idl.DOMPoint): Idl.DOMPoint =>
    makePoint(
      readNumber(point, "x", 0) + dx,
      readNumber(point, "y", 0) + dy,
      readNumber(point, "z", 0),
      readNumber(point, "w", 1),
    );
  return makeQuad(
    move(readQuadPoint(quad, "p1", "convertQuadFromNode")),
    move(readQuadPoint(quad, "p2", "convertQuadFromNode")),
    move(readQuadPoint(quad, "p3", "convertQuadFromNode")),
    move(readQuadPoint(quad, "p4", "convertQuadFromNode")),
  );
}

// convertRectFromNode(rect, from, options?)
function convertRectFromNode(
  this: object,
  rect: unknown,
  from: unknown,
  ...rest: unknown[]
): Idl.DOMQuad {
  if (arguments.length < 2) {
    throw new TypeError(
      "Failed to execute 'convertRectFromNode': 2 arguments required, but only " +
        arguments.length +
        " present.",
    );
  }
  const options = validateGeometryOptions(rest[0], "convertRectFromNode");
  if (options) {
    validateBoxValue(Reflect.get(options, "fromBox"), "convertRectFromNode");
    validateBoxValue(Reflect.get(options, "toBox"), "convertRectFromNode");
  }
  const source = requireGeometryNode(from, "convertRectFromNode");
  const value = readRectValue(rect, "convertRectFromNode");
  const fromRect = originOf(source);
  const thisRect = originOf(this);
  return quadFromRect(
    normalizeRect(value),
    fromRect.left - thisRect.left,
    fromRect.top - thisRect.top,
  );
}

// convertPointFromNode(point, from, options?)
function convertPointFromNode(
  this: object,
  point: unknown,
  from: unknown,
  ...rest: unknown[]
): Idl.DOMPoint {
  if (arguments.length < 2) {
    throw new TypeError(
      "Failed to execute 'convertPointFromNode': 2 arguments required, but only " +
        arguments.length +
        " present.",
    );
  }
  const options = validateGeometryOptions(rest[0], "convertPointFromNode");
  if (options) {
    validateBoxValue(Reflect.get(options, "fromBox"), "convertPointFromNode");
    validateBoxValue(Reflect.get(options, "toBox"), "convertPointFromNode");
  }
  const source = requireGeometryNode(from, "convertPointFromNode");
  const value = readPointValue(point, "convertPointFromNode");
  const fromRect = originOf(source);
  const thisRect = originOf(this);
  return makePoint(
    readNumber(value, "x", 0) + (fromRect.left - thisRect.left),
    readNumber(value, "y", 0) + (fromRect.top - thisRect.top),
    readNumber(value, "z", 0),
    readNumber(value, "w", 1),
  );
}

// --- ParentNode.moveBefore -------------------------------------------------

function rootOf(node: object): object {
  let current = node;
  for (let hops = 0; hops < MAX_NODE_ANCESTOR_HOPS; hops++) {
    const parent: unknown = Reflect.get(current, "parentNode");
    if (!parent || typeof parent !== "object") return current;
    current = parent;
  }
  return current;
}

function isInclusiveAncestor(ancestor: object, node: object): boolean {
  let current: object | null = node;
  for (let hops = 0; current !== null && hops < MAX_NODE_ANCESTOR_HOPS; hops++) {
    if (current === ancestor) return true;
    const parent: unknown = Reflect.get(current, "parentNode");
    current = parent && typeof parent === "object" ? parent : null;
  }
  return false;
}

const MOVABLE_NODE_TYPES = new Set([
  ELEMENT_NODE,
  TEXT_NODE,
  CDATA_SECTION_NODE,
  PROCESSING_INSTRUCTION_NODE,
  COMMENT_NODE,
]);

function moveBeforeFailure(message: string, name: string): DOMException {
  return new DOMException("Failed to execute 'moveBefore': " + message, name);
}

// ParentNode.moveBefore(node, child)
function moveBefore(this: object, node: unknown, child: unknown): void {
  if (arguments.length < 2) {
    throw new TypeError(
      "Failed to execute 'moveBefore': 2 arguments required, but only " +
        arguments.length +
        " present.",
    );
  }
  if (node === null || typeof node !== "object") {
    throw new TypeError("Failed to execute 'moveBefore': parameter 1 is not of type 'Node'.");
  }
  if (child !== null && child !== undefined && typeof child !== "object") {
    throw new TypeError("Failed to execute 'moveBefore': parameter 2 is not of type 'Node'.");
  }
  const nodeType: unknown = Reflect.get(node, "nodeType");
  if (typeof nodeType !== "number") {
    throw new TypeError("Failed to execute 'moveBefore': parameter 1 is not of type 'Node'.");
  }
  if (!MOVABLE_NODE_TYPES.has(nodeType)) {
    throw moveBeforeFailure("node is not a movable node.", "HierarchyRequestError");
  }
  const parent: unknown = Reflect.get(node, "parentNode");
  if (!parent || typeof parent !== "object" || rootOf(node) !== rootOf(this)) {
    throw moveBeforeFailure(
      "node and destination must share the same tree root.",
      "HierarchyRequestError",
    );
  }
  if (isInclusiveAncestor(node, this)) {
    throw moveBeforeFailure("node is an ancestor of the destination.", "HierarchyRequestError");
  }
  const reference = child === undefined ? null : child;
  if (reference !== null && Reflect.get(reference, "parentNode") !== this) {
    throw moveBeforeFailure("child is not a child of the destination.", "NotFoundError");
  }
  if (Reflect.get(this, "nodeType") === DOCUMENT_NODE && nodeType === ELEMENT_NODE) {
    const kids: unknown = Reflect.get(this, "childNodes");
    if (kids && typeof kids === "object" && Symbol.iterator in kids) {
      let elementChildren = 0;
      for (const kid of kids as Iterable<unknown>) {
        if (kid && typeof kid === "object" && Reflect.get(kid, "nodeType") === ELEMENT_NODE) {
          elementChildren++;
        }
      }
      if (elementChildren > 0 && parent !== this) {
        throw moveBeforeFailure(
          "document already has a document element.",
          "HierarchyRequestError",
        );
      }
    }
  }
  if (node === reference) return;
  if (reference !== null && Reflect.get(node, "nextSibling") === reference) return;
  callMethod(this, "insertBefore", [node, reference]);
}

// --- Remaining non-sanitizer members --------------------------------------

function globalCustomElements(): unknown {
  const registry: unknown = Reflect.get(globalThis, "customElements");
  return registry ?? null;
}

function ownerCustomElementRegistry(receiver: object): unknown {
  const owner: unknown = Reflect.get(receiver, "ownerDocument");
  if (owner && typeof owner === "object") {
    const registry: unknown = Reflect.get(owner, "customElementRegistry");
    if (registry !== undefined && registry !== null) return registry;
  }
  return globalCustomElements();
}

function readAttribute(receiver: object, name: string): string | null {
  const get: unknown = Reflect.get(receiver, "getAttribute");
  if (typeof get !== "function") return null;
  const value: unknown = get.call(receiver, name);
  return typeof value === "string" ? value : null;
}

function writeAttribute(receiver: object, name: string, value: string): void {
  const set: unknown = Reflect.get(receiver, "setAttribute");
  if (typeof set === "function") set.call(receiver, name, value);
}

function slotGetter(this: object): string {
  return readAttribute(this, "slot") ?? "";
}

function slotSetter(this: object, value: unknown): void {
  writeAttribute(this, "slot", String(value));
}

function customElementRegistryGetter(this: object): unknown {
  return ownerCustomElementRegistry(this);
}

function requestFullscreen(this: object, ...rest: unknown[]): Promise<void> {
  void this;
  void rest;
  // Headless: fullscreen has no backing window, and the Fullscreen API rejects
  // with TypeError when the environment cannot grant it.
  return Promise.reject(new TypeError("Fullscreen is not supported in this environment"));
}

const ARIA_NOTIFY_PRIORITIES = new Set(["normal", "high"]);

function ariaNotify(this: object, announcement: unknown, ...rest: unknown[]): void {
  void this;
  if (arguments.length < 1) {
    throw new TypeError("Failed to execute 'ariaNotify': 1 argument required, but only 0 present.");
  }
  const options = rest[0];
  if (options !== undefined && options !== null) {
    if (typeof options !== "object") {
      throw new TypeError(
        "Failed to execute 'ariaNotify': The provided value is not of type 'AriaNotifyOptions'.",
      );
    }
    const priority: unknown = Reflect.get(options, "priority");
    if (priority !== undefined && priority !== null) {
      const value = String(priority);
      if (!ARIA_NOTIFY_PRIORITIES.has(value)) {
        throw new TypeError(
          "Failed to execute 'ariaNotify': The provided value '" +
            value +
            "' is not a valid enum value of type AriaNotifyPriority.",
        );
      }
    }
  }
  // The announcement is coerced for its side effects only; nothing is spoken.
  String(announcement);
}

function elementChildrenOf(receiver: object): Idl.Element[] {
  const kids: unknown = Reflect.get(receiver, "childNodes");
  const out: Idl.Element[] = [];
  if (!kids || typeof kids !== "object" || !(Symbol.iterator in kids)) return out;
  for (const kid of kids as Iterable<unknown>) {
    if (!kid || typeof kid !== "object") continue;
    if (Reflect.get(kid, "nodeType") !== ELEMENT_NODE) continue;
    out.push(asInterface<Idl.Element>(kid));
  }
  return out;
}

function documentChildrenGetter(this: object): Idl.HTMLCollection {
  return makeElementCollection(elementChildrenOf(this));
}

function firstElementChildGetter(this: object): Idl.Element | null {
  return elementChildrenOf(this)[0] ?? null;
}

function lastElementChildGetter(this: object): Idl.Element | null {
  const kids = elementChildrenOf(this);
  return kids.length > 0 ? kids[kids.length - 1] : null;
}

function childElementCountGetter(this: object): number {
  return elementChildrenOf(this).length;
}

function defaultBodyGetter(this: object): Idl.Element | null {
  for (const child of elementChildrenOf(this)) {
    const localName = elementLocalName(child);
    if (localName === "body" || localName === "frameset") return child;
  }
  return null;
}

function bodySetter(this: object, value: unknown): void {
  const next = value === undefined ? null : value;
  if (next === null) {
    const existing: unknown = Reflect.get(this, "body");
    if (existing && typeof existing === "object") callMethod(this, "removeChild", [existing]);
    return;
  }
  if (typeof next !== "object") {
    throw new TypeError(
      "Failed to set the 'body' property on 'Document': The provided value is not of type 'HTMLElement'.",
    );
  }
  const localName = elementLocalName(asInterface<Idl.Element>(next));
  const namespace: unknown = Reflect.get(next, "namespaceURI");
  if (namespace !== HTML_NS || (localName !== "body" && localName !== "frameset")) {
    const tagName: unknown = Reflect.get(next, "tagName");
    const type = typeof tagName === "string" ? tagName : localName;
    throw new DOMException(
      "Failed to set the 'body' property on 'Document': The new body element is of type '" +
        type +
        "'. It must be either a 'BODY' or a 'FRAMESET' element.",
      "HierarchyRequestError",
    );
  }
  const documentElement: unknown = Reflect.get(this, "documentElement");
  if (!documentElement || typeof documentElement !== "object") {
    throw new DOMException(
      "Failed to set the 'body' property on 'Document': No document element.",
      "HierarchyRequestError",
    );
  }
  const existing: unknown = Reflect.get(this, "body");
  if (existing === next) return;
  if (existing && typeof existing === "object") {
    callMethod(documentElement, "replaceChild", [next, existing]);
    return;
  }
  callMethod(documentElement, "appendChild", [next]);
}

// [LenientSetter]: the write is ignored, never thrown.
function lenientSetter(this: object, value: unknown): void {
  void this;
  void value;
}

function fullscreenElementGetter(this: object): Idl.Element | null {
  void this;
  return null;
}

function fullscreenEnabledGetter(this: object): boolean {
  void this;
  return false;
}

function fullscreenGetter(this: object): boolean {
  return Boolean(Reflect.get(this, "fullscreenElement"));
}

let liveDocumentProto: object | null = null;
let injectedTimelineFactory: (() => unknown) | null = null;
let injectedCaretPositionFactory: ((offsetNode: unknown, offset: number) => unknown) | null = null;

function defaultViewGetter(this: object): unknown {
  const own: unknown = Reflect.get(this, "_defaultView");
  if (own !== undefined) return own;
  if (liveDocumentProto && liveDocumentProto.isPrototypeOf(this)) {
    try {
      return liveWindow();
    } catch {
      return null;
    }
  }
  return null;
}

const documentTimelines = new WeakMap<object, unknown>();

function documentTimelineGetter(this: object): unknown {
  const existing = documentTimelines.get(this);
  if (existing !== undefined) return existing;
  const created = injectedTimelineFactory ? injectedTimelineFactory() : new KsDocumentTimeline();
  documentTimelines.set(this, created);
  return created;
}

function noAnimations(this: object, ...rest: unknown[]): Idl.Animation[] {
  void this;
  void rest;
  return [];
}

function elementFromPointNull(this: object, ...rest: unknown[]): Idl.Element | null {
  void this;
  void rest;
  return null;
}

function elementsFromPointEmpty(this: object, ...rest: unknown[]): Idl.Element[] {
  void this;
  void rest;
  return [];
}

function caretPositionFromPoint(
  this: object,
  x: unknown,
  y: unknown,
  ...rest: unknown[]
): Idl.CaretPosition | null {
  if (arguments.length < 2) {
    throw new TypeError(
      "Failed to execute 'caretPositionFromPoint': 2 arguments required, but only " +
        arguments.length +
        " present.",
    );
  }
  const px = Number(x);
  const py = Number(y);
  if (!Number.isFinite(px) || !Number.isFinite(py)) {
    throw new TypeError(
      "Failed to execute 'caretPositionFromPoint': The provided double value is non-finite.",
    );
  }
  void rest;
  const hit: unknown = callMethod(this, "elementFromPoint", [px, py]);
  if (!hit || typeof hit !== "object") return null;
  if (injectedCaretPositionFactory) {
    const created = injectedCaretPositionFactory(hit, 0);
    if (created && typeof created === "object") {
      return asInterface<Idl.CaretPosition>(created);
    }
    return null;
  }
  const ctor: unknown = Reflect.get(globalThis, "CaretPosition");
  if (typeof ctor === "function") {
    try {
      return Reflect.construct(ctor, [hit, 0]) as Idl.CaretPosition;
    } catch {}
  }
  const fallback = {
    offsetNode: asInterface<Idl.Node>(hit),
    offset: 0,
    getClientRect(): Idl.DOMRect | null {
      return null;
    },
  };
  return fallback;
}

// --- Install --------------------------------------------------------------

function installOwnInheritedMembers(targets: CoreDomInstallTargets): void {
  const nodeProto = targets.Node.prototype;
  const characterDataProto = targets.CharacterData.prototype;
  const textProto = targets.Text.prototype;
  const elementProto = targets.Element.prototype;
  const shadowProto = targets.ShadowRoot.prototype;
  const fragmentProto = targets.DocumentFragment.prototype;

  copyOwnDescriptor(textProto, nodeProto, "assignedSlot");
  // Text.prototype owns the only concrete `data` accessor, so it is the source
  // for CharacterData's own copy.
  copyOwnDescriptor(characterDataProto, textProto, "data");
  copyOwnDescriptor(characterDataProto, nodeProto, "previousElementSibling");
  copyOwnDescriptor(characterDataProto, nodeProto, "nextElementSibling");

  for (const name of [
    "assignedSlot",
    "insertAdjacentElement",
    "insertAdjacentText",
    "previousElementSibling",
    "nextElementSibling",
  ]) {
    copyOwnDescriptor(elementProto, nodeProto, name);
  }

  // ParentNode members have to become own before the fragment is reparented to
  // Node, or they would leave with the Element prototype.
  for (const name of [
    "children",
    "firstElementChild",
    "lastElementChild",
    "childElementCount",
    "querySelector",
    "querySelectorAll",
    "prepend",
    "append",
    "replaceChildren",
  ]) {
    copyOwnDescriptor(fragmentProto, elementProto, name);
  }
  copyOwnDescriptor(shadowProto, elementProto, "getAnimations");
  installIdlHandlersOn(shadowProto, handlerNames("onslotchange"));

  // The fragment is not an Element: drop the two Element-masking properties the
  // old prototype chain needed, then move it under Node.
  Reflect.deleteProperty(fragmentProto, "tagName");
  Reflect.deleteProperty(fragmentProto, "attachShadow");
  finalizeInterface(
    targets.DocumentFragment as InterfaceObject,
    idlInterfaceMeta("DocumentFragment", {
      parent: targets.Node,
      brandOps: true,
      brandAttrs: true,
      brandDuck: true,
    }),
  );
}

function installMoveBefore(targets: CoreDomInstallTargets): void {
  defineMethod(targets.Element.prototype, "moveBefore", moveBefore, 2);
  defineMethod(targets.DocumentFragment.prototype, "moveBefore", moveBefore, 2);
  defineMethod(targets.Document.prototype, "moveBefore", moveBefore, 2);
  if (targets.DocumentImpl) {
    defineMethod(targets.DocumentImpl.prototype, "moveBefore", moveBefore, 2);
  }
}

function installDocumentTypeAccessors(targets: CoreDomInstallTargets): void {
  const proto = targets.DocumentType.prototype;
  defineAccessor(proto, "publicId", function publicIdGetter(this: object): string {
    const value: unknown = Reflect.get(this, "_publicId");
    return typeof value === "string" ? value : "";
  });
  defineAccessor(proto, "systemId", function systemIdGetter(this: object): string {
    const value: unknown = Reflect.get(this, "_systemId");
    return typeof value === "string" ? value : "";
  });
}

function installGeometry(targets: CoreDomInstallTargets): void {
  const protos = [targets.Text.prototype, targets.Element.prototype, targets.Document.prototype];
  if (targets.DocumentImpl) protos.push(targets.DocumentImpl.prototype);
  for (const proto of protos) {
    defineMethod(proto, "getBoxQuads", getBoxQuads, 0);
    defineMethod(proto, "convertQuadFromNode", convertQuadFromNode, 2);
    defineMethod(proto, "convertRectFromNode", convertRectFromNode, 2);
    defineMethod(proto, "convertPointFromNode", convertPointFromNode, 2);
  }
}

function installElementGaps(targets: CoreDomInstallTargets): void {
  const proto = targets.Element.prototype;
  defineAccessor(proto, "slot", slotGetter, slotSetter);
  defineAccessor(proto, "customElementRegistry", customElementRegistryGetter);
  defineMethod(proto, "requestFullscreen", requestFullscreen, 0);
  defineMethod(proto, "ariaNotify", ariaNotify, 1);
  installIdlHandlersOn(proto, handlerNames("onfullscreenchange", "onfullscreenerror"));
}

function installDocumentGaps(targets: CoreDomInstallTargets): void {
  const documentProto = targets.Document.prototype;
  const implProto = targets.DocumentImpl ? targets.DocumentImpl.prototype : null;

  // Document is a Node: the interface object and its prototype move under Node,
  // and finalizeInterface keeps a strict hasInstance so an element is not
  // `instanceof Document`.
  finalizeInterface(
    targets.Document as InterfaceObject,
    idlInterfaceMeta("Document", {
      parent: targets.Node,
      brandOps: true,
      brandAttrs: true,
      brandDuck: true,
    }),
  );
  if (implProto && !targets.Node.prototype.isPrototypeOf(implProto)) {
    Object.setPrototypeOf(implProto, targets.Node.prototype);
  }
  if (targets.DocumentImpl && targets.DocumentImpl !== targets.Node) {
    Object.setPrototypeOf(targets.DocumentImpl, targets.Node);
  }

  const protos = implProto ? [documentProto, implProto] : [documentProto];
  for (const proto of protos) {
    const bodyDescriptor = findDescriptor(proto, "body");
    defineAccessor(proto, "body", bodyDescriptor?.get ?? defaultBodyGetter, bodySetter);
    defineAccessor(proto, "fullscreenElement", fullscreenElementGetter, lenientSetter);
    defineAccessor(proto, "fullscreenEnabled", fullscreenEnabledGetter, lenientSetter);
    defineAccessor(proto, "fullscreen", fullscreenGetter, lenientSetter);
    defineAccessorIfAbsent(proto, "defaultView", defaultViewGetter);
    defineAccessorIfAbsent(proto, "children", documentChildrenGetter);
    defineAccessorIfAbsent(proto, "firstElementChild", firstElementChildGetter);
    defineAccessorIfAbsent(proto, "lastElementChild", lastElementChildGetter);
    defineAccessorIfAbsent(proto, "childElementCount", childElementCountGetter);
    defineMethodIfAbsent(proto, "elementFromPoint", elementFromPointNull, 2);
    defineMethodIfAbsent(proto, "elementsFromPoint", elementsFromPointEmpty, 2);
    defineMethod(proto, "caretPositionFromPoint", caretPositionFromPoint, 2);
    defineAccessorIfAbsent(proto, "timeline", documentTimelineGetter);
    defineMethodIfAbsent(proto, "getAnimations", noAnimations, 0);
    defineAccessorIfAbsent(proto, "customElementRegistry", customElementRegistryGetter);
    defineMethod(proto, "ariaNotify", ariaNotify, 1);
    installIdlHandlersOn(
      proto,
      handlerNames(
        "onfullscreenchange",
        "onfullscreenerror",
        "ongotpointercapture",
        "onlostpointercapture",
        "onpointerrawupdate",
      ),
    );
  }
}

function installShadowRootGaps(targets: CoreDomInstallTargets): void {
  const proto = targets.ShadowRoot.prototype;
  defineAccessorIfAbsent(proto, "customElementRegistry", customElementRegistryGetter);
  defineAccessor(proto, "fullscreenElement", fullscreenElementGetter, lenientSetter);
  defineMethodIfAbsent(proto, "getAnimations", noAnimations, 0);
}

/** Patches the core non-sanitizer IDL gaps onto the supplied prototypes and returns
 * the four XML/DOM interface objects. Repeats are safe: every definition is
 * configurable and inherited copies skip members the prototype already owns. */
export function installCoreDomIdlGaps(targets: CoreDomInstallTargets): CoreDomInterfaces {
  injectedTimelineFactory = targets.createDocumentTimeline ?? null;
  injectedCaretPositionFactory = targets.createCaretPosition ?? null;
  liveDocumentProto = targets.DocumentImpl ? targets.DocumentImpl.prototype : null;

  installOwnInheritedMembers(targets);
  installMoveBefore(targets);
  installDocumentTypeAccessors(targets);
  installGeometry(targets);
  installElementGaps(targets);
  installDocumentGaps(targets);
  installShadowRootGaps(targets);

  return {
    ProcessingInstruction: ProcessingInstructionNode,
    CDATASection: CDATASectionNode,
    DOMStringList: DOMStringListImpl,
    HTMLAllCollection: HTMLAllCollectionImpl,
  };
}

export { ProcessingInstructionNode, CDATASectionNode, DOMStringListImpl, HTMLAllCollectionImpl };
