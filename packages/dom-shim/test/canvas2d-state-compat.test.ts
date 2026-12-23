// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Canvas 2D state, transforms, styles, line styles, text style and shadows
// follow WebIDL conversion rules.
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { ImageDataImpl, Path2D, makeCanvas2DContext } from "../src/canvas2d.js";
import { getInternalState } from "../src/internal-state.js";
import { canvas2dCache } from "../src/registries.js";
import { SVG_NS } from "../src/constants.js";

type Context = ReturnType<typeof makeCanvas2DContext>;

const shim = vi.hoisted(() => {
  const serializeColor = (text: string): string => {
    const value = text.trim().toLowerCase();
    if (value === "red" || value === "rgb(255, 0, 0)") return "#ff0000";
    if (value === "blue" || value === "rgb(0, 0, 255)") return "#0000ff";
    if (value === "black" || value === "#000000") return "#000000";
    if (value === "transparent") return "rgba(0, 0, 0, 0)";
    return "";
  };
  return {
    batches: [] as string[],
    puts: [] as Array<{ dx: number; dy: number; w: number; h: number }>,
    serializeColor,
    attrs: new Map<number, string[]>(),
    imageSizes: new Map<number, [number, number]>(),
  };
});

vi.mock("../src/state.js", async (original) => ({
  ...(await original<typeof import("../src/state.js")>()),
  dom: {
    nodeInfo: (id: number) => ({
      namespaceURI: shim.attrs.has(id) ? SVG_NS : "http://www.w3.org/1999/xhtml",
      localName: shim.attrs.has(id) ? "image" : "canvas",
      attributes: shim.attrs.get(id) ?? [],
    }),
    parentId: () => -1,
    childIds: () => [],
    querySelector: () => -1,
    canvasSourceInfo: (id: number) => (id === 9 ? { kind: "canvas", src: "" } : null),
    canvasSerializeColor: shim.serializeColor,
    imageNaturalSize: (id: number) => shim.imageSizes.get(id) ?? null,
    canvasApplyOps: (_id: number, json: string) => (shim.batches.push(json), 1),
    canvasPutImageData: (_id: number, dx: number, dy: number, w: number, h: number) => (
      shim.puts.push({ dx, dy, w, h }),
      1
    ),
    canvasFlush: () => 0,
    canvasIsOriginClean: () => true,
  },
}));

const IDENTITY = [1, 0, 0, 1, 0, 0];

function makeContext(): Context {
  const canvas = { _id: 1, width: 8, height: 8, isConnected: true };
  canvas2dCache.set(1, { deref: () => canvas });
  return makeCanvas2DContext(canvas);
}

function call(target: object, name: string, args: unknown[]): unknown {
  const fn: unknown = Reflect.get(target, name);
  if (typeof fn !== "function") throw new Error(`${name} is not a method`);
  return Reflect.apply(fn, target, args);
}

function setProp(ctx: Context, name: string, value: unknown): void {
  Reflect.set(ctx, name, value);
}

function flush(ctx: Context): void {
  ctx.__ksFlushForRead();
}

function drawOps(): Array<Record<string, unknown>> {
  return shim.batches.flatMap((batch) => JSON.parse(batch) as Array<Record<string, unknown>>);
}

function matrix(ctx: Context): number[] {
  const value = ctx.getTransform();
  return ["a", "b", "c", "d", "e", "f"].map((key) => Number(Reflect.get(value, key)));
}

function expectNamedError(fn: () => unknown, name: string): void {
  try {
    fn();
  } catch (error) {
    expect((error as Error).name).toBe(name);
    return;
  }
  throw new Error(`expected a ${name}`);
}

beforeEach(() => {
  vi.useFakeTimers();
  shim.batches.length = 0;
  shim.puts.length = 0;
  shim.attrs.clear();
  shim.imageSizes.clear();
  canvas2dCache.clear();
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  getInternalState().pendingCanvasPushes.clear();
  canvas2dCache.clear();
  shim.batches.length = 0;
  shim.puts.length = 0;
  shim.attrs.clear();
  shim.imageSizes.clear();
});

