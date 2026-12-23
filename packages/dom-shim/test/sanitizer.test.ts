// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The sanitizer runs on a parsed tree, so these tests build one with a small in-memory fixture
// parser instead of the wasm DOM. The fixture implements only the members the sanitizer reads.
import { describe, expect, it, vi } from "vitest";
import { WEBIDL_RUNTIME } from "../src/idl/runtime.generated.js";
import {
  installSanitizerApi,
  MAX_STREAM_HTML_BYTES,
  Sanitizer,
  sanitizeTree,
} from "../src/sanitizer.js";

const HTML_NS = "http://www.w3.org/1999/xhtml";
const SVG_NS = "http://www.w3.org/2000/svg";
const MATHML_NS = "http://www.w3.org/1998/Math/MathML";

const ELEMENT_NODE = 1;
const TEXT_NODE = 3;
const PROCESSING_INSTRUCTION_NODE = 7;
const COMMENT_NODE = 8;
const DOCUMENT_NODE = 9;
const DOCUMENT_FRAGMENT_NODE = 11;

interface TestAttribute {
  name: string;
  localName: string;
  namespaceURI: string | null;
  value: string;
}

class TestNode {
  nodeType: number;
  nodeName: string;
  localName: string;
  namespaceURI: string | null;
  data: string;
  target: string | null = null;
  parentNode: TestNode | null = null;
  childNodes: TestNode[] = [];
  attributes: TestAttribute[] = [];

  constructor(
    nodeType: number,
    nodeName: string,
    localName: string,
    namespaceURI: string | null,
    data = "",
  ) {
    this.nodeType = nodeType;
    this.nodeName = nodeName;
    this.localName = localName;
    this.namespaceURI = namespaceURI;
    this.data = data;
  }

  get nextSibling(): TestNode | null {
    const parent = this.parentNode;
    if (parent === null) return null;
    const index = parent.childNodes.indexOf(this);
    return index >= 0 && index + 1 < parent.childNodes.length ? parent.childNodes[index + 1] : null;
  }

  getAttributeNames(): string[] {
    return this.attributes.map((attribute) => attribute.name);
  }

  getAttribute(name: string): string | null {
    for (const attribute of this.attributes) {
      if (attribute.name === name) return attribute.value;
    }
    return null;
  }

  removeAttribute(name: string): void {
    this.attributes = this.attributes.filter((attribute) => attribute.name !== name);
  }

  remove(): void {
    const parent = this.parentNode;
    if (parent !== null) parent.removeChild(this);
  }

  removeChild(node: TestNode): TestNode {
    const index = this.childNodes.indexOf(node);
    if (index >= 0) this.childNodes.splice(index, 1);
    node.parentNode = null;
    return node;
  }

  insertBefore(node: TestNode, child: TestNode | null): TestNode {
    const owner = node.parentNode;
    if (owner !== null) owner.removeChild(node);
    const index = child === null ? -1 : this.childNodes.indexOf(child);
    if (index < 0) this.childNodes.push(node);
    else this.childNodes.splice(index, 0, node);
    node.parentNode = this;
    return node;
  }

  appendChild(node: TestNode): TestNode {
    return this.insertBefore(node, null);
  }

  replaceChildren(...nodes: Array<TestNode | string>): void {
    for (const child of this.childNodes.slice()) this.removeChild(child);
    for (const node of expandNodes(nodes)) this.appendChild(node);
  }

  append(...nodes: Array<TestNode | string>): void {
    for (const node of expandNodes(nodes)) this.appendChild(node);
  }

  prepend(...nodes: Array<TestNode | string>): void {
    const first = this.childNodes.length > 0 ? this.childNodes[0] : null;
    for (const node of expandNodes(nodes)) this.insertBefore(node, first);
  }
}

class TestElement extends TestNode {
  content: TestFragment | null = null;

  declare setHTML: (input: unknown, options?: unknown) => void;
  declare appendHTML: (input: unknown, options?: unknown) => void;
  declare appendHTMLUnsafe: (input: unknown, options?: unknown) => void;
  declare prependHTML: (input: unknown, options?: unknown) => void;
  declare beforeHTML: (input: unknown, options?: unknown) => void;
  declare afterHTML: (input: unknown, options?: unknown) => void;
  declare replaceWithHTML: (input: unknown, options?: unknown) => void;
  declare streamHTML: (options?: unknown) => WritableStream<string>;
  declare streamAppendHTML: (options?: unknown) => WritableStream<string>;

  constructor(localName: string, namespaceURI: string = HTML_NS, attributes: TestAttribute[] = []) {
    super(ELEMENT_NODE, localName.toUpperCase(), localName, namespaceURI);
    this.attributes = attributes;
    if (localName === "template" && namespaceURI === HTML_NS) this.content = new TestFragment();
  }
}

class TestFragment extends TestNode {
  constructor() {
    super(DOCUMENT_FRAGMENT_NODE, "#document-fragment", "", null);
  }
}

