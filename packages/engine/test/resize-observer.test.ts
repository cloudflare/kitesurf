// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ResizeObserver IDL surface, box measurement, depth-limited delivery, loop-error reporting, and
// the idle-page resolve skip. The page-script modules load through vi.importActual: engine's
// tsconfig must not type-check them.

import { afterEach, beforeAll, beforeEach, expect, it, vi } from "vitest";
import { createScheduler, defineEnumerableProto, FakeRect, mock } from "./observer-test-helpers.ts";

type Sizes = [number, number, number, number];
type FakeNode = {
  nodeType: number;
  tagName?: string;
  isConnected?: boolean;
  _id?: number;
  parentNode?: FakeNode | null;
  parentElement?: FakeNode | null;
  display?: string;
  paddingLeft?: string;
  paddingTop?: string;
  writingMode?: string;
  host?: FakeNode;
};

const layout = {
  epoch: 1,
  clean: true,
  animating: false,
  sizes: new Map<number, Sizes>(),
  resolves: 0,
  boxesCalls: 0,
  isAnimating: () => layout.animating,
  layoutClean: () => layout.clean,
  layoutEpoch: () => layout.epoch,
  resizeObserverBoxes(nodeId: number, resolve: boolean): Float32Array {
    layout.boxesCalls++;
    if (resolve) {
      layout.resolves++;
      layout.clean = true;
      layout.epoch++;
    }
    return new Float32Array(layout.sizes.get(nodeId) ?? [0, 0, 0, 0]);
  },
};

const documentNode: FakeNode = { nodeType: 9, parentNode: null };
const html = element(1, documentNode);
const body = element(2, html);

function element(id: number, parent: FakeNode, overrides: Partial<FakeNode> = {}): FakeNode {
  return {
    nodeType: 1,
    tagName: "DIV",
    isConnected: true,
    _id: id,
    parentNode: parent,
    parentElement: parent.nodeType === 1 ? parent : null,
    display: "block",
    paddingLeft: "0px",
    paddingTop: "0px",
    writingMode: "horizontal-tb",
    ...overrides,
  };
}

const dispatched: unknown[] = [];
const win = {
  devicePixelRatio: 1,
  onerror: null as null | ((event: unknown) => void),
  dispatchEvent(event: unknown): boolean {
    dispatched.push(event);
    if (typeof win.onerror === "function") win.onerror(event);
    return true;
  },
  getComputedStyle(target: unknown): Record<string, unknown> {
    const node = target as FakeNode;
    return {
      display: node.display ?? "block",
      paddingLeft: node.paddingLeft ?? "0px",
      paddingTop: node.paddingTop ?? "0px",
      writingMode: node.writingMode ?? "horizontal-tb",
    };
  },
};

const { scheduled, schedule, cancel, runDue } = createScheduler();
const flush = (): void => runDue(0);
let resizeObserver: any;
let stateModule: any;
let exceptions: any;
let RO: any;

beforeAll(async () => {
  resizeObserver = await vi.importActual("../../page-script/src/resize-observer.ts");
  stateModule = await vi.importActual("../../page-script/src/state.ts");
  exceptions = await vi.importActual("../../page-script/src/exception-buffer.ts");
  stateModule.ksEventCtors.ErrorEvent = function (
    type: string,
    init?: { message?: string; error?: unknown; cancelable?: boolean },
  ) {
    return {
      type,
      message: init?.message ?? "",
      error: init?.error ?? null,
      cancelable: init?.cancelable ?? false,
    };
  };
  resizeObserver.installResizeObserver(win, schedule, cancel, defineEnumerableProto);
  RO = Reflect.get(globalThis, "ResizeObserver");
}, 30_000);

