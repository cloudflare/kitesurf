// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Exercises the XML/DOM node interfaces and the core non-sanitizer IDL gap
// install. The wasm tree is faked the way test/document-clone.test.ts fakes it:
// the shim classes are real, so the prototype patches run against the same
// descriptors the page sees.

import { beforeEach, describe, expect, it, vi } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import {
  DocumentFragmentImpl,
  ShadowRootImpl,
  makeHtmlCollection,
  makeNodeList,
} from "../src/collections.js";
import {
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  PROCESSING_INSTRUCTION_NODE,
  TEXT_NODE,
} from "../src/constants.js";
import { DetachedDocument, DocumentImpl } from "../src/document.js";
import { Element, InternalElementCtorToken, resolveElementClass } from "../src/element/index.js";
import { declaredElementNamespace } from "../src/element/html-tag.js";
import {
  CharacterDataNode,
  CommentNode,
  DocumentTypeNode,
  GenericNode,
  NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import { fragmentIds, resetRegistries } from "../src/registries.js";
import {
  setDocumentImpl,
  setMakeHtmlCollection,
  setMakeNodeList,
  setNodeFor,
  setNodePeek,
  setWindowObj,
} from "../src/state.js";
import type { ShimWindow } from "../src/window.js";
import {
  CDATASectionNode,
  DOMStringListImpl,
  HTMLAllCollectionImpl,
  ProcessingInstructionNode,
  installCoreDomIdlGaps,
  type CoreDomInstallTargets,
  wrapCDATASection,
} from "../src/xml-dom-nodes.js";
import type { FakeNode } from "./fake-node.js";

const holder = vi.hoisted(() => ({ dom: null as FakeDom | null }));

vi.mock("../src/state.js", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../src/state.js")>();
  return {
    ...actual,
    get dom() {
      return holder.dom;
    },
  };
});

