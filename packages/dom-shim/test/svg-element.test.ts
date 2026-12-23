// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import {
  COMMENT_NODE,
  DOCUMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  MATHML_NS,
  SVG_NS,
  TEXT_NODE,
} from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  Element,
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  InternalElementCtorToken,
  resolveElementClass,
  SVG_ELEMENT_INTERFACES,
  SVGElement,
} from "../src/element/index.js";
import { declaredElementNamespace, htmlTagOf } from "../src/element/html-tag.js";
import { SVGAnimatedLength, SVGAnimatedRect, SVGAnimatedString } from "../src/element/svg-types.js";
import {
  CommentNode,
  GenericNode,
  type NodeBase,
  TextNode,
  type WrapperInfo,
} from "../src/node-base.js";
import { resetRegistries } from "../src/registries.js";
import { setDocumentImpl, setNodeFor, setNodePeek } from "../src/state.js";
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

// The wasm DOM surface these tests touch: identities, child links, attributes and the
// create calls the shim makes. It mirrors blitz's namespace reporting, which omits the
// HTML namespace and keeps every other one.
class FakeDom {
  nodes: FakeNode[] = [];
  // Node ids the boa fast path was told to skip, as fastpathMarkSpecial records them.
  special = new Set<number>();
  bodyId = -1;
  constructor() {
    this.reset();
  }
  reset(): void {
    this.nodes = [this.node(DOCUMENT_NODE, "#document", "")];
    this.special.clear();
    this.bodyId = -1;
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
  querySelector(selector: string): number {
    return selector === "body" ? this.bodyId : -1;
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
        ns === "" || isHtml ? undefined : ns,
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
    const at = node.attributes.indexOf(name);
    if (at < 0) node.attributes.push(name, value);
    else node.attributes[at + 1] = value;
    return true;
  }
  removeAttribute(id: number, name: string): boolean {
    const node = this.nodes[id];
    if (!node) return false;
    const at = node.attributes.indexOf(name);
    if (at < 0) return true;
    node.attributes.splice(at, 2);
    return true;
  }
  appendChildNode(parent: number, child: number): void {
    const parentNode = this.nodes[parent];
    const childNode = this.nodes[child];
    if (!parentNode || !childNode) return;
    this.detach(child);
    parentNode.childIds.push(child);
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
    const walk = (nodeId: number): void => {
      for (const child of this.nodes[nodeId]?.childIds ?? []) {
        out.push(child);
        walk(child);
      }
    };
    walk(id);
    return out;
  }
  fastpathMarkSpecial(id: number): void {
    this.special.add(id);
  }
  // An element the HTML parser made: no elemNs entry, and the identity carries the namespace
  // the parser resolved (undefined for HTML, the SVG namespace inside an <svg> subtree).
  parsedElement(localName: string, namespaceURI?: string): number {
    return this.push(
      this.node(
        ELEMENT_NODE,
        namespaceURI === undefined ? localName.toUpperCase() : localName,
        localName,
        "",
        namespaceURI,
      ),
    );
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

const fakeDom = new FakeDom();
let page: DocumentImpl;
let wrappers: Map<number, NodeBase>;

function nodeFor(id: number): NodeBase | null {
  if (id < 0) return null;
  const cached = wrappers.get(id);
  if (cached) return cached;
  const info = fakeDom.nodeIdentity(id);
  if (!info) return null;
  let node: NodeBase;
  if (info.nodeType === ELEMENT_NODE) {
    // Same rule as nodeFor in src/index.ts, shared through declaredElementNamespace so the
    // harness cannot drift from production.
    const elemNsValue = declaredElementNamespace(id, info);
    const Cls = resolveElementClass(info.localName, elemNsValue);
    node = new Cls(id, info, InternalElementCtorToken);
    if (elemNsValue === SVG_NS) fakeDom.fastpathMarkSpecial(id);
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

// A typed view of an installed animated attribute, checked at runtime so the tests read like
// page code without trusting an assertion.
function animatedLength(element: object, name: string): SVGAnimatedLength {
  const value: unknown = Reflect.get(element, name);
  if (!(value instanceof SVGAnimatedLength)) {
    throw new Error(`expected ${name} to be an SVGAnimatedLength`);
  }
  return value;
}
function animatedString(element: object, name: string): SVGAnimatedString {
  const value: unknown = Reflect.get(element, name);
  if (!(value instanceof SVGAnimatedString)) {
    throw new Error(`expected ${name} to be an SVGAnimatedString`);
  }
  return value;
}
function animatedRect(element: object, name: string): SVGAnimatedRect {
  const value: unknown = Reflect.get(element, name);
  if (!(value instanceof SVGAnimatedRect)) {
    throw new Error(`expected ${name} to be an SVGAnimatedRect`);
  }
  return value;
}

function totalLength(element: object): number {
  const method: unknown = Reflect.get(element, "getTotalLength");
  if (typeof method !== "function") throw new Error("expected getTotalLength");
  const value: unknown = Reflect.apply(method, element, []);
  if (typeof value !== "number") throw new Error("expected getTotalLength to return a number");
  return value;
}

function createSvg(localName: string): SVGElement {
  const element = page.createElementNS(SVG_NS, localName);
  if (!(element instanceof SVGElement)) throw new Error(`expected an SVGElement for ${localName}`);
  return element;
}

function thrownName(fn: () => void): string {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

beforeEach(() => {
  resetRegistries();
  fakeDom.reset();
  holder.dom = fakeDom;
  wrappers = new Map();
  setNodeFor(nodeFor);
  setNodePeek((id) => wrappers.get(id) ?? null);
  page = new DocumentImpl();
  setDocumentImpl(page);
  const body = page.createElement("body");
  fakeDom.bodyId = body._id;
});

describe("SVG element interfaces", () => {
  it("rejects new SVGElement()", () => {
    expect(() => new SVGElement()).toThrow(TypeError);
    expect(() => new SVG_ELEMENT_INTERFACES.SVGRectElement()).toThrow(TypeError);
  });

  it("keeps the SVG2 inheritance chain", () => {
    expect(Object.getPrototypeOf(SVGElement.prototype)).toBe(Element.prototype);
    expect(SVGElement.prototype).not.toBeInstanceOf(HTMLElement);
    expect(SVG_ELEMENT_INTERFACES.SVGGeometryElement.prototype).toBeInstanceOf(SVGElement);
    expect(SVG_ELEMENT_INTERFACES.SVGRectElement.prototype).toBeInstanceOf(
      SVG_ELEMENT_INTERFACES.SVGGeometryElement,
    );
    expect(SVG_ELEMENT_INTERFACES.SVGTextPositioningElement.prototype).toBeInstanceOf(
      SVG_ELEMENT_INTERFACES.SVGTextContentElement,
    );
  });

  it("resolves createElementNS in the SVG namespace to the concrete interface", () => {
    const rect = page.createElementNS(SVG_NS, "rect");
    expect(rect).toBeInstanceOf(SVG_ELEMENT_INTERFACES.SVGRectElement);
    expect(rect).toBeInstanceOf(SVGElement);
    expect(rect).not.toBeInstanceOf(HTMLElement);
    expect(rect.namespaceURI).toBe(SVG_NS);

    // The parser preserves SVG's camelCase local names.
    const gradient = page.createElementNS(SVG_NS, "linearGradient");
    expect(gradient).toBeInstanceOf(SVG_ELEMENT_INTERFACES.SVGLinearGradientElement);
    expect(page.createElementNS(SVG_NS, "unknownThing")).toBeInstanceOf(SVGElement);
  });

  it("installs the IDL constants on the interface and its prototype", () => {
    const constants = Reflect.get(
      SVG_ELEMENT_INTERFACES.SVGTextContentElement,
      "LENGTHADJUST_SPACING",
    );
    expect(constants).toBe(1);
    const prototypeConstants = Reflect.get(
      SVG_ELEMENT_INTERFACES.SVGTextContentElement.prototype,
      "LENGTHADJUST_SPACINGANDGLYPHS",
    );
    expect(prototypeConstants).toBe(2);
    const descriptor = Object.getOwnPropertyDescriptor(
      SVG_ELEMENT_INTERFACES.SVGMarkerElement,
      "SVG_MARKER_ORIENT_AUTO_START_REVERSE",
    );
    // WebIDL constants are enumerable and live on the prototype too.
    expect(descriptor).toEqual({
      value: 3,
      writable: false,
      enumerable: true,
      configurable: false,
    });
    const onPrototype = Object.getOwnPropertyDescriptor(
      SVG_ELEMENT_INTERFACES.SVGMarkerElement.prototype,
      "SVG_MARKER_ORIENT_AUTO_START_REVERSE",
    );
    expect(onPrototype?.value).toBe(3);
  });
});

describe("SVG attribute accessors", () => {
  it("reads width from the attribute and writes it back", () => {
    const rect = createSvg("rect");
    expect(animatedLength(rect, "width").baseVal.value).toBe(0);

    rect.setAttribute("width", "12.5");
    expect(animatedLength(rect, "width").baseVal.value).toBe(12.5);

    animatedLength(rect, "width").baseVal.value = 25;
    expect(rect.getAttribute("width")).toBe("25");
    expect(animatedLength(rect, "width").baseVal.value).toBe(25);
  });

  it("keeps baseVal and animVal separate and animVal read-only", () => {
    const rect = createSvg("rect");
    const width = animatedLength(rect, "width");
    expect(width.baseVal).not.toBe(width.animVal);
    expect(width.baseVal.value).toBe(width.animVal.value);

    const animVal = width.animVal;
    expect(thrownName(() => (animVal.value = 1))).toBe("NoModificationAllowedError");
    expect(thrownName(() => animVal.convertToSpecifiedUnits(5))).toBe("NoModificationAllowedError");
  });

  it("reads and writes className as an SVGAnimatedString", () => {
    const svg = createSvg("svg");
    const className = animatedString(svg, "className");
    expect(className).toBeInstanceOf(SVGAnimatedString);
    expect(className.baseVal).toBe("");

    svg.setAttribute("class", "icon wide");
    expect(animatedString(svg, "className").baseVal).toBe("icon wide");
    expect(animatedString(svg, "className")).toBe(className);
  });

  it("defaults the percentage lengths the gradient and filter interfaces declare", () => {
    const gradient = createSvg("linearGradient");
    const x2 = animatedLength(gradient, "x2");
    expect(x2.baseVal.valueInSpecifiedUnits).toBe(100);
    expect(x2.baseVal.unitType).toBe(2);

    const filter = createSvg("filter");
    expect(animatedLength(filter, "x").baseVal.valueInSpecifiedUnits).toBe(-10);
    expect(animatedLength(filter, "width").baseVal.valueInSpecifiedUnits).toBe(120);
  });

  it("keeps viewBox and preserveAspectRatio on the five SVGFitToViewBox interfaces", () => {
    const svg = createSvg("svg");
    const viewBox = animatedRect(svg, "viewBox");
    expect(viewBox.baseVal.width).toBe(0);

    svg.setAttribute("viewBox", "1 2 30 40");
    expect(viewBox.baseVal.x).toBe(1);
    expect(viewBox.baseVal.width).toBe(30);
    viewBox.baseVal.x = 5;
    expect(svg.getAttribute("viewBox")).toBe("5 2 30 40");

    // An invalid value keeps the zero rectangle rather than throwing.
    svg.setAttribute("viewBox", "not a box");
    expect(viewBox.baseVal.width).toBe(0);

    for (const localName of ["symbol", "marker", "pattern", "view"]) {
      expect(Reflect.get(createSvg(localName), "preserveAspectRatio")).toBeDefined();
    }
    expect(Reflect.get(createSvg("rect"), "viewBox")).toBeUndefined();
    expect(Reflect.get(createSvg("rect"), "preserveAspectRatio")).toBeUndefined();
  });
});

describe("SVG geometry", () => {
  it("keeps getTotalLength on geometry elements only", () => {
    const rect = createSvg("rect");
    rect.setAttribute("width", "10");
    rect.setAttribute("height", "5");
    expect(totalLength(rect)).toBe(30);

    const line = createSvg("line");
    line.setAttribute("x1", "0");
    line.setAttribute("y1", "0");
    line.setAttribute("x2", "3");
    line.setAttribute("y2", "4");
    expect(totalLength(line)).toBe(5);

    // A non-geometry SVG element and an HTML element have no such method.
    expect(Reflect.get(createSvg("g"), "getTotalLength")).toBeUndefined();
    const body = page.body;
    if (body === null) throw new Error("expected a body element");
    expect(Reflect.get(body, "getTotalLength")).toBeUndefined();
    expect(() => Reflect.get(body, "getTotalLength").call(body)).toThrow(TypeError);
  });
});

describe("HTML isolation", () => {
  it("leaves HTML elements off the SVG interfaces and the fast path unchanged", () => {
    const div = page.createElement("div");
    expect(div).toBeInstanceOf(HTML_ELEMENT_INTERFACES.HTMLDivElement);
    expect(div).not.toBeInstanceOf(SVGElement);
    expect("width" in div).toBe(false);
    expect("className" in div).toBe(true);
    expect(typeof div.className).toBe("string");
    expect(fakeDom.special.has(div._id)).toBe(false);

    const anchor = page.createElement("a");
    expect(typeof anchor.href).toBe("string");
    expect(htmlTagOf(div)).toBe("div");
  });
});

describe("HTML-parsed SVG", () => {
  it("resolves an <svg><rect> subtree from the parser's namespace", () => {
    const svgId = fakeDom.parsedElement("svg", SVG_NS);
    const rectId = fakeDom.parsedElement("rect", SVG_NS);
    const svg = nodeFor(svgId);
    const rect = nodeFor(rectId);

    expect(svg).toBeInstanceOf(SVG_ELEMENT_INTERFACES.SVGSVGElement);
    expect(rect).toBeInstanceOf(SVG_ELEMENT_INTERFACES.SVGRectElement);
    // The boa fast path answers className from the tree, so an SVG node must skip it.
    expect(fakeDom.special.has(svgId)).toBe(true);
    expect(fakeDom.special.has(rectId)).toBe(true);
    // An SVG <a> is not the HTML anchor interface.
    expect(htmlTagOf(rect)).toBeNull();
    expect(htmlTagOf(nodeFor(fakeDom.parsedElement("a", SVG_NS)))).toBeNull();
    expect(htmlTagOf(nodeFor(fakeDom.parsedElement("a")))).toBe("a");
  });
});

describe("declaredElementNamespace", () => {
  // Only SVG is singled out and only MathML folds into HTML. A foreign
  // createElementNS namespace must keep its identity, or the element would be
  // wrapped as a concrete HTML interface.
  it("preserves a foreign namespace", () => {
    expect(declaredElementNamespace(999_999, { namespaceURI: "urn:example" })).toBe("urn:example");
  });

  it("folds MathML into HTML and keeps SVG", () => {
    expect(declaredElementNamespace(999_999, { namespaceURI: MATHML_NS })).toBe(HTML_NS);
    expect(declaredElementNamespace(999_999, { namespaceURI: SVG_NS })).toBe(SVG_NS);
  });

  it("defaults to HTML when the identity carries no namespace", () => {
    expect(declaredElementNamespace(999_999, {})).toBe(HTML_NS);
  });
});
