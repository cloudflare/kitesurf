// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  DOMMatrix,
  DOMMatrixReadOnly,
  DOMPoint,
  DOMPointReadOnly,
  DOMQuad,
  finalizeGeometryInterfaces,
} from "../src/geometry.js";
import { DOMRect } from "../src/element/rect.js";
import type { WebIdlInterface, WebIdlRuntimeInterface } from "../src/idl/model.js";
import { WEBIDL_MODEL } from "../src/idl/model.generated.js";
import { WEBIDL_RUNTIME } from "../src/idl/runtime.generated.js";

finalizeGeometryInterfaces();

type GeometryName = "DOMPointReadOnly" | "DOMPoint" | "DOMQuad" | "DOMMatrixReadOnly" | "DOMMatrix";

type InterfaceObject = Function & { readonly prototype: object };

const GEOMETRY_CLASSES: Readonly<Record<GeometryName, InterfaceObject>> = {
  DOMPointReadOnly,
  DOMPoint,
  DOMQuad,
  DOMMatrixReadOnly,
  DOMMatrix,
};

const GEOMETRY_NAMES = Object.keys(GEOMETRY_CLASSES) as GeometryName[];

function classFor(name: string): InterfaceObject {
  return GEOMETRY_CLASSES[name as GeometryName];
}

function domExceptionName(run: () => unknown): string | undefined {
  try {
    run();
  } catch (error) {
    return error instanceof Error ? error.name : undefined;
  }
  return undefined;
}

const IDENTITY = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];

function expectValues(matrix: DOMMatrixReadOnly, expected: readonly number[]): void {
  const actual = matrix.toFloat64Array();
  expect(actual.length).toBe(16);
  for (const [index, value] of expected.entries()) {
    expect(actual[index]).toBeCloseTo(value, 10);
  }
}