// A minimal wasm DOM: ids, identity, child links and the calls the shim makes.
class FakeDom {
  nodes: FakeNode[] = [];
  constructor() {
    this.reset();
  }
  // One instance for the file: element.ts binds dom.setAttribute once, so a
  // fresh instance per test would leave the shim writing into a dead tree.
  reset(): void {
    this.nodes = [];
    this.nodes.push(this.node(DOCUMENT_NODE, "#document", ""));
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
  parentId(id: number): number {
    return this.nodes[id]?.parent ?? -1;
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
        ns || undefined,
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
    const flat = node.attributes;
    for (let i = 0; i < flat.length; i += 2) {
      if (flat[i] === name) {
        flat[i + 1] = value;
        return true;
      }
    }
    flat.push(name, value);
    return true;
  }
  removeAttribute(id: number, name: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    const flat = node.attributes;
    for (let i = 0; i < flat.length; i += 2) {
      if (flat[i] === name) {
        flat.splice(i, 2);
        return true;
      }
    }
    return false;
  }
  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
    childNode.parent = parent;
  }
  insertBeforeNode(parent: number, child: number, reference: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    const at = reference > 0 ? parentNode.childIds.indexOf(reference) : -1;
    if (at < 0) parentNode.childIds.push(child);
    else parentNode.childIds.splice(at, 0, child);
    childNode.parent = parent;
  }
  removeNode(id: number): void {
    this.detach(id);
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
  querySelectorAllInSubtree(): number[] {
    return [];
  }
  insertedResourceDescendants(): number[] {
    return [];
  }
  querySelectorAll(): number[] {
    return [];
  }
  descendantsOf(id: number): number[] {
    const out: number[] = [];
    const walk = (nodeId: number) => {
      for (const child of this.nodes[nodeId]?.childIds ?? []) {
        out.push(child);
        walk(child);
      }
    };
    walk(id);
    return out;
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

let dom: FakeDom = new FakeDom();
let page: DocumentImpl;
let wrappers: Map<number, NodeBase>;
function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = dom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (fragmentIds.has(id)) {
    node = new DocumentFragmentImpl(id, info);
  } else if (info.nodeType === ELEMENT_NODE) {
    const Cls = resolveElementClass(info.localName, declaredElementNamespace(id, info));
    node = new Cls(id, info, InternalElementCtorToken);
  } else if (info.nodeType === TEXT_NODE) {
    node = new TextNode(id, info);
  } else if (info.nodeType === COMMENT_NODE) {
    node = new CommentNode(id, info);
  } else {
    node = new GenericNode(id, info);
  }
  wrappers.set(id, node);
  return node;
}

const installTargets: CoreDomInstallTargets = {
  Node: NodeBase,
  CharacterData: CharacterDataNode,
  Text: TextNode,
  DocumentType: DocumentTypeNode,
  DocumentFragment: DocumentFragmentImpl,
  Element,
  Document: DetachedDocument,
  DocumentImpl,
  ShadowRoot: ShadowRootImpl,
};

function install(): ReturnType<typeof installCoreDomIdlGaps> {
  return installCoreDomIdlGaps(installTargets);
}

// The shim reads window.document on paths that have no stamped owner document;
// the harness has no real window, so a minimal stand-in is enough.
function harnessWindow(document: DocumentImpl): ShimWindow {
  return { document } as ShimWindow;
}

beforeEach(() => {
  resetRegistries();
  dom.reset();
  holder.dom = dom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  setMakeNodeList(makeNodeList);
  setMakeHtmlCollection(makeHtmlCollection);
  page = new DocumentImpl();
  setDocumentImpl(page);
  setWindowObj(harnessWindow(page));
  install();
});

// The patched members are not in the shim's TypeScript view of these classes, so
// the tests reach them through Reflect instead of casting prototypes.
function readMember(host: object, name: string): unknown {
  return Reflect.get(host, name);
}

function writeMember(host: object, name: string, value: unknown): void {
  Reflect.set(host, name, value);
}

function callMember(host: object, name: string, ...args: unknown[]): unknown {
  const fn: unknown = Reflect.get(host, name);
  if (typeof fn !== "function") throw new Error(name + " is not installed");
  return fn.apply(host, args);
}

function protoMember(proto: object, name: string): (...args: unknown[]) => unknown {
  const fn: unknown = Reflect.get(proto, name);
  if (typeof fn !== "function") throw new Error(name + " is not installed");
  return fn as (...args: unknown[]) => unknown;
}

function expectDomError(fn: () => void, name: string): void {
  try {
    fn();
  } catch (error) {
    expect(error).toBeInstanceOf(DOMException);
    expect((error as DOMException).name).toBe(name);
    return;
  }
  throw new Error("expected a " + name + " DOMException");
}

function own(proto: object, name: string): PropertyDescriptor | undefined {
  return Object.getOwnPropertyDescriptor(proto, name);
}

// Idl.DOMPoint leaves x/y/z/w out of its type, so the tests read them by name.
function pointOf(point: object): { x: number; y: number } {
  const x: unknown = Reflect.get(point, "x");
  const y: unknown = Reflect.get(point, "y");
  return {
    x: typeof x === "number" ? x : Number.NaN,
    y: typeof y === "number" ? y : Number.NaN,
  };
}

function isOwn(proto: object, name: string): boolean {
  return Object.prototype.hasOwnProperty.call(proto, name);
}

// Track 19 owns every *HTML / *HTMLUnsafe / stream*HTML / parseHTML member. The
// install must never define one, and must not touch one another module added.
const TRACK_19_MEMBERS: readonly string[] = [
  "setHTML",
  "appendHTML",
  "prependHTML",
  "beforeHTML",
  "afterHTML",
  "replaceWithHTML",
  "appendHTMLUnsafe",
  "prependHTMLUnsafe",
  "beforeHTMLUnsafe",
  "afterHTMLUnsafe",
  "replaceWithHTMLUnsafe",
  "streamHTML",
  "streamHTMLUnsafe",
  "streamAppendHTML",
  "streamPrependHTML",
  "streamBeforeHTML",
  "streamAfterHTML",
  "streamReplaceWithHTML",
  "parseHTML",
  "parseHTMLUnsafe",
];

const track19Targets: ReadonlyArray<readonly [string, object]> = [
  ["Element.prototype", Element.prototype],
  ["Document", DetachedDocument],
  ["Document.prototype", DetachedDocument.prototype],
  ["ShadowRoot.prototype", ShadowRootImpl.prototype],
  ["CharacterData.prototype", CharacterDataNode.prototype],
];

const track19Before = new Map<string, boolean>();
for (const [label, proto] of track19Targets) {
  for (const member of TRACK_19_MEMBERS) {
    track19Before.set(label + ":" + member, isOwn(proto, member));
  }
}

function makeIsolatedTargets(): CoreDomInstallTargets {
  class IsoNode {}
  class IsoCharacterData extends IsoNode {}
  class IsoText extends IsoCharacterData {}
  class IsoDocumentType extends IsoNode {}
  class IsoElement extends IsoNode {}
  class IsoDocumentFragment extends IsoElement {}
  class IsoDocument {}
  class IsoDocumentImpl extends IsoDocument {}
  class IsoShadowRoot extends IsoDocumentFragment {}
  return {
    Node: IsoNode,
    CharacterData: IsoCharacterData,
    Text: IsoText,
    DocumentType: IsoDocumentType,
    DocumentFragment: IsoDocumentFragment,
    Element: IsoElement,
    Document: IsoDocument,
    DocumentImpl: IsoDocumentImpl,
    ShadowRoot: IsoShadowRoot,
  };
}

describe("ProcessingInstruction", () => {
  it("has the pinned interface shape", () => {
    expect(ProcessingInstructionNode.name).toBe("ProcessingInstruction");
    expect(ProcessingInstructionNode.length).toBe(1);
    expect(Object.getPrototypeOf(ProcessingInstructionNode)).toBe(CharacterDataNode);
    expect(Object.getPrototypeOf(ProcessingInstructionNode.prototype)).toBe(
      CharacterDataNode.prototype,
    );
    expect(own(ProcessingInstructionNode.prototype, "target")?.get).toBeTypeOf("function");
    expect(own(ProcessingInstructionNode.prototype, "sheet")?.get).toBeTypeOf("function");

    const instruction = new ProcessingInstructionNode("xml-stylesheet", 'href="a.css"');
    expect(Object.prototype.toString.call(instruction)).toBe("[object ProcessingInstruction]");
    expect(instruction.nodeType).toBe(PROCESSING_INSTRUCTION_NODE);
    expect(instruction.nodeName).toBe("xml-stylesheet");
    expect(instruction.target).toBe("xml-stylesheet");
    expect(instruction.sheet).toBeNull();
    expect(instruction.data).toBe('href="a.css"');
    expect(instruction.length).toBe(12);
    expect(instruction).toBeInstanceOf(ProcessingInstructionNode);
    expect(instruction).toBeInstanceOf(CharacterDataNode);
    expect(instruction).toBeInstanceOf(NodeBase);
  });

  it("requires a target and validates it like createProcessingInstruction", () => {
    expect(() => Reflect.construct(ProcessingInstructionNode, [])).toThrow(TypeError);
    expectDomError(() => new ProcessingInstructionNode("1bad"), "InvalidCharacterError");
    expectDomError(() => new ProcessingInstructionNode("t", "a?>b"), "InvalidCharacterError");
  });

  it("reads and writes pseudo-attributes through data", () => {
    const instruction = new ProcessingInstructionNode(
      "xml-stylesheet",
      'type="text/css" href="a.css"',
    );
    expect(instruction.hasAttributes()).toBe(true);
    expect(instruction.getAttributeNames()).toEqual(["type", "href"]);
    expect(instruction.getAttribute("href")).toBe("a.css");
    expect(instruction.getAttribute("missing")).toBeNull();
    expect(instruction.hasAttribute("type")).toBe(true);
    expect(instruction.hasAttribute("missing")).toBe(false);

    instruction.setAttribute("media", "screen");
    expect(instruction.getAttribute("media")).toBe("screen");
    expect(instruction.data).toBe('type="text/css" href="a.css" media="screen"');

    instruction.removeAttribute("href");
    expect(instruction.hasAttribute("href")).toBe(false);
    expect(instruction.data).toBe('type="text/css" media="screen"');

    expect(instruction.toggleAttribute("disabled")).toBe(true);
    expect(instruction.hasAttribute("disabled")).toBe(true);
    expect(instruction.toggleAttribute("disabled")).toBe(false);
    expect(instruction.hasAttribute("disabled")).toBe(false);
    expect(instruction.toggleAttribute("keep", true)).toBe(true);
    expect(instruction.toggleAttribute("keep", true)).toBe(true);
    expect(instruction.toggleAttribute("keep", false)).toBe(false);

    // A direct data write invalidates the parsed attributes.
    instruction.data = 'a="1"';
    expect(instruction.getAttributeNames()).toEqual(["a"]);
    expect(instruction.getAttribute("a")).toBe("1");

    expectDomError(() => instruction.setAttribute("", "x"), "InvalidCharacterError");
    expectDomError(() => instruction.setAttribute("a b", "x"), "InvalidCharacterError");
  });

  it("has no attributes when the data holds none", () => {
    const instruction = new ProcessingInstructionNode("target");
    expect(instruction.data).toBe("");
    expect(instruction.hasAttributes()).toBe(false);
    expect(instruction.getAttributeNames()).toEqual([]);
  });
});

describe("CDATASection", () => {
  it("has the pinned interface shape", () => {
    expect(CDATASectionNode.name).toBe("CDATASection");
    expect(CDATASectionNode.length).toBe(0);
    expect(Object.getPrototypeOf(CDATASectionNode)).toBe(TextNode);
    expect(Object.getPrototypeOf(CDATASectionNode.prototype)).toBe(TextNode.prototype);
  });

  it("is not constructible", () => {
    expect(() => new CDATASectionNode()).toThrow(TypeError);
    expect(() => new CDATASectionNode(Symbol("nope"))).toThrow(TypeError);
  });

  it("retypes a text wrapper as a CDATA section", () => {
    const text = new TextNode("<x>");
    const cdata = wrapCDATASection(text);
    expect(cdata).toBeInstanceOf(CDATASectionNode);
    expect(cdata).toBeInstanceOf(TextNode);
    expect(cdata).toBeInstanceOf(CharacterDataNode);
    expect(cdata).toBeInstanceOf(NodeBase);
    expect(cdata.nodeType).toBe(CDATA_SECTION_NODE);
    expect(cdata.nodeName).toBe("#cdata-section");
    expect(cdata.data).toBe("<x>");
    expect(Object.prototype.toString.call(cdata)).toBe("[object CDATASection]");
  });
});

describe("DOMStringList", () => {
  it("is not constructible", () => {
    expect(() => new DOMStringListImpl()).toThrow(TypeError);
    expect(() => new DOMStringListImpl(Symbol("nope"))).toThrow(TypeError);
  });

  it("brand-checks its methods", () => {
    const item = protoMember(DOMStringListImpl.prototype, "item");
    expect(() => item.call({}, 0)).toThrow(TypeError);
    expect(() => protoMember(DOMStringListImpl.prototype, "contains").call({}, "a")).toThrow(
      TypeError,
    );
  });
});

describe("HTMLAllCollection", () => {
  it("is not constructible", () => {
    expect(() => new HTMLAllCollectionImpl()).toThrow(TypeError);
  });

  it("brand-checks its methods", () => {
    const namedItem = protoMember(HTMLAllCollectionImpl.prototype, "namedItem");
    expect(() => namedItem.call({}, "x")).toThrow(TypeError);
  });
});

describe("DocumentType", () => {
  it("has own publicId and systemId getters", () => {
    const publicId = own(DocumentTypeNode.prototype, "publicId");
    const systemId = own(DocumentTypeNode.prototype, "systemId");
    expect(publicId?.get).toBeTypeOf("function");
    expect(systemId?.get).toBeTypeOf("function");
    expect(publicId?.enumerable).toBe(true);
    expect(publicId?.configurable).toBe(true);
    const doctype = Object.create(DocumentTypeNode.prototype) as DocumentTypeNode;
    expect(doctype.publicId).toBe("");
    expect(doctype.systemId).toBe("");
  });
});

describe("inherited members become own", () => {
  it("puts the slottable and child-node members on their own prototypes", () => {
    expect(isOwn(TextNode.prototype, "assignedSlot")).toBe(true);
    for (const name of ["data", "previousElementSibling", "nextElementSibling"]) {
      expect(isOwn(CharacterDataNode.prototype, name)).toBe(true);
    }
    for (const name of [
      "assignedSlot",
      "insertAdjacentElement",
      "insertAdjacentText",
      "previousElementSibling",
      "nextElementSibling",
    ]) {
      expect(isOwn(Element.prototype, name)).toBe(true);
    }
    for (const name of ["getAnimations", "onslotchange"]) {
      expect(isOwn(ShadowRootImpl.prototype, name)).toBe(true);
    }
    const data = own(CharacterDataNode.prototype, "data");
    expect(data?.get).toBeTypeOf("function");
    expect(data?.set).toBeTypeOf("function");
  });
});

describe("DocumentFragment", () => {
  it("is a Node and not an Element", () => {
    expect(Object.getPrototypeOf(DocumentFragmentImpl)).toBe(NodeBase);
    expect(Object.getPrototypeOf(DocumentFragmentImpl.prototype)).toBe(NodeBase.prototype);
    const fragment = page.createDocumentFragment();
    expect(fragment).toBeInstanceOf(NodeBase);
    expect(fragment).not.toBeInstanceOf(Element);
    expect(fragment.nodeType).toBe(DOCUMENT_FRAGMENT_NODE);
    expect(fragment.tagName).toBeUndefined();
    expect(readMember(fragment, "attachShadow")).toBeUndefined();
  });

  it("owns the ParentNode members", () => {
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
      "moveBefore",
    ]) {
      expect(isOwn(DocumentFragmentImpl.prototype, name)).toBe(true);
    }
  });

  it("still appends children and exposes the element children", () => {
    const fragment = page.createDocumentFragment();
    const first = page.createElement("div");
    const text = page.createTextNode("x");
    fragment.append(first);
    fragment.appendChild(text);

    expect(readMember(fragment, "childElementCount")).toBe(1);
    expect(readMember(fragment, "firstElementChild")).toBe(first);
    expect(readMember(fragment, "lastElementChild")).toBe(first);
    const children = readMember(fragment, "children") as Idl.HTMLCollection;
    expect(children.length).toBe(1);
    expect(children.item(0)).toBe(first);
  });
});

