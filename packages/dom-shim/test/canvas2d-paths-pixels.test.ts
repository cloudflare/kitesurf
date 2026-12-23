// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Unit tests for the pure Canvas 2D helpers and the OffscreenCanvas fixes that
// share them: roundRect radii, ImageData construction, putImageData/drawImage
// argument handling, path hit-testing, context attributes, bitmap clearing and
// PNG encoding.
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type * as Idl from "../src/idl/types.generated.js";
import {
  clipDrawImageRects,
  flattenPathOps,
  isPointInPathOps,
  isPointInStrokeOps,
  normalizePutImageDataDirtyRect,
  parseIsPointInPathArgs,
  parseIsPointInStrokeArgs,
  parseRoundRectRadii,
  resolveImageDataCtorArgs,
  validateDrawImageArgs,
  type Float16PixelsLike,
  type ImageDataCtorHost,
  type PathOpLike,
  type StrokeStyleLike,
} from "../src/canvas2d-paths-pixels.js";
import { getInternalState } from "../src/internal-state.js";
import {
  ImageBitmapRenderingContext,
  OffscreenCanvas,
  OffscreenCanvasRenderingContext2D,
  finalizeOffscreenCanvasInterfaces,
  setOffscreenImageBitmapFactory,
} from "../src/offscreen-canvas.js";

const canvasCalls = vi.hoisted(() => ({
  puts: [] as Array<{
    id: number;
    dx: number;
    dy: number;
    w: number;
    h: number;
    bytes: Uint8Array;
  }>,
  batches: [] as string[],
  encoded: null as Uint8Array | null,
  readback: new Uint8Array(0),
}));

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: {
    nodeInfo: () => ({ localName: "canvas", attributes: [] }),
    parentId: () => -1,
    childIds: () => [],
    querySelector: () => -1,
    canvasApplyOps: (_id: number, json: string) => {
      canvasCalls.batches.push(json);
      return 1;
    },
    canvasFlush: () => 0,
    canvasIsOriginClean: () => true,
    canvasGetImageData: (_id: number, _x: number, _y: number, w: number, h: number) => {
      const bytes = new Uint8Array(w * h * 4);
      bytes.set(canvasCalls.readback.subarray(0, bytes.length));
      return bytes;
    },
    canvasPutImageData: (
      id: number,
      dx: number,
      dy: number,
      w: number,
      h: number,
      bytes: Uint8Array,
    ) => {
      canvasCalls.puts.push({ id, dx, dy, w, h, bytes: new Uint8Array(bytes) });
      return 1;
    },
    canvasEncodePng: () => canvasCalls.encoded,
    clearCanvasPixels: () => undefined,
  },
}));