class TestDocument extends TestNode {
  declare static parseHTML: (html: unknown, options?: unknown) => TestDocument;
  declare static parseHTMLUnsafe: (html: unknown, options?: unknown) => TestDocument;

  constructor() {
    super(DOCUMENT_NODE, "#document", "", null);
  }
}

class TestShadowRoot extends TestFragment {
  declare setHTML: (input: unknown, options?: unknown) => void;
  declare appendHTML: (input: unknown, options?: unknown) => void;
}

class TestCharacterData extends TestNode {
  declare beforeHTML: (input: unknown, options?: unknown) => void;
  declare afterHTML: (input: unknown, options?: unknown) => void;
  declare replaceWithHTML: (input: unknown, options?: unknown) => void;
  declare streamBeforeHTML: (options?: unknown) => WritableStream<string>;

  constructor(nodeType: number, nodeName: string, data: string) {
    super(nodeType, nodeName, "", null, data);
  }
}

class TestText extends TestCharacterData {
  constructor(data: string) {
    super(TEXT_NODE, "#text", data);
  }
}

class TestComment extends TestCharacterData {
  constructor(data: string) {
    super(COMMENT_NODE, "#comment", data);
  }
}

class TestProcessingInstruction extends TestCharacterData {
  constructor(target: string, data: string) {
    super(PROCESSING_INSTRUCTION_NODE, target, data);
    this.target = target;
  }
}

function expandNodes(nodes: Array<TestNode | string>): TestNode[] {
  const out: TestNode[] = [];
  for (const node of nodes) {
    const testNode: TestNode = typeof node === "string" ? new TestText(node) : node;
    if (testNode.nodeType === DOCUMENT_FRAGMENT_NODE) {
      for (const child of testNode.childNodes.slice()) out.push(child);
    } else {
      out.push(testNode);
    }
  }
  return out;
}

const VOID_ELEMENTS = new Set([
  "area",
  "base",
  "br",
  "col",
  "embed",
  "hr",
  "img",
  "input",
  "link",
  "meta",
  "source",
  "track",
  "wbr",
]);

function isSpaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d;
}

function decodeEntities(value: string): string {
  return value
    .split("&lt;")
    .join("<")
    .split("&gt;")
    .join(">")
    .split("&quot;")
    .join('"')
    .split("&#39;")
    .join("'")
    .split("&amp;")
    .join("&");
}

function parseAttributes(source: string): TestAttribute[] {
  const attributes: TestAttribute[] = [];
  let index = 0;
  while (index < source.length) {
    while (index < source.length && isSpaceCode(source.charCodeAt(index))) index++;
    if (index >= source.length) break;
    let nameEnd = index;
    while (nameEnd < source.length) {
      const code = source.charCodeAt(nameEnd);
      if (isSpaceCode(code) || code === 0x3d) break;
      nameEnd++;
    }
    const name = source.slice(index, nameEnd);
    index = nameEnd;
    while (index < source.length && isSpaceCode(source.charCodeAt(index))) index++;
    let value = "";
    if (source[index] === "=") {
      index++;
      while (index < source.length && isSpaceCode(source.charCodeAt(index))) index++;
      const quote = source[index];
      if (quote === '"' || quote === "'") {
        index++;
        const end = source.indexOf(quote, index);
        value = end < 0 ? source.slice(index) : source.slice(index, end);
        index = end < 0 ? source.length : end + 1;
      } else {
        let end = index;
        while (end < source.length && !isSpaceCode(source.charCodeAt(end))) end++;
        value = source.slice(index, end);
        index = end;
      }
    }
    if (name.length > 0) {
      attributes.push({
        name: name.toLowerCase(),
        localName: name.toLowerCase(),
        namespaceURI: null,
        value: decodeEntities(value),
      });
    }
  }
  return attributes;
}

function insertionTarget(element: TestElement): TestNode {
  return element.content ?? element;
}

