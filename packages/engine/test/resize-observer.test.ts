// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ResizeObserver IDL surface, box measurement, depth-limited delivery, loop-error reporting, and
// the idle-page resolve skip. The page-script modules load through vi.importActual: engine's
// tsconfig must not type-check them.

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

type Sizes = [number, number, number, number];

type FakeNode = {
  nodeType: number;
  tagName?: string;
  isConnected?: boolean;
  _id?: number;
  parentNode?: FakeNode | null;
  parentElement?: FakeNode | null;
  style?: Record<string, string>;
  display?: string;
  paddingLeft?: string;
  paddingTop?: string;
  writingMode?: string;
  zoom?: string;
  host?: FakeNode;
  getBoundingClientRect?: () => { width: number; height: number };
};

const layout = {
  epoch: 1,
  clean: true,
  animating: false,
  sizes: new Map<number, Sizes>(),
  resolves: 0,
  boxesCalls: 0,
  isAnimating(): boolean {
    return layout.animating;
  },
  layoutClean(): boolean {
    return layout.clean;
  },
  layoutEpoch(): number {
    return layout.epoch;
  },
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
    style: {},
    display: "block",
    paddingLeft: "0px",
    paddingTop: "0px",
    writingMode: "horizontal-tb",
    zoom: "1",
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
    const values: Record<string, string> = {
      display: node.display ?? "block",
      "padding-left": node.paddingLeft ?? "0px",
      "padding-top": node.paddingTop ?? "0px",
      "writing-mode": node.writingMode ?? "horizontal-tb",
      zoom: node.zoom ?? "1",
    };
    return {
      ...values,
      getPropertyValue(name: string): string {
        return values[name] ?? "";
      },
    };
  },
};

class FakeErrorEvent {
  readonly type: string;
  readonly message: string;
  readonly error: unknown;
  readonly filename: string;

  constructor(type: string, init?: { message?: string; error?: unknown; filename?: string }) {
    this.type = type;
    this.message = init?.message ?? "";
    this.error = init?.error ?? null;
    this.filename = init?.filename ?? "";
  }
}

const scheduled = new Map<number, { callback: () => void; ms: number }>();
let nextTimerId = 1;

function schedule(callback: () => void, ms = 0): number {
  const id = nextTimerId++;
  scheduled.set(id, { callback, ms });
  return id;
}

function cancel(id: unknown): void {
  scheduled.delete(id as number);
}

function runDue(maxMs: number): void {
  for (const [id, task] of [...scheduled]) {
    if (task.ms > maxMs) continue;
    scheduled.delete(id);
    task.callback();
  }
}

function flush(): void {
  runDue(0);
}

