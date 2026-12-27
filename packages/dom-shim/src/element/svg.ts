// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The SVG element interfaces. The core measures them, because sizes depend on its layout and its
// fonts, and what only reflects an attribute stays here.

import type { DomHandle } from "../../../core/pkg/kitesurf_core";
import { DOMMatrix, DOMPoint } from "../css-typed-om.js";
import { scrollOffset } from "../layout/scroll.js";
import type { WrapperInfo } from "../node-base.js";
import { readGeometry } from "../state.js";
import type { Element } from "./element.js";
import { HTMLElement, checkInternalConstruct, notHtml } from "./html-element.js";
import { DOMRect, makeDomRect } from "./rect.js";
import {
  SVGAnimatedLength,
  SVGAnimatedLengthList,
  SVGAnimatedTransformList,
  SVGLength,
  SVGLengthList,
  SVGTransform,
  SVGTransformList,
  animatedLength,
  animatedLengthList,
  animatedTransformList,
  createTransform,
  type Matrix2D,
  type TextSlot,
} from "./svg-values.js";

type PointLike = { readonly x?: number; readonly y?: number };

// Nodes of parsed documents have no layout and share no ids with the page.
// They read as elements that are not rendered.
function measure<T>(element: Element, read: (dom: DomHandle, id: number) => T): T | null {
  const id = element._id;
  return id < 0 ? null : (readGeometry?.((dom) => read(dom, id)) ?? null);
}

function attributeSlot(element: Element, name: string, missing: string): TextSlot {
  return {
    read: () => element.getAttribute(name) ?? missing,
    write: (text) => element.setAttribute(name, text),
  };
}

const held = new WeakMap<Element, Map<string, unknown>>();

// These objects read their attribute when they are read, so one lasts as long as its element.
function sameObject<T>(element: Element, name: string, make: () => T): T {
  const objects = held.get(element) ?? new Map<string, unknown>();
  held.set(element, objects);
  if (!objects.has(name)) objects.set(name, make());
  return objects.get(name) as T;
}

function lengthOf(element: Element, name: string, text: string): number {
  return measure(element, (dom, id) => dom.svgLength(id, name, text)) ?? 0;
}

// It extends HTMLElement for the members that both have in the standard, such as `tabIndex`. It is
// no HTML element, which `instanceof` knows from `notHtml`.
class SVGElement extends HTMLElement {
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, new.target.name, new.target);
  }
  get [Symbol.toStringTag](): string {
    return this.constructor.name;
  }
  get ownerSVGElement(): Element | null {
    return this.parentElement?.closest("svg") ?? null;
  }
  get viewportElement(): Element | null {
    return this.ownerSVGElement;
  }
}

function matrixOf(element: Element, toDocument: boolean): DOMMatrix {
  return new DOMMatrix(measure(element, (dom, id) => dom.svgMatrix(id, toDocument)) ?? undefined);
}

class SVGGraphicsElement extends SVGElement {
  getBBox(): DOMRect {
    const [x = 0, y = 0, width = 0, height = 0] = measure(this, (dom, id) => dom.svgBox(id)) ?? [];
    return makeDomRect(x, y, width, height);
  }
  getCTM(): DOMMatrix {
    return matrixOf(this, false);
  }
  getScreenCTM(): DOMMatrix {
    const { x, y } = scrollOffset();
    return new DOMMatrix([1, 0, 0, 1, -x, -y]).multiply(matrixOf(this, true));
  }
  get transform(): SVGAnimatedTransformList {
    return sameObject(this, "transform", () =>
      animatedTransformList(attributeSlot(this, "transform", "")),
    );
  }
  get nearestViewportElement(): Element | null {
    return this.ownerSVGElement;
  }
  get farthestViewportElement(): Element | null {
    let farthest = this.ownerSVGElement;
    for (let svg = farthest; svg; svg = svg.parentElement?.closest("svg") ?? null) farthest = svg;
    return farthest;
  }
}

function shapeContains(shape: Element, point: PointLike, inStroke: boolean): boolean {
  const { x = 0, y = 0 } = point;
  return measure(shape, (dom, id) => dom.svgShapeContains(id, x, y, inStroke)) ?? false;
}

class SVGGeometryElement extends SVGGraphicsElement {
  getTotalLength(): number {
    return measure(this, (dom, id) => dom.svgOutlineLength(id)) || 0;
  }
  getPointAtLength(distance: number): DOMPoint {
    const length = Number(distance);
    const point = measure(this, (dom, id) => dom.svgPointAtLength(id, length));
    return new DOMPoint(point?.[0], point?.[1]);
  }
  isPointInFill(point: PointLike = {}): boolean {
    return shapeContains(this, point, false);
  }
  isPointInStroke(point: PointLike = {}): boolean {
    return shapeContains(this, point, true);
  }
}

