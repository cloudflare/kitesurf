// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pure Canvas 2D helpers: WebIDL validation for roundRect, ImageData,
// putImageData and drawImage, plus path hit-testing without a wasm surface.

// Nothing here imports canvas2d.ts: the context module calls into this file, so
// the dependency stays one-way and the helpers stay unit-testable on their own.

import type * as Idl from "./idl/types.generated.js";

// ---- WebIDL numeric conversions ------------------------------------------

// `unrestricted double`: BigInt and Symbol are TypeErrors; everything else is
// ToNumber, and the caller decides whether NaN/Infinity is ignored.
function unrestrictedDouble(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("expected a number");
  }
  return Number(value);
}

const INT32_MIN = -2147483648;
const INT32_MAX = 2147483647;

// WebIDL `[EnforceRange] long`: non-finite values, BigInt/Symbol, and values outside
// [-2^31, 2^31 - 1] throw TypeError instead of wrapping modulo 2^32.
function checkedLong(value: unknown, name: string): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError(`${name} must be a number`);
  }
  const n = Number(value);
  if (!Number.isFinite(n)) throw new TypeError(`${name} must be finite`);
  const truncated = Math.trunc(n);
  if (truncated < INT32_MIN || truncated > INT32_MAX) {
    throw new TypeError(`${name} is outside the valid [EnforceRange] long range`);
  }
  return truncated === 0 ? 0 : truncated;
}

// WebIDL `unsigned long`: plain ToUint32, so `'width'` is 0 and 2**31 stays
// 2**31; only BigInt and Symbol throw.
function toUint32(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("expected a number");
  }
  return Number(value) >>> 0;
}

const SharedArrayBufferCtor: typeof SharedArrayBuffer | undefined =
  typeof SharedArrayBuffer === "function" ? SharedArrayBuffer : undefined;

