// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// IntersectionObserver IDL surface, v2 visibility (visual effects, occlusion, paint outsets),
// the delay trailing edge, and the animation-aware recheck cadence. The page-script modules
// load through vi.importActual: engine's tsconfig must not type-check them.

import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";

const mock = vi.hoisted(() => ({
  ensure: 0,
  invalidate: 0,
  dom: null as unknown,
}));

vi.mock("../../page-script/src/paint.ts", () => ({
  ensurePaintDom: () => {
    mock.ensure++;
    return mock.dom;
  },
  invalidatePaintDom: () => {
    mock.invalidate++;
  },
}));

type RectLike = {
  x: number;
  y: number;
  top: number;
  right: number;
  bottom: number;
  left: number;
  width: number;
  height: number;
};

type FakeNode = {
  nodeType: number;
  _id?: number;
  ownerDocument?: { defaultView?: unknown } | null;
  parentNode?: FakeNode | null;
  parentElement?: FakeNode | null;
  children?: FakeNode[];
  isConnected?: boolean;
  contains?: (other: unknown) => boolean;
  getBoundingClientRect?: () => RectLike | null;
  style?: Record<string, unknown>;
};

function zeroRectLike(): RectLike {
  return { x: 0, y: 0, top: 0, right: 0, bottom: 0, left: 0, width: 0, height: 0 };
}

const styles = new Map<number, Map<string, string>>();
const parents = new Map<number, number>();
const rects = new Map<number, RectLike>();

function setStyle(id: number, props: Record<string, string>): void {
  let map = styles.get(id);
  if (map === undefined) {
    map = new Map();
    styles.set(id, map);
  }
  for (const [name, value] of Object.entries(props)) map.set(name, value);
}

function setRect(id: number, value: RectLike): void {
  rects.set(id, value);
}

function containsNode(ancestor: FakeNode, node: FakeNode | null | undefined): boolean {
  let current: FakeNode | null | undefined = node;
  for (let hops = 0; current && hops <= 300; hops++) {
    if (current === ancestor) return true;
    current = current.parentElement ?? current.parentNode ?? null;
  }
  return false;
}

