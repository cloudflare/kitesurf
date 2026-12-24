// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// IntersectionObserver IDL surface, conservative v2 visibility, the delay trailing edge, and
// the animation-aware recheck cadence. The page-script modules load through vi.importActual:
// engine's tsconfig must not type-check them.

import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import { createScheduler, defineEnumerableProto, FakeRect, mock } from "./observer-test-helpers.ts";

type FakeNode = {
  nodeType: number;
  _id?: number;
  ownerDocument?: { defaultView?: unknown } | null;
  parentNode?: FakeNode | null;
  parentElement?: FakeNode | null;
  children?: FakeNode[];
};
const styles = new Map<number, Map<string, string>>();
const parents = new Map<number, number>();

function setStyle(id: number, props: Record<string, string>): void {
  let map = styles.get(id);
  if (map === undefined) {
    map = new Map();
    styles.set(id, map);
  }
  for (const [name, value] of Object.entries(props)) map.set(name, value);
}

function element(id: number, parent: FakeNode, overrides: Partial<FakeNode> = {}): FakeNode {
  const node: FakeNode = {
    nodeType: 1,
    _id: id,
    ownerDocument: { defaultView: win },
    parentNode: parent,
    parentElement: parent.nodeType === 1 ? parent : null,
    children: [],
    ...overrides,
  };
  if (typeof parent._id === "number") parents.set(id, parent._id);
  return node;
}

const win = {
  innerWidth: 200,
  innerHeight: 100,
  scrollX: 0,
  scrollY: 0,
  addEventListener(): void {},
  getComputedStyle() {
    return { getPropertyValue: () => "" };
  },
};

const body = element(2, { nodeType: 9, parentNode: null });
const geom = {
  targetRect: { x: 0, y: 0, top: 0, right: 40, bottom: 20, left: 0, width: 40, height: 20 },
  intersectionRect: { x: 0, y: 0, top: 0, right: 40, bottom: 20, left: 0, width: 40, height: 20 },
  rootBounds: { x: 0, y: 0, top: 0, right: 200, bottom: 100, left: 0, width: 200, height: 100 },
  isIntersecting: true,
  ratio: 1,
};
const paint = {
  intersectionCalls: 0,
  elementsFromPointCalls: 0,
  stack: [] as number[],
  animating: false,
  intersectionGeometry(): string {
    paint.intersectionCalls++;
    return JSON.stringify({
      target: geom.targetRect,
      rootBounds: geom.rootBounds,
      intersectionRect: geom.intersectionRect,
      isIntersecting: geom.isIntersecting,
      intersectionRatio: geom.ratio,
    });
  },
  elementsFromPoint(): Uint32Array {
    paint.elementsFromPointCalls++;
    return Uint32Array.from(paint.stack);
  },
  computedStyleValue(id: number, name: string): string | undefined {
    return styles.get(id)?.get(name);
  },
  parentId(id: number): number {
    return parents.get(id) ?? -1;
  },
  shadowHostId(_id: number): number {
    return -1;
  },
  layoutClean(): boolean {
    return true;
  },
  isAnimating(): boolean {
    return paint.animating;
  },
};

let clock = 10;
const { scheduled, schedule, cancel, runDue, flush } = createScheduler();
let intersectionObserver: any;
let stateModule: any;
let internalState: any;
let IO: any;
let nowSpy: ReturnType<typeof vi.spyOn>;
let target: FakeNode;
let sibling: FakeNode;

function bumpMutation(): void {
  internalState.getInternalState().mutationSeq += 1;
}

function collect(options: Record<string, unknown> = {}): { observer: any; entries: any[] } {
  const entries: any[] = [];
  const observer = new IO((records: any[]) => entries.push(...records), options);
  return { observer, entries };
}

function firstEntryFor(node: FakeNode, options: Record<string, unknown> = {}): any {
  const { observer, entries } = collect(options);
  observer.observe(node);
  flush();
  return entries[0];
}

beforeAll(async () => {
  intersectionObserver = await vi.importActual("../../page-script/src/intersection-observer.ts");
  stateModule = await vi.importActual("../../page-script/src/state.ts");
  internalState = await vi.importActual("../../page-script/src/internal-state.ts");
  Reflect.deleteProperty(globalThis, "IntersectionObserver");
  Reflect.deleteProperty(globalThis, "IntersectionObserverEntry");
  intersectionObserver.installIntersectionObserver(win, schedule, cancel, defineEnumerableProto);
  IO = Reflect.get(globalThis, "IntersectionObserver");
}, 30_000);