function isSharedBuffer(value: unknown): boolean {
  return SharedArrayBufferCtor !== undefined && value instanceof SharedArrayBufferCtor;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function allFinite(values: readonly number[]): boolean {
  for (let i = 0; i < values.length; i++) {
    if (!Number.isFinite(values[i])) return false;
  }
  return true;
}

// ---- roundRect radii ------------------------------------------------------

// WebIDL consumes the sequence before the algorithm body runs, so a hostile
// iterator cannot run for longer than this before the RangeError.
const MAX_SEQUENCE = 1024;

function convertRadius(value: unknown): { x: number; y: number } {
  // WebIDL `(unrestricted double or DOMPointInit)`: null and undefined are the
  // default DOMPointInit, whose members both default to 0.
  if (value === undefined || value === null) return { x: 0, y: 0 };
  if (typeof value === "object" || typeof value === "function") {
    const rawX = Reflect.get(value, "x");
    const rawY = Reflect.get(value, "y");
    return {
      x: rawX === undefined ? 0 : unrestrictedDouble(rawX),
      y: rawY === undefined ? 0 : unrestrictedDouble(rawY),
    };
  }
  const n = unrestrictedDouble(value);
  return { x: n, y: n };
}

function convertRadiiList(radii: unknown): { x: number; y: number }[] {
  if (radii === undefined) return [convertRadius(0)];
  if (radii === null) return [convertRadius(null)];
  if (typeof radii !== "object" && typeof radii !== "function") {
    return [convertRadius(radii)];
  }
  const iterator: unknown = Reflect.get(radii, Symbol.iterator);
  if (typeof iterator !== "function") return [convertRadius(radii)];
  const source = Reflect.apply(iterator, radii, []) as unknown;
  if (!isRecord(source)) throw new TypeError("roundRect: radii is not iterable");
  const next = Reflect.get(source, "next");
  if (typeof next !== "function") throw new TypeError("roundRect: radii is not iterable");
  const raw: unknown[] = [];
  for (;;) {
    if (raw.length > MAX_SEQUENCE) {
      throw new RangeError("roundRect: 1 to 4 radii required");
    }
    const step: unknown = Reflect.apply(next, source, []);
    if (!isRecord(step)) throw new TypeError("roundRect: radii iterator returned a non-object");
    if (Reflect.get(step, "done") === true) break;
    raw.push(Reflect.get(step, "value"));
  }
  return raw.map(convertRadius);
}

/**
 * Converts `roundRect(x, y, w, h, radii)` per the WHATWG algorithm into the
 * twelve numbers to emit, or `null` when an argument is non-finite.
 */
export function parseRoundRectRadii(
  x: unknown,
  y: unknown,
  w: unknown,
  h: unknown,
  radii?: unknown,
): number[] | null {
  const origin = [
    unrestrictedDouble(x),
    unrestrictedDouble(y),
    unrestrictedDouble(w),
    unrestrictedDouble(h),
  ];
  // WebIDL converts every argument before the method body runs, so a BigInt
  // radius throws even when the origin rectangle is already non-finite.
  const converted = convertRadiiList(radii);
  if (!allFinite(origin)) return null;
  if (converted.length < 1 || converted.length > 4) {
    throw new RangeError("roundRect: 1 to 4 radii required");
  }
  for (let i = 0; i < converted.length; i++) {
    const { x: rx, y: ry } = converted[i];
    // A non-finite radius aborts before later radii are checked for negativity.
    if (!Number.isFinite(rx) || !Number.isFinite(ry)) return null;
    if (rx < 0 || ry < 0) throw new RangeError("roundRect: negative radius");
  }
  let corners: { x: number; y: number }[];
  if (converted.length === 1) corners = [converted[0], converted[0], converted[0], converted[0]];
  else if (converted.length === 2)
    corners = [converted[0], converted[1], converted[0], converted[1]];
  else if (converted.length === 3)
    corners = [converted[0], converted[1], converted[2], converted[1]];
  else corners = converted;
  return [
    origin[0],
    origin[1],
    origin[2],
    origin[3],
    corners[0].x,
    corners[0].y,
    corners[1].x,
    corners[1].y,
    corners[2].x,
    corners[2].y,
    corners[3].x,
    corners[3].y,
  ];
}

// ---- ImageData constructor ------------------------------------------------

/** The float16 pixel representation an `rgba-float16` ImageData carries. */
export type Float16PixelsLike = { readonly length: number; [index: number]: number };

export interface ImageDataCtorHost {
  isFloat16Array(value: unknown): value is Float16PixelsLike;
  allocateFloat16(length: number): Float16PixelsLike;
  maxPixels: number;
  domExc(message: string, name: string): Error;
}

export interface ResolvedImageData {
  width: number;
  height: number;
  data: Uint8ClampedArray | Float16PixelsLike;
  colorSpace: Idl.PredefinedColorSpace;
  pixelFormat: Idl.ImageDataPixelFormat;
}

const VALID_COLOR_SPACES: ReadonlySet<string> = new Set([
  "srgb",
  "srgb-linear",
  "display-p3",
  "display-p3-linear",
]);

const VALID_PIXEL_FORMATS: ReadonlySet<string> = new Set(["rgba-unorm8", "rgba-float16"]);

type NormalizedSettings = {
  colorSpace: Idl.PredefinedColorSpace;
  pixelFormat: Idl.ImageDataPixelFormat | undefined;
};

function validateImageDataSettings(settings: unknown): NormalizedSettings {
  if (settings === undefined || settings === null) {
    return { colorSpace: "srgb", pixelFormat: undefined };
  }
  if (typeof settings !== "object" && typeof settings !== "function") {
    throw new TypeError("ImageData settings must be an ImageDataSettings");
  }
  const rawColorSpace = Reflect.get(settings, "colorSpace");
  let colorSpace: Idl.PredefinedColorSpace = "srgb";
  if (rawColorSpace !== undefined) {
    const value = String(rawColorSpace);
    if (!VALID_COLOR_SPACES.has(value)) throw new TypeError(`invalid colorSpace: ${value}`);
    colorSpace = value as Idl.PredefinedColorSpace;
  }
  const rawPixelFormat = Reflect.get(settings, "pixelFormat");
  let pixelFormat: Idl.ImageDataPixelFormat | undefined;
  if (rawPixelFormat !== undefined) {
    const value = String(rawPixelFormat);
    if (!VALID_PIXEL_FORMATS.has(value)) throw new TypeError(`invalid pixelFormat: ${value}`);
    pixelFormat = value as Idl.ImageDataPixelFormat;
  }
  return { colorSpace, pixelFormat };
}

function imageDataFromArray(
  args: ArrayLike<unknown>,
  data: Uint8ClampedArray | Float16PixelsLike,
  isFloat16: boolean,
  host: ImageDataCtorHost,
): ResolvedImageData {
  const buffer: unknown = Reflect.get(data, "buffer");
  if (isSharedBuffer(buffer)) {
    throw new TypeError("SharedArrayBuffer is not allowed for ImageData");
  }
  if (isRecord(buffer) && Reflect.get(buffer, "detached") === true) {
    throw host.domExc("The input data buffer is detached.", "InvalidStateError");
  }
  const sw = toUint32(args[1]);
  const sh = args.length >= 3 && args[2] !== undefined ? toUint32(args[2]) : undefined;
  const settings = validateImageDataSettings(args[3]);
  const expectedFormat: Idl.ImageDataPixelFormat = isFloat16 ? "rgba-float16" : "rgba-unorm8";
  const requestedFormat = settings.pixelFormat ?? "rgba-unorm8";
  if (requestedFormat !== expectedFormat) {
    throw host.domExc("pixelFormat does not match data array type.", "InvalidStateError");
  }
  const length = data.length;
  if (length === 0 || length % 4 !== 0) {
    throw host.domExc(
      "The input data length is not a positive multiple of 4.",
      "InvalidStateError",
    );
  }
  if (sw === 0) throw host.domExc("The source width is zero.", "IndexSizeError");
  const totalPixels = length / 4;
  if (totalPixels % sw !== 0) {
    throw host.domExc("The input data length is not a multiple of (4 * width).", "IndexSizeError");
  }
  const height = totalPixels / sw;
  if (sh !== undefined && (sh === 0 || sh !== height)) {
    throw host.domExc("The input data length does not match width * height * 4.", "IndexSizeError");
  }
  return {
    width: sw,
    height,
    data,
    colorSpace: settings.colorSpace,
    pixelFormat: expectedFormat,
  };
}

/**
 * WebIDL overload resolution for the `ImageData` constructor: either
 * `(data, sw, sh?, settings?)` or `(sw, sh, settings?)`.
 */
export function resolveImageDataCtorArgs(
  args: ArrayLike<unknown>,
  host: ImageDataCtorHost,
): ResolvedImageData {
  if (args.length < 2) {
    throw new TypeError("Failed to construct 'ImageData': 2 arguments required");
  }
  const first = args[0];
  const isClamped = first instanceof Uint8ClampedArray;
  const isFloat16 = host.isFloat16Array(first);
  if (isClamped || isFloat16) {
    return imageDataFromArray(args, first, isFloat16, host);
  }
  // A third argument that is not a dictionary rules out the numeric overload
  // too, so a non-ImageDataArray first argument is a TypeError rather than a
  // silent ToUint32 of the object.
  const third = args[2];
  if (
    args.length >= 3 &&
    third !== undefined &&
    third !== null &&
    typeof third !== "object" &&
    typeof third !== "function"
  ) {
    throw new TypeError("Failed to construct 'ImageData': invalid arguments");
  }
  const sw = toUint32(first);
  const sh = toUint32(args[1]);
  const settings = validateImageDataSettings(args[2]);
  if (sw === 0 || sh === 0) {
    throw host.domExc("The source width or height is zero.", "IndexSizeError");
  }
  if (sw * sh > host.maxPixels) {
    throw host.domExc("ImageData size exceeds the supported range.", "IndexSizeError");
  }
  const pixelFormat: Idl.ImageDataPixelFormat = settings.pixelFormat ?? "rgba-unorm8";
  const length = sw * sh * 4;
  const data =
    pixelFormat === "rgba-float16" ? host.allocateFloat16(length) : new Uint8ClampedArray(length);
  return { width: sw, height: sh, data, colorSpace: settings.colorSpace, pixelFormat };
}

// ---- putImageData dirty rectangle -----------------------------------------

export interface DirtyRect {
  readonly srcX: number;
  readonly srcY: number;
  readonly srcW: number;
  readonly srcH: number;
  readonly dstX: number;
  readonly dstY: number;
}

/**
 * Clamps `putImageData`'s dirty rectangle to the source image and maps it to
 * the destination origin; `null` means nothing would be written.
 */
// eslint-disable-next-line max-params -- putImageData keeps its WebIDL signature.
export function normalizePutImageDataDirtyRect(
  iw: number,
  ih: number,
  dx: unknown,
  dy: unknown,
  dirtyX?: unknown,
  dirtyY?: unknown,
  dirtyWidth?: unknown,
  dirtyHeight?: unknown,
): DirtyRect | null {
  const x0 = checkedLong(dx, "dx");
  const y0 = checkedLong(dy, "dy");
  if (
    dirtyX === undefined &&
    dirtyY === undefined &&
    dirtyWidth === undefined &&
    dirtyHeight === undefined
  ) {
    return { srcX: 0, srcY: 0, srcW: iw, srcH: ih, dstX: x0, dstY: y0 };
  }
  if (
    dirtyX === undefined ||
    dirtyY === undefined ||
    dirtyWidth === undefined ||
    dirtyHeight === undefined
  ) {
    throw new TypeError("putImageData: dirty rectangle requires four arguments");
  }
  let dX = checkedLong(dirtyX, "dirtyX");
  let dY = checkedLong(dirtyY, "dirtyY");
  let dW = checkedLong(dirtyWidth, "dirtyWidth");
  let dH = checkedLong(dirtyHeight, "dirtyHeight");
  // A negative size flips the rectangle around its origin.
  if (dW < 0) {
    dX += dW;
    dW = -dW;
  }
  if (dH < 0) {
    dY += dH;
    dH = -dH;
  }
  if (dX < 0) {
    dW += dX;
    dX = 0;
  }
  if (dY < 0) {
    dH += dY;
    dY = 0;
  }
  if (dX >= iw || dY >= ih) return null;
  if (dX + dW > iw) dW = iw - dX;
  if (dY + dH > ih) dH = ih - dY;
  if (dW <= 0 || dH <= 0) return null;
  return { srcX: dX, srcY: dY, srcW: dW, srcH: dH, dstX: x0 + dX, dstY: y0 + dY };
}

// ---- drawImage ------------------------------------------------------------

/**
 * Validates the numbers after `drawImage`'s image: only 2, 4 or 8 match an
 * overload. `null` means a non-finite coordinate or a zero size, both no-ops.
 */
export function validateDrawImageArgs(args: readonly unknown[]): number[] | null {
  const len = args.length;
  if (len < 2 || len === 3 || len === 5 || len === 6 || len === 7) {
    throw new TypeError("drawImage: invalid number of arguments");
  }
  // Arguments past the widest overload are ignored, as WebIDL does.
  const count = len >= 8 ? 8 : len >= 4 ? 4 : 2;
  const out: number[] = [];
  for (let i = 0; i < count; i++) out.push(unrestrictedDouble(args[i]));
  if (!allFinite(out)) return null;
  if (count === 4 && (out[2] === 0 || out[3] === 0)) return null;
  if (count === 8 && (out[2] === 0 || out[3] === 0 || out[6] === 0 || out[7] === 0)) return null;
  return out;
}

export interface ClippedDrawImageRects {
  readonly sx: number;
  readonly sy: number;
  readonly sw: number;
  readonly sh: number;
  readonly dx: number;
  readonly dy: number;
  readonly dw: number;
  readonly dh: number;
}

/**
 * Clips a drawImage source rectangle to the image and shrinks the destination
 * in proportion; negative sizes flip an axis. `null` means an empty source.
 */
// eslint-disable-next-line max-params -- mirrors drawImage's nine-argument form.
export function clipDrawImageRects(
  srcW: number,
  srcH: number,
  sx: number,
  sy: number,
  sw: number,
  sh: number,
  dx: number,
  dy: number,
  dw: number,
  dh: number,
): ClippedDrawImageRects | null {
  const values = [srcW, srcH, sx, sy, sw, sh, dx, dy, dw, dh];
  if (!allFinite(values)) return null;
  if (sw === 0 || sh === 0) return null;
  const x = clipAxis(srcW, sx, sw, dx, dw);
  const y = clipAxis(srcH, sy, sh, dy, dh);
  if (x === null || y === null) return null;
  return { sx: x.s, sy: y.s, sw: x.sl, sh: y.sl, dx: x.d, dy: y.d, dw: x.dl, dh: y.dl };
}

function clipAxis(
  extent: number,
  start: number,
  size: number,
  dest: number,
  destSize: number,
): { s: number; sl: number; d: number; dl: number } | null {
  const sMin = size < 0 ? start + size : start;
  const sMax = size < 0 ? start : start + size;
  const clipMin = Math.max(sMin, 0);
  const clipMax = Math.min(sMax, extent);
  if (!(clipMax > clipMin)) return null;
  const ratio = destSize / size;
  const dA = dest + (clipMin - start) * ratio;
  const dB = dest + (clipMax - start) * ratio;
  const dMin = Math.min(dA, dB);
  const dMax = Math.max(dA, dB);
  return { s: clipMin, sl: clipMax - clipMin, d: dMin, dl: dMax - dMin };
}

// ---- Path geometry --------------------------------------------------------

/** The subset of a queued canvas operation that path geometry reads. */
export type PathOpLike = {
  readonly o: string;
  readonly a?: readonly number[];
  readonly s?: string;
};

/** A flattened subpath: a flat `[x0, y0, x1, y1, ...]` polyline. */
export interface Subpath {
  readonly points: number[];
  readonly closed: boolean;
}

export type CanvasFillRuleName = "nonzero" | "evenodd";

/** Bounds every flattening so hostile input stays linear in memory and time. */
const MAX_FLATTENED_POINTS = 65536;
const MAX_DASH_SEGMENTS = 10000;
const TAU = Math.PI * 2;

type Matrix = readonly [number, number, number, number, number, number];

const IDENTITY: Matrix = [1, 0, 0, 1, 0, 0];

function matrixFrom(values: readonly number[]): Matrix {
  if (values.length < 6) return IDENTITY;
  const a = values[0];
  const b = values[1];
  const c = values[2];
  const d = values[3];
  const e = values[4];
  const f = values[5];
  if (!allFinite([a, b, c, d, e, f])) return IDENTITY;
  return [a, b, c, d, e, f];
}

function applyMatrix(m: Matrix, x: number, y: number): [number, number] {
  return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
}

// Post-multiplies: the result applies `m` first, then `n`.
function multiply(n: Matrix, m: Matrix): Matrix {
  return [
    n[0] * m[0] + n[2] * m[1],
    n[1] * m[0] + n[3] * m[1],
    n[0] * m[2] + n[2] * m[3],
    n[1] * m[2] + n[3] * m[3],
    n[0] * m[4] + n[2] * m[5] + n[4],
    n[1] * m[4] + n[3] * m[5] + n[5],
  ];
}

function invertMatrix(m: Matrix): Matrix | null {
  const det = m[0] * m[3] - m[1] * m[2];
  if (Math.abs(det) < 1e-12) return null;
  const a = m[3] / det;
  const b = -m[1] / det;
  const c = -m[2] / det;
  const d = m[0] / det;
  return [a, b, c, d, (m[2] * m[5] - m[3] * m[4]) / det, (m[1] * m[4] - m[0] * m[5]) / det];
}

function unit(fromX: number, fromY: number, toX: number, toY: number): [number, number] | null {
  const dx = toX - fromX;
  const dy = toY - fromY;
  const length = Math.hypot(dx, dy);
  if (!(length > 0)) return null;
  return [dx / length, dy / length];
}

// Samples a parametric arc from `start` sweeping `sweep` radians. The step is
// small enough that a quarter turn is sixteen segments, which keeps the
// polygon within a fraction of a pixel of the true curve for canvas-sized radii.
function arcSteps(sweep: number): number {
  return Math.min(512, Math.max(1, Math.ceil(Math.abs(sweep) / (Math.PI / 32))));
}

type Sink = {
  moveTo(x: number, y: number): void;
  lineTo(x: number, y: number): void;
  quadTo(cx: number, cy: number, x: number, y: number): void;
  cubicTo(x1: number, y1: number, x2: number, y2: number, x: number, y: number): void;
  arcTo(x1: number, y1: number, x2: number, y2: number, radius: number): void;
  closePath(): void;
};

class PathFlattener implements Sink {
  readonly subpaths: Subpath[] = [];
  private ctm: Matrix;
  private readonly stack: Matrix[] = [];
  private current: number[] | null = null;
  private startX = 0;
  private startY = 0;
  private lastX = 0;
  private lastY = 0;
  private count = 0;

  constructor(initial: Matrix) {
    this.ctm = initial;
  }

  // -- point bookkeeping (user space) --

  private addPoint(x: number, y: number): void {
    const current = this.current;
    if (!current || this.count >= MAX_FLATTENED_POINTS) return;
    const [tx, ty] = applyMatrix(this.ctm, x, y);
    current.push(tx, ty);
    this.count += 1;
  }

  private flush(): void {
    const current = this.current;
    this.current = null;
    if (current && current.length >= 2) this.subpaths.push({ points: current, closed: false });
  }

  private ensureSubpath(): void {
    if (!this.current) this.moveTo(this.lastX, this.lastY);
  }

  // -- Sink --

  moveTo(x: number, y: number): void {
    this.flush();
    this.startX = x;
    this.startY = y;
    this.lastX = x;
    this.lastY = y;
    this.current = [];
    this.addPoint(x, y);
  }

  lineTo(x: number, y: number): void {
    this.ensureSubpath();
    this.addPoint(x, y);
    this.lastX = x;
    this.lastY = y;
  }

  closePath(): void {
    const current = this.current;
    if (!current) return;
    if (current.length > 0 && (this.lastX !== this.startX || this.lastY !== this.startY)) {
      this.addPoint(this.startX, this.startY);
    }
    this.current = null;
    if (current.length >= 2) this.subpaths.push({ points: current, closed: true });
    this.lastX = this.startX;
    this.lastY = this.startY;
  }

  quadTo(cx: number, cy: number, x: number, y: number): void {
    this.ensureSubpath();
    this.flattenQuad(this.lastX, this.lastY, cx, cy, x, y, 0);
    this.lastX = x;
    this.lastY = y;
  }

  cubicTo(x1: number, y1: number, x2: number, y2: number, x: number, y: number): void {
    this.ensureSubpath();
    this.flattenCubic([this.lastX, this.lastY], [x1, y1], [x2, y2], [x, y], 0);
    this.lastX = x;
    this.lastY = y;
  }

  arcTo(x1: number, y1: number, x2: number, y2: number, radius: number): void {
    // With no subpath the call is a moveTo, not a line.
    if (!this.current) {
      this.moveTo(x1, y1);
      return;
    }
    const x0 = this.lastX;
    const y0 = this.lastY;
    if (!(radius > 0) || (x0 === x1 && y0 === y1) || (x1 === x2 && y1 === y2)) {
      this.lineTo(x1, y1);
      return;
    }
    const incoming = unit(x1, y1, x0, y0);
    const outgoing = unit(x1, y1, x2, y2);
    if (!incoming || !outgoing) {
      this.lineTo(x1, y1);
      return;
    }
    const [u1x, u1y] = incoming;
    const [u2x, u2y] = outgoing;
    const cosTheta = Math.max(-1, Math.min(1, u1x * u2x + u1y * u2y));
    // Collinear (or exactly reversing) segments have no tangent circle.
    if (cosTheta >= 1 - 1e-12 || cosTheta <= -1 + 1e-12) {
      this.lineTo(x1, y1);
      return;
    }
    const half = Math.acos(cosTheta) / 2;
    const tanHalf = Math.tan(half);
    const sinHalf = Math.sin(half);
    if (!(tanHalf > 0) || !(sinHalf > 0)) {
      this.lineTo(x1, y1);
      return;
    }
    const distance = radius / tanHalf;
    const t1x = x1 + u1x * distance;
    const t1y = y1 + u1y * distance;
    const t2x = x1 + u2x * distance;
    const t2y = y1 + u2y * distance;
    const bisector = unit(0, 0, u1x + u2x, u1y + u2y);
    if (!bisector) {
      this.lineTo(x1, y1);
      return;
    }
    const centerDistance = radius / sinHalf;
    const cx = x1 + bisector[0] * centerDistance;
    const cy = y1 + bisector[1] * centerDistance;
    this.lineTo(t1x, t1y);
    const start = Math.atan2(t1y - cy, t1x - cx);
    let sweep = Math.atan2(t2y - cy, t2x - cx) - start;
    while (sweep > Math.PI) sweep -= TAU;
    while (sweep < -Math.PI) sweep += TAU;
    const steps = arcSteps(sweep);
    for (let i = 1; i <= steps; i++) {
      const angle = start + (sweep * i) / steps;
      this.addPoint(cx + radius * Math.cos(angle), cy + radius * Math.sin(angle));
    }
    this.lastX = t2x;
    this.lastY = t2y;
  }

  // -- path operations that are not part of the Sink --

  rect(x: number, y: number, w: number, h: number): void {
    this.flush();
    this.startX = x;
    this.startY = y;
    this.lastX = x;
    this.lastY = y;
    this.current = [];
    this.addPoint(x, y);
    this.addPoint(x + w, y);
    this.addPoint(x + w, y + h);
    this.addPoint(x, y + h);
    this.closePath();
  }

  roundRect(x: number, y: number, w: number, h: number, radii: readonly number[]): void {
    this.flush();
    const width = Math.abs(w);
    const height = Math.abs(h);
    const sx = w < 0 ? -1 : 1;
    const sy = h < 0 ? -1 : 1;
    const scale = roundRectScale(width, height, radii);
    const ulx = radii[0] * scale;
    const uly = radii[1] * scale;
    const urx = radii[2] * scale;
    const ury = radii[3] * scale;
    const lrx = radii[4] * scale;
    const lry = radii[5] * scale;
    const llx = radii[6] * scale;
    const lly = radii[7] * scale;
    const px = (localX: number): number => x + sx * localX;
    const py = (localY: number): number => y + sy * localY;
    this.startX = px(ulx);
    this.startY = py(0);
    this.lastX = this.startX;
    this.lastY = this.startY;
    this.current = [];
    const emit = (localX: number, localY: number): void => this.addPoint(px(localX), py(localY));
    const CORNER_STEPS = 32;

    emit(ulx, 0);
    emit(width - urx, 0);
    // Top-right: from (width - urx, 0) to (width, ury).
    for (let i = 1; i <= CORNER_STEPS; i++) {
      const t = Math.PI / 2 - (Math.PI / 2) * (i / CORNER_STEPS);
      emit(width - urx + urx * Math.cos(t), ury - ury * Math.sin(t));
    }
    emit(width, height - lry);
    // Bottom-right: from (width, height - lry) to (width - lrx, height).
    for (let i = 1; i <= CORNER_STEPS; i++) {
      const t = (Math.PI / 2) * (i / CORNER_STEPS);
      emit(width - lrx + lrx * Math.cos(t), height - lry + lry * Math.sin(t));
    }
    emit(llx, height);
    // Bottom-left: from (llx, height) to (0, height - lly).
    for (let i = 1; i <= CORNER_STEPS; i++) {
      const t = (Math.PI / 2) * (i / CORNER_STEPS);
      emit(llx - llx * Math.sin(t), height - lly + lly * Math.cos(t));
    }
    emit(0, uly);
    // Top-left: from (0, uly) to (ulx, 0).
    for (let i = 1; i <= CORNER_STEPS; i++) {
      const t = (Math.PI / 2) * (i / CORNER_STEPS);
      emit(ulx - ulx * Math.cos(t), uly - uly * Math.sin(t));
    }
    this.closePath();
  }

  // eslint-disable-next-line max-params -- arc and ellipse keep their WebIDL signatures.
  arc(
    cx: number,
    cy: number,
    rx: number,
    ry: number,
    rotation: number,
    startAngle: number,
    endAngle: number,
    counterclockwise: boolean,
  ): void {
    let start = startAngle;
    let end = endAngle;
    if (!counterclockwise) {
      if (end - start >= TAU) end = start + TAU;
      else while (end < start) end += TAU;
    } else {
      if (start - end >= TAU) end = start - TAU;
      else while (end > start) end -= TAU;
    }
    const sweep = end - start;
    const cosRotation = Math.cos(rotation);
    const sinRotation = Math.sin(rotation);
    const pointAt = (angle: number): [number, number] => {
      const cos = Math.cos(angle);
      const sin = Math.sin(angle);
      return [
        cx + rx * cos * cosRotation - ry * sin * sinRotation,
        cy + rx * cos * sinRotation + ry * sin * cosRotation,
      ];
    };
    const [arcStartX, arcStartY] = pointAt(start);
    if (!this.current) this.moveTo(arcStartX, arcStartY);
    else this.lineTo(arcStartX, arcStartY);
    if (sweep === 0 || (rx === 0 && ry === 0)) {
      this.lastX = arcStartX;
      this.lastY = arcStartY;
      return;
    }
    const steps = arcSteps(sweep);
    for (let i = 1; i <= steps; i++) {
      const [x, y] = pointAt(start + (sweep * i) / steps);
      this.addPoint(x, y);
    }
    const [endX, endY] = pointAt(end);
    this.lastX = endX;
    this.lastY = endY;
  }

  apply(op: PathOpLike): void {
    const a = op.a;
    switch (op.o) {
      case "moveTo":
        if (a && a.length >= 2) this.moveTo(a[0], a[1]);
        break;
      case "lineTo":
        if (a && a.length >= 2) this.lineTo(a[0], a[1]);
        break;
      case "closePath":
        this.closePath();
        break;
      case "quad":
        if (a && a.length >= 4) this.quadTo(a[0], a[1], a[2], a[3]);
        break;
      case "bezier":
        if (a && a.length >= 6) this.cubicTo(a[0], a[1], a[2], a[3], a[4], a[5]);
        break;
      case "arc":
        if (a && a.length >= 5) {
          this.arc(a[0], a[1], a[2], a[2], 0, a[3], a[4], a[5] === 1);
        }
        break;
      case "arcTo":
        if (a && a.length >= 5) this.arcTo(a[0], a[1], a[2], a[3], a[4]);
        break;
      case "ellipse":
        if (a && a.length >= 7) {
          this.arc(a[0], a[1], a[2], a[3], a[4], a[5], a[6], a[7] === 1);
        }
        break;
      case "rect":
        if (a && a.length >= 4) this.rect(a[0], a[1], a[2], a[3]);
        break;
      case "roundRect":
        if (a && a.length >= 12) this.roundRect(a[0], a[1], a[2], a[3], a.slice(4, 12));
        break;
      case "svgPath":
        if (typeof op.s === "string") parseSvgPathData(op.s, this);
        break;
      case "save":
        this.stack.push(this.ctm);
        break;
      case "restore": {
        const previous = this.stack.pop();
        if (previous) this.ctm = previous;
        break;
      }
      case "transform":
        if (a && a.length >= 6) this.ctm = multiply(this.ctm, matrixFrom(a));
        break;
      case "setTransform":
        this.ctm = a && a.length >= 6 ? matrixFrom(a) : IDENTITY;
        break;
      case "resetTransform":
        this.ctm = IDENTITY;
        break;
      case "translate":
        if (a && a.length >= 2) this.ctm = multiply(this.ctm, [1, 0, 0, 1, a[0], a[1]]);
        break;
      case "scale":
        if (a && a.length >= 2) this.ctm = multiply(this.ctm, [a[0], 0, 0, a[1], 0, 0]);
        break;
      case "rotate":
        if (a && a.length >= 1) {
          const cos = Math.cos(a[0]);
          const sin = Math.sin(a[0]);
          this.ctm = multiply(this.ctm, [cos, sin, -sin, cos, 0, 0]);
        }
        break;
      default:
        break;
    }
  }

  finish(): void {
    this.flush();
  }

  // -- curve subdivision --

  private flattenQuad(
    x0: number,
    y0: number,
    cx: number,
    cy: number,
    x1: number,
    y1: number,
    depth: number,
  ): void {
    const dx = x1 - x0;
    const dy = y1 - y0;
    const chord = Math.hypot(dx, dy);
    const deviation = Math.abs((cx - x0) * dy - (cy - y0) * dx);
    if (depth >= 8 || this.count >= MAX_FLATTENED_POINTS || deviation <= 1e-3 * chord) {
      this.addPoint(x1, y1);
      return;
    }
    const x01 = (x0 + cx) / 2;
    const y01 = (y0 + cy) / 2;
    const xc1 = (cx + x1) / 2;
    const yc1 = (cy + y1) / 2;
    const xm = (x01 + xc1) / 2;
    const ym = (y01 + yc1) / 2;
    this.flattenQuad(x0, y0, x01, y01, xm, ym, depth + 1);
    this.flattenQuad(xm, ym, xc1, yc1, x1, y1, depth + 1);
  }

  private flattenCubic(p0: Point, c1: Point, c2: Point, p1: Point, depth: number): void {
    const [x0, y0] = p0;
    const [x1, y1] = c1;
    const [x2, y2] = c2;
    const [x3, y3] = p1;
    const dx = x3 - x0;
    const dy = y3 - y0;
    const chord = Math.hypot(dx, dy);
    const d1 = Math.abs((x1 - x0) * dy - (y1 - y0) * dx);
    const d2 = Math.abs((x2 - x0) * dy - (y2 - y0) * dx);
    const tolerance = 1e-3 * chord;
    if (depth >= 8 || this.count >= MAX_FLATTENED_POINTS || (d1 <= tolerance && d2 <= tolerance)) {
      this.addPoint(x3, y3);
      return;
    }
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
    const xm = (x012 + x123) / 2;
    const ym = (y012 + y123) / 2;
    this.flattenCubic(p0, [x01, y01], [x012, y012], [xm, ym], depth + 1);
    this.flattenCubic([xm, ym], [x123, y123], [x23, y23], p1, depth + 1);
  }
}

function roundRectScale(width: number, height: number, radii: readonly number[]): number {
  const ratio = (span: number, sum: number): number => (sum > 0 ? span / sum : 1);
  return Math.min(
    1,
    ratio(width, radii[0] + radii[2]),
    ratio(width, radii[4] + radii[6]),
    ratio(height, radii[1] + radii[7]),
    ratio(height, radii[3] + radii[5]),
  );
}

/**
 * Flattens queued canvas path operations into polylines in user space, applying
 * `Path2D.addPath` transforms; `initialCtm` pre-transforms the whole path.
 */
export function flattenPathOps(
  ops: readonly PathOpLike[],
  initialCtm?: readonly number[],
): Subpath[] {
  const flattener = new PathFlattener(initialCtm === undefined ? IDENTITY : matrixFrom(initialCtm));
  for (let i = 0; i < ops.length; i++) flattener.apply(ops[i]);
  flattener.finish();
  return flattener.subpaths;
}

// ---- SVG path data --------------------------------------------------------

const SVG_COMMANDS: ReadonlySet<string> = new Set([
  "M",
  "m",
  "Z",
  "z",
  "L",
  "l",
  "H",
  "h",
  "V",
  "v",
  "C",
  "c",
  "S",
  "s",
  "Q",
  "q",
  "T",
  "t",
  "A",
  "a",
]);

const SVG_NUMBER = /[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/y;

class SvgPathReader {
  private index = 0;
  private readonly data: string;
  private currentX = 0;
  private currentY = 0;
  private startX = 0;
  private startY = 0;
  private cubicControlX = 0;
  private cubicControlY = 0;
  private hasCubicControl = false;
  private quadControlX = 0;
  private quadControlY = 0;
  private hasQuadControl = false;

  constructor(data: string) {
    this.data = data;
  }

  read(sink: Sink): void {
    let command = "";
    for (;;) {
      this.skipSeparators();
      if (this.index >= this.data.length) break;
      const char = this.data[this.index];
      if (SVG_COMMANDS.has(char)) {
        command = char;
        this.index += 1;
      } else if (command === "") {
        break;
      } else if (command === "M") {
        command = "L";
      } else if (command === "m") {
        command = "l";
      }
      const relative = command !== command.toUpperCase();
      switch (command.toUpperCase()) {
        case "Z":
          sink.closePath();
          this.currentX = this.startX;
          this.currentY = this.startY;
          this.hasCubicControl = false;
          this.hasQuadControl = false;
          // A coordinate after Z is malformed; stop accepting implicit repeats.
          command = "";
          break;
        case "M": {
          const x = this.number();
          const y = this.number();
          this.currentX = relative ? this.currentX + x : x;
          this.currentY = relative ? this.currentY + y : y;
          this.startX = this.currentX;
          this.startY = this.currentY;
          sink.moveTo(this.currentX, this.currentY);
          this.hasCubicControl = false;
          this.hasQuadControl = false;
          break;
        }
        case "L": {
          const x = this.number();
          const y = this.number();
          this.currentX = relative ? this.currentX + x : x;
          this.currentY = relative ? this.currentY + y : y;
          sink.lineTo(this.currentX, this.currentY);
          this.hasCubicControl = false;
          this.hasQuadControl = false;
          break;
        }
        case "H": {
          const x = this.number();
          this.currentX = relative ? this.currentX + x : x;
          sink.lineTo(this.currentX, this.currentY);
          this.hasCubicControl = false;
          this.hasQuadControl = false;
          break;
        }
        case "V": {
          const y = this.number();
          this.currentY = relative ? this.currentY + y : y;
          sink.lineTo(this.currentX, this.currentY);
          this.hasCubicControl = false;
          this.hasQuadControl = false;
          break;
        }
        case "C": {
          const x1 = this.number();
          const y1 = this.number();
          const x2 = this.number();
          const y2 = this.number();
          const x = this.number();
          const y = this.number();
          const c1x = relative ? this.currentX + x1 : x1;
          const c1y = relative ? this.currentY + y1 : y1;
          const c2x = relative ? this.currentX + x2 : x2;
          const c2y = relative ? this.currentY + y2 : y2;
          this.currentX = relative ? this.currentX + x : x;
          this.currentY = relative ? this.currentY + y : y;
          sink.cubicTo(c1x, c1y, c2x, c2y, this.currentX, this.currentY);
          this.cubicControlX = c2x;
          this.cubicControlY = c2y;
          this.hasCubicControl = true;
          this.hasQuadControl = false;
          break;
        }
        case "S": {
          const x2 = this.number();
          const y2 = this.number();
          const x = this.number();
          const y = this.number();
          const c1x = this.hasCubicControl ? 2 * this.currentX - this.cubicControlX : this.currentX;
          const c1y = this.hasCubicControl ? 2 * this.currentY - this.cubicControlY : this.currentY;
          const c2x = relative ? this.currentX + x2 : x2;
          const c2y = relative ? this.currentY + y2 : y2;
          this.currentX = relative ? this.currentX + x : x;
          this.currentY = relative ? this.currentY + y : y;
          sink.cubicTo(c1x, c1y, c2x, c2y, this.currentX, this.currentY);
          this.cubicControlX = c2x;
          this.cubicControlY = c2y;
          this.hasCubicControl = true;
          this.hasQuadControl = false;
          break;
        }
        case "Q": {
          const x1 = this.number();
          const y1 = this.number();
          const x = this.number();
          const y = this.number();
          const cx = relative ? this.currentX + x1 : x1;
          const cy = relative ? this.currentY + y1 : y1;
          this.currentX = relative ? this.currentX + x : x;
          this.currentY = relative ? this.currentY + y : y;
          sink.quadTo(cx, cy, this.currentX, this.currentY);
          this.quadControlX = cx;
          this.quadControlY = cy;
          this.hasQuadControl = true;
          this.hasCubicControl = false;
          break;
        }
        case "T": {
          const x = this.number();
          const y = this.number();
          const cx = this.hasQuadControl ? 2 * this.currentX - this.quadControlX : this.currentX;
          const cy = this.hasQuadControl ? 2 * this.currentY - this.quadControlY : this.currentY;
          this.currentX = relative ? this.currentX + x : x;
          this.currentY = relative ? this.currentY + y : y;
          sink.quadTo(cx, cy, this.currentX, this.currentY);
          this.quadControlX = cx;
          this.quadControlY = cy;
          this.hasQuadControl = true;
          this.hasCubicControl = false;
          break;
        }
        case "A": {
          const rx = this.number();
          const ry = this.number();
          const rotation = this.number();
          const largeArc = this.flag();
          const sweep = this.flag();
          const x = this.number();
          const y = this.number();
          const endX = relative ? this.currentX + x : x;
          const endY = relative ? this.currentY + y : y;
          this.svgArc(sink, rx, ry, rotation, largeArc, sweep, endX, endY);
          this.currentX = endX;
          this.currentY = endY;
          this.hasCubicControl = false;
          this.hasQuadControl = false;
          break;
        }
        default:
          return;
      }
    }
  }

  private skipSeparators(): void {
    for (;;) {
      const char = this.data[this.index];
      if (char === " " || char === "\t" || char === "\n" || char === "\r" || char === ",") {
        this.index += 1;
        continue;
      }
      break;
    }
  }

  private number(): number {
    this.skipSeparators();
    SVG_NUMBER.lastIndex = this.index;
    const match = SVG_NUMBER.exec(this.data);
    if (!match) throw new TypeError("Path2D: invalid SVG path data");
    this.index = SVG_NUMBER.lastIndex;
    return Number(match[0]);
  }

  // Arc flags are a single 0 or 1 and may run into the following number.
  private flag(): boolean {
    this.skipSeparators();
    const char = this.data[this.index];
    if (char !== "0" && char !== "1") throw new TypeError("Path2D: invalid arc flag");
    this.index += 1;
    return char === "1";
  }

  // eslint-disable-next-line max-params -- an SVG arc carries flags plus its endpoint.
  private svgArc(
    sink: Sink,
    radiusX: number,
    radiusY: number,
    rotationDegrees: number,
    largeArc: boolean,
    sweep: boolean,
    endX: number,
    endY: number,
  ): void {
    let rx = Math.abs(radiusX);
    let ry = Math.abs(radiusY);
    if (rx === 0 || ry === 0 || (this.currentX === endX && this.currentY === endY)) {
      sink.lineTo(endX, endY);
      return;
    }
    const phi = (rotationDegrees * Math.PI) / 180;
    const cosPhi = Math.cos(phi);
    const sinPhi = Math.sin(phi);
    const dx = (this.currentX - endX) / 2;
    const dy = (this.currentY - endY) / 2;
    const x1p = cosPhi * dx + sinPhi * dy;
    const y1p = -sinPhi * dx + cosPhi * dy;
    let rxSquared = rx * rx;
    let rySquared = ry * ry;
    const lambda = (x1p * x1p) / rxSquared + (y1p * y1p) / rySquared;
    if (lambda > 1) {
      const scale = Math.sqrt(lambda);
      rx *= scale;
      ry *= scale;
      rxSquared = rx * rx;
      rySquared = ry * ry;
    }
    const denominator = rxSquared * y1p * y1p + rySquared * x1p * x1p;
    const numerator = rxSquared * rySquared - denominator;
    const factor = (largeArc === sweep ? -1 : 1) * Math.sqrt(Math.max(0, numerator / denominator));
    const cxp = (factor * (rx * y1p)) / ry;
    const cyp = (-factor * (ry * x1p)) / rx;
    const cx = cosPhi * cxp - sinPhi * cyp + (this.currentX + endX) / 2;
    const cy = sinPhi * cxp + cosPhi * cyp + (this.currentY + endY) / 2;
    const ux = (x1p - cxp) / rx;
    const uy = (y1p - cyp) / ry;
    const vx = (-x1p - cxp) / rx;
    const vy = (-y1p - cyp) / ry;
    const startAngle = Math.atan2(uy, ux);
    let sweepAngle = Math.atan2(ux * vy - uy * vx, ux * vx + uy * vy);
    if (!sweep && sweepAngle > 0) sweepAngle -= TAU;
    if (sweep && sweepAngle < 0) sweepAngle += TAU;
    const steps = arcSteps(sweepAngle);
    for (let i = 1; i <= steps; i++) {
      const angle = startAngle + (sweepAngle * i) / steps;
      const cos = Math.cos(angle);
      const sin = Math.sin(angle);
      sink.lineTo(
        cx + rx * cos * cosPhi - ry * sin * sinPhi,
        cy + rx * cos * sinPhi + ry * sin * cosPhi,
      );
    }
  }
}

function parseSvgPathData(data: string, sink: Sink): void {
  new SvgPathReader(data).read(sink);
}

// ---- Hit testing ----------------------------------------------------------

function distanceToSegment(
  px: number,
  py: number,
  ax: number,
  ay: number,
  bx: number,
  by: number,
): number {
  const dx = bx - ax;
  const dy = by - ay;
  const lengthSquared = dx * dx + dy * dy;
  if (lengthSquared === 0) return Math.hypot(px - ax, py - ay);
  let t = ((px - ax) * dx + (py - ay) * dy) / lengthSquared;
  t = Math.max(0, Math.min(1, t));
  return Math.hypot(px - (ax + t * dx), py - (ay + t * dy));
}

// The path boundary is part of a filled path, so a point on an edge is inside.
const BOUNDARY_EPSILON = 1e-6;

function onPathBoundary(points: readonly number[], px: number, py: number): boolean {
  const count = points.length / 2;
  if (count === 0) return false;
  if (count === 1) return Math.hypot(px - points[0], py - points[1]) <= BOUNDARY_EPSILON;
  for (let i = 0; i < count; i++) {
    const j = (i + 1) % count;
    if (
      distanceToSegment(
        px,
        py,
        points[2 * i],
        points[2 * i + 1],
        points[2 * j],
        points[2 * j + 1],
      ) <= BOUNDARY_EPSILON
    ) {
      return true;
    }
  }
  return false;
}

function windingNumber(points: readonly number[], px: number, py: number): number {
  const count = points.length / 2;
  if (count < 3) return 0;
  let winding = 0;
  for (let i = 0; i < count; i++) {
    const j = (i + 1) % count;
    const x1 = points[2 * i];
    const y1 = points[2 * i + 1];
    const x2 = points[2 * j];
    const y2 = points[2 * j + 1];
    // Half-open crossing test, so a vertex exactly on the ray counts once.
    if (y1 <= py) {
      if (y2 > py) {
        const side = (x2 - x1) * (py - y1) - (px - x1) * (y2 - y1);
        if (side > 0) winding += 1;
      }
    } else if (y2 <= py) {
      const side = (x2 - x1) * (py - y1) - (px - x1) * (y2 - y1);
      if (side < 0) winding -= 1;
    }
  }
  return winding;
}

export interface PointInPathArgs {
  readonly path: object | null;
  readonly x: number;
  readonly y: number;
  readonly rule: CanvasFillRuleName;
}

export interface PointInStrokeArgs {
  readonly path: object | null;
  readonly x: number;
  readonly y: number;
}

export type PathPredicate = (value: unknown) => value is object;

function parseFillRule(value: unknown): CanvasFillRuleName {
  if (value === undefined) return "nonzero";
  const text = String(value);
  if (text === "nonzero" || text === "evenodd") return text;
  throw new TypeError(`isPointInPath: '${text}' is not a valid CanvasFillRule`);
}

/**
 * Resolves `isPointInPath`'s overloads. Returns `null` when the point is
 * non-finite, which the caller turns into `false`; a bad arity is a TypeError.
 */
export function parseIsPointInPathArgs(
  args: ArrayLike<unknown>,
  isPath2D: PathPredicate,
): PointInPathArgs | null {
  const len = args.length;
  if (len < 2) throw new TypeError("isPointInPath: 2 arguments required");
  const first = args[0];
  const path = isPath2D(first) && len >= 3 ? first : null;
  if (path ? len > 4 : len > 3) throw new TypeError("isPointInPath: invalid arguments");
  const rule = parseFillRule(path ? args[3] : args[2]);
  const x = unrestrictedDouble(path ? args[1] : args[0]);
  const y = unrestrictedDouble(path ? args[2] : args[1]);
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  return { path, x, y, rule };
}

/** Resolves `isPointInStroke`'s overloads; `null` means a non-finite point. */
export function parseIsPointInStrokeArgs(
  args: ArrayLike<unknown>,
  isPath2D: PathPredicate,
): PointInStrokeArgs | null {
  const len = args.length;
  if (len < 2) throw new TypeError("isPointInStroke: 2 arguments required");
  const first = args[0];
  const path = isPath2D(first) && len >= 3 ? first : null;
  if (path ? len > 3 : len > 2) throw new TypeError("isPointInStroke: invalid arguments");
  const x = unrestrictedDouble(path ? args[1] : args[0]);
  const y = unrestrictedDouble(path ? args[2] : args[1]);
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  return { path, x, y };
}

/**
 * `isPointInPath` against a flattened path. The test point is mapped into the
 * path's user space by the inverse of `ctm`; a singular CTM hit-tests nothing.
 */
export function isPointInPathOps(
  ops: readonly PathOpLike[],
  x: number,
  y: number,
  rule: CanvasFillRuleName,
  ctm?: readonly number[],
): boolean {
  if (!Number.isFinite(x) || !Number.isFinite(y)) return false;
  const inverse = invertMatrix(ctm === undefined ? IDENTITY : matrixFrom(ctm));
  if (inverse === null) return false;
  const [px, py] = applyMatrix(inverse, x, y);
  const subpaths = flattenPathOps(ops);
  for (let i = 0; i < subpaths.length; i++) {
    if (onPathBoundary(subpaths[i].points, px, py)) return true;
  }
  let winding = 0;
  for (let i = 0; i < subpaths.length; i++) {
    winding += windingNumber(subpaths[i].points, px, py);
  }
  return rule === "evenodd" ? (winding & 1) !== 0 : winding !== 0;
}

export interface StrokeStyleLike {
  readonly lineWidth: number;
  readonly lineCap: string;
  readonly lineJoin: string;
  readonly miterLimit: number;
  readonly lineDash: readonly number[];
  readonly lineDashOffset: number;
}

type LineCap = "butt" | "round" | "square";
type LineJoin = "miter" | "round" | "bevel";
type Point = readonly [number, number];

function normalizeDash(pattern: readonly number[]): number[] | null {
  if (pattern.length === 0) return null;
  const out: number[] = [];
  let period = 0;
  for (let i = 0; i < pattern.length; i++) {
    const value = Number(pattern[i]);
    if (!Number.isFinite(value) || value < 0) return null;
    out.push(value);
    period += value;
  }
  // An all-zero list is ignored, which strokes a solid line.
  if (!(period > 0)) return null;
  if (out.length % 2 === 1) out.push(...out);
  return out;
}

function endDash(current: number[] | null, x: number, y: number, out: number[][]): void {
  if (!current) return;
  current.push(x, y);
  if (current.length >= 4) out.push(current);
}

function pushDash(current: number[] | null, out: number[][]): void {
  if (current && current.length >= 4) out.push(current);
}

function dashPolyline(
  points: readonly number[],
  closed: boolean,
  pattern: readonly number[],
  offset: number,
): number[][] {
  const count = points.length / 2;
  if (count < 2) return [];
  let period = 0;
  for (let i = 0; i < pattern.length; i++) period += pattern[i];
  if (!Number.isFinite(offset)) offset = 0;
  let start = offset % period;
  if (start < 0) start += period;
  let index = 0;
  while (start >= pattern[index]) {
    start -= pattern[index];
    index = (index + 1) % pattern.length;
  }
  let remaining = pattern[index] - start;
  let on = index % 2 === 0;
  let current: number[] | null = on ? [points[0], points[1]] : null;
  const out: number[][] = [];
  let emitted = 0;
  const segments = closed ? count : count - 1;
  for (let i = 0; i < segments; i++) {
    const j = (i + 1) % count;
    const ax = points[2 * i];
    const ay = points[2 * i + 1];
    const bx = points[2 * j];
    const by = points[2 * j + 1];
    const length = Math.hypot(bx - ax, by - ay);
    if (length === 0) continue;
    const dx = (bx - ax) / length;
    const dy = (by - ay) / length;
    let travelled = 0;
    while (length - travelled > remaining) {
      travelled += remaining;
      const px = ax + dx * travelled;
      const py = ay + dy * travelled;
      if (on) {
        endDash(current, px, py, out);
        current = null;
      } else {
        current = [px, py];
      }
      on = !on;
      index = (index + 1) % pattern.length;
      remaining = pattern[index];
      emitted += 1;
      if (emitted > MAX_DASH_SEGMENTS) {
        pushDash(current, out);
        return out;
      }
    }
    remaining -= length - travelled;
    if (on && current) current.push(bx, by);
  }
  if (on) pushDash(current, out);
  return out;
}

function inSegmentBody(
  px: number,
  py: number,
  ax: number,
  ay: number,
  bx: number,
  by: number,
  halfWidth: number,
): boolean {
  const dx = bx - ax;
  const dy = by - ay;
  const lengthSquared = dx * dx + dy * dy;
  if (lengthSquared === 0) return false;
  const t = ((px - ax) * dx + (py - ay) * dy) / lengthSquared;
  if (t < 0 || t > 1) return false;
  const cross = (px - ax) * dy - (py - ay) * dx;
  return Math.abs(cross) <= halfWidth * Math.sqrt(lengthSquared);
}

function capHit(end: Point, inside: Point, point: Point, halfWidth: number, cap: LineCap): boolean {
  const [ax, ay] = end;
  const [px, py] = point;
  if (cap === "round") return Math.hypot(px - ax, py - ay) <= halfWidth;
  if (cap !== "square") return false;
  // The cap extends away from the polyline, along the outward tangent.
  const direction = unit(inside[0], inside[1], ax, ay);
  if (!direction) return Math.hypot(px - ax, py - ay) <= halfWidth;
  const dx = px - ax;
  const dy = py - ay;
  const along = dx * direction[0] + dy * direction[1];
  const across = Math.abs(dx * direction[1] - dy * direction[0]);
  return along >= 0 && along <= halfWidth && across <= halfWidth;
}

function pointInTriangle(p: Point, a: Point, b: Point, c: Point): boolean {
  const [px, py] = p;
  const [ax, ay] = a;
  const [bx, by] = b;
  const [cx, cy] = c;
  const d1 = (px - bx) * (ay - by) - (ax - bx) * (py - by);
  const d2 = (px - cx) * (by - cy) - (bx - cx) * (py - cy);
  const d3 = (px - ax) * (cy - ay) - (cx - ax) * (py - ay);
  const hasNegative = d1 < 0 || d2 < 0 || d3 < 0;
  const hasPositive = d1 > 0 || d2 > 0 || d3 > 0;
  return !(hasNegative && hasPositive);
}

function joinHit(
  v: Point,
  a: Point,
  b: Point,
  point: Point,
  halfWidth: number,
  join: LineJoin,
  miterLimit: number,
): boolean {
  const [vx, vy] = v;
  const [px, py] = point;
  const incoming = unit(a[0], a[1], vx, vy);
  const outgoing = unit(vx, vy, b[0], b[1]);
  if (!incoming || !outgoing) return false;
  const [d1x, d1y] = incoming;
  const [d2x, d2y] = outgoing;
  const cross = d1x * d2y - d1y * d2x;
  const dot = d1x * d2x + d1y * d2y;
  // Collinear segments are already covered by their bodies.
  if (Math.abs(cross) < 1e-12 && dot > 0) return false;
  if (join === "round") return Math.hypot(px - vx, py - vy) <= halfWidth;
  // Outer normals: left of travel when the turn is clockwise on screen.
  const side = cross > 0 ? 1 : -1;
  const n1x = side * d1y;
  const n1y = -side * d1x;
  const n2x = side * d2y;
  const n2y = -side * d2x;
  const o1x = vx + n1x * halfWidth;
  const o1y = vy + n1y * halfWidth;
  const o2x = vx + n2x * halfWidth;
  const o2y = vy + n2y * halfWidth;
  if (join === "miter") {
    const cosHalf = Math.sqrt(Math.max(0, (1 + dot) / 2));
    const miterRatio = cosHalf > 1e-12 ? 1 / (2 * cosHalf) : Infinity;
    if (miterRatio <= miterLimit) {
      const bisector = unit(0, 0, n1x + n2x, n1y + n2y);
      if (bisector) {
        const tipDistance = halfWidth / cosHalf;
        const tx = vx + bisector[0] * tipDistance;
        const ty = vy + bisector[1] * tipDistance;
        if (pointInTriangle(point, v, [o1x, o1y], [tx, ty])) return true;
        if (pointInTriangle(point, v, [o2x, o2y], [tx, ty])) return true;
      }
    }
  }
  return pointInTriangle(point, v, [o1x, o1y], [o2x, o2y]);
}

function hitPolyline(
  points: readonly number[],
  closed: boolean,
  point: Point,
  halfWidth: number,
  cap: LineCap,
  join: LineJoin,
  miterLimit: number,
): boolean {
  const count = points.length / 2;
  if (count === 0) return false;
  const [px, py] = point;
  if (count === 1) {
    if (cap === "round") return Math.hypot(px - points[0], py - points[1]) <= halfWidth;
    if (cap === "square") {
      return Math.abs(px - points[0]) <= halfWidth && Math.abs(py - points[1]) <= halfWidth;
    }
    return false;
  }
  const segments = closed ? count : count - 1;
  for (let i = 0; i < segments; i++) {
    const j = (i + 1) % count;
    if (
      inSegmentBody(
        px,
        py,
        points[2 * i],
        points[2 * i + 1],
        points[2 * j],
        points[2 * j + 1],
        halfWidth,
      )
    ) {
      return true;
    }
  }
  if (!closed) {
    if (capHit([points[0], points[1]], [points[2], points[3]], point, halfWidth, cap)) return true;
    const last = 2 * (count - 1);
    if (
      capHit(
        [points[last], points[last + 1]],
        [points[last - 2], points[last - 1]],
        point,
        halfWidth,
        cap,
      )
    ) {
      return true;
    }
  }
  const joins = closed ? count : count - 2;
  for (let i = 0; i < joins; i++) {
    const vertex = closed ? i : i + 1;
    const next = (vertex + 1) % count;
    const previous = (vertex - 1 + count) % count;
    if (
      joinHit(
        [points[2 * vertex], points[2 * vertex + 1]],
        [points[2 * previous], points[2 * previous + 1]],
        [points[2 * next], points[2 * next + 1]],
        point,
        halfWidth,
        join,
        miterLimit,
      )
    ) {
      return true;
    }
  }
  return false;
}

/**
 * `isPointInStroke` against a flattened path. Stroke width, caps, joins and
 * dashes are evaluated in the path's user space, so a scaled CTM scales them.
 */
export function isPointInStrokeOps(
  ops: readonly PathOpLike[],
  x: number,
  y: number,
  style: StrokeStyleLike,
  ctm?: readonly number[],
): boolean {
  if (!Number.isFinite(x) || !Number.isFinite(y)) return false;
  if (!(style.lineWidth > 0) || !Number.isFinite(style.lineWidth)) return false;
  const inverse = invertMatrix(ctm === undefined ? IDENTITY : matrixFrom(ctm));
  if (inverse === null) return false;
  const [px, py] = applyMatrix(inverse, x, y);
  const point: Point = [px, py];
  const halfWidth = style.lineWidth / 2;
  const cap: LineCap =
    style.lineCap === "round" || style.lineCap === "square" ? style.lineCap : "butt";
  const join: LineJoin =
    style.lineJoin === "round" || style.lineJoin === "bevel" ? style.lineJoin : "miter";
  const miterLimit =
    Number.isFinite(style.miterLimit) && style.miterLimit >= 1 ? style.miterLimit : 10;
  const dash = normalizeDash(style.lineDash);
  const subpaths = flattenPathOps(ops);
  for (let i = 0; i < subpaths.length; i++) {
    const subpath = subpaths[i];
    if (dash === null) {
      if (hitPolyline(subpath.points, subpath.closed, point, halfWidth, cap, join, miterLimit)) {
        return true;
      }
      continue;
    }
    const pieces = dashPolyline(subpath.points, subpath.closed, dash, style.lineDashOffset);
    for (let j = 0; j < pieces.length; j++) {
      if (hitPolyline(pieces[j], false, point, halfWidth, cap, join, miterLimit)) return true;
    }
  }
  return false;
}