describe("geometry WebIDL surface", () => {
  for (const name of GEOMETRY_NAMES) {
    it(`${name} matches its pinned IDL`, () => {
      const implementation = GEOMETRY_CLASSES[name];
      const model: WebIdlInterface = WEBIDL_MODEL[name];
      const runtime: WebIdlRuntimeInterface = WEBIDL_RUNTIME[name];
      const parent = model.parent === undefined ? Function.prototype : classFor(model.parent);
      const prototypeParent = model.parent === undefined ? Object.prototype : parent.prototype;

      expect(implementation.name).toBe(name);
      expect(implementation.length).toBe(model.length);
      expect(Object.getPrototypeOf(implementation)).toBe(parent);
      expect(Object.getPrototypeOf(implementation.prototype)).toBe(prototypeParent);
      expect(Object.prototype.toString.call(implementation.prototype)).toBe(`[object ${name}]`);

      for (const [attribute, idl] of Object.entries(model.attributes ?? {})) {
        const descriptor = Object.getOwnPropertyDescriptor(implementation.prototype, attribute);
        expect(descriptor, attribute).toBeDefined();
        const getter = descriptor?.get;
        const setter = descriptor?.set;
        expect(typeof getter, attribute).toBe("function");
        expect(descriptor?.enumerable, attribute).toBe(true);
        expect(setter === undefined, attribute).toBe(idl.readonly === true);
        if (getter) {
          expect(() => Reflect.apply(getter, {}, []), attribute).toThrow(TypeError);
        }
        if (setter) {
          expect(() => Reflect.apply(setter, {}, [1]), attribute).toThrow(TypeError);
        }
      }

      for (const [operation, idl] of Object.entries(model.operations ?? {})) {
        const descriptor = Object.getOwnPropertyDescriptor(implementation.prototype, operation);
        const method = descriptor?.value;
        expect(typeof method, operation).toBe("function");
        expect(descriptor?.enumerable, operation).toBe(true);
        expect(method.length, operation).toBe(runtime.methodLengths?.[operation] ?? idl.length);
        if (method) {
          expect(() => Reflect.apply(method, {}, []), operation).toThrow(TypeError);
        }
      }

      for (const [operation, idl] of Object.entries(model.staticOperations ?? {})) {
        const descriptor = Object.getOwnPropertyDescriptor(implementation, operation);
        const method = descriptor?.value;
        expect(typeof method, operation).toBe("function");
        expect(descriptor?.enumerable, operation).toBe(true);
        expect(method.length, operation).toBe(
          runtime.staticMethodLengths?.[operation] ?? idl.length,
        );
      }
    });
  }

  it("DOMPoint declares fromPoint itself instead of inheriting it", () => {
    expect(Object.hasOwn(DOMPoint, "fromPoint")).toBe(true);
    expect(Object.hasOwn(DOMPointReadOnly, "fromPoint")).toBe(true);
    expect(Object.hasOwn(DOMMatrix, "fromMatrix")).toBe(true);
    expect(Object.hasOwn(DOMMatrixReadOnly, "fromMatrix")).toBe(true);
    expect(DOMPoint.fromPoint.length).toBe(0);
    expect(DOMMatrix.fromFloat32Array.length).toBe(1);
  });

  it("grades a non-empty member surface", () => {
    expect(Object.keys(WEBIDL_MODEL.DOMMatrixReadOnly.attributes ?? {})).toHaveLength(24);
    expect(Object.keys(WEBIDL_MODEL.DOMMatrixReadOnly.operations ?? {})).toHaveLength(18);
    expect(Object.keys(WEBIDL_MODEL.DOMMatrix.attributes ?? {})).toHaveLength(22);
    expect(Object.keys(WEBIDL_MODEL.DOMMatrix.operations ?? {})).toHaveLength(12);
    expect(Object.keys(WEBIDL_MODEL.DOMQuad.attributes ?? {})).toHaveLength(4);
    expect(Object.keys(WEBIDL_MODEL.DOMPoint.attributes ?? {})).toHaveLength(4);
  });

  it("is idempotent when finalized twice", () => {
    const before = Object.getOwnPropertyDescriptor(DOMMatrix.prototype, "a")?.get;
    finalizeGeometryInterfaces();
    expect(Object.getOwnPropertyDescriptor(DOMMatrix.prototype, "a")?.get).toBe(before);
    expect(Object.prototype.toString.call(DOMPoint.prototype)).toBe("[object DOMPoint]");
  });
});

