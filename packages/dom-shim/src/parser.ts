// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Builds parser-owned DOMParser documents and the wrappers of their nodes, which read and change
// the document's own handle.

import type { DomHandle, XmlDocument } from "../../core/pkg/kitesurf_core";
import {
  dom,
  liveDocument,
  makeClassCollection,
  nodeFor,
  pageUrl,
  opts,
  withNamedAccess,
} from "./state.js";
import {
  deferReactions,
  queueAdopted,
  queueParsedInsertion,
  queueParsedRemoval,
} from "./custom-element-reactions.js";
import { noteParsedChange } from "./mutations/seq.js";
import {
  attrInstances,
  childrenCache,
  customShapes,
  formBehindProxy,
  hasParsedHandle,
  liveAdoptedWrapper,
  nodeListCache,
  localNameSelector,
  nodeListSources,
  parsedHandle,
  parsedHandleExactNames,
  parsedHandleXml,
  parsedSource,
  registerFinalizationHeld,
  registerParsedSource,
  templateOfContent,
  weakSetContains,
  weakSetInsert,
  type ParsedSource,
} from "./registries.js";
import {
  ELEMENT_NODE,
  TEXT_NODE,
  COMMENT_NODE,
  DOCUMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  HTML_NS,
  MATHML_NS,
  SVG_NS,
  notSupported,
} from "./constants.js";
import type * as Idl from "./idl/types.generated.js";
import { ksSpan } from "./otel.js";
import {
  validateAndExtract,
  validateAttrName,
  validateXMLName,
  XML_NS,
  XMLNS_NS,
} from "./util/validation.js";
import { asciiLowercase, cssEscape, cssString } from "./util/strings.js";
import { DOMImplementationCls } from "./document.js";
import { Element } from "./element/element.js";
import type { DetachedDocument, DocumentImpl } from "./document.js";
import {
  AttrCls,
  makeNodeList,
  makeTreeCollection,
  NodeListCls,
  CSSStyleSheetCtor,
  styleSheetFields,
  selectorHasPseudoElement,
} from "./collections.js";
import { installIdlHandlersOn } from "./element/event-handlers.js";
import { copyControlState } from "./element/forms/input-state.js";
import { movedPrototype, parsedClassFor } from "./parsed-elements.js";
import { RangeImpl } from "./range.js";
import { isInclusiveAncestor, runIteratorPreRemove } from "./traversal.js";
import {
  adoptIntoDom,
  assertCanHaveChildren,
  compareDocumentPosition,
  copyNodeAcross,
  dropUnwrappedSubtree,
  isEqualNode,
  KEYED_BY_OBJECT,
  KsEventTarget,
  nodeHandle,
  pageSource,
  parsedAttrs,
  rebindWrapper,
  releaseWrapper,
  usableBaseURL,
  type AdoptableNode,
  type NodeBase,
  type DocumentTypeNode,
} from "./node-base.js";
import { shareMember } from "./webidl.js";
import { createExpression, evaluateXPath } from "./xpath.js";
type XPathResolver = Parameters<typeof evaluateXPath>[2];
type ParsedAttribute = ReturnType<typeof parsedAttrs>[number];
type ParsedNode = NodeBase | ParsedElement | ParsedFragment;
type ParsedOwnerDocument = (DocumentImpl | DetachedDocument | ParsedDocument) & {
  _contentType?: string;
  _mutable?: boolean;
};
type ParsedOwnerDocumentValue = ParsedOwnerDocument | null;

function DomHandleCtor(html: string, baseUrl: string): DomHandle {
  // The wasm instance constructor creates an independent parser handle. Its scripting flag stays
  // off: a parsed document has no browsing context, so its <noscript> content is live markup.
  return new (dom.constructor as typeof DomHandle)(html, baseUrl);
}

// An XML element can have a prefix or no namespace, which the HTML form of its markup leaves out.
// XML that the HTML parser read has neither, only names with a colon in them.
function parsedOuterHTML(handle: DomHandle, id: number): string {
  if (weakSetContains(parsedHandleExactNames, handle)) return handle.serializeXml(id, "");
  return handle.outerHTML(id);
}

function parsedInnerHTML(handle: DomHandle, id: number): string {
  if (!weakSetContains(parsedHandleExactNames, handle)) return handle.innerHTML(id);
  return Array.from<number, string>(handle.childIds(id), (child) =>
    handle.serializeXml(child, ""),
  ).join("");
}

// The handle of a wrapper this module created, read from the private registry
// rather than from the page-visible object.
function requireParsedHandle(node: object): DomHandle {
  return requireParsedSource(node).handle;
}

function requireParsedSource(node: object): ParsedSource {
  const source = parsedSource(node);
  if (!source) throw new TypeError("Illegal invocation: not a parser-owned wrapper");
  return source;
}

function parsedNodeFor(
  source: ParsedSource,
  id: number,
  ownerDoc: ParsedOwnerDocumentValue | undefined,
): ParsedElement {
  // An adopted wrapper reaches other page nodes through its own members. The sweep has to know the
  // wrappers they return, or it would free a tree that a script still holds one of.
  const isPage = source.handle === dom;
  const cached = isPage ? liveAdoptedWrapper(id) : source.wrappers.get(id);
  const isCurrent = isPage || !ownerDoc || cached?.ownerDocument === ownerDoc;
  if (cached instanceof ParsedElement && isCurrent) return cached;
  const names = namesOf(source.handle, id, ownerDoc);
  const node = new (classOf(names))(source, id, names, ownerDoc);
  const isForm = names.localName === "form" && names.namespaceURI === HTML_NS;
  const el = isForm ? withNamedAccess(node) : node;
  if (isForm) registerParsedSource(el, source);
  source.wrappers.set(id, el);
  return el;
}

const classOf = ({ nodeType, localName, namespaceURI }: ParsedNames): typeof ParsedElement =>
  nodeType === ELEMENT_NODE
    ? parsedClassFor(ParsedElement, localName, namespaceURI)
    : ParsedElement;

// What a wrapper keeps of its node: its names do not change, and the core has them in another form.
// A node that the core no longer has reads as an element without a name.
type ParsedNames = Pick<
  ParsedElement,
  "nodeType" | "nodeName" | "tagName" | "localName" | "namespaceURI" | "prefix"
>;

function namesOf(
  handle: DomHandle,
  id: number,
  ownerDoc: ParsedOwnerDocumentValue | undefined,
): ParsedNames {
  let info;
  try {
    info = handle.nodeInfo(id);
  } catch {
    info = null;
  }
  const nodeType = info?.nodeType ?? ELEMENT_NODE;
  const nodeName = info?.nodeName ?? "";
  const localName = info?.localName || "";
  if (nodeType !== ELEMENT_NODE) {
    return { nodeType, nodeName, tagName: "", localName, namespaceURI: null, prefix: null };
  }
  const isExact = weakSetContains(parsedHandleExactNames, handle);
  const exact = isExact ? handle.elementName(id) : undefined;
  if (exact) {
    const [namespace, prefix, local] = exact;
    const name = prefix ? `${prefix}:${local}` : local;
    const names = { nodeType, nodeName: name, tagName: name, localName: local };
    return { ...names, namespaceURI: namespace || null, prefix: prefix || null };
  }
  const isHtmlDoc = (ownerDoc?._contentType || "text/html") === "text/html";
  const name = isHtmlDoc ? nodeName : localName;
  const isXml = weakSetContains(parsedHandleXml, handle);
  const declared = isXml ? parsedAttrs(handle, id).find((attr) => attr.name === "xmlns") : null;
  const namespaceURI = isXml ? (declared?.value ?? null) : info?.namespaceURI || HTML_NS;
  return { nodeType, nodeName: name, tagName: name, localName, namespaceURI, prefix: null };
}

function isParsedObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function isParsedNamespaceNode(
  value: unknown,
): value is AdoptableNode & Record<string, unknown> & { nodeType: number } {
  return isParsedObject(value) && typeof value.nodeType === "number";
}

function hasParsedGetAttribute(
  value: Record<string, unknown>,
): value is Record<string, unknown> & { getAttribute: (name: string) => unknown } {
  return typeof value.getAttribute === "function";
}