beforeEach(() => {
  vi.useFakeTimers();
  finalizeOffscreenCanvasInterfaces();
  canvasCalls.puts.length = 0;
  canvasCalls.batches.length = 0;
  canvasCalls.encoded = null;
  canvasCalls.readback = new Uint8Array(0);
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  getInternalState().pendingCanvasPushes.clear();
  setOffscreenImageBitmapFactory(null);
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

function errorNameOf(run: () => unknown): string {
  return thrownBy(run).name;
}

// ---- roundRect radii ------------------------------------------------------

function zeros(x = 0, y = 0, w = 10, h = 10): number[] {
  return [x, y, w, h, 0, 0, 0, 0, 0, 0, 0, 0];
}

describe("parseRoundRectRadii", () => {
  it("accepts every radius form the IDL allows", () => {
    expect(parseRoundRectRadii(0, 0, 10, 10)).toEqual(zeros());
    expect(parseRoundRectRadii(0, 0, 10, 10, 2)).toEqual([0, 0, 10, 10, 2, 2, 2, 2, 2, 2, 2, 2]);
    expect(parseRoundRectRadii(0, 0, 10, 10, { x: 1, y: 2 })).toEqual([
      0, 0, 10, 10, 1, 2, 1, 2, 1, 2, 1, 2,
    ]);
    expect(parseRoundRectRadii(0, 0, 10, 10, { foo: "bar" })).toEqual(zeros());
    expect(parseRoundRectRadii(0, 0, 10, 10, null)).toEqual(zeros());
    expect(parseRoundRectRadii(0, 0, 10, 10, [undefined])).toEqual(zeros());
    expect(parseRoundRectRadii(0, 0, 10, 10, [[]])).toEqual(zeros());
    expect(parseRoundRectRadii(0, 0, 10, 10, [[25]])).toEqual(zeros());
    expect(parseRoundRectRadii(0, 0, 10, 10, [1, 2])).toEqual([
      0, 0, 10, 10, 1, 1, 2, 2, 1, 1, 2, 2,
    ]);
    expect(parseRoundRectRadii(0, 0, 10, 10, [1, 2, 3])).toEqual([
      0, 0, 10, 10, 1, 1, 2, 2, 3, 3, 2, 2,
    ]);
    expect(parseRoundRectRadii(0, 0, 10, 10, [1, 2, 3, 4])).toEqual([
      0, 0, 10, 10, 1, 1, 2, 2, 3, 3, 4, 4,
    ]);
  });

  it("consumes non-array iterables", () => {
    expect(parseRoundRectRadii(0, 0, 10, 10, new Set([10, 20]))).toEqual([
      0, 0, 10, 10, 10, 10, 20, 20, 10, 10, 20, 20,
    ]);
    function* radii(): Generator<number> {
      yield 10;
      yield 20;
      yield 30;
    }
    expect(parseRoundRectRadii(0, 0, 10, 10, radii())).toEqual([
      0, 0, 10, 10, 10, 10, 20, 20, 30, 30, 20, 20,
    ]);
    const custom = { [Symbol.iterator]: () => [4, 8][Symbol.iterator]() };
    expect(parseRoundRectRadii(0, 0, 10, 10, custom)).toEqual([
      0, 0, 10, 10, 4, 4, 8, 8, 4, 4, 8, 8,
    ]);
  });

  it("throws TypeError for BigInt radii and coordinates", () => {
    expect(() => parseRoundRectRadii(0, 0, 10, 10, 0n)).toThrow(TypeError);
    expect(() => parseRoundRectRadii(0, 0, 10, 10, { x: 0n })).toThrow(TypeError);
    expect(() => parseRoundRectRadii(0, 0, 10, 10, [{ x: 0n }])).toThrow(TypeError);
    expect(() => parseRoundRectRadii(0n, 0, 10, 10)).toThrow(TypeError);
  });

  it("throws RangeError for an empty, oversized or negative radius list", () => {
    expect(() => parseRoundRectRadii(0, 0, 10, 10, [])).toThrow(RangeError);
    expect(() => parseRoundRectRadii(0, 0, 10, 10, [1, 2, 3, 4, 5])).toThrow(RangeError);
    expect(() => parseRoundRectRadii(0, 0, 10, 10, [-1])).toThrow(RangeError);
    expect(() => parseRoundRectRadii(0, 0, 10, 10, [{ x: -1, y: 1 }])).toThrow(RangeError);
    expect(() => parseRoundRectRadii(0, 0, 10, 10, [{ x: 1, y: -1 }])).toThrow(RangeError);
  });

  it("returns null for non-finite input, in argument order", () => {
    expect(parseRoundRectRadii(Number.NaN, 0, 10, 10)).toBeNull();
    expect(parseRoundRectRadii(0, 0, Number.POSITIVE_INFINITY, 10)).toBeNull();
    expect(parseRoundRectRadii(0, 0, 10, 10, Number.NaN)).toBeNull();
    // The first non-finite radius aborts before the later negative one throws.
    expect(parseRoundRectRadii(0, 0, 10, 10, [Number.NaN, -1])).toBeNull();
    // WebIDL conversion still runs first, so a BigInt radius throws.
    expect(() => parseRoundRectRadii(Number.NaN, 0, 10, 10, 0n)).toThrow(TypeError);
  });
});

// ---- ImageData ------------------------------------------------------------

const Float16Ctor: (new (length: number) => Float16PixelsLike) | undefined = (() => {
  const ctor: unknown = Reflect.get(globalThis, "Float16Array");
  return typeof ctor === "function"
    ? (ctor as new (length: number) => Float16PixelsLike)
    : undefined;
})();

function makeFloat16(length: number): Float16PixelsLike {
  return Float16Ctor ? new Float16Ctor(length) : new Float32Array(length);
}

const imageDataHost: ImageDataCtorHost = {
  isFloat16Array: (value): value is Float16PixelsLike =>
    Float16Ctor !== undefined && value instanceof Float16Ctor,
  allocateFloat16: makeFloat16,
  maxPixels: 4096 * 4096,
  domExc: (message, name) => Object.assign(new Error(message), { name }),
};

function resolveImageData(args: unknown[]): ReturnType<typeof resolveImageDataCtorArgs> {
  return resolveImageDataCtorArgs(args, imageDataHost);
}

function resolveImageDataError(args: unknown[]): string {
  return errorNameOf(() => resolveImageData(args));
}

describe("resolveImageDataCtorArgs", () => {
  it("reports a bad array length as InvalidStateError", () => {
    expect(resolveImageDataError([new Uint8ClampedArray(0), 1])).toBe("InvalidStateError");
    expect(resolveImageDataError([new Uint8ClampedArray(3), 1])).toBe("InvalidStateError");
  });

  it("converts dimensions with plain ToUint32", () => {
    expect(resolveImageDataError(["width", "height"])).toBe("IndexSizeError");
    expect(resolveImageDataError([1 << 31, 1 << 31])).toBe("IndexSizeError");
    expect(resolveImageDataError([new Uint8Array(100), 25])).toBe("IndexSizeError");
    expect(resolveImageDataError([new Uint8ClampedArray(16), "biggish"])).toBe("IndexSizeError");
    expect(resolveImageDataError([new Uint8ClampedArray(16), 1 << 31])).toBe("IndexSizeError");
  });

  it("rejects a non-dictionary third argument", () => {
    expect(resolveImageDataError([new Uint8Array(8), 1, 2])).toBe("TypeError");
    expect(resolveImageDataError([globalThis, 4, 4])).toBe("TypeError");
    expect(resolveImageDataError([null, 4, 4])).toBe("TypeError");
  });

  it("checks the pixel format against the array type", () => {
    expect(
      resolveImageDataError([new Uint8ClampedArray(16), 2, 2, { pixelFormat: "rgba-float16" }]),
    ).toBe("InvalidStateError");
    if (Float16Ctor) {
      const data = new Float16Ctor(200);
      expect(resolveImageDataError([data, 10, 5])).toBe("InvalidStateError");
      const resolved = resolveImageData([data, 10, 5, { pixelFormat: "rgba-float16" }]);
      expect(resolved.pixelFormat).toBe("rgba-float16");
      expect(resolved.width).toBe(10);
      expect(resolved.height).toBe(5);
      expect(resolved.data).toBe(data);
    }
  });

  it("rejects shared and detached buffers", () => {
    expect(resolveImageDataError([new Uint8ClampedArray(new SharedArrayBuffer(32)), 2])).toBe(
      "TypeError",
    );
    const buffer = new ArrayBuffer(16);
    const view = new Uint8ClampedArray(buffer);
    structuredClone(buffer, { transfer: [buffer] });
    expect(resolveImageDataError([view, 2])).toBe("InvalidStateError");
  });

  it("allocates pixels for the numeric overload", () => {
    const bytes = resolveImageData([2, 3]);
    expect(bytes.width).toBe(2);
    expect(bytes.height).toBe(3);
    expect(bytes.pixelFormat).toBe("rgba-unorm8");
    expect(bytes.data).toBeInstanceOf(Uint8ClampedArray);
    expect(bytes.data.length).toBe(24);
    const floats = resolveImageData([
      2,
      3,
      { pixelFormat: "rgba-float16", colorSpace: "display-p3" },
    ]);
    expect(floats.pixelFormat).toBe("rgba-float16");
    expect(floats.colorSpace).toBe("display-p3");
    expect(floats.data.length).toBe(24);
  });
});

// ---- putImageData ---------------------------------------------------------

describe("normalizePutImageDataDirtyRect", () => {
  it("returns the whole image without dirty arguments", () => {
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0)).toEqual({
      srcX: 0,
      srcY: 0,
      srcW: 10,
      srcH: 10,
      dstX: 0,
      dstY: 0,
    });
    expect(normalizePutImageDataDirtyRect(10, 10, 3, 4)).toEqual({
      srcX: 0,
      srcY: 0,
      srcW: 10,
      srcH: 10,
      dstX: 3,
      dstY: 4,
    });
  });

  it("maps and clamps a partial dirty rectangle", () => {
    expect(normalizePutImageDataDirtyRect(10, 10, 5, 5, 2, 3, 4, 4)).toEqual({
      srcX: 2,
      srcY: 3,
      srcW: 4,
      srcH: 4,
      dstX: 7,
      dstY: 8,
    });
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0, 6, 2, -4, 3)).toEqual({
      srcX: 2,
      srcY: 2,
      srcW: 4,
      srcH: 3,
      dstX: 2,
      dstY: 2,
    });
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0, 2, 6, 3, -4)).toEqual({
      srcX: 2,
      srcY: 2,
      srcW: 3,
      srcH: 4,
      dstX: 2,
      dstY: 2,
    });
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0, -2, -2, 5, 5)).toEqual({
      srcX: 0,
      srcY: 0,
      srcW: 3,
      srcH: 3,
      dstX: 0,
      dstY: 0,
    });
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0, 8, 8, 5, 5)).toEqual({
      srcX: 8,
      srcY: 8,
      srcW: 2,
      srcH: 2,
      dstX: 8,
      dstY: 8,
    });
  });

  it("returns null when nothing would be written", () => {
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0, 20, 20, 5, 5)).toBeNull();
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0, 0, 0, 0, 5)).toBeNull();
    expect(normalizePutImageDataDirtyRect(10, 10, 0, 0, 0, 0, 5, 0)).toBeNull();
  });

  it("rejects incomplete or non-finite dirty arguments", () => {
    expect(() => normalizePutImageDataDirtyRect(10, 10, 0, 0, 1)).toThrow(TypeError);
    expect(() => normalizePutImageDataDirtyRect(10, 10, 0, 0, 1, 1)).toThrow(TypeError);
    expect(() => normalizePutImageDataDirtyRect(10, 10, 0, 0, 1, 1, 1)).toThrow(TypeError);
    expect(() => normalizePutImageDataDirtyRect(10, 10, Number.NaN, 0)).toThrow(TypeError);
    expect(() => normalizePutImageDataDirtyRect(10, 10, 0, Number.POSITIVE_INFINITY)).toThrow(
      TypeError,
    );
    expect(() => normalizePutImageDataDirtyRect(10, 10, 0n, 0)).toThrow(TypeError);
    expect(() => normalizePutImageDataDirtyRect(10, 10, 0, 0, 0, 0, 0n, 0)).toThrow(TypeError);
  });
});