function nextFrame(): void {
  runDue(16);
  runDue(0);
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

let resizeObserver: any;
let stateModule: any;
let exceptions: any;
let RO: any;

beforeAll(async () => {
  resizeObserver = await vi.importActual("../../page-script/src/resize-observer.ts");
  stateModule = await vi.importActual("../../page-script/src/state.ts");
  exceptions = await vi.importActual("../../page-script/src/exception-buffer.ts");
  stateModule.ksEventCtors.ErrorEvent = FakeErrorEvent;
  resizeObserver.installResizeObserver(win, schedule, cancel, defineEnumerableProto);
  RO = (globalThis as any).ResizeObserver;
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
  layout.epoch = 1;
  layout.clean = true;
  layout.animating = false;
  layout.resolves = 0;
  layout.boxesCalls = 0;
  layout.sizes.clear();
  stateModule.state.dom = layout;
  stateModule.state.scriptExecutionDisabled = false;
  stateModule.state.paintCacheViewportW = stateModule.state.paintViewportW;
  stateModule.state.paintCacheViewportH = stateModule.state.paintViewportH;
});

afterEach(() => {
  resizeObserver.resetResizeObserverForTests();
});

describe("ResizeObserver IDL surface", () => {
  it("exposes the constructor and prototype shape", () => {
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
      expect(typeof descriptor?.value).toBe("function");
      expect(descriptor?.value.length).toBe(length);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.writable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
    }
  });

  it("keeps ResizeObserverEntry and ResizeObserverSize unconstructible", () => {
    for (const name of ["ResizeObserverEntry", "ResizeObserverSize"] as const) {
      const constructor = (globalThis as any)[name];
      expect(constructor.name).toBe(name);
      expect(constructor.length).toBe(0);
      expect(constructor.prototype[Symbol.toStringTag]).toBe(name);
      expect(Object.getOwnPropertyDescriptor(constructor, "prototype")?.writable).toBe(false);
      expect(() => new constructor()).toThrow(TypeError);
    }
  });

  it("defines enumerable readonly prototype accessors with a brand check", () => {
    const entryPrototype = (globalThis as any).ResizeObserverEntry.prototype;
    for (const [name, getterName] of [
      ["target", "get target"],
      ["contentRect", "get contentRect"],
      ["borderBoxSize", "get borderBoxSize"],
      ["contentBoxSize", "get contentBoxSize"],
      ["devicePixelContentBoxSize", "get devicePixelContentBoxSize"],
    ] as const) {
      const descriptor = Object.getOwnPropertyDescriptor(entryPrototype, name);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.configurable).toBe(true);
      expect(descriptor?.set).toBeUndefined();
      expect(descriptor?.get?.name).toBe(getterName);
      expect(descriptor?.get?.length).toBe(0);
      expect(() => descriptor?.get?.call({})).toThrow(TypeError);
    }
    const sizePrototype = (globalThis as any).ResizeObserverSize.prototype;
    for (const name of ["inlineSize", "blockSize"] as const) {
      const descriptor = Object.getOwnPropertyDescriptor(sizePrototype, name);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.set).toBeUndefined();
      expect(() => descriptor?.get?.call({})).toThrow(TypeError);
    }
  });

  it("rejects a call without new and a missing or non-function callback", () => {
    expect(() => RO()).toThrow(TypeError);
    expect(() => new RO()).toThrow(TypeError);
    expect(() => new RO(1)).toThrow(TypeError);
  });

  it("brand-checks the prototype methods", () => {
    expect(() => RO.prototype.observe.call({}, element(3, body))).toThrow(TypeError);
    expect(() => RO.prototype.unobserve.call({}, element(3, body))).toThrow(TypeError);
    expect(() => RO.prototype.disconnect.call({})).toThrow(TypeError);
  });

  it("validates observe and unobserve arguments", () => {
    const observer = new RO(() => {});
    const target = element(3, body);
    expect(() => observer.observe()).toThrow(TypeError);
    expect(() => observer.observe(null)).toThrow(TypeError);
    expect(() => observer.observe({})).toThrow(TypeError);
    expect(() => observer.observe(target, "bad")).toThrow(TypeError);
    expect(() => observer.observe(target, { box: "invalid-box" })).toThrow(TypeError);
    expect(() => observer.observe(target, { box: Symbol("box") })).toThrow(TypeError);
    expect(() => observer.unobserve()).toThrow(TypeError);
    expect(() => observer.unobserve({})).toThrow(TypeError);
  });
});