describe("ParentNode.moveBefore", () => {
  it("moves a child before another child, preserving identity", () => {
    const fragment = page.createDocumentFragment();
    const a = page.createElement("div");
    const b = page.createElement("div");
    fragment.appendChild(a);
    fragment.appendChild(b);

    callMember(fragment, "moveBefore", b, a);
    expect(Array.from(fragment.childNodes)).toEqual([b, a]);
    expect(b).toBeInstanceOf(Element);
    expect(b.parentNode).toBe(fragment);

    callMember(fragment, "moveBefore", a, b);
    expect(Array.from(fragment.childNodes)).toEqual([a, b]);
  });

  it("is a no-op for the same node or an already-adjacent pair", () => {
    const fragment = page.createDocumentFragment();
    const a = page.createElement("div");
    const b = page.createElement("div");
    fragment.appendChild(a);
    fragment.appendChild(b);

    callMember(fragment, "moveBefore", a, a);
    expect(Array.from(fragment.childNodes)).toEqual([a, b]);
    callMember(fragment, "moveBefore", a, b);
    expect(Array.from(fragment.childNodes)).toEqual([a, b]);
  });

  it("rejects disconnected, cross-root and ancestor moves", () => {
    const fragment = page.createDocumentFragment();
    const other = page.createDocumentFragment();
    const a = page.createElement("div");
    const b = page.createElement("div");
    const outsider = page.createElement("div");
    fragment.appendChild(a);
    fragment.appendChild(b);
    other.appendChild(outsider);

    expectDomError(
      () => callMember(fragment, "moveBefore", page.createElement("i"), null),
      "HierarchyRequestError",
    );
    expectDomError(
      () => callMember(fragment, "moveBefore", outsider, null),
      "HierarchyRequestError",
    );

    const child = page.createElement("span");
    a.appendChild(child);
    expectDomError(() => callMember(child, "moveBefore", a, null), "HierarchyRequestError");

    expectDomError(() => callMember(fragment, "moveBefore", a, outsider), "NotFoundError");
    expectDomError(
      () => callMember(fragment, "moveBefore", { nodeType: 10, parentNode: fragment }, null),
      "HierarchyRequestError",
    );
    expect(() => callMember(fragment, "moveBefore", a)).toThrow(TypeError);
  });
});

