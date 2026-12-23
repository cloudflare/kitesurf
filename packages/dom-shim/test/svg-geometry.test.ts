// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { SVG_NS } from "../src/constants.js";
import {
  SVGLength,
  SVGTransform,
  composeSvgTransformAttribute,
  createDetachedSVGLength,
  createDetachedSVGMatrix,
  createDetachedSVGNumber,
  createDetachedSVGPoint,
  createDetachedSVGTransform,
  createDetachedSVGTransformFromMatrix,
  parseSvgTransformAttribute,
  svgAnimatedAngle,
  svgAnimatedLength,
  svgAnimatedLengthList,
  svgAnimatedMarkerOrientType,
  svgAnimatedNumberList,
  svgAnimatedTransformList,
  svgPointList,
} from "../src/element/svg-types.js";
import {
  SVG_PRESENTATION_ATTRIBUTES,
  computeSvgElementBBox,
  computeSvgElementCTM,
  computeSvgElementScreenCTM,
  computeSvgElementTotalLength,
  getPathPointAtLength,
  getPathSegmentAtDistance,
  getSvgPathSegmentAtLength,
  installSvgGeometryMethods,
  isNonRenderedSvgElement,
  isPointInParsedPathFill,
  isPointInParsedPathStroke,
  isSvgPointInFill,
  isSvgPointInStroke,
  isSvgPresentationAttribute,
  parseSvgPathData,
  type SvgGeometryElementLike,
} from "../src/element/svg-geometry.js";

class FakeElement implements SvgGeometryElementLike {
  namespaceURI: string = SVG_NS;
  readonly localName: string;
  readonly attributes = new Map<string, string>();
  parentNode: unknown = null;
  readonly childNodes: FakeElement[] = [];

  constructor(localName: string, attributes: Record<string, string> = {}) {
    this.localName = localName;
    for (const [name, value] of Object.entries(attributes)) this.attributes.set(name, value);
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  setAttribute(name: string, value: string): void {
    this.attributes.set(name, String(value));
  }

  append(child: FakeElement): FakeElement {
    child.parentNode = this;
    this.childNodes.push(child);
    return child;
  }
}

class AttributeHost {
  readonly attributes = new Map<string, string>();
  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }
  setAttribute(name: string, value: string): void {
    this.attributes.set(name, String(value));
  }
}

const targets = {
  SVGGraphicsElement: { prototype: {} as Record<string, unknown> },
  SVGGeometryElement: { prototype: {} as Record<string, unknown> },
  SVGPathElement: { prototype: {} as Record<string, unknown> },
  SVGSVGElement: { prototype: {} as Record<string, unknown> },
};
installSvgGeometryMethods(targets);

const geometryProto = targets.SVGGeometryElement.prototype;
const graphicsProto = targets.SVGGraphicsElement.prototype;
const pathProto = targets.SVGPathElement.prototype;
const rootProto = targets.SVGSVGElement.prototype;

const call = (
  prototype: Record<string, unknown>,
  name: string,
  self: unknown,
  ...args: unknown[]
): unknown => {
  const method = prototype[name];
  if (typeof method !== "function") throw new Error(`${name} is not installed`);
  return Reflect.apply(method, self, args);
};

const numberFrom = (
  prototype: Record<string, unknown>,
  name: string,
  self: unknown,
  ...args: unknown[]
): number => Number(call(prototype, name, self, ...args));

const pointFrom = (
  prototype: Record<string, unknown>,
  name: string,
  self: unknown,
  ...args: unknown[]
): { readonly x: number; readonly y: number } =>
  call(prototype, name, self, ...args) as { readonly x: number; readonly y: number };

const thrownName = (fn: () => void): string => {
  try {
    fn();
  } catch (error) {
    if (error instanceof DOMException) return error.name;
    if (error instanceof Error) return error.name;
    return String(error);
  }
  throw new Error("expected the call to throw");
};

const pathElement = (d?: string): FakeElement => {
  const element = new FakeElement("path");
  if (d !== undefined) element.setAttribute("d", d);
  return element;
};

const shape = (localName: string, attributes: Record<string, string>): FakeElement =>
  new FakeElement(localName, attributes);

const totalLength = (element: FakeElement): number =>
  numberFrom(geometryProto, "getTotalLength", element);

const pointAt = (element: FakeElement, distance: number): { x: number; y: number } =>
  pointFrom(geometryProto, "getPointAtLength", element, distance);

const bboxOf = (element: FakeElement): { x: number; y: number; width: number; height: number } => {
  const rect = call(graphicsProto, "getBBox", element) as {
    x: number;
    y: number;
    width: number;
    height: number;
  };
  return { x: rect.x, y: rect.y, width: rect.width, height: rect.height };
};

