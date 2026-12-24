// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the dedicated-worker platform APIs: DedicatedWorkerGlobalScope handlers and interface
// objects, and the Geometry Interfaces. The worker-script module loads through vi.importActual:
// engine's tsconfig must not check it, and installScope runs against this isolate's globalThis.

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
  left: number;
  right: number;
  top: number;
  bottom: number;
}

interface DOMMatrixLike {
  a: number;
  d: number;
  e: number;
  f: number;
  scale(x: number, y?: number): DOMMatrixLike;
  translate(x: number, y: number): DOMMatrixLike;
  multiply(other: unknown): DOMMatrixLike;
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

  it("exposes location and navigator members", () => {
    const navigator: unknown = Reflect.get(globalThis, "navigator");
    const location: unknown = Reflect.get(globalThis, "location");
    expect(Reflect.get(navigator as object, "userAgent")).toContain("kitesurf-worker");
    expect(Reflect.get(navigator as object, "appCodeName")).toBe("Mozilla");
    expect(String(location)).toBe("https://worker.test/worker.js");
  });

  it("exposes the worker event constructors", () => {
    for (const name of [
      "ErrorEvent",
      "MessageEvent",
      "PromiseRejectionEvent",
      "CloseEvent",
      "ProgressEvent",
      "CustomEvent",
      "ImageData",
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

describe("Worker Geometry Interfaces", () => {
  it("installs the Geometry Interfaces on the worker global", () => {
    for (const name of [
      "DOMPointReadOnly",
      "DOMPoint",
      "DOMRectReadOnly",
      "DOMRect",
      "DOMQuad",
      "DOMMatrixReadOnly",
      "DOMMatrix",
    ]) {
      expect(own(name), name).toBe(true);
    }
  });

  it("implements DOMPoint, DOMRect and DOMMatrix transforms", () => {
    const DOMPoint =
      constructor<new (x?: number, y?: number, z?: number, w?: number) => DOMPointLike>("DOMPoint");
    const DOMPointReadOnly = constructor<{
      new (x?: number, y?: number): DOMPointLike;
      fromPoint(init?: unknown): DOMPointLike;
    }>("DOMPointReadOnly");
    const DOMRect =
      constructor<new (x?: number, y?: number, width?: number, height?: number) => DOMRectLike>(
        "DOMRect",
      );
    const DOMMatrix = constructor<{
      new (init?: unknown): DOMMatrixLike;
      fromFloat32Array(values: Float32Array): DOMMatrixLike;
    }>("DOMMatrix");

    const point = new DOMPoint(1, 2, 3, 4);
    expect([point.x, point.y, point.z, point.w]).toEqual([1, 2, 3, 4]);
    point.x = 9;
    expect(point.toJSON()).toEqual({ x: 9, y: 2, z: 3, w: 4 });
    const readonly = new DOMPointReadOnly(1, 2);
    expect(Reflect.set(readonly as object, "x", 9)).toBe(false);
    expect(DOMPointReadOnly.fromPoint({ x: 5 }).x).toBe(5);

    const parsed = new DOMMatrix("translate(10px, 20px) scale(2)");
    expect([parsed.a, parsed.d, parsed.e, parsed.f]).toEqual([2, 2, 10, 20]);
    const moved = new DOMPoint(1, 2).matrixTransform(new DOMMatrix("translate(3px, 4px)"));
    expect([moved.x, moved.y]).toEqual([4, 6]);
    const product = new DOMMatrix().scale(2).multiply(new DOMMatrix().translate(3, 4));
    expect([product.a, product.e, product.f]).toEqual([2, 6, 8]);
    expect(DOMMatrix.fromFloat32Array(new Float32Array([1, 0, 0, 1, 2, 3])).e).toBe(2);

    const rect = new DOMRect(10, 20, -5, -10);
    expect([rect.left, rect.right, rect.top, rect.bottom]).toEqual([5, 10, 10, 20]);
  });
});
