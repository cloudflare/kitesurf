// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Queues Canvas 2D operations in JavaScript and flushes them to wasm-backed canvas surfaces.

import type * as Idl from "./idl/types.generated.js";
import { SVG_NS } from "./constants.js";
import { ksGlobal, ksGlobalByKey, dom, getDocumentUrl } from "./state.js";
import { getInternalState } from "./internal-state.js";
import { canvas2dCache, postMutationHooks } from "./registries.js";
import { DOMRectReadOnly } from "./element/rect.js";
import { finalizeInterface, idlInterfaceMeta, markBrandWrapped } from "./webidl.js";
import { ksInternals } from "./internals.js";
import { errorMessage } from "./util/strings.js";
import {
  isPointInPathOps,
  isPointInStrokeOps,
  normalizePutImageDataDirtyRect,
  parseIsPointInPathArgs,
  parseIsPointInStrokeArgs,
  parseRoundRectRadii,
  resolveImageDataCtorArgs,
  validateDrawImageArgs,
} from "./canvas2d-paths-pixels.js";

// Origin checks must not read URL intrinsics after page code can replace them.
const CanvasURL = URL;
const canvasUrlGetter = (name: "href" | "origin" | "protocol"): ((this: URL) => string) => {
  const getter = Object.getOwnPropertyDescriptor(CanvasURL.prototype, name)?.get;
  if (typeof getter !== "function") throw new Error(`URL ${name} getter unavailable`);
  return getter;
};
const canvasUrlHref = canvasUrlGetter("href");
const canvasUrlOrigin = canvasUrlGetter("origin");
const canvasUrlProtocol = canvasUrlGetter("protocol");

// The taint decision parses page-written attribute text, so it must not call a
// String member the page can replace: a replaced `String` or `toLowerCase` can
// otherwise turn a cross-origin candidate into a same-origin one.
const nativeApply = Reflect.apply;
const nativeCall = Function.prototype.call;
const nativeBind = Function.prototype.bind;
// `bind.call(bind, call)` with all three intrinsics captured at module load: the
// result invokes a method with its first argument as `this` and allocates no
// argument list, so later page replacements cannot intercept the call.
const uncurriedBinder = nativeApply(nativeBind, nativeBind, [nativeCall]) as (
  fn: unknown,
) => unknown;
function bindMethod<T>(fn: unknown): T {
  return uncurriedBinder(fn) as T;
}
const CanvasString = String;
const stringToLowerCase = bindMethod<(s: string) => string>(String.prototype.toLowerCase);
const stringCharCodeAt = bindMethod<(s: string, i: number) => number>(String.prototype.charCodeAt);
const stringSlice = bindMethod<(s: string, a: number, b: number) => string>(String.prototype.slice);
const regexpTest = bindMethod<(re: RegExp, s: string) => boolean>(RegExp.prototype.test);
const urlHref = bindMethod<(url: URL) => string>(canvasUrlHref);
const urlOrigin = bindMethod<(url: URL) => string>(canvasUrlOrigin);
const urlProtocol = bindMethod<(url: URL) => string>(canvasUrlProtocol);
// Enum membership runs on every setter call, so it must neither allocate nor
// reach a page-replaceable Array.prototype method.
const setHas = bindMethod<(set: ReadonlySet<string>, value: string) => boolean>(Set.prototype.has);

// Captured at shim init: page code shares this realm and can replace
// globalThis.DOMException with a class that drops the name, which would make a
// taint check throw something its caller does not recognise as a SecurityError.
const CanvasDOMException = ksGlobal.DOMException;

class PinnedRef<T extends object> {
  private _v: T;
  constructor(v: T) {
    this._v = v;
  }
  deref(): T {
    return this._v;
  }
}
const CtxWeakRef: new <T extends object>(v: T) => { deref(): T | undefined } =
  ksGlobal.WeakRef ?? PinnedRef;

const detachedDirty = new Set<{ deref(): CanvasHost | undefined }>();
postMutationHooks.push(() => {
  if (detachedDirty.size === 0) return;
  for (const ref of [...detachedDirty]) {
    const c = ref.deref();
    if (!c) {
      detachedDirty.delete(ref);
      continue;
    }
    if (!c.isConnected) continue;
    detachedDirty.delete(ref);
    try {
      c.__ks2dCtx?.__ksConnectedPush?.();
    } catch {}
  }
});

const PUSH_MIN_INTERVAL_MS = 66;

function pushMinIntervalMs(): number {
  const v = Number(ksInternals.canvasPushMs) | 0;
  return v > 0 ? v : PUSH_MIN_INTERVAL_MS;
}

const OP_QUEUE_HIGH_WATER = 8192;
const OP_QUEUE_FONT_HOLD_LIMIT_FACTOR = 4;

let fontHold: Promise<void> | null = null;
const heldPushes: Set<() => void> = new Set();

function noteOutlineDemand(): void {
  if (fontHold) return;
  let p: Promise<void> | null | undefined = null;
  try {
    p = ksInternals.demandFontOutlines?.();
  } catch {}
  if (p && typeof p.then === "function") {
    fontHold = p;
    const release = () => {
      fontHold = null;
      const retries = [...heldPushes];
      heldPushes.clear();
      for (const fn of retries) {
        try {
          fn();
        } catch {}
      }
    };
    p.then(release, release);
  }
}

// Mirrors page-script's NON_LATIN_SVG: codepoints outside the UA faces' guaranteed
// Latin, Greek/Cyrillic, punctuation and currency coverage need full outlines.
const NON_LATIN_TEXT = /[\u0530-\u1DFF\u1F00-\u1FFF\u2070-\u209F\u20D0-\u{10FFFF}]/u;

function batchHasTextOp(ops: CanvasOp[]): boolean {
  for (let i = 0; i < ops.length; i++) {
    const op = ops[i];
    if (op && (op.o === "fillText" || op.o === "strokeText")) return true;
  }
  return false;
}

function textNeedsNonLatinOutlines(text: string): boolean {
  return regexpTest(NON_LATIN_TEXT, text);
}

function firstNonLatinTextOpIndex(ops: CanvasOp[]): number {
  for (let i = 0; i < ops.length; i++) {
    const op = ops[i];
    if (!op || (op.o !== "fillText" && op.o !== "strokeText")) continue;
    const text = op.s;
    if (typeof text === "string" && textNeedsNonLatinOutlines(text)) return i;
  }
  return -1;
}

function bumpPaintNeutral(nodeId?: number): void {
  try {
    const cs = getInternalState();
    cs.mutationSeq = (cs.mutationSeq | 0) + 1;
    cs.lastMutationAt = Date.now();
    cs.paintNeutralSeq = (cs.paintNeutralSeq | 0) + 1;
    if (typeof nodeId === "number" && nodeId >= 0 && cs.damageNodes) {
      cs.damageNodes.add(nodeId | 0);
    }
  } catch {}
}

const MAX_IMAGE_DATA_PIXELS = 4096 * 4096;

// A page-supplied iterator can be infinite; the dash list is bounded so the
// conversion cannot hang or exhaust memory.
const MAX_DASH_SEGMENTS = 65536;

// The renderer clamps a canvas surface to 4096 per axis, so a pattern copy
// larger than that would be truncated. Those sources keep sampling live.
const MAX_PATTERN_SNAPSHOT_DIM = 4096;

// What the context hands back: the page's ImageData, or this record where
// the global is missing. Float16 pixel data is a half-float per component
// instead of a byte, so the array type is the union of both representations.
type ImageDataLike = {
  readonly width: number;
  readonly height: number;
  readonly data: Uint8ClampedArray | Float16Pixels;
  readonly colorSpace?: string;
};

// The half-float view of an `rgba-float16` ImageData: one 0..1 component per
// entry, four per pixel.
type Float16Pixels = { readonly length: number; [index: number]: number };

type TextMetricsLike = {
  width: number;
  actualBoundingBoxLeft: number;
  actualBoundingBoxRight: number;
  actualBoundingBoxAscent: number;
  actualBoundingBoxDescent: number;
  fontBoundingBoxAscent: number;
  fontBoundingBoxDescent: number;
  emHeightAscent: number;
  emHeightDescent: number;
  hangingBaseline: number;
  ideographicBaseline: number;
  alphabeticBaseline: number;
};

// One shaped cluster as the renderer reports it: UTF-16 text range, pen
// position and advance in text space, and the glyph ink box. `x`/`width`
// include the letter and word spacing that follows the cluster.
type EngineTextCluster = {
  start: number;
  end: number;
  x: number;
  width: number;
  inkLeft: number;
  inkRight: number;
  inkAscent: number;
  inkDescent: number;
  ink: boolean;
  rtl: boolean;
};

type TextClusterLike = {
  x: number;
  y: number;
  start: number;
  end: number;
  align: string;
  baseline: string;
};

type TextClusterOptions = {
  align?: string;
  baseline?: string;
  x?: number;
  y?: number;
};

// The context state at measure time, plus the renderer's cluster table. The
// range methods only read this table: a query never re-shapes the text.
type TextMetricsData = {
  text: string;
  // The context's raw `textAlign` is what a cluster reports; the resolved
  // left/right/center value is what positions it against the text origin.
  align: string;
  resolvedAlign: "left" | "right" | "center";
  baseline: string;
  direction: "ltr" | "rtl";
  width: number;
  ascent: number;
  descent: number;
  hanging: number;
  ideographic: number;
  inkDelta: number;
  clusters: EngineTextCluster[];
};

const textMetricsData = new WeakMap<object, TextMetricsData>();
const clusterState = new WeakMap<
  object,
  {
    metrics: TextMetricsImpl;
    cluster: EngineTextCluster;
    x: number;
    y: number;
    align: string;
    baseline: string;
  }
>();

function clusterNumber(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

// The engine's per-baseline offset from the alphabetic baseline, with y up:
// `top` sits at the ascent, `bottom` at minus the descent. These are the same
// values the renderer uses to place text, so cluster y matches drawn pixels.
function fontBaselineOffset(baseline: string, d: TextMetricsData): number {
  switch (baseline) {
    case "top":
      return d.ascent;
    case "hanging":
      return d.hanging;
    case "middle":
      return (d.ascent - d.descent) / 2;
    case "bottom":
      return -d.descent;
    case "ideographic":
      return d.ideographic;
    default:
      return 0;
  }
}

// The positive distance from the text's left edge to the alignment anchor.
function alignOffset(width: number, align: string, direction: "ltr" | "rtl"): number {
  switch (align) {
    case "right":
      return width;
    case "center":
      return width / 2;
    case "left":
      return 0;
    case "start":
      return direction === "rtl" ? width : 0;
    case "end":
      return direction === "rtl" ? 0 : width;
    default:
      return 0;
  }
}

// The renderer's align shift is the offset from the anchor back to the text's
// left edge, so it is the negated anchor offset.
function alignShift(width: number, align: "left" | "right" | "center"): number {
  switch (align) {
    case "right":
      return -width;
    case "center":
      return -width / 2;
    default:
      return 0;
  }
}

// `[EnforceRange] unsigned long`: negative and non-finite inputs are a
// TypeError, not the silent wrap a plain WebIDL conversion would produce.
function unsignedIndex(value: unknown, name: string): number {
  if (typeof value === "bigint") throw new TypeError(`${name} must be a number`);
  const n = Number(value);
  if (!Number.isFinite(n) || n < 0) {
    throw new TypeError(`${name} must be a non-negative integer`);
  }
  return Math.trunc(n);
}

function checkRange(start: number, end: number, length: number, allowReversed: boolean): void {
  if (start > length || end > length) throw domExc("index out of range", "IndexSizeError");
  if (!allowReversed && start > end) {
    throw domExc("start is after end", "IndexSizeError");
  }
}

// The x coordinate of a text index in visual order, used for the zero-width
// rectangle of a reversed selection range.
function indexPosition(clusters: EngineTextCluster[], index: number): number {
  for (const cluster of clusters) {
    if (index >= cluster.start && index < cluster.end) {
      const length = cluster.end - cluster.start;
      return cluster.x + (length > 0 ? (cluster.width * (index - cluster.start)) / length : 0);
    }
  }
  if (clusters.length > 0 && index >= clusters[clusters.length - 1].end) {
    const last = clusters[clusters.length - 1];
    return last.x + last.width;
  }
  return 0;
}

// TextMetrics has no constructor, and its attributes are prototype getters, so
// the values live beside the instance instead of on it. The bound accessors
// keep a page-replaced WeakMap.prototype.get from seeing them.
const TEXT_METRICS_TOKEN = Symbol("kitesurfTextMetrics");
const textMetricsValues = new WeakMap<object, TextMetricsLike>();
const textMetricsValuesGet = textMetricsValues.get.bind(textMetricsValues);
const textMetricsValuesSet = textMetricsValues.set.bind(textMetricsValues);

function textMetricsValue(self: unknown): TextMetricsLike {
  const value = typeof self === "object" && self !== null ? textMetricsValuesGet(self) : undefined;
  if (!value) throw new TypeError("Illegal invocation");
  return value;
}

export class TextMetricsImpl implements Idl.TextMetrics {
  constructor(token?: symbol, metrics?: TextMetricsLike, data?: TextMetricsData) {
    if (token !== TEXT_METRICS_TOKEN || !metrics || !data) {
      throw new TypeError("Illegal constructor");
    }
    textMetricsValuesSet(this, metrics);
    textMetricsData.set(this, data);
  }

  get width(): number {
    return textMetricsValue(this).width;
  }
  get actualBoundingBoxLeft(): number {
    return textMetricsValue(this).actualBoundingBoxLeft;
  }
  get actualBoundingBoxRight(): number {
    return textMetricsValue(this).actualBoundingBoxRight;
  }
  get actualBoundingBoxAscent(): number {
    return textMetricsValue(this).actualBoundingBoxAscent;
  }
  get actualBoundingBoxDescent(): number {
    return textMetricsValue(this).actualBoundingBoxDescent;
  }
  get fontBoundingBoxAscent(): number {
    return textMetricsValue(this).fontBoundingBoxAscent;
  }
  get fontBoundingBoxDescent(): number {
    return textMetricsValue(this).fontBoundingBoxDescent;
  }
  get emHeightAscent(): number {
    return textMetricsValue(this).emHeightAscent;
  }
  get emHeightDescent(): number {
    return textMetricsValue(this).emHeightDescent;
  }
  get hangingBaseline(): number {
    return textMetricsValue(this).hangingBaseline;
  }
  get alphabeticBaseline(): number {
    return textMetricsValue(this).alphabeticBaseline;
  }
  get ideographicBaseline(): number {
    return textMetricsValue(this).ideographicBaseline;
  }

  getTextClusters(
    startOrOptions?: number | TextClusterOptions,
    end?: number,
    options?: TextClusterOptions,
  ): TextClusterLike[] {
    const d = textMetricsData.get(this);
    if (!d) return [];
    let start = 0;
    let stop = d.text.length;
    let opts = options;
    if (startOrOptions === null) {
      opts = {};
    } else if (typeof startOrOptions === "object") {
      opts = startOrOptions;
    } else if (startOrOptions !== undefined) {
      start = unsignedIndex(startOrOptions, "start");
      stop = unsignedIndex(end, "end");
      checkRange(start, stop, d.text.length, false);
    }
    const align = opts && typeof opts.align === "string" ? opts.align : d.align;
    const baseline = opts && typeof opts.baseline === "string" ? opts.baseline : d.baseline;
    const contextAlign = alignOffset(d.width, d.resolvedAlign, d.direction);
    const y = fontBaselineOffset(d.baseline, d) - fontBaselineOffset(baseline, d);
    const out: TextClusterLike[] = [];
    for (const cluster of d.clusters) {
      if (cluster.end <= start || cluster.start >= stop) continue;
      const x = cluster.x + alignOffset(cluster.width, align, d.direction) - contextAlign;
      const value: TextClusterLike = {
        x,
        y,
        start: cluster.start,
        end: cluster.end,
        align,
        baseline,
      };
      clusterState.set(value, { metrics: this, cluster, x, y, align, baseline });
      out.push(value);
    }
    return out;
  }

  getIndexFromOffset(offset: number): number {
    const d = textMetricsData.get(this);
    if (!d) return 0;
    const value = Number(offset);
    if (!Number.isFinite(value)) return 0;
    const position = value + alignOffset(d.width, d.resolvedAlign, d.direction);
    const visual = d.clusters.slice().sort((a, b) => a.x - b.x);
    let count = 0;
    for (const cluster of visual) {
      if (position < cluster.x) break;
      const inside =
        position < cluster.x + cluster.width || (cluster.width === 0 && position === cluster.x);
      if (inside) {
        if (position > cluster.x + cluster.width / 2) {
          count += cluster.end - cluster.start;
        }
        return d.direction === "rtl" ? d.text.length - count : count;
      }
      count += cluster.end - cluster.start;
    }
    return d.direction === "rtl" ? d.text.length - count : count;
  }

  getSelectionRects(start: number, end: number): DOMRectReadOnly[] {
    const d = textMetricsData.get(this);
    if (!d) return [];
    const from = unsignedIndex(start, "start");
    const to = unsignedIndex(end, "end");
    checkRange(from, to, d.text.length, true);
    const top = -d.ascent;
    const height = d.ascent + d.descent;
    const contextAlign = alignOffset(d.width, d.resolvedAlign, d.direction);
    const visual = d.clusters.slice().sort((a, b) => a.x - b.x);
    if (from > to) {
      return [new DOMRectReadOnly(indexPosition(visual, from) - contextAlign, top, 0, height)];
    }
    if (from === to) return [];
    const rects: DOMRectReadOnly[] = [];
    let run: { x0: number; x1: number; rtl: boolean } | null = null;
    for (const cluster of visual) {
      if (cluster.end <= from || cluster.start >= to) continue;
      const length = cluster.end - cluster.start;
      const charWidth = length > 0 ? cluster.width / length : 0;
      const localStart = Math.max(from, cluster.start) - cluster.start;
      const localEnd = Math.min(to, cluster.end) - cluster.start;
      const x0 = cluster.x + charWidth * localStart - contextAlign;
      const x1 = cluster.x + charWidth * localEnd - contextAlign;
      if (run && run.rtl === cluster.rtl && Math.abs(run.x1 - x0) < 0.5) {
        run.x1 = x1;
      } else {
        if (run) rects.push(new DOMRectReadOnly(run.x0, top, run.x1 - run.x0, height));
        run = { x0, x1, rtl: cluster.rtl };
      }
    }
    if (run) rects.push(new DOMRectReadOnly(run.x0, top, run.x1 - run.x0, height));
    return rects;
  }

  getActualBoundingBox(start: number, end: number): DOMRectReadOnly {
    const d = textMetricsData.get(this);
    if (!d) return new DOMRectReadOnly();
    const from = unsignedIndex(start, "start");
    const to = unsignedIndex(end, "end");
    checkRange(from, to, d.text.length, false);
    const shift = alignShift(d.width, d.resolvedAlign);
    let minX = Infinity;
    let maxX = -Infinity;
    let ascent = 0;
    let descent = 0;
    let found = false;
    for (const cluster of d.clusters) {
      if (cluster.end <= from || cluster.start >= to || !cluster.ink) continue;
      minX = Math.min(minX, cluster.inkLeft);
      maxX = Math.max(maxX, cluster.inkRight);
      ascent = Math.max(ascent, cluster.inkAscent);
      descent = Math.max(descent, cluster.inkDescent);
      found = true;
    }
    if (!found) {
      const left = -shift;
      const right = d.width + shift;
      return new DOMRectReadOnly(-left, -d.ascent, left + right, d.ascent + d.descent);
    }
    const left = -minX - shift;
    const right = maxX + d.inkDelta + shift;
    return new DOMRectReadOnly(-left, -ascent, left + right, ascent + descent);
  }
}

Object.defineProperty(TextMetricsImpl, "name", { value: "TextMetrics", configurable: true });

function parseEngineClusters(raw: unknown): EngineTextCluster[] {
  if (!Array.isArray(raw)) return [];
  const out: EngineTextCluster[] = [];
  for (const value of raw) {
    if (!isRecord(value)) continue;
    const start = Number(Reflect.get(value, "start"));
    const end = Number(Reflect.get(value, "end"));
    const x = Number(Reflect.get(value, "x"));
    const width = Number(Reflect.get(value, "width"));
    if (![start, end, x, width].every(Number.isFinite)) continue;
    out.push({
      start,
      end,
      x,
      width,
      inkLeft: clusterNumber(Reflect.get(value, "inkLeft")),
      inkRight: clusterNumber(Reflect.get(value, "inkRight")),
      inkAscent: clusterNumber(Reflect.get(value, "inkAscent")),
      inkDescent: clusterNumber(Reflect.get(value, "inkDescent")),
      ink: Reflect.get(value, "ink") === true,
      rtl: Reflect.get(value, "rtl") === true,
    });
  }
  return out;
}

// WebIDL `unrestricted double` conversion: BigInt and Symbol are TypeErrors
// rather than the silent 0 that Number(0n) would produce. Non-numeric values
// become NaN and the caller decides whether that is ignored.
function unrestrictedDouble(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("expected a number");
  }
  return Number(value);
}