describe("path data parsing", () => {
  it("parses every command family and implicit repeats", () => {
    const parsed = parseSvgPathData("M0,0 L10,0 H20 V10 C20,20 30,20 30,10 S40,0 40,10");
    expect(parsed.segments.map((segment) => segment.type)).toEqual(["M", "L", "H", "V", "C", "S"]);
    expect(parsed.segments[0].values).toEqual([0, 0]);
    expect(parsed.segments[5].values).toEqual([40, 0, 40, 10]);

    const relative = parseSvgPathData("m0,0 l10,0 q5,5 10,0 t10,0 a5,5 0 0,1 10,0 z");
    expect(relative.segments.map((segment) => segment.type)).toEqual([
      "m",
      "l",
      "q",
      "t",
      "a",
      "z",
    ]);
  });

  it("turns extra M coordinates into implicit linetos", () => {
    const parsed = parseSvgPathData("M 10,10 20,20 30,30");
    expect(parsed.segments.map((segment) => segment.type)).toEqual(["M", "L", "L"]);
    expect(parsed.segments[2].values).toEqual([30, 30]);
  });

  it("accepts consecutive signed numbers without separators", () => {
    const start = pointAt(pathElement("M 100-200 L 200-100"), 0);
    expect(start.x).toBe(100);
    expect(start.y).toBe(-200);

    const plus = pointAt(pathElement("M 50+100 L 150+200"), 0);
    expect(plus.x).toBe(50);
    expect(plus.y).toBe(100);

    const chain = pathElement("M 10-20+30-40");
    const end = pointAt(chain, totalLength(chain));
    expect(end.x).toBe(30);
    expect(end.y).toBe(-40);
  });

  it("accepts consecutive decimal numbers", () => {
    const first = pointAt(pathElement("M 0.6.5 L 10.5.6"), 0);
    expect(first.x).toBeCloseTo(0.6, 5);
    expect(first.y).toBeCloseTo(0.5, 5);

    const end = pointAt(
      pathElement("M 0.6.5 L 10.5.6"),
      totalLength(pathElement("M 0.6.5 L 10.5.6")),
    );
    expect(end.x).toBeCloseTo(10.5, 5);
    expect(end.y).toBeCloseTo(0.6, 5);

    const leading = pointAt(pathElement("M .5.6 L .7.8"), 0);
    expect(leading.x).toBeCloseTo(0.5, 5);
    expect(leading.y).toBeCloseTo(0.6, 5);

    const packed = pathElement("M 1.2.3.4.5");
    const packedStart = pointAt(packed, 0);
    expect(packedStart.x).toBeCloseTo(1.2, 5);
    expect(packedStart.y).toBeCloseTo(0.3, 5);
    const packedEnd = pointAt(packed, totalLength(packed));
    expect(packedEnd.x).toBeCloseTo(0.4, 5);
    expect(packedEnd.y).toBeCloseTo(0.5, 5);
  });

  it("accepts exponent notation", () => {
    const start = pointAt(pathElement("M 1e2,2E2"), 0);
    expect(start.x).toBe(100);
    expect(start.y).toBe(200);

    const signed = pointAt(pathElement("M 1e+2,2e+1"), 0);
    expect(signed.x).toBe(100);
    expect(signed.y).toBe(20);

    const negative = pointAt(pathElement("M 1e-1,5e-2"), 0);
    expect(negative.x).toBeCloseTo(0.1, 6);
    expect(negative.y).toBeCloseTo(0.05, 6);

    const adjacent = pointAt(pathElement("M 1e2-1e2"), 0);
    expect(adjacent.x).toBe(100);
    expect(adjacent.y).toBe(-100);
  });

  it("stops at a trailing decimal and keeps the completed segments", () => {
    const errored = pathElement("M 10,10 L 50,50 L 23.,100");
    const truncated = pathElement("M 10,10 L 50,50");
    expect(totalLength(errored)).toBe(totalLength(truncated));
    const end = pointAt(errored, totalLength(errored));
    expect(end.x).toBe(50);
    expect(end.y).toBe(50);

    expect(totalLength(pathElement("M 0,0 L 15. 20"))).toBe(0);
  });

  it("renders up to the last correctly defined segment on an error", () => {
    const errored = pathElement("M10,10 L70,10 L40,50 BOGUS L20,40");
    const truncated = pathElement("M10,10 L70,10 L40,50");
    expect(totalLength(errored)).toBe(totalLength(truncated));
    expect(bboxOf(errored)).toEqual(bboxOf(truncated));

    const odd = pathElement("M10,10 L20,20,30");
    const oddTruncated = pathElement("M10,10 L20,20");
    expect(totalLength(odd)).toBe(totalLength(oddTruncated));
    expect(bboxOf(odd)).toEqual(bboxOf(oddTruncated));

    for (const d of ["BOGUS M10,10 L70,10", "", "none", "# invalid"]) {
      const element = pathElement(d);
      expect(totalLength(element)).toBe(0);
      expect(bboxOf(element).width).toBe(0);
      expect(bboxOf(element).height).toBe(0);
    }

    const missing = pathElement();
    expect(missing.getAttribute("d")).toBeNull();
    expect(totalLength(missing)).toBe(0);

    const content = "M10,10 L70,10 L40,50 BOGUS L20,40";
    expect(pathElement(content).getAttribute("d")).toBe(content);
  });

  it("memoises parsed paths by their raw text", () => {
    const d = "M 0,0 L 10,10 L 20,0";
    expect(parseSvgPathData(d)).toBe(parseSvgPathData(d));
    expect(parseSvgPathData(d).raw).toBe(d);
    expect(parseSvgPathData(null).segments).toEqual([]);
    expect(getPathPointAtLength(parseSvgPathData(d), 0)).toEqual({ x: 0, y: 0 });
  });
});

