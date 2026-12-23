// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the dedicated-worker platform APIs: DedicatedWorkerGlobalScope handlers and interface
// objects, BroadcastChannel/MessageChannel, User Timing, the Geometry Interfaces and the
// OffscreenCanvas stack. The worker-script modules load through vi.importActual: engine's tsconfig
// must not check them, and installScope must run against this isolate's globalThis.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface WorkerNavigatorInfoLike {
  userAgent: string;
  language: string;
  languages: string[];
  platform: string;
}

interface WorkerStartParamsLike {
  url: string;
  baseUrl: string;
  origin: string;
  name: string;
  navigator: WorkerNavigatorInfoLike;
  connectionId: string;
  frameId: string;
  cookieKey: string;
  timeOrigin: number;
  importBase: string;
  imports: Array<{ url: string; muted: boolean }>;
}

interface WorkerScopeModule {
  installScope(params: WorkerStartParamsLike, send: (message: unknown) => void): void;
}

interface DOMPointLike {
  x: number;
  y: number;
  z: number;
  w: number;
  matrixTransform(matrix?: unknown): DOMPointLike;
  toJSON(): { x: number; y: number; z: number; w: number };
}

interface DOMRectLike {
  x: number;
  y: number;
  width: number;
  height: number;
  top: number;
  right: number;
  bottom: number;
  left: number;
  toJSON(): Record<string, number>;
}

interface DOMQuadLike {
  p1: DOMPointLike;
  p2: DOMPointLike;
  p3: DOMPointLike;
  p4: DOMPointLike;
  getBounds(): DOMRectLike;
}

interface DOMMatrixLike {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
  m11: number;
  m22: number;
  m41: number;
  is2D: boolean;
  isIdentity: boolean;
  translate(x: number, y: number): DOMMatrixLike;
  scale(x: number, y?: number): DOMMatrixLike;
  rotate(angle: number): DOMMatrixLike;
  multiply(other: unknown): DOMMatrixLike;
  inverse(): DOMMatrixLike;
  transformPoint(point?: unknown): DOMPointLike;
  toString(): string;
}

interface DOMMatrixCtorLike {
  new (init?: unknown): DOMMatrixLike;
  fromMatrix(init?: unknown): DOMMatrixLike;
  fromFloat32Array(values: Float32Array): DOMMatrixLike;
  fromFloat64Array(values: Float64Array): DOMMatrixLike;
}

interface ImageDataLike {
  readonly width: number;
  readonly height: number;
  readonly data: Uint8ClampedArray;
  readonly colorSpace: string;
  readonly pixelFormat: string;
}

interface CanvasGradientLike {
  addColorStop(offset: number, color: string): void;
}

interface CanvasPatternLike {
  setTransform(matrix?: unknown): void;
}

interface TextMetricsLike {
  width: number;
  actualBoundingBoxAscent: number;
  actualBoundingBoxDescent: number;
}

interface Path2DLike {
  moveTo(x: number, y: number): void;
  lineTo(x: number, y: number): void;
  rect(x: number, y: number, width: number, height: number): void;
  closePath(): void;
  addPath(path: Path2DLike, transform?: unknown): void;
}

interface Canvas2DLike {
  fillStyle: unknown;
  strokeStyle: unknown;
  globalAlpha: number;
  globalCompositeOperation: string;
  lineWidth: number;
  lineCap: string;
  lineJoin: string;
  font: string;
  filter: string;
  shadowColor: string;
  shadowBlur: number;
  shadowOffsetX: number;
  shadowOffsetY: number;
  letterSpacing: string;
  wordSpacing: string;
  save(): void;
  restore(): void;
  reset(): void;
  translate(x: number, y: number): void;
  scale(x: number, y: number): void;
  rotate(angle: number): void;
  setTransform(a: number, b: number, c: number, d: number, e: number, f: number): void;
  resetTransform(): void;
  getTransform(): DOMMatrixLike;
  fillRect(x: number, y: number, width: number, height: number): void;
  clearRect(x: number, y: number, width: number, height: number): void;
  strokeRect(x: number, y: number, width: number, height: number): void;
  beginPath(): void;
  moveTo(x: number, y: number): void;
  lineTo(x: number, y: number): void;
  closePath(): void;
  rect(x: number, y: number, width: number, height: number): void;
  fill(a?: unknown, rule?: unknown): void;
  stroke(a?: unknown): void;
  clip(a?: unknown, rule?: unknown): void;
  isPointInPath(a: unknown, b: unknown, c?: unknown, d?: unknown): boolean;
  isPointInStroke(a: unknown, b?: unknown, c?: unknown): boolean;
  getImageData(
    x: number,
    y: number,
    width: number,
    height: number,
    settings?: unknown,
  ): ImageDataLike;
  putImageData(
    image: ImageDataLike,
    dx: number,
    dy: number,
    dirtyX?: number,
    dirtyY?: number,
    dirtyWidth?: number,
    dirtyHeight?: number,
  ): void;
  createImageData(a: unknown, b?: unknown): ImageDataLike;
  drawImage(image: unknown, ...args: number[]): void;
  createLinearGradient(x0: number, y0: number, x1: number, y1: number): CanvasGradientLike;
  createRadialGradient(
    x0: number,
    y0: number,
    r0: number,
    x1: number,
    y1: number,
    r1: number,
  ): CanvasGradientLike;
  createPattern(image: unknown, repetition: string): CanvasPatternLike | null;
  measureText(text: string): TextMetricsLike;
  setLineDash(segments: number[]): void;
  getLineDash(): number[];
  getContextAttributes(): Record<string, unknown>;
}