describe("DOMPoint", () => {
  it("defaults to the origin with w = 1", () => {
    for (const point of [new DOMPoint(), new DOMPointReadOnly()]) {
      expect(point.x).toBe(0);
      expect(point.y).toBe(0);
      expect(point.z).toBe(0);
      expect(point.w).toBe(1);
    }
  });

  it("constructs from coordinates and serializes them", () => {
    const point = new DOMPoint(1, 2, 3, 4);
    expect(point.toJSON()).toEqual({ x: 1, y: 2, z: 3, w: 4 });
    expect(point).toBeInstanceOf(DOMPointReadOnly);
    expect(new DOMPointReadOnly(1, 2, 3, 4).toJSON()).toEqual({ x: 1, y: 2, z: 3, w: 4 });
  });

  it("builds points from dictionaries", () => {
    expect(DOMPointReadOnly.fromPoint().toJSON()).toEqual({ x: 0, y: 0, z: 0, w: 1 });
    expect(DOMPoint.fromPoint({ x: 1, y: 2 }).toJSON()).toEqual({ x: 1, y: 2, z: 0, w: 1 });
    expect(DOMPoint.fromPoint({ x: 1, y: 2, z: 3, w: 4 }).w).toBe(4);
    expect(DOMPoint.fromPoint(new DOMPointReadOnly(5, 6, 7, 8)).toJSON()).toEqual({
      x: 5,
      y: 6,
      z: 7,
      w: 8,
    });
    const point = DOMPoint.fromPoint({ x: 1 });
    expect(point).toBeInstanceOf(DOMPoint);
    expect(DOMPointReadOnly.fromPoint({ x: 1 })).not.toBeInstanceOf(DOMPoint);
  });

  it("keeps DOMPointReadOnly immutable and DOMPoint mutable", () => {
    const readonly = new DOMPointReadOnly(1, 2, 3, 4);
    expect(Reflect.set(readonly, "x", 10)).toBe(false);
    expect(readonly.x).toBe(1);

    const mutable = new DOMPoint(1, 2, 3, 4);
    mutable.x = 10;
    mutable.y = 20;
    mutable.z = 30;
    mutable.w = 40;
    expect(mutable.toJSON()).toEqual({ x: 10, y: 20, z: 30, w: 40 });
  });

  it("transforms points through the 2D fast path", () => {
    const matrix = new DOMMatrix([2, 0, 0, 3, 10, 20]);
    expect(matrix.is2D).toBe(true);
    expect(new DOMPoint(1, 2).matrixTransform(matrix).toJSON()).toEqual({
      x: 12,
      y: 26,
      z: 0,
      w: 1,
    });
  });

  it("transforms points through the 4x4 path with a homogeneous w", () => {
    const matrix = new DOMMatrix("perspective(100px)");
    const point = new DOMPoint(0, 0, 50, 1).matrixTransform(matrix);
    expect(point.x).toBeCloseTo(0, 10);
    expect(point.z).toBeCloseTo(50, 10);
    expect(point.w).toBeCloseTo(0.5, 10);
  });

  it("rejects non-object point dictionaries", () => {
    expect(() => Reflect.apply(DOMPoint.fromPoint, DOMPoint, [5])).toThrow(TypeError);
    expect(() => DOMPointReadOnly.fromPoint(null)).not.toThrow();
  });
});

describe("DOMQuad", () => {
  it("defaults to four origin points", () => {
    const quad = new DOMQuad();
    expect([quad.p1.toJSON(), quad.p2.toJSON(), quad.p3.toJSON(), quad.p4.toJSON()]).toEqual([
      { x: 0, y: 0, z: 0, w: 1 },
      { x: 0, y: 0, z: 0, w: 1 },
      { x: 0, y: 0, z: 0, w: 1 },
      { x: 0, y: 0, z: 0, w: 1 },
    ]);
    expect(quad.getBounds()).toBeInstanceOf(DOMRect);
    expect(quad.getBounds().width).toBe(0);
  });

  it("accepts four point dictionaries", () => {
    const quad = new DOMQuad({ x: 0, y: 0 }, { x: 10, y: 0 }, { x: 10, y: 10 }, { x: 0, y: 10 });
    const bounds = quad.getBounds();
    expect(bounds.x).toBe(0);
    expect(bounds.y).toBe(0);
    expect(bounds.width).toBe(10);
    expect(bounds.height).toBe(10);
  });

  it("builds rectangles with positive and negative sizes", () => {
    const positive = DOMQuad.fromRect({ x: 10, y: 20, width: 30, height: 40 });
    expect(positive.p1.toJSON()).toEqual({ x: 10, y: 20, z: 0, w: 1 });
    expect(positive.p2.toJSON()).toEqual({ x: 40, y: 20, z: 0, w: 1 });
    expect(positive.p3.toJSON()).toEqual({ x: 40, y: 60, z: 0, w: 1 });
    expect(positive.p4.toJSON()).toEqual({ x: 10, y: 60, z: 0, w: 1 });

    const negative = DOMQuad.fromRect({ x: 10, y: 20, width: -30, height: -40 });
    const bounds = negative.getBounds();
    expect(bounds.x).toBe(-20);
    expect(bounds.y).toBe(-20);
    expect(bounds.width).toBe(30);
    expect(bounds.height).toBe(40);
  });

  it("builds quads from other quads and keeps live point references", () => {
    const source = DOMQuad.fromRect({ x: 0, y: 0, width: 10, height: 10 });
    const copy = DOMQuad.fromQuad(source);
    expect(copy.p1).not.toBe(source.p1);
    expect(copy.p1.toJSON()).toEqual(source.p1.toJSON());
    expect(DOMQuad.fromQuad().p2.toJSON()).toEqual({ x: 0, y: 0, z: 0, w: 1 });

    source.p1.x = -5;
    expect(source.getBounds().x).toBe(-5);
    expect(source.getBounds().width).toBe(15);
  });

  it("serializes all four points", () => {
    const quad = DOMQuad.fromRect({ width: 1, height: 1 });
    expect(quad.toJSON()).toEqual({
      p1: { x: 0, y: 0, z: 0, w: 1 },
      p2: { x: 1, y: 0, z: 0, w: 1 },
      p3: { x: 1, y: 1, z: 0, w: 1 },
      p4: { x: 0, y: 1, z: 0, w: 1 },
    });
  });
});

