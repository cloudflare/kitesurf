// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { beforeAll, beforeEach, expect, it } from "vitest";
import { DOMMatrix, DOMPoint } from "../src/css-typed-om.js";
import { DOMRect } from "../src/element/rect.js";
import {
  SVGElement,
  SVGGeometryElement,
  SVGGraphicsElement,
  SVGSVGElement,
  SVGTextContentElement,
  SVG_INTERFACES,
} from "../src/element/svg.js";
import type { SVGAnimatedLength, SVGAnimatedLengthList } from "../src/element/svg-values.js";
import { buildDocument } from "../src/index.js";
import { liveDocument } from "../src/state.js";
import { FakeDom } from "./fake-dom.js";

const SVG_NS = "http://www.w3.org/2000/svg";
const CHARACTER = [80, 80, 90, 80, 80, 72, 10, 12, 45];

let reads: unknown[][] = [];

// The core of a page whose SVG has two user units per pixel and stands at 8, 108.
// The page is scrolled by 100, and its text has four characters of 10 units.
class SvgDom extends FakeDom {
  private read<T>(result: T, ...args: unknown[]): T {
    reads.push(args);
    return result;
  }
  createElementNS(_ns: string, name: string): number {
    return this.createElement(name);
  }
  closestInTree(id: number, name: string): number {
    for (let at = id; at >= 0; at = this.parentId(at)) {
      if (this.nodes[at].localName === name) return at;
    }
    return -1;
  }
  svgBox(id: number): Float32Array {
    return this.read(Float32Array.of(5, 6, 20, 10), "box", id);
  }
  svgMatrix(id: number, toDocument: boolean): Float64Array {
    const place = toDocument ? [28, 118] : [20, 10];
    return this.read(Float64Array.of(2, 0, 0, 2, ...place), "matrix", id, toDocument);
  }
  svgLength(id: number, name: string, text: string): number | undefined {
    return this.read(text === "50%" ? 200 : undefined, "length", id, name, text);
  }
  svgTextLength(id: number, first: number, count: number): Float32Array {
    const length = 10 * Math.max(Math.min(count, 4 - first), 0);
    return this.read(Float32Array.of(4, length), "text", id, first, count);
  }
  svgCharacter(id: number, index: number): Float32Array {
    return this.read(Float32Array.from(index < 4 ? CHARACTER : []), "character", id, index);
  }
}

let hasLayout = true;

// The shim binds the attribute calls to the first document of the process, so the file has one
// page.
beforeAll(() => {
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- partial DomHandle fixture.
  const handle = new SvgDom() as unknown as Parameters<typeof buildDocument>[0];
  buildDocument(handle, {
    pageUrl: "https://example.test/",
    initialCookieString: "",
    getScrollOffset: () => ({ x: 0, y: 100 }),
    readGeometry: (read) => (hasLayout ? read(handle) : null),
  });
});

beforeEach(() => {
  reads = [];
  hasLayout = true;
});

function create<T>(name: string, cls: abstract new (...args: never[]) => T): T {
  const element: unknown = liveDocument().createElementNS(SVG_NS, name);
  if (!(element instanceof cls)) throw new Error(`${name} has another interface`);
  return element;
}

// The interfaces of single tags are made from a table, which has no types for their members. A
// page reads them by name too.
function member<T>(element: object, name: string): T {
  return Reflect.get(element, name);
}

function plain(value: DOMRect | DOMPoint): number[] {
  if (value instanceof DOMRect) return [value.x, value.y, value.width, value.height];
  return [value.x, value.y];
}

it("gives every element its interface and none of its members to HTML", () => {
  const path = create("path", SVGGeometryElement);
  expect(path).toBeInstanceOf(member(SVG_INTERFACES, "SVGPathElement"));
  expect(path).not.toBeInstanceOf(member(SVG_INTERFACES, "SVGRectElement"));
  expect(Object.prototype.toString.call(path)).toBe("[object SVGPathElement]");
  expect(create("filter", SVGElement)).not.toBeInstanceOf(SVGGraphicsElement);
  const html = liveDocument().createElement("div");
  expect(html).not.toBeInstanceOf(SVGElement);
  for (const name of ["x", "width", "transform", "viewBox", "getBBox", "getTotalLength"]) {
    expect(name in html, name).toBe(false);
  }
});

it("reads a box or a matrix in one call", () => {
  const rect = create("rect", SVGGraphicsElement);
  expect(plain(rect.getBBox())).toEqual([5, 6, 20, 10]);
  expect(rect.getBBox()).toBeInstanceOf(DOMRect);
  expect(rect.getCTM().toString()).toBe("matrix(2, 0, 0, 2, 20, 10)");
  expect(rect.getScreenCTM().toString()).toBe("matrix(2, 0, 0, 2, 28, 18)");
  expect(reads.map(([what]) => what)).toEqual(["box", "box", "matrix", "matrix"]);
});

it("maps a point of the viewport into an element", () => {
  const svg = create("svg", SVGSVGElement);
  const point = svg.createSVGPoint();
  point.x = 18;
  point.y = 28;
  const matrix = create("rect", SVGGraphicsElement).getScreenCTM();
  expect(plain(point.matrixTransform(matrix.inverse()))).toEqual([-5, 5]);
});

it("reads zeros while there is no layout", () => {
  hasLayout = false;
  const text = create("text", SVGTextContentElement);
  expect(plain(text.getBBox())).toEqual([0, 0, 0, 0]);
  expect(text.getComputedTextLength()).toBe(0);
  expect(text.getCTM().toString()).toBe("matrix(1, 0, 0, 1, 0, 0)");
});

