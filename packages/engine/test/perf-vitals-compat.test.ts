// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Track 11: the Window-realm performance vitals entries, EventCounts, buffered observer
// lookup and the legacy PerformanceTiming/PerformanceNavigation interfaces. page-script loads
// through vi.importActual so engine's tsconfig never type-checks it.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface EntryBase {
  readonly id: number;
  readonly name: string;
  readonly entryType: string;
  readonly startTime: number;
  readonly duration: number;
  readonly navigationId: number;
  toJSON(): Record<string, unknown>;
}

interface RectInput {
  x?: number;
  y?: number;
  width?: number;
  height?: number;
}

interface LayoutShiftAttributionInput {
  node?: object | null;
  previousRect: RectInput;
  currentRect: RectInput;
}

interface LayoutShiftInput {
  name?: string;
  startTime?: number;
  duration?: number;
  value: number;
  hadRecentInput?: boolean;
  lastInputTime?: number;
  sources?: readonly LayoutShiftAttributionInput[];
}

interface LargestContentfulPaintInput {
  name?: string;
  startTime?: number;
  duration?: number;
  renderTime?: number;
  loadTime?: number;
  size?: number;
  id?: string;
  url?: string;
  element?: object | null;
  paintTime?: number;
  presentationTime?: number | null;
}

interface PerformanceEventTimingInput {
  name: string;
  startTime?: number;
  duration: number;
  processingStart?: number;
  processingEnd?: number;
  cancelable?: boolean;
  target?: object | null;
  targetSelector?: string;
  interactionId?: number;
  isFirstInputEligible?: boolean;
}

interface TaskAttributionInput {
  containerType?: string;
  containerSrc?: string;
  containerId?: string;
  containerName?: string;
}

interface LongTaskInput {
  name?: string;
  startTime?: number;
  duration?: number;
  attribution?: readonly TaskAttributionInput[];
}

interface PerformanceElementTimingInput {
  name?: string;
  startTime?: number;
  duration?: number;
  renderTime?: number;
  loadTime?: number;
  intersectionRect?: RectInput;
  identifier?: string;
  naturalWidth?: number;
  naturalHeight?: number;
  id?: string;
  element?: object | null;
  url?: string;
  paintTime?: number;
  presentationTime?: number | null;
}

interface EventCountsView {
  readonly size: number;
  get(key: string): number | undefined;
  has(key: string): boolean;
  forEach(
    callback: (value: number, key: string, counts: EventCountsView) => void,
    thisArg?: unknown,
  ): void;
  keys(): IterableIterator<string>;
  values(): IterableIterator<number>;
  entries(): IterableIterator<[string, number]>;
  [Symbol.iterator](): IterableIterator<[string, number]>;
}

interface TimingView {
  toJSON(): Record<string, number>;
}

interface NavigationView {
  toJSON(): { type: number; redirectCount: number };
}

interface HostLike {
  PerformanceEntry: { readonly prototype: object };
  createBaseEntry(name: string, entryType: string, startTime: number, duration: number): EntryBase;
  appendToTimeline?(entry: EntryBase): void;
  notifyObservers(entry: EntryBase): void;
  now(): number;
  createDOMRectReadOnly?(x: number, y: number, w: number, h: number): object;
  isWorker?: boolean;
}

interface SubsystemLike {
  readonly interfaces: Readonly<Record<string, Function>>;
  readonly eventCounts: EventCountsView;
  readonly interactionCount: number;
  createPerformanceTiming(backing: Readonly<Record<string, number>>): TimingView;
  createPerformanceNavigation(backing: { type: number; redirectCount: number }): NavigationView;
  recordPaintTiming(name: string, paintTime?: number, presentationTime?: number | null): void;
  recordLargestContentfulPaint(input: LargestContentfulPaintInput): void;
  recordLayoutShift(input: LayoutShiftInput): void;
  recordEventTiming(input: PerformanceEventTimingInput): void;
  recordLongTask(input: LongTaskInput): void;
  recordElementTiming(input: PerformanceElementTimingInput): void;
  recordVisibilityState(state: "visible" | "hidden", startTime?: number): void;
  getBufferedEntries(entryType: string, durationThreshold?: number): EntryBase[];
  matchesEventDurationThreshold(entry: EntryBase, durationThreshold?: number): boolean;
}

