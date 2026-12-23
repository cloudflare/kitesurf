// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the SVG geometry APIs: path data parsing, arc-length lookup, bounding
// boxes, transforms and hit testing over flattened geometry. Every parser is a single
// pass over the attribute string, and parsed paths are memoised by their raw text.

import { SVG_NS } from "../constants.js";
import {
  composeSvgTransformAttribute,
  createDetachedSVGMatrix,
  createDetachedSVGNumber,
  createDetachedSVGPoint,
  createDetachedSVGRect,
  createDetachedSVGAngle,
  createDetachedSVGLength,
  createDetachedSVGTransform,
  createDetachedSVGTransformFromMatrix,
  parseSvgPointList,
  type SvgMatrixInit,
  type SVGAngle,
  type SVGLength,
  type SVGMatrix,
  type SVGNumber,
  type SVGPoint,
  type SVGRect,
  type SVGTransform,
  type TransformMatrix2D,
} from "./svg-types.js";

export interface SvgPoint2D {
  readonly x: number;
  readonly y: number;
}

export interface SvgBBox2D {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

export interface SvgMatrix2D {
  readonly a: number;
  readonly b: number;
  readonly c: number;
  readonly d: number;
  readonly e: number;
  readonly f: number;
}

export type SvgPathCommandType =
  | "M"
  | "L"
  | "H"
  | "V"
  | "C"
  | "S"
  | "Q"
  | "T"
  | "A"
  | "Z"
  | "m"
  | "l"
  | "h"
  | "v"
  | "c"
  | "s"
  | "q"
  | "t"
  | "a"
  | "z";

export interface SvgPathSegment {
  readonly type: SvgPathCommandType;
  readonly values: readonly number[];
}

export interface ParsedSvgPath {
  readonly raw: string;
  readonly segments: readonly SvgPathSegment[];
  readonly totalLength: number;
  readonly bbox: SvgBBox2D;
}

export interface SvgGeometryElementLike {
  readonly namespaceURI?: string | null;
  readonly localName?: string;
  readonly parentNode?: unknown;
  readonly childNodes?: ArrayLike<unknown>;
  getAttribute(name: string): string | null;
}

export interface SvgGeometryInstallTargets {
  readonly SVGGraphicsElement: { readonly prototype: object };
  readonly SVGGeometryElement: { readonly prototype: object };
  readonly SVGPathElement: { readonly prototype: object };
  readonly SVGSVGElement?: { readonly prototype: object };
}

const EMPTY_BBOX: SvgBBox2D = Object.freeze({ x: 0, y: 0, width: 0, height: 0 });

const IDENTITY: TransformMatrix2D = Object.freeze({ a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 });

const TWO_PI = Math.PI * 2;

const MAX_PARSED_PATH_CACHE = 64;

const MAX_CACHED_PATH_STRING_LENGTH = 65536;

const MAX_FLATTEN_DEPTH = 12;

const FLATTEN_TOLERANCE = 0.05;

const GEOMETRY_LOCALS = new Set([
  "circle",
  "ellipse",
  "line",
  "path",
  "polygon",
  "polyline",
  "rect",
]);

const CONTAINER_LOCALS = new Set(["g", "svg", "a", "switch", "symbol"]);

const NON_RENDERED_LOCALS = new Set([
  "defs",
  "mask",
  "clippath",
  "marker",
  "lineargradient",
  "radialgradient",
  "filter",
  "pattern",
  "symbol",
  "view",
  "metadata",
  "title",
  "desc",
  "style",
  "script",
]);

export const SVG_PRESENTATION_ATTRIBUTES: ReadonlySet<string> = Object.freeze(
  new Set([
    "alignment-baseline",
    "baseline-shift",
    "clip",
    "clip-path",
    "clip-rule",
    "color",
    "color-interpolation",
    "color-interpolation-filters",
    "cursor",
    "cx",
    "cy",
    "d",
    "direction",
    "display",
    "dominant-baseline",
    "fill",
    "fill-opacity",
    "fill-rule",
    "filter",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "glyph-orientation-horizontal",
    "glyph-orientation-vertical",
    "height",
    "image-rendering",
    "letter-spacing",
    "lighting-color",
    "marker-end",
    "marker-mid",
    "marker-start",
    "mask",
    "mask-type",
    "opacity",
    "overflow",
    "paint-order",
    "pointer-events",
    "r",
    "rx",
    "ry",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-decoration",
    "text-overflow",
    "text-rendering",
    "transform",
    "transform-origin",
    "unicode-bidi",
    "vector-effect",
    "visibility",
    "white-space",
    "width",
    "word-spacing",
    "writing-mode",
    "x",
    "y",
  ]),
);

export function isSvgPresentationAttribute(name: string): boolean {
  return SVG_PRESENTATION_ATTRIBUTES.has(name);
}

// --- element duck typing ----------------------------------------------------

const isElementLike = (value: unknown): value is SvgGeometryElementLike =>
  typeof value === "object" &&
  value !== null &&
  typeof Reflect.get(value, "getAttribute") === "function";

const localNameOf = (element: SvgGeometryElementLike): string =>
  String(element.localName ?? "").toLowerCase();

const parentElementOf = (element: SvgGeometryElementLike): SvgGeometryElementLike | null =>
  isElementLike(element.parentNode) ? element.parentNode : null;

const childElements = (element: SvgGeometryElementLike): SvgGeometryElementLike[] => {
  const nodes = element.childNodes;
  if (nodes === undefined) return [];
  const children: SvgGeometryElementLike[] = [];
  for (let index = 0; index < nodes.length; index += 1) {
    const child = nodes[index];
    if (isElementLike(child)) children.push(child);
  }
  return children;
};

const displayNone = (element: SvgGeometryElementLike): boolean => {
  const display = (element.getAttribute("display") ?? "").trim().toLowerCase();
  if (display === "none") return true;
  const style = element.getAttribute("style");
  return style !== null && /(?:^|;)\s*display\s*:\s*none\s*(?:;|$)/iu.test(style);
};

export function isNonRenderedSvgElement(element: SvgGeometryElementLike): boolean {
  if (NON_RENDERED_LOCALS.has(localNameOf(element))) return true;
  return displayNone(element);
}

// --- path data scanner ------------------------------------------------------

interface PathCursor {
  readonly text: string;
  index: number;
}

const COMMAND_LETTERS = new Set<string>([
  "M",
  "L",
  "H",
  "V",
  "C",
  "S",
  "Q",
  "T",
  "A",
  "Z",
  "m",
  "l",
  "h",
  "v",
  "c",
  "s",
  "q",
  "t",
  "a",
  "z",
]);

const COMMAND_ARITY: Record<string, number> = {
  M: 2,
  L: 2,
  H: 1,
  V: 1,
  C: 6,
  S: 4,
  Q: 4,
  T: 2,
  A: 7,
  Z: 0,
};

const isCommandLetter = (value: string): value is SvgPathCommandType => COMMAND_LETTERS.has(value);

const isDigitCode = (code: number): boolean => code >= 0x30 && code <= 0x39;

const isWhitespaceCode = (code: number): boolean =>
  code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;

const skipWhitespace = (cursor: PathCursor): void => {
  while (isWhitespaceCode(cursor.text.charCodeAt(cursor.index))) cursor.index += 1;
};

const skipCommaWsp = (cursor: PathCursor): boolean => {
  skipWhitespace(cursor);
  if (cursor.text.charCodeAt(cursor.index) !== 0x2c) return true;
  cursor.index += 1;
  skipWhitespace(cursor);
  return cursor.text.charCodeAt(cursor.index) !== 0x2c;
};

// SVG <number>. A "." with no following digit is a parse error, which is how a
// trailing decimal stops the path rather than reading as a number.
const scanNumber = (cursor: PathCursor): number | null => {
  const text = cursor.text;
  const start = cursor.index;
  let index = start;
  const sign = text.charCodeAt(index);
  if (sign === 0x2b || sign === 0x2d) index += 1;
  let digits = 0;
  while (isDigitCode(text.charCodeAt(index))) {
    index += 1;
    digits += 1;
  }
  if (text.charCodeAt(index) === 0x2e) {
    index += 1;
    let fraction = 0;
    while (isDigitCode(text.charCodeAt(index))) {
      index += 1;
      fraction += 1;
    }
    if (fraction === 0) return null;
    digits += fraction;
  }
  if (digits === 0) return null;
  const exponent = text.charCodeAt(index);
  if (exponent === 0x65 || exponent === 0x45) {
    index += 1;
    const exponentSign = text.charCodeAt(index);
    if (exponentSign === 0x2b || exponentSign === 0x2d) index += 1;
    let exponentDigits = 0;
    while (isDigitCode(text.charCodeAt(index))) {
      index += 1;
      exponentDigits += 1;
    }
    if (exponentDigits === 0) return null;
  }
  const value = Number(text.slice(start, index));
  if (!Number.isFinite(value)) return null;
  cursor.index = index;
  return value;
};

const scanNumberAfterSeparator = (cursor: PathCursor): number | null => {
  if (!skipCommaWsp(cursor)) return null;
  return scanNumber(cursor);
};

const scanFlag = (cursor: PathCursor): number | null => {
  if (!skipCommaWsp(cursor)) return null;
  const code = cursor.text.charCodeAt(cursor.index);
  if (code !== 0x30 && code !== 0x31) return null;
  cursor.index += 1;
  return code - 0x30;
};

const readArcArguments = (cursor: PathCursor): number[] | null => {
  const rx = scanNumber(cursor);
  if (rx === null) return null;
  const ry = scanNumberAfterSeparator(cursor);
  if (ry === null) return null;
  const rotation = scanNumberAfterSeparator(cursor);
  if (rotation === null) return null;
  const largeArc = scanFlag(cursor);
  if (largeArc === null) return null;
  const sweep = scanFlag(cursor);
  if (sweep === null) return null;
  const x = scanNumberAfterSeparator(cursor);
  if (x === null) return null;
  const y = scanNumberAfterSeparator(cursor);
  if (y === null) return null;
  return [rx, ry, rotation, largeArc, sweep, x, y];
};

const readCommandArguments = (cursor: PathCursor, command: SvgPathCommandType): number[] | null => {
  if (command === "A" || command === "a") return readArcArguments(cursor);
  const count = COMMAND_ARITY[command.toUpperCase()] ?? 0;
  const values: number[] = [];
  for (let index = 0; index < count; index += 1) {
    const value = index === 0 ? scanNumber(cursor) : scanNumberAfterSeparator(cursor);
    if (value === null) return null;
    values.push(value);
  }
  return values;
};

// Commas may not separate two commands and may not lead a command's first argument;
// between argument tuples only comma-wsp or an adjacent sign/dot is allowed.
const skipTupleSeparator = (cursor: PathCursor): boolean => {
  const before = cursor.index;
  skipWhitespace(cursor);
  if (cursor.index >= cursor.text.length) {
    cursor.index = before;
    return false;
  }
  const code = cursor.text.charCodeAt(cursor.index);
  if (code === 0x2c) {
    cursor.index += 1;
    skipWhitespace(cursor);
    return cursor.text.charCodeAt(cursor.index) !== 0x2c;
  }
  if (cursor.index > before) return true;
  return code === 0x2b || code === 0x2d || code === 0x2e;
};

const parseCommand = (
  cursor: PathCursor,
  letter: SvgPathCommandType,
  segments: SvgPathSegment[],
): boolean => {
  if (letter === "Z" || letter === "z") {
    segments.push({ type: letter, values: [] });
    return true;
  }
  let command = letter;
  let first = true;
  while (true) {
    if (first) {
      skipWhitespace(cursor);
      if (cursor.index >= cursor.text.length) return false;
    } else {
      if (!skipTupleSeparator(cursor)) break;
      if (cursor.index >= cursor.text.length) break;
      if (isCommandLetter(cursor.text[cursor.index])) break;
    }
    const values = readCommandArguments(cursor, command);
    if (values === null) return false;
    segments.push({ type: command, values });
    if (command === "M") command = "L";
    else if (command === "m") command = "l";
    first = false;
  }
  return true;
};

const parsePathSegments = (raw: string): SvgPathSegment[] => {
  const cursor: PathCursor = { text: raw, index: 0 };
  skipWhitespace(cursor);
  const first = raw[cursor.index];
  if (first !== "M" && first !== "m") return [];
  const segments: SvgPathSegment[] = [];
  while (true) {
    skipWhitespace(cursor);
    if (cursor.index >= raw.length) break;
    const letter = raw[cursor.index];
    if (!isCommandLetter(letter)) break;
    cursor.index += 1;
    if (!parseCommand(cursor, letter, segments)) break;
  }
  return segments;
};

// --- compiled geometry ------------------------------------------------------

interface CompiledSubpath {
  readonly start: number;
  readonly end: number;
  readonly closed: boolean;
}

interface CompiledPath {
  readonly points: readonly SvgPoint2D[];
  readonly cumulative: Float64Array;
  readonly vertexSegment: Int32Array;
  readonly subpaths: readonly CompiledSubpath[];
  readonly totalLength: number;
  readonly bbox: SvgBBox2D;
}

interface PathBuild {
  x: number;
  y: number;
  startX: number;
  startY: number;
  lastCubicX: number;
  lastCubicY: number;
  lastQuadX: number;
  lastQuadY: number;
  previous: SvgPathCommandType | null;
  readonly points: SvgPoint2D[];
  readonly cumulative: number[];
  readonly vertexSegment: number[];
  readonly subpaths: CompiledSubpath[];
  subpathStart: number;
  subpathClosed: boolean;
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
  hasBounds: boolean;
}

const createBuild = (): PathBuild => ({
  x: 0,
  y: 0,
  startX: 0,
  startY: 0,
  lastCubicX: 0,
  lastCubicY: 0,
  lastQuadX: 0,
  lastQuadY: 0,
  previous: null,
  points: [],
  cumulative: [],
  vertexSegment: [],
  subpaths: [],
  subpathStart: 0,
  subpathClosed: false,
  minX: Number.POSITIVE_INFINITY,
  minY: Number.POSITIVE_INFINITY,
  maxX: Number.NEGATIVE_INFINITY,
  maxY: Number.NEGATIVE_INFINITY,
  hasBounds: false,
});

const includePoint = (build: PathBuild, x: number, y: number): void => {
  if (x < build.minX) build.minX = x;
  if (y < build.minY) build.minY = y;
  if (x > build.maxX) build.maxX = x;
  if (y > build.maxY) build.maxY = y;
  build.hasBounds = true;
};

const pushPoint = (build: PathBuild, x: number, y: number, segmentIndex: number): void => {
  const previousTotal =
    build.cumulative.length === 0 ? 0 : build.cumulative[build.cumulative.length - 1];
  const last = build.points[build.points.length - 1];
  const distance = last === undefined ? 0 : Math.hypot(x - last.x, y - last.y);
  build.points.push({ x, y });
  build.cumulative.push(previousTotal + distance);
  build.vertexSegment.push(segmentIndex);
};

const closeSubpath = (build: PathBuild): void => {
  if (build.points.length === build.subpathStart) return;
  build.subpaths.push({
    start: build.subpathStart,
    end: build.points.length,
    closed: build.subpathClosed,
  });
};

interface CubicCurve {
  readonly x0: number;
  readonly y0: number;
  readonly x1: number;
  readonly y1: number;
  readonly x2: number;
  readonly y2: number;
  readonly x3: number;
  readonly y3: number;
}

interface QuadCurve {
  readonly x0: number;
  readonly y0: number;
  readonly x1: number;
  readonly y1: number;
  readonly x2: number;
  readonly y2: number;
}

const flattenCubic = (
  build: PathBuild,
  segmentIndex: number,
  curve: CubicCurve,
  depth: number,
): void => {
  if (depth >= MAX_FLATTEN_DEPTH || cubicIsFlat(curve)) {
    pushPoint(build, curve.x3, curve.y3, segmentIndex);
    return;
  }
  const { x0, y0, x1, y1, x2, y2, x3, y3 } = curve;
  const x01 = (x0 + x1) / 2;
  const y01 = (y0 + y1) / 2;
  const x12 = (x1 + x2) / 2;
  const y12 = (y1 + y2) / 2;
  const x23 = (x2 + x3) / 2;
  const y23 = (y2 + y3) / 2;
  const x012 = (x01 + x12) / 2;
  const y012 = (y01 + y12) / 2;
  const x123 = (x12 + x23) / 2;
  const y123 = (y12 + y23) / 2;
  const x0123 = (x012 + x123) / 2;
  const y0123 = (y012 + y123) / 2;
  const left: CubicCurve = { x0, y0, x1: x01, y1: y01, x2: x012, y2: y012, x3: x0123, y3: y0123 };
  const right: CubicCurve = { x0: x0123, y0: y0123, x1: x123, y1: y123, x2: x23, y2: y23, x3, y3 };
  flattenCubic(build, segmentIndex, left, depth + 1);
  flattenCubic(build, segmentIndex, right, depth + 1);
};

const flattenQuad = (
  build: PathBuild,
  segmentIndex: number,
  curve: QuadCurve,
  depth: number,
): void => {
  if (depth >= MAX_FLATTEN_DEPTH || quadIsFlat(curve)) {
    pushPoint(build, curve.x2, curve.y2, segmentIndex);
    return;
  }
  const { x0, y0, x1, y1, x2, y2 } = curve;
  const x01 = (x0 + x1) / 2;
  const y01 = (y0 + y1) / 2;
  const x12 = (x1 + x2) / 2;
  const y12 = (y1 + y2) / 2;
  const x012 = (x01 + x12) / 2;
  const y012 = (y01 + y12) / 2;
  const left: QuadCurve = { x0, y0, x1: x01, y1: y01, x2: x012, y2: y012 };
  const right: QuadCurve = { x0: x012, y0: y012, x1: x12, y1: y12, x2, y2 };
  flattenQuad(build, segmentIndex, left, depth + 1);
  flattenQuad(build, segmentIndex, right, depth + 1);
};

const distanceToLineSquared = (
  px: number,
  py: number,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
): number => {
  const dx = x1 - x0;
  const dy = y1 - y0;
  const lengthSquared = dx * dx + dy * dy;
  if (lengthSquared === 0) return (px - x0) ** 2 + (py - y0) ** 2;
  const cross = dx * (py - y0) - dy * (px - x0);
  return (cross * cross) / lengthSquared;
};

const withinChord = (
  px: number,
  py: number,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
): boolean => {
  const dx = x1 - x0;
  const dy = y1 - y0;
  const lengthSquared = dx * dx + dy * dy;
  if (lengthSquared === 0) return true;
  const t = ((px - x0) * dx + (py - y0) * dy) / lengthSquared;
  return t >= -0.01 && t <= 1.01;
};

const cubicIsFlat = (curve: CubicCurve): boolean => {
  const { x0, y0, x1, y1, x2, y2, x3, y3 } = curve;
  const tolerance = FLATTEN_TOLERANCE * FLATTEN_TOLERANCE;
  if (!withinChord(x1, y1, x0, y0, x3, y3) || !withinChord(x2, y2, x0, y0, x3, y3)) return false;
  return (
    distanceToLineSquared(x1, y1, x0, y0, x3, y3) <= tolerance &&
    distanceToLineSquared(x2, y2, x0, y0, x3, y3) <= tolerance
  );
};

const quadIsFlat = (curve: QuadCurve): boolean => {
  const { x0, y0, x1, y1, x2, y2 } = curve;
  const tolerance = FLATTEN_TOLERANCE * FLATTEN_TOLERANCE;
  return (
    withinChord(x1, y1, x0, y0, x2, y2) &&
    distanceToLineSquared(x1, y1, x0, y0, x2, y2) <= tolerance
  );
};

interface ArcCenter {
  readonly cx: number;
  readonly cy: number;
  readonly rx: number;
  readonly ry: number;
  readonly cosPhi: number;
  readonly sinPhi: number;
  readonly theta1: number;
  readonly deltaTheta: number;
}

const vectorAngle = (ux: number, uy: number, vx: number, vy: number): number => {
  const dot = ux * vx + uy * vy;
  const lengths = Math.hypot(ux, uy) * Math.hypot(vx, vy);
  const sign = ux * vy - uy * vx < 0 ? -1 : 1;
  const ratio = lengths === 0 ? 1 : Math.min(1, Math.max(-1, dot / lengths));
  return sign * Math.acos(ratio);
};

interface ArcParameters {
  readonly rx: number;
  readonly ry: number;
  readonly rotation: number;
  readonly largeArc: number;
  readonly sweep: number;
}

// SVG 2 appendix F.6.5: endpoint to centre parameterisation.
const endpointToCenter = (
  from: SvgPoint2D,
  arc: ArcParameters,
  to: SvgPoint2D,
): ArcCenter | null => {
  const phi = (arc.rotation * Math.PI) / 180;
  const cosPhi = Math.cos(phi);
  const sinPhi = Math.sin(phi);
  const dx = (from.x - to.x) / 2;
  const dy = (from.y - to.y) / 2;
  const x1p = cosPhi * dx + sinPhi * dy;
  const y1p = -sinPhi * dx + cosPhi * dy;
  let radiusX = Math.abs(arc.rx);
  let radiusY = Math.abs(arc.ry);
  if (radiusX === 0 || radiusY === 0) return null;
  const lambda = (x1p * x1p) / (radiusX * radiusX) + (y1p * y1p) / (radiusY * radiusY);
  if (lambda > 1) {
    const scale = Math.sqrt(lambda);
    radiusX *= scale;
    radiusY *= scale;
  }
  const rx2 = radiusX * radiusX;
  const ry2 = radiusY * radiusY;
  const numerator = rx2 * ry2 - rx2 * y1p * y1p - ry2 * x1p * x1p;
  const denominator = rx2 * y1p * y1p + ry2 * x1p * x1p;
  const factor = denominator === 0 ? 0 : Math.sqrt(Math.max(0, numerator / denominator));
  const coefficient = arc.largeArc === arc.sweep ? -factor : factor;
  const cxp = (coefficient * (radiusX * y1p)) / radiusY;
  const cyp = (-coefficient * (radiusY * x1p)) / radiusX;
  const cx = cosPhi * cxp - sinPhi * cyp + (from.x + to.x) / 2;
  const cy = sinPhi * cxp + cosPhi * cyp + (from.y + to.y) / 2;
  const ux = (x1p - cxp) / radiusX;
  const uy = (y1p - cyp) / radiusY;
  const vx = (-x1p - cxp) / radiusX;
  const vy = (-y1p - cyp) / radiusY;
  const theta1 = vectorAngle(1, 0, ux, uy);
  let deltaTheta = vectorAngle(ux, uy, vx, vy);
  if (arc.sweep === 0 && deltaTheta > 0) deltaTheta -= TWO_PI;
  if (arc.sweep === 1 && deltaTheta < 0) deltaTheta += TWO_PI;
  return { cx, cy, rx: radiusX, ry: radiusY, cosPhi, sinPhi, theta1, deltaTheta };
};

const arcPoint = (arc: ArcCenter, theta: number): SvgPoint2D => ({
  x: arc.cx + arc.rx * arc.cosPhi * Math.cos(theta) - arc.ry * arc.sinPhi * Math.sin(theta),
  y: arc.cy + arc.rx * arc.sinPhi * Math.cos(theta) + arc.ry * arc.cosPhi * Math.sin(theta),
});

const sweepContains = (arc: ArcCenter, theta: number): boolean => {
  const delta = arc.deltaTheta >= 0 ? theta - arc.theta1 : arc.theta1 - theta;
  const normalized = ((delta % TWO_PI) + TWO_PI) % TWO_PI;
  return normalized <= Math.abs(arc.deltaTheta) + 1e-9;
};

const includeArcExtremes = (build: PathBuild, arc: ArcCenter): void => {
  const angles = [
    Math.atan2(-arc.ry * arc.sinPhi, arc.rx * arc.cosPhi),
    Math.atan2(arc.ry * arc.cosPhi, arc.rx * arc.sinPhi),
  ];
  for (const base of angles) {
    for (const theta of [base, base + Math.PI]) {
      if (!sweepContains(arc, theta)) continue;
      const point = arcPoint(arc, theta);
      includePoint(build, point.x, point.y);
    }
  }
};

const flattenArc = (
  build: PathBuild,
  segmentIndex: number,
  arc: ArcCenter,
  x2: number,
  y2: number,
): void => {
  const steps = Math.max(8, Math.min(256, Math.ceil(Math.abs(arc.deltaTheta) / (Math.PI / 64))));
  for (let step = 1; step < steps; step += 1) {
    const theta = arc.theta1 + (arc.deltaTheta * step) / steps;
    const point = arcPoint(arc, theta);
    pushPoint(build, point.x, point.y, segmentIndex);
  }
  pushPoint(build, x2, y2, segmentIndex);
};

const includeCubicBounds = (build: PathBuild, curve: CubicCurve): void => {
  const { x0, y0, x1, y1, x2, y2, x3, y3 } = curve;
  includePoint(build, x0, y0);
  includePoint(build, x3, y3);
  for (const t of cubicExtrema(x0, x1, x2, x3)) {
    includePoint(build, cubicAt(x0, x1, x2, x3, t), cubicAt(y0, y1, y2, y3, t));
  }
  for (const t of cubicExtrema(y0, y1, y2, y3)) {
    includePoint(build, cubicAt(x0, x1, x2, x3, t), cubicAt(y0, y1, y2, y3, t));
  }
};

const cubicAt = (p0: number, p1: number, p2: number, p3: number, t: number): number => {
  const inverse = 1 - t;
  return (
    inverse * inverse * inverse * p0 +
    3 * inverse * inverse * t * p1 +
    3 * inverse * t * t * p2 +
    t * t * t * p3
  );
};

const cubicExtrema = (p0: number, p1: number, p2: number, p3: number): number[] => {
  const a = -p0 + 3 * p1 - 3 * p2 + p3;
  const b = 2 * (p0 - 2 * p1 + p2);
  const c = p1 - p0;
  if (Math.abs(a) < 1e-12) {
    if (Math.abs(b) < 1e-12) return [];
    const t = -c / b;
    return t > 0 && t < 1 ? [t] : [];
  }
  const discriminant = b * b - 4 * a * c;
  if (discriminant < 0) return [];
  const root = Math.sqrt(discriminant);
  const roots = [(-b + root) / (2 * a), (-b - root) / (2 * a)];
  return roots.filter((t) => t > 0 && t < 1);
};

const includeQuadBounds = (build: PathBuild, curve: QuadCurve): void => {
  const { x0, y0, x1, y1, x2, y2 } = curve;
  includePoint(build, x0, y0);
  includePoint(build, x2, y2);
  const tx = quadExtremum(x0, x1, x2);
  if (tx !== null) includePoint(build, quadAt(x0, x1, x2, tx), quadAt(y0, y1, y2, tx));
  const ty = quadExtremum(y0, y1, y2);
  if (ty !== null) includePoint(build, quadAt(x0, x1, x2, ty), quadAt(y0, y1, y2, ty));
};

const quadAt = (p0: number, p1: number, p2: number, t: number): number => {
  const inverse = 1 - t;
  return inverse * inverse * p0 + 2 * inverse * t * p1 + t * t * p2;
};

const quadExtremum = (p0: number, p1: number, p2: number): number | null => {
  const denominator = p0 - 2 * p1 + p2;
  if (Math.abs(denominator) < 1e-12) return null;
  const t = (p0 - p1) / denominator;
  return t > 0 && t < 1 ? t : null;
};

const applySegment = (build: PathBuild, segment: SvgPathSegment, index: number): void => {
  const relative = segment.type === segment.type.toLowerCase();
  const upper = segment.type.toUpperCase();
  const values = segment.values;
  const fromX = build.x;
  const fromY = build.y;
  const resolveX = (value: number): number => (relative ? fromX + value : value);
  const resolveY = (value: number): number => (relative ? fromY + value : value);
  if (upper === "M") {
    closeSubpath(build);
    const x = resolveX(values[0]);
    const y = resolveY(values[1]);
    build.x = x;
    build.y = y;
    build.startX = x;
    build.startY = y;
    build.subpathStart = build.points.length;
    build.subpathClosed = false;
    pushPoint(build, x, y, index);
    build.previous = segment.type;
    return;
  }
  if (upper === "Z") {
    pushPoint(build, build.startX, build.startY, index);
    includePoint(build, build.startX, build.startY);
    build.x = build.startX;
    build.y = build.startY;
    build.subpathClosed = true;
    build.previous = segment.type;
    return;
  }
  const endX = resolveX(values[values.length - 2]);
  const endY = resolveY(values[values.length - 1]);
  includePoint(build, fromX, fromY);
  if (upper === "L") {
    includePoint(build, endX, endY);
    pushPoint(build, endX, endY, index);
  } else if (upper === "H") {
    includePoint(build, endX, fromY);
    pushPoint(build, endX, fromY, index);
  } else if (upper === "V") {
    includePoint(build, fromX, endY);
    pushPoint(build, fromX, endY, index);
  } else if (upper === "C" || upper === "S") {
    const cubic = cubicControls(build, segment, fromX, fromY);
    const curve: CubicCurve = {
      x0: fromX,
      y0: fromY,
      x1: cubic.x1,
      y1: cubic.y1,
      x2: cubic.x2,
      y2: cubic.y2,
      x3: endX,
      y3: endY,
    };
    includeCubicBounds(build, curve);
    flattenCubic(build, index, curve, 0);
    build.lastCubicX = cubic.x2;
    build.lastCubicY = cubic.y2;
  } else if (upper === "Q" || upper === "T") {
    const quad = quadControls(build, segment, fromX, fromY);
    const curve: QuadCurve = {
      x0: fromX,
      y0: fromY,
      x1: quad.x1,
      y1: quad.y1,
      x2: endX,
      y2: endY,
    };
    includeQuadBounds(build, curve);
    flattenQuad(build, index, curve, 0);
    build.lastQuadX = quad.x1;
    build.lastQuadY = quad.y1;
  } else {
    applyArc(build, segment, index, fromX, fromY, relative);
  }
  build.x = endX;
  build.y = endY;
  build.previous = segment.type;
};

const cubicControls = (
  build: PathBuild,
  segment: SvgPathSegment,
  fromX: number,
  fromY: number,
): { readonly x1: number; readonly y1: number; readonly x2: number; readonly y2: number } => {
  const values = segment.values;
  const relative = segment.type === segment.type.toLowerCase();
  if (segment.type.toUpperCase() === "C") {
    return {
      x1: relative ? fromX + values[0] : values[0],
      y1: relative ? fromY + values[1] : values[1],
      x2: relative ? fromX + values[2] : values[2],
      y2: relative ? fromY + values[3] : values[3],
    };
  }
  const reflects = build.previous !== null && /^[CcSs]$/u.test(build.previous);
  return {
    x1: reflects ? 2 * fromX - build.lastCubicX : fromX,
    y1: reflects ? 2 * fromY - build.lastCubicY : fromY,
    x2: relative ? fromX + values[0] : values[0],
    y2: relative ? fromY + values[1] : values[1],
  };
};

const quadControls = (
  build: PathBuild,
  segment: SvgPathSegment,
  fromX: number,
  fromY: number,
): { readonly x1: number; readonly y1: number } => {
  const values = segment.values;
  const relative = segment.type === segment.type.toLowerCase();
  if (segment.type.toUpperCase() === "Q") {
    return {
      x1: relative ? fromX + values[0] : values[0],
      y1: relative ? fromY + values[1] : values[1],
    };
  }
  const reflects = build.previous !== null && /^[QqTt]$/u.test(build.previous);
  return {
    x1: reflects ? 2 * fromX - build.lastQuadX : fromX,
    y1: reflects ? 2 * fromY - build.lastQuadY : fromY,
  };
};

const applyArc = (
  build: PathBuild,
  segment: SvgPathSegment,
  index: number,
  fromX: number,
  fromY: number,
  relative: boolean,
): void => {
  const values = segment.values;
  const endX = relative ? fromX + values[5] : values[5];
  const endY = relative ? fromY + values[6] : values[6];
  if (fromX === endX && fromY === endY) return;
  const parameters: ArcParameters = {
    rx: values[0],
    ry: values[1],
    rotation: values[2],
    largeArc: values[3],
    sweep: values[4],
  };
  const arc = endpointToCenter({ x: fromX, y: fromY }, parameters, { x: endX, y: endY });
  if (arc === null) {
    includePoint(build, endX, endY);
    pushPoint(build, endX, endY, index);
    return;
  }
  includeArcExtremes(build, arc);
  includePoint(build, endX, endY);
  flattenArc(build, index, arc, endX, endY);
};

const compileSegments = (segments: readonly SvgPathSegment[]): CompiledPath => {
  const build = createBuild();
  for (let index = 0; index < segments.length; index += 1) {
    applySegment(build, segments[index], index);
  }
  closeSubpath(build);
  const totalLength =
    build.cumulative.length === 0 ? 0 : build.cumulative[build.cumulative.length - 1];
  const bbox = build.hasBounds
    ? {
        x: build.minX,
        y: build.minY,
        width: build.maxX - build.minX,
        height: build.maxY - build.minY,
      }
    : EMPTY_BBOX;
  return {
    points: build.points,
    cumulative: Float64Array.from(build.cumulative),
    vertexSegment: Int32Array.from(build.vertexSegment),
    subpaths: build.subpaths,
    totalLength,
    bbox,
  };
};

const compiledPaths = new WeakMap<ParsedSvgPath, CompiledPath>();

const compiledFor = (parsed: ParsedSvgPath): CompiledPath => {
  const existing = compiledPaths.get(parsed);
  if (existing !== undefined) return existing;
  const compiled = compileSegments(parsed.segments);
  compiledPaths.set(parsed, compiled);
  return compiled;
};

const pathCache = new Map<string, ParsedSvgPath>();

let lastRaw: string | null = null;

let lastParsed: ParsedSvgPath | null = null;

export function parseSvgPathData(d: string | null | undefined): ParsedSvgPath {
  const raw = typeof d === "string" ? d : "";
  if (lastParsed !== null && lastRaw === raw) return lastParsed;
  const cached = pathCache.get(raw);
  if (cached !== undefined) {
    lastRaw = raw;
    lastParsed = cached;
    return cached;
  }
  const segments = parsePathSegments(raw);
  const compiled = compileSegments(segments);
  const parsed: ParsedSvgPath = {
    raw,
    segments,
    totalLength: compiled.totalLength,
    bbox: compiled.bbox,
  };
  compiledPaths.set(parsed, compiled);
  if (raw.length <= MAX_CACHED_PATH_STRING_LENGTH) {
    if (pathCache.size >= MAX_PARSED_PATH_CACHE) {
      const oldest = pathCache.keys().next();
      if (!oldest.done) pathCache.delete(oldest.value);
    }
    pathCache.set(raw, parsed);
  }
  lastRaw = raw;
  lastParsed = parsed;
  return parsed;
}

const clampDistance = (distance: number, totalLength: number): number =>
  Math.min(Math.max(distance, 0), totalLength);

// Index of the polyline vertex whose cumulative length is the last one at or below
// the target. Duplicate cumulative values resolve forward, so a move's zero-length
// vertex never shadows the edge that follows it.
const locateVertex = (compiled: CompiledPath, target: number): number => {
  const { cumulative } = compiled;
  let low = 0;
  let high = cumulative.length - 1;
  while (low + 1 < high) {
    const middle = (low + high) >> 1;
    if (cumulative[middle] <= target) low = middle;
    else high = middle;
  }
  return low;
};

const pointAtCompiledLength = (compiled: CompiledPath, distance: number): SvgPoint2D => {
  const { points, cumulative, totalLength } = compiled;
  if (points.length === 0) return { x: 0, y: 0 };
  if (totalLength === 0) return points[0];
  const target = clampDistance(distance, totalLength);
  const index = locateVertex(compiled, target);
  const start = cumulative[index];
  const end = cumulative[index + 1];
  const span = end - start;
  const ratio = span === 0 ? 0 : (target - start) / span;
  const from = points[index];
  const to = points[index + 1];
  return { x: from.x + (to.x - from.x) * ratio, y: from.y + (to.y - from.y) * ratio };
};

export function getPathPointAtLength(parsed: ParsedSvgPath, distance: number): SvgPoint2D {
  return pointAtCompiledLength(compiledFor(parsed), distance);
}

export function getPathSegmentAtDistance(
  parsed: ParsedSvgPath,
  distance: number,
): SvgPathSegment | null {
  if (parsed.segments.length === 0) return null;
  const compiled = compiledFor(parsed);
  if (compiled.points.length === 0) return null;
  if (compiled.totalLength === 0) return parsed.segments[0];
  const target = clampDistance(distance, compiled.totalLength);
  const index = locateVertex(compiled, target);
  const segmentIndex = compiled.vertexSegment[index + 1] ?? compiled.vertexSegment[index];
  return parsed.segments[segmentIndex] ?? null;
}

const cross = (from: SvgPoint2D, to: SvgPoint2D, point: SvgPoint2D): number =>
  (to.x - from.x) * (point.y - from.y) - (point.x - from.x) * (to.y - from.y);

const windingContribution = (from: SvgPoint2D, to: SvgPoint2D, point: SvgPoint2D): number => {
  if (from.y <= point.y) {
    if (to.y > point.y && cross(from, to, point) > 0) return 1;
  } else if (to.y <= point.y && cross(from, to, point) < 0) {
    return -1;
  }
  return 0;
};

const edgeCrosses = (from: SvgPoint2D, to: SvgPoint2D, point: SvgPoint2D): boolean => {
  if (from.y > point.y === to.y > point.y) return false;
  const x = from.x + ((point.y - from.y) * (to.x - from.x)) / (to.y - from.y);
  return point.x < x;
};

const isPointInCompiledFill = (
  compiled: CompiledPath,
  point: SvgPoint2D,
  fillRule: "nonzero" | "evenodd",
): boolean => {
  let winding = 0;
  let crossings = 0;
  for (const subpath of compiled.subpaths) {
    for (let index = subpath.start; index + 1 < subpath.end; index += 1) {
      const from = compiled.points[index];
      const to = compiled.points[index + 1];
      if (fillRule === "evenodd") {
        if (edgeCrosses(from, to, point)) crossings += 1;
      } else {
        winding += windingContribution(from, to, point);
      }
    }
    if (subpath.closed || subpath.end - subpath.start < 2) continue;
    const from = compiled.points[subpath.end - 1];
    const to = compiled.points[subpath.start];
    if (fillRule === "evenodd") {
      if (edgeCrosses(from, to, point)) crossings += 1;
    } else {
      winding += windingContribution(from, to, point);
    }
  }
  return fillRule === "evenodd" ? crossings % 2 === 1 : winding !== 0;
};

const distanceToSegment = (point: SvgPoint2D, from: SvgPoint2D, to: SvgPoint2D): number => {
  const dx = to.x - from.x;
  const dy = to.y - from.y;
  const lengthSquared = dx * dx + dy * dy;
  if (lengthSquared === 0) return Math.hypot(point.x - from.x, point.y - from.y);
  const raw = ((point.x - from.x) * dx + (point.y - from.y) * dy) / lengthSquared;
  const t = Math.min(1, Math.max(0, raw));
  return Math.hypot(point.x - (from.x + t * dx), point.y - (from.y + t * dy));
};

const isPointInCompiledStroke = (
  compiled: CompiledPath,
  point: SvgPoint2D,
  strokeWidth: number,
): boolean => {
  const half = Math.max(strokeWidth, 0) / 2;
  for (const subpath of compiled.subpaths) {
    for (let index = subpath.start; index + 1 < subpath.end; index += 1) {
      if (distanceToSegment(point, compiled.points[index], compiled.points[index + 1]) <= half) {
        return true;
      }
    }
  }
  return false;
};

export function isPointInParsedPathFill(
  parsed: ParsedSvgPath,
  point: SvgPoint2D,
  fillRule: "nonzero" | "evenodd" = "nonzero",
): boolean {
  return isPointInCompiledFill(compiledFor(parsed), point, fillRule);
}

export function isPointInParsedPathStroke(
  parsed: ParsedSvgPath,
  point: SvgPoint2D,
  strokeWidth = 1,
): boolean {
  return isPointInCompiledStroke(compiledFor(parsed), point, strokeWidth);
}

// --- basic shapes -----------------------------------------------------------

const readNumber = (element: SvgGeometryElementLike, name: string, fallback = 0): number => {
  const raw = element.getAttribute(name);
  if (raw === null) return fallback;
  const value = Number.parseFloat(raw);
  return Number.isFinite(value) ? value : fallback;
};

const rectSegments = (element: SvgGeometryElementLike): SvgPathSegment[] => {
  const x = readNumber(element, "x");
  const y = readNumber(element, "y");
  const width = readNumber(element, "width");
  const height = readNumber(element, "height");
  if (width <= 0 || height <= 0) return [];
  let rx = readNumber(element, "rx", Number.NaN);
  let ry = readNumber(element, "ry", Number.NaN);
  if (!Number.isFinite(rx) && !Number.isFinite(ry)) {
    rx = 0;
    ry = 0;
  } else if (!Number.isFinite(rx)) {
    rx = ry;
  } else if (!Number.isFinite(ry)) {
    ry = rx;
  }
  rx = Math.min(Math.max(rx, 0), width / 2);
  ry = Math.min(Math.max(ry, 0), height / 2);
  if (rx === 0 || ry === 0) {
    return [
      { type: "M", values: [x, y] },
      { type: "L", values: [x + width, y] },
      { type: "L", values: [x + width, y + height] },
      { type: "L", values: [x, y + height] },
      { type: "Z", values: [] },
    ];
  }
  return [
    { type: "M", values: [x + rx, y] },
    { type: "L", values: [x + width - rx, y] },
    { type: "A", values: [rx, ry, 0, 0, 1, x + width, y + ry] },
    { type: "L", values: [x + width, y + height - ry] },
    { type: "A", values: [rx, ry, 0, 0, 1, x + width - rx, y + height] },
    { type: "L", values: [x + rx, y + height] },
    { type: "A", values: [rx, ry, 0, 0, 1, x, y + height - ry] },
    { type: "L", values: [x, y + ry] },
    { type: "A", values: [rx, ry, 0, 0, 1, x + rx, y] },
    { type: "Z", values: [] },
  ];
};

const ellipseSegments = (
  element: SvgGeometryElementLike,
  radiusXName: string,
  radiusYName: string,
): SvgPathSegment[] => {
  const cx = readNumber(element, "cx");
  const cy = readNumber(element, "cy");
  const rx = readNumber(element, radiusXName);
  const ry = readNumber(element, radiusYName);
  if (rx <= 0 || ry <= 0) return [];
  return [
    { type: "M", values: [cx + rx, cy] },
    { type: "A", values: [rx, ry, 0, 1, 1, cx - rx, cy] },
    { type: "A", values: [rx, ry, 0, 1, 1, cx + rx, cy] },
    { type: "Z", values: [] },
  ];
};

const polylineSegments = (element: SvgGeometryElementLike, close: boolean): SvgPathSegment[] => {
  const points = parseSvgPointList(element.getAttribute("points"));
  if (points.length === 0) return [];
  const segments: SvgPathSegment[] = [{ type: "M", values: [points[0].x, points[0].y] }];
  for (let index = 1; index < points.length; index += 1) {
    segments.push({ type: "L", values: [points[index].x, points[index].y] });
  }
  if (close) segments.push({ type: "Z", values: [] });
  return segments;
};

const shapeSegments = (element: SvgGeometryElementLike, localName: string): SvgPathSegment[] => {
  if (localName === "rect") return rectSegments(element);
  if (localName === "circle") return ellipseSegments(element, "r", "r");
  if (localName === "ellipse") return ellipseSegments(element, "rx", "ry");
  if (localName === "line") {
    return [
      { type: "M", values: [readNumber(element, "x1"), readNumber(element, "y1")] },
      { type: "L", values: [readNumber(element, "x2"), readNumber(element, "y2")] },
    ];
  }
  if (localName === "polyline") return polylineSegments(element, false);
  if (localName === "polygon") return polylineSegments(element, true);
  return [];
};

const elementGeometry = (element: SvgGeometryElementLike): CompiledPath | null => {
  const localName = localNameOf(element);
  if (localName === "path") return compiledFor(parseSvgPathData(element.getAttribute("d")));
  if (!GEOMETRY_LOCALS.has(localName)) return null;
  return compileSegments(shapeSegments(element, localName));
};

// --- public element geometry ------------------------------------------------

// 8-point Gauss-Legendre nodes/weights on [0, 1] for exact ellipse circumference (~15 digits).
const GL8_NODES: readonly number[] = [
  0.019855071751231884, 0.10166676129318663, 0.2372337950418355, 0.4082826787521751,
  0.5917173212478249, 0.7627662049581645, 0.8983332387068134, 0.9801449282487681,
];
const GL8_WEIGHTS: readonly number[] = [
  0.05061426814518813, 0.11119051722668724, 0.15685332293894364, 0.181341891689181,
  0.181341891689181, 0.15685332293894364, 0.11119051722668724, 0.05061426814518813,
];

function ellipseCircumference(rx: number, ry: number): number {
  if (rx <= 0 || ry <= 0) return 0;
  if (rx === ry) return TWO_PI * rx;
  const halfPi = Math.PI / 2;
  let sum = 0;
  for (let i = 0; i < GL8_NODES.length; i++) {
    const theta = GL8_NODES[i] * halfPi;
    const dx = rx * Math.sin(theta);
    const dy = ry * Math.cos(theta);
    sum += GL8_WEIGHTS[i] * Math.hypot(dx, dy);
  }
  return 4 * halfPi * sum;
}

export function computeSvgElementTotalLength(element: SvgGeometryElementLike): number {
  const localName = localNameOf(element);
  if (localName === "circle") {
    const r = readNumber(element, "r");
    return r > 0 ? TWO_PI * r : 0;
  }
  if (localName === "ellipse") {
    return ellipseCircumference(readNumber(element, "rx"), readNumber(element, "ry"));
  }
  const geometry = elementGeometry(element);
  return geometry === null ? 0 : geometry.totalLength;
}

export function computeSvgElementPointAtLength(
  element: SvgGeometryElementLike,
  distance: number,
): SvgPoint2D {
  const geometry = elementGeometry(element);
  return geometry === null ? { x: 0, y: 0 } : pointAtCompiledLength(geometry, distance);
}

const unionBounds = (
  bounds: { minX: number; minY: number; maxX: number; maxY: number; has: boolean },
  box: SvgBBox2D,
  matrix: SvgMatrix2D,
): void => {
  const corners: SvgPoint2D[] = [
    { x: box.x, y: box.y },
    { x: box.x + box.width, y: box.y },
    { x: box.x + box.width, y: box.y + box.height },
    { x: box.x, y: box.y + box.height },
  ];
  for (const corner of corners) {
    const x = matrix.a * corner.x + matrix.c * corner.y + matrix.e;
    const y = matrix.b * corner.x + matrix.d * corner.y + matrix.f;
    if (x < bounds.minX) bounds.minX = x;
    if (y < bounds.minY) bounds.minY = y;
    if (x > bounds.maxX) bounds.maxX = x;
    if (y > bounds.maxY) bounds.maxY = y;
  }
  bounds.has = true;
};

const containerBBox = (element: SvgGeometryElementLike): SvgBBox2D => {
  const bounds = {
    minX: Number.POSITIVE_INFINITY,
    minY: Number.POSITIVE_INFINITY,
    maxX: Number.NEGATIVE_INFINITY,
    maxY: Number.NEGATIVE_INFINITY,
    has: false,
  };
  for (const child of childElements(element)) {
    if (isNonRenderedSvgElement(child)) continue;
    const box = computeSvgElementBBox(child);
    if (box.width === 0 && box.height === 0) continue;
    unionBounds(bounds, box, composeSvgTransformAttribute(child.getAttribute("transform")));
  }
  if (!bounds.has) return EMPTY_BBOX;
  return {
    x: bounds.minX,
    y: bounds.minY,
    width: bounds.maxX - bounds.minX,
    height: bounds.maxY - bounds.minY,
  };
};

export function computeSvgElementBBox(element: SvgGeometryElementLike): SvgBBox2D {
  const localName = localNameOf(element);
  if (GEOMETRY_LOCALS.has(localName)) {
    const geometry = elementGeometry(element);
    return geometry === null ? EMPTY_BBOX : geometry.bbox;
  }
  if (CONTAINER_LOCALS.has(localName)) return containerBBox(element);
  return EMPTY_BBOX;
}

export function isSvgPointInFill(
  element: SvgGeometryElementLike,
  point?: { readonly x?: number; readonly y?: number } | null,
): boolean {
  const geometry = elementGeometry(element);
  if (geometry === null) return false;
  const target = { x: point?.x ?? 0, y: point?.y ?? 0 };
  return isPointInCompiledFill(geometry, target, fillRuleOf(element));
}

export function isSvgPointInStroke(
  element: SvgGeometryElementLike,
  point?: { readonly x?: number; readonly y?: number } | null,
): boolean {
  const geometry = elementGeometry(element);
  if (geometry === null) return false;
  const target = { x: point?.x ?? 0, y: point?.y ?? 0 };
  return isPointInCompiledStroke(geometry, target, readNumber(element, "stroke-width", 1));
}

const fillRuleOf = (element: SvgGeometryElementLike): "nonzero" | "evenodd" => {
  const attribute = (element.getAttribute("fill-rule") ?? "").trim().toLowerCase();
  if (attribute === "evenodd") return "evenodd";
  const style = element.getAttribute("style");
  if (style !== null && /fill-rule\s*:\s*evenodd/iu.test(style)) return "evenodd";
  return "nonzero";
};

export function getSvgPathSegmentAtLength(
  element: SvgGeometryElementLike,
  distance: number,
): SvgPathSegment | null {
  if (!Number.isFinite(distance)) throw new TypeError("The distance is not a finite number.");
  if (localNameOf(element) !== "path") return null;
  const parsed = parseSvgPathData(element.getAttribute("d"));
  return getPathSegmentAtDistance(parsed, distance);
}

// --- transforms -------------------------------------------------------------

const parseViewBox = (raw: string | null): SvgBBox2D | null => {
  if (raw === null) return null;
  const parts = raw
    .trim()
    .split(/[\s,]+/u)
    .map(Number);
  if (parts.length !== 4 || parts.some((value) => !Number.isFinite(value))) return null;
  return { x: parts[0], y: parts[1], width: parts[2], height: parts[3] };
};

const multiply2D = (left: SvgMatrix2D, right: SvgMatrix2D): SvgMatrix2D => ({
  a: left.a * right.a + left.c * right.b,
  b: left.b * right.a + left.d * right.b,
  c: left.a * right.c + left.c * right.d,
  d: left.b * right.c + left.d * right.d,
  e: left.a * right.e + left.c * right.f + left.e,
  f: left.b * right.e + left.d * right.f + left.f,
});

// The viewBox mapping for one <svg>: uniform meet scale, centred, then offset by the
// viewBox origin. Width and height default to the viewBox, which makes it the identity.
const viewBoxMatrix = (element: SvgGeometryElementLike): SvgMatrix2D => {
  const box = parseViewBox(element.getAttribute("viewBox"));
  if (box === null || box.width <= 0 || box.height <= 0) return IDENTITY;
  const width = readNumber(element, "width", box.width);
  const height = readNumber(element, "height", box.height);
  if (width <= 0 || height <= 0) return IDENTITY;
  const scale = Math.min(width / box.width, height / box.height);
  return {
    a: scale,
    b: 0,
    c: 0,
    d: scale,
    e: (width - box.width * scale) / 2 - box.x * scale,
    f: (height - box.height * scale) / 2 - box.y * scale,
  };
};

export function computeSvgElementCTM(element: SvgGeometryElementLike): SvgMatrix2D | null {
  let matrix: SvgMatrix2D = IDENTITY;
  let node: SvgGeometryElementLike | null = element;
  while (node !== null) {
    matrix = multiply2D(composeSvgTransformAttribute(node.getAttribute("transform")), matrix);
    if (localNameOf(node) === "svg") return multiply2D(viewBoxMatrix(node), matrix);
    node = parentElementOf(node);
  }
  return null;
}

export function computeSvgElementScreenCTM(element: SvgGeometryElementLike): SvgMatrix2D | null {
  let matrix: SvgMatrix2D = IDENTITY;
  let node: SvgGeometryElementLike | null = element;
  let sawViewport = false;
  while (node !== null) {
    matrix = multiply2D(composeSvgTransformAttribute(node.getAttribute("transform")), matrix);
    if (localNameOf(node) === "svg") {
      matrix = multiply2D(viewBoxMatrix(node), matrix);
      sawViewport = true;
    }
    node = parentElementOf(node);
  }
  return sawViewport ? matrix : null;
}

// --- installation -----------------------------------------------------------

const isSvgNamespace = (element: SvgGeometryElementLike): boolean =>
  String(element.namespaceURI ?? "") === SVG_NS;

const requireGeometryElement = (receiver: unknown): SvgGeometryElementLike => {
  if (!isElementLike(receiver) || !isSvgNamespace(receiver))
    throw new TypeError("Illegal invocation");
  if (!GEOMETRY_LOCALS.has(localNameOf(receiver))) throw new TypeError("Illegal invocation");
  return receiver;
};

const requireGraphicsElement = (receiver: unknown): SvgGeometryElementLike => {
  if (!isElementLike(receiver) || !isSvgNamespace(receiver))
    throw new TypeError("Illegal invocation");
  return receiver;
};

const requirePathElement = (receiver: unknown): SvgGeometryElementLike => {
  const element = requireGeometryElement(receiver);
  if (localNameOf(element) !== "path") throw new TypeError("Illegal invocation");
  return element;
};

const requireSvgRoot = (receiver: unknown): SvgGeometryElementLike => {
  if (!isElementLike(receiver) || !isSvgNamespace(receiver) || localNameOf(receiver) !== "svg") {
    throw new TypeError("Illegal invocation");
  }
  return receiver;
};

const toFiniteFloat = (value: unknown): number => {
  const converted = Math.fround(Number(value));
  if (!Number.isFinite(converted)) throw new TypeError("The value is not a finite float.");
  return converted;
};

const requireArgumentCount = (actual: number, required: number): void => {
  if (actual < required) {
    throw new TypeError(
      `${required} argument${required === 1 ? "" : "s"} required, but only ${actual} present.`,
    );
  }
};

const readPointArgument = (value: unknown): { readonly x: number; readonly y: number } | null => {
  if (typeof value !== "object" || value === null) return null;
  const x: unknown = Reflect.get(value, "x");
  const y: unknown = Reflect.get(value, "y");
  return {
    x: typeof x === "number" && Number.isFinite(x) ? x : 0,
    y: typeof y === "number" && Number.isFinite(y) ? y : 0,
  };
};

const defineMethod = (prototype: object, name: string, value: object): void => {
  Object.defineProperty(prototype, name, {
    writable: true,
    enumerable: true,
    configurable: true,
    value,
  });
};

const installGeometryMethods = (prototype: object): void => {
  defineMethod(prototype, "getTotalLength", function (this: unknown): number {
    return computeSvgElementTotalLength(requireGeometryElement(this));
  });
  defineMethod(
    prototype,
    "getPointAtLength",
    function (this: unknown, distance?: unknown): SVGPoint {
      const element = requireGeometryElement(this);
      requireArgumentCount(arguments.length, 1);
      const point = computeSvgElementPointAtLength(element, toFiniteFloat(distance));
      return createDetachedSVGPoint(point.x, point.y);
    },
  );
  defineMethod(prototype, "isPointInFill", function (this: unknown, point?: unknown): boolean {
    const element = requireGeometryElement(this);
    return isSvgPointInFill(element, readPointArgument(point));
  });
  defineMethod(prototype, "isPointInStroke", function (this: unknown, point?: unknown): boolean {
    const element = requireGeometryElement(this);
    return isSvgPointInStroke(element, readPointArgument(point));
  });
};

const installGraphicsMethods = (prototype: object): void => {
  defineMethod(prototype, "getBBox", function (this: unknown): SVGRect {
    const box = computeSvgElementBBox(requireGraphicsElement(this));
    return createDetachedSVGRect(box.x, box.y, box.width, box.height);
  });
  defineMethod(prototype, "getCTM", function (this: unknown): SVGMatrix | null {
    const matrix = computeSvgElementCTM(requireGraphicsElement(this));
    return matrix === null ? null : createDetachedSVGMatrix(matrix);
  });
  defineMethod(prototype, "getScreenCTM", function (this: unknown): SVGMatrix | null {
    const matrix = computeSvgElementScreenCTM(requireGraphicsElement(this));
    return matrix === null ? null : createDetachedSVGMatrix(matrix);
  });
};

const installPathMethods = (prototype: object): void => {
  defineMethod(
    prototype,
    "getPathSegmentAtLength",
    function (this: unknown, distance?: unknown): SvgPathSegment | null {
      const element = requirePathElement(this);
      requireArgumentCount(arguments.length, 1);
      return getSvgPathSegmentAtLength(element, toFiniteFloat(distance));
    },
  );
};

const installSvgRootFactories = (prototype: object): void => {
  defineMethod(prototype, "createSVGNumber", function (this: unknown): SVGNumber {
    requireSvgRoot(this);
    return createDetachedSVGNumber();
  });
  defineMethod(prototype, "createSVGLength", function (this: unknown): SVGLength {
    requireSvgRoot(this);
    return createDetachedSVGLength();
  });
  defineMethod(prototype, "createSVGAngle", function (this: unknown): SVGAngle {
    requireSvgRoot(this);
    return createDetachedSVGAngle();
  });
  defineMethod(prototype, "createSVGPoint", function (this: unknown): SVGPoint {
    requireSvgRoot(this);
    return createDetachedSVGPoint();
  });
  defineMethod(prototype, "createSVGMatrix", function (this: unknown): SVGMatrix {
    requireSvgRoot(this);
    return createDetachedSVGMatrix();
  });
  defineMethod(prototype, "createSVGRect", function (this: unknown): SVGRect {
    requireSvgRoot(this);
    return createDetachedSVGRect();
  });
  defineMethod(prototype, "createSVGTransform", function (this: unknown): SVGTransform {
    requireSvgRoot(this);
    return createDetachedSVGTransform();
  });
  defineMethod(
    prototype,
    "createSVGTransformFromMatrix",
    function (this: unknown, matrix?: SvgMatrixInit): SVGTransform {
      requireSvgRoot(this);
      return createDetachedSVGTransformFromMatrix(matrix ?? {});
    },
  );
};

export function installSvgGeometryMethods(targets: SvgGeometryInstallTargets): void {
  installGeometryMethods(targets.SVGGeometryElement.prototype);
  installGraphicsMethods(targets.SVGGraphicsElement.prototype);
  installPathMethods(targets.SVGPathElement.prototype);
  if (targets.SVGSVGElement !== undefined) {
    installSvgRootFactories(targets.SVGSVGElement.prototype);
  }
}
