// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// OffscreenCanvas, its 2D and bitmaprenderer contexts, and the HTMLCanvasElement
// control-transfer helpers. The shape assertions mirror idl-conformance.ts.
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import { makeCanvas2DContext } from "../src/canvas2d.js";
import { KsEvent } from "../src/events/event.js";
import { WEBIDL_RUNTIME } from "../src/idl/runtime.generated.js";
import { getInternalState } from "../src/internal-state.js";
import { KsEventTarget } from "../src/node-base.js";
import {
  ImageBitmapRenderingContext,
  OffscreenCanvas,
  OffscreenCanvasRenderingContext2D,
  createImageBitmapRenderingContext,
  finalizeOffscreenCanvasInterfaces,
  hasTransferredControlToOffscreen,
  setOffscreenImageBitmapFactory,
  transferControlToOffscreen,
  type OffscreenBackingCanvas,
} from "../src/offscreen-canvas.js";

beforeEach(() => {
  vi.useFakeTimers();
  // The module finalizes at load; a second call must not change the shape.
  finalizeOffscreenCanvasInterfaces();
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  getInternalState().pendingCanvasPushes.clear();
});

function thrownBy(run: () => unknown): Error {
  try {
    run();
  } catch (error) {
    if (error instanceof Error) return error;
    throw new Error(`threw a non-Error value: ${String(error)}`);
  }
  throw new Error("expected the call to throw");
}

function rejectionName(promise: Promise<unknown>): Promise<string> {
  return promise.then(
    () => "resolved",
    (error: unknown) => (error instanceof Error ? error.name : String(error)),
  );
}

function getterOf(proto: object, name: string): () => unknown {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  if (!descriptor || typeof descriptor.get !== "function") {
    throw new Error(`${name} has no getter`);
  }
  return descriptor.get;
}

function methodOf(proto: object, name: string): (...args: unknown[]) => unknown {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  if (!descriptor || typeof descriptor.value !== "function") {
    throw new Error(`${name} is not a method`);
  }
  return descriptor.value;
}

function constructOffscreenCanvas(args: unknown[]): unknown {
  return Reflect.construct(OffscreenCanvas, args);
}

function offscreen2D(canvas: OffscreenCanvas): OffscreenCanvasRenderingContext2D {
  const context = canvas.getContext("2d");
  if (!(context instanceof OffscreenCanvasRenderingContext2D)) {
    throw new Error("expected a 2D context");
  }
  return context;
}

function bitmapRenderer(canvas: OffscreenCanvas): ImageBitmapRenderingContext {
  const context = canvas.getContext("bitmaprenderer");
  if (!(context instanceof ImageBitmapRenderingContext)) {
    throw new Error("expected a bitmaprenderer context");
  }
  return context;
}

function backingCanvas(id: number, width: number, height: number): OffscreenBackingCanvas {
  return { _id: id, width, height, isConnected: false };
}

it("OffscreenCanvas matches the pinned WebIDL interface shape", () => {
  expect(Object.getPrototypeOf(OffscreenCanvas)).toBe(KsEventTarget);
  expect(Object.getPrototypeOf(OffscreenCanvas.prototype)).toBe(KsEventTarget.prototype);
  expect(OffscreenCanvas.length).toBe(2);
  expect(OffscreenCanvas.name).toBe("OffscreenCanvas");
  expect(Object.prototype.toString.call(OffscreenCanvas.prototype)).toBe(
    "[object OffscreenCanvas]",
  );

  for (const name of ["width", "height", "oncontextlost", "oncontextrestored"]) {
    const descriptor = Object.getOwnPropertyDescriptor(OffscreenCanvas.prototype, name);
    expect(descriptor?.enumerable, name).toBe(true);
    expect(typeof descriptor?.get, name).toBe("function");
    expect(typeof descriptor?.set, name).toBe("function");
  }

  const lengths: Array<[string, number]> = [
    ["getContext", 1],
    ["transferToImageBitmap", 0],
    ["convertToBlob", 0],
  ];
  for (const [name, length] of lengths) {
    const descriptor = Object.getOwnPropertyDescriptor(OffscreenCanvas.prototype, name);
    expect(descriptor?.enumerable, name).toBe(true);
    expect(typeof descriptor?.value, name).toBe("function");
    expect(descriptor?.value.length, name).toBe(length);
  }
});

