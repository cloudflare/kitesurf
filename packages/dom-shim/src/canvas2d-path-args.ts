// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebIDL argument conversion for DOMMatrix2DInit and roundRect radii.

import { allFinite, isRecord, unrestrictedDouble } from "./canvas2d-shared.js";

// DOMMatrix2DInit carries both the short and long member names; supplying
// both with different values is a TypeError, as the dictionary conversion
// requires.
const MATRIX2D_ALIASES: ReadonlyArray<readonly [string, string]> = [
  ["a", "m11"],
  ["b", "m12"],
  ["c", "m21"],
  ["d", "m22"],
  ["e", "m41"],
  ["f", "m42"],
];

// The 2D matrix a DOMMatrix2DInit describes: each short member wins over its
// long alias, an absent member keeps the identity default.
export function parseMatrix2DInit(transform: unknown): number[] {
  const defaults = [1, 0, 0, 1, 0, 0];
  if (transform === undefined || transform === null) return defaults;
  // A function is an object for WebIDL dictionary conversion.
  if (typeof transform !== "object" && typeof transform !== "function") {
    throw new TypeError("transform must be a DOMMatrix2DInit");
  }
  const out: number[] = [];
  for (let i = 0; i < MATRIX2D_ALIASES.length; i++) {
    const alias = MATRIX2D_ALIASES[i];
    if (alias === undefined) continue;
    const shortRaw = Reflect.get(transform, alias[0]);
    const longRaw = Reflect.get(transform, alias[1]);
    const shortVal = shortRaw !== undefined ? unrestrictedDouble(shortRaw) : undefined;
    const longVal = longRaw !== undefined ? unrestrictedDouble(longRaw) : undefined;
    if (
      shortVal !== undefined &&
      longVal !== undefined &&
      shortVal !== longVal &&
      !(Number.isNaN(shortVal) && Number.isNaN(longVal))
    ) {
      throw new TypeError("conflicting matrix members");
    }
    out.push(shortVal ?? longVal ?? defaults[i] ?? 0);
  }
  return out;
}

// WebIDL consumes the sequence before the algorithm body runs, so a hostile
// iterator cannot run for longer than this before the RangeError.
const MAX_RADII_SEQUENCE = 1024;

function convertRadius(value: unknown): { x: number; y: number } {
  // WebIDL `(unrestricted double or DOMPointInit)`: null and undefined are the
  // default DOMPointInit, whose members both default to 0.
  if (value === undefined || value === null) return { x: 0, y: 0 };
  if (typeof value === "object" || typeof value === "function") {
    const rawX = Reflect.get(value, "x");
    const rawY = Reflect.get(value, "y");
    return {
      x: rawX === undefined ? 0 : unrestrictedDouble(rawX),
      y: rawY === undefined ? 0 : unrestrictedDouble(rawY),
    };
  }
  const n = unrestrictedDouble(value);
  return { x: n, y: n };
}

function convertRadiiList(radii: unknown): { x: number; y: number }[] {
  if (radii === undefined || radii === null) return [convertRadius(radii)];
  if (typeof radii !== "object" && typeof radii !== "function") {
    return [convertRadius(radii)];
  }
  const iterator: unknown = Reflect.get(radii, Symbol.iterator);
  if (typeof iterator !== "function") return [convertRadius(radii)];
  const source = Reflect.apply(iterator, radii, []) as unknown;
  if (!isRecord(source)) throw new TypeError("roundRect: radii is not iterable");
  const next = Reflect.get(source, "next");
  if (typeof next !== "function") throw new TypeError("roundRect: radii is not iterable");
  const raw: unknown[] = [];
  for (;;) {
    if (raw.length > MAX_RADII_SEQUENCE) {
      throw new RangeError("roundRect: 1 to 4 radii required");
    }
    const step: unknown = Reflect.apply(next, source, []);
    if (!isRecord(step)) throw new TypeError("roundRect: radii iterator returned a non-object");
    if (Reflect.get(step, "done") === true) break;
    raw.push(Reflect.get(step, "value"));
  }
  return raw.map(convertRadius);
}

export function parseRoundRectRadii(
  x: unknown,
  y: unknown,
  w: unknown,
  h: unknown,
  radii?: unknown,
): number[] | null {
  const origin = [
    unrestrictedDouble(x),
    unrestrictedDouble(y),
    unrestrictedDouble(w),
    unrestrictedDouble(h),
  ];
  // WebIDL converts every argument before the method body runs, so a BigInt
  // radius throws even when the origin rectangle is already non-finite.
  const converted = convertRadiiList(radii);
  if (!allFinite(origin)) return null;
  if (converted.length < 1 || converted.length > 4) {
    throw new RangeError("roundRect: 1 to 4 radii required");
  }
  for (const { x: rx, y: ry } of converted) {
    // A non-finite radius aborts before later radii are checked for negativity.
    if (!Number.isFinite(rx) || !Number.isFinite(ry)) return null;
    if (rx < 0 || ry < 0) throw new RangeError("roundRect: negative radius");
  }
  const [r0, r1, r2] = converted;
  if (r0 === undefined) throw new RangeError("roundRect: 1 to 4 radii required");
  const second = r1 ?? r0;
  const third = r2 ?? r0;
  let corners: { x: number; y: number }[];
  if (converted.length === 1) corners = [r0, r0, r0, r0];
  else if (converted.length === 2) corners = [r0, second, r0, second];
  else if (converted.length === 3) corners = [r0, second, third, second];
  else corners = converted;
  for (let i = 0; i < 4; i++) {
    const corner = corners[i];
    if (corner === undefined) continue;
    origin.push(corner.x, corner.y);
  }
  return origin;
}