beforeEach(() => {
  intersectionObserver.resetIntersectionObserverForTests();
  scheduled.clear();
  styles.clear();
  parents.clear();
  mock.ensure = 0;
  mock.invalidate = 0;
  mock.dom = paint;
  Object.assign(stateModule.state, {
    dom: paint,
    scriptExecutionDisabled: false,
    paintCacheViewportW: 200,
    paintViewportW: 200,
    paintCacheViewportH: 100,
    paintViewportH: 100,
  });
  Object.assign(paint, {
    intersectionCalls: 0,
    elementsFromPointCalls: 0,
    stack: [],
    animating: false,
  });
  geom.isIntersecting = true;
  geom.ratio = 1;
  clock = 10;
  nowSpy = vi.spyOn(performance, "now").mockImplementation(() => clock);
  target = element(3, body);
  sibling = element(4, body);
  body.children = [target, sibling];
});

afterEach(() => {
  nowSpy.mockRestore();
  intersectionObserver.resetIntersectionObserverForTests();
});

it("exposes IDL shape, delay clamping, argument checks, and DOMRect wrapping", () => {
  expect(IO.name).toBe("IntersectionObserver");
  expect(IO.length).toBe(1);
  for (const [options, delay] of [
    [undefined, 0],
    [{ trackVisibility: true }, 100],
    [{ trackVisibility: true, delay: 0 }, 100],
    [{ trackVisibility: true, delay: 250 }, 250],
    [{ delay: 40 }, 40],
    [{ delay: -5 }, 0],
    [{ delay: Number.NaN }, 0],
  ] as const) {
    expect(new IO(() => {}, options).delay).toBe(delay);
  }
  expect(() => new IO(() => {}, 5)).toThrow(TypeError);
  const observer = new IO(() => {});
  for (const value of [undefined, {}, null]) {
    expect(() => observer.unobserve(value as FakeNode)).toThrow(TypeError);
  }

  Object.defineProperty(globalThis, "DOMRectReadOnly", { configurable: true, value: FakeRect });
  try {
    const entry = firstEntryFor(target, { trackVisibility: true });
    expect(entry.boundingClientRect).toBeInstanceOf(FakeRect);
    expect(entry.intersectionRect).toBeInstanceOf(FakeRect);
    expect(entry.rootBounds).toBeInstanceOf(FakeRect);
    expect(entry.boundingClientRect.width).toBe(40);
    const EntryCtor = Reflect.get(globalThis, "IntersectionObserverEntry");
    const constructed = new EntryCtor({
      time: 1,
      rootBounds: null,
      boundingClientRect: geom.targetRect,
      intersectionRect: geom.intersectionRect,
      isIntersecting: true,
      isVisible: true,
      intersectionRatio: 1,
      target,
    });
    expect(constructed.rootBounds).toBeNull();
    expect(constructed.boundingClientRect).toBeInstanceOf(FakeRect);
  } finally {
    Reflect.deleteProperty(globalThis, "DOMRectReadOnly");
  }
});

it("blocks ancestor effects and effective transforms but allows translation", () => {
  const cases: Array<[number, Record<string, string>, boolean]> = [
    [body._id as number, { opacity: "0.99" }, false],
    [body._id as number, { filter: "grayscale(50%)" }, false],
    [target._id as number, { "mix-blend-mode": "multiply" }, false],
    [target._id as number, { "backdrop-filter": "blur(2px)" }, false],
    [target._id as number, { transform: "matrix(2, 0, 0, 2, 0, 0)" }, false],
    [target._id as number, { transform: "matrix(1, 0, 0, 1, 10, 20)" }, true],
  ];
  for (const [id, props, visible] of cases) {
    styles.clear();
    setStyle(id, props);
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(visible);
  }
  styles.clear();
  setStyle(body._id as number, { opacity: "0.99" });
  const { observer, entries } = collect({ trackVisibility: true });
  observer.observe(target);
  flush();
  expect(entries[0].isVisible).toBe(false);
  setStyle(body._id as number, { opacity: "1" });
  clock += 120;
  bumpMutation();
  intersectionObserver.recheckIntersectionObservers("frame");
  flush();
  expect(entries).toHaveLength(2);
  expect(entries[1].isVisible).toBe(true);
});

