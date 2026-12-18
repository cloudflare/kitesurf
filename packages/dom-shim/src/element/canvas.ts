// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements HTMLCanvasElement dimensions, cached 2D contexts, and bitmap export.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import { ksGlobal, dom } from "../state.js";
import { getInternalState } from "../internal-state.js";
import { canvas2dCache } from "../registries.js";
import { flushCanvasSource, makeCanvas2DContext } from "../canvas2d.js";
import { makeWebGLContext, releaseWebGLContext, type WebGlContext } from "../webgl.js";
import { htmlParseInteger } from "./reflect.js";
import { attributeChangeSteps, elementAttributes } from "./element.js";
import { HTMLElement, checkInternalConstruct } from "./html-element.js";

// The registered wrapper and its cache entry, so a stale finalization for a
// replaced wrapper leaves the live entry alone. `release` frees the wasm
// drawing surface; it closes over the node id only, never over the wrapper.
type CanvasCacheEntry = { deref(): object | undefined };
interface HeldCanvas {
  readonly id: number;
  readonly entry: CanvasCacheEntry;
  readonly release?: () => void;
}

const canvasSurfaceReaper = (() => {
  try {
    const FR: typeof FinalizationRegistry | undefined = ksGlobal.FinalizationRegistry;
    if (typeof FR !== "function") return null;
    return new FR((held: HeldCanvas) => {
      if (canvas2dCache.get(held.id) !== held.entry) return;
      canvas2dCache.delete(held.id);
      try {
        if (held.release) held.release();
        else dom.clearCanvasPixels(held.id);
      } catch {}
    });
  } catch {
    return null;
  }
})();

const NativeWeakRef: typeof WeakRef | undefined = ksGlobal.WeakRef;
const canvasRef = (canvas: HTMLCanvasElement): CanvasCacheEntry =>
  NativeWeakRef ? new NativeWeakRef(canvas) : { deref: () => canvas };

// A drawing context publishes this read-flush hook, so a canvas source can be flushed before
// its pixels are snapshotted. canvas2d's drawImage and createPattern read it off the canvas.
type CanvasReadFlush = { __ksFlushForRead?(): void; __ksConnectedPush?(): void };

function readFlushOf(canvas: object): CanvasReadFlush | undefined {
  const hook: unknown = Reflect.get(canvas, "__ks2dCtx");
  return typeof hook === "object" && hook !== null ? (hook as CanvasReadFlush) : undefined;
}

function flushCanvasCtx(canvas: HTMLCanvasElement): void {
  const cached = canvas2dCache.get(canvas._id);
  if (!cached || cached.deref() !== canvas) return;
  flushCanvasSource(canvas);
}
function canvasPngBytes(canvas: HTMLCanvasElement): Uint8Array | null {
  const cached = canvas2dCache.get(canvas._id);
  if (!cached || cached.deref() !== canvas) return null;
  try {
    const bytes = dom.canvasEncodePng(canvas._id);
    if (bytes.length > 0) return bytes;
  } catch {}
  return null;
}
// Callers flush queued draws first, so a pending cross-origin draw taints the
// canvas before this check. Readback from a tainted canvas throws SecurityError.
// https://html.spec.whatwg.org/#concept-canvas-origin-clean
function ensureCanvasOriginClean(canvas: HTMLCanvasElement): void {
  let clean = true;
  try {
    clean = !!dom.canvasIsOriginClean(canvas._id);
  } catch {
    clean = true;
  }
  if (!clean) {
    throw new (ksGlobal.DOMException || Error)(
      "The canvas has been tainted by cross-origin data.",
      "SecurityError",
    );
  }
}
// The reflections below the class install these.
interface HTMLCanvasElement extends Pick<Idl.HTMLCanvasElement, "width" | "height"> {}

// A canvas keeps one context mode for its lifetime: a 2D canvas never hands out a WebGL context
// and the reverse, and a WebGL 1 canvas never upgrades to WebGL 2.
// https://html.spec.whatwg.org/multipage/canvas.html#dom-canvas-getcontext
type CanvasContextMode = "2d" | "webgl" | "webgl2";

const DEFAULT_CANVAS_WIDTH = 300;
const DEFAULT_CANVAS_HEIGHT = 150;