// WebIDL numeric conversion keeps the sign of zero, but a canvas state getter
// must not report `-0` where the spec's default is positive zero.
function normalizeZero(n: number): number {
  return n === 0 ? 0 : n;
}

function isImageDataValue(
  value: unknown,
): value is { width: number; height: number; data: unknown } {
  if (typeof value !== "object" || value === null) return false;
  if (value instanceof ImageDataImpl) return true;
  const ID = ksGlobal.ImageData;
  if (typeof ID === "function" && value instanceof ID) return true;
  // structuredClone drops the page ImageData prototype while keeping its typed-array data
  // and colorSpace; reject plain records like { width, height, data: [255, ...] }.
  if (typeof Reflect.get(value, "colorSpace") !== "string") return false;
  const width = Reflect.get(value, "width");
  const height = Reflect.get(value, "height");
  if (
    typeof width !== "number" ||
    typeof height !== "number" ||
    !Number.isInteger(width) ||
    !Number.isInteger(height) ||
    width <= 0 ||
    height <= 0
  ) {
    return false;
  }
  const data = Reflect.get(value, "data");
  if (!ArrayBuffer.isView(data) || data instanceof DataView) return false;
  return Reflect.get(data, "length") === width * height * 4;
}

function makeImageData(
  width: number,
  height: number,
  data?: Uint8ClampedArray,
  settings?: unknown,
): ImageDataLike {
  if (width * height > MAX_IMAGE_DATA_PIXELS) {
    throw new RangeError("ImageData size exceeds the supported range");
  }
  // An internal allocation honours the requested pixel format; supplied bytes
  // keep the unorm8 representation they already have.
  if (!data && imageDataPixelFormat(settings) === "rgba-float16") {
    return new ImageDataImpl(width, height, settings);
  }
  const bytes = data ?? new Uint8ClampedArray(width * height * 4);
  const ID = ksGlobal.ImageData;
  if (typeof ID === "function" && ID !== ImageDataImpl) {
    try {
      const created: unknown = Reflect.construct(ID, [bytes, width, height, settings]);
      if (isRecord(created)) return created as ImageDataLike;
    } catch {}
  }
  return new ImageDataImpl(bytes, width, height, settings);
}

// `rgba-float16` data is not a byte array, so it is identified by shape: an
// indexable object with a length that is not a Uint8ClampedArray.
function isFloat16Pixels(value: unknown): value is Float16Pixels {
  return (
    typeof value === "object" &&
    value !== null &&
    !(value instanceof Uint8ClampedArray) &&
    typeof Reflect.get(value, "length") === "number"
  );
}

function imageDataPixelFormat(settings: unknown): "rgba-unorm8" | "rgba-float16" {
  if (!isRecord(settings)) return "rgba-unorm8";
  return Reflect.get(settings, "pixelFormat") === "rgba-float16" ? "rgba-float16" : "rgba-unorm8";
}

const VALID_COLOR_SPACES: ReadonlySet<string> = new Set([
  "srgb",
  "srgb-linear",
  "display-p3",
  "display-p3-linear",
]);

interface ImageDataState {
  width: number;
  height: number;
  data: Uint8ClampedArray | Float16Pixels;
  colorSpace: Idl.PredefinedColorSpace;
  pixelFormat: Idl.ImageDataPixelFormat;
}

// ImageData has no usable constructor and its attributes are prototype
// getters, so the pixels live beside the instance. The bound accessors keep a
// page-replaced WeakMap.prototype.get from observing them.
const imageDataStates = new WeakMap<object, ImageDataState>();
const imageDataStatesGet = imageDataStates.get.bind(imageDataStates);
const imageDataStatesSet = imageDataStates.set.bind(imageDataStates);

function imageDataState(self: unknown): ImageDataState {
  const state = typeof self === "object" && self !== null ? imageDataStatesGet(self) : undefined;
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

// Float16Array is not in the ES2022 lib, so the constructor is read from the
// global the runtime may or may not provide.
function float16Constructor(): ((length: number) => object) | null {
  const ctor: unknown = Reflect.get(globalThis, "Float16Array");
  return typeof ctor === "function" ? (ctor as (length: number) => object) : null;
}

function isFloat16ArrayInstance(value: unknown): value is Float16Pixels {
  const ctor = float16Constructor();
  return ctor !== null && value instanceof ctor;
}

// Without Float16Array the pixels keep the 0..1 float component range in a
// Float32Array, which is the same shape every float16 reader accepts.
function allocateFloat16Pixels(length: number): Float16Pixels {
  const ctor = float16Constructor();
  if (ctor) {
    try {
      const pixels: unknown = Reflect.construct(ctor, [length]);
      return pixels as Float16Pixels;
    } catch {}
  }
  return new Float32Array(length);
}

export class ImageDataImpl implements Idl.ImageData {
  constructor(_dataOrSw: unknown, _swOrSh: unknown, ..._rest: unknown[]) {
    // eslint-disable-next-line prefer-rest-params -- overload selection follows arguments.length.
    imageDataStatesSet(
      this,
      resolveImageDataCtorArgs(arguments, {
        isFloat16Array: isFloat16ArrayInstance,
        allocateFloat16: allocateFloat16Pixels,
        maxPixels: MAX_IMAGE_DATA_PIXELS,
        domExc,
      }),
    );
  }

  get width(): number {
    return imageDataState(this).width;
  }
  get height(): number {
    return imageDataState(this).height;
  }
  get data(): Uint8ClampedArray | Float16Pixels {
    return imageDataState(this).data;
  }
  get colorSpace(): Idl.PredefinedColorSpace {
    return imageDataState(this).colorSpace;
  }
  get pixelFormat(): Idl.ImageDataPixelFormat {
    return imageDataState(this).pixelFormat;
  }
}

Object.defineProperty(ImageDataImpl, "name", { value: "ImageData", configurable: true });

// The half-float representation of an `rgba-float16` ImageData, four 0..1
// components per pixel.
function makeFloat16ImageData(width: number, height: number): ImageDataLike {
  return new ImageDataImpl(width, height, { pixelFormat: "rgba-float16" });
}

// ImageData components as unorm8 bytes. Float16 components are 0..1, and a
// Uint8ClampedArray assignment clamps and rounds them to the surface range.
function imageDataBytes(image: {
  width: number;
  height: number;
  data: unknown;
}): Uint8ClampedArray {
  const data = image.data;
  if (data instanceof Uint8ClampedArray) return data;
  const bytes = new Uint8ClampedArray(image.width * image.height * 4);
  if (isFloat16Pixels(data)) {
    const count = Math.min(bytes.length, data.length);
    for (let i = 0; i < count; i++) bytes[i] = data[i] * 255;
  }
  return bytes;
}

// The canvas spec converts ImageData dimensions to `long` (truncate toward
// zero), takes the magnitude, and rejects non-finite values with a TypeError
// before the zero-size IndexSizeError check.
function imageDataDimension(value: unknown): number {
  if (typeof value === "bigint") throw new TypeError("ImageData dimensions must be numbers");
  const n = Number(value);
  if (!Number.isFinite(n)) throw new TypeError("ImageData dimensions must be finite");
  return Math.abs(Math.trunc(n));
}

function domExc(message: string, name: string): Error {
  try {
    return new CanvasDOMException(message, name);
  } catch {
    return Object.assign(new Error(message), { name });
  }
}

function serializeColor(v: unknown): string {
  try {
    return dom.canvasSerializeColor(String(v));
  } catch {
    return "";
  }
}

// fillStyle also accepts CSS Color objects ({r, g, b, a} in 0..1) and CSS
// Typed OM color values. The renderer takes CSS text, so both are serialized
// through it and stored as the canonical string the getter reports.
function plainColorObjectCss(v: object): string | null {
  const r = Reflect.get(v, "r");
  const g = Reflect.get(v, "g");
  const b = Reflect.get(v, "b");
  if (typeof r !== "number" || typeof g !== "number" || typeof b !== "number") return null;
  const to8 = (n: number): number => Math.round(Math.min(1, Math.max(0, n)) * 255);
  const rawAlpha = Reflect.get(v, "a");
  const alpha = typeof rawAlpha === "number" ? Math.min(1, Math.max(0, rawAlpha)) : 1;
  if (alpha >= 1) return `rgb(${to8(r)}, ${to8(g)}, ${to8(b)})`;
  return `rgba(${to8(r)}, ${to8(g)}, ${to8(b)}, ${alpha})`;
}

function isCurrentColorKeyword(text: string): boolean {
  return stringToLowerCase(text.trim()) === "currentcolor";
}

function currentColorCss(canvas: object | null): string | null {
  // A canvas outside a document, and a gradient stop with no element context,
  // resolve currentColor to opaque black.
  if (!canvas || !Reflect.get(canvas, "isConnected")) return "#000000";
  try {
    const gcs = ksGlobal.getComputedStyle;
    if (typeof gcs === "function") {
      const computed = Reflect.get(gcs(canvas), "color");
      if (typeof computed === "string" && computed) return serializeColor(computed) || null;
    }
  } catch {}
  return null;
}

// The canvas element's computed font size is the reference for `%` and `em`
// font sizes. A detached or unreadable element uses the canvas default of 10px.
function canvasFontSizePx(canvas: object | null): number {
  if (!canvas || !Reflect.get(canvas, "isConnected")) return 10;
  try {
    const gcs = ksGlobal.getComputedStyle;
    if (typeof gcs === "function") {
      const fontSize = Reflect.get(gcs(canvas), "fontSize");
      if (typeof fontSize === "string") {
        const px = Number.parseFloat(fontSize);
        if (Number.isFinite(px) && px > 0) return px;
      }
    }
  } catch {}
  return 10;
}

// The canvas element's computed line-height is the reference for `lh` font
// sizes. `normal` has no length, so it falls back to the element's font size.
function canvasLineHeightPx(canvas: object | null): number {
  if (!canvas || !Reflect.get(canvas, "isConnected")) return canvasFontSizePx(canvas);
  try {
    const gcs = ksGlobal.getComputedStyle;
    if (typeof gcs === "function") {
      const lineHeight = Reflect.get(gcs(canvas), "lineHeight");
      if (typeof lineHeight === "string") {
        const px = Number.parseFloat(lineHeight);
        if (Number.isFinite(px) && px > 0) return px;
      }
    }
  } catch {}
  return canvasFontSizePx(canvas);
}

// Replace a `currentcolor` token inside a colour expression (`color-mix()`,
// relative `rgb(from currentcolor ...)`) with the canvas element's computed
// colour before the renderer parses it. Plain `currentcolor` is handled by the
// caller; this only rewrites the keyword when it is embedded in another color.
function substituteCurrentColor(text: string, canvas: object | null): string {
  if (!/currentcolor/i.test(text)) return text;
  const current = currentColorCss(canvas);
  if (!current) return text;
  return text.replace(/currentcolor/gi, current);
}

// The CSS-text half of a colour assignment. `currentcolor` resolves against the
// canvas element's computed color before serialization: the keyword check runs
// first because serializing it would fail and the assignment would silently
// keep the previous style.
function parseCssColorString(text: string, canvas: object | null): string | null {
  if (isCurrentColorKeyword(text)) return currentColorCss(canvas) || serializeColor(text) || null;
  return serializeColor(substituteCurrentColor(text, canvas)) || null;
}

// WebIDL `DOMString` conversion: a Symbol is a TypeError, and every other value
// runs its own toString(). A throwing toString() is the caller's TypeError.
function webidlString(v: unknown): string {
  if (typeof v === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return CanvasString(v);
}

function styleColorCss(v: unknown, canvas: object | null): string | null {
  if (typeof v === "string") return parseCssColorString(v, canvas);
  if (typeof v === "object" && v !== null) {
    const plain = plainColorObjectCss(v);
    if (plain !== null) return serializeColor(plain) || null;
  }
  return parseCssColorString(webidlString(v), canvas);
}

type CanvasGradientSpec = {
  k: "linear" | "radial" | "conic";
  v: number[];
  stops: Array<[number, string]>;
};

type CanvasPatternSpec = {
  k: "pattern";
  id: number;
  rep: string;
  oc?: boolean;
};

type CanvasStyleSpec = { k: "color"; c: string } | CanvasGradientSpec | CanvasPatternSpec;

type CanvasOp = {
  o: string;
  a?: number[];
  s?: string;
  g?: CanvasStyleSpec;
  id?: number;
  oc?: boolean;
  // Intrinsic size of a canvas source, so a context-less canvas can still be
  // drawn as the transparent black bitmap it represents.
  sw?: number;
  sh?: number;
  // A gradient style queued by reference: its stops are read at flush time, so
  // addColorStop() after the assignment still affects the next draw.
  grad?: CanvasGradientShim;
};

type CanvasImageSource =
  | { id: number; kind: "canvas" }
  | { id: number; kind: "img"; oc: boolean; src: string }
  | { id: number; kind: "svgimage" };

// Captured before page script runs, which can replace JSON.stringify or add toJSON, push or
// iterator methods to a prototype. Serialization walks these private copies, so a page hook
// never receives a queued operation.
const stringifyBatch = JSON.stringify;
const ownKeys = Object.keys;
const ownDescriptor = Object.getOwnPropertyDescriptor;
const createObject = Object.create;
const setPrototype = Object.setPrototypeOf;
const defineProperty = Object.defineProperty;
const isArray = Array.isArray;
const MAX_BATCH_DEPTH = 32;

function snapshotBatchValue(value: unknown, depth = 0): unknown {
  if (value === null || typeof value !== "object") return value;
  if (depth > MAX_BATCH_DEPTH) throw new TypeError("canvas operation is too deep");
  // Both copies have a null prototype, so plain assignment cannot reach a page
  // setter on Object.prototype or Array.prototype.
  const copy = (isArray(value) ? setPrototype([], null) : createObject(null)) as Record<
    string,
    unknown
  >;
  const keys = ownKeys(value);
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    const descriptor = ownDescriptor(value, key);
    if (!descriptor || !("value" in descriptor)) {
      throw new TypeError("canvas operation contains an accessor");
    }
    // A function value could only be a page-installed hook such as toJSON.
    if (typeof descriptor.value === "function") continue;
    copy[key] = snapshotBatchValue(descriptor.value, depth + 1);
  }
  return copy;
}

// Sets a flag as an own data property, so an Object.prototype setter for the
// name cannot receive the operation or swallow the flag.
function defineFlag<T extends object>(target: T, name: string, value: boolean): T {
  defineProperty(target, name, {
    value,
    enumerable: true,
    configurable: true,
    writable: true,
  });
  return target;
}

// Appends without Array.prototype.push, which a page can replace and observe the private array.
function appendPrivate<T>(array: T[], value: T): void {
  defineProperty(array, array.length, {
    value,
    enumerable: true,
    configurable: true,
    writable: true,
  });
}

// Keep operation metadata private so page properties cannot forge renderer input.
const gradientSpecs = new WeakMap<object, CanvasGradientSpec>();
const gradientGet = gradientSpecs.get.bind(gradientSpecs);
const gradientSet = gradientSpecs.set.bind(gradientSpecs);
const patternSpecs = new WeakMap<object, CanvasPatternSpec>();
const patternGet = patternSpecs.get.bind(patternSpecs);
const patternSet = patternSpecs.set.bind(patternSpecs);
// A pattern's pixel snapshot is a hidden canvas. Retaining it through the
// pattern keeps the surface registry from dropping the pixels the spec id
// points at once the element is otherwise unreachable.
const patternSnapshots = new WeakMap<object, object>();

// An OffscreenCanvas draws from a private backing canvas. The registration keeps
// that id out of the page object: the source resolvers read it from here.
const offscreenBackings = new WeakMap<object, CanvasHost>();
const offscreenBackingGet = offscreenBackings.get.bind(offscreenBackings);
const offscreenBackingSet = offscreenBackings.set.bind(offscreenBackings);

function resolveCanvasSource(value: unknown): unknown {
  return typeof value === "object" && value !== null
    ? (offscreenBackingGet(value) ?? value)
    : value;
}

// A gradient style op carries the gradient object until the batch is flushed.
function resolveGradientOp(op: CanvasOp): CanvasOp {
  const grad = op.grad;
  if (!grad) return op;
  const spec = gradientGet(grad);
  const out: CanvasOp = { o: op.o };
  if (spec) {
    const stops: CanvasGradientSpec["stops"] = [];
    for (let i = 0; i < spec.stops.length; i++) appendPrivate(stops, spec.stops[i]);
    out.g = { ...spec, stops };
  }
  return out;
}

// Neither interface has a constructor; the context passes this.
const CANVAS_STYLE_TOKEN = Symbol("kitesurfCanvasStyle");

export class CanvasGradientShim implements Idl.CanvasGradient {
  constructor(token: symbol, spec: CanvasGradientSpec) {
    if (token !== CANVAS_STYLE_TOKEN) throw new TypeError("Illegal constructor");
    gradientSet(this, spec);
  }
  addColorStop(offset: number, color: string): void {
    const off = unrestrictedDouble(offset);
    if (!Number.isFinite(off)) throw new TypeError("offset must be finite");
    if (!(off >= 0 && off <= 1)) {
      throw domExc("offset out of range", "IndexSizeError");
    }
    // A gradient stop has no element to resolve currentColor against, so the
    // keyword resolves to opaque black.
    const css = styleColorCss(String(color), null);
    if (!css) throw domExc("invalid color", "SyntaxError");
    const spec = gradientGet(this);
    if (!spec) throw new TypeError("Illegal invocation");
    appendPrivate(spec.stops, [off, css]);
  }
}

// DOMMatrix2DInit carries both the short and long member names; supplying
// both with different values is a TypeError, as the dictionary conversion
// requires.
const MATRIX2D_ALIASES: ReadonlyArray<readonly [string, string]> = [
  ["a", "m11"],
  ["b", "m12"],
  ["c", "m21"],
  ["d", "m22"],
  ["e", "m41"],
  ["f", "m42"],
];

// A dictionary member holds the same value when both aliases are supplied, and
// `NaN` equals itself for that comparison even though `===` says otherwise.
function sameMatrixComponent(a: number, b: number): boolean {
  return a === b || (Number.isNaN(a) && Number.isNaN(b));
}

function validateMatrix2DInit(transform: unknown): void {
  if (transform === undefined || transform === null) return;
  // A function is an object for WebIDL dictionary conversion.
  if (typeof transform !== "object" && typeof transform !== "function") {
    throw new TypeError("transform must be a DOMMatrix2DInit");
  }
  for (let i = 0; i < MATRIX2D_ALIASES.length; i++) {
    const shortRaw = Reflect.get(transform, MATRIX2D_ALIASES[i][0]);
    const longRaw = Reflect.get(transform, MATRIX2D_ALIASES[i][1]);
    const shortVal = shortRaw !== undefined ? unrestrictedDouble(shortRaw) : undefined;
    const longVal = longRaw !== undefined ? unrestrictedDouble(longRaw) : undefined;
    if (
      shortVal !== undefined &&
      longVal !== undefined &&
      !sameMatrixComponent(shortVal, longVal)
    ) {
      throw new TypeError("conflicting matrix members");
    }
  }
}

// The 2D matrix a DOMMatrix2DInit describes: each short member wins over its
// long alias, an absent member keeps the identity default.
function parseMatrix2DInit(transform: unknown): number[] {
  if (transform === undefined || transform === null) {
    return [1, 0, 0, 1, 0, 0];
  }
  validateMatrix2DInit(transform);
  const obj = transform as object;
  const read = (short: string, long: string, dflt: number): number => {
    const shortRaw = Reflect.get(obj, short);
    if (shortRaw !== undefined) return unrestrictedDouble(shortRaw);
    const longRaw = Reflect.get(obj, long);
    if (longRaw !== undefined) return unrestrictedDouble(longRaw);
    return dflt;
  };
  return [
    read("a", "m11", 1),
    read("b", "m12", 0),
    read("c", "m21", 0),
    read("d", "m22", 1),
    read("e", "m41", 0),
    read("f", "m42", 0),
  ];
}

export class CanvasPatternShim implements Idl.CanvasPattern {
  constructor(token: symbol, spec: CanvasPatternSpec) {
    if (token !== CANVAS_STYLE_TOKEN) throw new TypeError("Illegal constructor");
    patternSet(this, spec);
  }
  setTransform(transform?: Idl.DOMMatrix2DInit): void {
    validateMatrix2DInit(transform);
    /* accepted, not applied */
  }
}

const LINE_CAPS: ReadonlySet<string> = new Set(["butt", "round", "square"]);
const LINE_JOINS: ReadonlySet<string> = new Set(["miter", "round", "bevel"]);
const TEXT_ALIGNS: ReadonlySet<string> = new Set(["start", "end", "left", "right", "center"]);
const TEXT_BASELINES: ReadonlySet<string> = new Set([
  "alphabetic",
  "top",
  "hanging",
  "middle",
  "ideographic",
  "bottom",
]);
const COMPOSITES: ReadonlySet<string> = new Set([
  "source-over",
  "source-in",
  "source-out",
  "source-atop",
  "destination-over",
  "destination-in",
  "destination-out",
  "destination-atop",
  "lighter",
  "copy",
  "clear",
  "xor",
  "multiply",
  "screen",
  "overlay",
  "darken",
  "lighten",
  "color-dodge",
  "color-burn",
  "hard-light",
  "soft-light",
  "difference",
  "exclusion",
  "hue",
  "saturation",
  "color",
  "luminosity",
]);
const IMAGE_SMOOTHING_QUALITIES: ReadonlySet<string> = new Set(["low", "medium", "high"]);
const FONT_KERNINGS: ReadonlySet<string> = new Set(["auto", "normal", "none"]);
const FONT_STRETCH_VALUES: ReadonlySet<string> = new Set([
  "ultra-condensed",
  "extra-condensed",
  "condensed",
  "semi-condensed",
  "normal",
  "semi-expanded",
  "expanded",
  "extra-expanded",
  "ultra-expanded",
]);
const FONT_VARIANT_CAPS_VALUES: ReadonlySet<string> = new Set([
  "normal",
  "small-caps",
  "all-small-caps",
  "petite-caps",
  "all-petite-caps",
  "unicase",
  "titling-caps",
]);
const TEXT_RENDERINGS: ReadonlySet<string> = new Set([
  "auto",
  "optimizeSpeed",
  "optimizeLegibility",
  "geometricPrecision",
]);
const DIRECTIONS: ReadonlySet<string> = new Set(["ltr", "rtl", "inherit"]);
const REPETITIONS: ReadonlySet<string> = new Set(["repeat", "repeat-x", "repeat-y", "no-repeat"]);

interface CanvasState {
  fillStyle: string | CanvasGradientShim | CanvasPatternShim;
  strokeStyle: string | CanvasGradientShim | CanvasPatternShim;
  filter: string;
  globalAlpha: number;
  globalCompositeOperation: string;
  lineWidth: number;
  lineCap: string;
  lineJoin: string;
  miterLimit: number;
  lineDash: number[];
  lineDashOffset: number;
  shadowColor: string;
  shadowBlur: number;
  shadowOffsetX: number;
  shadowOffsetY: number;
  font: string;
  textAlign: string;
  textBaseline: string;
  imageSmoothingEnabled: boolean;
  imageSmoothingQuality: string;
  letterSpacing: string;
  wordSpacing: string;
  fontKerning: string;
  fontStretch: string;
  fontVariantCaps: string;
  textRendering: string;
  direction: string;
  lang: string;
  transform: number[];
}

function defaultState(): CanvasState {
  return {
    fillStyle: "#000000",
    strokeStyle: "#000000",
    filter: "none",
    globalAlpha: 1,
    globalCompositeOperation: "source-over",
    lineWidth: 1,
    lineCap: "butt",
    lineJoin: "miter",
    miterLimit: 10,
    lineDash: [] as number[],
    lineDashOffset: 0,
    shadowColor: "rgba(0, 0, 0, 0)",
    shadowBlur: 0,
    shadowOffsetX: 0,
    shadowOffsetY: 0,
    font: "10px sans-serif",
    textAlign: "start",
    textBaseline: "alphabetic",
    imageSmoothingEnabled: true,
    imageSmoothingQuality: "low",
    letterSpacing: "0px",
    wordSpacing: "0px",
    fontKerning: "auto",
    fontStretch: "normal",
    fontVariantCaps: "normal",
    textRendering: "auto",
    direction: "inherit",
    lang: "inherit",
    transform: [1, 0, 0, 1, 0, 0],
  };
}

const CANVAS_FILTER_FUNCTIONS: ReadonlySet<string> = new Set([
  "blur",
  "brightness",
  "contrast",
  "drop-shadow",
  "grayscale",
  "hue-rotate",
  "invert",
  "opacity",
  "saturate",
  "sepia",
  "url",
]);

// The canvas `filter` attribute takes a CSS filter list. The scan is linear, so
// a long page-supplied value cannot make the setter backtrack.
function isValidCanvasFilter(text: string): boolean {
  const lower = stringToLowerCase(text.trim());
  if (lower === "none") return true;
  const length = lower.length;
  let i = 0;
  let count = 0;
  while (i < length) {
    while (i < length && isCssWhitespaceCode(stringCharCodeAt(lower, i))) i++;
    if (i >= length) break;
    const nameStart = i;
    while (i < length) {
      const code = stringCharCodeAt(lower, i);
      const isIdent =
        (code >= 97 && code <= 122) || (code >= 48 && code <= 57) || code === 45 || code === 95;
      if (!isIdent) break;
      i++;
    }
    if (i === nameStart) return false;
    if (!setHas(CANVAS_FILTER_FUNCTIONS, stringSlice(lower, nameStart, i))) return false;
    if (stringCharCodeAt(lower, i) !== 40) return false;
    i++;
    const bodyStart = i;
    let depth = 1;
    while (i < length) {
      const code = stringCharCodeAt(lower, i);
      if (code === 40) {
        depth++;
      } else if (code === 41) {
        depth--;
        if (depth === 0) break;
      }
      i++;
    }
    if (depth !== 0) return false;
    if (stringSlice(lower, bodyStart, i).trim() === "") return false;
    i++;
    count++;
  }
  return count > 0;
}

const CSS_LENGTH_UNITS: ReadonlySet<string> = new Set([
  "px",
  "pt",
  "pc",
  "in",
  "cm",
  "mm",
  "q",
  "em",
  "rem",
  "ex",
  "ch",
  "cap",
  "ic",
  "lh",
  "rlh",
  "vw",
  "vh",
  "vmin",
  "vmax",
  "vb",
  "vi",
  "svw",
  "svh",
  "svi",
  "svb",
  "svmin",
  "svmax",
  "lvw",
  "lvh",
  "lvi",
  "lvb",
  "lvmin",
  "lvmax",
  "dvw",
  "dvh",
  "dvi",
  "dvb",
  "dvmin",
  "dvmax",
  "cqw",
  "cqh",
  "cqi",
  "cqb",
  "cqmin",
  "cqmax",
]);

// Canonicalizes a CSS length: lowercase units, a normalized number, and a
// bare zero as 0px. Anything else is not a length the canvas accepts.
function normalizeCssLength(
  text: string,
  allowNegative: boolean,
  allowPercentage: boolean,
): string | null {
  const s = stringToLowerCase(text.trim());
  const m = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)([a-z%]+)$/.exec(s);
  if (!m) {
    return /^[+-]?(?:\d+\.?\d*|\.\d+)$/.test(s) && Number(s) === 0 ? "0px" : null;
  }
  const unit = m[2];
  if (unit === "%" ? !allowPercentage : !setHas(CSS_LENGTH_UNITS, unit)) return null;
  const n = Number(m[1]);
  if (!Number.isFinite(n) || (!allowNegative && n < 0)) return null;
  return n + unit;
}