// ---- drawImage ------------------------------------------------------------

describe("validateDrawImageArgs", () => {
  it("accepts the 2, 4 and 8 argument overloads", () => {
    expect(validateDrawImageArgs([1, 2])).toEqual([1, 2]);
    expect(validateDrawImageArgs([1, 2, 3, 4])).toEqual([1, 2, 3, 4]);
    expect(validateDrawImageArgs([1, 2, 3, 4, 5, 6, 7, 8])).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
    // Arguments past the widest overload are ignored, as WebIDL does.
    expect(validateDrawImageArgs([1, 2, 3, 4, 5, 6, 7, 8, 9])).toEqual([1, 2, 3, 4, 5, 6, 7, 8]);
  });

  it("throws TypeError for argument counts no overload matches", () => {
    for (const count of [0, 1, 3, 5, 6, 7]) {
      const args = new Array<number>(count).fill(1);
      expect(() => validateDrawImageArgs(args), `count ${count}`).toThrow(TypeError);
    }
    expect(() => validateDrawImageArgs([1, 0n])).toThrow(TypeError);
  });

  it("returns null for non-finite coordinates and zero sizes", () => {
    expect(validateDrawImageArgs([Number.NaN, 2])).toBeNull();
    expect(validateDrawImageArgs([1, 2, Number.POSITIVE_INFINITY, 4])).toBeNull();
    expect(validateDrawImageArgs([1, 2, 0, 4])).toBeNull();
    expect(validateDrawImageArgs([1, 2, 3, 0])).toBeNull();
    expect(validateDrawImageArgs([1, 2, 0, 4, 5, 6, 7, 8])).toBeNull();
    expect(validateDrawImageArgs([1, 2, 3, 4, 5, 6, 0, 8])).toBeNull();
  });
});