it("handles setTransform overloads, aliases, conflicts and arities", () => {
  const ctx = makeContext();
  ctx.translate(5, 6);
  ctx.scale(2, 2);
  expect(matrix(ctx)).toEqual([2, 0, 0, 2, 5, 6]);
  for (const args of [[], [undefined], [null]]) {
    ctx.translate(5, 6);
    call(ctx, "setTransform", args);
    expect(matrix(ctx)).toEqual(IDENTITY);
  }
  flush(ctx);
  const resets = drawOps().filter((op) => op.o === "setTransform");
  expect(resets).toHaveLength(3);
  for (const op of resets) expect(op.a).toEqual(IDENTITY);

  ctx.setTransform({ a: 2, d: 3, e: 10, f: 20 });
  expect(matrix(ctx)).toEqual([2, 0, 0, 3, 10, 20]);
  ctx.setTransform({ m11: 4, m22: 5, m41: 6, m42: 7 });
  expect(matrix(ctx)).toEqual([4, 0, 0, 5, 6, 7]);
  ctx.translate(3, 4);
  expect(() => ctx.setTransform({ a: 2, m11: 3 })).toThrow(TypeError);
  expect(matrix(ctx)).toEqual([4, 0, 0, 5, 18, 27]);
  expect(() => ctx.setTransform({ a: 2, m11: 2 })).not.toThrow();
  expect(matrix(ctx)).toEqual([2, 0, 0, 1, 0, 0]);
  ctx.translate(3, 4);
  expect(() => ctx.setTransform({ a: NaN, m11: NaN })).not.toThrow();
  expect(matrix(ctx)).toEqual([2, 0, 0, 1, 6, 4]);
  for (const args of [[1], [1, 0], [1, 0, 0], [1, 0, 0, 1], [1, 0, 0, 1, 0]]) {
    expect(() => call(ctx, "setTransform", args), `${args.length} arguments`).toThrow(TypeError);
  }
  expect(() => call(ctx, "setTransform", [1n, 0, 0, 1, 0, 0])).toThrow(TypeError);
  expect(() => call(ctx, "setTransform", [1, 0, 0, 1, NaN, 0])).not.toThrow();
  expect(matrix(ctx)).toEqual([2, 0, 0, 1, 6, 4]);
});

it("ignores non-finite transforms and rejects BigInt arguments", () => {
  const ctx = makeContext();
  ctx.translate(3, 4);
  flush(ctx);
  const seen = drawOps().length;
  ctx.translate(NaN, 0);
  ctx.translate(0, Infinity);
  ctx.scale(-Infinity, 1);
  ctx.rotate(NaN);
  call(ctx, "transform", [1, 0, 0, 1, NaN, 0]);
  expect(matrix(ctx)).toEqual([1, 0, 0, 1, 3, 4]);
  flush(ctx);
  expect(drawOps().slice(seen)).toEqual([]);
  for (const [name, args] of [
    ["translate", [1n, 0]],
    ["scale", [1n, 1]],
    ["rotate", [1n]],
    ["transform", [1n, 0, 0, 1, 0, 0]],
    ["fillRect", [1n, 0, 1, 1]],
    ["strokeRect", [0, 0, 1n, 1]],
    ["clearRect", [0, 0, 1, 1n]],
    ["createLinearGradient", [1n, 0, 1, 1]],
    ["createConicGradient", [0, 1n, 0]],
  ] as Array<[string, unknown[]]>) {
    expect(() => call(ctx, name, args), name).toThrow(TypeError);
  }
  const gradient = ctx.createLinearGradient(0, 0, 1, 1);
  expect(() => call(gradient, "addColorStop", [1n, "red"])).toThrow(TypeError);
  expect(matrix(ctx)).toEqual([1, 0, 0, 1, 3, 4]);
});

it("composes translate, scale and rotate in call order", () => {
  const ctx = makeContext();
  ctx.translate(10, 20);
  ctx.scale(2, 3);
  expect(matrix(ctx)).toEqual([2, 0, 0, 3, 10, 20]);
  const quarter = Math.PI / 2;
  ctx.rotate(quarter);
  const cos = Math.cos(quarter);
  const sin = Math.sin(quarter);
  const rotated = matrix(ctx);
  const expected = [2 * cos, 3 * sin, -2 * sin, 3 * cos, 10, 20];
  for (let i = 0; i < expected.length; i++) {
    expect(rotated[i], `component ${i}`).toBeCloseTo(expected[i], 10);
  }
});

