// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOMParser's XML parser, the DOM-Parsing XML serializer, and the dynamic-markup helpers.
// The hub files wire these through the exported seams; nothing here imports a hub module.
// Parsing is one linear pass with explicit depth and entity bounds, so hostile input cannot
// exhaust the stack or memory.

import {
  ATTRIBUTE_NODE,
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  DOCTYPE_NODE,
  ELEMENT_NODE,
  HTML_NS,
  PROCESSING_INSTRUCTION_NODE,
  TEXT_NODE,
} from "./constants.js";
import {
  XML_NS,
  XMLNS_NS,
  validateAndExtract,
  validateAttrName,
  validatePIArgs,
} from "./util/validation.js";

export const PARSERERROR_NS = "http://www.mozilla.org/newlayout/xml/parsererror.xml";

export const XML_MIME_TYPES: ReadonlySet<string> = new Set([
  "text/xml",
  "application/xml",
  "application/xhtml+xml",
  "image/svg+xml",
]);

export const SUPPORTED_DOMPARSER_TYPES: ReadonlySet<string> = new Set([
  "text/html",
  ...XML_MIME_TYPES,
]);

const MAX_XML_DEPTH = 512;
const MAX_XML_NODES = 100_000;
const MAX_DTD_ENTITIES = 128;
const MAX_ENTITY_EXPANSION_CHARS = 65_536;

// Serialization closes an empty HTML element of these names with " />" and writes every other empty
// HTML element with an end tag.
const HTML_VOID_ELEMENTS: ReadonlySet<string> = new Set([
  "area",
  "base",
  "basefont",
  "bgsound",
  "br",
  "col",
  "embed",
  "frame",
  "hr",
  "img",
  "input",
  "keygen",
  "link",
  "meta",
  "param",
  "source",
  "track",
  "wbr",
]);

const NOT_A_NODE =
  "Failed to execute 'serializeToString' on 'XMLSerializer': parameter 1 is not of type 'Node'.";

export interface XmlSerializableAttr {
  readonly name: string;
  readonly localName?: string | null;
  readonly prefix?: string | null;
  readonly namespaceURI?: string | null;
  readonly value: string;
}

export interface XmlSerializableNode {
  readonly nodeType: number;
  readonly localName?: string | null;
  readonly tagName?: string;
  readonly nodeName?: string;
  readonly prefix?: string | null;
  readonly namespaceURI?: string | null;
  readonly attributes?: ArrayLike<XmlSerializableAttr>;
  readonly childNodes?: ArrayLike<XmlSerializableNode>;
  readonly data?: string;
  readonly nodeValue?: string | null;
  readonly target?: string;
  readonly name?: string;
  readonly publicId?: string;
  readonly systemId?: string;
}

// --- XML name validation ---------------------------------------------------

function isXmlNameStartChar(codePoint: number): boolean {
  return (
    codePoint === 0x3a ||
    (codePoint >= 0x41 && codePoint <= 0x5a) ||
    (codePoint >= 0x61 && codePoint <= 0x7a) ||
    codePoint === 0x5f ||
    (codePoint >= 0xc0 && codePoint <= 0xd6) ||
    (codePoint >= 0xd8 && codePoint <= 0xf6) ||
    (codePoint >= 0xf8 && codePoint <= 0x2ff) ||
    (codePoint >= 0x370 && codePoint <= 0x37d) ||
    (codePoint >= 0x37f && codePoint <= 0x1fff) ||
    (codePoint >= 0x200c && codePoint <= 0x200d) ||
    (codePoint >= 0x2070 && codePoint <= 0x218f) ||
    (codePoint >= 0x2c00 && codePoint <= 0x2fef) ||
    (codePoint >= 0x3001 && codePoint <= 0xd7ff) ||
    (codePoint >= 0xf900 && codePoint <= 0xfdcf) ||
    (codePoint >= 0xfdf0 && codePoint <= 0xfffd) ||
    (codePoint >= 0x10000 && codePoint <= 0xeffff)
  );
}

function isXmlNameChar(codePoint: number): boolean {
  return (
    isXmlNameStartChar(codePoint) ||
    codePoint === 0x2d ||
    codePoint === 0x2e ||
    (codePoint >= 0x30 && codePoint <= 0x39) ||
    codePoint === 0xb7 ||
    (codePoint >= 0x300 && codePoint <= 0x36f) ||
    (codePoint >= 0x203f && codePoint <= 0x2040)
  );
}

function isXmlCodePoint(codePoint: number): boolean {
  return (
    codePoint === 0x9 ||
    codePoint === 0xa ||
    codePoint === 0xd ||
    (codePoint >= 0x20 && codePoint <= 0xd7ff) ||
    (codePoint >= 0xe000 && codePoint <= 0xfffd) ||
    (codePoint >= 0x10000 && codePoint <= 0x10ffff)
  );
}

function isValidNCName(name: string): boolean {
  if (name.length === 0 || name.includes(":")) return false;
  let index = 0;
  let first = true;
  while (index < name.length) {
    const codePoint = name.codePointAt(index);
    if (codePoint === undefined) return false;
    if (first ? !isXmlNameStartChar(codePoint) : !isXmlNameChar(codePoint)) return false;
    index += codePoint > 0xffff ? 2 : 1;
    first = false;
  }
  return true;
}

interface QualifiedName {
  readonly prefix: string | null;
  readonly localName: string;
}

function splitQName(name: string): QualifiedName | null {
  const colon = name.indexOf(":");
  if (colon < 0) return isValidNCName(name) ? { prefix: null, localName: name } : null;
  if (name.indexOf(":", colon + 1) >= 0) return null;
  const prefix = name.slice(0, colon);
  const localName = name.slice(colon + 1);
  if (!isValidNCName(prefix) || !isValidNCName(localName)) return null;
  return { prefix, localName };
}

// --- Lone surrogate replacement --------------------------------------------

export function replaceLoneSurrogates(input: string): string {
  let hasSurrogate = false;
  for (let index = 0; index < input.length; index++) {
    const code = input.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdfff) {
      hasSurrogate = true;
      break;
    }
  }
  if (!hasSurrogate) return input;

  const parts: string[] = [];
  for (let index = 0; index < input.length; index++) {
    const code = input.charCodeAt(index);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = input.charCodeAt(index + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        parts.push(input.slice(index, index + 2));
        index += 1;
      } else {
        parts.push("\uFFFD");
      }
      continue;
    }
    parts.push(code >= 0xdc00 && code <= 0xdfff ? "\uFFFD" : input[index]);
  }
  return parts.join("");
}

// --- Lightweight XML tree --------------------------------------------------

export class XmlAttrNode {
  readonly nodeType = ATTRIBUTE_NODE;
  readonly name: string;
  readonly localName: string;
  readonly prefix: string | null;
  readonly namespaceURI: string | null;
  value: string;

  constructor(
    name: string,
    prefix: string | null,
    localName: string,
    namespaceURI: string | null,
    value: string,
  ) {
    this.name = name;
    this.prefix = prefix;
    this.localName = localName;
    this.namespaceURI = namespaceURI;
    this.value = value;
  }

  get nodeName(): string {
    return this.name;
  }

  get nodeValue(): string {
    return this.value;
  }
}

function makeTextNode(data: string, ownerDocument: XmlDocumentNode | null): XmlNodeBase {
  const node = new XmlNodeBase(TEXT_NODE, "#text", ownerDocument);
  node.data = data;
  return node;
}

function makeCharacterDataNode(
  nodeType: number,
  nodeName: string,
  data: string,
  ownerDocument: XmlDocumentNode | null,
): XmlNodeBase {
  const node = new XmlNodeBase(nodeType, nodeName, ownerDocument);
  node.data = data;
  return node;
}

