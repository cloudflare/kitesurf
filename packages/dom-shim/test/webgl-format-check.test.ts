// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Khronos WebGL 1.0 §5.14.8 and WebGL 2.0 §3.7.6 require a matching TypedArray for uploads.

import { describe, expect, it } from "vitest";
import { WEBGL1_CONSTANTS, WEBGL2_CONSTANTS } from "../src/webgl-constants.js";
import { elementBytesForGlType, viewMatchesGlType } from "../src/webgl-format-check.js";

const C1 = WEBGL1_CONSTANTS;
const C2 = WEBGL2_CONSTANTS;
const HALF_FLOAT_OES = 0x8d61;

type ViewCase = { readonly name: string; readonly glType: number; readonly view: ArrayBufferView };

const matchingCases: readonly ViewCase[] = [
  { name: "UNSIGNED_BYTE", glType: C1.UNSIGNED_BYTE, view: new Uint8Array(4) },
  { name: "BYTE", glType: C1.BYTE, view: new Int8Array(4) },
  { name: "UNSIGNED_SHORT", glType: C1.UNSIGNED_SHORT, view: new Uint16Array(4) },
  { name: "SHORT", glType: C1.SHORT, view: new Int16Array(4) },
  { name: "UNSIGNED_INT", glType: C1.UNSIGNED_INT, view: new Uint32Array(4) },
  { name: "INT", glType: C1.INT, view: new Int32Array(4) },
  { name: "FLOAT", glType: C1.FLOAT, view: new Float32Array(4) },
  { name: "HALF_FLOAT", glType: C2.HALF_FLOAT, view: new Uint16Array(4) },
  { name: "HALF_FLOAT_OES", glType: HALF_FLOAT_OES, view: new Uint16Array(4) },
  { name: "UNSIGNED_SHORT_5_6_5", glType: C1.UNSIGNED_SHORT_5_6_5, view: new Uint16Array(4) },
  { name: "UNSIGNED_SHORT_4_4_4_4", glType: C1.UNSIGNED_SHORT_4_4_4_4, view: new Uint16Array(4) },
  { name: "UNSIGNED_SHORT_5_5_5_1", glType: C1.UNSIGNED_SHORT_5_5_5_1, view: new Uint16Array(4) },
  {
    name: "UNSIGNED_INT_2_10_10_10_REV",
    glType: C2.UNSIGNED_INT_2_10_10_10_REV,
    view: new Uint32Array(4),
  },
  {
    name: "UNSIGNED_INT_10F_11F_11F_REV",
    glType: C2.UNSIGNED_INT_10F_11F_11F_REV,
    view: new Uint32Array(4),
  },
  {
    name: "UNSIGNED_INT_5_9_9_9_REV",
    glType: C2.UNSIGNED_INT_5_9_9_9_REV,
    view: new Uint32Array(4),
  },
  { name: "UNSIGNED_INT_24_8", glType: C2.UNSIGNED_INT_24_8, view: new Uint32Array(4) },
];

