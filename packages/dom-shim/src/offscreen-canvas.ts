// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements OffscreenCanvas, its 2D and bitmaprenderer contexts, and the
// HTMLCanvasElement control-transfer helpers. The backing surface stays in a
// private WeakMap: node-base.ts keys listeners by a numeric `_id`, so an id here
// would share the backing <canvas>'s listener list.

import type * as Idl from "./idl/types.generated.js";
import type { CanvasRenderingContext2DImpl } from "./canvas2d.js";
import { ImageBitmapImpl, makeCanvas2DContext } from "./canvas2d.js";
import { KsEventTarget } from "./node-base.js";
import { canvas2dCache } from "./registries.js";
import { dom, documentImpl, ksGlobal, nextSyntheticId } from "./state.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

// The renderer clamps a canvas surface to 4096 per axis, matching canvas2d.ts's
// MAX_IMAGE_DATA_PIXELS.
const MAX_OFFSCREEN_PIXELS = 4096 * 4096;

const PNG_TYPE = "image/png";

// 1x1 transparent PNG, the encoding fallback when the wasm surface has no pixels
// (the same bytes element/canvas.ts serves as its toDataURL fallback).
const FALLBACK_PNG = new Uint8Array([
  137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 1, 0, 0, 0, 1, 8, 4, 0, 0,
  0, 181, 28, 12, 2, 0, 0, 0, 11, 73, 68, 65, 84, 120, 218, 99, 100, 0, 2, 0, 0, 10, 0, 2, 255, 229,
  196, 165, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
]);

// Captured at shim init: page code shares this realm and can replace
// globalThis.DOMException with a class that drops the name.
const OffscreenDOMException = ksGlobal.DOMException;

function domException(message: string, name: string): Error {
  try {
    return new OffscreenDOMException(message, name);
  } catch {
    return Object.assign(new Error(message), { name });
  }
}

export type OffscreenBackingCanvas = {
  _id: number;
  width: number;
  height: number;
  isConnected?: boolean;
  __ks2dCtx?: CanvasRenderingContext2DImpl;
  __ksBitmapCtx?: ImageBitmapRenderingContext;
};

type BackingCacheEntry = { deref(): OffscreenBackingCanvas | undefined };

const NativeWeakRef: typeof WeakRef | undefined = ksGlobal.WeakRef;
function backingEntry(backing: OffscreenBackingCanvas): BackingCacheEntry {
  return NativeWeakRef ? new NativeWeakRef(backing) : { deref: () => backing };
}

// A released OffscreenCanvas owns its surface: after transferControlToOffscreen
// the placeholder element can no longer acquire a context, so the cache entry and
// the wasm surface are released with the offscreen canvas.
const offscreenSurfaceReaper = (() => {
  try {
    const FR: typeof FinalizationRegistry | undefined = ksGlobal.FinalizationRegistry;
    if (typeof FR !== "function") return null;
    return new FR((held: { id: number; entry: BackingCacheEntry }) => {
      if (canvas2dCache.get(held.id) !== held.entry) return;
      canvas2dCache.delete(held.id);
      try {
        dom?.clearCanvasPixels?.(held.id);
      } catch {}
    });
  } catch {
    return null;
  }
})();

// ---- OffscreenCanvas -----------------------------------------------------

type ContextHandlerName = "contextlost" | "contextrestored";
type ContextHandlerFn = (event: Idl.Event) => unknown;
type ContextHandlerSlot = { fn: ContextHandlerFn; wrapper: Idl.EventListener };

type OffscreenCanvasMode = "none" | "2d" | "bitmaprenderer";

type OffscreenCanvasState = {
  backing: OffscreenBackingCanvas;
  entry: BackingCacheEntry;
  width: number;
  height: number;
  mode: OffscreenCanvasMode;
  context: OffscreenCanvasRenderingContext2D | ImageBitmapRenderingContext | null;
  inner2d: CanvasRenderingContext2DImpl | null;
  handlers: Partial<Record<ContextHandlerName, ContextHandlerSlot>>;
};

const offscreenStates = new WeakMap<object, OffscreenCanvasState>();

function offscreenState(value: unknown): OffscreenCanvasState {
  if (typeof value !== "object" || value === null) throw new TypeError("Illegal invocation");
  const state = offscreenStates.get(value);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

const OFFSCREEN_CANVAS_TOKEN = Symbol("kitesurfOffscreenCanvas");

const OFFSCREEN_CONTEXT_IDS: readonly Idl.OffscreenRenderingContextId[] = [
  "2d",
  "bitmaprenderer",
  "webgl",
  "webgl2",
  "webgpu",
];

const COLOR_SPACES: readonly Idl.PredefinedColorSpace[] = [
  "srgb",
  "srgb-linear",
  "display-p3",
  "display-p3-linear",
];

const COLOR_TYPES: readonly Idl.CanvasColorType[] = ["unorm8", "float16"];

type Canvas2DAttributes = {
  alpha: boolean;
  colorSpace: Idl.PredefinedColorSpace;
  colorType: Idl.CanvasColorType;
  desynchronized: boolean;
  willReadFrequently: boolean;
};

function defaultContext2DAttributes(): Canvas2DAttributes {
  return {
    alpha: true,
    colorSpace: "srgb",
    colorType: "unorm8",
    desynchronized: false,
    willReadFrequently: false,
  };
}

// `[EnforceRange] unsigned long long`: negative, non-finite and out-of-range
// inputs are a TypeError, not the silent wrap a plain WebIDL conversion produces.
function enforceUnsignedLongLong(value: unknown, name: string): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError(`Failed to construct 'OffscreenCanvas': ${name} is not a number`);
  }
  const n = Number(value);
  if (!Number.isFinite(n) || n < 0 || n > Number.MAX_SAFE_INTEGER) {
    throw new TypeError(`Failed to construct 'OffscreenCanvas': ${name} is out of range`);
  }
  return Math.trunc(n);
}