it("OffscreenCanvasRenderingContext2D matches the pinned WebIDL interface shape", () => {
  const proto = OffscreenCanvasRenderingContext2D.prototype;
  expect(Object.getPrototypeOf(proto)).toBe(Object.prototype);
  expect(OffscreenCanvasRenderingContext2D.length).toBe(0);
  expect(OffscreenCanvasRenderingContext2D.name).toBe("OffscreenCanvasRenderingContext2D");
  expect(Object.prototype.toString.call(proto)).toBe("[object OffscreenCanvasRenderingContext2D]");
  expect(() => new OffscreenCanvasRenderingContext2D()).toThrow(TypeError);

  const attributes = [
    "canvas",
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
    "filter",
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
  ];
  expect(attributes).toHaveLength(28);
  for (const name of attributes) {
    const descriptor = Object.getOwnPropertyDescriptor(proto, name);
    expect(descriptor?.enumerable, name).toBe(true);
    expect(typeof descriptor?.get, name).toBe("function");
    expect(typeof descriptor?.set, name).toBe(name === "canvas" ? "undefined" : "function");
  }

  const runtime = WEBIDL_RUNTIME.OffscreenCanvasRenderingContext2D;
  const operations = Object.entries(runtime.methodLengths);
  expect(operations).toHaveLength(44);
  for (const [name, length] of operations) {
    const descriptor = Object.getOwnPropertyDescriptor(proto, name);
    expect(descriptor?.enumerable, name).toBe(true);
    expect(typeof descriptor?.value, name).toBe("function");
    expect(descriptor?.value.length, name).toBe(length);
  }

  expect(Object.keys(proto)).toHaveLength(attributes.length + operations.length);
  expect("drawFocusIfNeeded" in proto).toBe(false);
});

it("ImageBitmapRenderingContext matches the pinned WebIDL interface shape", () => {
  const proto = ImageBitmapRenderingContext.prototype;
  expect(Object.getPrototypeOf(proto)).toBe(Object.prototype);
  expect(ImageBitmapRenderingContext.length).toBe(0);
  expect(ImageBitmapRenderingContext.name).toBe("ImageBitmapRenderingContext");
  expect(Object.prototype.toString.call(proto)).toBe("[object ImageBitmapRenderingContext]");
  expect(() => new ImageBitmapRenderingContext()).toThrow(TypeError);

  const canvas = Object.getOwnPropertyDescriptor(proto, "canvas");
  expect(canvas?.enumerable).toBe(true);
  expect(typeof canvas?.get).toBe("function");
  expect(canvas?.set).toBeUndefined();

  const transfer = Object.getOwnPropertyDescriptor(proto, "transferFromImageBitmap");
  expect(transfer?.enumerable).toBe(true);
  expect(typeof transfer?.value).toBe("function");
  expect(transfer?.value.length).toBe(1);
});

it("constructs with [EnforceRange] dimensions and no listener-colliding id", () => {
  const canvas = new OffscreenCanvas(100, 50);
  expect(canvas.width).toBe(100);
  expect(canvas.height).toBe(50);
  expect("_id" in canvas).toBe(false);
});