interface PerfVitalsModule {
  WINDOW_VITALS_ENTRY_TYPES: readonly string[];
  WORKER_SUPPORTED_ENTRY_TYPES: readonly string[];
  DEFAULT_EVENT_DURATION_THRESHOLD_MS: number;
  MIN_EVENT_DURATION_THRESHOLD_MS: number;
  PERFORMANCE_TIMING_ATTRIBUTES: readonly string[];
  VITALS_BUFFER_CAPS: Readonly<Record<string, number>>;
  createPerfVitalsSubsystem(host: HostLike): SubsystemLike;
}

interface BaseRecord {
  id: number;
  name: string;
  entryType: string;
  startTime: number;
  duration: number;
  navigationId: number;
}

const ENTRY_TOKEN = Symbol("testPerformanceEntry");
const baseRecords = new WeakMap<object, BaseRecord>();
let nextEntryId = 1;

function baseRecordFor(receiver: object): BaseRecord {
  const record = baseRecords.get(receiver);
  if (record === undefined) throw new TypeError("Illegal invocation");
  return record;
}

// The same shape performance.ts publishes: brand-checked base getters plus a toJSON snapshot.
class TestPerformanceEntry {
  constructor(
    token: unknown,
    name: string,
    entryType: string,
    startTime: number,
    duration: number,
  ) {
    if (token !== ENTRY_TOKEN) throw new TypeError("Illegal constructor");
    baseRecords.set(this, {
      id: nextEntryId++,
      name,
      entryType,
      startTime,
      duration,
      navigationId: 1,
    });
  }
  get id(): number {
    return baseRecordFor(this).id;
  }
  get name(): string {
    return baseRecordFor(this).name;
  }
  get entryType(): string {
    return baseRecordFor(this).entryType;
  }
  get startTime(): number {
    return baseRecordFor(this).startTime;
  }
  get duration(): number {
    return baseRecordFor(this).duration;
  }
  get navigationId(): number {
    return baseRecordFor(this).navigationId;
  }
  toJSON(): Record<string, unknown> {
    const record = baseRecordFor(this);
    return {
      id: record.id,
      name: record.name,
      entryType: record.entryType,
      startTime: record.startTime,
      duration: record.duration,
      navigationId: record.navigationId,
    };
  }
  get [Symbol.toStringTag](): string {
    return "PerformanceEntry";
  }
}

interface TestHost {
  host: HostLike;
  notifications: EntryBase[];
  appended: EntryBase[];
  advance(ms: number): void;
}

function createTestHost(options: { isWorker?: boolean } = {}): TestHost {
  const notifications: EntryBase[] = [];
  const appended: EntryBase[] = [];
  let current = 0;
  return {
    host: {
      PerformanceEntry: TestPerformanceEntry,
      createBaseEntry: (name, entryType, startTime, duration) =>
        new TestPerformanceEntry(ENTRY_TOKEN, name, entryType, startTime, duration),
      appendToTimeline: (entry) => {
        appended.push(entry);
      },
      notifyObservers: (entry) => {
        notifications.push(entry);
      },
      now: () => current,
      isWorker: options.isWorker,
    },
    notifications,
    appended,
    advance: (ms) => {
      current += ms;
    },
  };
}

function interfaceObject(subsystem: SubsystemLike, name: string): Function {
  const value = subsystem.interfaces[name];
  if (typeof value !== "function") throw new Error(`${name} is not an interface object`);
  return value;
}