function isBackingCanvas(value: unknown): value is OffscreenBackingCanvas {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "_id") === "number" &&
    typeof Reflect.get(value, "width") === "number" &&
    typeof Reflect.get(value, "height") === "number"
  );
}

// A detached <canvas> when a document exists; otherwise a synthetic surface keyed
// by a negative node id, which is what a unit-test realm gets.
function createBackingSurface(width: number, height: number): OffscreenBackingCanvas {
  const document = documentImpl;
  if (document && typeof document.createElement === "function") {
    const created: unknown = document.createElement("canvas");
    if (isBackingCanvas(created)) {
      created.width = width;
      created.height = height;
      return created;
    }
  }
  return { _id: nextSyntheticId(), width, height, isConnected: false };
}

function ensureBackingRegistered(state: OffscreenCanvasState): void {
  if (canvas2dCache.get(state.backing._id) === state.entry) return;
  canvas2dCache.set(state.backing._id, state.entry);
}

// Optional hook wired by index.ts to canvas2d.ts's registerOffscreenCanvasBacking.
let backingRegistrar: ((offscreen: object, backing: OffscreenBackingCanvas) => void) | null = null;

export function setOffscreenBackingRegistrar(
  registrar: (offscreen: object, backing: OffscreenBackingCanvas) => void,
): void {
  backingRegistrar = typeof registrar === "function" ? registrar : null;
}

function notifyBackingRegistrar(offscreen: object, backing: OffscreenBackingCanvas): void {
  backingRegistrar?.(offscreen, backing);
}

function contextHandler(canvas: OffscreenCanvas, type: ContextHandlerName): Idl.EventHandler {
  const slot = offscreenState(canvas).handlers[type];
  return slot ? slot.fn : null;
}

// WebIDL event handler attributes: the assigned function is registered as a real
// listener, so it keeps its registration order against addEventListener calls.
function setContextHandler(
  canvas: OffscreenCanvas,
  type: ContextHandlerName,
  value: Idl.EventHandler,
): void {
  const state = offscreenState(canvas);
  const previous = state.handlers[type];
  if (previous) {
    canvas.removeEventListener(type, previous.wrapper, false);
    delete state.handlers[type];
  }
  if (typeof value !== "function") return;
  const wrapper: Idl.EventListener = (event) => {
    Reflect.apply(value, canvas, [event]);
  };
  state.handlers[type] = { fn: value, wrapper };
  canvas.addEventListener(type, wrapper, false);
}

class OffscreenCanvas extends KsEventTarget {
  constructor(width: unknown, height: unknown, token?: symbol, backing?: OffscreenBackingCanvas) {
    super();
    if (arguments.length < 2) {
      throw new TypeError("Failed to construct 'OffscreenCanvas': 2 arguments required");
    }
    const w = enforceUnsignedLongLong(width, "width");
    const h = enforceUnsignedLongLong(height, "height");
    const explicit = token === OFFSCREEN_CANVAS_TOKEN && backing !== undefined ? backing : null;
    const surface = explicit ?? createBackingSurface(w, h);
    const entry = backingEntry(surface);
    canvas2dCache.set(surface._id, entry);
    offscreenStates.set(this, {
      backing: surface,
      entry,
      width: explicit ? surface.width : w,
      height: explicit ? surface.height : h,
      mode: "none",
      context: null,
      inner2d: null,
      handlers: {},
    });
    try {
      offscreenSurfaceReaper?.register(this, { id: surface._id, entry });
    } catch {}
    notifyBackingRegistrar(this, surface);
  }

  get width(): number {
    return offscreenState(this).width;
  }
  set width(value: number) {
    resizeOffscreenCanvas(this, "width", value);
  }

  get height(): number {
    return offscreenState(this).height;
  }
  set height(value: number) {
    resizeOffscreenCanvas(this, "height", value);
  }

  get oncontextlost(): Idl.EventHandler {
    return contextHandler(this, "contextlost");
  }
  set oncontextlost(value: Idl.EventHandler) {
    setContextHandler(this, "contextlost", value);
  }

