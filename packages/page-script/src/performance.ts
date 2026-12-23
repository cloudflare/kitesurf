// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the Performance Timeline and User Timing L3 surface for pages and
// dedicated workers. workerd exposes only performance.now()/timeOrigin, so the
// entries, timeline, User Timing methods and PerformanceObserver are built here.
// Classes are made inside the installer so instanceof checks stay in one realm.

/** Entry types this implementation can produce or observe in Window contexts. */
const WINDOW_SUPPORTED_ENTRY_TYPES: readonly string[] = Object.freeze([
  "mark",
  "measure",
  "navigation",
  "resource",
]);

/** Entry types this implementation can produce or observe in Worker contexts. */
const WORKER_SUPPORTED_ENTRY_TYPES: readonly string[] = Object.freeze([
  "mark",
  "measure",
  "resource",
]);

/** Default Resource Timing buffer limit per Resource Timing Level 2. */
const DEFAULT_RESOURCE_TIMING_BUFFER_SIZE = 250;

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

/** The EventTarget surface `performance` inherits from the host realm. */
export interface PerformanceEventTarget {
  addEventListener(type: string, listener: never, options?: never): void;
  removeEventListener(type: string, listener: never, options?: never): void;
  dispatchEvent(event: never): boolean;
}

/** Options the installer needs from the host environment (page or worker). */
export interface PerformanceTimelineHost {
  /** Native high-resolution clock, already bound to its receiver. */
  now: () => number;
  /** Native timeOrigin, or 0 when the host has none. */
  timeOrigin: number;
  /** Queues a task; observer callbacks must never run synchronously. */
  schedule: (callback: () => void) => void;
  /** Realm structuredClone, used to copy PerformanceMark/Measure detail. */
  cloneDetail: (value: unknown) => unknown;
  /** Realm DOMException constructor. */
  domException: new (message: string, name: string) => Error;
  /** Document URL backing the navigation entry name (unused in workers). */
  navigationUrl: string;
  /** Realm EventTarget constructor, so `performance` is a real EventTarget. */
  EventTarget: new () => PerformanceEventTarget;
  /** Optional Window object so `[Replaceable] performance` is installed on it as an accessor. */
  windowTarget?: object;
  /** Optional prototype target (e.g. WorkerGlobalScope.prototype) for `performance`. */
  performanceTarget?: object;
  /** True in worker scopes, where Window-only navigation timing APIs are absent. */
  isWorker?: boolean;
  /** Optional hook notified once the anchored timeOrigin epoch is chosen. */
  onTimeOrigin?: (timeOriginMs: number) => void;
  /** Optional hook to surface uncaught observer callback errors to the host. */
  reportException?: (error: unknown) => void;
}

