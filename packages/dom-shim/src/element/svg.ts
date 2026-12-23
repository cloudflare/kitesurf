// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines the SVG element interfaces and wires the animated value types onto their content
// attributes. Each accessor hands the element to a svg-types factory, which caches one wrapper
// per element and attribute.

import type { WrapperInfo } from "../node-base.js";
import { ELEMENT_NODE, SVG_NS } from "../constants.js";
import { defineWebidlConstants } from "../webidl.js";
import { REFERRER_POLICY_KEYWORDS } from "./reflect.js";
import { Element, getCachedDataset } from "./element.js";
import { checkInternalConstruct } from "./html-element.js";
import {
  SVGAngle,
  svgAnimatedAngle,
  svgAnimatedEnumeration,
  svgAnimatedLength,
  svgAnimatedLengthList,
  svgAnimatedNumber,
  svgAnimatedNumberList,
  svgAnimatedPreserveAspectRatio,
  svgAnimatedRect,
  svgAnimatedString,
  svgAnimatedTransformList,
  svgPointList,
  svgStringList,
  type SvgAttributeHost,
  type SvgEnumerationSpec,
} from "./svg-types.js";

// nodeFor always passes the node's real identity; the defaults only keep `new SVGElement()`
// a TypeError from the token check rather than an argument-count error.
const EMPTY_INFO: WrapperInfo = Object.freeze({
  nodeType: ELEMENT_NODE,
  nodeName: "",
  localName: "",
  nodeValue: "",
});

type SvgElementCtor = Function & {
  new (nodeId?: number, info?: WrapperInfo, token?: symbol): SVGElement;
  readonly prototype: SVGElement;
};

// An SVG element interface is not user-constructable: only nodeFor holds the token.
// https://svgwg.org/svg2-draft/types.html#InterfaceSVGElement
class SVGElement extends Element {
  constructor(nodeId?: number, info?: WrapperInfo, token?: symbol) {
    super(nodeId ?? 0, info ?? EMPTY_INFO);
    checkInternalConstruct(token, "SVGElement");
  }
}

Object.defineProperty(SVGElement.prototype, "dataset", {
  configurable: true,
  enumerable: false,
  get(this: Element) {
    return getCachedDataset(this);
  },
});

const SVG_ELEMENT_INTERFACES: Record<string, SvgElementCtor> = { SVGElement };
const SVG_ELEMENT_CLASSES: Record<string, SvgElementCtor> = Object.create(null);

// Every subclass repeats the token check, so a hand-written subclass of any concrete
// interface is rejected too. Local names are lowercased because an HTML parse adjusts SVG
// names (foreignObject, linearGradient, textPath) but createElementNS keeps the given case.
const SVG_INTERFACE_TABLE: ReadonlyArray<readonly [string, string, string]> = [
  ["SVGGraphicsElement", "SVGElement", ""],
  ["SVGGeometryElement", "SVGGraphicsElement", ""],
  ["SVGTextContentElement", "SVGGraphicsElement", ""],
  ["SVGTextPositioningElement", "SVGTextContentElement", ""],
  ["SVGGradientElement", "SVGElement", ""],
  ["SVGComponentTransferFunctionElement", "SVGElement", ""],
  ["SVGSVGElement", "SVGElement", "svg"],
  ["SVGGElement", "SVGGraphicsElement", "g"],
  ["SVGDefsElement", "SVGGraphicsElement", "defs"],
  ["SVGSymbolElement", "SVGGraphicsElement", "symbol"],
  ["SVGUseElement", "SVGGraphicsElement", "use"],
  ["SVGImageElement", "SVGGraphicsElement", "image"],
  ["SVGForeignObjectElement", "SVGGraphicsElement", "foreignobject"],
  ["SVGAElement", "SVGGraphicsElement", "a"],
  ["SVGRectElement", "SVGGeometryElement", "rect"],
  ["SVGCircleElement", "SVGGeometryElement", "circle"],
  ["SVGEllipseElement", "SVGGeometryElement", "ellipse"],
  ["SVGLineElement", "SVGGeometryElement", "line"],
  ["SVGPolylineElement", "SVGGeometryElement", "polyline"],
  ["SVGPolygonElement", "SVGGeometryElement", "polygon"],
  ["SVGPathElement", "SVGGeometryElement", "path"],
  ["SVGTextElement", "SVGTextPositioningElement", "text"],
  ["SVGTSpanElement", "SVGTextPositioningElement", "tspan"],
  ["SVGTextPathElement", "SVGTextContentElement", "textpath"],
  ["SVGMarkerElement", "SVGElement", "marker"],
  ["SVGLinearGradientElement", "SVGGradientElement", "lineargradient"],
  ["SVGRadialGradientElement", "SVGGradientElement", "radialgradient"],
  ["SVGStopElement", "SVGElement", "stop"],
  ["SVGPatternElement", "SVGElement", "pattern"],
  ["SVGClipPathElement", "SVGElement", "clippath"],
  ["SVGMaskElement", "SVGElement", "mask"],
  ["SVGFilterElement", "SVGElement", "filter"],
  ["SVGViewElement", "SVGElement", "view"],
  ["SVGTitleElement", "SVGElement", "title"],
  ["SVGDescElement", "SVGElement", "desc"],
  ["SVGStyleElement", "SVGElement", "style"],
  ["SVGScriptElement", "SVGElement", "script"],
  ["SVGMetadataElement", "SVGElement", "metadata"],
  ["SVGSwitchElement", "SVGGraphicsElement", "switch"],
];