interface ImageBitmapLike {
  readonly width: number;
  readonly height: number;
  close(): void;
}

interface OffscreenCanvasLike {
  width: number;
  height: number;
  getContext(contextId: string, options?: unknown): unknown;
  transferToImageBitmap(): ImageBitmapLike;
  convertToBlob(options?: unknown): Promise<Blob>;
}

interface ImageBitmapRenderingContextLike {
  readonly canvas: OffscreenCanvasLike;
  transferFromImageBitmap(bitmap: ImageBitmapLike | null): void;
}

interface BroadcastChannelLike {
  readonly name: string;
  onmessage: ((event: { data: unknown }) => void) | null;
  postMessage(message: unknown): void;
  close(): void;
}

interface MessagePortLike {
  onmessage: ((event: { data: unknown }) => void) | null;
  postMessage(message: unknown, transfer?: unknown[]): void;
}

interface PerformanceLike {
  mark(name: string, options?: { startTime?: number; detail?: unknown }): unknown;
  measure(name: string, start?: unknown, end?: unknown): unknown;
  getEntries(): Array<{ name: string; entryType: string; startTime: number; duration: number }>;
  getEntriesByType(type: string): Array<{ name: string; entryType: string; startTime: number }>;
  getEntriesByName(name: string, type?: string): Array<{ name: string; entryType: string }>;
  clearMarks(name?: string): void;
  clearMeasures(name?: string): void;
}

function constructor<T>(name: string): T {
  return Reflect.get(globalThis, name) as T;
}

function globalFunction(name: string): (...args: unknown[]) => unknown {
  return Reflect.get(globalThis, name) as (...args: unknown[]) => unknown;
}

function own(name: string): boolean {
  return Object.hasOwn(globalThis, name);
}

function tick(): Promise<void> {
  return new Promise<void>((resolve) => {
    setTimeout(resolve, 10);
  });
}

function pixel(context: Canvas2DLike, x: number, y: number): number[] {
  return Array.from(context.getImageData(x, y, 1, 1).data);
}

function canvas2d(
  width: number,
  height: number,
): {
  canvas: OffscreenCanvasLike;
  context: Canvas2DLike;
} {
  const OffscreenCanvas =
    constructor<new (w: number, h: number) => OffscreenCanvasLike>("OffscreenCanvas");
  const canvas = new OffscreenCanvas(width, height);
  return { canvas, context: canvas.getContext("2d") as Canvas2DLike };
}

beforeAll(async () => {
  const scopeModule = (await vi.importActual(
    "../../worker-script/src/scope.ts",
  )) as WorkerScopeModule;
  scopeModule.installScope(
    {
      url: "https://worker.test/worker.js",
      baseUrl: "https://page.test/",
      origin: "https://page.test",
      name: "platform-apis",
      navigator: {
        userAgent: "Mozilla/5.0 (Macintosh) kitesurf-worker",
        language: "en-US",
        languages: ["en-US", "en"],
        platform: "MacIntel",
      },
      connectionId: "worker-platform-apis",
      frameId: "",
      cookieKey: "",
      timeOrigin: 0,
      importBase: "https://worker.test/worker.js",
      imports: [],
    },
    () => {},
  );
});