describe("Document", () => {
  it("inherits from Node", () => {
    expect(Object.getPrototypeOf(DetachedDocument)).toBe(NodeBase);
    expect(Object.getPrototypeOf(DetachedDocument.prototype)).toBe(NodeBase.prototype);
    const doc = page.implementation.createHTMLDocument("");
    expect(doc).toBeInstanceOf(NodeBase);
    expect(doc).not.toBeInstanceOf(Element);
  });

  it("has a body getter and setter", () => {
    const doc = page.implementation.createHTMLDocument("t");
    const body = own(DetachedDocument.prototype, "body");
    expect(body?.get).toBeTypeOf("function");
    expect(body?.set).toBeTypeOf("function");
    // The harness has no selector engine, so the getter's query path finds
    // nothing; the setter's hierarchy checks are what matter here.
    expectDomError(
      () => writeMember(doc, "body", doc.createElement("div")),
      "HierarchyRequestError",
    );
    expect(() => writeMember(doc, "body", null)).not.toThrow();
    expect(() => writeMember(doc, "body", doc.createElement("body"))).not.toThrow();
  });

  it("has lenient fullscreen setters", () => {
    const doc = page.implementation.createHTMLDocument("");
    for (const name of ["fullscreenElement", "fullscreenEnabled", "fullscreen"]) {
      const desc = own(DetachedDocument.prototype, name);
      expect(desc?.get).toBeTypeOf("function");
      expect(desc?.set).toBeTypeOf("function");
    }
    expect(readMember(doc, "fullscreenElement")).toBeNull();
    expect(readMember(doc, "fullscreenEnabled")).toBe(false);
    expect(readMember(doc, "fullscreen")).toBe(false);
    expect(() => writeMember(doc, "fullscreenElement", doc.createElement("div"))).not.toThrow();
    expect(() => writeMember(doc, "fullscreenEnabled", true)).not.toThrow();
    expect(() => writeMember(doc, "fullscreen", true)).not.toThrow();
    expect(readMember(doc, "fullscreenElement")).toBeNull();
    expect(readMember(doc, "fullscreenEnabled")).toBe(false);
    expect(readMember(doc, "fullscreen")).toBe(false);
  });

  it("exposes element children, the view, the timeline and animations", () => {
    const doc = page.implementation.createHTMLDocument("");
    expect(readMember(doc, "children")).toBeDefined();
    const children = readMember(doc, "children") as Idl.HTMLCollection;
    expect(children.length).toBe(1);
    expect((readMember(doc, "firstElementChild") as Idl.Element).localName).toBe("html");
    expect(readMember(doc, "lastElementChild")).toBe(readMember(doc, "firstElementChild"));
    expect(readMember(doc, "childElementCount")).toBe(1);
    expect(readMember(doc, "defaultView")).toBeNull();
    expect(readMember(doc, "customElementRegistry")).toBeNull();
    expect(callMember(doc, "getAnimations")).toEqual([]);
    const timeline = readMember(doc, "timeline");
    expect(timeline).toBeDefined();
    expect(readMember(doc, "timeline")).toBe(timeline);
  });

  it("answers the point queries without a layout", () => {
    const doc = page.implementation.createHTMLDocument("");
    expect(callMember(doc, "elementFromPoint", 1, 2)).toBeNull();
    expect(callMember(doc, "elementsFromPoint", 1, 2)).toEqual([]);
    expect(callMember(doc, "caretPositionFromPoint", 1, 2)).toBeNull();
    expect(() => callMember(doc, "caretPositionFromPoint", 1)).toThrow(TypeError);
    expect(() => callMember(doc, "caretPositionFromPoint", Number.NaN, 2)).toThrow(TypeError);
  });

  it("owns the document IDL members on both document prototypes", () => {
    const documentMembers = [
      "body",
      "fullscreenElement",
      "fullscreenEnabled",
      "fullscreen",
      "defaultView",
      "children",
      "firstElementChild",
      "lastElementChild",
      "childElementCount",
      "moveBefore",
      "elementFromPoint",
      "elementsFromPoint",
      "caretPositionFromPoint",
      "timeline",
      "getAnimations",
      "customElementRegistry",
      "ariaNotify",
      "onfullscreenchange",
      "onfullscreenerror",
      "ongotpointercapture",
      "onlostpointercapture",
      "onpointerrawupdate",
      "getBoxQuads",
      "convertQuadFromNode",
      "convertRectFromNode",
      "convertPointFromNode",
    ];
    for (const name of documentMembers) {
      expect(isOwn(DetachedDocument.prototype, name)).toBe(true);
      expect(isOwn(DocumentImpl.prototype, name)).toBe(true);
    }
  });

  it("has a rejected ariaNotify and no synchronous throw", () => {
    const doc = page.implementation.createHTMLDocument("");
    expect(() => callMember(doc, "ariaNotify", "hello")).not.toThrow();
    expect(() => callMember(doc, "ariaNotify", "hello", { priority: "high" })).not.toThrow();
    expect(() => callMember(doc, "ariaNotify", "hello", { priority: "loud" })).toThrow(TypeError);
    expect(() => callMember(doc, "ariaNotify")).toThrow(TypeError);
  });
});