describe("DOMMatrix constructors", () => {
  it("defaults to the 2D identity", () => {
    for (const matrix of [new DOMMatrix(), new DOMMatrixReadOnly()]) {
      expectValues(matrix, IDENTITY);
      expect(matrix.is2D).toBe(true);
      expect(matrix.isIdentity).toBe(true);
    }
  });

  it("accepts six and sixteen element sequences", () => {
    const flat = new DOMMatrix([1, 2, 3, 4, 5, 6]);
    expectValues(flat, [1, 2, 0, 0, 3, 4, 0, 0, 0, 0, 1, 0, 5, 6, 0, 1]);
    expect(flat.is2D).toBe(true);
    expect(flat.isIdentity).toBe(false);

    const full = new DOMMatrix(IDENTITY);
    expectValues(full, IDENTITY);
    expect(full.is2D).toBe(false);
    expect(full.isIdentity).toBe(true);
  });

  it("parses empty, none, and matrix strings", () => {
    for (const input of ["", "none", "NONE", "  none  "]) {
      const matrix = new DOMMatrix(input);
      expectValues(matrix, IDENTITY);
      expect(matrix.is2D).toBe(true);
    }
    expectValues(
      new DOMMatrix("matrix(1, 2, 3, 4, 5, 6)"),
      [1, 2, 0, 0, 3, 4, 0, 0, 0, 0, 1, 0, 5, 6, 0, 1],
    );
    const full = new DOMMatrix("matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1)");
    expectValues(full, [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1]);
    expect(full.is2D).toBe(false);
  });

  it("parses translate, scale, and unit conversions", () => {
    expectValues(
      new DOMMatrix("translate(10px, 20px)"),
      [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 0, 1],
    );
    expectValues(
      new DOMMatrix("translate(10px)"),
      [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 0, 0, 1],
    );
    expect(new DOMMatrix("translate(1in)").e).toBeCloseTo(96, 10);
    expect(new DOMMatrix("translate(1cm)").e).toBeCloseTo(96 / 2.54, 10);
    expect(new DOMMatrix("translate(0)").e).toBe(0);

    const scaled = new DOMMatrix("scale(2)");
    expect(scaled.a).toBe(2);
    expect(scaled.d).toBe(2);
    const anisotropic = new DOMMatrix("scale(2, 3)");
    expect(anisotropic.a).toBe(2);
    expect(anisotropic.d).toBe(3);
    expect(new DOMMatrix("scale(50%)").a).toBe(0.5);
  });

  it("parses rotations, skews, and perspective", () => {
    const quarterTurn = new DOMMatrix("rotate(90deg)");
    expect(quarterTurn.is2D).toBe(true);
    expect(quarterTurn.a).toBeCloseTo(0, 10);
    expect(quarterTurn.b).toBeCloseTo(1, 10);
    expect(quarterTurn.c).toBeCloseTo(-1, 10);

    const turn = new DOMMatrix("rotate(0.25turn)");
    expect(turn.b).toBeCloseTo(1, 10);

    const rotated3d = new DOMMatrix("rotate3d(0, 0, 1, 90deg)");
    expect(rotated3d.is2D).toBe(false);
    expect(rotated3d.b).toBeCloseTo(1, 10);

    const zeroAxis = new DOMMatrix("rotate3d(0, 0, 0, 45deg)");
    expect(zeroAxis.is2D).toBe(false);
    expect(zeroAxis.isIdentity).toBe(true);
    expect(new DOMMatrix("rotateX(90deg)").is2D).toBe(false);
    expect(new DOMMatrix("rotateY(90deg)").is2D).toBe(false);

    const skew = new DOMMatrix("skew(45deg, 0deg)");
    expect(skew.b).toBeCloseTo(0, 10);
    expect(skew.c).toBeCloseTo(1, 10);

    const perspective = new DOMMatrix("perspective(500px)");
    expect(perspective.is2D).toBe(false);
    expect(perspective.m34).toBeCloseTo(-0.002, 10);
    expect(new DOMMatrix("perspective(none)").is2D).toBe(false);
  });

  it("parses translate3d and chained lists", () => {
    const translated = new DOMMatrix("translate3d(1px, 2px, 3px)");
    expect(translated.is2D).toBe(false);
    expectValues(translated, [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 1, 2, 3, 1]);

    const chained = new DOMMatrix("translate(10px, 20px) rotate(90deg) scale(2)");
    expect(chained.is2D).toBe(true);
    expect(chained.a).toBeCloseTo(0, 10);
    expect(chained.b).toBeCloseTo(2, 10);
    expect(chained.c).toBeCloseTo(-2, 10);
    expect(chained.d).toBeCloseTo(0, 10);
    expect(chained.e).toBeCloseTo(10, 10);
    expect(chained.f).toBeCloseTo(20, 10);

    expect(new DOMMatrix("/* leading */ translate(10px) /* mid */ scale(2)").a).toBe(2);
  });
});