function parseFragmentNodes(html: string): TestFragment {
  const root = new TestFragment();
  const stack: TestElement[] = [];
  let container: TestNode = root;
  let index = 0;

  const closeElement = (name: string): void => {
    for (let open = stack.length - 1; open >= 0; open--) {
      if (stack[open].localName === name) {
        stack.length = open;
        container = stack.length > 0 ? insertionTarget(stack[stack.length - 1]) : root;
        return;
      }
    }
  };

  while (index < html.length) {
    const lt = html.indexOf("<", index);
    if (lt < 0) {
      if (index < html.length)
        container.appendChild(new TestText(decodeEntities(html.slice(index))));
      break;
    }
    if (lt > index) container.appendChild(new TestText(decodeEntities(html.slice(index, lt))));

    if (html.startsWith("<!--", lt)) {
      const end = html.indexOf("-->", lt + 4);
      const stop = end < 0 ? html.length : end;
      container.appendChild(new TestComment(html.slice(lt + 4, stop)));
      index = end < 0 ? html.length : end + 3;
      continue;
    }
    if (html.startsWith("<![CDATA[", lt)) {
      const end = html.indexOf("]]>", lt + 9);
      const stop = end < 0 ? html.length : end;
      container.appendChild(new TestText(html.slice(lt + 9, stop)));
      index = end < 0 ? html.length : end + 3;
      continue;
    }
    if (html.startsWith("<?", lt)) {
      const end = html.indexOf("?>", lt + 2);
      const stop = end < 0 ? html.length : end;
      const body = html.slice(lt + 2, stop);
      const space = body.indexOf(" ");
      const target = space < 0 ? body : body.slice(0, space);
      const data = space < 0 ? "" : body.slice(space + 1);
      container.appendChild(new TestProcessingInstruction(target, data));
      index = end < 0 ? html.length : end + 2;
      continue;
    }
    if (html.startsWith("</", lt)) {
      const gt = html.indexOf(">", lt);
      const stop = gt < 0 ? html.length : gt;
      closeElement(
        html
          .slice(lt + 2, stop)
          .trim()
          .toLowerCase(),
      );
      index = gt < 0 ? html.length : gt + 1;
      continue;
    }

    let gt = lt + 1;
    let quote: string | null = null;
    while (gt < html.length) {
      const char = html[gt];
      if (quote !== null) {
        if (char === quote) quote = null;
      } else if (char === '"' || char === "'") {
        quote = char;
      } else if (char === ">") {
        break;
      }
      gt++;
    }
    const stop = gt >= html.length ? html.length : gt;
    let tag = html.slice(lt + 1, stop);
    const selfClosing = tag.endsWith("/");
    if (selfClosing) tag = tag.slice(0, -1);
    let nameEnd = 0;
    while (nameEnd < tag.length) {
      const code = tag.charCodeAt(nameEnd);
      if (isSpaceCode(code) || code === 0x2f) break;
      nameEnd++;
    }
    const name = tag.slice(0, nameEnd).toLowerCase();
    index = stop + 1;
    if (name.length === 0) continue;
    const parentNamespace = stack.length > 0 ? stack[stack.length - 1].namespaceURI : null;
    let namespaceURI = HTML_NS;
    if (name === "svg") namespaceURI = SVG_NS;
    else if (name === "math") namespaceURI = MATHML_NS;
    else if (parentNamespace === SVG_NS || parentNamespace === MATHML_NS) {
      namespaceURI = parentNamespace;
    }
    const element = new TestElement(name, namespaceURI, parseAttributes(tag.slice(nameEnd)));
    container.appendChild(element);
    if (!selfClosing && !VOID_ELEMENTS.has(name)) {
      stack.push(element);
      container = insertionTarget(element);
    }
  }
  return root;
}

function parseDocumentNodes(html: string): TestDocument {
  const document = new TestDocument();
  const root = new TestElement("html");
  const head = new TestElement("head");
  const body = new TestElement("body");
  root.appendChild(head);
  root.appendChild(body);
  document.appendChild(root);
  const fragment = parseFragmentNodes(html);
  for (const child of fragment.childNodes.slice()) body.appendChild(child);
  return document;
}

// The operations are installed on the fixture prototypes at runtime; the `declare` members above
// give the tests their types without a cast.
const existingSetHTMLUnsafe = function setHTMLUnsafe(): void {};
const existingGetHTML = function getHTML(): string {
  return "";
};
Object.defineProperty(TestElement.prototype, "setHTMLUnsafe", {
  value: existingSetHTMLUnsafe,
  writable: true,
  enumerable: true,
  configurable: true,
});
Object.defineProperty(TestElement.prototype, "getHTML", {
  value: existingGetHTML,
  writable: true,
  enumerable: true,
  configurable: true,
});

const installed = installSanitizerApi({
  Element: TestElement,
  Document: TestDocument,
  DocumentImpl: TestDocument,
  ShadowRoot: TestShadowRoot,
  CharacterData: TestCharacterData,
  hooks: {
    parseFragment: (_context: unknown, html: string, _scriptingOff: boolean) =>
      parseFragmentNodes(html),
    parseDocument: (html: string, _scriptingOff: boolean) => parseDocumentNodes(html),
  },
});

function escapeText(value: string): string {
  return value.split("&").join("&amp;").split("<").join("&lt;").split(">").join("&gt;");
}

function serializeAttributes(element: TestElement): string {
  let out = "";
  for (const attribute of element.attributes) out += ` ${attribute.name}="${attribute.value}"`;
  return out;
}

function childNodesForTraversal(node: TestNode): TestNode[] {
  if (node.nodeType === ELEMENT_NODE) {
    const element = node as TestElement;
    if (element.content !== null) return element.content.childNodes;
  }
  return node.childNodes;
}

