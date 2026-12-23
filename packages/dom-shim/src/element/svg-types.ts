// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines SVG value and animated-value types over an element's content attributes.
// The attribute is the only storage: reads parse it and writes serialise back.

import { DOMRect } from "./rect.js";
import { defineWebidlConstants } from "../webidl.js";

// Any constructible class the constants installer can write to.
interface SvgInterfaceCtor {
  prototype: object;
}

export interface SvgAttributeHost {
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
}

export interface SvgMatrixInit {
  a?: number;
  b?: number;
  c?: number;
  d?: number;
  e?: number;
  f?: number;
}

export interface SvgEnumerationSpec {
  readonly initial: number;
  readonly keywords: readonly string[];
}

export interface SvgLengthValue {
  readonly value: number;
  readonly unit: number;
}

export interface SvgAngleValue {
  readonly value: number;
  readonly unit: number;
}

interface Slot<T> {
  readonly readOnly: boolean;
  read(): T;
  write(value: T): void;
}

interface Pair<B, A> {
  readonly base: B;
  readonly anim: A;
}

interface PointValue {
  readonly x: number;
  readonly y: number;
}

interface RectValue {
  readonly x: number;
  readonly y: number;
  readonly width: number;
  readonly height: number;
}

interface Matrix {
  readonly a: number;
  readonly b: number;
  readonly c: number;
  readonly d: number;
  readonly e: number;
  readonly f: number;
}

interface TransformValue {
  readonly type: number;
  readonly matrix: Matrix;
  readonly angle: number;
  readonly center: PointValue | null;
}

interface PreserveAspectRatioValue {
  readonly align: number;
  readonly meetOrSlice: number;
}

const INTERNAL_TOKEN: unique symbol = Symbol("kitesurfSvgTypeToken");

const illegalConstructor = (): TypeError => new TypeError("Illegal constructor");

const illegalInvocation = (): TypeError => new TypeError("Illegal invocation");

// animVal and everything reachable from it is read-only; any mutator throws this
// (SVGLength-convertToSpecifiedUnits-readonly.html).
const readOnlyError = (): DOMException =>
  new DOMException("The object is read-only.", "NoModificationAllowedError");

const indexSizeError = (): DOMException =>
  new DOMException("The index is out of range.", "IndexSizeError");

const notSupportedError = (): DOMException =>
  new DOMException("The unit type is not supported.", "NotSupportedError");

const syntaxError = (): DOMException =>
  new DOMException("The value is not a valid SVG value.", "SyntaxError");

const slotOf = <T>(slots: WeakMap<object, Slot<T>>, receiver: unknown): Slot<T> => {
  if (typeof receiver !== "object" || receiver === null) throw illegalInvocation();
  const slot = slots.get(receiver);
  if (slot === undefined) throw illegalInvocation();
  return slot;
};

const pairOf = <B, A>(pairs: WeakMap<object, Pair<B, A>>, receiver: unknown): Pair<B, A> => {
  if (typeof receiver !== "object" || receiver === null) throw illegalInvocation();
  const pair = pairs.get(receiver);
  if (pair === undefined) throw illegalInvocation();
  return pair;
};

const requireArguments = (actual: number, required: number): void => {
  if (actual < required) {
    throw new TypeError(
      `${required} argument${required === 1 ? "" : "s"} required, but only ${actual} present.`,
    );
  }
};

const trimCssWhitespace = (value: string): string =>
  value.replace(/^[ \t\n\r\f]+|[ \t\n\r\f]+$/gu, "");