const mismatchCases: readonly ViewCase[] = [
  { name: "UNSIGNED_BYTE/Int8Array", glType: C1.UNSIGNED_BYTE, view: new Int8Array(4) },
  { name: "UNSIGNED_BYTE/Uint16Array", glType: C1.UNSIGNED_BYTE, view: new Uint16Array(4) },
  { name: "UNSIGNED_BYTE/Float32Array", glType: C1.UNSIGNED_BYTE, view: new Float32Array(4) },
  { name: "BYTE/Uint8Array", glType: C1.BYTE, view: new Uint8Array(4) },
  { name: "BYTE/Int16Array", glType: C1.BYTE, view: new Int16Array(4) },
  { name: "UNSIGNED_SHORT/Uint8Array", glType: C1.UNSIGNED_SHORT, view: new Uint8Array(4) },
  { name: "UNSIGNED_SHORT/Int16Array", glType: C1.UNSIGNED_SHORT, view: new Int16Array(4) },
  { name: "SHORT/Uint16Array", glType: C1.SHORT, view: new Uint16Array(4) },
  { name: "SHORT/Int8Array", glType: C1.SHORT, view: new Int8Array(4) },
  { name: "UNSIGNED_INT/Int32Array", glType: C1.UNSIGNED_INT, view: new Int32Array(4) },
  { name: "UNSIGNED_INT/Uint16Array", glType: C1.UNSIGNED_INT, view: new Uint16Array(4) },
  { name: "INT/Uint32Array", glType: C1.INT, view: new Uint32Array(4) },
  { name: "INT/Int16Array", glType: C1.INT, view: new Int16Array(4) },
  { name: "FLOAT/Uint32Array", glType: C1.FLOAT, view: new Uint32Array(4) },
  { name: "FLOAT/Float64Array", glType: C1.FLOAT, view: new Float64Array(4) },
  { name: "HALF_FLOAT/Uint8Array", glType: C2.HALF_FLOAT, view: new Uint8Array(4) },
  { name: "HALF_FLOAT/Float32Array", glType: C2.HALF_FLOAT, view: new Float32Array(4) },
  { name: "HALF_FLOAT_OES/Float32Array", glType: HALF_FLOAT_OES, view: new Float32Array(4) },
  {
    name: "UNSIGNED_SHORT_5_6_5/Uint32Array",
    glType: C1.UNSIGNED_SHORT_5_6_5,
    view: new Uint32Array(4),
  },
  {
    name: "UNSIGNED_SHORT_4_4_4_4/Uint8Array",
    glType: C1.UNSIGNED_SHORT_4_4_4_4,
    view: new Uint8Array(4),
  },
  {
    name: "UNSIGNED_SHORT_5_5_5_1/Int16Array",
    glType: C1.UNSIGNED_SHORT_5_5_5_1,
    view: new Int16Array(4),
  },
  {
    name: "UNSIGNED_INT_2_10_10_10_REV/Int32Array",
    glType: C2.UNSIGNED_INT_2_10_10_10_REV,
    view: new Int32Array(4),
  },
  {
    name: "UNSIGNED_INT_10F_11F_11F_REV/Uint16Array",
    glType: C2.UNSIGNED_INT_10F_11F_11F_REV,
    view: new Uint16Array(4),
  },
  {
    name: "UNSIGNED_INT_5_9_9_9_REV/Float32Array",
    glType: C2.UNSIGNED_INT_5_9_9_9_REV,
    view: new Float32Array(4),
  },
  {
    name: "UNSIGNED_INT_24_8/Int32Array",
    glType: C2.UNSIGNED_INT_24_8,
    view: new Int32Array(4),
  },
];

const knownTextureTypes: readonly number[] = [
  C1.UNSIGNED_BYTE,
  C1.BYTE,
  C1.UNSIGNED_SHORT,
  C1.SHORT,
  C1.UNSIGNED_INT,
  C1.INT,
  C1.FLOAT,
  C2.HALF_FLOAT,
  HALF_FLOAT_OES,
  C1.UNSIGNED_SHORT_5_6_5,
  C1.UNSIGNED_SHORT_4_4_4_4,
  C1.UNSIGNED_SHORT_5_5_5_1,
  C2.UNSIGNED_INT_2_10_10_10_REV,
  C2.UNSIGNED_INT_10F_11F_11F_REV,
  C2.UNSIGNED_INT_5_9_9_9_REV,
  C2.UNSIGNED_INT_24_8,
  C2.FLOAT_32_UNSIGNED_INT_24_8_REV,
];

const byteWidthCases: ReadonlyArray<{ readonly glType: number; readonly bytes: number }> = [
  { glType: C1.BYTE, bytes: 1 },
  { glType: C1.UNSIGNED_BYTE, bytes: 1 },
  { glType: C1.SHORT, bytes: 2 },
  { glType: C1.UNSIGNED_SHORT, bytes: 2 },
  { glType: C2.HALF_FLOAT, bytes: 2 },
  { glType: HALF_FLOAT_OES, bytes: 2 },
  { glType: C1.UNSIGNED_SHORT_5_6_5, bytes: 2 },
  { glType: C1.UNSIGNED_SHORT_4_4_4_4, bytes: 2 },
  { glType: C1.UNSIGNED_SHORT_5_5_5_1, bytes: 2 },
  { glType: C1.INT, bytes: 4 },
  { glType: C1.UNSIGNED_INT, bytes: 4 },
  { glType: C1.FLOAT, bytes: 4 },
  { glType: C2.UNSIGNED_INT_2_10_10_10_REV, bytes: 4 },
  { glType: C2.UNSIGNED_INT_10F_11F_11F_REV, bytes: 4 },
  { glType: C2.UNSIGNED_INT_5_9_9_9_REV, bytes: 4 },
  { glType: C2.UNSIGNED_INT_24_8, bytes: 4 },
];

function makeFloat16View(): unknown {
  const ctor: unknown = Reflect.get(globalThis, "Float16Array");
  if (typeof ctor !== "function") return null;
  return Reflect.construct(ctor, [4]);
}