it("scans occlusion through elementsFromPoint", () => {
  const stack = [sibling._id as number, target._id as number];
  paint.stack = stack;
  expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);
  setStyle(sibling._id as number, { opacity: "0" });
  expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  styles.clear();
  setStyle(sibling._id as number, { visibility: "hidden" });
  expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  styles.clear();
  const child = element(5, target);
  target.children = [child];
  paint.stack = [child._id as number, target._id as number];
  expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  paint.stack = stack;
  expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);
  paint.stack = [target._id as number];
  expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
});

it("reports not visible when occlusion cannot be checked", () => {
  const saved = paint.elementsFromPoint;
  Reflect.deleteProperty(paint, "elementsFromPoint");
  try {
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);
  } finally {
    paint.elementsFromPoint = saved;
  }
  paint.elementsFromPoint = (): Uint32Array => {
    throw new Error("hit test failed");
  };
  try {
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);
  } finally {
    paint.elementsFromPoint = saved;
  }
});

it("delays trailing notifications and keeps lastNotifiedTime across non-crossing checks", () => {
  const { observer, entries } = collect({ trackVisibility: true, delay: 100 });
  clock = 10;
  observer.observe(target);
  flush();
  expect(entries).toHaveLength(1);
  expect(entries[0].time).toBe(10);
  clock = 40;
  geom.isIntersecting = false;
  geom.ratio = 0;
  bumpMutation();
  intersectionObserver.recheckIntersectionObservers("frame");
  expect(entries).toHaveLength(1);
  clock = 110;
  runDue(70);
  flush();
  expect(entries).toHaveLength(2);
  expect(entries[1].time).toBe(110);
  expect(entries[1].time - entries[0].time).toBe(100);
  expect(entries[1].isVisible).toBe(false);
  observer.disconnect();

  const { observer: other, entries: otherEntries } = collect({
    trackVisibility: true,
    delay: 100,
  });
  geom.isIntersecting = true;
  geom.ratio = 1;
  clock = 210;
  other.observe(target);
  flush();
  expect(otherEntries).toHaveLength(1);
  clock = 320;
  bumpMutation();
  intersectionObserver.recheckIntersectionObservers("frame");
  expect(otherEntries).toHaveLength(1);
  clock = 330;
  geom.isIntersecting = false;
  geom.ratio = 0;
  bumpMutation();
  intersectionObserver.recheckIntersectionObservers("frame");
  flush();
  expect(otherEntries).toHaveLength(2);
  clock = 360;
  bumpMutation();
  intersectionObserver.recheckIntersectionObservers("frame");
  expect(scheduled.size).toBeGreaterThan(0);
  other.disconnect();
  expect(scheduled.size).toBe(0);
  runDue(999);
  flush();
  expect(otherEntries).toHaveLength(2);
});

it("rechecks animating polls and never scans occlusion for v1 or non-intersecting v2", () => {
  const { observer, entries } = collect();
  clock = 10;
  observer.observe(target);
  flush();
  expect(entries[0].isIntersecting).toBe(true);
  const geometryCalls = paint.intersectionCalls;
  const ensures = mock.ensure;
  for (let index = 0; index < 5; index++) {
    intersectionObserver.recheckIntersectionObservers("poll");
  }
  expect(paint.intersectionCalls).toBe(geometryCalls);
  expect(mock.ensure).toBe(ensures);
  expect(entries[0].isVisible).toBe(false);
  expect(paint.elementsFromPointCalls).toBe(0);

  paint.animating = true;
  geom.isIntersecting = false;
  geom.ratio = 0;
  const before = mock.ensure;
  intersectionObserver.recheckIntersectionObservers("poll");
  expect(mock.ensure).toBe(before);
  intersectionObserver.recheckIntersectionObservers("poll");
  expect(mock.ensure).toBe(before + 1);
  flush();
  expect(entries).toHaveLength(2);
  expect(entries[1].isIntersecting).toBe(false);

  geom.isIntersecting = false;
  geom.ratio = 0;
  const entry = firstEntryFor(target, { trackVisibility: true });
  expect(entry.isIntersecting).toBe(false);
  expect(entry.isVisible).toBe(false);
  expect(paint.elementsFromPointCalls).toBe(0);
});