describe("elliptical arcs", () => {
  const absolute = "M 100,100 A 50,50 0 0,1 200,100";

  it("produces a semicircle for a chord equal to the diameter", () => {
    expect(totalLength(pathElement(absolute))).toBeCloseTo(Math.PI * 50, 1);
    const end = pointAt(pathElement(absolute), totalLength(pathElement(absolute)));
    expect(end.x).toBeCloseTo(200, 1);
    expect(end.y).toBeCloseTo(100, 1);
  });

  it("matches the relative form", () => {
    const relative = "M 100,150 a 50,50 0 0,1 100,0";
    expect(totalLength(pathElement(relative))).toBeCloseTo(totalLength(pathElement(absolute)), 1);
  });

  it("bows the sweep flags in opposite directions", () => {
    const sweep0 = pathElement("M 100,250 A 50,50 0 0,0 200,250");
    const sweep1 = pathElement("M 100,250 A 50,50 0 0,1 200,250");
    const middle0 = pointAt(sweep0, totalLength(sweep0) / 2);
    const middle1 = pointAt(sweep1, totalLength(sweep1) / 2);
    expect(Math.abs(middle0.y - middle1.y)).toBeCloseTo(100, 0);
    expect(middle0.y).toBeCloseTo(300, 0);
    expect(middle1.y).toBeCloseTo(200, 0);
  });

  it("honours the large-arc flag, rotation and repeated tuples", () => {
    expect(totalLength(pathElement("M 100,200 A 50,50 0 1,1 200,200"))).toBeGreaterThan(100);
    expect(totalLength(pathElement("M 100,300 A 50,25 45 0,1 200,300"))).toBeGreaterThan(0);

    const repeated = pathElement("M 50,350 A 25,25 0 0,1 100,350 25,25 0 0,1 150,350");
    const end = pointAt(repeated, totalLength(repeated));
    expect(end.x).toBeCloseTo(150, 1);
    expect(end.y).toBeCloseTo(350, 1);
  });

  it("parses arc flags without a separator and treats a zero radius as a line", () => {
    expect(totalLength(pathElement("M 200,100 A 50,50 0 01 300,100"))).toBeGreaterThan(0);
    expect(totalLength(pathElement("M 200,150 A 50,50 0 0 1 300,150"))).toBeGreaterThan(0);
    expect(totalLength(pathElement("M 200,250 A 0,0 0 0,1 300,250"))).toBeCloseTo(100, 5);

    const negative = pathElement("M 200,300 A -50,50 0 0,1 300,300");
    const positive = pathElement("M 200,300 A 50,50 0 0,1 300,300");
    expect(totalLength(negative)).toBeCloseTo(totalLength(positive), 5);
  });
});

describe("getPathSegmentAtLength", () => {
  it("rejects non-finite distances with a TypeError", () => {
    const element = pathElement("M 0 0 L 100 0 L 100 100");
    for (const distance of [Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY]) {
      expect(thrownName(() => call(pathProto, "getPathSegmentAtLength", element, distance))).toBe(
        "TypeError",
      );
    }
  });

  it("returns null for a path with no or empty data", () => {
    expect(call(pathProto, "getPathSegmentAtLength", pathElement(), 10)).toBeNull();
    expect(call(pathProto, "getPathSegmentAtLength", pathElement(""), 10)).toBeNull();
    expect(getSvgPathSegmentAtLength(pathElement(), 10)).toBeNull();
  });

  it("returns the segment covering the distance", () => {
    const parsed = parseSvgPathData("M 0 0 L 100 0 L 100 100");
    expect(getPathSegmentAtDistance(parsed, 50)?.values).toEqual([100, 0]);
    expect(getPathSegmentAtDistance(parsed, 150)?.values).toEqual([100, 100]);
    const element = pathElement("M 0 0 L 100 0 L 100 100");
    expect(call(pathProto, "getPathSegmentAtLength", element, 150)).toMatchObject({ type: "L" });
  });
});