function parseCssSpacing(v: unknown, allowPercentage: boolean): string | null {
  return normalizeCssLength(String(v), true, allowPercentage);
}

const FONT_SIZE_KEYWORDS: ReadonlySet<string> = new Set([
  "xx-small",
  "x-small",
  "small",
  "medium",
  "large",
  "x-large",
  "xx-large",
  "xxx-large",
  "smaller",
  "larger",
]);

const FONT_STYLES: ReadonlySet<string> = new Set(["italic", "oblique"]);
const FONT_VARIANTS: ReadonlySet<string> = new Set(["small-caps"]);
const FONT_STRETCHES: ReadonlySet<string> = new Set([
  "ultra-condensed",
  "extra-condensed",
  "condensed",
  "semi-condensed",
  "semi-expanded",
  "expanded",
  "extra-expanded",
  "ultra-expanded",
]);
const GENERIC_FAMILIES: ReadonlySet<string> = new Set([
  "serif",
  "sans-serif",
  "cursive",
  "fantasy",
  "monospace",
  "system-ui",
  "ui-serif",
  "ui-sans-serif",
  "ui-monospace",
  "ui-rounded",
  "math",
  "emoji",
  "fangsong",
]);
const CSS_WIDE_KEYWORDS: ReadonlySet<string> = new Set([
  "inherit",
  "initial",
  "unset",
  "revert",
  "revert-layer",
]);

function isFontWeight(token: string): boolean {
  if (token === "bold" || token === "bolder" || token === "lighter") return true;
  return /^\d{1,4}$/.test(token) && Number(token) >= 1 && Number(token) <= 1000;
}

// `%`, `em`, `lh` and `rlh` sizes are relative to the canvas element, so the
// stored value keeps the used pixel size. `lh`/`rlh` use the computed
// line-height the caller supplies; `rem` is not relative to the element and
// stays an absolute length.
function resolveRelativeFontSize(
  length: string,
  getBasePx: () => number,
  getLineHeightPx: () => number = getBasePx,
): string {
  let factor: number;
  let basePx: number;
  if (stringSlice(length, length.length - 1, length.length) === "%") {
    factor = Number(stringSlice(length, 0, length.length - 1)) / 100;
    basePx = getBasePx();
  } else if (
    stringSlice(length, length.length - 2, length.length) === "em" &&
    stringSlice(length, length.length - 3, length.length) !== "rem"
  ) {
    factor = Number(stringSlice(length, 0, length.length - 2));
    basePx = getBasePx();
  } else if (stringSlice(length, length.length - 3, length.length) === "rlh") {
    factor = Number(stringSlice(length, 0, length.length - 3));
    basePx = getLineHeightPx();
  } else if (stringSlice(length, length.length - 2, length.length) === "lh") {
    factor = Number(stringSlice(length, 0, length.length - 2));
    basePx = getLineHeightPx();
  } else {
    return length;
  }
  if (!Number.isFinite(factor) || factor < 0) return length;
  return factor * basePx + "px";
}

function parseFontSize(
  text: string,
  getBasePx: () => number,
  getLineHeightPx?: () => number,
): string | null {
  const s = stringToLowerCase(text.trim());
  if (setHas(FONT_SIZE_KEYWORDS, s)) return s;
  const length = normalizeCssLength(s, false, true);
  return length === null ? null : resolveRelativeFontSize(length, getBasePx, getLineHeightPx);
}

function parseLineHeight(text: string): string | null {
  const s = stringToLowerCase(text.trim());
  if (s === "normal") return s;
  if (/^[+]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?$/.test(s)) {
    const n = Number(s);
    return Number.isFinite(n) && n >= 0 ? s : null;
  }
  return normalizeCssLength(s, false, true);
}

function parseFontSizeToken(
  token: string,
  getBasePx: () => number,
  getLineHeightPx?: () => number,
): string | null {
  const slash = token.indexOf("/");
  if (slash < 0) return parseFontSize(token, getBasePx, getLineHeightPx);
  const size = parseFontSize(stringSlice(token, 0, slash), getBasePx, getLineHeightPx);
  if (size === null) return null;
  const lineHeight = stringSlice(token, slash + 1, token.length);
  return lineHeight !== "" && parseLineHeight(lineHeight) !== null ? size : null;
}

function isCssWhitespaceCode(code: number): boolean {
  return code === 9 || code === 10 || code === 12 || code === 13 || code === 32;
}

function nextFontToken(input: string, start: number): { token: string; end: number } | null {
  const len = input.length;
  let i = start;
  while (i < len && isCssWhitespaceCode(stringCharCodeAt(input, i))) i++;
  if (i >= len) return null;
  const begin = i;
  let quote = 0;
  while (i < len) {
    const code = stringCharCodeAt(input, i);
    if (quote) {
      if (code === 92) {
        i += 2;
        continue;
      }
      if (code === quote) quote = 0;
      i++;
      continue;
    }
    if (code === 34 || code === 39) {
      quote = code;
      i++;
      continue;
    }
    if (isCssWhitespaceCode(code)) break;
    i++;
  }
  return { token: stringSlice(input, begin, i), end: i };
}

function normalizeFontFamily(raw: string): string | null {
  const family = raw.trim().replace(/\s+/g, " ");
  if (!family) return null;
  const lower = stringToLowerCase(family);
  if (setHas(CSS_WIDE_KEYWORDS, lower) || lower === "default") return null;
  if (setHas(GENERIC_FAMILIES, lower)) return lower;
  const first = stringCharCodeAt(family, 0);
  if (first === 34 || first === 39) {
    const quote = first === 34 ? '"' : "'";
    return family.length >= 2 && stringSlice(family, family.length - 1, family.length) === quote
      ? family
      : null;
  }
  // An unquoted CSS <ident> may start with `-`, `_` or a letter and may contain
  // non-ASCII characters, so `16px 宋体` names a family instead of being dropped.
  if (
    !/^-?[A-Za-z_\u0080-\u{10FFFF}][A-Za-z0-9_\-\u0080-\u{10FFFF}]*(?: -?[A-Za-z_\u0080-\u{10FFFF}][A-Za-z0-9_\-\u0080-\u{10FFFF}]*)*$/u.test(
      family,
    )
  )
    return null;
  return family;
}

function parseFontFamily(text: string): string | null {
  const families: string[] = [];
  let start = 0;
  let quote = 0;
  for (let i = 0; i <= text.length; i++) {
    const code = i < text.length ? stringCharCodeAt(text, i) : 44;
    if (quote) {
      if (code === 92) {
        i++;
        continue;
      }
      if (code === quote) quote = 0;
      continue;
    }
    if (code === 34 || code === 39) {
      quote = code;
      continue;
    }
    if (code !== 44) continue;
    const family = normalizeFontFamily(stringSlice(text, start, i));
    if (family === null) return null;
    families.push(family);
    start = i + 1;
  }
  if (quote !== 0) return null;
  return families.length > 0 ? families.join(", ") : null;
}