beforeEach(() => {
  resizeObserver.resetResizeObserverForTests();
  exceptions.resetExceptionBuffer();
  scheduled.clear();
  dispatched.length = 0;
  win.onerror = null;
  win.devicePixelRatio = 1;
  mock.ensure = 0;
  mock.invalidate = 0;
  mock.dom = layout;
  Object.assign(layout, { epoch: 1, clean: true, animating: false, resolves: 0, boxesCalls: 0 });
  layout.sizes.clear();
  Object.assign(stateModule.state, {
    dom: layout,
    scriptExecutionDisabled: false,
    paintCacheViewportW: stateModule.state.paintViewportW,
    paintCacheViewportH: stateModule.state.paintViewportH,
  });
});

afterEach(() => resizeObserver.resetResizeObserverForTests());

function collect(callback?: (records: any[]) => void): { observer: any; entries: any[] } {
  const entries: any[] = [];
  const observer = new RO((records: any[]) => {
    entries.push(...records);
    callback?.(records);
  });
  return { observer, entries };
}

function deliver(target: FakeNode, options?: unknown): any[] {
  const { observer, entries } = collect();
  observer.observe(target, options);
  flush();
  return entries;
}

function sizes(id: number, values: Sizes): void {
  layout.sizes.set(id, values);
}

function repoll(): void {
  layout.clean = false;
  resizeObserver.recheckResizeObservers("poll");
}

it("exposes the IDL surface and validates construction and arguments", () => {
  expect(RO.name).toBe("ResizeObserver");
  expect(RO.length).toBe(1);
  expect(RO.prototype[Symbol.toStringTag]).toBe("ResizeObserver");
  expect(Object.getOwnPropertyDescriptor(RO, "prototype")?.writable).toBe(false);
  for (const [name, length] of [
    ["observe", 1],
    ["unobserve", 1],
    ["disconnect", 0],
  ] as const) {
    const descriptor = Object.getOwnPropertyDescriptor(RO.prototype, name);
    expect(descriptor).toMatchObject({
      value: expect.any(Function),
      enumerable: true,
      writable: true,
      configurable: true,
    });
    expect(descriptor?.value.length).toBe(length);
  }
  for (const name of ["ResizeObserverEntry", "ResizeObserverSize"] as const) {
    const constructor = Reflect.get(globalThis, name);
    expect([constructor.name, constructor.length]).toEqual([name, 0]);
    expect(constructor.prototype[Symbol.toStringTag]).toBe(name);
    expect(Object.getOwnPropertyDescriptor(constructor, "prototype")?.writable).toBe(false);
    expect(() => new constructor()).toThrow(TypeError);
  }
  const entryPrototype = Reflect.get(globalThis, "ResizeObserverEntry").prototype;
  for (const [name, getterName] of [
    ["target", "get target"],
    ["contentRect", "get contentRect"],
    ["borderBoxSize", "get borderBoxSize"],
    ["contentBoxSize", "get contentBoxSize"],
    ["devicePixelContentBoxSize", "get devicePixelContentBoxSize"],
  ] as const) {
    const descriptor = Object.getOwnPropertyDescriptor(entryPrototype, name);
    expect(descriptor).toMatchObject({ enumerable: true, configurable: true });
    expect(descriptor?.set).toBeUndefined();
    expect(descriptor?.get?.name).toBe(getterName);
    expect(descriptor?.get?.length).toBe(0);
    expect(() => descriptor?.get?.call({})).toThrow(TypeError);
  }
  const sizePrototype = Reflect.get(globalThis, "ResizeObserverSize").prototype;
  for (const name of ["inlineSize", "blockSize"] as const) {
    const descriptor = Object.getOwnPropertyDescriptor(sizePrototype, name);
    expect(descriptor).toMatchObject({ enumerable: true });
    expect(descriptor?.set).toBeUndefined();
    expect(() => descriptor?.get?.call({})).toThrow(TypeError);
  }
  expect(() => RO()).toThrow(TypeError);
  expect(() => new RO()).toThrow(TypeError);
  expect(() => new RO(1)).toThrow(TypeError);
  expect(() => RO.prototype.observe.call({}, element(3, body))).toThrow(TypeError);
  expect(() => RO.prototype.unobserve.call({}, element(3, body))).toThrow(TypeError);
  expect(() => RO.prototype.disconnect.call({})).toThrow(TypeError);
  const observer = new RO(() => {});
  const target = element(3, body);
  const invalidArgs = [
    [],
    [null],
    [{}],
    [target, "bad"],
    [target, { box: "invalid-box" }],
    [target, { box: Symbol("box") }],
  ];
  for (const args of invalidArgs) {
    expect(() => observer.observe(...args)).toThrow(TypeError);
  }
  expect(() => observer.unobserve()).toThrow(TypeError);
  expect(() => observer.unobserve({})).toThrow(TypeError);
});