function makeDoctypeNode(
  name: string,
  publicId: string,
  systemId: string,
  ownerDocument: XmlDocumentNode | null,
): XmlNodeBase {
  const node = new XmlNodeBase(DOCTYPE_NODE, name, ownerDocument);
  node.name = name;
  node.publicId = publicId;
  node.systemId = systemId;
  return node;
}

function isCharacterDataNodeType(nodeType: number): boolean {
  return (
    nodeType === TEXT_NODE ||
    nodeType === CDATA_SECTION_NODE ||
    nodeType === COMMENT_NODE ||
    nodeType === PROCESSING_INSTRUCTION_NODE
  );
}

function isAncestorOf(candidate: XmlNodeBase, node: XmlNodeBase): boolean {
  for (let current = node.parentNode; current !== null; current = current.parentNode) {
    if (current === candidate) return true;
  }
  return false;
}

export class XmlNodeBase {
  readonly nodeType: number;
  readonly nodeName: string;
  localName: string | null = null;
  prefix: string | null = null;
  namespaceURI: string | null = null;
  data = "";
  target = "";
  name = "";
  publicId = "";
  systemId = "";
  ownerDocument: XmlDocumentNode | null;
  parentNode: XmlNodeBase | null = null;
  childNodes: XmlNodeBase[] = [];

  constructor(nodeType: number, nodeName: string, ownerDocument: XmlDocumentNode | null) {
    this.nodeType = nodeType;
    this.nodeName = nodeName;
    this.ownerDocument = ownerDocument;
  }

  get firstChild(): XmlNodeBase | null {
    return this.childNodes.length === 0 ? null : this.childNodes[0];
  }

  get lastChild(): XmlNodeBase | null {
    return this.childNodes.length === 0 ? null : this.childNodes[this.childNodes.length - 1];
  }

  get nextSibling(): XmlNodeBase | null {
    const parent = this.parentNode;
    if (parent === null) return null;
    const index = parent.childNodes.indexOf(this);
    return index >= 0 && index + 1 < parent.childNodes.length ? parent.childNodes[index + 1] : null;
  }

  get previousSibling(): XmlNodeBase | null {
    const parent = this.parentNode;
    if (parent === null) return null;
    const index = parent.childNodes.indexOf(this);
    return index > 0 ? parent.childNodes[index - 1] : null;
  }

  get parentElement(): XmlElementNode | null {
    return this.parentNode instanceof XmlElementNode ? this.parentNode : null;
  }

  get children(): XmlElementNode[] {
    return this.childNodes.filter((child): child is XmlElementNode => {
      return child instanceof XmlElementNode;
    });
  }

  get textContent(): string {
    const parts: string[] = [];
    this.collectText(parts);
    return parts.join("");
  }

  set textContent(value: string | null) {
    const text = value ?? "";
    if (isCharacterDataNodeType(this.nodeType)) {
      this.data = text;
      return;
    }
    if (this.nodeType === DOCUMENT_NODE || this.nodeType === DOCTYPE_NODE) return;
    for (const child of this.childNodes) child.parentNode = null;
    this.childNodes = [];
    if (text.length > 0) this.appendChild(makeTextNode(text, this.ownerForNewNodes()));
  }

  appendChild<T extends XmlNodeBase>(node: T): T {
    return this.insertBefore(node, null);
  }

  insertBefore<T extends XmlNodeBase>(node: T, reference: XmlNodeBase | null): T {
    const candidate: XmlNodeBase = node;
    if (candidate === this || isAncestorOf(candidate, this)) {
      throw new DOMException("The new child is an ancestor of the parent", "HierarchyRequestError");
    }
    if (node.parentNode !== null) node.parentNode.removeChild(node);
    const index = reference === null ? this.childNodes.length : this.childNodes.indexOf(reference);
    if (index < 0) throw new DOMException("The reference node is not a child", "NotFoundError");
    this.childNodes.splice(index, 0, node);
    node.parentNode = this;
    if (node.ownerDocument === null) node.ownerDocument = this.ownerForNewNodes();
    return node;
  }

  removeChild<T extends XmlNodeBase>(node: T): T {
    const index = this.childNodes.indexOf(node);
    if (index < 0) {
      throw new DOMException("The node to be removed is not a child", "NotFoundError");
    }
    this.childNodes.splice(index, 1);
    node.parentNode = null;
    return node;
  }

  replaceChild(newNode: XmlNodeBase, oldNode: XmlNodeBase): XmlNodeBase {
    const index = this.childNodes.indexOf(oldNode);
    if (index < 0) {
      throw new DOMException("The node to be replaced is not a child", "NotFoundError");
    }
    if (newNode !== oldNode) {
      this.removeChild(oldNode);
      this.insertBefore(newNode, this.childNodes[index] ?? null);
    }
    return oldNode;
  }

  cloneNode(deep: boolean = false): XmlNodeBase {
    const copy = this.cloneShallow();
    if (deep) for (const child of this.childNodes) copy.appendChild(child.cloneNode(true));
    return copy;
  }

  getElementsByTagName(name: string): XmlElementNode[] {
    const matches: XmlElementNode[] = [];
    this.walkElements((element) => {
      if (name === "*" || element.nodeName === name) matches.push(element);
    });
    return matches;
  }

  getElementById(id: string): XmlElementNode | null {
    const matches: XmlElementNode[] = [];
    this.walkElements((element) => {
      if (matches.length === 0 && element.getAttribute("id") === id) matches.push(element);
    });
    return matches.length === 0 ? null : matches[0];
  }

  querySelector(selector: string): XmlElementNode | null {
    const groups = parseSelector(selector);
    const matches: XmlElementNode[] = [];
    this.walkElements((element) => {
      if (matches.length === 0 && matchesAnyGroup(element, groups)) matches.push(element);
    });
    return matches.length === 0 ? null : matches[0];
  }

  querySelectorAll(selector: string): XmlElementNode[] {
    const groups = parseSelector(selector);
    const matches: XmlElementNode[] = [];
    this.walkElements((element) => {
      if (matchesAnyGroup(element, groups)) matches.push(element);
    });
    return matches;
  }

  lookupNamespaceURI(prefix: string | null): string | null {
    if (prefix === "xml") return XML_NS;
    if (prefix === "xmlns") return XMLNS_NS;
    for (let node: XmlNodeBase | null = this; node !== null; node = node.parentNode) {
      if (!(node instanceof XmlElementNode)) continue;
      const declared = node.declaredNamespace(prefix);
      if (declared !== undefined) return declared;
    }
    return null;
  }

  protected ownerForNewNodes(): XmlDocumentNode | null {
    return this.ownerDocument;
  }

  protected collectText(parts: string[]): void {
    if (this.nodeType === TEXT_NODE || this.nodeType === CDATA_SECTION_NODE) {
      parts.push(this.data);
      return;
    }
    if (this.nodeType === COMMENT_NODE || this.nodeType === PROCESSING_INSTRUCTION_NODE) return;
    if (this.nodeType === DOCTYPE_NODE) return;
    for (const child of this.childNodes) child.collectText(parts);
  }

  protected walkElements(visit: (element: XmlElementNode) => void): void {
    for (const child of this.childNodes) {
      if (!(child instanceof XmlElementNode)) continue;
      visit(child);
      child.walkElements(visit);
    }
  }

  protected cloneShallow(): XmlNodeBase {
    const copy = new XmlNodeBase(this.nodeType, this.nodeName, this.ownerDocument);
    copy.localName = this.localName;
    copy.prefix = this.prefix;
    copy.namespaceURI = this.namespaceURI;
    copy.data = this.data;
    copy.target = this.target;
    copy.name = this.name;
    copy.publicId = this.publicId;
    copy.systemId = this.systemId;
    return copy;
  }
}