// Canonicalizes the font shorthand: validates the size and family, normalizes
// case and whitespace, and drops default style/variant/weight/line-height.
function parseFontShorthand(
  value: unknown,
  getBasePx: () => number = () => 10,
  getLineHeightPx?: () => number,
): string | null {
  const text = String(value).trim();
  if (!text || /[;{}]/.test(text)) return null;

  let style = "normal";
  let variant = "normal";
  let weight = "normal";
  let stretch = "normal";
  let size: string | null = null;
  let familyStart = -1;
  let pos = 0;

  while (true) {
    const next = nextFontToken(text, pos);
    if (!next) break;
    const lower = stringToLowerCase(next.token);
    if (lower === "normal") {
      pos = next.end;
      continue;
    }
    const parsedSize = parseFontSizeToken(next.token, getBasePx, getLineHeightPx);
    if (parsedSize !== null) {
      size = parsedSize;
      familyStart = next.end;
      break;
    }
    if (setHas(CSS_WIDE_KEYWORDS, lower)) return null;
    if (setHas(FONT_STYLES, lower)) {
      style = lower;
    } else if (setHas(FONT_VARIANTS, lower)) {
      variant = lower;
    } else if (setHas(FONT_STRETCHES, lower)) {
      stretch = lower;
    } else if (isFontWeight(lower)) {
      weight = lower;
    } else {
      return null;
    }
    pos = next.end;
  }

  if (size === null || familyStart < 0) return null;
  const family = parseFontFamily(stringSlice(text, familyStart, text.length).trim());
  if (family === null) return null;

  const parts: string[] = [];
  if (style !== "normal") parts.push(style);
  if (variant !== "normal") parts.push(variant);
  if (weight !== "normal" && weight !== "400") parts.push(weight);
  if (stretch !== "normal") parts.push(stretch);
  parts.push(size);
  parts.push(family);
  return parts.join(" ");
}

function fillRule(v: unknown): "evenodd" | "nonzero" {
  return v === "evenodd" ? "evenodd" : "nonzero";
}

// JSON.stringify turns NaN and Infinity into null, and the renderer drops a
// whole batch that carries a non-finite coordinate. Every path and rectangle
// argument is converted, then non-finite calls are ignored before any
// negative-radius check, matching the canvas algorithm.
function allFinite(values: number[]): boolean {
  for (let i = 0; i < values.length; i++) {
    if (!Number.isFinite(values[i])) return false;
  }
  return true;
}

function pathBuilders(emit: (op: CanvasOp) => void) {
  return {
    closePath() {
      emit({ o: "closePath" });
    },
    moveTo(x: number, y: number) {
      const a = [Number(x), Number(y)];
      if (!allFinite(a)) return;
      emit({ o: "moveTo", a });
    },
    lineTo(x: number, y: number) {
      const a = [Number(x), Number(y)];
      if (!allFinite(a)) return;
      emit({ o: "lineTo", a });
    },
    quadraticCurveTo(cx: number, cy: number, x: number, y: number) {
      const a = [Number(cx), Number(cy), Number(x), Number(y)];
      if (!allFinite(a)) return;
      emit({ o: "quad", a });
    },
    bezierCurveTo(c1x: number, c1y: number, c2x: number, c2y: number, x: number, y: number) {
      const a = [Number(c1x), Number(c1y), Number(c2x), Number(c2y), Number(x), Number(y)];
      if (!allFinite(a)) return;
      emit({ o: "bezier", a });
    },
    arc(x: number, y: number, r: number, a0: number, a1: number, ccw?: boolean) {
      const rr = Number(r);
      const a = [Number(x), Number(y), rr, Number(a0), Number(a1)];
      if (!allFinite(a)) return;
      if (rr < 0) throw domExc("negative radius", "IndexSizeError");
      emit({ o: "arc", a: [a[0], a[1], rr, a[3], a[4], ccw ? 1 : 0] });
    },
    arcTo(x1: number, y1: number, x2: number, y2: number, r: number) {
      const rr = Number(r);
      const a = [Number(x1), Number(y1), Number(x2), Number(y2), rr];
      if (!allFinite(a)) return;
      if (rr < 0) throw domExc("negative radius", "IndexSizeError");
      emit({ o: "arcTo", a });
    },
    // eslint-disable-next-line max-params -- Canvas ellipse keeps its WebIDL signature.
    ellipse(
      x: number,
      y: number,
      rx: number,
      ry: number,
      rot: number,
      a0: number,
      a1: number,
      ccw?: boolean,
    ) {
      const nrx = Number(rx);
      const nry = Number(ry);
      const a = [Number(x), Number(y), nrx, nry, Number(rot), Number(a0), Number(a1)];
      if (!allFinite(a)) return;
      if (nrx < 0 || nry < 0) throw domExc("negative radius", "IndexSizeError");
      emit({ o: "ellipse", a: [a[0], a[1], nrx, nry, a[4], a[5], a[6], ccw ? 1 : 0] });
    },
    rect(x: number, y: number, w: number, h: number) {
      const a = [Number(x), Number(y), Number(w), Number(h)];
      if (!allFinite(a)) return;
      emit({ o: "rect", a });
    },
    roundRect(
      x: number,
      y: number,
      w: number,
      h: number,
      radii?: number | Idl.DOMPointInit | (number | Idl.DOMPointInit)[],
    ) {
      const parsed = parseRoundRectRadii(x, y, w, h, radii);
      if (parsed === null) return;
      emit({ o: "roundRect", a: parsed });
    },
  };
}

const path2dOps = new WeakMap<Path2D, CanvasOp[]>();
const path2dGet = path2dOps.get.bind(path2dOps);
const path2dSet = path2dOps.set.bind(path2dOps);

function opsOf(path: Path2D, method: string): CanvasOp[] {
  const ops = path2dGet(path);
  if (!ops) throw new TypeError(`Path2D.${method}: illegal invocation`);
  return ops;
}

function matrixOps(m: unknown): CanvasOp[] | null {
  if (m === undefined || m === null) return [];
  const v = parseMatrix2DInit(m);
  if (!allFinite(v)) return null;
  return [{ o: "transform", a: v }];
}

type CanvasPathMethods = ReturnType<typeof pathBuilders>;
export interface Path2D extends CanvasPathMethods {}
export class Path2D implements Idl.Path2D {
  constructor(init?: Path2D | string) {
    const ops: CanvasOp[] = [];
    path2dSet(this, ops);
    if (init instanceof Path2D) {
      const added = opsOf(init, "constructor");
      for (let i = 0; i < added.length; i++) appendPrivate(ops, added[i]);
    } else if (init !== undefined) {
      appendPrivate(ops, { o: "svgPath", s: String(init) });
    }
  }

  addPath(path: Idl.Path2D, transform?: Idl.DOMMatrix2DInit): void {
    if (!(path instanceof Path2D)) throw new TypeError("Path2D.addPath: argument is not a Path2D");
    const added = opsOf(path, "addPath");
    const ops = opsOf(this, "addPath");
    const t = matrixOps(transform);
    if (t === null) return;
    const addedLength = added.length;
    if (t.length) appendPrivate(ops, { o: "save" });
    for (let i = 0; i < t.length; i++) appendPrivate(ops, t[i]);
    for (let i = 0; i < addedLength; i++) appendPrivate(ops, added[i]);
    if (t.length) appendPrivate(ops, { o: "restore" });
  }
}

const pathMethodNames = pathBuilders(() => {});
function isPathMethod(name: string): name is keyof typeof pathMethodNames {
  return Object.hasOwn(pathMethodNames, name);
}
// The WebIDL arity of every CanvasPath operation. finalizeCanvasInterfaces pins
// these too; defining them here keeps a bare Path2D correct before finalization.
const PATH_METHOD_LENGTHS: Readonly<Record<keyof typeof pathMethodNames, number>> = {
  closePath: 0,
  moveTo: 2,
  lineTo: 2,
  quadraticCurveTo: 4,
  bezierCurveTo: 6,
  arcTo: 5,
  rect: 4,
  roundRect: 4,
  arc: 5,
  ellipse: 7,
};
for (const name of Object.keys(pathMethodNames)) {
  if (!isPathMethod(name)) continue;
  const method = function (this: Path2D, ...args: unknown[]) {
    const ops = opsOf(this, name);
    const builders = pathBuilders((op) => appendPrivate(ops, op));
    return Reflect.apply(builders[name], builders, args);
  };
  Object.defineProperty(method, "name", { value: name, configurable: true });
  Object.defineProperty(method, "length", {
    value: PATH_METHOD_LENGTHS[name],
    configurable: true,
  });
  Object.defineProperty(Path2D.prototype, name, {
    value: method,
    writable: true,
    configurable: true,
    enumerable: true,
  });
}

// addPath is declared on the class, so its enumerability and arity are pinned
// here rather than by the loop above.
const pathAddPath = Object.getOwnPropertyDescriptor(Path2D.prototype, "addPath");
if (pathAddPath) {
  Object.defineProperty(Path2D.prototype, "addPath", {
    ...pathAddPath,
    enumerable: true,
  });
}

const CONTEXT_IMPL = Symbol("kitesurfCanvasContextImpl");

type CanvasHost = {
  _id: number;
  width?: number;
  height?: number;
  isConnected?: boolean;
  __ks2dCtx?: CanvasRenderingContext2DImpl;
};

// The backing canvas a context draws into. Track 03's OffscreenCanvas registers
// one so a private backing surface needs no page-visible `_id`.
export type Canvas2DHost = CanvasHost;
// setTransform's matrix argument: a DOMMatrix2DInit, or a DOMMatrix with
// the m11..m42 aliases.
type MatrixInput = Idl.DOMMatrix2DInit & {
  m11?: number;
  m12?: number;
  m21?: number;
  m22?: number;
  m41?: number;
  m42?: number;
};

// installContextForwarders defines the interface members on this prototype.
export interface CanvasRenderingContext2DImpl extends Idl.CanvasRenderingContext2D {
  measureText(text: string): TextMetricsImpl;
  fillTextCluster(cluster: unknown, x: number, y: number, options?: TextClusterOptions): void;
  strokeTextCluster(cluster: unknown, x: number, y: number, options?: TextClusterOptions): void;
  // Members of the pinned IDL that the generated interface still comments out.
  filter: string;
  shadowColor: string;
  shadowBlur: number;
  shadowOffsetX: number;
  shadowOffsetY: number;
  lang: string;
  reset(): void;
  getContextAttributes(): Idl.CanvasRenderingContext2DSettings;
  isContextLost(): boolean;
  drawFocusIfNeeded(element: unknown): void;
  drawFocusIfNeeded(path: Path2D, element: unknown): void;
  __ksFlushForRead(): void;
  __ksConnectedPush(): void;
}

export class CanvasRenderingContext2DImpl implements Idl.CanvasRenderingContext2D {
  constructor() {
    throw new TypeError("Illegal constructor");
  }
}

// Keyed by member name, for the forwarders.
function implOf(self: unknown): Record<string, unknown> {
  const impl: unknown =
    typeof self === "object" && self !== null ? Reflect.get(self, CONTEXT_IMPL) : undefined;
  if (!isRecord(impl)) throw new TypeError("Illegal invocation");
  return impl;
}

function named<F extends Function>(fn: F, name: string, length: number): F {
  Object.defineProperty(fn, "name", { value: name, configurable: true });
  Object.defineProperty(fn, "length", { value: length, configurable: true });
  markBrandWrapped(fn);
  return fn;
}
export function makeCanvas2DContext(
  canvas: CanvasHost,
  attributes?: Idl.CanvasRenderingContext2DSettings,
): CanvasRenderingContext2DImpl {
  noteOutlineDemand();
  // installContextForwarders builds this prototype; the symbol binds per-canvas state.
  const ctx = Object.create(CanvasRenderingContext2DImpl.prototype) as CanvasRenderingContext2DImpl;
  Object.defineProperty(ctx, CONTEXT_IMPL, { value: buildContextImpl(canvas, attributes) });
  return ctx;
}

// The context's creation-time attributes never change, so they are normalized
// once and reported by getContextAttributes.
type NormalizedContextAttributes = Required<
  Pick<
    Idl.CanvasRenderingContext2DSettings,
    "alpha" | "colorSpace" | "colorType" | "desynchronized" | "willReadFrequently"
  >
>;

function normalizeContextAttributes(
  attributes: Idl.CanvasRenderingContext2DSettings | undefined,
): NormalizedContextAttributes {
  return {
    alpha: attributes?.alpha !== undefined ? Boolean(attributes.alpha) : true,
    colorSpace:
      attributes?.colorSpace && VALID_COLOR_SPACES.has(attributes.colorSpace)
        ? attributes.colorSpace
        : "srgb",
    colorType: attributes?.colorType === "float16" ? "float16" : "unorm8",
    desynchronized: Boolean(attributes?.desynchronized),
    willReadFrequently: Boolean(attributes?.willReadFrequently),
  };
}

// An Element is the only `drawFocusIfNeeded` target; the shim's own nodes carry
// nodeType 1 and nothing else in the page does.
function isElementLike(value: unknown): boolean {
  return typeof value === "object" && value !== null && Reflect.get(value, "nodeType") === 1;
}

function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