function lookupParsedNamespaceURI(node: unknown, prefix: unknown): string | null {
  if (typeof prefix === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  const prefixString = prefix === null || prefix === undefined ? null : String(prefix);
  const p = prefixString === "" ? null : prefixString;
  let element: unknown = node;
  while (isParsedNamespaceNode(element) && element.nodeType !== ELEMENT_NODE) {
    element = element.nodeType === DOCUMENT_NODE ? element.documentElement : element.parentNode;
  }
  if (!isParsedNamespaceNode(element) || element.nodeType !== ELEMENT_NODE) return null;
  if (p === "xml") return XML_NS;
  if (p === "xmlns") return XMLNS_NS;

  while (isParsedNamespaceNode(element) && element.nodeType === ELEMENT_NODE) {
    const elementPrefix = element.prefix === undefined ? null : element.prefix;
    const elementNamespace = typeof element.namespaceURI === "string" ? element.namespaceURI : null;
    if (elementNamespace && elementPrefix === p) return elementNamespace;

    const declarationName = p === null ? "xmlns" : `xmlns:${p}`;
    let declaration: unknown = null;
    if (hasParsedGetAttribute(element)) {
      declaration = element.getAttribute(declarationName);
    }
    if (declaration !== null && declaration !== undefined) {
      return declaration === "" ? null : String(declaration);
    }
    const parent = element.parentNode;
    element = isParsedNamespaceNode(parent) && parent.nodeType === ELEMENT_NODE ? parent : null;
  }
  return null;
}

function normalizeParsedSubtree(root: ParsedTreeNode): void {
  const parents: ParsedTreeNode[] = [root];
  for (let parent = parents.pop(); parent; parent = parents.pop()) {
    let text: ParsedElement | null = null;
    for (const child of childNodesOf(parent)) {
      if (child.nodeType !== TEXT_NODE) {
        text = null;
        if (child.nodeType === ELEMENT_NODE) parents.push(child);
        continue;
      }
      const data = child.nodeValue ?? "";
      if (text && data !== "") text.nodeValue += data;
      if (text || data === "") removeParsed(child);
      else text = child;
    }
  }
}

// Runs `query` with the selector's text and turns a wasm parse error into the DOMException the
// page expects; a pseudo-element names no element, so it answers `none`.
function runParsedQuery<T>(selectorArg: unknown, none: T, query: (selector: string) => T): T {
  let selector: string;
  if (typeof selectorArg === "string") {
    selector = selectorArg;
  } else {
    try {
      selector = String(selectorArg);
    } catch {
      throw new DOMException(
        "Failed to execute 'querySelector' on parsed document: selector argument is not a valid string",
        "SyntaxError",
      );
    }
  }
  if (selectorHasPseudoElement(selector)) return none;
  try {
    return query(selector);
  } catch (err) {
    throw new DOMException(
      "Failed to execute 'querySelector' on parsed document: '" +
        selector +
        "' is not a valid selector. " +
        (err && (err as Error).message ? (err as Error).message : String(err)),
      "SyntaxError",
    );
  }
}

// Turns the wrapper of a page node into that of its copy in a parsed document. What goes by the
// object stays with it: its listeners, and what the page has stored on it.
function takeWrapper(
  wrapper: NodeBase,
  source: ParsedSource,
  id: number,
  ownerDoc: ParsedOwnerDocumentValue,
): void {
  const { nodeType, nodeName } = wrapper;
  const isFragment = nodeType === DOCUMENT_FRAGMENT_NODE;
  const names = isFragment
    ? { nodeType, nodeName, parentNode: null }
    : namesOf(source.handle, id, ownerDoc);
  const prototype =
    "localName" in names
      ? movedPrototype(wrapper, classOf(names), names)
      : ParsedFragment.prototype;
  const element = wrapper as Element;
  const attrs = attrInstances.get(element);
  if (attrs) {
    for (const [key, attribute] of Array.from(attrs)) {
      Object.setPrototypeOf(attribute, ParsedAttr.prototype);
      if (key !== attribute._name) {
        attrs.delete(key);
        attrs.set(attribute._name, attribute);
      }
    }
    if (attrs.size === 0) attrInstances.delete(element);
  }
  Object.setPrototypeOf(wrapper, prototype);
  // Defined and not assigned, because a CDATA section of the page has its nodeType as a property
  // that is read-only.
  const fields = { ...names, _id: id, ownerDocument: ownerDoc };
  Object.defineProperties(wrapper, Object.getOwnPropertyDescriptors(fields));
  const behind = formBehindProxy(wrapper);
  for (const node of [wrapper, behind]) registerParsedSource(node, source);
  if (customShapes.has(behind)) (source.custom ??= new Set()).add(wrapper);
  const taken: object = wrapper;
  source.wrappers.set(id, taken as ParsedElement);
}

// Moves a page node that has no parent, with its subtree, and frees its nodes in the page. A shadow
// tree cannot come along, so a subtree with one is only copied.
function takeFromPage(
  source: ParsedSource,
  node: NodeBase,
  ownerDoc: ParsedOwnerDocumentValue,
): number | undefined {
  const isCopied = dom.shadowRootsIn(node._id).length > 0;
  if (ownerDoc && !isCopied) queueAdopted(node, node.ownerDocument, ownerDoc);
  const copied = copyNodeAcross(dom, node._id, source.handle);
  if (!copied || isCopied) return copied?.[0][1];
  // The page has the content that a script has read of a template in a tree of its own, apart from
  // the node.
  const contents = copied.filter(([pageId]) => templateOfContent.has(pageId));
  const roots = [copied[0], ...contents];
  for (const [pageId, id] of copied) {
    const adopted = liveAdoptedWrapper(pageId);
    if (adopted) rebindWrapper(adopted, pageSource(), pageId, source, id, ownerDoc);
    const wrapper = releaseWrapper(pageId);
    if (wrapper) takeWrapper(wrapper, source, id, ownerDoc);
  }
  for (const [pageId] of roots) dropUnwrappedSubtree(pageId);
  return copied[0][1];
}

// Moves `child` out of its tree into `source` and returns its id there. A page node leaves the page
// like any that is removed, and then changes its document.
function moveIntoParsed(
  source: ParsedSource,
  child: AdoptableNode,
  ownerDoc: ParsedOwnerDocumentValue,
): number {
  if (typeof child._id !== "number" || child._id < 0) {
    throw notSupported("appendChild: unsupported child shape");
  }
  const isParserWrapper = parsedHandle(child) !== undefined;
  if (nodeHandle(child) === dom) {
    // SAFETY: a page node's wrapper is a NodeBase, or a parser wrapper that adoption moved there;
    // removeChild reads only the members the two share.
    const node = child as NodeBase;
    const parent = isParserWrapper ? nodeFor(dom.parentId(node._id)) : node.parentNode;
    parent?.removeChild(node);
  }
  if (isParserWrapper) {
    adoptIntoDom(source, child, ownerDoc);
    if (parsedSource(child) === source) return child._id;
  } else {
    // SAFETY: a wrapper without a parsed handle is one of the page.
    // The check above left out what has no id there.
    const id = takeFromPage(source, child as NodeBase, ownerDoc);
    if (id !== undefined) return id;
  }
  throw notSupported("appendChild: this node cannot move between documents");
}

// SAFETY: a parsed node has the members that read a tree. The shared algorithms are typed for the
// interface and read nothing else.
const asNode = (value: object): Idl.Node => value as Idl.Node;

// Where a node is in its handle, and the document that the wrappers of its nodes name. The
// wrapper of a document has no id of its own.
interface TreePlace {
  source: ParsedSource;
  id: number;
  ownerDoc: ParsedOwnerDocumentValue;
}

function placeOf(node: ParsedTreeNode): TreePlace {
  const source = requireParsedSource(node);
  if (node instanceof ParsedDocument) {
    return { source, id: source.handle.documentNodeId(), ownerDoc: node };
  }
  return { source, id: node._id, ownerDoc: node.ownerDocument };
}

// The place of a node whose tree is about to change. A parser wrapper that adoption left in the
// page would change the page without telling it.
function changeablePlaceOf(node: ParsedTreeNode): TreePlace {
  const place = placeOf(node);
  if (place.source.handle === dom) throw notSupported("a change of a parser wrapper in the page");
  return place;
}

// The core lists the content of a template that the parser made as if it were its children. Their
// parent tells them apart.
function childIdsOf(node: ParsedTreeNode): number[] {
  const { source, id } = placeOf(node);
  const { handle } = source;
  const ids = Array.from<number>(handle.childIds(id));
  if (ids.length === 0 || Reflect.get(node, "localName") !== "template") return ids;
  return handle.parentId(ids[0]) === id ? ids : [];
}

function nodeAt(node: ParsedTreeNode, id: number | undefined): ParsedElement | null {
  if (id === undefined || id < 0) return null;
  const { source, ownerDoc } = placeOf(node);
  return parsedNodeFor(source, id, ownerDoc);
}

function childNodesOf(node: ParsedTreeNode): ParsedElement[] {
  const { source, ownerDoc } = placeOf(node);
  return childIdsOf(node).map((id) => parsedNodeFor(source, id, ownerDoc));
}

const childElementsOf = (node: ParsedTreeNode): ParsedElement[] =>
  childNodesOf(node).filter((child) => child.nodeType === ELEMENT_NODE);

function parentOf(node: ParsedTreeNode): ParsedTreeNode | null {
  const parent: unknown = node.parentNode;
  return parent instanceof ParsedTreeNode ? parent : null;
}

// SAFETY: the page's lists read an item through members that a parsed node has too.
// Their types name the page's classes only.
const asElements = (nodes: object): Element[] => nodes as Element[];
const asNodes = (nodes: object): NodeBase[] => nodes as NodeBase[];

type ParsedList = ArrayLike<ParsedElement> & Iterable<ParsedElement>;
interface ParsedCollection extends ParsedList {
  item(index: number): ParsedElement | null;
}
// SAFETY: the callers fill the list with parsed nodes, and both kinds of list have item() and an
// iterator.
const asParsed = (list: object): ParsedCollection => list as ParsedCollection;

// What a live list of a node holds. A script can keep one of a node that has moved into the page,
// where the member that gave it is the page's and finds the page's nodes.
const listed = (
  node: ParsedTreeNode,
  read: () => ParsedElement[],
  member: () => ParsedCollection,
): object => (hasParsedHandle(node) ? read() : Array.from(member()));

// A list that only the tree decides, so that a loop over it can write attributes and does not have
// the document searched again for each.
const liveElements = (...list: Parameters<typeof listed>): ParsedCollection =>
  asParsed(makeTreeCollection(() => asElements(listed(...list))));

// A list of the nodes there are now. Array methods that NodeList lacks are gone from it, and its
// item() reads the list through the registry.
function parsedList(nodes: ParsedElement[]): ReadonlyArray<ParsedElement> {
  const list: unknown = nodes;
  nodeListSources.set(nodes, { items: () => list as NodeBase[] });
  Object.setPrototypeOf(nodes, NodeListCls.prototype);
  return Object.freeze(nodes);
}

function queryAll(node: ParsedTreeNode, selector: string): ParsedElement[] {
  const { source, id, ownerDoc } = placeOf(node);
  const { handle } = source;
  const isDocument = node.nodeType === DOCUMENT_NODE;
  const ids = isDocument
    ? handle.querySelectorAll(selector)
    : handle.querySelectorAllInSubtree(id, selector);
  return Array.from<number, ParsedElement>(ids, (found) => parsedNodeFor(source, found, ownerDoc));
}

function queryFirst(node: ParsedTreeNode, selector: string): number {
  const { source, id } = placeOf(node);
  const { handle } = source;
  if (node.nodeType === DOCUMENT_NODE) return handle.querySelector(selector);
  return handle.querySelectorInSubtree(id, selector);
}

// HTML elements of an HTML document have lowercase names, however a page writes them.
// Everything else in it, and XML, keeps its case.
function foldName(element: ParsedElement, name: string): string {
  const doc: unknown = element.ownerDocument;
  const isHtml = isParsedObject(doc) && doc.contentType === "text/html";
  return isHtml && element.namespaceURI === HTML_NS ? asciiLowercase(name) : name;
}

// A selector that finds at least the elements with a local name. A name that a selector would have
// to escape is rare enough to look at every element.
const selectorForName = (local: string): string =>
  /^[a-zA-Z][a-zA-Z0-9-]*$/.test(local) ? local : "*";

function createParsedText(owner: ParsedTreeNode, text: string): ParsedElement {
  const { source, ownerDoc } = changeablePlaceOf(owner);
  return parsedNodeFor(source, source.handle.createTextNode(text), ownerDoc);
}

function createParsedFragment(owner: ParsedTreeNode): ParsedFragment {
  const { source, ownerDoc } = changeablePlaceOf(owner);
  return new ParsedFragment(source, source.handle.createElement("kitesurf-fragment"), ownerDoc);
}

// The nodes and strings that a method such as append() takes, as one fragment. That takes the
// nodes out of their trees before the method looks for its place, as the standard has it.
function fragmentOf(owner: ParsedTreeNode, nodes: readonly unknown[]): ParsedFragment {
  const fragment = createParsedFragment(owner);
  for (const node of nodes) {
    const isNode = isParsedNamespaceNode(node);
    fragment.appendChild(isNode ? node : createParsedText(owner, String(node)));
  }
  return fragment;
}

function hierarchyError(op: string, reason: string): DOMException {
  return new DOMException(`${op}: ${reason}`, "HierarchyRequestError");
}

const nodesToInsert = (child: AdoptableNode & { nodeType: number }): AdoptableNode[] => {
  if (child.nodeType !== DOCUMENT_FRAGMENT_NODE) return [child];
  return Array.from(Reflect.get(child, "childNodes") as ArrayLike<AdoptableNode>);
};

function assertFitsDocument(
  doc: ParsedDocument,
  nodes: readonly AdoptableNode[],
  op: string,
  replaced?: object,
): void {
  const types = nodes.map((node) => Reflect.get(node, "nodeType"));
  if (types.includes(TEXT_NODE)) throw hierarchyError(op, "a document has no text");
  const root = doc.documentElement;
  const keepsRoot = root !== null && root !== replaced && !nodes.includes(root);
  const elements = types.filter((type) => type === ELEMENT_NODE).length + (keepsRoot ? 1 : 0);
  if (elements > 1) throw hierarchyError(op, "a document has only one element");
}

// The checks that come before any change, so that a call that fails leaves both trees alone.
// https://dom.spec.whatwg.org/#concept-node-ensure-pre-insertion-validity
function assertCanInsert(
  parent: ParsedTreeNode,
  child: unknown,
  reference: object | null | undefined,
  op: string,
  replaced?: object,
): asserts child is AdoptableNode & { nodeType: number } {
  assertCanHaveChildren(parent, op);
  if (!isParsedNamespaceNode(child)) throw new TypeError(`${op}: the argument is not a Node`);
  if (isInclusiveAncestor(asNode(child), asNode(parent))) {
    throw hierarchyError(op, "the new child contains the parent");
  }
  if (reference && Reflect.get(reference, "parentNode") !== parent) {
    throw new DOMException(`${op}: the reference is not a child of the parent`, "NotFoundError");
  }
  if (child.nodeType === DOCUMENT_NODE) throw hierarchyError(op, "a document has no parent");
  if (parent instanceof ParsedDocument) {
    assertFitsDocument(parent, nodesToInsert(child), op, replaced);
  }
}

// Iterators look for their next node from the one they are at. If that one leaves, they have to
// step off it first, or a sanitizer that removes as it goes would stop there.
function removeParsed(child: ParsedElement): void {
  const { source, id } = changeablePlaceOf(child);
  runIteratorPreRemove(asNode(child));
  queueParsedRemoval(source, id);
  source.handle.removeNode(id);
  noteParsedChange();
}

function placeParsed(
  parent: ParsedTreeNode,
  child: AdoptableNode & { nodeType: number },
  before: ParsedElement | null,
): void {
  const { source, id, ownerDoc } = changeablePlaceOf(parent);
  for (const node of nodesToInsert(child)) {
    const from = parsedSource(node);
    if (from && node.parentNode) {
      runIteratorPreRemove(asNode(node));
      queueParsedRemoval(from, Number(node._id));
    }
    const nodeId = moveIntoParsed(source, node, ownerDoc);
    source.handle.insertBeforeNode(id, nodeId, before ? before._id : 0);
    if (parsedHandle(node)) node.ownerDocument = ownerDoc;
    noteParsedChange();
    if (source.custom && parent.isConnected) queueParsedInsertion(source, nodeId);
  }
}

function insertParsed(
  parent: ParsedTreeNode,
  child: unknown,
  reference: object | null | undefined,
  op: string,
): void {
  assertCanInsert(parent, child, reference, op);
  // SAFETY: the check found the reference among the children of a parsed node.
  // All of those are parsed nodes.
  const before = (reference ?? null) as ParsedElement | null;
  placeParsed(parent, child, before && before === child ? before.nextSibling : before);
}

const escapeAttribute = (text: string): string =>
  text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/"/g, "&quot;");

// The namespace declarations in scope at an element, by attribute name.
// The closest one of each counts.
function declarationsAt(context: ParsedElement | null, handle: DomHandle): Map<string, string> {
  const declarations = new Map<string, string>();
  const declare = (name: string, uri: string) => {
    if (!declarations.has(name)) declarations.set(name, uri);
  };
  for (let node: unknown = context; node instanceof ParsedElement; node = node.parentNode) {
    for (const { name, value } of parsedAttrs(handle, node._id)) {
      if (name === "xmlns" || name.startsWith("xmlns:")) declare(name, value);
    }
    declare(node.prefix ? `xmlns:${node.prefix}` : "xmlns", node.namespaceURI ?? "");
  }
  return declarations;
}

// Copies the nodes of an XML fragment into the handle and returns their ids. A root element that
// declares what is in scope makes a document of the fragment.
function parseXmlFragment(
  handle: DomHandle,
  context: ParsedElement | null,
  markup: string,
): number[] {
  const declarations = Array.from(
    declarationsAt(context, handle),
    ([name, uri]) => ` ${name}="${escapeAttribute(uri)}"`,
  );
  const parsed = parseXml(`<x${declarations.join("")}>${markup}</x>`, parserBaseUrl());
  const { error } = parsed;
  const from = parsed.intoHandle();
  try {
    if (error !== undefined) throw new DOMException(`Not well-formed: ${error}`, "SyntaxError");
    weakSetInsert(parsedHandleExactNames, from);
    const [root] = from.childIds(from.documentNodeId());
    const ids = Array.from<number>(from.childIds(root));
    return ids.flatMap((id) => copyNodeAcross(from, id, handle)?.[0][1] ?? []);
  } finally {
    from.free();
  }
}

function parseHtmlFragment(
  handle: DomHandle,
  context: ParsedElement | null,
  markup: string,
): number[] {
  const namespace = context?.namespaceURI ?? HTML_NS;
  const name = context && context.localName !== "html" ? context.localName : "body";
  const isHtml = namespace === HTML_NS;
  const scratch = isHtml ? handle.createElement(name) : handle.createElementNS(namespace, name);
  const op = { kind: "setInnerHtml", node: scratch, html: markup, scriptingOff: true };
  handle.applyOps(JSON.stringify([op]));
  const ids = Array.from<number>(handle.childIds(scratch));
  for (const id of ids) handle.removeNode(id);
  handle.dropNode(scratch);
  return ids;
}

// Parses markup as the children of an element, or of a body without one.
// Its scripts stay inert, as those of the document do.
function parseMarkup(
  owner: ParsedTreeNode,
  context: ParsedElement | null,
  value: unknown,
): ParsedFragment {
  const markup = value === null ? "" : String(value);
  const fragment = createParsedFragment(owner);
  const { handle } = requireParsedSource(owner);
  const isXml = weakSetContains(parsedHandleExactNames, handle);
  const parse = isXml ? parseXmlFragment : parseHtmlFragment;
  for (const id of parse(handle, context, markup)) handle.appendChildNode(fragment._id, id);
  return fragment;
}

type ParsedTreeParent = ParsedOwnerDocumentValue | ParsedElement | ParsedFragment | ParsedNode;

// What a parsed document, its elements and its fragments have in common. The page's own members
// work on its one handle and record each change, and a parsed tree is no part of either.
abstract class ParsedTreeNode extends KsEventTarget {
  declare _id: number;
  declare nodeType: number;
  declare nodeName: string;
  declare ownerDocument: ParsedOwnerDocumentValue;
  abstract readonly parentNode: ParsedTreeParent | null;

  // The same list each time, as the page's nodes have it.
  // A sanitizer takes a second one for a sign of a shadowed member.
  get childNodes(): ParsedCollection {
    const known = nodeListCache.get(this)?.deref();
    if (known) return asParsed(known);
    const read = () => childNodesOf(this);
    const list = makeNodeList(() => asNodes(listed(this, read, () => this.childNodes)), this);
    nodeListCache.set(this, new WeakRef(list));
    return asParsed(list);
  }
  get children(): ParsedCollection {
    const known = childrenCache.get(this)?.deref();
    if (known) return asParsed(known);
    const read = () => childElementsOf(this);
    const list = makeTreeCollection(
      () => asElements(listed(this, read, () => this.children)),
      this,
    );
    childrenCache.set(this, new WeakRef(list));
    return asParsed(list);
  }
  get baseURI(): string {
    return this.ownerDocument?.baseURI ?? pageUrl;
  }
  get childElementCount(): number {
    return childElementsOf(this).length;
  }
  get firstChild(): ParsedElement | null {
    return nodeAt(this, childIdsOf(this)[0]);
  }
  get lastChild(): ParsedElement | null {
    return nodeAt(this, childIdsOf(this).at(-1));
  }
  get firstElementChild(): ParsedElement | null {
    return childElementsOf(this)[0] ?? null;
  }
  get lastElementChild(): ParsedElement | null {
    return childElementsOf(this).at(-1) ?? null;
  }
  hasChildNodes(): boolean {
    return childIdsOf(this).length > 0;
  }
  get isConnected(): boolean {
    return this.getRootNode().nodeType === DOCUMENT_NODE;
  }
  getRootNode(): ParsedTreeNode {
    let root: ParsedTreeNode = this;
    for (let next = parentOf(root); next; next = parentOf(root)) root = next;
    return root;
  }
  contains(other: Idl.Node | null): boolean {
    return other != null && isInclusiveAncestor(asNode(this), other);
  }
  compareDocumentPosition(other: Idl.Node): number {
    return compareDocumentPosition(asNode(this), other);
  }
  isSameNode(other: Idl.Node | null): boolean {
    return Object.is(this, other);
  }
  isEqualNode(other: Idl.Node | null): boolean {
    return isEqualNode(this, other);
  }
  lookupNamespaceURI(prefix: string | null): string | null {
    return lookupParsedNamespaceURI(this, prefix);
  }
  normalize(): void {
    normalizeParsedSubtree(this);
  }
  // A document has none, and setting it does nothing.
  // https://dom.spec.whatwg.org/#dom-node-textcontent
  get textContent(): string | null {
    if (this.nodeType === DOCUMENT_NODE) return null;
    return requireParsedHandle(this).textContent(this._id);
  }
  set textContent(value: unknown) {
    if (this.nodeType === DOCUMENT_NODE) return;
    const text = value === null ? "" : String(value);
    this.replaceChildren(...(text === "" ? [] : [text]));
  }

  querySelector(selector: unknown): ParsedElement | null {
    if (arguments.length === 0) {
      throw new TypeError("querySelector: 1 argument required");
    }
    return nodeAt(
      this,
      runParsedQuery(selector, -1, (text) => queryFirst(this, text)),
    );
  }
  querySelectorAll(selector: unknown): ReadonlyArray<ParsedElement> {
    if (arguments.length === 0) {
      throw new TypeError("querySelectorAll: 1 argument required");
    }
    return parsedList(
      runParsedQuery<ParsedElement[]>(selector, [], (text) => queryAll(this, text)),
    );
  }
  // The name counts with its prefix, which no selector can say, so the selector only narrows. The
  // HTML parser makes the prefix part of the local name.
  getElementsByTagName(name: unknown): ParsedCollection {
    const qualified = String(name);
    const member = () => this.getElementsByTagName(qualified);
    if (qualified === "*") return liveElements(this, () => queryAll(this, "*"), member);
    const isXml = weakSetContains(parsedHandleExactNames, requireParsedHandle(this));
    const local = isXml ? qualified.slice(qualified.indexOf(":") + 1) : qualified;
    const isNamed = (element: ParsedElement): boolean => {
      const { prefix, localName } = element;
      const own = prefix ? `${prefix}:${localName}` : localName;
      return own === foldName(element, qualified);
    };
    const read = () => queryAll(this, selectorForName(local)).filter(isNamed);
    return liveElements(this, read, member);
  }
  getElementsByTagNameNS(namespace: unknown, name: unknown): ParsedCollection {
    const uri = namespace == null || namespace === "" ? null : String(namespace);
    const local = String(name);
    const isNamed = ({ namespaceURI, localName }: ParsedElement): boolean =>
      (uri === "*" || namespaceURI === uri) && (local === "*" || localName === local);
    const read = () => queryAll(this, localNameSelector(uri, local)).filter(isNamed);
    return liveElements(this, read, () => this.getElementsByTagNameNS(uri, local));
  }
  getElementsByClassName(names: unknown): ParsedCollection {
    const classes = String(names)
      .split(/[\t\n\f\r ]+/)
      .filter(Boolean);
    const selector = classes.map((name) => `.${cssEscape(name)}`).join("");
    const read = () => (selector === "" ? [] : queryAll(this, selector));
    const member = () => this.getElementsByClassName(names);
    return asParsed(makeClassCollection(() => asElements(listed(this, read, member))));
  }

  appendChild<T extends AdoptableNode | null | undefined>(child: T): T {
    insertParsed(this, child, null, "appendChild");
    return child;
  }
  insertBefore<T extends AdoptableNode | null | undefined>(child: T, reference: object | null): T {
    insertParsed(this, child, reference, "insertBefore");
    return child;
  }
  removeChild<T extends object>(child: T): T {
    if (!isParsedNamespaceNode(child)) throw new TypeError("removeChild: argument is not a Node");
    const parent: object | null = child instanceof ParsedElement ? child.parentNode : null;
    if (!(child instanceof ParsedElement) || parent !== this) {
      throw new DOMException("removeChild: child is not a child of parent", "NotFoundError");
    }
    removeParsed(child);
    return child;
  }
  replaceChild<T extends object>(child: AdoptableNode, old: T): T {
    assertCanInsert(this, child, old, "replaceChild", old);
    if (!(old instanceof ParsedElement)) throw new TypeError("replaceChild: no Node to replace");
    const { nextSibling } = old;
    const next = nextSibling && nextSibling === child ? nextSibling.nextSibling : nextSibling;
    removeParsed(old);
    placeParsed(this, child, next);
    return old;
  }
  append(...nodes: unknown[]): void {
    this.appendChild(fragmentOf(this, nodes));
  }
  prepend(...nodes: unknown[]): void {
    const fragment = fragmentOf(this, nodes);
    insertParsed(this, fragment, this.firstChild, "prepend");
  }
  replaceChildren(...nodes: unknown[]): void {
    assertCanHaveChildren(this, "replaceChildren");
    for (const node of nodes) {
      if (isParsedNamespaceNode(node) && isInclusiveAncestor(asNode(node), asNode(this))) {
        throw hierarchyError("replaceChildren", "the new child contains the parent");
      }
    }
    const fragment = fragmentOf(this, nodes);
    for (const child of childNodesOf(this)) removeParsed(child);
    this.appendChild(fragment);
  }
}

// The page's Attr, but a new value goes to the parsed element. The page's own setter writes to the
// page's node with that id.
class ParsedAttr extends AttrCls {
  override get value(): string {
    return this._value;
  }
  override set value(value: unknown) {
    const text = value == null ? "" : String(value);
    setAttrText(this, text);
    const owner: unknown = this._ownerElement;
    if (owner instanceof ParsedElement) writeAttribute(owner, this, text);
    else this._ownerElement?.setAttribute(this._name, text);
  }
}

function setAttrText(attribute: AttrCls, text: string): void {
  Object.assign(attribute, { _value: text, _nodeValue: text, _textContent: text });
}

function makeParsedAttr(owner: ParsedElement, attribute: ParsedAttribute): AttrCls {
  const { name, localName, namespaceURI } = attribute;
  return Object.assign(Object.create(ParsedAttr.prototype), {
    _name: name,
    _localName: localName,
    _namespaceURI: namespaceURI,
    _prefix: namespaceURI !== null && name !== localName ? name.split(":")[0] : null,
    _ownerElement: owner,
  });
}

function parsedAttrFor(owner: ParsedElement, attribute: ParsedAttribute): AttrCls {
  let cache = attrInstances.get(owner);
  let node = cache?.get(attribute.name);
  if (!node) {
    node = makeParsedAttr(owner, attribute);
    if (!cache) {
      cache = new Map();
      attrInstances.set(owner, cache);
    }
    cache.set(attribute.name, node);
  }
  setAttrText(node, attribute.value);
  return node;
}

function writeAttribute(
  element: ParsedElement,
  { name, namespaceURI }: Pick<ParsedAttribute, "name" | "namespaceURI">,
  text: string,
): void {
  const { handle } = changeablePlaceOf(element).source;
  if (namespaceURI) handle.setAttributeNS(element._id, namespaceURI, name, text);
  else handle.setAttribute(element._id, name, text);
  const cached = attrInstances.get(element)?.get(name);
  const owner: unknown = cached?._ownerElement;
  if (cached && owner === element) setAttrText(cached, text);
  noteParsedChange(false, namespaceURI ? undefined : name);
}

// Takes the name as the element has it. One from XML can have capitals, which a removal by name
// folds in an HTML document.
function dropAttribute(element: ParsedElement, name: string): void {
  const cache = attrInstances.get(element);
  if (cache) {
    const attr = cache.get(name);
    if (attr) attr._ownerElement = null;
    cache.delete(name);
    if (cache.size === 0) attrInstances.delete(element);
  }
  changeablePlaceOf(element).source.handle.removeAttribute(element._id, name);
  noteParsedChange(false, name);
}

const readAttributes = (element: ParsedElement): ParsedAttribute[] =>
  element.nodeType === ELEMENT_NODE ? parsedAttrs(requireParsedHandle(element), element._id) : [];

const isNamedNS = (namespace: unknown, name: unknown) => (attribute: ParsedAttribute) =>
  attribute.localName === String(name) &&
  attribute.namespaceURI === (namespace == null || namespace === "" ? null : String(namespace));

const isCharacterData = (node: ParsedElement): boolean =>
  node.nodeType === TEXT_NODE || node.nodeType === COMMENT_NODE;

// The first sibling after a node that does not itself move.
// It still marks the place once the others are gone.
function nextOutside(node: ParsedElement, moving: readonly unknown[]): ParsedElement | null {
  let next = node.nextSibling;
  while (next && moving.includes(next)) next = next.nextSibling;
  return next;
}

// Where insertAdjacent*() puts something: the parent and the node after it.
// Without a parent, there is no such place outside the element.
function adjacentPlace(
  node: ParsedElement,
  position: unknown,
  op: string,
): [parent: ParsedTreeNode | null, before: ParsedElement | null] {
  switch (String(position).toLowerCase()) {
    case "beforebegin":
      return [parentOf(node), node];
    case "afterbegin":
      return [node, node.firstChild];
    case "beforeend":
      return [node, null];
    case "afterend":
      return [parentOf(node), node.nextSibling];
    default:
      throw new DOMException(`${op}: '${String(position)}' is not a position`, "SyntaxError");
  }
}

interface ParsedElement extends Pick<Element, "classList" | "dataset" | "style"> {
  readonly attributes: ArrayLike<AttrCls> & Iterable<AttrCls>;
}
class ParsedElement extends ParsedTreeNode {
  declare __ks_isParsedElement: true;
  declare tagName: string;
  declare localName: string;
  declare namespaceURI: string | null;
  declare prefix: string | null;
  constructor(
    source: ParsedSource,
    id: number,
    names: ParsedNames,
    ownerDoc?: ParsedOwnerDocumentValue,
  ) {
    super();
    registerParsedSource(this, source);
    this._id = id;
    Object.assign(this, names);
    this.ownerDocument = ownerDoc || null;
  }
  override get textContent(): string | null {
    return isCharacterData(this) ? this.nodeValue : super.textContent;
  }
  override set textContent(value: unknown) {
    if (isCharacterData(this)) this.nodeValue = value === null ? "" : String(value);
    else super.textContent = value;
  }
  get innerText(): string | undefined {
    if (this.namespaceURI === SVG_NS || this.namespaceURI === MATHML_NS) {
      return undefined;
    }
    try {
      const rendered: unknown = requireParsedHandle(this).innerTextRendered(this._id);
      if (typeof rendered === "string") return rendered;
    } catch {}
    return this.textContent ?? "";
  }
  get innerHTML(): string {
    return parsedInnerHTML(requireParsedHandle(this), this._id);
  }
  set innerHTML(value: unknown) {
    const fragment = parseMarkup(this, this, value);
    const contents = this.localName === "template" ? this.content : undefined;
    (contents ?? this).replaceChildren(fragment);
  }
  get outerHTML(): string {
    return parsedOuterHTML(requireParsedHandle(this), this._id);
  }
  // Without a parent there is no place for the new nodes, and the standard has that do nothing.
  // https://html.spec.whatwg.org/#dom-element-outerhtml
  set outerHTML(value: unknown) {
    const parent = parentOf(this);
    if (!parent) return;
    if (parent instanceof ParsedDocument) {
      throw new DOMException("outerHTML: the parent is a document", "NoModificationAllowedError");
    }
    const context = parent instanceof ParsedElement ? parent : null;
    parent.replaceChild(parseMarkup(this, context, value), this);
  }
  // The node that holds a template's content is a document in the core. Here it is a fragment, the
  // same one each time.
  get content(): ParsedFragment | undefined {
    if (this.localName !== "template" || this.namespaceURI !== HTML_NS) return undefined;
    const { source, id, ownerDoc } = changeablePlaceOf(this);
    const contents = source.handle.templateContents(id);
    if (contents === undefined) return undefined;
    // The first read can move the children there.
    // They are in a list of the template's children until then.
    if (!source.wrappers.has(contents)) noteParsedChange();
    return fragmentAt(source, contents, ownerDoc);
  }
  get nodeValue(): string | null {
    if (!isCharacterData(this)) return null;
    let info;
    try {
      info = requireParsedHandle(this).nodeInfo(this._id);
    } catch {
      return null;
    }
    return info ? info.nodeValue || "" : null;
  }
  set nodeValue(value) {
    if (!isCharacterData(this)) return;
    const { handle } = changeablePlaceOf(this).source;
    const text = String(value ?? "");
    const updated =
      this.nodeType === COMMENT_NODE
        ? handle.setCommentData(this._id, text)
        : handle.setNodeText(this._id, text);
    if (!updated) {
      throw new Error("CharacterData.nodeValue: stale parsed node");
    }
  }
  // Character data has it, and an element reads undefined.
  // The one wrapper class stands for every kind of parsed node.
  get data(): string | undefined {
    return this.nodeValue ?? undefined;
  }
  set data(value: string | undefined) {
    this.nodeValue = value ?? null;
  }
  _attrCount(): number {
    return readAttributes(this).length;
  }
  _attrAt(index: number): AttrCls | null {
    const list = readAttributes(this);
    return index >= 0 && index < list.length ? parsedAttrFor(this, list[index]) : null;
  }
  _attrByName(name: string): AttrCls | null {
    const attribute = readAttributes(this).find((a) => a.name === name);
    return attribute ? parsedAttrFor(this, attribute) : null;
  }
  _attrByNS(ns: string | null, localName: string): AttrCls | null {
    const attribute = readAttributes(this).find(isNamedNS(ns, localName));
    return attribute ? parsedAttrFor(this, attribute) : null;
  }
  _hasExposedAttr(name: string): boolean {
    return readAttributes(this).some((a) => a.name === name);
  }
  _attrExposedNames(): string[] {
    return readAttributes(this).map((a) => a.name);
  }
  _attrSnapshot(): AttrCls[] {
    return readAttributes(this).map((attribute) => parsedAttrFor(this, attribute));
  }
  getAttributeNode(name: unknown): AttrCls | null {
    return this._attrByName(foldName(this, String(name)));
  }
  getAttributeNodeNS(namespace: unknown, name: unknown): AttrCls | null {
    const ns = namespace == null || namespace === "" ? null : String(namespace);
    return this._attrByNS(ns, String(name));
  }
  getAttribute(name: unknown): string | null {
    const key = foldName(this, String(name));
    return readAttributes(this).find((attribute) => attribute.name === key)?.value ?? null;
  }
  getAttributeNS(namespace: unknown, name: unknown): string | null {
    return readAttributes(this).find(isNamedNS(namespace, name))?.value ?? null;
  }
  hasAttribute(name: unknown): boolean {
    return this.getAttribute(name) !== null;
  }
  hasAttributeNS(namespace: unknown, name: unknown): boolean {
    return this.getAttributeNS(namespace, name) !== null;
  }
  hasAttributes(): boolean {
    return readAttributes(this).length > 0;
  }
  getAttributeNames(): string[] {
    return readAttributes(this).map((attribute) => attribute.name);
  }
  get id(): string {
    return this.getAttribute("id") || "";
  }
  set id(v) {
    this.setAttribute("id", String(v));
  }
  get className(): string {
    return this.getAttribute("class") || "";
  }
  set className(v) {
    this.setAttribute("class", String(v));
  }
  get parentNode(): ParsedTreeParent | null {
    const { source, id, ownerDoc } = placeOf(this);
    const { handle } = source;
    const parentId = handle.parentId(id);
    if (parentId < 0) return null;
    const fragment = source.wrappers.get(parentId);
    if (fragment instanceof ParsedFragment) return fragment;
    if (handle.nodeInfo(parentId)?.nodeType !== DOCUMENT_NODE) {
      return parsedNodeFor(source, parentId, ownerDoc);
    }
    const isContent = parentId !== handle.documentNodeId();
    return isContent ? fragmentAt(source, parentId, ownerDoc) : ownerDoc;
  }
  get parentElement(): ParsedElement | null {
    const parent = this.parentNode;
    return parent instanceof ParsedElement ? parent : null;
  }
  get nextSibling(): ParsedElement | null {
    return nodeAt(this, requireParsedHandle(this).adjacentSiblingId(this._id, true));
  }
  get previousSibling(): ParsedElement | null {
    return nodeAt(this, requireParsedHandle(this).adjacentSiblingId(this._id, false));
  }
  get nextElementSibling(): ParsedElement | null {
    return nodeAt(this, requireParsedHandle(this).adjacentElementSiblingId(this._id, true));
  }
  get previousElementSibling(): ParsedElement | null {
    return nodeAt(this, requireParsedHandle(this).adjacentElementSiblingId(this._id, false));
  }
  matches(selector: unknown): boolean {
    if (arguments.length === 0) throw new TypeError("matches: 1 argument required");
    const handle = requireParsedHandle(this);
    return runParsedQuery(selector, false, (text) => handle.matchesInSubtree(this._id, text));
  }
  webkitMatchesSelector(selector: unknown): boolean {
    return this.matches(selector);
  }
  closest(selector: unknown): ParsedElement | null {
    if (arguments.length === 0) throw new TypeError("closest: 1 argument required");
    const handle = requireParsedHandle(this);
    return nodeAt(
      this,
      runParsedQuery(selector, -1, (text) => handle.closestInTree(this._id, text)),
    );
  }

  remove(): void {
    if (parentOf(this)) removeParsed(this);
  }
  before(...nodes: unknown[]): void {
    const parent = parentOf(this);
    if (!parent) return;
    let previous = this.previousSibling;
    while (previous && nodes.includes(previous)) previous = previous.previousSibling;
    const fragment = fragmentOf(this, nodes);
    insertParsed(parent, fragment, previous ? previous.nextSibling : parent.firstChild, "before");
  }
  after(...nodes: unknown[]): void {
    const parent = parentOf(this);
    const next = nextOutside(this, nodes);
    if (parent) insertParsed(parent, fragmentOf(this, nodes), next, "after");
  }
  replaceWith(...nodes: unknown[]): void {
    const parent = parentOf(this);
    if (!parent) return;
    const next = nextOutside(this, nodes);
    const fragment = fragmentOf(this, nodes);
    // The node can be one of those that replace it.
    // It is in the fragment then, and only its place is left.
    if (this.parentNode === parent) parent.replaceChild(fragment, this);
    else insertParsed(parent, fragment, next, "replaceWith");
  }
  insertAdjacentElement<T extends object>(position: unknown, element: T): T | null {
    if (Reflect.get(element, "nodeType") !== ELEMENT_NODE) {
      throw new TypeError("insertAdjacentElement: the argument is not an Element");
    }
    const [parent, before] = adjacentPlace(this, position, "insertAdjacentElement");
    if (!parent) return null;
    insertParsed(parent, element, before, "insertAdjacentElement");
    return element;
  }
  insertAdjacentText(position: unknown, data: unknown): void {
    const [parent, before] = adjacentPlace(this, position, "insertAdjacentText");
    const text = createParsedText(this, String(data));
    if (parent) insertParsed(parent, text, before, "insertAdjacentText");
  }
  // The place decides what the markup parses into, so a cell beside a cell stays a cell.
  // https://html.spec.whatwg.org/#dom-element-insertadjacenthtml
  insertAdjacentHTML(position: unknown, markup: unknown): void {
    const [parent, before] = adjacentPlace(this, position, "insertAdjacentHTML");
    if (!parent || parent instanceof ParsedDocument) {
      const reason = "insertAdjacentHTML: there is no parent element";
      throw new DOMException(reason, "NoModificationAllowedError");
    }
    const context = parent instanceof ParsedElement ? parent : null;
    const fragment = parseMarkup(this, context, String(markup));
    insertParsed(parent, fragment, before, "insertAdjacentHTML");
  }
  setAttribute(name: unknown, value: unknown): void {
    const key = foldName(this, String(name));
    validateAttrName(key);
    writeAttribute(this, { name: key, namespaceURI: null }, String(value));
  }
  setAttributeNS(namespace: unknown, name: unknown, value: unknown): void {
    const uri = namespace == null || namespace === "" ? null : String(namespace);
    const qualified = String(name);
    validateAndExtract(uri, qualified);
    writeAttribute(this, { name: qualified, namespaceURI: uri }, String(value));
  }
  // Takes an attribute of either kind of document, as readers do that rename an element.
  // The element gets a copy.
  setAttributeNode(attribute: ParsedAttribute): AttrCls | null {
    const { name, value, namespaceURI } = attribute;
    const old = this.getAttributeNode(name);
    if (namespaceURI) this.setAttributeNS(namespaceURI, name, value);
    else this.setAttribute(name, value);
    return old;
  }
  removeAttributeNode<T extends object>(attribute: T): T {
    if (Reflect.get(attribute, "_ownerElement") !== this) {
      throw new DOMException("removeAttributeNode: not an attribute of this", "NotFoundError");
    }
    dropAttribute(this, String(Reflect.get(attribute, "_name")));
    Reflect.set(attribute, "_ownerElement", null);
    return attribute;
  }
  removeAttribute(name: unknown): void {
    dropAttribute(this, foldName(this, String(name)));
  }
  removeAttributeNS(namespace: unknown, name: unknown): void {
    const attribute = readAttributes(this).find(isNamedNS(namespace, name));
    if (attribute) dropAttribute(this, attribute.name);
  }
  toggleAttribute(name: unknown, force?: boolean): boolean {
    const isThere = this.hasAttribute(name);
    const isWanted = force === undefined ? !isThere : Boolean(force);
    if (isWanted && !isThere) this.setAttribute(name, "");
    if (!isWanted && isThere) this.removeAttribute(name);
    return isWanted;
  }
  cloneNode(deep?: boolean): ParsedElement {
    const { source, id, ownerDoc } = changeablePlaceOf(this);
    const { handle } = source;
    const copyId = handle.deepCloneNode(id);
    if (!deep) for (const child of handle.childIds(copyId)) handle.dropNode(child);
    const copy = parsedNodeFor(source, copyId, ownerDoc);
    copyControls(this, copy, Boolean(deep));
    return copy;
  }
}

function controlsIn(node: object, deep: boolean): object[] {
  const query: unknown = deep ? Reflect.get(node, "querySelectorAll") : undefined;
  if (typeof query !== "function") return [node];
  const found: ArrayLike<object> = Reflect.apply(query, node, ["input,textarea"]);
  return [node, ...Array.from(found)];
}

// What was typed or checked in a control is in none of its attributes, so a copy of the tree has to
// get it apart from them.
function copyControls(from: object, copy: ParsedElement, deep: boolean): void {
  if (copy.nodeType !== ELEMENT_NODE) return;
  const copies = controlsIn(copy, deep);
  for (const [index, control] of controlsIn(from, deep).entries()) {
    if (copies[index]) copyControlState(control, copies[index]);
  }
}

// The page's own accessors need no more of an element than its attribute methods. What they return
// belongs to the wrapper, so it keeps working when the node moves into the page.
for (const name of ["attributes", "classList", "dataset", "style"] as const) {
  shareMember(Element.prototype, name, ParsedElement.prototype);
}

class ParsedFragment extends ParsedTreeNode {
  declare parentNode: null;
  constructor(source: ParsedSource, id: number, ownerDoc: ParsedOwnerDocumentValue) {
    super();
    registerParsedSource(this, source);
    this._id = id;
    this.nodeType = DOCUMENT_FRAGMENT_NODE;
    this.nodeName = "#document-fragment";
    this.ownerDocument = ownerDoc || null;
    this.parentNode = null;
    // Its children find it here as their parent.
    // To the core it is an element or a document, which would get another wrapper.
    source.wrappers.set(id, this);
  }
  getElementById(id: unknown): ParsedElement | null {
    const key = String(id);
    return key === "" ? null : this.querySelector(`[id=${cssString(key)}]`);
  }
  cloneNode(deep?: boolean): ParsedFragment {
    const { source, id } = changeablePlaceOf(this);
    const { handle } = source;
    const copy = createParsedFragment(this);
    for (const child of deep ? handle.childIds(id) : []) {
      handle.appendChildNode(copy._id, handle.deepCloneNode(child));
    }
    return copy;
  }
}

function fragmentAt(
  source: ParsedSource,
  id: number,
  ownerDoc: ParsedOwnerDocumentValue,
): ParsedFragment {
  const known = source.wrappers.get(id);
  return known instanceof ParsedFragment ? known : new ParsedFragment(source, id, ownerDoc);
}

Object.assign(ParsedFragment.prototype, {
  ELEMENT_NODE: 1,
  ATTRIBUTE_NODE: 2,
  TEXT_NODE: 3,
  CDATA_SECTION_NODE: 4,
  ENTITY_REFERENCE_NODE: 5,
  ENTITY_NODE: 6,
  PROCESSING_INSTRUCTION_NODE: 7,
  COMMENT_NODE: 8,
  DOCUMENT_NODE: 9,
  DOCUMENT_TYPE_NODE: 10,
  DOCUMENT_FRAGMENT_NODE: 11,
  NOTATION_NODE: 12,
});

Object.assign(ParsedElement.prototype, {
  ELEMENT_NODE: 1,
  ATTRIBUTE_NODE: 2,
  TEXT_NODE: 3,
  CDATA_SECTION_NODE: 4,
  ENTITY_REFERENCE_NODE: 5,
  ENTITY_NODE: 6,
  PROCESSING_INSTRUCTION_NODE: 7,
  COMMENT_NODE: 8,
  DOCUMENT_NODE: 9,
  DOCUMENT_TYPE_NODE: 10,
  DOCUMENT_FRAGMENT_NODE: 11,
  NOTATION_NODE: 12,
});
shareMember(Element.prototype, "focus", ParsedElement.prototype);
shareMember(Element.prototype, "blur", ParsedElement.prototype);

// Parsed documents own separate wasm handles; release one when nothing can reach the document or
// a wrapper of its nodes any more.
const domHandleFinalizer =
  typeof FinalizationRegistry !== "undefined"
    ? new FinalizationRegistry((heldHandle: DomHandle) => {
        try {
          heldHandle.free();
        } catch {}
      })
    : null;

interface DoctypeInfo {
  name: string;
  publicId: string;
  systemId: string;
}

// The source's leading `<!DOCTYPE name [PUBLIC "p" ["s"] | SYSTEM "s"]>`,
// or null when it has none. Approximates the tokenizer's doctype state:
// enough to answer document.doctype, not to validate it.
function leadingDoctype(source: string, html: boolean): DoctypeInfo | null {
  const m = /^<!doctype(?:\s+([^\s>]+))?([^>]*)>/i.exec(source);
  if (!m) return null;
  const rest = m[2] ?? "";
  const quoted = (s: string) => /^\s*("([^"]*)"|'([^']*)')/.exec(s);
  let publicId = "";
  let systemId = "";
  const kw = /^\s*(public|system)/i.exec(rest);
  if (kw) {
    let after = rest.slice(kw[0].length);
    const first = quoted(after);
    if (first) {
      const value = first[2] ?? first[3] ?? "";
      after = after.slice(first[0].length);
      if ((kw[1] ?? "").toLowerCase() === "public") {
        publicId = value;
        const second = quoted(after);
        if (second) systemId = second[2] ?? second[3] ?? "";
      } else {
        systemId = value;
      }
    }
  }
  const name = m[1] ?? "";
  return { name: html ? name.toLowerCase() : name, publicId, systemId };
}