describe("ResizeObserver entry geometry", () => {
  it("reports padding-relative contentRect and cached frozen size arrays", () => {
    layout.sizes.set(3, [100, 50, 120, 70]);
    const target = element(3, body, { paddingLeft: "7px", paddingTop: "3px" });
    const entries: any[] = [];
    const observer = new RO((records: any[]) => {
      entries.push(...records);
    });
    observer.observe(target);
    flush();
    expect(entries).toHaveLength(1);
    const entry = entries[0];
    expect(entry.target).toBe(target);
    expect(entry.contentRect.x).toBe(7);
    expect(entry.contentRect.left).toBe(7);
    expect(entry.contentRect.y).toBe(3);
    expect(entry.contentRect.top).toBe(3);
    expect(entry.contentRect.width).toBe(100);
    expect(entry.contentRect.height).toBe(50);
    expect(entry.contentRect.right).toBe(107);
    expect(entry.contentRect.bottom).toBe(53);
    expect(entry.borderBoxSize).toBe(entry.borderBoxSize);
    expect(entry.contentBoxSize).toBe(entry.contentBoxSize);
    expect(entry.devicePixelContentBoxSize).toBe(entry.devicePixelContentBoxSize);
    expect(Object.isFrozen(entry.borderBoxSize)).toBe(true);
    expect(Object.isFrozen(entry.contentBoxSize)).toBe(true);
    expect(Object.isFrozen(entry.devicePixelContentBoxSize)).toBe(true);
    expect(entry.borderBoxSize[0]).toBeInstanceOf((globalThis as any).ResizeObserverSize);
    expect(entry.borderBoxSize[0].inlineSize).toBe(120);
    expect(entry.borderBoxSize[0].blockSize).toBe(70);
    expect(entry.contentBoxSize[0].inlineSize).toBe(100);
    expect(entry.contentBoxSize[0].blockSize).toBe(50);
    expect(entry.devicePixelContentBoxSize[0].inlineSize).toBe(100);
    expect(entry.devicePixelContentBoxSize[0].blockSize).toBe(50);
  });

  it("builds contentRect from DOMRectReadOnly when the page has one", () => {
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
    Object.defineProperty(globalThis, "DOMRectReadOnly", { configurable: true, value: FakeRect });
    try {
      layout.sizes.set(3, [100, 50, 120, 70]);
      const entries: any[] = [];
      new RO((records: any[]) => {
        entries.push(...records);
      }).observe(element(3, body));
      flush();
      expect(entries[0].contentRect).toBeInstanceOf(FakeRect);
      expect(entries[0].contentRect.width).toBe(100);
      expect(entries[0].contentRect.height).toBe(50);
    } finally {
      Reflect.deleteProperty(globalThis, "DOMRectReadOnly");
    }
  });

  it("maps physical boxes onto logical axes for a vertical writing mode", () => {
    layout.sizes.set(3, [50, 100, 50, 100]);
    const entries: any[] = [];
    new RO((records: any[]) => {
      entries.push(...records);
    }).observe(element(3, body, { writingMode: "vertical-lr" }));
    flush();
    expect(entries).toHaveLength(1);
    expect(entries[0].contentRect.width).toBe(50);
    expect(entries[0].contentRect.height).toBe(100);
    expect(entries[0].contentBoxSize[0].inlineSize).toBe(100);
    expect(entries[0].contentBoxSize[0].blockSize).toBe(50);
  });

  it("re-notifies with swapped axes when the writing mode changes", () => {
    layout.sizes.set(3, [50, 100, 50, 100]);
    const target = element(3, body, { writingMode: "vertical-lr" });
    const entries: any[] = [];
    new RO((records: any[]) => {
      entries.push(...records);
    }).observe(target);
    flush();
    expect(entries).toHaveLength(1);
    target.writingMode = "horizontal-tb";
    layout.clean = false;
    resizeObserver.recheckResizeObservers("poll");
    expect(entries).toHaveLength(2);
    expect(entries[1].contentBoxSize[0].inlineSize).toBe(50);
    expect(entries[1].contentBoxSize[0].blockSize).toBe(100);
  });

  it("scales device-pixel-content-box by the device pixel ratio", () => {
    win.devicePixelRatio = 2;
    layout.sizes.set(3, [100, 50, 120, 70]);
    const entries: any[] = [];
    new RO((records: any[]) => {
      entries.push(...records);
    }).observe(element(3, body), { box: "device-pixel-content-box" });
    flush();
    expect(entries).toHaveLength(1);
    expect(entries[0].devicePixelContentBoxSize[0].inlineSize).toBe(200);
    expect(entries[0].devicePixelContentBoxSize[0].blockSize).toBe(100);
  });
});

describe("ResizeObserver box-specific filtering", () => {
  it("fires a border-box observer on a padding change", () => {
    layout.sizes.set(3, [100, 50, 120, 70]);
    const entries: any[] = [];
    const observer = new RO((records: any[]) => {
      entries.push(...records);
    });
    observer.observe(element(3, body, { paddingLeft: "10px" }), { box: "border-box" });
    flush();
    expect(entries).toHaveLength(1);
    layout.sizes.set(3, [100, 50, 130, 70]);
    layout.clean = false;
    resizeObserver.recheckResizeObservers("poll");
    expect(entries).toHaveLength(2);
    expect(entries[1].borderBoxSize[0].inlineSize).toBe(130);
  });

  it("ignores a width and padding trade that keeps the border box constant", () => {
    layout.sizes.set(3, [100, 50, 120, 70]);
    const entries: any[] = [];
    new RO((records: any[]) => {
      entries.push(...records);
    }).observe(element(3, body, { paddingLeft: "10px" }), { box: "border-box" });
    flush();
    expect(entries).toHaveLength(1);
    layout.sizes.set(3, [90, 50, 120, 70]);
    layout.clean = false;
    resizeObserver.recheckResizeObservers("poll");
    expect(entries).toHaveLength(1);
  });

  it("re-observing with a different box overrides the previous one", () => {
    layout.sizes.set(3, [100, 50, 120, 70]);
    const target = element(3, body);
    const entries: any[] = [];
    const observer = new RO((records: any[]) => {
      entries.push(...records);
    });
    observer.observe(target);
    flush();
    expect(entries).toHaveLength(1);
    observer.observe(target, { box: "border-box" });
    flush();
    expect(entries).toHaveLength(2);
    expect(entries[1].borderBoxSize[0].inlineSize).toBe(120);
  });

  it("coalesces duplicate synchronous observes into one entry", () => {
    layout.sizes.set(3, [100, 50, 120, 70]);
    const target = element(3, body);
    const entries: any[] = [];
    const observer = new RO((records: any[]) => {
      entries.push(...records);
    });
    observer.observe(target);
    observer.observe(target);
    flush();
    expect(entries).toHaveLength(1);
  });
});

