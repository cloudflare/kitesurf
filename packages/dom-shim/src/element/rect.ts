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
    return new this(other?.x ?? 0, other?.y ?? 0, other?.width ?? 0, other?.height ?? 0);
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
  static fromRect(other?: Idl.DOMRectInit | null): DOMRect {
    return new this(other?.x ?? 0, other?.y ?? 0, other?.width ?? 0, other?.height ?? 0);
  }
  get x() {
    return rectState(this).x;
  }
  set x(v: number) {
    rectState(this).x = Number(v);
  }
  get y() {
    return rectState(this).y;
  }
  set y(v: number) {
    rectState(this).y = Number(v);
  }
  get width() {
    return rectState(this).width;
  }
  set width(v: number) {
    rectState(this).width = Number(v);
  }
  get height() {
    return rectState(this).height;
  }
  set height(v: number) {
    rectState(this).height = Number(v);
  }
}
function makeDomRect(x: number, y: number, w: number, h: number): DOMRect {
  return new DOMRect(x, y, w, h);
}

const DOMRectListToken = Symbol("kitesurfDOMRectList");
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
  get length() {
    return this.#rects.length;
  }
  item(index: number) {
    return this.#rects[index] ?? null;
  }
  *[Symbol.iterator](): IterableIterator<Idl.DOMRect> {
    yield* this.#rects;
  }
}
function makeDomRectList(rects: readonly Idl.DOMRect[]): DOMRectList {
  return new DOMRectList(rects, DOMRectListToken);
}

// A layout read returns its rects as flat `x, y, width, height` numbers, because making an object
// for each in wasm costs more than the read.
function domRectListOf(numbers: readonly number[]): DOMRectList {
  const rects: DOMRect[] = [];
  for (let i = 0; i < numbers.length; i += 4) {
    rects.push(makeDomRect(numbers[i], numbers[i + 1], numbers[i + 2], numbers[i + 3]));
  }
  return makeDomRectList(rects);
}

// An empty rect, such as the caret of text that a range only touches, does not extend the bounds.
// It gives them only if all others are empty too.
function boundingRectOf(numbers: readonly number[]): DOMRect {
  let [left, top, right, bottom] = [Infinity, Infinity, -Infinity, -Infinity];
  for (let i = 0; i < numbers.length; i += 4) {
    const [x, y, width, height] = numbers.slice(i, i + 4);
    if (!(width > 0 && height > 0)) continue;
    [left, top] = [Math.min(left, x), Math.min(top, y)];
    [right, bottom] = [Math.max(right, x + width), Math.max(bottom, y + height)];
  }
  if (left < right) return makeDomRect(left, top, right - left, bottom - top);
  const [x = 0, y = 0, width = 0, height = 0] = numbers;
  return makeDomRect(x, y, width, height);
}

export { boundingRectOf, domRectListOf, makeDomRect, makeDomRectList };
