// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the XML/DOM node interfaces the wasm tree has no wrapper for and
// installs the core non-sanitizer IDL gaps on the existing prototypes. The install
// patches prototypes because the owning classes live in modules this one must not
// edit; every member is own, enumerable and configurable, so repeats are no-ops.

import type * as Idl from "./idl/types.generated.js";
import { CDATA_SECTION_NODE, PROCESSING_INSTRUCTION_NODE } from "./constants.js";
import { makeHtmlCollection } from "./collections.js";
import { CharacterDataNode, TextNode } from "./node-base.js";
import { nextSyntheticId } from "./state.js";
import { validatePIArgs } from "./util/validation.js";
import type { Element } from "./element/element.js";
import { finalizeInterface, idlInterfaceMeta, installAsOwn } from "./webidl.js";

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

function defineAccessor(target: object, name: string, get: (this: object) => unknown): void {
  Object.defineProperty(target, name, {
    get,
    enumerable: true,
    configurable: true,
  });
}

// --- ProcessingInstruction ------------------------------------------------

const piTargets = new WeakMap<object, string>();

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
  if (typeof Reflect.get(receiver, "_refreshTextInfo") === "function") {
    const read = textDataDescriptor?.get;
    if (read) return String(read.call(receiver) ?? "");
  }
  const info: unknown = Reflect.get(receiver, "_info");
  const value: unknown =
    info && typeof info === "object" ? Reflect.get(info, "nodeValue") : undefined;
  return typeof value === "string" ? value : "";
}

function piOffset(text: string, offset: number): number {
  const index = offset >>> 0;
  if (index > text.length) throw new DOMException("Index out of range", "IndexSizeError");
  return index;
}

function piReplace(receiver: object, offset: number, count: number, insertion = ""): void {
  const text = piText(receiver);
  const index = piOffset(text, offset);
  setPiData(receiver, text.slice(0, index) + insertion + text.slice(index + (count >>> 0)));
}

function writePiText(receiver: object, next: string): void {
  if (typeof Reflect.get(receiver, "_refreshTextInfo") === "function") {
    const write = textDataDescriptor?.set;
    if (write) {
      write.call(receiver, next);
      return;
    }
  }
  const info: unknown = Reflect.get(receiver, "_info");
  if (info && typeof info === "object") Reflect.set(info, "nodeValue", next);
}

function setPiData(receiver: object, value: unknown): void {
  // CharacterData.data is [LegacyNullToEmptyString]: null writes an empty string.
  writePiText(receiver, value === null ? "" : String(value));
}

function isPseudoAttributeSpace(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d;
}