describe("ResizeObserver delivery loop", () => {
  it("calculates depth through parent chains and shadow roots", () => {
    expect(resizeObserver.calculateDepthForNode(documentNode)).toBe(0);
    expect(resizeObserver.calculateDepthForNode(html)).toBe(1);
    expect(resizeObserver.calculateDepthForNode(body)).toBe(2);
    const div = element(3, body);
    expect(resizeObserver.calculateDepthForNode(div)).toBe(3);
    const detached = element(4, documentNode);
    detached.parentNode = null;
    expect(resizeObserver.calculateDepthForNode(detached)).toBe(0);
    const shadowRoot: FakeNode = { nodeType: 11, parentNode: null, host: div };
    expect(resizeObserver.calculateDepthForNode(element(5, shadowRoot))).toBe(5);
  });

  it("delivers a shadow child observed inside the host callback in the same loop", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    const host = element(3, body);
    const shadowEntries: any[] = [];
    let shadowObserver: any = null;
    let hostCalls = 0;
    const observer = new RO(() => {
      hostCalls++;
      if (shadowObserver !== null) return;
      const shadowRoot: FakeNode = { nodeType: 11, parentNode: null, host };
      const child = element(9, shadowRoot);
      layout.sizes.set(9, [20, 20, 20, 20]);
      shadowObserver = new RO((records: any[]) => {
        shadowEntries.push(...records);
      });
      shadowObserver.observe(child);
    });
    observer.observe(host);
    flush();
    expect(hostCalls).toBe(1);
    expect(shadowEntries).toHaveLength(1);
    expect(shadowEntries[0].contentRect.width).toBe(20);
    expect(dispatched).toHaveLength(0);
  });

  it("delivers depth-limited rounds, reports the loop error once, and finishes next frame", () => {
    const t1 = element(3, body);
    const t2 = element(4, t1);
    const t3 = element(5, t2);
    for (const id of [3, 4, 5]) layout.sizes.set(id, [100, 100, 100, 100]);
    const rounds: number[] = [];
    const observer = new RO((records: any[]) => {
      rounds.push(records.length);
      if (rounds.length > 3) return;
      const width = 100 + rounds.length;
      if (rounds.length === 3) {
        // The last delivered target is the deepest, so only the shallower two are left over.
        layout.sizes.set(3, [width, 100, width, 100]);
        layout.sizes.set(4, [width, 100, width, 100]);
      } else {
        for (const id of [3, 4, 5]) layout.sizes.set(id, [width, 100, width, 100]);
      }
      layout.clean = false;
    });
    observer.observe(t1);
    observer.observe(t2);
    observer.observe(t3);
    flush();
    expect(rounds).toEqual([3, 2, 1]);
    expect(dispatched).toHaveLength(1);
    expect((dispatched[0] as FakeErrorEvent).message).toBe(
      "ResizeObserver loop completed with undelivered notifications.",
    );
    nextFrame();
    expect(rounds).toEqual([3, 2, 1, 2]);
    expect(dispatched).toHaveLength(1);
  });

  it("does not re-enter the loop from the window error handler", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    let callbacks = 0;
    let errors = 0;
    win.onerror = () => {
      errors++;
      layout.sizes.set(3, [200, 100, 200, 100]);
      layout.clean = false;
      resizeObserver.recheckResizeObservers("frame");
    };
    const observer = new RO(() => {
      callbacks++;
      layout.sizes.set(3, [100 + callbacks, 100, 100 + callbacks, 100]);
      layout.clean = false;
    });
    observer.observe(element(3, body));
    flush();
    expect(errors).toBe(1);
    expect(callbacks).toBe(1);
  });

  it("reports a throwing callback and keeps running other observers", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    layout.sizes.set(4, [50, 50, 50, 50]);
    const ran: number[] = [];
    const first = new RO(() => {
      throw new Error("boom");
    });
    const second = new RO((records: any[]) => {
      ran.push(records.length);
    });
    first.observe(element(3, body));
    second.observe(element(4, body));
    flush();
    expect(ran).toEqual([1]);
    const recorded = exceptions.drainExceptions();
    expect(recorded).toHaveLength(1);
    expect(recorded[0].scriptId).toBe("resize-observer");
    expect(recorded[0].url).toBe("/__ks_resize_observer.js");
    expect(recorded[0].message).toBe("boom");
    expect(dispatched).toHaveLength(1);
    expect((dispatched[0] as FakeErrorEvent).message).toContain("boom");
  });
});