describe("DedicatedWorkerGlobalScope", () => {
  it("exposes a readonly self", () => {
    expect(Reflect.set(globalThis, "self", 1)).toBe(false);
    expect(Reflect.get(globalThis, "self")).toBe(globalThis);
    expect(Object.getOwnPropertyDescriptor(globalThis, "self")?.set).toBeUndefined();
  });

  it("stores any non-null object as an event handler but only invokes functions", () => {
    const handleEvent = vi.fn();
    const handler = { handleEvent };
    expect(Reflect.set(globalThis, "onmessage", handler)).toBe(true);
    expect(Reflect.get(globalThis, "onmessage")).toBe(handler);

    const dispatch = globalFunction("dispatchEvent");
    Reflect.apply(dispatch, globalThis, [new Event("message")]);
    expect(handleEvent).not.toHaveBeenCalled();

    expect(Reflect.set(globalThis, "onmessage", 1)).toBe(true);
    expect(Reflect.get(globalThis, "onmessage")).toBeNull();

    const listener = vi.fn();
    Reflect.set(globalThis, "onmessage", listener);
    Reflect.apply(dispatch, globalThis, [new Event("message")]);
    expect(listener).toHaveBeenCalledTimes(1);
    Reflect.set(globalThis, "onmessage", null);
  });

  it("exposes the worker event handler attributes", () => {
    for (const name of ["ononline", "onoffline", "onlanguagechange", "onmessageerror"]) {
      expect(Object.getOwnPropertyDescriptor(globalThis, name)).toBeDefined();
    }
  });

  it("instances navigator and location from their interface constructors", () => {
    const WorkerNavigator = constructor<new () => object>("WorkerNavigator");
    const WorkerLocation = constructor<new () => object>("WorkerLocation");
    const navigator = Reflect.get(globalThis, "navigator");
    const location = Reflect.get(globalThis, "location");
    expect(navigator instanceof WorkerNavigator).toBe(true);
    expect(location instanceof WorkerLocation).toBe(true);
    expect(Reflect.get(navigator as object, "userAgent")).toContain("kitesurf-worker");
    expect(String(location)).toBe("https://worker.test/worker.js");
  });

  it("exposes the worker event and channel constructors", () => {
    for (const name of [
      "PromiseRejectionEvent",
      "CloseEvent",
      "ProgressEvent",
      "BroadcastChannel",
      "MessageChannel",
      "MessagePort",
      "ImageData",
      "ImageBitmap",
      "Path2D",
      "OffscreenCanvas",
      "OffscreenCanvasRenderingContext2D",
      "ImageBitmapRenderingContext",
      "createImageBitmap",
    ]) {
      expect(own(name), name).toBe(true);
    }
  });

  it("does not expose Window-only interfaces", () => {
    for (const name of [
      "CanvasRenderingContext2D",
      "HTMLCanvasElement",
      "CanvasPath",
      "SharedWorker",
      "SharedWorkerGlobalScope",
      "Window",
      "Document",
      "Location",
      "UIEvent",
    ]) {
      expect(name in globalThis, name).toBe(false);
    }
  });
});

describe("BroadcastChannel and MessageChannel", () => {
  it("delivers cloned messages to peers, never to self or another channel name", async () => {
    const BroadcastChannel =
      constructor<new (name: string) => BroadcastChannelLike>("BroadcastChannel");
    const sender = new BroadcastChannel("channel-a");
    const receiver = new BroadcastChannel("channel-a");
    const other = new BroadcastChannel("channel-b");
    const selfReceived: unknown[] = [];
    const received: unknown[] = [];
    const otherReceived: unknown[] = [];
    sender.onmessage = (event) => selfReceived.push(event.data);
    receiver.onmessage = (event) => received.push(event.data);
    other.onmessage = (event) => otherReceived.push(event.data);

    const message = { value: 42 };
    sender.postMessage(message);
    await tick();
    message.value = 0;

    expect(received).toEqual([{ value: 42 }]);
    expect(selfReceived).toEqual([]);
    expect(otherReceived).toEqual([]);

    receiver.close();
    sender.postMessage({ value: 7 });
    await tick();
    expect(received).toHaveLength(1);
    sender.close();
    other.close();
  });

  it("delivers MessagePort messages and transfers ArrayBuffers", async () => {
    const MessageChannel =
      constructor<new () => { port1: MessagePortLike; port2: MessagePortLike }>("MessageChannel");
    const channel = new MessageChannel();
    const received: Array<{ data: unknown }> = [];
    channel.port2.onmessage = (event) => received.push(event);

    channel.port1.postMessage({ value: 7 });
    await tick();
    expect(received[0]?.data).toEqual({ value: 7 });

    const buffer = new ArrayBuffer(8);
    channel.port1.postMessage({ buffer }, [buffer]);
    await tick();
    const transferred = received[1]?.data as { buffer: ArrayBuffer };
    expect(transferred.buffer.byteLength).toBe(8);
    expect(buffer.byteLength).toBe(0);
  });
});