function buildContextImpl(canvas: CanvasHost, attributes?: Idl.CanvasRenderingContext2DSettings) {
  const dbg = { attempts: 0, pushes: 0, opsSent: 0, last: "" };
  const contextAttributes = normalizeContextAttributes(attributes);
  const selfRef = new CtxWeakRef(canvas);
  function isLive(): boolean {
    // Numeric IDs are local to each DomHandle; wrapper identity prevents a stale
    // context from flushing into a different canvas with the same number.
    const entry = canvas2dCache.get(canvas._id);
    return !!entry && entry.deref() === canvas;
  }
  let q: CanvasOp[] = [];
  let currentPathOps: CanvasOp[] = [];
  let pendingFullPut: { w: number; h: number; data: Uint8ClampedArray } | null = null;
  let putStaging: Uint8ClampedArray | null = null;
  let lastPushTs = 0;
  let trailingTimer: ReturnType<typeof setTimeout> | null = null;
  let sizeSent = false;
  let lastDirection = "";
  let lastLang = "";
  let st: CanvasState = defaultState();
  const stack: CanvasState[] = [];

  // The canvas surface size as the page reports it: a zero-sized canvas stays
  // zero, and only a missing dimension takes the 300x150 default.
  function logicalW(): number {
    if (canvas.width === undefined) return 300;
    const n = Number(canvas.width);
    return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : 300;
  }
  function logicalH(): number {
    if (canvas.height === undefined) return 150;
    const n = Number(canvas.height);
    return Number.isFinite(n) && n >= 0 ? Math.trunc(n) : 150;
  }
  // The wasm surface clamps to at least one pixel per axis, so the resize op
  // asks for the clamped size while the page keeps reporting the exact one.
  function curW(): number {
    return Math.max(1, logicalW()) | 0;
  }
  function curH(): number {
    return Math.max(1, logicalH()) | 0;
  }

  function sendPendingPut(): void {
    if (!pendingFullPut) return;
    if (!isLive()) {
      pendingFullPut = null;
      dbg.last = "stale";
      return;
    }
    const p = pendingFullPut;
    pendingFullPut = null;
    try {
      const bytes = new Uint8Array(p.data.buffer, p.data.byteOffset, p.data.byteLength);
      dom.canvasPutImageData(canvas._id, 0, 0, p.w, p.h, bytes);
    } catch (e) {
      dbg.last = "put threw: " + errorMessage(e);
    }
  }

  function flushOps(force = false): void {
    if (!isLive()) {
      q = [];
      pendingFullPut = null;
      dbg.last = "stale";
      return;
    }
    sendPendingPut();
    if (q.length === 0) return;
    if (fontHold && q.length < OP_QUEUE_HIGH_WATER * OP_QUEUE_FONT_HOLD_LIMIT_FACTOR) {
      if (!force && batchHasTextOp(q)) {
        heldPushes.add(pushNow);
        dbg.last = "font-hold";
        return;
      }
      if (force) {
        const first = firstNonLatinTextOpIndex(q);
        if (first >= 0) {
          holdOpsFromNonLatin(first);
          return;
        }
      }
    }
    const batch = q;
    q = [];
    sendBatch(batch);
  }

  function holdOpsFromNonLatin(first: number): void {
    if (first > 0) {
      const prefix: CanvasOp[] = [];
      const held: CanvasOp[] = [];
      for (let i = 0; i < q.length; i++) {
        if (i < first) appendPrivate(prefix, q[i]);
        else appendPrivate(held, q[i]);
      }
      q = held;
      sendBatch(prefix);
    }
    // Non-Latin text and later ops replay in order after full outlines load.
    heldPushes.add(pushNow);
    dbg.last = "font-hold";
  }

  function sendBatch(batch: CanvasOp[]): void {
    // Gradient styles were queued by reference so stops added after the
    // assignment still apply; read them now, at flush time. Walk with a plain
    // loop so a page-replaced Array.prototype.map never sees the batch.
    let prepared = batch;
    for (let i = 0; i < batch.length; i++) {
      if (!batch[i].grad) continue;
      prepared = [];
      for (let j = 0; j < batch.length; j++) appendPrivate(prepared, resolveGradientOp(batch[j]));
      break;
    }
    try {
      const rc = dom.canvasApplyOps(canvas._id, stringifyBatch(snapshotBatchValue(prepared)));
      dbg.opsSent += prepared.length;
      dbg.last = "ops rc=" + rc;
    } catch (e) {
      dbg.last = "ops threw: " + errorMessage(e);
    }
  }

  function ensureSize(): void {
    if (!sizeSent) {
      sizeSent = true;
      appendPrivate(q, { o: "resize", a: [curW(), curH()] });
    }
  }

  function enqueue(op: CanvasOp): void {
    if (!isLive()) {
      dbg.last = "stale";
      return;
    }
    sendPendingPut();
    ensureSize();
    appendPrivate(q, op);
    if (q.length >= OP_QUEUE_HIGH_WATER) {
      flushOps();
    }
    schedulePush();
  }

  function withPath2D(path: Path2D, op: CanvasOp): void {
    enqueue({ o: "pathPush" });
    const ops = opsOf(path, op.o);
    for (let i = 0; i < ops.length; i++) enqueue(ops[i]);
    enqueue(op);
    enqueue({ o: "pathPop" });
  }

  function pushNow(): void {
    getInternalState().pendingCanvasPushes.delete(pushNow);
    dbg.attempts++;
    if (!isLive()) {
      dbg.last = "stale";
      return;
    }
    // Avoid allocating a surface for a detached probe; explicit readback still flushes.
    if (!canvas.isConnected) {
      dbg.last = "detached";
      detachedDirty.add(selfRef);
      lastPushTs = Date.now();
      return;
    }
    flushOps();
    try {
      const rc = dom.canvasFlush(canvas._id);
      dbg.last = "flush rc=" + rc;
      if (rc >= 0 && rc !== 2) {
        dbg.pushes++;
        bumpPaintNeutral(canvas._id);
      }
    } catch (e) {
      dbg.last = "flush threw: " + errorMessage(e);
    }
    lastPushTs = Date.now();
  }

  function schedulePush(): void {
    const pending = getInternalState().pendingCanvasPushes;
    if (!pending.has(pushNow)) {
      // Scene recording drains these pushes first, so queued draws can appear in that frame.
      pending.add(pushNow);
      bumpPaintNeutral();
    }
    if (trailingTimer != null) return;
    const wait = pushMinIntervalMs() - (Date.now() - lastPushTs);
    try {
      trailingTimer = setTimeout(
        () => {
          trailingTimer = null;
          pushNow();
        },
        Math.max(0, wait),
      );
    } catch {
      pushNow();
    }
  }

  function resetAll(): void {
    q = [];
    currentPathOps = [];
    pendingFullPut = null;
    putStaging = null;
    st = defaultState();
    stack.length = 0;
    sizeSent = true;
    lastDirection = "";
    lastLang = "";
    inheritedDirection = null;
    inheritedLang = null;
    appendPrivate(q, { o: "resize", a: [curW(), curH()] });
    schedulePush();
  }
  for (const prop of ["width", "height"]) {
    let proto = canvas;
    let desc: PropertyDescriptor | undefined;
    while (proto && !desc) {
      desc = Object.getOwnPropertyDescriptor(proto, prop);
      proto = Object.getPrototypeOf(proto);
    }
    const setter = desc?.set;
    if (desc && setter) {
      try {
        Object.defineProperty(canvas, prop, {
          configurable: true,
          enumerable: true,
          get: desc.get,
          set(v: unknown) {
            setter.call(this, v);
            resetAll();
          },
        });
      } catch {}
    }
  }

  for (const meth of ["setAttribute", "removeAttribute", "toggleAttribute"]) {
    const originalMethod: unknown = Reflect.get(canvas, meth);
    if (typeof originalMethod !== "function") continue;
    try {
      Object.defineProperty(canvas, meth, {
        configurable: true,
        writable: true,
        enumerable: false,
        value: function (this: unknown, name: unknown, ...rest: unknown[]) {
          const result: unknown = originalMethod.call(this, name, ...rest);
          const attributeName = String(name).toLowerCase();
          if (attributeName === "width" || attributeName === "height") resetAll();
          return result;
        },
      });
    } catch {}
  }

  function styleSpec(v: unknown): CanvasStyleSpec | null {
    if (typeof v === "string") return { k: "color", c: v };
    if (v instanceof CanvasGradientShim) {
      const g = gradientGet(v);
      if (!g) return null;
      const stops: CanvasGradientSpec["stops"] = [];
      for (let i = 0; i < g.stops.length; i++) appendPrivate(stops, g.stops[i]);
      return { ...g, stops };
    }
    if (v instanceof CanvasPatternShim) {
      const p = patternGet(v);
      return p ? { ...p } : null;
    }
    return null;
  }

  function setStyle(which: "fillStyle" | "strokeStyle", v: unknown): void {
    if (v instanceof CanvasGradientShim) {
      if (!gradientGet(v)) return;
      st[which] = v;
      enqueue({ o: which, grad: v });
      return;
    }
    if (v instanceof CanvasPatternShim) {
      const g = styleSpec(v);
      if (!g) return;
      st[which] = v;
      enqueue({ o: which, g });
      return;
    }
    const css = styleColorCss(v, canvas);
    if (!css) return;
    st[which] = css;
    enqueue({ o: which, g: { k: "color", c: css } });
  }

  function mat(): number[] {
    return st.transform;
  }
  function matMul(m: number[], n: number[]): number[] {
    return [
      m[0] * n[0] + m[2] * n[1],
      m[1] * n[0] + m[3] * n[1],
      m[0] * n[2] + m[2] * n[3],
      m[1] * n[2] + m[3] * n[3],
      m[0] * n[4] + m[2] * n[5] + m[4],
      m[1] * n[4] + m[3] * n[5] + m[5],
    ];
  }

  // An SVG <image> is a CanvasImageSource, but canvasSourceInfo reports only
  // <canvas> and <img>. Resolve the tag through wasm so a page-writable
  // tagName or namespaceURI cannot answer here.
  function isSvgImageElement(id: number): boolean {
    try {
      const info = dom.nodeInfo(id);
      return (
        !!info && info.namespaceURI === SVG_NS && stringToLowerCase(info.localName) === "image"
      );
    } catch {
      return false;
    }
  }

  // A video or SVG <image> is a CanvasImageSource, but the renderer can sample
  // neither. A browser accepts them as a source and draws nothing, so the
  // callers return early instead of rejecting them as a non-source.
  function isPixelLessSource(id: number): boolean {
    if (isSvgImageElement(id)) return true;
    try {
      const info = dom.nodeInfo(id);
      return !!info && stringToLowerCase(info.localName) === "video";
    } catch {
      return false;
    }
  }

  // allowSvgImage stays off for drawImage: the renderer resolves only <img>
  // pixels, so createPattern is the caller that must accept an SVG <image>
  // instead of rejecting it as a non-source.
  function imageSource(img: unknown, allowSvgImage = false): CanvasImageSource | null {
    if (img instanceof ImageBitmapImpl) return materializeBitmap(img);
    const source = resolveCanvasSource(img);
    if (!source || typeof source !== "object") return null;
    // Resolve source type and URL from wasm instead of trusting page-writable wrapper attributes.
    const id = Reflect.get(source, "_id");
    if (typeof id !== "number" || id < 0) return null;
    let info: { kind: string; src: string } | null;
    try {
      info = dom.canvasSourceInfo(id);
    } catch {
      return null;
    }
    if (!info) {
      return allowSvgImage && isSvgImageElement(id) ? { id, kind: "svgimage" } : null;
    }
    if (info.kind === "canvas") return { id, kind: "canvas" };
    if (info.kind === "img") {
      return { id, kind: "img", oc: isImgOriginClean(id, info.src), src: info.src };
    }
    return null;
  }

  function isPixelLessSourceValue(img: unknown): boolean {
    if (!img || typeof img !== "object") return false;
    const id = Reflect.get(img, "_id");
    return typeof id === "number" && id >= 0 && isPixelLessSource(id);
  }

  // Draw queued operations from a canvas source before the renderer snapshots
  // it. ImageBitmap materialization already flushed its own canvas.
  function flushSourceContext(value: unknown): void {
    const source = resolveCanvasSource(value);
    if (!isRecord(source)) return;
    const sourceCtx = Reflect.get(source, "__ks2dCtx");
    if (!isRecord(sourceCtx)) return;
    const flush = Reflect.get(sourceCtx, "__ksFlushForRead");
    if (typeof flush !== "function") return;
    try {
      Reflect.apply(flush, sourceCtx, []);
    } catch {}
  }

  let imageOrigin: {
    seq: number;
    id: number;
    src: string;
    baseHref: string;
    loaderHref: string;
    docOrigin: string;
    clean: boolean;
  } | null = null;
  // The document base URL comes from the shim's own DOM and captured URL
  // intrinsics: page code can replace globalThis.location, document and URL,
  // and it can override element getters, so none of those answer here.
  let documentBaseMemo: {
    seq: number;
    fallback: string;
    href: string;
    origin: string;
  } | null = null;
  function nodeAttributes(id: number): string[] {
    try {
      const info = dom.nodeInfo(id);
      return (info && info.attributes) || [];
    } catch {
      return [];
    }
  }
  function nodeLocalName(id: number): string {
    try {
      const info = dom.nodeInfo(id);
      return info && typeof info.localName === "string" ? stringToLowerCase(info.localName) : "";
    } catch {
      return "";
    }
  }
  function nodeAttr(id: number, name: string): string | null {
    const attrs = nodeAttributes(id);
    for (let i = 0; i + 1 < attrs.length; i += 2) {
      if (stringToLowerCase(CanvasString(attrs[i])) === name) return CanvasString(attrs[i + 1]);
    }
    return null;
  }
  // `direction: inherit` resolves against the canvas element's `dir` attribute,
  // then an ancestor's, then the ltr default. An explicit attribute wins even
  // when invalid (`dir` has an ltr invalid-value default), and `auto` is
  // approximated as ltr because the renderer has no content-based resolution.
  function resolveDirection(): "ltr" | "rtl" {
    let id = canvas._id;
    for (let depth = 0; depth < 64 && typeof id === "number" && id > 0; depth++) {
      const dir = nodeAttr(id, "dir");
      if (dir !== null) return stringToLowerCase(dir) === "rtl" ? "rtl" : "ltr";
      try {
        id = dom.parentId(id);
      } catch {
        break;
      }
    }
    return "ltr";
  }
  // The renderer's text alignment reads a concrete direction, so emit it before
  // drawing and only when the used value changes. `inherit` depends on the
  // canvas element's ancestors, which only change with a mutation, so that walk
  // is memoized per mutation sequence instead of running on every text draw.
  let inheritedDirection: { seq: number; value: "ltr" | "rtl" } | null = null;
  function usedDirection(): "ltr" | "rtl" {
    if (st.direction === "rtl" || st.direction === "ltr") return st.direction;
    const seq = getInternalState().mutationSeq | 0;
    if (inheritedDirection && inheritedDirection.seq === seq) return inheritedDirection.value;
    const value = resolveDirection();
    inheritedDirection = { seq, value };
    return value;
  }
  // The renderer measures text against a concrete horizontal alignment, so
  // `start` and `end` resolve through the used direction.
  function resolvedTextAlign(): "left" | "right" | "center" {
    switch (st.textAlign) {
      case "right":
        return "right";
      case "center":
        return "center";
      case "start":
        return usedDirection() === "rtl" ? "right" : "left";
      case "end":
        return usedDirection() === "rtl" ? "left" : "right";
      default:
        return "left";
    }
  }
  function emitDirection(): void {
    const used = usedDirection();
    if (used === lastDirection) return;
    lastDirection = used;
    enqueue({ o: "direction", s: used });
  }
  // `lang: inherit` resolves against the canvas element's own `lang`
  // attribute, then an ancestor's. An explicit empty attribute means "unknown
  // language", so it wins over further ancestors; no attribute at all shapes
  // with the font's default language.
  function resolveLang(): string {
    let id = canvas._id;
    for (let depth = 0; depth < 64 && typeof id === "number" && id > 0; depth++) {
      const lang = nodeAttr(id, "lang");
      if (lang !== null) return lang;
      try {
        id = dom.parentId(id);
      } catch {
        break;
      }
    }
    return "";
  }
  // Like the inherited direction, the resolved language only changes with a
  // mutation, so the ancestor walk is memoized per mutation sequence.
  let inheritedLang: { seq: number; value: string } | null = null;
  function usedLang(): string {
    if (st.lang !== "inherit") return st.lang;
    const seq = getInternalState().mutationSeq | 0;
    if (inheritedLang && inheritedLang.seq === seq) return inheritedLang.value;
    const value = resolveLang();
    inheritedLang = { seq, value };
    return value;
  }
  function emitLang(): void {
    const used = usedLang();
    if (used === lastLang) return;
    lastLang = used;
    enqueue({ o: "lang", s: used });
  }
  function resolveDocumentBaseHref(fallback: string): string {
    try {
      const baseId = dom.querySelector("base[href]");
      if (baseId <= 0) return fallback;
      const attrs = nodeAttributes(baseId);
      for (let i = 0; i + 1 < attrs.length; i += 2) {
        if (stringToLowerCase(CanvasString(attrs[i])) !== "href") continue;
        const href = CanvasString(attrs[i + 1]);
        return href === "" ? fallback : urlHref(new CanvasURL(href, fallback));
      }
    } catch {}
    return fallback;
  }
  function documentBase(): { href: string; origin: string } {
    // The committed document URL is not page-writable.
    const fallback = getDocumentUrl();
    const seq = getInternalState().mutationSeq | 0;
    if (
      documentBaseMemo &&
      documentBaseMemo.seq === seq &&
      documentBaseMemo.fallback === fallback
    ) {
      return documentBaseMemo;
    }
    let origin = "";
    try {
      const parsed = urlOrigin(new CanvasURL(fallback));
      if (parsed !== "null") origin = parsed;
    } catch {}
    documentBaseMemo = {
      seq,
      fallback,
      href: resolveDocumentBaseHref(fallback),
      origin,
    };
    return documentBaseMemo;
  }
  // Mirrors the loader's whitespace-anchored srcset scan (blitz
  // pick_srcset_candidate): skip separators, read a non-whitespace URL token,
  // strip a trailing comma, then skip the descriptor up to the next comma.
  function forEachSrcsetCandidate(srcset: string, visit: (url: string) => void): void {
    const len = srcset.length;
    let i = 0;
    while (i < len) {
      let c = 0;
      while (i < len) {
        c = stringCharCodeAt(srcset, i);
        if (c === 44 || c === 9 || c === 10 || c === 12 || c === 13 || c === 32) i++;
        else break;
      }
      if (i >= len) break;
      const start = i;
      while (i < len) {
        c = stringCharCodeAt(srcset, i);
        if (c === 9 || c === 10 || c === 12 || c === 13 || c === 32) break;
        i++;
      }
      let end = i;
      if (end > start && stringCharCodeAt(srcset, end - 1) === 44) end--;
      if (end > start) visit(stringSlice(srcset, start, end));
      while (i < len && stringCharCodeAt(srcset, i) !== 44) i++;
    }
  }
  function isCandidateClean(url: string, baseHref: string, docOrigin: string): boolean {
    try {
      const abs = new CanvasURL(url, baseHref);
      const protocol = urlProtocol(abs);
      if (protocol === "data:" || protocol === "blob:") return true;
      return docOrigin !== "" && urlOrigin(abs) === docOrigin;
    } catch {
      return false;
    }
  }
  function isImgOriginClean(id: number, src: string): boolean {
    const seq = getInternalState().mutationSeq | 0;
    const base = documentBase();
    const loaderHref = getDocumentUrl();
    if (
      imageOrigin &&
      imageOrigin.seq === seq &&
      imageOrigin.id === id &&
      imageOrigin.src === src &&
      imageOrigin.baseHref === base.href &&
      imageOrigin.loaderHref === loaderHref &&
      imageOrigin.docOrigin === base.origin
    ) {
      return imageOrigin.clean;
    }
    // Every URL the loader can fetch for this <img>: its src, its srcset
    // candidates, and the srcset candidates of the <picture> sources before it
    // (blitz select_image_url). Deciding from the src attribute alone misses the
    // URL the pixels came from.
    let clean = true;
    const visit = (url: string): void => {
      if (!clean) return;
      // The loader resolves against the document URL and ignores <base>, so that
      // resolution decides; <base> stays a second, conservative input.
      if (
        !isCandidateClean(url, loaderHref, base.origin) ||
        (base.href !== loaderHref && !isCandidateClean(url, base.href, base.origin))
      ) {
        clean = false;
      }
    };
    if (src) visit(src);
    forEachSrcsetCandidate(nodeAttr(id, "srcset") ?? "", visit);
    let parent = -1;
    try {
      parent = dom.parentId(id);
    } catch {}
    if (parent > 0 && nodeLocalName(parent) === "picture") {
      try {
        const children = dom.childIds(parent);
        for (let i = 0; i < children.length; i++) {
          const child = children[i];
          if (typeof child !== "number") continue;
          if (child === id) break;
          if (nodeLocalName(child) !== "source") continue;
          forEachSrcsetCandidate(nodeAttr(child, "srcset") ?? "", visit);
        }
      } catch {}
    }
    imageOrigin = {
      seq,
      id,
      src,
      baseHref: base.href,
      loaderHref,
      docOrigin: base.origin,
      clean,
    };
    return clean;
  }

  const ctx = {
    canvas,
    __ksDbg: dbg,

    get fillStyle() {
      return st.fillStyle;
    },
    set fillStyle(v: string | Idl.CanvasGradient | Idl.CanvasPattern) {
      setStyle("fillStyle", v);
    },
    get strokeStyle() {
      return st.strokeStyle;
    },
    set strokeStyle(v: string | Idl.CanvasGradient | Idl.CanvasPattern) {
      setStyle("strokeStyle", v);
    },

    get shadowColor() {
      return st.shadowColor;
    },
    set shadowColor(v: string) {
      // `shadowColor` is a DOMString, not a union with color objects, so an
      // object runs its own toString() instead of being read as {r, g, b}.
      const css = parseCssColorString(webidlString(v), canvas);
      if (!css) return;
      st.shadowColor = css;
      enqueue({ o: "shadowColor", g: { k: "color", c: css } });
    },
    get shadowBlur() {
      return st.shadowBlur;
    },
    set shadowBlur(v: number) {
      const n = unrestrictedDouble(v);
      if (Number.isFinite(n) && n >= 0) {
        const c = normalizeZero(n);
        st.shadowBlur = c;
        enqueue({ o: "shadowBlur", a: [c] });
      }
    },
    get shadowOffsetX() {
      return st.shadowOffsetX;
    },
    set shadowOffsetX(v: number) {
      const n = unrestrictedDouble(v);
      if (Number.isFinite(n)) {
        const c = normalizeZero(n);
        st.shadowOffsetX = c;
        enqueue({ o: "shadowOffsetX", a: [c] });
      }
    },
    get shadowOffsetY() {
      return st.shadowOffsetY;
    },
    set shadowOffsetY(v: number) {
      const n = unrestrictedDouble(v);
      if (Number.isFinite(n)) {
        const c = normalizeZero(n);
        st.shadowOffsetY = c;
        enqueue({ o: "shadowOffsetY", a: [c] });
      }
    },

    get globalAlpha() {
      return st.globalAlpha;
    },
    set globalAlpha(v: number) {
      const n = unrestrictedDouble(v);
      if (Number.isFinite(n) && n >= 0 && n <= 1) {
        const c = normalizeZero(n);
        st.globalAlpha = c;
        enqueue({ o: "alpha", a: [c] });
      }
    },
    get globalCompositeOperation() {
      return st.globalCompositeOperation;
    },
    set globalCompositeOperation(v: string) {
      const s = String(v);
      if (setHas(COMPOSITES, s)) {
        st.globalCompositeOperation = s;
        enqueue({ o: "composite", s });
      }
    },

    get lineWidth() {
      return st.lineWidth;
    },
    set lineWidth(v: number) {
      const n = unrestrictedDouble(v);
      if (Number.isFinite(n) && n > 0) {
        const c = normalizeZero(n);
        st.lineWidth = c;
        enqueue({ o: "lineWidth", a: [c] });
      }
    },
    // The enum setters take the IDL enum; the state keeps the keyword they
    // validated as a string.
    get lineCap(): string {
      return st.lineCap;
    },
    set lineCap(v: Idl.CanvasLineCap) {
      const s = String(v);
      if (setHas(LINE_CAPS, s)) {
        st.lineCap = s;
        enqueue({ o: "lineCap", s });
      }
    },
    get lineJoin(): string {
      return st.lineJoin;
    },
    set lineJoin(v: Idl.CanvasLineJoin) {
      const s = String(v);
      if (setHas(LINE_JOINS, s)) {
        st.lineJoin = s;
        enqueue({ o: "lineJoin", s });
      }
    },
    get miterLimit() {
      return st.miterLimit;
    },
    set miterLimit(v: number) {
      const n = unrestrictedDouble(v);
      if (Number.isFinite(n) && n > 0) {
        const c = normalizeZero(n);
        st.miterLimit = c;
        enqueue({ o: "miterLimit", a: [c] });
      }
    },
    setLineDash(segments: number[]) {
      // `sequence<unrestricted double>` is required and non-nullable, so the
      // argument must be an iterable; the conversion reads the page's iterator
      // once and to completion.
      const value: unknown = segments;
      // eslint-disable-next-line prefer-rest-params -- arity decides the TypeError.
      if (arguments.length < 1 || value === null || value === undefined) {
        throw new TypeError("Failed to execute 'setLineDash': 1 argument required.");
      }
      if (typeof value !== "object" && typeof value !== "function") {
        throw new TypeError("Failed to execute 'setLineDash': value is not iterable.");
      }
      const iterFn: unknown = Reflect.get(value, Symbol.iterator);
      if (typeof iterFn !== "function") {
        throw new TypeError("Failed to execute 'setLineDash': value is not iterable.");
      }
      const iterator: unknown = Reflect.apply(iterFn, value, []);
      if (typeof iterator !== "object" || iterator === null) {
        throw new TypeError("Failed to execute 'setLineDash': iterator is not an object.");
      }
      const nextFn: unknown = Reflect.get(iterator, "next");
      if (typeof nextFn !== "function") {
        throw new TypeError("Failed to execute 'setLineDash': iterator.next is not callable.");
      }
      const arr: number[] = [];
      while (true) {
        const step: unknown = Reflect.apply(nextFn, iterator, []);
        if (typeof step !== "object" || step === null) {
          throw new TypeError("Failed to execute 'setLineDash': iterator result is not an object.");
        }
        if (Reflect.get(step, "done")) break;
        if (arr.length >= MAX_DASH_SEGMENTS) {
          throw new RangeError("setLineDash: segment count exceeds limit");
        }
        appendPrivate(arr, normalizeZero(unrestrictedDouble(Reflect.get(step, "value"))));
      }
      for (let i = 0; i < arr.length; i++) {
        if (!Number.isFinite(arr[i]) || arr[i] < 0) return;
      }
      st.lineDash = arr.length % 2 === 1 ? arr.concat(arr) : arr;
      enqueue({ o: "lineDash", a: st.lineDash });
    },
    getLineDash() {
      return st.lineDash.slice();
    },
    get lineDashOffset() {
      return st.lineDashOffset;
    },
    set lineDashOffset(v: number) {
      const n = unrestrictedDouble(v);
      if (Number.isFinite(n)) {
        const c = normalizeZero(n);
        st.lineDashOffset = c;
        enqueue({ o: "lineDashOffset", a: [c] });
      }
    },

    get font() {
      return st.font;
    },
    set font(v: string) {
      const text = String(v);
      // The base size and line-height are read only when the shorthand has a
      // relative size token.
      const s = parseFontShorthand(
        text,
        () => canvasFontSizePx(canvas),
        () => canvasLineHeightPx(canvas),
      );
      if (s !== null) {
        st.font = s;
        enqueue({ o: "font", s });
      }
    },
    get textAlign(): string {
      return st.textAlign;
    },
    set textAlign(v: Idl.CanvasTextAlign) {
      const s = String(v);
      if (setHas(TEXT_ALIGNS, s)) {
        st.textAlign = s;
        enqueue({ o: "textAlign", s });
      }
    },
    get textBaseline(): string {
      return st.textBaseline;
    },
    set textBaseline(v: Idl.CanvasTextBaseline) {
      const s = String(v);
      if (setHas(TEXT_BASELINES, s)) {
        st.textBaseline = s;
        enqueue({ o: "textBaseline", s });
      }
    },
    get imageSmoothingEnabled() {
      return st.imageSmoothingEnabled;
    },
    set imageSmoothingEnabled(v: boolean) {
      st.imageSmoothingEnabled = !!v;
      enqueue({ o: "smoothing", a: [v ? 1 : 0] });
    },
    get imageSmoothingQuality(): string {
      return st.imageSmoothingQuality;
    },
    set imageSmoothingQuality(v: Idl.ImageSmoothingQuality) {
      const s = String(v);
      if (setHas(IMAGE_SMOOTHING_QUALITIES, s)) st.imageSmoothingQuality = s;
    },
    // The canvas filter list is validated but not applied: the renderer has no
    // filter stage, and an invalid assignment is silently ignored per HTML.
    get filter(): string {
      return st.filter;
    },
    set filter(v: string) {
      const text = String(v).trim();
      if (!isValidCanvasFilter(text)) return;
      st.filter = stringToLowerCase(text) === "none" ? "none" : text;
    },

    get letterSpacing() {
      return st.letterSpacing;
    },
    set letterSpacing(v: string) {
      const s = parseCssSpacing(v, false);
      if (s !== null) st.letterSpacing = s;
    },
    get wordSpacing() {
      return st.wordSpacing;
    },
    set wordSpacing(v: string) {
      const s = parseCssSpacing(v, false);
      if (s !== null) st.wordSpacing = s;
    },
    get fontKerning(): string {
      return st.fontKerning;
    },
    set fontKerning(v: Idl.CanvasFontKerning) {
      const s = String(v);
      if (setHas(FONT_KERNINGS, s)) {
        st.fontKerning = s;
        enqueue({ o: "fontKerning", s });
      }
    },
    get fontStretch(): string {
      return st.fontStretch;
    },
    set fontStretch(v: Idl.CanvasFontStretch) {
      const s = String(v);
      if (setHas(FONT_STRETCH_VALUES, s)) st.fontStretch = s;
    },
    get fontVariantCaps(): string {
      return st.fontVariantCaps;
    },
    set fontVariantCaps(v: Idl.CanvasFontVariantCaps) {
      const s = String(v);
      if (setHas(FONT_VARIANT_CAPS_VALUES, s)) {
        st.fontVariantCaps = s;
      }
    },
    get textRendering(): string {
      return st.textRendering;
    },
    set textRendering(v: Idl.CanvasTextRendering) {
      const s = String(v);
      if (setHas(TEXT_RENDERINGS, s)) st.textRendering = s;
    },
    get direction(): string {
      return st.direction;
    },
    set direction(v: Idl.CanvasDirection) {
      const s = String(v);
      if (setHas(DIRECTIONS, s)) {
        st.direction = s;
        // The used direction is emitted before the next text draw, and the
        // inherited resolution is re-read after an explicit direction change.
        inheritedDirection = null;
      }
    },
    get lang(): string {
      return st.lang;
    },
    set lang(v: string) {
      // `lang` is a free-form BCP 47 tag, so every string is kept as given:
      // there is no invalid value, and `""` is the explicit "unknown language".
      st.lang = String(v);
      // The resolved language is re-read after an explicit change.
      inheritedLang = null;
    },

    save() {
      stack.push({ ...st, lineDash: st.lineDash.slice(), transform: st.transform.slice() });
      enqueue({ o: "save" });
    },
    restore() {
      const saved = stack.pop();
      // An empty-stack restore does nothing: no state change, no queued op.
      if (!saved) return;
      st = saved;
      // The renderer restores its own direction and language; drop the memos
      // so the next text draw re-emits the used values.
      lastDirection = "";
      lastLang = "";
      enqueue({ o: "restore" });
    },
    reset() {
      // A resize resets the surface state and clears its pixels.
      resetAll();
    },

    getContextAttributes(): Idl.CanvasRenderingContext2DSettings {
      // A fresh copy: mutating the returned object must not reach internal state.
      return { ...contextAttributes };
    },
    isContextLost(): boolean {
      return false;
    },
    drawFocusIfNeeded(pathOrElement: unknown, ...rest: unknown[]) {
      if (rest.length >= 1) {
        if (!(pathOrElement instanceof Path2D)) {
          throw new TypeError("parameter 1 is not of type 'Path2D'");
        }
        if (!isElementLike(rest[0])) {
          throw new TypeError("parameter 2 is not of type 'Element'");
        }
      } else if (!isElementLike(pathOrElement)) {
        throw new TypeError("parameter 1 is not of type 'Element'");
      }
      // A headless canvas has no focus ring to draw; a valid call is a no-op.
    },

    setTransform(
      a?: MatrixInput | number,
      b?: number,
      c?: number,
      d?: number,
      e?: number,
      f?: number,
    ) {
      // WebIDL overloads: no argument (or an undefined/null dictionary) is the
      // identity reset, one argument is a DOMMatrix2DInit, six are components.
      // eslint-disable-next-line prefer-rest-params -- overload dispatch reads the argument count.
      const argc = arguments.length;
      let m: number[];
      if (argc === 0 || (argc === 1 && (a === undefined || a === null))) {
        m = [1, 0, 0, 1, 0, 0];
      } else if (argc === 1) {
        m = parseMatrix2DInit(a);
      } else if (argc >= 6) {
        m = [
          unrestrictedDouble(a),
          unrestrictedDouble(b),
          unrestrictedDouble(c),
          unrestrictedDouble(d),
          unrestrictedDouble(e),
          unrestrictedDouble(f),
        ];
      } else {
        throw new TypeError(
          `Failed to execute 'setTransform': Valid arities are [0, 1, 6], but ${argc} arguments provided.`,
        );
      }
      if (!allFinite(m)) return;
      const clean = [
        normalizeZero(m[0]),
        normalizeZero(m[1]),
        normalizeZero(m[2]),
        normalizeZero(m[3]),
        normalizeZero(m[4]),
        normalizeZero(m[5]),
      ];
      st.transform = clean;
      enqueue({ o: "setTransform", a: clean });
    },
    transform(a: number, b: number, c: number, d: number, e: number, f: number) {
      const m = [
        unrestrictedDouble(a),
        unrestrictedDouble(b),
        unrestrictedDouble(c),
        unrestrictedDouble(d),
        unrestrictedDouble(e),
        unrestrictedDouble(f),
      ];
      if (!allFinite(m)) return;
      st.transform = matMul(mat(), m);
      enqueue({ o: "transform", a: m });
    },
    resetTransform() {
      st.transform = [1, 0, 0, 1, 0, 0];
      enqueue({ o: "resetTransform" });
    },
    translate(x: number, y: number) {
      const m = [unrestrictedDouble(x), unrestrictedDouble(y)];
      if (!allFinite(m)) return;
      st.transform = matMul(mat(), [1, 0, 0, 1, m[0], m[1]]);
      enqueue({ o: "translate", a: m });
    },
    scale(x: number, y: number) {
      const m = [unrestrictedDouble(x), unrestrictedDouble(y)];
      if (!allFinite(m)) return;
      st.transform = matMul(mat(), [m[0], 0, 0, m[1], 0, 0]);
      enqueue({ o: "scale", a: m });
    },
    rotate(angle: number) {
      const radians = unrestrictedDouble(angle);
      if (!Number.isFinite(radians)) return;
      const cos = Math.cos(radians);
      const sin = Math.sin(radians);
      st.transform = matMul(mat(), [cos, sin, -sin, cos, 0, 0]);
      enqueue({ o: "rotate", a: [radians] });
    },
    getTransform() {
      const m = st.transform;
      // The shim's DOMMatrix is only present once the page globals are
      // installed; without it the 2D record keeps the same fields.
      const ctor: unknown = Reflect.get(ksGlobal, "DOMMatrix");
      if (typeof ctor === "function") {
        try {
          const matrix: unknown = Reflect.construct(ctor, [m.slice()]);
          return matrix;
        } catch {}
      }
      return {
        a: m[0],
        b: m[1],
        c: m[2],
        d: m[3],
        e: m[4],
        f: m[5],
        m11: m[0],
        m12: m[1],
        m21: m[2],
        m22: m[3],
        m41: m[4],
        m42: m[5],
        is2D: true,
        isIdentity:
          m[0] === 1 && m[1] === 0 && m[2] === 0 && m[3] === 1 && m[4] === 0 && m[5] === 0,
      };
    },

    fillRect(x: number, y: number, w: number, h: number) {
      const a = [
        unrestrictedDouble(x),
        unrestrictedDouble(y),
        unrestrictedDouble(w),
        unrestrictedDouble(h),
      ];
      if (!allFinite(a)) return;
      enqueue({ o: "fillRect", a });
    },
    strokeRect(x: number, y: number, w: number, h: number) {
      const a = [
        unrestrictedDouble(x),
        unrestrictedDouble(y),
        unrestrictedDouble(w),
        unrestrictedDouble(h),
      ];
      if (!allFinite(a)) return;
      enqueue({ o: "strokeRect", a });
    },
    clearRect(x: number, y: number, w: number, h: number) {
      const a = [
        unrestrictedDouble(x),
        unrestrictedDouble(y),
        unrestrictedDouble(w),
        unrestrictedDouble(h),
      ];
      if (!allFinite(a)) return;
      enqueue({ o: "clearRect", a });
    },

    beginPath() {
      currentPathOps = [];
      enqueue({ o: "beginPath" });
    },
    ...pathBuilders((op) => {
      appendPrivate(currentPathOps, op);
      enqueue(op);
    }),
    fill(pathOrRule?: Idl.Path2D | Idl.CanvasFillRule, rule?: Idl.CanvasFillRule) {
      if (pathOrRule instanceof Path2D) withPath2D(pathOrRule, { o: "fill", s: fillRule(rule) });
      else enqueue({ o: "fill", s: fillRule(pathOrRule) });
    },
    stroke(path?: Idl.Path2D) {
      if (path instanceof Path2D) withPath2D(path, { o: "stroke" });
      else enqueue({ o: "stroke" });
    },
    clip(pathOrRule?: Idl.Path2D | Idl.CanvasFillRule, rule?: Idl.CanvasFillRule) {
      if (pathOrRule instanceof Path2D) withPath2D(pathOrRule, { o: "clip", s: fillRule(rule) });
      else enqueue({ o: "clip", s: fillRule(pathOrRule) });
    },
    isPointInPath(
      _pathOrX: Idl.Path2D | number,
      _xOrY?: number,
      _yOrRule?: number | Idl.CanvasFillRule,
      _maybeRule?: Idl.CanvasFillRule,
    ) {
      // eslint-disable-next-line prefer-rest-params -- overload selection follows arguments.length.
      const parsed = parseIsPointInPathArgs(arguments, (value) => value instanceof Path2D);
      if (parsed === null) return false;
      const path = parsed.path as Idl.Path2D | null;
      const { x: nx, y: ny, rule } = parsed;
      const wasmHook: unknown = dom ? Reflect.get(dom, "canvasIsPointInPath") : undefined;
      if (typeof wasmHook !== "function" || canvas._id < 0) {
        const targetOps = path ? opsOf(path, "isPointInPath") : currentPathOps;
        return isPointInPathOps(targetOps, nx, ny, rule, st.transform);
      }
      if (path) {
        enqueue({ o: "pathPush" });
        const pathOps = opsOf(path, "isPointInPath");
        for (let i = 0; i < pathOps.length; i++) enqueue(pathOps[i]);
      }
      flushOps(true);
      try {
        return !!dom.canvasIsPointInPath(canvas._id, nx, ny, rule === "evenodd");
      } catch {
        const targetOps = path ? opsOf(path, "isPointInPath") : currentPathOps;
        return isPointInPathOps(targetOps, nx, ny, rule, st.transform);
      } finally {
        if (path) enqueue({ o: "pathPop" });
      }
    },
    isPointInStroke(_pathOrX: Idl.Path2D | number, _xOrY?: number, _y?: number) {
      // eslint-disable-next-line prefer-rest-params -- overload selection follows arguments.length.
      const parsed = parseIsPointInStrokeArgs(arguments, (value) => value instanceof Path2D);
      if (parsed === null) return false;
      const path = parsed.path as Idl.Path2D | null;
      const { x: nx, y: ny } = parsed;
      const strokeHook: unknown = dom ? Reflect.get(dom, "canvasIsPointInStroke") : undefined;
      if (typeof strokeHook !== "function" || canvas._id < 0) {
        const targetOps = path ? opsOf(path, "isPointInStroke") : currentPathOps;
        return isPointInStrokeOps(
          targetOps,
          nx,
          ny,
          {
            lineWidth: st.lineWidth,
            lineCap: st.lineCap,
            lineJoin: st.lineJoin,
            miterLimit: st.miterLimit,
            lineDash: st.lineDash,
            lineDashOffset: st.lineDashOffset,
          },
          st.transform,
        );
      }
      if (path) {
        enqueue({ o: "pathPush" });
        const pathOps = opsOf(path, "isPointInStroke");
        for (let i = 0; i < pathOps.length; i++) enqueue(pathOps[i]);
      }
      flushOps(true);
      try {
        return !!Reflect.apply(strokeHook, dom, [canvas._id, nx, ny]);
      } catch {
        const targetOps = path ? opsOf(path, "isPointInStroke") : currentPathOps;
        return isPointInStrokeOps(
          targetOps,
          nx,
          ny,
          {
            lineWidth: st.lineWidth,
            lineCap: st.lineCap,
            lineJoin: st.lineJoin,
            miterLimit: st.miterLimit,
            lineDash: st.lineDash,
            lineDashOffset: st.lineDashOffset,
          },
          st.transform,
        );
      } finally {
        if (path) enqueue({ o: "pathPop" });
      }
    },

    fillText(text: string, x: number, y: number, maxWidth?: number) {
      const a = [Number(x), Number(y)];
      if (!allFinite(a)) return;
      if (maxWidth !== undefined) {
        const width = Number(maxWidth);
        if (!Number.isFinite(width)) return;
        a.push(width);
      }
      noteOutlineDemand();
      emitDirection();
      emitLang();
      enqueue({ o: "fillText", s: String(text), a });
    },
    strokeText(text: string, x: number, y: number, maxWidth?: number) {
      const a = [Number(x), Number(y)];
      if (!allFinite(a)) return;
      if (maxWidth !== undefined) {
        const width = Number(maxWidth);
        if (!Number.isFinite(width)) return;
        a.push(width);
      }
      noteOutlineDemand();
      emitDirection();
      emitLang();
      enqueue({ o: "strokeText", s: String(text), a });
    },
    measureText(text: string) {
      let fontsReady = true;
      try {
        fontsReady = ksInternals.demandDeferredFonts?.() ?? true;
      } catch {
        fontsReady = true;
      }
      const fallback: TextMetricsLike = {
        width: 0,
        actualBoundingBoxLeft: 0,
        actualBoundingBoxRight: 0,
        actualBoundingBoxAscent: 0,
        actualBoundingBoxDescent: 0,
        fontBoundingBoxAscent: 0,
        fontBoundingBoxDescent: 0,
        emHeightAscent: 0,
        emHeightDescent: 0,
        hangingBaseline: 0,
        ideographicBaseline: 0,
        alphabeticBaseline: 0,
      };
      let resolvedAlign: "left" | "right" | "center" = "left";
      let direction: "ltr" | "rtl" = "ltr";
      try {
        resolvedAlign = resolvedTextAlign();
        direction = usedDirection();
      } catch {}
      const data: TextMetricsData = {
        text: String(text ?? ""),
        align: st.textAlign,
        resolvedAlign,
        baseline: st.textBaseline,
        direction,
        width: 0,
        ascent: 0,
        descent: 0,
        hanging: 0,
        ideographic: 0,
        inkDelta: 0,
        clusters: [],
      };
      if (!fontsReady) return new TextMetricsImpl(TEXT_METRICS_TOKEN, fallback, data);
      try {
        // The engine hook is optional until the wasm build takes these arguments.
        const measure: unknown = Reflect.get(dom, "canvasMeasureText");
        if (typeof measure !== "function") {
          return new TextMetricsImpl(TEXT_METRICS_TOKEN, fallback, data);
        }
        const raw: unknown = JSON.parse(
          Reflect.apply(measure, dom, [
            data.text,
            st.font,
            st.letterSpacing,
            st.wordSpacing,
            resolvedAlign,
            usedLang(),
            st.fontKerning,
          ]),
        );
        if (!isRecord(raw)) return new TextMetricsImpl(TEXT_METRICS_TOKEN, fallback, data);
        // Forward every metric the renderer reports; the em heights and
        // baselines stay at the fallback until it emits them.
        const out: TextMetricsLike = { ...fallback };
        for (const key of Object.keys(fallback) as (keyof TextMetricsLike)[]) {
          const value = Reflect.get(raw, key);
          if (typeof value === "number") out[key] = value;
        }
        data.width = out.width;
        data.ascent = out.fontBoundingBoxAscent;
        data.descent = out.fontBoundingBoxDescent;
        data.hanging = out.hangingBaseline;
        data.ideographic = out.ideographicBaseline;
        data.inkDelta = clusterNumber(Reflect.get(raw, "inkDelta"));
        data.clusters = parseEngineClusters(Reflect.get(raw, "clusters"));
        return new TextMetricsImpl(TEXT_METRICS_TOKEN, out, data);
      } catch {
        return new TextMetricsImpl(TEXT_METRICS_TOKEN, fallback, data);
      }
    },

    fillTextCluster(cluster: unknown, x: number, y: number, options?: TextClusterOptions) {
      const state = clusterState.get(cluster as object);
      if (!state) throw new TypeError("fillTextCluster: argument is not a TextCluster");
      const d = textMetricsData.get(state.metrics);
      if (!d) return;
      const px = unrestrictedDouble(x);
      const py = unrestrictedDouble(y);
      if (!Number.isFinite(px) || !Number.isFinite(py)) return;
      const opts = options ?? {};
      const effX = opts.x !== undefined ? unrestrictedDouble(opts.x) : state.x;
      const effY = opts.y !== undefined ? unrestrictedDouble(opts.y) : state.y;
      if (!Number.isFinite(effX) || !Number.isFinite(effY)) return;
      const effAlign = typeof opts.align === "string" ? opts.align : state.align;
      const effBaseline = typeof opts.baseline === "string" ? opts.baseline : state.baseline;
      // Draw with the context's current align and baseline, but place the text
      // so the cluster's own anchor lands where the caller asked for it.
      const ax = px + effX;
      const ay = py + effY;
      const width = state.cluster.width;
      const drawX =
        ax -
        alignOffset(width, effAlign, d.direction) +
        alignOffset(width, resolvedTextAlign(), d.direction);
      const drawY =
        ay - fontBaselineOffset(st.textBaseline, d) + fontBaselineOffset(effBaseline, d);
      noteOutlineDemand();
      emitDirection();
      emitLang();
      enqueue({
        o: "fillText",
        s: d.text.slice(state.cluster.start, state.cluster.end),
        a: [drawX, drawY],
      });
    },

    strokeTextCluster(cluster: unknown, x: number, y: number, options?: TextClusterOptions) {
      const state = clusterState.get(cluster as object);
      if (!state) throw new TypeError("strokeTextCluster: argument is not a TextCluster");
      const d = textMetricsData.get(state.metrics);
      if (!d) return;
      const px = unrestrictedDouble(x);
      const py = unrestrictedDouble(y);
      if (!Number.isFinite(px) || !Number.isFinite(py)) return;
      const opts = options ?? {};
      const effX = opts.x !== undefined ? unrestrictedDouble(opts.x) : state.x;
      const effY = opts.y !== undefined ? unrestrictedDouble(opts.y) : state.y;
      if (!Number.isFinite(effX) || !Number.isFinite(effY)) return;
      const effAlign = typeof opts.align === "string" ? opts.align : state.align;
      const effBaseline = typeof opts.baseline === "string" ? opts.baseline : state.baseline;
      const ax = px + effX;
      const ay = py + effY;
      const width = state.cluster.width;
      const drawX =
        ax -
        alignOffset(width, effAlign, d.direction) +
        alignOffset(width, resolvedTextAlign(), d.direction);
      const drawY =
        ay - fontBaselineOffset(st.textBaseline, d) + fontBaselineOffset(effBaseline, d);
      noteOutlineDemand();
      emitDirection();
      emitLang();
      enqueue({
        o: "strokeText",
        s: d.text.slice(state.cluster.start, state.cluster.end),
        a: [drawX, drawY],
      });
    },

    createLinearGradient(x0: number, y0: number, x1: number, y1: number) {
      const v = [
        unrestrictedDouble(x0),
        unrestrictedDouble(y0),
        unrestrictedDouble(x1),
        unrestrictedDouble(y1),
      ];
      if (!allFinite(v)) throw new TypeError("gradient coordinates must be finite");
      return new CanvasGradientShim(CANVAS_STYLE_TOKEN, { k: "linear", v, stops: [] });
    },
    createRadialGradient(x0: number, y0: number, r0: number, x1: number, y1: number, r1: number) {
      const v = [
        unrestrictedDouble(x0),
        unrestrictedDouble(y0),
        unrestrictedDouble(r0),
        unrestrictedDouble(x1),
        unrestrictedDouble(y1),
        unrestrictedDouble(r1),
      ];
      if (!allFinite(v)) throw new TypeError("gradient coordinates must be finite");
      if (v[2] < 0 || v[5] < 0) throw domExc("negative radius", "IndexSizeError");
      return new CanvasGradientShim(CANVAS_STYLE_TOKEN, { k: "radial", v, stops: [] });
    },
    createConicGradient(startAngle: number, x: number, y: number) {
      const v = [unrestrictedDouble(startAngle), unrestrictedDouble(x), unrestrictedDouble(y)];
      if (!allFinite(v)) throw new TypeError("gradient coordinates must be finite");
      return new CanvasGradientShim(CANVAS_STYLE_TOKEN, { k: "conic", v, stops: [] });
    },
    createPattern(image: unknown, repetition?: string) {
      // [LegacyNullToEmptyString]: null becomes "", but undefined stays
      // "undefined" and is not a valid repetition keyword.
      let rep: string;
      if (repetition === undefined) rep = "undefined";
      else if (repetition === null) rep = "";
      else rep = String(repetition);
      if (rep === "") rep = "repeat";
      if (!setHas(REPETITIONS, rep)) {
        throw domExc("invalid repetition", "SyntaxError");
      }
      if (
        image === null ||
        image === undefined ||
        (typeof image !== "object" && typeof image !== "function")
      ) {
        throw new TypeError("createPattern: image is not a CanvasImageSource");
      }
      const src = imageSource(image, true);
      // A video with no frame is a valid source that simply makes no pattern.
      if (!src) {
        if (isPixelLessSourceValue(image)) return null;
        throw new TypeError("createPattern: image is not a CanvasImageSource");
      }
      if (src.kind === "svgimage") {
        // An SVG <image> is a CanvasImageSource, but the shim exposes no
        // decoded size for one and the renderer resolves only <img> pixels.
        // A non-empty href that has no decoded bitmap is a broken source, which
        // HTML's "check the usability of the image argument" calls "bad".
        const href = nodeAttr(src.id, "href") ?? nodeAttr(src.id, "xlink:href");
        if (href === null || href === "") return null;
        let size: ArrayLike<number> | null = null;
        try {
          size = dom.imageNaturalSize(src.id);
        } catch {}
        if (!size || size.length < 2) {
          throw domExc("broken SVG image", "InvalidStateError");
        }
        return null;
      }
      if (src.kind === "canvas") {
        const width = Number(Reflect.get(image, "width"));
        const height = Number(Reflect.get(image, "height"));
        if (!(width > 0) || !(height > 0)) {
          throw domExc("zero-sized canvas", "InvalidStateError");
        }
        flushSourceContext(image);
      }
      if (src.kind === "img") {
        // An image with no source is not an error; it simply cannot make a
        // pattern yet. The wasm-resolved src is authoritative, so a forged
        // page attribute cannot turn a missing source into a pattern.
        if (!src.src) {
          const srcsetAttr = nodeAttr(src.id, "srcset");
          if (srcsetAttr === null || srcsetAttr === "") return null;
        }
        if (!Reflect.get(image, "complete")) return null;
        const naturalWidth = Number(Reflect.get(image, "naturalWidth"));
        const naturalHeight = Reflect.get(image, "naturalHeight");
        const badWidth = !(naturalWidth > 0);
        const badHeight = typeof naturalHeight === "number" && !(naturalHeight > 0);
        if (badWidth || badHeight) {
          // A broken request has no decoded size at all; a zero-sized SVG
          // still reports [0, height] and simply cannot make a pattern.
          let size: ArrayLike<number> | null = null;
          try {
            size = dom.imageNaturalSize(src.id);
          } catch {}
          if (!size || size.length < 2) {
            throw domExc("broken image", "InvalidStateError");
          }
          return null;
        }
      }
      // A clean source is copied at creation so later changes cannot repaint
      // the pattern. A tainted source keeps the live id: the renderer
      // propagates its taint, and copying would paint a clean empty tile.
      let patternSrc: CanvasImageSource = src;
      let snapshotCanvas: CanvasElementLike | null = null;
      let clean = true;
      if (src.kind === "canvas") {
        try {
          clean = !!dom.canvasIsOriginClean(src.id);
        } catch {}
      } else if (src.kind === "img") {
        clean = src.oc;
      }
      if (clean && !(image instanceof ImageBitmapImpl)) {
        const snapshot = snapshotPatternSource(src, image);
        if (snapshot) {
          patternSrc = snapshot.src;
          snapshotCanvas = snapshot.canvas;
        }
      }
      const spec: CanvasPatternSpec = {
        k: "pattern",
        id: patternSrc.id,
        rep: patternSrc.kind + ":" + rep,
      };
      if (patternSrc.kind === "img" && !patternSrc.oc) defineFlag(spec, "oc", false);
      const pattern = new CanvasPatternShim(CANVAS_STYLE_TOKEN, spec);
      if (snapshotCanvas) patternSnapshots.set(pattern, snapshotCanvas);
      return pattern;
    },

    drawImage(img: unknown, ...args: number[]) {
      if (
        img === null ||
        img === undefined ||
        (typeof img !== "object" && typeof img !== "function")
      ) {
        throw new TypeError("drawImage: image is not a CanvasImageSource");
      }
      const src = imageSource(img);
      // A video with no frame, or an SVG <image>, is a valid source that draws nothing.
      if (!src) {
        if (isPixelLessSourceValue(img)) return;
        throw new TypeError("drawImage: image is not a CanvasImageSource");
      }
      // An OffscreenCanvas draws from its registered backing canvas, whose
      // dimensions are the ones the renderer samples.
      const resolved = resolveCanvasSource(img);
      let srcWidth = 0;
      let srcHeight = 0;
      if (src.kind === "canvas" && isRecord(resolved)) {
        srcWidth = Number(Reflect.get(resolved, "width"));
        srcHeight = Number(Reflect.get(resolved, "height"));
        if (!(img instanceof ImageBitmapImpl) && (!(srcWidth > 0) || !(srcHeight > 0))) {
          throw domExc("zero-sized canvas", "InvalidStateError");
        }
      }
      const normalized = validateDrawImageArgs(args);
      if (normalized === null) return;
      const a = normalized;
      if (src.kind === "canvas") flushSourceContext(img);
      const op: CanvasOp = { o: "drawImage", s: src.kind, id: src.id, a };
      if (src.kind === "canvas") {
        op.sw = srcWidth;
        op.sh = srcHeight;
      }
      if (src.kind === "img" && !src.oc) defineFlag(op, "oc", false);
      enqueue(op);
      flushOps();
    },

    createImageData(a: unknown, b?: unknown, settings?: unknown) {
      if (a === null) throw new TypeError("createImageData: null is not an ImageData");
      if (typeof a === "object") {
        if (!isImageDataValue(a)) {
          throw new TypeError("createImageData: argument is not an ImageData");
        }
        return makeImageData(a.width, a.height);
      }
      if (b === undefined) throw new TypeError("createImageData: height is required");
      const width = imageDataDimension(a);
      const height = imageDataDimension(b);
      if (width === 0 || height === 0) throw domExc("zero-size", "IndexSizeError");
      return makeImageData(width, height, undefined, settings);
    },

    putImageData(
      img: unknown,
      dx: number,
      dy: number,
      dirtyX?: number,
      dirtyY?: number,
      dirtyWidth?: number,
      dirtyHeight?: number,
    ) {
      if (!isImageDataValue(img)) {
        throw new TypeError("putImageData: argument is not an ImageData");
      }
      const iw = img.width;
      const ih = img.height;
      const rect = normalizePutImageDataDirtyRect(
        iw,
        ih,
        dx,
        dy,
        dirtyX,
        dirtyY,
        dirtyWidth,
        dirtyHeight,
      );
      if (rect === null) return;
      const { srcX, srcY, srcW, srcH, dstX: x0, dstY: y0 } = rect;
      const cropped = srcX !== 0 || srcY !== 0 || srcW !== iw || srcH !== ih;
      // A float16 ImageData is widened to the unorm8 surface before cropping.
      const source = imageDataBytes(img);
      const data = cropped
        ? cropBitmapPixels({ width: iw, height: ih, data: source }, srcX, srcY, srcW, srcH)
        : source;
      if (x0 === 0 && y0 === 0 && srcW === curW() && srcH === curH()) {
        if (!isLive()) {
          dbg.last = "stale";
          return;
        }
        ensureSize();
        if (q.length > 0) {
          flushOps(true);
        }
        const byteLength = srcW * srcH * 4;
        if (data.length === byteLength) {
          if (putStaging?.length !== byteLength) putStaging = new Uint8ClampedArray(byteLength);
          putStaging.set(data);
          pendingFullPut = { w: srcW, h: srcH, data: putStaging };
        } else {
          pendingFullPut = { w: srcW, h: srcH, data: data.slice(0, byteLength) };
        }
        schedulePush();
        return;
      }
      if (!isLive()) {
        dbg.last = "stale";
        return;
      }
      ensureSize();
      flushOps(true);
      try {
        const bytes = new Uint8Array(data.buffer, data.byteOffset, srcW * srcH * 4);
        dom.canvasPutImageData(canvas._id, x0, y0, srcW, srcH, bytes);
      } catch (e) {
        dbg.last = "put threw: " + errorMessage(e);
      }
      schedulePush();
    },

    getImageData(sx: number, sy: number, sw: number, sh: number, ...rest: unknown[]) {
      const fx = Number(sx);
      const fy = Number(sy);
      const fw = Number(sw);
      const fh = Number(sh);
      if (!allFinite([fx, fy, fw, fh])) {
        throw new TypeError("getImageData: arguments must be finite");
      }
      let x = Math.trunc(fx);
      let y = Math.trunc(fy);
      let w = Math.trunc(fw);
      let h = Math.trunc(fh);
      if (
        x < -2147483648 ||
        x > 2147483647 ||
        y < -2147483648 ||
        y > 2147483647 ||
        w < -2147483648 ||
        w > 2147483647 ||
        h < -2147483648 ||
        h > 2147483647
      ) {
        throw new TypeError("getImageData: arguments out of [EnforceRange] long range");
      }
      // Negative sizes flip the origin; the result is still top-to-bottom,
      // left-to-right.
      if (w < 0) {
        x += w;
        w = -w;
      }
      if (h < 0) {
        y += h;
        h = -h;
      }
      if (w === 0 || h === 0) throw domExc("zero-size", "IndexSizeError");
      if (w * h > MAX_IMAGE_DATA_PIXELS) {
        throw new TypeError("getImageData: size exceeds the supported range");
      }
      // The pixel format decides the returned array representation; the
      // surface itself is always unorm8 sRGB.
      const float16 =
        imageDataPixelFormat(rest[0]) === "rgba-float16" ? makeFloat16ImageData(w, h) : null;
      if (!isLive()) return float16 ?? makeImageData(w, h);
      flushOps(true);
      try {
        if (!dom.canvasIsOriginClean(canvas._id)) {
          throw domExc("The canvas has been tainted by cross-origin data.", "SecurityError");
        }
      } catch (e) {
        if (e != null && Reflect.get(Object(e), "name") === "SecurityError") throw e;
        // Bridge failure — fall through to the (fail-closed)
        // wasm read; if the surface is tainted the pixels
        // still won't leak.
      }
      const out = float16 ?? makeImageData(w, h);
      try {
        const bytes: Uint8Array = dom.canvasGetImageData(canvas._id, x | 0, y | 0, w, h);
        if (bytes && bytes.length === w * h * 4) {
          const data = out.data;
          if (data instanceof Uint8ClampedArray) {
            data.set(bytes);
          } else {
            // The surface stores unorm8 sRGB; float16 components are 0..1.
            const count = Math.min(data.length, bytes.length);
            for (let i = 0; i < count; i++) data[i] = bytes[i] / 255;
          }
        }
      } catch (e) {
        dbg.last = "get threw: " + errorMessage(e);
      }
      return out;
    },

    __ksFlushForRead() {
      flushOps(true);
    },

    __ksConnectedPush() {
      pushNow();
    },
  };

  return ctx;
}

