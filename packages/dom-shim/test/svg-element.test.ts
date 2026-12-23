// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeEach, describe, expect, it, vi } from "vitest";
import { HTML_NS, MATHML_NS, SVG_NS } from "../src/constants.js";
import { DocumentImpl } from "../src/document.js";
import {
  Element,
  HTML_ELEMENT_INTERFACES,
  HTMLElement,
  SVG_ELEMENT_INTERFACES,
  SVGElement,
} from "../src/element/index.js";
import { declaredElementNamespace, htmlTagOf } from "../src/element/html-tag.js";
import { SVGAnimatedLength, SVGAnimatedRect, SVGAnimatedString } from "../src/element/svg-types.js";
import type { NodeBase } from "../src/node-base.js";
import { resetRegistries } from "../src/registries.js";
import { setDocumentImpl, setNodeFor, setNodePeek } from "../src/state.js";
import { createNodeFactory, FakeDom } from "./forms-fake-dom.js";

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

const fakeDom = new FakeDom();
let page: DocumentImpl;
let wrappers: Map<number, NodeBase>;
const nodeFor = createNodeFactory(
  fakeDom,
  () => page,
  () => wrappers,
  {
    markSpecialForeign: true,
  },
);

// An element the HTML parser made: no elemNs entry, and the identity carries the namespace
// the parser resolved (undefined for HTML, the SVG namespace inside an <svg> subtree).
const parsedElement = (localName: string, namespaceURI?: string): number =>
  namespaceURI === undefined
    ? fakeDom.createElement(localName)
    : fakeDom.createElementNS(namespaceURI, localName);

// A typed view of an installed animated attribute, checked at runtime so the tests read like
// page code without trusting an assertion.
function animated<T>(element: object, name: string, ctor: new (...args: never[]) => T): T {
  const value: unknown = Reflect.get(element, name);
  if (!(value instanceof ctor)) throw new Error(`expected ${name} to be a ${ctor.name}`);
  return value as T;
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
  it("rejects construction and keeps the SVG2 inheritance chain", () => {
    expect(() => new SVGElement()).toThrow(TypeError);
    expect(() => new SVG_ELEMENT_INTERFACES.SVGRectElement()).toThrow(TypeError);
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
  it("reads and writes length attributes and keeps animVal read-only", () => {
    const rect = createSvg("rect");
    expect(animated(rect, "width", SVGAnimatedLength).baseVal.value).toBe(0);

    rect.setAttribute("width", "12.5");
    expect(animated(rect, "width", SVGAnimatedLength).baseVal.value).toBe(12.5);
    const width = animated(rect, "width", SVGAnimatedLength);
    expect(width.baseVal).not.toBe(width.animVal);
    expect(width.baseVal.value).toBe(width.animVal.value);
    width.baseVal.value = 25;
    expect(rect.getAttribute("width")).toBe("25");
    expect(animated(rect, "width", SVGAnimatedLength).baseVal.value).toBe(25);

    const animVal = width.animVal;
    expect(thrownName(() => (animVal.value = 1))).toBe("NoModificationAllowedError");
    expect(thrownName(() => animVal.convertToSpecifiedUnits(5))).toBe("NoModificationAllowedError");

    const svg = createSvg("svg");
    const className = animated(svg, "className", SVGAnimatedString);
    expect(className).toBeInstanceOf(SVGAnimatedString);
    expect(className.baseVal).toBe("");
    svg.setAttribute("class", "icon wide");
    expect(animated(svg, "className", SVGAnimatedString).baseVal).toBe("icon wide");
    expect(animated(svg, "className", SVGAnimatedString)).toBe(className);

    const gradient = createSvg("linearGradient");
    const x2 = animated(gradient, "x2", SVGAnimatedLength);
    expect(x2.baseVal.valueInSpecifiedUnits).toBe(100);
    expect(x2.baseVal.unitType).toBe(2);
    const filter = createSvg("filter");
    expect(animated(filter, "x", SVGAnimatedLength).baseVal.valueInSpecifiedUnits).toBe(-10);
    expect(animated(filter, "width", SVGAnimatedLength).baseVal.valueInSpecifiedUnits).toBe(120);
  });

  it("keeps viewBox and preserveAspectRatio on the five SVGFitToViewBox interfaces", () => {
    const svg = createSvg("svg");
    const viewBox = animated(svg, "viewBox", SVGAnimatedRect);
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
  it("leaves HTML elements off SVG interfaces and resolves parsed SVG subtrees", () => {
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

    const svgId = parsedElement("svg", SVG_NS);
    const rectId = parsedElement("rect", SVG_NS);
    const svg = nodeFor(svgId);
    const rect = nodeFor(rectId);
    expect(svg).toBeInstanceOf(SVG_ELEMENT_INTERFACES.SVGSVGElement);
    expect(rect).toBeInstanceOf(SVG_ELEMENT_INTERFACES.SVGRectElement);
    // The boa fast path answers className from the tree, so an SVG node must skip it.
    expect(fakeDom.special.has(svgId)).toBe(true);
    expect(fakeDom.special.has(rectId)).toBe(true);
    // An SVG <a> is not the HTML anchor interface.
    expect(htmlTagOf(rect)).toBeNull();
    expect(htmlTagOf(nodeFor(parsedElement("a", SVG_NS)))).toBeNull();
    expect(htmlTagOf(nodeFor(parsedElement("a")))).toBe("a");
    // Only SVG is singled out and only MathML folds into HTML. A foreign
    // createElementNS namespace must keep its identity, or the element would be
    // wrapped as a concrete HTML interface.
    expect(declaredElementNamespace(999_999, { namespaceURI: "urn:example" })).toBe("urn:example");
    expect(declaredElementNamespace(999_999, { namespaceURI: MATHML_NS })).toBe(HTML_NS);
    expect(declaredElementNamespace(999_999, { namespaceURI: SVG_NS })).toBe(SVG_NS);
    expect(declaredElementNamespace(999_999, {})).toBe(HTML_NS);
  });
});
