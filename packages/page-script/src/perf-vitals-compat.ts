// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Window-realm performance entries beyond the base timeline: paint, LCP, layout shift, event
// timing, long tasks, element timing, visibility state and legacy timing/navigation. Each realm
// builds its own classes, branded through the base PerformanceEntry the installer passes in.

/** Strictly sorted Window-realm supportedEntryTypes (Performance Timeline L2 §4.3). */
export const WINDOW_VITALS_ENTRY_TYPES: readonly string[] = Object.freeze([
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

/** Workers keep the Resource Timeline subset: every vitals interface is [Exposed=Window]. */
export const WORKER_SUPPORTED_ENTRY_TYPES: readonly string[] = Object.freeze([
  "mark",
  "measure",
  "resource",
]);

/** Event Timing §4.2 default durationThreshold. */
export const DEFAULT_EVENT_DURATION_THRESHOLD_MS = 104;
/** Event Timing §4.2 floor: shorter events never count however low the threshold is set. */
export const MIN_EVENT_DURATION_THRESHOLD_MS = 16;

/** The 21 legacy PerformanceTiming attributes, in navigation-timing.idl order. */
export const PERFORMANCE_TIMING_ATTRIBUTES: readonly string[] = Object.freeze([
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
]);

/** Per-type buffer caps: the newest entry is kept and the oldest evicted. */
export const VITALS_BUFFER_CAPS: Readonly<Record<string, number>> = Object.freeze({
  paint: 2,
  "first-input": 1,
  "largest-contentful-paint": 150,
  "layout-shift": 150,
  event: 150,
  element: 150,
  longtask: 200,
  "visibility-state": 50,
});

const ILLEGAL_INVOCATION = "Illegal invocation";
const ILLEGAL_CONSTRUCTOR = "Illegal constructor";

const PAINT_TOKEN = Symbol("kitesurfPerformancePaintTiming");
const LCP_TOKEN = Symbol("kitesurfLargestContentfulPaint");
const ATTRIBUTION_TOKEN = Symbol("kitesurfLayoutShiftAttribution");
const LAYOUT_SHIFT_TOKEN = Symbol("kitesurfLayoutShift");
const EVENT_TIMING_TOKEN = Symbol("kitesurfPerformanceEventTiming");
const EVENT_COUNTS_TOKEN = Symbol("kitesurfEventCounts");
const TASK_ATTRIBUTION_TOKEN = Symbol("kitesurfTaskAttributionTiming");
const LONG_TASK_TOKEN = Symbol("kitesurfPerformanceLongTaskTiming");
const ELEMENT_TIMING_TOKEN = Symbol("kitesurfPerformanceElementTiming");
const VISIBILITY_STATE_TOKEN = Symbol("kitesurfVisibilityStateEntry");
const TIMING_TOKEN = Symbol("kitesurfPerformanceTiming");
const NAVIGATION_TOKEN = Symbol("kitesurfPerformanceNavigation");

export type PaintTimingName = "first-paint" | "first-contentful-paint";
export type VisibilityStateName = "visible" | "hidden";

/** A DOMRectReadOnly input; missing members default to 0. */
export interface RectInput {
  readonly x?: number;
  readonly y?: number;
  readonly width?: number;
  readonly height?: number;
}

export interface LayoutShiftAttributionInput {
  readonly node?: object | null;
  readonly previousRect: RectInput;
  readonly currentRect: RectInput;
}

export interface LayoutShiftInput {
  readonly name?: string;
  readonly startTime?: number;
  readonly duration?: number;
  readonly value: number;
  readonly hadRecentInput?: boolean;
  readonly lastInputTime?: number;
  readonly sources?: readonly LayoutShiftAttributionInput[];
}

export interface LargestContentfulPaintInput {
  readonly name?: string;
  readonly startTime?: number;
  readonly duration?: number;
  readonly renderTime?: number;
  readonly loadTime?: number;
  readonly size?: number;
  readonly id?: string;
  readonly url?: string;
  readonly element?: object | null;
  readonly paintTime?: number;
  readonly presentationTime?: number | null;
}

export interface PerformanceEventTimingInput {
  readonly name: string;
  readonly startTime?: number;
  readonly duration: number;
  readonly processingStart?: number;
  readonly processingEnd?: number;
  readonly cancelable?: boolean;
  readonly target?: object | null;
  readonly targetSelector?: string;
  readonly interactionId?: number;
  readonly isFirstInputEligible?: boolean;
}

export interface TaskAttributionInput {
  readonly containerType?: string;
  readonly containerSrc?: string;
  readonly containerId?: string;
  readonly containerName?: string;
}

export interface LongTaskInput {
  readonly name?: string;
  readonly startTime?: number;
  readonly duration?: number;
  readonly attribution?: readonly TaskAttributionInput[];
}

export interface PerformanceElementTimingInput {
  readonly name?: string;
  readonly startTime?: number;
  readonly duration?: number;
  readonly renderTime?: number;
  readonly loadTime?: number;
  readonly intersectionRect?: RectInput;
  readonly identifier?: string;
  readonly naturalWidth?: number;
  readonly naturalHeight?: number;
  readonly id?: string;
  readonly element?: object | null;
  readonly url?: string;
  readonly paintTime?: number;
  readonly presentationTime?: number | null;
}

/** The branded base entry the host's PerformanceEntry constructor produces. */
export interface PerformanceEntryBase {
  readonly id: number;
  readonly name: string;
  readonly entryType: string;
  readonly startTime: number;
  readonly duration: number;
  readonly navigationId: number;
  toJSON(): Record<string, unknown>;
}

export interface LayoutShiftAttributionView {
  readonly node: object | null;
  readonly previousRect: object;
  readonly currentRect: object;
  toJSON(): Record<string, unknown>;
}

/** The readonly maplike surface of EventCounts. */
export interface EventCountsLike {
  readonly size: number;
  get(key: string): number | undefined;
  has(key: string): boolean;
  forEach(
    callback: (value: number, key: string, counts: EventCountsLike) => void,
    thisArg?: unknown,
  ): void;
  keys(): IterableIterator<string>;
  values(): IterableIterator<number>;
  entries(): IterableIterator<[string, number]>;
  [Symbol.iterator](): IterableIterator<[string, number]>;
}

export interface PerformanceTimingView {
  readonly navigationStart: number;
  readonly unloadEventStart: number;
  readonly unloadEventEnd: number;
  readonly redirectStart: number;
  readonly redirectEnd: number;
  readonly fetchStart: number;
  readonly domainLookupStart: number;
  readonly domainLookupEnd: number;
  readonly connectStart: number;
  readonly connectEnd: number;
  readonly secureConnectionStart: number;
  readonly requestStart: number;
  readonly responseStart: number;
  readonly responseEnd: number;
  readonly domLoading: number;
  readonly domInteractive: number;
  readonly domContentLoadedEventStart: number;
  readonly domContentLoadedEventEnd: number;
  readonly domComplete: number;
  readonly loadEventStart: number;
  readonly loadEventEnd: number;
  toJSON(): Record<string, number>;
}

export interface PerformanceNavigationView {
  readonly type: number;
  readonly redirectCount: number;
  toJSON(): { type: number; redirectCount: number };
}

export interface PerfVitalsHost {
  /** Realm's PerformanceEntry class + factory to construct branded base instances. */
  readonly PerformanceEntry: { readonly prototype: object };
  readonly createBaseEntry: (
    name: string,
    entryType: string,
    startTime: number,
    duration: number,
  ) => PerformanceEntryBase;
  /** Appends an entry to the page timeline (for getEntries / buffered observers). */
  readonly appendToTimeline?: (entry: PerformanceEntryBase) => void;
  /** Delivers an entry to active PerformanceObservers matching entryType. */
  readonly notifyObservers: (entry: PerformanceEntryBase) => void;
  /** Current high-res clock ms. */
  readonly now: () => number;
  /** Optional DOMRectReadOnly factory for LayoutShiftAttribution / ElementTiming rects. */
  readonly createDOMRectReadOnly?: (x: number, y: number, w: number, h: number) => object;
  /** True in WorkerGlobalScope -> returns empty/no-op Window-only surface. */
  readonly isWorker?: boolean;
}

export interface PerfVitalsSubsystem {
  /** Window-only interface objects, keyed by their published global name; empty in a worker. */
  readonly interfaces: Readonly<Record<string, Function>>;
  /** [SameObject] performance.eventCounts. */
  readonly eventCounts: EventCountsLike;
  /** performance.interactionCount: the number of distinct non-zero interaction IDs. */
  readonly interactionCount: number;
  createPerformanceTiming(backing: Readonly<Record<string, number>>): PerformanceTimingView;
  createPerformanceNavigation(backing: {
    type: number;
    redirectCount: number;
  }): PerformanceNavigationView;
  recordPaintTiming(
    name: PaintTimingName,
    paintTime?: number,
    presentationTime?: number | null,
  ): void;
  recordLargestContentfulPaint(input: LargestContentfulPaintInput): void;
  recordLayoutShift(input: LayoutShiftInput): void;
  recordEventTiming(input: PerformanceEventTimingInput): void;
  recordLongTask(input: LongTaskInput): void;
  recordElementTiming(input: PerformanceElementTimingInput): void;
  recordVisibilityState(state: VisibilityStateName, startTime?: number): void;
  getBufferedEntries(entryType: string, durationThreshold?: number): PerformanceEntryBase[];
  matchesEventDurationThreshold(entry: PerformanceEntryBase, durationThreshold?: number): boolean;
}

interface PaintRecord {
  paintTime: number;
  presentationTime: number | null;
}

interface LargestContentfulPaintRecord {
  loadTime: number;
  renderTime: number;
  size: number;
  id: string;
  url: string;
  element: object | null;
  paintTime: number;
  presentationTime: number | null;
}

interface LayoutShiftRecord {
  value: number;
  hadRecentInput: boolean;
  lastInputTime: number;
  sources: readonly LayoutShiftAttributionView[];
}

interface LayoutShiftAttributionRecord {
  node: object | null;
  previousRect: object;
  currentRect: object;
}

interface EventTimingRecord {
  processingStart: number;
  processingEnd: number;
  cancelable: boolean;
  target: object | null;
  targetSelector: string;
  interactionId: number;
}

interface LongTaskRecord {
  attribution: readonly PerformanceEntryBase[];
}

interface TaskAttributionRecord {
  containerType: string;
  containerSrc: string;
  containerId: string;
  containerName: string;
}

interface ElementTimingRecord {
  renderTime: number;
  loadTime: number;
  intersectionRect: object;
  identifier: string;
  naturalWidth: number;
  naturalHeight: number;
  id: string;
  element: object | null;
  url: string;
  paintTime: number;
  presentationTime: number | null;
}

interface TimingRecord {
  backing: Readonly<Record<string, number>>;
}

interface NavigationRecord {
  backing: { type: number; redirectCount: number };
}

interface EventCountsRecord {
  counts: Map<string, number>;
}

interface VitalsBuffers {
  paint: PerformanceEntryBase[];
  firstInput: PerformanceEntryBase[];
  largestContentfulPaint: PerformanceEntryBase[];
  layoutShift: PerformanceEntryBase[];
  event: PerformanceEntryBase[];
  longTask: PerformanceEntryBase[];
  element: PerformanceEntryBase[];
  visibilityState: PerformanceEntryBase[];
}

const nonNegative = (value: number | undefined): number =>
  typeof value === "number" && Number.isFinite(value) ? Math.max(0, value) : 0;

const toUint32 = (value: number | undefined): number =>
  typeof value === "number" && Number.isFinite(value) ? Math.max(0, Math.floor(value)) >>> 0 : 0;

const isObject = (value: unknown): value is object => value !== null && typeof value === "object";

/**
 * Creates one realm's vitals subsystem. The returned interface objects are branded against the
 * host's PerformanceEntry, so instanceof and base getters keep working across the boundary.
 */
export function createPerfVitalsSubsystem(host: PerfVitalsHost): PerfVitalsSubsystem {
  const enabled = host.isWorker !== true;
  const performanceEntryPrototype: object = host.PerformanceEntry.prototype;
  const baseToJSON: unknown = Reflect.get(performanceEntryPrototype, "toJSON");

  const brandCheck = <T>(records: WeakMap<object, T>, receiver: object): T => {
    const record = records.get(receiver);
    if (record === undefined) throw new TypeError(ILLEGAL_INVOCATION);
    return record;
  };

  const baseEntryJSON = (entry: object): Record<string, unknown> => {
    if (typeof baseToJSON !== "function") {
      throw new TypeError("PerformanceEntry.prototype.toJSON is not callable");
    }
    const json: unknown = Reflect.apply(baseToJSON, entry, []);
    if (!isObject(json)) {
      throw new TypeError("PerformanceEntry.prototype.toJSON must return an object");
    }
    const record: Record<string, unknown> = {};
    for (const key of Object.keys(json)) record[key] = Reflect.get(json, key);
    return record;
  };

  const instantiate = <T extends object>(prototype: object): T => Object.create(prototype);

  const createEntry = (
    prototype: object,
    name: string,
    entryType: string,
    startTime: number,
    duration: number,
  ): PerformanceEntryBase => {
    const entry = host.createBaseEntry(name, entryType, startTime, duration);
    Object.setPrototypeOf(entry, prototype);
    return entry;
  };

  const defineGetter = (
    prototype: object,
    name: string,
    read: (receiver: object) => unknown,
  ): void => {
    const getter = function (this: unknown): unknown {
      if (!isObject(this)) throw new TypeError(ILLEGAL_INVOCATION);
      return read(this);
    };
    try {
      Object.defineProperty(getter, "name", { configurable: true, value: `get ${name}` });
    } catch {}
    Object.defineProperty(prototype, name, {
      configurable: true,
      enumerable: true,
      get: getter,
    });
  };

  const defineOperation = (
    prototype: object,
    key: PropertyKey,
    operation: (this: object, ...args: unknown[]) => unknown,
    length: number,
  ): void => {
    Object.defineProperty(operation, "length", { configurable: true, value: length });
    Object.defineProperty(prototype, key, {
      configurable: true,
      enumerable: true,
      writable: true,
      value: operation,
    });
  };

  const defineClassSurface = (
    constructor: object,
    prototype: object,
    name: string,
    length: number,
  ): void => {
    Object.defineProperty(prototype, Symbol.toStringTag, { configurable: true, value: name });
    Object.defineProperty(constructor, "name", { configurable: true, value: name });
    Object.defineProperty(constructor, "length", { configurable: true, value: length });
    Object.defineProperty(constructor, "prototype", { writable: false });
  };

  const defineConstant = (target: object, name: string, value: number): void => {
    Object.defineProperty(target, name, {
      value,
      writable: false,
      enumerable: true,
      configurable: false,
    });
  };

  const createRect = (input: RectInput | undefined): object => {
    const x = nonNegative(input?.x);
    const y = nonNegative(input?.y);
    const width = nonNegative(input?.width);
    const height = nonNegative(input?.height);
    if (host.createDOMRectReadOnly !== undefined) {
      return host.createDOMRectReadOnly(x, y, width, height);
    }
    return Object.freeze({
      x,
      y,
      width,
      height,
      top: y,
      right: x + width,
      bottom: y + height,
      left: x,
    });
  };

  // --- Paint Timing --------------------------------------------------------

  const paintData = new WeakMap<object, PaintRecord>();
  const recordedPaintNames = new Set<string>();

  function PerformancePaintTiming(this: object, token?: unknown): void {
    if (token !== PAINT_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(PerformancePaintTiming.prototype, performanceEntryPrototype);
  defineClassSurface(
    PerformancePaintTiming,
    PerformancePaintTiming.prototype,
    "PerformancePaintTiming",
    0,
  );
  defineGetter(
    PerformancePaintTiming.prototype,
    "paintTime",
    (receiver) => brandCheck(paintData, receiver).paintTime,
  );
  defineGetter(
    PerformancePaintTiming.prototype,
    "presentationTime",
    (receiver) => brandCheck(paintData, receiver).presentationTime,
  );
  function performancePaintTimingToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(paintData, this);
    return {
      ...baseEntryJSON(this),
      paintTime: record.paintTime,
      presentationTime: record.presentationTime,
    };
  }
  defineOperation(PerformancePaintTiming.prototype, "toJSON", performancePaintTimingToJSON, 0);

  // --- Largest Contentful Paint -------------------------------------------

  const largestContentfulPaintData = new WeakMap<object, LargestContentfulPaintRecord>();

  function LargestContentfulPaint(this: object, token?: unknown): void {
    if (token !== LCP_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(LargestContentfulPaint.prototype, performanceEntryPrototype);
  defineClassSurface(
    LargestContentfulPaint,
    LargestContentfulPaint.prototype,
    "LargestContentfulPaint",
    0,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "loadTime",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).loadTime,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "renderTime",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).renderTime,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "size",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).size,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "id",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).id,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "url",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).url,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "element",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).element,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "paintTime",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).paintTime,
  );
  defineGetter(
    LargestContentfulPaint.prototype,
    "presentationTime",
    (receiver) => brandCheck(largestContentfulPaintData, receiver).presentationTime,
  );
  function largestContentfulPaintToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(largestContentfulPaintData, this);
    return {
      ...baseEntryJSON(this),
      loadTime: record.loadTime,
      renderTime: record.renderTime,
      size: record.size,
      id: record.id,
      url: record.url,
      paintTime: record.paintTime,
      presentationTime: record.presentationTime,
    };
  }
  defineOperation(LargestContentfulPaint.prototype, "toJSON", largestContentfulPaintToJSON, 0);

  // --- Layout Instability --------------------------------------------------

  const layoutShiftAttributionData = new WeakMap<object, LayoutShiftAttributionRecord>();
  const layoutShiftData = new WeakMap<object, LayoutShiftRecord>();

  function LayoutShiftAttribution(this: object, token?: unknown): void {
    if (token !== ATTRIBUTION_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  defineClassSurface(
    LayoutShiftAttribution,
    LayoutShiftAttribution.prototype,
    "LayoutShiftAttribution",
    0,
  );
  defineGetter(
    LayoutShiftAttribution.prototype,
    "node",
    (receiver) => brandCheck(layoutShiftAttributionData, receiver).node,
  );
  defineGetter(
    LayoutShiftAttribution.prototype,
    "previousRect",
    (receiver) => brandCheck(layoutShiftAttributionData, receiver).previousRect,
  );
  defineGetter(
    LayoutShiftAttribution.prototype,
    "currentRect",
    (receiver) => brandCheck(layoutShiftAttributionData, receiver).currentRect,
  );
  function layoutShiftAttributionToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(layoutShiftAttributionData, this);
    return { previousRect: record.previousRect, currentRect: record.currentRect };
  }
  defineOperation(LayoutShiftAttribution.prototype, "toJSON", layoutShiftAttributionToJSON, 0);

  function LayoutShift(this: object, token?: unknown): void {
    if (token !== LAYOUT_SHIFT_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(LayoutShift.prototype, performanceEntryPrototype);
  defineClassSurface(LayoutShift, LayoutShift.prototype, "LayoutShift", 0);
  defineGetter(
    LayoutShift.prototype,
    "value",
    (receiver) => brandCheck(layoutShiftData, receiver).value,
  );
  defineGetter(
    LayoutShift.prototype,
    "hadRecentInput",
    (receiver) => brandCheck(layoutShiftData, receiver).hadRecentInput,
  );
  defineGetter(
    LayoutShift.prototype,
    "lastInputTime",
    (receiver) => brandCheck(layoutShiftData, receiver).lastInputTime,
  );
  defineGetter(
    LayoutShift.prototype,
    "sources",
    (receiver) => brandCheck(layoutShiftData, receiver).sources,
  );
  function layoutShiftToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(layoutShiftData, this);
    return {
      ...baseEntryJSON(this),
      value: record.value,
      hadRecentInput: record.hadRecentInput,
      lastInputTime: record.lastInputTime,
    };
  }
  defineOperation(LayoutShift.prototype, "toJSON", layoutShiftToJSON, 0);

  // --- Event Timing --------------------------------------------------------

  const eventTimingData = new WeakMap<object, EventTimingRecord>();
  const eventCountsData = new WeakMap<object, EventCountsRecord>();
  const interactionIds = new Set<number>();
  let firstInputEmitted = false;

  function PerformanceEventTiming(this: object, token?: unknown): void {
    if (token !== EVENT_TIMING_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(PerformanceEventTiming.prototype, performanceEntryPrototype);
  defineClassSurface(
    PerformanceEventTiming,
    PerformanceEventTiming.prototype,
    "PerformanceEventTiming",
    0,
  );
  defineGetter(
    PerformanceEventTiming.prototype,
    "processingStart",
    (receiver) => brandCheck(eventTimingData, receiver).processingStart,
  );
  defineGetter(
    PerformanceEventTiming.prototype,
    "processingEnd",
    (receiver) => brandCheck(eventTimingData, receiver).processingEnd,
  );
  defineGetter(
    PerformanceEventTiming.prototype,
    "cancelable",
    (receiver) => brandCheck(eventTimingData, receiver).cancelable,
  );
  defineGetter(
    PerformanceEventTiming.prototype,
    "target",
    (receiver) => brandCheck(eventTimingData, receiver).target,
  );
  defineGetter(
    PerformanceEventTiming.prototype,
    "targetSelector",
    (receiver) => brandCheck(eventTimingData, receiver).targetSelector,
  );
  defineGetter(
    PerformanceEventTiming.prototype,
    "interactionId",
    (receiver) => brandCheck(eventTimingData, receiver).interactionId,
  );
  function performanceEventTimingToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(eventTimingData, this);
    return {
      ...baseEntryJSON(this),
      processingStart: record.processingStart,
      processingEnd: record.processingEnd,
      cancelable: record.cancelable,
      targetSelector: record.targetSelector,
      interactionId: record.interactionId,
    };
  }
  defineOperation(PerformanceEventTiming.prototype, "toJSON", performanceEventTimingToJSON, 0);

  function EventCounts(this: object, token?: unknown): void {
    if (token !== EVENT_COUNTS_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  defineClassSurface(EventCounts, EventCounts.prototype, "EventCounts", 0);
  defineGetter(
    EventCounts.prototype,
    "size",
    (receiver) => brandCheck(eventCountsData, receiver).counts.size,
  );
  function eventCountsGet(this: object, key: unknown): number | undefined {
    return brandCheck(eventCountsData, this).counts.get(String(key));
  }
  function eventCountsHas(this: object, key: unknown): boolean {
    return brandCheck(eventCountsData, this).counts.has(String(key));
  }
  function eventCountsForEach(this: object, callback: unknown, thisArg?: unknown): void {
    const { counts } = brandCheck(eventCountsData, this);
    if (typeof callback !== "function") {
      throw new TypeError(
        "Failed to execute 'forEach' on 'EventCounts': parameter 1 is not of type 'Function'.",
      );
    }
    for (const [key, value] of counts) {
      Reflect.apply(callback, thisArg, [value, key, this]);
    }
  }
  function eventCountsKeys(this: object): IterableIterator<string> {
    return brandCheck(eventCountsData, this).counts.keys();
  }
  function eventCountsValues(this: object): IterableIterator<number> {
    return brandCheck(eventCountsData, this).counts.values();
  }
  function eventCountsEntries(this: object): IterableIterator<[string, number]> {
    return brandCheck(eventCountsData, this).counts.entries();
  }
  defineOperation(EventCounts.prototype, "get", eventCountsGet, 1);
  defineOperation(EventCounts.prototype, "has", eventCountsHas, 1);
  defineOperation(EventCounts.prototype, "forEach", eventCountsForEach, 1);
  defineOperation(EventCounts.prototype, "keys", eventCountsKeys, 0);
  defineOperation(EventCounts.prototype, "values", eventCountsValues, 0);
  defineOperation(EventCounts.prototype, "entries", eventCountsEntries, 0);
  defineOperation(EventCounts.prototype, Symbol.iterator, eventCountsEntries, 0);

  const eventCounts = instantiate<EventCountsLike>(EventCounts.prototype);
  eventCountsData.set(eventCounts, { counts: new Map() });

  // --- Long Tasks ----------------------------------------------------------

  const longTaskData = new WeakMap<object, LongTaskRecord>();
  const taskAttributionData = new WeakMap<object, TaskAttributionRecord>();

  function TaskAttributionTiming(this: object, token?: unknown): void {
    if (token !== TASK_ATTRIBUTION_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(TaskAttributionTiming.prototype, performanceEntryPrototype);
  defineClassSurface(
    TaskAttributionTiming,
    TaskAttributionTiming.prototype,
    "TaskAttributionTiming",
    0,
  );
  defineGetter(
    TaskAttributionTiming.prototype,
    "containerType",
    (receiver) => brandCheck(taskAttributionData, receiver).containerType,
  );
  defineGetter(
    TaskAttributionTiming.prototype,
    "containerSrc",
    (receiver) => brandCheck(taskAttributionData, receiver).containerSrc,
  );
  defineGetter(
    TaskAttributionTiming.prototype,
    "containerId",
    (receiver) => brandCheck(taskAttributionData, receiver).containerId,
  );
  defineGetter(
    TaskAttributionTiming.prototype,
    "containerName",
    (receiver) => brandCheck(taskAttributionData, receiver).containerName,
  );
  function taskAttributionTimingToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(taskAttributionData, this);
    return {
      ...baseEntryJSON(this),
      containerType: record.containerType,
      containerSrc: record.containerSrc,
      containerId: record.containerId,
      containerName: record.containerName,
    };
  }
  defineOperation(TaskAttributionTiming.prototype, "toJSON", taskAttributionTimingToJSON, 0);

  function PerformanceLongTaskTiming(this: object, token?: unknown): void {
    if (token !== LONG_TASK_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(PerformanceLongTaskTiming.prototype, performanceEntryPrototype);
  defineClassSurface(
    PerformanceLongTaskTiming,
    PerformanceLongTaskTiming.prototype,
    "PerformanceLongTaskTiming",
    0,
  );
  defineGetter(
    PerformanceLongTaskTiming.prototype,
    "attribution",
    (receiver) => brandCheck(longTaskData, receiver).attribution,
  );
  function performanceLongTaskTimingToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(longTaskData, this);
    return {
      ...baseEntryJSON(this),
      attribution: record.attribution.map((entry) => entry.toJSON()),
    };
  }
  defineOperation(
    PerformanceLongTaskTiming.prototype,
    "toJSON",
    performanceLongTaskTimingToJSON,
    0,
  );

  // --- Element Timing ------------------------------------------------------

  const elementTimingData = new WeakMap<object, ElementTimingRecord>();

  function PerformanceElementTiming(this: object, token?: unknown): void {
    if (token !== ELEMENT_TIMING_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(PerformanceElementTiming.prototype, performanceEntryPrototype);
  defineClassSurface(
    PerformanceElementTiming,
    PerformanceElementTiming.prototype,
    "PerformanceElementTiming",
    0,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "renderTime",
    (receiver) => brandCheck(elementTimingData, receiver).renderTime,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "loadTime",
    (receiver) => brandCheck(elementTimingData, receiver).loadTime,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "intersectionRect",
    (receiver) => brandCheck(elementTimingData, receiver).intersectionRect,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "identifier",
    (receiver) => brandCheck(elementTimingData, receiver).identifier,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "naturalWidth",
    (receiver) => brandCheck(elementTimingData, receiver).naturalWidth,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "naturalHeight",
    (receiver) => brandCheck(elementTimingData, receiver).naturalHeight,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "id",
    (receiver) => brandCheck(elementTimingData, receiver).id,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "element",
    (receiver) => brandCheck(elementTimingData, receiver).element,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "url",
    (receiver) => brandCheck(elementTimingData, receiver).url,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "paintTime",
    (receiver) => brandCheck(elementTimingData, receiver).paintTime,
  );
  defineGetter(
    PerformanceElementTiming.prototype,
    "presentationTime",
    (receiver) => brandCheck(elementTimingData, receiver).presentationTime,
  );
  function performanceElementTimingToJSON(this: object): Record<string, unknown> {
    const record = brandCheck(elementTimingData, this);
    return {
      ...baseEntryJSON(this),
      renderTime: record.renderTime,
      loadTime: record.loadTime,
      intersectionRect: record.intersectionRect,
      identifier: record.identifier,
      naturalWidth: record.naturalWidth,
      naturalHeight: record.naturalHeight,
      id: record.id,
      url: record.url,
      paintTime: record.paintTime,
      presentationTime: record.presentationTime,
    };
  }
  defineOperation(PerformanceElementTiming.prototype, "toJSON", performanceElementTimingToJSON, 0);

  // --- Visibility State ----------------------------------------------------

  const visibilityStateEntries = new WeakSet<object>();

  function VisibilityStateEntry(this: object, token?: unknown): void {
    if (token !== VISIBILITY_STATE_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  Object.setPrototypeOf(VisibilityStateEntry.prototype, performanceEntryPrototype);
  defineClassSurface(
    VisibilityStateEntry,
    VisibilityStateEntry.prototype,
    "VisibilityStateEntry",
    0,
  );
  // HTML / Page Visibility re-declares these four attributes directly on VisibilityStateEntry.
  for (const attr of ["name", "entryType", "startTime", "duration"] as const) {
    const parentGetter = Object.getOwnPropertyDescriptor(performanceEntryPrototype, attr)?.get;
    defineGetter(VisibilityStateEntry.prototype, attr, (receiver) => {
      if (!visibilityStateEntries.has(receiver)) throw new TypeError(ILLEGAL_INVOCATION);
      return parentGetter !== undefined
        ? Reflect.apply(parentGetter, receiver, [])
        : Reflect.get(performanceEntryPrototype, attr, receiver);
    });
  }
  function visibilityStateEntryToJSON(this: object): Record<string, unknown> {
    if (!visibilityStateEntries.has(this)) throw new TypeError(ILLEGAL_INVOCATION);
    return baseEntryJSON(this);
  }
  defineOperation(VisibilityStateEntry.prototype, "toJSON", visibilityStateEntryToJSON, 0);

  // --- Legacy PerformanceTiming / PerformanceNavigation --------------------

  const timingData = new WeakMap<object, TimingRecord>();
  const navigationData = new WeakMap<object, NavigationRecord>();

  function PerformanceTiming(this: object, token?: unknown): void {
    if (token !== TIMING_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  defineClassSurface(PerformanceTiming, PerformanceTiming.prototype, "PerformanceTiming", 0);
  for (const attribute of PERFORMANCE_TIMING_ATTRIBUTES) {
    defineGetter(PerformanceTiming.prototype, attribute, (receiver) => {
      const { backing } = brandCheck(timingData, receiver);
      return backing[attribute] ?? 0;
    });
  }
  function performanceTimingToJSON(this: object): Record<string, number> {
    const { backing } = brandCheck(timingData, this);
    const json: Record<string, number> = {};
    for (const attribute of PERFORMANCE_TIMING_ATTRIBUTES) {
      json[attribute] = backing[attribute] ?? 0;
    }
    return json;
  }
  defineOperation(PerformanceTiming.prototype, "toJSON", performanceTimingToJSON, 0);

  function PerformanceNavigation(this: object, token?: unknown): void {
    if (token !== NAVIGATION_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  }
  defineClassSurface(
    PerformanceNavigation,
    PerformanceNavigation.prototype,
    "PerformanceNavigation",
    0,
  );
  defineConstant(PerformanceNavigation, "TYPE_NAVIGATE", 0);
  defineConstant(PerformanceNavigation, "TYPE_RELOAD", 1);
  defineConstant(PerformanceNavigation, "TYPE_BACK_FORWARD", 2);
  defineConstant(PerformanceNavigation, "TYPE_RESERVED", 255);
  defineConstant(PerformanceNavigation.prototype, "TYPE_NAVIGATE", 0);
  defineConstant(PerformanceNavigation.prototype, "TYPE_RELOAD", 1);
  defineConstant(PerformanceNavigation.prototype, "TYPE_BACK_FORWARD", 2);
  defineConstant(PerformanceNavigation.prototype, "TYPE_RESERVED", 255);
  defineGetter(
    PerformanceNavigation.prototype,
    "type",
    (receiver) => brandCheck(navigationData, receiver).backing.type,
  );
  defineGetter(PerformanceNavigation.prototype, "redirectCount", (receiver) =>
    nonNegative(brandCheck(navigationData, receiver).backing.redirectCount),
  );
  function performanceNavigationToJSON(this: object): {
    type: number;
    redirectCount: number;
  } {
    const { backing } = brandCheck(navigationData, this);
    return { type: backing.type, redirectCount: nonNegative(backing.redirectCount) };
  }
  defineOperation(PerformanceNavigation.prototype, "toJSON", performanceNavigationToJSON, 0);

  // --- Recording and buffered lookup --------------------------------------

  const buffers: VitalsBuffers = {
    paint: [],
    firstInput: [],
    largestContentfulPaint: [],
    layoutShift: [],
    event: [],
    longTask: [],
    element: [],
    visibilityState: [],
  };

  const pushBounded = <T>(buffer: T[], entry: T, cap: number): void => {
    buffer.push(entry);
    if (buffer.length > cap) buffer.splice(0, buffer.length - cap);
  };

  const resolveEventDurationThreshold = (durationThreshold?: number): number => {
    if (durationThreshold === undefined || !Number.isFinite(durationThreshold)) {
      return DEFAULT_EVENT_DURATION_THRESHOLD_MS;
    }
    return Math.max(MIN_EVENT_DURATION_THRESHOLD_MS, durationThreshold);
  };

  const matchesEventDurationThreshold = (
    entry: PerformanceEntryBase,
    durationThreshold?: number,
  ): boolean => entry.duration >= resolveEventDurationThreshold(durationThreshold);

  const bufferFor = (entryType: string): PerformanceEntryBase[] | null => {
    switch (entryType) {
      case "paint":
        return buffers.paint;
      case "first-input":
        return buffers.firstInput;
      case "largest-contentful-paint":
        return buffers.largestContentfulPaint;
      case "layout-shift":
        return buffers.layoutShift;
      case "event":
        return buffers.event;
      case "longtask":
        return buffers.longTask;
      case "element":
        return buffers.element;
      case "visibility-state":
        return buffers.visibilityState;
      default:
        return null;
    }
  };

  const recordPaintTiming = (
    name: PaintTimingName,
    paintTime?: number,
    presentationTime?: number | null,
  ): void => {
    if (!enabled || recordedPaintNames.has(name)) return;
    recordedPaintNames.add(name);
    const paint = nonNegative(paintTime ?? host.now());
    const presentation = presentationTime === undefined ? null : presentationTime;
    const entry = createEntry(
      PerformancePaintTiming.prototype,
      name,
      "paint",
      presentation ?? paint,
      0,
    );
    paintData.set(entry, { paintTime: paint, presentationTime: presentation });
    pushBounded(buffers.paint, entry, VITALS_BUFFER_CAPS["paint"] ?? 2);
    host.appendToTimeline?.(entry);
    host.notifyObservers(entry);
  };

  const recordLargestContentfulPaint = (input: LargestContentfulPaintInput): void => {
    if (!enabled) return;
    const renderTime = nonNegative(input.renderTime);
    const loadTime = nonNegative(input.loadTime);
    const startTime = nonNegative(input.startTime ?? (renderTime > 0 ? renderTime : loadTime));
    const entry = createEntry(
      LargestContentfulPaint.prototype,
      input.name ?? "",
      "largest-contentful-paint",
      startTime,
      nonNegative(input.duration),
    );
    largestContentfulPaintData.set(entry, {
      loadTime,
      renderTime,
      size: toUint32(input.size),
      id: input.id ?? "",
      url: input.url ?? "",
      element: input.element ?? null,
      paintTime: nonNegative(input.paintTime ?? startTime),
      presentationTime: input.presentationTime === undefined ? null : input.presentationTime,
    });
    pushBounded(
      buffers.largestContentfulPaint,
      entry,
      VITALS_BUFFER_CAPS["largest-contentful-paint"] ?? 150,
    );
    host.notifyObservers(entry);
  };

  const createLayoutShiftAttribution = (
    input: LayoutShiftAttributionInput,
  ): LayoutShiftAttributionView => {
    const attribution = instantiate<LayoutShiftAttributionView>(LayoutShiftAttribution.prototype);
    layoutShiftAttributionData.set(attribution, {
      node: input.node ?? null,
      previousRect: createRect(input.previousRect),
      currentRect: createRect(input.currentRect),
    });
    return attribution;
  };

  const recordLayoutShift = (input: LayoutShiftInput): void => {
    if (!enabled) return;
    const sources = Object.freeze((input.sources ?? []).map(createLayoutShiftAttribution));
    const entry = createEntry(
      LayoutShift.prototype,
      input.name ?? "",
      "layout-shift",
      nonNegative(input.startTime ?? host.now()),
      nonNegative(input.duration),
    );
    layoutShiftData.set(entry, {
      value: nonNegative(input.value),
      hadRecentInput: input.hadRecentInput === true,
      lastInputTime: nonNegative(input.lastInputTime),
      sources,
    });
    pushBounded(buffers.layoutShift, entry, VITALS_BUFFER_CAPS["layout-shift"] ?? 150);
    host.notifyObservers(entry);
  };

  const recordEventTiming = (input: PerformanceEventTimingInput): void => {
    if (!enabled) return;
    const name = String(input.name);
    const counts = eventCountsData.get(eventCounts)?.counts;
    if (counts !== undefined) counts.set(name, (counts.get(name) ?? 0) + 1);
    const interactionId = toUint32(input.interactionId);
    if (interactionId > 0) interactionIds.add(interactionId);
    const startTime = nonNegative(input.startTime ?? host.now());
    const duration = nonNegative(input.duration);
    const record: EventTimingRecord = {
      processingStart: nonNegative(input.processingStart ?? startTime),
      processingEnd: nonNegative(input.processingEnd ?? startTime + duration),
      cancelable: input.cancelable === true,
      target: input.target ?? null,
      targetSelector: input.targetSelector ?? "",
      interactionId,
    };
    const entry = createEntry(PerformanceEventTiming.prototype, name, "event", startTime, duration);
    eventTimingData.set(entry, record);
    pushBounded(buffers.event, entry, VITALS_BUFFER_CAPS["event"] ?? 150);
    host.notifyObservers(entry);
    if (!firstInputEmitted && input.isFirstInputEligible !== false) {
      firstInputEmitted = true;
      const firstInput = createEntry(
        PerformanceEventTiming.prototype,
        name,
        "first-input",
        startTime,
        duration,
      );
      eventTimingData.set(firstInput, record);
      pushBounded(buffers.firstInput, firstInput, VITALS_BUFFER_CAPS["first-input"] ?? 1);
      host.notifyObservers(firstInput);
    }
  };

  const createTaskAttribution = (input: TaskAttributionInput): PerformanceEntryBase => {
    const entry = createEntry(TaskAttributionTiming.prototype, "unknown", "taskattribution", 0, 0);
    taskAttributionData.set(entry, {
      containerType: input.containerType ?? "",
      containerSrc: input.containerSrc ?? "",
      containerId: input.containerId ?? "",
      containerName: input.containerName ?? "",
    });
    return entry;
  };

  const recordLongTask = (input: LongTaskInput): void => {
    if (!enabled) return;
    const attribution = Object.freeze((input.attribution ?? []).map(createTaskAttribution));
    const entry = createEntry(
      PerformanceLongTaskTiming.prototype,
      input.name ?? "unknown",
      "longtask",
      nonNegative(input.startTime ?? host.now()),
      nonNegative(input.duration),
    );
    longTaskData.set(entry, { attribution });
    pushBounded(buffers.longTask, entry, VITALS_BUFFER_CAPS["longtask"] ?? 200);
    host.notifyObservers(entry);
  };

  const recordElementTiming = (input: PerformanceElementTimingInput): void => {
    if (!enabled) return;
    const renderTime = nonNegative(input.renderTime);
    const loadTime = nonNegative(input.loadTime);
    const startTime = nonNegative(input.startTime ?? (renderTime > 0 ? renderTime : loadTime));
    const identifier = input.identifier ?? input.name ?? "";
    const entry = createEntry(
      PerformanceElementTiming.prototype,
      identifier,
      "element",
      startTime,
      nonNegative(input.duration),
    );
    elementTimingData.set(entry, {
      renderTime,
      loadTime,
      intersectionRect: createRect(input.intersectionRect),
      identifier,
      naturalWidth: toUint32(input.naturalWidth),
      naturalHeight: toUint32(input.naturalHeight),
      id: input.id ?? "",
      element: input.element ?? null,
      url: input.url ?? "",
      paintTime: nonNegative(input.paintTime ?? startTime),
      presentationTime: input.presentationTime === undefined ? null : input.presentationTime,
    });
    pushBounded(buffers.element, entry, VITALS_BUFFER_CAPS["element"] ?? 150);
    host.notifyObservers(entry);
  };

  const emitVisibilityState = (
    state: VisibilityStateName,
    startTime: number,
    notify: boolean,
  ): void => {
    const entry = createEntry(
      VisibilityStateEntry.prototype,
      state,
      "visibility-state",
      startTime,
      0,
    );
    visibilityStateEntries.add(entry);
    pushBounded(buffers.visibilityState, entry, VITALS_BUFFER_CAPS["visibility-state"] ?? 50);
    if (notify) host.notifyObservers(entry);
  };

  const recordVisibilityState = (state: VisibilityStateName, startTime?: number): void => {
    if (!enabled) return;
    emitVisibilityState(state, nonNegative(startTime ?? host.now()), true);
  };

  const getBufferedEntries = (
    entryType: string,
    durationThreshold?: number,
  ): PerformanceEntryBase[] => {
    const buffer = bufferFor(entryType);
    if (buffer === null) return [];
    if (entryType === "event") {
      return buffer.filter((entry) => matchesEventDurationThreshold(entry, durationThreshold));
    }
    return buffer.slice();
  };

  const createPerformanceTiming = (
    backing: Readonly<Record<string, number>>,
  ): PerformanceTimingView => {
    const timing = instantiate<PerformanceTimingView>(PerformanceTiming.prototype);
    timingData.set(timing, { backing });
    return timing;
  };

  const createPerformanceNavigation = (backing: {
    type: number;
    redirectCount: number;
  }): PerformanceNavigationView => {
    const navigation = instantiate<PerformanceNavigationView>(PerformanceNavigation.prototype);
    navigationData.set(navigation, { backing });
    return navigation;
  };

  if (enabled) {
    // The initial visibility entry predates every observer, so it is buffered without delivery.
    emitVisibilityState("visible", 0, false);
  }

  return {
    interfaces: enabled
      ? {
          PerformancePaintTiming,
          LargestContentfulPaint,
          LayoutShift,
          LayoutShiftAttribution,
          PerformanceEventTiming,
          EventCounts,
          PerformanceLongTaskTiming,
          TaskAttributionTiming,
          PerformanceElementTiming,
          VisibilityStateEntry,
          PerformanceTiming,
          PerformanceNavigation,
        }
      : {},
    eventCounts,
    get interactionCount(): number {
      return interactionIds.size;
    },
    createPerformanceTiming,
    createPerformanceNavigation,
    recordPaintTiming,
    recordLargestContentfulPaint,
    recordLayoutShift,
    recordEventTiming,
    recordLongTask,
    recordElementTiming,
    recordVisibilityState,
    getBufferedEntries,
    matchesEventDurationThreshold,
  };
}