function prototypeOf(subsystem: SubsystemLike, name: string): object {
  const prototype: object = interfaceObject(subsystem, name).prototype;
  return prototype;
}

function getterOf(prototype: object, name: string): (this: object) => unknown {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
  if (descriptor === undefined || descriptor.get === undefined) {
    throw new Error(`${name} has no getter`);
  }
  const get = descriptor.get;
  return function (this: object): unknown {
    return Reflect.apply(get, this, []);
  };
}

function readProperty(target: unknown, name: string): unknown {
  if (target === null || typeof target !== "object") return undefined;
  return Reflect.get(target, name);
}

function isInstance(value: unknown, constructor: Function): boolean {
  if (value === null || typeof value !== "object") return false;
  return value instanceof constructor;
}

function strictAssign(target: object, name: string, value: number): void {
  "use strict";
  (target as Record<string, number>)[name] = value;
}

function entryAt(entries: readonly EntryBase[], index: number): EntryBase {
  const entry = entries[index];
  if (entry === undefined) throw new Error(`missing entry at ${index}`);
  return entry;
}

const INTERFACE_NAMES = [
  "PerformancePaintTiming",
  "LargestContentfulPaint",
  "LayoutShift",
  "LayoutShiftAttribution",
  "PerformanceEventTiming",
  "EventCounts",
  "PerformanceLongTaskTiming",
  "TaskAttributionTiming",
  "PerformanceElementTiming",
  "VisibilityStateEntry",
  "PerformanceTiming",
  "PerformanceNavigation",
] as const;

const INTERFACE_GETTERS: Readonly<Record<string, readonly string[]>> = {
  PerformancePaintTiming: ["paintTime", "presentationTime"],
  LargestContentfulPaint: [
    "loadTime",
    "renderTime",
    "size",
    "id",
    "url",
    "element",
    "paintTime",
    "presentationTime",
  ],
  LayoutShift: ["value", "hadRecentInput", "lastInputTime", "sources"],
  LayoutShiftAttribution: ["node", "previousRect", "currentRect"],
  PerformanceEventTiming: [
    "processingStart",
    "processingEnd",
    "cancelable",
    "target",
    "targetSelector",
    "interactionId",
  ],
  EventCounts: ["size"],
  PerformanceLongTaskTiming: ["attribution"],
  TaskAttributionTiming: ["containerType", "containerSrc", "containerId", "containerName"],
  PerformanceElementTiming: [
    "renderTime",
    "loadTime",
    "intersectionRect",
    "identifier",
    "naturalWidth",
    "naturalHeight",
    "id",
    "element",
    "url",
    "paintTime",
    "presentationTime",
  ],
  VisibilityStateEntry: [],
  PerformanceTiming: [
    "navigationStart",
    "unloadEventStart",
    "unloadEventEnd",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "responseStart",
    "responseEnd",
    "domLoading",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
  ],
  PerformanceNavigation: ["type", "redirectCount"],
};

let vitals: PerfVitalsModule;

beforeAll(async () => {
  vitals = await vi.importActual<PerfVitalsModule>("../../page-script/src/perf-vitals-compat.ts");
}, 30_000);