function serialize(root: TestNode): string {
  const parts: string[] = [];
  const stack: Array<TestNode | string> = [root];
  while (stack.length > 0) {
    const item = stack.pop();
    if (item === undefined) continue;
    if (typeof item === "string") {
      parts.push(item);
      continue;
    }
    if (item.nodeType === COMMENT_NODE) {
      parts.push(`<!--${item.data}-->`);
      continue;
    }
    if (item.nodeType === PROCESSING_INSTRUCTION_NODE) {
      parts.push(`<?${item.target ?? ""} ${item.data}?>`);
      continue;
    }
    if (item.nodeType === TEXT_NODE) {
      parts.push(escapeText(item.data));
      continue;
    }
    if (item.nodeType === ELEMENT_NODE) {
      const element = item as TestElement;
      parts.push(`<${element.localName}${serializeAttributes(element)}>`);
      if (!VOID_ELEMENTS.has(element.localName)) {
        stack.push(`</${element.localName}>`);
        const children = childNodesForTraversal(element);
        for (let index = children.length - 1; index >= 0; index--) stack.push(children[index]);
      }
      continue;
    }
    const children = childNodesForTraversal(item);
    for (let index = children.length - 1; index >= 0; index--) stack.push(children[index]);
  }
  return parts.join("");
}

function findElements(root: TestNode, localName: string): TestElement[] {
  const found: TestElement[] = [];
  const stack: TestNode[] = [];
  const rootChildren = childNodesForTraversal(root);
  for (let index = rootChildren.length - 1; index >= 0; index--) stack.push(rootChildren[index]);
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === undefined) continue;
    if (node.nodeType === ELEMENT_NODE && (node as TestElement).localName === localName) {
      found.push(node as TestElement);
    }
    const children = childNodesForTraversal(node);
    for (let index = children.length - 1; index >= 0; index--) stack.push(children[index]);
  }
  return found;
}

function collectNodes(root: TestNode, nodeType: number): TestNode[] {
  const found: TestNode[] = [];
  const stack: TestNode[] = [root];
  while (stack.length > 0) {
    const node = stack.pop();
    if (node === undefined) continue;
    if (node.nodeType === nodeType) found.push(node);
    const children = childNodesForTraversal(node);
    for (let index = children.length - 1; index >= 0; index--) stack.push(children[index]);
  }
  return found;
}

function textOf(root: TestNode): string {
  let out = "";
  for (const node of collectNodes(root, TEXT_NODE)) out += node.data;
  return out;
}

function attributeOf(element: TestElement, name: string): string | null {
  for (const attribute of element.attributes) {
    if (attribute.name === name) return attribute.value;
  }
  return null;
}

function maxElementDepth(root: TestNode): number {
  let deepest = 0;
  const stack: Array<{ node: TestNode; depth: number }> = [{ node: root, depth: 0 }];
  while (stack.length > 0) {
    const frame = stack.pop();
    if (frame === undefined) continue;
    let depth = frame.depth;
    if (frame.node.nodeType === ELEMENT_NODE) {
      depth++;
      if (depth > deepest) deepest = depth;
    }
    const children = childNodesForTraversal(frame.node);
    for (const child of children) stack.push({ node: child, depth });
  }
  return deepest;
}

function hostWith(html: string, options?: unknown): TestElement {
  const host = new TestElement("div");
  host.setHTML(html, options);
  return host;
}

function expectOwnOperation(proto: object, name: string, length: number): void {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  expect(descriptor, `${name} is an own property`).toBeDefined();
  if (descriptor === undefined) return;
  expect(descriptor.enumerable, `${name} is enumerable`).toBe(true);
  const value: unknown = descriptor.value;
  expect(typeof value, `${name} is a function`).toBe("function");
  if (typeof value === "function") expect(value.length, `${name} length`).toBe(length);
}

