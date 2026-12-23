// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Track 18: the Performance Timeline WebIDL shape, worker parity, the Resource Timing buffer
// state machine and the runtime recordResourceTiming hook. page-script loads through
// vi.importActual so engine's tsconfig never type-checks it.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface EventTargetLike {
  addEventListener(type: string, listener: unknown, options?: unknown): void;
  removeEventListener(type: string, listener: unknown, options?: unknown): void;
  dispatchEvent(event: unknown): boolean;
}

interface HostLike {
  now(): number;
  timeOrigin: number;
  schedule(callback: () => void): void;
  cloneDetail(value: unknown): unknown;
  domException: new (message: string, name: string) => Error;
  navigationUrl: string;
  EventTarget: new () => EventTargetLike;
  Event?: new (type: string) => unknown;
  isWorker?: boolean;
}

interface PerformanceEntryView {
  readonly id: number;
  readonly name: string;
  readonly entryType: string;
  readonly startTime: number;
  readonly duration: number;
  readonly navigationId: number;
  toJSON(): Record<string, unknown>;
}

interface ResourceTimingView extends PerformanceEntryView {
  readonly initiatorType: string;
  readonly deliveryType: string;
  readonly nextHopProtocol: string;
  readonly workerStart: number;
  readonly redirectStart: number;
  readonly redirectEnd: number;
  readonly fetchStart: number;
  readonly domainLookupStart: number;
  readonly domainLookupEnd: number;
  readonly connectStart: number;
  readonly connectEnd: number;
  readonly secureConnectionStart: number;
  readonly requestStart: number;
  readonly finalResponseHeadersStart: number;
  readonly firstInterimResponseStart: number;
  readonly responseStart: number;
  readonly responseEnd: number;
  readonly workerRouterEvaluationStart: number;
  readonly workerCacheLookupStart: number;
  readonly workerMatchedRouterSource: string;
  readonly workerFinalRouterSource: string;
  readonly transferSize: number;
  readonly encodedBodySize: number;
  readonly decodedBodySize: number;
  readonly responseStatus: number;
  readonly renderBlockingStatus: string;
  readonly contentType: string;
  readonly contentEncoding: string;
}

interface PerformanceView {
  readonly timeOrigin: number;
  now(): number;
  mark(name: string, options?: unknown): PerformanceEntryView;
  measure(name: string, startOrOptions?: unknown, endMark?: unknown): PerformanceEntryView;
  getEntries(): PerformanceEntryView[];
  getEntriesByType(entryType: string): PerformanceEntryView[];
  getEntriesByName(name: string, entryType?: string): PerformanceEntryView[];
  clearMarks(name?: string): void;
  clearMeasures(name?: string): void;
  clearResourceTimings(): void;
  setResourceTimingBufferSize(maxSize: number): void;
  onresourcetimingbufferfull: ((event: unknown) => void) | null;
  toJSON(): Record<string, unknown>;
}

interface ObserverEntryListView {
  getEntries(): PerformanceEntryView[];
  getEntriesByType(entryType: string): PerformanceEntryView[];
  getEntriesByName(name: string, entryType?: string): PerformanceEntryView[];
}

interface ObserverView {
  observe(init: unknown): void;
  disconnect(): void;
  takeRecords(): PerformanceEntryView[];
}

interface Delivery {
  entries: PerformanceEntryView[];
  droppedEntriesCount: number | undefined;
}

interface Realm {
  global: Record<string, unknown>;
  performance: PerformanceView;
  advance(ms: number): void;
  flush(): void;
}

// A realm whose EventTarget only runs addEventListener listeners, like the page shim: dispatch
// must not read the `on<type>` property, so the handler has to be invoked explicitly.
class ManualEventTarget implements EventTargetLike {
  #listeners = new Map<string, Set<(event: unknown) => void>>();

  addEventListener(type: string, listener: unknown): void {
    if (!isEventListener(listener)) return;
    let listeners = this.#listeners.get(type);
    if (listeners === undefined) {
      listeners = new Set();
      this.#listeners.set(type, listeners);
    }
    listeners.add(listener);
  }

  removeEventListener(type: string, listener: unknown): void {
    if (!isEventListener(listener)) return;
    this.#listeners.get(type)?.delete(listener);
  }