export class XmlElementNode extends XmlNodeBase {
  readonly attributes: XmlAttrNode[] = [];

  constructor(
    qualifiedName: string,
    prefix: string | null,
    localName: string,
    namespaceURI: string | null,
    ownerDocument: XmlDocumentNode | null,
  ) {
    super(ELEMENT_NODE, qualifiedName, ownerDocument);
    this.prefix = prefix;
    this.localName = localName;
    this.namespaceURI = namespaceURI;
  }

  get tagName(): string {
    return this.nodeName;
  }

  get id(): string {
    return this.getAttribute("id") ?? "";
  }

  getAttribute(name: string): string | null {
    for (const attribute of this.attributes) {
      if (attribute.name === name) return attribute.value;
    }
    return null;
  }

  getAttributeNS(namespace: string | null, localName: string): string | null {
    const namespaceURI = namespace === "" ? null : namespace;
    for (const attribute of this.attributes) {
      if (attribute.namespaceURI === namespaceURI && attribute.localName === localName) {
        return attribute.value;
      }
    }
    return null;
  }

  hasAttribute(name: string): boolean {
    return this.getAttribute(name) !== null;
  }

  setAttribute(name: string, value: string): void {
    validateAttrName(name);
    this.putAttribute(new XmlAttrNode(name, null, name, null, String(value)));
  }

  setAttributeNS(namespace: string | null, qualifiedName: string, value: string): void {
    const [namespaceURI, prefix, localName] = validateAndExtract(namespace, qualifiedName);
    this.putAttribute(
      new XmlAttrNode(qualifiedName, prefix, localName, namespaceURI, String(value)),
    );
  }

  removeAttribute(name: string): void {
    const index = this.attributes.findIndex((attribute) => attribute.name === name);
    if (index >= 0) this.attributes.splice(index, 1);
  }

  declaredNamespace(prefix: string | null): string | null | undefined {
    for (const attribute of this.attributes) {
      const declaration = namespaceDeclaration(attribute);
      if (declaration === null) continue;
      if (declaration.kind === "default") {
        if (prefix === null) return declaration.value === "" ? null : declaration.value;
        continue;
      }
      if (declaration.prefix === prefix) return declaration.value === "" ? null : declaration.value;
    }
    return undefined;
  }

  protected cloneShallow(): XmlNodeBase {
    const copy = new XmlElementNode(
      this.nodeName,
      this.prefix,
      this.localName ?? this.nodeName,
      this.namespaceURI,
      this.ownerDocument,
    );
    for (const attribute of this.attributes) {
      copy.attributes.push(
        new XmlAttrNode(
          attribute.name,
          attribute.prefix,
          attribute.localName,
          attribute.namespaceURI,
          attribute.value,
        ),
      );
    }
    return copy;
  }

  private putAttribute(attribute: XmlAttrNode): void {
    const index = this.attributes.findIndex((existing) => {
      return (
        existing.namespaceURI === attribute.namespaceURI &&
        existing.localName === attribute.localName
      );
    });
    if (index >= 0) this.attributes[index] = attribute;
    else this.attributes.push(attribute);
  }
}

// A document prototype that also keeps the tree methods: the bridge sits between the document
// and Document.prototype so `doc instanceof Document` holds while XMLDocument stays off the chain.
const documentChains = new WeakMap<object, object>();

function copyPrototypeMembers(target: object, source: object): void {
  for (const key of Object.getOwnPropertyNames(source)) {
    if (key === "constructor") continue;
    const descriptor = Object.getOwnPropertyDescriptor(source, key);
    if (descriptor !== undefined) Object.defineProperty(target, key, descriptor);
  }
}

function documentChainFor(prototype: object): object {
  const cached = documentChains.get(prototype);
  if (cached !== undefined) return cached;
  const chain: object = Object.create(prototype);
  copyPrototypeMembers(chain, XmlNodeBase.prototype);
  copyPrototypeMembers(chain, XmlDocumentNode.prototype);
  documentChains.set(prototype, chain);
  return chain;
}

export class XmlDocumentNode extends XmlNodeBase {
  readonly URL: string;
  readonly documentURI: string;
  readonly baseURI: string;
  readonly characterSet = "UTF-8";
  readonly charset = "UTF-8";
  readonly inputEncoding = "UTF-8";
  readonly contentType: string;
  readonly compatMode = "CSS1Compat";
  readonly location = null;
  private readonly prototypeSource: object | undefined;

  constructor(contentType: string, baseUrl: string, documentPrototype?: object) {
    super(DOCUMENT_NODE, "#document", null);
    this.URL = baseUrl;
    this.documentURI = baseUrl;
    this.baseURI = baseUrl;
    this.contentType = contentType;
    this.prototypeSource = documentPrototype;
    if (documentPrototype !== undefined) {
      Object.setPrototypeOf(this, documentChainFor(documentPrototype));
    }
  }

  get documentElement(): XmlElementNode | null {
    for (const child of this.childNodes) {
      if (child instanceof XmlElementNode) return child;
    }
    return null;
  }

  get doctype(): XmlNodeBase | null {
    for (const child of this.childNodes) {
      if (child.nodeType === DOCTYPE_NODE) return child;
    }
    return null;
  }

  createElement(name: string): XmlElementNode {
    if (!isValidNCName(name)) {
      throw new DOMException(`'${name}' is not a valid element name`, "InvalidCharacterError");
    }
    return new XmlElementNode(name, null, name, null, this);
  }

  createElementNS(namespace: string | null, qualifiedName: string): XmlElementNode {
    const [namespaceURI, prefix, localName] = validateAndExtract(namespace, qualifiedName);
    return new XmlElementNode(qualifiedName, prefix, localName, namespaceURI, this);
  }

  createTextNode(data: string): XmlNodeBase {
    return makeTextNode(String(data), this);
  }

  createCDATASection(data: string): XmlNodeBase {
    return makeCharacterDataNode(CDATA_SECTION_NODE, "#cdata-section", String(data), this);
  }

  createComment(data: string): XmlNodeBase {
    return makeCharacterDataNode(COMMENT_NODE, "#comment", String(data), this);
  }

  createProcessingInstruction(target: string, data: string): XmlNodeBase {
    validatePIArgs(target, data);
    const node = makeCharacterDataNode(
      PROCESSING_INSTRUCTION_NODE,
      String(target),
      String(data),
      this,
    );
    node.target = String(target);
    return node;
  }

  createDocumentFragment(): XmlNodeBase {
    return new XmlNodeBase(DOCUMENT_FRAGMENT_NODE, "#document-fragment", this);
  }

  protected ownerForNewNodes(): XmlDocumentNode {
    return this;
  }

  protected cloneShallow(): XmlNodeBase {
    return new XmlDocumentNode(this.contentType, this.URL, this.prototypeSource);
  }
}

// --- XML parser ------------------------------------------------------------

class XmlParseError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "XmlParseError";
  }
}

interface RawAttribute {
  readonly name: string;
  readonly value: string;
}

interface NamespaceDeclaration {
  readonly prefix: string;
  readonly uri: string;
  readonly attribute: XmlAttrNode;
}

interface OpenElement {
  readonly element: XmlElementNode;
  readonly bindingCount: number;
}

class XmlParser {
  private readonly source: string;
  private readonly length: number;
  private readonly document: XmlDocumentNode;
  private readonly stack: OpenElement[] = [];
  private readonly bindings: Array<readonly [string, string]> = [];
  private readonly entities = new Map<string, string>();
  private entityBudget = MAX_ENTITY_EXPANSION_CHARS;
  private nodeCount = 0;
  private position = 0;
  private root: XmlElementNode | null = null;
  private doctypeSeen = false;