it("converts shadow and color state with the right WebIDL types", () => {
  const ctx = makeContext();
  expect(ctx.shadowColor).toBe("rgba(0, 0, 0, 0)");
  ctx.shadowColor = "red";
  expect(ctx.shadowColor).toBe("#ff0000");
  setProp(ctx, "shadowColor", { r: 1, g: 0, b: 0 });
  expect(ctx.shadowColor).toBe("#ff0000");
  ctx.shadowColor = "bogus";
  expect(ctx.shadowColor).toBe("#ff0000");
  setProp(ctx, "shadowColor", undefined);
  expect(ctx.shadowColor).toBe("#ff0000");
  expect(() => setProp(ctx, "shadowColor", Symbol("colour"))).toThrow(TypeError);

  ctx.shadowBlur = 0;
  expect(ctx.shadowBlur).toBe(0);
  ctx.shadowBlur = 4.5;
  expect(ctx.shadowBlur).toBe(4.5);
  setProp(ctx, "shadowBlur", false);
  expect(ctx.shadowBlur).toBe(0);
  ctx.shadowBlur = 4.5;
  for (const invalid of [-1, NaN, Infinity, "string"]) {
    setProp(ctx, "shadowBlur", invalid);
    expect(ctx.shadowBlur).toBe(4.5);
  }
  setProp(ctx, "shadowBlur", -0);
  expect(Object.is(ctx.shadowBlur, 0)).toBe(true);
  expect(() => setProp(ctx, "shadowBlur", 1n)).toThrow(TypeError);

  ctx.shadowOffsetX = -5;
  ctx.shadowOffsetY = 7;
  ctx.shadowOffsetX = NaN;
  ctx.shadowOffsetY = Infinity;
  expect([ctx.shadowOffsetX, ctx.shadowOffsetY]).toEqual([-5, 7]);
  setProp(ctx, "shadowOffsetY", -0);
  expect(Object.is(ctx.shadowOffsetY, 0)).toBe(true);
  expect(() => setProp(ctx, "shadowOffsetX", 1n)).toThrow(TypeError);
  setProp(ctx, "fillStyle", { r: 1, g: 0, b: 0 });
  expect(ctx.fillStyle).toBe("#ff0000");

  const detached = { _id: 3, width: 8, height: 8 };
  canvas2dCache.set(3, { deref: () => detached });
  const other = makeCanvas2DContext(detached);
  other.shadowColor = "currentColor";
  expect(other.shadowColor).toBe("#000000");
});

it("validates line dash sequences and numeric line state", () => {
  const ctx = makeContext();
  for (const value of [null, undefined, 42, { length: 2, 0: 1, 1: 2 }]) {
    expect(() => call(ctx, "setLineDash", [value])).toThrow(TypeError);
  }
  expect(() => call(ctx, "setLineDash", [])).toThrow(TypeError);
  expect(() => call(ctx, "setLineDash", [[1n, 2]])).toThrow(TypeError);
  expect(ctx.getLineDash()).toEqual([]);

  ctx.setLineDash([5, 10, 15]);
  expect(ctx.getLineDash()).toEqual([5, 10, 15, 5, 10, 15]);
  const dash = ctx.getLineDash();
  dash.push(99);
  expect(ctx.getLineDash()).toEqual([5, 10, 15, 5, 10, 15]);
  ctx.setLineDash([3, 4]);
  ctx.setLineDash([-1, 2]);
  ctx.setLineDash([NaN, 2]);
  expect(ctx.getLineDash()).toEqual([3, 4]);
  expect(() => call(ctx, "setLineDash", [[-1, 1n]])).toThrow(TypeError);

  for (const name of ["lineWidth", "miterLimit", "globalAlpha", "lineDashOffset"]) {
    expect(() => setProp(ctx, name, 1n), name).toThrow(TypeError);
  }
  ctx.lineWidth = 0;
  ctx.lineWidth = -2;
  ctx.lineWidth = NaN;
  expect(ctx.lineWidth).toBe(1);
  ctx.lineWidth = 2.5;
  expect(ctx.lineWidth).toBe(2.5);
  ctx.miterLimit = 0;
  ctx.miterLimit = Infinity;
  expect(ctx.miterLimit).toBe(10);
  ctx.globalAlpha = 1.5;
  ctx.globalAlpha = -0.5;
  ctx.globalAlpha = NaN;
  expect(ctx.globalAlpha).toBe(1);
  setProp(ctx, "globalAlpha", -0);
  expect(Object.is(ctx.globalAlpha, 0)).toBe(true);
  ctx.lineDashOffset = Infinity;
  expect(ctx.lineDashOffset).toBe(0);
  ctx.lineDashOffset = -3;
  expect(ctx.lineDashOffset).toBe(-3);
  setProp(ctx, "lineDashOffset", -0);
  expect(Object.is(ctx.lineDashOffset, 0)).toBe(true);
});