describe("Worker User Timing", () => {
  it("records marks and measures", () => {
    const performance = Reflect.get(globalThis, "performance") as PerformanceLike;
    performance.clearMarks();
    performance.clearMeasures();
    performance.mark("a", { startTime: 10 });
    performance.mark("b", { startTime: 25 });
    const measure = performance.measure("m", "a", "b") as { duration: number };
    expect(measure.duration).toBe(15);

    expect(performance.getEntriesByType("mark").map((entry) => entry.name)).toEqual(["a", "b"]);
    const byName = performance.getEntriesByName("m");
    expect(byName).toHaveLength(1);
    expect(byName[0]?.entryType).toBe("measure");

    performance.clearMarks("a");
    expect(performance.getEntriesByType("mark").map((entry) => entry.name)).toEqual(["b"]);
    performance.clearMarks();
    expect(performance.getEntriesByType("mark")).toHaveLength(0);
    performance.clearMeasures();
    expect(performance.getEntriesByName("m")).toHaveLength(0);
  });

  it("throws SyntaxError for a missing mark", () => {
    const performance = Reflect.get(globalThis, "performance") as PerformanceLike;
    let error: unknown = null;
    try {
      performance.measure("bad", "nonexistent");
    } catch (caught) {
      error = caught;
    }
    expect((error as { name?: string } | null)?.name).toBe("SyntaxError");
  });
});

describe("Worker Geometry Interfaces", () => {
  it("implements DOMPoint and DOMPointReadOnly", () => {
    const DOMPoint =
      constructor<new (x?: number, y?: number, z?: number, w?: number) => DOMPointLike>("DOMPoint");
    const DOMPointReadOnly = constructor<{
      new (x?: number, y?: number, z?: number, w?: number): DOMPointLike;
      fromPoint(init?: unknown): DOMPointLike;
    }>("DOMPointReadOnly");
    const point = new DOMPoint(1, 2, 3, 4);
    expect([point.x, point.y, point.z, point.w]).toEqual([1, 2, 3, 4]);
    point.x = 9;
    expect(point.x).toBe(9);
    const readonly = new DOMPointReadOnly(1, 2);
    expect(readonly.w).toBe(1);
    expect(Reflect.set(readonly as object, "x", 9)).toBe(false);
    expect(DOMPointReadOnly.fromPoint({ x: 5 }).x).toBe(5);
    expect(point.toJSON()).toEqual({ x: 9, y: 2, z: 3, w: 4 });

    const DOMMatrix = constructor<DOMMatrixCtorLike>("DOMMatrix");
    const moved = new DOMPoint(1, 2).matrixTransform(new DOMMatrix("translate(3px, 4px)"));
    expect([moved.x, moved.y]).toEqual([4, 6]);
  });

  it("normalizes negative DOMRect width and height", () => {
    const DOMRect =
      constructor<new (x?: number, y?: number, width?: number, height?: number) => DOMRectLike>(
        "DOMRect",
      );
    const rect = new DOMRect(10, 20, -5, -10);
    expect([rect.left, rect.right, rect.top, rect.bottom]).toEqual([5, 10, 10, 20]);
    expect(rect.width).toBe(-5);
  });

  it("builds DOMQuad bounds from a rect", () => {
    const DOMQuad = constructor<{
      new (p1?: unknown, p2?: unknown, p3?: unknown, p4?: unknown): DOMQuadLike;
      fromRect(init?: unknown): DOMQuadLike;
    }>("DOMQuad");
    const quad = DOMQuad.fromRect({ x: 1, y: 2, width: 3, height: 4 });
    const bounds = quad.getBounds();
    expect([bounds.x, bounds.y, bounds.width, bounds.height]).toEqual([1, 2, 3, 4]);
    expect(quad.p2.x).toBe(4);
  });

  it("implements DOMMatrix transforms and CSS transform parsing", () => {
    const DOMMatrix = constructor<DOMMatrixCtorLike>("DOMMatrix");
    const identity = new DOMMatrix();
    expect(identity.isIdentity).toBe(true);
    expect(identity.is2D).toBe(true);

    const parsed = new DOMMatrix("translate(10px, 20px) scale(2)");
    expect([parsed.a, parsed.d, parsed.e, parsed.f]).toEqual([2, 2, 10, 20]);

    const translated = identity.translate(5, 6);
    expect([translated.e, translated.f]).toEqual([5, 6]);
    expect(identity.e).toBe(0);

    const rotated = new DOMMatrix().rotate(90);
    const rotatedPoint = rotated.transformPoint({ x: 1, y: 0 });
    expect(Math.round(rotatedPoint.x)).toBe(0);
    expect(Math.round(rotatedPoint.y)).toBe(1);

    const product = new DOMMatrix().scale(2).multiply(new DOMMatrix().translate(3, 4));
    expect([product.a, product.e, product.f]).toEqual([2, 6, 8]);

    const inverse = product.inverse();
    const roundTrip = inverse.transformPoint(product.transformPoint({ x: 1, y: 1 }));
    expect(roundTrip.x).toBeCloseTo(1);
    expect(roundTrip.y).toBeCloseTo(1);

    expect(new DOMMatrix([1, 2, 3, 4, 5, 6]).b).toBe(2);
    expect(DOMMatrix.fromFloat32Array(new Float32Array([1, 0, 0, 1, 2, 3])).e).toBe(2);
  });

  it("rejects conflicting DOMMatrixInit aliases and accepts NaN pairs", () => {
    const DOMMatrix = constructor<DOMMatrixCtorLike>("DOMMatrix");
    expect(() => DOMMatrix.fromMatrix({ a: 1, m11: 2 })).toThrow(TypeError);
    const accepted = DOMMatrix.fromMatrix({ a: Number.NaN, m11: Number.NaN });
    expect(Number.isNaN(accepted.a)).toBe(true);
    expect(() => new DOMMatrix([1, 2, 3])).toThrow(TypeError);
  });
});

