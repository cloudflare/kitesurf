// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Spec-exact HTML DOM accessors: document body/head/title/dir, [SameObject]
// collections, translate inheritance, dataset null-namespace isolation, and the
// atob/btoa helpers. index.ts installs these on the real prototypes.

import { ELEMENT_NODE, HTML_NS, MATHML_NS, SVG_NS, TEXT_NODE } from "./constants.js";
import { asciiLowercase, camelToDash } from "./util/strings.js";

export interface HtmlDomDocumentLike {
  readonly documentElement: HtmlDomElementLike | null;
  readonly head: HtmlDomElementLike | null;
  body: HtmlDomElementLike | null;
  createTextNode(data: string): HtmlDomNodeLike;
  createElementNS(namespace: string | null, qualifiedName: string): HtmlDomElementLike;
}

export interface HtmlDomNodeLike {
  readonly nodeType: number;
  readonly parentNode: HtmlDomNodeLike | null;
  readonly firstChild: HtmlDomNodeLike | null;
  readonly nextSibling: HtmlDomNodeLike | null;
  readonly childNodes: ArrayLike<HtmlDomNodeLike | null>;
  nodeValue?: string | null;
  textContent: string | null;
  appendChild(child: HtmlDomNodeLike): unknown;
  insertBefore(child: HtmlDomNodeLike, ref: HtmlDomNodeLike | null): unknown;
  replaceChild(newChild: HtmlDomNodeLike, oldChild: HtmlDomNodeLike): unknown;
  removeChild(child: HtmlDomNodeLike): unknown;
}

export interface HtmlDomAttrLike {
  readonly name?: string;
  readonly nodeName?: string;
  readonly namespaceURI?: string | null;
  readonly localName?: string;
  readonly value?: string;
}

export interface HtmlDomElementLike extends HtmlDomNodeLike {
  readonly namespaceURI: string | null;
  readonly localName: string;
  readonly attributes?: Iterable<HtmlDomAttrLike>;
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  getAttributeNS(namespace: string | null, localName: string): string | null;
  setAttributeNS(namespace: string | null, qualifiedName: string, value: string): void;
  hasAttributeNS(namespace: string | null, localName: string): boolean;
  removeAttributeNS(namespace: string | null, localName: string): void;
}

export interface HtmlDomCompatTargets {
  readonly DocumentPrototype: object;
  readonly DetachedDocumentPrototype?: object;
  readonly ElementPrototype: object;
  readonly HTMLElementPrototype: object;
  readonly SVGElementPrototype?: object;
  readonly makeHtmlCollection: (getItems: () => HtmlDomElementLike[]) => unknown;
  readonly isHtmlElement: (value: unknown) => value is HtmlDomElementLike;
  readonly domStringMapPrototype?: object;
}

type DocumentCollectionKey =
  | "applets"
  | "anchors"
  | "embeds"
  | "forms"
  | "images"
  | "links"
  | "plugins"
  | "scripts";

const DOCUMENT_COLLECTION_KEYS: readonly DocumentCollectionKey[] = [
  "applets",
  "anchors",
  "embeds",
  "forms",
  "images",
  "links",
  "plugins",
  "scripts",
];

const COLLECTION_PREDICATES: Record<DocumentCollectionKey, (el: HtmlDomElementLike) => boolean> = {
  applets: () => false,
  anchors: (el) =>
    el.namespaceURI === HTML_NS && el.localName === "a" && el.getAttribute("name") !== null,
  embeds: (el) => el.namespaceURI === HTML_NS && el.localName === "embed",
  forms: (el) => el.namespaceURI === HTML_NS && el.localName === "form",
  images: (el) => el.namespaceURI === HTML_NS && el.localName === "img",
  links: (el) =>
    el.namespaceURI === HTML_NS &&
    (el.localName === "a" || el.localName === "area") &&
    el.getAttribute("href") !== null,
  plugins: (el) => el.namespaceURI === HTML_NS && el.localName === "embed",
  scripts: (el) => el.namespaceURI === HTML_NS && el.localName === "script",
};

const DOCUMENT_COLLECTIONS = new WeakMap<object, Partial<Record<DocumentCollectionKey, unknown>>>();

const DATASET_CACHE = new WeakMap<object, Record<string, string>>();

const BASE64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

