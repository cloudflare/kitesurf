// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the Geometry Interfaces module: DOMPoint, DOMQuad, DOMMatrix, and
// the CSS transform lists their constructors accept.

import { DOMRect } from "./element/rect.js";
import type * as Idl from "./idl/types.generated.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

function unrestrictedDouble(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("Cannot convert value to a number");
  }
  return Number(value);
}

function domException(message: string, name: string): Error {
  const Ctor = (globalThis as { DOMException?: new (message: string, name: string) => Error })
    .DOMException;
  return typeof Ctor === "function"
    ? new Ctor(message, name)
    : Object.assign(new Error(message), { name });
}

/** Narrows a WebIDL dictionary argument, which may be absent or `null`. */
function initSource(other: unknown): object | null {
  if (other === undefined || other === null) return null;
  if (typeof other !== "object" && typeof other !== "function") {
    throw new TypeError("Dictionary value must be an object");
  }
  return other;
}

function initValue(source: object | null, name: string): unknown {
  return source === null ? undefined : Reflect.get(source, name);
}

/** An absent dictionary member takes the default; a present `null` converts to 0. */
function initNumber(source: object | null, name: string, fallback: number): number {
  const value = initValue(source, name);
  return value === undefined ? fallback : unrestrictedDouble(value);
}

// --- DOMPoint ---------------------------------------------------------------

interface PointState {
  x: number;
  y: number;
  z: number;
  w: number;
}

const pointStates = new WeakMap<object, PointState>();