describe("Element", () => {
  it("reflects the slot attribute", () => {
    const slot = own(Element.prototype, "slot");
    expect(slot?.get).toBeTypeOf("function");
    expect(slot?.set).toBeTypeOf("function");
    const element = page.createElement("div");
    expect(readMember(element, "slot")).toBe("");
    writeMember(element, "slot", "main");
    expect(readMember(element, "slot")).toBe("main");
    expect(element.getAttribute("slot")).toBe("main");
  });

  it("exposes the custom element registry", () => {
    const desc = own(Element.prototype, "customElementRegistry");
    expect(desc?.get).toBeTypeOf("function");
    expect(desc?.set).toBeUndefined();
    expect(readMember(page.createElement("div"), "customElementRegistry")).toBeNull();
  });

  it("rejects requestFullscreen instead of throwing", async () => {
    const element = page.createElement("div");
    const result = callMember(element, "requestFullscreen");
    expect(result).toBeInstanceOf(Promise);
    await expect(result as Promise<void>).rejects.toBeInstanceOf(TypeError);
  });

  it("validates ariaNotify", () => {
    const element = page.createElement("div");
    expect(() => callMember(element, "ariaNotify", "hello")).not.toThrow();
    expect(() => callMember(element, "ariaNotify", "hello", { priority: "normal" })).not.toThrow();
    expect(() => callMember(element, "ariaNotify", "hello", { priority: "high" })).not.toThrow();
    expect(() => callMember(element, "ariaNotify", "hello", { priority: "loud" })).toThrow(
      TypeError,
    );
    expect(() => callMember(element, "ariaNotify")).toThrow(TypeError);
  });

  it("owns the fullscreen event handlers", () => {
    for (const name of ["onfullscreenchange", "onfullscreenerror"]) {
      const desc = own(Element.prototype, name);
      expect(desc?.get).toBeTypeOf("function");
      expect(desc?.set).toBeTypeOf("function");
    }
    const element = page.createElement("div");
    expect(readMember(element, "onfullscreenchange")).toBeNull();
    writeMember(element, "onfullscreenchange", null);
    expect(readMember(element, "onfullscreenchange")).toBeNull();
  });
});