for (const [name, parentName, localName] of SVG_INTERFACE_TABLE) {
  const base = SVG_ELEMENT_INTERFACES[parentName];
  if (base === undefined) throw new TypeError(`Unknown SVG parent interface ${parentName}`);
  const cls = class extends base {
    constructor(nodeId?: number, info?: WrapperInfo, token?: symbol) {
      super(nodeId, info, token);
      checkInternalConstruct(token, name);
    }
  };
  Object.defineProperty(cls, "name", { value: name, configurable: true });
  Object.defineProperty(cls.prototype, Symbol.toStringTag, {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  SVG_ELEMENT_INTERFACES[name] = cls;
  if (localName !== "") SVG_ELEMENT_CLASSES[localName] = cls;
}

const svgClass = (name: string): SvgElementCtor => SVG_ELEMENT_INTERFACES[name] ?? SVGElement;

// The interface nodeFor builds for an SVG-namespace element, falling back to SVGElement.
function resolveSvgElementClass(localName: string): SvgElementCtor {
  return SVG_ELEMENT_CLASSES[String(localName || "").toLowerCase()] ?? SVGElement;
}

// An IDL attribute whose value is one animated wrapper per element and attribute.
const defineAnimatedAttribute = (
  proto: object,
  name: string,
  accessor: (element: SvgAttributeHost) => unknown,
): void => {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: SvgAttributeHost) {
      return accessor(this);
    },
  });
};

// A plain string IDL attribute reflecting a content attribute, defaulting to "".
const defineStringAttribute = (proto: object, name: string, attribute: string): void => {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: SvgAttributeHost) {
      return this.getAttribute(attribute) ?? "";
    },
    set(this: SvgAttributeHost, value: unknown) {
      this.setAttribute(attribute, String(value));
    },
  });
};

// A boolean IDL attribute, true exactly when the content attribute is present.
const defineBooleanAttribute = (proto: object, name: string, attribute: string): void => {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: SvgAttributeHost & { hasAttribute(name: string): boolean }) {
      return this.hasAttribute(attribute);
    },
    set(
      this: SvgAttributeHost & { toggleAttribute(name: string, force: boolean): boolean },
      value: unknown,
    ) {
      this.toggleAttribute(attribute, Boolean(value));
    },
  });
};

// IDL constants are frozen on both the interface object and its prototype.
// https://webidl.spec.whatwg.org/#idl-constants
const defineSvgConstants = (cls: SvgElementCtor, constants: Readonly<Record<string, number>>) => {
  defineWebidlConstants(cls, cls.prototype, constants);
};

const enumeration = (initial: number, keywords: readonly string[]): SvgEnumerationSpec => ({
  initial,
  keywords,
});

const UNIT_KEYWORDS = ["userSpaceOnUse", "objectBoundingBox"];

const SVG_GEOMETRY_LOCALS = new Set([
  "circle",
  "ellipse",
  "line",
  "path",
  "polygon",
  "polyline",
  "rect",
]);
// An HTML element named path must not receive the SVG geometry API.
const isSvgNsElement = (el: Element): boolean => String(el?.namespaceURI || "") === SVG_NS;