describe("supportedEntryTypes contract", () => {
  it("publishes a frozen, strictly sorted Window list with all 12 vitals types", () => {
    const types = vitals.WINDOW_VITALS_ENTRY_TYPES;
    expect(Object.isFrozen(types)).toBe(true);
    expect([...types].sort()).toEqual([...types]);
    expect(types).toEqual([
      "element",
      "event",
      "first-input",
      "largest-contentful-paint",
      "layout-shift",
      "longtask",
      "mark",
      "measure",
      "navigation",
      "paint",
      "resource",
      "visibility-state",
    ]);
  });

  it("keeps workers on the Resource Timeline subset with no Window-only surface", () => {
    expect(vitals.WORKER_SUPPORTED_ENTRY_TYPES).toEqual(["mark", "measure", "resource"]);
    const { host } = createTestHost({ isWorker: true });
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    expect(Object.keys(subsystem.interfaces)).toEqual([]);
    expect(subsystem.interactionCount).toBe(0);
    expect(subsystem.eventCounts.size).toBe(0);
    expect(subsystem.getBufferedEntries("visibility-state")).toEqual([]);
    subsystem.recordPaintTiming("first-paint", 1);
    subsystem.recordEventTiming({ name: "click", duration: 200 });
    expect(subsystem.getBufferedEntries("paint")).toEqual([]);
    expect(subsystem.getBufferedEntries("event", 0)).toEqual([]);
    expect(subsystem.eventCounts.size).toBe(0);
  });
});

describe("paint and largest contentful paint", () => {
  it("records each paint milestone once and serializes the PaintTimingMixin", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    subsystem.recordPaintTiming("first-paint", 10);
    subsystem.recordPaintTiming("first-paint", 99);
    subsystem.recordPaintTiming("first-contentful-paint", 20, 25);

    const entries = subsystem.getBufferedEntries("paint");
    expect(entries.length).toBe(2);
    const first = entryAt(entries, 0);
    const fcp = entryAt(entries, 1);
    expect(readProperty(first, "name")).toBe("first-paint");
    expect(readProperty(first, "entryType")).toBe("paint");
    expect(readProperty(first, "startTime")).toBe(10);
    expect(readProperty(first, "duration")).toBe(0);
    expect(readProperty(first, "paintTime")).toBe(10);
    expect(readProperty(first, "presentationTime")).toBeNull();
    expect(readProperty(fcp, "startTime")).toBe(25);
    expect(readProperty(fcp, "paintTime")).toBe(20);
    expect(readProperty(fcp, "presentationTime")).toBe(25);

    const paintCtor = interfaceObject(subsystem, "PerformancePaintTiming");
    expect(isInstance(first, paintCtor)).toBe(true);
    expect(isInstance(first, TestPerformanceEntry)).toBe(true);
    const baseStart = getterOf(TestPerformanceEntry.prototype, "startTime");
    expect(baseStart.call(first)).toBe(10);
    const paintTime = getterOf(prototypeOf(subsystem, "PerformancePaintTiming"), "paintTime");
    expect(paintTime.call(fcp)).toBe(20);

    const json = fcp.toJSON();
    expect(json["paintTime"]).toBe(20);
    expect(json["presentationTime"]).toBe(25);
    expect(json["startTime"]).toBe(25);
  });

  it("records an observer-only LCP entry and omits element from toJSON", () => {
    const { host, notifications } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    const element = { tagName: "IMG" };
    subsystem.recordLargestContentfulPaint({
      renderTime: 30,
      loadTime: 10,
      size: 123.7,
      id: "hero",
      url: "https://page.test/hero.png",
      element,
    });

    expect(subsystem.getBufferedEntries("largest-contentful-paint").length).toBe(1);
    expect(notifications.length).toBe(1);
    const entry = entryAt(subsystem.getBufferedEntries("largest-contentful-paint"), 0);
    expect(readProperty(entry, "startTime")).toBe(30);
    expect(readProperty(entry, "renderTime")).toBe(30);
    expect(readProperty(entry, "loadTime")).toBe(10);
    expect(readProperty(entry, "size")).toBe(123);
    expect(readProperty(entry, "id")).toBe("hero");
    expect(readProperty(entry, "url")).toBe("https://page.test/hero.png");
    expect(readProperty(entry, "element")).toBe(element);
    expect(readProperty(entry, "paintTime")).toBe(30);
    expect(readProperty(entry, "presentationTime")).toBeNull();

    const json = entry.toJSON();
    expect(json["size"]).toBe(123);
    expect(json["renderTime"]).toBe(30);
    expect("element" in json).toBe(false);
    const lcpCtor = interfaceObject(subsystem, "LargestContentfulPaint");
    expect(isInstance(entry, lcpCtor)).toBe(true);
  });
});