describe("basic shapes", () => {
  it("measures rect, circle, ellipse, line, polyline and polygon", () => {
    expect(totalLength(shape("rect", { width: "10", height: "5" }))).toBe(30);
    expect(bboxOf(shape("rect", { x: "10", y: "20", width: "30", height: "40" }))).toEqual({
      x: 10,
      y: 20,
      width: 30,
      height: 40,
    });
    expect(totalLength(shape("rect", { width: "0", height: "5" }))).toBe(0);

    expect(totalLength(shape("circle", { cx: "50", cy: "50", r: "10" }))).toBeCloseTo(
      2 * Math.PI * 10,
      1,
    );
    expect(bboxOf(shape("circle", { cx: "50", cy: "50", r: "10" }))).toEqual({
      x: 40,
      y: 40,
      width: 20,
      height: 20,
    });
    expect(totalLength(shape("circle", { r: "0" }))).toBe(0);

    expect(totalLength(shape("ellipse", { rx: "10", ry: "5" }))).toBeCloseTo(48.446, 1);
    expect(bboxOf(shape("ellipse", { cx: "0", cy: "0", rx: "10", ry: "5" }))).toEqual({
      x: -10,
      y: -5,
      width: 20,
      height: 10,
    });

    expect(totalLength(shape("line", { x1: "0", y1: "0", x2: "3", y2: "4" }))).toBe(5);

    expect(totalLength(shape("polyline", { points: "0,0 10,0 10,10" }))).toBe(20);
    expect(bboxOf(shape("polyline", { points: "0,0 10,0 10,10" }))).toEqual({
      x: 0,
      y: 0,
      width: 10,
      height: 10,
    });
    expect(totalLength(shape("polygon", { points: "0,0 10,0 10,10" }))).toBeCloseTo(34.142, 2);
  });

  it("rounds rect corners with rx and ry", () => {
    const rounded = shape("rect", { width: "20", height: "10", rx: "5", ry: "5" });
    expect(totalLength(rounded)).toBeCloseTo(20 + 2 * Math.PI * 5, 1);
    expect(bboxOf(rounded)).toEqual({ x: 0, y: 0, width: 20, height: 10 });
  });

  it("drops an odd coordinate and rejects a leading separator", () => {
    const odd = shape("polyline", { points: "10,10 70,10 40,50 20" });
    expect(svgPointList(odd, "points").numberOfItems).toBe(3);
    const oddBBox = bboxOf(odd);
    expect(oddBBox).toEqual(bboxOf(shape("polyline", { points: "10,10 70,10 40,50" })));

    const leading = shape("polyline", { points: ",10,10 70,10 40,50" });
    expect(svgPointList(leading, "points").numberOfItems).toBe(0);
    expect(thrownName(() => svgPointList(leading, "points").getItem(0))).toBe("IndexSizeError");
    expect(bboxOf(leading)).toEqual({ x: 0, y: 0, width: 0, height: 0 });

    for (const points of ["bogus 10,10", ",", "   ", ""]) {
      expect(svgPointList(shape("polygon", { points }), "points").numberOfItems).toBe(0);
    }
    expect(leading.getAttribute("points")).toBe(",10,10 70,10 40,50");
  });
});

describe("hit testing", () => {
  it("tests fill with the nonzero and evenodd rules", () => {
    const rect = shape("rect", { width: "20", height: "10" });
    expect(isSvgPointInFill(rect, { x: 10, y: 5 })).toBe(true);
    expect(isSvgPointInFill(rect, { x: 25, y: 5 })).toBe(false);

    const nested = "M0,0 L100,0 L100,100 L0,100 Z M20,20 L80,20 L80,80 L20,80 Z";
    const nonzero = pathElement(nested);
    expect(isSvgPointInFill(nonzero, { x: 50, y: 50 })).toBe(true);
    expect(isPointInParsedPathFill(parseSvgPathData(nested), { x: 50, y: 50 })).toBe(true);

    const evenodd = pathElement(nested);
    evenodd.setAttribute("fill-rule", "evenodd");
    expect(isSvgPointInFill(evenodd, { x: 50, y: 50 })).toBe(false);
    expect(isSvgPointInFill(evenodd, { x: 10, y: 10 })).toBe(true);
    expect(isPointInParsedPathFill(parseSvgPathData(nested), { x: 50, y: 50 }, "evenodd")).toBe(
      false,
    );

    const circle = shape("circle", { r: "10" });
    expect(isSvgPointInFill(circle, { x: 5, y: 5 })).toBe(true);
    expect(isSvgPointInFill(circle, { x: 9, y: 9 })).toBe(false);
    expect(isSvgPointInFill(circle)).toBe(true);
  });

  it("tests stroke against half the stroke width", () => {
    const line = shape("line", { x1: "0", y1: "0", x2: "100", y2: "0", "stroke-width": "2" });
    expect(isSvgPointInStroke(line, { x: 50, y: 1 })).toBe(true);
    expect(isSvgPointInStroke(line, { x: 50, y: 2 })).toBe(false);

    const thin = shape("line", { x1: "0", y1: "0", x2: "100", y2: "0" });
    expect(isSvgPointInStroke(thin, { x: 50, y: 0.4 })).toBe(true);
    expect(isSvgPointInStroke(thin, { x: 50, y: 0.6 })).toBe(false);
    expect(isPointInParsedPathStroke(parseSvgPathData("M0,0 L100,0"), { x: 50, y: 0.4 }, 1)).toBe(
      true,
    );
  });
});