describe("GeometryUtils", () => {
  const host = {
    nodeType: ELEMENT_NODE,
    isConnected: true,
    getBoundingClientRect: () => ({ x: 10, y: 20, width: 30, height: 40 }),
  };
  const source = {
    nodeType: ELEMENT_NODE,
    isConnected: true,
    getBoundingClientRect: () => ({ x: 0, y: 0, width: 10, height: 10 }),
  };

  it("is installed on Text, Element and Document", () => {
    for (const proto of [
      TextNode.prototype,
      Element.prototype,
      DetachedDocument.prototype,
      DocumentImpl.prototype,
    ]) {
      for (const name of [
        "getBoxQuads",
        "convertQuadFromNode",
        "convertRectFromNode",
        "convertPointFromNode",
      ]) {
        expect(isOwn(proto, name)).toBe(true);
      }
      expect(protoMember(proto, "getBoxQuads").length).toBe(0);
      expect(protoMember(proto, "convertQuadFromNode").length).toBe(2);
    }
  });

  it("computes the box quads of a connected box", () => {
    const getBoxQuads = protoMember(Element.prototype, "getBoxQuads");
    const quads = getBoxQuads.call(host) as Idl.DOMQuad[];
    expect(quads.length).toBe(1);
    const quad = quads[0];
    expect(pointOf(quad.p1)).toEqual({ x: 10, y: 20 });
    expect(pointOf(quad.p3)).toEqual({ x: 40, y: 60 });
    expect(quad.getBounds().width).toBe(30);

    const relative = getBoxQuads.call(host, {
      relativeTo: {
        nodeType: ELEMENT_NODE,
        isConnected: true,
        getBoundingClientRect: () => ({ x: 4, y: 6, width: 2, height: 2 }),
      },
    }) as Idl.DOMQuad[];
    expect(pointOf(relative[0].p1)).toEqual({ x: 6, y: 14 });

    expect(getBoxQuads.call({ isConnected: false })).toEqual([]);
    expect(() => getBoxQuads.call(host, { box: "nope" })).toThrow(TypeError);
    expect(() => getBoxQuads.call(host, "options")).toThrow(TypeError);
  });

  it("converts points, rects and quads between nodes", () => {
    const convertPoint = protoMember(Element.prototype, "convertPointFromNode");
    const point = convertPoint.call(host, { x: 5, y: 5 }, source) as Idl.DOMPoint;
    expect(pointOf(point)).toEqual({ x: -5, y: -15 });

    const convertRect = protoMember(Element.prototype, "convertRectFromNode");
    const rectQuad = convertRect.call(
      host,
      { x: 0, y: 0, width: 10, height: 10 },
      source,
    ) as Idl.DOMQuad;
    expect(pointOf(rectQuad.p1)).toEqual({ x: -10, y: -20 });
    expect(pointOf(rectQuad.p3)).toEqual({ x: 0, y: -10 });

    const convertQuad = protoMember(Element.prototype, "convertQuadFromNode");
    const quad = convertQuad.call(
      host,
      { p1: { x: 0, y: 0 }, p2: { x: 1, y: 0 }, p3: { x: 1, y: 1 }, p4: { x: 0, y: 1 } },
      source,
    ) as Idl.DOMQuad;
    expect(pointOf(quad.p1)).toEqual({ x: -10, y: -20 });
    expect(pointOf(quad.p2)).toEqual({ x: -9, y: -20 });
    expect(pointOf(quad.p3)).toEqual({ x: -9, y: -19 });
  });

  it("rejects missing arguments and non-geometry nodes", () => {
    const convertPoint = protoMember(Element.prototype, "convertPointFromNode");
    const convertQuad = protoMember(Element.prototype, "convertQuadFromNode");
    const convertRect = protoMember(Element.prototype, "convertRectFromNode");
    expect(() => convertPoint.call(host, { x: 0, y: 0 })).toThrow(TypeError);
    expect(() => convertQuad.call(host, {})).toThrow(TypeError);
    expect(() => convertRect.call(host, {})).toThrow(TypeError);
    expect(() => convertPoint.call(host, { x: 0, y: 0 }, {})).toThrow(TypeError);
    expect(() => convertPoint.call(host, { x: 0, y: 0 }, source, { fromBox: "nope" })).toThrow(
      TypeError,
    );
  });
});