/** A resource entry seeded from an engine prefetch or recorded at runtime. */
export interface ResourceTimingSeed {
  name: string;
  startTime?: number;
  duration?: number;
  initiatorType?: string;
  responseStatus?: number;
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
let recordResourceTimingImpl: ((seed: ResourceTimingSeed) => void) | null = null;
let performanceNowImpl: (() => number) | null = null;

/** Creates a Performance whose time origin is this frame's creation time. */
export function createFramePerformance(): FramePerformance | null {
  return createFramePerformanceImpl === null ? null : createFramePerformanceImpl();
}

/** Records a main-document lifecycle milestone on `performance.timing`. */
export function markDocumentPerformanceTiming(phase: DocumentTimingPhase): void {
  markDocumentTimingImpl?.(phase);
}

/** Returns the active realm's `performance.now()` value, or 0 before installation. */
export function getPerformanceNow(): number {
  return performanceNowImpl === null ? 0 : performanceNowImpl();
}

/** Records a `PerformanceResourceTiming` entry on the active timeline. */
export function recordResourceTiming(seed: ResourceTimingSeed): void {
  recordResourceTimingImpl?.(seed);
}

type ObserverDeliveryOptions = { droppedEntriesCount?: number };

type EntryJSON = {
  id: number;
  name: string;
  entryType: string;
  startTime: number;
  duration: number;
  navigationId: number;
  [field: string]: unknown;
};

type EntryRecord = {
  id: number;
  name: string;
  entryType: string;
  startTime: number;
  duration: number;
  navigationId: number;
};

const makeEnumerable = (target: object, names: readonly string[]): void => {
  for (const name of names) {
    const descriptor = Object.getOwnPropertyDescriptor(target, name);
    if (descriptor?.configurable) {
      Object.defineProperty(target, name, { ...descriptor, enumerable: true });
    }
  }
};

const defineToStringTag = (prototype: object, tag: string): void => {
  Object.defineProperty(prototype, Symbol.toStringTag, {
    value: tag,
    writable: false,
    enumerable: false,
    configurable: true,
  });
};

const isRecord = (value: unknown): value is Record<string, unknown> =>
  (typeof value === "object" && value !== null) || typeof value === "function";

/**
 * Installs PerformanceEntry/Mark/Measure/NavigationTiming, Performance,
 * PerformanceObserver and PerformanceObserverEntryList on `pageGlobal`.
 */
export function installPerformanceTimeline(
  pageGlobal: object,
  host: PerformanceTimelineHost,
  resourceTimings: readonly ResourceTimingSeed[] = [],
): void {
  const { now: hostNow, timeOrigin: hostTimeOrigin, schedule, domException } = host;
  const isWorker = host.isWorker === true;
  const supportedEntryTypes = isWorker
    ? WORKER_SUPPORTED_ENTRY_TYPES
    : WINDOW_SUPPORTED_ENTRY_TYPES;
  // workerd reports timeOrigin 0 and an epoch-based now(); anchor one clock at install so
  // now() is elapsed time and timeOrigin is a non-zero epoch timestamp.
  const pageTimeOrigin = hostTimeOrigin > 0 ? hostTimeOrigin : Date.now();
  host.onTimeOrigin?.(pageTimeOrigin);
  const clock = (): number =>
    hostTimeOrigin > 0 ? hostNow() : Math.max(0, hostNow() - pageTimeOrigin);
  performanceNowImpl = clock;
  const cloneDetail = (value: unknown): unknown =>
    value === undefined ? null : host.cloneDetail(value);

  const ENTRY_TOKEN = Symbol("kitesurf-performance-entry-token");
  const entryRecords = new WeakMap<object, EntryRecord>();
  const entryState = (receiver: unknown): EntryRecord => {
    const record =
      typeof receiver === "object" && receiver !== null ? entryRecords.get(receiver) : undefined;
    if (record === undefined) throw new TypeError("Illegal invocation");
    return record;
  };
  const navigationId = 1;
  let nextEntryId = 1;

  class PerformanceEntry {
    constructor(
      token?: unknown,
      name?: unknown,
      entryType?: string,
      startTime?: number,
      duration?: number,
    ) {
      if (token !== ENTRY_TOKEN) throw new TypeError("Illegal constructor");
      entryRecords.set(this, {
        id: nextEntryId++,
        name: String(name),
        entryType: String(entryType),
        startTime: Number(startTime),
        duration: Number(duration),
        navigationId,
      });
    }
    get id(): number {
      return entryState(this).id;
    }
    get name(): string {
      return entryState(this).name;
    }
    get entryType(): string {
      return entryState(this).entryType;
    }
    get startTime(): number {
      return entryState(this).startTime;
    }
    get duration(): number {
      return entryState(this).duration;
    }
    get navigationId(): number {
      return entryState(this).navigationId;
    }
    toJSON(): EntryJSON {
      const record = entryState(this);
      return {
        id: record.id,
        name: record.name,
        entryType: record.entryType,
        startTime: record.startTime,
        duration: record.duration,
        navigationId: record.navigationId,
      };
    }
  }
  Object.defineProperty(PerformanceEntry, "length", { value: 0, configurable: true });
  makeEnumerable(PerformanceEntry.prototype, [
    "id",
    "name",
    "entryType",
    "startTime",
    "duration",
    "navigationId",
    "toJSON",
  ]);
  defineToStringTag(PerformanceEntry.prototype, "PerformanceEntry");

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
      super(ENTRY_TOKEN, markName, "mark", options.startTime, 0);
      markDetails.set(this, options.detail);
    }
    get detail(): unknown {
      if (!markDetails.has(this)) throw new TypeError("Illegal invocation");
      return markDetails.get(this) ?? null;
    }
  }
  makeEnumerable(PerformanceMark.prototype, ["detail"]);
  defineToStringTag(PerformanceMark.prototype, "PerformanceMark");
  Object.defineProperty(PerformanceMark, "length", { value: 1, configurable: true });

  const measureDetails = new WeakMap<object, unknown>();
  // Only measure() may mint a PerformanceMeasure: the interface has no constructor on the page.
  const MEASURE_TOKEN = Symbol("kitesurf-performance-measure-token");
  class PerformanceMeasure extends PerformanceEntry {
    constructor(
      token?: unknown,
      name?: unknown,
      startTime?: number,
      duration?: number,
      detail?: unknown,
    ) {
      if (token !== MEASURE_TOKEN) throw new TypeError("Illegal constructor");
      const clonedDetail = cloneDetail(detail);
      super(ENTRY_TOKEN, name, "measure", startTime, duration);
      measureDetails.set(this, clonedDetail);
    }
    get detail(): unknown {
      if (!measureDetails.has(this)) throw new TypeError("Illegal invocation");
      return measureDetails.get(this) ?? null;
    }
  }
  makeEnumerable(PerformanceMeasure.prototype, ["detail"]);
  defineToStringTag(PerformanceMeasure.prototype, "PerformanceMeasure");
  Object.defineProperty(PerformanceMeasure, "length", { value: 0, configurable: true });

  const NAVIGATION_TIMING_TOKEN = Symbol("kitesurf-performance-navigation-timing-token");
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
    constructor(token?: unknown, name?: string) {
      if (token !== NAVIGATION_TIMING_TOKEN) throw new TypeError("Illegal constructor");
      super(ENTRY_TOKEN, name, "navigation", 0, 0);
    }
    toJSON(): EntryJSON {
      return {
        ...super.toJSON(),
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
  }
  makeEnumerable(PerformanceNavigationTiming.prototype, ["toJSON"]);
  defineToStringTag(PerformanceNavigationTiming.prototype, "PerformanceNavigationTiming");
  Object.defineProperty(PerformanceNavigationTiming, "length", { value: 0, configurable: true });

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
    readonly responseStatus: number;
    readonly renderBlockingStatus: string = "non-blocking";
    constructor(
      token?: unknown,
      name?: string,
      startTime?: number,
      duration?: number,
      initiatorType?: string,
      responseStatus?: number,
    ) {
      if (token !== RESOURCE_TIMING_TOKEN) throw new TypeError("Illegal constructor");
      const resolvedStart = Number(startTime);
      const resolvedDuration = Number(duration);
      super(ENTRY_TOKEN, name, "resource", resolvedStart, resolvedDuration);
      this.initiatorType = initiatorType ?? "other";
      this.responseStatus =
        typeof responseStatus === "number" && Number.isFinite(responseStatus) ? responseStatus : 0;
      this.fetchStart = resolvedStart;
      this.domainLookupStart = resolvedStart;
      this.domainLookupEnd = resolvedStart;
      this.connectStart = resolvedStart;
      this.connectEnd = resolvedStart;
      this.secureConnectionStart = resolvedStart;
      this.requestStart = resolvedStart;
      this.responseStart = resolvedStart;
      this.responseEnd = resolvedStart + resolvedDuration;
    }
    toJSON(): EntryJSON {
      return {
        ...super.toJSON(),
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
  }
  makeEnumerable(PerformanceResourceTiming.prototype, ["toJSON"]);
  defineToStringTag(PerformanceResourceTiming.prototype, "PerformanceResourceTiming");
  Object.defineProperty(PerformanceResourceTiming, "length", { value: 0, configurable: true });

  // Each Performance instance owns a timeline: the main document and every child frame keep
  // separate entries. Marks and measures append here; observers read the main document's
  // timeline for buffered delivery.
  type PerformanceTimeline = {
    entries: PerformanceEntry[];
    /** Sorted view kept in sync while appends stay in time order; null when it must rebuild. */
    sorted: PerformanceEntry[] | null;
    /** startTime of the last entry in `sorted`, or -Infinity while `sorted` is null. */
    sortedMaxStartTime: number;
    resourceTimingBufferSize: number;
    droppedEntriesByType: Map<string, number>;
  };

  const createTimeline = (): PerformanceTimeline => ({
    entries: [],
    sorted: [],
    sortedMaxStartTime: -Infinity,
    resourceTimingBufferSize: DEFAULT_RESOURCE_TIMING_BUFFER_SIZE,
    droppedEntriesByType: new Map(),
  });

  const countEntriesByType = (timeline: PerformanceTimeline, entryType: string): number => {
    let count = 0;
    for (const entry of timeline.entries) {
      if (entryState(entry).entryType === entryType) count++;
    }
    return count;
  };

  const byStartTime = (a: PerformanceEntry, b: PerformanceEntry): number =>
    entryState(a).startTime - entryState(b).startTime;

  const appendEntry = (timeline: PerformanceTimeline, entry: PerformanceEntry): void => {
    const startTime = entryState(entry).startTime;
    timeline.entries.push(entry);
    const sorted = timeline.sorted;
    // Appending at or after the newest start time keeps the cached view sorted. Anything else
    // (an explicit past startTime, a measure that ends before it starts) forces a rebuild.
    if (sorted !== null && startTime >= timeline.sortedMaxStartTime) {
      sorted.push(entry);
      timeline.sortedMaxStartTime = startTime;
      return;
    }
    timeline.sorted = null;
    timeline.sortedMaxStartTime = -Infinity;
  };

  /** The cached sorted view. Callers must not mutate it; getEntries() copies before returning. */
  const sortedEntries = (timeline: PerformanceTimeline): PerformanceEntry[] => {
    let sorted = timeline.sorted;
    if (sorted === null) {
      sorted = timeline.entries.slice().sort(byStartTime);
      timeline.sorted = sorted;
      const last = sorted[sorted.length - 1];
      timeline.sortedMaxStartTime = last ? entryState(last).startTime : -Infinity;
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
      if (!entry) continue;
      const record = entryState(entry);
      if (record.entryType === "mark" && record.name === markName) return entry;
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
    if (mark) return entryState(mark).startTime;
    if (!isWorker && NAVIGATION_TIMING_MARKS.has(markName)) {
      const value = receiverTiming[markName];
      if (value === undefined || value === 0) {
        throw new domException(
          "Failed to execute 'measure' on 'Performance': The mark '" +
            markName +
            "' has a zero timestamp.",
          "InvalidAccessError",
        );
      }
      return value - (receiverTiming["navigationStart"] ?? 0);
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
    if (!isRecord(markOptions)) {
      throw new TypeError(
        "Failed to construct 'PerformanceMark': The provided value is not of type 'PerformanceMarkOptions'.",
      );
    }
    const rawStartTime = markOptions["startTime"];
    let startTime = defaultStartTime;
    if (rawStartTime !== undefined) {
      startTime = Number(rawStartTime);
      if (!Number.isFinite(startTime) || startTime < 0) {
        throw new TypeError(
          "Failed to construct 'PerformanceMark': 'startTime' must be a finite, non-negative number.",
        );
      }
    }
    return { startTime, detail: cloneDetail(markOptions["detail"]) };
  }

  const clearEntries = (timeline: PerformanceTimeline, entryType: string, name: unknown): void => {
    const wanted = name === undefined ? undefined : String(name);
    let removed = false;
    for (let index = timeline.entries.length - 1; index >= 0; index--) {
      const entry = timeline.entries[index];
      if (!entry) continue;
      const record = entryState(entry);
      if (record.entryType !== entryType) continue;
      if (wanted !== undefined && record.name !== wanted) continue;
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
  const ENTRY_LIST_TOKEN = Symbol("kitesurf-performance-observer-entry-list-token");
  const entryListRecords = new WeakMap<object, PerformanceEntry[]>();
  const entryListState = (receiver: unknown): PerformanceEntry[] => {
    const entries =
      typeof receiver === "object" && receiver !== null
        ? entryListRecords.get(receiver)
        : undefined;
    if (entries === undefined) throw new TypeError("Illegal invocation");
    return entries;
  };

  class PerformanceObserverEntryList {
    constructor(token?: unknown, entriesForList?: PerformanceEntry[]) {
      if (token !== ENTRY_LIST_TOKEN) throw new TypeError("Illegal constructor");
      entryListRecords.set(this, entriesForList ?? []);
    }
    getEntries(): PerformanceEntry[] {
      return entryListState(this).slice();
    }
    getEntriesByType(entryType: unknown): PerformanceEntry[] {
      const entries = entryListState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'getEntriesByType' on 'PerformanceObserverEntryList': 1 argument required, but only 0 present.",
        );
      }
      const wanted = String(entryType);
      return entries.filter((entry) => entryState(entry).entryType === wanted);
    }
    getEntriesByName(name: unknown, entryType: unknown = undefined): PerformanceEntry[] {
      const entries = entryListState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'getEntriesByName' on 'PerformanceObserverEntryList': 1 argument required, but only 0 present.",
        );
      }
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return entries.filter((entry) => {
        const record = entryState(entry);
        return (
          record.name === wantedName &&
          (wantedType === undefined || record.entryType === wantedType)
        );
      });
    }
  }
  Object.defineProperty(PerformanceObserverEntryList, "length", { value: 0, configurable: true });
  makeEnumerable(PerformanceObserverEntryList.prototype, [
    "getEntries",
    "getEntriesByType",
    "getEntriesByName",
  ]);
  defineToStringTag(PerformanceObserverEntryList.prototype, "PerformanceObserverEntryList");

  type ObserverCallback = (
    this: PerformanceObserver,
    list: PerformanceObserverEntryList,
    observer: PerformanceObserver,
    options: ObserverDeliveryOptions,
  ) => void;

  type ObserverState = {
    callback: ObserverCallback;
    entryTypes: Set<string>;
    mode: "entryTypes" | "type" | null;
    pending: PerformanceEntry[];
    scheduled: boolean;
    generation: number;
    requiresDroppedEntries: boolean;
  };

  const observerStates = new WeakMap<object, ObserverState>();
  const observerState = (receiver: unknown): ObserverState => {
    const state =
      typeof receiver === "object" && receiver !== null ? observerStates.get(receiver) : undefined;
    if (state === undefined) throw new TypeError("Illegal invocation");
    return state;
  };

  const scheduleObserverFlush = (observer: PerformanceObserver, state: ObserverState): void => {
    if (state.scheduled) return;
    state.scheduled = true;
    const generation = state.generation;
    schedule(() => {
      if (generation !== state.generation) return;
      state.scheduled = false;
      if (state.pending.length === 0) return;
      const snapshot = state.pending.slice().sort(byStartTime);
      state.pending.length = 0;
      let deliveryOptions: ObserverDeliveryOptions = {};
      if (state.requiresDroppedEntries) {
        let droppedEntriesCount = 0;
        for (const entryType of state.entryTypes) {
          droppedEntriesCount += pageTimeline.droppedEntriesByType.get(entryType) ?? 0;
        }
        deliveryOptions = { droppedEntriesCount };
        state.requiresDroppedEntries = false;
      }
      try {
        state.callback.call(
          observer,
          new PerformanceObserverEntryList(ENTRY_LIST_TOKEN, snapshot),
          observer,
          deliveryOptions,
        );
      } catch (error) {
        // A throwing observer must not become an uncaught timer error: report it to the realm
        // so error listeners still see it.
        host.reportException?.(error);
      }
    });
  };

  const enqueueBufferedEntries = (
    observer: PerformanceObserver,
    state: ObserverState,
    entryType: string,
  ): void => {
    for (const entry of pageTimeline.entries) {
      if (entryState(entry).entryType === entryType) state.pending.push(entry);
    }
    scheduleObserverFlush(observer, state);
  };

  class PerformanceObserver {
    constructor(callback: unknown) {
      if (typeof callback !== "function") {
        throw new TypeError(
          "Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.",
        );
      }
      observerStates.set(this, {
        callback: callback as ObserverCallback,
        entryTypes: new Set(),
        mode: null,
        pending: [],
        scheduled: false,
        generation: 0,
        requiresDroppedEntries: true,
      });
    }

    static get supportedEntryTypes(): readonly string[] {
      return supportedEntryTypes;
    }

    observe(init: unknown = undefined): void {
      const state = observerState(this);
      if (init === undefined || init === null) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': Exactly one of 'type' and 'entryTypes' must be provided.",
        );
      }
      if (!isRecord(init)) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': The provided value is not of type 'PerformanceObserverInit'.",
        );
      }
      const type = init["type"];
      const entryTypes = init["entryTypes"];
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
        if (state.mode === "entryTypes") {
          throw new domException(
            "Failed to execute 'observe' on 'PerformanceObserver': Cannot switch from 'entryTypes' to 'type'.",
            "InvalidModificationError",
          );
        }
        state.mode = "type";
        const entryType = String(type);
        if (!supportedEntryTypes.includes(entryType)) return;
        state.entryTypes.add(entryType);
        state.requiresDroppedEntries = true;
        activeObservers.add(this);
        if (init["buffered"] === true) enqueueBufferedEntries(this, state, entryType);
        return;
      }
      if (state.mode === "type") {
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
      state.mode = "entryTypes";
      const nextTypes = new Set<string>();
      for (const value of entryTypes as Iterable<unknown>) {
        const entryType = String(value);
        if (supportedEntryTypes.includes(entryType)) nextTypes.add(entryType);
      }
      state.entryTypes = nextTypes;
      state.requiresDroppedEntries = true;
      if (nextTypes.size > 0) activeObservers.add(this);
    }

    takeRecords(): PerformanceEntry[] {
      const state = observerState(this);
      const snapshot = state.pending.slice().sort(byStartTime);
      state.pending.length = 0;
      return snapshot;
    }

    disconnect(): void {
      const state = observerState(this);
      state.pending.length = 0;
      state.entryTypes = new Set();
      state.mode = null;
      state.scheduled = false;
      state.generation++;
      state.requiresDroppedEntries = true;
      activeObservers.delete(this);
    }
  }

  makeEnumerable(PerformanceObserver, ["supportedEntryTypes"]);
  makeEnumerable(PerformanceObserver.prototype, ["observe", "takeRecords", "disconnect"]);
  Object.defineProperty(PerformanceObserver, "length", { value: 1, configurable: true });
  defineToStringTag(PerformanceObserver.prototype, "PerformanceObserver");

  const notifyObservers = (entry: PerformanceEntry): void => {
    const entryType = entryState(entry).entryType;
    for (const observer of activeObservers) {
      const state = observerStates.get(observer);
      if (!state || !state.entryTypes.has(entryType)) continue;
      state.pending.push(entry);
      scheduleObserverFlush(observer, state);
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
    const state =
      typeof receiver === "object" && receiver !== null
        ? performanceClocks.get(receiver)
        : undefined;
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
      if (!isWorker && NAVIGATION_TIMING_MARKS.has(markName)) {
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
        const hasStart = options["start"] !== undefined;
        const hasEnd = options["end"] !== undefined;
        const hasDuration = options["duration"] !== undefined;
        const hasDetail = options["detail"] !== undefined;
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
          startTime = resolveOptionTimestamp(
            options["start"],
            "start",
            state.timeline,
            state.timing,
          );
        }
        if (hasEnd) {
          endTime = resolveOptionTimestamp(options["end"], "end", state.timeline, state.timing);
        }
        if (hasDuration) {
          const duration = Number(options["duration"]);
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
        detail = options["detail"];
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
    getEntriesByType(entryType: unknown): PerformanceEntry[] {
      const state = performanceState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'getEntriesByType' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      const wanted = String(entryType);
      return sortedEntries(state.timeline).filter(
        (entry) => entryState(entry).entryType === wanted,
      );
    }
    getEntriesByName(name: unknown, entryType: unknown = undefined): PerformanceEntry[] {
      const state = performanceState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'getEntriesByName' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return sortedEntries(state.timeline).filter((entry) => {
        const record = entryState(entry);
        return (
          record.name === wantedName &&
          (wantedType === undefined || record.entryType === wantedType)
        );
      });
    }
    clearMarks(name: unknown = undefined): void {
      clearEntries(performanceState(this).timeline, "mark", name);
    }
    clearMeasures(name: unknown = undefined): void {
      clearEntries(performanceState(this).timeline, "measure", name);
    }
    clearResourceTimings(): void {
      clearEntries(performanceState(this).timeline, "resource", undefined);
    }
    setResourceTimingBufferSize(size: unknown): void {
      const state = performanceState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'setResourceTimingBufferSize' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      state.timeline.resourceTimingBufferSize = Number(size) >>> 0;
    }
    toJSON():
      | { timeOrigin: number }
      | {
          timeOrigin: number;
          timing: Readonly<Record<string, number>>;
          navigation: { type: number; redirectCount: number };
        } {
      const state = performanceState(this);
      if (isWorker) return { timeOrigin: state.timeOrigin };
      return { timeOrigin: state.timeOrigin, timing: state.timing, navigation };
    }
  }

  if (!isWorker) {
    Object.defineProperties(
      Performance.prototype,
      Object.getOwnPropertyDescriptors({
        get timing(): Readonly<Record<string, number>> {
          return performanceState(this).timing;
        },
        get navigation(): { type: number; redirectCount: number } {
          performanceState(this);
          return navigation;
        },
      }),
    );
  }

  // WebIDL exposes interface operations and attributes as enumerable properties.
  makeEnumerable(Performance.prototype, [
    "timeOrigin",
    "now",
    "toJSON",
    "getEntries",
    "getEntriesByType",
    "getEntriesByName",
    "mark",
    "clearMarks",
    "measure",
    "clearMeasures",
    "clearResourceTimings",
    "setResourceTimingBufferSize",
  ]);
  defineToStringTag(Performance.prototype, "Performance");
  // Performance has no constructor on the page, so the interface object's length is 0.
  Object.defineProperty(Performance, "length", { value: 0, configurable: true });

  // A frame's performance keeps its own time origin, legacy timing and timeline, but shares the
  // page realm's Performance class so instanceof and listener registration keep working.
  class FrameScopedPerformance extends Performance {
    #frameTiming: Record<string, number>;
    constructor(frameClock: PerformanceClock) {
      super(PERFORMANCE_TOKEN, frameClock);
      this.#frameTiming = frameClock.timing;
    }
    get timing(): Readonly<Record<string, number>> {
      return this.#frameTiming;
    }
    __ksMarkLoadEvent(): void {
      const markedAt = Date.now();
      this.#frameTiming["loadEventStart"] = markedAt;
      this.#frameTiming["loadEventEnd"] = markedAt;
    }
  }

  if (!isWorker) {
    markDocumentTimingImpl = (phase: DocumentTimingPhase): void => {
      const now = Math.max(navigationStart, Math.floor(Date.now()));
      if (phase === "domContentLoadedStart") {
        timing["domInteractive"] = now;
        timing["domContentLoadedEventStart"] = now;
      } else if (phase === "domContentLoadedEnd") {
        timing["domContentLoadedEventEnd"] = now;
      } else if (phase === "domComplete") {
        timing["domComplete"] = now;
      } else if (phase === "loadStart") {
        timing["loadEventStart"] = Math.max(navigationStart + 1, now);
      } else if (phase === "loadEnd") {
        timing["loadEventEnd"] = Math.max(timing["loadEventStart"] || navigationStart + 1, now);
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
        appendEntry(
          frameTimeline,
          new PerformanceNavigationTiming(NAVIGATION_TIMING_TOKEN, host.navigationUrl),
        );
      } catch {}
      return new FrameScopedPerformance({
        timeOrigin: frameTimeOrigin,
        now: () => Math.max(0, hostNow() - frameClockStart),
        timing: frameTiming,
        timeline: frameTimeline,
      });
    };

    try {
      appendEntry(
        pageTimeline,
        new PerformanceNavigationTiming(NAVIGATION_TIMING_TOKEN, host.navigationUrl),
      );
    } catch {}
  }

  const recordResource = (seed: ResourceTimingSeed, notify: boolean): void => {
    const startTime =
      typeof seed.startTime === "number" && Number.isFinite(seed.startTime) ? seed.startTime : 0;
    const duration =
      typeof seed.duration === "number" && Number.isFinite(seed.duration) ? seed.duration : 0;
    try {
      const entry = new PerformanceResourceTiming(
        RESOURCE_TIMING_TOKEN,
        seed.name,
        startTime,
        duration,
        seed.initiatorType || "other",
        seed.responseStatus,
      );
      if (countEntriesByType(pageTimeline, "resource") < pageTimeline.resourceTimingBufferSize) {
        appendEntry(pageTimeline, entry);
      } else {
        pageTimeline.droppedEntriesByType.set(
          "resource",
          (pageTimeline.droppedEntriesByType.get("resource") ?? 0) + 1,
        );
      }
      if (notify) notifyObservers(entry);
    } catch {}
  };

  recordResourceTimingImpl = (seed: ResourceTimingSeed): void => {
    recordResource(seed, true);
  };

  for (const resourceTiming of resourceTimings) {
    recordResource(
      { ...resourceTiming, initiatorType: resourceTiming.initiatorType || "script" },
      false,
    );
  }

  const performance = new Performance(PERFORMANCE_TOKEN);

  const publishInterface = (name: string, value: unknown): void => {
    try {
      Object.defineProperty(pageGlobal, name, {
        value,
        writable: true,
        configurable: true,
        enumerable: false,
      });
      return;
    } catch {}
    Reflect.set(pageGlobal, name, value);
  };

  publishInterface("PerformanceEntry", PerformanceEntry);
  publishInterface("PerformanceMark", PerformanceMark);
  publishInterface("PerformanceMeasure", PerformanceMeasure);
  if (!isWorker) {
    publishInterface("PerformanceNavigationTiming", PerformanceNavigationTiming);
  }
  publishInterface("PerformanceResourceTiming", PerformanceResourceTiming);
  publishInterface("PerformanceObserver", PerformanceObserver);
  publishInterface("PerformanceObserverEntryList", PerformanceObserverEntryList);
  publishInterface("Performance", Performance);

  // [Replaceable] readonly attribute Performance performance on WindowOrWorkerGlobalScope.
  const acceptedReceivers = new Set<unknown>([pageGlobal]);
  const defineTargets: object[] = [pageGlobal];
  const allowImplicitGlobal = host.performanceTarget === undefined;
  if (host.windowTarget) {
    acceptedReceivers.add(host.windowTarget);
    defineTargets.push(host.windowTarget);
    // Reading through the Window Proxy captures its underlying target so window.performance
    // passes the receiver brand check without exposing the target outside this installer.
    let proxyTarget: unknown;
    try {
      Object.defineProperty(host.windowTarget, "performance", {
        configurable: true,
        get(this: unknown) {
          proxyTarget = this;
          return undefined;
        },
      });
      void Reflect.get(host.windowTarget, "performance");
    } catch {}
    if (typeof proxyTarget === "object" && proxyTarget !== null) {
      acceptedReceivers.add(proxyTarget);
    }
  }
  const getPerformance = function (this: unknown): Performance {
    if (allowImplicitGlobal && (this === undefined || this === null)) return performance;
    if (!acceptedReceivers.has(this)) throw new TypeError("Illegal invocation");
    return performance;
  };
  const setPerformance = function (this: unknown, value: unknown): void {
    if (!allowImplicitGlobal || (this !== undefined && this !== null)) {
      if (!acceptedReceivers.has(this)) throw new TypeError("Illegal invocation");
    }
    const receiver = this && typeof this === "object" ? this : pageGlobal;
    Object.defineProperty(receiver, "performance", {
      value,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  };
  Object.defineProperty(getPerformance, "name", { value: "get performance", configurable: true });
  Object.defineProperty(setPerformance, "name", { value: "set performance", configurable: true });
  const performanceDescriptor: PropertyDescriptor = {
    get: getPerformance,
    set: setPerformance,
    enumerable: true,
    configurable: true,
  };
  if (host.performanceTarget) {
    try {
      Reflect.deleteProperty(pageGlobal, "performance");
    } catch {}
    try {
      Object.defineProperty(host.performanceTarget, "performance", performanceDescriptor);
    } catch {}
  } else {
    for (const target of defineTargets) {
      try {
        Object.defineProperty(target, "performance", performanceDescriptor);
      } catch {}
    }
  }
}