describe("layout instability", () => {
  it("exposes frozen sources and omits them from LayoutShift toJSON", () => {
    const { host, notifications } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    const node = { nodeType: 1 };
    subsystem.recordLayoutShift({
      value: 0.25,
      hadRecentInput: true,
      lastInputTime: 12,
      sources: [{ node, previousRect: { x: 1, y: 2, width: 3, height: 4 }, currentRect: { x: 5 } }],
    });

    expect(notifications.length).toBe(1);
    const entry = entryAt(subsystem.getBufferedEntries("layout-shift"), 0);
    expect(readProperty(entry, "value")).toBe(0.25);
    expect(readProperty(entry, "hadRecentInput")).toBe(true);
    expect(readProperty(entry, "lastInputTime")).toBe(12);
    const sources = readProperty(entry, "sources");
    if (!Array.isArray(sources)) throw new Error("sources is not an array");
    expect(Object.isFrozen(sources)).toBe(true);
    expect(sources.length).toBe(1);
    const attribution = readProperty(sources, "0");
    expect(readProperty(attribution, "node")).toBe(node);
    expect(readProperty(readProperty(attribution, "previousRect"), "x")).toBe(1);
    expect(readProperty(readProperty(attribution, "currentRect"), "x")).toBe(5);

    const attributionCtor = interfaceObject(subsystem, "LayoutShiftAttribution");
    expect(isInstance(attribution, attributionCtor)).toBe(true);
    expect(isInstance(attribution, TestPerformanceEntry)).toBe(false);

    const json = entry.toJSON();
    expect(json["value"]).toBe(0.25);
    expect(json["hadRecentInput"]).toBe(true);
    expect(json["lastInputTime"]).toBe(12);
    expect("sources" in json).toBe(false);
  });
});

describe("event timing and EventCounts", () => {
  it("counts events, tracks interactions and emits first-input once", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    subsystem.recordEventTiming({
      name: "click",
      duration: 50,
      processingStart: 20,
      processingEnd: 70,
      cancelable: true,
      target: { nodeType: 1 },
      targetSelector: "#go",
      interactionId: 7,
    });
    subsystem.recordEventTiming({ name: "click", duration: 50, interactionId: 7 });
    subsystem.recordEventTiming({ name: "keydown", duration: 50, interactionId: 0 });

    expect(subsystem.eventCounts.get("click")).toBe(2);
    expect(subsystem.eventCounts.get("keydown")).toBe(1);
    expect(subsystem.eventCounts.get("missing")).toBeUndefined();
    expect(subsystem.eventCounts.has("click")).toBe(true);
    expect(subsystem.eventCounts.size).toBe(2);
    expect(subsystem.interactionCount).toBe(1);
    expect([...subsystem.eventCounts.keys()]).toEqual(["click", "keydown"]);
    expect([...subsystem.eventCounts.values()]).toEqual([2, 1]);
    expect([...subsystem.eventCounts.entries()]).toEqual([
      ["click", 2],
      ["keydown", 1],
    ]);
    expect([...subsystem.eventCounts].length).toBe(2);
    const visited: string[] = [];
    subsystem.eventCounts.forEach((value, key) => {
      visited.push(`${key}:${value}`);
    });
    expect(visited).toEqual(["click:2", "keydown:1"]);

    expect(subsystem.getBufferedEntries("first-input").length).toBe(1);
    expect(subsystem.getBufferedEntries("event", 16).length).toBe(3);

    const entry = entryAt(subsystem.getBufferedEntries("event", 16), 0);
    expect(readProperty(entry, "processingStart")).toBe(20);
    expect(readProperty(entry, "processingEnd")).toBe(70);
    expect(readProperty(entry, "cancelable")).toBe(true);
    expect(readProperty(entry, "targetSelector")).toBe("#go");
    expect(readProperty(entry, "interactionId")).toBe(7);
    expect("target" in entry.toJSON()).toBe(false);
    const eventCtor = interfaceObject(subsystem, "PerformanceEventTiming");
    expect(isInstance(entry, eventCtor)).toBe(true);
  });

  it("applies the default, floor and explicit duration thresholds", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    subsystem.recordEventTiming({ name: "click", duration: 50 });
    subsystem.recordEventTiming({ name: "tiny", duration: 10 });
    const click = entryAt(subsystem.getBufferedEntries("event", 16), 0);

    expect(vitals.DEFAULT_EVENT_DURATION_THRESHOLD_MS).toBe(104);
    expect(vitals.MIN_EVENT_DURATION_THRESHOLD_MS).toBe(16);
    expect(subsystem.matchesEventDurationThreshold(click)).toBe(false);
    expect(subsystem.matchesEventDurationThreshold(click, 16)).toBe(true);
    expect(subsystem.getBufferedEntries("event").length).toBe(0);
    expect(subsystem.getBufferedEntries("event", 16).length).toBe(1);
    const floorEntries = subsystem.getBufferedEntries("event", 0);
    expect(floorEntries.length).toBe(1);
    expect(readProperty(entryAt(floorEntries, 0), "name")).toBe("click");
  });
});