const PATH_TOKEN_RE = /[MmLlHhVvCcSsQqTtAaZz]|[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g;
const PATH_ARITY: Readonly<Record<string, number>> = {
  M: 2,
  m: 2,
  L: 2,
  l: 2,
  T: 2,
  t: 2,
  H: 1,
  h: 1,
  V: 1,
  v: 1,
  C: 6,
  c: 6,
  S: 4,
  s: 4,
  Q: 4,
  q: 4,
  A: 7,
  a: 7,
  Z: 0,
  z: 0,
};
const CURVE_STEPS = 16;

type PathPoint = [number, number];

// Length of the flattened curve through points, each consecutive pair a line.
function polylineOf(points: readonly PathPoint[]): number {
  let total = 0;
  let prev = points[0];
  for (let i = 1; i < points.length; i++) {
    const cur = points[i];
    if (prev === undefined || cur === undefined) break;
    total += Math.hypot(cur[0] - prev[0], cur[1] - prev[1]);
    prev = cur;
  }
  return total;
}

function cubicLength(p0: PathPoint, p1: PathPoint, p2: PathPoint, p3: PathPoint): number {
  const points: PathPoint[] = [];
  for (let i = 0; i <= CURVE_STEPS; i++) {
    const t = i / CURVE_STEPS;
    const u = 1 - t;
    const a = u * u * u;
    const b = 3 * u * u * t;
    const c = 3 * u * t * t;
    const d = t * t * t;
    points.push([
      a * p0[0] + b * p1[0] + c * p2[0] + d * p3[0],
      a * p0[1] + b * p1[1] + c * p2[1] + d * p3[1],
    ]);
  }
  return polylineOf(points);
}

// SVG 2 arc: endpoint parameterization to centre parameterization, sampled along the sweep.
function arcLength(
  p0: PathPoint,
  rx: number,
  ry: number,
  rotation: number,
  large: number,
  sweep: number,
  p1: PathPoint,
): number {
  let radiusX = Math.abs(rx);
  let radiusY = Math.abs(ry);
  if (radiusX === 0 || radiusY === 0) return Math.hypot(p1[0] - p0[0], p1[1] - p0[1]);
  const phi = (rotation * Math.PI) / 180;
  const cosPhi = Math.cos(phi);
  const sinPhi = Math.sin(phi);
  const dx = (p0[0] - p1[0]) / 2;
  const dy = (p0[1] - p1[1]) / 2;
  const x1 = cosPhi * dx + sinPhi * dy;
  const y1 = -sinPhi * dx + cosPhi * dy;
  const lambda = (x1 * x1) / (radiusX * radiusX) + (y1 * y1) / (radiusY * radiusY);
  if (lambda > 1) {
    const scale = Math.sqrt(lambda);
    radiusX *= scale;
    radiusY *= scale;
  }
  const num =
    radiusX * radiusX * radiusY * radiusY -
    radiusX * radiusX * y1 * y1 -
    radiusY * radiusY * x1 * x1;
  const den = radiusX * radiusX * y1 * y1 + radiusY * radiusY * x1 * x1;
  const factor = (large === sweep ? -1 : 1) * Math.sqrt(Math.max(0, num / den));
  const cx1 = (factor * radiusX * y1) / radiusY;
  const cy1 = (-factor * radiusY * x1) / radiusX;
  const cx = cosPhi * cx1 - sinPhi * cy1 + (p0[0] + p1[0]) / 2;
  const cy = sinPhi * cx1 + cosPhi * cy1 + (p0[1] + p1[1]) / 2;
  const angle = (ux: number, uy: number, vx: number, vy: number): number => {
    const sign = ux * vy - uy * vx < 0 ? -1 : 1;
    const dot = (ux * vx + uy * vy) / (Math.hypot(ux, uy) * Math.hypot(vx, vy));
    return sign * Math.acos(Math.min(1, Math.max(-1, dot)));
  };
  const startAngle = angle(1, 0, (x1 - cx1) / radiusX, (y1 - cy1) / radiusY);
  const delta = angle(
    (x1 - cx1) / radiusX,
    (y1 - cy1) / radiusY,
    (-x1 - cx1) / radiusX,
    (-y1 - cy1) / radiusY,
  );
  const sweepAngle =
    sweep === 0 && delta > 0
      ? delta - 2 * Math.PI
      : sweep === 1 && delta < 0
        ? delta + 2 * Math.PI
        : delta;
  const points: PathPoint[] = [];
  for (let i = 0; i <= CURVE_STEPS; i++) {
    const t = startAngle + (sweepAngle * i) / CURVE_STEPS;
    const px = radiusX * Math.cos(t);
    const py = radiusY * Math.sin(t);
    points.push([cosPhi * px - sinPhi * py + cx, sinPhi * px + cosPhi * py + cy]);
  }
  return polylineOf(points);
}

// The length of an SVG path data string, with curves and arcs flattened.
function pathDataLength(d: string): number {
  const tokens = d.match(PATH_TOKEN_RE) ?? [];
  let total = 0;
  let index = 0;
  let command = "";
  let x = 0;
  let y = 0;
  let startX = 0;
  let startY = 0;
  let lastControlX = 0;
  let lastControlY = 0;
  let lastWasCubic = false;
  let lastWasQuad = false;
  const number = (): number => {
    const value = Number(tokens[index++] ?? "");
    return Number.isFinite(value) ? value : 0;
  };
  while (index < tokens.length) {
    const next = tokens[index] ?? "";
    if (PATH_ARITY[next] !== undefined) {
      command = next;
      index++;
    } else if (command === "") {
      index++;
      continue;
    }
    if (command === "Z" || command === "z") {
      total += Math.hypot(startX - x, startY - y);
      x = startX;
      y = startY;
      lastWasCubic = false;
      lastWasQuad = false;
      command = "";
      continue;
    }
    const relative = command === command.toLowerCase();
    const upper = command.toUpperCase();
    if (upper === "M") {
      const nx = number() + (relative ? x : 0);
      const ny = number() + (relative ? y : 0);
      x = nx;
      y = ny;
      startX = x;
      startY = y;
      command = relative ? "l" : "L";
      lastWasCubic = false;
      lastWasQuad = false;
    } else if (upper === "L") {
      const nx = number() + (relative ? x : 0);
      const ny = number() + (relative ? y : 0);
      total += Math.hypot(nx - x, ny - y);
      x = nx;
      y = ny;
      lastWasCubic = false;
      lastWasQuad = false;
    } else if (upper === "H") {
      const nx = number() + (relative ? x : 0);
      total += Math.abs(nx - x);
      x = nx;
      lastWasCubic = false;
      lastWasQuad = false;
    } else if (upper === "V") {
      const ny = number() + (relative ? y : 0);
      total += Math.abs(ny - y);
      y = ny;
      lastWasCubic = false;
      lastWasQuad = false;
    } else if (upper === "C" || upper === "S") {
      const cubic = upper === "C";
      const x1 = cubic ? number() + (relative ? x : 0) : lastWasCubic ? 2 * x - lastControlX : x;
      const y1 = cubic ? number() + (relative ? y : 0) : lastWasCubic ? 2 * y - lastControlY : y;
      const x2 = number() + (relative ? x : 0);
      const y2 = number() + (relative ? y : 0);
      const nx = number() + (relative ? x : 0);
      const ny = number() + (relative ? y : 0);
      total += cubicLength([x, y], [x1, y1], [x2, y2], [nx, ny]);
      lastControlX = x2;
      lastControlY = y2;
      x = nx;
      y = ny;
      lastWasCubic = true;
      lastWasQuad = false;
    } else if (upper === "Q" || upper === "T") {
      const quad = upper === "Q";
      const cx = quad ? number() + (relative ? x : 0) : lastWasQuad ? 2 * x - lastControlX : x;
      const cy = quad ? number() + (relative ? y : 0) : lastWasQuad ? 2 * y - lastControlY : y;
      const nx = number() + (relative ? x : 0);
      const ny = number() + (relative ? y : 0);
      total += cubicLength(
        [x, y],
        [x + (2 / 3) * (cx - x), y + (2 / 3) * (cy - y)],
        [nx + (2 / 3) * (cx - nx), ny + (2 / 3) * (cy - ny)],
        [nx, ny],
      );
      lastControlX = cx;
      lastControlY = cy;
      x = nx;
      y = ny;
      lastWasQuad = true;
      lastWasCubic = false;
    } else if (upper === "A") {
      const rx = number();
      const ry = number();
      const rotation = number();
      const large = number() === 0 ? 0 : 1;
      const sweep = number() === 0 ? 0 : 1;
      const nx = number() + (relative ? x : 0);
      const ny = number() + (relative ? y : 0);
      total += arcLength([x, y], rx, ry, rotation, large, sweep, [nx, ny]);
      x = nx;
      y = ny;
      lastWasCubic = false;
      lastWasQuad = false;
    } else {
      index++;
    }
  }
  return total;
}

// SVGGeometryElement keeps the receiver checks the old Element-wide method had, so an
// element reached through a borrowed prototype still throws.
Object.defineProperty(svgClass("SVGGeometryElement").prototype, "getTotalLength", {
  writable: true,
  enumerable: true,
  configurable: true,
  value: function getTotalLength(this: Element) {
    if (
      !isSvgNsElement(this) ||
      !SVG_GEOMETRY_LOCALS.has(String(this.localName || "").toLowerCase())
    ) {
      throw new TypeError("getTotalLength is only defined on SVG geometry elements");
    }
    const num = (name: string, fallback = 0): number => {
      const raw = this.getAttribute(name);
      if (raw === null) return fallback;
      const value = parseFloat(raw);
      return Number.isFinite(value) ? value : fallback;
    };
    const points = (): Array<[number, number]> => {
      const raw = String(this.getAttribute("points") || "").trim();
      if (raw === "") return [];
      const parts = raw.split(/[\s,]+/).map((v: string) => parseFloat(v));
      const out: Array<[number, number]> = [];
      for (let i = 0; i + 1 < parts.length; i += 2) {
        const x = parts[i];
        const y = parts[i + 1];
        if (x !== undefined && y !== undefined && Number.isFinite(x) && Number.isFinite(y))
          out.push([x, y]);
      }
      return out;
    };
    const polylineLength = (pts: Array<[number, number]>, close: boolean): number => {
      let total = 0;
      for (let i = 1; i < pts.length; i++) {
        const point = pts[i];
        const before = pts[i - 1];
        if (point === undefined || before === undefined) continue;
        total += Math.hypot(point[0] - before[0], point[1] - before[1]);
      }
      const firstPoint = pts[0];
      const lastPoint = pts[pts.length - 1];
      if (close && pts.length > 2 && firstPoint !== undefined && lastPoint !== undefined) {
        total += Math.hypot(firstPoint[0] - lastPoint[0], firstPoint[1] - lastPoint[1]);
      }
      return total;
    };

    switch (String(this.localName).toLowerCase()) {
      case "circle": {
        const radius = num("r");
        return radius > 0 ? 2 * Math.PI * radius : 0;
      }
      case "ellipse": {
        const rx = num("rx");
        const ry = num("ry");
        if (rx <= 0 || ry <= 0) return 0;
        const h = ((rx - ry) * (rx - ry)) / ((rx + ry) * (rx + ry));
        return Math.PI * (rx + ry) * (1 + (3 * h) / (10 + Math.sqrt(4 - 3 * h)));
      }
      case "line":
        return Math.hypot(num("x2") - num("x1"), num("y2") - num("y1"));
      case "rect": {
        const width = num("width");
        const height = num("height");
        return width > 0 && height > 0 ? 2 * (width + height) : 0;
      }
      case "polyline":
        return polylineLength(points(), false);
      case "polygon":
        return polylineLength(points(), true);
      case "path":
        return pathDataLength(String(this.getAttribute("d") || ""));
      default:
        return 0;
    }
  },
});

// SVGFitToViewBox: the five interfaces that carry viewBox and preserveAspectRatio.
for (const name of [
  "SVGSVGElement",
  "SVGSymbolElement",
  "SVGMarkerElement",
  "SVGPatternElement",
  "SVGViewElement",
]) {
  const proto = svgClass(name).prototype;
  // Keep this attribute-backed because usvg reads viewBox during its next snapshot.
  defineAnimatedAttribute(proto, "viewBox", (el) => svgAnimatedRect(el, "viewBox"));
  defineAnimatedAttribute(proto, "preserveAspectRatio", (el) =>
    svgAnimatedPreserveAspectRatio(el, "preserveAspectRatio"),
  );
}

const ANIMATED_STRING_ATTRIBUTES: ReadonlyArray<readonly [string, string, string]> = [
  ["SVGElement", "className", "class"],
  ["SVGAElement", "target", "target"],
  ["SVGAElement", "href", "href"],
  ["SVGScriptElement", "href", "href"],
];
for (const [element, name, attribute] of ANIMATED_STRING_ATTRIBUTES) {
  defineAnimatedAttribute(svgClass(element).prototype, name, (el) =>
    svgAnimatedString(el, attribute),
  );
}

// SVGGraphicsElement
defineAnimatedAttribute(svgClass("SVGGraphicsElement").prototype, "transform", (el) =>
  svgAnimatedTransformList(el, "transform"),
);
// SVGTests: plain string lists, not an animated wrapper.
for (const name of ["requiredExtensions", "systemLanguage"]) {
  defineAnimatedAttribute(svgClass("SVGGraphicsElement").prototype, name, (el) =>
    svgStringList(el, name),
  );
}

const ANIMATED_NUMBER_ATTRIBUTES: ReadonlyArray<readonly [string, string]> = [
  ["SVGGeometryElement", "pathLength"],
  ["SVGStopElement", "offset"],
];
for (const [element, name] of ANIMATED_NUMBER_ATTRIBUTES) {
  defineAnimatedAttribute(svgClass(element).prototype, name, (el) =>
    svgAnimatedNumber(el, name, 0),
  );
}

// Initial values are [value, unit] with 1 = number and 2 = percentage.
const LENGTH_ATTRIBUTES: ReadonlyArray<readonly [string, string, number, number]> = [
  ["SVGSVGElement", "x", 0, 1],
  ["SVGSVGElement", "y", 0, 1],
  ["SVGSVGElement", "width", 100, 2],
  ["SVGSVGElement", "height", 100, 2],
  ["SVGUseElement", "x", 0, 1],
  ["SVGUseElement", "y", 0, 1],
  ["SVGUseElement", "width", 0, 1],
  ["SVGUseElement", "height", 0, 1],
  ["SVGForeignObjectElement", "x", 0, 1],
  ["SVGForeignObjectElement", "y", 0, 1],
  ["SVGForeignObjectElement", "width", 0, 1],
  ["SVGForeignObjectElement", "height", 0, 1],
  ["SVGImageElement", "x", 0, 1],
  ["SVGImageElement", "y", 0, 1],
  ["SVGImageElement", "width", 0, 1],
  ["SVGImageElement", "height", 0, 1],
  ["SVGRectElement", "x", 0, 1],
  ["SVGRectElement", "y", 0, 1],
  ["SVGRectElement", "width", 0, 1],
  ["SVGRectElement", "height", 0, 1],
  ["SVGRectElement", "rx", 0, 1],
  ["SVGRectElement", "ry", 0, 1],
  ["SVGCircleElement", "cx", 0, 1],
  ["SVGCircleElement", "cy", 0, 1],
  ["SVGCircleElement", "r", 0, 1],
  ["SVGEllipseElement", "cx", 0, 1],
  ["SVGEllipseElement", "cy", 0, 1],
  ["SVGEllipseElement", "rx", 0, 1],
  ["SVGEllipseElement", "ry", 0, 1],
  ["SVGLineElement", "x1", 0, 1],
  ["SVGLineElement", "y1", 0, 1],
  ["SVGLineElement", "x2", 0, 1],
  ["SVGLineElement", "y2", 0, 1],
  ["SVGTextContentElement", "textLength", 0, 1],
  ["SVGTextPathElement", "startOffset", 0, 1],
  ["SVGMarkerElement", "refX", 0, 1],
  ["SVGMarkerElement", "refY", 0, 1],
  ["SVGMarkerElement", "markerWidth", 3, 1],
  ["SVGMarkerElement", "markerHeight", 3, 1],
  ["SVGLinearGradientElement", "x1", 0, 2],
  ["SVGLinearGradientElement", "y1", 0, 2],
  ["SVGLinearGradientElement", "x2", 100, 2],
  ["SVGLinearGradientElement", "y2", 0, 2],
  ["SVGRadialGradientElement", "cx", 50, 2],
  ["SVGRadialGradientElement", "cy", 50, 2],
  ["SVGRadialGradientElement", "r", 50, 2],
  ["SVGRadialGradientElement", "fx", 50, 2],
  ["SVGRadialGradientElement", "fy", 50, 2],
  ["SVGRadialGradientElement", "fr", 0, 2],
  ["SVGPatternElement", "x", 0, 1],
  ["SVGPatternElement", "y", 0, 1],
  ["SVGPatternElement", "width", 0, 1],
  ["SVGPatternElement", "height", 0, 1],
  ["SVGMaskElement", "x", -10, 2],
  ["SVGMaskElement", "y", -10, 2],
  ["SVGMaskElement", "width", 120, 2],
  ["SVGMaskElement", "height", 120, 2],
  ["SVGFilterElement", "x", -10, 2],
  ["SVGFilterElement", "y", -10, 2],
  ["SVGFilterElement", "width", 120, 2],
  ["SVGFilterElement", "height", 120, 2],
];
for (const [element, name, value, unit] of LENGTH_ATTRIBUTES) {
  const initial = { value, unit };
  defineAnimatedAttribute(svgClass(element).prototype, name, (el) =>
    svgAnimatedLength(el, name, initial),
  );
}

const ENUMERATION_ATTRIBUTES: ReadonlyArray<readonly [string, string, number, readonly string[]]> =
  [
    ["SVGTextContentElement", "lengthAdjust", 1, ["spacing", "spacingAndGlyphs"]],
    ["SVGTextPathElement", "method", 1, ["align", "stretch"]],
    ["SVGTextPathElement", "spacing", 2, ["auto", "exact"]],
    ["SVGTextPathElement", "side", 1, ["left", "right"]],
    ["SVGMarkerElement", "markerUnits", 2, ["userSpaceOnUse", "strokeWidth"]],
    ["SVGMarkerElement", "orientType", 2, ["auto", "angle", "auto-start-reverse"]],
    ["SVGGradientElement", "gradientUnits", 2, UNIT_KEYWORDS],
    ["SVGGradientElement", "spreadMethod", 1, ["pad", "reflect", "repeat"]],
    ["SVGPatternElement", "patternUnits", 2, UNIT_KEYWORDS],
    ["SVGPatternElement", "patternContentUnits", 1, UNIT_KEYWORDS],
    ["SVGClipPathElement", "clipPathUnits", 1, UNIT_KEYWORDS],
    ["SVGMaskElement", "maskUnits", 2, UNIT_KEYWORDS],
    ["SVGMaskElement", "maskContentUnits", 1, UNIT_KEYWORDS],
    ["SVGFilterElement", "filterUnits", 2, UNIT_KEYWORDS],
    ["SVGFilterElement", "primitiveUnits", 1, UNIT_KEYWORDS],
  ];
for (const [element, name, initial, keywords] of ENUMERATION_ATTRIBUTES) {
  const spec = enumeration(initial, keywords);
  defineAnimatedAttribute(svgClass(element).prototype, name, (el) =>
    svgAnimatedEnumeration(el, name, spec),
  );
}

const TRANSFORM_ATTRIBUTES: ReadonlyArray<readonly [string, string]> = [
  ["SVGGradientElement", "gradientTransform"],
  ["SVGPatternElement", "patternTransform"],
  ["SVGClipPathElement", "transform"],
];
for (const [element, name] of TRANSFORM_ATTRIBUTES) {
  defineAnimatedAttribute(svgClass(element).prototype, name, (el) =>
    svgAnimatedTransformList(el, name),
  );
}

const STRING_ATTRIBUTES: ReadonlyArray<readonly [string, string]> = [
  ["SVGAElement", "download"],
  ["SVGAElement", "rel"],
  ["SVGAElement", "hreflang"],
  ["SVGAElement", "type"],
  ["SVGAElement", "text"],
  ["SVGStyleElement", "type"],
  ["SVGStyleElement", "media"],
  ["SVGStyleElement", "title"],
  ["SVGScriptElement", "type"],
];
for (const [element, name] of STRING_ATTRIBUTES) {
  defineStringAttribute(svgClass(element).prototype, name, name);
}

const BOOLEAN_ATTRIBUTES: ReadonlyArray<readonly [string, string]> = [
  ["SVGStyleElement", "disabled"],
  ["SVGScriptElement", "async"],
  ["SVGScriptElement", "defer"],
];
for (const [element, name] of BOOLEAN_ATTRIBUTES) {
  defineBooleanAttribute(svgClass(element).prototype, name, name);
}

// referrerPolicy reflects only known policies, lowercased, and "" otherwise.
// The keyword list is shared with HTML <a> so the two cannot diverge.
const REFERRER_POLICIES = new Set<string>(REFERRER_POLICY_KEYWORDS);
Object.defineProperty(svgClass("SVGAElement").prototype, "referrerPolicy", {
  configurable: true,
  enumerable: true,
  get(this: SvgAttributeHost) {
    const raw = (this.getAttribute("referrerpolicy") ?? "").toLowerCase();
    return REFERRER_POLICIES.has(raw) ? raw : "";
  },
  set(this: SvgAttributeHost, value: unknown) {
    this.setAttribute("referrerpolicy", String(value));
  },
});

// SVGPolylineElement and SVGPolygonElement
for (const name of ["SVGPolylineElement", "SVGPolygonElement"]) {
  const proto = svgClass(name).prototype;
  defineAnimatedAttribute(proto, "points", (el) => svgPointList(el, "points"));
  defineAnimatedAttribute(proto, "animatedPoints", (el) => svgPointList(el, "points", true));
}

// SVGTextPositioningElement
for (const name of ["x", "y", "dx", "dy"]) {
  defineAnimatedAttribute(svgClass("SVGTextPositioningElement").prototype, name, (el) =>
    svgAnimatedLengthList(el, name),
  );
}
defineAnimatedAttribute(svgClass("SVGTextPositioningElement").prototype, "rotate", (el) =>
  svgAnimatedNumberList(el, "rotate"),
);

// SVGMarkerElement
defineAnimatedAttribute(svgClass("SVGMarkerElement").prototype, "orientAngle", (el) =>
  svgAnimatedAngle(el, "orient"),
);
Object.defineProperty(svgClass("SVGMarkerElement").prototype, "setOrientToAuto", {
  writable: true,
  enumerable: true,
  configurable: true,
  value: function setOrientToAuto(this: SvgAttributeHost) {
    this.setAttribute("orient", "auto");
  },
});
Object.defineProperty(svgClass("SVGMarkerElement").prototype, "setOrientToAngle", {
  writable: true,
  enumerable: true,
  configurable: true,
  value: function setOrientToAngle(this: SvgAttributeHost, angle: SVGAngle) {
    if (!(angle instanceof SVGAngle)) throw new TypeError("The argument is not an SVGAngle.");
    this.setAttribute("orient", angle.valueAsString);
  },
});

defineSvgConstants(svgClass("SVGMarkerElement"), {
  SVG_MARKERUNITS_UNKNOWN: 0,
  SVG_MARKERUNITS_USERSPACEONUSE: 1,
  SVG_MARKERUNITS_STROKEWIDTH: 2,
  SVG_MARKER_ORIENT_UNKNOWN: 0,
  SVG_MARKER_ORIENT_AUTO: 1,
  SVG_MARKER_ORIENT_ANGLE: 2,
  SVG_MARKER_ORIENT_AUTO_START_REVERSE: 3,
});
defineSvgConstants(svgClass("SVGTextContentElement"), {
  LENGTHADJUST_UNKNOWN: 0,
  LENGTHADJUST_SPACING: 1,
  LENGTHADJUST_SPACINGANDGLYPHS: 2,
});
defineSvgConstants(svgClass("SVGTextPathElement"), {
  TEXTPATH_METHODTYPE_UNKNOWN: 0,
  TEXTPATH_METHODTYPE_ALIGN: 1,
  TEXTPATH_METHODTYPE_STRETCH: 2,
  TEXTPATH_SPACINGTYPE_UNKNOWN: 0,
  TEXTPATH_SPACINGTYPE_AUTO: 1,
  TEXTPATH_SPACINGTYPE_EXACT: 2,
  TEXTPATH_SIDETYPE_LEFT: 1,
  TEXTPATH_SIDETYPE_RIGHT: 2,
});
defineSvgConstants(svgClass("SVGGradientElement"), {
  SVG_SPREADMETHOD_UNKNOWN: 0,
  SVG_SPREADMETHOD_PAD: 1,
  SVG_SPREADMETHOD_REFLECT: 2,
  SVG_SPREADMETHOD_REPEAT: 3,
});

// SVGUnitTypes is the interface whose members are only constants; page-script publishes the
// frozen object svg-types exports as that global.

// TODO: animate SVG. The timing API exists so callers do not throw, but nothing
// animates and the clock stays at zero.
// https://www.w3.org/TR/SVG11/animation.html#InterfaceSVGSVGElement
const assertSvgRoot = (receiver: unknown): void => {
  const el = receiver as Element;
  if (!isSvgNsElement(el) || String(el?.localName || "").toLowerCase() !== "svg") {
    throw new TypeError("Illegal invocation");
  }
};
for (const [name, body] of Object.entries({
  pauseAnimations(this: unknown) {
    assertSvgRoot(this);
  },
  unpauseAnimations(this: unknown) {
    assertSvgRoot(this);
  },
  animationsPaused(this: unknown): boolean {
    assertSvgRoot(this);
    return false;
  },
  getCurrentTime(this: unknown): number {
    assertSvgRoot(this);
    return 0;
  },
  setCurrentTime(this: unknown, _seconds?: unknown): void {
    assertSvgRoot(this);
  },
})) {
  Reflect.set(Element.prototype, name, body);
}

const SVGGraphicsElement = svgClass("SVGGraphicsElement");
const SVGGeometryElement = svgClass("SVGGeometryElement");
const SVGTextContentElement = svgClass("SVGTextContentElement");
const SVGTextPositioningElement = svgClass("SVGTextPositioningElement");
const SVGGradientElement = svgClass("SVGGradientElement");
const SVGComponentTransferFunctionElement = svgClass("SVGComponentTransferFunctionElement");

export {
  SVGElement,
  SVGGraphicsElement,
  SVGGeometryElement,
  SVGTextContentElement,
  SVGTextPositioningElement,
  SVGGradientElement,
  SVGComponentTransferFunctionElement,
  SVG_ELEMENT_INTERFACES,
  resolveSvgElementClass,
};
