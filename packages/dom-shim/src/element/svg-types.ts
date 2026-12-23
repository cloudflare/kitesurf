// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines SVG value and animated-value types over an element's content attributes.
// The attribute is the only storage: reads parse it and writes serialise back.

import { DOMMatrix, DOMPoint } from "../geometry.js";
import { isCssWhitespaceCode, trimCssWhitespace } from "../cssom-rules.js";
import { defineWebidlConstants } from "../webidl.js";

interface SvgInterfaceCtor {
  prototype: object;
}

export interface SvgAttributeHost {
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  readonly parentNode?: unknown;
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

export type SvgAngleValue = SvgLengthValue;

export interface SvgPointValue {
  readonly x: number;
  readonly y: number;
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
  readonly center: SvgPointValue | null;
}

interface PreserveAspectRatioValue {
  readonly align: number;
  readonly meetOrSlice: number;
}

const INTERNAL_TOKEN: unique symbol = Symbol("kitesurfSvgTypeToken");

const illegalConstructor = (): TypeError => new TypeError("Illegal constructor");
const illegalInvocation = (): TypeError => new TypeError("Illegal invocation");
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

const bindSlot = <T>(
  slots: WeakMap<object, Slot<T>>,
  receiver: object,
  token: symbol | undefined,
  slot: Slot<T> | undefined,
): void => {
  if (token !== INTERNAL_TOKEN || slot === undefined) throw illegalConstructor();
  slots.set(receiver, slot);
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

const NUMBER_TEXT = /^[+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?$/u;

const toFloat = (value: unknown): number => {
  const converted = Math.fround(Number(value));
  if (!Number.isFinite(converted)) throw new TypeError("The value is not a finite float.");
  return converted;
};

const toUint16 = (value: unknown): number => Number(value) & 0xffff;
const toUint32 = (value: unknown): number => Number(value) >>> 0;

const parseNumberText = (raw: string | null): number | null => {
  if (raw === null) return null;
  const text = trimCssWhitespace(raw);
  if (!NUMBER_TEXT.test(text)) return null;
  const value = Number(text);
  return Number.isFinite(value) ? Math.fround(value) : null;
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
  // Element.getAttribute serves a cached string, so comparing the raw text avoids
  // reparsing on every property read when the attribute has not changed.
  let cached: { raw: string | null; value: T } | null = null;
  return {
    readOnly,
    read: () => {
      const raw = host.getAttribute(attribute);
      if (cached !== null && raw === cached.raw) return cached.value;
      const value = parse(raw);
      cached = { raw, value };
      return value;
    },
    write(value) {
      if (readOnly) throw readOnlyError();
      host.setAttribute(attribute, serialize(value));
      cached = null;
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

const defineSlotProperties = <T extends object, K extends keyof T & string>(
  slots: WeakMap<object, Slot<T>>,
  proto: object,
  keys: readonly K[],
): void => {
  for (const key of keys) {
    Object.defineProperty(proto, key, {
      configurable: true,
      enumerable: false,
      get(this: object) {
        return slotOf(slots, this).read()[key];
      },
      set(this: object, value: unknown) {
        const slot = slotOf(slots, this);
        const next = { ...slot.read() };
        Reflect.set(next, key, toFloat(value));
        slot.write(next);
      },
    });
  }
};

export const SVGUnitTypes = Object.freeze({
  SVG_UNIT_TYPE_UNKNOWN: 0,
  SVG_UNIT_TYPE_USERSPACEONUSE: 1,
  SVG_UNIT_TYPE_OBJECTBOUNDINGBOX: 2,
});

const LENGTH_UNITS: ReadonlyArray<readonly [string, number, number | null]> = [
  ["", 1, 1],
  ["%", 2, null],
  ["em", 3, null],
  ["ex", 4, null],
  ["px", 5, 1],
  ["cm", 6, 96 / 2.54],
  ["mm", 7, 96 / 25.4],
  ["in", 8, 96],
  ["pt", 9, 96 / 72],
  ["pc", 10, 16],
];

const ANGLE_UNITS: ReadonlyArray<readonly [string, number, number]> = [
  ["", 1, 1],
  ["deg", 2, 1],
  ["rad", 3, 180 / Math.PI],
  ["grad", 4, 0.9],
];

const unitSuffixes = (
  units: ReadonlyArray<readonly [string, number, unknown]>,
): readonly (string | undefined)[] => {
  const suffixes: (string | undefined)[] = [];
  for (const [suffix, unit] of units) suffixes[unit] = suffix;
  return suffixes;
};

const LENGTH_UNIT_SUFFIX = unitSuffixes(LENGTH_UNITS);
const LENGTH_UNIT_BY_SUFFIX = new Map(LENGTH_UNITS.map(([suffix, unit]) => [suffix, unit]));
const LENGTH_UNIT_PX = new Map<number, number>();
for (const [, unit, px] of LENGTH_UNITS) {
  if (px !== null) LENGTH_UNIT_PX.set(unit, px);
}

const ANGLE_UNIT_SUFFIX = unitSuffixes(ANGLE_UNITS);
const ANGLE_UNIT_BY_SUFFIX = new Map(ANGLE_UNITS.map(([suffix, unit]) => [suffix, unit]));
const ANGLE_UNIT_DEGREES = new Map(ANGLE_UNITS.map(([, unit, degrees]) => [unit, degrees]));

const UNIT_TEXT = /^([+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?)([a-zA-Z%]*)$/u;

const parseUnitText = (
  raw: string | null,
  units: ReadonlyMap<string, number>,
): SvgLengthValue | null => {
  if (raw === null) return null;
  const match = UNIT_TEXT.exec(trimCssWhitespace(raw));
  if (match === null) return null;
  const value = Number(match[1]);
  const unit = units.get((match[2] ?? "").toLowerCase());
  if (!Number.isFinite(value) || unit === undefined) return null;
  return { value: Math.fround(value), unit };
};

const parseLengthText = (raw: string | null): SvgLengthValue | null =>
  parseUnitText(raw, LENGTH_UNIT_BY_SUFFIX);
const parseAngleText = (raw: string | null): SvgAngleValue | null =>
  parseUnitText(raw, ANGLE_UNIT_BY_SUFFIX);

const serializeUnitValue = (
  value: SvgLengthValue,
  suffixes: readonly (string | undefined)[],
): string => `${formatNumber(value.value)}${suffixes[value.unit] ?? ""}`;

const serializeLength = (value: SvgLengthValue): string =>
  serializeUnitValue(value, LENGTH_UNIT_SUFFIX);
const serializeAngle = (value: SvgAngleValue): string =>
  serializeUnitValue(value, ANGLE_UNIT_SUFFIX);

const lengthUnitToPx = (unit: number): number | null => LENGTH_UNIT_PX.get(unit) ?? null;
const angleUnitToDegrees = (unit: number): number => ANGLE_UNIT_DEGREES.get(unit) ?? 1;

const SVG_LENGTHTYPE_PERCENTAGE = 2;

interface SvgAncestor {
  readonly localName: string;
  readonly parentNode: unknown;
  getAttribute(name: string): string | null;
}

const isSvgAncestor = (value: unknown): value is SvgAncestor => {
  if (typeof value !== "object" || value === null) return false;
  if (!("localName" in value) || typeof value.localName !== "string") return false;
  return "getAttribute" in value && typeof value.getAttribute === "function";
};

const lengthAttributePx = (raw: string | null): number | null => {
  const value = parseLengthText(raw);
  if (value === null) return null;
  const factor = lengthUnitToPx(value.unit);
  return factor === null ? null : value.value * factor;
};

const svgViewportSize = (svg: SvgAncestor): { readonly width: number; readonly height: number } => {
  const viewBox = svg.getAttribute("viewBox");
  const box = viewBox === null ? null : parseRectText(viewBox);
  if (box !== null && box.width > 0 && box.height > 0) {
    return { width: box.width, height: box.height };
  }
  return {
    width: lengthAttributePx(svg.getAttribute("width")) ?? 300,
    height: lengthAttributePx(svg.getAttribute("height")) ?? 150,
  };
};

// The percentage basis of a length whose attribute is not on a viewport element is the
// nearest <svg> viewport: x/width use its width, y/height its height, and other lengths
// its normalized diagonal (SVGLength-convertToSpecifiedUnits-percentage-directionality.html).
const resolveSvgViewportBasis = (host: SvgAttributeHost, attribute: string): number => {
  let node: unknown = host.parentNode;
  while (isSvgAncestor(node)) {
    if (node.localName.toLowerCase() === "svg") {
      const { width, height } = svgViewportSize(node);
      const name = attribute.toLowerCase();
      if (name === "x" || name === "width") return width;
      if (name === "y" || name === "height") return height;
      return Math.hypot(width, height) / Math.SQRT2;
    }
    node = node.parentNode;
  }
  return 0;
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

// SVG_PRESERVEASPECTRATIO_NONE is 1, so these values are explicit and one-based.
const ALIGN_BY_KEYWORD = new Map<string, number>([
  ["none", 1],
  ["xMinYMin", 2],
  ["xMidYMin", 3],
  ["xMaxYMin", 4],
  ["xMinYMid", 5],
  ["xMidYMid", 6],
  ["xMaxYMid", 7],
  ["xMinYMax", 8],
  ["xMidYMax", 9],
  ["xMaxYMax", 10],
]);
const ALIGN_KEYWORDS = [...ALIGN_BY_KEYWORD.keys()];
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
  const align = ALIGN_BY_KEYWORD.get(parts[0] ?? "");
  if (align === undefined) return null;
  const meetOrSlice = parts.length === 2 ? MEET_OR_SLICE_BY_KEYWORD.get(parts[1] ?? "") : 1;
  if (meetOrSlice === undefined) return null;
  return { align, meetOrSlice };
};

const serializePreserveAspectRatio = (value: PreserveAspectRatioValue): string => {
  const align = ALIGN_KEYWORDS[value.align - 1] ?? "xMidYMid";
  return `${align} ${value.meetOrSlice === 2 ? "slice" : "meet"}`;
};

// A cursor over one attribute string: SVG list grammars allow adjacent signed or dotted
// numbers, which a split cannot express.
interface NumberCursor {
  readonly text: string;
  index: number;
}

const NUMBER_SCAN = /[+-]?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?/y;

const skipWhitespace = (cursor: NumberCursor): void => {
  while (isCssWhitespaceCode(cursor.text.charCodeAt(cursor.index))) cursor.index += 1;
};

// SVG <number>: sign, digits with an optional fraction, or a bare fraction, plus an
// optional exponent. A trailing "." with no digit after it is a parse error.
const scanNumber = (cursor: NumberCursor): number | null => {
  NUMBER_SCAN.lastIndex = cursor.index;
  const match = NUMBER_SCAN.exec(cursor.text);
  if (match === null) return null;
  const value = Number(match[0]);
  if (!Number.isFinite(value)) return null;
  cursor.index = NUMBER_SCAN.lastIndex;
  return Math.fround(value);
};

const startsNumber = (code: number): boolean => code === 0x2b || code === 0x2d || code === 0x2e;

const scanNumberList = (text: string, allowTrailingComma: boolean): number[] | null => {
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
      if (cursor.index >= text.length) return allowTrailingComma ? numbers : null;
      if (text.charCodeAt(cursor.index) === 0x2c) return null;
      continue;
    }
    if (cursor.index > before || startsNumber(code)) continue;
    return null;
  }
};

const parseNumberSequence = (text: string): number[] | null => scanNumberList(text, false);

const parseRectText = (raw: string | null): RectValue | null => {
  if (raw === null) return null;
  const numbers = parseNumberSequence(raw);
  if (numbers === null || numbers.length !== 4) return null;
  return { x: numbers[0] ?? 0, y: numbers[1] ?? 0, width: numbers[2] ?? 0, height: numbers[3] ?? 0 };
};

const serializeRect = (value: RectValue): string =>
  [value.x, value.y, value.width, value.height].map(formatNumber).join(" ");

// SVG 2 <points>: comma-wsp separated numbers. An invalid token makes the whole value
// invalid, while an odd trailing coordinate is dropped and the pairs before it kept.
const parsePointList = (raw: string | null): readonly SvgPointValue[] => {
  const numbers = raw === null ? null : scanNumberList(raw, true);
  if (numbers === null) return [];
  const points: SvgPointValue[] = [];
  for (let index = 0; index + 1 < numbers.length; index += 2) {
    points.push({ x: numbers[index] ?? 0, y: numbers[index + 1] ?? 0 });
  }
  return points;
};

const serializePointList = (values: readonly SvgPointValue[]): string =>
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

const TRANSFORM_TYPES = {
  matrix: 1,
  translate: 2,
  scale: 3,
  rotate: 4,
  skewX: 5,
  skewY: 6,
} as const;

const matrixOf = (matrix: DOMMatrix): Matrix => ({
  a: matrix.a,
  b: matrix.b,
  c: matrix.c,
  d: matrix.d,
  e: matrix.e,
  f: matrix.f,
});

const matrixFrom = (value: Matrix): DOMMatrix => new DOMMatrix(value);

const rotateMatrix = (angle: number, cx: number, cy: number): Matrix =>
  matrixOf(new DOMMatrix().translate(cx, cy).rotate(angle).translate(-cx, -cy));

const skewXMatrix = (angle: number): Matrix => matrixOf(new DOMMatrix().skewX(angle));
const skewYMatrix = (angle: number): Matrix => matrixOf(new DOMMatrix().skewY(angle));

const multiplyMatrix = (left: Matrix, right: Matrix): Matrix =>
  matrixOf(matrixFrom(left).multiply(right));

const transformValue = (
  type: number,
  matrix: Matrix,
  angle = 0,
  center: SvgPointValue | null = null,
): TransformValue => ({ type, matrix, angle, center });

const makeTransformValue = (name: string, args: readonly number[]): TransformValue | null => {
  const count = args.length;
  if (name === "matrix") {
    if (count !== 6) return null;
    const [a = 0, b = 0, c = 0, d = 0, e = 0, f = 0] = args;
    return transformValue(TRANSFORM_TYPES.matrix, { a, b, c, d, e, f });
  }
  if (name === "translate") {
    if (count < 1 || count > 2) return null;
    const e = args[0] ?? 0;
    const f = count === 2 ? (args[1] ?? 0) : 0;
    return transformValue(TRANSFORM_TYPES.translate, { a: 1, b: 0, c: 0, d: 1, e, f });
  }
  if (name === "scale") {
    if (count < 1 || count > 2) return null;
    const a = args[0] ?? 0;
    const d = count === 2 ? (args[1] ?? a) : a;
    return transformValue(TRANSFORM_TYPES.scale, { a, b: 0, c: 0, d, e: 0, f: 0 });
  }
  if (name === "rotate") {
    if (count !== 1 && count !== 3) return null;
    const angle = args[0] ?? 0;
    const center = count === 3 ? { x: args[1] ?? 0, y: args[2] ?? 0 } : null;
    return transformValue(
      TRANSFORM_TYPES.rotate,
      rotateMatrix(angle, center?.x ?? 0, center?.y ?? 0),
      angle,
      center,
    );
  }
  if (name === "skewX") {
    if (count !== 1) return null;
    return transformValue(TRANSFORM_TYPES.skewX, skewXMatrix(args[0] ?? 0), args[0] ?? 0);
  }
  if (name === "skewY") {
    if (count !== 1) return null;
    return transformValue(TRANSFORM_TYPES.skewY, skewYMatrix(args[0] ?? 0), args[0] ?? 0);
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

const numberSlots = new WeakMap<object, Slot<number>>();

export class SVGNumber {
  constructor(token?: symbol, slot?: Slot<number>) {
    bindSlot(numberSlots, this, token, slot);
  }
  get value(): number {
    return slotOf(numberSlots, this).read();
  }
  set value(value: number) {
    slotOf(numberSlots, this).write(toFloat(value));
  }
}

interface UnitValueSpec {
  readonly name: string;
  readonly suffixes: readonly (string | undefined)[];
  readonly parse: (raw: string | null) => SvgLengthValue | null;
  readonly serialize: (value: SvgLengthValue) => string;
  readonly basisOf: (slot: object) => number;
  readonly toUserUnits: (value: SvgLengthValue, basis: number) => number;
  readonly fromUserUnits: (userUnits: number, unit: number, basis: number) => number;
}

interface UnitValue {
  readonly unitType: number;
  value: number;
  valueInSpecifiedUnits: number;
  valueAsString: string;
  newValueSpecifiedUnits(unitType: number, valueInSpecifiedUnits: number): void;
  convertToSpecifiedUnits(unitType: number): void;
}

type UnitValueCtor<C extends Record<string, number>> = Function & {
  new (token?: symbol, slot?: Slot<SvgLengthValue>): UnitValue;
  readonly prototype: UnitValue;
} & { readonly [K in keyof C]: number };

const unitValueClass = <C extends Record<string, number>>(
  spec: UnitValueSpec,
  constants: C,
  slots: WeakMap<object, Slot<SvgLengthValue>> = new WeakMap(),
): UnitValueCtor<C> => {
  const cls = class {
    constructor(token?: symbol, slot?: Slot<SvgLengthValue>) {
      bindSlot(slots, this, token, slot);
    }
    get unitType(): number {
      return slotOf(slots, this).read().unit;
    }
    get value(): number {
      const slot = slotOf(slots, this);
      return spec.toUserUnits(slot.read(), spec.basisOf(slot));
    }
    set value(value: number) {
      const slot = slotOf(slots, this);
      const current = slot.read();
      const basis = spec.basisOf(slot);
      slot.write({
        value: spec.fromUserUnits(toFloat(value), current.unit, basis),
        unit: current.unit,
      });
    }
    get valueInSpecifiedUnits(): number {
      return slotOf(slots, this).read().value;
    }
    set valueInSpecifiedUnits(value: number) {
      const slot = slotOf(slots, this);
      slot.write({ value: toFloat(value), unit: slot.read().unit });
    }
    get valueAsString(): string {
      return spec.serialize(slotOf(slots, this).read());
    }
    set valueAsString(value: string) {
      const slot = slotOf(slots, this);
      const parsed = spec.parse(String(value));
      if (parsed === null) throw syntaxError();
      slot.write(parsed);
    }
    newValueSpecifiedUnits(unitType: number, valueInSpecifiedUnits: number): void {
      requireArguments(arguments.length, 2);
      const unit = toUint16(unitType);
      const value = toFloat(valueInSpecifiedUnits);
      const slot = slotOf(slots, this);
      if (slot.readOnly) throw readOnlyError();
      if (spec.suffixes[unit] === undefined || unit === 0) throw notSupportedError();
      slot.write({ value, unit });
    }
    convertToSpecifiedUnits(unitType: number): void {
      requireArguments(arguments.length, 1);
      const unit = toUint16(unitType);
      const slot = slotOf(slots, this);
      if (slot.readOnly) throw readOnlyError();
      if (spec.suffixes[unit] === undefined || unit === 0) throw notSupportedError();
      const current = slot.read();
      const basis = spec.basisOf(slot);
      const userUnits = spec.toUserUnits(current, basis);
      slot.write({ value: spec.fromUserUnits(userUnits, unit, basis), unit });
    }
  };
  Object.defineProperty(cls, "name", { value: spec.name, configurable: true });
  defineConstants(cls, constants);
  return cls as UnitValueCtor<C>;
};

const LENGTH_CONSTANTS = {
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
} as const;

const ANGLE_CONSTANTS = {
  SVG_ANGLETYPE_UNKNOWN: 0,
  SVG_ANGLETYPE_UNSPECIFIED: 1,
  SVG_ANGLETYPE_DEG: 2,
  SVG_ANGLETYPE_RAD: 3,
  SVG_ANGLETYPE_GRAD: 4,
} as const;

const lengthSlots = new WeakMap<object, Slot<SvgLengthValue>>();

export type SVGLength = UnitValue;
export const SVGLength = unitValueClass(
  {
    name: "SVGLength",
    suffixes: LENGTH_UNIT_SUFFIX,
    parse: parseLengthText,
    serialize: serializeLength,
    basisOf: percentageBasisOf,
    toUserUnits: lengthUserUnits,
    fromUserUnits: lengthSpecifiedFromUserUnits,
  },
  LENGTH_CONSTANTS,
  lengthSlots,
);

export type SVGAngle = UnitValue;
export const SVGAngle = unitValueClass(
  {
    name: "SVGAngle",
    suffixes: ANGLE_UNIT_SUFFIX,
    parse: parseAngleText,
    serialize: serializeAngle,
    basisOf: () => 0,
    toUserUnits: (value) => value.value * angleUnitToDegrees(value.unit),
    fromUserUnits: (userUnits, unit) => userUnits / angleUnitToDegrees(unit),
  },
  ANGLE_CONSTANTS,
);

const pointSlots = new WeakMap<object, Slot<SvgPointValue>>();

export class SVGPoint {
  declare x: number;
  declare y: number;
  constructor(token?: symbol, slot?: Slot<SvgPointValue>) {
    bindSlot(pointSlots, this, token, slot);
  }
  matrixTransform(matrix: SvgMatrixInit): SVGPoint {
    requireArguments(arguments.length, 1);
    const init = readMatrixInit(matrix);
    const point = slotOf(pointSlots, this).read();
    const transformed = new DOMMatrix(init).transformPoint(new DOMPoint(point.x, point.y));
    return detachedPoint(transformed.x, transformed.y);
  }
}
defineSlotProperties(pointSlots, SVGPoint.prototype, ["x", "y"]);

const rectSlots = new WeakMap<object, Slot<RectValue>>();

export class SVGRect {
  declare x: number;
  declare y: number;
  declare width: number;
  declare height: number;
  constructor(token?: symbol, slot?: Slot<RectValue>) {
    bindSlot(rectSlots, this, token, slot);
  }
}
defineSlotProperties(rectSlots, SVGRect.prototype, ["x", "y", "width", "height"]);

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
  declare a: number;
  declare b: number;
  declare c: number;
  declare d: number;
  declare e: number;
  declare f: number;
  constructor(token?: symbol, slot?: Slot<Matrix>) {
    bindSlot(matrixSlots, this, token, slot);
  }
  multiply(secondMatrix: SvgMatrixInit): SVGMatrix {
    requireArguments(arguments.length, 1);
    const current = slotOf(matrixSlots, this).read();
    return detachedMatrix(multiplyMatrix(current, readMatrixInit(secondMatrix)));
  }
  inverse(): SVGMatrix {
    const current = slotOf(matrixSlots, this).read();
    const determinant = current.a * current.d - current.b * current.c;
    if (determinant === 0 || !Number.isFinite(determinant)) throw notInvertibleError();
    return detachedMatrix(matrixOf(matrixFrom(current).inverse()));
  }
  translate(x: number, y: number): SVGMatrix {
    requireArguments(arguments.length, 2);
    const matrix = matrixFrom(slotOf(matrixSlots, this).read());
    return detachedMatrix(matrixOf(matrix.translate(toFloat(x), toFloat(y))));
  }
  scale(scaleFactor: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    const matrix = matrixFrom(slotOf(matrixSlots, this).read());
    return detachedMatrix(matrixOf(matrix.scale(toFloat(scaleFactor))));
  }
  scaleNonUniform(scaleFactorX: number, scaleFactorY: number): SVGMatrix {
    requireArguments(arguments.length, 2);
    const matrix = matrixFrom(slotOf(matrixSlots, this).read());
    return detachedMatrix(
      matrixOf(matrix.scaleNonUniform(toFloat(scaleFactorX), toFloat(scaleFactorY))),
    );
  }
  rotate(angle: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    const matrix = matrixFrom(slotOf(matrixSlots, this).read());
    return detachedMatrix(matrixOf(matrix.rotate(toFloat(angle))));
  }
  rotateFromVector(x: number, y: number): SVGMatrix {
    requireArguments(arguments.length, 2);
    const vectorX = toFloat(x);
    const vectorY = toFloat(y);
    if (vectorX === 0 && vectorY === 0) {
      throw new DOMException("Zero vector.", "InvalidStateError");
    }
    const matrix = matrixFrom(slotOf(matrixSlots, this).read());
    return detachedMatrix(matrixOf(matrix.rotateFromVector(vectorX, vectorY)));
  }
  flipX(): SVGMatrix {
    return detachedMatrix(matrixOf(matrixFrom(slotOf(matrixSlots, this).read()).flipX()));
  }
  flipY(): SVGMatrix {
    return detachedMatrix(matrixOf(matrixFrom(slotOf(matrixSlots, this).read()).flipY()));
  }
  skewX(angle: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    const degrees = toFloat(angle);
    if (Math.abs(Math.cos((degrees * Math.PI) / 180)) < 1e-12) throw notInvertibleError();
    return detachedMatrix(matrixOf(matrixFrom(slotOf(matrixSlots, this).read()).skewX(degrees)));
  }
  skewY(angle: number): SVGMatrix {
    requireArguments(arguments.length, 1);
    const degrees = toFloat(angle);
    if (Math.abs(Math.sin((degrees * Math.PI) / 180)) < 1e-12) throw notInvertibleError();
    return detachedMatrix(matrixOf(matrixFrom(slotOf(matrixSlots, this).read()).skewY(degrees)));
  }
}
defineSlotProperties(matrixSlots, SVGMatrix.prototype, ["a", "b", "c", "d", "e", "f"]);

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
  new SVGTransform(INTERNAL_TOKEN, makeItemSlot(value));

const detachedPoint = (x = 0, y = 0): SVGPoint =>
  new SVGPoint(INTERNAL_TOKEN, makeItemSlot({ x: toFloat(x), y: toFloat(y) }));

const writeTransform = (receiver: unknown, value: TransformValue): void => {
  const slot = slotOf(transformSlots, receiver);
  if (slot.readOnly) throw readOnlyError();
  slot.write(value);
};

export class SVGTransform {
  constructor(token?: symbol, slot?: Slot<TransformValue>) {
    bindSlot(transformSlots, this, token, slot);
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
    writeTransform(this, transformValue(TRANSFORM_TYPES.matrix, readMatrixInit(matrix)));
  }
  setTranslate(tx: number, ty: number): void {
    requireArguments(arguments.length, 2);
    const matrix = { a: 1, b: 0, c: 0, d: 1, e: toFloat(tx), f: toFloat(ty) };
    writeTransform(this, transformValue(TRANSFORM_TYPES.translate, matrix));
  }
  setScale(sx: number, sy: number): void {
    requireArguments(arguments.length, 2);
    const matrix = { a: toFloat(sx), b: 0, c: 0, d: toFloat(sy), e: 0, f: 0 };
    writeTransform(this, transformValue(TRANSFORM_TYPES.scale, matrix));
  }
  setRotate(angle: number, cx: number, cy: number): void {
    requireArguments(arguments.length, 3);
    const degrees = toFloat(angle);
    const center = { x: toFloat(cx), y: toFloat(cy) };
    const matrix = rotateMatrix(degrees, center.x, center.y);
    writeTransform(this, transformValue(TRANSFORM_TYPES.rotate, matrix, degrees, center));
  }
  setSkewX(angle: number): void {
    requireArguments(arguments.length, 1);
    const degrees = toFloat(angle);
    writeTransform(this, transformValue(TRANSFORM_TYPES.skewX, skewXMatrix(degrees), degrees));
  }
  setSkewY(angle: number): void {
    requireArguments(arguments.length, 1);
    const degrees = toFloat(angle);
    writeTransform(this, transformValue(TRANSFORM_TYPES.skewY, skewYMatrix(degrees), degrees));
  }
}

const preserveAspectRatioSlots = new WeakMap<object, Slot<PreserveAspectRatioValue>>();

export class SVGPreserveAspectRatio {
  constructor(token?: symbol, slot?: Slot<PreserveAspectRatioValue>) {
    bindSlot(preserveAspectRatioSlots, this, token, slot);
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

const LIST_STATE: unique symbol = Symbol("kitesurfSvgListState");

// SVG 2 #TermSynchronizeList: a list interface object follows its reflected attribute,
// keeping the item object at each surviving index and detaching the rest.
interface ListOwner<T> {
  readonly readOnly: boolean;
  readonly values: readonly T[];
  sync(): void;
  writeValues(values: readonly T[]): void;
}

interface ItemSlot<T> extends Slot<T> {
  owner: ListOwner<T> | null;
  index: number;
  value: T;
}

interface ListState<T, I> extends ListOwner<T> {
  readonly slot: Slot<readonly T[]>;
  readonly rawAttr: () => string | null;
  readonly objectItems: boolean;
  readonly makeItem: (slot: Slot<T>) => I;
  readonly slotForItem: (item: I) => ItemSlot<T> | null;
  readonly toValue: (item: I) => T;
  values: readonly T[];
  lastRaw: string | null | undefined;
  items: (I | undefined)[];
}

const isItemSlot = <T>(slot: Slot<T>): slot is ItemSlot<T> => "owner" in slot;

const makeItemSlot = <T>(initial: T): ItemSlot<T> => {
  const slot: ItemSlot<T> = {
    owner: null,
    index: -1,
    value: initial,
    // A detached item is no longer part of a read-only list, so it accepts writes locally.
    get readOnly(): boolean {
      return slot.owner !== null && slot.owner.readOnly;
    },
    read(): T {
      const owner = slot.owner;
      if (owner === null) return slot.value;
      owner.sync();
      const values = owner.values;
      const value = values[slot.index];
      if (slot.index >= 0 && value !== undefined) slot.value = value;
      return slot.value;
    },
    write(value: T): void {
      const owner = slot.owner;
      if (owner === null) {
        slot.value = value;
        return;
      }
      // Syncing can detach this item, after which the write is local and allowed.
      owner.sync();
      if (slot.owner === null) {
        slot.value = value;
        return;
      }
      if (owner.readOnly) throw readOnlyError();
      const values = owner.values;
      if (slot.index < 0 || slot.index >= values.length) {
        slot.value = value;
        slot.owner = null;
        slot.index = -1;
        return;
      }
      const next = [...values];
      next[slot.index] = value;
      slot.value = value;
      owner.writeValues(next);
    },
  };
  return slot;
};

const syncList = <T, I>(state: ListState<T, I>): void => {
  const raw = state.rawAttr();
  if (state.lastRaw !== undefined && raw === state.lastRaw) return;
  const next = state.slot.read();
  const previous = state.values;
  const items = state.items;
  for (let index = next.length; index < items.length; index += 1) {
    const item = items[index];
    if (item === undefined) continue;
    const slot = state.slotForItem(item);
    if (slot === null) continue;
    slot.value = previous[index] ?? slot.value;
    slot.owner = null;
    slot.index = -1;
  }
  if (items.length !== next.length) items.length = next.length;
  state.values = next;
  state.lastRaw = raw;
};

const createItem = <T, I>(state: ListState<T, I>, value: T, at: number): I => {
  const slot = makeItemSlot(value);
  slot.owner = state;
  slot.index = at;
  return state.makeItem(slot);
};

// #ListItemIdentity: a detached item is placed as itself; an item already in a list is
// copied so the source list keeps its object.
const placeItem = <T, I>(state: ListState<T, I>, item: I, value: T, at: number): I => {
  if (!state.objectItems) return item;
  const slot = state.slotForItem(item);
  if (slot === null || slot.owner !== null) return createItem(state, value, at);
  slot.owner = state;
  slot.index = at;
  slot.value = value;
  return item;
};

const detachItemAt = <T, I>(state: ListState<T, I>, at: number): I | null => {
  const item = state.items[at];
  if (item === undefined) return null;
  const slot = state.slotForItem(item);
  if (slot !== null) {
    slot.value = state.values[at] ?? slot.value;
    slot.owner = null;
    slot.index = -1;
  }
  state.items[at] = undefined;
  return item;
};

const detachAllItems = <T, I>(state: ListState<T, I>): void => {
  for (let at = 0; at < state.items.length; at += 1) detachItemAt(state, at);
  state.items.length = 0;
};

const reindexItems = <T, I>(state: ListState<T, I>, from: number): void => {
  for (let at = from; at < state.items.length; at += 1) {
    const item = state.items[at];
    if (item === undefined) continue;
    const slot = state.slotForItem(item);
    if (slot !== null) slot.index = at;
  }
};

const listState = <T, I>(config: {
  readonly slot: Slot<readonly T[]>;
  readonly rawAttr: () => string | null;
  readonly objectItems: boolean;
  readonly makeItem: (slot: Slot<T>) => I;
  readonly slotForItem: (item: I) => ItemSlot<T> | null;
  readonly toValue: (item: I) => T;
}): ListState<T, I> => {
  const state: ListState<T, I> = {
    ...config,
    values: [],
    lastRaw: undefined,
    items: [],
    get readOnly(): boolean {
      return state.slot.readOnly;
    },
    sync(): void {
      syncList(state);
    },
    writeValues(values: readonly T[]): void {
      state.slot.write(values);
      state.values = values;
      state.lastRaw = state.rawAttr();
    },
  };
  return state;
};

const itemAt = <T, I>(state: ListState<T, I>, index: number): I => {
  state.sync();
  const values = state.values;
  if (index >= values.length) throw indexSizeError();
  if (!state.objectItems) {
    return state.makeItem({
      readOnly: state.readOnly,
      read: () => {
        const current = state.values[index];
        if (current === undefined) throw indexSizeError();
        return current;
      },
      write: () => undefined,
    });
  }
  const existing = state.items[index];
  if (existing !== undefined) return existing;
  const value = values[index];
  if (value === undefined) throw indexSizeError();
  const item = createItem(state, value, index);
  state.items[index] = item;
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

const writableState = <T, I>(state: ListState<T, I>): ListState<T, I> => {
  state.sync();
  if (state.readOnly) throw readOnlyError();
  return state;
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
        const stateNow = writableState(state);
        const values = [...stateNow.values];
        if (index >= values.length) throw indexSizeError();
        values[index] = stateNow.toValue(value);
        detachItemAt(stateNow, index);
        stateNow.writeValues(values);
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
    return state.values.length;
  }
  get numberOfItems(): number {
    return this.length;
  }
  clear(): void {
    const state = writableState(this[LIST_STATE]);
    detachAllItems(state);
    state.writeValues([]);
  }
  initialize(item: I): I {
    requireArguments(arguments.length, 1);
    const state = writableState(this[LIST_STATE]);
    const value = state.toValue(item);
    detachAllItems(state);
    const placed = placeItem(state, item, value, 0);
    state.items[0] = placed;
    state.writeValues([value]);
    return placed;
  }
  getItem(index: number): I {
    requireArguments(arguments.length, 1);
    return itemAt(this[LIST_STATE], toUint32(index));
  }
  insertItemBefore(item: I, index: number): I {
    requireArguments(arguments.length, 2);
    const state = writableState(this[LIST_STATE]);
    const value = state.toValue(item);
    const values = [...state.values];
    const at = Math.min(toUint32(index), values.length);
    values.splice(at, 0, value);
    const placed = placeItem(state, item, value, at);
    state.items.splice(at, 0, placed);
    reindexItems(state, at);
    state.writeValues(values);
    return placed;
  }
  replaceItem(item: I, index: number): I {
    requireArguments(arguments.length, 2);
    const state = writableState(this[LIST_STATE]);
    const at = toUint32(index);
    const values = [...state.values];
    if (at >= values.length) throw indexSizeError();
    const value = state.toValue(item);
    values[at] = value;
    detachItemAt(state, at);
    const placed = placeItem(state, item, value, at);
    state.items[at] = placed;
    state.writeValues(values);
    return placed;
  }
  removeItem(index: number): I {
    requireArguments(arguments.length, 1);
    const state = writableState(this[LIST_STATE]);
    const at = toUint32(index);
    if (at >= state.values.length) throw indexSizeError();
    const values = [...state.values];
    const removedValue = values[at];
    if (removedValue === undefined) throw indexSizeError();
    // Capture the removed value before the splice: the returned item is detached
    // and must keep the value it had, not read through to its successor.
    const removed = detachItemAt(state, at) ?? state.makeItem(makeItemSlot(removedValue));
    values.splice(at, 1);
    state.items.splice(at, 1);
    reindexItems(state, at);
    state.writeValues(values);
    return removed;
  }
  appendItem(item: I): I {
    requireArguments(arguments.length, 1);
    const state = writableState(this[LIST_STATE]);
    const value = state.toValue(item);
    const values = [...state.values, value];
    const placed = placeItem(state, item, value, values.length - 1);
    state.items.push(placed);
    state.writeValues(values);
    return placed;
  }
  *[Symbol.iterator](): IterableIterator<I> {
    for (let index = 0; index < this.length; index += 1) yield this.getItem(index);
  }
}

type SvgListCtor<T, I> = Function & {
  new (token?: symbol, state?: ListState<T, I>): SvgListBase<T, I>;
  readonly prototype: SvgListBase<T, I>;
};

const listClass = <T, I>(name: string): SvgListCtor<T, I> => {
  const cls = class extends SvgListBase<T, I> {};
  Object.defineProperty(cls, "name", { value: name, configurable: true });
  return cls;
};

export type SVGNumberList = SvgListBase<number, SVGNumber>;
export const SVGNumberList = listClass<number, SVGNumber>("SVGNumberList");
export type SVGLengthList = SvgListBase<SvgLengthValue, SVGLength>;
export const SVGLengthList = listClass<SvgLengthValue, SVGLength>("SVGLengthList");
export type SVGPointList = SvgListBase<SvgPointValue, SVGPoint>;
export const SVGPointList = listClass<SvgPointValue, SVGPoint>("SVGPointList");
export type SVGStringList = SvgListBase<string, string>;
export const SVGStringList = listClass<string, string>("SVGStringList");

export class SVGTransformList extends SvgListBase<TransformValue, SVGTransform> {
  createSVGTransformFromMatrix(matrix: SvgMatrixInit = {}): SVGTransform {
    return detachedTransform(transformValue(TRANSFORM_TYPES.matrix, readMatrixInit(matrix)));
  }
  consolidate(): SVGTransform | null {
    const state = writableState(this[LIST_STATE]);
    const values = state.values;
    if (values.length === 0) return null;
    const first = values[0];
    if (first === undefined) return null;
    let matrix = first.matrix;
    for (let index = 1; index < values.length; index += 1) {
      const next = values[index];
      if (next !== undefined) matrix = multiplyMatrix(matrix, next.matrix);
    }
    detachAllItems(state);
    const consolidated = transformValue(TRANSFORM_TYPES.matrix, matrix);
    const item = createItem(state, consolidated, 0);
    state.items[0] = item;
    state.writeValues([consolidated]);
    return item;
  }
}

interface ListItemKind<T, I extends object> {
  readonly ctor: Function & (new (token?: symbol, slot?: Slot<T>) => I);
  readonly slots: WeakMap<object, Slot<T>>;
  readonly value: (item: I) => T;
}

const makeObjectList = <T, I extends object, L extends SvgListBase<T, I>>(
  List: new (token?: symbol, state?: ListState<T, I>) => L,
  slot: Slot<readonly T[]>,
  rawAttr: () => string | null,
  kind: ListItemKind<T, I>,
): L => {
  const state = listState({
    slot,
    rawAttr,
    objectItems: true,
    makeItem: (item) => new kind.ctor(INTERNAL_TOKEN, item),
    slotForItem: (item) => {
      if (!(item instanceof kind.ctor)) return null;
      const slot = kind.slots.get(item);
      return slot !== undefined && isItemSlot(slot) ? slot : null;
    },
    toValue: (item) => {
      if (!(item instanceof kind.ctor)) {
        throw new TypeError(`The item is not an ${kind.ctor.name}.`);
      }
      return kind.value(item);
    },
  });
  return proxiedList(new List(INTERNAL_TOKEN, state), state);
};

interface AnimatedSlot<T> {
  baseVal: T;
  animVal: T;
}

type AnimatedSlotCtor<T> = Function & {
  new (token?: symbol, slot?: Slot<T>): AnimatedSlot<T>;
  readonly prototype: AnimatedSlot<T>;
};

const animatedSlotClass = <T>(
  name: string,
  convert: (value: unknown) => T,
): AnimatedSlotCtor<T> => {
  const slots = new WeakMap<object, Slot<T>>();
  const cls = class {
    constructor(token?: symbol, slot?: Slot<T>) {
      bindSlot(slots, this, token, slot);
    }
    get baseVal(): T {
      return slotOf(slots, this).read();
    }
    set baseVal(value: T) {
      slotOf(slots, this).write(convert(value));
    }
    get animVal(): T {
      return slotOf(slots, this).read();
    }
  };
  Object.defineProperty(cls, "name", { value: name, configurable: true });
  return cls;
};

export class SVGAnimatedBoolean {
  constructor() {
    throw illegalConstructor();
  }
}

export class SVGAnimatedInteger {
  constructor() {
    throw illegalConstructor();
  }
}

export type SVGAnimatedNumber = AnimatedSlot<number>;
export const SVGAnimatedNumber = animatedSlotClass<number>("SVGAnimatedNumber", toFloat);
export type SVGAnimatedString = AnimatedSlot<string>;
export const SVGAnimatedString = animatedSlotClass<string>("SVGAnimatedString", String);

const animatedEnumerationStates = new WeakMap<
  object,
  { readonly slot: Slot<number>; readonly keywords: readonly string[] }
>();

const animatedEnumerationState = (
  receiver: unknown,
): { readonly slot: Slot<number>; readonly keywords: readonly string[] } => {
  if (typeof receiver !== "object" || receiver === null) throw illegalInvocation();
  const state = animatedEnumerationStates.get(receiver);
  if (state === undefined) throw illegalInvocation();
  return state;
};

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

interface AnimatedPair<B, A> {
  readonly baseVal: B;
  readonly animVal: A;
}

type AnimatedPairCtor<B, A> = Function & {
  new (token?: symbol, pair?: Pair<B, A>): AnimatedPair<B, A>;
  readonly prototype: AnimatedPair<B, A>;
};

const animatedPairClass = <B, A>(name: string): AnimatedPairCtor<B, A> => {
  const pairs = new WeakMap<object, Pair<B, A>>();
  const cls = class {
    constructor(token?: symbol, pair?: Pair<B, A>) {
      if (token !== INTERNAL_TOKEN || pair === undefined) throw illegalConstructor();
      pairs.set(this, pair);
    }
    get baseVal(): B {
      return pairOf(pairs, this).base;
    }
    get animVal(): A {
      return pairOf(pairs, this).anim;
    }
  };
  Object.defineProperty(cls, "name", { value: name, configurable: true });
  return cls;
};

export type SVGAnimatedLength = AnimatedPair<SVGLength, SVGLength>;
export const SVGAnimatedLength = animatedPairClass<SVGLength, SVGLength>("SVGAnimatedLength");
export type SVGAnimatedAngle = AnimatedPair<SVGAngle, SVGAngle>;
export const SVGAnimatedAngle = animatedPairClass<SVGAngle, SVGAngle>("SVGAnimatedAngle");
export type SVGAnimatedRect = AnimatedPair<SVGRect, SVGRect>;
export const SVGAnimatedRect = animatedPairClass<SVGRect, SVGRect>("SVGAnimatedRect");
export type SVGAnimatedPreserveAspectRatio = AnimatedPair<
  SVGPreserveAspectRatio,
  SVGPreserveAspectRatio
>;
export const SVGAnimatedPreserveAspectRatio = animatedPairClass<
  SVGPreserveAspectRatio,
  SVGPreserveAspectRatio
>("SVGAnimatedPreserveAspectRatio");
export type SVGAnimatedLengthList = AnimatedPair<SVGLengthList, SVGLengthList>;
export const SVGAnimatedLengthList = animatedPairClass<SVGLengthList, SVGLengthList>(
  "SVGAnimatedLengthList",
);
export type SVGAnimatedNumberList = AnimatedPair<SVGNumberList, SVGNumberList>;
export const SVGAnimatedNumberList = animatedPairClass<SVGNumberList, SVGNumberList>(
  "SVGAnimatedNumberList",
);
export type SVGAnimatedTransformList = AnimatedPair<SVGTransformList, SVGTransformList>;
export const SVGAnimatedTransformList = animatedPairClass<SVGTransformList, SVGTransformList>(
  "SVGAnimatedTransformList",
);

const animatedEnumerations = new WeakMap<object, Map<string, SVGAnimatedEnumeration>>();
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

const pairFor = <T, W>(
  host: SvgAttributeHost,
  attribute: string,
  parse: (raw: string | null) => T | null,
  initial: T,
  serialize: (value: T) => string,
  make: (slot: Slot<T>) => W,
): Pair<W, W> => {
  const parseWith = withInitial(parse, initial);
  const base = attributeSlot(host, attribute, parseWith, serialize, false);
  const anim = attributeSlot(host, attribute, parseWith, serialize, true);
  return { base: make(base), anim: make(anim) };
};

const rectInitial: RectValue = { x: 0, y: 0, width: 0, height: 0 };
const aspectRatioInitial: PreserveAspectRatioValue = { align: 6, meetOrSlice: 1 };

const listPairFor = <T, L>(
  host: SvgAttributeHost,
  attribute: string,
  parse: (raw: string | null) => readonly T[],
  serialize: (values: readonly T[]) => string,
  make: (slot: Slot<readonly T[]>, rawAttr: () => string | null) => L,
): Pair<L, L> => {
  const rawAttr = () => host.getAttribute(attribute);
  const slotFor = (readOnly: boolean) => attributeSlot(host, attribute, parse, serialize, readOnly);
  return { base: make(slotFor(false), rawAttr), anim: make(slotFor(true), rawAttr) };
};

const animatedFromSlot = <T>(
  cache: WeakMap<object, Map<string, AnimatedSlot<T>>>,
  host: SvgAttributeHost,
  attribute: string,
  Wrapper: AnimatedSlotCtor<T>,
  parse: (raw: string | null) => T,
  serialize: (value: T) => string,
): AnimatedSlot<T> =>
  cached(
    cache,
    host,
    attribute,
    () => new Wrapper(INTERNAL_TOKEN, attributeSlot(host, attribute, parse, serialize, false)),
  );

const animatedFromPair = <B, A>(
  cache: WeakMap<object, Map<string, AnimatedPair<B, A>>>,
  host: SvgAttributeHost,
  attribute: string,
  Wrapper: AnimatedPairCtor<B, A>,
  makePair: (host: SvgAttributeHost, attribute: string) => Pair<B, A>,
): AnimatedPair<B, A> =>
  cached(cache, host, attribute, () => new Wrapper(INTERNAL_TOKEN, makePair(host, attribute)));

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

export const svgAnimatedNumber = (
  host: SvgAttributeHost,
  attribute: string,
  initial = 0,
): SVGAnimatedNumber =>
  animatedFromSlot(
    animatedNumbers,
    host,
    attribute,
    SVGAnimatedNumber,
    withInitial(parseNumberText, initial),
    formatNumber,
  );

export const svgAnimatedString = (host: SvgAttributeHost, attribute: string): SVGAnimatedString =>
  animatedFromSlot(
    animatedStrings,
    host,
    attribute,
    SVGAnimatedString,
    (raw) => raw ?? "",
    (value) => value,
  );

export const svgAnimatedLength = (
  host: SvgAttributeHost,
  attribute: string,
  initial: SvgLengthValue = { value: 0, unit: SVGLength.SVG_LENGTHTYPE_NUMBER },
): SVGAnimatedLength =>
  animatedFromPair(animatedLengths, host, attribute, SVGAnimatedLength, (h, a) => {
    const parse = withInitial(parseLengthText, initial);
    const base = attributeSlot(h, a, parse, serializeLength, false);
    const anim = attributeSlot(h, a, parse, serializeLength, true);
    const basis = (): number => resolveSvgViewportBasis(h, a);
    slotPercentageBases.set(base, basis);
    slotPercentageBases.set(anim, basis);
    return { base: new SVGLength(INTERNAL_TOKEN, base), anim: new SVGLength(INTERNAL_TOKEN, anim) };
  });

export const svgAnimatedAngle = (
  host: SvgAttributeHost,
  attribute: string,
  initial: SvgAngleValue = { value: 0, unit: SVGAngle.SVG_ANGLETYPE_UNSPECIFIED },
): SVGAnimatedAngle =>
  animatedFromPair(animatedAngles, host, attribute, SVGAnimatedAngle, (h, a) =>
    pairFor(
      h,
      a,
      parseAngleText,
      initial,
      serializeAngle,
      (slot) => new SVGAngle(INTERNAL_TOKEN, slot),
    ),
  );

export const svgAnimatedRect = (host: SvgAttributeHost, attribute: string): SVGAnimatedRect =>
  animatedFromPair(animatedRects, host, attribute, SVGAnimatedRect, (h, a) =>
    pairFor(
      h,
      a,
      parseRectText,
      rectInitial,
      serializeRect,
      (slot) => new SVGRect(INTERNAL_TOKEN, slot),
    ),
  );

export const svgAnimatedPreserveAspectRatio = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedPreserveAspectRatio =>
  animatedFromPair(animatedAspectRatios, host, attribute, SVGAnimatedPreserveAspectRatio, (h, a) =>
    pairFor(
      h,
      a,
      parsePreserveAspectRatioText,
      aspectRatioInitial,
      serializePreserveAspectRatio,
      (slot) => new SVGPreserveAspectRatio(INTERNAL_TOKEN, slot),
    ),
  );

export const svgAnimatedLengthList = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedLengthList =>
  animatedFromPair(animatedLengthLists, host, attribute, SVGAnimatedLengthList, (h, a) =>
    listPairFor(h, a, parseLengthList, serializeLengthList, (slot, rawAttr) =>
      makeObjectList(SVGLengthList, slot, rawAttr, {
        ctor: SVGLength,
        slots: lengthSlots,
        value: (item) => ({ value: item.valueInSpecifiedUnits, unit: item.unitType }),
      }),
    ),
  );

export const svgAnimatedNumberList = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedNumberList =>
  animatedFromPair(animatedNumberLists, host, attribute, SVGAnimatedNumberList, (h, a) =>
    listPairFor(h, a, parseNumberList, serializeNumberList, (slot, rawAttr) =>
      makeObjectList(SVGNumberList, slot, rawAttr, {
        ctor: SVGNumber,
        slots: numberSlots,
        value: (item) => item.value,
      }),
    ),
  );

export const svgAnimatedTransformList = (
  host: SvgAttributeHost,
  attribute: string,
): SVGAnimatedTransformList =>
  animatedFromPair(animatedTransformLists, host, attribute, SVGAnimatedTransformList, (h, a) =>
    listPairFor(h, a, parseTransformList, serializeTransformList, (slot, rawAttr) =>
      makeObjectList(SVGTransformList, slot, rawAttr, {
        ctor: SVGTransform,
        slots: transformSlots,
        value: (item) => slotOf(transformSlots, item).read(),
      }),
    ),
  );

// `points` and `animatedPoints` are two SVGPointLists, not an animated wrapper,
// so the read-only one needs its own cache to stay a distinct object.
export const svgPointList = (
  host: SvgAttributeHost,
  attribute: string,
  readOnly = false,
): SVGPointList =>
  cached(readOnly ? animatedPointLists : pointLists, host, attribute, () =>
    makeObjectList(
      SVGPointList,
      attributeSlot(host, attribute, parsePointList, serializePointList, readOnly),
      () => host.getAttribute(attribute),
      {
        ctor: SVGPoint,
        slots: pointSlots,
        value: (item) => ({ x: item.x, y: item.y }),
      },
    ),
  );

export const svgStringList = (host: SvgAttributeHost, attribute: string): SVGStringList =>
  cached(stringLists, host, attribute, () => {
    const state = listState({
      slot: attributeSlot(host, attribute, parseStringList, serializeStringList, false),
      rawAttr: () => host.getAttribute(attribute),
      objectItems: false,
      makeItem: (item) => item.read(),
      slotForItem: () => null,
      toValue: (item) => String(item),
    });
    return proxiedList(new SVGStringList(INTERNAL_TOKEN, state), state);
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