// XML qualified-name matcher: browser-permissive, NOT strict XML 1.0
// 5e. Rejects digits / "-" / "." / "<" / ">" / control as NameStart,
// rejects ">" anywhere; accepts any non-ASCII ≥ \u00C0 (broader than
// the spec, matches Chrome/Firefox).

function baseUrlOf(doc: ParsedDocument): string {
  const href = nodeAt(doc, queryFirst(doc, "base[href]"))?.getAttribute("href");
  return href ? (usableBaseURL(href, doc._baseUrl) ?? doc._baseUrl) : doc._baseUrl;
}

class ParsedDocument extends ParsedTreeNode {
  declare _baseUrl: string;
  declare _base: { epoch: number; url: string } | undefined;
  declare _contentType: string;
  declare _characterSet: string;
  declare _compatMode: string;
  declare _referrer: string | undefined;
  declare _doctypeInfo: DoctypeInfo | null | undefined;
  declare _doctypeNode: DocumentTypeNode | undefined;
  declare _implementation: DOMImplementationCls | undefined;
  declare _mutable: boolean;
  declare _isXml: boolean;
  declare ownerDocument: null;
  declare defaultView: null;
  declare parentNode: null;
  declare parentElement: null;
  constructor(handle: DomHandle, baseUrl: string, contentType?: string, compatMode?: string) {
    super();
    const source: ParsedSource = { handle, wrappers: new Map() };
    registerParsedSource(this, source);
    // The registry holds the handle, so its target must be what every wrapper of the document
    // holds: a script can keep one node after it lets the document go.
    if (domHandleFinalizer) registerFinalizationHeld(domHandleFinalizer, source, handle);
    this._baseUrl = baseUrl;
    this._contentType = contentType || "text/html";
    this._characterSet = "UTF-8";
    this._compatMode = compatMode || "CSS1Compat";
    this._mutable = true;
    this._isXml = !!(contentType && contentType !== "text/html");
    this.nodeType = DOCUMENT_NODE;
    this.nodeName = "#document";
    this.ownerDocument = null;
    this.defaultView = null;
    this.parentNode = null;
    this.parentElement = null;
  }
  get URL(): string {
    return this._baseUrl;
  }
  get documentURI(): string {
    return this._baseUrl;
  }
  // Each URL that an element reflects asks for this.
  // The core knows when the first <base> can be another one.
  override get baseURI(): string {
    const { handle } = requireParsedSource(this);
    const epoch = handle.baseEpoch();
    const isKnown = epoch >= 0 && this._base?.epoch === epoch;
    if (!isKnown || !this._base) this._base = { epoch, url: baseUrlOf(this) };
    return this._base.url;
  }
  get contentType(): string {
    return this._contentType;
  }
  get compatMode(): string {
    return this._compatMode;
  }
  get location(): null {
    return null;
  }
  get characterSet(): string {
    return this._characterSet;
  }
  get charset(): string {
    return this._characterSet;
  }
  get inputEncoding(): string {
    return this._characterSet;
  }
  get readyState(): "complete" {
    return "complete";
  }
  evaluate(
    expression: string,
    contextNode: Idl.Node,
    resolver: XPathResolver = null,
    type = 0,
    result: Idl.XPathResult | null = null,
  ): ReturnType<typeof evaluateXPath> {
    return evaluateXPath(expression, contextNode, resolver, type, result);
  }
  createExpression(
    expression: string,
    resolver: XPathResolver = null,
  ): ReturnType<typeof createExpression> {
    return createExpression(expression, resolver);
  }
  createNSResolver<T extends Idl.Node>(nodeResolver: T): T {
    return nodeResolver;
  }
  // "" for a DOMParser document, which no request produced. The
  // page-script iframe installers stamp `_referrer` on frame documents.
  get referrer(): string {
    return this._referrer ?? "";
  }
  // Blitz drops the doctype node during parse, so it is rebuilt from the
  // source's leading `<!DOCTYPE>` and is absent from childNodes.
  get doctype(): DocumentTypeNode | null {
    const info = this._doctypeInfo;
    if (!info) return null;
    if (!this._doctypeNode) {
      this._doctypeNode = this.implementation.createDocumentType(
        info.name,
        info.publicId,
        info.systemId,
      );
    }
    return this._doctypeNode;
  }
  // Blitz drops the doctype node during parse; the engine passes an XML child's
  // doctype back so isEqualNode compares the same DocumentType. page-script sends
  // the identifiers, so store them as the document's leading doctype.
  __ksSetDoctype(info: DoctypeInfo | string | null): void {
    if (info !== null && typeof info === "object" && !this._isXml) {
      info = { ...info, name: info.name.toLowerCase() };
    }
    this._doctypeInfo = typeof info === "string" ? leadingDoctype(info.trim(), !this._isXml) : info;
    this._doctypeNode = undefined;
  }
  // Parsed sheets are a snapshot of inline text; later edits are not reflected.
  get styleSheets(): Array<InstanceType<typeof CSSStyleSheetCtor>> {
    const list: Array<InstanceType<typeof CSSStyleSheetCtor>> = [];
    try {
      const source = requireParsedSource(this);
      const { handle } = source;
      const ids = Array.from<number>(
        handle.querySelectorAllInSubtree(handle.documentNodeId(), "style, link[rel='stylesheet']"),
      );
      for (const id of ids) {
        const sheet = new CSSStyleSheetCtor();
        // Read the <style> text content and parse it into rules.
        let text = "";
        try {
          text = handle.textContent(id) || "";
        } catch {}
        if (text) sheet.replaceSync(text);
        try {
          styleSheetFields(sheet).ownerNode = parsedNodeFor(source, id, this);
        } catch {}
        list.push(sheet);
      }
    } catch {}
    Object.defineProperty(list, "item", {
      value: (i: number): InstanceType<typeof CSSStyleSheetCtor> | null => list[i] || null,
      enumerable: false,
      configurable: true,
      writable: true,
    });
    return list;
  }
  get title(): string {
    try {
      return requireParsedHandle(this).title();
    } catch {
      return "";
    }
  }
  get documentElement(): ParsedElement | null {
    return this.firstElementChild;
  }
  override lookupNamespaceURI(prefix: string | null): string | null {
    const root = this.documentElement;
    return root ? root.lookupNamespaceURI(prefix) : null;
  }
  get body(): ParsedElement | null {
    return queryAll(this, "body")[0] ?? null;
  }
  get head(): ParsedElement | null {
    return queryAll(this, "head")[0] ?? null;
  }
  getElementById(id: unknown): ParsedElement | null {
    const key = String(id);
    return key === "" ? null : nodeAt(this, requireParsedHandle(this).getElementById(key));
  }
  createElement(tagName: unknown): ParsedElement {
    if (!this._mutable) {
      throw notSupported("Document.createElement on DOMParser result");
    }
    const ct = this._contentType;
    const isHtmlDoc = ct === "text/html";
    const ns = isHtmlDoc || ct === "application/xhtml+xml" ? HTML_NS : null;
    const tag = String(tagName);
    validateXMLName(isHtmlDoc ? tag.toLowerCase() : tag);
    let id;
    try {
      if (!isHtmlDoc) {
        id = requireParsedHandle(this).createElementVerbatim(tag, ns || "");
      } else {
        id = requireParsedHandle(this).createElement(tag);
      }
    } catch (e) {
      throw new Error("createElement: wasm trap: " + (e instanceof Error ? e.message : String(e)));
    }
    const el = parsedNodeFor(requireParsedSource(this), id, this);
    el.ownerDocument = this;
    el.namespaceURI = ns;
    return el;
  }
  createElementNS(namespaceURI: unknown, qualifiedName: unknown): ParsedElement {
    if (!this._mutable) {
      throw notSupported("Document.createElementNS on DOMParser result");
    }
    const ns = namespaceURI == null || namespaceURI === "" ? null : String(namespaceURI);
    const qn = qualifiedName == null ? String(qualifiedName) : String(qualifiedName);
    const [, prefix] = validateAndExtract(ns, qn);
    let id;
    try {
      id = requireParsedHandle(this).createElementNS(ns || "", qn);
    } catch (e) {
      throw new Error(
        "createElementNS: wasm trap: " + (e instanceof Error ? e.message : String(e)),
      );
    }
    const el = parsedNodeFor(requireParsedSource(this), id, this);
    el.namespaceURI = ns;
    el.prefix = prefix;
    return el;
  }
  createTextNode(text: unknown): ParsedElement {
    if (!this._mutable) {
      throw notSupported("Document.createTextNode on DOMParser result");
    }
    let id;
    try {
      id = requireParsedHandle(this).createTextNode(String(text));
    } catch (e) {
      throw new Error("createTextNode: wasm trap: " + (e instanceof Error ? e.message : String(e)));
    }
    const el = parsedNodeFor(requireParsedSource(this), id, this);
    el.ownerDocument = this;
    return el;
  }
  createComment(data: unknown): ParsedElement {
    const source = requireParsedSource(this);
    return parsedNodeFor(source, source.handle.createComment(String(data)), this);
  }
  createDocumentFragment(): ParsedFragment {
    return createParsedFragment(this);
  }
  // Copies by handle, because a clone in the page would run the constructors of custom elements.
  // Only the page has a registry.
  importNode(node: unknown, deep?: boolean): ParsedElement | ParsedFragment {
    if (!isParsedNamespaceNode(node)) throw new TypeError("importNode: argument is not a Node");
    if (node.nodeType === DOCUMENT_NODE) {
      throw new DOMException("importNode: cannot import a Document", "NotSupportedError");
    }
    if (node.nodeType === DOCUMENT_FRAGMENT_NODE) {
      const fragment = createParsedFragment(this);
      const children = deep ? Array.from(node.childNodes as ArrayLike<unknown>) : [];
      for (const child of children) fragment.appendChild(this.importNode(child, true));
      return fragment;
    }
    const source = requireParsedSource(this);
    const { handle } = source;
    const from = nodeHandle(node);
    const id = Number(node._id);
    const isOwn = from === handle;
    const copyId = isOwn ? handle.deepCloneNode(id) : copyNodeAcross(from, id, handle)?.[0][1];
    if (copyId === undefined) throw notSupported("importNode: this kind of node");
    if (!deep) for (const child of handle.childIds(copyId)) handle.dropNode(child);
    const copy = parsedNodeFor(source, copyId, this);
    copyControls(node, copy, Boolean(deep));
    return copy;
  }
  adoptNode(node: unknown): ParsedElement | ParsedFragment {
    if (!isParsedNamespaceNode(node)) throw new TypeError("adoptNode: argument is not a Node");
    if (node.nodeType === DOCUMENT_NODE) {
      throw new DOMException("adoptNode: cannot adopt a Document", "NotSupportedError");
    }
    const holder = createParsedFragment(this);
    holder.appendChild(node);
    const adopted = holder.firstChild;
    if (!adopted || node.nodeType === DOCUMENT_FRAGMENT_NODE) return holder;
    removeParsed(adopted);
    return adopted;
  }
  createRange(): RangeImpl {
    return new RangeImpl(this);
  }
  createTreeWalker(
    root: Idl.Node,
    whatToShow?: number,
    filter?: Idl.NodeFilter | null,
  ): Idl.TreeWalker {
    return liveDocument().createTreeWalker(root, whatToShow, filter);
  }
  createNodeIterator(
    root: Idl.Node,
    whatToShow?: number,
    filter?: Idl.NodeFilter | null,
  ): Idl.NodeIterator {
    return liveDocument().createNodeIterator(root, whatToShow, filter);
  }
  createCDATASection(data: unknown): ParsedElement {
    if (!this._mutable) {
      throw notSupported("Document.createCDATASection on DOMParser result");
    }
    const t = this.createTextNode(String(data ?? ""));
    try {
      Object.defineProperty(t, "nodeType", { value: 4, configurable: true });
    } catch {}
    return t;
  }
  get implementation(): DOMImplementationCls {
    let impl = this._implementation;
    if (!impl) {
      impl = new DOMImplementationCls(this);
      Object.defineProperty(this, "_implementation", {
        value: impl,
        writable: false,
        enumerable: false,
      });
    }
    return impl;
  }
}