  constructor(source: string, document: XmlDocumentNode) {
    this.source = source;
    this.length = source.length;
    this.document = document;
  }

  parse(): void {
    this.readXmlDeclaration();
    while (this.position < this.length) {
      if (this.stack.length === 0) this.parseTopLevel();
      else this.parseInsideElement();
    }
    if (this.stack.length > 0) {
      const open = this.stack[this.stack.length - 1].element;
      throw this.fail(`unclosed element <${open.nodeName}>`);
    }
    if (this.root === null) throw this.fail("missing root element");
  }

  private parseTopLevel(): void {
    if (this.isWhitespaceAt(this.position)) {
      this.skipWhitespace();
      return;
    }
    if (this.startsWith("<!--")) {
      this.document.appendChild(this.readComment());
      return;
    }
    if (this.startsWith("<?")) {
      this.document.appendChild(this.readProcessingInstruction());
      return;
    }
    if (this.startsWith("<!DOCTYPE")) {
      this.readDoctypeAtTopLevel();
      return;
    }
    if (this.source[this.position] === "<") {
      if (this.root !== null) throw this.fail("multiple root elements");
      this.readStartTag();
      return;
    }
    throw this.fail("text outside the root element");
  }

  private parseInsideElement(): void {
    const current = this.stack[this.stack.length - 1].element;
    if (this.source[this.position] !== "<") {
      current.appendChild(this.readText());
      return;
    }
    if (this.startsWith("</")) {
      this.readEndTag();
      return;
    }
    if (this.startsWith("<!--")) {
      current.appendChild(this.readComment());
      return;
    }
    if (this.startsWith("<![CDATA[")) {
      current.appendChild(this.readCDataSection());
      return;
    }
    if (this.startsWith("<?")) {
      current.appendChild(this.readProcessingInstruction());
      return;
    }
    if (this.startsWith("<!")) throw this.fail("unexpected markup declaration in content");
    this.readStartTag();
  }

  private readStartTag(): void {
    this.position += 1;
    const name = this.readName();
    if (name.length === 0) throw this.fail("invalid element name");
    const attributes: RawAttribute[] = [];
    let selfClosing = false;
    for (;;) {
      const beforeWhitespace = this.position;
      this.skipWhitespace();
      const separated = this.position !== beforeWhitespace;
      if (this.source[this.position] === ">") {
        this.position += 1;
        break;
      }
      if (this.source[this.position] === "/" && this.source[this.position + 1] === ">") {
        this.position += 2;
        selfClosing = true;
        break;
      }
      if (!separated) throw this.fail("attributes must be separated by whitespace");
      attributes.push(this.readAttribute());
    }

    const opened = this.buildElement(name, attributes);
    this.nodeCount += 1;
    if (this.nodeCount > MAX_XML_NODES) {
      throw this.fail(`document node count exceeds ${MAX_XML_NODES}`);
    }
    const parent =
      this.stack.length === 0 ? this.document : this.stack[this.stack.length - 1].element;
    parent.appendChild(opened.element);
    if (this.root === null) this.root = opened.element;
    if (selfClosing) {
      this.bindings.length = opened.bindingCount;
      return;
    }
    if (this.stack.length >= MAX_XML_DEPTH) {
      throw this.fail(`element nesting exceeds ${MAX_XML_DEPTH}`);
    }
    this.stack.push(opened);
  }

  private readEndTag(): void {
    this.position += 2;
    const name = this.readName();
    if (name.length === 0) throw this.fail("invalid end tag");
    this.skipWhitespace();
    if (this.source[this.position] !== ">") throw this.fail(`invalid end tag '</${name}>'`);
    this.position += 1;
    const opened = this.stack.pop();
    if (opened === undefined) throw this.fail(`unexpected end tag '</${name}>'`);
    if (opened.element.nodeName !== name) {
      throw this.fail(`end tag '</${name}>' does not match '<${opened.element.nodeName}>'`);
    }
    this.bindings.length = opened.bindingCount;
  }

  private readAttribute(): RawAttribute {
    const name = this.readName();
    if (name.length === 0) throw this.fail("invalid attribute name");
    this.skipWhitespace();
    if (this.source[this.position] !== "=") {
      throw this.fail(`attribute '${name}' is missing a value`);
    }
    this.position += 1;
    this.skipWhitespace();
    const quote = this.source[this.position];
    if (quote !== '"' && quote !== "'") {
      throw this.fail(`attribute '${name}' must have a quoted value`);
    }
    this.position += 1;
    const start = this.position;
    const end = this.source.indexOf(quote, start);
    if (end < 0) throw this.fail(`unterminated attribute value for '${name}'`);
    const raw = this.source.slice(start, end);
    if (raw.includes("<")) throw this.fail("'<' is not allowed in an attribute value");
    this.position = end + 1;
    return { name, value: this.decodeReferences(raw, true) };
  }

  private readText(): XmlNodeBase {
    const start = this.position;
    const next = this.source.indexOf("<", start);
    const stop = next < 0 ? this.length : next;
    const raw = this.source.slice(start, stop);
    if (raw.includes("]]>")) throw this.fail("']]>' is not allowed in character data");
    this.position = stop;
    return makeTextNode(this.decodeReferences(raw, true), this.document);
  }

  private readComment(): XmlNodeBase {
    const end = this.source.indexOf("-->", this.position + 4);
    if (end < 0) throw this.fail("unterminated comment");
    const body = this.source.slice(this.position + 4, end);
    if (body.includes("--") || body.endsWith("-")) {
      throw this.fail("'--' is not allowed in a comment");
    }
    this.position = end + 3;
    return makeCharacterDataNode(COMMENT_NODE, "#comment", body, this.document);
  }

  private readCDataSection(): XmlNodeBase {
    const end = this.source.indexOf("]]>", this.position + 9);
    if (end < 0) throw this.fail("unterminated CDATA section");
    const body = this.source.slice(this.position + 9, end);
    this.position = end + 3;
    return makeCharacterDataNode(CDATA_SECTION_NODE, "#cdata-section", body, this.document);
  }

  private readProcessingInstruction(): XmlNodeBase {
    this.position += 2;
    const target = this.readName();
    if (target.length === 0) throw this.fail("invalid processing instruction target");
    if (target.toLowerCase() === "xml") {
      throw this.fail("XML declaration is only allowed at the start of the document");
    }
    this.skipWhitespace();
    const end = this.source.indexOf("?>", this.position);
    if (end < 0) throw this.fail("unterminated processing instruction");
    const data = this.source.slice(this.position, end);
    this.position = end + 2;
    const node = makeCharacterDataNode(PROCESSING_INSTRUCTION_NODE, target, data, this.document);
    node.target = target;
    return node;
  }

  private readXmlDeclaration(): void {
    if (!this.startsWith("<?xml")) return;
    const after = this.source[this.position + 5];
    if (after !== " " && after !== "\t" && after !== "\r" && after !== "\n") return;
    const end = this.source.indexOf("?>", this.position + 5);
    if (end < 0) throw this.fail("unterminated XML declaration");
    const body = this.source.slice(this.position + 5, end);
    if (!/^\s+version\s*=\s*("1\.[0-9]+"|'1\.[0-9]+')/.test(body)) {
      throw this.fail("invalid XML declaration");
    }
    this.position = end + 2;
  }

  private readDoctypeAtTopLevel(): void {
    if (this.root !== null) throw this.fail("DOCTYPE after the root element");
    if (this.doctypeSeen) throw this.fail("multiple DOCTYPE declarations");
    this.doctypeSeen = true;
    this.document.appendChild(this.readDoctype());
  }

