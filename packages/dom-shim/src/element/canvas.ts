// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements HTMLCanvasElement dimensions, cached 2D contexts, and bitmap export.

import type { WrapperInfo } from "../node-base.js";
import type * as Idl from "../idl/types.generated.js";
import { ksGlobal, dom } from "../state.js";
import { canvas2dCache } from "../registries.js";
import { makeCanvas2DContext, minimalPngBytes } from "../canvas2d.js";
import {
  hasTransferredControlToOffscreen,
  transferControlToOffscreen,
} from "../offscreen-canvas.js";
import { defineReflectedUnsignedLong } from "./reflect.js";
import { HTMLElement, checkInternalConstruct } from "./html-element.js";

// The registered wrapper and its cache entry, so a stale finalization for a
// replaced wrapper leaves the live entry alone.
type CanvasCacheEntry = { deref(): object | undefined };
interface HeldCanvas {
  readonly id: number;
  readonly entry: CanvasCacheEntry;
}

const canvasSurfaceReaper = (() => {
  try {
    const FR: typeof FinalizationRegistry | undefined = ksGlobal.FinalizationRegistry;
    if (typeof FR !== "function") return null;
    return new FR((held: HeldCanvas) => {
      if (canvas2dCache.get(held.id) !== held.entry) return;
      canvas2dCache.delete(held.id);
      try {
        dom.clearCanvasPixels(held.id);
      } catch {}
    });
  } catch {
    return null;
  }
})();

const NativeWeakRef: typeof WeakRef | undefined = ksGlobal.WeakRef;
const NativeBlob = ksGlobal.Blob;
const canvasRef = (canvas: HTMLCanvasElement): CanvasCacheEntry =>
  NativeWeakRef ? new NativeWeakRef(canvas) : { deref: () => canvas };

// PNG is the shim's only encoder; converting the requested type still runs so
// a Symbol or a throwing toString throws as WebIDL requires.
function checkCanvasType(type: unknown): void {
  if (type === undefined || type === null) return;
  if (typeof type === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  String(type);
}

function flushCanvasCtx(canvas: HTMLCanvasElement): void {
  const cached = canvas2dCache.get(canvas._id);
  if (!cached || cached.deref() !== canvas) return;
  try {
    canvas.__ks2dCtx?.__ksFlushForRead?.();
  } catch {}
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
  if (typeof dom?.canvasIsOriginClean === "function") {
    try {
      clean = !!dom.canvasIsOriginClean(canvas._id);
    } catch {
      clean = false;
    }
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

// getContext() only knows "2d".
class HTMLCanvasElement extends HTMLElement implements Idl.HTMLCanvasElement {
  // The 2D context, cached on the element by its first getContext("2d").
  declare __ks2dCtx?: ReturnType<typeof makeCanvas2DContext>;
  constructor(nodeId: number, info: WrapperInfo, token?: symbol) {
    super(nodeId, info);
    checkInternalConstruct(token, "HTMLCanvasElement");
  }
  getContext(
    contextType?: string,
    attributes?: Idl.CanvasRenderingContext2DSettings,
  ): Idl.RenderingContext | null {
    if (hasTransferredControlToOffscreen(this)) {
      throw new (ksGlobal.DOMException || Error)(
        "Cannot get context from a canvas that has transferred its control to offscreen.",
        "InvalidStateError",
      );
    }
    const kind = String(contextType ?? "").toLowerCase();
    if (kind !== "2d") return null;
    const id = this._id;
    const cached = canvas2dCache.get(id);
    const cachedWrapper = cached?.deref();
    if (cachedWrapper === this && this.__ks2dCtx) return this.__ks2dCtx;
    if (cached && cachedWrapper !== this) {
      try {
        dom.clearCanvasPixels(id);
      } catch {}
    }
    const ctx = makeCanvas2DContext(this, attributes);
    Object.defineProperty(this, "__ks2dCtx", { value: ctx, configurable: true });
    const entry = canvasRef(this);
    canvas2dCache.set(id, entry);
    try {
      canvasSurfaceReaper?.register(this, { id, entry });
    } catch {}
    return ctx;
  }
  transferControlToOffscreen(): ReturnType<typeof transferControlToOffscreen> {
    return transferControlToOffscreen(this);
  }
  toDataURL(type?: string, _quality?: unknown): string {
    flushCanvasCtx(this);
    ensureCanvasOriginClean(this);
    if (this.width === 0 || this.height === 0) return "data:,";
    checkCanvasType(type);
    const bytes = canvasPngBytes(this) ?? minimalPngBytes();
    let bin = "";
    for (let i = 0; i < bytes.length; i += 0x8000) {
      bin += Reflect.apply(String.fromCharCode, null, bytes.subarray(i, i + 0x8000));
    }
    return "data:image/png;base64," + btoa(bin);
  }
  toBlob(callback: Idl.BlobCallback, type?: string, _quality?: unknown): void {
    // eslint-disable-next-line prefer-rest-params -- arity decides the TypeError.
    if (arguments.length < 1 || typeof callback !== "function") {
      throw new TypeError(
        "Failed to execute 'toBlob' on 'HTMLCanvasElement': parameter 1 is not of type 'BlobCallback'.",
      );
    }
    // Encode synchronously so a SecurityError throws at call time and the
    // snapshot predates any later draw, then deliver on a macrotask.
    flushCanvasCtx(this);
    ensureCanvasOriginClean(this);
    let bytes: Uint8Array | null = null;
    if (this.width !== 0 && this.height !== 0) {
      checkCanvasType(type);
      bytes = canvasPngBytes(this) ?? minimalPngBytes();
    }
    setTimeout(() => {
      try {
        const blob = bytes && NativeBlob ? new NativeBlob([bytes], { type: "image/png" }) : null;
        Reflect.apply(callback, undefined, [blob]);
      } catch {}
    }, 0);
  }
}

defineReflectedUnsignedLong(HTMLCanvasElement.prototype, "width", "width", 300);
defineReflectedUnsignedLong(HTMLCanvasElement.prototype, "height", "height", 150);

export { HTMLCanvasElement };
