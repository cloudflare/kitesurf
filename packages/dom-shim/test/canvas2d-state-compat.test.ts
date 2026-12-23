// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Canvas 2D state, transforms, styles, line styles and shadows follow the WebIDL
// conversion rules: overload arity, DOMString vs CSS Color objects, sequence
// conversion, and the numeric conversions that reject BigInt.
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { makeCanvas2DContext } from "../src/canvas2d.js";
import { getInternalState } from "../src/internal-state.js";
import { canvas2dCache } from "../src/registries.js";
import { SVG_NS } from "../src/constants.js";

type Context = ReturnType<typeof makeCanvas2DContext>;

const shim = vi.hoisted(() => {
  // The renderer's colour parser decides whether a CSS colour string is valid;
  // the shim only chooses between text and a CSS Color object.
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
    canvasSourceInfo: () => null,
    canvasSerializeColor: shim.serializeColor,
    imageNaturalSize: (id: number) => shim.imageSizes.get(id) ?? null,
    canvasApplyOps: (_id: number, json: string) => (shim.batches.push(json), 1),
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

// WebIDL dispatch depends on the argument count and on values the typed
// signature forbids (null, primitives, BigInt), so calls go through Reflect.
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
  shim.attrs.clear();
  shim.imageSizes.clear();
});

it("resets the CTM for the empty setTransform overloads", () => {
  const ctx = makeContext();
  ctx.translate(5, 6);
  ctx.scale(2, 2);
  expect(matrix(ctx)).toEqual([2, 0, 0, 2, 5, 6]);

  call(ctx, "setTransform", []);
  expect(matrix(ctx)).toEqual(IDENTITY);

  ctx.translate(5, 6);
  call(ctx, "setTransform", [undefined]);
  expect(matrix(ctx)).toEqual(IDENTITY);

  ctx.translate(5, 6);
  call(ctx, "setTransform", [null]);
  expect(matrix(ctx)).toEqual(IDENTITY);

  flush(ctx);
  const resets = drawOps().filter((op) => op.o === "setTransform");
  expect(resets).toHaveLength(3);
  for (const op of resets) expect(op.a).toEqual(IDENTITY);
});

it("applies DOMMatrix2DInit members through either alias", () => {
  const ctx = makeContext();

  ctx.setTransform({ a: 2, d: 3, e: 10, f: 20 });
  expect(matrix(ctx)).toEqual([2, 0, 0, 3, 10, 20]);

  ctx.setTransform({ m11: 4, m22: 5, m41: 6, m42: 7 });
  expect(matrix(ctx)).toEqual([4, 0, 0, 5, 6, 7]);

  flush(ctx);
  const applied = drawOps().filter((op) => op.o === "setTransform");
  expect(applied.map((op) => op.a)).toEqual([
    [2, 0, 0, 3, 10, 20],
    [4, 0, 0, 5, 6, 7],
  ]);
});

it("rejects conflicting matrix aliases and keeps the previous transform", () => {
  const ctx = makeContext();
  ctx.translate(3, 4);

  expect(() => ctx.setTransform({ a: 2, m11: 3 })).toThrow(TypeError);
  expect(matrix(ctx)).toEqual([1, 0, 0, 1, 3, 4]);

  // Negative control: equal aliases are not a conflict.
  expect(() => ctx.setTransform({ a: 2, m11: 2 })).not.toThrow();
  expect(matrix(ctx)).toEqual([2, 0, 0, 1, 0, 0]);
});

it("accepts equal NaN aliases and ignores the non-finite transform", () => {
  const ctx = makeContext();
  ctx.translate(3, 4);

  expect(() => ctx.setTransform({ a: NaN, m11: NaN })).not.toThrow();
  expect(matrix(ctx)).toEqual([1, 0, 0, 1, 3, 4]);
});

it("rejects the arities no setTransform overload matches", () => {
  const ctx = makeContext();

  for (const args of [[1], [1, 0], [1, 0, 0], [1, 0, 0, 1], [1, 0, 0, 1, 0]]) {
    expect(() => call(ctx, "setTransform", args), `${args.length} arguments`).toThrow(TypeError);
  }
  expect(() => call(ctx, "setTransform", [1n, 0, 0, 1, 0, 0])).toThrow(TypeError);
  expect(matrix(ctx)).toEqual(IDENTITY);
});

it("keeps the CTM when a six-argument setTransform is non-finite", () => {
  const ctx = makeContext();
  ctx.translate(3, 4);

  // Negative control: a non-finite component silently ignores the whole call.
  expect(() => call(ctx, "setTransform", [1, 0, 0, 1, NaN, 0])).not.toThrow();
  expect(matrix(ctx)).toEqual([1, 0, 0, 1, 3, 4]);
});

it("ignores non-finite transform arguments without queueing an op", () => {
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
});