describe("clipDrawImageRects", () => {
  it("keeps a source rectangle inside the image", () => {
    expect(clipDrawImageRects(100, 100, 0, 0, 100, 100, 0, 0, 50, 50)).toEqual({
      sx: 0,
      sy: 0,
      sw: 100,
      sh: 100,
      dx: 0,
      dy: 0,
      dw: 50,
      dh: 50,
    });
  });

  it("clips the source and shrinks the destination proportionally", () => {
    expect(clipDrawImageRects(100, 100, 80, 0, 40, 40, 0, 0, 40, 40)).toEqual({
      sx: 80,
      sy: 0,
      sw: 20,
      sh: 40,
      dx: 0,
      dy: 0,
      dw: 20,
      dh: 40,
    });
    expect(clipDrawImageRects(100, 100, 80, 0, 40, 40, 0, 0, 20, 20)).toEqual({
      sx: 80,
      sy: 0,
      sw: 20,
      sh: 40,
      dx: 0,
      dy: 0,
      dw: 10,
      dh: 20,
    });
  });

  it("flips negative source and destination sizes", () => {
    expect(clipDrawImageRects(100, 100, 100, 0, -40, 40, 0, 0, 40, 40)).toEqual({
      sx: 60,
      sy: 0,
      sw: 40,
      sh: 40,
      dx: 0,
      dy: 0,
      dw: 40,
      dh: 40,
    });
    expect(clipDrawImageRects(100, 100, 0, 0, 40, 40, 40, 0, -40, 40)).toEqual({
      sx: 0,
      sy: 0,
      sw: 40,
      sh: 40,
      dx: 0,
      dy: 0,
      dw: 40,
      dh: 40,
    });
  });

  it("returns null for empty or invalid rectangles", () => {
    expect(clipDrawImageRects(100, 100, 200, 0, 40, 40, 0, 0, 40, 40)).toBeNull();
    expect(clipDrawImageRects(100, 100, 0, 0, 0, 40, 0, 0, 40, 40)).toBeNull();
    expect(clipDrawImageRects(100, 100, Number.NaN, 0, 40, 40, 0, 0, 40, 40)).toBeNull();
  });
});

// ---- path hit-testing -----------------------------------------------------

function op(name: string, a?: number[]): PathOpLike {
  return a === undefined ? { o: name } : { o: name, a };
}

function strokeStyle(overrides: Partial<StrokeStyleLike> = {}): StrokeStyleLike {
  return {
    lineWidth: 1,
    lineCap: "butt",
    lineJoin: "miter",
    miterLimit: 10,
    lineDash: [],
    lineDashOffset: 0,
    ...overrides,
  };
}