function pointState(point: object): PointState {
  const state = pointStates.get(point);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function pointStateFromInit(other: unknown): PointState {
  const source = initSource(other);
  return {
    x: initNumber(source, "x", 0),
    y: initNumber(source, "y", 0),
    z: initNumber(source, "z", 0),
    w: initNumber(source, "w", 1),
  };
}

export class DOMPointReadOnly implements Idl.DOMPointReadOnly {
  constructor(x: number = 0, y: number = 0, z: number = 0, w: number = 1) {
    pointStates.set(this, {
      x: unrestrictedDouble(x),
      y: unrestrictedDouble(y),
      z: unrestrictedDouble(z),
      w: unrestrictedDouble(w),
    });
  }

  static fromPoint(other?: Idl.DOMPointInit | null): DOMPointReadOnly {
    const init = pointStateFromInit(other);
    return new DOMPointReadOnly(init.x, init.y, init.z, init.w);
  }

  get x(): number {
    return pointState(this).x;
  }
  get y(): number {
    return pointState(this).y;
  }
  get z(): number {
    return pointState(this).z;
  }
  get w(): number {
    return pointState(this).w;
  }

  matrixTransform(matrix?: Idl.DOMMatrixInit | null): DOMPoint {
    const result = transformPointValues(matrixStateFromInit(matrix), pointState(this));
    return new DOMPoint(result.x, result.y, result.z, result.w);
  }

  toJSON(): { x: number; y: number; z: number; w: number } {
    const point = pointState(this);
    return { x: point.x, y: point.y, z: point.z, w: point.w };
  }
}

export class DOMPoint extends DOMPointReadOnly implements Idl.DOMPoint {
  static override fromPoint(other?: Idl.DOMPointInit | null): DOMPoint {
    const init = pointStateFromInit(other);
    return new DOMPoint(init.x, init.y, init.z, init.w);
  }

  override get x(): number {
    return pointState(this).x;
  }
  override set x(value: number) {
    pointState(this).x = unrestrictedDouble(value);
  }
  override get y(): number {
    return pointState(this).y;
  }
  override set y(value: number) {
    pointState(this).y = unrestrictedDouble(value);
  }
  override get z(): number {
    return pointState(this).z;
  }
  override set z(value: number) {
    pointState(this).z = unrestrictedDouble(value);
  }
  override get w(): number {
    return pointState(this).w;
  }
  override set w(value: number) {
    pointState(this).w = unrestrictedDouble(value);
  }
}

// --- DOMQuad ----------------------------------------------------------------

interface QuadState {
  p1: DOMPoint;
  p2: DOMPoint;
  p3: DOMPoint;
  p4: DOMPoint;
}

const quadStates = new WeakMap<object, QuadState>();

function quadState(quad: object): QuadState {
  const state = quadStates.get(quad);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function pointInitValue(source: object | null, name: string): Idl.DOMPointInit | undefined {
  const value = initValue(source, name);
  if (value === undefined || value === null) return undefined;
  if (typeof value !== "object" && typeof value !== "function") {
    throw new TypeError(`${name} must be a DOMPointInit`);
  }
  return value as Idl.DOMPointInit;
}

export class DOMQuad implements Idl.DOMQuad {
  constructor(
    p1?: Idl.DOMPointInit,
    p2?: Idl.DOMPointInit,
    p3?: Idl.DOMPointInit,
    p4?: Idl.DOMPointInit,
  ) {
    quadStates.set(this, {
      p1: DOMPoint.fromPoint(p1),
      p2: DOMPoint.fromPoint(p2),
      p3: DOMPoint.fromPoint(p3),
      p4: DOMPoint.fromPoint(p4),
    });
  }

  static fromRect(other?: Idl.DOMRectInit | null): DOMQuad {
    const source = initSource(other);
    const x = initNumber(source, "x", 0);
    const y = initNumber(source, "y", 0);
    const width = initNumber(source, "width", 0);
    const height = initNumber(source, "height", 0);
    return new DOMQuad(
      { x, y, z: 0, w: 1 },
      { x: x + width, y, z: 0, w: 1 },
      { x: x + width, y: y + height, z: 0, w: 1 },
      { x, y: y + height, z: 0, w: 1 },
    );
  }

  static fromQuad(other?: Idl.DOMQuadInit | null): DOMQuad {
    const source = initSource(other);
    return new DOMQuad(
      pointInitValue(source, "p1"),
      pointInitValue(source, "p2"),
      pointInitValue(source, "p3"),
      pointInitValue(source, "p4"),
    );
  }

  get p1(): DOMPoint {
    return quadState(this).p1;
  }
  get p2(): DOMPoint {
    return quadState(this).p2;
  }
  get p3(): DOMPoint {
    return quadState(this).p3;
  }
  get p4(): DOMPoint {
    return quadState(this).p4;
  }

  getBounds(): DOMRect {
    const { p1, p2, p3, p4 } = quadState(this);
    const left = Math.min(p1.x, p2.x, p3.x, p4.x);
    const right = Math.max(p1.x, p2.x, p3.x, p4.x);
    const top = Math.min(p1.y, p2.y, p3.y, p4.y);
    const bottom = Math.max(p1.y, p2.y, p3.y, p4.y);
    return new DOMRect(left, top, right - left, bottom - top);
  }

  toJSON(): {
    p1: { x: number; y: number; z: number; w: number };
    p2: { x: number; y: number; z: number; w: number };
    p3: { x: number; y: number; z: number; w: number };
    p4: { x: number; y: number; z: number; w: number };
  } {
    const { p1, p2, p3, p4 } = quadState(this);
    return { p1: p1.toJSON(), p2: p2.toJSON(), p3: p3.toJSON(), p4: p4.toJSON() };
  }
}

// --- DOMMatrix storage and math ---------------------------------------------

interface MatrixState {
  // Column-major: [m11, m12, m13, m14, m21, ... m44].
  values: Float64Array;
  is2D: boolean;
}

const matrixStates = new WeakMap<object, MatrixState>();

function matrixState(matrix: object): MatrixState {
  const state = matrixStates.get(matrix);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function identityValues(): Float64Array {
  const values = new Float64Array(16);
  values[0] = 1;
  values[5] = 1;
  values[10] = 1;
  values[15] = 1;
  return values;
}

function cloneState(state: MatrixState): MatrixState {
  return { values: new Float64Array(state.values), is2D: state.is2D };
}

function adoptState(target: MatrixState, source: MatrixState): void {
  target.values = source.values;
  target.is2D = source.is2D;
}

// Matrix storage always holds 16 elements, so a read inside it is never absent; an absent
// slot reads as 0, the identity value for the off-diagonal entries.
function at(values: ArrayLike<number>, index: number): number {
  return values[index] ?? 0;
}

function stateFromValues(values: ArrayLike<number>, is2D: boolean): MatrixState {
  const copy = identityValues();
  const count = Math.min(values.length, 16);
  for (let index = 0; index < count; index++) copy[index] = unrestrictedDouble(values[index]);
  return { values: copy, is2D };
}

function multiplyStates(left: MatrixState, right: MatrixState): MatrixState {
  const a = left.values;
  const b = right.values;
  if (left.is2D && right.is2D) {
    const values = identityValues();
    values[0] = at(a, 0) * at(b, 0) + at(a, 4) * at(b, 1);
    values[1] = at(a, 1) * at(b, 0) + at(a, 5) * at(b, 1);
    values[4] = at(a, 0) * at(b, 4) + at(a, 4) * at(b, 5);
    values[5] = at(a, 1) * at(b, 4) + at(a, 5) * at(b, 5);
    values[12] = at(a, 0) * at(b, 12) + at(a, 4) * at(b, 13) + at(a, 12);
    values[13] = at(a, 1) * at(b, 12) + at(a, 5) * at(b, 13) + at(a, 13);
    return { values, is2D: true };
  }
  const values = new Float64Array(16);
  for (let column = 0; column < 4; column++) {
    for (let row = 0; row < 4; row++) {
      let sum = 0;
      for (let k = 0; k < 4; k++) sum += at(a, k * 4 + row) * at(b, column * 4 + k);
      values[column * 4 + row] = sum;
    }
  }
  return { values, is2D: false };
}

function cofactor4x4(values: Float64Array, row: number, column: number): number {
  const minor: number[] = [];
  for (let r = 0; r < 4; r++) {
    if (r === row) continue;
    for (let c = 0; c < 4; c++) {
      if (c === column) continue;
      minor.push(at(values, c * 4 + r));
    }
  }
  const determinant =
    at(minor, 0) * (at(minor, 4) * at(minor, 8) - at(minor, 5) * at(minor, 7)) -
    at(minor, 1) * (at(minor, 3) * at(minor, 8) - at(minor, 5) * at(minor, 6)) +
    at(minor, 2) * (at(minor, 3) * at(minor, 7) - at(minor, 4) * at(minor, 6));
  return (row + column) % 2 === 0 ? determinant : -determinant;
}

function nonFiniteState(): MatrixState {
  const values = new Float64Array(16);
  values.fill(Number.NaN);
  return { values, is2D: false };
}

function invertedState(state: MatrixState): MatrixState {
  const v = state.values;
  if (state.is2D) {
    const a = at(v, 0);
    const b = at(v, 1);
    const c = at(v, 4);
    const d = at(v, 5);
    const e = at(v, 12);
    const f = at(v, 13);
    const determinant = a * d - b * c;
    if (determinant === 0 || !Number.isFinite(determinant)) return nonFiniteState();
    const values = identityValues();
    values[0] = d / determinant;
    values[1] = -b / determinant;
    values[4] = -c / determinant;
    values[5] = a / determinant;
    values[12] = (c * f - d * e) / determinant;
    values[13] = (b * e - a * f) / determinant;
    return { values, is2D: true };
  }
  let determinant = 0;
  for (let column = 0; column < 4; column++) {
    determinant += at(v, column * 4) * cofactor4x4(v, 0, column);
  }
  if (determinant === 0 || !Number.isFinite(determinant)) return nonFiniteState();
  const values = new Float64Array(16);
  for (let row = 0; row < 4; row++) {
    for (let column = 0; column < 4; column++) {
      values[column * 4 + row] = cofactor4x4(v, column, row) / determinant;
    }
  }
  return { values, is2D: false };
}

function transformPointValues(matrix: MatrixState, point: PointState): PointState {
  const v = matrix.values;
  const { x, y, z, w } = point;
  if (matrix.is2D && z === 0 && w === 1) {
    return { x: x * at(v, 0) + y * at(v, 4) + at(v, 12), y: x * at(v, 1) + y * at(v, 5) + at(v, 13), z: 0, w: 1 };
  }
  return {
    x: x * at(v, 0) + y * at(v, 4) + z * at(v, 8) + w * at(v, 12),
    y: x * at(v, 1) + y * at(v, 5) + z * at(v, 9) + w * at(v, 13),
    z: x * at(v, 2) + y * at(v, 6) + z * at(v, 10) + w * at(v, 14),
    w: x * at(v, 3) + y * at(v, 7) + z * at(v, 11) + w * at(v, 15),
  };
}

// --- DOMMatrix dictionary validation ----------------------------------------

const MATRIX_COMPONENT_NAMES = [
  "m11",
  "m12",
  "m13",
  "m14",
  "m21",
  "m22",
  "m23",
  "m24",
  "m31",
  "m32",
  "m33",
  "m34",
  "m41",
  "m42",
  "m43",
  "m44",
] as const;

const MATRIX_ALIASES = [
  ["a", "m11"],
  ["b", "m12"],
  ["c", "m21"],
  ["d", "m22"],
  ["e", "m41"],
  ["f", "m42"],
] as const;

function optionalNumber(source: object, name: string): number | undefined {
  const value = initValue(source, name);
  return value === undefined ? undefined : unrestrictedDouble(value);
}

function sameInitNumber(left: number, right: number): boolean {
  return left === right || (Number.isNaN(left) && Number.isNaN(right));
}

function matrixStateFromInit(other: unknown): MatrixState {
  if (other === undefined || other === null) {
    return { values: identityValues(), is2D: true };
  }
  if (typeof other !== "object" && typeof other !== "function") {
    throw new TypeError("DOMMatrixInit must be an object");
  }
  if (other instanceof DOMMatrixReadOnly) return cloneState(matrixState(other));
  const source: object = other;
  const short = new Map<string, number>();
  const long = new Map<string, number>();
  for (const [shortName] of MATRIX_ALIASES) {
    const value = optionalNumber(source, shortName);
    if (value !== undefined) short.set(shortName, value);
  }
  for (const name of MATRIX_COMPONENT_NAMES) {
    const value = optionalNumber(source, name);
    if (value !== undefined) long.set(name, value);
  }
  for (const [shortName, longName] of MATRIX_ALIASES) {
    const shortValue = short.get(shortName);
    const longValue = long.get(longName);
    if (
      shortValue !== undefined &&
      longValue !== undefined &&
      !sameInitNumber(shortValue, longValue)
    ) {
      throw new TypeError("DOMMatrixInit has conflicting 2D and 4x4 members");
    }
  }
  const component = (shortName: string, longName: string, fallback: number): number =>
    short.get(shortName) ?? long.get(longName) ?? fallback;
  const values = identityValues();
  values[0] = component("a", "m11", 1);
  values[1] = component("b", "m12", 0);
  values[2] = long.get("m13") ?? 0;
  values[3] = long.get("m14") ?? 0;
  values[4] = component("c", "m21", 0);
  values[5] = component("d", "m22", 1);
  values[6] = long.get("m23") ?? 0;
  values[7] = long.get("m24") ?? 0;
  values[8] = long.get("m31") ?? 0;
  values[9] = long.get("m32") ?? 0;
  values[10] = long.get("m33") ?? 1;
  values[11] = long.get("m34") ?? 0;
  values[12] = component("e", "m41", 0);
  values[13] = component("f", "m42", 0);
  values[14] = long.get("m43") ?? 0;
  values[15] = long.get("m44") ?? 1;
  const is3DComponentsIdentity =
    values[2] === 0 &&
    values[3] === 0 &&
    values[6] === 0 &&
    values[7] === 0 &&
    values[8] === 0 &&
    values[9] === 0 &&
    values[10] === 1 &&
    values[11] === 0 &&
    values[14] === 0 &&
    values[15] === 1;
  const initIs2D = initValue(source, "is2D");
  if (initIs2D === true && !is3DComponentsIdentity) {
    throw new TypeError("DOMMatrixInit cannot have is2D=true with 3D components");
  }
  const is2D = initIs2D !== undefined ? Boolean(initIs2D) : is3DComponentsIdentity;
  return { values, is2D };
}

// --- CSS transform list parsing ---------------------------------------------

const LENGTH_FACTORS: Readonly<Record<string, number>> = {
  px: 1,
  in: 96,
  cm: 96 / 2.54,
  mm: 96 / 25.4,
  q: 96 / 101.6,
  pt: 96 / 72,
  pc: 16,
};

const ANGLE_FACTORS: Readonly<Record<string, number>> = {
  deg: 1,
  rad: 180 / Math.PI,
  grad: 0.9,
  turn: 360,
};

const ASCII_WHITESPACE = " \t\n\f\r";
// Anchored, deterministic patterns: a number followed by an optional unit.
const DIMENSION_PATTERN = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)([A-Za-z%]*)$/u;
const IDENT_PATTERN = /[-_A-Za-z0-9]+/y;

const MAX_TRANSFORM_FUNCTIONS = 1024;

function syntaxError(message: string): Error {
  return domException(message, "SyntaxError");
}

function trimAsciiWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && ASCII_WHITESPACE.includes(value[start] ?? "")) start++;
  while (end > start && ASCII_WHITESPACE.includes(value[end - 1] ?? "")) end--;
  return value.slice(start, end);
}