describe("Sanitizer WebIDL surface", () => {
  it("exposes the Sanitizer interface object", () => {
    expect(installed.Sanitizer).toBe(Sanitizer);
    expect(Sanitizer.name).toBe("Sanitizer");
    expect(Sanitizer.length).toBe(0);
    const instance = new Sanitizer();
    expect(Object.prototype.toString.call(instance)).toBe("[object Sanitizer]");
    expect(instance).toBeInstanceOf(Sanitizer);
  });

  it("defines the 12 operations with their IDL lengths", () => {
    const lengths = WEBIDL_RUNTIME.Sanitizer.methodLengths ?? {};
    expect(Object.keys(lengths)).toHaveLength(12);
    for (const [name, length] of Object.entries(lengths)) {
      expectOwnOperation(Sanitizer.prototype, name, length);
    }
  });

  it("installs Document.parseHTML and Document.parseHTMLUnsafe with length 1", () => {
    for (const name of ["parseHTML", "parseHTMLUnsafe"]) {
      const descriptor = Object.getOwnPropertyDescriptor(TestDocument, name);
      expect(descriptor, name).toBeDefined();
      if (descriptor === undefined) continue;
      expect(descriptor.enumerable, name).toBe(true);
      const value: unknown = descriptor.value;
      expect(typeof value, name).toBe("function");
      if (typeof value === "function") expect(value.length, name).toBe(1);
    }
  });

  it("defines the 23 Element operations with their IDL lengths", () => {
    const lengths: Record<string, number> = {
      setHTML: 1,
      appendHTML: 1,
      prependHTML: 1,
      beforeHTML: 1,
      afterHTML: 1,
      replaceWithHTML: 1,
      appendHTMLUnsafe: 1,
      prependHTMLUnsafe: 1,
      beforeHTMLUnsafe: 1,
      afterHTMLUnsafe: 1,
      replaceWithHTMLUnsafe: 1,
      streamHTML: 0,
      streamAppendHTML: 0,
      streamPrependHTML: 0,
      streamBeforeHTML: 0,
      streamAfterHTML: 0,
      streamReplaceWithHTML: 0,
      streamHTMLUnsafe: 0,
      streamAppendHTMLUnsafe: 0,
      streamPrependHTMLUnsafe: 0,
      streamBeforeHTMLUnsafe: 0,
      streamAfterHTMLUnsafe: 0,
      streamReplaceWithHTMLUnsafe: 0,
    };
    expect(Object.keys(lengths)).toHaveLength(23);
    for (const [name, length] of Object.entries(lengths)) {
      expectOwnOperation(TestElement.prototype, name, length);
    }
  });

  it("defines the 11 ShadowRoot operations with their IDL lengths", () => {
    const lengths: Record<string, number> = {
      setHTML: 1,
      appendHTML: 1,
      prependHTML: 1,
      appendHTMLUnsafe: 1,
      prependHTMLUnsafe: 1,
      streamHTML: 0,
      streamAppendHTML: 0,
      streamPrependHTML: 0,
      streamHTMLUnsafe: 0,
      streamAppendHTMLUnsafe: 0,
      streamPrependHTMLUnsafe: 0,
    };
    expect(Object.keys(lengths)).toHaveLength(11);
    for (const [name, length] of Object.entries(lengths)) {
      expectOwnOperation(TestShadowRoot.prototype, name, length);
    }
  });

  it("defines the 12 CharacterData operations with their IDL lengths", () => {
    const lengths: Record<string, number> = {
      beforeHTML: 1,
      afterHTML: 1,
      replaceWithHTML: 1,
      beforeHTMLUnsafe: 1,
      afterHTMLUnsafe: 1,
      replaceWithHTMLUnsafe: 1,
      streamBeforeHTML: 0,
      streamAfterHTML: 0,
      streamReplaceWithHTML: 0,
      streamBeforeHTMLUnsafe: 0,
      streamAfterHTMLUnsafe: 0,
      streamReplaceWithHTMLUnsafe: 0,
    };
    expect(Object.keys(lengths)).toHaveLength(12);
    for (const [name, length] of Object.entries(lengths)) {
      expectOwnOperation(TestCharacterData.prototype, name, length);
    }
  });
});