describe("long tasks and element timing", () => {
  it("exposes frozen task attribution entries", () => {
    const { host, notifications } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    subsystem.recordLongTask({
      startTime: 5,
      duration: 60,
      attribution: [
        {
          containerType: "iframe",
          containerSrc: "https://page.test/frame",
          containerId: "frame-id",
          containerName: "frame-name",
        },
      ],
    });

    expect(notifications.length).toBe(1);
    const entry = entryAt(subsystem.getBufferedEntries("longtask"), 0);
    expect(readProperty(entry, "name")).toBe("unknown");
    expect(readProperty(entry, "entryType")).toBe("longtask");
    const attribution = readProperty(entry, "attribution");
    if (!Array.isArray(attribution)) throw new Error("attribution is not an array");
    expect(Object.isFrozen(attribution)).toBe(true);
    const task = readProperty(attribution, "0");
    expect(readProperty(task, "entryType")).toBe("taskattribution");
    expect(readProperty(task, "containerType")).toBe("iframe");
    expect(readProperty(task, "containerSrc")).toBe("https://page.test/frame");
    expect(readProperty(task, "containerId")).toBe("frame-id");
    expect(readProperty(task, "containerName")).toBe("frame-name");
    const taskCtor = interfaceObject(subsystem, "TaskAttributionTiming");
    expect(isInstance(task, taskCtor)).toBe(true);
    expect(isInstance(task, TestPerformanceEntry)).toBe(true);

    const json = entry.toJSON();
    const attributionJson = json["attribution"];
    expect(Array.isArray(attributionJson)).toBe(true);
    expect(readProperty(readProperty(attributionJson, "0"), "containerType")).toBe("iframe");
  });

  it("records element timing with paint mixin and omits element from toJSON", () => {
    const { host, notifications } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    const element = { tagName: "IMG" };
    subsystem.recordElementTiming({
      identifier: "hero-image",
      renderTime: 40,
      loadTime: 15,
      intersectionRect: { x: 1, y: 2, width: 300, height: 150 },
      naturalWidth: 640,
      naturalHeight: 480,
      id: "hero",
      element,
      url: "https://page.test/hero.png",
    });

    expect(notifications.length).toBe(1);
    const entry = entryAt(subsystem.getBufferedEntries("element"), 0);
    expect(readProperty(entry, "name")).toBe("hero-image");
    expect(readProperty(entry, "startTime")).toBe(40);
    expect(readProperty(entry, "renderTime")).toBe(40);
    expect(readProperty(entry, "loadTime")).toBe(15);
    expect(readProperty(entry, "identifier")).toBe("hero-image");
    expect(readProperty(entry, "naturalWidth")).toBe(640);
    expect(readProperty(entry, "naturalHeight")).toBe(480);
    expect(readProperty(entry, "id")).toBe("hero");
    expect(readProperty(entry, "element")).toBe(element);
    expect(readProperty(entry, "url")).toBe("https://page.test/hero.png");
    expect(readProperty(readProperty(entry, "intersectionRect"), "width")).toBe(300);
    const json = entry.toJSON();
    expect("element" in json).toBe(false);
    expect(json["naturalWidth"]).toBe(640);
  });
});

