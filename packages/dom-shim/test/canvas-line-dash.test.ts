// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// setLineDash takes a sequence<unrestricted double>, so the conversion runs the page's iterator
// once and reads it to completion. These mirror webidl/ecmascript-binding/sequence-conversion.html.
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { makeCanvas2DContext } from "../src/canvas2d.js";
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

it("accepts an array", () => {
  ctx.setLineDash([1, 2]);
  expect(ctx.getLineDash()).toEqual([1, 2]);
});

it("accepts a generator", () => {
  function* generatorFunc() {
    yield 4;
    yield 5;
  }
  const iterable: Iterable<number> = generatorFunc();
  ctx.setLineDash(iterable as number[]);
  expect(ctx.getLineDash()).toEqual([4, 5]);
});

it("reads @@iterator once from the value itself", () => {
  function* generatorFunc() {
    yield 6;
    yield 7;
  }
  let callCount = 0;
  const array = [1, 2];
  Object.defineProperty(array, Symbol.iterator, {
    get() {
      ++callCount;
      return generatorFunc;
    },
  });

  ctx.setLineDash(array);
  const dash = ctx.getLineDash();
  expect(dash).toEqual([6, 7]);
  expect(callCount).toBe(1);
});

it("reads @@iterator from the prototype", () => {
  const original = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.iterator);
  function* generatorFunc() {
    yield 11;
    yield 12;
  }
  let callCount = 0;
  Object.defineProperty(Array.prototype, Symbol.iterator, {
    get() {
      ++callCount;
      return generatorFunc;
    },
  });
  let dash: number[] = [];
  try {
    ctx.setLineDash([1, 2]);
    dash = ctx.getLineDash();
  } finally {
    // Restore before asserting: the assertion helpers iterate arrays too.
    if (original) Object.defineProperty(Array.prototype, Symbol.iterator, original);
  }
  expect(dash).toEqual([11, 12]);
  expect(callCount).toBe(1);
});

it("stops at done and ignores its value", () => {
  const iteratorProto = Object.getPrototypeOf(([] as number[])[Symbol.iterator]());
  const nextBefore = iteratorProto.next;
  let callCount = 0;
  iteratorProto.next = () => {
    switch (callCount) {
      case 0:
        ++callCount;
        return { done: false, value: 8 };
      case 1:
        ++callCount;
        return { done: false, value: 9 };
      case 2:
        ++callCount;
        return { done: true, value: 10 };
      default:
        throw new Error("next() should be called three times exactly");
    }
  };
  let dash: number[] = [];
  try {
    ctx.setLineDash([1, 2]);
    dash = ctx.getLineDash();
  } finally {
    iteratorProto.next = nextBefore;
  }
  expect(dash).toEqual([8, 9]);
  expect(callCount).toBe(3);
});

it("reads a hole through an accessor on the prototype", () => {
  const descriptor = Object.getOwnPropertyDescriptor(Array.prototype, "1");
  Object.defineProperty(Array.prototype, "1", {
    configurable: true,
    enumerable: true,
    get() {
      return 14;
    },
  });
  let dash: number[] = [];
  try {
    // eslint-disable-next-line no-sparse-arrays
    ctx.setLineDash([13, , 15, 16] as number[]);
    dash = ctx.getLineDash();
  } finally {
    if (descriptor) Object.defineProperty(Array.prototype, "1", descriptor);
    else Reflect.deleteProperty(Array.prototype, "1");
  }
  expect(dash).toEqual([13, 14, 15, 16]);
});