function stripComments(input: string): string {
  const parts: string[] = [];
  let index = 0;
  while (index < input.length) {
    const start = input.indexOf("/*", index);
    if (start === -1) {
      parts.push(input.slice(index));
      break;
    }
    parts.push(input.slice(index, start));
    const end = input.indexOf("*/", start + 2);
    // An unclosed comment runs to the end of the input, per CSS Syntax.
    if (end === -1) break;
    index = end + 2;
  }
  return parts.join("");
}

interface Dimension {
  value: number;
  unit: string;
}

function parseDimension(token: string): Dimension | null {
  const match = DIMENSION_PATTERN.exec(token);
  if (match === null) return null;
  const value = Number(match[1]);
  if (!Number.isFinite(value)) return null;
  return { value, unit: (match[2] ?? "").toLowerCase() };
}

function unitFactor(table: Readonly<Record<string, number>>, unit: string): number | null {
  return Object.hasOwn(table, unit) ? (table[unit] ?? null) : null;
}

function lengthValue(token: string): number | null {
  const dimension = parseDimension(token);
  if (dimension === null) return null;
  if (dimension.unit === "") return dimension.value === 0 ? 0 : null;
  const factor = unitFactor(LENGTH_FACTORS, dimension.unit);
  return factor === null ? null : dimension.value * factor;
}