const BASE64_VALUES = (() => {
  const table = new Int16Array(256).fill(-1);
  for (let i = 0; i < BASE64_ALPHABET.length; i++) {
    table[BASE64_ALPHABET.charCodeAt(i)] = i;
  }
  return table;
})();

function isAsciiWhitespaceCode(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20;
}

function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

function invalidCharacterError(operation: string, detail: string): DOMException {
  return new DOMException(`Failed to execute '${operation}': ${detail}`, "InvalidCharacterError");
}

function textData(node: HtmlDomNodeLike): string {
  const value = node.nodeValue;
  return typeof value === "string" ? value : (node.textContent ?? "");
}

function childTextContent(node: HtmlDomNodeLike): string {
  let out = "";
  for (let child = node.firstChild; child !== null; child = child.nextSibling) {
    if (child.nodeType === TEXT_NODE) out += textData(child);
  }
  return out;
}

function firstDirectChildElement(
  parent: HtmlDomNodeLike,
  namespace: string,
  localName: string,
): HtmlDomElementLike | null {
  for (let child = parent.firstChild; child !== null; child = child.nextSibling) {
    if (child.nodeType !== ELEMENT_NODE) continue;
    const element = child as HtmlDomElementLike;
    if (element.namespaceURI === namespace && element.localName === localName) return element;
  }
  return null;
}

function isSvgRoot(element: HtmlDomElementLike): boolean {
  return element.namespaceURI === SVG_NS && element.localName === "svg";
}

function isHtmlTitle(element: HtmlDomElementLike): boolean {
  return element.namespaceURI === HTML_NS && element.localName === "title";
}

function isDatasetExposed(element: HtmlDomElementLike): boolean {
  const namespace = element.namespaceURI;
  return namespace === HTML_NS || namespace === SVG_NS || namespace === MATHML_NS;
}

export function stripAndCollapseAsciiWhitespace(input: string): string {
  let out = "";
  let started = false;
  let pendingSpace = false;
  for (let i = 0; i < input.length; i++) {
    if (isAsciiWhitespaceCode(input.charCodeAt(i))) {
      if (started) pendingSpace = true;
      continue;
    }
    if (pendingSpace) {
      out += " ";
      pendingSpace = false;
    }
    out += input[i];
    started = true;
  }
  return out;
}

export function getDocumentBody(doc: HtmlDomDocumentLike): HtmlDomElementLike | null {
  const root = doc.documentElement;
  if (root === null || root.namespaceURI !== HTML_NS || root.localName !== "html") return null;
  for (let child = root.firstChild; child !== null; child = child.nextSibling) {
    if (child.nodeType !== ELEMENT_NODE) continue;
    const element = child as HtmlDomElementLike;
    if (element.namespaceURI !== HTML_NS) continue;
    if (element.localName === "body" || element.localName === "frameset") return element;
  }
  return null;
}

export function setDocumentBody(
  doc: HtmlDomDocumentLike,
  value: unknown,
  isHtmlElement: (v: unknown) => v is HtmlDomElementLike,
): void {
  if (value !== null && !isHtmlElement(value)) {
    throw new TypeError(
      "Failed to set the 'body' property on 'Document': The provided value is not of type 'HTMLElement'.",
    );
  }
  if (
    value === null ||
    value.namespaceURI !== HTML_NS ||
    (value.localName !== "body" && value.localName !== "frameset")
  ) {
    throw new DOMException("The new body element is of an invalid type.", "HierarchyRequestError");
  }
  const current = getDocumentBody(doc);
  if (value === current) return;
  if (current !== null) {
    const parent = current.parentNode;
    if (parent !== null) {
      parent.replaceChild(value, current);
      return;
    }
  }
  const root = doc.documentElement;
  if (root === null) {
    throw new DOMException(
      "Cannot set body on a document without a root element.",
      "HierarchyRequestError",
    );
  }
  root.appendChild(value);
}

export function getDocumentHead(doc: HtmlDomDocumentLike): HtmlDomElementLike | null {
  const root = doc.documentElement;
  if (root === null || root.namespaceURI !== HTML_NS || root.localName !== "html") return null;
  return firstDirectChildElement(root, HTML_NS, "head");
}