it("saves and restores every state field", () => {
  const ctx = makeContext();
  ctx.save();
  ctx.fillStyle = "red";
  ctx.strokeStyle = "blue";
  ctx.lineWidth = 4;
  ctx.lineCap = "round";
  ctx.lineJoin = "bevel";
  ctx.miterLimit = 3;
  ctx.setLineDash([1, 2, 3]);
  ctx.lineDashOffset = 5;
  ctx.shadowColor = "blue";
  ctx.shadowBlur = 6;
  ctx.shadowOffsetX = 7;
  ctx.shadowOffsetY = 8;
  ctx.globalAlpha = 0.5;
  ctx.globalCompositeOperation = "xor";
  ctx.filter = "blur(2px)";
  ctx.font = "small-caps condensed 12px serif";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.direction = "rtl";
  ctx.lang = "fr";
  ctx.letterSpacing = "1PX";
  ctx.wordSpacing = "2em";
  ctx.fontKerning = "none";
  ctx.textRendering = "optimizeSpeed";
  ctx.translate(9, 10);
  expect(ctx.letterSpacing).toBe("1px");
  expect(ctx.wordSpacing).toBe("2em");
  expect(ctx.fontVariantCaps).toBe("small-caps");
  expect(ctx.fontStretch).toBe("condensed");
  ctx.restore();
  expect(ctx.fillStyle).toBe("#000000");
  expect(ctx.strokeStyle).toBe("#000000");
  expect(ctx.lineWidth).toBe(1);
  expect(ctx.lineCap).toBe("butt");
  expect(ctx.lineJoin).toBe("miter");
  expect(ctx.miterLimit).toBe(10);
  expect(ctx.getLineDash()).toEqual([]);
  expect(ctx.lineDashOffset).toBe(0);
  expect(ctx.shadowColor).toBe("rgba(0, 0, 0, 0)");
  expect(ctx.shadowBlur).toBe(0);
  expect(ctx.shadowOffsetX).toBe(0);
  expect(ctx.shadowOffsetY).toBe(0);
  expect(ctx.globalAlpha).toBe(1);
  expect(ctx.globalCompositeOperation).toBe("source-over");
  expect(ctx.filter).toBe("none");
  expect(ctx.font).toBe("10px sans-serif");
  expect(ctx.textAlign).toBe("start");
  expect(ctx.textBaseline).toBe("alphabetic");
  expect(ctx.direction).toBe("inherit");
  expect(ctx.lang).toBe("inherit");
  expect(ctx.letterSpacing).toBe("0px");
  expect(ctx.wordSpacing).toBe("0px");
  expect(ctx.fontKerning).toBe("auto");
  expect(ctx.fontStretch).toBe("normal");
  expect(ctx.fontVariantCaps).toBe("normal");
  expect(ctx.textRendering).toBe("auto");
  expect(matrix(ctx)).toEqual(IDENTITY);
  const dash = ctx.getLineDash();
  dash.push(99);
  expect(ctx.getLineDash()).toEqual([]);
});

it("treats an empty restore as a no-op and reset clears the stack", () => {
  const ctx = makeContext();
  ctx.fillStyle = "red";
  flush(ctx);
  const seen = drawOps().length;
  ctx.restore();
  flush(ctx);
  expect(drawOps().slice(seen)).toEqual([]);
  expect(ctx.fillStyle).toBe("#ff0000");

  ctx.save();
  ctx.fillStyle = "red";
  ctx.setLineDash([2, 4]);
  ctx.translate(5, 5);
  ctx.filter = "blur(1px)";
  ctx.reset();
  expect(ctx.fillStyle).toBe("#000000");
  expect(ctx.getLineDash()).toEqual([]);
  expect(matrix(ctx)).toEqual(IDENTITY);
  expect(ctx.filter).toBe("none");
  ctx.restore();
  expect(ctx.fillStyle).toBe("#000000");
  expect(matrix(ctx)).toEqual(IDENTITY);
});