const NUMBER_TEXT = /^[+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?$/u;
const INTEGER_TEXT = /^[+-]?\d+$/u;

const toFloat = (value: unknown): number => {
  const converted = Math.fround(Number(value));
  if (!Number.isFinite(converted)) throw new TypeError("The value is not a finite float.");
  return converted;
};

const toInt32 = (value: unknown): number => Number(value) | 0;
const toUint16 = (value: unknown): number => Number(value) & 0xffff;
const toUint32 = (value: unknown): number => Number(value) >>> 0;

const parseNumberText = (raw: string | null): number | null => {
  if (raw === null) return null;
  const text = trimCssWhitespace(raw);
  if (!NUMBER_TEXT.test(text)) return null;
  const value = Number(text);
  return Number.isFinite(value) ? Math.fround(value) : null;
};

const parseIntegerText = (raw: string | null): number | null => {
  if (raw === null) return null;
  const text = trimCssWhitespace(raw);
  if (!INTEGER_TEXT.test(text)) return null;
  const value = Number(text);
  if (!Number.isFinite(value)) return null;
  return Math.min(Math.max(Math.trunc(value), -2147483648), 2147483647);
};

const parseBooleanText = (raw: string | null): boolean | null => {
  if (raw === "true") return true;
  if (raw === "false") return false;
  return null;
};

// Shortest decimal that round-trips through the float32 the attribute stores, so a
// frounded 1.57 serialises as "1.57" rather than the full double expansion.
const formatNumber = (value: number): string => {
  if (!Number.isFinite(value)) return String(value);
  const normalized = value === 0 ? 0 : value;
  if (Number.isInteger(normalized)) return String(normalized);
  const target = Math.fround(normalized);
  for (let precision = 1; precision <= 7; precision += 1) {
    const candidate = Number(normalized.toPrecision(precision));
    if (Math.fround(candidate) === target) return String(candidate);
  }
  return String(normalized);
};

const attributeSlot = <T>(
  host: SvgAttributeHost,
  attribute: string,
  parse: (raw: string | null) => T,
  serialize: (value: T) => string,
  readOnly: boolean,
): Slot<T> => {
  // Re-parsing on every read made list iteration quadratic: one pass over an
  // N-item list read the attribute 4N+1 times. Element.getAttribute serves a
  // cached array, so comparing the raw string is a pointer compare in practice.
  let cachedRaw: string | null = null;
  let cachedValue: T | undefined;
  let hasCached = false;
  return {
    readOnly,
    read: () => {
      const raw = host.getAttribute(attribute);
      if (hasCached && raw === cachedRaw) return cachedValue as T;
      const value = parse(raw);
      cachedRaw = raw;
      cachedValue = value;
      hasCached = true;
      return value;
    },
    write(value) {
      if (readOnly) throw readOnlyError();
      host.setAttribute(attribute, serialize(value));
      hasCached = false;
    },
  };
};

const withInitial =
  <T>(parse: (raw: string | null) => T | null, initial: T) =>
  (raw: string | null): T =>
    parse(raw) ?? initial;

// One wrapper and both value objects are cached per host and attribute, so repeated reads keep
// their identity across attribute mutations (SameObject-identity.html).
const cached = <T extends object>(
  cache: WeakMap<object, Map<string, T>>,
  host: object,
  attribute: string,
  create: () => T,
): T => {
  let byAttribute = cache.get(host);
  if (byAttribute === undefined) {
    byAttribute = new Map();
    cache.set(host, byAttribute);
  }
  const existing = byAttribute.get(attribute);
  if (existing !== undefined) return existing;
  const created = create();
  byAttribute.set(attribute, created);
  return created;
};

const defineConstants = (
  target: SvgInterfaceCtor,
  constants: Readonly<Record<string, number>>,
): void => defineWebidlConstants(target, target.prototype, constants);

export const SVGUnitTypes = Object.freeze({
  SVG_UNIT_TYPE_UNKNOWN: 0,
  SVG_UNIT_TYPE_USERSPACEONUSE: 1,
  SVG_UNIT_TYPE_OBJECTBOUNDINGBOX: 2,
});

const LENGTH_UNIT_SUFFIX: readonly (string | undefined)[] = [
  "",
  "",
  "%",
  "em",
  "ex",
  "px",
  "cm",
  "mm",
  "in",
  "pt",
  "pc",
];

const LENGTH_UNIT_BY_SUFFIX = new Map<string, number>([
  ["", 1],
  ["%", 2],
  ["em", 3],
  ["ex", 4],
  ["px", 5],
  ["cm", 6],
  ["mm", 7],
  ["in", 8],
  ["pt", 9],
  ["pc", 10],
]);

const LENGTH_UNIT_PX = new Map<number, number>([
  [1, 1],
  [5, 1],
  [6, 96 / 2.54],
  [7, 96 / 25.4],
  [8, 96],
  [9, 96 / 72],
  [10, 16],
]);

const LENGTH_TEXT = /^([+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?)([a-zA-Z%]*)$/u;

const parseLengthText = (raw: string | null): SvgLengthValue | null => {
  if (raw === null) return null;
  const match = LENGTH_TEXT.exec(trimCssWhitespace(raw));
  if (match === null) return null;
  const value = Number(match[1]);
  const unit = LENGTH_UNIT_BY_SUFFIX.get(match[2].toLowerCase());
  if (!Number.isFinite(value) || unit === undefined) return null;
  return { value: Math.fround(value), unit };
};

const serializeLength = (value: SvgLengthValue): string =>
  `${formatNumber(value.value)}${LENGTH_UNIT_SUFFIX[value.unit] ?? ""}`;

const lengthUnitToPx = (unit: number): number | null => LENGTH_UNIT_PX.get(unit) ?? null;

export type SvgLengthDirection = "x" | "y" | "xy";

const SVG_LENGTHTYPE_PERCENTAGE = 2;

// The percentage basis of a length whose attribute is not on a viewport element is the
// nearest <svg> viewport, so x/width resolve against its width and y/height against its
// height (SVGLength-convertToSpecifiedUnits-percentage-directionality.html).
const parentNodeOf = (node: unknown): unknown => {
  if (typeof node !== "object" || node === null) return null;
  return Reflect.get(node, "parentNode");
};

const localNameOf = (node: unknown): string => {
  if (typeof node !== "object" || node === null) return "";
  const name: unknown = Reflect.get(node, "localName");
  return typeof name === "string" ? name : "";
};

const readAttributeOf = (node: unknown, name: string): string | null => {
  if (typeof node !== "object" || node === null) return null;
  const read: unknown = Reflect.get(node, "getAttribute");
  if (typeof read !== "function") return null;
  const value: unknown = Reflect.apply(read, node, [name]);
  return typeof value === "string" ? value : null;
};

const nearestSvgAncestor = (host: SvgAttributeHost): unknown => {
  let node = parentNodeOf(host);
  while (node !== null && node !== undefined) {
    if (localNameOf(node).toLowerCase() === "svg") return node;
    node = parentNodeOf(node);
  }
  return null;
};

const svgViewportSize = (svg: unknown): { readonly width: number; readonly height: number } => {
  const viewBox = readAttributeOf(svg, "viewBox");
  const box = viewBox === null ? null : parseRectText(viewBox);
  if (box !== null && box.width > 0 && box.height > 0) {
    return { width: box.width, height: box.height };
  }
  return {
    width: lengthAttributePx(readAttributeOf(svg, "width")) ?? 300,
    height: lengthAttributePx(readAttributeOf(svg, "height")) ?? 150,
  };
};

const lengthAttributePx = (raw: string | null): number | null => {
  const value = parseLengthText(raw);
  if (value === null) return null;
  const factor = lengthUnitToPx(value.unit);
  return factor === null ? null : value.value * factor;
};

const resolveSvgViewportBasis = (host: SvgAttributeHost, direction: SvgLengthDirection): number => {
  const svg = nearestSvgAncestor(host);
  if (svg === null) return 0;
  const { width, height } = svgViewportSize(svg);
  if (direction === "x") return width;
  if (direction === "y") return height;
  return Math.hypot(width, height) / Math.SQRT2;
};

// Basis per length slot, so a percentage conversion reads the viewport at call time
// rather than freezing the size the wrapper was created with.
const slotPercentageBases = new WeakMap<object, () => number>();

const percentageBasisOf = (slot: object): number => slotPercentageBases.get(slot)?.() ?? 0;

const lengthUserUnits = (value: SvgLengthValue, basis: number): number => {
  if (value.unit === SVG_LENGTHTYPE_PERCENTAGE) {
    return basis > 0 ? (value.value / 100) * basis : value.value;
  }
  const factor = lengthUnitToPx(value.unit);
  return factor === null ? value.value : value.value * factor;
};

const lengthSpecifiedFromUserUnits = (userUnits: number, unit: number, basis: number): number => {
  if (unit === SVG_LENGTHTYPE_PERCENTAGE) {
    return basis > 0 ? (userUnits / basis) * 100 : userUnits;
  }
  const factor = lengthUnitToPx(unit);
  return factor === null ? userUnits : userUnits / factor;
};

const ANGLE_UNIT_SUFFIX: readonly (string | undefined)[] = ["", "", "deg", "rad", "grad"];

const ANGLE_UNIT_BY_SUFFIX = new Map<string, number>([
  ["", 1],
  ["deg", 2],
  ["rad", 3],
  ["grad", 4],
]);

const ANGLE_TEXT = /^([+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?)([a-zA-Z]*)$/u;

const parseAngleText = (raw: string | null): SvgAngleValue | null => {
  if (raw === null) return null;
  const match = ANGLE_TEXT.exec(trimCssWhitespace(raw));
  if (match === null) return null;
  const value = Number(match[1]);
  const unit = ANGLE_UNIT_BY_SUFFIX.get(match[2].toLowerCase());
  if (!Number.isFinite(value) || unit === undefined) return null;
  return { value: Math.fround(value), unit };
};

const serializeAngle = (value: SvgAngleValue): string =>
  `${formatNumber(value.value)}${ANGLE_UNIT_SUFFIX[value.unit] ?? ""}`;

const angleUnitToDegrees = (unit: number): number => {
  if (unit === 3) return 180 / Math.PI;
  if (unit === 4) return 0.9;
  return 1;
};

const ALIGN_KEYWORDS = [
  "none",
  "xMinYMin",
  "xMidYMin",
  "xMaxYMin",
  "xMinYMid",
  "xMidYMid",
  "xMaxYMid",
  "xMinYMax",
  "xMidYMax",
  "xMaxYMax",
];

const ALIGN_BY_KEYWORD = new Map(ALIGN_KEYWORDS.map((keyword, index) => [keyword, index + 1]));

const MEET_OR_SLICE_BY_KEYWORD = new Map<string, number>([
  ["meet", 1],
  ["slice", 2],
]);

const parsePreserveAspectRatioText = (raw: string | null): PreserveAspectRatioValue | null => {
  if (raw === null) return null;
  const parts = trimCssWhitespace(raw)
    .split(/[ \t\n\r\f]+/u)
    .filter(Boolean);
  if (parts.length < 1 || parts.length > 2) return null;
  const align = ALIGN_BY_KEYWORD.get(parts[0]);
  if (align === undefined) return null;
  const meetOrSlice = parts.length === 2 ? MEET_OR_SLICE_BY_KEYWORD.get(parts[1]) : 1;
  if (meetOrSlice === undefined) return null;
  return { align, meetOrSlice };
};

const serializePreserveAspectRatio = (value: PreserveAspectRatioValue): string => {
  const align = ALIGN_KEYWORDS[value.align - 1] ?? "xMidYMid";
  return `${align} ${value.meetOrSlice === 2 ? "slice" : "meet"}`;
};

// A cursor over one attribute string: the SVG list grammars are comma-wsp separated
// and allow adjacent signed or dotted numbers, which a split cannot express.
interface NumberCursor {
  readonly text: string;
  index: number;
}

const isDigitCode = (code: number): boolean => code >= 0x30 && code <= 0x39;

const isWhitespaceCode = (code: number): boolean =>
  code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;

const skipWhitespace = (cursor: NumberCursor): void => {
  while (isWhitespaceCode(cursor.text.charCodeAt(cursor.index))) cursor.index += 1;
};

// SVG <number>: sign, digits with an optional fraction, or a bare fraction, plus an
// optional exponent. A trailing "." with no digit after it is a parse error.
const scanNumber = (cursor: NumberCursor): number | null => {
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
  return Math.fround(value);
};

const startsNumber = (code: number): boolean => code === 0x2b || code === 0x2d || code === 0x2e;

const parseNumberSequence = (text: string): number[] | null => {
  const cursor: NumberCursor = { text, index: 0 };
  const numbers: number[] = [];
  skipWhitespace(cursor);
  if (cursor.index >= text.length) return numbers;
  while (true) {
    const value = scanNumber(cursor);
    if (value === null) return null;
    numbers.push(value);
    const before = cursor.index;
    skipWhitespace(cursor);
    if (cursor.index >= text.length) return numbers;
    const code = text.charCodeAt(cursor.index);
    if (code === 0x2c) {
      cursor.index += 1;
      skipWhitespace(cursor);
      if (cursor.text.charCodeAt(cursor.index) === 0x2c) return null;
      if (cursor.index >= text.length) return null;
      continue;
    }
    if (cursor.index > before || startsNumber(code)) continue;
    return null;
  }
};

const parseRectText = (raw: string | null): RectValue | null => {
  if (raw === null) return null;
  const numbers = parseNumberSequence(raw);
  if (numbers === null || numbers.length !== 4) return null;
  return { x: numbers[0], y: numbers[1], width: numbers[2], height: numbers[3] };
};

const serializeRect = (value: RectValue): string =>
  [value.x, value.y, value.width, value.height].map(formatNumber).join(" ");

export interface SvgPointValue {
  readonly x: number;
  readonly y: number;
}

// SVG 2 <points>: comma-wsp separated numbers. An invalid token makes the whole value
// invalid, while an odd trailing coordinate is dropped and the pairs before it kept.
export const parseSvgPointList = (raw: string | null): readonly SvgPointValue[] => {
  if (raw === null) return [];
  const cursor: NumberCursor = { text: raw, index: 0 };
  skipWhitespace(cursor);
  if (cursor.index >= raw.length) return [];
  if (raw.charCodeAt(cursor.index) === 0x2c) return [];
  const numbers: number[] = [];
  while (true) {
    const value = scanNumber(cursor);
    if (value === null) return [];
    numbers.push(value);
    const before = cursor.index;
    skipWhitespace(cursor);
    if (cursor.index >= raw.length) break;
    const code = raw.charCodeAt(cursor.index);
    if (code === 0x2c) {
      cursor.index += 1;
      skipWhitespace(cursor);
      if (cursor.index >= raw.length) break;
      if (raw.charCodeAt(cursor.index) === 0x2c) return [];
      continue;
    }
    if (cursor.index > before || startsNumber(code)) continue;
    return [];
  }
  const points: SvgPointValue[] = [];
  for (let index = 0; index + 1 < numbers.length; index += 2) {
    points.push({ x: numbers[index], y: numbers[index + 1] });
  }
  return points;
};

const parsePointList = (raw: string | null): readonly PointValue[] => parseSvgPointList(raw);

const serializePointList = (values: readonly PointValue[]): string =>
  values.map((point) => `${formatNumber(point.x)},${formatNumber(point.y)}`).join(" ");

const parseNumberList = (raw: string | null): readonly number[] =>
  raw === null ? [] : (parseNumberSequence(raw) ?? []);

const serializeNumberList = (values: readonly number[]): string =>
  values.map(formatNumber).join(" ");

const parseLengthList = (raw: string | null): readonly SvgLengthValue[] => {
  if (raw === null) return [];
  const parts = raw.split(/[ \t\n\r\f,]+/u).filter(Boolean);
  const values: SvgLengthValue[] = [];
  for (const part of parts) {
    const value = parseLengthText(part);
    if (value === null) return [];
    values.push(value);
  }
  return values;
};

const serializeLengthList = (values: readonly SvgLengthValue[]): string =>
  values.map(serializeLength).join(" ");

const parseStringList = (raw: string | null): readonly string[] => {
  if (raw === null) return [];
  return trimCssWhitespace(raw)
    .split(/[ \t\n\r\f]+/u)
    .filter(Boolean);
};

const serializeStringList = (values: readonly string[]): string => values.join(" ");

const rotateMatrix = (angle: number, cx: number, cy: number): Matrix => {
  const radians = (angle * Math.PI) / 180;
  const cos = Math.cos(radians);
  const sin = Math.sin(radians);
  return {
    a: cos,
    b: sin,
    c: -sin,
    d: cos,
    e: cx - cos * cx + sin * cy,
    f: cy - sin * cx - cos * cy,
  };
};

const skewXMatrix = (angle: number): Matrix => ({
  a: 1,
  b: 0,
  c: Math.tan((angle * Math.PI) / 180),
  d: 1,
  e: 0,
  f: 0,
});

const skewYMatrix = (angle: number): Matrix => ({
  a: 1,
  b: Math.tan((angle * Math.PI) / 180),
  c: 0,
  d: 1,
  e: 0,
  f: 0,
});

const multiplyMatrix = (left: Matrix, right: Matrix): Matrix => ({
  a: left.a * right.a + left.c * right.b,
  b: left.b * right.a + left.d * right.b,
  c: left.a * right.c + left.c * right.d,
  d: left.b * right.c + left.d * right.d,
  e: left.a * right.e + left.c * right.f + left.e,
  f: left.b * right.e + left.d * right.f + left.f,
});

const TRANSFORM_TYPES = {
  matrix: 1,
  translate: 2,
  scale: 3,
  rotate: 4,
  skewX: 5,
  skewY: 6,
} as const;

const makeTransformValue = (name: string, args: readonly number[]): TransformValue | null => {
  const count = args.length;
  if (name === "matrix") {
    if (count !== 6) return null;
    const [a, b, c, d, e, f] = args;
    return { type: 1, matrix: { a, b, c, d, e, f }, angle: 0, center: null };
  }
  if (name === "translate") {
    if (count < 1 || count > 2) return null;
    const e = args[0];
    const f = count === 2 ? args[1] : 0;
    return { type: 2, matrix: { a: 1, b: 0, c: 0, d: 1, e, f }, angle: 0, center: null };
  }
  if (name === "scale") {
    if (count < 1 || count > 2) return null;
    const a = args[0];
    const d = count === 2 ? args[1] : a;
    return { type: 3, matrix: { a, b: 0, c: 0, d, e: 0, f: 0 }, angle: 0, center: null };
  }
  if (name === "rotate") {
    if (count !== 1 && count !== 3) return null;
    const angle = args[0];
    const center = count === 3 ? { x: args[1], y: args[2] } : null;
    return {
      type: 4,
      matrix: rotateMatrix(angle, center?.x ?? 0, center?.y ?? 0),
      angle,
      center,
    };
  }
  if (name === "skewX") {
    if (count !== 1) return null;
    return { type: 5, matrix: skewXMatrix(args[0]), angle: args[0], center: null };
  }
  if (name === "skewY") {
    if (count !== 1) return null;
    return { type: 6, matrix: skewYMatrix(args[0]), angle: args[0], center: null };
  }
  return null;
};

const isAsciiLetter = (code: number): boolean =>
  (code >= 0x41 && code <= 0x5a) || (code >= 0x61 && code <= 0x7a);

const scanTransformArguments = (cursor: NumberCursor): number[] | null => {
  const args: number[] = [];
  skipWhitespace(cursor);
  if (cursor.text.charCodeAt(cursor.index) === 0x29) return args;
  while (true) {
    const value = scanNumber(cursor);
    if (value === null) return null;
    args.push(value);
    skipWhitespace(cursor);
    const code = cursor.text.charCodeAt(cursor.index);
    if (code === 0x29) return args;
    if (code === 0x2c) {
      cursor.index += 1;
      skipWhitespace(cursor);
      if (cursor.text.charCodeAt(cursor.index) === 0x2c) return null;
      continue;
    }
    if (!startsNumber(code)) return null;
  }
};

const parseTransformList = (raw: string | null): readonly TransformValue[] => {
  if (raw === null) return [];
  const text = trimCssWhitespace(raw);
  if (text === "" || text === "none") return [];
  const cursor: NumberCursor = { text, index: 0 };
  const values: TransformValue[] = [];
  while (true) {
    skipWhitespace(cursor);
    if (cursor.index >= text.length) break;
    if (text.charCodeAt(cursor.index) === 0x2c) return [];
    const nameStart = cursor.index;
    while (isAsciiLetter(text.charCodeAt(cursor.index))) cursor.index += 1;
    if (cursor.index === nameStart) return [];
    const name = text.slice(nameStart, cursor.index);
    skipWhitespace(cursor);
    if (text.charCodeAt(cursor.index) !== 0x28) return [];
    cursor.index += 1;
    const args = scanTransformArguments(cursor);
    if (args === null) return [];
    cursor.index += 1;
    const value = makeTransformValue(name, args);
    if (value === null) return [];
    values.push(value);
  }
  return values;
};

const serializeTransform = (value: TransformValue): string => {
  const { a, b, c, d, e, f } = value.matrix;
  switch (value.type) {
    case TRANSFORM_TYPES.translate:
      return `translate(${formatNumber(e)},${formatNumber(f)})`;
    case TRANSFORM_TYPES.scale:
      return `scale(${formatNumber(a)},${formatNumber(d)})`;
    case TRANSFORM_TYPES.rotate: {
      const angle = formatNumber(value.angle);
      if (value.center === null) return `rotate(${angle})`;
      const centerX = formatNumber(value.center.x);
      const centerY = formatNumber(value.center.y);
      return `rotate(${angle},${centerX},${centerY})`;
    }
    case TRANSFORM_TYPES.skewX:
      return `skewX(${formatNumber(value.angle)})`;
    case TRANSFORM_TYPES.skewY:
      return `skewY(${formatNumber(value.angle)})`;
    default: {
      const parts = [a, b, c, d, e, f].map(formatNumber);
      return `matrix(${parts.join(",")})`;
    }
  }
};

const serializeTransformList = (values: readonly TransformValue[]): string =>
  values.map(serializeTransform).join(" ");

export interface TransformMatrix2D {
  readonly a: number;
  readonly b: number;
  readonly c: number;
  readonly d: number;
  readonly e: number;
  readonly f: number;
}

const IDENTITY_MATRIX: TransformMatrix2D = Object.freeze({
  a: 1,
  b: 0,
  c: 0,
  d: 1,
  e: 0,
  f: 0,
});

// The one transform parser. svg-geometry composes these matrices for CTM and bbox so
// the attribute grammar cannot diverge between the two modules.
export const parseSvgTransformAttribute = (raw: string | null): readonly TransformMatrix2D[] =>
  parseTransformList(raw).map((value) => value.matrix);

export const composeSvgTransformAttribute = (raw: string | null): TransformMatrix2D => {
  let result: TransformMatrix2D = IDENTITY_MATRIX;
  for (const matrix of parseSvgTransformAttribute(raw)) {
    result = multiplyMatrix(result, matrix);
  }
  return result;
};

const numberSlots = new WeakMap<object, Slot<number>>();

export class SVGNumber {
  constructor(token?: symbol, slot?: Slot<number>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    numberSlots.set(this, slot);
  }
  get value(): number {
    return slotOf(numberSlots, this).read();
  }
  set value(value: number) {
    slotOf(numberSlots, this).write(toFloat(value));
  }
}

const lengthSlots = new WeakMap<object, Slot<SvgLengthValue>>();

export class SVGLength {
  static readonly SVG_LENGTHTYPE_UNKNOWN = 0;
  static readonly SVG_LENGTHTYPE_NUMBER = 1;
  static readonly SVG_LENGTHTYPE_PERCENTAGE = 2;
  static readonly SVG_LENGTHTYPE_EMS = 3;
  static readonly SVG_LENGTHTYPE_EXS = 4;
  static readonly SVG_LENGTHTYPE_PX = 5;
  static readonly SVG_LENGTHTYPE_CM = 6;
  static readonly SVG_LENGTHTYPE_MM = 7;
  static readonly SVG_LENGTHTYPE_IN = 8;
  static readonly SVG_LENGTHTYPE_PT = 9;
  static readonly SVG_LENGTHTYPE_PC = 10;

  constructor(token?: symbol, slot?: Slot<SvgLengthValue>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    lengthSlots.set(this, slot);
  }
  get unitType(): number {
    return slotOf(lengthSlots, this).read().unit;
  }
  get value(): number {
    const slot = slotOf(lengthSlots, this);
    return lengthUserUnits(slot.read(), percentageBasisOf(slot));
  }
  set value(value: number) {
    const slot = slotOf(lengthSlots, this);
    const current = slot.read();
    const basis = percentageBasisOf(slot);
    slot.write({
      value: lengthSpecifiedFromUserUnits(toFloat(value), current.unit, basis),
      unit: current.unit,
    });
  }
  get valueInSpecifiedUnits(): number {
    return slotOf(lengthSlots, this).read().value;
  }
  set valueInSpecifiedUnits(value: number) {
    const slot = slotOf(lengthSlots, this);
    slot.write({ value: toFloat(value), unit: slot.read().unit });
  }
  get valueAsString(): string {
    return serializeLength(slotOf(lengthSlots, this).read());
  }
  set valueAsString(value: string) {
    const slot = slotOf(lengthSlots, this);
    const parsed = parseLengthText(String(value));
    if (parsed === null) throw syntaxError();
    slot.write(parsed);
  }
  newValueSpecifiedUnits(unitType: number, valueInSpecifiedUnits: number): void {
    requireArguments(arguments.length, 2);
    const unit = toUint16(unitType);
    const value = toFloat(valueInSpecifiedUnits);
    const slot = slotOf(lengthSlots, this);
    if (slot.readOnly) throw readOnlyError();
    if (LENGTH_UNIT_SUFFIX[unit] === undefined || unit === 0) throw notSupportedError();
    slot.write({ value, unit });
  }
  convertToSpecifiedUnits(unitType: number): void {
    requireArguments(arguments.length, 1);
    const unit = toUint16(unitType);
    const slot = slotOf(lengthSlots, this);
    if (slot.readOnly) throw readOnlyError();
    if (LENGTH_UNIT_SUFFIX[unit] === undefined || unit === 0) throw notSupportedError();
    const current = slot.read();
    const basis = percentageBasisOf(slot);
    const userUnits = lengthUserUnits(current, basis);
    slot.write({ value: lengthSpecifiedFromUserUnits(userUnits, unit, basis), unit });
  }
}

const angleSlots = new WeakMap<object, Slot<SvgAngleValue>>();

export class SVGAngle {
  static readonly SVG_ANGLETYPE_UNKNOWN = 0;
  static readonly SVG_ANGLETYPE_UNSPECIFIED = 1;
  static readonly SVG_ANGLETYPE_DEG = 2;
  static readonly SVG_ANGLETYPE_RAD = 3;
  static readonly SVG_ANGLETYPE_GRAD = 4;

  constructor(token?: symbol, slot?: Slot<SvgAngleValue>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    angleSlots.set(this, slot);
  }
  get unitType(): number {
    return slotOf(angleSlots, this).read().unit;
  }
  get value(): number {
    const current = slotOf(angleSlots, this).read();
    return current.value * angleUnitToDegrees(current.unit);
  }
  set value(value: number) {
    const slot = slotOf(angleSlots, this);
    const current = slot.read();
    slot.write({ value: toFloat(value) / angleUnitToDegrees(current.unit), unit: current.unit });
  }
  get valueInSpecifiedUnits(): number {
    return slotOf(angleSlots, this).read().value;
  }
  set valueInSpecifiedUnits(value: number) {
    const slot = slotOf(angleSlots, this);
    slot.write({ value: toFloat(value), unit: slot.read().unit });
  }
  get valueAsString(): string {
    return serializeAngle(slotOf(angleSlots, this).read());
  }
  set valueAsString(value: string) {
    const slot = slotOf(angleSlots, this);
    const parsed = parseAngleText(String(value));
    if (parsed === null) throw syntaxError();
    slot.write(parsed);
  }
  newValueSpecifiedUnits(unitType: number, valueInSpecifiedUnits: number): void {
    requireArguments(arguments.length, 2);
    const unit = toUint16(unitType);
    const value = toFloat(valueInSpecifiedUnits);
    const slot = slotOf(angleSlots, this);
    if (slot.readOnly) throw readOnlyError();
    if (ANGLE_UNIT_SUFFIX[unit] === undefined || unit === 0) throw notSupportedError();
    slot.write({ value, unit });
  }
  convertToSpecifiedUnits(unitType: number): void {
    requireArguments(arguments.length, 1);
    const unit = toUint16(unitType);
    const slot = slotOf(angleSlots, this);
    if (slot.readOnly) throw readOnlyError();
    if (ANGLE_UNIT_SUFFIX[unit] === undefined || unit === 0) throw notSupportedError();
    const current = slot.read();
    const degrees = current.value * angleUnitToDegrees(current.unit);
    slot.write({ value: degrees / angleUnitToDegrees(unit), unit });
  }
}

const pointSlots = new WeakMap<object, Slot<PointValue>>();

export class SVGPoint {
  constructor(token?: symbol, slot?: Slot<PointValue>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    pointSlots.set(this, slot);
  }
  get x(): number {
    return slotOf(pointSlots, this).read().x;
  }
  set x(value: number) {
    const slot = slotOf(pointSlots, this);
    slot.write({ x: toFloat(value), y: slot.read().y });
  }
  get y(): number {
    return slotOf(pointSlots, this).read().y;
  }
  set y(value: number) {
    const slot = slotOf(pointSlots, this);
    slot.write({ x: slot.read().x, y: toFloat(value) });
  }
  matrixTransform(matrix: SvgMatrixInit): SVGPoint {
    requireArguments(arguments.length, 1);
    const { a, b, c, d, e, f } = readMatrixInit(matrix);
    const point = slotOf(pointSlots, this).read();
    return createDetachedSVGPoint(a * point.x + c * point.y + e, b * point.x + d * point.y + f);
  }
}

const rectSlots = new WeakMap<object, Slot<RectValue>>();

export class SVGRect extends DOMRect {
  constructor(token?: symbol, slot?: Slot<RectValue>) {
    // SVGRect is the LegacyWindowAlias of DOMRect, so an SVG rect has to be a
    // DOMRect for `viewBox.baseVal instanceof SVGRect` to hold. The slot-backed
    // accessors below shadow the base state, so the base values are never read.
    super(0, 0, 0, 0);
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    rectSlots.set(this, slot);
  }
  get x(): number {
    return slotOf(rectSlots, this).read().x;
  }
  set x(value: number) {
    const slot = slotOf(rectSlots, this);
    slot.write({ ...slot.read(), x: toFloat(value) });
  }
  get y(): number {
    return slotOf(rectSlots, this).read().y;
  }
  set y(value: number) {
    const slot = slotOf(rectSlots, this);
    slot.write({ ...slot.read(), y: toFloat(value) });
  }
  get width(): number {
    return slotOf(rectSlots, this).read().width;
  }
  set width(value: number) {
    const slot = slotOf(rectSlots, this);
    slot.write({ ...slot.read(), width: toFloat(value) });
  }
  get height(): number {
    return slotOf(rectSlots, this).read().height;
  }
  set height(value: number) {
    const slot = slotOf(rectSlots, this);
    slot.write({ ...slot.read(), height: toFloat(value) });
  }
  // DOMRectReadOnly derives these from x/y/width/height, but its implementation
  // reads the base rect state, which SVGRect's super() zeroed. Override them so
  // viewBox.baseVal.top and JSON.stringify see the attribute, not zeros.
  get top(): number {
    const r = slotOf(rectSlots, this).read();
    return Math.min(r.y, r.y + r.height);
  }
  get right(): number {
    const r = slotOf(rectSlots, this).read();
    return Math.max(r.x, r.x + r.width);
  }
  get bottom(): number {
    const r = slotOf(rectSlots, this).read();
    return Math.max(r.y, r.y + r.height);
  }
  get left(): number {
    const r = slotOf(rectSlots, this).read();
    return Math.min(r.x, r.x + r.width);
  }
  toJSON(): {
    x: number;
    y: number;
    width: number;
    height: number;
    top: number;
    right: number;
    bottom: number;
    left: number;
  } {
    const { x, y, width, height, top, right, bottom, left } = this;
    return { x, y, width, height, top, right, bottom, left };
  }
}

const matrixSlots = new WeakMap<object, Slot<Matrix>>();

const readMatrixComponent = (
  init: SvgMatrixInit,
  key: keyof SvgMatrixInit,
  fallback: number,
): number => {
  const raw = init[key];
  return raw === undefined ? fallback : toFloat(raw);
};

const readMatrixInit = (init: SvgMatrixInit): Matrix => ({
  a: readMatrixComponent(init, "a", 1),
  b: readMatrixComponent(init, "b", 0),
  c: readMatrixComponent(init, "c", 0),
  d: readMatrixComponent(init, "d", 1),
  e: readMatrixComponent(init, "e", 0),
  f: readMatrixComponent(init, "f", 0),
});

const detachedMatrix = (value: Matrix): SVGMatrix => {
  let current = value;
  return new SVGMatrix(INTERNAL_TOKEN, {
    readOnly: false,
    read: () => current,
    write: (next) => {
      current = next;
    },
  });
};

const notInvertibleError = (): DOMException =>
  new DOMException("Matrix is not invertible.", "InvalidStateError");

export class SVGMatrix {
  constructor(token?: symbol, slot?: Slot<Matrix>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    matrixSlots.set(this, slot);
  }
  get a(): number {
    return slotOf(matrixSlots, this).read().a;
  }
  set a(value: number) {
    const slot = slotOf(matrixSlots, this);
    slot.write({ ...slot.read(), a: toFloat(value) });
  }
  get b(): number {
    return slotOf(matrixSlots, this).read().b;
  }
  set b(value: number) {
    const slot = slotOf(matrixSlots, this);
    slot.write({ ...slot.read(), b: toFloat(value) });
  }
  get c(): number {
    return slotOf(matrixSlots, this).read().c;
  }
  set c(value: number) {
    const slot = slotOf(matrixSlots, this);
    slot.write({ ...slot.read(), c: toFloat(value) });
  }
  get d(): number {
    return slotOf(matrixSlots, this).read().d;
  }
  set d(value: number) {
    const slot = slotOf(matrixSlots, this);
    slot.write({ ...slot.read(), d: toFloat(value) });
  }
  get e(): number {
    return slotOf(matrixSlots, this).read().e;
  }
  set e(value: number) {
    const slot = slotOf(matrixSlots, this);
    slot.write({ ...slot.read(), e: toFloat(value) });
  }
  get f(): number {
    return slotOf(matrixSlots, this).read().f;
  }
  set f(value: number) {
    const slot = slotOf(matrixSlots, this);
    slot.write({ ...slot.read(), f: toFloat(value) });
  }
  multiply(secondMatrix: SvgMatrixInit): SVGMatrix {
    requireArguments(arguments.length, 1);
    return detachedMatrix(
      multiplyMatrix(slotOf(matrixSlots, this).read(), readMatrixInit(secondMatrix)),
    );
  }
  inverse(): SVGMatrix {
    const { a, b, c, d, e, f } = slotOf(matrixSlots, this).read();
    const determinant = a * d - b * c;
    if (determinant === 0 || !Number.isFinite(determinant)) throw notInvertibleError();
    return detachedMatrix({
      a: d / determinant,
      b: -b / determinant,
      c: -c / determinant,
      d: a / determinant,
      e: (c * f - d * e) / determinant,
      f: (b * e - a * f) / determinant,
    });
  }
  translate(x: number, y: number): SVGMatrix {
    requireArguments(arguments.length, 2);
    return this.multiply({ a: 1, b: 0, c: 0, d: 1, e: toFloat(x), f: toFloat(y) });
  }
  scale(scaleFactor: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    const factor = toFloat(scaleFactor);
    return this.multiply({ a: factor, d: factor });
  }
  scaleNonUniform(scaleFactorX: number, scaleFactorY: number): SVGMatrix {
    requireArguments(arguments.length, 2);
    return this.multiply({ a: toFloat(scaleFactorX), d: toFloat(scaleFactorY) });
  }
  rotate(angle: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    return this.multiply(rotateMatrix(toFloat(angle), 0, 0));
  }
  rotateFromVector(x: number, y: number): SVGMatrix {
    requireArguments(arguments.length, 2);
    const vectorX = toFloat(x);
    const vectorY = toFloat(y);
    if (vectorX === 0 && vectorY === 0) {
      throw new DOMException("Zero vector.", "InvalidStateError");
    }
    const degrees = (Math.atan2(vectorY, vectorX) * 180) / Math.PI;
    return this.multiply(rotateMatrix(degrees, 0, 0));
  }
  flipX(): SVGMatrix {
    return this.multiply({ a: -1, b: 0, c: 0, d: 1, e: 0, f: 0 });
  }
  flipY(): SVGMatrix {
    return this.multiply({ a: 1, b: 0, c: 0, d: -1, e: 0, f: 0 });
  }
  skewX(angle: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    const degrees = toFloat(angle);
    if (Math.abs(Math.cos((degrees * Math.PI) / 180)) < 1e-12) throw notInvertibleError();
    return this.multiply(skewXMatrix(degrees));
  }
  skewY(angle: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    const degrees = toFloat(angle);
    if (Math.abs(Math.sin((degrees * Math.PI) / 180)) < 1e-12) throw notInvertibleError();
    return this.multiply(skewYMatrix(degrees));
  }
}

const transformSlots = new WeakMap<object, Slot<TransformValue>>();
const transformMatrices = new WeakMap<object, SVGMatrix>();

const matrixSlotForTransform = (transform: SVGTransform): Slot<Matrix> => {
  const slot = slotOf(transformSlots, transform);
  return {
    readOnly: slot.readOnly,
    read: () => slot.read().matrix,
    write: (matrix) => {
      const current = slot.read();
      slot.write({ ...current, type: TRANSFORM_TYPES.matrix, matrix });
    },
  };
};

const detachedTransform = (value: TransformValue): SVGTransform =>
  new SVGTransform(INTERNAL_TOKEN, makeRebindableSlot(value));

export class SVGTransform {
  static readonly SVG_TRANSFORM_UNKNOWN = 0;
  static readonly SVG_TRANSFORM_MATRIX = 1;
  static readonly SVG_TRANSFORM_TRANSLATE = 2;
  static readonly SVG_TRANSFORM_SCALE = 3;
  static readonly SVG_TRANSFORM_ROTATE = 4;
  static readonly SVG_TRANSFORM_SKEWX = 5;
  static readonly SVG_TRANSFORM_SKEWY = 6;

  constructor(token?: symbol, slot?: Slot<TransformValue>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    transformSlots.set(this, slot);
  }
  get type(): number {
    return slotOf(transformSlots, this).read().type;
  }
  get matrix(): SVGMatrix {
    const existing = transformMatrices.get(this);
    if (existing !== undefined) return existing;
    const matrix = new SVGMatrix(INTERNAL_TOKEN, matrixSlotForTransform(this));
    transformMatrices.set(this, matrix);
    return matrix;
  }
  get angle(): number {
    return slotOf(transformSlots, this).read().angle;
  }
  setMatrix(matrix: SvgMatrixInit = {}): void {
    const slot = slotOf(transformSlots, this);
    if (slot.readOnly) throw readOnlyError();
    slot.write({
      type: TRANSFORM_TYPES.matrix,
      matrix: {
        a: readMatrixComponent(matrix, "a", 1),
        b: readMatrixComponent(matrix, "b", 0),
        c: readMatrixComponent(matrix, "c", 0),
        d: readMatrixComponent(matrix, "d", 1),
        e: readMatrixComponent(matrix, "e", 0),
        f: readMatrixComponent(matrix, "f", 0),
      },
      angle: 0,
      center: null,
    });
  }
  setTranslate(tx: number, ty: number): void {
    requireArguments(arguments.length, 2);
    const slot = slotOf(transformSlots, this);
    if (slot.readOnly) throw readOnlyError();
    slot.write({
      type: TRANSFORM_TYPES.translate,
      matrix: { a: 1, b: 0, c: 0, d: 1, e: toFloat(tx), f: toFloat(ty) },
      angle: 0,
      center: null,
    });
  }
  setScale(sx: number, sy: number): void {
    requireArguments(arguments.length, 2);
    const slot = slotOf(transformSlots, this);
    if (slot.readOnly) throw readOnlyError();
    slot.write({
      type: TRANSFORM_TYPES.scale,
      matrix: { a: toFloat(sx), b: 0, c: 0, d: toFloat(sy), e: 0, f: 0 },
      angle: 0,
      center: null,
    });
  }
  setRotate(angle: number, cx: number, cy: number): void {
    requireArguments(arguments.length, 3);
    const slot = slotOf(transformSlots, this);
    if (slot.readOnly) throw readOnlyError();
    const degrees = toFloat(angle);
    const center = { x: toFloat(cx), y: toFloat(cy) };
    slot.write({
      type: TRANSFORM_TYPES.rotate,
      matrix: rotateMatrix(degrees, center.x, center.y),
      angle: degrees,
      center,
    });
  }
  setSkewX(angle: number): void {
    requireArguments(arguments.length, 1);
    const slot = slotOf(transformSlots, this);
    if (slot.readOnly) throw readOnlyError();
    const degrees = toFloat(angle);
    slot.write({
      type: TRANSFORM_TYPES.skewX,
      matrix: skewXMatrix(degrees),
      angle: degrees,
      center: null,
    });
  }
  setSkewY(angle: number): void {
    requireArguments(arguments.length, 1);
    const slot = slotOf(transformSlots, this);
    if (slot.readOnly) throw readOnlyError();
    const degrees = toFloat(angle);
    slot.write({
      type: TRANSFORM_TYPES.skewY,
      matrix: skewYMatrix(degrees),
      angle: degrees,
      center: null,
    });
  }
}

const LIST_STATE: unique symbol = Symbol("kitesurfSvgListState");

// SVG 2 #TermSynchronizeList: a list interface object follows its reflected attribute,
// keeping the item object at each surviving index and detaching the rest.
interface RebindableOwner<T> {
  readonly readOnly: boolean;
  readonly lastValues: readonly T[];
  sync(): void;
  writeValues(values: readonly T[]): void;
}

interface RebindableSlot<T> extends Slot<T> {
  owner: RebindableOwner<T> | null;
  index: number;
  detachedValue: T;
}

interface ListState<T, I> extends RebindableOwner<T> {
  readonly slot: Slot<readonly T[]>;
  readonly rawAttr: () => string | null;
  readonly objectItems: boolean;
  readonly makeItem: (slot: Slot<T>) => I;
  readonly slotForItem: (item: I) => Slot<T> | null;
  readonly toValue: (item: I) => T;
  lastValues: readonly T[];
  lastSyncedRaw: string | null | undefined;
  liveItems: (I | undefined)[];
}

const isRebindableSlot = <T>(slot: Slot<T>): slot is RebindableSlot<T> =>
  "owner" in slot && "detachedValue" in slot;

const makeRebindableSlot = <T>(initial: T): RebindableSlot<T> => {
  const slot: RebindableSlot<T> = {
    owner: null,
    index: -1,
    detachedValue: initial,
    // A detached item is no longer part of a read-only list, so it accepts writes locally.
    get readOnly(): boolean {
      return slot.owner !== null && slot.owner.readOnly;
    },
    read(): T {
      const owner = slot.owner;
      if (owner === null) return slot.detachedValue;
      owner.sync();
      const values = owner.lastValues;
      if (slot.index >= 0 && slot.index < values.length) slot.detachedValue = values[slot.index];
      return slot.detachedValue;
    },
    write(value: T): void {
      const owner = slot.owner;
      if (owner === null) {
        slot.detachedValue = value;
        return;
      }
      // Syncing can detach this item, after which the write is local and allowed.
      owner.sync();
      if (slot.owner === null) {
        slot.detachedValue = value;
        return;
      }
      if (owner.readOnly) throw readOnlyError();
      const values = owner.lastValues;
      if (slot.index < 0 || slot.index >= values.length) {
        slot.detachedValue = value;
        slot.owner = null;
        slot.index = -1;
        return;
      }
      const next = [...values];
      next[slot.index] = value;
      slot.detachedValue = value;
      owner.writeValues(next);
    },
  };
  return slot;
};

const syncList = <T, I>(state: ListState<T, I>): void => {
  const raw = state.rawAttr();
  if (state.lastSyncedRaw !== undefined && raw === state.lastSyncedRaw) return;
  const next = state.slot.read();
  const previous = state.lastValues;
  const live = state.liveItems;
  for (let index = next.length; index < live.length; index += 1) {
    const item = live[index];
    if (item === undefined) continue;
    const slot = state.slotForItem(item);
    if (slot === null || !isRebindableSlot(slot)) continue;
    slot.detachedValue = previous[index];
    slot.owner = null;
    slot.index = -1;
  }
  if (live.length !== next.length) live.length = next.length;
  state.lastValues = next;
  state.lastSyncedRaw = raw;
};

const createAttachedItem = <T, I>(state: ListState<T, I>, value: T, at: number): I => {
  const slot = makeRebindableSlot(value);
  slot.owner = state;
  slot.index = at;
  return state.makeItem(slot);
};

// #ListItemIdentity: a detached item is placed as itself; an item already in a list is
// copied so the source list keeps its object.
const placeItem = <T, I>(state: ListState<T, I>, item: I, value: T, at: number): I => {
  if (!state.objectItems) return item;
  const slot = state.slotForItem(item);
  if (slot === null || !isRebindableSlot(slot) || slot.owner !== null) {
    return createAttachedItem(state, value, at);
  }
  slot.owner = state;
  slot.index = at;
  slot.detachedValue = value;
  return item;
};

const detachItemAt = <T, I>(state: ListState<T, I>, at: number): I | null => {
  const item = state.liveItems[at];
  if (item === undefined) return null;
  const slot = state.slotForItem(item);
  if (slot !== null && isRebindableSlot(slot)) {
    slot.detachedValue = state.lastValues[at];
    slot.owner = null;
    slot.index = -1;
  }
  state.liveItems[at] = undefined;
  return item;
};

const detachAllItems = <T, I>(state: ListState<T, I>): void => {
  for (let at = 0; at < state.liveItems.length; at += 1) detachItemAt(state, at);
  state.liveItems.length = 0;
};

const reindexItems = <T, I>(state: ListState<T, I>, from: number): void => {
  for (let at = from; at < state.liveItems.length; at += 1) {
    const item = state.liveItems[at];
    if (item === undefined) continue;
    const slot = state.slotForItem(item);
    if (slot !== null && isRebindableSlot(slot)) slot.index = at;
  }
};

const listState = <T, I>(config: {
  readonly slot: Slot<readonly T[]>;
  readonly rawAttr: () => string | null;
  readonly objectItems: boolean;
  readonly makeItem: (slot: Slot<T>) => I;
  readonly slotForItem: (item: I) => Slot<T> | null;
  readonly toValue: (item: I) => T;
}): ListState<T, I> => {
  const state: ListState<T, I> = {
    ...config,
    lastValues: [],
    lastSyncedRaw: undefined,
    liveItems: [],
    get readOnly(): boolean {
      return state.slot.readOnly;
    },
    sync(): void {
      syncList(state);
    },
    writeValues(values: readonly T[]): void {
      state.slot.write(values);
      state.lastValues = values;
      state.lastSyncedRaw = state.rawAttr();
    },
  };
  return state;
};

const itemAt = <T, I>(state: ListState<T, I>, index: number): I => {
  state.sync();
  const values = state.lastValues;
  if (index >= values.length) throw indexSizeError();
  if (!state.objectItems) {
    return state.makeItem({
      readOnly: state.readOnly,
      read: () => state.lastValues[index],
      write: () => undefined,
    });
  }
  const existing = state.liveItems[index];
  if (existing !== undefined) return existing;
  const item = createAttachedItem(state, values[index], index);
  state.liveItems[index] = item;
  return item;
};

const arrayIndex = (property: PropertyKey): number | null => {
  if (typeof property !== "string") return null;
  // Cheap first-character guard: every list property access goes through here,
  // including `length` and method lookups.
  const first = property.charCodeAt(0);
  if (first < 48 || first > 57) return null;
  if (!/^(0|[1-9]\d*)$/u.test(property)) return null;
  const index = Number(property);
  return index <= 4294967294 ? index : null;
};

const proxiedList = <L extends object, T, I>(list: L, state: ListState<T, I>): L => {
  const handler: ProxyHandler<L> = {
    get(target, property, receiver) {
      const index = arrayIndex(property);
      if (index !== null) return itemAt(state, index);
      return Reflect.get(target, property, receiver);
    },
    set(target, property, value) {
      const index = arrayIndex(property);
      if (index !== null) {
        state.sync();
        if (state.readOnly) throw readOnlyError();
        const values = [...state.lastValues];
        if (index >= values.length) throw indexSizeError();
        values[index] = state.toValue(value);
        detachItemAt(state, index);
        state.writeValues(values);
        return true;
      }
      return Reflect.set(target, property, value);
    },
  };
  return new Proxy(list, handler);
};

abstract class SvgListBase<T, I> {
  declare readonly [LIST_STATE]: ListState<T, I>;
  [index: number]: I;
  constructor(token?: symbol, state?: ListState<T, I>) {
    if (token !== INTERNAL_TOKEN || state === undefined) throw illegalConstructor();
    Object.defineProperty(this, LIST_STATE, {
      value: state,
      writable: false,
      enumerable: false,
      configurable: false,
    });
  }
  get length(): number {
    const state = this[LIST_STATE];
    state.sync();
    return state.lastValues.length;
  }
  get numberOfItems(): number {
    return this.length;
  }
  clear(): void {
    const state = this[LIST_STATE];
    state.sync();
    if (state.readOnly) throw readOnlyError();
    detachAllItems(state);
    state.writeValues([]);
  }
  initialize(item: I): I {
    requireArguments(arguments.length, 1);
    const state = this[LIST_STATE];
    state.sync();
    if (state.readOnly) throw readOnlyError();
    const value = state.toValue(item);
    detachAllItems(state);
    const placed = placeItem(state, item, value, 0);
    state.liveItems[0] = placed;
    state.writeValues([value]);
    return placed;
  }
  getItem(index: number): I {
    requireArguments(arguments.length, 1);
    return itemAt(this[LIST_STATE], toUint32(index));
  }
  insertItemBefore(item: I, index: number): I {
    requireArguments(arguments.length, 2);
    const state = this[LIST_STATE];
    state.sync();
    if (state.readOnly) throw readOnlyError();
    const value = state.toValue(item);
    const values = [...state.lastValues];
    const at = Math.min(toUint32(index), values.length);
    values.splice(at, 0, value);
    const placed = placeItem(state, item, value, at);
    state.liveItems.splice(at, 0, placed);
    reindexItems(state, at);
    state.writeValues(values);
    return placed;
  }
  replaceItem(item: I, index: number): I {
    requireArguments(arguments.length, 2);
    const state = this[LIST_STATE];
    state.sync();
    if (state.readOnly) throw readOnlyError();
    const at = toUint32(index);
    const values = [...state.lastValues];
    if (at >= values.length) throw indexSizeError();
    const value = state.toValue(item);
    values[at] = value;
    detachItemAt(state, at);
    const placed = placeItem(state, item, value, at);
    state.liveItems[at] = placed;
    state.writeValues(values);
    return placed;
  }
  removeItem(index: number): I {
    requireArguments(arguments.length, 1);
    const state = this[LIST_STATE];
    state.sync();
    if (state.readOnly) throw readOnlyError();
    const at = toUint32(index);
    if (at >= state.lastValues.length) throw indexSizeError();
    const values = [...state.lastValues];
    const removedValue = values[at];
    // Capture the removed value before the splice: the returned item is detached
    // and must keep the value it had, not read through to its successor.
    const removed = detachItemAt(state, at) ?? state.makeItem(makeRebindableSlot(removedValue));
    values.splice(at, 1);
    state.liveItems.splice(at, 1);
    reindexItems(state, at);
    state.writeValues(values);
    return removed;
  }
  appendItem(item: I): I {
    requireArguments(arguments.length, 1);
    const state = this[LIST_STATE];
    state.sync();
    if (state.readOnly) throw readOnlyError();
    const value = state.toValue(item);
    const values = [...state.lastValues, value];
    const placed = placeItem(state, item, value, values.length - 1);
    state.liveItems.push(placed);
    state.writeValues(values);
    return placed;
  }
  *[Symbol.iterator](): IterableIterator<I> {
    for (let index = 0; index < this.length; index += 1) yield this.getItem(index);
  }
}

const numberListSpec = (
  slot: Slot<readonly number[]>,
  rawAttr: () => string | null,
): ListState<number, SVGNumber> =>
  listState({
    slot,
    rawAttr,
    objectItems: true,
    makeItem: (item) => new SVGNumber(INTERNAL_TOKEN, item),
    slotForItem: (item) => (item instanceof SVGNumber ? (numberSlots.get(item) ?? null) : null),
    toValue: (item) => {
      if (!(item instanceof SVGNumber)) throw new TypeError("The item is not an SVGNumber.");
      return item.value;
    },
  });

export class SVGNumberList extends SvgListBase<number, SVGNumber> {}

const makeNumberList = (
  slot: Slot<readonly number[]>,
  rawAttr: () => string | null,
): SVGNumberList => {
  const state = numberListSpec(slot, rawAttr);
  return proxiedList(new SVGNumberList(INTERNAL_TOKEN, state), state);
};

const lengthListSpec = (
  slot: Slot<readonly SvgLengthValue[]>,
  rawAttr: () => string | null,
): ListState<SvgLengthValue, SVGLength> =>
  listState({
    slot,
    rawAttr,
    objectItems: true,
    makeItem: (item) => new SVGLength(INTERNAL_TOKEN, item),
    slotForItem: (item) => (item instanceof SVGLength ? (lengthSlots.get(item) ?? null) : null),
    toValue: (item) => {
      if (!(item instanceof SVGLength)) throw new TypeError("The item is not an SVGLength.");
      return { value: item.valueInSpecifiedUnits, unit: item.unitType };
    },
  });

export class SVGLengthList extends SvgListBase<SvgLengthValue, SVGLength> {}

const makeLengthList = (
  slot: Slot<readonly SvgLengthValue[]>,
  rawAttr: () => string | null,
): SVGLengthList => {
  const state = lengthListSpec(slot, rawAttr);
  return proxiedList(new SVGLengthList(INTERNAL_TOKEN, state), state);
};

const pointListSpec = (
  slot: Slot<readonly PointValue[]>,
  rawAttr: () => string | null,
): ListState<PointValue, SVGPoint> =>
  listState({
    slot,
    rawAttr,
    objectItems: true,
    makeItem: (item) => new SVGPoint(INTERNAL_TOKEN, item),
    slotForItem: (item) => (item instanceof SVGPoint ? (pointSlots.get(item) ?? null) : null),
    toValue: (item) => {
      if (!(item instanceof SVGPoint)) throw new TypeError("The item is not an SVGPoint.");
      return { x: item.x, y: item.y };
    },
  });

export class SVGPointList extends SvgListBase<PointValue, SVGPoint> {}

const makePointList = (
  slot: Slot<readonly PointValue[]>,
  rawAttr: () => string | null,
): SVGPointList => {
  const state = pointListSpec(slot, rawAttr);
  return proxiedList(new SVGPointList(INTERNAL_TOKEN, state), state);
};

const stringListSpec = (
  slot: Slot<readonly string[]>,
  rawAttr: () => string | null,
): ListState<string, string> =>
  listState({
    slot,
    rawAttr,
    objectItems: false,
    makeItem: (item) => item.read(),
    slotForItem: () => null,
    toValue: (item) => String(item),
  });

export class SVGStringList extends SvgListBase<string, string> {}

const makeStringList = (
  slot: Slot<readonly string[]>,
  rawAttr: () => string | null,
): SVGStringList => {
  const state = stringListSpec(slot, rawAttr);
  return proxiedList(new SVGStringList(INTERNAL_TOKEN, state), state);
};

const transformListSpec = (
  slot: Slot<readonly TransformValue[]>,
  rawAttr: () => string | null,
): ListState<TransformValue, SVGTransform> =>
  listState({
    slot,
    rawAttr,
    objectItems: true,
    makeItem: (item) => new SVGTransform(INTERNAL_TOKEN, item),
    slotForItem: (item) =>
      item instanceof SVGTransform ? (transformSlots.get(item) ?? null) : null,
    toValue: (item) => {
      if (!(item instanceof SVGTransform)) throw new TypeError("The item is not an SVGTransform.");
      return slotOf(transformSlots, item).read();
    },
  });

export class SVGTransformList extends SvgListBase<TransformValue, SVGTransform> {
  createSVGTransformFromMatrix(matrix: SvgMatrixInit = {}): SVGTransform {
    return detachedTransform({
      type: TRANSFORM_TYPES.matrix,
      matrix: readMatrixInit(matrix),
      angle: 0,
      center: null,
    });
  }
  consolidate(): SVGTransform | null {
    const state = this[LIST_STATE];
    state.sync();
    if (state.readOnly) throw readOnlyError();
    const values = state.lastValues;
    if (values.length === 0) return null;
    let matrix = values[0].matrix;
    for (let index = 1; index < values.length; index += 1) {
      matrix = multiplyMatrix(matrix, values[index].matrix);
    }
    detachAllItems(state);
    const consolidated: TransformValue = {
      type: TRANSFORM_TYPES.matrix,
      matrix,
      angle: 0,
      center: null,
    };
    const item = createAttachedItem(state, consolidated, 0);
    state.liveItems[0] = item;
    state.writeValues([consolidated]);
    return item;
  }
}

const makeTransformList = (
  slot: Slot<readonly TransformValue[]>,
  rawAttr: () => string | null,
): SVGTransformList => {
  const state = transformListSpec(slot, rawAttr);
  return proxiedList(new SVGTransformList(INTERNAL_TOKEN, state), state);
};

// Detached values for SVGSVGElement.createSVG*, each backed by a rebindable slot so a
// list can attach the very object the factory returned.
export const createDetachedSVGNumber = (value = 0): SVGNumber =>
  new SVGNumber(INTERNAL_TOKEN, makeRebindableSlot(toFloat(value)));

export const createDetachedSVGLength = (
  value = 0,
  unit: number = SVGLength.SVG_LENGTHTYPE_NUMBER,
): SVGLength =>
  new SVGLength(
    INTERNAL_TOKEN,
    makeRebindableSlot({ value: toFloat(value), unit: toUint16(unit) }),
  );

export const createDetachedSVGAngle = (
  value = 0,
  unit: number = SVGAngle.SVG_ANGLETYPE_UNSPECIFIED,
): SVGAngle =>
  new SVGAngle(INTERNAL_TOKEN, makeRebindableSlot({ value: toFloat(value), unit: toUint16(unit) }));

export const createDetachedSVGPoint = (x = 0, y = 0): SVGPoint =>
  new SVGPoint(INTERNAL_TOKEN, makeRebindableSlot({ x: toFloat(x), y: toFloat(y) }));

export const createDetachedSVGMatrix = (init: SvgMatrixInit = {}): SVGMatrix =>
  detachedMatrix(readMatrixInit(init));

export const createDetachedSVGRect = (x = 0, y = 0, width = 0, height = 0): SVGRect =>
  new SVGRect(
    INTERNAL_TOKEN,
    makeRebindableSlot({
      x: toFloat(x),
      y: toFloat(y),
      width: toFloat(width),
      height: toFloat(height),
    }),
  );

export const createDetachedSVGTransform = (): SVGTransform =>
  detachedTransform({
    type: TRANSFORM_TYPES.matrix,
    matrix: IDENTITY_MATRIX,
    angle: 0,
    center: null,
  });

export const createDetachedSVGTransformFromMatrix = (matrix: SvgMatrixInit = {}): SVGTransform =>
  detachedTransform({
    type: TRANSFORM_TYPES.matrix,
    matrix: readMatrixInit(matrix),
    angle: 0,
    center: null,
  });

const animatedBooleans = new WeakMap<object, Map<string, SVGAnimatedBoolean>>();
const animatedEnumerations = new WeakMap<object, Map<string, SVGAnimatedEnumeration>>();
const animatedIntegers = new WeakMap<object, Map<string, SVGAnimatedInteger>>();
const animatedNumbers = new WeakMap<object, Map<string, SVGAnimatedNumber>>();
const animatedStrings = new WeakMap<object, Map<string, SVGAnimatedString>>();
const animatedLengths = new WeakMap<object, Map<string, SVGAnimatedLength>>();
const animatedAngles = new WeakMap<object, Map<string, SVGAnimatedAngle>>();
const animatedRects = new WeakMap<object, Map<string, SVGAnimatedRect>>();
const animatedAspectRatios = new WeakMap<object, Map<string, SVGAnimatedPreserveAspectRatio>>();
const animatedLengthLists = new WeakMap<object, Map<string, SVGAnimatedLengthList>>();
const animatedNumberLists = new WeakMap<object, Map<string, SVGAnimatedNumberList>>();
const animatedTransformLists = new WeakMap<object, Map<string, SVGAnimatedTransformList>>();
const pointLists = new WeakMap<object, Map<string, SVGPointList>>();
const animatedPointLists = new WeakMap<object, Map<string, SVGPointList>>();
const stringLists = new WeakMap<object, Map<string, SVGStringList>>();

const animatedBooleanSlots = new WeakMap<object, Slot<boolean>>();
const animatedEnumerationStates = new WeakMap<
  object,
  { readonly slot: Slot<number>; readonly keywords: readonly string[] }
>();
const animatedIntegerSlots = new WeakMap<object, Slot<number>>();
const animatedNumberSlots = new WeakMap<object, Slot<number>>();
const animatedStringSlots = new WeakMap<object, Slot<string>>();
const animatedLengthPairs = new WeakMap<object, Pair<SVGLength, SVGLength>>();
const animatedAnglePairs = new WeakMap<object, Pair<SVGAngle, SVGAngle>>();
const animatedRectPairs = new WeakMap<object, Pair<SVGRect, SVGRect>>();
const animatedAspectRatioPairs = new WeakMap<
  object,
  Pair<SVGPreserveAspectRatio, SVGPreserveAspectRatio>
>();
const animatedLengthListPairs = new WeakMap<object, Pair<SVGLengthList, SVGLengthList>>();
const animatedNumberListPairs = new WeakMap<object, Pair<SVGNumberList, SVGNumberList>>();
const animatedTransformListPairs = new WeakMap<object, Pair<SVGTransformList, SVGTransformList>>();

export class SVGAnimatedBoolean {
  constructor(token?: symbol, slot?: Slot<boolean>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    animatedBooleanSlots.set(this, slot);
  }
  get baseVal(): boolean {
    return slotOf(animatedBooleanSlots, this).read();
  }
  set baseVal(value: boolean) {
    slotOf(animatedBooleanSlots, this).write(Boolean(value));
  }
  get animVal(): boolean {
    return slotOf(animatedBooleanSlots, this).read();
  }
}

export class SVGAnimatedEnumeration {
  constructor(token?: symbol, slot?: Slot<number>, keywords?: readonly string[]) {
    if (token !== INTERNAL_TOKEN || slot === undefined || keywords === undefined) {
      throw illegalConstructor();
    }
    animatedEnumerationStates.set(this, { slot, keywords });
  }
  get baseVal(): number {
    const state = animatedEnumerationState(this);
    return state.slot.read();
  }
  set baseVal(value: number) {
    const state = animatedEnumerationState(this);
    const next = toUint16(value);
    if (next < 1 || next > state.keywords.length) {
      throw new TypeError("The enumeration value is out of range.");
    }
    state.slot.write(next);
  }
  get animVal(): number {
    return animatedEnumerationState(this).slot.read();
  }
}

const animatedEnumerationState = (
  receiver: unknown,
): { readonly slot: Slot<number>; readonly keywords: readonly string[] } => {
  if (typeof receiver !== "object" || receiver === null) throw illegalInvocation();
  const state = animatedEnumerationStates.get(receiver);
  if (state === undefined) throw illegalInvocation();
  return state;
};

export class SVGAnimatedInteger {
  constructor(token?: symbol, slot?: Slot<number>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    animatedIntegerSlots.set(this, slot);
  }
  get baseVal(): number {
    return slotOf(animatedIntegerSlots, this).read();
  }
  set baseVal(value: number) {
    slotOf(animatedIntegerSlots, this).write(toInt32(value));
  }
  get animVal(): number {
    return slotOf(animatedIntegerSlots, this).read();
  }
}

export class SVGAnimatedNumber {
  constructor(token?: symbol, slot?: Slot<number>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    animatedNumberSlots.set(this, slot);
  }
  get baseVal(): number {
    return slotOf(animatedNumberSlots, this).read();
  }
  set baseVal(value: number) {
    slotOf(animatedNumberSlots, this).write(toFloat(value));
  }
  get animVal(): number {
    return slotOf(animatedNumberSlots, this).read();
  }
}

export class SVGAnimatedString {
  constructor(token?: symbol, slot?: Slot<string>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    animatedStringSlots.set(this, slot);
  }
  get baseVal(): string {
    return slotOf(animatedStringSlots, this).read();
  }
  set baseVal(value: string) {
    slotOf(animatedStringSlots, this).write(String(value));
  }
  get animVal(): string {
    return slotOf(animatedStringSlots, this).read();
  }
}

export class SVGAnimatedLength {
  constructor(token?: symbol, pair?: Pair<SVGLength, SVGLength>) {
    if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
    animatedLengthPairs.set(this, pair);
  }
  get baseVal(): SVGLength {
    return pairOf(animatedLengthPairs, this).base;
  }
  get animVal(): SVGLength {
    return pairOf(animatedLengthPairs, this).anim;
  }
}

export class SVGAnimatedAngle {
  constructor(token?: symbol, pair?: Pair<SVGAngle, SVGAngle>) {
    if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
    animatedAnglePairs.set(this, pair);
  }
  get baseVal(): SVGAngle {
    return pairOf(animatedAnglePairs, this).base;
  }
  get animVal(): SVGAngle {
    return pairOf(animatedAnglePairs, this).anim;
  }
}

export class SVGAnimatedRect {
  constructor(token?: symbol, pair?: Pair<SVGRect, SVGRect>) {
    if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
    animatedRectPairs.set(this, pair);
  }
  get baseVal(): SVGRect {
    return pairOf(animatedRectPairs, this).base;
  }
  get animVal(): SVGRect {
    return pairOf(animatedRectPairs, this).anim;
  }
}

const preserveAspectRatioSlots = new WeakMap<object, Slot<PreserveAspectRatioValue>>();

export class SVGPreserveAspectRatio {
  static readonly SVG_PRESERVEASPECTRATIO_UNKNOWN = 0;
  static readonly SVG_PRESERVEASPECTRATIO_NONE = 1;
  static readonly SVG_PRESERVEASPECTRATIO_XMINYMIN = 2;
  static readonly SVG_PRESERVEASPECTRATIO_XMIDYMIN = 3;
  static readonly SVG_PRESERVEASPECTRATIO_XMAXYMIN = 4;
  static readonly SVG_PRESERVEASPECTRATIO_XMINYMID = 5;
  static readonly SVG_PRESERVEASPECTRATIO_XMIDYMID = 6;
  static readonly SVG_PRESERVEASPECTRATIO_XMAXYMID = 7;
  static readonly SVG_PRESERVEASPECTRATIO_XMINYMAX = 8;
  static readonly SVG_PRESERVEASPECTRATIO_XMIDYMAX = 9;
  static readonly SVG_PRESERVEASPECTRATIO_XMAXYMAX = 10;
  static readonly SVG_MEETORSLICE_UNKNOWN = 0;
  static readonly SVG_MEETORSLICE_MEET = 1;
  static readonly SVG_MEETORSLICE_SLICE = 2;

  constructor(token?: symbol, slot?: Slot<PreserveAspectRatioValue>) {
    if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
    preserveAspectRatioSlots.set(this, slot);
  }
  get align(): number {
    return slotOf(preserveAspectRatioSlots, this).read().align;
  }
  set align(value: number) {
    const slot = slotOf(preserveAspectRatioSlots, this);
    const next = toUint16(value);
    if (next < 1 || next > ALIGN_KEYWORDS.length) {
      throw new TypeError("The alignment value is out of range.");
    }
    slot.write({ ...slot.read(), align: next });
  }
  get meetOrSlice(): number {
    return slotOf(preserveAspectRatioSlots, this).read().meetOrSlice;
  }
  set meetOrSlice(value: number) {
    const slot = slotOf(preserveAspectRatioSlots, this);
    const next = toUint16(value);
    if (next < 1 || next > 2) throw new TypeError("The meet-or-slice value is out of range.");
    slot.write({ ...slot.read(), meetOrSlice: next });
  }
}

export class SVGAnimatedPreserveAspectRatio {
  constructor(token?: symbol, pair?: Pair<SVGPreserveAspectRatio, SVGPreserveAspectRatio>) {
    if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
    animatedAspectRatioPairs.set(this, pair);
  }
  get baseVal(): SVGPreserveAspectRatio {
    return pairOf(animatedAspectRatioPairs, this).base;
  }
  get animVal(): SVGPreserveAspectRatio {
    return pairOf(animatedAspectRatioPairs, this).anim;
  }
}

export class SVGAnimatedLengthList {
  constructor(token?: symbol, pair?: Pair<SVGLengthList, SVGLengthList>) {
    if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
    animatedLengthListPairs.set(this, pair);
  }
  get baseVal(): SVGLengthList {
    return pairOf(animatedLengthListPairs, this).base;
  }
  get animVal(): SVGLengthList {
    return pairOf(animatedLengthListPairs, this).anim;
  }
}

export class SVGAnimatedNumberList {
  constructor(token?: symbol, pair?: Pair<SVGNumberList, SVGNumberList>) {
    if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
    animatedNumberListPairs.set(this, pair);
  }
  get baseVal(): SVGNumberList {
    return pairOf(animatedNumberListPairs, this).base;
  }
  get animVal(): SVGNumberList {
    return pairOf(animatedNumberListPairs, this).anim;
  }
}

export class SVGAnimatedTransformList {
  constructor(token?: symbol, pair?: Pair<SVGTransformList, SVGTransformList>) {
    if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
    animatedTransformListPairs.set(this, pair);
  }
  get baseVal(): SVGTransformList {
    return pairOf(animatedTransformListPairs, this).base;
  }
  get animVal(): SVGTransformList {
    return pairOf(animatedTransformListPairs, this).anim;
  }
}

const lengthPairFor = (
  host: SvgAttributeHost,
  attribute: string,
  initial: SvgLengthValue,
  direction: SvgLengthDirection,
): Pair<SVGLength, SVGLength> => {
  const parse = withInitial(parseLengthText, initial);
  const base = attributeSlot(host, attribute, parse, serializeLength, false);
  const anim = attributeSlot(host, attribute, parse, serializeLength, true);
  const basis = (): number => resolveSvgViewportBasis(host, direction);
  slotPercentageBases.set(base, basis);
  slotPercentageBases.set(anim, basis);
  return { base: new SVGLength(INTERNAL_TOKEN, base), anim: new SVGLength(INTERNAL_TOKEN, anim) };
};

const anglePairFor = (
  host: SvgAttributeHost,
  attribute: string,
  initial: SvgAngleValue,
): Pair<SVGAngle, SVGAngle> => {
  const parse = withInitial(parseAngleText, initial);
  return {
    base: new SVGAngle(
      INTERNAL_TOKEN,
      attributeSlot(host, attribute, parse, serializeAngle, false),
    ),
    anim: new SVGAngle(INTERNAL_TOKEN, attributeSlot(host, attribute, parse, serializeAngle, true)),
  };
};

const rectPairFor = (host: SvgAttributeHost, attribute: string): Pair<SVGRect, SVGRect> => {
  const initial: RectValue = { x: 0, y: 0, width: 0, height: 0 };
  const parse = withInitial(parseRectText, initial);
  return {
    base: new SVGRect(INTERNAL_TOKEN, attributeSlot(host, attribute, parse, serializeRect, false)),
    anim: new SVGRect(INTERNAL_TOKEN, attributeSlot(host, attribute, parse, serializeRect, true)),
  };
};

const aspectRatioPairFor = (
  host: SvgAttributeHost,
  attribute: string,
): Pair<SVGPreserveAspectRatio, SVGPreserveAspectRatio> => {
  const initial: PreserveAspectRatioValue = { align: 6, meetOrSlice: 1 };
  const parse = withInitial(parsePreserveAspectRatioText, initial);
  return {
    base: new SVGPreserveAspectRatio(
      INTERNAL_TOKEN,
      attributeSlot(host, attribute, parse, serializePreserveAspectRatio, false),
    ),
    anim: new SVGPreserveAspectRatio(
      INTERNAL_TOKEN,
      attributeSlot(host, attribute, parse, serializePreserveAspectRatio, true),
    ),
  };
};

const listSlots = <T>(
  host: SvgAttributeHost,
  attribute: string,
  parse: (raw: string | null) => readonly T[],
  serialize: (values: readonly T[]) => string,
): Pair<Slot<readonly T[]>, Slot<readonly T[]>> => ({
  base: attributeSlot(host, attribute, parse, serialize, false),
  anim: attributeSlot(host, attribute, parse, serialize, true),
});

const listRawAttribute = (host: SvgAttributeHost, attribute: string): (() => string | null) => {
  return () => host.getAttribute(attribute);
};

const lengthListPairFor = (
  host: SvgAttributeHost,
  attribute: string,
): Pair<SVGLengthList, SVGLengthList> => {
  const slots = listSlots(host, attribute, parseLengthList, serializeLengthList);
  const rawAttr = listRawAttribute(host, attribute);
  return { base: makeLengthList(slots.base, rawAttr), anim: makeLengthList(slots.anim, rawAttr) };
};

const numberListPairFor = (
  host: SvgAttributeHost,
  attribute: string,
): Pair<SVGNumberList, SVGNumberList> => {
  const slots = listSlots(host, attribute, parseNumberList, serializeNumberList);
  const rawAttr = listRawAttribute(host, attribute);
  return { base: makeNumberList(slots.base, rawAttr), anim: makeNumberList(slots.anim, rawAttr) };
};

const transformListPairFor = (
  host: SvgAttributeHost,
  attribute: string,
): Pair<SVGTransformList, SVGTransformList> => {
  const slots = listSlots(host, attribute, parseTransformList, serializeTransformList);
  const rawAttr = listRawAttribute(host, attribute);
  return {
    base: makeTransformList(slots.base, rawAttr),
    anim: makeTransformList(slots.anim, rawAttr),
  };
};

export const svgAnimatedBoolean = (
  host: SvgAttributeHost,
  attribute: string,
  initial = false,
): SVGAnimatedBoolean =>
  cached(animatedBooleans, host, attribute, () => {
    const slot = attributeSlot(
      host,
      attribute,
      withInitial(parseBooleanText, initial),
      (value) => (value ? "true" : "false"),
      false,
    );
    return new SVGAnimatedBoolean(INTERNAL_TOKEN, slot);
  });

export const svgAnimatedEnumeration = (
  host: SvgAttributeHost,
  attribute: string,
  spec: SvgEnumerationSpec,
): SVGAnimatedEnumeration =>
  cached(animatedEnumerations, host, attribute, () => {
    // Keywords match exactly and case-sensitively; invalid text keeps the initial value
    // (SVGAnimatedEnumeration-keywords.html).
    const parse = (raw: string | null): number => {
      if (raw === null) return spec.initial;
      const index = spec.keywords.indexOf(raw);
      return index < 0 ? spec.initial : index + 1;
    };
    const slot = attributeSlot(
      host,
      attribute,
      parse,
      (value) => spec.keywords[value - 1] ?? "",
      false,
    );
    return new SVGAnimatedEnumeration(INTERNAL_TOKEN, slot, spec.keywords);
  });

export const svgAnimatedInteger = (
  host: SvgAttributeHost,
  attribute: string,
  initial = 0,
): SVGAnimatedInteger =>
  cached(animatedIntegers, host, attribute, () => {
    const slot = attributeSlot(
      host,
      attribute,
      withInitial(parseIntegerText, initial),
      (value) => formatNumber(value),
      false,
    );
    return new SVGAnimatedInteger(INTERNAL_TOKEN, slot);
  });

export const svgAnimatedNumber = (
  host: SvgAttributeHost,
  attribute: string,
  initial = 0,
): SVGAnimatedNumber =>
  cached(animatedNumbers, host, attribute, () => {
    const slot = attributeSlot(
      host,
      attribute,
      withInitial(parseNumberText, initial),
      formatNumber,
      false,
    );
    return new SVGAnimatedNumber(INTERNAL_TOKEN, slot);
  });

export const svgAnimatedString = (host: SvgAttributeHost, attribute: string): SVGAnimatedString =>
  cached(animatedStrings, host, attribute, () => {
    const slot = attributeSlot(
      host,
      attribute,
      (raw) => raw ?? "",
      (value) => value,
      false,
    );
    return new SVGAnimatedString(INTERNAL_TOKEN, slot);
  });

const markerOrientTypes = new WeakMap<object, Map<string, SVGAnimatedEnumeration>>();

// SVGMarkerElement.orientType reads the same `orient` attribute as orientAngle but
// reports the keyword form: an angle such as "10deg" is SVG_MARKER_ORIENT_ANGLE, and
// writing that keyword serialises the angle value it implies ("0").
export const svgAnimatedMarkerOrientType = (host: SvgAttributeHost): SVGAnimatedEnumeration =>
  cached(markerOrientTypes, host, "orient", () => {
    const keywords = ["auto", "angle", "auto-start-reverse"];
    const parse = (raw: string | null): number => {
      if (raw === null) return 2;
      const text = trimCssWhitespace(raw);
      if (text === "auto") return 1;
      if (text === "auto-start-reverse") return 3;
      return 2;
    };
    const serialize = (value: number): string => {
      if (value === 1) return "auto";
      if (value === 3) return "auto-start-reverse";
      return "0";
    };
    const slot = attributeSlot(host, "orient", parse, serialize, false);
    return new SVGAnimatedEnumeration(INTERNAL_TOKEN, slot, keywords);
  });

export const svgAnimatedLength = (
  host: SvgAttributeHost,
  attribute: string,
  initial: SvgLengthValue = { value: 0, unit: SVGLength.SVG_LENGTHTYPE_NUMBER },
  direction: SvgLengthDirection = "xy",
): SVGAnimatedLength =>
  cached(animatedLengths, host, attribute, () => {
    return new SVGAnimatedLength(
      INTERNAL_TOKEN,
      lengthPairFor(host, attribute, initial, direction),
    );
  });

export const svgAnimatedAngle = (
  host: SvgAttributeHost,
  attribute: string,
  initial: SvgAngleValue = { value: 0, unit: SVGAngle.SVG_ANGLETYPE_UNSPECIFIED },
): SVGAnimatedAngle =>
  cached(animatedAngles, host, attribute, () => {
    return new SVGAnimatedAngle(INTERNAL_TOKEN, anglePairFor(host, attribute, initial));
  });

export const svgAnimatedRect = (host: SvgAttributeHost, attribute: string): SVGAnimatedRect =>
  cached(animatedRects, host, attribute, () => {
    return new SVGAnimatedRect(INTERNAL_TOKEN, rectPairFor(host, attribute));
  });

export const svgAnimatedPreserveAspectRatio = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedPreserveAspectRatio =>
  cached(animatedAspectRatios, host, attribute, () => {
    return new SVGAnimatedPreserveAspectRatio(INTERNAL_TOKEN, aspectRatioPairFor(host, attribute));
  });

export const svgAnimatedLengthList = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedLengthList =>
  cached(animatedLengthLists, host, attribute, () => {
    return new SVGAnimatedLengthList(INTERNAL_TOKEN, lengthListPairFor(host, attribute));
  });

export const svgAnimatedNumberList = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedNumberList =>
  cached(animatedNumberLists, host, attribute, () => {
    return new SVGAnimatedNumberList(INTERNAL_TOKEN, numberListPairFor(host, attribute));
  });

export const svgAnimatedTransformList = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedTransformList =>
  cached(animatedTransformLists, host, attribute, () => {
    return new SVGAnimatedTransformList(INTERNAL_TOKEN, transformListPairFor(host, attribute));
  });

// `points` and `animatedPoints` are two SVGPointLists, not an animated wrapper,
// so the read-only one needs its own cache to stay a distinct object.
export const svgPointList = (
  host: SvgAttributeHost,
  attribute: string,
  readOnly = false,
): SVGPointList =>
  cached(readOnly ? animatedPointLists : pointLists, host, attribute, () =>
    makePointList(
      attributeSlot(host, attribute, parsePointList, serializePointList, readOnly),
      listRawAttribute(host, attribute),
    ),
  );

export const svgStringList = (host: SvgAttributeHost, attribute: string): SVGStringList =>
  cached(stringLists, host, attribute, () =>
    makeStringList(
      attributeSlot(host, attribute, parseStringList, serializeStringList, false),
      listRawAttribute(host, attribute),
    ),
  );

defineConstants(SVGLength, {
  SVG_LENGTHTYPE_UNKNOWN: 0,
  SVG_LENGTHTYPE_NUMBER: 1,
  SVG_LENGTHTYPE_PERCENTAGE: 2,
  SVG_LENGTHTYPE_EMS: 3,
  SVG_LENGTHTYPE_EXS: 4,
  SVG_LENGTHTYPE_PX: 5,
  SVG_LENGTHTYPE_CM: 6,
  SVG_LENGTHTYPE_MM: 7,
  SVG_LENGTHTYPE_IN: 8,
  SVG_LENGTHTYPE_PT: 9,
  SVG_LENGTHTYPE_PC: 10,
});

defineConstants(SVGAngle, {
  SVG_ANGLETYPE_UNKNOWN: 0,
  SVG_ANGLETYPE_UNSPECIFIED: 1,
  SVG_ANGLETYPE_DEG: 2,
  SVG_ANGLETYPE_RAD: 3,
  SVG_ANGLETYPE_GRAD: 4,
});

defineConstants(SVGTransform, {
  SVG_TRANSFORM_UNKNOWN: 0,
  SVG_TRANSFORM_MATRIX: 1,
  SVG_TRANSFORM_TRANSLATE: 2,
  SVG_TRANSFORM_SCALE: 3,
  SVG_TRANSFORM_ROTATE: 4,
  SVG_TRANSFORM_SKEWX: 5,
  SVG_TRANSFORM_SKEWY: 6,
});

defineConstants(SVGPreserveAspectRatio, {
  SVG_PRESERVEASPECTRATIO_UNKNOWN: 0,
  SVG_PRESERVEASPECTRATIO_NONE: 1,
  SVG_PRESERVEASPECTRATIO_XMINYMIN: 2,
  SVG_PRESERVEASPECTRATIO_XMIDYMIN: 3,
  SVG_PRESERVEASPECTRATIO_XMAXYMIN: 4,
  SVG_PRESERVEASPECTRATIO_XMINYMID: 5,
  SVG_PRESERVEASPECTRATIO_XMIDYMID: 6,
  SVG_PRESERVEASPECTRATIO_XMAXYMID: 7,
  SVG_PRESERVEASPECTRATIO_XMINYMAX: 8,
  SVG_PRESERVEASPECTRATIO_XMIDYMAX: 9,
  SVG_PRESERVEASPECTRATIO_XMAXYMAX: 10,
  SVG_MEETORSLICE_UNKNOWN: 0,
  SVG_MEETORSLICE_MEET: 1,
  SVG_MEETORSLICE_SLICE: 2,
});