describe("visibility state", () => {
  it("buffers the initial visible entry and notifies on later state changes", () => {
    const { host, notifications } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    const initial = entryAt(subsystem.getBufferedEntries("visibility-state"), 0);
    expect(readProperty(initial, "name")).toBe("visible");
    expect(readProperty(initial, "entryType")).toBe("visibility-state");
    expect(readProperty(initial, "startTime")).toBe(0);
    expect(readProperty(initial, "duration")).toBe(0);
    expect(notifications.length).toBe(0);

    subsystem.recordVisibilityState("hidden", 42);
    expect(notifications.length).toBe(1);
    expect(readProperty(notifications[0], "name")).toBe("hidden");
    expect(readProperty(notifications[0], "startTime")).toBe(42);
    expect(subsystem.getBufferedEntries("visibility-state").length).toBe(2);
    const ctor = interfaceObject(subsystem, "VisibilityStateEntry");
    expect(isInstance(initial, ctor)).toBe(true);
    expect(Object.prototype.toString.call(initial)).toBe("[object VisibilityStateEntry]");
  });
});

describe("negative controls", () => {
  it("throws Illegal constructor for every interface and Illegal invocation for getters", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    for (const name of INTERFACE_NAMES) {
      const ctor = interfaceObject(subsystem, name);
      expect(ctor.length, name).toBe(0);
      expect(() => Reflect.construct(ctor, []), name).toThrowError(/Illegal constructor/);
      const prototype = prototypeOf(subsystem, name);
      for (const member of INTERFACE_GETTERS[name] ?? []) {
        expect(() => getterOf(prototype, member).call({}), `${name}.${member}`).toThrowError(
          /Illegal invocation/,
        );
      }
    }
  });

  it("rejects a subclass getter on a plain base entry", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    const plain = host.createBaseEntry("plain", "mark", 0, 0);
    const paintTime = getterOf(prototypeOf(subsystem, "PerformancePaintTiming"), "paintTime");
    expect(() => paintTime.call(plain)).toThrowError(/Illegal invocation/);
    const timing = getterOf(prototypeOf(subsystem, "PerformanceTiming"), "navigationStart");
    expect(() => timing.call(plain)).toThrowError(/Illegal invocation/);
  });

  it("keeps every buffer at its cap under 500 rapid emissions", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    subsystem.recordPaintTiming("first-paint", 1);
    subsystem.recordPaintTiming("first-contentful-paint", 2);
    for (let index = 0; index < 500; index++) {
      subsystem.recordPaintTiming("first-paint", index);
      subsystem.recordLargestContentfulPaint({ renderTime: index });
      subsystem.recordLayoutShift({ value: index });
      subsystem.recordEventTiming({ name: "click", duration: 200 });
      subsystem.recordLongTask({ duration: index });
      subsystem.recordElementTiming({ renderTime: index });
      subsystem.recordVisibilityState("hidden", index);
    }
    expect(subsystem.getBufferedEntries("paint").length).toBe(vitals.VITALS_BUFFER_CAPS["paint"]);
    expect(subsystem.getBufferedEntries("first-input").length).toBe(
      vitals.VITALS_BUFFER_CAPS["first-input"],
    );
    expect(subsystem.getBufferedEntries("largest-contentful-paint").length).toBe(
      vitals.VITALS_BUFFER_CAPS["largest-contentful-paint"],
    );
    expect(subsystem.getBufferedEntries("layout-shift").length).toBe(
      vitals.VITALS_BUFFER_CAPS["layout-shift"],
    );
    expect(subsystem.getBufferedEntries("event", 16).length).toBe(
      vitals.VITALS_BUFFER_CAPS["event"],
    );
    expect(subsystem.getBufferedEntries("longtask").length).toBe(
      vitals.VITALS_BUFFER_CAPS["longtask"],
    );
    expect(subsystem.getBufferedEntries("element").length).toBe(
      vitals.VITALS_BUFFER_CAPS["element"],
    );
    expect(subsystem.getBufferedEntries("visibility-state").length).toBe(
      vitals.VITALS_BUFFER_CAPS["visibility-state"],
    );
    expect(subsystem.eventCounts.get("click")).toBe(500);
  });
});