// Each of these is one operation for the callbacks of custom elements, which scripts can move here
// from the page.
deferReactions(ParsedTreeNode.prototype, [
  "append",
  "appendChild",
  "insertBefore",
  "prepend",
  "removeChild",
  "replaceChild",
  "replaceChildren",
]);
deferReactions(ParsedElement.prototype, [
  "after",
  "before",
  "insertAdjacentElement",
  "remove",
  "replaceWith",
]);

// A handler is a listener that the wrapper holds, so it moves into the page with it. An attribute
// of the markup makes none here, as a parsed document runs no scripts.
installIdlHandlersOn(ParsedElement.prototype);
installIdlHandlersOn(ParsedDocument.prototype);

Object.assign(ParsedDocument.prototype, {
  ELEMENT_NODE: 1,
  ATTRIBUTE_NODE: 2,
  TEXT_NODE: 3,
  CDATA_SECTION_NODE: 4,
  ENTITY_REFERENCE_NODE: 5,
  ENTITY_NODE: 6,
  PROCESSING_INSTRUCTION_NODE: 7,
  COMMENT_NODE: 8,
  DOCUMENT_NODE: 9,
  DOCUMENT_TYPE_NODE: 10,
  DOCUMENT_FRAGMENT_NODE: 11,
  NOTATION_NODE: 12,
});