function angleValue(token: string): number | null {
  const dimension = parseDimension(token);
  if (dimension === null) return null;
  if (dimension.unit === "") return dimension.value === 0 ? 0 : null;
  const factor = unitFactor(ANGLE_FACTORS, dimension.unit);
  return factor === null ? null : dimension.value * factor;
}

function scaleValue(token: string): number | null {
  const dimension = parseDimension(token);
  if (dimension === null) return null;
  if (dimension.unit === "") return dimension.value;
  return dimension.unit === "%" ? dimension.value / 100 : null;
}

function expectArity(name: string, args: string[], min: number, max: number = min): void {
  if (args.length < min || args.length > max) {
    throw syntaxError(`Invalid ${name}() argument count`);
  }
}

// expectArity() has already checked the argument count, so the leading six entries exist.
type ParsedNumbers = [number, number, number, number, number, number, ...number[]];

function numbers(args: string[], name: string): ParsedNumbers {
  return args.map((arg) => {
    const dimension = parseDimension(arg);
    if (dimension === null || dimension.unit !== "") {
      throw syntaxError(`Invalid number in ${name}()`);
    }
    return dimension.value;
  }) as ParsedNumbers;
}

function lengths(args: string[], name: string): ParsedNumbers {
  return args.map((arg) => {
    const value = lengthValue(arg);
    if (value === null) throw syntaxError(`Invalid length in ${name}()`);
    return value;
   }) as ParsedNumbers;
}

function angles(args: string[], name: string): ParsedNumbers {
  return args.map((arg) => {
    const value = angleValue(arg);
    if (value === null) throw syntaxError(`Invalid angle in ${name}()`);
    return value;
   }) as ParsedNumbers;
}

function scales(args: string[], name: string): ParsedNumbers {
  return args.map((arg) => {
    const value = scaleValue(arg);
    if (value === null) throw syntaxError(`Invalid scale factor in ${name}()`);
    return value;
   }) as ParsedNumbers;
}

function translationState(tx: number, ty: number, tz: number, is2D: boolean): MatrixState {
  const values = identityValues();
  values[12] = tx;
  values[13] = ty;
  values[14] = tz;
  return { values, is2D };
}

function diagonalState(sx: number, sy: number, sz: number, is2D: boolean): MatrixState {
  const values = identityValues();
  values[0] = sx;
  values[5] = sy;
  values[10] = sz;
  return { values, is2D };
}

function rotationZState(degrees: number, is2D: boolean): MatrixState {
  const radians = (degrees * Math.PI) / 180;
  const cos = Math.cos(radians);
  const sin = Math.sin(radians);
  const values = identityValues();
  values[0] = cos;
  values[1] = sin;
  values[4] = -sin;
  values[5] = cos;
  return { values, is2D };
}

function axisAngleValues(nx: number, ny: number, nz: number, radians: number): Float64Array {
  const cos = Math.cos(radians);
  const sin = Math.sin(radians);
  const rest = 1 - cos;
  const values = identityValues();
  values[0] = rest * nx * nx + cos;
  values[1] = rest * nx * ny + sin * nz;
  values[2] = rest * nx * nz - sin * ny;
  values[4] = rest * nx * ny - sin * nz;
  values[5] = rest * ny * ny + cos;
  values[6] = rest * ny * nz + sin * nx;
  values[8] = rest * nx * nz + sin * ny;
  values[9] = rest * ny * nz - sin * nx;
  values[10] = rest * nz * nz + cos;
  return values;
}

function axisAngleState(nx: number, ny: number, nz: number, degrees: number): MatrixState {
  const length = Math.hypot(nx, ny, nz);
  // Every caller is a 3D transform function, so even a zero axis stays 3D.
  if (length === 0) return { values: identityValues(), is2D: false };
  return {
    values: axisAngleValues(nx / length, ny / length, nz / length, (degrees * Math.PI) / 180),
    is2D: false,
  };
}

function skewMatrixState(angleX: number, angleY: number): MatrixState {
  const values = identityValues();
  values[1] = Math.tan((angleY * Math.PI) / 180);
  values[4] = Math.tan((angleX * Math.PI) / 180);
  return { values, is2D: true };
}

