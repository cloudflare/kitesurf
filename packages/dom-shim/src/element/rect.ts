// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements DOMRect, DOMRectReadOnly, and DOMRectList wrappers for geometry results.

import type * as Idl from "../idl/types.generated.js";

type RectState = { x: number; y: number; width: number; height: number };
const rectStates = new WeakMap<object, RectState>();
function rectState(rect: object): RectState {
  const state = rectStates.get(rect);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

// WebIDL dictionary conversion for DOMRectInit: null/undefined is the empty dictionary, any
// other primitive throws, and an absent member defaults to 0 without swallowing a NaN.
function rectInitState(other: Idl.DOMRectInit | null | undefined): RectState {
  if (other === undefined || other === null) {
    return { x: 0, y: 0, width: 0, height: 0 };
  }
  if (typeof other !== "object" && typeof other !== "function") {
    throw new TypeError("Failed to execute 'fromRect': parameter 1 is not of type 'DOMRectInit'.");
  }
  return {
    x: other.x === undefined ? 0 : Number(other.x),
    y: other.y === undefined ? 0 : Number(other.y),
    width: other.width === undefined ? 0 : Number(other.width),
    height: other.height === undefined ? 0 : Number(other.height),
  };
}

export class DOMRectReadOnly implements Idl.DOMRectReadOnly {
  constructor(x: number = 0, y: number = 0, width: number = 0, height: number = 0) {
    rectStates.set(this, {
      x: Number(x),
      y: Number(y),
      width: Number(width),
      height: Number(height),
    });
  }
  static fromRect(other?: Idl.DOMRectInit | null): DOMRectReadOnly {
    const state = rectInitState(other);
    return new this(state.x, state.y, state.width, state.height);
  }
  get x() {
    return rectState(this).x;
  }
  get y() {
    return rectState(this).y;
  }
  get width() {
    return rectState(this).width;
  }
  get height() {
    return rectState(this).height;
  }
  get top() {
    const s = rectState(this);
    return Math.min(s.y, s.y + s.height);
  }
  get right() {
    const s = rectState(this);
    return Math.max(s.x, s.x + s.width);
  }
  get bottom() {
    const s = rectState(this);
    return Math.max(s.y, s.y + s.height);
  }
  get left() {
    const s = rectState(this);
    return Math.min(s.x, s.x + s.width);
  }
  toJSON() {
    return {
      x: this.x,
      y: this.y,
      width: this.width,
      height: this.height,
      top: this.top,
      right: this.right,
      bottom: this.bottom,
      left: this.left,
    };
  }
}
export class DOMRect extends DOMRectReadOnly implements Idl.DOMRect {
  static override fromRect(other?: Idl.DOMRectInit | null): DOMRect {
    const state = rectInitState(other);
    return new this(state.x, state.y, state.width, state.height);
  }
  override get x() {
    return rectState(this).x;
  }
  override set x(v: number) {
    rectState(this).x = Number(v);
  }
  override get y() {
    return rectState(this).y;
  }
  override set y(v: number) {
    rectState(this).y = Number(v);
  }
  override get width() {
    return rectState(this).width;
  }
  override set width(v: number) {
    rectState(this).width = Number(v);
  }
  override get height() {
    return rectState(this).height;
  }
  override set height(v: number) {
    rectState(this).height = Number(v);
  }
}
function makeDomRect(x: number, y: number, w: number, h: number): DOMRect {
  return new DOMRect(x, y, w, h);
}

const DOMRectListToken = Symbol("kitesurfDOMRectList");

// WebIDL unsigned long: negative, fractional, NaN, and out-of-range indexes all normalize.
function toRectListIndex(value: number): number {
  const numeric = Number(value);
  if (!Number.isFinite(numeric) || numeric === 0) return 0;
  return Math.trunc(numeric) >>> 0;
}

export class DOMRectList implements Idl.DOMRectList {
  readonly [index: number]: Idl.DOMRect | null;
  readonly #rects: readonly Idl.DOMRect[];
  constructor(rects: readonly Idl.DOMRect[], token?: symbol) {
    if (token !== DOMRectListToken) throw new TypeError("Illegal constructor");
    this.#rects = rects;
    for (let i = 0; i < rects.length; i++) {
      Object.defineProperty(this, i, {
        value: rects[i],
        writable: false,
        enumerable: true,
        configurable: true,
      });
    }
  }
  get [Symbol.toStringTag](): string {
    return "DOMRectList";
  }
  get length() {
    return this.#rects.length;
  }
  item(index: number): Idl.DOMRect | null {
    const i = toRectListIndex(index);
    return i < this.#rects.length ? (this.#rects[i] ?? null) : null;
  }
  *[Symbol.iterator](): IterableIterator<Idl.DOMRect> {
    yield* this.#rects;
  }
}
function makeDomRectList(rects: readonly Idl.DOMRect[]): DOMRectList {
  return new DOMRectList(rects, DOMRectListToken);
}

export { makeDomRect, makeDomRectList };