function element(id: number, parent: FakeNode, overrides: Partial<FakeNode> = {}): FakeNode {
  const node: FakeNode = {
    nodeType: 1,
    _id: id,
    ownerDocument: { defaultView: win },
    parentNode: parent,
    parentElement: parent.nodeType === 1 ? parent : null,
    children: [],
    isConnected: true,
    style: {},
    getBoundingClientRect: () => rects.get(id) ?? zeroRectLike(),
    contains: (other) => containsNode(node, other as FakeNode | null | undefined),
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
  dispatchEvent(): boolean {
    return true;
  },
  getComputedStyle(target: FakeNode) {
    return {
      getPropertyValue(name: string): string {
        const id = target._id;
        return (typeof id === "number" ? styles.get(id)?.get(name) : undefined) ?? "";
      },
    };
  },
};

const documentNode: FakeNode = { nodeType: 9, parentNode: null };
const html = element(1, documentNode);
const body = element(2, html);

const geom = {
  targetRect: {
    x: 0,
    y: 0,
    top: 0,
    right: 40,
    bottom: 20,
    left: 0,
    width: 40,
    height: 20,
  } as RectLike,
  intersectionRect: {
    x: 0,
    y: 0,
    top: 0,
    right: 40,
    bottom: 20,
    left: 0,
    width: 40,
    height: 20,
  } as RectLike,
  rootBounds: {
    x: 0,
    y: 0,
    top: 0,
    right: 200,
    bottom: 100,
    left: 0,
    width: 200,
    height: 100,
  } as RectLike,
  isIntersecting: true,
  ratio: 1,
};

const paint = {
  intersectionCalls: 0,
  resolveCalls: 0,
  elementsFromPointCalls: 0,
  stack: [] as number[],
  animating: false,
  intersectionGeometry(
    _targetId: number,
    _rootId: number,
    _rootMargin: Float32Array,
    _scrollMargin: Float32Array,
    _scrollX: number,
    _scrollY: number,
    resolve: boolean,
  ): string {
    paint.intersectionCalls++;
    if (resolve) paint.resolveCalls++;
    return JSON.stringify({
      target: geom.targetRect,
      rootBounds: geom.rootBounds,
      intersectionRect: geom.intersectionRect,
      isIntersecting: geom.isIntersecting,
      intersectionRatio: geom.ratio,
    });
  },
  elementsFromPoint(_x: number, _y: number): Uint32Array {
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

const scheduled = new Map<number, { callback: () => void; ms: number }>();
let nextTimerId = 1;
let clock = 10;

function schedule(callback: () => void, ms = 0): number {
  const id = nextTimerId++;
  scheduled.set(id, { callback, ms });
  return id;
}

function cancel(id: unknown): void {
  scheduled.delete(id as number);
}

// Runs queued zero-delay tasks, including tasks queued by a task that just ran.
function flush(): void {
  for (let round = 0; round < 20; round++) {
    const due = [...scheduled].filter(([, task]) => task.ms === 0);
    if (due.length === 0) return;
    for (const [id, task] of due) {
      scheduled.delete(id);
      task.callback();
    }
  }
}

function runDue(maxMs: number): void {
  for (const [id, task] of [...scheduled]) {
    if (task.ms > maxMs) continue;
    scheduled.delete(id);
    task.callback();
  }
}

function advance(ms: number): void {
  clock += ms;
}

function bumpMutation(): void {
  internalState.getInternalState().mutationSeq += 1;
}

function defineEnumerableProto(prototype: object, methods: Record<string, Function>): void {
  for (const name of Object.keys(methods)) {
    Object.defineProperty(prototype, name, {
      value: methods[name],
      writable: true,
      configurable: true,
      enumerable: true,
    });
  }
}

let intersectionObserver: any;
let stateModule: any;
let internalState: any;
let IO: any;
let nowSpy: ReturnType<typeof vi.spyOn>;

let target: FakeNode;
let sibling: FakeNode;

function buildScene(): void {
  target = element(3, body);
  sibling = element(4, body);
  body.children = [target, sibling];
}

function firstEntryFor(node: FakeNode, options: Record<string, unknown> = {}): any {
  const entries: any[] = [];
  const observer = new IO((records: any[]) => entries.push(...records), options);
  observer.observe(node);
  flush();
  return entries[0];
}

beforeAll(async () => {
  intersectionObserver = await vi.importActual("../../page-script/src/intersection-observer.ts");
  stateModule = await vi.importActual("../../page-script/src/state.ts");
  internalState = await vi.importActual("../../page-script/src/internal-state.ts");
  Reflect.deleteProperty(globalThis as any, "IntersectionObserver");
  Reflect.deleteProperty(globalThis as any, "IntersectionObserverEntry");
  intersectionObserver.installIntersectionObserver(win, schedule, cancel, defineEnumerableProto);
  IO = (globalThis as any).IntersectionObserver;
}, 30_000);

beforeEach(() => {
  intersectionObserver.resetIntersectionObserverForTests();
  scheduled.clear();
  styles.clear();
  parents.clear();
  rects.clear();
  mock.ensure = 0;
  mock.invalidate = 0;
  mock.dom = paint;
  stateModule.state.dom = paint;
  stateModule.state.scriptExecutionDisabled = false;
  stateModule.state.paintCacheViewportW = 200;
  stateModule.state.paintViewportW = 200;
  stateModule.state.paintCacheViewportH = 100;
  stateModule.state.paintViewportH = 100;
  paint.intersectionCalls = 0;
  paint.resolveCalls = 0;
  paint.elementsFromPointCalls = 0;
  paint.stack = [];
  paint.animating = false;
  geom.isIntersecting = true;
  geom.ratio = 1;
  clock = 10;
  nowSpy = vi.spyOn(performance, "now").mockImplementation(() => clock);
  buildScene();
});

afterEach(() => {
  nowSpy.mockRestore();
  intersectionObserver.resetIntersectionObserverForTests();
});

describe("IntersectionObserver IDL surface", () => {
  it("exposes the constructor shape and clamps delay", () => {
    expect(IO.name).toBe("IntersectionObserver");
    expect(IO.length).toBe(1);
    expect(new IO(() => {}).delay).toBe(0);
    expect(new IO(() => {}, { trackVisibility: true }).delay).toBe(100);
    expect(new IO(() => {}, { trackVisibility: true, delay: 0 }).delay).toBe(100);
    expect(new IO(() => {}, { trackVisibility: true, delay: 250 }).delay).toBe(250);
    expect(new IO(() => {}, { delay: 40 }).delay).toBe(40);
    expect(new IO(() => {}, { delay: -5 }).delay).toBe(0);
    expect(new IO(() => {}, { delay: Number.NaN }).delay).toBe(0);
  });

  it("rejects non-object options and non-Element unobserve targets", () => {
    expect(() => new IO(() => {}, 5)).toThrow(TypeError);
    const observer = new IO(() => {});
    expect(() => observer.unobserve()).toThrow(TypeError);
    expect(() => observer.unobserve({})).toThrow(TypeError);
    expect(() => observer.unobserve(null)).toThrow(TypeError);
  });

  it("wraps entry rects in DOMRectReadOnly and preserves a null rootBounds", () => {
    class FakeRect {
      readonly x: number;
      readonly y: number;
      readonly width: number;
      readonly height: number;

      constructor(x: number, y: number, width: number, height: number) {
        this.x = x;
        this.y = y;
        this.width = width;
        this.height = height;
      }
    }
    Object.defineProperty(globalThis as any, "DOMRectReadOnly", {
      configurable: true,
      value: FakeRect,
    });
    try {
      const entry = firstEntryFor(target, { trackVisibility: true });
      expect(entry.boundingClientRect).toBeInstanceOf(FakeRect);
      expect(entry.intersectionRect).toBeInstanceOf(FakeRect);
      expect(entry.rootBounds).toBeInstanceOf(FakeRect);
      expect(entry.boundingClientRect.width).toBe(40);

      const EntryCtor = (globalThis as any).IntersectionObserverEntry;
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
      Reflect.deleteProperty(globalThis as any, "DOMRectReadOnly");
    }
  });
});

describe("IntersectionObserver v2 visual effects", () => {
  it("blocks visibility for ancestor effects and effective transforms", () => {
    setStyle(body._id as number, { opacity: "0.99" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(body._id as number, { filter: "grayscale(50%)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(target._id as number, { "mix-blend-mode": "multiply" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(target._id as number, { "backdrop-filter": "blur(2px)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(target._id as number, { transform: "matrix(2, 0, 0, 2, 0, 0)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(target._id as number, { transform: "translate(10px, 20px)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });

  it("restores isVisible when an ancestor opacity returns to 1", () => {
    const entries: any[] = [];
    const observer = new IO((records: any[]) => entries.push(...records), {
      trackVisibility: true,
    });
    setStyle(body._id as number, { opacity: "0.99" });
    observer.observe(target);
    flush();
    expect(entries).toHaveLength(1);
    expect(entries[0].isVisible).toBe(false);

    setStyle(body._id as number, { opacity: "1" });
    advance(120);
    bumpMutation();
    intersectionObserver.recheckIntersectionObservers("frame");
    flush();
    expect(entries).toHaveLength(2);
    expect(entries[1].isVisible).toBe(true);
  });
});

describe("IntersectionObserver v2 occlusion", () => {
  it("reports an opaque sibling above the target as not visible", () => {
    paint.stack = [sibling._id as number, target._id as number];
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);
  });

  it("ignores an occluder with zero opacity or hidden visibility", () => {
    paint.stack = [sibling._id as number, target._id as number];
    setStyle(sibling._id as number, { opacity: "0" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);

    styles.clear();
    setStyle(sibling._id as number, { visibility: "hidden" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });

  it("ignores a descendant above the target in the stack", () => {
    const child = element(5, target);
    target.children = [child];
    parents.set(child._id as number, target._id as number);
    paint.stack = [child._id as number, target._id as number];
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });

  it("treats a z-index flip that removes the sibling from the front as visible", () => {
    paint.stack = [sibling._id as number, target._id as number];
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);
    paint.stack = [target._id as number];
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });
});

describe("IntersectionObserver v2 paint outsets", () => {
  it("detects a blur that reaches the target and clears it at opacity 0", () => {
    setRect(sibling._id as number, {
      x: 40,
      y: 30,
      top: 30,
      right: 80,
      bottom: 50,
      left: 40,
      width: 40,
      height: 20,
    });
    setStyle(sibling._id as number, { filter: "blur(50px)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(sibling._id as number, { filter: "blur(50px)", opacity: "0" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });

  it("detects a box-shadow that reaches the target and clears it at none", () => {
    setRect(sibling._id as number, {
      x: 60,
      y: 60,
      top: 60,
      right: 100,
      bottom: 80,
      left: 60,
      width: 40,
      height: 20,
    });
    setStyle(sibling._id as number, { "box-shadow": "-50px -50px 0 50px rgba(255, 0, 0, 0.7)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(sibling._id as number, { "box-shadow": "none" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });

  it("detects a text-shadow that reaches the target and clears it at none", () => {
    setRect(sibling._id as number, {
      x: 50,
      y: 0,
      top: 0,
      right: 90,
      bottom: 20,
      left: 50,
      width: 40,
      height: 20,
    });
    setStyle(sibling._id as number, { "text-shadow": "-100px 0 0 rgba(255, 0, 0, 0.7)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(false);

    styles.clear();
    setStyle(sibling._id as number, { "text-shadow": "none" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });

  it("does not expand an inset box-shadow outside its element", () => {
    setRect(sibling._id as number, {
      x: 200,
      y: 0,
      top: 0,
      right: 240,
      bottom: 20,
      left: 200,
      width: 40,
      height: 20,
    });
    setStyle(sibling._id as number, { "box-shadow": "inset 0 0 0 50px rgb(255, 0, 0)" });
    expect(firstEntryFor(target, { trackVisibility: true }).isVisible).toBe(true);
  });
});

describe("IntersectionObserver v2 delay", () => {
  it("delivers the first entry immediately and the trailing entry past the window", () => {
    const entries: any[] = [];
    const observer = new IO((records: any[]) => entries.push(...records), {
      trackVisibility: true,
      delay: 100,
    });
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

    clock = 111;
    runDue(99);
    flush();
    expect(entries).toHaveLength(2);
    expect(entries[1].time).toBe(111);
    expect(entries[1].time - entries[0].time).toBeGreaterThan(100);
    expect(entries[1].isVisible).toBe(false);
  });

  it("keeps lastNotifiedTime across a non-crossing check past the window", () => {
    const entries: any[] = [];
    const observer = new IO((records: any[]) => entries.push(...records), {
      trackVisibility: true,
      delay: 100,
    });
    clock = 10;
    observer.observe(target);
    flush();
    expect(entries).toHaveLength(1);

    clock = 120;
    bumpMutation();
    intersectionObserver.recheckIntersectionObservers("frame");
    expect(entries).toHaveLength(1);

    clock = 130;
    geom.isIntersecting = false;
    geom.ratio = 0;
    bumpMutation();
    intersectionObserver.recheckIntersectionObservers("frame");
    flush();
    expect(entries).toHaveLength(2);
  });

  it("cancels the pending delay timer on disconnect and on the last unobserve", () => {
    const entries: any[] = [];
    const observer = new IO((records: any[]) => entries.push(...records), {
      trackVisibility: true,
      delay: 100,
    });
    clock = 10;
    observer.observe(target);
    flush();
    clock = 40;
    geom.isIntersecting = false;
    geom.ratio = 0;
    bumpMutation();
    intersectionObserver.recheckIntersectionObservers("frame");
    expect(scheduled.size).toBeGreaterThan(0);
    observer.disconnect();
    expect(scheduled.size).toBe(0);
    clock = 111;
    runDue(999);
    flush();
    expect(entries).toHaveLength(1);

    const second: any[] = [];
    const other = new IO((records: any[]) => second.push(...records), {
      trackVisibility: true,
      delay: 100,
    });
    clock = 210;
    other.observe(target);
    flush();
    clock = 240;
    bumpMutation();
    intersectionObserver.recheckIntersectionObservers("frame");
    expect(scheduled.size).toBeGreaterThan(0);
    other.unobserve(target);
    expect(scheduled.size).toBe(0);
  });
});

describe("IntersectionObserver animation rechecks", () => {
  it("resolves every second poll while animating and delivers the transition", () => {
    const entries: any[] = [];
    const observer = new IO((records: any[]) => entries.push(...records));
    clock = 10;
    observer.observe(target);
    flush();
    expect(entries).toHaveLength(1);
    expect(entries[0].isIntersecting).toBe(true);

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
  });

  it("performs no resolves on an idle non-animating page", () => {
    const observer = new IO(() => {});
    clock = 10;
    observer.observe(target);
    flush();
    const geometryCalls = paint.intersectionCalls;
    const ensures = mock.ensure;
    for (let index = 0; index < 5; index++) {
      intersectionObserver.recheckIntersectionObservers("poll");
    }
    expect(paint.intersectionCalls).toBe(geometryCalls);
    expect(mock.ensure).toBe(ensures);
  });
});

describe("IntersectionObserver negative controls", () => {
  it("never scans occlusion or reports visibility for a v1 observer", () => {
    const entries: any[] = [];
    const observer = new IO((records: any[]) => entries.push(...records));
    clock = 10;
    observer.observe(target);
    flush();
    expect(entries).toHaveLength(1);
    expect(entries[0].isVisible).toBe(false);
    expect(paint.elementsFromPointCalls).toBe(0);

    setStyle(target._id as number, { opacity: "0.2" });
    clock = 130;
    bumpMutation();
    intersectionObserver.recheckIntersectionObservers("frame");
    flush();
    expect(entries).toHaveLength(1);
    expect(paint.elementsFromPointCalls).toBe(0);
  });

  it("never scans occlusion for a v2 observer whose target is not intersecting", () => {
    geom.isIntersecting = false;
    geom.ratio = 0;
    const entry = firstEntryFor(target, { trackVisibility: true });
    expect(entry.isIntersecting).toBe(false);
    expect(entry.isVisible).toBe(false);
    expect(paint.elementsFromPointCalls).toBe(0);
  });
});

describe("IntersectionObserver v2 parsing helpers", () => {
  it("parses paint outsets and effective transforms", () => {
    expect(
      intersectionObserver.parseBoxShadowOutset("-50px -50px 0 50px rgba(255, 0, 0, 0.7)"),
    ).toEqual({ top: 100, right: 0, bottom: 0, left: 100 });
    expect(intersectionObserver.parseBoxShadowOutset("inset 0 0 0 50px red")).toEqual({
      top: 0,
      right: 0,
      bottom: 0,
      left: 0,
    });
    expect(intersectionObserver.parseTextShadowOutset("-100px 0 0 rgba(255, 0, 0, 0.7)")).toEqual({
      top: 0,
      right: 0,
      bottom: 0,
      left: 100,
    });
    expect(intersectionObserver.parseBlurOutset("blur(50px)")).toBe(150);
    expect(intersectionObserver.isEffectiveVisualTransform("matrix(1, 0, 0, 1, 20, -10)")).toBe(
      false,
    );
    expect(intersectionObserver.isEffectiveVisualTransform("matrix(2, 0, 0, 2, 0, 0)")).toBe(true);
    expect(intersectionObserver.isEffectiveVisualTransform("translate(10px, 20px)")).toBe(false);
    expect(intersectionObserver.isEffectiveVisualTransform("scale(2)")).toBe(true);
  });
});