describe("safe sanitization", () => {
  it("removes script, frame, plugin, base, and style elements", () => {
    for (const name of ["script", "iframe", "object", "embed", "base", "style"]) {
      const host = hostWith(`<${name}>payload</${name}><p>ok</p>`);
      expect(findElements(host, name), name).toHaveLength(0);
      expect(serialize(host), name).toContain("<p>ok</p>");
    }
  });

  it("removes unsafe elements from Document.parseHTML", () => {
    const document = TestDocument.parseHTML(
      "<p>hi</p><script>alert(1)</script><iframe src='x'></iframe>",
    );
    expect(findElements(document, "script")).toHaveLength(0);
    expect(findElements(document, "iframe")).toHaveLength(0);
    expect(serialize(document)).toContain("<p>hi</p>");
  });

  it("strips event handler attributes even on allowed elements", () => {
    const host = hostWith(`<a href="x" onerror="alert(1)" ONLOAD="alert(2)" onmouseover="x">x</a>`);
    const links = findElements(host, "a");
    expect(links).toHaveLength(1);
    expect(attributeOf(links[0], "href")).toBe("x");
    for (const attribute of links[0].attributes) {
      expect(attribute.name.startsWith("on"), attribute.name).toBe(false);
    }
  });

  it("strips obfuscated dangerous URL schemes", () => {
    const dangerous = [
      "javascript:alert(1)",
      "  JaVaScRiPt:alert(1)",
      "java\tscript:alert(1)",
      "java\nscript:alert(1)",
      "\u0001javascript:alert(1)",
    ];
    for (const value of dangerous) {
      const host = hostWith(`<a href="${value}">x</a>`);
      const links = findElements(host, "a");
      expect(links, value).toHaveLength(1);
      expect(attributeOf(links[0], "href"), value).toBeNull();
    }
  });

  it("strips a dangerous formaction on an otherwise allowed element", () => {
    const sanitizer = new Sanitizer({ attributes: ["formaction"] });
    const host = hostWith(`<button formaction="javascript:evil()">go</button>`, { sanitizer });
    const buttons = findElements(host, "button");
    expect(buttons).toHaveLength(1);
    expect(attributeOf(buttons[0], "formaction")).toBeNull();
  });

  it("safe mode overrides a permissive custom configuration", () => {
    const permissive = new Sanitizer({
      elements: ["div", "script"],
      attributes: ["onclick", "id"],
    });
    const host = hostWith(`<div id="x" onclick="alert(1)">ok</div><script>alert(2)</script>`, {
      sanitizer: permissive,
    });
    expect(findElements(host, "script")).toHaveLength(0);
    const divs = findElements(host, "div");
    expect(divs).toHaveLength(1);
    expect(attributeOf(divs[0], "id")).toBe("x");
    expect(attributeOf(divs[0], "onclick")).toBeNull();
  });

  it("sanitizes the content of an allowed template element", () => {
    const sanitizer = new Sanitizer({ elements: ["template", "b", "script"] });
    const host = hostWith(`<template><script>alert(1)</script><b>x</b></template>`, { sanitizer });
    const templates = findElements(host, "template");
    expect(templates).toHaveLength(1);
    expect(findElements(templates[0], "script")).toHaveLength(0);
    expect(findElements(templates[0], "b")).toHaveLength(1);
  });

  it("replaces replaceWithChildrenElements with their sanitized children", () => {
    const sanitizer = new Sanitizer({ replaceWithChildrenElements: ["b"] });
    const host = hostWith(`<b>hello</b>`, { sanitizer });
    expect(findElements(host, "b")).toHaveLength(0);
    expect(host.childNodes).toHaveLength(1);
    expect(host.childNodes[0].nodeType).toBe(TEXT_NODE);
    expect(textOf(host)).toBe("hello");
  });

  it("strips comments unless comments is enabled", () => {
    expect(collectNodes(hostWith("<!--secret--><p>x</p>"), COMMENT_NODE)).toHaveLength(0);
    const kept = hostWith("<!--secret-->", { sanitizer: new Sanitizer({ comments: true }) });
    expect(collectNodes(kept, COMMENT_NODE)).toHaveLength(1);
  });

  it("strips data-* attributes unless dataAttributes is enabled", () => {
    const stripped = findElements(hostWith(`<div data-token="x" title="y">ok</div>`), "div")[0];
    expect(attributeOf(stripped, "data-token")).toBeNull();
    expect(attributeOf(stripped, "title")).toBe("y");
    const kept = findElements(
      hostWith(`<div data-token="x">ok</div>`, {
        sanitizer: new Sanitizer({ elements: ["div"], attributes: [], dataAttributes: true }),
      }),
      "div",
    )[0];
    expect(attributeOf(kept, "data-token")).toBe("x");
  });

  it("strips processing instructions unless their target is allowed", () => {
    const stripped = parseFragmentNodes("<?foo data?><span>x</span>");
    sanitizeTree(stripped, { sanitizer: new Sanitizer({ elements: ["span"] }) }, false);
    expect(collectNodes(stripped, PROCESSING_INSTRUCTION_NODE)).toHaveLength(0);

    const allowed = parseFragmentNodes("<?foo data?><span>x</span>");
    const sanitizer = new Sanitizer({ elements: ["span"] });
    sanitizer.allowProcessingInstruction("foo");
    sanitizeTree(allowed, { sanitizer }, false);
    expect(collectNodes(allowed, PROCESSING_INSTRUCTION_NODE)).toHaveLength(1);
  });

  it("keeps script markup on the unsafe operations", () => {
    const host = new TestElement("div");
    host.appendHTMLUnsafe("<script>alert(1)</script>");
    expect(findElements(host, "script")).toHaveLength(1);

    const filtered = new TestElement("div");
    filtered.appendHTMLUnsafe("<script>alert(1)</script>", {
      sanitizer: new Sanitizer({ elements: ["script"] }),
    });
    expect(findElements(filtered, "script")).toHaveLength(1);
  });
});