  get oncontextrestored(): Idl.EventHandler {
    return contextHandler(this, "contextrestored");
  }
  set oncontextrestored(value: Idl.EventHandler) {
    setContextHandler(this, "contextrestored", value);
  }

  getContext(
    contextId: Idl.OffscreenRenderingContextId,
    options?: unknown,
  ): OffscreenCanvasRenderingContext2D | ImageBitmapRenderingContext | null {
    const state = offscreenState(this);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'getContext' on 'OffscreenCanvas': 1 argument required, but only 0 present.",
      );
    }
    const id = contextIdOf(contextId);
    if (id === "webgl" || id === "webgl2" || id === "webgpu") return null;
    if (state.mode !== "none") return state.mode === id ? state.context : null;
    if (id === "2d") return acquireOffscreen2D(this, state, options);
    return acquireBitmapRenderer(this, state, options);
  }

  transferToImageBitmap(): Idl.ImageBitmap {
    const state = offscreenState(this);
    if (state.mode === "none" || state.width === 0 || state.height === 0) {
      throw domException(
        "Cannot transfer to ImageBitmap from empty or context-less OffscreenCanvas",
        "InvalidStateError",
      );
    }
    if (state.mode === "2d" && state.inner2d) {
      const inner = state.inner2d;
      checkSurfaceSize(state.width, state.height);
      // A half-float surface reads back as rgba-float16 so the transfer keeps
      // its precision; imageDataBytes widens it to the bitmap's bytes.
      const contextState =
        state.context === null ? undefined : offscreen2DStates.get(state.context);
      const pixelFormat: Idl.ImageDataPixelFormat =
        contextState?.attributes.colorType === "float16" ? "rgba-float16" : "rgba-unorm8";
      const image = inner.getImageData(0, 0, state.width, state.height, { pixelFormat });
      const pixels = imageDataBytes(image, state.width, state.height);
      clearSurface(state, inner);
      return buildImageBitmap(state.width, state.height, pixels);
    }
    checkSurfaceSize(state.width, state.height);
    const renderer = bitmapRendererStateOf(state.context);
    const targetBytes = state.width * state.height * 4;
    let pixels: Uint8ClampedArray;
    if (
      renderer?.pixels &&
      renderer.bitmapWidth === state.width &&
      renderer.bitmapHeight === state.height
    ) {
      pixels = renderer.pixels;
    } else if (renderer?.pixels && renderer.bitmapWidth > 0 && renderer.bitmapHeight > 0) {
      pixels = new Uint8ClampedArray(targetBytes);
      const copyW = Math.min(state.width, renderer.bitmapWidth);
      const copyH = Math.min(state.height, renderer.bitmapHeight);
      for (let y = 0; y < copyH; y++) {
        const srcOff = y * renderer.bitmapWidth * 4;
        const dstOff = y * state.width * 4;
        pixels.set(renderer.pixels.subarray(srcOff, srcOff + copyW * 4), dstOff);
      }
    } else {
      pixels = new Uint8ClampedArray(targetBytes);
    }
    if (renderer) {
      renderer.pixels = null;
      renderer.bitmapWidth = 0;
      renderer.bitmapHeight = 0;
    }
    return buildImageBitmap(state.width, state.height, pixels);
  }

  async convertToBlob(options?: unknown): Promise<Blob> {
    const state = offscreenState(this);
    if (
      options !== undefined &&
      options !== null &&
      typeof options !== "object" &&
      typeof options !== "function"
    ) {
      throw new TypeError(
        "Failed to execute 'convertToBlob' on 'OffscreenCanvas': The provided value is not an ImageEncodeOptions.",
      );
    }
    // ImageEncodeOptions members convert before the algorithm runs, so a Symbol
    // type or a BigInt quality is a TypeError even when the canvas is empty.
    if (options !== undefined && options !== null) {
      const rawType = Reflect.get(options, "type");
      if (rawType !== undefined) {
        if (typeof rawType === "symbol" || typeof rawType === "bigint") {
          throw new TypeError(
            "Failed to execute 'convertToBlob' on 'OffscreenCanvas': type is not a string.",
          );
        }
        String(rawType);
      }
      const rawQuality = Reflect.get(options, "quality");
      if (rawQuality !== undefined) {
        if (typeof rawQuality === "bigint" || typeof rawQuality === "symbol") {
          throw new TypeError(
            "Failed to execute 'convertToBlob' on 'OffscreenCanvas': quality is not a number.",
          );
        }
        Number(rawQuality);
      }
    }
    if (state.width === 0 || state.height === 0) {
      throw domException("The canvas has zero width or height.", "IndexSizeError");
    }
    const inner = state.inner2d;
    if (inner) {
      try {
        inner.__ksFlushForRead();
      } catch {}
    }
    let clean = true;
    if (typeof dom?.canvasIsOriginClean === "function") {
      try {
        clean = dom.canvasIsOriginClean(state.backing._id) !== false;
      } catch {
        clean = false;
      }
    }
    if (!clean) {
      throw domException("The canvas has been tainted by cross-origin data.", "SecurityError");
    }
    // PNG is the shim's only encoder, so a missing, invalid or unsupported
    // requested type serializes as image/png, as the canvas serialization does.
    return new ksGlobal.Blob([encodePng(state)], { type: PNG_TYPE });
  }
}