describe("containers, bounding boxes and transforms", () => {
  it("unions child boxes and skips non-rendered children", () => {
    const group = new FakeElement("g");
    group.append(shape("rect", { x: "10", y: "20", width: "30", height: "40" }));
    expect(bboxOf(group)).toEqual({ x: 10, y: 20, width: 30, height: 40 });

    const withDefs = new FakeElement("g");
    withDefs.append(shape("rect", { x: "10", y: "20", width: "30", height: "40" }));
    const defs = withDefs.append(new FakeElement("defs"));
    defs.append(shape("rect", { width: "1000", height: "1000" }));
    expect(bboxOf(withDefs)).toEqual({ x: 10, y: 20, width: 30, height: 40 });

    const hidden = new FakeElement("g");
    hidden.append(shape("rect", { x: "10", y: "20", width: "30", height: "40" }));
    hidden.append(shape("rect", { width: "1000", height: "1000", display: "none" }));
    expect(bboxOf(hidden)).toEqual({ x: 10, y: 20, width: 30, height: 40 });

    const empty = new FakeElement("g");
    expect(computeSvgElementBBox(empty)).toEqual({ x: 0, y: 0, width: 0, height: 0 });
  });

  it("applies a child's transform to its box", () => {
    const group = new FakeElement("g");
    group.append(shape("rect", { width: "10", height: "10", transform: "translate(5,5)" }));
    expect(bboxOf(group)).toEqual({ x: 5, y: 5, width: 10, height: 10 });
  });

  it("composes nested transforms and the viewBox mapping for getCTM", () => {
    const svg = new FakeElement("svg", {
      viewBox: "0 0 100 100",
      width: "200",
      height: "200",
    });
    const group = svg.append(new FakeElement("g", { transform: "translate(10,20)" }));
    const rect = group.append(new FakeElement("rect", { transform: "scale(2)" }));

    const ctm = computeSvgElementCTM(rect);
    expect(ctm?.a).toBeCloseTo(4, 6);
    expect(ctm?.d).toBeCloseTo(4, 6);
    expect(ctm?.e).toBeCloseTo(20, 6);
    expect(ctm?.f).toBeCloseTo(40, 6);

    const installed = call(graphicsProto, "getCTM", rect) as { a: number; e: number } | null;
    expect(installed?.a).toBeCloseTo(4, 6);
    expect(installed?.e).toBeCloseTo(20, 6);

    const screen = computeSvgElementScreenCTM(rect);
    expect(screen?.a).toBeCloseTo(4, 6);
    expect(computeSvgElementCTM(rect)).toEqual(screen);
    expect(computeSvgElementCTM(new FakeElement("rect"))).toBeNull();
    expect(computeSvgElementScreenCTM(new FakeElement("rect"))).toBeNull();
  });

  it("exposes the SVG 2 presentation attribute set", () => {
    expect(isSvgPresentationAttribute("fill")).toBe(true);
    expect(isSvgPresentationAttribute("stroke-width")).toBe(true);
    expect(isSvgPresentationAttribute("transform")).toBe(true);
    expect(isSvgPresentationAttribute("data-custom")).toBe(false);
    expect(SVG_PRESENTATION_ATTRIBUTES.has("fill-rule")).toBe(true);
    expect(isNonRenderedSvgElement(new FakeElement("defs"))).toBe(true);
    expect(isNonRenderedSvgElement(new FakeElement("symbol"))).toBe(true);
    expect(isNonRenderedSvgElement(shape("rect", { display: "none" }))).toBe(true);
    expect(isNonRenderedSvgElement(shape("rect", { style: "display: none" }))).toBe(true);
    expect(isNonRenderedSvgElement(shape("rect", {}))).toBe(false);
  });
});

describe("SVGMatrix and SVGPoint math", () => {
  it("returns new matrices and leaves the receiver untouched", () => {
    const identity = createDetachedSVGMatrix();
    const translated = identity.translate(10, 20);
    expect(translated.e).toBe(10);
    expect(translated.f).toBe(20);
    expect(identity.e).toBe(0);

    const scaled = translated.scale(2);
    expect(scaled.a).toBe(2);
    expect(scaled.e).toBe(10);
    expect(scaled.f).toBe(20);

    const nonUniform = identity.scaleNonUniform(2, 3);
    expect(nonUniform.a).toBe(2);
    expect(nonUniform.d).toBe(3);

    const multiplied = createDetachedSVGMatrix({ a: 2, d: 2 }).multiply({ a: 3, d: 3 });
    expect(multiplied.a).toBe(6);
    expect(multiplied.d).toBe(6);
  });

  it("rotates, flips and skews", () => {
    const rotated = createDetachedSVGMatrix().rotate(90);
    expect(rotated.a).toBeCloseTo(0, 6);
    expect(rotated.b).toBeCloseTo(1, 6);
    expect(rotated.c).toBeCloseTo(-1, 6);

    const fromVector = createDetachedSVGMatrix().rotateFromVector(0, 1);
    expect(fromVector.b).toBeCloseTo(1, 6);

    expect(createDetachedSVGMatrix().flipX().a).toBe(-1);
    expect(createDetachedSVGMatrix().flipY().d).toBe(-1);
    expect(createDetachedSVGMatrix().skewX(45).c).toBeCloseTo(1, 6);
    expect(createDetachedSVGMatrix().skewY(45).b).toBeCloseTo(1, 6);
  });

  it("inverts a matrix and rejects a non-invertible one", () => {
    const inverse = createDetachedSVGMatrix().translate(10, 20).inverse();
    expect(inverse.e).toBe(-10);
    expect(inverse.f).toBe(-20);
    expect(thrownName(() => createDetachedSVGMatrix({ a: 1, b: 2, c: 2, d: 4 }).inverse())).toBe(
      "InvalidStateError",
    );
    expect(thrownName(() => createDetachedSVGMatrix().rotateFromVector(0, 0))).toBe(
      "InvalidStateError",
    );
    expect(thrownName(() => createDetachedSVGMatrix().skewX(90))).toBe("InvalidStateError");
    expect(thrownName(() => createDetachedSVGMatrix().skewY(180))).toBe("InvalidStateError");
  });

  it("transforms a point with a matrix or a matrix init", () => {
    const point = createDetachedSVGPoint(1, 2);
    const fromInit = point.matrixTransform({ a: 2, d: 3, e: 5, f: 7 });
    expect(fromInit.x).toBe(7);
    expect(fromInit.y).toBe(13);
    expect(point.x).toBe(1);

    const fromMatrix = point.matrixTransform(createDetachedSVGMatrix({ e: 10 }));
    expect(fromMatrix.x).toBe(11);
    expect(fromMatrix.y).toBe(2);
  });
});