describe("isPointInPathOps", () => {
  it("hit-tests a rectangle including its edges", () => {
    const rect = [op("rect", [0, 0, 20, 20])];
    expect(isPointInPathOps(rect, 10, 10, "nonzero")).toBe(true);
    expect(isPointInPathOps(rect, 0, 0, "nonzero")).toBe(true);
    expect(isPointInPathOps(rect, 20, 20, "nonzero")).toBe(true);
    expect(isPointInPathOps(rect, 10, 0, "nonzero")).toBe(true);
    expect(isPointInPathOps(rect, 30, 30, "nonzero")).toBe(false);
    expect(isPointInPathOps(rect, -1, 10, "nonzero")).toBe(false);
  });

  it("implicitly closes an open triangle", () => {
    const triangle = [op("moveTo", [0, 0]), op("lineTo", [20, 0]), op("lineTo", [0, 20])];
    expect(isPointInPathOps(triangle, 5, 5, "nonzero")).toBe(true);
    expect(isPointInPathOps(triangle, 15, 15, "nonzero")).toBe(false);
  });

  it("distinguishes nonzero from evenodd winding", () => {
    const nested = [op("rect", [0, 0, 30, 30]), op("rect", [5, 5, 20, 20])];
    expect(isPointInPathOps(nested, 15, 15, "nonzero")).toBe(true);
    expect(isPointInPathOps(nested, 15, 15, "evenodd")).toBe(false);
    // Both rules agree outside the inner rectangle.
    expect(isPointInPathOps(nested, 2, 2, "nonzero")).toBe(true);
    expect(isPointInPathOps(nested, 2, 2, "evenodd")).toBe(true);
  });

  it("hit-tests arcs and ellipses", () => {
    const circle = [op("arc", [50, 50, 25, 0, Math.PI * 2, 0])];
    expect(isPointInPathOps(circle, 50, 50, "nonzero")).toBe(true);
    expect(isPointInPathOps(circle, 25, 50, "nonzero")).toBe(true);
    expect(isPointInPathOps(circle, 50, 25, "nonzero")).toBe(true);
    expect(isPointInPathOps(circle, 75, 50, "nonzero")).toBe(true);
    expect(isPointInPathOps(circle, 50, 75, "nonzero")).toBe(true);
    expect(isPointInPathOps(circle, 50, 76, "nonzero")).toBe(false);

    const ellipse = [op("ellipse", [50, 50, 30, 20, 0, 0, Math.PI * 2, 0])];
    expect(isPointInPathOps(ellipse, 50, 50, "nonzero")).toBe(true);
    expect(isPointInPathOps(ellipse, 80, 50, "nonzero")).toBe(true);
    expect(isPointInPathOps(ellipse, 50, 70, "nonzero")).toBe(true);
    expect(isPointInPathOps(ellipse, 81, 50, "nonzero")).toBe(false);
    expect(isPointInPathOps(ellipse, 50, 71, "nonzero")).toBe(false);
  });

  it("hit-tests Bezier curves", () => {
    const cubic = [
      op("moveTo", [0, 25]),
      op("bezier", [0, 0, 100, 0, 100, 25]),
      op("bezier", [100, 50, 0, 50, 0, 25]),
    ];
    expect(isPointInPathOps(cubic, 50, 25, "nonzero")).toBe(true);
    expect(isPointInPathOps(cubic, 50, 10, "nonzero")).toBe(true);
    expect(isPointInPathOps(cubic, 50, 5, "nonzero")).toBe(false);
    expect(isPointInPathOps(cubic, 50, 50, "nonzero")).toBe(false);

    const quadratic = [
      op("moveTo", [0, 25]),
      op("quad", [50, 0, 100, 25]),
      op("quad", [50, 50, 0, 25]),
    ];
    expect(isPointInPathOps(quadratic, 50, 25, "nonzero")).toBe(true);
    expect(isPointInPathOps(quadratic, 50, 20, "nonzero")).toBe(true);
    expect(isPointInPathOps(quadratic, 50, 5, "nonzero")).toBe(false);
  });

  it("hit-tests rounded rectangles at the corners", () => {
    const rounded = [op("roundRect", [0, 0, 20, 20, 5, 5, 5, 5, 5, 5, 5, 5])];
    expect(isPointInPathOps(rounded, 10, 10, "nonzero")).toBe(true);
    expect(isPointInPathOps(rounded, 10, 0, "nonzero")).toBe(true);
    expect(isPointInPathOps(rounded, 5, 5, "nonzero")).toBe(true);
    expect(isPointInPathOps(rounded, 0.5, 0.5, "nonzero")).toBe(false);
    expect(isPointInPathOps(rounded, 19.5, 0.5, "nonzero")).toBe(false);
  });

  it("parses SVG path data", () => {
    const svg = [{ o: "svgPath", s: "M0 0 L20 0 L20 20 Z" }];
    expect(isPointInPathOps(svg, 15, 5, "nonzero")).toBe(true);
    expect(isPointInPathOps(svg, 5, 15, "nonzero")).toBe(false);
    const relative = [{ o: "svgPath", s: "m0 0 l20 0 l0 20 z" }];
    expect(isPointInPathOps(relative, 15, 5, "nonzero")).toBe(true);
    const curved = [{ o: "svgPath", s: "M0 0 C0 40 40 40 40 0 Z" }];
    expect(isPointInPathOps(curved, 20, 10, "nonzero")).toBe(true);
    expect(isPointInPathOps(curved, 20, -10, "nonzero")).toBe(false);
    // A sweep-flag of 1 draws the half-disc above the closing line.
    const svgArc = [{ o: "svgPath", s: "M0 0 A10 10 0 0 1 20 0 Z" }];
    expect(isPointInPathOps(svgArc, 10, -5, "nonzero")).toBe(true);
    expect(isPointInPathOps(svgArc, 10, 5, "nonzero")).toBe(false);
  });

  it("returns false for non-finite points, singular CTMs and empty paths", () => {
    const rect = [op("rect", [0, 0, 20, 20])];
    expect(isPointInPathOps(rect, Number.NaN, 5, "nonzero")).toBe(false);
    expect(isPointInPathOps(rect, 5, Number.POSITIVE_INFINITY, "nonzero")).toBe(false);
    expect(isPointInPathOps(rect, 5, 5, "nonzero", [0, 0, 0, 0, 0, 0])).toBe(false);
    expect(isPointInPathOps([], 0, 0, "nonzero")).toBe(false);
  });

  it("maps the test point through the inverse CTM", () => {
    const rect = [op("rect", [0, 0, 10, 10])];
    expect(isPointInPathOps(rect, 15, 15, "nonzero")).toBe(false);
    expect(isPointInPathOps(rect, 15, 15, "nonzero", [2, 0, 0, 2, 0, 0])).toBe(true);
    expect(isPointInPathOps(rect, 15, 15, "nonzero", [1, 0, 0, 1, 10, 10])).toBe(true);
  });
});