function resizeOffscreenCanvas(
  canvas: OffscreenCanvas,
  name: "width" | "height",
  value: unknown,
): void {
  const state = offscreenState(canvas);
  const size = enforceUnsignedLongLong(value, name);
  // The backing size is what the queued resize op reads, so it changes first.
  state.backing[name] = size;
  state[name] = size;
  if (state.mode === "2d" && state.inner2d) {
    // The backing element's size setter may already have reset the surface;
    // reset() is idempotent, so this is the single explicit reset either way.
    state.inner2d.reset();
  } else if (state.mode === "bitmaprenderer") {
    // Resizing discards a bitmaprenderer's transferred pixels.
    const renderer = bitmapRendererStateOf(state.context);
    if (renderer) {
      renderer.pixels = null;
      renderer.bitmapWidth = 0;
      renderer.bitmapHeight = 0;
    }
  }
}

function contextIdOf(value: unknown): Idl.OffscreenRenderingContextId {
  const text = String(value);
  for (const id of OFFSCREEN_CONTEXT_IDS) if (id === text) return id;
  throw new TypeError(
    `Failed to execute 'getContext' on 'OffscreenCanvas': The provided value '${text}' is not a valid enum value of type OffscreenRenderingContextId.`,
  );
}

function checkSurfaceSize(width: number, height: number): void {
  if (width * height > MAX_OFFSCREEN_PIXELS) {
    throw new RangeError("OffscreenCanvas surface exceeds the supported range");
  }
}

function enumMember<T extends string>(
  source: object,
  name: string,
  allowed: readonly T[],
  fallback: T,
  typeName: string,
): T {
  const raw = Reflect.get(source, name);
  if (raw === undefined) return fallback;
  const text = String(raw);
  for (const value of allowed) if (value === text) return value;
  throw new TypeError(
    `Failed to execute 'getContext' on 'OffscreenCanvas': The provided value '${text}' is not a valid enum value of type ${typeName}.`,
  );
}

function normalizeContext2DAttributes(options: unknown): Canvas2DAttributes {
  if (options === undefined || options === null) return defaultContext2DAttributes();
  if (typeof options !== "object") {
    throw new TypeError(
      "Failed to execute 'getContext' on 'OffscreenCanvas': The provided value is not a CanvasRenderingContext2DSettings.",
    );
  }
  const alpha = Reflect.get(options, "alpha");
  return {
    alpha: alpha === undefined ? true : Boolean(alpha),
    colorSpace: enumMember(options, "colorSpace", COLOR_SPACES, "srgb", "PredefinedColorSpace"),
    colorType: enumMember(options, "colorType", COLOR_TYPES, "unorm8", "CanvasColorType"),
    desynchronized: Boolean(Reflect.get(options, "desynchronized")),
    willReadFrequently: Boolean(Reflect.get(options, "willReadFrequently")),
  };
}