function replaceElementText(
  doc: HtmlDomDocumentLike,
  element: HtmlDomElementLike,
  text: string,
): void {
  while (element.firstChild !== null) element.removeChild(element.firstChild);
  if (text.length === 0) return;
  element.appendChild(doc.createTextNode(text));
}

function applyDocumentTitle(doc: HtmlDomDocumentLike, value: unknown): void {
  const text = toDomString(value);
  const root = doc.documentElement;
  if (root === null) return;
  if (isSvgRoot(root)) {
    let title = firstDirectChildElement(root, SVG_NS, "title");
    if (title === null) {
      title = doc.createElementNS(SVG_NS, "title");
      root.insertBefore(title, root.firstChild);
    }
    replaceElementText(doc, title, text);
    return;
  }
  if (root.namespaceURI !== HTML_NS) return;
  const existing = findFirstHtmlElementByPredicate(root, isHtmlTitle);
  if (existing !== null) {
    replaceElementText(doc, existing, text);
    return;
  }
  const head = getDocumentHead(doc);
  if (head === null) return;
  const created = doc.createElementNS(HTML_NS, "title");
  head.appendChild(created);
  replaceElementText(doc, created, text);
}

export function getDocumentTitle(doc: HtmlDomDocumentLike): string {
  const root = doc.documentElement;
  if (root === null) return "";
  if (isSvgRoot(root)) {
    const title = firstDirectChildElement(root, SVG_NS, "title");
    return title === null ? "" : stripAndCollapseAsciiWhitespace(childTextContent(title));
  }
  const title = findFirstHtmlElementByPredicate(root, isHtmlTitle);
  if (title !== null) return stripAndCollapseAsciiWhitespace(childTextContent(title));
  // Standalone image/svg+xml documents parsed through the HTML parser wrap <svg> as the sole
  // element child of <body> (matching packages/core/src/dom/tree.rs:find_title).
  const body = firstDirectChildElement(root, HTML_NS, "body");
  if (body !== null) {
    let soleElement: HtmlDomElementLike | null = null;
    for (let child = body.firstChild; child !== null; child = child.nextSibling) {
      if (child.nodeType !== ELEMENT_NODE) continue;
      if (soleElement !== null) {
        soleElement = null;
        break;
      }
      soleElement = child as HtmlDomElementLike;
    }
    if (soleElement !== null && isSvgRoot(soleElement)) {
      const svgTitle = firstDirectChildElement(soleElement, SVG_NS, "title");
      return svgTitle === null ? "" : stripAndCollapseAsciiWhitespace(childTextContent(svgTitle));
    }
  }
  return "";
}

export function getDocumentDir(doc: HtmlDomDocumentLike): string {
  const root = doc.documentElement;
  if (root === null || root.namespaceURI !== HTML_NS) return "";
  const dir: unknown = Reflect.get(root, "dir");
  return typeof dir === "string" ? dir : "";
}

export function setDocumentDir(doc: HtmlDomDocumentLike, value: unknown): void {
  const root = doc.documentElement;
  if (root === null || root.namespaceURI !== HTML_NS) return;
  Reflect.set(root, "dir", toDomString(value));
}

export function getElementTranslate(element: HtmlDomElementLike): boolean {
  let current: HtmlDomNodeLike | null = element;
  while (current !== null && current.nodeType === ELEMENT_NODE) {
    const candidate = current as HtmlDomElementLike;
    if (candidate.namespaceURI === HTML_NS) {
      const attribute = candidate.getAttribute("translate");
      if (attribute !== null) {
        const lower = asciiLowercase(attribute);
        if (lower === "" || lower === "yes") return true;
        if (lower === "no") return false;
      }
    }
    const parent: HtmlDomNodeLike | null = current.parentNode;
    if (parent === null || parent.nodeType !== ELEMENT_NODE) return true;
    current = parent;
  }
  return true;
}

export function setElementTranslate(element: HtmlDomElementLike, value: unknown): void {
  element.setAttribute("translate", value ? "yes" : "no");
}

function datasetSuffixToCamel(suffix: string): string | null {
  if (/[A-Z]/.test(suffix)) return null;
  return suffix.replace(/-([a-z])/g, (_match: string, letter: string) => letter.toUpperCase());
}

function isInvalidDatasetProperty(name: string): boolean {
  return /-[a-z]/.test(name);
}