describe("DOMMatrix immutable methods", () => {
  it("returns new matrices without mutating the receiver", () => {
    const matrix = new DOMMatrix();
    const translated = matrix.translate(10, 20);
    expect(translated).toBeInstanceOf(DOMMatrix);
    expect(translated).not.toBe(matrix);
    expect(translated.e).toBe(10);
    expect(translated.f).toBe(20);
    expect(matrix.isIdentity).toBe(true);
  });

  it("scales with an explicit origin and keeps scaleNonUniform at scaleY = 1", () => {
    const scaled = new DOMMatrix().scale(2, 2, 1, 10, 20, 0);
    expect(scaled.a).toBe(2);
    expect(scaled.e).toBe(-10);
    expect(scaled.f).toBe(-20);
    expect(scaled.transformPoint({ x: 10, y: 20 }).toJSON()).toEqual({
      x: 10,
      y: 20,
      z: 0,
      w: 1,
    });

    const uniform = new DOMMatrix().scaleNonUniform(2);
    expect(uniform.a).toBe(2);
    expect(uniform.d).toBe(1);

    const scaled3d = new DOMMatrix().scale3d(2, 10, 20, 30);
    expect(scaled3d.is2D).toBe(false);
    expect(scaled3d.m11).toBe(2);
    expect(scaled3d.m33).toBe(2);
    expect(scaled3d.e).toBe(-10);
    expect(scaled3d.m43).toBe(-30);
  });

  it("rotates around Z in 2D and through Euler angles in 3D", () => {
    const flat = new DOMMatrix().rotate(90);
    expect(flat.is2D).toBe(true);
    expect(flat.b).toBeCloseTo(1, 10);

    const spatial = new DOMMatrix().rotate(30, 45, 60);
    expect(spatial.is2D).toBe(false);
    expect(spatial.isIdentity).toBe(false);
  });

  it("rotates from a vector and around an axis", () => {
    const fromVector = new DOMMatrix().rotateFromVector(0, 1);
    expect(fromVector.is2D).toBe(true);
    expect(fromVector.b).toBeCloseTo(1, 10);
    expect(new DOMMatrix().rotateFromVector(0, 0).isIdentity).toBe(true);

    const inverted = new DOMMatrix().rotateAxisAngle(0, 0, -1, 90);
    expect(inverted.is2D).toBe(true);
    expect(inverted.b).toBeCloseTo(-1, 10);
    expect(inverted.c).toBeCloseTo(1, 10);

    expect(new DOMMatrix().rotateAxisAngle(1, 0, 0, 90).is2D).toBe(false);
    const noAxis = new DOMMatrix().rotateAxisAngle(0, 0, 0, 90);
    expect(noAxis.isIdentity).toBe(true);
    expect(noAxis.is2D).toBe(true);
  });

  it("skews, flips, and transforms points", () => {
    expect(new DOMMatrix().skewX(45).c).toBeCloseTo(1, 10);
    expect(new DOMMatrix().skewY(45).b).toBeCloseTo(1, 10);

    const flippedX = new DOMMatrix([2, 0, 0, 3, 10, 20]).flipX();
    expectValues(flippedX, [2 * -1, 0, 0, 0, 0, 3, 0, 0, 0, 0, 1, 0, 10, 20, 0, 1]);
    const flippedY = new DOMMatrix([2, 0, 0, 3, 10, 20]).flipY();
    expectValues(flippedY, [2, 0, 0, 0, 0, -3, 0, 0, 0, 0, 1, 0, 10, 20, 0, 1]);

    expect(new DOMMatrix([2, 0, 0, 3, 10, 20]).transformPoint({ x: 1, y: 2 }).toJSON()).toEqual({
      x: 12,
      y: 26,
      z: 0,
      w: 1,
    });
  });

  it("inverts 2D and 3D matrices", () => {
    const flat = new DOMMatrix([2, 0, 0, 3, 10, 20]);
    expectValues(flat.multiply(flat.inverse()), IDENTITY);

    const spatial = new DOMMatrix("rotate3d(1, 1, 1, 45deg) translate3d(10px, 20px, 30px)");
    expect(spatial.is2D).toBe(false);
    expectValues(spatial.multiply(spatial.inverse()), IDENTITY);
  });

  it("produces NaN matrices for singular input", () => {
    const singular2d = new DOMMatrix([0, 0, 0, 0, 0, 0]).inverse();
    expect(singular2d.is2D).toBe(false);
    expect(Number.isNaN(singular2d.a)).toBe(true);
    expect(Number.isNaN(singular2d.m44)).toBe(true);

    const singular3d = new DOMMatrix([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0]).inverse();
    expect(singular3d.is2D).toBe(false);
    expect(Number.isNaN(singular3d.a)).toBe(true);
  });

  it("copies values into typed arrays", () => {
    const matrix = new DOMMatrix([1, 2, 3, 4, 5, 6]);
    const float32 = matrix.toFloat32Array();
    expect(float32).toBeInstanceOf(Float32Array);
    expect(float32.length).toBe(16);
    expect(Array.from(float32)).toEqual([1, 2, 0, 0, 3, 4, 0, 0, 0, 0, 1, 0, 5, 6, 0, 1]);

    const float64 = matrix.toFloat64Array();
    expect(float64).toBeInstanceOf(Float64Array);
    expect(float64.length).toBe(16);
    expect(float64).not.toBe(matrix.toFloat64Array());
  });

  it("serializes to a string and JSON", () => {
    expect(new DOMMatrix().toString()).toBe("matrix(1, 0, 0, 1, 0, 0)");
    expect(new DOMMatrix(IDENTITY).toString()).toBe(
      "matrix3d(1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1)",
    );
    expect(new DOMMatrix([1, -0, 0, 1, 0, 0]).toString()).toBe("matrix(1, 0, 0, 1, 0, 0)");

    const json = new DOMMatrix([1, 2, 3, 4, 5, 6]).toJSON();
    expect(json).toMatchObject({
      a: 1,
      b: 2,
      c: 3,
      d: 4,
      e: 5,
      f: 6,
      is2D: true,
      isIdentity: false,
    });
    expect(json.m11).toBe(1);
    expect(json.m21).toBe(3);
    expect(json.m41).toBe(5);
    expect(json.m42).toBe(6);
    expect(json.m44).toBe(1);
    expect(Object.keys(json)).toHaveLength(24);
  });
});

