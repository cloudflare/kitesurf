// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Performance Timeline shared by the page and worker realms: entry classes, the bounded
// timeline, marks and measures, and PerformanceObserver. Resource, navigation and paint entries
// belong to the page and stay in performance.ts.

/** The EventTarget surface `performance` inherits from its realm. */
export interface PerformanceEventTarget {
  addEventListener(type: string, listener: unknown, options?: unknown): void;
  removeEventListener(type: string, listener: unknown, options?: unknown): void;
  dispatchEvent(event: unknown): boolean;
}

/** Host services the shared timeline needs: its realm's clock, task queue and entry types. */
export interface PerformanceTimelineRealm {
  now: () => number;
  timeOrigin: number;
  schedule: (callback: () => void) => void;
  cloneDetail: (value: unknown) => unknown;
  domException: new (message: string, name: string) => Error;
  EventTarget: new () => PerformanceEventTarget;
  entryTypes: readonly string[];
  /** Reports an observer's exception to the realm's error event. */
  reportException?: (error: unknown) => void;
  /** Legacy PerformanceTiming record mark names resolve against; absent outside the page. */
  timing?: Record<string, number>;
}

/** The 21 legacy PerformanceTiming attributes, in navigation-timing.idl order. */
export const TIMING_ATTRIBUTES: readonly string[] = Object.freeze([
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

// Names reserved by the legacy PerformanceTiming interface: a mark may not use them, and
// measure() reads them as timestamps instead of mark names.
const NAVIGATION_TIMING_MARKS: ReadonlySet<string> = new Set(TIMING_ATTRIBUTES);

// Entry attributes in WebIDL order: one table drives the prototype getters, the entry record
// and toJSON.
const ENTRY_ATTRIBUTES = [
  "id",
  "name",
  "entryType",
  "startTime",
  "duration",
  "navigationId",
] as const;

/** Resource Timing §4.5 default primary buffer size. */
const DEFAULT_RESOURCE_TIMING_BUFFER_SIZE = 250;

type PerformanceEntryRecord = Record<(typeof ENTRY_ATTRIBUTES)[number], string | number>;

export const nonNegative = (value: number | undefined): number =>
  typeof value === "number" && Number.isFinite(value) ? Math.max(0, value) : 0;

/** WebIDL brand check: every attribute and operation throws on a foreign receiver. */
export const brand = <T>(records: WeakMap<object, T>, receiver: unknown): T => {
  const record = records.get(receiver as object);
  if (record === undefined) throw new TypeError("Illegal invocation");
  return record;
};

/** Defines one enumerable brand-checked getter per attribute, read from its record. */
export const defineAttributes = <T extends object>(
  prototype: object,
  attributes: readonly string[],
  records: WeakMap<object, T>,
  read: (record: T, attribute: string) => unknown = (record, attribute) =>
    Reflect.get(record, attribute),
): void => {
  for (const attribute of attributes) {
    const getter = function (this: unknown): unknown {
      return read(brand(records, this), attribute);
    };
    Object.defineProperty(getter, "name", { configurable: true, value: `get ${attribute}` });
    Object.defineProperty(prototype, attribute, {
      configurable: true,
      enumerable: true,
      get: getter,
    });
  }
};

/** Serializes the named attributes of a record in order. */
export const pick = (record: object, attributes: readonly string[]): Record<string, unknown> => {
  const json: Record<string, unknown> = {};
  for (const attribute of attributes) json[attribute] = Reflect.get(record, attribute);
  return json;
};

/** Shapes one interface object: WebIDL length, enumerable prototype members, same realm. */
export const shapeInterface = (ctor: { prototype: object }, length: number): void => {
  Object.defineProperty(ctor, "length", { value: length, configurable: true });
  // WebIDL exposes every operation and attribute as an enumerable property.
  for (const name of Object.getOwnPropertyNames(ctor.prototype)) {
    if (name === "constructor") continue;
    const descriptor = Object.getOwnPropertyDescriptor(ctor.prototype, name);
    if (descriptor?.configurable) {
      Object.defineProperty(ctor.prototype, name, { ...descriptor, enumerable: true });
    }
  }
};

function createTimelineCore(global: object, realm: PerformanceTimelineRealm) {
  const { now: clock, timeOrigin, schedule, domException, timing: legacyTiming } = realm;
  const cloneDetail = (value: unknown): unknown =>
    value === undefined ? null : realm.cloneDetail(value);

  const entryRecords = new WeakMap<object, PerformanceEntryRecord>();
  let nextEntryId = 1;

  const ENTRY_TOKEN = Symbol("kitesurf-performance-entry-token");
  class PerformanceEntry {
    // The attributes are brand-checked prototype getters installed right below.
    declare readonly id: number;
    declare readonly name: string;
    declare readonly entryType: string;
    declare readonly startTime: number;
    declare readonly duration: number;
    declare readonly navigationId: number;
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
        navigationId: 1,
      });
    }
    toJSON(): Record<string, unknown> {
      return pick(brand(entryRecords, this), ENTRY_ATTRIBUTES);
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceEntry";
    }
  }
  defineAttributes(PerformanceEntry.prototype, ENTRY_ATTRIBUTES, entryRecords);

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
      return brand(markDetails, this) ?? null;
    }
    toJSON(): Record<string, unknown> {
      return { ...super.toJSON(), detail: this.detail };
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
      return brand(measureDetails, this) ?? null;
    }
    toJSON(): Record<string, unknown> {
      return { ...super.toJSON(), detail: this.detail };
    }
    get [Symbol.toStringTag](): string {
      return "PerformanceMeasure";
    }
  }

  // Each Performance instance owns a timeline: the main document and every child frame keep
  // separate entries. Marks and measures append here; observers read the main timeline for
  // buffered delivery.
  type PerformanceTimeline = {
    entries: PerformanceEntry[];
    /** Sorted view kept in sync while appends stay in time order; null when it must rebuild. */
    sorted: PerformanceEntry[] | null;
    /** startTime of the last entry in `sorted`, or -Infinity while `sorted` is null. */
    sortedMaxStartTime: number;
    /** Resource Timing §4.5 primary buffer budget and overflow queue. */
    resourceBuffer: {
      maxSize: number;
      /** Count of "resource" entries in the primary timeline. */
      currentCount: number;
      secondary: PerformanceEntry[];
      bufferFullPending: boolean;
      /** Cumulative entries dropped from the primary buffer; clearResourceTimings keeps it. */
      droppedCount: number;
    };
  };

  const createTimeline = (): PerformanceTimeline => ({
    entries: [],
    sorted: [],
    sortedMaxStartTime: -Infinity,
    resourceBuffer: {
      maxSize: DEFAULT_RESOURCE_TIMING_BUFFER_SIZE,
      currentCount: 0,
      secondary: [],
      bufferFullPending: false,
      droppedCount: 0,
    },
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

  const mainTimeline = createTimeline();

  const findMark = (timeline: PerformanceTimeline, markName: string): PerformanceEntry | null => {
    const timelineEntries = timeline.entries;
    for (let index = timelineEntries.length - 1; index >= 0; index--) {
      const entry = timelineEntries[index];
      if (entry.entryType === "mark" && entry.name === markName) return entry;
    }
    return null;
  };

  // Resolves a positional mark argument (or a PerformanceMeasureOptions
  // `start`/`end` string) to a timeline timestamp. Only the page has a legacy
  // PerformanceTiming record to read the reserved names from.
  const resolveMarkName = (
    markName: string,
    timeline: PerformanceTimeline,
    receiverTiming: Readonly<Record<string, number>> | null,
  ): number => {
    const mark = findMark(timeline, markName);
    if (mark) return mark.startTime;
    if (receiverTiming !== null && NAVIGATION_TIMING_MARKS.has(markName)) {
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
    receiverTiming: Readonly<Record<string, number>> | null,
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

  class PerformanceObserverEntryList {
    constructor(token: unknown, entries: readonly PerformanceEntry[]) {
      if (token !== ENTRY_LIST_TOKEN) throw new TypeError("Illegal constructor");
      entryListRecords.set(this, entries);
    }
    getEntries(): PerformanceEntry[] {
      return brand(entryListRecords, this).slice();
    }
    getEntriesByType(entryType: unknown): PerformanceEntry[] {
      const wanted = String(entryType);
      return brand(entryListRecords, this).filter((entry) => entry.entryType === wanted);
    }
    getEntriesByName(name: unknown, entryType?: unknown): PerformanceEntry[] {
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return brand(entryListRecords, this).filter(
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
  const droppedEntriesFor = (entryTypes: ReadonlySet<string>): number =>
    entryTypes.has("resource") ? mainTimeline.resourceBuffer.droppedCount : 0;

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
        if (!realm.entryTypes.includes(entryType)) return;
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
        if (realm.entryTypes.includes(entryType)) nextTypes.add(entryType);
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
      for (const entry of mainTimeline.entries) {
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
        : { droppedEntriesCount: droppedEntriesFor(this._entryTypes) };
      this._delivered = true;
      try {
        this._callback(
          new PerformanceObserverEntryList(ENTRY_LIST_TOKEN, snapshot),
          this,
          deliveryOptions,
        );
      } catch (error) {
        // A throwing observer must not become an uncaught timer error: report it to the realm
        // the way a browser does, so error listeners still see it.
        realm.reportException?.(error);
      }
    }
  }

  Object.defineProperty(PerformanceObserver, "supportedEntryTypes", {
    get(): readonly string[] {
      return realm.entryTypes;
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

  // Performance is an EventTarget in every realm, so instanceof and listener registration
  // behave like a browser's; the token keeps script code from constructing one.
  const PERFORMANCE_TOKEN = Symbol("kitesurf-performance-token");
  type PerformanceClock = {
    timeOrigin: number;
    now: () => number;
    timing: Record<string, number> | null;
    timeline: PerformanceTimeline;
  };
  const performanceClocks = new WeakMap<object, PerformanceClock>();
  const performanceState = (receiver: unknown): PerformanceClock =>
    brand(performanceClocks, receiver);

  class Performance extends realm.EventTarget {
    constructor(token?: unknown, frameClock?: PerformanceClock) {
      super();
      if (token !== PERFORMANCE_TOKEN) throw new TypeError("Illegal constructor");
      performanceClocks.set(
        this,
        frameClock ?? {
          timeOrigin,
          now: clock,
          timing: legacyTiming ?? null,
          timeline: mainTimeline,
        },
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
    get [Symbol.toStringTag](): string {
      return "Performance";
    }
  }

  for (const [name, value, length] of [
    ["PerformanceEntry", PerformanceEntry, 0],
    ["PerformanceMark", PerformanceMark, 1],
    ["PerformanceMeasure", PerformanceMeasure, 0],
    ["PerformanceObserver", PerformanceObserver, 1],
    ["PerformanceObserverEntryList", PerformanceObserverEntryList, 0],
    ["Performance", Performance, 0],
  ] as const) {
    publishGlobal(global, name, value);
    shapeInterface(value, length);
  }

  return {
    PerformanceEntry,
    Performance,
    entryToken: ENTRY_TOKEN,
    performanceToken: PERFORMANCE_TOKEN,
    performanceState,
    timeline: mainTimeline,
    createTimeline,
    appendEntry,
    clearEntries,
    notifyObservers,
  };
}

/** The shared timeline pieces a realm installs; realm-only classes extend them. */
export type PerformanceTimelineCore = ReturnType<typeof createTimelineCore>;

/** Publishes a global, falling back to defineProperty on a read-only realm object. */
export function publishGlobal(global: object, name: string, value: unknown): void {
  if (Reflect.set(global, name, value)) return;
  try {
    Object.defineProperty(global, name, {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  } catch {}
}

// Installs the shared interface objects; the caller publishes `performance` and its own classes.
export function installPerformanceTimeline(
  global: object,
  realm: PerformanceTimelineRealm,
): PerformanceTimelineCore {
  return createTimelineCore(global, realm);
}