function parseTransformFunction(name: string, args: string[]): MatrixState {
  switch (name) {
    case "matrix": {
      expectArity(name, args, 6);
      const [a, b, c, d, e, f] = numbers(args, name);
      return stateFromValues([a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1], true);
    }
    case "matrix3d": {
      expectArity(name, args, 16);
      return { values: Float64Array.from(numbers(args, name)), is2D: false };
    }
    case "translate": {
      expectArity(name, args, 1, 2);
      const [tx, ty = 0] = lengths(args, name);
      return translationState(tx, ty, 0, true);
    }
    case "translatex": {
      expectArity(name, args, 1);
      const [tx] = lengths(args, name);
      return translationState(tx, 0, 0, true);
    }
    case "translatey": {
      expectArity(name, args, 1);
      const [ty] = lengths(args, name);
      return translationState(0, ty, 0, true);
    }
    case "translatez": {
      expectArity(name, args, 1);
      const [tz] = lengths(args, name);
      return translationState(0, 0, tz, false);
    }
    case "translate3d": {
      expectArity(name, args, 3);
      const [tx, ty, tz] = lengths(args, name);
      return translationState(tx, ty, tz, false);
    }
    case "scale": {
      expectArity(name, args, 1, 2);
      const factors = scales(args, name);
      return diagonalState(factors[0], factors.length === 2 ? factors[1] : factors[0], 1, true);
    }
    case "scalex": {
      expectArity(name, args, 1);
      const [sx] = scales(args, name);
      return diagonalState(sx, 1, 1, true);
    }
    case "scaley": {
      expectArity(name, args, 1);
      const [sy] = scales(args, name);
      return diagonalState(1, sy, 1, true);
    }
    case "scalez": {
      expectArity(name, args, 1);
      const [sz] = scales(args, name);
      return diagonalState(1, 1, sz, false);
    }
    case "scale3d": {
      expectArity(name, args, 3);
      const [sx, sy, sz] = scales(args, name);
      return diagonalState(sx, sy, sz, false);
    }
    case "rotate": {
      expectArity(name, args, 1);
      const [angle] = angles(args, name);
      return rotationZState(angle, true);
    }
    case "rotatez": {
      expectArity(name, args, 1);
      const [angle] = angles(args, name);
      return rotationZState(angle, false);
    }
    case "rotatex": {
      expectArity(name, args, 1);
      const [angle] = angles(args, name);
      return axisAngleState(1, 0, 0, angle);
    }
    case "rotatey": {
      expectArity(name, args, 1);
      const [angle] = angles(args, name);
      return axisAngleState(0, 1, 0, angle);
    }
    case "rotate3d": {
      expectArity(name, args, 4);
      const axis = numbers(args.slice(0, 3), name);
      const [angle] = angles(args.slice(3), name);
      return axisAngleState(axis[0], axis[1], axis[2], angle);
    }
    case "skew": {
      expectArity(name, args, 1, 2);
      const rotation = angles(args, name);
      return skewMatrixState(rotation[0], rotation.length === 2 ? rotation[1] : 0);
    }
    case "skewx": {
      expectArity(name, args, 1);
      const [angle] = angles(args, name);
      return skewMatrixState(angle, 0);
    }
    case "skewy": {
      expectArity(name, args, 1);
      const [angle] = angles(args, name);
      return skewMatrixState(0, angle);
    }
    case "perspective": {
      expectArity(name, args, 1);
      if ((args[0] ?? "").toLowerCase() === "none") {
        return { values: identityValues(), is2D: false };
      }
      const [distance] = lengths(args, name);
      if (distance < 0) throw syntaxError("perspective() requires a non-negative length");
      const values = identityValues();
      // CSS Transforms Level 2 clamps perspective(<length>) below 1px to 1px.
      values[11] = -1 / Math.max(distance, 1);
      return { values, is2D: false };
    }
    default:
      throw syntaxError(`Unknown transform function ${name}()`);
  }
}

function parseTransformList(input: string): MatrixState {
  const text = trimAsciiWhitespace(stripComments(input));
  if (text === "" || text.toLowerCase() === "none") {
    return { values: identityValues(), is2D: true };
  }
  let state: MatrixState = { values: identityValues(), is2D: true };
  let index = 0;
  let functions = 0;
  while (index < text.length) {
    while (index < text.length && ASCII_WHITESPACE.includes(text[index] ?? "")) index++;
    if (index >= text.length) break;
    IDENT_PATTERN.lastIndex = index;
    const nameMatch = IDENT_PATTERN.exec(text);
    if (nameMatch === null) throw syntaxError("Expected a transform function");
    index = IDENT_PATTERN.lastIndex;
    if (text[index] !== "(") throw syntaxError(`Expected "(" after ${nameMatch[0]}`);
    const argsStart = index + 1;
    index = argsStart;
    while (index < text.length && text[index] !== ")") {
      if (text[index] === "(") throw syntaxError("Transform functions cannot nest");
      index++;
    }
    if (index >= text.length) throw syntaxError("Unclosed transform function");
    const args = text.slice(argsStart, index).split(",").map(trimAsciiWhitespace);
    index++;
    functions++;
    if (functions > MAX_TRANSFORM_FUNCTIONS) throw syntaxError("Transform list is too long");
    state = multiplyStates(state, parseTransformFunction(nameMatch[0].toLowerCase(), args));
  }
  return state;
}

function sequenceState(init: unknown): MatrixState {
  if (init === null || (typeof init !== "object" && typeof init !== "function")) {
    throw new TypeError("Matrix must be a transform list or a sequence of numbers");
  }
  if (typeof Reflect.get(init, Symbol.iterator) !== "function") {
    throw new TypeError("Matrix must be a transform list or a sequence of numbers");
  }
  const input = Array.from(init as Iterable<unknown>, unrestrictedDouble);
  if (input.length === 6) {
    const [a = 0, b = 0, c = 0, d = 0, e = 0, f = 0] = input;
    return stateFromValues([a, b, 0, 0, c, d, 0, 0, 0, 0, 1, 0, e, f, 0, 1], true);
  }
  if (input.length === 16) return { values: Float64Array.from(input), is2D: false };
  throw new TypeError("Matrix sequence must have 6 or 16 elements");
}

function constructorState(init: unknown): MatrixState {
  if (init === undefined) return { values: identityValues(), is2D: true };
  if (typeof init === "string") return parseTransformList(init);
  return sequenceState(init);
}

// --- DOMMatrix self operations ----------------------------------------------

function translateState(state: MatrixState, tx: number, ty: number, tz: number): void {
  const x = unrestrictedDouble(tx);
  const y = unrestrictedDouble(ty);
  const z = unrestrictedDouble(tz);
  adoptState(state, multiplyStates(state, translationState(x, y, z, z === 0)));
}

function scaleState(
  state: MatrixState,
  scaleX: number,
  scaleY: number | undefined,
  scaleZ: number,
  originX: number,
  originY: number,
  originZ: number,
): void {
  const sx = unrestrictedDouble(scaleX);
  const sy = scaleY === undefined ? sx : unrestrictedDouble(scaleY);
  const sz = unrestrictedDouble(scaleZ);
  const ox = unrestrictedDouble(originX);
  const oy = unrestrictedDouble(originY);
  const oz = unrestrictedDouble(originZ);
  translateState(state, ox, oy, oz);
  adoptState(state, multiplyStates(state, diagonalState(sx, sy, sz, sz === 1)));
  translateState(state, -ox, -oy, -oz);
}

function scale3dState(
  state: MatrixState,
  scale: number,
  originX: number,
  originY: number,
  originZ: number,
): void {
  const factor = unrestrictedDouble(scale);
  const ox = unrestrictedDouble(originX);
  const oy = unrestrictedDouble(originY);
  const oz = unrestrictedDouble(originZ);
  translateState(state, ox, oy, oz);
  adoptState(state, multiplyStates(state, diagonalState(factor, factor, factor, factor === 1)));
  translateState(state, -ox, -oy, -oz);
}