describe("installCoreDomIdlGaps", () => {
  it("returns the four XML/DOM interface objects", () => {
    const interfaces = install();
    expect(interfaces.ProcessingInstruction).toBe(ProcessingInstructionNode);
    expect(interfaces.CDATASection).toBe(CDATASectionNode);
    expect(interfaces.DOMStringList).toBe(DOMStringListImpl);
    expect(interfaces.HTMLAllCollection).toBe(HTMLAllCollectionImpl);
  });

  it("is idempotent", () => {
    const fragmentProto = DocumentFragmentImpl.prototype;
    const before = Object.getOwnPropertyNames(fragmentProto).sort();
    const childrenBefore = own(fragmentProto, "children");
    install();
    install();
    expect(Object.getOwnPropertyNames(fragmentProto).sort()).toEqual(before);
    expect(own(fragmentProto, "children")?.get).toBe(childrenBefore?.get);
    expect(Object.getPrototypeOf(fragmentProto)).toBe(NodeBase.prototype);
    const fragment = page.createDocumentFragment();
    expect(fragment).toBeInstanceOf(NodeBase);
    expect(readMember(fragment, "childElementCount")).toBe(0);
  });

  it("does not define any Track 19 HTML-sanitizer member", () => {
    for (const [label, proto] of track19Targets) {
      for (const member of TRACK_19_MEMBERS) {
        expect(isOwn(proto, member)).toBe(track19Before.get(label + ":" + member));
      }
    }
    for (const proto of [
      ProcessingInstructionNode.prototype,
      CDATASectionNode.prototype,
      DOMStringListImpl.prototype,
      HTMLAllCollectionImpl.prototype,
    ]) {
      for (const member of TRACK_19_MEMBERS) {
        expect(isOwn(proto, member)).toBe(false);
      }
    }

    // A fresh set of targets proves the install defines none of them itself.
    const isolated = makeIsolatedTargets();
    installCoreDomIdlGaps(isolated);
    for (const proto of [
      isolated.Element.prototype,
      isolated.Document.prototype,
      isolated.DocumentImpl?.prototype,
      isolated.ShadowRoot.prototype,
      isolated.CharacterData.prototype,
    ]) {
      if (!proto) continue;
      for (const member of TRACK_19_MEMBERS) {
        expect(isOwn(proto, member)).toBe(false);
      }
    }
    expect(Object.getPrototypeOf(isolated.DocumentFragment.prototype)).toBe(
      isolated.Node.prototype,
    );
    expect(Object.getPrototypeOf(isolated.Document.prototype)).toBe(isolated.Node.prototype);
    expect(isOwn(isolated.DocumentFragment.prototype, "moveBefore")).toBe(true);
  });
});