describe("flattenPathOps", () => {
  it("applies Path2D.addPath transforms inside save/restore", () => {
    const subpaths = flattenPathOps([
      op("moveTo", [0, 0]),
      op("lineTo", [1, 0]),
      op("save"),
      op("transform", [2, 0, 0, 2, 0, 0]),
      op("moveTo", [0, 0]),
      op("lineTo", [1, 0]),
      op("restore"),
      op("moveTo", [0, 0]),
      op("lineTo", [0, 1]),
    ]);
    expect(subpaths).toHaveLength(3);
    expect(subpaths[0].points).toEqual([0, 0, 1, 0]);
    expect(subpaths[1].points).toEqual([0, 0, 2, 0]);
    expect(subpaths[2].points).toEqual([0, 0, 0, 1]);
  });

  it("closes subpaths and bounds the point count", () => {
    const closed = flattenPathOps([op("moveTo", [0, 0]), op("lineTo", [10, 0]), op("closePath")]);
    expect(closed[0].closed).toBe(true);
    expect(closed[0].points).toEqual([0, 0, 10, 0, 0, 0]);

    const many: PathOpLike[] = [op("moveTo", [0, 0])];
    for (let i = 0; i < 70000; i++) many.push(op("lineTo", [i, i]));
    const bounded = flattenPathOps(many);
    const total = bounded.reduce((sum, subpath) => sum + subpath.points.length / 2, 0);
    expect(total).toBeLessThanOrEqual(65536);
  });
  it("rejects out-of-range [EnforceRange] long values in normalizePutImageDataDirtyRect", () => {
    expect(() => normalizePutImageDataDirtyRect(4, 4, 2 ** 31, 0)).toThrow(TypeError);
    expect(() => normalizePutImageDataDirtyRect(4, 4, 0, 0, 0, 0, 2 ** 32 + 4, 4)).toThrow(
      TypeError,
    );
  });
});

describe("isPointInStrokeOps", () => {
  it("tests the stroke body and butt caps", () => {
    const line = [op("moveTo", [0, 10]), op("lineTo", [100, 10])];
    const style = strokeStyle({ lineWidth: 4 });
    expect(isPointInStrokeOps(line, 50, 11, style)).toBe(true);
    expect(isPointInStrokeOps(line, 50, 12.1, style)).toBe(false);
    expect(isPointInStrokeOps(line, 0, 10, style)).toBe(true);
    expect(isPointInStrokeOps(line, -1, 10, style)).toBe(false);
  });

  it("extends round and square caps", () => {
    const line = [op("moveTo", [0, 10]), op("lineTo", [100, 10])];
    const round = strokeStyle({ lineWidth: 4, lineCap: "round" });
    expect(isPointInStrokeOps(line, -1, 10, round)).toBe(true);
    expect(isPointInStrokeOps(line, -3, 10, round)).toBe(false);

    const square = strokeStyle({ lineWidth: 4, lineCap: "square" });
    expect(isPointInStrokeOps(line, -1, 10, square)).toBe(true);
    expect(isPointInStrokeOps(line, -2.1, 10, square)).toBe(false);
    expect(isPointInStrokeOps(line, -1, 12.1, square)).toBe(false);
  });

  it("fills miter, bevel and round joins", () => {
    const corner = [op("moveTo", [0, 0]), op("lineTo", [50, 0]), op("lineTo", [50, 50])];
    const miter = strokeStyle({ lineWidth: 4 });
    expect(isPointInStrokeOps(corner, 51.8, -0.5, miter)).toBe(true);

    const bevel = strokeStyle({ lineWidth: 4, lineJoin: "bevel" });
    expect(isPointInStrokeOps(corner, 51.8, -0.5, bevel)).toBe(false);

    const round = strokeStyle({ lineWidth: 4, lineJoin: "round" });
    expect(isPointInStrokeOps(corner, 50.5, -1.8, round)).toBe(true);
    expect(isPointInStrokeOps(corner, 50.5, -1.8, bevel)).toBe(false);
  });

  it("falls back to a bevel when the miter limit is exceeded", () => {
    const sharp = [op("moveTo", [0, 0]), op("lineTo", [100, 0]), op("lineTo", [0, 1])];
    const limited = strokeStyle({ lineWidth: 4, miterLimit: 10 });
    const unlimited = strokeStyle({ lineWidth: 4, miterLimit: 1000 });
    expect(isPointInStrokeOps(sharp, 150, 0, limited)).toBe(false);
    expect(isPointInStrokeOps(sharp, 150, 0, unlimited)).toBe(true);
  });

  it("dashes in user space under a scaled CTM", () => {
    const ellipse = [op("ellipse", [0, 0, 5, 5, 0, 0, Math.PI * 2, 0])];
    const style = strokeStyle({
      lineWidth: 1,
      lineDash: [10, 21.4159],
      lineDashOffset: 0,
    });
    const ctm = [20, 0, 0, 20, 0, 0];
    // The dash starts at angle 0 and covers the first 10 user units.
    expect(isPointInStrokeOps(ellipse, 100, 0, style, ctm)).toBe(true);
    expect(isPointInStrokeOps(ellipse, 0, 100, style, ctm)).toBe(true);
    expect(isPointInStrokeOps(ellipse, -100, 0, style, ctm)).toBe(false);
    expect(isPointInStrokeOps(ellipse, 0, -100, style, ctm)).toBe(false);
  });

  it("ignores zero line widths and empty or all-zero dashes", () => {
    const line = [op("moveTo", [0, 0]), op("lineTo", [10, 0])];
    expect(isPointInStrokeOps(line, 5, 0, strokeStyle({ lineWidth: 0 }))).toBe(false);
    expect(isPointInStrokeOps(line, 5, 0, strokeStyle({ lineDash: [0, 0] }))).toBe(true);
    expect(isPointInStrokeOps(line, 5, 0, strokeStyle({ lineDash: [5, 5] }))).toBe(true);
    expect(isPointInStrokeOps(line, 7.5, 0, strokeStyle({ lineDash: [5, 5] }))).toBe(false);
  });

  it("returns false for empty paths, non-finite points and singular CTMs", () => {
    const style = strokeStyle();
    expect(isPointInStrokeOps([], 0, 0, style)).toBe(false);
    const line = [op("moveTo", [0, 0]), op("lineTo", [10, 0])];
    expect(isPointInStrokeOps(line, Number.NaN, 0, style)).toBe(false);
    expect(isPointInStrokeOps(line, 5, 0, style, [0, 0, 0, 0, 0, 0])).toBe(false);
  });
});