describe("configuration validation", () => {
  it("rejects mutually exclusive keys", () => {
    expect(() => new Sanitizer({ elements: ["div"], removeElements: ["b"] })).toThrow(TypeError);
    expect(() => new Sanitizer({ attributes: ["id"], removeAttributes: ["class"] })).toThrow(
      TypeError,
    );
    expect(
      () =>
        new Sanitizer({
          processingInstructions: ["a"],
          removeProcessingInstructions: ["b"],
        }),
    ).toThrow(TypeError);
  });

  it("rejects an element entry with both attribute lists", () => {
    expect(
      () =>
        new Sanitizer({
          elements: [{ name: "div", attributes: ["id"], removeAttributes: ["class"] }],
        }),
    ).toThrow(TypeError);
  });

  it("rejects overlapping element lists", () => {
    expect(() => new Sanitizer({ elements: ["b"], replaceWithChildrenElements: ["b"] })).toThrow(
      TypeError,
    );
    expect(
      () => new Sanitizer({ removeElements: ["b"], replaceWithChildrenElements: ["b"] }),
    ).toThrow(TypeError);
  });

  it("rejects nameless entries and invalid presets", () => {
    expect(() => new Sanitizer({ elements: [{ name: "" }] })).toThrow(TypeError);
    expect(() => new Sanitizer({ attributes: [""] })).toThrow(TypeError);
    expect(() => Reflect.construct(Sanitizer, ["bogus"])).toThrow(TypeError);
    expect(() => Reflect.construct(Sanitizer, ["bogus"])).toThrow("invalid preset");
  });

  it("returns a fresh configuration copy from get()", () => {
    const sanitizer = new Sanitizer({ elements: ["div"], attributes: ["id"] });
    const first = sanitizer.get();
    first.elements?.push("script");
    first.attributes?.push({ name: "onclick", namespace: null });
    const second = sanitizer.get();
    expect(second.elements).toEqual([{ name: "div", namespace: HTML_NS, removeAttributes: [] }]);
    expect(second.attributes).toEqual([{ name: "id", namespace: null }]);
    expect(second.comments).toBe(true);
    expect(second.dataAttributes).toBe(true);
    expect(second.javascriptURLs).toBe(true);
  });

  it("removeUnsafe reports whether it changed anything", () => {
    const sanitizer = new Sanitizer({ elements: ["div", "script"], attributes: ["id", "onclick"] });
    expect(sanitizer.removeUnsafe()).toBe(true);
    expect(sanitizer.removeUnsafe()).toBe(false);
    const config = sanitizer.get();
    expect(config.elements).toEqual([{ name: "div", namespace: HTML_NS, removeAttributes: [] }]);
    expect(config.attributes).toEqual([{ name: "id", namespace: null }]);
    expect(config.javascriptURLs).toBe(false);
  });

  it("setComments, setDataAttributes, and setJavascriptURLs report changes", () => {
    const sanitizer = new Sanitizer();
    expect(sanitizer.setComments(false)).toBe(false);
    expect(sanitizer.setComments(true)).toBe(true);
    expect(sanitizer.setDataAttributes(true)).toBe(true);
    expect(sanitizer.setJavascriptURLs(true)).toBe(true);
    expect(sanitizer.setJavascriptURLs(true)).toBe(false);
  });
});

describe("insertion operations", () => {
  it("appends and prepends sanitized fragments", () => {
    const host = new TestElement("div");
    host.appendHTML("<span>one</span><script>alert(1)</script>");
    host.prependHTML("<em>zero</em>");
    expect(findElements(host, "script")).toHaveLength(0);
    expect(serialize(host)).toBe("<div><em>zero</em><span>one</span></div>");
  });

  it("replaces an element with a sanitized fragment", () => {
    const parent = new TestElement("div");
    const child = new TestElement("span");
    parent.appendChild(child);
    child.replaceWithHTML("<b>bold</b><script>alert(1)</script>");
    expect(findElements(parent, "span")).toHaveLength(0);
    expect(findElements(parent, "script")).toHaveLength(0);
    expect(serialize(parent)).toBe("<div><b>bold</b></div>");
  });

  it("streams appends and sibling insertions", async () => {
    const host = new TestElement("div");
    const appendWriter = host.streamAppendHTML().getWriter();
    await appendWriter.write("<span>tail</span>");
    await appendWriter.close();

    const text = new TestText("mid");
    host.prepend(text);
    const beforeWriter = text.streamBeforeHTML().getWriter();
    await beforeWriter.write("<em>head</em><script>x</script>");
    await beforeWriter.close();

    expect(findElements(host, "script")).toHaveLength(0);
    expect(serialize(host)).toBe("<div><em>head</em>mid<span>tail</span></div>");
  });
});