  private readDoctype(): XmlNodeBase {
    this.position += 9;
    if (!this.isWhitespaceAt(this.position)) {
      throw this.fail("expected whitespace after <!DOCTYPE");
    }
    this.skipWhitespace();
    const name = this.readName();
    if (name.length === 0) throw this.fail("invalid DOCTYPE name");
    this.skipWhitespace();
    let publicId = "";
    let systemId = "";
    if (this.startsWith("PUBLIC")) {
      this.position += 6;
      this.requireWhitespace("PUBLIC");
      publicId = this.readQuotedLiteral();
      this.requireWhitespace("the public identifier");
      systemId = this.readQuotedLiteral();
    } else if (this.startsWith("SYSTEM")) {
      this.position += 6;
      this.requireWhitespace("SYSTEM");
      systemId = this.readQuotedLiteral();
    }
    this.skipWhitespace();
    if (this.source[this.position] === "[") {
      this.readInternalSubset();
      this.skipWhitespace();
    }
    if (this.source[this.position] !== ">") throw this.fail("unterminated DOCTYPE declaration");
    this.position += 1;
    return makeDoctypeNode(name, publicId, systemId, this.document);
  }

  private readInternalSubset(): void {
    this.position += 1;
    while (this.position < this.length) {
      if (this.source[this.position] === "]") {
        this.position += 1;
        return;
      }
      if (this.startsWith("<!--")) {
        this.readComment();
        continue;
      }
      if (this.startsWith("<!ENTITY")) {
        this.readEntityDeclaration();
        continue;
      }
      if (this.startsWith("<!")) {
        this.skipMarkupDeclaration();
        continue;
      }
      const char = this.source[this.position];
      if (char === '"' || char === "'") {
        this.readQuotedLiteral();
        continue;
      }
      if (char === "%") {
        this.skipParameterEntityReference();
        continue;
      }
      this.position += 1;
    }
    throw this.fail("unterminated internal subset");
  }

  private readEntityDeclaration(): void {
    this.position += 8;
    this.requireWhitespace("ENTITY");
    if (this.source[this.position] === "%") {
      this.skipMarkupDeclaration();
      return;
    }
    const name = this.readName();
    if (name.length === 0) throw this.fail("invalid entity name");
    this.requireWhitespace("the entity name");
    const value = this.readQuotedLiteral();
    this.skipWhitespace();
    if (this.source[this.position] !== ">") throw this.fail("unterminated entity declaration");
    this.position += 1;
    if (this.entities.size < MAX_DTD_ENTITIES && !this.entities.has(name)) {
      this.entities.set(name, this.decodeReferences(value, false));
    }
  }

  private skipMarkupDeclaration(): void {
    while (this.position < this.length) {
      const char = this.source[this.position];
      if (char === '"' || char === "'") {
        this.readQuotedLiteral();
        continue;
      }
      if (char === ">") {
        this.position += 1;
        return;
      }
      this.position += 1;
    }
    throw this.fail("unterminated markup declaration");
  }

  private skipParameterEntityReference(): void {
    const end = this.source.indexOf(";", this.position);
    if (end < 0) throw this.fail("unterminated parameter entity reference");
    this.position = end + 1;
  }

  private readQuotedLiteral(): string {
    const quote = this.source[this.position];
    if (quote !== '"' && quote !== "'") throw this.fail("expected a quoted literal");
    this.position += 1;
    const end = this.source.indexOf(quote, this.position);
    if (end < 0) throw this.fail("unterminated quoted literal");
    const value = this.source.slice(this.position, end);
    this.position = end + 1;
    return value;
  }

  private buildElement(rawName: string, rawAttributes: RawAttribute[]): OpenElement {
    const qualified = splitQName(rawName);
    if (qualified === null) throw this.fail(`invalid element name '${rawName}'`);
    const bindingCount = this.bindings.length;
    const declarations = rawAttributes.map((raw) => this.namespaceDeclarationOf(raw));
    for (const declaration of declarations) {
      if (declaration !== null) this.bindings.push([declaration.prefix, declaration.uri]);
    }

    const namespaceURI = this.elementNamespace(qualified.prefix);
    const element = new XmlElementNode(
      rawName,
      qualified.prefix,
      qualified.localName,
      namespaceURI,
      this.document,
    );
    const seen = new Set<string>();
    for (let index = 0; index < rawAttributes.length; index++) {
      const declaration = declarations[index];
      if (declaration !== null) {
        element.attributes.push(declaration.attribute);
        continue;
      }
      const attribute = this.resolveAttribute(rawAttributes[index]);
      const key = `${attribute.namespaceURI ?? ""}\u0000${attribute.localName}`;
      if (seen.has(key)) throw this.fail(`duplicate attribute '${attribute.name}'`);
      seen.add(key);
      element.attributes.push(attribute);
    }
    return { element, bindingCount };
  }

  private namespaceDeclarationOf(raw: RawAttribute): NamespaceDeclaration | null {
    let prefix: string | null = null;
    let localName = raw.name;
    if (raw.name === "xmlns") {
      localName = "xmlns";
    } else if (raw.name.startsWith("xmlns:")) {
      prefix = "xmlns";
      localName = raw.name.slice(6);
    } else {
      return null;
    }

    if (prefix === null) {
      if (raw.value === XML_NS || raw.value === XMLNS_NS) {
        throw this.fail("the default namespace cannot be a reserved namespace");
      }
      return {
        prefix: "",
        uri: raw.value,
        attribute: new XmlAttrNode(raw.name, null, "xmlns", XMLNS_NS, raw.value),
      };
    }

    if (!isValidNCName(localName)) throw this.fail(`invalid namespace prefix '${localName}'`);
    if (localName === "xmlns") throw this.fail("the xmlns prefix cannot be redeclared");
    if (localName === "xml") {
      if (raw.value !== XML_NS) {
        throw this.fail("the xml prefix must be bound to the XML namespace");
      }
    } else if (raw.value === XML_NS || raw.value === XMLNS_NS) {
      throw this.fail(`the prefix '${localName}' cannot be bound to a reserved namespace`);
    }
    return {
      prefix: localName,
      uri: raw.value,
      attribute: new XmlAttrNode(raw.name, "xmlns", localName, XMLNS_NS, raw.value),
    };
  }

  private elementNamespace(prefix: string | null): string | null {
    if (prefix === null) {
      const uri = this.resolvePrefix("");
      return uri === undefined || uri === "" ? null : uri;
    }
    if (prefix === "xml") return XML_NS;
    if (prefix === "xmlns") throw this.fail("the xmlns prefix cannot be used on an element");
    const uri = this.resolvePrefix(prefix);
    if (uri === undefined || uri === "") {
      throw this.fail(`undeclared namespace prefix '${prefix}'`);
    }
    return uri;
  }

  private resolveAttribute(raw: RawAttribute): XmlAttrNode {
    const qualified = splitQName(raw.name);
    if (qualified === null) throw this.fail(`invalid attribute name '${raw.name}'`);
    let namespaceURI: string | null = null;
    if (qualified.prefix === "xml") {
      namespaceURI = XML_NS;
    } else if (qualified.prefix === "xmlns") {
      throw this.fail("invalid xmlns attribute");
    } else if (qualified.prefix !== null) {
      const uri = this.resolvePrefix(qualified.prefix);
      if (uri === undefined || uri === "") {
        throw this.fail(`undeclared namespace prefix '${qualified.prefix}'`);
      }
      namespaceURI = uri;
    }
    return new XmlAttrNode(
      raw.name,
      qualified.prefix,
      qualified.localName,
      namespaceURI,
      raw.value,
    );
  }