// ---- isPointInPath / isPointInStroke argument parsing ----------------------

class FakePath2D {}

function isFakePath(value: unknown): value is object {
  return value instanceof FakePath2D;
}

describe("parseIsPointInPathArgs", () => {
  it("resolves both overloads", () => {
    expect(parseIsPointInPathArgs([5, 6], isFakePath)).toEqual({
      path: null,
      x: 5,
      y: 6,
      rule: "nonzero",
    });
    expect(parseIsPointInPathArgs([5, 6, "evenodd"], isFakePath)).toEqual({
      path: null,
      x: 5,
      y: 6,
      rule: "evenodd",
    });
    const path = new FakePath2D();
    expect(parseIsPointInPathArgs([path, 5, 6], isFakePath)).toEqual({
      path,
      x: 5,
      y: 6,
      rule: "nonzero",
    });
    expect(parseIsPointInPathArgs([path, 5, 6, "evenodd"], isFakePath)).toEqual({
      path,
      x: 5,
      y: 6,
      rule: "evenodd",
    });
  });

  it("returns null for a non-finite point", () => {
    expect(parseIsPointInPathArgs([Number.NaN, 6], isFakePath)).toBeNull();
    expect(parseIsPointInPathArgs([5, Number.POSITIVE_INFINITY], isFakePath)).toBeNull();
    expect(parseIsPointInPathArgs([new FakePath2D(), Number.NaN, 6], isFakePath)).toBeNull();
    // A Path2D without coordinates converts to NaN and hit-tests nothing.
    expect(parseIsPointInPathArgs([new FakePath2D(), 5], isFakePath)).toBeNull();
  });

  it("throws TypeError for arity and fill-rule violations", () => {
    expect(() => parseIsPointInPathArgs([], isFakePath)).toThrow(TypeError);
    expect(() => parseIsPointInPathArgs([5], isFakePath)).toThrow(TypeError);
    expect(() => parseIsPointInPathArgs([5, 6, "bogus"], isFakePath)).toThrow(TypeError);
    expect(() => parseIsPointInPathArgs([5, 6, "evenodd", "nonzero"], isFakePath)).toThrow(
      TypeError,
    );
    expect(() =>
      parseIsPointInPathArgs([new FakePath2D(), 5, 6, "evenodd", "nonzero"], isFakePath),
    ).toThrow(TypeError);
    expect(() => parseIsPointInPathArgs([5n, 6], isFakePath)).toThrow(TypeError);
  });
});

describe("parseIsPointInStrokeArgs", () => {
  it("resolves both overloads", () => {
    expect(parseIsPointInStrokeArgs([5, 6], isFakePath)).toEqual({ path: null, x: 5, y: 6 });
    const path = new FakePath2D();
    expect(parseIsPointInStrokeArgs([path, 5, 6], isFakePath)).toEqual({ path, x: 5, y: 6 });
  });

  it("returns null for a non-finite point and throws on bad arity", () => {
    expect(parseIsPointInStrokeArgs([Number.NaN, 6], isFakePath)).toBeNull();
    expect(() => parseIsPointInStrokeArgs([], isFakePath)).toThrow(TypeError);
    expect(() => parseIsPointInStrokeArgs([5], isFakePath)).toThrow(TypeError);
    expect(() => parseIsPointInStrokeArgs([5, 6, 7], isFakePath)).toThrow(TypeError);
    expect(() => parseIsPointInStrokeArgs([new FakePath2D(), 5, 6, 7], isFakePath)).toThrow(
      TypeError,
    );
  });
});

// ---- OffscreenCanvas ------------------------------------------------------

function offscreen2D(canvas: OffscreenCanvas): OffscreenCanvasRenderingContext2D {
  const context = canvas.getContext("2d");
  if (!(context instanceof OffscreenCanvasRenderingContext2D)) {
    throw new Error("expected a 2D context");
  }
  return context;
}