function makeParseErrorDocument(message: string, baseUrl: string): ParsedDocument {
  const errorHtml =
    '<html><body><parsererror style="color:red">' +
    String(message).replace(/[<>&]/g, (c) => (c === "<" ? "&lt;" : c === ">" ? "&gt;" : "&amp;")) +
    "</parsererror></body></html>";
  const handle = DomHandleCtor(errorHtml, baseUrl);
  return new ParsedDocument(handle, baseUrl);
}

const XML_MIME_TYPES = new Set([
  "text/xml",
  "application/xml",
  "application/xhtml+xml",
  "image/svg+xml",
]);

const errorMessage = (err: unknown): string =>
  err && (err as Error).message ? (err as Error).message : String(err);

const parserBaseUrl = (): string =>
  opts && typeof opts.getCurrentUrl === "function" ? opts.getCurrentUrl() : pageUrl;

function parseXml(input: string, baseUrl: string): XmlDocument {
  return (dom.constructor as typeof DomHandle).parseXml(input, baseUrl);
}

// A frame's document comes here as the HTML form of its tree, which is seldom well-formed XML. The
// frame has no error for that, so the HTML parser reads it, and its handle has no exact names.
// With `isSource` it is what the server sent, and shows its own errors.
function parseFrameDocument(
  markup: string,
  mime: Idl.DOMParserSupportedType,
  isSource = false,
): ParsedDocument {
  return ksSpan("dom.parseFromString", { html_bytes: markup.length }, () => {
    if (isSource || mime === "text/html") return parseDocument(markup, mime);
    const baseUrl = parserBaseUrl();
    const parsed = parseXml(markup, baseUrl);
    if (parsed.error === undefined) return wrapXmlDocument(parsed, baseUrl, mime);
    parsed.free();
    const handle = DomHandleCtor(markup, baseUrl);
    weakSetInsert(parsedHandleXml, handle);
    const doc = new ParsedDocument(handle, baseUrl, mime, "CSS1Compat");
    const body = markup.replace(/^\uFEFF/, "").replace(/^\s*<\?xml[^>]*\?>/, "");
    doc._doctypeInfo = leadingDoctype(body.trim(), false);
    return doc;
  });
}