// ---- ImageBitmap ---------------------------------------------------------

type BitmapPixels = { width: number; height: number; data: Uint8ClampedArray };

type CanvasElementLike = {
  readonly _id: number;
  width: number;
  height: number;
  getContext(contextType: "2d"): Idl.RenderingContext | null;
};

type ImageElementLike = {
  readonly _id: number;
  readonly complete: boolean;
  readonly naturalWidth: number;
  readonly naturalHeight: number;
  decode(): Promise<void>;
  setAttribute(name: string, value: string): void;
};

type BlobLike = {
  readonly type: string;
  readonly size: number;
  arrayBuffer(): Promise<ArrayBuffer>;
};

type ImageBitmapState = {
  width: number;
  height: number;
  data: Uint8ClampedArray | null;
  canvas: CanvasElementLike | null;
};

const IMAGE_BITMAP_TOKEN = Symbol("kitesurfImageBitmap");
const bitmapStates = new WeakMap<ImageBitmapImpl, ImageBitmapState>();

export class ImageBitmapImpl implements Idl.ImageBitmap {
  constructor(
    token: symbol | undefined = undefined,
    width?: number,
    height?: number,
    data?: Uint8ClampedArray,
  ) {
    if (token !== IMAGE_BITMAP_TOKEN || width === undefined || height === undefined || !data) {
      throw new TypeError("Illegal constructor");
    }
    bitmapStates.set(this, { width, height, data, canvas: null });
  }
  get width(): number {
    const state = bitmapStates.get(this);
    return state && state.data ? state.width : 0;
  }
  get height(): number {
    const state = bitmapStates.get(this);
    return state && state.data ? state.height : 0;
  }
  get [Symbol.toStringTag](): string {
    return "ImageBitmap";
  }
  close(): void {
    const state = bitmapStates.get(this);
    if (!state || !state.data) return;
    state.data = null;
    const canvas = state.canvas;
    state.canvas = null;
    if (canvas) {
      try {
        dom.clearCanvasPixels(canvas._id);
      } catch {}
    }
  }
}

