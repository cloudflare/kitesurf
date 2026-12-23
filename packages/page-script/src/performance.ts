// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the Performance Timeline, User Timing L3 and Resource Timing surface.
// workerd exposes only performance.now()/timeOrigin, so entries, the timeline, the resource
// buffer and PerformanceObserver are built here. Classes are made inside the installer so
// page instanceof checks stay in one realm; isWorker switches the window-only members off.

import { ksInternals } from "./internals.ts";
import { createPerfVitalsSubsystem, type PerformanceTimingView } from "./perf-vitals-compat.ts";

/** Entry types a window realm actually produces and can observe. */
const WINDOW_ENTRY_TYPES: readonly string[] = Object.freeze([
  "mark",
  "measure",
  "navigation",
  "resource",
  "visibility-state",
]);

// Workers have no PerformanceNavigationTiming ([Exposed=Window]), so "navigation" is absent.
const WORKER_ENTRY_TYPES: readonly string[] = Object.freeze(["mark", "measure", "resource"]);

// Names reserved by the legacy PerformanceTiming interface: a mark may not use them, and
// measure() reads them as timestamps instead of mark names. Window realms only.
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

/** Resource Timing §4.5 default primary buffer size. */
const DEFAULT_RESOURCE_TIMING_BUFFER_SIZE = 250;
/** The secondary buffer is bounded so a page that never clears cannot grow memory forever. */
const MAX_SECONDARY_RESOURCE_ENTRIES = 10_000;
/** A buffer-full handler that keeps appending entries must not spin the drain loop. */
const MAX_BUFFER_FULL_PASSES = 100;
/** Rough protocol overhead added to encodedBodySize when transferSize is not supplied. */
const TRANSFER_OVERHEAD_BYTES = 300;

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
  /** Event constructor for `resourcetimingbufferfull`; falls back to globalThis.Event. */
  Event?: new (type: string) => unknown;
  /** True in WorkerGlobalScope: no navigation entries, legacy timing, or reserved mark names. */
  isWorker?: boolean;
}

/** A resource entry seeded from an engine prefetch or a startup script descriptor. */
export interface ResourceTimingSeed {
  name: string;
  startTime?: number;
  duration?: number;
  initiatorType?: string;
}

/** One completed subresource request, as the fetch and resource layers report it. */
export interface ResourceTimingRecordInput {
  name: string;
  startTime?: number;
  duration?: number;
  initiatorType: string;
  nextHopProtocol?: string;
  deliveryType?: string;
  responseStatus?: number;
  contentType?: string;
  contentEncoding?: string;
  transferSize?: number;
  encodedBodySize?: number;
  decodedBodySize?: number;
  renderBlockingStatus?: "blocking" | "non-blocking";
}

/** The frame-scoped subset of Performance that index.ts installs on a child window. */
export interface FramePerformance {
  readonly timeOrigin: number;
  now(): number;
  readonly timing: Readonly<Record<string, number>> | PerformanceTimingView;
  /** Records the child document's load event on its own legacy timing object. */
  __ksMarkLoadEvent(): void;
}

type PerformanceEntryRecord = {
  id: number;
  name: string;
  entryType: string;
  startTime: number;
  duration: number;
  navigationId: number;
};

type ResourceTimingRecord = {
  initiatorType: string;
  deliveryType: string;
  nextHopProtocol: string;
  workerStart: number;
  redirectStart: number;
  redirectEnd: number;
  fetchStart: number;
  domainLookupStart: number;
  domainLookupEnd: number;
  connectStart: number;
  connectEnd: number;
  secureConnectionStart: number;
  requestStart: number;
  finalResponseHeadersStart: number;
  firstInterimResponseStart: number;
  responseStart: number;
  responseEnd: number;
  workerRouterEvaluationStart: number;
  workerCacheLookupStart: number;
  workerMatchedRouterSource: string;
  workerFinalRouterSource: string;
  transferSize: number;
  encodedBodySize: number;
  decodedBodySize: number;
  responseStatus: number;
  renderBlockingStatus: string;
  contentType: string;
  contentEncoding: string;
};

type NavigationTimingRecord = {
  unloadEventStart: number;
  unloadEventEnd: number;
  domInteractive: number;
  domContentLoadedEventStart: number;
  domContentLoadedEventEnd: number;
  domComplete: number;
  loadEventStart: number;
  loadEventEnd: number;
  type: string;
  redirectCount: number;
};

type ResourceTimingInit = ResourceTimingRecordInput & {
  /** "resource" unless a PerformanceNavigationTiming is being built. */
  entryType?: string;
};

// Set by installPerformanceTimeline. A page realm has one active timeline, so the recording
// hooks stay module-level: resource-fetch.ts and the fetch shim call them without a realm handle.
let createFramePerformanceImpl: (() => FramePerformance) | null = null;
let recordResourceTimingImpl: ((input: ResourceTimingRecordInput) => void) | null = null;
let performanceNowImpl: (() => number) | null = null;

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