it("oncontextlost and oncontextrestored are event handler attributes", () => {
  const canvas = new OffscreenCanvas(4, 4);
  const seen: string[] = [];
  const handler = (event: Idl.Event) => {
    seen.push(event.type);
  };
  canvas.oncontextlost = handler;
  expect(canvas.oncontextlost).toBe(handler);

  canvas.dispatchEvent(new KsEvent("contextlost"));
  expect(seen).toEqual(["contextlost"]);

  const replacement = () => {
    seen.push("replacement");
  };
  canvas.oncontextlost = replacement;
  canvas.dispatchEvent(new KsEvent("contextlost"));
  expect(seen).toEqual(["contextlost", "replacement"]);

  canvas.oncontextlost = null;
  expect(canvas.oncontextlost).toBeNull();
  canvas.dispatchEvent(new KsEvent("contextlost"));
  expect(seen).toEqual(["contextlost", "replacement"]);

  const restored = () => {
    seen.push("restored");
  };
  canvas.oncontextrestored = restored;
  expect(canvas.oncontextrestored).toBe(restored);
  canvas.dispatchEvent(new KsEvent("contextrestored"));
  expect(seen).toEqual(["contextlost", "replacement", "restored"]);
});

it("keeps event listeners per offscreen canvas", () => {
  const first = new OffscreenCanvas(2, 2);
  const second = new OffscreenCanvas(2, 2);
  const seen: string[] = [];
  first.oncontextlost = () => {
    seen.push("first");
  };
  second.oncontextlost = () => {
    seen.push("second");
  };
  second.dispatchEvent(new KsEvent("contextlost"));
  expect(seen).toEqual(["second"]);
});

it("resizing resets the 2D context state", () => {
  const canvas = new OffscreenCanvas(100, 50);
  const context = offscreen2D(canvas);
  context.globalAlpha = 0.5;
  context.fillStyle = "#ff0000";

  canvas.width = 200;
  expect(canvas.width).toBe(200);
  expect(context.globalAlpha).toBe(1);
  expect(context.fillStyle).toBe("#000000");

  canvas.height = 80;
  expect(canvas.height).toBe(80);
  expect(context.globalAlpha).toBe(1);
});

it("returns one 2D context per offscreen canvas and delegates to it", () => {
  const canvas = new OffscreenCanvas(100, 50);
  const context = offscreen2D(canvas);
  expect(context.canvas).toBe(canvas);
  expect(canvas.getContext("2d")).toBe(context);

  context.globalAlpha = 0.5;
  expect(context.globalAlpha).toBe(0.5);
  context.lineWidth = 4;
  expect(context.lineWidth).toBe(4);

  context.fillStyle = "#ff0000";
  context.fillRect(0, 0, 10, 10);
  context.save();
  context.restore();
  expect(context.isContextLost()).toBe(false);
  expect(context.getContextAttributes()).toMatchObject({ alpha: true, colorSpace: "srgb" });
  expect(context.filter).toBe("none");
  context.filter = "blur(2px)";
  expect(context.filter).toBe("blur(2px)");
});

it("locks the context type once one is acquired", () => {
  const twoD = new OffscreenCanvas(4, 4);
  offscreen2D(twoD);
  expect(twoD.getContext("bitmaprenderer")).toBeNull();

  const renderer = new OffscreenCanvas(4, 4);
  bitmapRenderer(renderer);
  expect(renderer.getContext("2d")).toBeNull();
});

it("returns null for the contexts this shim does not implement", () => {
  const canvas = new OffscreenCanvas(4, 4);
  expect(canvas.getContext("webgl")).toBeNull();
  expect(canvas.getContext("webgl2")).toBeNull();
  expect(canvas.getContext("webgpu")).toBeNull();
});

it("convertToBlob resolves to a PNG Blob", async () => {
  const canvas = new OffscreenCanvas(8, 8);
  const blob = await canvas.convertToBlob();
  expect(blob.type).toBe("image/png");
  expect(blob.size).toBeGreaterThan(0);
});

it("convertToBlob rejects, not throws, for an empty canvas", async () => {
  const canvas = new OffscreenCanvas(0, 0);
  expect(await rejectionName(canvas.convertToBlob())).toBe("IndexSizeError");
});

it("convertToBlob brand-checks through a rejected promise", async () => {
  const call: Promise<unknown> = Reflect.apply(OffscreenCanvas.prototype.convertToBlob, {}, []);
  expect(await rejectionName(call)).toBe("TypeError");
});