  private resolvePrefix(prefix: string): string | undefined {
    for (let index = this.bindings.length - 1; index >= 0; index--) {
      const binding = this.bindings[index];
      if (binding[0] === prefix) return binding[1];
    }
    return undefined;
  }

  private decodeReferences(raw: string, allowEntities: boolean): string {
    if (!raw.includes("&")) return raw;
    const parts: string[] = [];
    let index = 0;
    while (index < raw.length) {
      const amp = raw.indexOf("&", index);
      if (amp < 0) {
        parts.push(raw.slice(index));
        break;
      }
      parts.push(raw.slice(index, amp));
      const semicolon = raw.indexOf(";", amp + 1);
      if (semicolon < 0) throw this.fail("unterminated character reference");
      parts.push(this.expandReference(raw.slice(amp + 1, semicolon), allowEntities));
      index = semicolon + 1;
    }
    return parts.join("");
  }

  private expandReference(reference: string, allowEntities: boolean): string {
    if (reference.startsWith("#")) return this.decodeCharacterReference(reference);
    switch (reference) {
      case "amp":
        return "&";
      case "lt":
        return "<";
      case "gt":
        return ">";
      case "quot":
        return '"';
      case "apos":
        return "'";
      default:
        break;
    }
    if (!allowEntities) throw this.fail("entity references inside entity values are unsupported");
    const value = this.entities.get(reference);
    if (value === undefined) throw this.fail(`unknown entity '&${reference};'`);
    this.entityBudget -= value.length;
    if (this.entityBudget < 0) throw this.fail("entity expansion limit exceeded");
    return value;
  }

  private decodeCharacterReference(reference: string): string {
    const hex = reference[1] === "x" || reference[1] === "X";
    const digits = reference.slice(hex ? 2 : 1);
    const valid = hex ? /^[0-9a-fA-F]{1,8}$/.test(digits) : /^[0-9]{1,8}$/.test(digits);
    if (!valid) throw this.fail(`invalid character reference '&${reference};'`);
    const codePoint = Number.parseInt(digits, hex ? 16 : 10);
    if (!isXmlCodePoint(codePoint)) {
      throw this.fail(`invalid character reference '&${reference};'`);
    }
    return String.fromCodePoint(codePoint);
  }

  private readName(): string {
    const start = this.position;
    if (this.position >= this.length) return "";
    const first = this.source.codePointAt(this.position);
    if (first === undefined || !isXmlNameStartChar(first)) return "";
    this.position += first > 0xffff ? 2 : 1;
    while (this.position < this.length) {
      const codePoint = this.source.codePointAt(this.position);
      if (codePoint === undefined || !isXmlNameChar(codePoint)) break;
      this.position += codePoint > 0xffff ? 2 : 1;
    }
    return this.source.slice(start, this.position);
  }

  private isWhitespaceAt(index: number): boolean {
    const char = this.source[index];
    return char === " " || char === "\t" || char === "\r" || char === "\n";
  }

  private skipWhitespace(): void {
    while (this.position < this.length && this.isWhitespaceAt(this.position)) this.position += 1;
  }

  private requireWhitespace(context: string): void {
    if (!this.isWhitespaceAt(this.position)) {
      throw this.fail(`expected whitespace after ${context}`);
    }
    this.skipWhitespace();
  }

  private startsWith(prefix: string): boolean {
    return this.source.startsWith(prefix, this.position);
  }

  private fail(message: string): XmlParseError {
    return new XmlParseError(message);
  }
}

function makeXmlParserErrorDocument(
  message: string,
  contentType: string,
  baseUrl: string,
  documentPrototype?: object,
): XmlDocumentNode {
  const document = new XmlDocumentNode(contentType, baseUrl, documentPrototype);
  const element = new XmlElementNode("parsererror", null, "parsererror", PARSERERROR_NS, document);
  element.appendChild(makeTextNode(message, document));
  document.appendChild(element);
  return document;
}

export function parseXmlDocument(
  input: string,
  contentType: string,
  baseUrl: string,
  documentPrototype?: object,
): XmlDocumentNode {
  const source = replaceLoneSurrogates(input).replace(/^\uFEFF/, "");
  const document = new XmlDocumentNode(contentType, baseUrl, documentPrototype);
  try {
    new XmlParser(source, document).parse();
    return document;
  } catch (error) {
    if (!(error instanceof XmlParseError)) throw error;
    return makeXmlParserErrorDocument(error.message, contentType, baseUrl, documentPrototype);
  }
}

// --- XML serializer --------------------------------------------------------

interface SerializeState {
  readonly prefixIndex: { value: number };
}

interface PrefixScope {
  readonly parent: PrefixScope | null;
  readonly bindings: Map<string, string[]>;
}

type NamespaceDeclarationInfo =
  | { readonly kind: "default"; readonly value: string }
  | { readonly kind: "prefix"; readonly prefix: string; readonly value: string };

interface RecordedNamespaces {
  readonly localPrefixes: Map<string, string>;
  readonly localDefault: string | null | undefined;
  readonly bindings: Map<string, string[]>;
}

interface ElementNamePlan {
  readonly qualifiedName: string;
  readonly declarations: string[];
  readonly ignoreNamespaceDefinitionAttribute: boolean;
  readonly inheritedNs: string | null;
}

interface DeclarationOutput {
  readonly text: string;
  readonly inheritedNs: string | null | undefined;
}

function namespaceDeclaration(attribute: XmlSerializableAttr): NamespaceDeclarationInfo | null {
  const namespaceURI = normalizeNamespace(attribute.namespaceURI);
  if (namespaceURI === XMLNS_NS) {
    const localName = attributeLocalName(attribute);
    if (localName === "xmlns") return { kind: "default", value: attribute.value };
    return { kind: "prefix", prefix: localName, value: attribute.value };
  }
  if (namespaceURI === null) {
    if (attribute.name === "xmlns") return { kind: "default", value: attribute.value };
    if (attribute.name.startsWith("xmlns:")) {
      return { kind: "prefix", prefix: attribute.name.slice(6), value: attribute.value };
    }
  }
  return null;
}

function attributeLocalName(attribute: XmlSerializableAttr): string {
  const localName = attribute.localName;
  if (localName !== undefined && localName !== null && localName.length > 0) return localName;
  const name = attribute.name;
  const prefix = attribute.prefix;
  if (prefix !== undefined && prefix !== null && name.startsWith(`${prefix}:`)) {
    return name.slice(prefix.length + 1);
  }
  const colon = name.indexOf(":");
  return colon < 0 ? name : name.slice(colon + 1);
}

function normalizeNamespace(value: string | null | undefined): string | null {
  return value === undefined || value === null || value === "" ? null : value;
}

function normalizePrefix(value: string | null | undefined): string | null {
  return value === undefined || value === "" ? null : value;
}

function nodeData(node: XmlSerializableNode): string {
  if (node.data !== undefined) return node.data;
  return node.nodeValue ?? "";
}

function localNameOf(node: XmlSerializableNode): string {
  if (node.localName !== undefined && node.localName !== null) return node.localName;
  const qualified = node.tagName ?? node.nodeName ?? "";
  const colon = qualified.indexOf(":");
  return colon < 0 ? qualified : qualified.slice(colon + 1);
}

function escapeText(value: string): string {
  return value.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;");
}