/**
 * Appends one PerformanceResourceTiming entry for a completed subresource request.
 * A no-op until installPerformanceTimeline has run in this realm.
 */
export function recordResourceTiming(input: ResourceTimingRecordInput): void {
  recordResourceTimingImpl?.(input);
}

/** The installed realm's performance.now(), or 0 before install so durations stay bounded. */
export function currentPerformanceNow(): number {
  return performanceNowImpl === null ? 0 : performanceNowImpl();
}

const nonNegative = (value: number | undefined): number =>
  typeof value === "number" && Number.isFinite(value) ? Math.max(0, value) : 0;

// Every milestone is derived from fetchStart so the Resource Timing §4.4 ordering
// (startTime <= fetchStart <= ... <= responseEnd) holds for every entry.
function createResourceRecord(init: ResourceTimingInit): ResourceTimingRecord {
  const fetchStart = nonNegative(init.startTime);
  const encodedBodySize = nonNegative(init.encodedBodySize);
  const suppliedTransferSize = nonNegative(init.transferSize);
  const transferSize =
    suppliedTransferSize > 0
      ? Math.max(suppliedTransferSize, encodedBodySize)
      : encodedBodySize > 0
        ? encodedBodySize + TRANSFER_OVERHEAD_BYTES
        : 0;
  return {
    initiatorType: init.initiatorType,
    deliveryType: init.deliveryType ?? "",
    nextHopProtocol: init.nextHopProtocol ?? "",
    workerStart: 0,
    redirectStart: 0,
    redirectEnd: 0,
    fetchStart,
    domainLookupStart: fetchStart,
    domainLookupEnd: fetchStart,
    connectStart: fetchStart,
    connectEnd: fetchStart,
    secureConnectionStart: 0,
    requestStart: fetchStart,
    finalResponseHeadersStart: fetchStart,
    firstInterimResponseStart: 0,
    responseStart: fetchStart,
    responseEnd: fetchStart + nonNegative(init.duration),
    workerRouterEvaluationStart: 0,
    workerCacheLookupStart: 0,
    workerMatchedRouterSource: "",
    workerFinalRouterSource: "",
    transferSize,
    encodedBodySize,
    decodedBodySize: Math.max(nonNegative(init.decodedBodySize), encodedBodySize),
    responseStatus: nonNegative(init.responseStatus),
    renderBlockingStatus: init.renderBlockingStatus ?? "non-blocking",
    contentType: init.contentType ?? "",
    contentEncoding: init.contentEncoding ?? "",
  };
}

// [Default] object toJSON() serializes every regular attribute, inherited ones included.
function entryJSON(record: PerformanceEntryRecord): Record<string, unknown> {
  return {
    id: record.id,
    name: record.name,
    entryType: record.entryType,
    startTime: record.startTime,
    duration: record.duration,
    navigationId: record.navigationId,
  };
}

function resourceJSON(record: ResourceTimingRecord): Record<string, unknown> {
  return {
    initiatorType: record.initiatorType,
    deliveryType: record.deliveryType,
    nextHopProtocol: record.nextHopProtocol,
    workerStart: record.workerStart,
    redirectStart: record.redirectStart,
    redirectEnd: record.redirectEnd,
    fetchStart: record.fetchStart,
    domainLookupStart: record.domainLookupStart,
    domainLookupEnd: record.domainLookupEnd,
    connectStart: record.connectStart,
    connectEnd: record.connectEnd,
    secureConnectionStart: record.secureConnectionStart,
    requestStart: record.requestStart,
    finalResponseHeadersStart: record.finalResponseHeadersStart,
    firstInterimResponseStart: record.firstInterimResponseStart,
    responseStart: record.responseStart,
    responseEnd: record.responseEnd,
    workerRouterEvaluationStart: record.workerRouterEvaluationStart,
    workerCacheLookupStart: record.workerCacheLookupStart,
    workerMatchedRouterSource: record.workerMatchedRouterSource,
    workerFinalRouterSource: record.workerFinalRouterSource,
    transferSize: record.transferSize,
    encodedBodySize: record.encodedBodySize,
    decodedBodySize: record.decodedBodySize,
    responseStatus: record.responseStatus,
    renderBlockingStatus: record.renderBlockingStatus,
    contentType: record.contentType,
    contentEncoding: record.contentEncoding,
  };
}

function navigationJSON(record: NavigationTimingRecord): Record<string, unknown> {
  return {
    unloadEventStart: record.unloadEventStart,
    unloadEventEnd: record.unloadEventEnd,
    domInteractive: record.domInteractive,
    domContentLoadedEventStart: record.domContentLoadedEventStart,
    domContentLoadedEventEnd: record.domContentLoadedEventEnd,
    domComplete: record.domComplete,
    loadEventStart: record.loadEventStart,
    loadEventEnd: record.loadEventEnd,
    type: record.type,
    redirectCount: record.redirectCount,
  };
}

const NETWORK_PROTOCOLS: ReadonlySet<string> = new Set(["http:", "https:"]);