describe("DOMMatrix mutable methods", () => {
  it("mutates in place and returns the receiver", () => {
    const matrix = new DOMMatrix();
    expect(matrix.translateSelf(10, 20)).toBe(matrix);
    expect(matrix.e).toBe(10);
    expect(matrix.scaleSelf(2)).toBe(matrix);
    expect(matrix.a).toBe(2);
    expect(matrix.scale3dSelf(2)).toBe(matrix);
    expect(matrix.is2D).toBe(false);
    expect(matrix.rotateSelf(10)).toBe(matrix);
    expect(matrix.rotateFromVectorSelf(0, 1)).toBe(matrix);
    expect(matrix.rotateAxisAngleSelf(0, 0, 1, 10)).toBe(matrix);
    expect(matrix.skewXSelf(10)).toBe(matrix);
    expect(matrix.skewYSelf(10)).toBe(matrix);
    expect(matrix.multiplySelf()).toBe(matrix);
    expect(matrix.preMultiplySelf()).toBe(matrix);
    expect(matrix.invertSelf()).toBe(matrix);
    expect(matrix.setMatrixValue("none")).toBe(matrix);
    expect(matrix.isIdentity).toBe(true);
  });

  it("multiplies in the documented order", () => {
    const translate = new DOMMatrix().translate(10, 0);
    const scale = new DOMMatrix().scale(2, 2);
    expect(translate.multiply(scale).e).toBe(10);
    expect(scale.multiply(translate).e).toBe(20);

    const post = new DOMMatrix().translate(10, 0).multiplySelf(scale);
    expect(post.e).toBe(10);
    const pre = new DOMMatrix().translate(10, 0).preMultiplySelf(scale);
    expect(pre.e).toBe(20);
  });

  it("inverts in place", () => {
    const matrix = new DOMMatrix([2, 0, 0, 2, 10, 20]);
    matrix.invertSelf();
    expectValues(matrix, [0.5, 0, 0, 0, 0, 0.5, 0, 0, 0, 0, 1, 0, -5, -10, 0, 1]);
  });

  it("replaces values and the is2D flag from a transform list", () => {
    const matrix = new DOMMatrix([1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 10, 20, 30, 1]);
    expect(matrix.is2D).toBe(false);
    matrix.setMatrixValue("translate(5px, 6px)");
    expect(matrix.is2D).toBe(true);
    expect(matrix.e).toBe(5);
    expect(matrix.f).toBe(6);
    expect(matrix.m43).toBe(0);
  });
});

