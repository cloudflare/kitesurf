// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Exercises the XML/DOM node interfaces and the inherited-member install.
// The wasm tree is faked only where a node constructor needs a handle.

import { describe, expect, it } from "vitest";
import { DocumentFragmentImpl, ShadowRootImpl } from "../src/collections.js";
import { CDATA_SECTION_NODE, PROCESSING_INSTRUCTION_NODE, TEXT_NODE } from "../src/constants.js";
import { DetachedDocument, DocumentImpl } from "../src/document.js";
import { Element } from "../src/element/index.js";
import { CharacterDataNode, DocumentTypeNode, NodeBase, TextNode } from "../src/node-base.js";
import {
  CDATASectionNode,
  DOMStringListImpl,
  HTMLAllCollectionImpl,
  ProcessingInstructionNode,
  installCoreDomIdlGaps,
  type CoreDomInstallTargets,
  wrapCDATASection,
} from "../src/xml-dom-nodes.js";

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

install();

function own(proto: object, name: string): PropertyDescriptor | undefined {
  return Object.getOwnPropertyDescriptor(proto, name);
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
  it("has the pinned interface shape and validates its target", () => {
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
    const empty = new ProcessingInstructionNode("target");
    expect(empty.data).toBe("");
    expect(empty.hasAttributes()).toBe(false);
    expect(empty.getAttributeNames()).toEqual([]);
    // data is [LegacyNullToEmptyString]: null writes an empty string.
    empty.data = "x";
    empty.data = null;
    expect(empty.data).toBe("");
  });
});

describe("CDATASection", () => {
  it("has the pinned interface shape, is not constructible and retypes text", () => {
    expect(CDATASectionNode.name).toBe("CDATASection");
    expect(CDATASectionNode.length).toBe(0);
    expect(Object.getPrototypeOf(CDATASectionNode)).toBe(TextNode);
    expect(Object.getPrototypeOf(CDATASectionNode.prototype)).toBe(TextNode.prototype);
    expect(() => new CDATASectionNode()).toThrow(TypeError);
    expect(() => new CDATASectionNode(Symbol("nope"))).toThrow(TypeError);
    const text = new TextNode(1, {
      nodeType: TEXT_NODE,
      nodeName: "#text",
      localName: "",
      nodeValue: "<x>",
    });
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

describe("DOMStringList and HTMLAllCollection", () => {
  it("are not constructible", () => {
    expect(() => new DOMStringListImpl()).toThrow(TypeError);
    expect(() => new DOMStringListImpl(Symbol("nope"))).toThrow(TypeError);
    expect(() => new HTMLAllCollectionImpl()).toThrow(TypeError);
  });

  it("brand-check their methods", () => {
    const calls: ReadonlyArray<readonly [(...args: unknown[]) => unknown, readonly unknown[]]> = [
      [protoMember(DOMStringListImpl.prototype, "item"), [0]],
      [protoMember(DOMStringListImpl.prototype, "contains"), ["a"]],
      [protoMember(HTMLAllCollectionImpl.prototype, "namedItem"), ["x"]],
    ];
    for (const [method, args] of calls) {
      expect(() => method.call({}, ...args)).toThrow(TypeError);
    }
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
    const data = own(CharacterDataNode.prototype, "data");
    expect(data?.get).toBeTypeOf("function");
    expect(data?.set).toBeTypeOf("function");
  });
});

describe("DocumentFragment", () => {
  it("is a Node and owns the ParentNode members", () => {
    expect(Object.getPrototypeOf(DocumentFragmentImpl)).toBe(NodeBase);
    expect(Object.getPrototypeOf(DocumentFragmentImpl.prototype)).toBe(NodeBase.prototype);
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
      expect(isOwn(DocumentFragmentImpl.prototype, name)).toBe(true);
    }
    expect(DocumentFragmentImpl.prototype.tagName).toBeUndefined();
  });
});

describe("installCoreDomIdlGaps", () => {
  it("returns the four XML/DOM interface objects and is idempotent", () => {
    const interfaces = install();
    expect(interfaces.ProcessingInstruction).toBe(ProcessingInstructionNode);
    expect(interfaces.CDATASection).toBe(CDATASectionNode);
    expect(interfaces.DOMStringList).toBe(DOMStringListImpl);
    expect(interfaces.HTMLAllCollection).toBe(HTMLAllCollectionImpl);
    const before = Object.getOwnPropertyNames(DocumentFragmentImpl.prototype).sort();
    const children = own(DocumentFragmentImpl.prototype, "children");
    install();
    install();
    expect(Object.getOwnPropertyNames(DocumentFragmentImpl.prototype).sort()).toEqual(before);
    expect(own(DocumentFragmentImpl.prototype, "children")?.get).toBe(children?.get);
  });

  it("does not define any Track 19 HTML-sanitizer member", () => {
    for (const proto of [
      Element.prototype,
      DetachedDocument.prototype,
      ShadowRootImpl.prototype,
      CharacterDataNode.prototype,
    ]) {
      for (const member of TRACK_19_MEMBERS) {
        expect(isOwn(proto, member), member).toBe(false);
      }
    }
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
  });
});
