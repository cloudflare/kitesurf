// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Khronos WebGL 1.0 §5.14.8 and WebGL 2.0 §3.7.6 TypedArray rules for texture uploads.

import { WEBGL1_CONSTANTS, WEBGL2_CONSTANTS } from "./webgl-constants.js";

const C1 = WEBGL1_CONSTANTS;
const C2 = WEBGL2_CONSTANTS;

// OES_texture_half_float's type enum, absent from the core constant tables.
const HALF_FLOAT_OES = 0x8d61;

// Khronos CTS accepts Uint8ClampedArray for UNSIGNED_BYTE in both WebGL 1 and WebGL 2.
const UNSIGNED_BYTE_VIEWS: readonly string[] = ["Uint8Array", "Uint8ClampedArray"];
const UNSIGNED_BYTE_WEBGL2_VIEWS: readonly string[] = UNSIGNED_BYTE_VIEWS;
const HALF_FLOAT_VIEWS: readonly string[] = ["Uint16Array", "Float16Array"];

// Accepted view names per GL type; FLOAT_32_UNSIGNED_INT_24_8_REV admits no view.
const VIEWS_BY_TYPE: ReadonlyMap<number, readonly string[]> = new Map<
  number,
  readonly string[]
>([
  [C1.BYTE, ["Int8Array"]],
  [C1.SHORT, ["Int16Array"]],
  [C1.UNSIGNED_SHORT, ["Uint16Array"]],
  [C1.INT, ["Int32Array"]],
  [C1.UNSIGNED_INT, ["Uint32Array"]],
  [C1.FLOAT, ["Float32Array"]],
  [C2.HALF_FLOAT, HALF_FLOAT_VIEWS],
  [HALF_FLOAT_OES, HALF_FLOAT_VIEWS],
  [C1.UNSIGNED_SHORT_5_6_5, ["Uint16Array"]],
  [C1.UNSIGNED_SHORT_4_4_4_4, ["Uint16Array"]],
  [C1.UNSIGNED_SHORT_5_5_5_1, ["Uint16Array"]],
  [C2.UNSIGNED_INT_2_10_10_10_REV, ["Uint32Array"]],
  [C2.UNSIGNED_INT_10F_11F_11F_REV, ["Uint32Array"]],
  [C2.UNSIGNED_INT_5_9_9_9_REV, ["Uint32Array"]],
  [C2.UNSIGNED_INT_24_8, ["Uint32Array"]],
  [C2.FLOAT_32_UNSIGNED_INT_24_8_REV, []],
]);

const VIEW_NAMES: ReadonlySet<string> = new Set([
  "Uint8Array",
  "Uint8ClampedArray",
  "Int8Array",
  "Uint16Array",
  "Int16Array",
  "Uint32Array",
  "Int32Array",
  "Float32Array",
  "Float16Array",
  "DataView",
]);

function viewTypeName(data: unknown): string | null {
  if (typeof data !== "object" || data === null) return null;
  try {
    if (data instanceof Uint8Array) return "Uint8Array";
    if (data instanceof Uint8ClampedArray) return "Uint8ClampedArray";
    if (data instanceof Int8Array) return "Int8Array";
    if (data instanceof Uint16Array) return "Uint16Array";
    if (data instanceof Int16Array) return "Int16Array";
    if (data instanceof Uint32Array) return "Uint32Array";
    if (data instanceof Int32Array) return "Int32Array";
    if (data instanceof Float32Array) return "Float32Array";
    if (data instanceof DataView) return "DataView";
  } catch {
    // A proxy trap may throw; fall through to the tag check below.
  }
  let tag = "";
  try {
    tag = Object.prototype.toString.call(data);
  } catch {
    return null;
  }
  if (tag.startsWith("[object ") && tag.endsWith("]")) {
    const name = tag.slice(8, -1);
    if (VIEW_NAMES.has(name)) return name;
  }
  try {
    const ctor: unknown = Reflect.get(data, "constructor");
    const name: unknown =
      typeof ctor === "function" || (typeof ctor === "object" && ctor !== null)
        ? Reflect.get(ctor, "name")
        : null;
    return name === "Float16Array" ? "Float16Array" : null;
  } catch {
    return null;
  }
}

export function viewMatchesGlType(data: unknown, glType: number, webgl2: boolean): boolean {
  let accepted: readonly string[] | undefined;
  if (glType === C1.UNSIGNED_BYTE) {
    accepted = webgl2 ? UNSIGNED_BYTE_WEBGL2_VIEWS : UNSIGNED_BYTE_VIEWS;
  } else {
    accepted = VIEWS_BY_TYPE.get(glType);
  }
  // Unknown enums pass through so Rust reports INVALID_ENUM, not INVALID_OPERATION.
  if (accepted === undefined) return true;
  if (accepted.length === 0) return false;
  const name = viewTypeName(data);
  return name !== null && accepted.includes(name);
}

export function elementBytesForGlType(glType: number): number {
  switch (glType) {
    case C1.BYTE:
    case C1.UNSIGNED_BYTE:
      return 1;
    case C1.SHORT:
    case C1.UNSIGNED_SHORT:
    case C2.HALF_FLOAT:
    case HALF_FLOAT_OES:
    case C1.UNSIGNED_SHORT_5_6_5:
    case C1.UNSIGNED_SHORT_4_4_4_4:
    case C1.UNSIGNED_SHORT_5_5_5_1:
      return 2;
    case C1.INT:
    case C1.UNSIGNED_INT:
    case C1.FLOAT:
    case C2.UNSIGNED_INT_2_10_10_10_REV:
    case C2.UNSIGNED_INT_10F_11F_11F_REV:
    case C2.UNSIGNED_INT_5_9_9_9_REV:
    case C2.UNSIGNED_INT_24_8:
      return 4;
    default:
      // Unknown and view-less types report 0 bytes so callers never scale by a guess.
      return 0;
  }
}