function parseDocument(input: string, type: unknown): ParsedDocument {
  const mime = (typeof type === "string" ? type : "text/html").toLowerCase().split(";")[0].trim();
  const baseUrl = parserBaseUrl();
  if (mime === "text/html") {
    let handle;
    try {
      // In HTML, a leading `<?` is a bogus comment token, not an XML PI.
      // Canonicalize it because the parser backend drops the document tree.
      let html = input;
      if (input.startsWith("<?")) {
        const end = input.indexOf(">");
        const data = input.slice(1, end < 0 ? undefined : end);
        html = `<!--${data}-->${end < 0 ? "" : input.slice(end + 1)}`;
      }
      handle = DomHandleCtor(html, baseUrl);
    } catch (err) {
      return makeParseErrorDocument("DOMParser: HTML parse failed: " + errorMessage(err), baseUrl);
    }
    // Only an exact `<!DOCTYPE html>` gives no-quirks mode. This regex
    // approximates the parser's doctype rules.
    const trimmed = input.replace(/^\uFEFF/, "").trim();
    const compat = /^<!doctype\s+html\s*>/i.test(trimmed) ? "CSS1Compat" : "BackCompat";
    const doc = new ParsedDocument(handle, baseUrl, "text/html", compat);
    doc._doctypeInfo = leadingDoctype(trimmed, true);
    return doc;
  }
  if (XML_MIME_TYPES.has(mime)) return wrapXmlDocument(parseXml(input, baseUrl), baseUrl, mime);
  throw new TypeError(
    "Failed to execute 'parseFromString' on 'DOMParser': The provided value '" +
      mime +
      "' is not a valid enum value of type SupportedType.",
  );
}