  dispatchEvent(event: unknown): boolean {
    if (typeof event !== "object" || event === null) return true;
    const type = String(Reflect.get(event, "type"));
    for (const listener of this.#listeners.get(type) ?? []) listener(event);
    return true;
  }
}

function isEventListener(value: unknown): value is (event: unknown) => void {
  return typeof value === "function";
}

interface ResourceTimingInput {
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

interface ResourceTimingSeedLike {
  name: string;
  startTime?: number;
  duration?: number;
  initiatorType?: string;
}

interface ResourceTimingModule {
  installPerformanceTimeline(
    global: object,
    host: HostLike,
    seeds?: readonly ResourceTimingSeedLike[],
  ): void;
  recordResourceTiming(input: ResourceTimingInput): void;
  currentPerformanceNow(): number;
}

const ENTRY_ATTRIBUTES = [
  "id",
  "name",
  "entryType",
  "startTime",
  "duration",
  "navigationId",
] as const;

const RESOURCE_ATTRIBUTES = [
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

const TIMING_MILESTONES = [
  "startTime",
  "fetchStart",
  "domainLookupStart",
  "domainLookupEnd",
  "connectStart",
  "connectEnd",
  "requestStart",
  "finalResponseHeadersStart",
  "responseStart",
  "responseEnd",
] as const;

const NON_CONSTRUCTIBLE_INTERFACES = [
  "PerformanceEntry",
  "PerformanceMeasure",
  "PerformanceResourceTiming",
  "PerformanceNavigationTiming",
  "PerformanceObserverEntryList",
  "Performance",
] as const;

let pageScript: ResourceTimingModule;

beforeAll(async () => {
  pageScript = await vi.importActual<ResourceTimingModule>("../../page-script/src/performance.ts");
}, 30_000);

function installRealm(options: {
  isWorker: boolean;
  eventTarget?: new () => EventTargetLike;
}): Realm {
  const tasks: Array<() => void> = [];
  let currentNow = 0;
  const pageGlobal: Record<string, unknown> = {};
  pageScript.installPerformanceTimeline(pageGlobal, {
    now: () => currentNow,
    timeOrigin: 1000,
    schedule: (callback) => {
      tasks.push(callback);
    },
    cloneDetail: (value) => structuredClone(value),
    domException: DOMException,
    navigationUrl: "https://page.test/",
    EventTarget: options.eventTarget ?? EventTarget,
    Event,
    isWorker: options.isWorker,
  });
  return {
    global: pageGlobal,
    performance: pageGlobal.performance as PerformanceView,
    advance: (ms) => {
      currentNow += ms;
    },
    flush: () => {
      while (tasks.length > 0) {
        const task = tasks.shift();
        task?.();
      }
    },
  };
}

function interfaceObject(realm: Realm, name: string): Function {
  const value = realm.global[name];
  if (typeof value !== "function") throw new Error(`${name} is not a published interface object`);
  return value;
}

function accessor(prototype: object, name: string): PropertyDescriptor {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
  if (descriptor === undefined) throw new Error(`${name} has no own descriptor`);
  return descriptor;
}

function getterOf(prototype: object, name: string): (this: unknown) => unknown {
  const get = accessor(prototype, name).get;
  if (get === undefined) throw new Error(`${name} has no getter`);
  return get;
}

function observe(realm: Realm, init: unknown): Delivery[] {
  const deliveries: Delivery[] = [];
  const callback = (
    list: ObserverEntryListView,
    _observer: unknown,
    options: { droppedEntriesCount?: number },
  ): void => {
    deliveries.push({
      entries: list.getEntries(),
      droppedEntriesCount: options.droppedEntriesCount,
    });
  };
  const observer = Reflect.construct(interfaceObject(realm, "PerformanceObserver"), [
    callback,
  ]) as ObserverView;
  observer.observe(init);
  return deliveries;
}

function record(realm: Realm, name: string, startTime: number): void {
  pageScript.recordResourceTiming({ name, initiatorType: "img", startTime, duration: 5 });
}

describe("Performance Timeline WebIDL shape", () => {
  for (const isWorker of [false, true]) {
    it(`exposes PerformanceEntry attributes as brand-checked prototype getters (worker: ${isWorker})`, () => {
      const realm = installRealm({ isWorker });
      const prototype: object = interfaceObject(realm, "PerformanceEntry").prototype;
      for (const name of ENTRY_ATTRIBUTES) {
        const descriptor = accessor(prototype, name);
        expect(typeof descriptor.get, name).toBe("function");
        expect(descriptor.enumerable, name).toBe(true);
        expect(descriptor.configurable, name).toBe(true);
      }
      expect(() => getterOf(prototype, "name").call({})).toThrowError(/Illegal invocation/);
    });
  }

  it("throws Illegal constructor and reports length 0 for every non-constructible interface", () => {
    const realm = installRealm({ isWorker: false });
    for (const name of NON_CONSTRUCTIBLE_INTERFACES) {
      const ctor = interfaceObject(realm, name);
      expect(ctor.length, name).toBe(0);
      expect(() => Reflect.construct(ctor, []), name).toThrow(TypeError);
      expect(() => Reflect.construct(ctor, []), name).toThrowError(/Illegal constructor/);
    }
    expect(interfaceObject(realm, "PerformanceMark").length).toBe(1);
    expect(interfaceObject(realm, "PerformanceObserver").length).toBe(1);
  });

  it("parents PerformanceNavigationTiming on PerformanceResourceTiming", () => {
    const realm = installRealm({ isWorker: false });
    const resource = interfaceObject(realm, "PerformanceResourceTiming");
    const navigation = interfaceObject(realm, "PerformanceNavigationTiming");
    expect(navigation.prototype instanceof resource).toBe(true);
    const prototype: object = navigation.prototype;
    for (const name of [
      "unloadEventStart",
      "domComplete",
      "loadEventEnd",
      "type",
      "redirectCount",
    ]) {
      expect(typeof accessor(prototype, name).get, name).toBe("function");
    }
  });

  it("exposes all 28 Resource Timing attributes and serializes every key", () => {
    const realm = installRealm({ isWorker: false });
    const prototype: object = interfaceObject(realm, "PerformanceResourceTiming").prototype;
    expect(RESOURCE_ATTRIBUTES.length).toBe(28);
    for (const name of RESOURCE_ATTRIBUTES) {
      const descriptor = accessor(prototype, name);
      expect(typeof descriptor.get, name).toBe("function");
      expect(descriptor.enumerable, name).toBe(true);
      expect(descriptor.configurable, name).toBe(true);
    }

    pageScript.recordResourceTiming({
      name: "https://page.test/a.js",
      initiatorType: "script",
      startTime: 4,
      duration: 6,
      responseStatus: 200,
      encodedBodySize: 10,
      decodedBodySize: 10,
    });
    const entry = realm.performance.getEntriesByType("resource")[0];
    if (entry === undefined) throw new Error("missing recorded resource entry");
    const json = entry.toJSON();
    for (const name of [...ENTRY_ATTRIBUTES, ...RESOURCE_ATTRIBUTES]) {
      const expected: unknown = Reflect.get(entry, name);
      expect(json[name], name).toEqual(expected);
    }
  });
});

describe("worker parity", () => {
  it("advertises only mark, measure and resource in a worker", () => {
    const worker = installRealm({ isWorker: true });
    const window = installRealm({ isWorker: false });
    const workerObserver = interfaceObject(worker, "PerformanceObserver");
    const windowObserver = interfaceObject(window, "PerformanceObserver");
    expect(Reflect.get(workerObserver, "supportedEntryTypes")).toEqual([
      "mark",
      "measure",
      "resource",
    ]);
    expect(Reflect.get(windowObserver, "supportedEntryTypes")).toEqual([
      "mark",
      "measure",
      "navigation",
      "resource",
      "visibility-state",
    ]);
  });

  it("publishes PerformanceNavigationTiming and legacy timing in windows only", () => {
    const worker = installRealm({ isWorker: true });
    const window = installRealm({ isWorker: false });
    expect(worker.global.PerformanceNavigationTiming).toBeUndefined();
    expect(typeof window.global.PerformanceNavigationTiming).toBe("function");

    const workerPrototype: object = interfaceObject(worker, "Performance").prototype;
    const windowPrototype: object = interfaceObject(window, "Performance").prototype;
    expect(Object.getOwnPropertyDescriptor(workerPrototype, "timing")).toBeUndefined();
    expect(Object.getOwnPropertyDescriptor(workerPrototype, "navigation")).toBeUndefined();
    expect(typeof accessor(windowPrototype, "timing").get).toBe("function");
    expect(worker.performance.toJSON()).toEqual({ timeOrigin: 1000 });
    expect(worker.performance.getEntriesByType("navigation")).toEqual([]);
    expect(window.performance.getEntriesByType("navigation").length).toBe(1);
  });

  it("reserves PerformanceTiming mark names in windows only", () => {
    const worker = installRealm({ isWorker: true });
    expect(worker.performance.mark("navigationStart").entryType).toBe("mark");

    const window = installRealm({ isWorker: false });
    let thrown: unknown;
    try {
      window.performance.mark("navigationStart");
    } catch (error) {
      thrown = error;
    }
    expect(thrown).toBeInstanceOf(DOMException);
    expect((thrown as DOMException).name).toBe("SyntaxError");
  });
});

describe("Resource Timing buffer", () => {
  it("accepts 250 entries and fires resourcetimingbufferfull on the 251st", () => {
    const realm = installRealm({ isWorker: false });
    let bufferFullEvents = 0;
    realm.performance.onresourcetimingbufferfull = () => {
      bufferFullEvents++;
    };
    for (let index = 0; index < 250; index++) {
      record(realm, `https://page.test/b/${index}.png`, index);
    }
    expect(realm.performance.getEntriesByType("resource").length).toBe(250);
    expect(bufferFullEvents).toBe(0);

    record(realm, "https://page.test/b/250.png", 250);
    // The overflow entry waits in the secondary buffer until the buffer-full task runs.
    expect(realm.performance.getEntriesByType("resource").length).toBe(250);
    realm.flush();
    expect(bufferFullEvents).toBe(1);
    expect(realm.performance.getEntriesByType("resource").length).toBe(250);
  });

  it("drops past a zero-sized buffer yet still delivers the entry to a live observer", () => {
    const realm = installRealm({ isWorker: false });
    realm.performance.setResourceTimingBufferSize(0);
    const resourceDeliveries = observe(realm, { type: "resource" });
    pageScript.recordResourceTiming({ name: "https://page.test/zero.png", initiatorType: "img" });
    realm.flush();
    expect(resourceDeliveries.length).toBe(1);
    expect(resourceDeliveries[0]?.entries.length).toBe(1);
    expect(resourceDeliveries[0]?.droppedEntriesCount).toBe(1);
    expect(realm.performance.getEntriesByType("resource").length).toBe(0);

    // Negative control: a mark observer sees no dropped resource entries.
    const markDeliveries = observe(realm, { type: "mark" });
    realm.performance.mark("after-drop");
    realm.flush();
    expect(markDeliveries[0]?.droppedEntriesCount).toBe(0);

    // A mixed observer sums the types it watches, once, on first delivery only.
    const mixedDeliveries = observe(realm, { entryTypes: ["resource", "mark"] });
    realm.performance.mark("first");
    realm.flush();
    expect(mixedDeliveries[0]?.droppedEntriesCount).toBe(1);
    realm.performance.mark("second");
    realm.flush();
    expect(mixedDeliveries[1]?.droppedEntriesCount).toBeUndefined();
  });

  it("moves secondary entries into the primary buffer when the handler clears it", () => {
    const realm = installRealm({ isWorker: false });
    realm.performance.setResourceTimingBufferSize(2);
    record(realm, "https://page.test/c/0.png", 0);
    record(realm, "https://page.test/c/1.png", 1);
    realm.performance.onresourcetimingbufferfull = () => {
      realm.performance.clearResourceTimings();
    };
    record(realm, "https://page.test/c/2.png", 2);
    expect(realm.performance.getEntriesByType("resource").length).toBe(2);
    realm.flush();
    expect(realm.performance.getEntriesByType("resource").length).toBe(1);

    const deliveries = observe(realm, { entryTypes: ["resource", "mark"] });
    realm.performance.mark("probe");
    realm.flush();
    expect(deliveries[0]?.droppedEntriesCount).toBe(0);
  });

  it("does not evict primary entries when the handler shrinks the buffer", () => {
    const realm = installRealm({ isWorker: false });
    realm.performance.setResourceTimingBufferSize(2);
    record(realm, "https://page.test/d/0.png", 0);
    record(realm, "https://page.test/d/1.png", 1);
    realm.performance.onresourcetimingbufferfull = () => {
      realm.performance.setResourceTimingBufferSize(1);
    };
    record(realm, "https://page.test/d/2.png", 2);
    realm.flush();
    expect(realm.performance.getEntriesByType("resource").length).toBe(2);

    const deliveries = observe(realm, { entryTypes: ["resource", "mark"] });
    realm.performance.mark("probe");
    realm.flush();
    expect(deliveries[0]?.droppedEntriesCount).toBe(1);
  });

  it("requires an argument for setResourceTimingBufferSize", () => {
    const realm = installRealm({ isWorker: false });
    const setSize: unknown = Reflect.get(realm.performance, "setResourceTimingBufferSize");
    if (typeof setSize !== "function") throw new Error("missing setResourceTimingBufferSize");
    expect(() => Reflect.apply(setSize, realm.performance, [])).toThrow(TypeError);
    expect(() => Reflect.apply(setSize, realm.performance, [Number.NaN])).not.toThrow();
  });

  it("runs onresourcetimingbufferfull once when dispatch ignores the handler property", () => {
    const realm = installRealm({ isWorker: false, eventTarget: ManualEventTarget });
    let events = 0;
    realm.performance.onresourcetimingbufferfull = () => {
      events++;
    };
    realm.performance.setResourceTimingBufferSize(0);
    pageScript.recordResourceTiming({ name: "https://page.test/manual.png", initiatorType: "img" });
    realm.flush();
    expect(events).toBe(1);
  });
});

describe("recordResourceTiming", () => {
  it("records one monotonic entry per initiator type with a protocol", () => {
    const realm = installRealm({ isWorker: false });
    const initiatorTypes = ["script", "xmlhttprequest", "img", "link", "iframe", "fetch"];
    initiatorTypes.forEach((initiatorType, index) => {
      realm.advance(10);
      pageScript.recordResourceTiming({
        name: `https://page.test/${initiatorType}`,
        initiatorType,
        startTime: index * 10,
        duration: 5,
        responseStatus: 200,
        encodedBodySize: 10,
        decodedBodySize: 10,
      });
    });

    const entries = realm.performance.getEntriesByType("resource") as ResourceTimingView[];
    expect(entries.length).toBe(initiatorTypes.length);
    for (const [index, initiatorType] of initiatorTypes.entries()) {
      const entry = entries[index];
      if (entry === undefined) throw new Error(`missing entry for ${initiatorType}`);
      expect(entry.initiatorType).toBe(initiatorType);
      expect(entry.entryType).toBe("resource");
      expect(entry.nextHopProtocol).toBe("http/1.1");
      expect(entry.duration).toBeGreaterThanOrEqual(0);
      expect(entry.responseEnd).toBe(entry.startTime + entry.duration);
      expect(entry.transferSize).toBeGreaterThanOrEqual(entry.encodedBodySize);
      expect(entry.encodedBodySize).toBeGreaterThanOrEqual(entry.decodedBodySize);
      for (let position = 1; position < TIMING_MILESTONES.length; position++) {
        const previous = TIMING_MILESTONES[position - 1];
        const current = TIMING_MILESTONES[position];
        if (previous === undefined || current === undefined) continue;
        const previousValue: number = Reflect.get(entry, previous);
        const currentValue: number = Reflect.get(entry, current);
        expect(currentValue, `${current} >= ${previous}`).toBeGreaterThanOrEqual(previousValue);
      }
    }
  });

  it("uses the installed clock and defaults timestamps from it", () => {
    const realm = installRealm({ isWorker: false });
    realm.advance(25);
    expect(pageScript.currentPerformanceNow()).toBe(25);
    pageScript.recordResourceTiming({ name: "https://page.test/clock.png", initiatorType: "img" });
    const entry = realm.performance.getEntriesByType("resource")[0];
    expect(entry?.startTime).toBe(25);
  });

  it("clears only resource entries", () => {
    const realm = installRealm({ isWorker: false });
    realm.performance.mark("kept-mark");
    realm.performance.measure("kept-measure");
    pageScript.recordResourceTiming({ name: "https://page.test/clear.png", initiatorType: "img" });
    expect(realm.performance.getEntriesByType("resource").length).toBe(1);

    realm.performance.clearResourceTimings();
    expect(realm.performance.getEntriesByType("resource")).toEqual([]);
    expect(realm.performance.getEntriesByType("mark").length).toBe(1);
    expect(realm.performance.getEntriesByType("measure").length).toBe(1);
    expect(realm.performance.getEntriesByType("navigation").length).toBe(1);
  });
});