describe("DOMMatrix statics", () => {
  it("builds matrices from dictionaries and typed arrays", () => {
    const fromDictionary = DOMMatrix.fromMatrix({ a: 2, b: 0, c: 0, d: 2, e: 1, f: 2 });
    expect(fromDictionary).toBeInstanceOf(DOMMatrix);
    expectValues(fromDictionary, [2, 0, 0, 0, 0, 2, 0, 0, 0, 0, 1, 0, 1, 2, 0, 1]);
    expect(fromDictionary.is2D).toBe(true);

    const readonly = DOMMatrixReadOnly.fromMatrix({ m11: 2 });
    expect(readonly).toBeInstanceOf(DOMMatrixReadOnly);
    expect(readonly).not.toBeInstanceOf(DOMMatrix);
    expect(readonly.a).toBe(2);

    const fromFloat32 = DOMMatrix.fromFloat32Array(new Float32Array([1, 0, 0, 1, 5, 6]));
    expect(fromFloat32.is2D).toBe(true);
    expect(fromFloat32.e).toBe(5);
    const fromFloat64 = DOMMatrix.fromFloat64Array(new Float64Array(IDENTITY));
    expect(fromFloat64.is2D).toBe(false);
    expect(fromFloat64.isIdentity).toBe(true);
    expect(DOMMatrixReadOnly.fromFloat32Array(new Float32Array(6)).is2D).toBe(true);
  });

  it("accepts NaN aliases but rejects conflicting ones", () => {
    expect(() => DOMMatrix.fromMatrix({ a: 1, m11: 2 })).toThrow(TypeError);
    expect(() => DOMMatrix.fromMatrix({ a: Number.NaN, m11: Number.NaN })).not.toThrow();
    expect(() => DOMMatrix.fromMatrix({ is2D: true, m34: 1 })).toThrow(TypeError);
    expect(() => DOMMatrix.fromMatrix({ is2D: true, m33: 2 })).toThrow(TypeError);
    expect(DOMMatrix.fromMatrix({ is2D: false, m34: 1 }).is2D).toBe(false);
  });

  it("rejects invalid sequences and typed arrays", () => {
    expect(() => new DOMMatrix([1, 2, 3])).toThrow(TypeError);
    expect(() => new DOMMatrix([])).toThrow(TypeError);
    expect(() => DOMMatrix.fromFloat32Array(new Float32Array(4))).toThrow(TypeError);
    expect(() =>
      Reflect.apply(DOMMatrix.fromFloat32Array, DOMMatrix, [[1, 0, 0, 1, 0, 0]]),
    ).toThrow(TypeError);
    expect(() => DOMMatrix.fromFloat64Array(new Float64Array(6))).not.toThrow();
  });

  it("rejects invalid transform strings", () => {
    for (const input of [
      "translate(10em)",
      "translate(50%)",
      "bogus(1)",
      "matrix(1,2,3)",
      "perspective(-10px)",
      "rotate(10px)",
      "translate(1px",
      "translate()",
      "translate(1px,)",
      "rotate(90deg) rotate(90deg",
    ]) {
      expect(
        domExceptionName(() => new DOMMatrix(input)),
        input,
      ).toBe("SyntaxError");
    }
  });

  it("rejects non-finite values in toString", () => {
    expect(domExceptionName(() => new DOMMatrix([Number.NaN, 0, 0, 1, 0, 0]).toString())).toBe(
      "InvalidStateError",
    );
    expect(
      domExceptionName(() =>
        new DOMMatrix([
          1,
          0,
          0,
          0,
          0,
          1,
          0,
          0,
          0,
          0,
          1,
          0,
          0,
          0,
          0,
          Number.POSITIVE_INFINITY,
        ]).toString(),
      ),
    ).toBe("InvalidStateError");
  });
});