describe("transform attribute parsing", () => {
  it("treats none and invalid text as the empty list", () => {
    expect(parseSvgTransformAttribute("none")).toEqual([]);
    expect(parseSvgTransformAttribute("")).toEqual([]);
    expect(parseSvgTransformAttribute("translate(,10)")).toEqual([]);
    expect(parseSvgTransformAttribute("translate(10,,20)")).toEqual([]);
    expect(parseSvgTransformAttribute("bogus(1)")).toEqual([]);
  });

  it("composes functions left to right", () => {
    const composed = composeSvgTransformAttribute("translate(10,20) scale(2)");
    expect(composed.a).toBe(2);
    expect(composed.d).toBe(2);
    expect(composed.e).toBe(10);
    expect(composed.f).toBe(20);

    const adjacent = composeSvgTransformAttribute("translate(10-20)");
    expect(adjacent.e).toBe(10);
    expect(adjacent.f).toBe(-20);

    expect(composeSvgTransformAttribute(null)).toEqual({ a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 });
  });
});

describe("SVG list identity", () => {
  const numberItem = (value: number) => {
    const item = createDetachedSVGNumber();
    item.value = value;
    return item;
  };

  it("attaches a detached item as itself across every object list", () => {
    const numberHost = new AttributeHost();
    numberHost.setAttribute("rotate", "1 2 3");
    const numbers = svgAnimatedNumberList(numberHost, "rotate").baseVal;
    const number = numberItem(42);
    expect(numbers.appendItem(number)).toBe(number);
    expect(numbers.getItem(numbers.numberOfItems - 1)).toBe(number);

    const lengthHost = new AttributeHost();
    lengthHost.setAttribute("x", "1 2 3");
    const lengths = svgAnimatedLengthList(lengthHost, "x").baseVal;
    const length = createDetachedSVGLength();
    length.value = 42;
    expect(lengths.insertItemBefore(length, 1)).toBe(length);
    expect(lengths.getItem(1)).toBe(length);

    const pointHost = new AttributeHost();
    pointHost.setAttribute("points", "1,2 3,4 5,6");
    const points = svgPointList(pointHost, "points");
    const point = createDetachedSVGPoint(42, 43);
    expect(points.replaceItem(point, 0)).toBe(point);
    expect(points.getItem(0)).toBe(point);

    const transformHost = new AttributeHost();
    transformHost.setAttribute("transform", "translate(1) translate(2) translate(3)");
    const transforms = svgAnimatedTransformList(transformHost, "transform").baseVal;
    const transform = createDetachedSVGTransform();
    transform.setTranslate(42, 0);
    expect(transforms.initialize(transform)).toBe(transform);
    expect(transforms.numberOfItems).toBe(1);
    expect(transforms.getItem(0)).toBe(transform);
  });

  it("copies an item that already belongs to a list", () => {
    const source = new AttributeHost();
    source.setAttribute("transform", "translate(1,2)");
    const sourceList = svgAnimatedTransformList(source, "transform").baseVal;
    const target = new AttributeHost();
    target.setAttribute("transform", "translate(9,9)");
    const targetList = svgAnimatedTransformList(target, "transform").baseVal;

    const held = sourceList.getItem(0);
    const returned = targetList.appendItem(held);
    expect(returned).not.toBe(held);
    expect(returned).toBe(targetList.getItem(targetList.numberOfItems - 1));
    expect(sourceList.getItem(0)).toBe(held);
  });

  it("keeps held items across same-count changes and grows", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "10 20 30");
    const list = svgAnimatedNumberList(host, "rotate").baseVal;
    const held = [list.getItem(0), list.getItem(1), list.getItem(2)];

    host.setAttribute("rotate", "40 50 60");
    expect(held.map((item) => item.value)).toEqual([40, 50, 60]);
    expect(list.getItem(0)).toBe(held[0]);

    held[0].value = 42;
    expect(list.getItem(0).value).toBe(42);

    host.setAttribute("rotate", "40 50 60 70");
    expect(list.numberOfItems).toBe(4);
    expect(held[0].value).toBe(40);
    expect(list.getItem(0)).toBe(held[0]);
  });

  it("detaches truncated items and does not reattach them on a grow", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2 3");
    const list = svgAnimatedNumberList(host, "rotate").baseVal;
    const truncated = list.getItem(2);

    host.setAttribute("rotate", "7 8");
    expect(list.numberOfItems).toBe(2);
    expect(truncated.value).toBe(3);
    truncated.value = 42;
    expect(truncated.value).toBe(42);
    expect(list.getItem(0).value).toBe(7);

    host.setAttribute("rotate", "7 8 9");
    expect(list.numberOfItems).toBe(3);
    expect(truncated.value).toBe(42);
    expect(list.getItem(2)).not.toBe(truncated);
    expect(list.getItem(2).value).toBe(9);
  });

  it("keeps the transform matrix object across a function change", () => {
    const host = new AttributeHost();
    host.setAttribute("transform", "translate(1,2)");
    const list = svgAnimatedTransformList(host, "transform").baseVal;
    const held = list.getItem(0);
    const matrix = held.matrix;

    host.setAttribute("transform", "scale(3)");
    expect(list.getItem(0)).toBe(held);
    expect(held.type).toBe(SVGTransform.SVG_TRANSFORM_SCALE);
    expect(held.matrix).toBe(matrix);
    expect(matrix.a).toBe(3);

    host.setAttribute("transform", "none");
    expect(list.numberOfItems).toBe(0);
    expect(held.matrix.e).toBe(0);
  });

  it("empties the list on an empty string and detaches every item", () => {
    const host = new AttributeHost();
    host.setAttribute("points", "1,2 3,4 5,6");
    const list = svgPointList(host, "points");
    const held = list.getItem(0);
    host.setAttribute("points", "");
    expect(list.numberOfItems).toBe(0);
    expect(held.x).toBe(1);
    held.x = 42;
    expect(list.numberOfItems).toBe(0);
    expect(held.x).toBe(42);
  });
});

