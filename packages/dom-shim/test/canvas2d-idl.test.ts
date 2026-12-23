// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The WebIDL shape of Path2D, TextMetrics, ImageData and the four missing
// CanvasRenderingContext2D members, plus the OffscreenCanvas interop hooks.
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  ImageBitmapImpl,
  ImageDataImpl,
  Path2D,
  TextMetricsImpl,
  finalizeCanvasInterfaces,
  makeCanvas2DContext,
  makeImageBitmapFromPixels,
  registerOffscreenCanvasBacking,
} from "../src/canvas2d.js";
import { getInternalState } from "../src/internal-state.js";
import { canvas2dCache } from "../src/registries.js";

const batches = vi.hoisted(() => [] as string[]);
const sources = vi.hoisted(() => new Map<number, { kind: string; src: string }>());
const metrics = vi.hoisted(() => ({
  json: JSON.stringify({
    width: 100,
    actualBoundingBoxLeft: -2,
    actualBoundingBoxRight: 98,
    actualBoundingBoxAscent: 30,
    actualBoundingBoxDescent: 5,
    fontBoundingBoxAscent: 30,
    fontBoundingBoxDescent: 10,
    emHeightAscent: 30,
    emHeightDescent: 10,
    hangingBaseline: 20,
    ideographicBaseline: 5,
    alphabeticBaseline: 0,
  }),
}));

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: {
    nodeInfo: () => ({ localName: "canvas", attributes: [] }),
    parentId: () => -1,
    childIds: () => [],
    querySelector: () => -1,
    canvasSourceInfo: (id: number) => sources.get(id) ?? null,
    canvasApplyOps: (_id: number, json: string) => (batches.push(json), 1),
    canvasFlush: () => 0,
    canvasIsOriginClean: () => true,
    canvasMeasureText: () => metrics.json,
  },
}));

finalizeCanvasInterfaces();

const TEXT_METRICS_ATTRIBUTES = [
  "width",
  "actualBoundingBoxLeft",
  "actualBoundingBoxRight",
  "fontBoundingBoxAscent",
  "fontBoundingBoxDescent",
  "actualBoundingBoxAscent",
  "actualBoundingBoxDescent",
  "emHeightAscent",
  "emHeightDescent",
  "hangingBaseline",
  "alphabeticBaseline",
  "ideographicBaseline",
] as const;

