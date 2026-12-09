// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// DOMMatrix and DOMMatrixReadOnly expose the geometry operations the IDL declares.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("DOMMatrix implements the missing geometry operations", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const round = (value: number) => Math.round(value * 1e6) / 1e6;
    const identity = new DOMMatrix();
    const translated = new DOMMatrix().translate(10, 20);
    const optionalMultiply = new DOMMatrix().translate(5, 0).multiply();
    const dictMultiply = new DOMMatrix().multiply({ a: 2, d: 3 });
    const optionalPreMultiply = new DOMMatrix().translate(5, 0).preMultiplySelf();
    const inverse = translated.inverse();
    const flipped = translated.flipX();
    const pre = new DOMMatrix().translate(10, 0).preMultiplySelf(new DOMMatrix().scale(2));
    const scaled = new DOMMatrix().scale3d(7, 5, 2, 3);
    const expectedScaled = new DOMMatrix().translate(5, 2, 3).scale(7, 7, 7).translate(-5, -2, -3);
    const fromVector = new DOMMatrix().rotateFromVector(0, 1);
    const axis = new DOMMatrix().rotateAxisAngleSelf(0, 0, 1, 90);
    const negZAxis = new DOMMatrix().rotateAxisAngle(0, 0, -1, 90);
    const rotUndef = new DOMMatrix().rotate(90, undefined, undefined);
    const skewX = new DOMMatrix().skewXSelf(45);
    const skewY = new DOMMatrix().skewYSelf(45);
    const set = new DOMMatrix().setMatrixValue("matrix(1, 2, 3, 4, 5, 6)");
    let invalidMatrixValue = "";
    try {
      new DOMMatrix().setMatrixValue("nope");
    } catch (error) {
      invalidMatrixValue = (error as { name?: string }).name || "";
    }
    const point = new DOMMatrix([1, 2, 3, 4, 5, 6]).transformPoint(
      new DOMPointReadOnly(1, 2, 3, 4),
    );
    const json = translated.toJSON();
    const fromMatrix = DOMMatrix.fromMatrix({ m11: 2, m41: 7 });
    const fromF32 = DOMMatrix.fromFloat32Array(new Float32Array([1, 0, 0, 1, 5, 6]));
    let badFloatArray = "";
    try {
      DOMMatrix.fromFloat64Array(new Float64Array(5));
    } catch (error) {
      badFloatArray = (error as { name?: string }).name || "";
    }
    let badInit = "";
    try {
      DOMMatrix.fromMatrix({ m13: 1, is2D: true });
    } catch (error) {
      badInit = (error as { name?: string }).name || "";
    }
    return {
      identity: identity.isIdentity,
      translatedIdentity: translated.isIdentity,
      optionalMultiply: [optionalMultiply.a, optionalMultiply.e],
      dictMultiply: [dictMultiply.a, dictMultiply.d],
      optionalPreMultiply: optionalPreMultiply.e,
      inverse: [round(inverse.a), round(inverse.e), round(inverse.f)],
      flipX: [flipped.a, round(flipped.e)],
      preMultiply: pre.e,
      scale3d: [scaled.m11, scaled.m41, scaled.m42, scaled.m43],
      scale3dExpected: [
        expectedScaled.m11,
        expectedScaled.m41,
        expectedScaled.m42,
        expectedScaled.m43,
      ],
      rotateFromVector: [round(fromVector.a), round(fromVector.b)],
      rotateAxisAngle: [round(axis.a), round(axis.b)],
      rotateNegZAxis: [round(negZAxis.a), round(negZAxis.b), round(negZAxis.c), round(negZAxis.d)],
      rotateNegZIs2D: negZAxis.is2D,
      rotateUndefinedArgs: [round(rotUndef.a), round(rotUndef.b), rotUndef.is2D],
      skewX: round(skewX.c),
      skewY: round(skewY.b),
      setMatrixValue: [set.a, set.b, set.c, set.d, set.e, set.f],
      invalidMatrixValue,
      point: [point.x, point.y, point.z, point.w],
      json: { a: json.a, is2D: json.is2D, isIdentity: json.isIdentity, m44: json.m44 },
      fromMatrix: [fromMatrix.m11, fromMatrix.m41],
      fromF32: [fromF32.e, fromF32.f],
      badFloatArray,
      badInit,
    };
  });

  expect(result.identity).toBe(true);
  expect(result.translatedIdentity).toBe(false);
  expect(result.optionalMultiply).toEqual([1, 5]);
  expect(result.dictMultiply).toEqual([2, 3]);
  expect(result.optionalPreMultiply).toBe(5);
  expect(result.inverse).toEqual([1, -10, -20]);
  expect(result.flipX).toEqual([-1, 10]);
  expect(result.preMultiply).toBe(20);
  expect(result.scale3d).toEqual(result.scale3dExpected);
  expect(result.rotateFromVector).toEqual([0, 1]);
  expect(result.rotateAxisAngle).toEqual([0, 1]);
  expect(result.rotateNegZAxis).toEqual([0, -1, 1, 0]);
  expect(result.rotateNegZIs2D).toBe(true);
  expect(result.rotateUndefinedArgs).toEqual([0, 1, true]);
  expect(result.skewX).toBe(1);
  expect(result.skewY).toBe(1);
  expect(result.setMatrixValue).toEqual([1, 2, 3, 4, 5, 6]);
  expect(result.invalidMatrixValue).toBe("SyntaxError");
  expect(result.point).toEqual([27, 34, 3, 4]);
  expect(result.json).toEqual({ a: 1, is2D: true, isIdentity: false, m44: 1 });
  expect(result.fromMatrix).toEqual([2, 7]);
  expect(result.fromF32).toEqual([5, 6]);
  expect(result.badFloatArray).toBe("TypeError");
  expect(result.badInit).toBe("TypeError");
}, 60_000);