// Single pass over the data, so a hostile `<?pi ...?>` cannot backtrack.
function parsePseudoAttributes(data: string): Map<string, string> {
  const out = new Map<string, string>();
  const length = data.length;
  let i = 0;
  const skipSpace = (): void => {
    while (i < length && isPseudoAttributeSpace(data.charCodeAt(i))) i++;
  };
  while (i < length) {
    skipSpace();
    if (i >= length) break;
    const nameStart = i;
    while (
      i < length &&
      !isPseudoAttributeSpace(data.charCodeAt(i)) &&
      data.charCodeAt(i) !== 0x3d
    ) {
      i++;
    }
    const name = data.slice(nameStart, i);
    skipSpace();
    let value = "";
    if (data.charCodeAt(i) === 0x3d) {
      i++;
      skipSpace();
      const quote = data.charCodeAt(i);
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
  return parsePseudoAttributes(piText(receiver));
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
  }
  override get nodeType(): number {
    return PROCESSING_INSTRUCTION_NODE;
  }
  override get nodeName(): string {
    return piTargets.get(this) ?? "";
  }
  get target(): string {
    return piTargets.get(this) ?? "";
  }
  // No stylesheet is ever attached to an instruction in this sandbox.
  get sheet(): Idl.CSSStyleSheet | null {
    return null;
  }
  override get data(): string {
    return piText(this);
  }
  override set data(value: unknown) {
    setPiData(this, value);
  }
  override get nodeValue(): string {
    return piText(this);
  }
  override set nodeValue(value: string | null) {
    setPiData(this, value == null ? "" : value);
  }
  override get textContent(): string {
    return piText(this);
  }
  override set textContent(value: string | null) {
    setPiData(this, value == null ? "" : value);
  }
  override get length(): number {
    return piText(this).length;
  }
  override substringData(offset: number, count: number): string {
    const text = piText(this);
    const index = piOffset(text, offset);
    return text.slice(index, index + (count >>> 0));
  }
  override appendData(data: string): void {
    setPiData(this, piText(this) + String(data));
  }
  override insertData(offset: number, data: string): void {
    piReplace(this, offset, 0, String(data));
  }
  override deleteData(offset: number, count: number): void {
    piReplace(this, offset, count);
  }
  override replaceData(offset: number, count: number, data: string): void {
    piReplace(this, offset, count, String(data));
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
    const text = String(value);
    // Serialized PI data must not close the instruction early, as validatePIArgs enforces.
    validatePIArgs(piTargets.get(this) ?? "", text);
    const attrs = pseudoAttrs(this);
    attrs.set(key, text);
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
    if (add === present) return present;
    if (add) attrs.set(key, "");
    else attrs.delete(key);
    writePiText(this, serializePseudoAttributes(attrs));
    return add;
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
  override get nodeType(): number {
    return CDATA_SECTION_NODE;
  }
  override get nodeName(): string {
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
const CANONICAL_INDEX_RE = /^(0|[1-9]\d*)$/;

class DOMStringListImpl {
  readonly #items: readonly string[];
  constructor(token?: unknown, items: readonly string[] = []) {
    if (token !== LIST_INTERNAL) throw new TypeError("Illegal constructor");
    this.#items = items;
  }
  get length(): number {
    return this.#items.length;
  }
  item(index: number): string | null {
    return this.#items[Number(index) >>> 0] ?? null;
  }
  contains(value: string): boolean {
    return this.#items.includes(String(value));
  }
  [Symbol.iterator](): IterableIterator<string> {
    return this.#items[Symbol.iterator]();
  }
}

finalizeInterface(
  DOMStringListImpl,
  idlInterfaceMeta("DOMStringList", { brandOps: true, brandAttrs: true }),
);

// --- HTMLAllCollection ----------------------------------------------------

const COLLECTION_INTERNAL = Symbol("ks-html-all-collection");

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

function elementString(element: Element, key: string): string {
  const value: unknown = Reflect.get(element, key);
  return typeof value === "string" ? value : "";
}

function matchesName(element: Element, key: string): boolean {
  if (elementString(element, "id") === key) return true;
  if (!NAMEABLE_TAGS.has(elementString(element, "localName"))) return false;
  return elementString(element, "name") === key;
}

function namedItemIn(
  elements: readonly Element[],
  key: string,
): Idl.Element | Idl.HTMLCollection | null {
  if (key.length === 0) return null;
  const matches = elements.filter((element) => matchesName(element, key));
  if (matches.length === 0) return null;
  if (matches.length === 1) return matches[0] ?? null;
  return makeHtmlCollection(() => matches);
}

class HTMLAllCollectionImpl {
  readonly #getElements: () => readonly Element[];
  constructor(token?: unknown, getElements: () => readonly Element[] = () => []) {
    if (token !== COLLECTION_INTERNAL) throw new TypeError("Illegal constructor");
    this.#getElements = getElements;
  }
  get length(): number {
    return this.#getElements().length;
  }
  namedItem(name: string): Idl.Element | Idl.HTMLCollection | null {
    return namedItemIn(this.#getElements(), String(name));
  }
  item(nameOrIndex?: string): Idl.Element | Idl.HTMLCollection | null {
    if (arguments.length === 0 || nameOrIndex === undefined) return null;
    const key = String(nameOrIndex);
    const elements = this.#getElements();
    if (CANONICAL_INDEX_RE.test(key)) {
      const index = Number(key);
      if (index < 2 ** 32 - 1) return elements[index] ?? null;
    }
    return namedItemIn(elements, key);
  }
  [Symbol.iterator](): IterableIterator<Idl.Element> {
    return this.#getElements().slice()[Symbol.iterator]();
  }
}

finalizeInterface(
  HTMLAllCollectionImpl,
  idlInterfaceMeta("HTMLAllCollection", { brandOps: true, brandAttrs: true }),
);

// --- Install --------------------------------------------------------------

function installOwnInheritedMembers(targets: CoreDomInstallTargets): void {
  const nodeProto = targets.Node.prototype;
  installAsOwn(targets.Text, nodeProto, ["assignedSlot"]);
  // Text.prototype owns the only concrete `data` accessor, so it is the source
  // for CharacterData's own copy.
  installAsOwn(targets.CharacterData, targets.Text.prototype, ["data"]);
  installAsOwn(targets.CharacterData, nodeProto, ["previousElementSibling", "nextElementSibling"]);
  installAsOwn(targets.Element, nodeProto, [
    "assignedSlot",
    "insertAdjacentElement",
    "insertAdjacentText",
    "previousElementSibling",
    "nextElementSibling",
  ]);
  // ParentNode members have to become own before the fragment is reparented to
  // Node, or they would leave with the Element prototype.
  installAsOwn(targets.DocumentFragment, targets.Element.prototype, [
    "children",
    "firstElementChild",
    "lastElementChild",
    "childElementCount",
    "querySelector",
    "querySelectorAll",
    "prepend",
    "append",
    "replaceChildren",
  ]);
  // ParentNode members become own before the fragment moves under Node.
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

/** Patches the core non-sanitizer IDL gaps onto the supplied prototypes and returns
 * the four XML/DOM interface objects. Repeats are safe: every definition is
 * configurable and inherited copies skip members the prototype already owns. */
export function installCoreDomIdlGaps(targets: CoreDomInstallTargets): CoreDomInterfaces {
  installOwnInheritedMembers(targets);
  installDocumentTypeAccessors(targets);

  return {
    ProcessingInstruction: ProcessingInstructionNode,
    CDATASection: CDATASectionNode,
    DOMStringList: DOMStringListImpl,
    HTMLAllCollection: HTMLAllCollectionImpl,
  };
}

export { ProcessingInstructionNode, CDATASectionNode, DOMStringListImpl, HTMLAllCollectionImpl };