describe("SVGLength percentage directionality", () => {
  const buildViewport = (): { svg: FakeElement; rect: FakeElement; circle: FakeElement } => {
    const svg = new FakeElement("svg", {
      width: "150",
      height: "50",
      viewBox: "0 0 150 50",
    });
    const rect = svg.append(new FakeElement("rect"));
    const circle = svg.append(new FakeElement("circle"));
    return { svg, rect, circle };
  };

  it("converts against the width, height or diagonal per direction", () => {
    const { rect, circle } = buildViewport();
    const x = svgAnimatedLength(rect, "x", undefined, "x").baseVal;
    x.valueAsString = "30px";
    x.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PERCENTAGE);
    expect(x.valueInSpecifiedUnits).toBe(20);
    expect(x.value).toBe(30);
    expect(x.unitType).toBe(SVGLength.SVG_LENGTHTYPE_PERCENTAGE);
    expect(rect.getAttribute("x")).toBe("20%");

    const y = svgAnimatedLength(rect, "y", undefined, "y").baseVal;
    y.valueAsString = "10px";
    y.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PERCENTAGE);
    expect(y.valueInSpecifiedUnits).toBe(20);
    expect(y.value).toBe(10);

    const width = svgAnimatedLength(rect, "width", undefined, "x").baseVal;
    width.valueAsString = "75px";
    width.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PERCENTAGE);
    expect(width.valueInSpecifiedUnits).toBe(50);

    const height = svgAnimatedLength(rect, "height", undefined, "y").baseVal;
    height.valueAsString = "25px";
    height.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PERCENTAGE);
    expect(height.valueInSpecifiedUnits).toBe(50);

    const basis = Math.hypot(150, 50) / Math.SQRT2;
    const radius = svgAnimatedLength(circle, "r", undefined, "xy").baseVal;
    radius.valueAsString = "10px";
    radius.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PERCENTAGE);
    expect(radius.valueInSpecifiedUnits).toBeCloseTo((10 / basis) * 100, 4);
    expect(radius.value).toBeCloseTo(10, 4);

    y.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PX);
    expect(y.value).toBe(10);
    expect(y.unitType).toBe(SVGLength.SVG_LENGTHTYPE_PX);
  });

  it("keeps the specified value when no viewport ancestor exists", () => {
    const host = new AttributeHost();
    host.setAttribute("x", "25%");
    const length = svgAnimatedLength(host, "x", undefined, "x").baseVal;
    expect(length.value).toBe(25);
    length.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_PX);
    expect(host.getAttribute("x")).toBe("25px");
  });

  it("serialises the shortest float32 decimal", () => {
    const host = new AttributeHost();
    const angle = svgAnimatedAngle(host, "orient").baseVal;
    angle.valueAsString = "1.57rad";
    expect(angle.valueAsString).toBe("1.57rad");

    host.setAttribute("x", "48");
    const centimetres = svgAnimatedLength(host, "x", undefined, "x").baseVal;
    centimetres.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_CM);
    expect(host.getAttribute("x")).toBe("1.27cm");

    host.setAttribute("x", "96");
    const inches = svgAnimatedLength(host, "x", undefined, "x").baseVal;
    inches.convertToSpecifiedUnits(SVGLength.SVG_LENGTHTYPE_IN);
    expect(host.getAttribute("x")).toBe("1in");
  });
});