test("DOMMatrix validates input, preserves fromMatrix flags, and composes transforms", async ({
  page,
}) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const round = (value: number) => Math.round(value * 1e6) / 1e6;
    const errorName = (run: () => unknown): string => {
      try {
        run();
        return "ok";
      } catch (error) {
        return (error as { name?: string }).name || "";
      }
    };

    const fromMatrix2D = DOMMatrix.fromMatrix({ a: 2, d: 3 });
    const fromMatrixReadOnly2D = DOMMatrixReadOnly.fromMatrix({ a: 2, d: 3 });
    const fromMatrixCopy = DOMMatrix.fromMatrix(new DOMMatrix());
    const fromMatrixEmpty = DOMMatrix.fromMatrix();

    function* six() {
      yield 1;
      yield 0;
      yield 0;
      yield 1;
      yield 5;
      yield 6;
    }
    const generator = Reflect.construct(DOMMatrix, [six()]) as DOMMatrix;

    const conflicts = [
      errorName(() => DOMMatrix.fromMatrix({ a: 1, m11: 2 })),
      errorName(() => DOMMatrix.fromMatrix({ b: 0, m12: -1 })),
      errorName(() => DOMMatrix.fromMatrix({ c: 0, m21: 1 })),
      errorName(() => DOMMatrix.fromMatrix({ d: 1, m22: 5 })),
      errorName(() => DOMMatrix.fromMatrix({ e: 0, m41: 1 })),
      errorName(() => DOMMatrix.fromMatrix({ f: 0, m42: 1 })),
      errorName(() => new DOMMatrix().multiply({ a: 1, m11: 2 })),
      errorName(() => new DOMMatrix().preMultiplySelf({ a: 1, m11: 2 })),
    ];
    const allowedConflicts = [
      errorName(() => DOMMatrix.fromMatrix({ a: NaN, m11: NaN })),
      errorName(() => DOMMatrix.fromMatrix({ a: 0, m11: -0 })),
    ];

    const rotated3D = new DOMMatrix().rotateSelf(30, 45, 60);
    const rotatedOne = new DOMMatrix().rotateSelf(30);
    const rotatedExpected = new DOMMatrix().rotate(30);

    const translated = new DOMMatrix().setMatrixValue("translate(10px, 20px)");
    const translatedScaled = new DOMMatrix().setMatrixValue("translate(10px) scale(2)");
    const rotated45 = new DOMMatrix().setMatrixValue("rotate(45deg)");
    const unchanged = new DOMMatrix([2, 0, 0, 2, 3, 4]);
    const invalidSet = errorName(() => unchanged.setMatrixValue("bogus(1)"));
    const none = new DOMMatrix([2, 0, 0, 2, 3, 4]).setMatrixValue("none");

    const tiny = new DOMMatrix([1 + 1e-10, 0, 0, 1, 0, 0]).isIdentity;
    const exact = new DOMMatrix([1, 0, 0, 1, 0, 0]).isIdentity;

    const fromFloat32 = DOMMatrix.fromFloat32Array as (value: unknown) => DOMMatrix;
    const fromFloat64 = DOMMatrix.fromFloat64Array as (value: unknown) => DOMMatrix;
    const plainFloat32 = errorName(() => fromFloat32([1, 0, 0, 1, 5, 6]));
    const wrongFloat32 = errorName(() => fromFloat32(new Float64Array(6)));
    const wrongFloat64 = errorName(() => fromFloat64(new Float32Array(6)));

    return {
      fromMatrix: [
        fromMatrix2D.is2D,
        fromMatrix2D.toString(),
        fromMatrixReadOnly2D.is2D,
        fromMatrixCopy.is2D,
        fromMatrixEmpty.is2D,
      ],
      generator: [generator.a, generator.e, generator.f, generator.is2D],
      plainObject: errorName(() => Reflect.construct(DOMMatrix, [{ a: 2 }])),
      nullValue: errorName(() => Reflect.construct(DOMMatrix, [null])),
      conflicts,
      allowedConflicts,
      rotate3D: [
        round(rotated3D.m11),
        round(rotated3D.m12),
        round(rotated3D.m13),
        round(rotated3D.m21),
        round(rotated3D.m22),
        round(rotated3D.m23),
        round(rotated3D.m31),
        round(rotated3D.m32),
        round(rotated3D.m33),
        rotated3D.is2D,
      ],
      rotateOneDiff: Math.max(
        Math.abs(rotatedOne.a - rotatedExpected.a),
        Math.abs(rotatedOne.b - rotatedExpected.b),
        Math.abs(rotatedOne.c - rotatedExpected.c),
        Math.abs(rotatedOne.d - rotatedExpected.d),
      ),
      rotateOneIs2D: rotatedOne.is2D,
      translate: [translated.a, translated.e, translated.f, translated.is2D],
      translateScale: [translatedScaled.a, translatedScaled.e, translatedScaled.is2D],
      rotate45: [round(rotated45.a), round(rotated45.b)],
      invalidSet,
      unchanged: [unchanged.a, unchanged.e],
      none: [none.a, none.e, none.is2D],
      tiny,
      exact,
      plainFloat32,
      wrongFloat32,
      wrongFloat64,
    };
  });

  expect(result.fromMatrix).toEqual([true, "matrix(2, 0, 0, 3, 0, 0)", true, true, true]);
  expect(result.generator).toEqual([1, 5, 6, true]);
  expect(result.plainObject).toBe("SyntaxError");
  expect(result.nullValue).toBe("SyntaxError");
  expect(result.conflicts).toEqual(Array(8).fill("TypeError"));
  expect(result.allowedConflicts).toEqual(["ok", "ok"]);
  expect(result.rotate3D).toEqual([
    0.353553,
    0.612372,
    -0.707107,
    -0.573223,
    0.739199,
    0.353553,
    0.739199,
    0.28033,
    0.612372,
    false,
  ]);
  expect(result.rotateOneDiff).toBeLessThan(1e-9);
  expect(result.rotateOneIs2D).toBe(true);
  expect(result.translate).toEqual([1, 10, 20, true]);
  expect(result.translateScale).toEqual([2, 10, true]);
  expect(result.rotate45).toEqual([0.707107, 0.707107]);
  expect(result.invalidSet).toBe("SyntaxError");
  expect(result.unchanged).toEqual([2, 3]);
  expect(result.none).toEqual([1, 0, true]);
  expect(result.tiny).toBe(false);
  expect(result.exact).toBe(true);
  expect(result.plainFloat32).toBe("TypeError");
  expect(result.wrongFloat32).toBe("TypeError");
  expect(result.wrongFloat64).toBe("TypeError");
}, 60_000);