it("rejects BigInt transform and rect arguments", () => {
  const ctx = makeContext();

  expect(() => call(ctx, "translate", [1n, 0])).toThrow(TypeError);
  expect(() => call(ctx, "scale", [1n, 1])).toThrow(TypeError);
  expect(() => call(ctx, "rotate", [1n])).toThrow(TypeError);
  expect(() => call(ctx, "transform", [1n, 0, 0, 1, 0, 0])).toThrow(TypeError);
  expect(() => call(ctx, "fillRect", [1n, 0, 1, 1])).toThrow(TypeError);
  expect(() => call(ctx, "strokeRect", [0, 0, 1n, 1])).toThrow(TypeError);
  expect(() => call(ctx, "clearRect", [0, 0, 1, 1n])).toThrow(TypeError);
  expect(() => call(ctx, "createLinearGradient", [1n, 0, 1, 1])).toThrow(TypeError);
  expect(() => call(ctx, "createConicGradient", [0, 1n, 0])).toThrow(TypeError);

  // A gradient stop offset is a double too.
  const gradient = ctx.createLinearGradient(0, 0, 1, 1);
  expect(() => call(gradient, "addColorStop", [1n, "red"])).toThrow(TypeError);

  expect(matrix(ctx)).toEqual(IDENTITY);
});

it("composes translate and scale in call order", () => {
  const ctx = makeContext();
  ctx.translate(10, 20);
  ctx.scale(2, 3);
  expect(matrix(ctx)).toEqual([2, 0, 0, 3, 10, 20]);

  // A rotation composes on the right of the accumulated matrix.
  const quarter = Math.PI / 2;
  ctx.rotate(quarter);
  const cos = Math.cos(quarter);
  const sin = Math.sin(quarter);
  const rotated = matrix(ctx);
  const expected = [2 * cos, 3 * sin, -2 * sin, 3 * cos, 10, 20];
  for (let i = 0; i < expected.length; i++) {
    expect(rotated[i], `component ${i}`).toBeCloseTo(expected[i], 10);
  }

  // Negative control: the reverse order puts the translation through the scale.
  const reversed = makeContext();
  reversed.scale(2, 3);
  reversed.translate(10, 20);
  expect(matrix(reversed)).toEqual([2, 0, 0, 3, 20, 60]);
});

it("treats shadowColor as a DOMString", () => {
  const ctx = makeContext();
  expect(ctx.shadowColor).toBe("rgba(0, 0, 0, 0)");

  ctx.shadowColor = "red";
  expect(ctx.shadowColor).toBe("#ff0000");

  // A CSS Color object is not a DOMString: it stringifies to "[object Object]",
  // which is not a colour, so the previous value survives.
  setProp(ctx, "shadowColor", { r: 1, g: 0, b: 0 });
  expect(ctx.shadowColor).toBe("#ff0000");

  ctx.shadowColor = "bogus";
  expect(ctx.shadowColor).toBe("#ff0000");

  setProp(ctx, "shadowColor", undefined);
  expect(ctx.shadowColor).toBe("#ff0000");

  expect(() => setProp(ctx, "shadowColor", Symbol("colour"))).toThrow(TypeError);
});

it("resolves currentColor to opaque black on a detached canvas", () => {
  const canvas = { _id: 3, width: 8, height: 8 };
  canvas2dCache.set(3, { deref: () => canvas });
  const ctx = makeCanvas2DContext(canvas);

  ctx.shadowColor = "currentColor";
  expect(ctx.shadowColor).toBe("#000000");
});

it("converts shadowBlur with unrestricted double", () => {
  const ctx = makeContext();
  ctx.shadowBlur = 0;
  expect(ctx.shadowBlur).toBe(0);

  ctx.shadowBlur = 4.5;
  expect(ctx.shadowBlur).toBe(4.5);

  setProp(ctx, "shadowBlur", false);
  expect(ctx.shadowBlur).toBe(0);

  ctx.shadowBlur = 4.5;
  ctx.shadowBlur = -1;
  expect(ctx.shadowBlur).toBe(4.5);
  ctx.shadowBlur = NaN;
  expect(ctx.shadowBlur).toBe(4.5);
  ctx.shadowBlur = Infinity;
  expect(ctx.shadowBlur).toBe(4.5);
  setProp(ctx, "shadowBlur", "string");
  expect(ctx.shadowBlur).toBe(4.5);

  setProp(ctx, "shadowBlur", -0);
  expect(Object.is(ctx.shadowBlur, 0)).toBe(true);

  expect(() => setProp(ctx, "shadowBlur", 1n)).toThrow(TypeError);
});

it("converts shadow offsets with unrestricted double", () => {
  const ctx = makeContext();
  ctx.shadowOffsetX = -5;
  ctx.shadowOffsetY = 7;
  expect([ctx.shadowOffsetX, ctx.shadowOffsetY]).toEqual([-5, 7]);

  ctx.shadowOffsetX = NaN;
  ctx.shadowOffsetY = Infinity;
  expect([ctx.shadowOffsetX, ctx.shadowOffsetY]).toEqual([-5, 7]);

  ctx.shadowOffsetX = -Infinity;
  expect(ctx.shadowOffsetX).toBe(-5);

  setProp(ctx, "shadowOffsetY", -0);
  expect(Object.is(ctx.shadowOffsetY, 0)).toBe(true);

  expect(() => setProp(ctx, "shadowOffsetX", 1n)).toThrow(TypeError);
  expect(() => setProp(ctx, "shadowOffsetY", 1n)).toThrow(TypeError);
});