const ALL_CHARACTERS = 0xffffffff;

function textLength(text: Element, first: number, count: number): readonly [number, number] {
  const numbers = measure(text, (dom, id) => dom.svgTextLength(id, first, count));
  return [numbers?.[0] ?? 0, numbers?.[1] ?? 0];
}

function noCharacter(index: number): DOMException {
  return new DOMException(`The text has no character ${index}`, "IndexSizeError");
}

function characterOf(text: Element, index: number): Float32Array {
  const numbers = measure(text, (dom, id) => dom.svgCharacter(id, index));
  if (!numbers || numbers.length === 0) throw noCharacter(index);
  return numbers;
}

class SVGTextContentElement extends SVGGraphicsElement {
  static readonly LENGTHADJUST_UNKNOWN = 0;
  static readonly LENGTHADJUST_SPACING = 1;
  static readonly LENGTHADJUST_SPACINGANDGLYPHS = 2;
  getNumberOfChars(): number {
    return textLength(this, 0, 0)[0];
  }
  getComputedTextLength(): number {
    return textLength(this, 0, ALL_CHARACTERS)[1];
  }
  getSubStringLength(first: number, count: number): number {
    const [characters, length] = textLength(this, first, count);
    if (first >>> 0 >= characters) throw noCharacter(first);
    return length;
  }
  getStartPositionOfChar(index: number): DOMPoint {
    const [x, y] = characterOf(this, index);
    return new DOMPoint(x, y);
  }
  getEndPositionOfChar(index: number): DOMPoint {
    const [, , x, y] = characterOf(this, index);
    return new DOMPoint(x, y);
  }
  getExtentOfChar(index: number): DOMRect {
    const [x, y, width, height] = characterOf(this, index).subarray(4);
    return makeDomRect(x, y, width, height);
  }
  getRotationOfChar(index: number): number {
    return characterOf(this, index)[8];
  }
  getCharNumAtPosition({ x = 0, y = 0 }: PointLike = {}): number {
    return measure(this, (dom, id) => dom.svgCharacterAt(id, x, y)) ?? -1;
  }
}

function viewBoxOf(element: Element): { baseVal: object; animVal: object } {
  const parse = (): number[] => {
    const raw = element.getAttribute("viewBox") ?? "";
    const numbers = raw
      .split(/[\s,]+/)
      .filter(Boolean)
      .map(Number);
    return numbers.length === 4 && numbers.every(Number.isFinite) ? numbers : [0, 0, 0, 0];
  };
  const rect = {};
  for (const [i, side] of ["x", "y", "width", "height"].entries()) {
    Object.defineProperty(rect, side, {
      enumerable: true,
      get: () => parse()[i],
      set: (value: unknown) => {
        const numbers = parse();
        numbers[i] = Number(value) || 0;
        element.setAttribute("viewBox", numbers.join(" "));
      },
    });
  }
  return { baseVal: rect, animVal: rect };
}

notHtml.add(SVGElement.prototype);

function pinClassName(cls: object, name: string): void {
  if (Object.getOwnPropertyDescriptor(cls, "name")?.value === name) return;
  Object.defineProperty(cls, "name", { value: name, configurable: true });
}

function requireSvgRoot(receiver: unknown): void {
  if (!(receiver instanceof SVGSVGElement)) throw new TypeError("Illegal invocation");
}

// TODO: animate SVG. The timing API exists so callers do not throw, but nothing
// animates and the clock stays at zero.
class SVGSVGElement extends SVGGraphicsElement {
  createSVGPoint(): DOMPoint {
    return new DOMPoint();
  }
  createSVGRect(): DOMRect {
    return new DOMRect();
  }
  createSVGMatrix(): DOMMatrix {
    return new DOMMatrix();
  }
  createSVGTransform(): SVGTransform {
    return createTransform();
  }
  createSVGTransformFromMatrix(matrix: Matrix2D): SVGTransform {
    const transform = createTransform();
    transform.setMatrix(matrix);
    return transform;
  }
  pauseAnimations(): void {
    requireSvgRoot(this);
  }
  unpauseAnimations(): void {
    requireSvgRoot(this);
  }
  animationsPaused(): boolean {
    requireSvgRoot(this);
    return false;
  }
  getCurrentTime(): number {
    requireSvgRoot(this);
    return 0;
  }
  setCurrentTime(_seconds?: number): void {
    requireSvgRoot(this);
  }
}

pinClassName(SVGSVGElement, "SVGSVGElement");

type SvgElementClass = new (nodeId: number, info: WrapperInfo, token?: symbol) => SVGElement;

function reflect(cls: SvgElementClass, name: string, make: (element: SVGElement) => object): void {
  const get = function (this: SVGElement) {
    return sameObject(this, name, () => make(this));
  };
  Object.defineProperty(cls.prototype, name, { get, enumerable: true, configurable: true });
}

