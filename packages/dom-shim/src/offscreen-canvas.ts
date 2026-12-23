// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements OffscreenCanvas, its 2D context, and HTMLCanvasElement control
// transfer. The backing surface stays in a private WeakMap: node-base.ts keys
// listeners by a numeric `_id`, so an id here would share the backing <canvas>'s
// listener list.

import type * as Idl from "./idl/types.generated.js";
import type { CanvasRenderingContext2DImpl } from "./canvas2d.js";
import {
  ImageBitmapImpl,
  IMAGE_BITMAP_TOKEN,
  installCanvas2DForwarders,
  makeCanvas2DContext,
  minimalPngBytes,
  normalizeContextAttributes,
} from "./canvas2d.js";
import { domExc as domException, imageDataBytes, offscreenBackings } from "./canvas2d-shared.js";
import { KsEventTarget } from "./node-base.js";
import { canvas2dCache } from "./registries.js";
import { dom, documentImpl, ksGlobal, nextSyntheticId } from "./state.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

const MAX_OFFSCREEN_PIXELS = 4096 * 4096;
const setOffscreenBacking = offscreenBackings.set.bind(offscreenBackings);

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

// A released OffscreenCanvas releases its cache entry and wasm surface with it.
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

type OffscreenCanvasState = {
  backing: OffscreenBackingCanvas;
  entry: BackingCacheEntry;
  context: OffscreenCanvasRenderingContext2D | null;
};

const offscreenStates = new WeakMap<object, OffscreenCanvasState>();