function listDataAttrs(element: HtmlDomElementLike): string[] {
  const out: string[] = [];
  const seen = new Set<string>();
  const attributes = element.attributes;
  if (attributes === undefined) return out;
  for (const attribute of attributes) {
    if (!attribute || attribute.namespaceURI != null) continue;
    const localName = attribute.localName ?? attribute.name ?? attribute.nodeName;
    if (typeof localName !== "string" || !localName.startsWith("data-")) continue;
    const camel = datasetSuffixToCamel(localName.slice(5));
    if (camel === null || seen.has(camel)) continue;
    seen.add(camel);
    out.push(camel);
  }
  return out;
}

function isXmlNameChar(code: number): boolean {
  return (
    code === 0x3a ||
    code === 0x5f ||
    code === 0x2d ||
    code === 0x2e ||
    code === 0xb7 ||
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    (code >= 0xc0 && code <= 0xd6) ||
    (code >= 0xd8 && code <= 0xf6) ||
    (code >= 0xf8 && code <= 0x2ff) ||
    (code >= 0x300 && code <= 0x36f) ||
    (code >= 0x370 && code <= 0x1fff) ||
    (code >= 0x200c && code <= 0x200d) ||
    (code >= 0x203f && code <= 0x2040) ||
    (code >= 0x2070 && code <= 0x218f) ||
    (code >= 0x2c00 && code <= 0x2fef) ||
    (code >= 0x3001 && code <= 0xd7ff) ||
    (code >= 0xf900 && code <= 0xfdcf) ||
    (code >= 0xfdf0 && code <= 0xfffd) ||
    (code >= 0x10000 && code <= 0xeffff)
  );
}

function isXmlNameStartChar(code: number): boolean {
  if (code === 0x2d || code === 0x2e || code === 0xb7) return false;
  if (code >= 0x30 && code <= 0x39) return false;
  if (code >= 0x300 && code <= 0x36f) return false;
  if (code >= 0x203f && code <= 0x2040) return false;
  return isXmlNameChar(code);
}

function isValidXmlName(name: string): boolean {
  if (name.length === 0) return false;
  for (let index = 0; index < name.length;) {
    const code = name.codePointAt(index);
    if (code === undefined) return false;
    const valid = index === 0 ? isXmlNameStartChar(code) : isXmlNameChar(code);
    if (!valid) return false;
    index += code > 0xffff ? 2 : 1;
  }
  return true;
}

export function createDatasetProxy(
  element: HtmlDomElementLike,
  domStringMapPrototype?: object,
): Record<string, string> {
  const cached = DATASET_CACHE.get(element);
  if (cached !== undefined) return cached;
  const globalMapCtor = Reflect.get(globalThis, "DOMStringMap") as
    | { prototype?: object }
    | undefined;
  const proto = domStringMapPrototype ?? globalMapCtor?.prototype ?? Object.prototype;
  const backing: Record<string, string> = Object.create(proto);
  const proxy = new Proxy(backing, {
    get(target, property, receiver): unknown {
      if (typeof property === "string" && !isInvalidDatasetProperty(property)) {
        const value = element.getAttributeNS(null, "data-" + camelToDash(property));
        if (value !== null) return value;
      }
      return Reflect.get(target, property, receiver);
    },
    set(_target, property, value): boolean {
      if (typeof property !== "string") return false;
      if (isInvalidDatasetProperty(property)) {
        throw new DOMException(
          "Failed to set a named property on 'DOMStringMap': 'data-' followed by a lowercase letter is invalid.",
          "SyntaxError",
        );
      }
      const attributeName = "data-" + camelToDash(property);
      if (!isValidXmlName(attributeName)) {
        throw invalidCharacterError(
          "DOMStringMap",
          `'${attributeName}' is not a valid attribute name.`,
        );
      }
      element.setAttributeNS(null, attributeName, toDomString(value));
      return true;
    },
    has(target, property): boolean {
      if (typeof property === "string" && !isInvalidDatasetProperty(property)) {
        if (element.hasAttributeNS(null, "data-" + camelToDash(property))) return true;
      }
      return Reflect.has(target, property);
    },
    deleteProperty(_target, property): boolean {
      if (typeof property !== "string") return false;
      if (!isInvalidDatasetProperty(property)) {
        element.removeAttributeNS(null, "data-" + camelToDash(property));
      }
      return true;
    },
    ownKeys(): string[] {
      return listDataAttrs(element);
    },
    getOwnPropertyDescriptor(_target, property): PropertyDescriptor | undefined {
      if (typeof property !== "string" || isInvalidDatasetProperty(property)) return undefined;
      const attributeName = "data-" + camelToDash(property);
      if (!element.hasAttributeNS(null, attributeName)) return undefined;
      return {
        value: element.getAttributeNS(null, attributeName),
        writable: true,
        enumerable: true,
        configurable: true,
      };
    },
  });
  DATASET_CACHE.set(element, proxy);
  return proxy;
}