class HTMLCanvasElement extends HTMLElement implements Idl.HTMLCanvasElement {
  // The context published for canvas2d's source-flush hook: the 2D context, or the WebGL
  // context, which presents its drawing buffer when that hook runs.
  declare __ksWebglCtx?: WebGlContext;
  declare __ksCtxMode?: CanvasContextMode;
  // Parsed width/height cache keyed by `_attrFlatCache` identity and the attribute sequence.
  _ksDimFlat: string[] | null = null;
  _ksDimSeq = -1;
  _ksWidth = DEFAULT_CANVAS_WIDTH;
  _ksHeight = DEFAULT_CANVAS_HEIGHT;
  _ksInDimSet = false;
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLCanvasElement");
  }
  [attributeChangeSteps](localName: string, value: string | null): void {
    super[attributeChangeSteps](localName, value);
    if (localName !== "width" && localName !== "height") return;
    this._ksDimFlat = null;
    if (this._ksInDimSet) return;
    try {
      this.__ksWebglCtx?.__ksCanvasResized();
    } catch {}
  }
  getContext(contextType?: string, attributes?: unknown): Idl.RenderingContext | null {
    const kind = String(contextType ?? "").toLowerCase();
    const id = this._id;
    if (kind === "2d") {
      const mode = this.__ksCtxMode;
      if (mode !== undefined && mode !== "2d") return null;
      const cached = canvas2dCache.get(id);
      const cachedWrapper = cached?.deref();
      const existing = readFlushOf(this);
      if (cachedWrapper === this && existing) return existing;
      if (cached && cachedWrapper !== this) {
        try {
          dom.clearCanvasPixels(id);
        } catch {}
      }
      const ctx = makeCanvas2DContext(this);
      Object.defineProperty(this, "__ksCtxMode", { value: "2d", configurable: true });
      Object.defineProperty(this, "__ks2dCtx", { value: ctx, configurable: true });
      const entry = canvasRef(this);
      canvas2dCache.set(id, entry);
      try {
        canvasSurfaceReaper?.register(this, { id, entry });
      } catch {}
      return ctx;
    }
    if (kind !== "webgl" && kind !== "experimental-webgl" && kind !== "webgl2") return null;
    const api: CanvasContextMode = kind === "webgl2" ? "webgl2" : "webgl";
    const mode = this.__ksCtxMode;
    if (mode !== undefined) {
      if (mode === "2d" || mode !== api) return null;
      return this.__ksWebglCtx ?? null;
    }
    const cached = canvas2dCache.get(id);
    if (cached && cached.deref() !== this) {
      try {
        dom.clearCanvasPixels(id);
      } catch {}
    }
    const ctx = makeWebGLContext(this, api, attributes);
    if (!ctx) return null;
    Object.defineProperty(this, "__ksCtxMode", { value: api, configurable: true });
    Object.defineProperty(this, "__ksWebglCtx", { value: ctx, configurable: true });
    Object.defineProperty(this, "__ks2dCtx", { value: ctx, configurable: true });
    const entry = canvasRef(this);
    canvas2dCache.set(id, entry);
    try {
      canvasSurfaceReaper?.register(this, { id, entry, release: () => releaseWebGLContext(id) });
    } catch {}
    return ctx;
  }
  toDataURL(_type?: string, _quality?: unknown): string {
    flushCanvasCtx(this);
    ensureCanvasOriginClean(this);
    const bytes = canvasPngBytes(this);
    if (!bytes) {
      return "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkAAIAAAoAAv/lxKUAAAAASUVORK5CYII=";
    }
    let bin = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      bin += Reflect.apply(String.fromCharCode, null, bytes.subarray(i, i + 0x8000));
    }
    return "data:image/png;base64," + btoa(bin);
  }
  toBlob(callback: Idl.BlobCallback, _type?: string, _quality?: unknown): void {
    flushCanvasCtx(this);
    ensureCanvasOriginClean(this);
    const bytes = canvasPngBytes(this);
    setTimeout(() => {
      try {
        const BlobCtor = ksGlobal.Blob;
        callback(bytes && BlobCtor ? new BlobCtor([bytes], { type: "image/png" }) : null);
      } catch {}
    }, 0);
  }
}

function parseCanvasDimension(raw: string | null, def: number): number {
  if (raw == null) return def;
  const n = htmlParseInteger(raw);
  if (n == null || n < 0) return def;
  return n;
}

// Canvas width/height reflect as unsigned long and reset any live WebGL drawing buffer when
// the assigned dimension changes; assigning the current value is a no-op.
function defineCanvasDimension(
  proto: HTMLCanvasElement,
  propName: "width" | "height",
  attrName: string,
  def: number,
): void {
  Object.defineProperty(proto, propName, {
    configurable: true,
    enumerable: true,
    get(this: HTMLCanvasElement) {
      const flat = this._attrFlatCache;
      if (
        flat !== null &&
        flat === this._ksDimFlat &&
        (getInternalState().attrSeq | 0) === this._ksDimSeq
      ) {
        return propName === "width" ? this._ksWidth : this._ksHeight;
      }
      const width = parseCanvasDimension(
        elementAttributes.get.call(this, "width"),
        DEFAULT_CANVAS_WIDTH,
      );
      const height = parseCanvasDimension(
        elementAttributes.get.call(this, "height"),
        DEFAULT_CANVAS_HEIGHT,
      );
      this._ksWidth = width;
      this._ksHeight = height;
      this._ksDimFlat = this._attrFlatCache;
      this._ksDimSeq = getInternalState().attrSeq | 0;
      return propName === "width" ? width : height;
    },
    set(this: HTMLCanvasElement, value: number) {
      const u = value >>> 0;
      const n = u > 2147483647 ? def : u;
      const previous = parseCanvasDimension(elementAttributes.get.call(this, attrName), def);
      this._ksDimFlat = null;
      this._ksInDimSet = true;
      try {
        elementAttributes.set.call(this, attrName, String(n));
      } finally {
        this._ksInDimSet = false;
      }
      this._ksDimFlat = null;
      if (n === previous) return;
      try {
        this.__ksWebglCtx?.__ksCanvasResized();
      } catch {}
    },
  });
}
defineCanvasDimension(HTMLCanvasElement.prototype, "width", "width", DEFAULT_CANVAS_WIDTH);
defineCanvasDimension(HTMLCanvasElement.prototype, "height", "height", DEFAULT_CANVAS_HEIGHT);

export { HTMLCanvasElement };