function reflectLengths(cls: SvgElementClass, names: readonly string[], missing = "0"): void {
  for (const name of names) {
    reflect(cls, name, (element) => {
      const slot = attributeSlot(element, name, missing);
      return animatedLength(slot, (text) => lengthOf(element, name, text));
    });
  }
}

function defineSvgClass(
  name: string,
  base: SvgElementClass,
  lengths: readonly string[] = [],
): SvgElementClass {
  const cls = class extends base {};
  pinClassName(cls, name);
  reflectLengths(cls, lengths);
  return cls;
}

const SVGTextPositioningElement = defineSvgClass(
  "SVGTextPositioningElement",
  SVGTextContentElement,
);
for (const name of ["x", "y", "dx", "dy"]) {
  reflect(SVGTextPositioningElement, name, (element) => {
    const slot = attributeSlot(element, name, "");
    return animatedLengthList(slot, (text) => lengthOf(element, name, text));
  });
}
reflectLengths(SVGSVGElement, ["x", "y"]);
reflectLengths(SVGSVGElement, ["width", "height"], "100%");

const FRAME = ["x", "y", "width", "height"];
const shape = (name: string, lengths?: readonly string[]) =>
  defineSvgClass(name, SVGGeometryElement, lengths);
const graphics = (name: string, lengths?: readonly string[]) =>
  defineSvgClass(name, SVGGraphicsElement, lengths);
const other = (name: string) => defineSvgClass(name, SVGElement);

const TAG_CLASSES = {
  a: graphics("SVGAElement"),
  circle: shape("SVGCircleElement", ["cx", "cy", "r"]),
  clipPath: other("SVGClipPathElement"),
  defs: graphics("SVGDefsElement"),
  desc: other("SVGDescElement"),
  ellipse: shape("SVGEllipseElement", ["cx", "cy", "rx", "ry"]),
  foreignObject: graphics("SVGForeignObjectElement", FRAME),
  g: graphics("SVGGElement"),
  image: graphics("SVGImageElement", FRAME),
  line: shape("SVGLineElement", ["x1", "y1", "x2", "y2"]),
  linearGradient: other("SVGLinearGradientElement"),
  marker: other("SVGMarkerElement"),
  mask: other("SVGMaskElement"),
  path: shape("SVGPathElement"),
  pattern: other("SVGPatternElement"),
  polygon: shape("SVGPolygonElement"),
  polyline: shape("SVGPolylineElement"),
  radialGradient: other("SVGRadialGradientElement"),
  rect: shape("SVGRectElement", [...FRAME, "rx", "ry"]),
  script: other("SVGScriptElement"),
  stop: other("SVGStopElement"),
  style: other("SVGStyleElement"),
  svg: SVGSVGElement,
  switch: graphics("SVGSwitchElement"),
  symbol: graphics("SVGSymbolElement"),
  text: defineSvgClass("SVGTextElement", SVGTextPositioningElement),
  textPath: defineSvgClass("SVGTextPathElement", SVGTextContentElement),
  title: other("SVGTitleElement"),
  tspan: defineSvgClass("SVGTSpanElement", SVGTextPositioningElement),
  use: graphics("SVGUseElement", FRAME),
  view: other("SVGViewElement"),
} satisfies Record<string, SvgElementClass>;

for (const tag of ["marker", "pattern", "svg", "symbol", "view"] as const) {
  reflect(TAG_CLASSES[tag], "viewBox", viewBoxOf);
}

const classByTag = new Map<string, SvgElementClass>(Object.entries(TAG_CLASSES));

function svgElementClass(localName: string): SvgElementClass {
  return classByTag.get(localName) ?? SVGElement;
}

const SVG_INTERFACES = {
  SVGElement,
  SVGGraphicsElement,
  SVGGeometryElement,
  SVGTextContentElement,
  SVGTextPositioningElement,
  ...Object.fromEntries(Object.values(TAG_CLASSES).map((cls) => [cls.name, cls])),
  SVGLength,
  SVGLengthList,
  SVGTransform,
  SVGTransformList,
  SVGAnimatedLength,
  SVGAnimatedLengthList,
  SVGAnimatedTransformList,
};

for (const [name, cls] of Object.entries(SVG_INTERFACES)) {
  pinClassName(cls, name);
}

const KNOWN_SVG_ELEMENT_TAGS: readonly string[] = Object.keys(TAG_CLASSES).sort();

export {
  SVGElement,
  SVGGeometryElement,
  SVGGraphicsElement,
  SVGSVGElement,
  SVGTextContentElement,
  SVG_INTERFACES,
  svgElementClass,
  KNOWN_SVG_ELEMENT_TAGS,
};