export function getCachedDataset(
  element: HtmlDomElementLike,
  domStringMapPrototype?: object,
): Record<string, string> | undefined {
  const cached = DATASET_CACHE.get(element);
  if (cached !== undefined) return cached;
  if (!isDatasetExposed(element)) return undefined;
  return createDatasetProxy(element, domStringMapPrototype);
}

function pushChildrenReversed(parent: HtmlDomNodeLike, stack: HtmlDomNodeLike[]): void {
  const start = stack.length;
  for (let child = parent.firstChild; child !== null; child = child.nextSibling) {
    stack.push(child);
  }
  for (let left = start, right = stack.length - 1; left < right; left++, right--) {
    const tmp = stack[left];
    stack[left] = stack[right];
    stack[right] = tmp;
  }
}

function findFirstHtmlElementByPredicate(
  root: HtmlDomNodeLike | null,
  predicate: (el: HtmlDomElementLike) => boolean,
): HtmlDomElementLike | null {
  if (root === null) return null;
  if (root.nodeType === ELEMENT_NODE) {
    const rootElement = root as HtmlDomElementLike;
    if (predicate(rootElement)) return rootElement;
  }
  const stack: HtmlDomNodeLike[] = [];
  pushChildrenReversed(root, stack);
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === undefined) break;
    if (node.nodeType === ELEMENT_NODE) {
      const element = node as HtmlDomElementLike;
      if (predicate(element)) return element;
    }
    pushChildrenReversed(node, stack);
  }
  return null;
}

export function collectHtmlElementsByPredicate(
  root: HtmlDomNodeLike | null,
  predicate: (el: HtmlDomElementLike) => boolean,
): HtmlDomElementLike[] {
  const out: HtmlDomElementLike[] = [];
  if (root === null) return out;
  if (root.nodeType === ELEMENT_NODE) {
    const rootElement = root as HtmlDomElementLike;
    if (predicate(rootElement)) out.push(rootElement);
  }
  const stack: HtmlDomNodeLike[] = [];
  pushChildrenReversed(root, stack);
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === undefined) break;
    if (node.nodeType === ELEMENT_NODE) {
      const element = node as HtmlDomElementLike;
      if (predicate(element)) out.push(element);
    }
    pushChildrenReversed(node, stack);
  }
  return out;
}

export function forgivingBase64Decode(input: unknown): string {
  const source = toDomString(input);
  const codes: number[] = [];
  for (let index = 0; index < source.length; index++) {
    const code = source.charCodeAt(index);
    if (isAsciiWhitespaceCode(code)) continue;
    if (code > 0xff) {
      throw invalidCharacterError("atob", "The string contains a character outside Latin-1.");
    }
    codes.push(code);
  }
  let length = codes.length;
  if (length % 4 === 0) {
    let padding = 0;
    while (padding < 2 && length > 0 && codes[length - 1] === 0x3d) {
      length--;
      padding++;
    }
  }
  if (length % 4 === 1) {
    throw invalidCharacterError("atob", "The string length is not a multiple of 4.");
  }
  let out = "";
  let buffer = 0;
  let bits = 0;
  for (let index = 0; index < length; index++) {
    const value = BASE64_VALUES[codes[index]];
    if (value < 0) {
      throw invalidCharacterError(
        "atob",
        "The string contains a character outside the base64 alphabet.",
      );
    }
    buffer = (buffer << 6) | value;
    bits += 6;
    if (bits >= 8) {
      bits -= 8;
      out += String.fromCharCode((buffer >> bits) & 0xff);
    }
  }
  return out;
}