describe("ResizeObserver lifecycle and resolve budget", () => {
  it("performs no layout resolves while an idle page's layout is unchanged", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    new RO(() => {}).observe(element(3, body));
    flush();
    const before = resizeObserver.resizeObserverStats();
    const resolves = layout.resolves;
    const prepares = mock.ensure;
    for (let i = 0; i < 5; i++) resizeObserver.recheckResizeObservers("poll");
    const after = resizeObserver.resizeObserverStats();
    expect(after.skipped - before.skipped).toBe(5);
    expect(layout.resolves).toBe(resolves);
    expect(mock.ensure).toBe(prepares);
  });

  it("force-resolves only every fourth poll while animating", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    layout.animating = true;
    new RO(() => {}).observe(element(3, body));
    flush();
    const before = resizeObserver.resizeObserverStats();
    const resolves = layout.resolves;
    for (let i = 0; i < 8; i++) resizeObserver.recheckResizeObservers("poll");
    const after = resizeObserver.resizeObserverStats();
    expect(after.forced - before.forced).toBe(2);
    expect(after.free - before.free).toBe(6);
    expect(layout.resolves - resolves).toBe(2);
  });

  it("stops notifications and the poll timer on unobserve", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    layout.sizes.set(4, [50, 50, 50, 50]);
    const t1 = element(3, body);
    const t2 = element(4, body);
    const entries: any[] = [];
    const observer = new RO((records: any[]) => {
      entries.push(...records);
    });
    observer.observe(t1);
    observer.observe(t2);
    flush();
    expect(entries).toHaveLength(2);
    expect(scheduled.size).toBe(1);
    observer.unobserve(t1);
    expect(scheduled.size).toBe(1);
    observer.unobserve(t2);
    expect(scheduled.size).toBe(0);
    layout.sizes.set(3, [200, 100, 200, 100]);
    layout.clean = false;
    resizeObserver.recheckResizeObservers("poll");
    expect(entries).toHaveLength(2);
  });

  it("clears the poll timer on disconnect", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    const observer = new RO(() => {});
    observer.observe(element(3, body));
    flush();
    expect(scheduled.size).toBe(1);
    observer.disconnect();
    expect(scheduled.size).toBe(0);
  });

  it("reports a disconnected target as zero without forcing layout", () => {
    layout.sizes.set(3, [100, 100, 100, 100]);
    const entries: any[] = [];
    new RO((records: any[]) => {
      entries.push(...records);
    }).observe(element(3, documentNode, { isConnected: false }));
    flush();
    expect(entries).toHaveLength(1);
    expect(entries[0].contentRect.width).toBe(0);
    expect(entries[0].borderBoxSize[0].inlineSize).toBe(0);
    expect(layout.boxesCalls).toBe(0);
    expect(layout.resolves).toBe(0);
    expect(mock.ensure).toBe(0);
  });

  it("reports a non-replaced inline target as zero and never re-fires", () => {
    layout.sizes.set(3, [100, 20, 100, 20]);
    const span = element(3, body, { tagName: "SPAN", display: "inline" });
    const entries: any[] = [];
    new RO((records: any[]) => {
      entries.push(...records);
    }).observe(span);
    flush();
    expect(entries).toHaveLength(1);
    expect(entries[0].contentRect.width).toBe(0);
    layout.sizes.set(3, [200, 20, 200, 20]);
    layout.clean = false;
    resizeObserver.recheckResizeObservers("poll");
    expect(entries).toHaveLength(1);
  });
});
