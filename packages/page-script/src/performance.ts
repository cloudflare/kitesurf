// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The page's Resource Timing, Navigation Timing and legacy PerformanceTiming surface over the
// shared Performance Timeline: the resource buffer, the navigation entry and document milestones.

import { ksInternals } from "./internals.ts";
import {
  brand,
  defineAttributes,
  installPerformanceTimeline as installSharedPerformanceTimeline,
  nonNegative,
  pick,
  publishGlobal,
  shapeInterface,
  TIMING_ATTRIBUTES,
  type PerformanceEventTarget,
} from "./performance-timeline.ts";

/** Entry types this implementation can produce or observe. */
const SUPPORTED_ENTRY_TYPES: readonly string[] = Object.freeze([
  "mark",
  "measure",
  "navigation",
  "resource",
]);

const RESOURCE_ATTRIBUTES: readonly string[] = [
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
];
const NAVIGATION_ATTRIBUTES = [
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

/** The secondary buffer is bounded so a page that never clears cannot grow memory forever. */
const MAX_SECONDARY_RESOURCE_ENTRIES = 10_000;
/** A buffer-full handler that keeps appending entries must not spin the drain loop. */
const MAX_BUFFER_FULL_PASSES = 100;
/** Rough protocol overhead added to encodedBodySize when transferSize is not supplied. */
const TRANSFER_OVERHEAD_BYTES = 300;
/** Legacy PerformanceNavigation constants, pinned on the constructor and its prototype. */
const NAVIGATION_TYPE_CONSTANTS: ReadonlyArray<readonly [string, number]> = [
  ["TYPE_NAVIGATE", 0],
  ["TYPE_RELOAD", 1],
  ["TYPE_BACK_FORWARD", 2],
  ["TYPE_RESERVED", 255],
];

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

/** A brand-checked legacy PerformanceTiming view over a live timing record. */
export interface PerformanceTimingView {
  toJSON(): Record<string, number>;
}

/** The frame-scoped subset of Performance that index.ts installs on a child window. */
export interface FramePerformance {
  readonly timeOrigin: number;
  now(): number;
  readonly timing: Readonly<Record<string, number>> | PerformanceTimingView;
  /** Records the child document's load event on its own legacy timing object. */
  __ksMarkLoadEvent(): void;
}

type ResourceTimingRecord = ReturnType<typeof createResourceRecord>;

type NavigationTimingRecord = Record<(typeof NAVIGATION_ATTRIBUTES)[number], string | number>;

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

// Every milestone is derived from fetchStart so the Resource Timing §4.4 ordering
// (startTime <= fetchStart <= ... <= responseEnd) holds for every entry.
function createResourceRecord(init: ResourceTimingInit) {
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

const NETWORK_PROTOCOLS: ReadonlySet<string> = new Set(["http:", "https:"]);

/** Parses a resource URL once, for both the entry name and its nextHopProtocol. */
function resolveResourceUrl(name: string, baseUrl: string): URL | null {
  try {
    return new URL(name, baseUrl || undefined);
  } catch {
    return null;
  }
}

// resource-timing/test_resource_timing.js requires a non-empty nextHopProtocol for http(s).
function nextHopProtocolFor(url: URL | null, supplied: string | undefined): string {
  if (supplied !== undefined && supplied !== "") return supplied;
  return url !== null && NETWORK_PROTOCOLS.has(url.protocol) ? "http/1.1" : "";
}

// Installs the page Performance Timeline: the shared classes plus the resource, navigation and
// legacy timing views.
export function installPerformanceTimeline(
  pageGlobal: object,
  host: PerformanceTimelineHost,
  resourceTimings: readonly ResourceTimingSeed[] = [],
): void {
  const { now: hostNow, timeOrigin: hostTimeOrigin, schedule } = host;
  // workerd reports timeOrigin 0 and an epoch-based now(); anchor one page clock at install so
  // now() is elapsed time and timeOrigin is a non-zero epoch timestamp.
  const pageTimeOrigin = hostTimeOrigin > 0 ? hostTimeOrigin : Date.now();
  // rAF callbacks and document timelines read this so they share performance.now()'s base.
  ksInternals.pageTimeOriginMs = pageTimeOrigin;
  const clock = (): number =>
    hostTimeOrigin > 0 ? hostNow() : Math.max(0, hostNow() - pageTimeOrigin);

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

  const core = installSharedPerformanceTimeline(pageGlobal, {
    ...host,
    now: clock,
    timeOrigin: pageTimeOrigin,
    reportException: (error) => ksInternals.reportException?.(error),
    entryTypes: SUPPORTED_ENTRY_TYPES,
    timing,
  });
  const pageTimeline = core.timeline;

  const resourceRecords = new WeakMap<object, ResourceTimingRecord>();
  const RESOURCE_TIMING_TOKEN = Symbol("kitesurf-performance-resource-timing-token");

  class PerformanceResourceTiming extends core.PerformanceEntry {
    constructor(token: unknown, init: ResourceTimingInit) {
      if (token !== RESOURCE_TIMING_TOKEN) throw new TypeError("Illegal constructor");
      super(
        core.entryToken,
        init.name,
        init.entryType ?? "resource",
        nonNegative(init.startTime),
        nonNegative(init.duration),
      );
      resourceRecords.set(this, createResourceRecord(init));
    }
    toJSON(): Record<string, unknown> {
      return { ...super.toJSON(), ...pick(brand(resourceRecords, this), RESOURCE_ATTRIBUTES) };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceResourceTiming";
    }
  }
  defineAttributes(PerformanceResourceTiming.prototype, RESOURCE_ATTRIBUTES, resourceRecords);

  const navigationRecords = new WeakMap<object, NavigationTimingRecord>();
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
    toJSON(): Record<string, unknown> {
      return { ...super.toJSON(), ...pick(brand(navigationRecords, this), NAVIGATION_ATTRIBUTES) };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceNavigationTiming";
    }
  }
  defineAttributes(PerformanceNavigationTiming.prototype, NAVIGATION_ATTRIBUTES, navigationRecords);

  // The brand-checked views performance.timing and performance.navigation expose; both read
  // the live legacy records above so document milestones stay visible through them.
  const timingRecords = new WeakMap<object, Readonly<Record<string, number>>>();
  const TIMING_TOKEN = Symbol("kitesurf-performance-timing-token");
  class PerformanceTiming {
    constructor(token: unknown, backing: Readonly<Record<string, number>>) {
      if (token !== TIMING_TOKEN) throw new TypeError("Illegal constructor");
      timingRecords.set(this, backing);
    }
    toJSON(): Record<string, number> {
      const backing = brand(timingRecords, this);
      const json: Record<string, number> = {};
      for (const attribute of TIMING_ATTRIBUTES) json[attribute] = backing[attribute] ?? 0;
      return json;
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceTiming";
    }
  }
  defineAttributes(
    PerformanceTiming.prototype,
    TIMING_ATTRIBUTES,
    timingRecords,
    (backing, attribute) => backing[attribute] ?? 0,
  );

  const legacyNavigationRecords = new WeakMap<object, { type: number; redirectCount: number }>();
  const NAVIGATION_TOKEN = Symbol("kitesurf-performance-navigation-token");
  class PerformanceNavigation {
    constructor(token: unknown, backing: { type: number; redirectCount: number }) {
      if (token !== NAVIGATION_TOKEN) throw new TypeError("Illegal constructor");
      legacyNavigationRecords.set(this, backing);
    }
    get type(): number {
      return brand(legacyNavigationRecords, this).type;
    }
    get redirectCount(): number {
      return nonNegative(brand(legacyNavigationRecords, this).redirectCount);
    }
    toJSON(): { type: number; redirectCount: number } {
      const backing = brand(legacyNavigationRecords, this);
      return { type: backing.type, redirectCount: nonNegative(backing.redirectCount) };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceNavigation";
    }
  }
  for (const [constant, value] of NAVIGATION_TYPE_CONSTANTS) {
    for (const target of [PerformanceNavigation, PerformanceNavigation.prototype]) {
      Object.defineProperty(target, constant, {
        value,
        writable: false,
        enumerable: true,
        configurable: false,
      });
    }
  }

  const exposedTiming = new PerformanceTiming(TIMING_TOKEN, timing);
  const exposedNavigation = new PerformanceNavigation(NAVIGATION_TOKEN, navigation);

  // --- Resource Timing buffer ----------------------------------------------

  const bufferFullEventConstructor: (new (type: string) => unknown) | null =
    host.Event ?? (typeof Event === "function" ? Event : null);

  // The stored handler wraps the page one, plus whether this dispatch already ran it.
  const bufferFullHandlers = new WeakMap<
    object,
    { handler: ((event: unknown) => void) | null; invoked: boolean }
  >();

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

  // Resource Timing §4.5 "fire a buffer full event": the handler may clear or resize the
  // buffer, so capacity is re-read after each dispatch. Entries the handler leaves no room for
  // are dropped and counted; entries appended during the callback get their own pass.
  const fireBufferFull = (): void => {
    const buffer = pageTimeline.resourceBuffer;
    try {
      for (let pass = 0; pass < MAX_BUFFER_FULL_PASSES && buffer.secondary.length > 0; pass++) {
        const batch = buffer.secondary.length;
        dispatchBufferFull();
        const capacity = Math.max(0, buffer.maxSize - buffer.currentCount);
        const moved = Math.min(capacity, buffer.secondary.length);
        for (const entry of buffer.secondary.splice(0, moved)) {
          core.appendEntry(pageTimeline, entry);
          buffer.currentCount++;
        }
        const dropped = Math.max(0, batch - moved);
        buffer.secondary.splice(0, dropped);
        buffer.droppedCount += dropped;
      }
      if (buffer.secondary.length > 0) {
        buffer.droppedCount += buffer.secondary.length;
        buffer.secondary.length = 0;
      }
    } finally {
      buffer.bufferFullPending = false;
    }
  };

  const addResourceEntry = (entry: PerformanceResourceTiming): void => {
    const buffer = pageTimeline.resourceBuffer;
    if (buffer.currentCount < buffer.maxSize && !buffer.bufferFullPending) {
      core.appendEntry(pageTimeline, entry);
      buffer.currentCount++;
      core.notifyObservers(entry);
      return;
    }
    const firstOverflow = !buffer.bufferFullPending;
    buffer.bufferFullPending = true;
    if (buffer.secondary.length >= MAX_SECONDARY_RESOURCE_ENTRIES) {
      buffer.droppedCount++;
    } else {
      buffer.secondary.push(entry);
    }
    // The buffer-full task is queued before the observer flush, so droppedEntriesCount already
    // includes this entry when an observer sees its first delivery.
    if (firstOverflow) schedule(() => fireBufferFull());
    core.notifyObservers(entry);
  };

  // --- Performance ----------------------------------------------------------

  // The page's Performance members are copied onto the shared prototype, so Performance keeps
  // one prototype with every member own and its chain still ending at EventTarget.prototype.
  class PagePerformanceMembers {
    clearResourceTimings(): void {
      const state = core.performanceState(this);
      core.clearEntries(state.timeline, "resource", undefined);
      state.timeline.resourceBuffer.currentCount = 0;
    }
    setResourceTimingBufferSize(maxSize: unknown): void {
      const state = core.performanceState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'setResourceTimingBufferSize' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      // WebIDL unsigned long: NaN, Infinity and -0 become 0, negatives wrap modulo 2^32.
      state.timeline.resourceBuffer.maxSize = Number(maxSize) >>> 0;
    }
    get onresourcetimingbufferfull(): ((event: unknown) => void) | null {
      core.performanceState(this);
      return bufferFullHandlers.get(this)?.handler ?? null;
    }
    set onresourcetimingbufferfull(handler: unknown) {
      core.performanceState(this);
      // The stored value wraps the page handler so dispatchBufferFull can tell whether the
      // realm's own dispatch already invoked it; reading the attribute still yields a function.
      const wrapped =
        typeof handler === "function"
          ? (event: unknown): void => {
              const state = bufferFullHandlers.get(this);
              if (state !== undefined) state.invoked = true;
              handler.call(this, event);
            }
          : null;
      bufferFullHandlers.set(this, { handler: wrapped, invoked: false });
    }
    get timing(): Readonly<Record<string, number>> | PerformanceTimingView {
      const state = core.performanceState(this);
      if (state.timing === null || state.timing === timing) return exposedTiming;
      return new PerformanceTiming(TIMING_TOKEN, state.timing);
    }
    get navigation(): { type: number; redirectCount: number } {
      return exposedNavigation;
    }
    toJSON(): {
      timeOrigin: number;
      timing: Readonly<Record<string, number>>;
      navigation: { type: number; redirectCount: number };
    } {
      const state = core.performanceState(this);
      return { timeOrigin: state.timeOrigin, timing: state.timing ?? timing, navigation };
    }
  }
  const Performance = core.Performance;
  for (const [name, descriptor] of Object.entries(
    Object.getOwnPropertyDescriptors(PagePerformanceMembers.prototype),
  )) {
    if (name !== "constructor") Object.defineProperty(Performance.prototype, name, descriptor);
  }

  // --- WebIDL descriptor shaping -------------------------------------------
  // The entry constructors take internal arguments, so their length is pinned to 0.

  shapeInterface(PerformanceResourceTiming, 0);
  shapeInterface(PerformanceNavigationTiming, 0);
  shapeInterface(Performance, 0);
  shapeInterface(PerformanceTiming, 0);
  shapeInterface(PerformanceNavigation, 0);

  // A frame's performance keeps its own time origin, legacy timing and timeline, but shares the
  // page realm's Performance class so instanceof and listener registration keep working.
  class FrameScopedPerformance extends Performance {
    // The page's timing getter is installed on Performance.prototype at runtime.
    declare readonly timing: Readonly<Record<string, number>> | PerformanceTimingView;
    #frameTiming: Record<string, number>;
    constructor(frameClock: ReturnType<typeof core.performanceState>) {
      super(core.performanceToken, frameClock);
      this.#frameTiming = frameClock.timing ?? timing;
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
    const frameTimeline = core.createTimeline();
    core.appendEntry(
      frameTimeline,
      new PerformanceNavigationTiming(NAVIGATION_TIMING_TOKEN, host.navigationUrl),
    );
    return new FrameScopedPerformance({
      timeOrigin: frameTimeOrigin,
      now: () => Math.max(0, hostNow() - frameClockStart),
      timing: frameTiming,
      timeline: frameTimeline,
    });
  };

  const performance = new Performance(core.performanceToken);

  // Seeded entries are appended straight to the timeline: they are not observed requests, so
  // they neither count against the resource buffer nor fire resourcetimingbufferfull. A bad seed
  // or entry must not abort the install and leave the page without a performance object.
  try {
    core.appendEntry(
      pageTimeline,
      new PerformanceNavigationTiming(NAVIGATION_TIMING_TOKEN, host.navigationUrl),
    );
  } catch {}
  for (const resourceTiming of resourceTimings) {
    try {
      core.appendEntry(
        pageTimeline,
        new PerformanceResourceTiming(RESOURCE_TIMING_TOKEN, {
          name: resourceTiming.name,
          startTime: nonNegative(resourceTiming.startTime),
          duration: nonNegative(resourceTiming.duration),
          initiatorType: resourceTiming.initiatorType || "script",
          nextHopProtocol: nextHopProtocolFor(
            resolveResourceUrl(resourceTiming.name, ""),
            undefined,
          ),
        }),
      );
    } catch {}
  }

  publishGlobal(pageGlobal, "PerformanceNavigationTiming", PerformanceNavigationTiming);
  publishGlobal(pageGlobal, "PerformanceResourceTiming", PerformanceResourceTiming);
  publishGlobal(pageGlobal, "Performance", Performance);
  publishGlobal(pageGlobal, "performance", performance);
  publishGlobal(pageGlobal, "PerformanceTiming", PerformanceTiming);
  publishGlobal(pageGlobal, "PerformanceNavigation", PerformanceNavigation);

  performanceNowImpl = clock;
  recordResourceTimingImpl = (input: ResourceTimingRecordInput): void => {
    const url = resolveResourceUrl(input.name, host.navigationUrl);
    const startTime = Number.isFinite(input.startTime) ? nonNegative(input.startTime) : clock();
    const duration = nonNegative(input.duration);
    addResourceEntry(
      new PerformanceResourceTiming(RESOURCE_TIMING_TOKEN, {
        name: url === null ? input.name : url.href,
        startTime,
        duration,
        initiatorType: input.initiatorType,
        deliveryType: input.deliveryType,
        nextHopProtocol: nextHopProtocolFor(url, input.nextHopProtocol),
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