it("normalizes text style values and syncs font shorthand modifiers", () => {
  const ctx = makeContext();
  ctx.letterSpacing = "1EX";
  expect(ctx.letterSpacing).toBe("1ex");
  ctx.wordSpacing = "1EM";
  expect(ctx.wordSpacing).toBe("1em");
  ctx.letterSpacing = "0";
  expect(ctx.letterSpacing).toBe("0px");
  ctx.letterSpacing = "-1px";
  for (const invalid of ["0s", "1min", "1deg", "1pp", "initial", "inherit", "normal", "none"]) {
    ctx.letterSpacing = invalid;
    expect(ctx.letterSpacing).toBe("-1px");
  }
  for (const invalid of [NaN, Infinity, -Infinity]) {
    Reflect.set(ctx, "letterSpacing", invalid);
    expect(ctx.letterSpacing).toBe("-1px");
  }
  expect(() => setProp(ctx, "letterSpacing", Symbol())).toThrow(TypeError);
  ctx.fontKerning = "none";
  setProp(ctx, "fontKerning", "NoNe");
  expect(ctx.fontKerning).toBe("none");
  ctx.fontStretch = "ultra-expanded";
  setProp(ctx, "fontStretch", "ulTra-condensed");
  expect(ctx.fontStretch).toBe("ultra-expanded");
  ctx.fontVariantCaps = "all-petite-caps";
  ctx.textRendering = "geometricPrecision";
  expect(() => setProp(ctx, "fontKerning", Symbol())).toThrow(TypeError);
  ctx.fontKerning = "none";
  ctx.textRendering = "optimizeLegibility";
  ctx.letterSpacing = "1em";
  ctx.wordSpacing = "2px";
  ctx.font = "small-caps condensed 20px serif";
  expect(ctx.fontVariantCaps).toBe("small-caps");
  expect(ctx.fontStretch).toBe("condensed");
  ctx.font = "31px serif";
  expect(ctx.fontVariantCaps).toBe("normal");
  expect(ctx.fontStretch).toBe("normal");
  expect(ctx.letterSpacing).toBe("1em");
  ctx.fontVariantCaps = "small-caps";
  ctx.font = "not-a-font";
  expect(ctx.fontVariantCaps).toBe("small-caps");
});

it("draws spaced text cluster by cluster and scales to maxWidth", () => {
  const ctx = makeContext();
  ctx.letterSpacing = "1px";
  ctx.fillText("ab", 10, 20);
  flush(ctx);
  const ops = drawOps().filter((op) => op.o !== "resize");
  expect(ops.map((op) => op.o)).toEqual([
    "save",
    "translate",
    "textAlign",
    "direction",
    "fillText",
    "fillText",
    "restore",
  ]);
  expect(ops[1].a).toEqual([10, 20]);
  expect(ops[4]).toMatchObject({ s: "a", a: [0, 0] });
  expect(ops[5]).toMatchObject({ s: "b", a: [1, 0] });
  expect(ctx.letterSpacing).toBe("1px");
  expect(ctx.textAlign).toBe("start");

  shim.batches.length = 0;
  ctx.wordSpacing = "4px";
  ctx.letterSpacing = "0px";
  ctx.fillText("a b", 0, 0, 2);
  flush(ctx);
  const scaled = drawOps().filter((op) => op.o !== "resize");
  expect(scaled.find((op) => op.o === "scale")?.a).toEqual([0.5, 1]);

  shim.batches.length = 0;
  ctx.letterSpacing = "0px";
  ctx.wordSpacing = "0px";
  ctx.fillText("Hello", 10, 20);
  flush(ctx);
  const direct = drawOps().filter((op) => op.o === "fillText");
  expect(direct).toHaveLength(1);
  expect(direct[0]).toMatchObject({ s: "Hello", a: [10, 20] });
  expect(() => call(ctx, "fillText", ["a", 1])).toThrow(TypeError);
  expect(() => call(ctx, "strokeText", ["a"])).toThrow(TypeError);
});

it("keeps Hebrew, Arabic and rtl spaced text as one draw", () => {
  const ctx = makeContext();
  ctx.letterSpacing = "1px";
  ctx.fillText("ab", 0, 0);
  flush(ctx);
  expect(drawOps().filter((op) => op.o === "fillText")).toHaveLength(2);
  for (const text of ["שלום", "مرحبا"]) {
    shim.batches.length = 0;
    ctx.fillText(text, 5, 6);
    flush(ctx);
    const ops = drawOps().filter((op) => op.o === "fillText");
    expect(ops).toHaveLength(1);
    expect(ops[0]).toMatchObject({ s: text, a: [5, 6] });
  }
  ctx.direction = "rtl";
  shim.batches.length = 0;
  ctx.fillText("ab", 5, 6);
  flush(ctx);
  const ops = drawOps().filter((op) => op.o === "fillText");
  expect(ops).toHaveLength(1);
  expect(ops[0]).toMatchObject({ s: "ab", a: [5, 6] });
});

