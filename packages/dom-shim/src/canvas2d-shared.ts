// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared Canvas 2D conversions, errors, pixel bytes and backing map.

import { ksGlobal } from "./state.js";

export const MAX_IMAGE_DATA_PIXELS = 4096 * 4096;
export type Float16Pixels = { readonly length: number; [index: number]: number };
export const offscreenBackings = new WeakMap<object, object>();

// Captured at shim init: page code can replace globalThis.DOMException with a
// class that drops the name, hiding SecurityError from its caller.
const CanvasDOMException = ksGlobal.DOMException;

export function isRecord(v: unknown): v is Record<string, unknown> {
  return typeof v === "object" && v !== null;
}

// WebIDL `unrestricted double`: BigInt and Symbol are TypeErrors; other
// non-numeric values become NaN and the caller decides whether to ignore them.
export function unrestrictedDouble(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("expected a number");
  }
  return Number(value);
}

// Non-finite path and rectangle calls are ignored before negative-radius checks,
// and the renderer drops a batch that JSON turned non-finite values into null in.
export function allFinite(values: number[]): boolean {
  for (let i = 0; i < values.length; i++) {
    if (!Number.isFinite(values[i])) return false;
  }
  return true;
}

export function domExc(message: string, name: string): Error {
  try {
    return new CanvasDOMException(message, name);
  } catch {
    return Object.assign(new Error(message), { name });
  }
}

// `rgba-float16` data is not a byte array, so it is identified by shape: an
// indexable object with a length that is not a Uint8ClampedArray.
function isFloat16Pixels(value: unknown): value is Float16Pixels {
  return (
    typeof value === "object" &&
    value !== null &&
    !(value instanceof Uint8ClampedArray) &&
    typeof Reflect.get(value, "length") === "number"
  );
}

// ImageData components as unorm8 bytes. Float16 components are 0..1, and a
// Uint8ClampedArray assignment clamps and rounds them to the surface range.
export function imageDataBytes(image: {
  width: number;
  height: number;
  data: unknown;
}): Uint8ClampedArray {
  const data = image.data;
  if (data instanceof Uint8ClampedArray) return data;
  const bytes = new Uint8ClampedArray(image.width * image.height * 4);
  if (isFloat16Pixels(data)) {
    const count = Math.min(bytes.length, data.length);
    for (let i = 0; i < count; i++) bytes[i] = (data[i] ?? 0) * 255;
  }
  return bytes;
}