function acquireOffscreen2D(
  canvas: OffscreenCanvas,
  state: OffscreenCanvasState,
  options: unknown,
): OffscreenCanvasRenderingContext2D {
  const attributes = normalizeContext2DAttributes(options);
  ensureBackingRegistered(state);
  // The creation-time attributes decide alpha, color space and color type, so
  // the context must be built with them rather than with the defaults.
  const inner = makeCanvas2DContext(state.backing, attributes);
  // canvas2d.ts's flushSourceContext finds a canvas source's queued draws here.
  Object.defineProperty(state.backing, "__ks2dCtx", {
    value: inner,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  const context = new OffscreenCanvasRenderingContext2D(OFFSCREEN_2D_TOKEN, {
    offscreen: canvas,
    inner,
    attributes,
    filter: "none",
  });
  state.mode = "2d";
  state.context = context;
  state.inner2d = inner;
  return context;
}

function acquireBitmapRenderer(
  canvas: OffscreenCanvas,
  state: OffscreenCanvasState,
  options: unknown,
): ImageBitmapRenderingContext {
  if (options !== undefined && options !== null && typeof options !== "object") {
    throw new TypeError(
      "Failed to execute 'getContext' on 'OffscreenCanvas': The provided value is not an object.",
    );
  }
  ensureBackingRegistered(state);
  const context = new ImageBitmapRenderingContext(BITMAP_RENDERER_TOKEN, {
    canvas,
    backing: state.backing,
    pixels: null,
    bitmapWidth: 0,
    bitmapHeight: 0,
  });
  state.mode = "bitmaprenderer";
  state.context = context;
  return context;
}

// ---- ImageBitmap building ------------------------------------------------

let imageBitmapFactory:
  | ((width: number, height: number, data: Uint8ClampedArray) => Idl.ImageBitmap)
  | null = null;

/** Optional hook wired by index.ts to canvas2d.ts's makeImageBitmapFromPixels. */
export function setOffscreenImageBitmapFactory(
  factory: ((width: number, height: number, data: Uint8ClampedArray) => Idl.ImageBitmap) | null,
): void {
  imageBitmapFactory = typeof factory === "function" ? factory : null;
}

// The fallback used until the parent wiring installs a real ImageBitmap factory.
class FallbackImageBitmap implements Idl.ImageBitmap {
  #width: number;
  #height: number;
  constructor(width: number, height: number) {
    this.#width = width;
    this.#height = height;
  }
  get width(): number {
    return this.#width;
  }
  get height(): number {
    return this.#height;
  }
  close(): void {
    this.#width = 0;
    this.#height = 0;
  }
}

function buildImageBitmap(
  width: number,
  height: number,
  pixels: Uint8ClampedArray,
): Idl.ImageBitmap {
  if (imageBitmapFactory) return imageBitmapFactory(width, height, pixels);
  return new FallbackImageBitmap(width, height);
}

// getImageData hands back the page's ImageData, whose `data` is either unorm8
// bytes or the half-float representation; the bitmap only carries bytes.
function imageDataBytes(image: unknown, width: number, height: number): Uint8ClampedArray {
  const raw: unknown =
    typeof image === "object" && image !== null ? Reflect.get(image, "data") : null;
  const expected = width * height * 4;
  if (raw instanceof Uint8ClampedArray) {
    if (raw.length === expected) return new Uint8ClampedArray(raw);
    const out = new Uint8ClampedArray(expected);
    out.set(raw.subarray(0, Math.min(raw.length, expected)));
    return out;
  }
  if (raw instanceof Uint8Array) {
    const out = new Uint8ClampedArray(expected);
    out.set(raw.subarray(0, Math.min(raw.length, expected)));
    return out;
  }
  const out = new Uint8ClampedArray(expected);
  // `rgba-float16` components are 0..1; widen them to the unorm8 range.
  if (raw !== null && typeof raw === "object" && typeof Reflect.get(raw, "length") === "number") {
    const source = raw as { readonly length: number; [index: number]: number };
    const count = Math.min(expected, source.length);
    for (let i = 0; i < count; i++) {
      const value = Number(source[i]);
      out[i] = Number.isFinite(value) ? Math.round(Math.min(1, Math.max(0, value)) * 255) : 0;
    }
  }
  return out;
}

// Clears the backing pixels without disturbing the 2D context's transform,
// clip, composite state or current path. clearRect() would be transformed by
// the CTM and clipped by the clip region, so it cannot be used here.
function clearSurface(state: OffscreenCanvasState, inner: CanvasRenderingContext2DImpl): void {
  if (typeof dom?.canvasPutImageData === "function") {
    try {
      // Must call as a method on `dom` so wasm-bindgen receives `this.__wbg_ptr`.
      dom.canvasPutImageData(
        state.backing._id,
        0,
        0,
        state.width,
        state.height,
        new Uint8Array(state.width * state.height * 4),
      );
      return;
    } catch {}
  }
  try {
    inner.putImageData(inner.createImageData(state.width, state.height), 0, 0);
  } catch {}
}

// ---- PNG encoding ---------------------------------------------------------

// CRC32 (PNG chunk checksums) and Adler32 (zlib trailer), built once.
const CRC_TABLE: Uint32Array = (() => {
  const table = new Uint32Array(256);
  for (let n = 0; n < 256; n++) {
    let c = n;
    for (let k = 0; k < 8; k++) c = (c & 1) !== 0 ? 0xedb88320 ^ (c >>> 1) : c >>> 1;
    table[n] = c >>> 0;
  }
  return table;
})();

function crc32(bytes: Uint8Array, start: number, end: number): number {
  let crc = 0xffffffff;
  for (let i = start; i < end; i++) crc = CRC_TABLE[(crc ^ bytes[i]) & 0xff] ^ (crc >>> 8);
  return (crc ^ 0xffffffff) >>> 0;
}

function writeUint32(bytes: Uint8Array, offset: number, value: number): void {
  bytes[offset] = (value >>> 24) & 0xff;
  bytes[offset + 1] = (value >>> 16) & 0xff;
  bytes[offset + 2] = (value >>> 8) & 0xff;
  bytes[offset + 3] = value & 0xff;
}

// A fully transparent RGBA PNG. The pixel data is all zero, so the zlib stream
// is written as stored blocks and its Adler32 trailer is constant per length.
function transparentPng(width: number, height: number): Uint8Array {
  const rawLength = (width * 4 + 1) * height;
  const blocks = Math.max(1, Math.ceil(rawLength / 0xffff));
  const zlibLength = 2 + blocks * 5 + rawLength + 4;
  const out = new Uint8Array(8 + 12 + 13 + 12 + zlibLength + 12);
  let offset = 0;

  out.set([137, 80, 78, 71, 13, 10, 26, 10], 0);
  offset = 8;

  writeUint32(out, offset, 13);
  offset += 4;
  out.set([73, 72, 68, 82], offset);
  offset += 4;
  writeUint32(out, offset, width);
  offset += 4;
  writeUint32(out, offset, height);
  offset += 4;
  out[offset++] = 8; // bit depth
  out[offset++] = 6; // RGBA
  out[offset++] = 0; // compression
  out[offset++] = 0; // filter
  out[offset++] = 0; // interlace
  writeUint32(out, offset, crc32(out, 12, offset));
  offset += 4;

  const idatStart = offset;
  writeUint32(out, offset, zlibLength);
  offset += 4;
  out.set([73, 68, 65, 84], offset);
  offset += 4;
  out[offset++] = 0x78; // zlib: deflate, 32K window
  out[offset++] = 0x01; // no dictionary, fastest
  let produced = 0;
  while (produced < rawLength) {
    const length = Math.min(0xffff, rawLength - produced);
    const final = produced + length >= rawLength ? 1 : 0;
    out[offset++] = final; // BFINAL | BTYPE=00 (stored)
    out[offset++] = length & 0xff;
    out[offset++] = (length >>> 8) & 0xff;
    out[offset++] = ~length & 0xff;
    out[offset++] = (~length >>> 8) & 0xff;
    // The row bytes stay zero: transparent black, filter byte 0 per row.
    offset += length;
    produced += length;
  }
  // Adler32 of all-zero input is (1, rawLength % 65521).
  const adler = (((rawLength % 65521) << 16) | 1) >>> 0;
  writeUint32(out, offset, adler);
  offset += 4;
  // offset is now the end of the IDAT data; the CRC covers type + data.
  writeUint32(out, offset, crc32(out, idatStart + 4, offset));
  offset += 4;

  writeUint32(out, offset, 0);
  offset += 4;
  out.set([73, 69, 78, 68], offset);
  offset += 4;
  writeUint32(out, offset, 0xae426082);
  offset += 4;
  return out;
}

function encodePng(state: OffscreenCanvasState): Uint8Array {
  try {
    const bytes = dom?.canvasEncodePng?.(state.backing._id);
    if (bytes && bytes.length > 0) return bytes;
  } catch {}
  // A context-less canvas still serializes as its own size: a real, transparent
  // PNG rather than the 1x1 fallback, unless the surface is too large to build.
  if (state.width > 0 && state.height > 0 && state.width * state.height <= MAX_OFFSCREEN_PIXELS) {
    return transparentPng(state.width, state.height);
  }
  return FALLBACK_PNG;
}

// ---- OffscreenCanvasRenderingContext2D -----------------------------------

type Offscreen2DInit = {
  offscreen: OffscreenCanvas;
  inner: CanvasRenderingContext2DImpl;
  attributes: Canvas2DAttributes;
  filter: string;
};

const OFFSCREEN_2D_TOKEN = Symbol("kitesurfOffscreen2D");

const offscreen2DStates = new WeakMap<object, Offscreen2DInit>();

function offscreen2DState(value: unknown): Offscreen2DInit {
  if (typeof value !== "object" || value === null) throw new TypeError("Illegal invocation");
  const state = offscreen2DStates.get(value);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

// Installed on the prototype below. Explicit tables, not reflection over the inner
// context: CanvasUserInterface's drawFocusIfNeeded is not on the offscreen context.
const OFFSCREEN_2D_ATTRIBUTES = [
  "globalAlpha",
  "globalCompositeOperation",
  "imageSmoothingEnabled",
  "imageSmoothingQuality",
  "strokeStyle",
  "fillStyle",
  "shadowOffsetX",
  "shadowOffsetY",
  "shadowBlur",
  "shadowColor",
  "lineWidth",
  "lineCap",
  "lineJoin",
  "miterLimit",
  "lineDashOffset",
  "lang",
  "font",
  "textAlign",
  "textBaseline",
  "direction",
  "letterSpacing",
  "fontKerning",
  "fontStretch",
  "fontVariantCaps",
  "textRendering",
  "wordSpacing",
] as const;

const OFFSCREEN_2D_OPERATIONS = [
  "save",
  "restore",
  "reset",
  "scale",
  "rotate",
  "translate",
  "transform",
  "getTransform",
  "setTransform",
  "resetTransform",
  "createLinearGradient",
  "createRadialGradient",
  "createConicGradient",
  "createPattern",
  "clearRect",
  "fillRect",
  "strokeRect",
  "beginPath",
  "fill",
  "stroke",
  "clip",
  "isPointInPath",
  "isPointInStroke",
  "fillText",
  "strokeText",
  "measureText",
  "drawImage",
  "createImageData",
  "getImageData",
  "putImageData",
  "setLineDash",
  "getLineDash",
  "closePath",
  "moveTo",
  "lineTo",
  "quadraticCurveTo",
  "bezierCurveTo",
  "arcTo",
  "rect",
  "roundRect",
  "arc",
  "ellipse",
] as const;

interface OffscreenCanvasRenderingContext2D extends Omit<Idl.CanvasRenderingContext2D, "canvas"> {
  readonly canvas: OffscreenCanvas;
  getContextAttributes(): Idl.CanvasRenderingContext2DSettings;
  reset(): void;
  isContextLost(): boolean;
  shadowOffsetX: number;
  shadowOffsetY: number;
  shadowBlur: number;
  shadowColor: string;
  filter: string;
  lang: string;
}

class OffscreenCanvasRenderingContext2D {
  constructor(token?: symbol, init?: Offscreen2DInit) {
    if (token !== OFFSCREEN_2D_TOKEN || init === undefined) {
      throw new TypeError("Illegal constructor");
    }
    offscreen2DStates.set(this, init);
  }
}

function installOffscreen2DPrototype(): void {
  const proto = OffscreenCanvasRenderingContext2D.prototype;

  Object.defineProperty(proto, "canvas", {
    get(this: unknown) {
      return offscreen2DState(this).offscreen;
    },
    enumerable: true,
    configurable: true,
  });

  for (const name of OFFSCREEN_2D_ATTRIBUTES) {
    Object.defineProperty(proto, name, {
      get(this: unknown) {
        return Reflect.get(offscreen2DState(this).inner, name);
      },
      set(this: unknown, value: unknown) {
        Reflect.set(offscreen2DState(this).inner, name, value);
      },
      enumerable: true,
      configurable: true,
    });
  }

  // Track 04 adds `filter` to canvas2d.ts's context; until then the offscreen
  // context keeps the validated value itself, and delegates as soon as it exists.
  Object.defineProperty(proto, "filter", {
    get(this: unknown) {
      const state = offscreen2DState(this);
      return "filter" in state.inner ? Reflect.get(state.inner, "filter") : state.filter;
    },
    set(this: unknown, value: unknown) {
      const state = offscreen2DState(this);
      if ("filter" in state.inner) {
        Reflect.set(state.inner, "filter", value);
        return;
      }
      state.filter = String(value);
    },
    enumerable: true,
    configurable: true,
  });

  Object.defineProperty(proto, "getContextAttributes", {
    value: function getContextAttributes(this: unknown) {
      const state = offscreen2DState(this);
      const inner = state.inner;
      if (typeof Reflect.get(inner, "getContextAttributes") === "function") {
        return Reflect.apply(Reflect.get(inner, "getContextAttributes"), inner, []);
      }
      return { ...state.attributes };
    },
    writable: true,
    enumerable: true,
    configurable: true,
  });

  Object.defineProperty(proto, "isContextLost", {
    value: function isContextLost(this: unknown) {
      const inner = offscreen2DState(this).inner;
      if (typeof Reflect.get(inner, "isContextLost") === "function") {
        return Reflect.apply(Reflect.get(inner, "isContextLost"), inner, []);
      }
      return false;
    },
    writable: true,
    enumerable: true,
    configurable: true,
  });

  for (const name of OFFSCREEN_2D_OPERATIONS) {
    const forward = function (this: unknown, ...args: unknown[]): unknown {
      const state = offscreen2DState(this);
      const member = Reflect.get(state.inner, name);
      if (typeof member !== "function") {
        throw new TypeError(`OffscreenCanvasRenderingContext2D.${name} is not supported`);
      }
      return Reflect.apply(member, state.inner, args);
    };
    Object.defineProperty(forward, "name", { value: name, configurable: true });
    Object.defineProperty(proto, name, {
      value: forward,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }
}
installOffscreen2DPrototype();

// ---- ImageBitmapRenderingContext -----------------------------------------

type BitmapRendererState = {
  canvas: object;
  backing: OffscreenBackingCanvas;
  pixels: Uint8ClampedArray | null;
  bitmapWidth: number;
  bitmapHeight: number;
};

const BITMAP_RENDERER_TOKEN = Symbol("kitesurfBitmapRenderer");

const bitmapRendererStates = new WeakMap<object, BitmapRendererState>();

function bitmapRendererStateOf(context: unknown): BitmapRendererState | undefined {
  if (typeof context !== "object" || context === null) return undefined;
  return bitmapRendererStates.get(context);
}

function bitmapRendererState(value: unknown): BitmapRendererState {
  if (typeof value !== "object" || value === null) throw new TypeError("Illegal invocation");
  const state = bitmapRendererStates.get(value);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

type ImageBitmapLike = {
  readonly width: number;
  readonly height: number;
  close(): void;
};

function isImageBitmapLike(value: unknown): value is ImageBitmapLike {
  if (typeof value !== "object" || value === null) return false;
  if (value instanceof ImageBitmapImpl) return true;
  return (
    typeof Reflect.get(value, "width") === "number" &&
    typeof Reflect.get(value, "height") === "number" &&
    typeof Reflect.get(value, "close") === "function"
  );
}

// ImageBitmap pixels are private to canvas2d.ts's ImageBitmapImpl, so a bitmap
// only carries bytes when the wired factory exposes them as `data`. Without them
// the transferred surface stays transparent black, which is what a fresh surface
// holds, and the next transferToImageBitmap reads back those same zeros.
function bitmapPixels(
  bitmap: ImageBitmapLike,
  width: number,
  height: number,
): Uint8ClampedArray | null {
  const raw: unknown = Reflect.get(bitmap, "data");
  if (raw instanceof Uint8ClampedArray && raw.length === width * height * 4) {
    return new Uint8ClampedArray(raw);
  }
  return null;
}

interface ImageBitmapRenderingContext extends Idl.ImageBitmapRenderingContext {
  readonly canvas: object;
  transferFromImageBitmap(bitmap: Idl.ImageBitmap | null): void;
}

class ImageBitmapRenderingContext {
  constructor(token?: symbol, init?: BitmapRendererState) {
    if (token !== BITMAP_RENDERER_TOKEN || init === undefined) {
      throw new TypeError("Illegal constructor");
    }
    bitmapRendererStates.set(this, init);
  }
}

function installBitmapRendererPrototype(): void {
  const proto = ImageBitmapRenderingContext.prototype;

  Object.defineProperty(proto, "canvas", {
    get(this: unknown) {
      return bitmapRendererState(this).canvas;
    },
    enumerable: true,
    configurable: true,
  });

  Object.defineProperty(proto, "transferFromImageBitmap", {
    value: function transferFromImageBitmap(this: unknown, bitmap: unknown) {
      const state = bitmapRendererState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'transferFromImageBitmap': 1 argument required, but only 0 present.",
        );
      }
      if (bitmap === null) {
        state.pixels = null;
        state.bitmapWidth = 0;
        state.bitmapHeight = 0;
        try {
          dom?.clearCanvasPixels?.(state.backing._id);
        } catch {}
        return;
      }
      if (!isImageBitmapLike(bitmap)) {
        throw new TypeError(
          "Failed to execute 'transferFromImageBitmap': The provided value is not an ImageBitmap.",
        );
      }
      if (bitmap.width === 0 && bitmap.height === 0) {
        throw domException("The input ImageBitmap has been detached.", "InvalidStateError");
      }
      const width = bitmap.width;
      const height = bitmap.height;
      checkSurfaceSize(width, height);
      const pixels = bitmapPixels(bitmap, width, height);
      state.pixels = pixels;
      state.bitmapWidth = pixels ? width : 0;
      state.bitmapHeight = pixels ? height : 0;
      if (pixels && state.backing._id >= 0) {
        try {
          dom?.canvasPutImageData?.(
            state.backing._id,
            0,
            0,
            width,
            height,
            new Uint8Array(pixels.buffer, pixels.byteOffset, pixels.byteLength),
          );
        } catch {}
      }
      // HTML transfers the bitmap: the caller's handle is detached afterwards.
      bitmap.close();
    },
    writable: true,
    enumerable: true,
    configurable: true,
  });
}
installBitmapRendererPrototype();

// ---- Control transfer ----------------------------------------------------

const transferredCanvases = new WeakSet<object>();

function hasTransferredControlToOffscreen(canvas: object): boolean {
  return transferredCanvases.has(canvas);
}

function transferControlToOffscreen(canvas: OffscreenBackingCanvas): OffscreenCanvas {
  if (
    transferredCanvases.has(canvas) ||
    canvas.__ks2dCtx !== undefined ||
    canvas.__ksBitmapCtx !== undefined
  ) {
    throw domException(
      "Cannot transfer control from a canvas that has already been transferred or has a rendering context.",
      "InvalidStateError",
    );
  }
  transferredCanvases.add(canvas);
  return new OffscreenCanvas(canvas.width, canvas.height, OFFSCREEN_CANVAS_TOKEN, canvas);
}

function createImageBitmapRenderingContext(
  canvas: OffscreenBackingCanvas,
): ImageBitmapRenderingContext {
  const entry = canvas2dCache.get(canvas._id);
  if (!entry || entry.deref() !== canvas) {
    canvas2dCache.set(canvas._id, backingEntry(canvas));
  }
  return new ImageBitmapRenderingContext(BITMAP_RENDERER_TOKEN, {
    canvas,
    backing: canvas,
    pixels: null,
    bitmapWidth: 0,
    bitmapHeight: 0,
  });
}

// ---- Interface finalization ----------------------------------------------

/** Applies the pinned WebIDL shape to the three interfaces. Idempotent. */
export function finalizeOffscreenCanvasInterfaces(): void {
  finalizeInterface(
    OffscreenCanvas,
    idlInterfaceMeta("OffscreenCanvas", {
      parent: KsEventTarget,
      brandOps: true,
      brandAttrs: true,
    }),
  );
  finalizeInterface(
    OffscreenCanvasRenderingContext2D,
    idlInterfaceMeta("OffscreenCanvasRenderingContext2D", {
      brandOps: true,
      brandAttrs: true,
    }),
  );
  finalizeInterface(
    ImageBitmapRenderingContext,
    idlInterfaceMeta("ImageBitmapRenderingContext", { brandOps: true, brandAttrs: true }),
  );
}

finalizeOffscreenCanvasInterfaces();

export {
  OffscreenCanvas,
  OffscreenCanvasRenderingContext2D,
  ImageBitmapRenderingContext,
  transferControlToOffscreen,
  hasTransferredControlToOffscreen,
  createImageBitmapRenderingContext,
};