it("validates drawImage, putImageData, roundRect and ImageData arguments", () => {
  const ctx = makeContext();
  const image = { _id: 9, width: 2, height: 2 };
  for (const count of [1, 3, 5, 6, 7]) {
    const args = new Array<number>(count).fill(1);
    expect(() => Reflect.apply(ctx.drawImage, ctx, [image, ...args])).toThrow(TypeError);
  }
  expect(() => ctx.drawImage(image, 0, 0)).not.toThrow();
  expect(() => ctx.drawImage(image, 0, 0, 1, 1)).not.toThrow();
  expect(() => ctx.drawImage(image, 0, 0, 1, 1, 0, 0, 1, 1)).not.toThrow();
  const pixels = new ImageDataImpl(4, 4);
  ctx.putImageData(pixels, 2, 3, 1, 1, 2, 2);
  expect(shim.puts[shim.puts.length - 1]).toEqual({ dx: 3, dy: 4, w: 2, h: 2 });
  ctx.putImageData(pixels, 0, 0, 2, 2, -4, 2);
  expect(shim.puts[shim.puts.length - 1]).toEqual({ dx: 0, dy: 2, w: 2, h: 2 });
  const puts = shim.puts.length;
  ctx.putImageData(pixels, 0, 0, 10, 10, 2, 2);
  expect(shim.puts).toHaveLength(puts);

  const path = new Path2D();
  const roundRect = (args: unknown[]): void => {
    Reflect.apply(path.roundRect, path, args);
  };
  for (const radii of [1, [1, 2], [1, 2, 3], [1, 2, 3, 4], { x: 1, y: 2 }]) {
    expect(() => roundRect([0, 0, 10, 10, radii])).not.toThrow();
  }
  for (const radii of [[], [1, 2, 3, 4, 5], [-1], { x: -1, y: 1 }]) {
    expect(() => roundRect([0, 0, 10, 10, radii])).toThrow(RangeError);
  }
  expectNamedError(() => new ImageDataImpl(new Uint8ClampedArray(0), 1), "InvalidStateError");
  expectNamedError(() => new ImageDataImpl(new Uint8ClampedArray(3), 1), "InvalidStateError");
  expectNamedError(
    () => new ImageDataImpl(new Uint8ClampedArray(16), 2, 2, { pixelFormat: "rgba-float16" }),
    "InvalidStateError",
  );
  expectNamedError(
    () => new ImageDataImpl(new Uint8ClampedArray(new SharedArrayBuffer(16)), 2, 2),
    "TypeError",
  );
  const buffer = new ArrayBuffer(16);
  const view = new Uint8ClampedArray(buffer);
  structuredClone(buffer, { transfer: [buffer] });
  expectNamedError(() => new ImageDataImpl(view, 2, 2), "InvalidStateError");
});

it("keeps working on a zero-sized canvas and validates SVG pattern sources", () => {
  const canvas = { _id: 2, width: 0, height: 0, isConnected: true };
  canvas2dCache.set(2, { deref: () => canvas });
  const ctx = makeCanvas2DContext(canvas);
  ctx.save();
  ctx.fillStyle = "red";
  expect(ctx.fillStyle).toBe("#ff0000");
  ctx.restore();
  expect(ctx.fillStyle).toBe("#000000");
  flush(ctx);
  expect(drawOps().find((op) => op.o === "resize")?.a).toEqual([1, 1]);

  shim.attrs.set(5, ["xlink:href", "/images/missing.png"]);
  const patternCtx = makeContext();
  expectNamedError(
    () => call(patternCtx, "createPattern", [{ _id: 5 }, "repeat"]),
    "InvalidStateError",
  );
  shim.attrs.set(6, []);
  expect(call(patternCtx, "createPattern", [{ _id: 6 }, "repeat"])).toBeNull();
  shim.attrs.set(7, ["href", "/images/present.png"]);
  shim.imageSizes.set(7, [10, 10]);
  expect(call(patternCtx, "createPattern", [{ _id: 7 }, "repeat"])).toBeNull();
});