Object.defineProperty(ImageBitmapImpl, "name", { value: "ImageBitmap", configurable: true });
for (const key of ["width", "height", "close"] as const) {
  const desc = Object.getOwnPropertyDescriptor(ImageBitmapImpl.prototype, key);
  if (desc) Object.defineProperty(ImageBitmapImpl.prototype, key, { ...desc, enumerable: true });
}

function isCanvasElementLike(value: unknown): value is CanvasElementLike {
  if (typeof value !== "object" || value === null) return false;
  return (
    typeof Reflect.get(value, "_id") === "number" &&
    typeof Reflect.get(value, "width") === "number" &&
    typeof Reflect.get(value, "height") === "number" &&
    typeof Reflect.get(value, "getContext") === "function"
  );
}

function isImageElementLike(value: unknown): value is ImageElementLike {
  if (typeof value !== "object" || value === null) return false;
  return (
    typeof Reflect.get(value, "_id") === "number" &&
    typeof Reflect.get(value, "complete") === "boolean" &&
    typeof Reflect.get(value, "naturalWidth") === "number" &&
    typeof Reflect.get(value, "naturalHeight") === "number" &&
    typeof Reflect.get(value, "decode") === "function" &&
    typeof Reflect.get(value, "setAttribute") === "function"
  );
}