it("still serializes a CSS Color object for fillStyle", () => {
  // Negative control: fillStyle is a union that accepts color objects.
  const ctx = makeContext();
  setProp(ctx, "fillStyle", { r: 1, g: 0, b: 0 });
  expect(ctx.fillStyle).toBe("#ff0000");
});

it("requires an iterable sequence for setLineDash", () => {
  const ctx = makeContext();

  expect(() => call(ctx, "setLineDash", [])).toThrow(TypeError);
  expect(() => call(ctx, "setLineDash", [null])).toThrow(TypeError);
  expect(() => call(ctx, "setLineDash", [undefined])).toThrow(TypeError);
  expect(() => call(ctx, "setLineDash", [42])).toThrow(TypeError);
  expect(() => call(ctx, "setLineDash", [{ length: 2, 0: 1, 1: 2 }])).toThrow(TypeError);
  expect(() => call(ctx, "setLineDash", [[1n, 2]])).toThrow(TypeError);

  expect(ctx.getLineDash()).toEqual([]);
});

it("duplicates an odd dash list and returns a copy", () => {
  const ctx = makeContext();
  ctx.setLineDash([5, 10, 15]);
  expect(ctx.getLineDash()).toEqual([5, 10, 15, 5, 10, 15]);

  const dash = ctx.getLineDash();
  dash.push(99);
  expect(ctx.getLineDash()).toEqual([5, 10, 15, 5, 10, 15]);
});

it("ignores invalid dash segments and keeps the previous list", () => {
  const ctx = makeContext();
  ctx.setLineDash([3, 4]);

  ctx.setLineDash([-1, 2]);
  expect(ctx.getLineDash()).toEqual([3, 4]);

  ctx.setLineDash([NaN, 2]);
  expect(ctx.getLineDash()).toEqual([3, 4]);

  // The whole sequence converts before any segment is validated.
  expect(() => call(ctx, "setLineDash", [[-1, 1n]])).toThrow(TypeError);
  expect(ctx.getLineDash()).toEqual([3, 4]);
});

it("converts the numeric line state with unrestricted double", () => {
  const ctx = makeContext();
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

it("makes restore on an empty stack a no-op", () => {
  const ctx = makeContext();
  ctx.fillStyle = "red";
  flush(ctx);
  const seen = drawOps().length;

  ctx.restore();

  flush(ctx);
  expect(drawOps().slice(seen)).toEqual([]);
  expect(ctx.fillStyle).toBe("#ff0000");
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
  ctx.font = "12px serif";
  ctx.textAlign = "center";
  ctx.textBaseline = "middle";
  ctx.direction = "rtl";
  ctx.lang = "fr";
  ctx.translate(9, 10);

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
  expect(matrix(ctx)).toEqual(IDENTITY);

  // The restored dash list is a copy, not the array the getter returned.
  const dash = ctx.getLineDash();
  dash.push(99);
  expect(ctx.getLineDash()).toEqual([]);
});

it("reset clears the stack and restores the default state", () => {
  const ctx = makeContext();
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

  // The stack is gone, so restore() cannot bring the old state back.
  ctx.restore();
  expect(ctx.fillStyle).toBe("#000000");
  expect(matrix(ctx)).toEqual(IDENTITY);
});

it("keeps working on a zero-sized canvas", () => {
  const canvas = { _id: 2, width: 0, height: 0, isConnected: true };
  canvas2dCache.set(2, { deref: () => canvas });
  const ctx = makeCanvas2DContext(canvas);

  ctx.save();
  ctx.fillStyle = "red";
  expect(ctx.fillStyle).toBe("#ff0000");
  ctx.restore();
  expect(ctx.fillStyle).toBe("#000000");

  flush(ctx);
  const resize = drawOps().find((op) => op.o === "resize");
  // The wasm surface clamps to one pixel per axis; 0x0 must not read as 300x150.
  expect(resize?.a).toEqual([1, 1]);
});

it("throws InvalidStateError for a broken SVG image pattern source", () => {
  shim.attrs.set(5, ["xlink:href", "/images/missing.png"]);
  const ctx = makeContext();

  expectNamedError(() => call(ctx, "createPattern", [{ _id: 5 }, "repeat"]), "InvalidStateError");
});

it("returns null for an SVG image with no source", () => {
  shim.attrs.set(6, []);
  const ctx = makeContext();

  // Negative control: no href at all is an empty source, not a broken one.
  expect(call(ctx, "createPattern", [{ _id: 6 }, "repeat"])).toBeNull();
});

it("returns null for a decoded SVG image pattern source", () => {
  shim.attrs.set(7, ["href", "/images/present.png"]);
  shim.imageSizes.set(7, [10, 10]);
  const ctx = makeContext();

  // Negative control: a source that decoded is usable, it just makes no pattern.
  expect(call(ctx, "createPattern", [{ _id: 7 }, "repeat"])).toBeNull();
});