it("reports entry geometry across padding, writing modes, DOMRectReadOnly, and dpr", () => {
  sizes(3, [100, 50, 120, 70]);
  const target = element(3, body, { paddingLeft: "7px", paddingTop: "3px" });
  const entries = deliver(target);
  expect(entries).toHaveLength(1);
  const entry = entries[0];
  expect(entry.target).toBe(target);
  expect(entry.contentRect).toMatchObject({
    x: 7,
    y: 3,
    left: 7,
    top: 3,
    width: 100,
    height: 50,
    right: 107,
    bottom: 53,
  });
  expect(entry.borderBoxSize).toBe(entry.borderBoxSize);
  expect(entry.contentBoxSize).toBe(entry.contentBoxSize);
  expect(entry.devicePixelContentBoxSize).toBe(entry.devicePixelContentBoxSize);
  const sizeLists = [entry.borderBoxSize, entry.contentBoxSize, entry.devicePixelContentBoxSize];
  expect(sizeLists.every(Object.isFrozen)).toBe(true);
  expect(entry.borderBoxSize[0]).toBeInstanceOf(Reflect.get(globalThis, "ResizeObserverSize"));
  expect(entry).toMatchObject({
    borderBoxSize: [{ inlineSize: 120, blockSize: 70 }],
    contentBoxSize: [{ inlineSize: 100, blockSize: 50 }],
    devicePixelContentBoxSize: [{ inlineSize: 100, blockSize: 50 }],
  });

  Object.defineProperty(globalThis, "DOMRectReadOnly", { configurable: true, value: FakeRect });
  try {
    expect(deliver(element(3, body))[0].contentRect).toBeInstanceOf(FakeRect);
  } finally {
    Reflect.deleteProperty(globalThis, "DOMRectReadOnly");
  }

  sizes(3, [30, 70, 30, 70]);
  const vertical = element(3, body, { writingMode: "vertical-rl" });
  const verticalEntries = deliver(vertical);
  expect(verticalEntries[0].contentRect).toMatchObject({ width: 30, height: 70 });
  expect(verticalEntries[0].contentBoxSize[0]).toMatchObject({ inlineSize: 70, blockSize: 30 });
  vertical.writingMode = "horizontal-tb";
  repoll();
  expect(verticalEntries).toHaveLength(2);
  expect(verticalEntries[1].contentBoxSize[0]).toMatchObject({ inlineSize: 30, blockSize: 70 });

  win.devicePixelRatio = 2;
  sizes(3, [100, 50, 120, 70]);
  const device = deliver(element(3, body), { box: "device-pixel-content-box" });
  expect(device[0].devicePixelContentBoxSize[0]).toMatchObject({
    inlineSize: 200,
    blockSize: 100,
  });
});

it("filters by box, coalesces duplicate observes, and overrides the box", () => {
  sizes(3, [100, 50, 120, 70]);
  const { observer, entries } = collect();
  const target = element(3, body, { paddingLeft: "10px" });
  observer.observe(target, { box: "border-box" });
  observer.observe(target, { box: "border-box" });
  flush();
  expect(entries).toHaveLength(1);
  observer.observe(target, { box: "border-box" });
  flush();
  expect(entries).toHaveLength(1);
  sizes(3, [90, 50, 120, 70]);
  repoll();
  expect(entries).toHaveLength(1);
  sizes(3, [90, 50, 130, 70]);
  repoll();
  expect(entries).toHaveLength(2);
  expect(entries[1].borderBoxSize[0].inlineSize).toBe(130);
  observer.observe(target);
  flush();
  expect(entries).toHaveLength(3);
  expect(entries[2].contentBoxSize[0].inlineSize).toBe(90);
});