function isBlobLike(value: unknown): value is BlobLike {
  if (typeof value !== "object" || value === null) return false;
  const BlobCtor = ksGlobal.Blob;
  if (typeof BlobCtor === "function" && value instanceof BlobCtor) return true;
  return (
    typeof Reflect.get(value, "arrayBuffer") === "function" &&
    typeof Reflect.get(value, "type") === "string" &&
    typeof Reflect.get(value, "size") === "number"
  );
}

function makeTempCanvas(
  width: number,
  height: number,
): { canvas: CanvasElementLike; ctx: Idl.RenderingContext } | null {
  const doc = ksGlobal.document;
  if (!doc) return null;
  const element: unknown = doc.createElement("canvas");
  if (!isCanvasElementLike(element)) return null;
  element.width = width;
  element.height = height;
  const ctx = element.getContext("2d");
  return ctx ? { canvas: element, ctx } : null;
}

function readCanvasPixels(ctx: Idl.RenderingContext, width: number, height: number): BitmapPixels {
  if (!isRecord(ctx)) throw domExc("cannot read canvas pixels", "InvalidStateError");
  const get = Reflect.get(ctx, "getImageData");
  if (typeof get !== "function") throw domExc("cannot read canvas pixels", "InvalidStateError");
  const imageData: unknown = Reflect.apply(get, ctx, [0, 0, width, height]);
  if (!isRecord(imageData)) throw domExc("cannot read canvas pixels", "InvalidStateError");
  const data = Reflect.get(imageData, "data");
  if (!(data instanceof Uint8ClampedArray)) {
    throw domExc("cannot read canvas pixels", "InvalidStateError");
  }
  // getImageData already returns a fresh buffer of the requested size, so only
  // an unexpected length needs the defensive copy.
  const expected = width * height * 4;
  return { width, height, data: data.length === expected ? data : new Uint8ClampedArray(data) };
}

// A pattern captures its source pixels when it is created, so a later <img>
// src change or canvas mutation cannot repaint it. The copy is a hidden canvas
// because the renderer samples canvas sources by node id.
function snapshotPatternSource(
  source: CanvasImageSource,
  image: object,
): { src: CanvasImageSource; canvas: CanvasElementLike } | null {
  let width: number;
  let height: number;
  if (source.kind === "canvas") {
    width = Math.trunc(Number(Reflect.get(image, "width")));
    height = Math.trunc(Number(Reflect.get(image, "height")));
  } else if (source.kind === "img") {
    width = Math.trunc(Number(Reflect.get(image, "naturalWidth")));
    height = Math.trunc(Number(Reflect.get(image, "naturalHeight")));
  } else {
    return null;
  }
  if (
    !(width > 0) ||
    !(height > 0) ||
    width > MAX_PATTERN_SNAPSHOT_DIM ||
    height > MAX_PATTERN_SNAPSHOT_DIM
  ) {
    return null;
  }
  const temp = makeTempCanvas(width, height);
  if (!temp || !isRecord(temp.ctx)) return null;
  const draw = Reflect.get(temp.ctx, "drawImage");
  if (typeof draw !== "function") return null;
  try {
    Reflect.apply(draw, temp.ctx, [image, 0, 0]);
  } catch {
    return null;
  }
  const flush = Reflect.get(temp.ctx, "__ksFlushForRead");
  if (typeof flush === "function") {
    try {
      Reflect.apply(flush, temp.ctx, []);
    } catch {}
  }
  return { src: { id: temp.canvas._id, kind: "canvas" }, canvas: temp.canvas };
}

function pixelsFromCanvas(canvas: CanvasElementLike): BitmapPixels {
  const width = Math.trunc(Number(canvas.width));
  const height = Math.trunc(Number(canvas.height));
  if (!(width > 0) || !(height > 0)) {
    throw domExc("canvas has no pixels", "InvalidStateError");
  }
  const ctx = canvas.getContext("2d");
  if (!ctx) throw domExc("canvas has no 2d context", "InvalidStateError");
  return readCanvasPixels(ctx, width, height);
}

function pixelsFromImage(image: ImageElementLike): BitmapPixels {
  const width = Number(image.naturalWidth);
  const height = Number(image.naturalHeight);
  if (!(width > 0) || !(height > 0)) {
    throw domExc("image is not decoded", "InvalidStateError");
  }
  const temp = makeTempCanvas(width, height);
  if (!temp || !isRecord(temp.ctx)) {
    throw domExc("cannot allocate image pixels", "InvalidStateError");
  }
  const draw = Reflect.get(temp.ctx, "drawImage");
  if (typeof draw !== "function") throw domExc("cannot draw image", "InvalidStateError");
  Reflect.apply(draw, temp.ctx, [image, 0, 0]);
  return readCanvasPixels(temp.ctx, width, height);
}

function base64FromBytes(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += Reflect.apply(String.fromCharCode, null, bytes.subarray(i, i + 0x8000));
  }
  return ksGlobal.btoa(binary);
}

async function pixelsFromBlob(blob: BlobLike): Promise<BitmapPixels> {
  const bytes = new Uint8Array(await blob.arrayBuffer());
  if (bytes.length === 0) throw domExc("blob has no image data", "InvalidStateError");
  const doc = ksGlobal.document;
  if (!doc) throw domExc("no document to decode the blob", "InvalidStateError");
  const type = blob.type ? blob.type : "image/png";
  const url = "data:" + type + ";base64," + base64FromBytes(bytes);
  const element: unknown = doc.createElement("img");
  if (!isImageElementLike(element)) {
    throw domExc("cannot decode blob", "InvalidStateError");
  }
  // The shim delivers data: URLs to detached images, so the bitmap never
  // perturbs the page's DOM or layout.
  element.setAttribute("src", url);
  try {
    await element.decode();
    return pixelsFromImage(element);
  } catch (error) {
    if (error instanceof Error && error.name === "SecurityError") throw error;
    throw domExc("cannot decode blob", "InvalidStateError");
  }
}

async function sourcePixels(value: unknown): Promise<BitmapPixels> {
  const source = resolveCanvasSource(value);
  if (source instanceof ImageBitmapImpl) {
    const state = bitmapStates.get(source);
    if (!state || !state.data) throw domExc("ImageBitmap is closed", "InvalidStateError");
    return {
      width: state.width,
      height: state.height,
      data: new Uint8ClampedArray(state.data),
    };
  }
  if (isImageDataValue(source)) {
    return {
      width: source.width,
      height: source.height,
      // Copy: the bitmap must not alias the caller's buffer.
      data: new Uint8ClampedArray(imageDataBytes(source)),
    };
  }
  if (isCanvasElementLike(source)) return pixelsFromCanvas(source);
  if (isImageElementLike(source)) {
    if (!source.complete) throw domExc("image is not decoded", "InvalidStateError");
    return pixelsFromImage(source);
  }
  if (isBlobLike(source)) return pixelsFromBlob(source);
  throw new TypeError("createImageBitmap: source is not an ImageBitmapSource");
}

function bitmapLong(value: unknown): number {
  if (typeof value === "bigint") {
    throw new TypeError("createImageBitmap: crop values must be numbers");
  }
  const n = Number(value);
  if (!Number.isFinite(n)) return 0;
  return n | 0;
}

function bitmapResizeDimension(value: unknown): number {
  const n = Number(value) >>> 0;
  if (n === 0) throw domExc("resize dimension is zero", "InvalidStateError");
  return n;
}

function cropBitmapPixels(
  source: BitmapPixels,
  sx: number,
  sy: number,
  sw: number,
  sh: number,
): Uint8ClampedArray {
  const out = new Uint8ClampedArray(sw * sh * 4);
  const x0 = Math.max(0, sx);
  const y0 = Math.max(0, sy);
  const x1 = Math.min(source.width, sx + sw);
  const y1 = Math.min(source.height, sy + sh);
  const copyW = x1 - x0;
  const copyH = y1 - y0;
  if (copyW <= 0 || copyH <= 0) return out;
  const dstX = x0 - sx;
  const dstY = y0 - sy;
  for (let row = 0; row < copyH; row++) {
    const src = ((y0 + row) * source.width + x0) * 4;
    const dst = ((dstY + row) * sw + dstX) * 4;
    out.set(source.data.subarray(src, src + copyW * 4), dst);
  }
  return out;
}

function resizeBitmapPixels(
  data: Uint8ClampedArray,
  width: number,
  height: number,
  outWidth: number,
  outHeight: number,
): Uint8ClampedArray {
  if (width === outWidth && height === outHeight) return data;
  const out = new Uint8ClampedArray(outWidth * outHeight * 4);
  for (let y = 0; y < outHeight; y++) {
    const sy = Math.min(height - 1, Math.floor((y * height) / outHeight));
    for (let x = 0; x < outWidth; x++) {
      const sx = Math.min(width - 1, Math.floor((x * width) / outWidth));
      const src = (sy * width + sx) * 4;
      const dst = (y * outWidth + x) * 4;
      out[dst] = data[src];
      out[dst + 1] = data[src + 1];
      out[dst + 2] = data[src + 2];
      out[dst + 3] = data[src + 3];
    }
  }
  return out;
}

export async function createImageBitmap(
  source: unknown,
  ...args: unknown[]
): Promise<ImageBitmapImpl> {
  let options: unknown;
  let crop: { sx: number; sy: number; sw: number; sh: number } | null = null;
  if (args.length === 1) {
    options = args[0];
  } else if (args.length >= 4) {
    crop = {
      sx: bitmapLong(args[0]),
      sy: bitmapLong(args[1]),
      sw: bitmapLong(args[2]),
      sh: bitmapLong(args[3]),
    };
    if (args.length >= 5) options = args[4];
  } else if (args.length !== 0) {
    throw new TypeError("createImageBitmap: invalid arguments");
  }

  const pixels = await sourcePixels(source);
  let sx = 0;
  let sy = 0;
  let width = pixels.width;
  let height = pixels.height;
  if (crop) {
    sx = crop.sx;
    sy = crop.sy;
    let sw = crop.sw;
    let sh = crop.sh;
    if (sw === 0 || sh === 0) {
      throw new RangeError("createImageBitmap: crop dimensions are zero");
    }
    // HTML rejects a zero extent first, then normalizes a negative one by
    // moving the origin back by that extent.
    if (sw < 0) {
      sx += sw;
      sw = -sw;
    }
    if (sh < 0) {
      sy += sh;
      sh = -sh;
    }
    width = sw;
    height = sh;
  }
  if (width * height > MAX_IMAGE_DATA_PIXELS) {
    throw domExc("ImageBitmap is too large", "InvalidStateError");
  }
  let data = crop ? cropBitmapPixels(pixels, sx, sy, width, height) : pixels.data;

  if (isRecord(options)) {
    const resizeWidth = Reflect.get(options, "resizeWidth");
    const resizeHeight = Reflect.get(options, "resizeHeight");
    const outWidth = resizeWidth === undefined ? width : bitmapResizeDimension(resizeWidth);
    const outHeight = resizeHeight === undefined ? height : bitmapResizeDimension(resizeHeight);
    if (outWidth * outHeight > MAX_IMAGE_DATA_PIXELS) {
      throw domExc("ImageBitmap is too large", "InvalidStateError");
    }
    data = resizeBitmapPixels(data, width, height, outWidth, outHeight);
    width = outWidth;
    height = outHeight;
  }

  return new ImageBitmapImpl(IMAGE_BITMAP_TOKEN, width, height, data);
}

// Track 03's OffscreenCanvas builds a bitmap from pixels it already owns.
export function makeImageBitmapFromPixels(
  width: number,
  height: number,
  data: Uint8ClampedArray,
): ImageBitmapImpl {
  if (
    !(width > 0) ||
    !(height > 0) ||
    width * height > MAX_IMAGE_DATA_PIXELS ||
    data.length !== width * height * 4
  ) {
    throw domExc("ImageBitmap pixels do not match the size", "InvalidStateError");
  }
  return new ImageBitmapImpl(IMAGE_BITMAP_TOKEN, width, height, data);
}

// Track 03's OffscreenCanvas registers the private canvas its context draws
// into. Keeping the pairing here means the page object needs no `_id`.
export function registerOffscreenCanvasBacking(offscreen: object, backing: Canvas2DHost): void {
  if (typeof offscreen !== "object" || offscreen === null) {
    throw new TypeError("registerOffscreenCanvasBacking: offscreen must be an object");
  }
  offscreenBackingSet(offscreen, backing);
}

// Queue materialization: pixels become a hidden canvas once, then drawImage
// and createPattern use it as a canvas source.
function materializeBitmap(bitmap: ImageBitmapImpl): CanvasImageSource | null {
  const state = bitmapStates.get(bitmap);
  if (!state || !state.data) throw domExc("ImageBitmap is closed", "InvalidStateError");
  if (state.canvas) return { id: state.canvas._id, kind: "canvas" };
  const temp = makeTempCanvas(state.width, state.height);
  if (!temp || !isRecord(temp.ctx)) return null;
  const put = Reflect.get(temp.ctx, "putImageData");
  if (typeof put !== "function") return null;
  const imageData = makeImageData(state.width, state.height, state.data);
  Reflect.apply(put, temp.ctx, [imageData, 0, 0]);
  const flush = Reflect.get(temp.ctx, "__ksFlushForRead");
  if (typeof flush === "function") Reflect.apply(flush, temp.ctx, []);
  state.canvas = temp.canvas;
  return { id: temp.canvas._id, kind: "canvas" };
}

// The page realm gets these before installGlobals' IDL stubs run, so the stub
// ImageBitmap never replaces the real one.
if (typeof ksGlobalByKey.ImageBitmap === "undefined") {
  ksGlobalByKey.ImageBitmap = ImageBitmapImpl;
}
if (typeof ksGlobalByKey.createImageBitmap === "undefined") {
  ksGlobalByKey.createImageBitmap = createImageBitmap;
}

(function installContextForwarders(): void {
  const proto = CanvasRenderingContext2DImpl.prototype;
  const template = buildContextImpl({ _id: -1 });
  for (const key of Object.getOwnPropertyNames(template)) {
    const d = Object.getOwnPropertyDescriptor(template, key);
    if (!d) continue;
    const enumerable = !key.startsWith("__ks");
    if (typeof d.value === "function") {
      const forward = named(
        function (this: unknown) {
          const impl = implOf(this);
          const member = impl[key];
          if (typeof member !== "function") throw new TypeError("Illegal invocation");
          // eslint-disable-next-line prefer-rest-params
          return Reflect.apply(member, impl, arguments);
        },
        key,
        d.value.length,
      );
      Object.defineProperty(proto, key, {
        value: forward,
        writable: true,
        enumerable,
        configurable: true,
      });
    } else {
      const get = named(
        function (this: unknown) {
          return implOf(this)[key];
        },
        `get ${key}`,
        0,
      );
      const set = d.set
        ? named(
            function (this: unknown, value: unknown) {
              implOf(this)[key] = value;
            },
            `set ${key}`,
            1,
          )
        : undefined;
      Object.defineProperty(proto, key, { get, set, enumerable, configurable: true });
    }
  }
})();

// The canvas interfaces are pinned by the shim's entry point once the page
// globals exist: exact names, arities, enumerability and receiver brands.
export function finalizeCanvasInterfaces(): void {
  finalizeInterface(Path2D, idlInterfaceMeta("Path2D", { brandOps: true }));
  finalizeInterface(
    TextMetricsImpl,
    idlInterfaceMeta("TextMetrics", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(ImageDataImpl, idlInterfaceMeta("ImageData", { brandAttrs: true }));
  finalizeInterface(CanvasGradientShim, idlInterfaceMeta("CanvasGradient", { brandOps: true }));
  finalizeInterface(CanvasPatternShim, idlInterfaceMeta("CanvasPattern", { brandOps: true }));
  finalizeInterface(
    CanvasRenderingContext2DImpl,
    idlInterfaceMeta("CanvasRenderingContext2D", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(
    ImageBitmapImpl,
    idlInterfaceMeta("ImageBitmap", { brandOps: true, brandAttrs: true }),
  );
}