describe("SVGMarkerElement.orientType", () => {
  it("reports keywords and angles and writes the keyword form", () => {
    const host = new AttributeHost();
    host.setAttribute("orient", "auto");
    expect(svgAnimatedMarkerOrientType(host).baseVal).toBe(1);

    host.setAttribute("orient", "auto-start-reverse");
    expect(svgAnimatedMarkerOrientType(host).baseVal).toBe(3);

    host.setAttribute("orient", "10deg");
    expect(svgAnimatedMarkerOrientType(host).baseVal).toBe(2);

    host.setAttribute("orient", "0");
    expect(svgAnimatedMarkerOrientType(host).baseVal).toBe(2);

    svgAnimatedMarkerOrientType(host).baseVal = 2;
    expect(host.getAttribute("orient")).toBe("0");
    svgAnimatedMarkerOrientType(host).baseVal = 1;
    expect(host.getAttribute("orient")).toBe("auto");
    svgAnimatedMarkerOrientType(host).baseVal = 3;
    expect(host.getAttribute("orient")).toBe("auto-start-reverse");
  });
});

describe("negative controls", () => {
  it("rejects receivers outside the SVG geometry interfaces", () => {
    const htmlDiv = new FakeElement("div");
    htmlDiv.namespaceURI = "http://www.w3.org/1999/xhtml";
    expect(thrownName(() => call(geometryProto, "getTotalLength", htmlDiv))).toBe("TypeError");
    expect(thrownName(() => call(geometryProto, "getTotalLength", new FakeElement("g")))).toBe(
      "TypeError",
    );
    expect(thrownName(() => call(geometryProto, "getTotalLength", {}))).toBe("TypeError");
    expect(thrownName(() => call(pathProto, "getPathSegmentAtLength", shape("rect", {}), 0))).toBe(
      "TypeError",
    );
    expect(thrownName(() => call(graphicsProto, "getBBox", htmlDiv))).toBe("TypeError");
    expect(computeSvgElementTotalLength(htmlDiv)).toBe(0);
  });

  it("keeps read-only animVal list mutators throwing", () => {
    const host = new AttributeHost();
    host.setAttribute("transform", "translate(1,2) scale(3)");
    const anim = svgAnimatedTransformList(host, "transform").animVal;
    expect(thrownName(() => anim.consolidate())).toBe("NoModificationAllowedError");
    expect(thrownName(() => anim.appendItem(createDetachedSVGTransformFromMatrix({ a: 2 })))).toBe(
      "NoModificationAllowedError",
    );
    expect(thrownName(() => anim.clear())).toBe("NoModificationAllowedError");
    expect(host.getAttribute("transform")).toBe("translate(1,2) scale(3)");
  });

  it("consolidates a writable transform list into one matrix", () => {
    const host = new AttributeHost();
    host.setAttribute("transform", "translate(10,20) scale(2)");
    const list = svgAnimatedTransformList(host, "transform").baseVal;
    const consolidated = list.consolidate();
    expect(consolidated).not.toBeNull();
    expect(list.numberOfItems).toBe(1);
    expect(consolidated?.type).toBe(SVGTransform.SVG_TRANSFORM_MATRIX);
    expect(consolidated?.matrix.a).toBe(2);
    expect(consolidated?.matrix.e).toBe(10);
    expect(host.getAttribute("transform")).toBe("matrix(2,0,0,2,10,20)");
    expect(list.consolidate()).toBe(list.getItem(0));
  });
});

describe("SVGSVGElement.createSVG* factories", () => {
  it("creates detached values and rejects a non-root receiver", () => {
    const svg = new FakeElement("svg");
    const number = call(rootProto, "createSVGNumber", svg) as { value: number };
    expect(number.value).toBe(0);

    const point = call(rootProto, "createSVGPoint", svg) as { x: number; y: number };
    point.x = 3;
    expect(point.x).toBe(3);

    const matrix = call(rootProto, "createSVGMatrix", svg) as { a: number; d: number };
    expect(matrix.a).toBe(1);
    expect(matrix.d).toBe(1);

    const transform = call(rootProto, "createSVGTransform", svg) as { type: number };
    expect(transform.type).toBe(SVGTransform.SVG_TRANSFORM_MATRIX);

    const fromMatrix = call(rootProto, "createSVGTransformFromMatrix", svg, {
      a: 2,
    }) as { matrix: { a: number } };
    expect(fromMatrix.matrix.a).toBe(2);

    const rect = call(rootProto, "createSVGRect", svg) as { width: number };
    expect(rect.width).toBe(0);

    const angle = call(rootProto, "createSVGAngle", svg) as { unitType: number };
    expect(angle.unitType).toBe(1);

    const length = call(rootProto, "createSVGLength", svg) as { unitType: number };
    expect(length.unitType).toBe(1);

    expect(thrownName(() => call(rootProto, "createSVGPoint", shape("rect", {})))).toBe(
      "TypeError",
    );
  });
});