describe("viewMatchesGlType", () => {
  for (const { name, glType, view } of matchingCases) {
    it(`accepts ${name} with its matching typed array`, () => {
      expect(viewMatchesGlType(view, glType, false)).toBe(true);
      expect(viewMatchesGlType(view, glType, true)).toBe(true);
    });
  }

  for (const { name, glType, view } of mismatchCases) {
    it(`rejects ${name}`, () => {
      expect(viewMatchesGlType(view, glType, false)).toBe(false);
      expect(viewMatchesGlType(view, glType, true)).toBe(false);
    });
  }

  it("accepts Uint8ClampedArray for UNSIGNED_BYTE in WebGL 1 and WebGL 2", () => {
    const view = new Uint8ClampedArray(4);
    expect(viewMatchesGlType(view, C1.UNSIGNED_BYTE, true)).toBe(true);
    expect(viewMatchesGlType(view, C1.UNSIGNED_BYTE, false)).toBe(true);
    expect(viewMatchesGlType(view, C1.BYTE, true)).toBe(false);
    expect(viewMatchesGlType(view, C1.BYTE, false)).toBe(false);
    for (const rejected of [
      new Float32Array(4),
      new Int8Array(4),
      new Uint16Array(4),
      new DataView(new ArrayBuffer(16)),
    ]) {
      expect(viewMatchesGlType(rejected, C1.UNSIGNED_BYTE, false)).toBe(false);
      expect(viewMatchesGlType(rejected, C1.UNSIGNED_BYTE, true)).toBe(false);
    }
  });

  it("accepts Float16Array for HALF_FLOAT and HALF_FLOAT_OES when available", () => {
    const view = makeFloat16View();
    if (view === null) return;
    expect(viewMatchesGlType(view, C2.HALF_FLOAT, true)).toBe(true);
    expect(viewMatchesGlType(view, C2.HALF_FLOAT, false)).toBe(true);
    expect(viewMatchesGlType(view, HALF_FLOAT_OES, true)).toBe(true);
    expect(viewMatchesGlType(view, C1.UNSIGNED_SHORT, true)).toBe(false);
  });

  it("detects cross-realm typed arrays through their object tag", () => {
    const tagged = { [Symbol.toStringTag]: "Uint8Array" };
    expect(viewMatchesGlType(tagged, C1.UNSIGNED_BYTE, true)).toBe(true);
    const taggedDataView = { [Symbol.toStringTag]: "DataView" };
    expect(viewMatchesGlType(taggedDataView, C1.UNSIGNED_BYTE, true)).toBe(false);
  });

  it("detects Float16Array by constructor name when the tag is generic", () => {
    const named = { constructor: { name: "Float16Array" } };
    expect(viewMatchesGlType(named, C2.HALF_FLOAT, true)).toBe(true);
  });

  for (const glType of knownTextureTypes) {
    it(`rejects DataView for ${glType.toString(16)}`, () => {
      const view = new DataView(new ArrayBuffer(16));
      expect(viewMatchesGlType(view, glType, false)).toBe(false);
      expect(viewMatchesGlType(view, glType, true)).toBe(false);
    });
  }

  it("rejects FLOAT_32_UNSIGNED_INT_24_8_REV for every ArrayBufferView", () => {
    const glType = C2.FLOAT_32_UNSIGNED_INT_24_8_REV;
    const views: ArrayBufferView[] = [
      new Uint32Array(4),
      new Float32Array(4),
      new Uint8Array(4),
      new DataView(new ArrayBuffer(16)),
    ];
    for (const view of views) {
      expect(viewMatchesGlType(view, glType, false)).toBe(false);
      expect(viewMatchesGlType(view, glType, true)).toBe(false);
    }
  });

  it("rejects non-view and null values for known texture types", () => {
    for (const data of [null, undefined, {}, [], 0, "Uint8Array"]) {
      expect(viewMatchesGlType(data, C1.UNSIGNED_BYTE, true)).toBe(false);
    }
  });

  it("passes unknown GL enums through so Rust can report INVALID_ENUM", () => {
    expect(viewMatchesGlType(new Uint8Array(4), 0x1234, false)).toBe(true);
    expect(viewMatchesGlType(new Int32Array(4), 0x1234, true)).toBe(true);
    expect(viewMatchesGlType(new DataView(new ArrayBuffer(16)), 0x1234, true)).toBe(true);
  });
});

describe("elementBytesForGlType", () => {
  for (const { glType, bytes } of byteWidthCases) {
    it(`reports ${bytes} bytes for 0x${glType.toString(16)}`, () => {
      expect(elementBytesForGlType(glType)).toBe(bytes);
    });
  }

  it("reports 0 bytes for view-less and unknown types", () => {
    expect(elementBytesForGlType(C2.FLOAT_32_UNSIGNED_INT_24_8_REV)).toBe(0);
    expect(elementBytesForGlType(0x1234)).toBe(0);
  });
});