const PATH_METHOD_LENGTHS: Readonly<Record<string, number>> = {
  addPath: 1,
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

function expectNamedError(fn: () => unknown, name: string): void {
  try {
    fn();
  } catch (error) {
    expect((error as Error).name).toBe(name);
    return;
  }
  throw new Error(`expected a ${name}`);
}

function makeCanvas() {
  return { _id: 1, width: 8, height: 8, isConnected: true };
}

function makeContext(attributes?: Parameters<typeof makeCanvas2DContext>[1]) {
  const canvas = makeCanvas();
  canvas2dCache.set(1, { deref: () => canvas });
  return makeCanvas2DContext(canvas, attributes);
}

function drawOps(): Array<Record<string, unknown>> {
  return batches.flatMap((batch) => JSON.parse(batch) as Array<Record<string, unknown>>);
}

beforeEach(() => {
  vi.useFakeTimers();
  batches.length = 0;
  sources.clear();
  canvas2dCache.clear();
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  getInternalState().pendingCanvasPushes.clear();
  canvas2dCache.clear();
  sources.clear();
  batches.length = 0;
});

it("pins the Path2D interface and its method arities", () => {
  expect(Path2D.length).toBe(0);
  expect(Path2D.name).toBe("Path2D");
  expect(Object.prototype.toString.call(Path2D.prototype)).toBe("[object Path2D]");

  for (const name of Object.keys(PATH_METHOD_LENGTHS)) {
    const descriptor = Object.getOwnPropertyDescriptor(Path2D.prototype, name);
    if (typeof descriptor?.value !== "function") throw new Error(`${name} is not a method`);
    expect(descriptor.enumerable, name).toBe(true);
    expect(descriptor.value.length, name).toBe(PATH_METHOD_LENGTHS[name]);
  }
});

it("brand-checks Path2D methods and their required arguments", () => {
  const moveTo: unknown = Path2D.prototype.moveTo;
  if (typeof moveTo !== "function") throw new Error("moveTo is missing");
  expect(() => Reflect.apply(moveTo, {}, [0, 0])).toThrow(TypeError);
  expect(() => Reflect.apply(moveTo, new Path2D(), [0])).toThrow(TypeError);
});

it("rejects conflicting DOMMatrix2DInit aliases in addPath", () => {
  const target = new Path2D();
  const source = new Path2D();
  expect(() => target.addPath(source, { a: 1, m11: 2 })).toThrow(TypeError);
  // Negative control: matching aliases are accepted.
  expect(() => target.addPath(source, { a: 1, m11: 1 })).not.toThrow();
});

it("pins the TextMetrics interface", () => {
  expect(TextMetricsImpl.name).toBe("TextMetrics");
  expect(TextMetricsImpl.length).toBe(0);
  expect(Reflect.get(TextMetricsImpl.prototype, Symbol.toStringTag)).toBe("TextMetrics");
  expect(() => Reflect.construct(TextMetricsImpl, [])).toThrow(TypeError);
});

it("exposes TextMetrics attributes as readonly prototype getters", () => {
  const tm = makeContext().measureText("A");
  for (const name of TEXT_METRICS_ATTRIBUTES) {
    // A data property on the instance would be page-writable; the IDL says getter only.
    expect(Object.hasOwn(tm, name), name).toBe(false);
    const descriptor = Object.getOwnPropertyDescriptor(TextMetricsImpl.prototype, name);
    expect(typeof descriptor?.get, name).toBe("function");
    expect(descriptor?.set, name).toBeUndefined();
    expect(descriptor?.enumerable, name).toBe(true);
  }
  expect(tm.width).toBe(100);
  expect(tm.actualBoundingBoxLeft).toBe(-2);
  expect(tm.fontBoundingBoxAscent).toBe(30);
  expect(tm.ideographicBaseline).toBe(5);

  const getter = Object.getOwnPropertyDescriptor(TextMetricsImpl.prototype, "width")?.get;
  if (typeof getter !== "function") throw new Error("width getter is missing");
  expect(() => Reflect.apply(getter, {}, [])).toThrow(TypeError);
});

it("pins the ImageData interface", () => {
  expect(ImageDataImpl.name).toBe("ImageData");
  expect(ImageDataImpl.length).toBe(2);
  expect(Reflect.get(ImageDataImpl.prototype, Symbol.toStringTag)).toBe("ImageData");
  for (const name of ["width", "height", "data", "pixelFormat", "colorSpace"]) {
    const descriptor = Object.getOwnPropertyDescriptor(ImageDataImpl.prototype, name);
    expect(typeof descriptor?.get, name).toBe("function");
    expect(descriptor?.set, name).toBeUndefined();
    expect(descriptor?.enumerable, name).toBe(true);
  }
});

it("allocates ImageData from a width and height", () => {
  const image = new ImageDataImpl(10, 20);
  expect(Object.hasOwn(image, "width")).toBe(false);
  expect(image.width).toBe(10);
  expect(image.height).toBe(20);
  expect(image.colorSpace).toBe("srgb");
  expect(image.pixelFormat).toBe("rgba-unorm8");
  expect(image.data).toHaveLength(800);

  expect(new ImageDataImpl(2, 2, { colorSpace: "display-p3" }).colorSpace).toBe("display-p3");

  const float16 = new ImageDataImpl(2, 2, { pixelFormat: "rgba-float16" });
  expect(float16.pixelFormat).toBe("rgba-float16");
  expect(float16.data).toHaveLength(16);
});

it("keeps the caller's ImageData array and infers the height", () => {
  const buffer = new Uint8ClampedArray(16);
  const inferred = new ImageDataImpl(buffer, 2);
  expect(inferred.width).toBe(2);
  expect(inferred.height).toBe(2);
  expect(inferred.data).toBe(buffer);

  const explicit = new ImageDataImpl(buffer, 2, 2);
  expect(explicit.height).toBe(2);
  expect(explicit.data).toBe(buffer);
});

it("rejects invalid ImageData arguments", () => {
  expectNamedError(() => new ImageDataImpl(0, 10), "IndexSizeError");
  expectNamedError(() => new ImageDataImpl(new Uint8ClampedArray(3), 1), "InvalidStateError");
  expectNamedError(() => new ImageDataImpl(new Uint8ClampedArray(16), 2, 99), "IndexSizeError");
  expectNamedError(() => new ImageDataImpl(1, 1, { colorSpace: "bogus" }), "TypeError");
  expectNamedError(() => new ImageDataImpl(1, 1, { pixelFormat: "rgba-f32" }), "TypeError");
  expectNamedError(() => new ImageDataImpl(new Uint8Array(4), 1), "IndexSizeError");
  expectNamedError(() => Reflect.construct(ImageDataImpl, []), "TypeError");
  expectNamedError(() => Reflect.construct(ImageDataImpl, [10]), "TypeError");

  const getter = Object.getOwnPropertyDescriptor(ImageDataImpl.prototype, "width")?.get;
  if (typeof getter !== "function") throw new Error("width getter is missing");
  expect(() => Reflect.apply(getter, {}, [])).toThrow(TypeError);
});

it("validates, saves and restores the canvas filter", () => {
  const ctx = makeContext();
  expect(ctx.filter).toBe("none");

  ctx.filter = "blur(4px) contrast(120%)";
  expect(ctx.filter).toBe("blur(4px) contrast(120%)");

  // An invalid filter list is ignored, so the previous value survives.
  ctx.filter = "bogus";
  expect(ctx.filter).toBe("blur(4px) contrast(120%)");

  ctx.save();
  ctx.filter = "sepia(1)";
  expect(ctx.filter).toBe("sepia(1)");
  ctx.restore();
  expect(ctx.filter).toBe("blur(4px) contrast(120%)");

  ctx.reset();
  expect(ctx.filter).toBe("none");
});

it("reports the creation-time context attributes", () => {
  expect(makeContext().getContextAttributes()).toEqual({
    alpha: true,
    colorSpace: "srgb",
    colorType: "unorm8",
    desynchronized: false,
    willReadFrequently: false,
  });

  const ctx = makeContext({
    alpha: false,
    colorSpace: "display-p3",
    colorType: "float16",
    willReadFrequently: true,
  });
  const attributes = ctx.getContextAttributes();
  expect(attributes.alpha).toBe(false);
  expect(attributes.colorSpace).toBe("display-p3");
  expect(attributes.colorType).toBe("float16");
  expect(attributes.willReadFrequently).toBe(true);

  // Every call returns a fresh copy, so a page cannot corrupt the context.
  attributes.alpha = true;
  expect(ctx.getContextAttributes()).not.toBe(attributes);
  expect(ctx.getContextAttributes().alpha).toBe(false);
});

it("reports the context as live and validates drawFocusIfNeeded", () => {
  const ctx = makeContext();
  expect(ctx.isContextLost()).toBe(false);
  expect(ctx.drawFocusIfNeeded.length).toBe(1);

  const element = { nodeType: 1 };
  const path = new Path2D();
  const focus = (args: unknown[]): void => {
    Reflect.apply(ctx.drawFocusIfNeeded, ctx, args);
  };
  expect(() => focus([element])).not.toThrow();
  expect(() => focus([path, element])).not.toThrow();
  expect(() => focus([])).toThrow(TypeError);
  expect(() => focus([{}])).toThrow(TypeError);
  expect(() => focus([{}, element])).toThrow(TypeError);
  expect(() => focus([path, {}])).toThrow(TypeError);
});

it("builds an ImageBitmap from pixels", () => {
  const bitmap = makeImageBitmapFromPixels(2, 2, new Uint8ClampedArray(16));
  expect(bitmap).toBeInstanceOf(ImageBitmapImpl);
  expect(bitmap.width).toBe(2);
  expect(bitmap.height).toBe(2);

  expectNamedError(
    () => makeImageBitmapFromPixels(0, 2, new Uint8ClampedArray(8)),
    "InvalidStateError",
  );
  expectNamedError(
    () => makeImageBitmapFromPixels(2, 2, new Uint8ClampedArray(8)),
    "InvalidStateError",
  );
});

it("draws an OffscreenCanvas through its registered backing canvas", () => {
  const ctx = makeContext();
  const offscreen = { width: 2, height: 2 };

  // Negative control: an unregistered page object is not a CanvasImageSource.
  expect(() => ctx.drawImage(offscreen, 0, 0)).toThrow(TypeError);

  const backing = { _id: 7, width: 2, height: 2, isConnected: true };
  canvas2dCache.set(7, { deref: () => backing });
  sources.set(7, { kind: "canvas", src: "" });
  registerOffscreenCanvasBacking(offscreen, backing);

  batches.length = 0;
  ctx.drawImage(offscreen, 0, 0);
  const draw = drawOps().find((op) => op.o === "drawImage");
  expect(draw?.id).toBe(7);
  expect(draw?.sw).toBe(2);
  // The page object never needs the private surface id.
  expect(Object.hasOwn(offscreen, "_id")).toBe(false);
});