it("calls observers in construction order even when a later observer observes first", () => {
  sizes(3, [10, 10, 10, 10]);
  sizes(4, [20, 20, 20, 20]);
  const order: string[] = [];
  const first = new RO(() => order.push("first"));
  const second = new RO(() => order.push("second"));
  second.observe(element(4, body));
  first.observe(element(3, body));
  flush();
  expect(order).toEqual(["first", "second"]);
});

it("settles more than 64 nested delivery rounds in one frame without a loop error", () => {
  const chain: FakeNode[] = [];
  let parent = body;
  for (let index = 0; index < 100; index++) {
    const node = element(index + 10, parent);
    chain.push(node);
    parent = node;
  }
  sizes(10, [10, 10, 10, 10]);
  const seen: number[] = [];
  let observer: any;
  observer = new RO((records: any[]) => {
    for (const record of records) {
      const index = chain.indexOf(record.target);
      seen.push(index);
      if (index < chain.length - 1) {
        sizes(10 + index + 1, [20 + index, 10, 20 + index, 10]);
        observer.observe(chain[index + 1]);
      }
    }
  });
  observer.observe(chain[0]);
  flush();
  expect(seen).toHaveLength(100);
  expect(seen[99]).toBe(99);
  expect(dispatched).toHaveLength(0);
});

it("delivers shadow children and depth-limited rounds in the same loop", () => {
  const div = element(3, body);
  const detached = element(4, documentNode);
  detached.parentNode = null;
  const shadowRoot: FakeNode = { nodeType: 11, parentNode: null, host: div };
  for (const [node, depth] of [
    [documentNode, 0],
    [html, 1],
    [body, 2],
    [div, 3],
    [detached, 0],
    [element(5, shadowRoot), 5],
  ] as const) {
    expect(resizeObserver.calculateDepthForNode(node)).toBe(depth);
  }

  sizes(3, [100, 100, 100, 100]);
  const host = element(3, body);
  const shadowEntries: any[] = [];
  let shadowObserver: any = null;
  let hostCalls = 0;
  const observer = new RO(() => {
    hostCalls++;
    if (shadowObserver !== null) return;
    const root: FakeNode = { nodeType: 11, parentNode: null, host };
    const child = element(9, root);
    sizes(9, [20, 20, 20, 20]);
    shadowObserver = collect((records) => shadowEntries.push(...records)).observer;
    shadowObserver.observe(child);
  });
  observer.observe(host);
  flush();
  expect(hostCalls).toBe(1);
  expect(shadowEntries[0].contentRect.width).toBe(20);
  expect(dispatched).toHaveLength(0);

  for (const id of [3, 4, 5]) sizes(id, [100, 100, 100, 100]);
  const rounds: number[] = [];
  const chained = new RO((records: any[]) => {
    rounds.push(records.length);
    if (rounds.length > 3) return;
    const width = 100 + rounds.length;
    const ids = rounds.length === 3 ? [3, 4] : [3, 4, 5];
    for (const id of ids) sizes(id, [width, 100, width, 100]);
    layout.clean = false;
  });
  const t1 = element(3, body);
  chained.observe(t1);
  chained.observe(element(4, t1));
  chained.observe(element(5, element(4, t1)));
  flush();
  expect(rounds).toEqual([3, 2, 1]);
  expect(dispatched).toHaveLength(1);
  expect(dispatched[0]).toMatchObject({
    message: "ResizeObserver loop completed with undelivered notifications.",
    cancelable: true,
    error: null,
  });
  runDue(16);
  flush();
  expect(rounds).toEqual([3, 2, 1, 2]);
});