export function toUsvString(value: unknown): string {
  const source = toDomString(value);
  let out = "";
  for (let index = 0; index < source.length; index++) {
    const code = source.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = index + 1 < source.length ? source.charCodeAt(index + 1) : 0;
      if (next >= 0xdc00 && next <= 0xdfff) {
        out += source[index] + source[index + 1];
        index++;
        continue;
      }
      out += "\uFFFD";
      continue;
    }
    if (code >= 0xdc00 && code <= 0xdfff) {
      out += "\uFFFD";
      continue;
    }
    out += source[index];
  }
  return out;
}

function documentCollection(
  targets: HtmlDomCompatTargets,
  doc: HtmlDomDocumentLike,
  key: DocumentCollectionKey,
): unknown {
  let cache = DOCUMENT_COLLECTIONS.get(doc);
  if (cache === undefined) {
    cache = {};
    DOCUMENT_COLLECTIONS.set(doc, cache);
  }
  const existing = cache[key];
  if (existing !== undefined) return existing;
  const created =
    key === "plugins"
      ? documentCollection(targets, doc, "embeds")
      : targets.makeHtmlCollection(() =>
          collectHtmlElementsByPredicate(doc.documentElement, COLLECTION_PREDICATES[key]),
        );
  cache[key] = created;
  return created;
}

function defineCompatProperty(
  prototype: object,
  name: string,
  descriptor: PropertyDescriptor,
): void {
  const existing = Object.getOwnPropertyDescriptor(prototype, name);
  Object.defineProperty(prototype, name, {
    ...descriptor,
    enumerable: existing?.enumerable ?? false,
    configurable: true,
  });
}

function installDocumentPrototype(targets: HtmlDomCompatTargets, prototype: object): void {
  defineCompatProperty(prototype, "body", {
    get: function (this: HtmlDomDocumentLike): unknown {
      return getDocumentBody(this);
    },
    set: function (this: HtmlDomDocumentLike, value: unknown): void {
      setDocumentBody(this, value, targets.isHtmlElement);
    },
  });
  defineCompatProperty(prototype, "head", {
    get: function (this: HtmlDomDocumentLike): unknown {
      return getDocumentHead(this);
    },
  });
  defineCompatProperty(prototype, "title", {
    get: function (this: HtmlDomDocumentLike): unknown {
      return getDocumentTitle(this);
    },
    set: function (this: HtmlDomDocumentLike, value: unknown): void {
      applyDocumentTitle(this, value);
    },
  });
  defineCompatProperty(prototype, "dir", {
    get: function (this: HtmlDomDocumentLike): unknown {
      return getDocumentDir(this);
    },
    set: function (this: HtmlDomDocumentLike, value: unknown): void {
      setDocumentDir(this, value);
    },
  });
  for (const key of DOCUMENT_COLLECTION_KEYS) {
    defineCompatProperty(prototype, key, {
      get: function (this: HtmlDomDocumentLike): unknown {
        return documentCollection(targets, this, key);
      },
    });
  }
}

export function installHtmlDomCompat(targets: HtmlDomCompatTargets): void {
  installDocumentPrototype(targets, targets.DocumentPrototype);
  if (targets.DetachedDocumentPrototype !== undefined) {
    installDocumentPrototype(targets, targets.DetachedDocumentPrototype);
  }
  const datasetDescriptor = {
    get: function (this: HtmlDomElementLike): unknown {
      return getCachedDataset(this, targets.domStringMapPrototype);
    },
  };
  if (targets.SVGElementPrototype !== undefined) {
    // HTMLOrForeignElement defines `dataset` on HTMLElement, SVGElement, and MathMLElement,
    // never on generic XML Element instances (e.g. `<parsererror>`).
    Reflect.deleteProperty(targets.ElementPrototype, "dataset");
    defineCompatProperty(targets.HTMLElementPrototype, "dataset", datasetDescriptor);
    defineCompatProperty(targets.SVGElementPrototype, "dataset", datasetDescriptor);
  } else {
    defineCompatProperty(targets.ElementPrototype, "dataset", datasetDescriptor);
  }
  defineCompatProperty(targets.HTMLElementPrototype, "translate", {
    get: function (this: HtmlDomElementLike): unknown {
      return getElementTranslate(this);
    },
    set: function (this: HtmlDomElementLike, value: unknown): void {
      setElementTranslate(this, value);
    },
  });
}