function rotateAxisAngleState(
  state: MatrixState,
  x: number,
  y: number,
  z: number,
  angle: number,
): void {
  const nx0 = unrestrictedDouble(x);
  const ny0 = unrestrictedDouble(y);
  const nz0 = unrestrictedDouble(z);
  const degrees = unrestrictedDouble(angle);
  const length = Math.hypot(nx0, ny0, nz0);
  if (length === 0) return;
  const nx = nx0 / length;
  const ny = ny0 / length;
  const nz = nz0 / length;
  if (nx === 0 && ny === 0) {
    const radians = (degrees * Math.PI) / 180;
    const cos = Math.cos(radians);
    const sin = Math.sin(radians) * (nz > 0 ? 1 : -1);
    const values = identityValues();
    values[0] = cos;
    values[1] = sin;
    values[4] = -sin;
    values[5] = cos;
    adoptState(state, multiplyStates(state, { values, is2D: true }));
    return;
  }
  const values = axisAngleValues(nx, ny, nz, (degrees * Math.PI) / 180);
  adoptState(state, multiplyStates(state, { values, is2D: false }));
}

function rotateState(
  state: MatrixState,
  rotX: number,
  rotY: number | undefined,
  rotZ: number | undefined,
): void {
  let rx: number;
  let ry: number;
  let rz: number;
  if (rotY === undefined && rotZ === undefined) {
    rx = 0;
    ry = 0;
    rz = unrestrictedDouble(rotX);
  } else {
    rx = unrestrictedDouble(rotX);
    ry = rotY === undefined ? 0 : unrestrictedDouble(rotY);
    rz = rotZ === undefined ? 0 : unrestrictedDouble(rotZ);
  }
  if (rz !== 0) rotateAxisAngleState(state, 0, 0, 1, rz);
  if (ry !== 0) rotateAxisAngleState(state, 0, 1, 0, ry);
  if (rx !== 0) rotateAxisAngleState(state, 1, 0, 0, rx);
}

function rotateFromVectorState(state: MatrixState, x: number, y: number): void {
  const nx = unrestrictedDouble(x);
  const ny = unrestrictedDouble(y);
  if (nx === 0 && ny === 0) return;
  rotateAxisAngleState(state, 0, 0, 1, (Math.atan2(ny, nx) * 180) / Math.PI);
}

function skewState(state: MatrixState, angleX: number, angleY: number): void {
  adoptState(state, multiplyStates(state, skewMatrixState(angleX, angleY)));
}

// --- DOMMatrix construction helpers -----------------------------------------

function matrixFromState(state: MatrixState): DOMMatrix {
  const matrix = new DOMMatrix();
  adoptState(matrixState(matrix), state);
  return matrix;
}

function matrixReadOnlyFromState(state: MatrixState): DOMMatrixReadOnly {
  const matrix = new DOMMatrixReadOnly();
  adoptState(matrixState(matrix), state);
  return matrix;
}

function mapState(state: MatrixState, apply: (target: MatrixState) => void): DOMMatrix {
  const copy = cloneState(state);
  apply(copy);
  return matrixFromState(copy);
}

function typedArrayState(array: Float32Array | Float64Array): MatrixState {
  if (array.length !== 6 && array.length !== 16) {
    throw new TypeError("Matrix must have 6 or 16 values");
  }
  return sequenceState(array);
}

function float32MatrixState(array: unknown): MatrixState {
  if (!(array instanceof Float32Array)) throw new TypeError("Expected a Float32Array");
  return typedArrayState(array);
}

function float64MatrixState(array: unknown): MatrixState {
  if (!(array instanceof Float64Array)) throw new TypeError("Expected a Float64Array");
  return typedArrayState(array);
}

/** Writes one component; a 3D component with a non-identity value drops `is2D`. */
function setComponent(
  matrix: object,
  index: number,
  value: number,
  twoDimensionalValue?: number,
): void {
  const state = matrixState(matrix);
  const number = unrestrictedDouble(value);
  state.values[index] = number;
  if (twoDimensionalValue !== undefined && number !== twoDimensionalValue) state.is2D = false;
}

export class DOMMatrixReadOnly implements Idl.DOMMatrixReadOnly {
  constructor(init?: unknown) {
    matrixStates.set(this, constructorState(init));
  }

  static fromMatrix(other?: Idl.DOMMatrixInit | null): DOMMatrixReadOnly {
    return matrixReadOnlyFromState(matrixStateFromInit(other));
  }

  static fromFloat32Array(array: Float32Array): DOMMatrixReadOnly {
    return matrixReadOnlyFromState(float32MatrixState(array));
  }

  static fromFloat64Array(array: Float64Array): DOMMatrixReadOnly {
    return matrixReadOnlyFromState(float64MatrixState(array));
  }

  get a(): number {
    return at(matrixState(this).values, 0);
  }
  get b(): number {
    return at(matrixState(this).values, 1);
  }
  get c(): number {
    return at(matrixState(this).values, 4);
  }
  get d(): number {
    return at(matrixState(this).values, 5);
  }
  get e(): number {
    return at(matrixState(this).values, 12);
  }
  get f(): number {
    return at(matrixState(this).values, 13);
  }
  get m11(): number {
    return at(matrixState(this).values, 0);
  }
  get m12(): number {
    return at(matrixState(this).values, 1);
  }
  get m13(): number {
    return at(matrixState(this).values, 2);
  }
  get m14(): number {
    return at(matrixState(this).values, 3);
  }
  get m21(): number {
    return at(matrixState(this).values, 4);
  }
  get m22(): number {
    return at(matrixState(this).values, 5);
  }
  get m23(): number {
    return at(matrixState(this).values, 6);
  }
  get m24(): number {
    return at(matrixState(this).values, 7);
  }
  get m31(): number {
    return at(matrixState(this).values, 8);
  }
  get m32(): number {
    return at(matrixState(this).values, 9);
  }
  get m33(): number {
    return at(matrixState(this).values, 10);
  }
  get m34(): number {
    return at(matrixState(this).values, 11);
  }
  get m41(): number {
    return at(matrixState(this).values, 12);
  }
  get m42(): number {
    return at(matrixState(this).values, 13);
  }
  get m43(): number {
    return at(matrixState(this).values, 14);
  }
  get m44(): number {
    return at(matrixState(this).values, 15);
  }
  get is2D(): boolean {
    return matrixState(this).is2D;
  }
  get isIdentity(): boolean {
    const v = matrixState(this).values;
    return (
      v[0] === 1 &&
      v[5] === 1 &&
      v[10] === 1 &&
      v[15] === 1 &&
      v[1] === 0 &&
      v[2] === 0 &&
      v[3] === 0 &&
      v[4] === 0 &&
      v[6] === 0 &&
      v[7] === 0 &&
      v[8] === 0 &&
      v[9] === 0 &&
      v[11] === 0 &&
      v[12] === 0 &&
      v[13] === 0 &&
      v[14] === 0
    );
  }

