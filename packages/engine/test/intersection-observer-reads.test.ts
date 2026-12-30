// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A page can watch hundreds of lazy images, and nearly every change of it moves none of them.
// The page-script modules load through vi.importActual: engine's tsconfig must not type-check them.

import { beforeAll, beforeEach, expect, it, vi } from "vitest";

const layout = vi.hoisted(() => ({
  epoch: 1,
  isClean: true,
  resolves: 0,
  reads: [] as number[][],
  shown: new Set<number>(),
}));

const dom = vi.hoisted(() => ({
  layoutClean: () => layout.isClean,
  geometryEpoch: () => layout.epoch,
  resolveLayout: () => {
    layout.resolves++;
    layout.isClean = true;
  },
  intersectionGeometries: (observers: Int32Array, margins: Float32Array, ids: Uint32Array) => {
    layout.reads.push([observers.length / 2, margins.length / 16, ids.length]);
    return Float64Array.from(
      [...ids].flatMap((id) => {
        const isShown = layout.shown.has(id) ? 1 : 0;
        return [1, 0, 0, 800, 600, 10, 20, 30, 40, 10, 20, 30, 40, isShown, isShown];
      }),
    );
  },
}));

vi.mock("../../page-script/src/paint.ts", () => ({
  ensurePaintDom: () => dom,
  invalidatePaintDom: () => {},
}));

let observers: any;
let internalState: { mutationSeq: number };
const tasks: (() => void)[] = [];
const windowShim = {
  addEventListener: () => {},
  scrollX: 0,
  scrollY: 0,
  innerWidth: 800,
  innerHeight: 600,
};

function runTasks(): void {
  for (const task of tasks.splice(0)) task();
}

function change(kind: "frame" | "layout" = "layout"): number[][] {
  internalState.mutationSeq++;
  layout.reads.length = 0;
  observers.recheckIntersectionObservers(kind);
  return [...layout.reads];
}

function watch(ids: number[], options?: object): { entries: any[]; observer: any } {
  const entries: any[] = [];
  const Observer = (globalThis as any).IntersectionObserver;
  const observer = new Observer((records: any[]) => entries.push(...records), options);
  for (const id of ids) {
    observer.observe({ nodeType: 1, _id: id, ownerDocument: { defaultView: windowShim } });
  }
  return { entries, observer };
}

beforeAll(async () => {
  observers = await vi.importActual("../../page-script/src/intersection-observer.ts");
  const internals = (await vi.importActual("../../page-script/src/internal-state.ts")) as any;
  internalState = internals.getInternalState();
  const { state } = (await vi.importActual("../../page-script/src/state.ts")) as { state: any };
  state.dom = dom;
  state.paintCacheViewportW = state.paintViewportW;
  state.paintCacheViewportH = state.paintViewportH;
  observers.installIntersectionObserver(
    windowShim,
    // The polls would never end here, and each check is one that the test asks for.
    (task: () => void, ms = 0) => (ms === 0 ? tasks.push(task) : 0),
    () => {},
    (prototype: object, methods: object) => Object.assign(prototype, methods),
  );
});

beforeEach(() => {
  layout.isClean = true;
  layout.shown.clear();
});

it("reads all targets at once, and none while the geometry stays", () => {
  const lazy = watch(Array.from({ length: 300 }, (_, index) => index + 1));
  const other = watch([1, 2], { rootMargin: "10px", threshold: [0.5] });
  runTasks();
  runTasks();
  expect(lazy.entries.length).toBe(300);
  layout.epoch++;
  expect(change()).toEqual([[2, 2, 302]]);
  expect(change()).toEqual([]);
  expect(change("frame")).toEqual([]);

  layout.shown.add(2);
  layout.epoch++;
  expect(change()).toEqual([[2, 2, 302]]);
  runTasks();
  expect(lazy.entries.slice(300).map((entry) => entry.target._id)).toEqual([2]);
  expect(other.entries.slice(2).map((entry) => entry.target._id)).toEqual([2]);
  const [entry] = lazy.entries.slice(300);
  expect(entry.isIntersecting).toBe(true);
  expect(entry.boundingClientRect).toEqual({
    ...{ x: 10, y: 20, width: 30, height: 40 },
    ...{ left: 10, top: 20, right: 40, bottom: 60 },
  });
  lazy.observer.disconnect();
  other.observer.disconnect();
});

it("resolves a dirty layout once, and reads it only if something moved", () => {
  const { observer } = watch([7]);
  runTasks();
  runTasks();
  layout.epoch++;
  change();
  vi.useFakeTimers({ now: Date.now() + 60_000 });
  try {
    layout.isClean = false;
    layout.resolves = 0;
    expect(change("frame")).toEqual([]);
    expect(layout.resolves).toBe(1);
    vi.setSystemTime(Date.now() + 60_000);
    layout.isClean = false;
    layout.epoch++;
    expect(change("frame")).toEqual([[1, 1, 1]]);
  } finally {
    vi.useRealTimers();
    observer.disconnect();
  }
});

it("asks again for a target that came back before its delay was over", () => {
  const { observer } = watch([9], { delay: 60_000 });
  runTasks();
  layout.epoch++;
  expect(change()).toEqual([[1, 1, 1]]);
  expect(change()).toEqual([[1, 1, 1]]);
  observer.disconnect();
});