it("does not re-enter the loop from the error handler", () => {
  sizes(3, [100, 100, 100, 100]);
  let callbacks = 0;
  let errors = 0;
  win.onerror = () => {
    errors++;
    sizes(3, [200, 100, 200, 100]);
    layout.clean = false;
    resizeObserver.recheckResizeObservers("frame");
  };
  const observer = new RO(() => {
    callbacks++;
    sizes(3, [100 + callbacks, 100, 100 + callbacks, 100]);
    layout.clean = false;
  });
  observer.observe(element(3, body));
  flush();
  expect(errors).toBe(1);
  expect(callbacks).toBe(1);
});

it("reports a callback throw and still runs the other observers", () => {
  sizes(3, [100, 100, 100, 100]);
  sizes(4, [50, 50, 50, 50]);
  const ran: number[] = [];
  const first = new RO(() => {
    throw new Error("boom");
  });
  const second = new RO((records: any[]) => ran.push(records.length));
  first.observe(element(3, body));
  second.observe(element(4, body));
  flush();
  expect(ran).toEqual([1]);
  expect(exceptions.drainExceptions()[0]).toMatchObject({
    scriptId: "resize-observer",
    url: "/__ks_resize_observer.js",
    message: "boom",
  });
  expect(dispatched).toHaveLength(1);
  expect((dispatched[0] as { message: string }).message).toContain("boom");
});

it("skips idle polls, resolves animating polls, and stops timers on lifecycle calls", () => {
  sizes(3, [100, 100, 100, 100]);
  sizes(4, [50, 50, 50, 50]);
  const t1 = element(3, body);
  const t2 = element(4, body);
  const { observer, entries } = collect();
  observer.observe(t1);
  observer.observe(t2);
  flush();
  expect(entries).toHaveLength(2);
  expect(scheduled.size).toBe(1);
  observer.unobserve(t1);
  expect(scheduled.size).toBe(1);
  observer.unobserve(t2);
  expect(scheduled.size).toBe(0);
  repoll();
  expect(entries).toHaveLength(2);

  new RO(() => {}).observe(element(3, body));
  flush();
  let resolves = layout.resolves;
  let ensures = mock.ensure;
  for (let i = 0; i < 5; i++) resizeObserver.recheckResizeObservers("poll");
  expect(layout.resolves).toBe(resolves);
  expect(mock.ensure).toBe(ensures);
  layout.animating = true;
  resolves = layout.resolves;
  ensures = mock.ensure;
  for (let i = 0; i < 8; i++) resizeObserver.recheckResizeObservers("poll");
  expect(layout.resolves - resolves).toBe(2);
  expect(mock.ensure - ensures).toBe(2);
  resizeObserver.resetResizeObserverForTests();
  const last = new RO(() => {});
  last.observe(element(3, body));
  flush();
  expect(scheduled.size).toBe(1);
  last.disconnect();
  expect(scheduled.size).toBe(0);
});

it("reports disconnected and non-replaced inline targets as zero", () => {
  sizes(3, [100, 100, 100, 100]);
  const disconnected = deliver(element(3, documentNode, { isConnected: false }));
  expect(disconnected[0].contentRect.width).toBe(0);
  expect(disconnected[0].borderBoxSize[0].inlineSize).toBe(0);
  expect(layout.boxesCalls).toBe(0);
  expect(layout.resolves).toBe(0);
  expect(mock.ensure).toBe(0);

  sizes(3, [100, 20, 100, 20]);
  const inline = deliver(element(3, body, { tagName: "SPAN", display: "inline" }));
  expect(inline[0].contentRect).toMatchObject({ width: 0, height: 0 });
  expect(inline[0].contentBoxSize[0]).toMatchObject({ inlineSize: 0, blockSize: 0 });
  sizes(3, [200, 20, 200, 20]);
  repoll();
  expect(inline).toHaveLength(1);
});