describe("Worker OffscreenCanvas", () => {
  it("fills pixels and reports them through getImageData", () => {
    const { context } = canvas2d(100, 50);
    context.fillStyle = "#0f0";
    context.fillRect(0, 0, 100, 50);
    expect(pixel(context, 50, 25)).toEqual([0, 255, 0, 255]);
    expect(context.fillStyle).toBe("#00ff00");
  });

  it("saves, restores and resets state, including on a 0x0 canvas", () => {
    const { context } = canvas2d(10, 10);
    context.fillStyle = "#123456";
    context.globalAlpha = 0.5;
    context.lineWidth = 4;
    context.translate(3, 3);
    context.save();
    context.fillStyle = "#ffffff";
    context.globalAlpha = 1;
    context.lineWidth = 1;
    context.translate(100, 100);
    context.restore();
    expect(context.fillStyle).toBe("#123456");
    expect(context.globalAlpha).toBe(0.5);
    expect(context.lineWidth).toBe(4);
    expect(context.getTransform().e).toBe(3);

    context.reset();
    expect(context.fillStyle).toBe("#000000");
    expect(context.globalAlpha).toBe(1);
    expect(context.getTransform().isIdentity).toBe(true);

    const empty = canvas2d(0, 0);
    expect(() => empty.context.save()).not.toThrow();
    expect(() => empty.context.restore()).not.toThrow();
    expect(() => empty.context.reset()).not.toThrow();
  });

  it("applies transforms to fills and hit tests", () => {
    const { context } = canvas2d(20, 20);
    context.translate(10, 0);
    expect(context.getTransform()).toBeInstanceOf(constructor<Function>("DOMMatrix"));
    context.fillStyle = "#f00";
    context.fillRect(0, 0, 10, 10);
    expect(pixel(context, 15, 5)).toEqual([255, 0, 0, 255]);
    expect(pixel(context, 5, 5)).toEqual([0, 0, 0, 0]);

    context.beginPath();
    context.rect(0, 0, 10, 10);
    expect(context.isPointInPath(15, 5)).toBe(true);
    expect(context.isPointInPath(5, 5)).toBe(false);

    context.setTransform(2, 0, 0, 2, 0, 0);
    expect(context.isPointInPath(10, 10)).toBe(true);
  });

  it("restricts drawing to the clip region until restore", () => {
    const { context } = canvas2d(20, 20);
    context.save();
    context.beginPath();
    context.rect(0, 0, 10, 10);
    context.clip();
    context.fillStyle = "#00f";
    context.fillRect(0, 0, 20, 20);
    expect(pixel(context, 5, 5)).toEqual([0, 0, 255, 255]);
    expect(pixel(context, 15, 15)).toEqual([0, 0, 0, 0]);
    context.restore();
    context.fillStyle = "#0f0";
    context.fillRect(0, 0, 20, 20);
    expect(pixel(context, 15, 15)).toEqual([0, 255, 0, 255]);
  });

  it("composites with Porter-Duff operations", () => {
    const composite = (mode: string): number[] => {
      const { context } = canvas2d(4, 4);
      context.fillStyle = "#f00";
      context.fillRect(0, 0, 4, 4);
      context.globalCompositeOperation = mode;
      context.fillStyle = "#00f";
      context.fillRect(0, 0, 4, 4);
      return pixel(context, 1, 1);
    };
    expect(composite("copy")).toEqual([0, 0, 255, 255]);
    expect(composite("destination-over")).toEqual([255, 0, 0, 255]);
    expect(composite("source-in")).toEqual([0, 0, 255, 255]);
    expect(composite("xor")).toEqual([0, 0, 0, 0]);
    expect(composite("lighter")).toEqual([255, 0, 255, 255]);

    const { context } = canvas2d(4, 4);
    context.fillStyle = "#f00";
    context.fillRect(0, 0, 4, 4);
    context.globalAlpha = 0.5;
    context.fillStyle = "#00f";
    context.fillRect(0, 0, 4, 4);
    expect(pixel(context, 1, 1)).toEqual([128, 0, 128, 255]);
  });

  it("paints linear and radial gradients", () => {
    const { context } = canvas2d(10, 10);
    const linear = context.createLinearGradient(0, 0, 10, 0);
    linear.addColorStop(0, "#000000");
    linear.addColorStop(1, "#ffffff");
    context.fillStyle = linear;
    context.fillRect(0, 0, 10, 10);
    expect(pixel(context, 0, 5)[0]).toBeLessThan(40);
    expect(pixel(context, 9, 5)[0]).toBeGreaterThan(215);

    const radial = context.createRadialGradient(5, 5, 0, 5, 5, 5);
    radial.addColorStop(0, "#ffffff");
    radial.addColorStop(1, "#000000");
    context.fillStyle = radial;
    context.fillRect(0, 0, 10, 10);
    expect(pixel(context, 5, 5)[0]).toBeGreaterThan(200);
    expect(pixel(context, 0, 0)[0]).toBe(0);
  });

  it("paints CanvasPattern tiles", () => {
    const source = canvas2d(2, 2);
    source.context.fillStyle = "#0f0";
    source.context.fillRect(0, 0, 2, 2);
    const { context } = canvas2d(8, 8);
    const pattern = context.createPattern(source.canvas, "repeat");
    expect(pattern).not.toBeNull();
    context.fillStyle = pattern;
    context.fillRect(0, 0, 8, 8);
    expect(pixel(context, 3, 3)).toEqual([0, 255, 0, 255]);
    pattern?.setTransform({ a: 1, b: 0, c: 0, d: 1, e: 1, f: 1 });
    expect(pixel(context, 3, 3)).toEqual([0, 255, 0, 255]);
  });

  it("fills and hit-tests Path2D with both winding rules", () => {
    const Path2D = constructor<new (init?: unknown) => Path2DLike>("Path2D");
    const path = new Path2D();
    path.rect(0, 0, 20, 20);
    path.rect(5, 5, 10, 10);

    const evenOdd = canvas2d(20, 20);
    evenOdd.context.fillStyle = "#f00";
    evenOdd.context.fill(path, "evenodd");
    expect(pixel(evenOdd.context, 2, 2)).toEqual([255, 0, 0, 255]);
    expect(pixel(evenOdd.context, 10, 10)).toEqual([0, 0, 0, 0]);
    expect(evenOdd.context.isPointInPath(path, 10, 10, "evenodd")).toBe(false);
    expect(evenOdd.context.isPointInPath(path, 2, 2, "evenodd")).toBe(true);

    const nonZero = canvas2d(20, 20);
    nonZero.context.fillStyle = "#f00";
    nonZero.context.fill(path, "nonzero");
    expect(pixel(nonZero.context, 10, 10)).toEqual([255, 0, 0, 255]);
  });

  it("hit-tests stroked paths, including dashes and a 0x0 canvas", () => {
    const { context } = canvas2d(20, 20);
    context.lineWidth = 2;
    context.beginPath();
    context.moveTo(0, 5);
    context.lineTo(20, 5);
    expect(context.isPointInStroke(10, 5)).toBe(true);
    expect(context.isPointInStroke(10, 10)).toBe(false);

    context.lineWidth = 0.5;
    context.setLineDash([2, 2]);
    expect(context.getLineDash()).toEqual([2, 2]);
    expect(context.isPointInStroke(1, 5)).toBe(true);
    expect(context.isPointInStroke(3, 5)).toBe(false);

    // A zero-length dash must not stall the dash walker.
    context.setLineDash([0, 4]);
    expect(context.isPointInStroke(1, 5)).toBe(false);
    context.setLineDash([]);

    const empty = canvas2d(0, 0);
    empty.context.beginPath();
    empty.context.rect(0, 0, 10, 10);
    expect(empty.context.isPointInPath(5, 5)).toBe(true);
    expect(empty.context.isPointInStroke(0, 0)).toBe(true);
    expect(empty.context.isPointInStroke(100, 100)).toBe(false);
  });

  it("clamps putImageData dirty rectangles and flips negative dimensions", () => {
    const { context } = canvas2d(10, 10);
    const image = context.createImageData(4, 4);
    for (let index = 0; index < 16; index++) {
      image.data[index * 4] = index + 1;
      image.data[index * 4 + 3] = 255;
    }
    context.putImageData(image, 8, 8);
    expect(pixel(context, 8, 8)).toEqual([1, 0, 0, 255]);
    expect(pixel(context, 9, 9)).toEqual([6, 0, 0, 255]);
    expect(pixel(context, 0, 0)).toEqual([0, 0, 0, 0]);

    context.putImageData(image, 0, 0, 3, 3, -2, -2);
    expect(pixel(context, 0, 0)).toEqual([6, 0, 0, 255]);
    expect(pixel(context, 1, 1)).toEqual([11, 0, 0, 255]);
  });

  it("validates ImageData construction and pixel formats", () => {
    const ImageData =
      constructor<new (a?: unknown, b?: unknown, c?: unknown, d?: unknown) => ImageDataLike>(
        "ImageData",
      );
    const nameOf = (run: () => unknown): string => {
      try {
        run();
        return "";
      } catch (error) {
        return (error as { name?: string }).name ?? "";
      }
    };
    expect(nameOf(() => new ImageData(new Uint8ClampedArray(3), 1))).toBe("InvalidStateError");
    expect(nameOf(() => new ImageData(0, 4))).toBe("IndexSizeError");
    expect(nameOf(() => new ImageData(new Uint8ClampedArray(4), 2))).toBe("IndexSizeError");
    expect(nameOf(() => new ImageData(new Uint8ClampedArray(new SharedArrayBuffer(4)), 1))).toBe(
      "TypeError",
    );
    expect(
      nameOf(() => new ImageData(new Uint8ClampedArray(16), 2, 2, { pixelFormat: "rgba-float16" })),
    ).toBe("InvalidStateError");

    const float16 = new ImageData(2, 2, { pixelFormat: "rgba-float16" });
    expect(float16.pixelFormat).toBe("rgba-float16");
    expect(float16.data.length).toBe(16);
    expect(float16.colorSpace).toBe("srgb");

    const bytes = new ImageData(new Uint8ClampedArray(16), 2, 2);
    expect(bytes.width).toBe(2);
    expect(bytes.height).toBe(2);
    expect(bytes.pixelFormat).toBe("rgba-unorm8");
  });

  it("draws OffscreenCanvas and ImageBitmap sources with every overload", () => {
    const source = canvas2d(10, 10);
    source.context.fillStyle = "#f00";
    source.context.fillRect(0, 0, 10, 10);

    const three = canvas2d(20, 20);
    three.context.drawImage(source.canvas, 5, 5);
    expect(pixel(three.context, 5, 5)).toEqual([255, 0, 0, 255]);
    expect(pixel(three.context, 4, 4)).toEqual([0, 0, 0, 0]);

    const five = canvas2d(20, 20);
    five.context.drawImage(source.canvas, 0, 0, 20, 20);
    expect(pixel(five.context, 19, 19)).toEqual([255, 0, 0, 255]);

    const nine = canvas2d(20, 20);
    nine.context.drawImage(source.canvas, 0, 0, 10, 10, 5, 5, 10, 10);
    expect(pixel(nine.context, 14, 14)).toEqual([255, 0, 0, 255]);

    const bitmap = source.canvas.transferToImageBitmap();
    expect([bitmap.width, bitmap.height]).toEqual([10, 10]);
    const fromBitmap = canvas2d(10, 10);
    fromBitmap.context.drawImage(bitmap, 0, 0);
    expect(pixel(fromBitmap.context, 3, 3)).toEqual([255, 0, 0, 255]);

    const empty = canvas2d(0, 0);
    const target = canvas2d(4, 4);
    expect(() => target.context.drawImage(empty.canvas, 0, 0)).toThrow();
  });

  it("encodes PNG blobs with a valid signature and IHDR", async () => {
    const { canvas, context } = canvas2d(7, 5);
    context.fillStyle = "#00f";
    context.fillRect(0, 0, 7, 5);
    const blob = await canvas.convertToBlob();
    expect(blob.type).toBe("image/png");
    const bytes = new Uint8Array(await blob.arrayBuffer());
    expect(Array.from(bytes.slice(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    expect(view.getUint32(16)).toBe(7);
    expect(view.getUint32(20)).toBe(5);

    const empty = canvas2d(0, 0);
    await expect(empty.canvas.convertToBlob()).rejects.toMatchObject({ name: "IndexSizeError" });
  });

  it("decodes its own PNG blobs through createImageBitmap", async () => {
    const { canvas, context } = canvas2d(3, 2);
    context.fillStyle = "#f00";
    context.fillRect(0, 0, 3, 2);
    const blob = await canvas.convertToBlob();
    const createImageBitmap = globalFunction("createImageBitmap");
    const bitmap = (await Reflect.apply(createImageBitmap, globalThis, [blob])) as ImageBitmapLike;
    expect([bitmap.width, bitmap.height]).toEqual([3, 2]);
    const target = canvas2d(3, 2);
    target.context.drawImage(bitmap, 0, 0);
    expect(pixel(target.context, 1, 1)).toEqual([255, 0, 0, 255]);
  });

  it("rejects oversized PNG IHDR dimensions without allocating", async () => {
    const oversizedPng = new Uint8Array([
      0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
      0x52, 0x00, 0x00, 0x7f, 0xff, 0x00, 0x00, 0x7f, 0xff, 0x08, 0x06, 0x00, 0x00, 0x00, 0x00,
      0x00, 0x00, 0x00,
    ]);
    const createImageBitmap = globalFunction("createImageBitmap");
    await expect(
      Reflect.apply(createImageBitmap, globalThis, [
        new Blob([oversizedPng], { type: "image/png" }),
      ]),
    ).rejects.toMatchObject({ name: "InvalidStateError" });
  });

  it("transfers bitmaps through ImageBitmapRenderingContext", () => {
    const source = canvas2d(4, 4);
    source.context.fillStyle = "#0f0";
    source.context.fillRect(0, 0, 4, 4);
    const bitmap = source.canvas.transferToImageBitmap();

    const OffscreenCanvas =
      constructor<new (w: number, h: number) => OffscreenCanvasLike>("OffscreenCanvas");
    const target = new OffscreenCanvas(4, 4);
    const renderer = target.getContext("bitmaprenderer") as ImageBitmapRenderingContextLike;
    expect(renderer.canvas).toBe(target);
    renderer.transferFromImageBitmap(bitmap);
    expect(bitmap.width).toBe(0);

    const reader = canvas2d(4, 4);
    reader.context.drawImage(target, 0, 0);
    expect(pixel(reader.context, 1, 1)).toEqual([0, 255, 0, 255]);

    renderer.transferFromImageBitmap(null);
    const cleared = canvas2d(4, 4);
    cleared.context.drawImage(target, 0, 0);
    expect(pixel(cleared.context, 1, 1)).toEqual([0, 0, 0, 0]);
  });

  it("reports creation-time context attributes", () => {
    const OffscreenCanvas =
      constructor<new (w: number, h: number) => OffscreenCanvasLike>("OffscreenCanvas");
    const canvas = new OffscreenCanvas(4, 4);
    const context = canvas.getContext("2d", {
      alpha: false,
      colorSpace: "display-p3",
      colorType: "float16",
      desynchronized: true,
      willReadFrequently: true,
    }) as Canvas2DLike;
    expect(context.getContextAttributes()).toEqual({
      alpha: false,
      colorSpace: "display-p3",
      colorType: "float16",
      desynchronized: true,
      willReadFrequently: true,
    });
  });

  it("has no drawFocusIfNeeded on the offscreen context", () => {
    const OffscreenCanvasRenderingContext2D = constructor<new () => object>(
      "OffscreenCanvasRenderingContext2D",
    );
    expect("drawFocusIfNeeded" in OffscreenCanvasRenderingContext2D.prototype).toBe(false);
    expect(() => new OffscreenCanvasRenderingContext2D()).toThrow(TypeError);
  });

  it("measures text deterministically", () => {
    const { context } = canvas2d(10, 10);
    context.font = "20px sans-serif";
    expect(context.font).toBe("20px sans-serif");
    const metrics = context.measureText("abc");
    expect(metrics.width).toBeCloseTo(20 * 0.6 * 3);
    expect(metrics.actualBoundingBoxAscent).toBeGreaterThan(0);
    expect(metrics.actualBoundingBoxDescent).toBeGreaterThan(0);
    context.letterSpacing = "2px";
    expect(context.letterSpacing).toBe("2px");
    expect(context.measureText("abc").width).toBeCloseTo(20 * 0.6 * 3 + 6);
    context.font = "not a font";
    expect(context.font).toBe("20px sans-serif");
  });
});