describe("DOMMatrix component setters", () => {
  it("drops is2D for non-identity 3D components without restoring it", () => {
    const matrix = new DOMMatrix();
    expect(matrix.is2D).toBe(true);
    matrix.m33 = 2;
    expect(matrix.m33).toBe(2);
    expect(matrix.is2D).toBe(false);
    matrix.m33 = 1;
    expect(matrix.is2D).toBe(false);
  });

  it("writes 2D components without touching is2D", () => {
    const matrix = new DOMMatrix();
    matrix.a = 2;
    matrix.b = 3;
    matrix.c = 4;
    matrix.d = 5;
    matrix.e = 6;
    matrix.f = 7;
    expect(matrix.is2D).toBe(true);
    expectValues(matrix, [2, 3, 0, 0, 4, 5, 0, 0, 0, 0, 1, 0, 6, 7, 0, 1]);
    matrix.m13 = 0;
    matrix.m44 = 1;
    expect(matrix.is2D).toBe(true);
  });

  it("throws for foreign receivers", () => {
    const descriptor = Object.getOwnPropertyDescriptor(DOMMatrix.prototype, "m44");
    expect(descriptor?.set).toBeDefined();
    expect(() => Reflect.apply(descriptor?.set ?? (() => {}), {}, [1])).toThrow(TypeError);
  });
});