function escapeAttribute(value: string): string {
  return value
    .replace(/&/g, "&amp;")
    .replace(/"/g, "&quot;")
    .replace(/</g, "&lt;")
    .replace(/>/g, "&gt;")
    .replace(/\t/g, "&#9;")
    .replace(/\n/g, "&#10;")
    .replace(/\r/g, "&#13;");
}

function isSerializableNode(value: unknown): value is XmlSerializableNode {
  return (
    typeof value === "object" &&
    value !== null &&
    "nodeType" in value &&
    typeof value.nodeType === "number"
  );
}

function toAttributeArray(
  attributes: ArrayLike<XmlSerializableAttr> | undefined,
): XmlSerializableAttr[] {
  if (attributes === undefined) return [];
  const out: XmlSerializableAttr[] = [];
  for (let index = 0; index < attributes.length; index++) out.push(attributes[index]);
  return out;
}

function recordNamespaceInfo(attributes: readonly XmlSerializableAttr[]): RecordedNamespaces {
  const localPrefixes = new Map<string, string>();
  const bindings = new Map<string, string[]>();
  let localDefault: string | null | undefined = undefined;
  for (const attribute of attributes) {
    const declaration = namespaceDeclaration(attribute);
    if (declaration === null) continue;
    if (declaration.kind === "default") {
      localDefault = declaration.value === "" ? null : declaration.value;
      continue;
    }
    localPrefixes.set(declaration.prefix, declaration.value);
    const prefixes = bindings.get(declaration.value);
    if (prefixes === undefined) bindings.set(declaration.value, [declaration.prefix]);
    else prefixes.push(declaration.prefix);
  }
  return { localPrefixes, localDefault, bindings };
}

function addPrefix(scope: PrefixScope, namespaceURI: string, prefix: string): void {
  const prefixes = scope.bindings.get(namespaceURI);
  if (prefixes === undefined) scope.bindings.set(namespaceURI, [prefix]);
  else prefixes.push(prefix);
}

function preferredPrefix(scope: PrefixScope, namespaceURI: string): string | undefined {
  for (let current: PrefixScope | null = scope; current !== null; current = current.parent) {
    const prefixes = current.bindings.get(namespaceURI);
    if (prefixes !== undefined && prefixes.length > 0) return prefixes[prefixes.length - 1];
  }
  return undefined;
}

function scopeHasPrefix(scope: PrefixScope, namespaceURI: string, prefix: string): boolean {
  for (let current: PrefixScope | null = scope; current !== null; current = current.parent) {
    const prefixes = current.bindings.get(namespaceURI);
    if (prefixes !== undefined && prefixes.includes(prefix)) return true;
  }
  return false;
}

function planElementName(
  localName: string,
  namespaceURI: string | null,
  prefix: string | null,
  inheritedNs: string | null,
  recorded: RecordedNamespaces,
  scope: PrefixScope,
  state: SerializeState,
): ElementNamePlan {
  if (namespaceURI === inheritedNs) {
    return {
      qualifiedName: namespaceURI === XML_NS ? `xml:${localName}` : localName,
      declarations: [],
      ignoreNamespaceDefinitionAttribute: true,
      inheritedNs,
    };
  }
  const candidate = namespaceURI === null ? undefined : preferredPrefix(scope, namespaceURI);
  if (prefix !== null && namespaceURI !== null) {
    if (namespaceURI === XML_NS) {
      return {
        qualifiedName: `xml:${localName}`,
        declarations: [],
        ignoreNamespaceDefinitionAttribute: false,
        inheritedNs,
      };
    }
    const local = recorded.localPrefixes.get(prefix);
    if (local !== undefined && local !== namespaceURI) {
      const generated = `ns${state.prefixIndex.value++}`;
      addPrefix(scope, namespaceURI, generated);
      return {
        qualifiedName: `${generated}:${localName}`,
        declarations: [`xmlns:${generated}="${escapeAttribute(namespaceURI)}"`],
        ignoreNamespaceDefinitionAttribute: false,
        inheritedNs,
      };
    }
    if (!scopeHasPrefix(scope, namespaceURI, prefix)) {
      addPrefix(scope, namespaceURI, prefix);
      return {
        qualifiedName: `${prefix}:${localName}`,
        declarations: [`xmlns:${prefix}="${escapeAttribute(namespaceURI)}"`],
        ignoreNamespaceDefinitionAttribute: false,
        inheritedNs,
      };
    }
    return {
      qualifiedName: `${prefix}:${localName}`,
      declarations: [],
      ignoreNamespaceDefinitionAttribute: false,
      inheritedNs,
    };
  }
  if (namespaceURI === XML_NS) {
    return {
      qualifiedName: `xml:${localName}`,
      declarations: [],
      ignoreNamespaceDefinitionAttribute: false,
      inheritedNs,
    };
  }
  if (
    candidate !== undefined &&
    (recorded.localDefault === undefined || recorded.localDefault === namespaceURI)
  ) {
    return {
      qualifiedName: `${candidate}:${localName}`,
      declarations: [],
      ignoreNamespaceDefinitionAttribute: false,
      inheritedNs,
    };
  }
  if (namespaceURI !== null) {
    return {
      qualifiedName: localName,
      declarations: [`xmlns="${escapeAttribute(namespaceURI)}"`],
      ignoreNamespaceDefinitionAttribute: true,
      inheritedNs: namespaceURI,
    };
  }
  return {
    qualifiedName: localName,
    declarations: ['xmlns=""'],
    ignoreNamespaceDefinitionAttribute: true,
    inheritedNs: null,
  };
}

function serializeDeclaration(
  declaration: NamespaceDeclarationInfo,
  attribute: XmlSerializableAttr,
  namespaceURI: string | null,
  ignoreNamespaceDefinitionAttribute: boolean,
): DeclarationOutput {
  if (declaration.kind === "prefix") {
    return {
      text: ` xmlns:${declaration.prefix}="${escapeAttribute(attribute.value)}"`,
      inheritedNs: undefined,
    };
  }
  if (ignoreNamespaceDefinitionAttribute || attribute.value !== (namespaceURI ?? "")) {
    return { text: "", inheritedNs: undefined };
  }
  return {
    text: ` xmlns="${escapeAttribute(attribute.value)}"`,
    inheritedNs: attribute.value === "" ? null : attribute.value,
  };
}

function serializeNamespacedAttribute(
  attribute: XmlSerializableAttr,
  namespaceURI: string,
  scope: PrefixScope,
  state: SerializeState,
): string {
  const localName = attributeLocalName(attribute);
  const value = escapeAttribute(attribute.value);
  if (namespaceURI === XML_NS) return ` xml:${localName}="${value}"`;
  const existing = preferredPrefix(scope, namespaceURI);
  if (existing !== undefined) return ` ${existing}:${localName}="${value}"`;
  const generated = `ns${state.prefixIndex.value++}`;
  addPrefix(scope, namespaceURI, generated);
  const declaration = ` xmlns:${generated}="${escapeAttribute(namespaceURI)}"`;
  return `${declaration} ${generated}:${localName}="${value}"`;
}

function emptyElementClose(
  namespaceURI: string | null,
  localName: string,
  qualifiedName: string,
): string {
  if (namespaceURI !== HTML_NS) return "/>";
  return HTML_VOID_ELEMENTS.has(localName) ? " />" : `></${qualifiedName}>`;
}

function serializeDoctype(node: XmlSerializableNode): string {
  const name = node.name ?? "";
  const publicId = node.publicId ?? "";
  const systemId = node.systemId ?? "";
  let out = `<!DOCTYPE ${name}`;
  if (publicId.length > 0) out += ` PUBLIC "${publicId}"`;
  else if (systemId.length > 0) out += " SYSTEM";
  if (systemId.length > 0) out += ` "${systemId}"`;
  return `${out}>`;
}

function serializeElement(
  node: XmlSerializableNode,
  state: SerializeState,
  parentScope: PrefixScope,
  inheritedNs: string | null,
  depth: number,
): string {
  const localName = localNameOf(node);
  const namespaceURI = normalizeNamespace(node.namespaceURI);
  const prefix = normalizePrefix(node.prefix);
  const attributes = toAttributeArray(node.attributes);
  const recorded = recordNamespaceInfo(attributes);
  const scope: PrefixScope = { parent: parentScope, bindings: recorded.bindings };
  const plan = planElementName(
    localName,
    namespaceURI,
    prefix,
    inheritedNs,
    recorded,
    scope,
    state,
  );

  let out = `<${plan.qualifiedName}`;
  for (const declaration of plan.declarations) out += ` ${declaration}`;
  let childInheritedNs = plan.inheritedNs;
  for (const attribute of attributes) {
    const declaration = namespaceDeclaration(attribute);
    if (declaration !== null) {
      const emitted = serializeDeclaration(
        declaration,
        attribute,
        namespaceURI,
        plan.ignoreNamespaceDefinitionAttribute,
      );
      out += emitted.text;
      if (emitted.inheritedNs !== undefined) childInheritedNs = emitted.inheritedNs;
      continue;
    }
    const attributeNamespace = normalizeNamespace(attribute.namespaceURI);
    if (attributeNamespace === null) {
      out += ` ${attributeLocalName(attribute)}="${escapeAttribute(attribute.value)}"`;
      continue;
    }
    out += serializeNamespacedAttribute(attribute, attributeNamespace, scope, state);
  }

  const children = node.childNodes;
  if (children === undefined || children.length === 0) {
    return out + emptyElementClose(namespaceURI, localName, plan.qualifiedName);
  }
  out += ">";
  if (depth < MAX_XML_DEPTH) {
    for (let index = 0; index < children.length; index++) {
      out += serializeNode(children[index], state, scope, childInheritedNs, depth + 1);
    }
  }
  return `${out}</${plan.qualifiedName}>`;
}

function serializeNode(
  node: XmlSerializableNode,
  state: SerializeState,
  scope: PrefixScope,
  inheritedNs: string | null,
  depth: number,
): string {
  if (depth > MAX_XML_DEPTH) return "";
  switch (node.nodeType) {
    case ELEMENT_NODE:
      return serializeElement(node, state, scope, inheritedNs, depth);
    case ATTRIBUTE_NODE:
      return "";
    case TEXT_NODE:
      return escapeText(nodeData(node));
    case CDATA_SECTION_NODE:
      return `<![CDATA[${nodeData(node)}]]>`;
    case PROCESSING_INSTRUCTION_NODE:
      return `<?${node.target ?? ""} ${nodeData(node)}?>`;
    case COMMENT_NODE:
      return `<!--${nodeData(node)}-->`;
    case DOCTYPE_NODE:
      return serializeDoctype(node);
    case DOCUMENT_NODE:
    case DOCUMENT_FRAGMENT_NODE: {
      const children = node.childNodes;
      let out = "";
      if (children !== undefined) {
        for (let index = 0; index < children.length; index++) {
          out += serializeNode(children[index], state, scope, inheritedNs, depth + 1);
        }
      }
      return out;
    }
    default:
      return "";
  }
}

export function serializeNodeToXml(root: unknown): string {
  if (!isSerializableNode(root)) throw new TypeError(NOT_A_NODE);
  const state: SerializeState = { prefixIndex: { value: 1 } };
  const scope: PrefixScope = { parent: null, bindings: new Map() };
  return serializeNode(root, state, scope, null, 0);
}

// --- Dynamic markup --------------------------------------------------------

export function coerceWriteMarkup(args: readonly unknown[], newline: boolean = false): string {
  let out = "";
  for (const arg of args) out += String(arg);
  return newline ? `${out}\n` : out;
}

// --- Selector subset -------------------------------------------------------
// querySelector on a parsed XML document needs tag, id, class and attribute selectors with
// descendant combinators. Anything else throws SyntaxError instead of silently under-matching.

interface AttributeSelector {
  readonly name: string;
  readonly value: string | null;
}

interface CompoundSelector {
  readonly tag: string | null;
  readonly id: string | null;
  readonly classes: readonly string[];
  readonly attributes: readonly AttributeSelector[];
}

function selectorError(selector: string): DOMException {
  return new DOMException(`'${selector}' is not a valid selector`, "SyntaxError");
}

function isSelectorIdentifierChar(char: string): boolean {
  return /[A-Za-z0-9_\-\u0080-\uFFFF]/.test(char);
}

function readSelectorIdentifier(text: string, start: number, selector: string): string {
  let index = start;
  while (index < text.length && isSelectorIdentifierChar(text[index])) index += 1;
  if (index === start) throw selectorError(selector);
  return text.slice(start, index);
}

function parseCompoundSelector(text: string, selector: string): CompoundSelector {
  let index = 0;
  let tag: string | null = null;
  let id: string | null = null;
  const classes: string[] = [];
  const attributes: AttributeSelector[] = [];

  if (text.startsWith("*")) {
    tag = "*";
    index = 1;
  } else if (isSelectorIdentifierChar(text[0])) {
    tag = readSelectorIdentifier(text, 0, selector);
    index = tag.length;
  }

  while (index < text.length) {
    const char = text[index];
    if (char === ".") {
      const name = readSelectorIdentifier(text, index + 1, selector);
      classes.push(name);
      index += name.length + 1;
      continue;
    }
    if (char === "#") {
      id = readSelectorIdentifier(text, index + 1, selector);
      index += id.length + 1;
      continue;
    }
    if (char === "[") {
      const end = text.indexOf("]", index);
      if (end < 0) throw selectorError(selector);
      const body = text.slice(index + 1, end);
      const equals = body.indexOf("=");
      if (equals < 0) {
        attributes.push({ name: body, value: null });
      } else {
        const value = body.slice(equals + 1).replace(/^["']|["']$/g, "");
        attributes.push({ name: body.slice(0, equals), value });
      }
      index = end + 1;
      continue;
    }
    throw selectorError(selector);
  }
  if (tag === null && id === null && classes.length === 0 && attributes.length === 0) {
    throw selectorError(selector);
  }
  return { tag, id, classes, attributes };
}

function parseSelector(selector: string): CompoundSelector[][] {
  const groups = selector.split(",");
  if (groups.length === 0) throw selectorError(selector);
  return groups.map((group) => {
    const trimmed = group.trim();
    if (trimmed.length === 0) throw selectorError(selector);
    return trimmed.split(/\s+/).map((compound) => parseCompoundSelector(compound, selector));
  });
}

function matchesCompound(element: XmlElementNode, compound: CompoundSelector): boolean {
  if (compound.tag !== null && compound.tag !== "*" && element.nodeName !== compound.tag) {
    return false;
  }
  if (compound.id !== null && element.getAttribute("id") !== compound.id) return false;
  for (const name of compound.classes) {
    const classList = element.getAttribute("class");
    if (classList === null || !classList.split(/\s+/).includes(name)) return false;
  }
  for (const attribute of compound.attributes) {
    const value = element.getAttribute(attribute.name);
    if (value === null) return false;
    if (attribute.value !== null && value !== attribute.value) return false;
  }
  return true;
}

function matchesComplexSelector(
  element: XmlElementNode,
  compounds: readonly CompoundSelector[],
): boolean {
  const last = compounds[compounds.length - 1];
  if (!matchesCompound(element, last)) return false;
  let ancestor = element.parentElement;
  for (let index = compounds.length - 2; index >= 0; index--) {
    const compound = compounds[index];
    while (ancestor !== null && !matchesCompound(ancestor, compound)) {
      ancestor = ancestor.parentElement;
    }
    if (ancestor === null) return false;
    ancestor = ancestor.parentElement;
  }
  return true;
}

function matchesAnyGroup(element: XmlElementNode, groups: readonly CompoundSelector[][]): boolean {
  return groups.some((group) => matchesComplexSelector(element, group));
}
