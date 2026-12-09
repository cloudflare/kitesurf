// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the Performance Timeline and User Timing L3 surface for the page.
// workerd exposes only performance.now()/timeOrigin, so the entries, timeline,
// User Timing methods and PerformanceObserver are built here. Classes are made
// inside the installer so page instanceof checks stay in one realm.

import { ksInternals } from "./internals.ts";

/** Entry types this implementation can produce or observe. */
const SUPPORTED_ENTRY_TYPES: readonly string[] = Object.freeze([
  "longtask",
  "mark",
  "measure",
  "navigation",
  "resource",
]);

// Names reserved by the legacy PerformanceTiming interface: a mark may not use
// them, and measure() reads them as timestamps instead of mark names.
const NAVIGATION_TIMING_MARKS: ReadonlySet<string> = new Set([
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

/** The EventTarget surface `performance` inherits from the page realm. */
export interface PerformanceEventTarget {
  addEventListener(type: string, listener: unknown, options?: unknown): void;
  removeEventListener(type: string, listener: unknown, options?: unknown): void;
  dispatchEvent(event: unknown): boolean;
}

/** Options the page global needs from the rest of the shim. */
export interface PerformanceTimelineHost {
  /** Native high-resolution clock, already bound to its receiver. */
  now: () => number;
  /** Native timeOrigin, or 0 when the host has none. */
  timeOrigin: number;
  /** Queues a task; observer callbacks must never run synchronously. */
  schedule: (callback: () => void) => void;
  /** Page structuredClone, used to copy PerformanceMark/Measure detail. */
  cloneDetail: (value: unknown) => unknown;
  /** Page DOMException constructor. */
  domException: new (message: string, name: string) => Error;
  /** Document URL backing the navigation entry name. */
  navigationUrl: string;
  /** Page EventTarget constructor, so `performance` is a real EventTarget in the page realm. */
  EventTarget: new () => PerformanceEventTarget;
}

/** A resource entry seeded from an engine prefetch or a startup script descriptor. */
export interface ResourceTimingSeed {
  name: string;
  startTime?: number;
  duration?: number;
  initiatorType?: string;
}

/** The frame-scoped subset of Performance that index.ts installs on a child window. */
export interface FramePerformance {
  readonly timeOrigin: number;
  now(): number;
  readonly timing: Readonly<Record<string, number>>;
  /** Records the child document's load event on its own legacy timing object. */
  __ksMarkLoadEvent(): void;
}

// Set by installPerformanceTimeline; a frame performance shares the page realm's class but
// keeps its own time origin, clock and legacy timing object.
let createFramePerformanceImpl: (() => FramePerformance) | null = null;

type DocumentTimingPhase =
  | "domContentLoadedStart"
  | "domContentLoadedEnd"
  | "domComplete"
  | "loadStart"
  | "loadEnd";
let markDocumentTimingImpl: ((phase: DocumentTimingPhase) => void) | null = null;

/** Creates a Performance whose time origin is this frame's creation time. */
export function createFramePerformance(): FramePerformance | null {
  return createFramePerformanceImpl === null ? null : createFramePerformanceImpl();
}

/** Records a main-document lifecycle milestone on `performance.timing`. */
export function markDocumentPerformanceTiming(phase: DocumentTimingPhase): void {
  markDocumentTimingImpl?.(phase);
}

type ObserverDeliveryOptions = { droppedEntriesCount?: number };

type EntryJSON = {
  name: string;
  entryType: string;
  startTime: number;
  duration: number;
  [field: string]: unknown;
};

/**
 * Installs PerformanceEntry/Mark/Measure/NavigationTiming, Performance,
 * PerformanceObserver and PerformanceObserverEntryList on `pageGlobal`.
 */
export function installPerformanceTimeline(
  pageGlobal: object,
  host: PerformanceTimelineHost,
  resourceTimings: readonly ResourceTimingSeed[] = [],
): { recordResourceTiming: (init: ResourceTimingSeed) => void } {
  const { now: hostNow, timeOrigin: hostTimeOrigin, schedule, domException } = host;
  // workerd reports timeOrigin 0 and an epoch-based now(); anchor one page clock at install so
  // now() is elapsed time and timeOrigin is a non-zero epoch timestamp.
  const pageTimeOrigin = hostTimeOrigin > 0 ? hostTimeOrigin : Date.now();
  // rAF callbacks and document timelines read this so they share performance.now()'s base.
  ksInternals.pageTimeOriginMs = pageTimeOrigin;
  const clock = (): number =>
    hostTimeOrigin > 0 ? hostNow() : Math.max(0, hostNow() - pageTimeOrigin);
  const cloneDetail = (value: unknown): unknown =>
    value === undefined ? null : host.cloneDetail(value);

  class PerformanceEntry {
    readonly name: string;
    readonly entryType: string;
    readonly startTime: number;
    readonly duration: number;
    constructor(name: unknown, entryType: string, startTime: number, duration: number) {
      this.name = String(name);
      this.entryType = entryType;
      this.startTime = Number(startTime);
      this.duration = Number(duration);
    }
    toJSON(): EntryJSON {
      return {
        name: this.name,
        entryType: this.entryType,
        startTime: this.startTime,
        duration: this.duration,
      };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceEntry";
    }
  }

  const markDetails = new WeakMap<object, unknown>();
  // performance.mark() must stamp the receiver's clock, but the page-facing constructor takes
  // only two arguments; the token keeps a page-supplied third argument from overriding it.
  const MARK_START_TIME_TOKEN = Symbol("kitesurf-performance-mark-start-time");
  type InternalMarkStartTime = { token: typeof MARK_START_TIME_TOKEN; startTime: number };
  class PerformanceMark extends PerformanceEntry {
    constructor(
      markName: unknown,
      markOptions?: unknown,
      internalStartTime?: InternalMarkStartTime,
    ) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'PerformanceMark': 1 argument required, but only 0 present.",
        );
      }
      const defaultStartTime =
        internalStartTime?.token === MARK_START_TIME_TOKEN ? internalStartTime.startTime : clock();
      const options = readMarkOptions(markOptions, defaultStartTime);
      super(markName, "mark", options.startTime, 0);
      markDetails.set(this, options.detail);
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceMark";
    }
  }

  const measureDetails = new WeakMap<object, unknown>();
  // Only measure() may mint a PerformanceMeasure: the interface has no constructor on the page.
  const MEASURE_TOKEN = Symbol("kitesurf-performance-measure-token");
  class PerformanceMeasure extends PerformanceEntry {
    constructor(
      token: unknown,
      name: unknown,
      startTime: number,
      duration: number,
      detail: unknown,
    ) {
      if (token !== MEASURE_TOKEN) throw new TypeError("Illegal constructor");
      const clonedDetail = cloneDetail(detail);
      super(name, "measure", startTime, duration);
      measureDetails.set(this, clonedDetail);
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceMeasure";
    }
  }

  class PerformanceNavigationTiming extends PerformanceEntry {
    readonly type: string = "navigate";
    readonly redirectCount: number = 0;
    readonly initiatorType: string = "navigation";
    readonly nextHopProtocol: string = "";
    readonly workerStart: number = 0;
    readonly redirectStart: number = 0;
    readonly redirectEnd: number = 0;
    readonly fetchStart: number = 0;
    readonly domainLookupStart: number = 0;
    readonly domainLookupEnd: number = 0;
    readonly connectStart: number = 0;
    readonly connectEnd: number = 0;
    readonly secureConnectionStart: number = 0;
    readonly requestStart: number = 0;
    readonly responseStart: number = 0;
    readonly responseEnd: number = 0;
    readonly transferSize: number = 0;
    readonly encodedBodySize: number = 0;
    readonly decodedBodySize: number = 0;
    readonly unloadEventStart: number = 0;
    readonly unloadEventEnd: number = 0;
    readonly domInteractive: number = 0;
    readonly domContentLoadedEventStart: number = 0;
    readonly domContentLoadedEventEnd: number = 0;
    readonly domComplete: number = 0;
    readonly loadEventStart: number = 0;
    readonly loadEventEnd: number = 0;
    constructor(name: string) {
      super(name, "navigation", 0, 0);
    }
    toJSON(): EntryJSON {
      return {
        name: this.name,
        entryType: this.entryType,
        startTime: this.startTime,
        duration: this.duration,
        type: this.type,
        redirectCount: this.redirectCount,
        initiatorType: this.initiatorType,
        nextHopProtocol: this.nextHopProtocol,
        workerStart: this.workerStart,
        redirectStart: this.redirectStart,
        redirectEnd: this.redirectEnd,
        fetchStart: this.fetchStart,
        domainLookupStart: this.domainLookupStart,
        domainLookupEnd: this.domainLookupEnd,
        connectStart: this.connectStart,
        connectEnd: this.connectEnd,
        secureConnectionStart: this.secureConnectionStart,
        requestStart: this.requestStart,
        responseStart: this.responseStart,
        responseEnd: this.responseEnd,
        transferSize: this.transferSize,
        encodedBodySize: this.encodedBodySize,
        decodedBodySize: this.decodedBodySize,
        unloadEventStart: this.unloadEventStart,
        unloadEventEnd: this.unloadEventEnd,
        domInteractive: this.domInteractive,
        domContentLoadedEventStart: this.domContentLoadedEventStart,
        domContentLoadedEventEnd: this.domContentLoadedEventEnd,
        domComplete: this.domComplete,
        loadEventStart: this.loadEventStart,
        loadEventEnd: this.loadEventEnd,
      };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceNavigationTiming";
    }
  }

  const RESOURCE_TIMING_TOKEN = Symbol("kitesurf-performance-resource-timing-token");
  class PerformanceResourceTiming extends PerformanceEntry {
    readonly initiatorType: string;
    readonly nextHopProtocol: string = "";
    readonly workerStart: number = 0;
    readonly redirectStart: number = 0;
    readonly redirectEnd: number = 0;
    readonly fetchStart: number;
    readonly domainLookupStart: number;
    readonly domainLookupEnd: number;
    readonly connectStart: number;
    readonly connectEnd: number;
    readonly secureConnectionStart: number;
    readonly requestStart: number;
    readonly responseStart: number;
    readonly responseEnd: number;
    readonly transferSize: number = 0;
    readonly encodedBodySize: number = 0;
    readonly decodedBodySize: number = 0;
    readonly responseStatus: number = 0;
    readonly renderBlockingStatus: string = "non-blocking";
    readonly deliveryType: string = "";
    constructor(
      token: unknown,
      name: string,
      startTime: number,
      duration: number,
      initiatorType: string,
    ) {
      if (token !== RESOURCE_TIMING_TOKEN) throw new TypeError("Illegal constructor");
      super(name, "resource", startTime, duration);
      this.initiatorType = initiatorType;
      this.fetchStart = startTime;
      this.domainLookupStart = startTime;
      this.domainLookupEnd = startTime;
      this.connectStart = startTime;
      this.connectEnd = startTime;
      this.secureConnectionStart = startTime;
      this.requestStart = startTime;
      this.responseStart = startTime;
      this.responseEnd = startTime + duration;
    }
    toJSON(): EntryJSON {
      return {
        name: this.name,
        entryType: this.entryType,
        startTime: this.startTime,
        duration: this.duration,
        initiatorType: this.initiatorType,
        nextHopProtocol: this.nextHopProtocol,
        workerStart: this.workerStart,
        redirectStart: this.redirectStart,
        redirectEnd: this.redirectEnd,
        fetchStart: this.fetchStart,
        domainLookupStart: this.domainLookupStart,
        domainLookupEnd: this.domainLookupEnd,
        connectStart: this.connectStart,
        connectEnd: this.connectEnd,
        secureConnectionStart: this.secureConnectionStart,
        requestStart: this.requestStart,
        responseStart: this.responseStart,
        responseEnd: this.responseEnd,
        transferSize: this.transferSize,
        encodedBodySize: this.encodedBodySize,
        decodedBodySize: this.decodedBodySize,
        responseStatus: this.responseStatus,
        renderBlockingStatus: this.renderBlockingStatus,
      };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceResourceTiming";
    }
  }

  // Resource Timing Level 2 §4.5 recommends at least 250 entries by default.
  const DEFAULT_RESOURCE_TIMING_BUFFER_SIZE = 250;

  // Each Performance instance owns a timeline: the main document and every child frame keep
  // separate entries. Marks and measures append here; observers read the main document's
  // timeline for buffered delivery.
  type PerformanceTimeline = {
    entries: PerformanceEntry[];
    /** Sorted view kept in sync while appends stay in time order; null when it must rebuild. */
    sorted: PerformanceEntry[] | null;
    /** startTime of the last entry in `sorted`, or -Infinity while `sorted` is null. */
    sortedMaxStartTime: number;
    resourceCount: number;
    resourceBufferMaxSize: number;
    resourceBufferFullDispatching: boolean;
  };

  const createTimeline = (): PerformanceTimeline => ({
    entries: [],
    sorted: [],
    sortedMaxStartTime: -Infinity,
    resourceCount: 0,
    resourceBufferMaxSize: DEFAULT_RESOURCE_TIMING_BUFFER_SIZE,
    resourceBufferFullDispatching: false,
  });

  const byStartTime = (a: PerformanceEntry, b: PerformanceEntry): number =>
    a.startTime - b.startTime;

  const appendEntry = (timeline: PerformanceTimeline, entry: PerformanceEntry): void => {
    timeline.entries.push(entry);
    const sorted = timeline.sorted;
    // Appending at or after the newest start time keeps the cached view sorted. Anything else
    // (an explicit past startTime, a measure that ends before it starts) forces a rebuild.
    if (sorted !== null && entry.startTime >= timeline.sortedMaxStartTime) {
      sorted.push(entry);
      timeline.sortedMaxStartTime = entry.startTime;
      return;
    }
    timeline.sorted = null;
    timeline.sortedMaxStartTime = -Infinity;
  };

  // Dispatches resourcetimingbufferfull synchronously when an entry overflows the buffer (instead
  // of queueing a secondary-buffer task), so handlers that clear or resize take effect immediately.
  const appendResourceEntry = (
    timeline: PerformanceTimeline,
    entry: PerformanceResourceTiming,
    target: EventTarget | null,
  ): void => {
    if (timeline.resourceCount >= timeline.resourceBufferMaxSize) {
      if (!timeline.resourceBufferFullDispatching && target) {
        timeline.resourceBufferFullDispatching = true;
        try {
          const rawEvent = Reflect.get(pageGlobal, "Event");
          const EventCtor =
            typeof rawEvent === "function" ? (rawEvent as new (type: string) => Event) : Event;
          target.dispatchEvent(new EventCtor("resourcetimingbufferfull"));
        } catch {
        } finally {
          timeline.resourceBufferFullDispatching = false;
        }
      }
      // Drop entries past the limit unless the buffer-full handler cleared or grew the buffer.
      if (timeline.resourceCount >= timeline.resourceBufferMaxSize) return;
    }
    appendEntry(timeline, entry);
    timeline.resourceCount++;
  };

  /** The cached sorted view. Callers must not mutate it; getEntries() copies before returning. */
  const sortedEntries = (timeline: PerformanceTimeline): PerformanceEntry[] => {
    let sorted = timeline.sorted;
    if (sorted === null) {
      sorted = timeline.entries.slice().sort(byStartTime);
      timeline.sorted = sorted;
      timeline.sortedMaxStartTime =
        sorted.length > 0 ? sorted[sorted.length - 1].startTime : -Infinity;
    }
    return sorted;
  };

  const pageTimeline = createTimeline();

  // navigationStart and the pre-parse network milestones are non-zero once the
  // document begins executing; redirect/unload stay 0 when unused, and DOM/load
  // milestones stay 0 until their lifecycle events fire.
  const navigationStart = Math.floor(pageTimeOrigin);
  const timing: Record<string, number> = {
    connectStart: navigationStart,
    connectEnd: navigationStart,
    domComplete: 0,
    domContentLoadedEventEnd: 0,
    domContentLoadedEventStart: 0,
    domInteractive: 0,
    domLoading: navigationStart,
    domainLookupEnd: navigationStart,
    domainLookupStart: navigationStart,
    fetchStart: navigationStart,
    loadEventEnd: 0,
    loadEventStart: 0,
    navigationStart,
    redirectEnd: 0,
    redirectStart: 0,
    requestStart: navigationStart,
    responseEnd: navigationStart,
    responseStart: navigationStart,
    secureConnectionStart: 0,
    unloadEventEnd: 0,
    unloadEventStart: 0,
  };
  const navigation = { type: 0, redirectCount: 0 };
  // The legacy timing/navigation objects are still serialized by performance.toJSON().
  Object.defineProperty(timing, "toJSON", {
    value: (): Record<string, number> => ({ ...timing }),
    writable: true,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(navigation, "toJSON", {
    value: (): { type: number; redirectCount: number } => ({
      type: navigation.type,
      redirectCount: navigation.redirectCount,
    }),
    writable: true,
    enumerable: false,
    configurable: true,
  });

  const findMark = (timeline: PerformanceTimeline, markName: string): PerformanceEntry | null => {
    const timelineEntries = timeline.entries;
    for (let index = timelineEntries.length - 1; index >= 0; index--) {
      const entry = timelineEntries[index];
      if (entry.entryType === "mark" && entry.name === markName) return entry;
    }
    return null;
  };

  // Resolves a positional mark argument (or a PerformanceMeasureOptions
  // `start`/`end` string) to a timeline timestamp.
  const resolveMarkName = (
    markName: string,
    timeline: PerformanceTimeline,
    receiverTiming: Readonly<Record<string, number>>,
  ): number => {
    const mark = findMark(timeline, markName);
    if (mark) return mark.startTime;
    if (NAVIGATION_TIMING_MARKS.has(markName)) {
      const value = receiverTiming[markName];
      if (value === 0) {
        throw new domException(
          "Failed to execute 'measure' on 'Performance': The mark '" +
            markName +
            "' has a zero timestamp.",
          "InvalidAccessError",
        );
      }
      return value - receiverTiming.navigationStart;
    }
    throw new domException(
      "Failed to execute 'measure' on 'Performance': The mark '" + markName + "' does not exist.",
      "SyntaxError",
    );
  };

  const resolveOptionTimestamp = (
    value: unknown,
    member: "start" | "end",
    timeline: PerformanceTimeline,
    receiverTiming: Readonly<Record<string, number>>,
  ): number => {
    if (typeof value === "string") return resolveMarkName(value, timeline, receiverTiming);
    const timestamp = Number(value);
    if (!Number.isFinite(timestamp) || timestamp < 0) {
      throw new TypeError(
        "Failed to execute 'measure' on 'Performance': The '" +
          member +
          "' option must be a finite, non-negative number or an existing mark name.",
      );
    }
    return timestamp;
  };

  function readMarkOptions(
    markOptions: unknown,
    defaultStartTime: number,
  ): { startTime: number; detail: unknown } {
    if (markOptions === undefined || markOptions === null) {
      return { startTime: defaultStartTime, detail: null };
    }
    if (typeof markOptions !== "object" && typeof markOptions !== "function") {
      throw new TypeError(
        "Failed to construct 'PerformanceMark': The provided value is not of type 'PerformanceMarkOptions'.",
      );
    }
    const options = markOptions as Record<string, unknown>;
    const rawStartTime = options.startTime;
    let startTime = defaultStartTime;
    if (rawStartTime !== undefined) {
      startTime = Number(rawStartTime);
      if (!Number.isFinite(startTime) || startTime < 0) {
        throw new TypeError(
          "Failed to construct 'PerformanceMark': 'startTime' must be a finite, non-negative number.",
        );
      }
    }
    return { startTime, detail: cloneDetail(options.detail) };
  }

  const clearEntries = (timeline: PerformanceTimeline, entryType: string, name: unknown): void => {
    const wanted = name === undefined ? undefined : String(name);
    let removed = false;
    for (let index = timeline.entries.length - 1; index >= 0; index--) {
      const entry = timeline.entries[index];
      if (entry.entryType !== entryType) continue;
      if (wanted !== undefined && entry.name !== wanted) continue;
      timeline.entries.splice(index, 1);
      removed = true;
    }
    if (!removed) return;
    // The cached sorted view still holds the removed entries.
    timeline.sorted = null;
    timeline.sortedMaxStartTime = -Infinity;
  };

  // --- PerformanceObserver --------------------------------------------------

  const activeObservers = new Set<PerformanceObserver>();

  class PerformanceObserverEntryList {
    readonly _entries: PerformanceEntry[];
    constructor(entriesForList: PerformanceEntry[]) {
      this._entries = entriesForList;
    }
    getEntries(): PerformanceEntry[] {
      return this._entries.slice();
    }
    getEntriesByType(entryType: unknown): PerformanceEntry[] {
      const wanted = String(entryType);
      return this._entries.filter((entry) => entry.entryType === wanted);
    }
    getEntriesByName(name: unknown, entryType?: unknown): PerformanceEntry[] {
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return this._entries.filter(
        (entry) =>
          entry.name === wantedName && (wantedType === undefined || entry.entryType === wantedType),
      );
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceObserverEntryList";
    }
  }

  type ObserverCallback = (
    list: PerformanceObserverEntryList,
    observer: PerformanceObserver,
    options: ObserverDeliveryOptions,
  ) => void;

  class PerformanceObserver {
    _callback: ObserverCallback;
    _entryTypes: Set<string> = new Set();
    _mode: "entryTypes" | "type" | null = null;
    _pending: PerformanceEntry[] = [];
    _scheduled = false;
    _generation = 0;
    _delivered = false;

    constructor(callback: unknown) {
      if (typeof callback !== "function") {
        throw new TypeError(
          "Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.",
        );
      }
      this._callback = callback as ObserverCallback;
    }

    observe(init?: unknown): void {
      if (typeof init !== "object" || init === null) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': The provided value is not of type 'PerformanceObserverInit'.",
        );
      }
      const options = init as Record<string, unknown>;
      const type = options.type;
      const entryTypes = options.entryTypes;
      const wantsType = type !== undefined;
      const wantsEntryTypes = entryTypes !== undefined;
      if (wantsType === wantsEntryTypes) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': Exactly one of 'type' and 'entryTypes' must be provided.",
        );
      }
      // The buffered flag only applies to the type form. With entryTypes the member is
      // ignored rather than rejected: observe() succeeds and no past entries are delivered
      // (performance-timeline/buffered-flag-with-entryTypes-observer.tentative.any.js).
      if (wantsType) {
        if (this._mode === "entryTypes") {
          throw new domException(
            "Failed to execute 'observe' on 'PerformanceObserver': Cannot switch from 'entryTypes' to 'type'.",
            "InvalidModificationError",
          );
        }
        this._mode = "type";
        const entryType = String(type);
        if (!SUPPORTED_ENTRY_TYPES.includes(entryType)) return;
        this._entryTypes.add(entryType);
        activeObservers.add(this);
        if (options.buffered === true) this._enqueueBuffered(entryType);
        return;
      }
      if (this._mode === "type") {
        throw new domException(
          "Failed to execute 'observe' on 'PerformanceObserver': Cannot switch from 'type' to 'entryTypes'.",
          "InvalidModificationError",
        );
      }
      if (
        typeof entryTypes !== "object" ||
        entryTypes === null ||
        typeof Reflect.get(entryTypes, Symbol.iterator) !== "function"
      ) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': The provided value cannot be converted to a sequence.",
        );
      }
      this._mode = "entryTypes";
      const nextTypes = new Set<string>();
      for (const value of entryTypes as Iterable<unknown>) {
        const entryType = String(value);
        if (SUPPORTED_ENTRY_TYPES.includes(entryType)) nextTypes.add(entryType);
      }
      this._entryTypes = nextTypes;
      if (nextTypes.size > 0) activeObservers.add(this);
    }

    takeRecords(): PerformanceEntry[] {
      const snapshot = this._pending.slice().sort(byStartTime);
      this._pending.length = 0;
      return snapshot;
    }

    disconnect(): void {
      this._pending.length = 0;
      this._entryTypes = new Set();
      this._mode = null;
      this._scheduled = false;
      this._generation++;
      activeObservers.delete(this);
    }

    _enqueueBuffered(entryType: string): void {
      for (const entry of pageTimeline.entries) {
        if (entry.entryType === entryType) this._pending.push(entry);
      }
      this._schedule();
    }

    _schedule(): void {
      if (this._scheduled) return;
      this._scheduled = true;
      const generation = this._generation;
      schedule(() => {
        if (generation !== this._generation) return;
        this._scheduled = false;
        this._flush();
      });
    }

    _flush(): void {
      if (this._pending.length === 0) return;
      const snapshot = this._pending.slice().sort(byStartTime);
      this._pending.length = 0;
      const deliveryOptions: ObserverDeliveryOptions = this._delivered
        ? {}
        : { droppedEntriesCount: 0 };
      this._delivered = true;
      try {
        this._callback(new PerformanceObserverEntryList(snapshot), this, deliveryOptions);
      } catch (error) {
        // A throwing observer must not become an uncaught timer error: report it to the page
        // the way a browser does, so window.onerror and error listeners still see it.
        ksInternals.reportException?.(error);
      }
    }
  }

  Object.defineProperty(PerformanceObserver, "supportedEntryTypes", {
    get(): readonly string[] {
      return SUPPORTED_ENTRY_TYPES;
    },
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(PerformanceObserver, "length", { value: 1, configurable: true });
  Object.defineProperty(PerformanceObserver.prototype, Symbol.toStringTag, {
    value: "PerformanceObserver",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  const notifyObservers = (entry: PerformanceEntry): void => {
    for (const observer of activeObservers) {
      if (!observer._entryTypes.has(entry.entryType)) continue;
      observer._pending.push(entry);
      observer._schedule();
    }
  };

  // --- Performance ----------------------------------------------------------

  // Performance is an EventTarget in the page realm, so instanceof and listener registration
  // behave like a browser's; the token keeps page code from constructing one.
  const PERFORMANCE_TOKEN = Symbol("kitesurf-performance-token");
  type PerformanceClock = {
    timeOrigin: number;
    now: () => number;
    timing: Record<string, number>;
    timeline: PerformanceTimeline;
  };
  const performanceClocks = new WeakMap<object, PerformanceClock>();
  // WebIDL brand check: every operation and attribute throws on a foreign receiver.
  const performanceState = (receiver: unknown): PerformanceClock => {
    const state = performanceClocks.get(receiver as object);
    if (state === undefined) throw new TypeError("Illegal invocation");
    return state;
  };

  class Performance extends host.EventTarget {
    constructor(token?: unknown, frameClock?: PerformanceClock) {
      super();
      if (token !== PERFORMANCE_TOKEN) throw new TypeError("Illegal constructor");
      performanceClocks.set(
        this,
        frameClock ?? { timeOrigin: pageTimeOrigin, now: clock, timing, timeline: pageTimeline },
      );
    }
    get timeOrigin(): number {
      return performanceState(this).timeOrigin;
    }
    now(): number {
      return performanceState(this).now();
    }
    // Default parameters (not `?`) keep `.length` at the WebIDL arity: `mark.length` is 1.
    mark(name: unknown, options: unknown = undefined): PerformanceMark {
      const state = performanceState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'mark' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      const markName = String(name);
      if (NAVIGATION_TIMING_MARKS.has(markName)) {
        throw new domException(
          "Failed to execute 'mark' on 'Performance': '" +
            markName +
            "' is part of the PerformanceTiming interface, and cannot be used as a mark name.",
          "SyntaxError",
        );
      }
      const entry = new PerformanceMark(markName, options, {
        token: MARK_START_TIME_TOKEN,
        startTime: state.now(),
      });
      appendEntry(state.timeline, entry);
      notifyObservers(entry);
      return entry;
    }
    measure(
      name: unknown,
      startOrOptions: unknown = undefined,
      endMark: unknown = undefined,
    ): PerformanceMeasure {
      const state = performanceState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'measure' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      const measureName = String(name);
      let startTime = 0;
      let endTime = state.now();
      let detail: unknown;
      if (typeof startOrOptions === "object" && startOrOptions !== null) {
        const options = startOrOptions as Record<string, unknown>;
        const hasStart = options.start !== undefined;
        const hasEnd = options.end !== undefined;
        const hasDuration = options.duration !== undefined;
        const hasDetail = options.detail !== undefined;
        // Any provided member makes the dictionary the timestamp source, so a positional end
        // mark can no longer be combined with it.
        if (endMark !== undefined && (hasStart || hasEnd || hasDuration || hasDetail)) {
          throw new TypeError(
            "Failed to execute 'measure' on 'Performance': The endMark argument must be omitted when a PerformanceMeasureOptions dictionary is provided.",
          );
        }
        if (!hasStart && !hasEnd && (hasDuration || hasDetail)) {
          throw new TypeError(
            "Failed to execute 'measure' on 'Performance': 'duration' and 'detail' require 'start' or 'end'.",
          );
        }
        if (hasStart && hasEnd && hasDuration) {
          throw new TypeError(
            "Failed to execute 'measure' on 'Performance': 'start', 'end' and 'duration' cannot all be specified.",
          );
        }
        if (hasStart) {
          startTime = resolveOptionTimestamp(options.start, "start", state.timeline, state.timing);
        }
        if (hasEnd) {
          endTime = resolveOptionTimestamp(options.end, "end", state.timeline, state.timing);
        }
        if (hasDuration) {
          const duration = Number(options.duration);
          if (!Number.isFinite(duration)) {
            throw new TypeError(
              "Failed to execute 'measure' on 'Performance': The 'duration' option must be a finite number.",
            );
          }
          if (hasEnd && !hasStart) startTime = endTime - duration;
          else endTime = startTime + duration;
        }
        // An options object with no recognized member still honors a positional end mark.
        if (!hasStart && !hasEnd && endMark !== undefined && endMark !== null) {
          endTime = resolveMarkName(String(endMark), state.timeline, state.timing);
        }
        detail = options.detail;
      } else {
        if (startOrOptions !== undefined && startOrOptions !== null) {
          startTime = resolveMarkName(String(startOrOptions), state.timeline, state.timing);
        }
        if (endMark !== undefined && endMark !== null) {
          endTime = resolveMarkName(String(endMark), state.timeline, state.timing);
        }
      }
      // Negative durations are legal: a start mark may follow its end mark.
      const entry = new PerformanceMeasure(
        MEASURE_TOKEN,
        measureName,
        startTime,
        endTime - startTime,
        detail,
      );
      appendEntry(state.timeline, entry);
      notifyObservers(entry);
      return entry;
    }
    getEntries(): PerformanceEntry[] {
      return sortedEntries(performanceState(this).timeline).slice();
    }
    getEntriesByType(entryType?: unknown): PerformanceEntry[] {
      const wanted = String(entryType);
      return sortedEntries(performanceState(this).timeline).filter(
        (entry) => entry.entryType === wanted,
      );
    }
    getEntriesByName(name: unknown, entryType?: unknown): PerformanceEntry[] {
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return sortedEntries(performanceState(this).timeline).filter(
        (entry) =>
          entry.name === wantedName && (wantedType === undefined || entry.entryType === wantedType),
      );
    }
    clearMarks(name: unknown = undefined): void {
      clearEntries(performanceState(this).timeline, "mark", name);
    }
    clearMeasures(name: unknown = undefined): void {
      clearEntries(performanceState(this).timeline, "measure", name);
    }
    clearResourceTimings(): void {
      const timeline = performanceState(this).timeline;
      clearEntries(timeline, "resource", undefined);
      timeline.resourceCount = 0;
    }
    setResourceTimingBufferSize(maxSize: unknown): void {
      const timeline = performanceState(this).timeline;
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'setResourceTimingBufferSize' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      timeline.resourceBufferMaxSize = Number(maxSize) >>> 0;
    }
    get timing(): Readonly<Record<string, number>> {
      return performanceState(this).timing;
    }
    get navigation(): { type: number; redirectCount: number } {
      return navigation;
    }
    toJSON(): {
      timeOrigin: number;
      timing: Readonly<Record<string, number>>;
      navigation: { type: number; redirectCount: number };
    } {
      const state = performanceState(this);
      return { timeOrigin: state.timeOrigin, timing: state.timing, navigation };
    }
    get [Symbol.toStringTag](): string {
      return "Performance";
    }
  }

  const defineDetailAccessor = (prototype: object, details: WeakMap<object, unknown>): void => {
    Object.defineProperty(prototype, "detail", {
      get(this: object): unknown {
        if (!details.has(this)) throw new TypeError("Illegal invocation");
        return details.get(this) ?? null;
      },
      enumerable: true,
      configurable: true,
    });
  };
  defineDetailAccessor(PerformanceMark.prototype, markDetails);
  defineDetailAccessor(PerformanceMeasure.prototype, measureDetails);
  Object.defineProperty(PerformanceMark, "length", { value: 1, configurable: true });
  // PerformanceMeasure has no page-visible constructor, so its length is 0 as in a browser.
  Object.defineProperty(PerformanceMeasure, "length", { value: 0, configurable: true });

  // WebIDL exposes interface operations and attributes as enumerable properties.
  for (const name of [
    "now",
    "toJSON",
    "mark",
    "clearMarks",
    "measure",
    "clearMeasures",
    "clearResourceTimings",
    "setResourceTimingBufferSize",
  ]) {
    const descriptor = Object.getOwnPropertyDescriptor(Performance.prototype, name);
    if (descriptor?.configurable) {
      Object.defineProperty(Performance.prototype, name, { ...descriptor, enumerable: true });
    }
  }
  const bufferFullHandlers = new WeakMap<
    object,
    { fn: unknown; wrapper: (event: Event) => void }
  >();
  Object.defineProperty(Performance.prototype, "onresourcetimingbufferfull", {
    configurable: true,
    enumerable: true,
    get(this: Performance): unknown {
      performanceState(this);
      return bufferFullHandlers.get(this)?.fn ?? null;
    },
    set(this: Performance, value: unknown): void {
      performanceState(this);
      const existing = bufferFullHandlers.get(this);
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        if (existing) {
          bufferFullHandlers.delete(this);
          this.removeEventListener("resourcetimingbufferfull", existing.wrapper);
        }
        return;
      }
      if (existing) {
        existing.fn = value;
        return;
      }
      const wrapper = (event: Event): void => {
        const fn = bufferFullHandlers.get(this)?.fn;
        if (typeof fn === "function") fn.call(this, event);
      };
      bufferFullHandlers.set(this, { fn: value, wrapper });
      this.addEventListener("resourcetimingbufferfull", wrapper);
    },
  });
  const timeOriginDescriptor = Object.getOwnPropertyDescriptor(Performance.prototype, "timeOrigin");
  if (timeOriginDescriptor?.configurable) {
    Object.defineProperty(Performance.prototype, "timeOrigin", {
      ...timeOriginDescriptor,
      enumerable: true,
    });
  }
  // Performance has no constructor on the page, so the interface object's length is 0.
  Object.defineProperty(Performance, "length", { value: 0, configurable: true });
  Object.defineProperty(PerformanceResourceTiming, "length", { value: 0, configurable: true });

  // A frame's performance keeps its own time origin, legacy timing and timeline, but shares the
  // page realm's Performance class so instanceof and listener registration keep working.
  class FrameScopedPerformance extends Performance {
    #frameTiming: Record<string, number>;
    constructor(frameClock: PerformanceClock) {
      super(PERFORMANCE_TOKEN, frameClock);
      this.#frameTiming = frameClock.timing;
    }
    __ksMarkLoadEvent(): void {
      const markedAt = Date.now();
      this.#frameTiming.loadEventStart = markedAt;
      this.#frameTiming.loadEventEnd = markedAt;
    }
  }

  markDocumentTimingImpl = (phase: DocumentTimingPhase): void => {
    const now = Math.max(navigationStart, Math.floor(Date.now()));
    if (phase === "domContentLoadedStart") {
      timing.domInteractive = now;
      timing.domContentLoadedEventStart = now;
    } else if (phase === "domContentLoadedEnd") {
      timing.domContentLoadedEventEnd = now;
    } else if (phase === "domComplete") {
      timing.domComplete = now;
    } else if (phase === "loadStart") {
      timing.loadEventStart = Math.max(navigationStart + 1, now);
    } else if (phase === "loadEnd") {
      timing.loadEventEnd = Math.max(timing.loadEventStart || navigationStart + 1, now);
    }
  };

  createFramePerformanceImpl = () => {
    const frameTimeOrigin = Date.now();
    // Date.now() is millisecond-granular and a same-origin frame's load event is dispatched
    // synchronously after install, so now() must come from the high-resolution clock to stay
    // strictly positive (hr-time/test_cross_frame_start.html).
    const frameClockStart = hostNow();
    const frameTiming: Record<string, number> = {
      ...timing,
      navigationStart: frameTimeOrigin,
      loadEventStart: 0,
      loadEventEnd: 0,
    };
    // The frame gets its own entries so its marks and measures never reach the parent timeline.
    const frameTimeline = createTimeline();
    try {
      appendEntry(frameTimeline, new PerformanceNavigationTiming(host.navigationUrl));
    } catch {}
    return new FrameScopedPerformance({
      timeOrigin: frameTimeOrigin,
      now: () => Math.max(0, hostNow() - frameClockStart),
      timing: frameTiming,
      timeline: frameTimeline,
    });
  };

  try {
    appendEntry(pageTimeline, new PerformanceNavigationTiming(host.navigationUrl));
  } catch {}
  for (const resourceTiming of resourceTimings) {
    const startTime =
      typeof resourceTiming.startTime === "number" && Number.isFinite(resourceTiming.startTime)
        ? resourceTiming.startTime
        : 0;
    const duration =
      typeof resourceTiming.duration === "number" && Number.isFinite(resourceTiming.duration)
        ? resourceTiming.duration
        : 0;
    try {
      appendResourceEntry(
        pageTimeline,
        new PerformanceResourceTiming(
          RESOURCE_TIMING_TOKEN,
          resourceTiming.name,
          startTime,
          duration,
          resourceTiming.initiatorType || "script",
        ),
        null,
      );
    } catch {}
  }

  const performance = new Performance(PERFORMANCE_TOKEN);

  const publish = (name: string, value: unknown): void => {
    if (Reflect.set(pageGlobal, name, value)) return;
    try {
      Object.defineProperty(pageGlobal, name, {
        value,
        writable: true,
        configurable: true,
        enumerable: false,
      });
    } catch {}
  };

  class TaskAttributionTiming extends PerformanceEntry {
    readonly containerType: string = "unknown";
    readonly containerSrc: string = "";
    readonly containerId: string = "";
    readonly containerName: string = "";
    constructor() {
      super("unknown", "taskattribution", 0, 0);
    }
    get [Symbol.toStringTag](): string {
      return "TaskAttributionTiming";
    }
  }
  class PerformanceLongTaskTiming extends PerformanceEntry {
    readonly attribution: TaskAttributionTiming[] = [];
    constructor(name: string, startTime: number, duration: number) {
      super(name, "longtask", startTime, duration);
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceLongTaskTiming";
    }
  }

  publish("PerformanceEntry", PerformanceEntry);
  publish("PerformanceMark", PerformanceMark);
  publish("PerformanceMeasure", PerformanceMeasure);
  publish("PerformanceNavigationTiming", PerformanceNavigationTiming);
  publish("PerformanceResourceTiming", PerformanceResourceTiming);
  publish("PerformanceLongTaskTiming", PerformanceLongTaskTiming);
  publish("TaskAttributionTiming", TaskAttributionTiming);
  publish("PerformanceObserver", PerformanceObserver);
  publish("PerformanceObserverEntryList", PerformanceObserverEntryList);
  publish("Performance", Performance);
  publish("performance", performance);
  return {
    recordResourceTiming(init: ResourceTimingSeed) {
      const startTime =
        typeof init.startTime === "number" && Number.isFinite(init.startTime) ? init.startTime : 0;
      const duration =
        typeof init.duration === "number" && Number.isFinite(init.duration) ? init.duration : 0;
      try {
        const entry = new PerformanceResourceTiming(
          RESOURCE_TIMING_TOKEN,
          init.name,
          startTime,
          duration,
          init.initiatorType || "fetch",
        );
        appendResourceEntry(pageTimeline, entry, performance);
        notifyObservers(entry);
      } catch {}
    },
  };
}