  translate(tx: number = 0, ty: number = 0, tz: number = 0): DOMMatrix {
    return mapState(matrixState(this), (state) => translateState(state, tx, ty, tz));
  }

  scale(
    scaleX: number = 1,
    scaleY?: number,
    scaleZ: number = 1,
    originX: number = 0,
    originY: number = 0,
    originZ: number = 0,
  ): DOMMatrix {
    return mapState(matrixState(this), (state) =>
      scaleState(state, scaleX, scaleY, scaleZ, originX, originY, originZ),
    );
  }

  scaleNonUniform(scaleX: number = 1, scaleY: number = 1): DOMMatrix {
    return mapState(matrixState(this), (state) => scaleState(state, scaleX, scaleY, 1, 0, 0, 0));
  }

  scale3d(
    scale: number = 1,
    originX: number = 0,
    originY: number = 0,
    originZ: number = 0,
  ): DOMMatrix {
    return mapState(matrixState(this), (state) =>
      scale3dState(state, scale, originX, originY, originZ),
    );
  }

  rotate(rotX: number = 0, rotY?: number, rotZ?: number): DOMMatrix {
    return mapState(matrixState(this), (state) => rotateState(state, rotX, rotY, rotZ));
  }

  rotateFromVector(x: number = 0, y: number = 0): DOMMatrix {
    return mapState(matrixState(this), (state) => rotateFromVectorState(state, x, y));
  }

  rotateAxisAngle(x: number = 0, y: number = 0, z: number = 0, angle: number = 0): DOMMatrix {
    return mapState(matrixState(this), (state) => rotateAxisAngleState(state, x, y, z, angle));
  }

  skewX(sx: number = 0): DOMMatrix {
    return mapState(matrixState(this), (state) => skewState(state, sx, 0));
  }

  skewY(sy: number = 0): DOMMatrix {
    return mapState(matrixState(this), (state) => skewState(state, 0, sy));
  }

  multiply(other?: Idl.DOMMatrixInit | null): DOMMatrix {
    return matrixFromState(multiplyStates(matrixState(this), matrixStateFromInit(other)));
  }

  flipX(): DOMMatrix {
    return mapState(matrixState(this), (state) =>
      adoptState(state, multiplyStates(state, diagonalState(-1, 1, 1, true))),
    );
  }

  flipY(): DOMMatrix {
    return mapState(matrixState(this), (state) =>
      adoptState(state, multiplyStates(state, diagonalState(1, -1, 1, true))),
    );
  }

  inverse(): DOMMatrix {
    return matrixFromState(invertedState(matrixState(this)));
  }

  transformPoint(point?: Idl.DOMPointInit | null): DOMPoint {
    const result = transformPointValues(matrixState(this), pointStateFromInit(point));
    return new DOMPoint(result.x, result.y, result.z, result.w);
  }

  toFloat32Array(): Float32Array {
    return new Float32Array(matrixState(this).values);
  }

  toFloat64Array(): Float64Array {
    return new Float64Array(matrixState(this).values);
  }

  toString(): string {
    const state = matrixState(this);
    const v = state.values;
    const values = state.is2D ? [v[0], v[1], v[4], v[5], v[12], v[13]] : Array.from(v);
    if (!values.every((value) => Number.isFinite(value))) {
      throw domException("DOMMatrix contains non-finite values", "InvalidStateError");
    }
    const serialized = values.map((value) => String(value === 0 ? 0 : value)).join(", ");
    return `${state.is2D ? "matrix" : "matrix3d"}(${serialized})`;
  }

  toJSON(): Record<string, number | boolean> {
    const v = matrixState(this).values;
    return {
      a: at(v, 0),
      b: at(v, 1),
      c: at(v, 4),
      d: at(v, 5),
      e: at(v, 12),
      f: at(v, 13),
      m11: at(v, 0),
      m12: at(v, 1),
      m13: at(v, 2),
      m14: at(v, 3),
      m21: at(v, 4),
      m22: at(v, 5),
      m23: at(v, 6),
      m24: at(v, 7),
      m31: at(v, 8),
      m32: at(v, 9),
      m33: at(v, 10),
      m34: at(v, 11),
      m41: at(v, 12),
      m42: at(v, 13),
      m43: at(v, 14),
      m44: at(v, 15),
      is2D: this.is2D,
      isIdentity: this.isIdentity,
    };
  }
}