it("transferToImageBitmap hands the surface pixels to the wired factory", () => {
  let created: { width: number; height: number; bytes: number } | null = null;
  setOffscreenImageBitmapFactory((width, height, data) => {
    const bitmap = { width, height, bytes: data.length, close() {} };
    created = bitmap;
    return bitmap;
  });
  const canvas = new OffscreenCanvas(4, 3);
  const context = offscreen2D(canvas);
  context.fillRect(0, 0, 2, 2);

  const bitmap = canvas.transferToImageBitmap();
  expect(bitmap).toBe(created);
  expect(created).toMatchObject({ width: 4, height: 3, bytes: 48 });
});

it("transferToImageBitmap rejects an empty or context-less canvas", () => {
  expect(thrownBy(() => new OffscreenCanvas(4, 4).transferToImageBitmap()).name).toBe(
    "InvalidStateError",
  );
  const empty = new OffscreenCanvas(0, 0);
  offscreen2D(empty);
  expect(thrownBy(() => empty.transferToImageBitmap()).name).toBe("InvalidStateError");
});

it("bitmaprenderer exposes its canvas and closes transferred bitmaps", () => {
  const canvas = new OffscreenCanvas(6, 5);
  const context = bitmapRenderer(canvas);
  expect(context.canvas).toBe(canvas);

  let closed = 0;
  const bitmap = {
    width: 6,
    height: 5,
    close() {
      closed += 1;
    },
  };
  context.transferFromImageBitmap(bitmap);
  expect(closed).toBe(1);

  context.transferFromImageBitmap(null);
  expect(closed).toBe(1);
});

it("bitmaprenderer validates the transferred bitmap", () => {
  const context = bitmapRenderer(new OffscreenCanvas(2, 2));
  expect(thrownBy(() => context.transferFromImageBitmap({})).name).toBe("TypeError");
  const detached = { width: 0, height: 0, close() {} };
  expect(thrownBy(() => context.transferFromImageBitmap(detached)).name).toBe("InvalidStateError");
});

it("bitmaprenderer hands transferred pixels to transferToImageBitmap", () => {
  let created: { width: number; height: number; bytes: number } | null = null;
  setOffscreenImageBitmapFactory((width, height, data) => {
    const bitmap = { width, height, bytes: data.length, close() {} };
    created = bitmap;
    return bitmap;
  });
  const canvas = new OffscreenCanvas(2, 2);
  const context = bitmapRenderer(canvas);
  const pixels = new Uint8ClampedArray(16);
  pixels[0] = 255;
  context.transferFromImageBitmap({ width: 2, height: 2, close() {}, data: pixels });

  canvas.transferToImageBitmap();
  expect(created).toMatchObject({ width: 2, height: 2, bytes: 16 });
});

it("transferControlToOffscreen transfers a canvas once", () => {
  const canvas = backingCanvas(9001, 12, 7);
  expect(hasTransferredControlToOffscreen(canvas)).toBe(false);

  const offscreen = transferControlToOffscreen(canvas);
  expect(offscreen.width).toBe(12);
  expect(offscreen.height).toBe(7);
  expect(hasTransferredControlToOffscreen(canvas)).toBe(true);

  expect(thrownBy(() => transferControlToOffscreen(canvas)).name).toBe("InvalidStateError");
});

it("transferControlToOffscreen refuses a canvas with a rendering context", () => {
  const canvas = backingCanvas(9002, 4, 4);
  canvas.__ks2dCtx = makeCanvas2DContext(canvas);
  expect(thrownBy(() => transferControlToOffscreen(canvas)).name).toBe("InvalidStateError");
});

it("createImageBitmapRenderingContext binds a canvas element", () => {
  const canvas = backingCanvas(9003, 3, 3);
  const context = createImageBitmapRenderingContext(canvas);
  expect(context).toBeInstanceOf(ImageBitmapRenderingContext);
  expect(context.canvas).toBe(canvas);
});

