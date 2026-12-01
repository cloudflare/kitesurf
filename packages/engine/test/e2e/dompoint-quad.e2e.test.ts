// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOMPointReadOnly.matrixTransform, the DOMPoint accessors, and DOMQuad.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("DOMPoint and DOMQuad expose their geometry members", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const point = new DOMPoint(1, 2, 3, 4);
    point.x = 5;
    const readonlyPoint = new DOMPointReadOnly(1, 2, 3, 4);
    Reflect.set(readonlyPoint, "x", 9);
    const transformed = new DOMPoint(1, 2).matrixTransform(new DOMMatrix().translate(10, 20));
    const identityTransform = new DOMPoint(1, 2).matrixTransform();
    const fromPoint = DOMPoint.fromPoint({ x: 7, y: 8, z: 9, w: 10 });
    const quad = DOMQuad.fromRect({ x: 10, y: 20, width: 30, height: 40 });
    const bounds = quad.getBounds();
    const clone = DOMQuad.fromQuad(quad);
    return {
      point: [point.x, point.y, point.z, point.w],
      pointIsDOMPoint: point instanceof DOMPoint && point instanceof DOMPointReadOnly,
      readonlyX: readonlyPoint.x,
      readonlyIsReadOnlyOnly: !(readonlyPoint instanceof DOMPoint),
      transformed: [transformed.x, transformed.y, transformed.z, transformed.w],
      transformedIsPoint: transformed instanceof DOMPoint,
      identityTransform: [
        identityTransform.x,
        identityTransform.y,
        identityTransform.z,
        identityTransform.w,
      ],
      fromPoint: [fromPoint.x, fromPoint.y, fromPoint.z, fromPoint.w],
      quad: [
        [quad.p1.x, quad.p1.y],
        [quad.p2.x, quad.p2.y],
        [quad.p3.x, quad.p3.y],
        [quad.p4.x, quad.p4.y],
      ],
      quadPoints: [quad.p1 instanceof DOMPoint, quad.p4 instanceof DOMPoint],
      bounds: [bounds.x, bounds.y, bounds.width, bounds.height],
      boundsIsRect: bounds instanceof DOMRect,
      clone: [clone.p1.x, clone.p1.y, clone.p3.x, clone.p3.y],
      json: quad.toJSON(),
    };
  });

  expect(result.point).toEqual([5, 2, 3, 4]);
  expect(result.pointIsDOMPoint).toBe(true);
  expect(result.readonlyX).toBe(1);
  expect(result.readonlyIsReadOnlyOnly).toBe(true);
  expect(result.transformed).toEqual([11, 22, 0, 1]);
  expect(result.transformedIsPoint).toBe(true);
  expect(result.identityTransform).toEqual([1, 2, 0, 1]);
  expect(result.fromPoint).toEqual([7, 8, 9, 10]);
  expect(result.quad).toEqual([
    [10, 20],
    [40, 20],
    [40, 60],
    [10, 60],
  ]);
  expect(result.quadPoints).toEqual([true, true]);
  expect(result.bounds).toEqual([10, 20, 30, 40]);
  expect(result.boundsIsRect).toBe(true);
  expect(result.clone).toEqual([10, 20, 40, 60]);
  expect(result.json).toEqual({
    p1: { x: 10, y: 20, z: 0, w: 1 },
    p2: { x: 40, y: 20, z: 0, w: 1 },
    p3: { x: 40, y: 60, z: 0, w: 1 },
    p4: { x: 10, y: 60, z: 0, w: 1 },
  });
}, 60_000);

test("DOMQuad rejects primitive point arguments and accepts partial point lists", async ({
  page,
}) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const outcome = (fn: () => unknown): string => {
      try {
        fn();
        return "did-not-throw";
      } catch (error) {
        return (error as { name?: string }).name || "";
      }
    };
    return {
      onePrimitive: outcome(() => Reflect.construct(DOMQuad, [1])),
      nanPoint: outcome(() => Reflect.construct(DOMQuad, [{}, {}, {}, NaN])),
      partial: new DOMQuad({ x: 3, y: 4 }).p1.x,
      partialY: new DOMQuad({ x: 3, y: 4 }).p1.y,
    };
  });
  expect(result).toEqual({
    onePrimitive: "TypeError",
    nanPoint: "TypeError",
    partial: 3,
    partialY: 4,
  });
}, 60_000);
