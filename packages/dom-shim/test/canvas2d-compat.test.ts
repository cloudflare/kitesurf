// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Canvas spacing helpers, bitmap export, and origin-clean taint checks.
import { beforeEach, describe, expect, it, vi } from "vitest";
import { makeCanvas2DContext, parseFontSizePx } from "../src/canvas2d.js";
import { resolveSpacingPx, segmentGraphemeClusters } from "../src/canvas2d-text.js";
import { HTMLCanvasElement } from "../src/element/canvas.js";
import { OffscreenCanvas } from "../src/offscreen-canvas.js";
import { canvas2dCache } from "../src/registries.js";

const shim = vi.hoisted(() => ({ clean: true, encoded: null as Uint8Array | null }));

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: {
    canvasIsOriginClean: () => shim.clean,
    canvasEncodePng: () => shim.encoded,
    clearCanvasPixels: () => undefined,
    canvasGetImageData: (_id: number, _x: number, _y: number, w: number, h: number) =>
      new Uint8Array(w * h * 4),
    canvasPutImageData: () => 1,
    canvasApplyOps: () => 1,
    canvasFlush: () => 0,
    canvasSerializeColor: (text: string) => text,
    canvasSourceInfo: () => ({ kind: "canvas", src: "" }),
    nodeInfo: () => ({ localName: "canvas", attributes: [] }),
    parentId: () => -1,
    childIds: () => [],
    querySelector: () => -1,
    imageNaturalSize: () => null,
  },
}));

beforeEach(() => {
  shim.clean = true;
  shim.encoded = null;
  canvas2dCache.clear();
});

function fakeCanvas(width = 10, height = 10): HTMLCanvasElement {
  const canvas = Object.create(HTMLCanvasElement.prototype) as HTMLCanvasElement;
  Object.defineProperty(canvas, "_id", { value: 1 });
  Object.defineProperty(canvas, "width", { value: width, writable: true });
  Object.defineProperty(canvas, "height", { value: height, writable: true });
  canvas2dCache.set(1, { deref: () => canvas });
  return canvas;
}

function tick(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 5));
}

function captureError(run: () => void): unknown {
  try {
    run();
  } catch (error) {
    return error;
  }
  return undefined;
}

describe("spacing helpers", () => {
  it("resolves absolute and font-relative lengths", () => {
    expect(resolveSpacingPx("3px", 10)).toBe(3);
    expect(resolveSpacingPx("-1px", 10)).toBe(-1);
    expect(resolveSpacingPx("1PT", 10)).toBeCloseTo(96 / 72);
    expect(resolveSpacingPx("2.54cm", 10)).toBeCloseTo(96);
    expect(resolveSpacingPx("1em", 20)).toBe(20);
    expect(resolveSpacingPx("1rem", 20, 32)).toBe(32);
    expect(resolveSpacingPx("1ex", 20)).toBe(10);
    for (const value of ["normal", "10%", "2vw", "", "garbage"]) {
      expect(resolveSpacingPx(value, 10)).toBe(0);
    }
  });

  it("parses font sizes and grapheme clusters", () => {
    expect(parseFontSizePx("italic small-caps bold 20.5px/1.2 serif")).toBe(20.5);
    expect(parseFontSizePx("12pt serif")).toBeCloseTo(16);
    expect(parseFontSizePx("medium serif")).toBe(16);
    for (const value of ["not-a-font", "", '10px "unterminated']) {
      expect(parseFontSizePx(value)).toBe(10);
    }
    expect(segmentGraphemeClusters("a👍b")).toEqual(["a", "👍", "b"]);
    expect(segmentGraphemeClusters("")).toEqual([]);
  });
});
describe("canvas export", () => {
  it("serializes PNG data, with data:, for an empty canvas", () => {
    shim.encoded = new Uint8Array([1, 2, 3]);
    expect(fakeCanvas().toDataURL()).toBe("data:image/png;base64,AQID");
    expect(fakeCanvas().toDataURL("image/jpeg", 0.5)).toBe("data:image/png;base64,AQID");
    expect(fakeCanvas(0, 10).toDataURL()).toBe("data:,");
    expect(() => Reflect.apply(fakeCanvas().toDataURL, fakeCanvas(), [Symbol("type")])).toThrow(
      TypeError,
    );
  });

  it("validates and delivers toBlob asynchronously", async () => {
    const canvas = fakeCanvas();
    expect(() => Reflect.apply(canvas.toBlob, canvas, [])).toThrow(TypeError);
    shim.encoded = new Uint8Array([1, 2, 3]);
    let received: unknown;
    canvas.toBlob(
      (blob) => {
        received = blob;
      },
      "image/jpeg",
      0.5,
    );
    expect(received).toBeUndefined();
    await tick();
    expect(received).toMatchObject({ type: "image/png" });
    let emptyBlob: unknown;
    fakeCanvas(0, 0).toBlob((blob) => {
      emptyBlob = blob;
    });
    await tick();
    expect(emptyBlob).toBeNull();
  });
});

describe("origin-clean tainting", () => {
  it("throws SecurityError for tainted export, getImageData and patterns", () => {
    shim.clean = false;
    const canvas = fakeCanvas();
    expect(captureError(() => canvas.toDataURL())).toMatchObject({ name: "SecurityError" });
    expect(captureError(() => canvas.toBlob(() => {}))).toMatchObject({ name: "SecurityError" });

    const source = { _id: 2, width: 8, height: 8, isConnected: true };
    canvas2dCache.set(2, { deref: () => source });
    const ctx = makeCanvas2DContext(source);
    expect(captureError(() => ctx.getImageData(0, 0, 2, 2))).toMatchObject({
      name: "SecurityError",
    });
    const pattern = ctx.createPattern({ _id: 9, width: 2, height: 2 }, "repeat");
    expect(pattern).not.toBeNull();
  });

  it("throws SecurityError for tainted OffscreenCanvas conversions", async () => {
    shim.clean = false;
    const canvas = new OffscreenCanvas(2, 2);
    canvas.getContext("2d");
    expect(captureError(() => canvas.transferToImageBitmap())).toMatchObject({
      name: "SecurityError",
    });
    await expect(canvas.convertToBlob()).rejects.toMatchObject({ name: "SecurityError" });
  });
});