describe("legacy PerformanceTiming and PerformanceNavigation", () => {
  it("reflects live backing updates and serializes all 21 timing attributes", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    const attributes = vitals.PERFORMANCE_TIMING_ATTRIBUTES;
    expect(attributes.length).toBe(21);
    const backing: Record<string, number> = {};
    for (const [index, attribute] of attributes.entries()) backing[attribute] = index + 1;

    const timing = subsystem.createPerformanceTiming(backing);
    const ctor = interfaceObject(subsystem, "PerformanceTiming");
    expect(isInstance(timing, ctor)).toBe(true);
    expect(Object.getPrototypeOf(timing)).toBe(ctor.prototype);
    expect(Object.prototype.toString.call(timing)).toBe("[object PerformanceTiming]");
    for (const attribute of attributes) {
      expect(readProperty(timing, attribute), attribute).toBe(backing[attribute]);
    }

    backing["navigationStart"] = 99;
    expect(readProperty(timing, "navigationStart")).toBe(99);
    const json = timing.toJSON();
    expect(Object.keys(json)).toEqual([...attributes]);
    expect(json["navigationStart"]).toBe(99);
    expect(json["loadEventEnd"]).toBe(21);
  });

  it("brands PerformanceNavigation and pins its constants on constructor and prototype", () => {
    const { host } = createTestHost();
    const subsystem = vitals.createPerfVitalsSubsystem(host);
    const backing = { type: 1, redirectCount: 2 };
    const navigation = subsystem.createPerformanceNavigation(backing);
    const ctor = interfaceObject(subsystem, "PerformanceNavigation");
    expect(isInstance(navigation, ctor)).toBe(true);
    expect(Object.getPrototypeOf(navigation)).toBe(ctor.prototype);
    expect(Object.prototype.toString.call(navigation)).toBe("[object PerformanceNavigation]");
    expect(navigation.toJSON()).toEqual({ type: 1, redirectCount: 2 });
    backing.type = 2;
    expect(readProperty(navigation, "type")).toBe(2);

    const constants: ReadonlyArray<readonly [string, number]> = [
      ["TYPE_NAVIGATE", 0],
      ["TYPE_RELOAD", 1],
      ["TYPE_BACK_FORWARD", 2],
      ["TYPE_RESERVED", 255],
    ];
    for (const [name, value] of constants) {
      for (const target of [ctor, ctor.prototype]) {
        expect(Reflect.get(target, name), name).toBe(value);
        expect(Object.getOwnPropertyDescriptor(target, name), name).toEqual({
          value,
          writable: false,
          enumerable: true,
          configurable: false,
        });
      }
    }
    expect(() => strictAssign(ctor, "TYPE_NAVIGATE", 9)).toThrow(TypeError);
    expect(Reflect.get(ctor, "TYPE_NAVIGATE")).toBe(0);
  });
});