function resolveEntryName(name: string, baseUrl: string): string {
  try {
    return new URL(name, baseUrl || undefined).href;
  } catch {
    return name;
  }
}

// resource-timing/test_resource_timing.js requires a non-empty nextHopProtocol for http(s).
function resolveNextHopProtocol(name: string, supplied: string | undefined): string {
  if (supplied !== undefined && supplied !== "") return supplied;
  try {
    return NETWORK_PROTOCOLS.has(new URL(name).protocol) ? "http/1.1" : "";
  } catch {
    return "";
  }
}

/**
 * Installs PerformanceEntry/Mark/Measure/Resource/NavigationTiming, Performance,
 * PerformanceObserver and PerformanceObserverEntryList on `pageGlobal`.
 */
export function installPerformanceTimeline(
  pageGlobal: object,
  host: PerformanceTimelineHost,
  resourceTimings: readonly ResourceTimingSeed[] = [],
): void {
  const { now: hostNow, timeOrigin: hostTimeOrigin, schedule, domException } = host;
  const isWorker = host.isWorker === true;
  const supportedEntryTypes = isWorker ? WORKER_ENTRY_TYPES : WINDOW_ENTRY_TYPES;
  // workerd reports timeOrigin 0 and an epoch-based now(); anchor one page clock at install so
  // now() is elapsed time and timeOrigin is a non-zero epoch timestamp.
  const pageTimeOrigin = hostTimeOrigin > 0 ? hostTimeOrigin : Date.now();
  // rAF callbacks and document timelines read this so they share performance.now()'s base.
  ksInternals.pageTimeOriginMs = pageTimeOrigin;
  const clock = (): number =>
    hostTimeOrigin > 0 ? hostNow() : Math.max(0, hostNow() - pageTimeOrigin);
  const cloneDetail = (value: unknown): unknown =>
    value === undefined ? null : host.cloneDetail(value);
  // Entries belong to the document's first navigation; workers have no navigation to join.
  const navigationId = isWorker ? 0 : 1;

  const entryRecords = new WeakMap<object, PerformanceEntryRecord>();
  let nextEntryId = 1;
  // WebIDL brand check: every attribute and operation throws on a foreign receiver.
  const entryRecord = (receiver: unknown): PerformanceEntryRecord => {
    const record = entryRecords.get(receiver as object);
    if (record === undefined) throw new TypeError("Illegal invocation");
    return record;
  };

  const ENTRY_TOKEN = Symbol("kitesurf-performance-entry-token");
  class PerformanceEntry {
    constructor(
      token: unknown,
      name: string,
      entryType: string,
      startTime: number,
      duration: number,
    ) {
      if (token !== ENTRY_TOKEN) throw new TypeError("Illegal constructor");
      entryRecords.set(this, {
        id: nextEntryId++,
        name: String(name),
        entryType,
        startTime: Number(startTime),
        duration: Number(duration),
        navigationId,
      });
    }
    get id(): number {
      return entryRecord(this).id;
    }
    get name(): string {
      return entryRecord(this).name;
    }
    get entryType(): string {
      return entryRecord(this).entryType;
    }
    get startTime(): number {
      return entryRecord(this).startTime;
    }
    get duration(): number {
      return entryRecord(this).duration;
    }
    get navigationId(): number {
      return entryRecord(this).navigationId;
    }
    toJSON(): Record<string, unknown> {
      return entryJSON(entryRecord(this));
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
      super(ENTRY_TOKEN, String(markName), "mark", options.startTime, 0);
      markDetails.set(this, options.detail);
    }
    get detail(): unknown {
      if (!markDetails.has(this)) throw new TypeError("Illegal invocation");
      return markDetails.get(this) ?? null;
    }
    toJSON(): Record<string, unknown> {
      return { ...entryJSON(entryRecord(this)), detail: this.detail };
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
      super(ENTRY_TOKEN, String(name), "measure", startTime, duration);
      measureDetails.set(this, cloneDetail(detail));
    }
    get detail(): unknown {
      if (!measureDetails.has(this)) throw new TypeError("Illegal invocation");
      return measureDetails.get(this) ?? null;
    }
    toJSON(): Record<string, unknown> {
      return { ...entryJSON(entryRecord(this)), detail: this.detail };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceMeasure";
    }
  }

  const resourceRecords = new WeakMap<object, ResourceTimingRecord>();
  const resourceRecord = (receiver: unknown): ResourceTimingRecord => {
    const record = resourceRecords.get(receiver as object);
    if (record === undefined) throw new TypeError("Illegal invocation");
    return record;
  };
  const RESOURCE_TIMING_TOKEN = Symbol("kitesurf-performance-resource-timing-token");

  class PerformanceResourceTiming extends PerformanceEntry {
    constructor(token: unknown, init: ResourceTimingInit) {
      if (token !== RESOURCE_TIMING_TOKEN) throw new TypeError("Illegal constructor");
      super(
        ENTRY_TOKEN,
        init.name,
        init.entryType ?? "resource",
        nonNegative(init.startTime),
        nonNegative(init.duration),
      );
      resourceRecords.set(this, createResourceRecord(init));
    }
    get initiatorType(): string {
      return resourceRecord(this).initiatorType;
    }
    get deliveryType(): string {
      return resourceRecord(this).deliveryType;
    }
    get nextHopProtocol(): string {
      return resourceRecord(this).nextHopProtocol;
    }
    get workerStart(): number {
      return resourceRecord(this).workerStart;
    }
    get redirectStart(): number {
      return resourceRecord(this).redirectStart;
    }
    get redirectEnd(): number {
      return resourceRecord(this).redirectEnd;
    }
    get fetchStart(): number {
      return resourceRecord(this).fetchStart;
    }
    get domainLookupStart(): number {
      return resourceRecord(this).domainLookupStart;
    }
    get domainLookupEnd(): number {
      return resourceRecord(this).domainLookupEnd;
    }
    get connectStart(): number {
      return resourceRecord(this).connectStart;
    }
    get connectEnd(): number {
      return resourceRecord(this).connectEnd;
    }
    get secureConnectionStart(): number {
      return resourceRecord(this).secureConnectionStart;
    }
    get requestStart(): number {
      return resourceRecord(this).requestStart;
    }
    get finalResponseHeadersStart(): number {
      return resourceRecord(this).finalResponseHeadersStart;
    }
    get firstInterimResponseStart(): number {
      return resourceRecord(this).firstInterimResponseStart;
    }
    get responseStart(): number {
      return resourceRecord(this).responseStart;
    }
    get responseEnd(): number {
      return resourceRecord(this).responseEnd;
    }
    get workerRouterEvaluationStart(): number {
      return resourceRecord(this).workerRouterEvaluationStart;
    }
    get workerCacheLookupStart(): number {
      return resourceRecord(this).workerCacheLookupStart;
    }
    get workerMatchedRouterSource(): string {
      return resourceRecord(this).workerMatchedRouterSource;
    }
    get workerFinalRouterSource(): string {
      return resourceRecord(this).workerFinalRouterSource;
    }
    get transferSize(): number {
      return resourceRecord(this).transferSize;
    }
    get encodedBodySize(): number {
      return resourceRecord(this).encodedBodySize;
    }
    get decodedBodySize(): number {
      return resourceRecord(this).decodedBodySize;
    }
    get responseStatus(): number {
      return resourceRecord(this).responseStatus;
    }
    get renderBlockingStatus(): string {
      return resourceRecord(this).renderBlockingStatus;
    }
    get contentType(): string {
      return resourceRecord(this).contentType;
    }
    get contentEncoding(): string {
      return resourceRecord(this).contentEncoding;
    }
    toJSON(): Record<string, unknown> {
      return { ...entryJSON(entryRecord(this)), ...resourceJSON(resourceRecord(this)) };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceResourceTiming";
    }
  }

  const navigationRecords = new WeakMap<object, NavigationTimingRecord>();
  const navigationRecord = (receiver: unknown): NavigationTimingRecord => {
    const record = navigationRecords.get(receiver as object);
    if (record === undefined) throw new TypeError("Illegal invocation");
    return record;
  };
  const NAVIGATION_TIMING_TOKEN = Symbol("kitesurf-performance-navigation-timing-token");

  // Navigation Timing L2: PerformanceNavigationTiming : PerformanceResourceTiming.
  class PerformanceNavigationTiming extends PerformanceResourceTiming {
    constructor(token: unknown, name: string) {
      if (token !== NAVIGATION_TIMING_TOKEN) throw new TypeError("Illegal constructor");
      super(RESOURCE_TIMING_TOKEN, {
        name,
        entryType: "navigation",
        startTime: 0,
        duration: 0,
        initiatorType: "navigation",
      });
      navigationRecords.set(this, {
        unloadEventStart: 0,
        unloadEventEnd: 0,
        domInteractive: 0,
        domContentLoadedEventStart: 0,
        domContentLoadedEventEnd: 0,
        domComplete: 0,
        loadEventStart: 0,
        loadEventEnd: 0,
        type: "navigate",
        redirectCount: 0,
      });
    }
    get unloadEventStart(): number {
      return navigationRecord(this).unloadEventStart;
    }
    get unloadEventEnd(): number {
      return navigationRecord(this).unloadEventEnd;
    }
    get domInteractive(): number {
      return navigationRecord(this).domInteractive;
    }
    get domContentLoadedEventStart(): number {
      return navigationRecord(this).domContentLoadedEventStart;
    }
    get domContentLoadedEventEnd(): number {
      return navigationRecord(this).domContentLoadedEventEnd;
    }
    get domComplete(): number {
      return navigationRecord(this).domComplete;
    }
    get loadEventStart(): number {
      return navigationRecord(this).loadEventStart;
    }
    get loadEventEnd(): number {
      return navigationRecord(this).loadEventEnd;
    }
    get type(): string {
      return navigationRecord(this).type;
    }
    get redirectCount(): number {
      return navigationRecord(this).redirectCount;
    }
    toJSON(): Record<string, unknown> {
      return { ...super.toJSON(), ...navigationJSON(navigationRecord(this)) };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceNavigationTiming";
    }
  }

  // Each Performance instance owns a timeline: the main document and every child frame keep
  // separate entries. Marks and measures append here; observers read the main document's
  // timeline for buffered delivery.
  type PerformanceTimeline = {
    entries: PerformanceEntry[];
    /** Sorted view kept in sync while appends stay in time order; null when it must rebuild. */
    sorted: PerformanceEntry[] | null;
    /** startTime of the last entry in `sorted`, or -Infinity while `sorted` is null. */
    sortedMaxStartTime: number;
  };

  const createTimeline = (): PerformanceTimeline => ({
    entries: [],
    sorted: [],
    sortedMaxStartTime: -Infinity,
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

  // Resource Timing §4.5 buffer state, one per timeline so a frame keeps its own budget.
  type ResourceBufferState = {
    maxSize: number;
    /** Count of "resource" entries in the primary timeline. */
    currentCount: number;
    secondary: PerformanceEntry[];
    bufferFullPending: boolean;
    /** Cumulative entries dropped from the primary buffer; never reset by clearResourceTimings. */
    droppedCount: number;
  };

  const resourceBuffers = new WeakMap<PerformanceTimeline, ResourceBufferState>();

  const resourceBuffer = (timeline: PerformanceTimeline): ResourceBufferState => {
    let buffer = resourceBuffers.get(timeline);
    if (buffer === undefined) {
      buffer = {
        maxSize: DEFAULT_RESOURCE_TIMING_BUFFER_SIZE,
        currentCount: 0,
        secondary: [],
        bufferFullPending: false,
        droppedCount: 0,
      };
      resourceBuffers.set(timeline, buffer);
    }
    return buffer;
  };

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
    // Workers have no PerformanceTiming interface, so no name resolves through it.
    if (!isWorker && NAVIGATION_TIMING_MARKS.has(markName)) {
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

  const entryListRecords = new WeakMap<object, readonly PerformanceEntry[]>();
  const ENTRY_LIST_TOKEN = Symbol("kitesurf-performance-observer-entry-list-token");
  const entryListEntries = (receiver: unknown): readonly PerformanceEntry[] => {
    const entries = entryListRecords.get(receiver as object);
    if (entries === undefined) throw new TypeError("Illegal invocation");
    return entries;
  };

  class PerformanceObserverEntryList {
    constructor(token: unknown, entries: readonly PerformanceEntry[]) {
      if (token !== ENTRY_LIST_TOKEN) throw new TypeError("Illegal constructor");
      entryListRecords.set(this, entries);
    }
    getEntries(): PerformanceEntry[] {
      return entryListEntries(this).slice();
    }
    getEntriesByType(entryType?: unknown): PerformanceEntry[] {
      const wanted = String(entryType);
      return entryListEntries(this).filter((entry) => entry.entryType === wanted);
    }
    getEntriesByName(name: unknown, entryType?: unknown): PerformanceEntry[] {
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return entryListEntries(this).filter(
        (entry) =>
          entry.name === wantedName && (wantedType === undefined || entry.entryType === wantedType),
      );
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceObserverEntryList";
    }
  }

  type ObserverDeliveryOptions = { droppedEntriesCount?: number };

  // Performance Timeline L2 §4.3: a dropped-entry count is reported once, on first delivery.
  const droppedEntriesFor = (entryTypes: ReadonlySet<string>): number => {
    if (!entryTypes.has("resource")) return 0;
    return resourceBuffer(pageTimeline).droppedCount;
  };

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
        if (!supportedEntryTypes.includes(entryType)) return;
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
        if (supportedEntryTypes.includes(entryType)) nextTypes.add(entryType);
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
      const seen = new Set<PerformanceEntry>();
      for (const entry of pageTimeline.entries) {
        if (entry.entryType === entryType) {
          seen.add(entry);
          this._pending.push(entry);
        }
      }
      for (const entry of vitals.getBufferedEntries(entryType)) {
        const castEntry = entry as PerformanceEntry;
        if (!seen.has(castEntry)) this._pending.push(castEntry);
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
        : { droppedEntriesCount: droppedEntriesFor(this._entryTypes) };
      this._delivered = true;
      try {
        this._callback(
          new PerformanceObserverEntryList(ENTRY_LIST_TOKEN, snapshot),
          this,
          deliveryOptions,
        );
      } catch (error) {
        // A throwing observer must not become an uncaught timer error: report it to the page
        // the way a browser does, so window.onerror and error listeners still see it.
        ksInternals.reportException?.(error);
      }
    }
  }

  Object.defineProperty(PerformanceObserver, "supportedEntryTypes", {
    get(): readonly string[] {
      return supportedEntryTypes;
    },
    enumerable: false,
    configurable: true,
  });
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

  const vitals = createPerfVitalsSubsystem({
    PerformanceEntry,
    createBaseEntry: (name, entryType, startTime, duration) =>
      new PerformanceEntry(ENTRY_TOKEN, name, entryType, startTime, duration),
    appendToTimeline: (entry) => appendEntry(pageTimeline, entry as PerformanceEntry),
    notifyObservers: (entry) => notifyObservers(entry as PerformanceEntry),
    now: clock,
    isWorker,
  });
  const exposedTiming = isWorker ? timing : vitals.createPerformanceTiming(timing);
  const exposedNavigation = isWorker ? navigation : vitals.createPerformanceNavigation(navigation);

  // --- Resource Timing buffer ----------------------------------------------

  type BufferFullEventConstructor = new (type: string) => unknown;
  const bufferFullEventConstructor: BufferFullEventConstructor | null =
    host.Event ?? (typeof Event === "function" ? Event : null);

  const dispatchBufferFull = (): void => {
    if (bufferFullEventConstructor === null) return;
    const event = new bufferFullEventConstructor("resourcetimingbufferfull");
    const state = bufferFullHandlers.get(performance);
    if (state !== undefined) state.invoked = false;
    try {
      performance.dispatchEvent(event);
    } catch (error) {
      // A throwing listener must not abort the buffer drain; report it like a browser does.
      ksInternals.reportException?.(error);
    }
    // A realm whose EventTarget ignores `on<type>` properties (the page shim) still runs the
    // handler here; one whose dispatch already ran it (workerd) must not run it twice.
    if (state !== undefined && state.handler !== null && !state.invoked) {
      state.handler.call(performance, event);
    }
  };

  const pushSecondary = (buffer: ResourceBufferState, entry: PerformanceEntry): void => {
    if (buffer.secondary.length >= MAX_SECONDARY_RESOURCE_ENTRIES) {
      buffer.droppedCount++;
      return;
    }
    buffer.secondary.push(entry);
  };

  // Resource Timing §4.5 "fire a buffer full event": the handler may clear or resize the
  // buffer, so capacity is re-read after each dispatch. Entries the handler leaves no room for
  // are dropped and counted; entries appended during the callback get their own pass.
  const fireBufferFull = (timeline: PerformanceTimeline, buffer: ResourceBufferState): void => {
    try {
      for (let pass = 0; pass < MAX_BUFFER_FULL_PASSES && buffer.secondary.length > 0; pass++) {
        const batch = buffer.secondary.length;
        dispatchBufferFull();
        const capacity = Math.max(0, buffer.maxSize - buffer.currentCount);
        const moved = Math.min(capacity, buffer.secondary.length);
        for (let index = 0; index < moved; index++) {
          const entry = buffer.secondary[index];
          if (entry === undefined) continue;
          appendEntry(timeline, entry);
          buffer.currentCount++;
        }
        buffer.secondary.splice(0, moved);
        const dropped = Math.max(0, batch - moved);
        if (dropped > 0) {
          buffer.secondary.splice(0, dropped);
          buffer.droppedCount += dropped;
        }
      }
      if (buffer.secondary.length > 0) {
        buffer.droppedCount += buffer.secondary.length;
        buffer.secondary.length = 0;
      }
    } finally {
      buffer.bufferFullPending = false;
    }
  };

  const addResourceEntry = (timeline: PerformanceTimeline, entry: PerformanceEntry): void => {
    const buffer = resourceBuffer(timeline);
    if (buffer.currentCount < buffer.maxSize && !buffer.bufferFullPending) {
      appendEntry(timeline, entry);
      buffer.currentCount++;
      notifyObservers(entry);
      return;
    }
    const firstOverflow = !buffer.bufferFullPending;
    buffer.bufferFullPending = true;
    pushSecondary(buffer, entry);
    // The buffer-full task is queued before the observer flush, so droppedEntriesCount already
    // includes this entry when an observer sees its first delivery.
    if (firstOverflow) schedule(() => fireBufferFull(timeline, buffer));
    notifyObservers(entry);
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

  type BufferFullHandler = {
    handler: ((event: unknown) => void) | null;
    /** Set when the realm's own dispatch already ran the handler property for this event. */
    invoked: boolean;
  };
  const bufferFullHandlers = new WeakMap<object, BufferFullHandler>();

  type PerformanceJSON = {
    timeOrigin: number;
    timing?: Readonly<Record<string, number>>;
    navigation?: { type: number; redirectCount: number };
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
      // User Timing L3 §3.1 reserves PerformanceTiming names for Window only.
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
      const state = performanceState(this);
      clearEntries(state.timeline, "resource", undefined);
      resourceBuffer(state.timeline).currentCount = 0;
    }
    setResourceTimingBufferSize(maxSize: unknown): void {
      const state = performanceState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'setResourceTimingBufferSize' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      // WebIDL unsigned long: NaN, Infinity and -0 become 0, negatives wrap modulo 2^32.
      resourceBuffer(state.timeline).maxSize = Number(maxSize) >>> 0;
    }
    get onresourcetimingbufferfull(): ((event: unknown) => void) | null {
      performanceState(this);
      return bufferFullHandlers.get(this)?.handler ?? null;
    }
    set onresourcetimingbufferfull(handler: unknown) {
      performanceState(this);
      if (typeof handler !== "function") {
        bufferFullHandlers.set(this, { handler: null, invoked: false });
        return;
      }
      // The stored value wraps the page handler so dispatchBufferFull can tell whether the
      // realm's own dispatch already invoked it; reading the attribute still yields a function.
      const wrapped = (event: unknown): void => {
        const state = bufferFullHandlers.get(this);
        if (state !== undefined) state.invoked = true;
        handler.call(this, event);
      };
      bufferFullHandlers.set(this, { handler: wrapped, invoked: false });
    }
    get timing():
      | Readonly<Record<string, number>>
      | ReturnType<typeof vitals.createPerformanceTiming> {
      const state = performanceState(this);
      if (state.timing === timing) return exposedTiming;
      return isWorker ? state.timing : vitals.createPerformanceTiming(state.timing);
    }
    get navigation(): { type: number; redirectCount: number } {
      return exposedNavigation;
    }
    get eventCounts(): typeof vitals.eventCounts {
      performanceState(this);
      return vitals.eventCounts;
    }
    get interactionCount(): number {
      performanceState(this);
      return vitals.interactionCount;
    }
    toJSON(): PerformanceJSON {
      const state = performanceState(this);
      if (isWorker) return { timeOrigin: state.timeOrigin };
      return { timeOrigin: state.timeOrigin, timing: state.timing, navigation };
    }
    get [Symbol.toStringTag](): string {
      return "Performance";
    }
  }

  // --- WebIDL descriptor shaping -------------------------------------------

  /** WebIDL exposes interface operations and attributes as enumerable properties. */
  const exposeInterfaceMembers = (prototype: object, names: readonly string[]): void => {
    for (const name of names) {
      const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
      if (descriptor?.configurable) {
        Object.defineProperty(prototype, name, { ...descriptor, enumerable: true });
      }
    }
  };

  const setOperationLengths = (
    prototype: object,
    lengths: Readonly<Record<string, number>>,
  ): void => {
    for (const [name, length] of Object.entries(lengths)) {
      const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
      const value: unknown = descriptor?.value;
      if (typeof value !== "function") continue;
      Object.defineProperty(value, "length", { value: length, configurable: true });
    }
  };

  const setInterfaceLength = (ctor: object, length: number): void => {
    Object.defineProperty(ctor, "length", { value: length, configurable: true });
  };

  const resourceAttributes = [
    "initiatorType",
    "deliveryType",
    "nextHopProtocol",
    "workerStart",
    "redirectStart",
    "redirectEnd",
    "fetchStart",
    "domainLookupStart",
    "domainLookupEnd",
    "connectStart",
    "connectEnd",
    "secureConnectionStart",
    "requestStart",
    "finalResponseHeadersStart",
    "firstInterimResponseStart",
    "responseStart",
    "responseEnd",
    "workerRouterEvaluationStart",
    "workerCacheLookupStart",
    "workerMatchedRouterSource",
    "workerFinalRouterSource",
    "transferSize",
    "encodedBodySize",
    "decodedBodySize",
    "responseStatus",
    "renderBlockingStatus",
    "contentType",
    "contentEncoding",
  ] as const;

  const navigationAttributes = [
    "unloadEventStart",
    "unloadEventEnd",
    "domInteractive",
    "domContentLoadedEventStart",
    "domContentLoadedEventEnd",
    "domComplete",
    "loadEventStart",
    "loadEventEnd",
    "type",
    "redirectCount",
  ] as const;

  exposeInterfaceMembers(PerformanceEntry.prototype, [
    "id",
    "name",
    "entryType",
    "startTime",
    "duration",
    "navigationId",
    "toJSON",
  ]);
  exposeInterfaceMembers(PerformanceMark.prototype, ["detail", "toJSON"]);
  exposeInterfaceMembers(PerformanceMeasure.prototype, ["detail", "toJSON"]);
  exposeInterfaceMembers(PerformanceResourceTiming.prototype, [...resourceAttributes, "toJSON"]);
  exposeInterfaceMembers(PerformanceNavigationTiming.prototype, [
    ...navigationAttributes,
    "toJSON",
  ]);
  exposeInterfaceMembers(PerformanceObserverEntryList.prototype, [
    "getEntries",
    "getEntriesByType",
    "getEntriesByName",
  ]);
  exposeInterfaceMembers(Performance.prototype, [
    "timeOrigin",
    "now",
    "toJSON",
    "mark",
    "clearMarks",
    "measure",
    "clearMeasures",
    "getEntries",
    "getEntriesByType",
    "getEntriesByName",
    "clearResourceTimings",
    "setResourceTimingBufferSize",
    "onresourcetimingbufferfull",
    ...(isWorker ? [] : ["timing", "navigation", "eventCounts", "interactionCount"]),
  ]);

  const zeroArgumentOperations = { toJSON: 0 };
  setOperationLengths(PerformanceEntry.prototype, zeroArgumentOperations);
  setOperationLengths(PerformanceMark.prototype, zeroArgumentOperations);
  setOperationLengths(PerformanceMeasure.prototype, zeroArgumentOperations);
  setOperationLengths(PerformanceResourceTiming.prototype, zeroArgumentOperations);
  setOperationLengths(PerformanceNavigationTiming.prototype, zeroArgumentOperations);
  setOperationLengths(PerformanceObserverEntryList.prototype, {
    getEntries: 0,
    getEntriesByType: 1,
    getEntriesByName: 1,
  });
  setOperationLengths(Performance.prototype, {
    now: 0,
    toJSON: 0,
    mark: 1,
    measure: 1,
    clearMarks: 0,
    clearMeasures: 0,
    getEntries: 0,
    getEntriesByType: 1,
    getEntriesByName: 1,
    clearResourceTimings: 0,
    setResourceTimingBufferSize: 1,
  });

  setInterfaceLength(PerformanceEntry, 0);
  setInterfaceLength(PerformanceMark, 1);
  setInterfaceLength(PerformanceMeasure, 0);
  setInterfaceLength(PerformanceResourceTiming, 0);
  setInterfaceLength(PerformanceNavigationTiming, 0);
  setInterfaceLength(PerformanceObserverEntryList, 0);
  setInterfaceLength(PerformanceObserver, 1);
  setInterfaceLength(Performance, 0);

  // Window-only members: [Exposed=Window] PerformanceNavigationTiming, and the legacy
  // PerformanceTiming/PerformanceNavigation shortcuts on Performance.
  if (isWorker) {
    Reflect.deleteProperty(Performance.prototype, "timing");
    Reflect.deleteProperty(Performance.prototype, "navigation");
    Reflect.deleteProperty(Performance.prototype, "eventCounts");
    Reflect.deleteProperty(Performance.prototype, "interactionCount");
  }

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
    if (!isWorker) {
      appendEntry(
        frameTimeline,
        new PerformanceNavigationTiming(NAVIGATION_TIMING_TOKEN, host.navigationUrl),
      );
    }
    return new FrameScopedPerformance({
      timeOrigin: frameTimeOrigin,
      now: () => Math.max(0, hostNow() - frameClockStart),
      timing: frameTiming,
      timeline: frameTimeline,
    });
  };

  const performance = new Performance(PERFORMANCE_TOKEN);

  if (!isWorker) {
    appendEntry(
      pageTimeline,
      new PerformanceNavigationTiming(NAVIGATION_TIMING_TOKEN, host.navigationUrl),
    );
  }
  for (const resourceTiming of resourceTimings) {
    const entry = new PerformanceResourceTiming(RESOURCE_TIMING_TOKEN, {
      name: resourceTiming.name,
      startTime: nonNegative(resourceTiming.startTime),
      duration: nonNegative(resourceTiming.duration),
      initiatorType: resourceTiming.initiatorType || "script",
      nextHopProtocol: resolveNextHopProtocol(resourceTiming.name, undefined),
    });
    addResourceEntry(pageTimeline, entry);
  }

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

  publish("PerformanceEntry", PerformanceEntry);
  publish("PerformanceMark", PerformanceMark);
  publish("PerformanceMeasure", PerformanceMeasure);
  if (!isWorker) publish("PerformanceNavigationTiming", PerformanceNavigationTiming);
  publish("PerformanceResourceTiming", PerformanceResourceTiming);
  publish("PerformanceObserver", PerformanceObserver);
  publish("PerformanceObserverEntryList", PerformanceObserverEntryList);
  publish("Performance", Performance);
  publish("performance", performance);
  for (const [ifaceName, ifaceCtor] of Object.entries(vitals.interfaces)) {
    publish(ifaceName, ifaceCtor);
  }

  performanceNowImpl = clock;
  recordResourceTimingImpl = (input: ResourceTimingRecordInput): void => {
    const entryName = resolveEntryName(input.name, host.navigationUrl);
    const startTime =
      typeof input.startTime === "number" && Number.isFinite(input.startTime)
        ? Math.max(0, input.startTime)
        : clock();
    const duration =
      typeof input.duration === "number" && Number.isFinite(input.duration)
        ? Math.max(0, input.duration)
        : 0;
    addResourceEntry(
      pageTimeline,
      new PerformanceResourceTiming(RESOURCE_TIMING_TOKEN, {
        name: entryName,
        startTime,
        duration,
        initiatorType: input.initiatorType,
        deliveryType: input.deliveryType,
        nextHopProtocol: resolveNextHopProtocol(entryName, input.nextHopProtocol),
        responseStatus: input.responseStatus,
        contentType: input.contentType,
        contentEncoding: input.contentEncoding,
        transferSize: input.transferSize,
        encodedBodySize: input.encodedBodySize,
        decodedBodySize: input.decodedBodySize,
        renderBlockingStatus: input.renderBlockingStatus,
      }),
    );
  };
}