it("rejects missing, negative and non-finite dimensions", () => {
  expect(thrownBy(() => constructOffscreenCanvas([])).name).toBe("TypeError");
  expect(thrownBy(() => constructOffscreenCanvas([10])).name).toBe("TypeError");
  expect(thrownBy(() => constructOffscreenCanvas([-1, 10])).name).toBe("TypeError");
  expect(thrownBy(() => constructOffscreenCanvas([Number.NaN, 10])).name).toBe("TypeError");
  expect(thrownBy(() => constructOffscreenCanvas([10, Number.POSITIVE_INFINITY])).name).toBe(
    "TypeError",
  );
});

it("rejects an invalid rendering context id", () => {
  const canvas = new OffscreenCanvas(4, 4);
  const bogus = "bogus" as Idl.OffscreenRenderingContextId;
  const error = thrownBy(() => canvas.getContext(bogus));
  expect(error.name).toBe("TypeError");
  expect(error.message).toContain("OffscreenRenderingContextId");
});

it("brand-checks every interface on a foreign receiver", () => {
  const foreign = {};
  const cases: Array<() => unknown> = [
    () => Reflect.apply(getterOf(OffscreenCanvas.prototype, "width"), foreign, []),
    () => Reflect.apply(methodOf(OffscreenCanvas.prototype, "getContext"), foreign, ["2d"]),
    () => Reflect.apply(methodOf(OffscreenCanvas.prototype, "transferToImageBitmap"), foreign, []),
    () =>
      Reflect.apply(getterOf(OffscreenCanvasRenderingContext2D.prototype, "canvas"), foreign, []),
    () => Reflect.apply(methodOf(OffscreenCanvasRenderingContext2D.prototype, "save"), foreign, []),
    () => Reflect.apply(getterOf(ImageBitmapRenderingContext.prototype, "canvas"), foreign, []),
    () =>
      Reflect.apply(
        methodOf(ImageBitmapRenderingContext.prototype, "transferFromImageBitmap"),
        foreign,
        [null],
      ),
  ];
  for (const run of cases) {
    const error = thrownBy(run);
    expect(error.name).toBe("TypeError");
    expect(error.message).toBe("Illegal invocation");
  }
});

it("resizes bitmaprenderer pixels to canvas dimensions on transferToImageBitmap", () => {
  const seenSizes: Array<[number, number, number]> = [];
  setOffscreenImageBitmapFactory((w, h, data) => {
    seenSizes.push([w, h, data.length]);
    if (data.length !== w * h * 4) throw new Error("size mismatch");
    return { width: w, height: h, close() {} } as Idl.ImageBitmap;
  });
  try {
    const offscreen = new OffscreenCanvas(4, 3);
    const ctx = offscreen.getContext("bitmaprenderer");
    expect(ctx).toBeInstanceOf(ImageBitmapRenderingContext);
    if (!(ctx instanceof ImageBitmapRenderingContext)) return;
    const srcPixels = new Uint8ClampedArray(2 * 2 * 4).fill(200);
    Reflect.apply(ctx.transferFromImageBitmap, ctx, [
      {
        width: 2,
        height: 2,
        data: srcPixels,
        close() {},
      },
    ]);
    const out = offscreen.transferToImageBitmap();
    expect(Reflect.get(out, "width")).toBe(4);
    expect(Reflect.get(out, "height")).toBe(3);
    expect(seenSizes).toEqual([[4, 3, 4 * 3 * 4]]);
  } finally {
    setOffscreenImageBitmapFactory(null);
  }
});

it("rejects transferControlToOffscreen after a bitmaprenderer context exists", () => {
  const backing: OffscreenBackingCanvas = { _id: 910, width: 10, height: 10 };
  const ctx = createImageBitmapRenderingContext(backing);
  backing.__ksBitmapCtx = ctx;
  const err = thrownBy(() => transferControlToOffscreen(backing));
  expect(err.name).toBe("InvalidStateError");
});