describe("OffscreenCanvas context attributes", () => {
  it("honours the getContext options", () => {
    const canvas = new OffscreenCanvas(10, 10);
    const context = canvas.getContext("2d", {
      alpha: false,
      colorSpace: "display-p3",
      willReadFrequently: true,
    });
    if (!(context instanceof OffscreenCanvasRenderingContext2D)) {
      throw new Error("expected a 2D context");
    }
    expect(context.getContextAttributes()).toEqual({
      alpha: false,
      colorSpace: "display-p3",
      colorType: "unorm8",
      desynchronized: false,
      willReadFrequently: true,
    });
  });

  it("keeps the defaults without options", () => {
    const context = offscreen2D(new OffscreenCanvas(4, 4));
    expect(context.getContextAttributes()).toEqual({
      alpha: true,
      colorSpace: "srgb",
      colorType: "unorm8",
      desynchronized: false,
      willReadFrequently: false,
    });
  });
});

describe("OffscreenCanvas transferToImageBitmap", () => {
  it("clears the surface without disturbing the transform or clip", () => {
    const sizes: Array<[number, number, number]> = [];
    setOffscreenImageBitmapFactory((width, height, data) => {
      sizes.push([width, height, data.length]);
      return { width, height, close() {} } as Idl.ImageBitmap;
    });
    const canvas = new OffscreenCanvas(4, 3);
    const context = offscreen2D(canvas);
    context.setTransform(2, 0, 0, 2, 10, 20);
    context.beginPath();
    context.rect(0, 0, 1, 1);
    context.clip();

    canvas.transferToImageBitmap();
    expect(sizes).toEqual([[4, 3, 48]]);
    // The clear is a direct pixel write, not a transformed clearRect.
    expect(canvasCalls.puts).toHaveLength(1);
    expect(canvasCalls.puts[0]).toMatchObject({ dx: 0, dy: 0, w: 4, h: 3 });
    expect(Array.from(canvasCalls.puts[0].bytes)).toEqual(new Array<number>(48).fill(0));
    expect(canvasCalls.batches.some((json) => json.includes("clearRect"))).toBe(false);

    const transform = context.getTransform();
    expect([transform.a, transform.b, transform.c, transform.d, transform.e, transform.f]).toEqual([
      2, 0, 0, 2, 10, 20,
    ]);
  });

  it("widens float16 pixels to bytes", () => {
    canvasCalls.readback = new Uint8Array([255, 0, 0, 255]);
    setOffscreenImageBitmapFactory((width, height, data) => {
      expect(width).toBe(1);
      expect(height).toBe(1);
      expect(Array.from(data)).toEqual([255, 0, 0, 255]);
      return { width, height, close() {} } as Idl.ImageBitmap;
    });
    const canvas = new OffscreenCanvas(1, 1);
    const context = canvas.getContext("2d", { colorType: "float16" });
    if (!(context instanceof OffscreenCanvasRenderingContext2D)) {
      throw new Error("expected a 2D context");
    }
    canvas.transferToImageBitmap();
  });
});

describe("OffscreenCanvas convertToBlob", () => {
  it("validates ImageEncodeOptions members", async () => {
    const canvas = new OffscreenCanvas(4, 4);
    await expect(canvas.convertToBlob({ quality: 0n })).rejects.toThrow(TypeError);
    await expect(canvas.convertToBlob({ type: Symbol("png") })).rejects.toThrow(TypeError);
  });

  it("encodes a context-less canvas at its own size", async () => {
    const canvas = new OffscreenCanvas(16, 12);
    const blob = await canvas.convertToBlob();
    expect(blob.type).toBe("image/png");
    const bytes = new Uint8Array(await blob.arrayBuffer());
    expect(Array.from(bytes.slice(0, 8))).toEqual([137, 80, 78, 71, 13, 10, 26, 10]);
    expect(String.fromCharCode(...bytes.slice(12, 16))).toBe("IHDR");
    const view = new DataView(bytes.buffer);
    expect(view.getUint32(16)).toBe(16);
    expect(view.getUint32(20)).toBe(12);
    expect(view.getUint32(24) >>> 24).toBe(8); // bit depth
    // The IDAT payload is a real zlib stream of transparent scanlines.
    const idatLength = view.getUint32(33);
    expect(String.fromCharCode(...bytes.slice(37, 41))).toBe("IDAT");
    const idat = bytes.slice(41, 41 + idatLength);
    const inflated = await new Response(
      new Blob([idat]).stream().pipeThrough(new DecompressionStream("deflate")),
    ).arrayBuffer();
    expect(inflated.byteLength).toBe(12 * (16 * 4 + 1));
    expect(new Uint8Array(inflated).every((byte) => byte === 0)).toBe(true);
  });
});

describe("OffscreenCanvas resize", () => {
  it("discards bitmaprenderer pixels", () => {
    const sizes: Array<[number, number, number[]]> = [];
    setOffscreenImageBitmapFactory((width, height, data) => {
      sizes.push([width, height, Array.from(data)]);
      return { width, height, close() {} } as Idl.ImageBitmap;
    });
    const canvas = new OffscreenCanvas(4, 4);
    const context = canvas.getContext("bitmaprenderer");
    if (!(context instanceof ImageBitmapRenderingContext)) {
      throw new Error("expected a bitmaprenderer context");
    }
    context.transferFromImageBitmap({
      width: 2,
      height: 2,
      data: new Uint8ClampedArray(16).fill(200),
      close() {},
    });
    canvas.width = 6;
    canvas.transferToImageBitmap();
    expect(sizes).toHaveLength(1);
    expect(sizes[0][0]).toBe(6);
    expect(sizes[0][1]).toBe(4);
    expect(sizes[0][2].every((byte) => byte === 0)).toBe(true);
  });
});