function offscreenState(value: unknown): OffscreenCanvasState {
  if (typeof value !== "object" || value === null) throw new TypeError("Illegal invocation");
  const state = offscreenStates.get(value);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

const OFFSCREEN_CANVAS_TOKEN = Symbol("kitesurfOffscreenCanvas");
const OFFSCREEN_CONTEXT_IDS: ReadonlySet<string> = new Set([
  "2d",
  "bitmaprenderer",
  "webgl",
  "webgl2",
  "webgpu",
]);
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

class OffscreenCanvas extends KsEventTarget {
  constructor(width: unknown, height: unknown, token?: symbol, backing?: OffscreenBackingCanvas) {
    super();
    if (arguments.length < 2) {
      throw new TypeError("Failed to construct 'OffscreenCanvas': 2 arguments required");
    }
    const w = enforceUnsignedLongLong(width, "width");
    const h = enforceUnsignedLongLong(height, "height");
    const explicit = token === OFFSCREEN_CANVAS_TOKEN ? backing : undefined;
    const surface = explicit ?? createBackingSurface(w, h);
    const entry = backingEntry(surface);
    canvas2dCache.set(surface._id, entry);
    offscreenStates.set(this, { backing: surface, entry, context: null });
    try {
      offscreenSurfaceReaper?.register(this, { id: surface._id, entry });
    } catch {}
    setOffscreenBacking(this, surface);
  }

  get width(): number {
    return offscreenState(this).backing.width;
  }
  set width(value: number) {
    resizeOffscreenCanvas(this, "width", value);
  }

  get height(): number {
    return offscreenState(this).backing.height;
  }
  set height(value: number) {
    resizeOffscreenCanvas(this, "height", value);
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
    const id = String(contextId);
    if (!OFFSCREEN_CONTEXT_IDS.has(id)) {
      throw new TypeError(
        `Failed to execute 'getContext' on 'OffscreenCanvas': The provided value '${id}' is not a valid enum value of type OffscreenRenderingContextId.`,
      );
    }
    // Only the 2D context has a renderer; other contexts return null.
    if (id !== "2d") return null;
    return state.context ?? acquireOffscreen2D(this, state, options);
  }

  transferToImageBitmap(): Idl.ImageBitmap {
    const state = offscreenState(this);
    const { width, height } = state.backing;
    if (state.context === null || width === 0 || height === 0) {
      throw domException(
        "Cannot transfer to ImageBitmap from empty or context-less OffscreenCanvas",
        "InvalidStateError",
      );
    }
    const inner = state.context;
    if (width * height > MAX_OFFSCREEN_PIXELS) {
      throw new RangeError("OffscreenCanvas surface exceeds the supported range");
    }
    // getImageData checks origin-clean, so a tainted surface cannot transfer pixels.
    const pixelFormat: Idl.ImageDataPixelFormat =
      inner.getContextAttributes().colorType === "float16" ? "rgba-float16" : "rgba-unorm8";
    const image = inner.getImageData(0, 0, width, height, { pixelFormat });
    const pixels = imageDataBytes({ width, height, data: Reflect.get(image, "data") });
    // Clear pixels directly: clearRect() would be transformed by the CTM and clipped.
    try {
      // Must call as a method on `dom` so wasm-bindgen receives `this.__wbg_ptr`.
      dom.canvasPutImageData(
        state.backing._id,
        0,
        0,
        width,
        height,
        new Uint8Array(width * height * 4),
      );
    } catch {
      try {
        inner.putImageData(inner.createImageData(width, height), 0, 0);
      } catch {}
    }
    if (pixels.length !== width * height * 4) {
      throw domException("ImageBitmap pixels do not match the size", "InvalidStateError");
    }
    return new ImageBitmapImpl(IMAGE_BITMAP_TOKEN, width, height, pixels);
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
      const convert = (name: string, kind: "string" | "number"): void => {
        const raw = Reflect.get(options, name);
        if (raw === undefined) return;
        if (typeof raw === "bigint" || typeof raw === "symbol") {
          throw new TypeError(
            `Failed to execute 'convertToBlob' on 'OffscreenCanvas': ${name} is not a ${kind}.`,
          );
        }
        if (kind === "string") String(raw);
        else Number(raw);
      };
      convert("type", "string");
      convert("quality", "number");
    }
    if (state.backing.width === 0 || state.backing.height === 0) {
      throw domException("The canvas has zero width or height.", "IndexSizeError");
    }
    const inner = state.context;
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
    let bytes: Uint8Array | null = null;
    try {
      const encoded = dom?.canvasEncodePng?.(state.backing._id);
      if (encoded && encoded.length > 0) bytes = encoded;
    } catch {}
    return new ksGlobal.Blob([bytes ?? minimalPngBytes()], { type: "image/png" });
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
  // The backing element's size setter may already have reset the surface;
  // reset() is idempotent, so this is the single explicit reset either way.
  state.context?.reset();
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

function acquireOffscreen2D(
  canvas: OffscreenCanvas,
  state: OffscreenCanvasState,
  options: unknown,
): OffscreenCanvasRenderingContext2D {
  const attributes = normalizeContextAttributes(options, "OffscreenCanvas");
  if (canvas2dCache.get(state.backing._id) !== state.entry) {
    canvas2dCache.set(state.backing._id, state.entry);
  }
  const context = makeCanvas2DContext<OffscreenCanvasRenderingContext2D>(
    state.backing,
    attributes,
    canvas,
    OffscreenCanvasRenderingContext2D.prototype,
  );
  // canvas2d.ts's flushSourceContext finds a canvas source's queued draws here.
  Object.defineProperty(state.backing, "__ks2dCtx", {
    value: context,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  state.context = context;
  return context;
}

export interface OffscreenCanvasRenderingContext2D extends Omit<
  CanvasRenderingContext2DImpl,
  "canvas" | "drawFocusIfNeeded" | "fillTextCluster" | "strokeTextCluster"
> {
  readonly canvas: OffscreenCanvas;
}

export class OffscreenCanvasRenderingContext2D {
  constructor() {
    throw new TypeError("Illegal constructor");
  }
}

const OFFSCREEN_2D_OMITTED: ReadonlySet<string> = new Set([
  "drawFocusIfNeeded",
  "fillTextCluster",
  "strokeTextCluster",
]);
installCanvas2DForwarders(OffscreenCanvasRenderingContext2D.prototype, OFFSCREEN_2D_OMITTED);

// bitmaprenderer is unsupported; the interface stays non-constructible.
export class ImageBitmapRenderingContext {
  constructor() {
    throw new TypeError("Illegal constructor");
  }
}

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

export { OffscreenCanvas, transferControlToOffscreen, hasTransferredControlToOffscreen };