describe("bounds and negative controls", () => {
  it("sanitizes a 2500-level tree without exhausting the call stack", () => {
    const depth = 2500;
    const html = "<div>".repeat(depth) + "<script>alert(1)</script>" + "</div>".repeat(depth);
    const host = hostWith(html);
    expect(findElements(host, "script")).toHaveLength(0);
    expect(maxElementDepth(host)).toBe(depth + 1);
  });

  it("buffers streamHTML chunks and inserts them sanitized on close", async () => {
    const host = new TestElement("div");
    const writer = host.streamHTML().getWriter();
    await writer.write("<b>hi</b>");
    await writer.write("<script>alert(1)</script>");
    await writer.close();
    expect(findElements(host, "b")).toHaveLength(1);
    expect(findElements(host, "script")).toHaveLength(0);
  });

  it("validates streamHTML options eagerly", () => {
    const host = new TestElement("div");
    expect(() => host.streamHTML({ sanitizer: "bogus" })).toThrow(TypeError);
  });

  it("rejects a stream write past MAX_STREAM_HTML_BYTES", async () => {
    const host = new TestElement("div");
    const writer = host.streamHTML().getWriter();
    await expect(writer.write("a".repeat(MAX_STREAM_HTML_BYTES + 1))).rejects.toBeInstanceOf(
      RangeError,
    );
  });

  it("falls back to a minimal writable stream when the host has none", async () => {
    vi.stubGlobal("WritableStream", undefined);
    try {
      const host = new TestElement("div");
      const stream = host.streamHTML();
      expect(stream.locked).toBe(false);
      const writer = stream.getWriter();
      expect(stream.locked).toBe(true);
      await writer.write("<b>fallback</b>");
      await writer.close();
      expect(findElements(host, "b")).toHaveLength(1);
    } finally {
      vi.unstubAllGlobals();
    }
  });

  it("does not define Track 18 members or replace existing methods", () => {
    const names = ["moveBefore", "slot", "getBoxQuads", "ariaNotify", "requestFullscreen"];
    for (const name of names) {
      expect(Object.prototype.hasOwnProperty.call(TestElement.prototype, name), name).toBe(false);
      expect(Object.prototype.hasOwnProperty.call(TestShadowRoot.prototype, name), name).toBe(
        false,
      );
      expect(Object.prototype.hasOwnProperty.call(TestCharacterData.prototype, name), name).toBe(
        false,
      );
      expect(Object.prototype.hasOwnProperty.call(TestDocument, name), name).toBe(false);
    }
    expect(Reflect.get(TestElement.prototype, "setHTMLUnsafe")).toBe(existingSetHTMLUnsafe);
    expect(Reflect.get(TestElement.prototype, "getHTML")).toBe(existingGetHTML);
  });

  it("sanitizeTree defaults to safe mode", () => {
    const fragment = parseFragmentNodes("<script>x</script><p>ok</p>");
    sanitizeTree(fragment);
    const elements = collectNodes(fragment, ELEMENT_NODE).map(
      (node) => (node as TestElement).localName,
    );
    expect(elements).toEqual(["p"]);
  });

  it("inserts sanitized siblings around character data", () => {
    const host = new TestElement("div");
    const text = new TestText("x");
    host.appendChild(text);
    text.beforeHTML("<span>before</span><script>alert(1)</script>");
    text.afterHTML("<em>after</em>");
    expect(findElements(host, "script")).toHaveLength(0);
    expect(findElements(host, "span")).toHaveLength(1);
    expect(findElements(host, "em")).toHaveLength(1);
    expect(serialize(host)).toBe("<div><span>before</span>x<em>after</em></div>");
  });

  it("installs the ShadowRoot operations on the shadow root prototype", () => {
    const root = new TestShadowRoot();
    root.setHTML("<b>hi</b><script>alert(1)</script>");
    expect(findElements(root, "b")).toHaveLength(1);
    expect(findElements(root, "script")).toHaveLength(0);
  });

  it("applies options.sanitizer on setHTMLUnsafe and runs applyDeclarativeShadowRoots only after sanitizing", () => {
    const order: string[] = [];
    class LocalElement extends TestElement {}
    class LocalShadowRoot extends TestShadowRoot {}
    class LocalCharacterData extends TestText {}
    class LocalDocument extends TestDocument {}
    installSanitizerApi({
      Element: LocalElement,
      Document: LocalDocument,
      ShadowRoot: LocalShadowRoot,
      CharacterData: LocalCharacterData,
      hooks: {
        parseFragment: (_ctx, html) => {
          order.push("parse");
          return parseFragmentNodes(html);
        },
        parseDocument: (html) => parseFragmentNodes(html),
        applyDeclarativeShadowRoots: (root) => {
          // By the time applyDeclarativeShadowRoots runs, the sanitizer must already have stripped
          // disallowed elements (like <script> / <img>) from the fragment.
          const imgs = findElements(root as TestElement, "img");
          order.push(`apply:${imgs.length}`);
        },
      },
    });
    const host = new LocalElement("div");
    const setHTMLUnsafe = Reflect.get(LocalElement.prototype, "setHTMLUnsafe") as (
      html: string,
      options?: unknown,
    ) => void;
    setHTMLUnsafe.call(host, '<b>ok</b><img src="x" onerror="x=1">', {
      sanitizer: new Sanitizer({ elements: ["b"], attributes: [] }),
    });
    expect(findElements(host, "b")).toHaveLength(1);
    expect(findElements(host, "img")).toHaveLength(0);
    expect(order).toEqual(["parse", "apply:0"]);
  });

  it("parseHTMLUnsafe keeps markup unless a sanitizer is supplied", () => {
    const unsafe = TestDocument.parseHTMLUnsafe("<script>alert(1)</script>");
    expect(findElements(unsafe, "script")).toHaveLength(1);
    const filtered = TestDocument.parseHTMLUnsafe("<script>alert(1)</script>", {
      sanitizer: new Sanitizer({ elements: ["div"] }),
    });
    expect(findElements(filtered, "script")).toHaveLength(0);
  });
});
