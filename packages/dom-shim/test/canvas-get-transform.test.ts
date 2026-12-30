// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// getTransform() returns a new DOMMatrix snapshot of the context transform, matching Chrome.
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { makeCanvas2DContext } from "../src/canvas2d.js";
import { DOMMatrix, DOMMatrixReadOnly } from "../src/css-typed-om.js";
import { getInternalState } from "../src/internal-state.js";
import { canvas2dCache } from "../src/registries.js";

let ctx: ReturnType<typeof makeCanvas2DContext>;

beforeEach(() => {
  vi.useFakeTimers();
  const canvas = { _id: 1, width: 8, height: 8 };
  canvas2dCache.set(1, { deref: () => canvas });
  ctx = makeCanvas2DContext(canvas);
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  getInternalState().pendingCanvasPushes.clear();
  canvas2dCache.delete(1);
});

it("returns an identity DOMMatrix by default", () => {
  const m = ctx.getTransform();
  expect(m).toBeInstanceOf(DOMMatrix);
  expect(m).toBeInstanceOf(DOMMatrixReadOnly);
  expect([m.a, m.b, m.c, m.d, m.e, m.f]).toEqual([1, 0, 0, 1, 0, 0]);
  expect(m.is2D).toBe(true);
});
it("returns a DOMMatrix with the six 2D values and its inverse", () => {
  ctx.translate(10, 20);
  ctx.scale(2, 3);
  const m = ctx.getTransform();
  expect(m).toBeInstanceOf(DOMMatrix);
  expect([m.a, m.b, m.c, m.d, m.e, m.f]).toEqual([2, 0, 0, 3, 10, 20]);
  expect(m.is2D).toBe(true);
  expect(m.m33).toBe(1);
  const inverse = m.inverse();
  expect(inverse).toBeInstanceOf(DOMMatrix);
  expect(inverse.is2D).toBe(true);
  expect(inverse.m33).toBe(1);
  const values = [inverse.a, inverse.b, inverse.c, inverse.d, inverse.e, inverse.f];
  const chrome = [0.5, 0, 0, 1 / 3, -5, -20 / 3];
  values.forEach((value, index) => expect(value).toBeCloseTo(chrome[index], 12));
});
it("returns a fresh matrix that does not alias the context transform", () => {
  ctx.translate(10, 20);
  ctx.scale(2, 3);
  const m = ctx.getTransform();
  expect(ctx.getTransform()).not.toBe(m);
  m.a = 99;
  m.m11 = 99;
  m.m33 = 7;
  m.e = 123;
  m.translateSelf(5, 5);
  m.rotateSelf(90);
  const after = ctx.getTransform();
  expect([after.a, after.b, after.c, after.d, after.e, after.f]).toEqual([2, 0, 0, 3, 10, 20]);
  expect(after.m33).toBe(1);
});

it("uses the original DOMMatrix class after the page replaces the global", () => {
  const saved = Reflect.get(globalThis, "DOMMatrix");
  const replacement = class Fake {};
  try {
    Reflect.set(globalThis, "DOMMatrix", replacement);
    const m = ctx.getTransform();
    expect(m).toBeInstanceOf(DOMMatrix);
    expect(m).not.toBeInstanceOf(replacement);
  } finally {
    Reflect.set(globalThis, "DOMMatrix", saved);
  }
});