class DOMParser implements Idl.DOMParser {
  /**
   * Parses to a separate document; unsupported string MIME types throw `TypeError`.
   * XML that is not well-formed yields what was read of it and a `parsererror` element.
   */
  parseFromString(str: Idl.TrustedHTML | string, type: Idl.DOMParserSupportedType): ParsedDocument {
    const input = typeof str === "string" ? str : String(str ?? "");
    return ksSpan("dom.parseFromString", { html_bytes: input.length }, () =>
      parseDocument(input, type),
    );
  }
}

// The document of a string or of an XMLHttpRequest response that the core parsed as XML. It is
// always no-quirks. The result is empty once it gives its handle away, so that comes last.
function wrapXmlDocument(parsed: XmlDocument, url: string, contentType: string): ParsedDocument {
  const { encoding, doctypeName: name } = parsed;
  const { doctypePublicId: publicId, doctypeSystemId: systemId } = parsed;
  const handle = parsed.intoHandle();
  weakSetInsert(parsedHandleXml, handle);
  weakSetInsert(parsedHandleExactNames, handle);
  const doc = new ParsedDocument(handle, url, contentType, "CSS1Compat");
  doc._characterSet = encoding;
  doc._doctypeInfo = name === undefined ? null : { name, publicId, systemId };
  return doc;
}

Object.assign(ParsedElement.prototype, { __ks_isParsedElement: true, [KEYED_BY_OBJECT]: true });
Object.assign(ParsedFragment.prototype, { __ks_isParsedFragment: true, [KEYED_BY_OBJECT]: true });

export {
  DOMParser,
  wrapXmlDocument,
  ParsedElement,
  ParsedFragment,
  ParsedDocument,
  makeParseErrorDocument,
  parseFrameDocument,
};