test("DOMMatrix keeps 2D inverses, validates stringification, and composes rotate", async ({
  page,
}) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const matrix = new DOMMatrix([2, 0, 0, 2, 10, 20]);
    const inverse = matrix.inverse();
    const singular = new DOMMatrix([0, 0, 0, 0, 0, 0]).inverse();
    let stringifier = "";
    try {
      String(new DOMMatrix([1, 0, 0, 1, 0, NaN]));
    } catch (error) {
      stringifier = (error as { name?: string }).name || "";
    }
    const scaled = new DOMMatrix().scale(2, 2, 1, 10, 0, 0);
    const rotated = new DOMMatrix().rotate(180, 180, 90);
    const expected = new DOMMatrix().rotate(0, 0, -90);
    return {
      inverseIs2D: inverse.is2D,
      inverseM33: inverse.m33,
      singularIs2D: singular.is2D,
      singularIsIdentity: singular.isIdentity,
      stringifier,
      scaledE: scaled.e,
      rotateDiff: Math.max(
        Math.abs(rotated.a - expected.a),
        Math.abs(rotated.b - expected.b),
        Math.abs(rotated.c - expected.c),
        Math.abs(rotated.d - expected.d),
        Math.abs(rotated.e - expected.e),
        Math.abs(rotated.f - expected.f),
      ),
    };
  });
  expect(result).toMatchObject({
    inverseIs2D: true,
    inverseM33: 1,
    singularIs2D: false,
    singularIsIdentity: false,
    stringifier: "InvalidStateError",
    scaledE: -10,
  });
  expect(result.rotateDiff).toBeLessThan(1e-9);
}, 60_000);