export class DOMMatrix extends DOMMatrixReadOnly implements Idl.DOMMatrix {
  override get a(): number {
    return at(matrixState(this).values, 0);
  }
  override set a(value: number) {
    setComponent(this, 0, value);
  }
  override get b(): number {
    return at(matrixState(this).values, 1);
  }
  override set b(value: number) {
    setComponent(this, 1, value);
  }
  override get c(): number {
    return at(matrixState(this).values, 4);
  }
  override set c(value: number) {
    setComponent(this, 4, value);
  }
  override get d(): number {
    return at(matrixState(this).values, 5);
  }
  override set d(value: number) {
    setComponent(this, 5, value);
  }
  override get e(): number {
    return at(matrixState(this).values, 12);
  }
  override set e(value: number) {
    setComponent(this, 12, value);
  }
  override get f(): number {
    return at(matrixState(this).values, 13);
  }
  override set f(value: number) {
    setComponent(this, 13, value);
  }
  override get m11(): number {
    return at(matrixState(this).values, 0);
  }
  override set m11(value: number) {
    setComponent(this, 0, value);
  }
  override get m12(): number {
    return at(matrixState(this).values, 1);
  }
  override set m12(value: number) {
    setComponent(this, 1, value);
  }
  override get m13(): number {
    return at(matrixState(this).values, 2);
  }
  override set m13(value: number) {
    setComponent(this, 2, value, 0);
  }
  override get m14(): number {
    return at(matrixState(this).values, 3);
  }
  override set m14(value: number) {
    setComponent(this, 3, value, 0);
  }
  override get m21(): number {
    return at(matrixState(this).values, 4);
  }
  override set m21(value: number) {
    setComponent(this, 4, value);
  }
  override get m22(): number {
    return at(matrixState(this).values, 5);
  }
  override set m22(value: number) {
    setComponent(this, 5, value);
  }
  override get m23(): number {
    return at(matrixState(this).values, 6);
  }
  override set m23(value: number) {
    setComponent(this, 6, value, 0);
  }
  override get m24(): number {
    return at(matrixState(this).values, 7);
  }
  override set m24(value: number) {
    setComponent(this, 7, value, 0);
  }
  override get m31(): number {
    return at(matrixState(this).values, 8);
  }
  override set m31(value: number) {
    setComponent(this, 8, value, 0);
  }
  override get m32(): number {
    return at(matrixState(this).values, 9);
  }
  override set m32(value: number) {
    setComponent(this, 9, value, 0);
  }
  override get m33(): number {
    return at(matrixState(this).values, 10);
  }
  override set m33(value: number) {
    setComponent(this, 10, value, 1);
  }
  override get m34(): number {
    return at(matrixState(this).values, 11);
  }
  override set m34(value: number) {
    setComponent(this, 11, value, 0);
  }
  override get m41(): number {
    return at(matrixState(this).values, 12);
  }
  override set m41(value: number) {
    setComponent(this, 12, value);
  }
  override get m42(): number {
    return at(matrixState(this).values, 13);
  }
  override set m42(value: number) {
    setComponent(this, 13, value);
  }
  override get m43(): number {
    return at(matrixState(this).values, 14);
  }
  override set m43(value: number) {
    setComponent(this, 14, value, 0);
  }
  override get m44(): number {
    return at(matrixState(this).values, 15);
  }
  override set m44(value: number) {
    setComponent(this, 15, value, 1);
  }

  static override fromMatrix(other?: Idl.DOMMatrixInit | null): DOMMatrix {
    return matrixFromState(matrixStateFromInit(other));
  }

  static override fromFloat32Array(array: Float32Array): DOMMatrix {
    return matrixFromState(float32MatrixState(array));
  }

  static override fromFloat64Array(array: Float64Array): DOMMatrix {
    return matrixFromState(float64MatrixState(array));
  }

  multiplySelf(other?: Idl.DOMMatrixInit | null): this {
    const state = matrixState(this);
    adoptState(state, multiplyStates(state, matrixStateFromInit(other)));
    return this;
  }

  preMultiplySelf(other?: Idl.DOMMatrixInit | null): this {
    const state = matrixState(this);
    adoptState(state, multiplyStates(matrixStateFromInit(other), state));
    return this;
  }

  translateSelf(tx: number = 0, ty: number = 0, tz: number = 0): this {
    translateState(matrixState(this), tx, ty, tz);
    return this;
  }

  scaleSelf(
    scaleX: number = 1,
    scaleY?: number,
    scaleZ: number = 1,
    originX: number = 0,
    originY: number = 0,
    originZ: number = 0,
  ): this {
    scaleState(matrixState(this), scaleX, scaleY, scaleZ, originX, originY, originZ);
    return this;
  }

  scale3dSelf(
    scale: number = 1,
    originX: number = 0,
    originY: number = 0,
    originZ: number = 0,
  ): this {
    scale3dState(matrixState(this), scale, originX, originY, originZ);
    return this;
  }

  rotateSelf(rotX: number = 0, rotY?: number, rotZ?: number): this {
    rotateState(matrixState(this), rotX, rotY, rotZ);
    return this;
  }

  rotateFromVectorSelf(x: number = 0, y: number = 0): this {
    rotateFromVectorState(matrixState(this), x, y);
    return this;
  }

  rotateAxisAngleSelf(x: number = 0, y: number = 0, z: number = 0, angle: number = 0): this {
    rotateAxisAngleState(matrixState(this), x, y, z, angle);
    return this;
  }

  skewXSelf(sx: number = 0): this {
    skewState(matrixState(this), sx, 0);
    return this;
  }

  skewYSelf(sy: number = 0): this {
    skewState(matrixState(this), 0, sy);
    return this;
  }

  invertSelf(): this {
    const state = matrixState(this);
    adoptState(state, invertedState(state));
    return this;
  }

  setMatrixValue(transformList: string): this {
    if (arguments.length < 1) throw new TypeError("setMatrixValue requires 1 argument");
    adoptState(matrixState(this), parseTransformList(String(transformList)));
    return this;
  }
}

// --- Parent wiring helpers --------------------------------------------------

/** Clones a DOMMatrixReadOnly, preserving its values and `is2D` flag. */
export function cloneDOMMatrix(matrix: DOMMatrixReadOnly): DOMMatrix {
  return matrixFromState(cloneState(matrixState(matrix)));
}

/** Finalizes all five geometry interfaces against WEBIDL_RUNTIME. */
export function finalizeGeometryInterfaces(): void {
  finalizeInterface(
    DOMPointReadOnly,
    idlInterfaceMeta("DOMPointReadOnly", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(
    DOMPoint,
    idlInterfaceMeta("DOMPoint", { parent: DOMPointReadOnly, brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(DOMQuad, idlInterfaceMeta("DOMQuad", { brandOps: true, brandAttrs: true }));
  finalizeInterface(
    DOMMatrixReadOnly,
    idlInterfaceMeta("DOMMatrixReadOnly", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(
    DOMMatrix,
    idlInterfaceMeta("DOMMatrix", {
      parent: DOMMatrixReadOnly,
      brandOps: true,
      brandAttrs: true,
    }),
  );
}