it("measures the characters of a text", () => {
  const text = create("text", SVGTextContentElement);
  expect(text.getNumberOfChars()).toBe(4);
  expect(text.getComputedTextLength()).toBe(40);
  expect(text.getSubStringLength(1, 2)).toBe(20);
  expect(plain(text.getStartPositionOfChar(1))).toEqual([80, 80]);
  expect(plain(text.getEndPositionOfChar(1))).toEqual([90, 80]);
  expect(plain(text.getExtentOfChar(1))).toEqual([80, 72, 10, 12]);
  expect(text.getRotationOfChar(1)).toBe(45);
  expect(() => text.getSubStringLength(4, 1)).toThrow(DOMException);
  expect(() => text.getExtentOfChar(4)).toThrow(DOMException);
});

it("asks the core only for lengths that are no plain numbers", () => {
  const rect = create("rect", SVGGraphicsElement);
  const width = member<SVGAnimatedLength>(rect, "width").baseVal;
  expect([width.value, width.unitType]).toEqual([0, 1]);
  rect.setAttribute("width", "12.5");
  expect([width.value, width.valueAsString]).toEqual([12.5, "12.5"]);
  expect(reads).toEqual([]);
  rect.setAttribute("width", "50%");
  expect([width.value, width.valueInSpecifiedUnits, width.unitType]).toEqual([200, 50, 2]);
  expect(reads).toEqual([["length", rect._id, "width", "50%"]]);
  width.value = 7;
  expect(rect.getAttribute("width")).toBe("7");
  width.newValueSpecifiedUnits(3, 2);
  expect(rect.getAttribute("width")).toBe("2em");
});

it("takes an SVG without a size as wide as its box", () => {
  const svg = create("svg", SVGSVGElement);
  expect(member<SVGAnimatedLength>(svg, "width").baseVal.value).toBe(0);
  expect(reads).toEqual([["length", svg._id, "width", "100%"]]);
});

it("lists the positions of a text", () => {
  const text = create("text", SVGTextContentElement);
  text.setAttribute("x", "1, 2 3");
  const { baseVal } = member<SVGAnimatedLengthList>(text, "x");
  expect(Array.from(baseVal, (length) => length.value)).toEqual([1, 2, 3]);
  expect([baseVal[2].value, baseVal.length]).toEqual([3, 3]);
  baseVal.getItem(1).value = 9;
  expect(text.getAttribute("x")).toBe("1 9 3");
});

it("consolidates a transform into one matrix", () => {
  const group = create("g", SVGGraphicsElement);
  expect(group.transform.baseVal.consolidate()).toBe(null);
  group.setAttribute("transform", "translate(10,5) scale(2)");
  const matrix = group.transform.baseVal.consolidate()?.matrix;
  expect(matrix?.toString()).toBe("matrix(2, 0, 0, 2, 10, 5)");
  expect(group.getAttribute("transform")).toBe("matrix(2 0 0 2 10 5)");
});

it("moves an element through its first transform, as a drag does", () => {
  const svg = create("svg", SVGSVGElement);
  const group = create("g", SVGGraphicsElement);
  group.setAttribute("transform", "rotate(90 1 2)");
  const list = group.transform.baseVal;
  const translate = svg.createSVGTransform();
  translate.setTranslate(0, 0);
  list.insertItemBefore(translate, 0);
  expect(list[0].type).toBe(2);
  list.getItem(0).setTranslate(3, 4);
  expect(group.getAttribute("transform")).toBe("translate(3 4) rotate(90 1 2)");
  expect(list[1].angle).toBe(90);
  const corner = new DOMPoint(2, 2).matrixTransform(list[1].matrix);
  expect(plain(corner).map(Math.round)).toEqual([1, 3]);
  group.setAttribute("transform", "scale(2)");
  expect([list.length, list.getItem(0).type]).toEqual([1, 3]);
  expect(() => list.getItem(1)).toThrow(DOMException);
});

it("finds the SVGs around an element", () => {
  const outer = create("svg", SVGSVGElement);
  const inner = create("svg", SVGSVGElement);
  const group = create("g", SVGGraphicsElement);
  outer.appendChild(inner);
  inner.appendChild(group);
  expect(group.ownerSVGElement).toBe(inner);
  expect(group.nearestViewportElement).toBe(inner);
  expect(group.farthestViewportElement).toBe(outer);
  expect(outer.ownerSVGElement).toBe(null);
});

it("inverts a matrix, or says that it cannot", () => {
  const matrix = new DOMMatrix([0, 2, -4, 0, 6, 8]);
  expect(matrix.multiply(matrix.inverse()).toString()).toBe("matrix(1, 0, 0, 1, 0, 0)");
  expect([new DOMMatrix().flipX().a, new DOMMatrix().flipY().d]).toEqual([-1, -1]);
  expect(new DOMMatrix().rotateFromVector(0, 1).b).toBeCloseTo(1);
  const flat = new DOMMatrix([1, 0, 0, 0, 0, 0]).inverse();
  expect([flat.a, flat.is2D]).toEqual([NaN, false]);
  const deep = new DOMMatrix([0, 1, 0, 0, 2, 0, 0, 0, 0, 0, 4, 0, 1, 2, 3, 1]);
  const { x, y, z } = deep.inverse().transformPoint(deep.transformPoint({ x: 5, y: 6, z: 7 }));
  expect([x, y, z].map((side) => Math.round(side * 1e6) / 1e6)).toEqual([5, 6, 7]);
});
