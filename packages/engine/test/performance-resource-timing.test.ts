// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Performance Timeline: the WebIDL shape, the Resource Timing buffer, recordResourceTiming
// and the legacy timing views. page-script loads through vi.importActual.

import { describe, expect, it, vi } from "vitest";

interface EntryView {
  readonly detail?: unknown;
  toJSON(): Record<string, unknown>;
}

interface PerformanceView {
  readonly timeOrigin: number;
  now(): number;
  mark(name: string, options?: unknown): EntryView;
  measure(name: string, options?: unknown): EntryView;
  getEntriesByType(entryType: string): EntryView[];
  addEventListener(type: string, listener: unknown): void;
  clearResourceTimings(): void;
  setResourceTimingBufferSize(maxSize: number): void;
  onresourcetimingbufferfull: ((event: unknown) => void) | null;
  readonly timing: { toJSON(): Record<string, unknown> };
  readonly navigation: { toJSON(): Record<string, unknown> };
}

interface Delivery {
  entries: EntryView[];
  droppedEntriesCount: number | undefined;
}

interface ResourceTimingInput {
  name: string;
  startTime?: number;
  duration?: number;
  initiatorType: string;
  responseStatus?: number;
  encodedBodySize?: number;
  decodedBodySize?: number;
}

interface PerformanceModule {
  installPerformanceTimeline(global: object, host: unknown): void;
  markDocumentPerformanceTiming(phase: string): void;
  recordResourceTiming(input: ResourceTimingInput): void;
  currentPerformanceNow(): number;
}

interface Realm {
  global: Record<string, unknown>;
  performance: PerformanceView;
  advance(ms: number): void;
  flush(): void;
}

const ENTRY_ATTRIBUTES = ["id", "name", "entryType", "startTime", "duration", "navigationId"];

const SUPPORTED_ENTRY_TYPES = ["mark", "measure", "navigation", "resource"];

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
];

const NON_CONSTRUCTIBLE_INTERFACES = [
  "PerformanceEntry",
  "PerformanceMeasure",
  "PerformanceResourceTiming",
  "PerformanceNavigationTiming",
  "PerformanceObserverEntryList",
  "Performance",
  "PerformanceTiming",
  "PerformanceNavigation",
];

const NAVIGATION_CONSTANTS: ReadonlyArray<readonly [string, number]> = [
  ["TYPE_NAVIGATE", 0],
  ["TYPE_RELOAD", 1],
  ["TYPE_BACK_FORWARD", 2],
  ["TYPE_RESERVED", 255],
];

const pageScript = (await vi.importActual(
  "../../page-script/src/performance.ts",
)) as PerformanceModule;

function installRealm(options: { timeOrigin?: number; startNow?: number } = {}): Realm {
  const tasks: Array<() => void> = [];
  let currentNow = options.startNow ?? 0;
  const pageGlobal: Record<string, unknown> = {};
  pageScript.installPerformanceTimeline(pageGlobal, {
    now: () => currentNow,
    timeOrigin: options.timeOrigin ?? 1000,
    schedule: (callback: () => void) => tasks.push(callback),
    cloneDetail: (value: unknown) => structuredClone(value),
    domException: DOMException,
    navigationUrl: "https://page.test/",
    EventTarget,
    Event,
  });
  return {
    global: pageGlobal,
    performance: pageGlobal.performance as PerformanceView,
    advance: (ms) => {
      currentNow += ms;
    },
    flush: () => {
      for (let task = tasks.shift(); task !== undefined; task = tasks.shift()) task();
    },
  };
}

function interfaceObject(realm: Realm, name: string): Function {
  const value = realm.global[name];
  if (typeof value !== "function") throw new Error(`${name} is not a published interface object`);
  return value;
}

function getterOf(prototype: object, name: string): (this: unknown) => unknown {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
  if (descriptor?.get === undefined) throw new Error(`${name} has no own getter`);
  return descriptor.get;
}

function entryAt(entries: readonly EntryView[], index: number): EntryView {
  const entry = entries[index];
  if (entry === undefined) throw new Error(`missing entry at ${index}`);
  return entry;
}

function observe(realm: Realm, init: unknown): Delivery[] {
  const deliveries: Delivery[] = [];
  const callback = (
    list: { getEntries(): EntryView[] },
    _observer: unknown,
    options: { droppedEntriesCount?: number },
  ): void => {
    deliveries.push({
      entries: list.getEntries(),
      droppedEntriesCount: options.droppedEntriesCount,
    });
  };
  const observer = Reflect.construct(interfaceObject(realm, "PerformanceObserver"), [callback]) as {
    observe(init: unknown): void;
  };
  observer.observe(init);
  return deliveries;
}

function record(
  realm: Realm,
  name: string,
  startTime: number,
  extra: Partial<ResourceTimingInput> = {},
): void {
  pageScript.recordResourceTiming({ name, initiatorType: "img", startTime, duration: 5, ...extra });
}

describe("Performance Timeline WebIDL shape", () => {
  it("brand-checks PerformanceEntry attributes and throws Illegal constructor everywhere", () => {
    const realm = installRealm();
    const prototype: object = interfaceObject(realm, "PerformanceEntry").prototype;
    for (const name of ENTRY_ATTRIBUTES) {
      const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
      expect(typeof descriptor?.get, name).toBe("function");
      expect(descriptor?.enumerable, name).toBe(true);
      expect(descriptor?.configurable, name).toBe(true);
      expect(() => getterOf(prototype, name).call({}), name).toThrowError(/Illegal invocation/);
    }
    for (const name of NON_CONSTRUCTIBLE_INTERFACES) {
      const ctor = interfaceObject(realm, name);
      expect(ctor.length, name).toBe(0);
      expect(() => Reflect.construct(ctor, []), name).toThrowError(/Illegal constructor/);
    }
    expect(interfaceObject(realm, "PerformanceMark").length).toBe(1);
    const observerCtor = interfaceObject(realm, "PerformanceObserver");
    expect(observerCtor.length).toBe(1);
    expect(Reflect.get(observerCtor, "supportedEntryTypes")).toEqual(SUPPORTED_ENTRY_TYPES);
  });

  it("exposes all 28 Resource Timing attributes and serializes every key", () => {
    const realm = installRealm();
    const navigation = interfaceObject(realm, "PerformanceNavigationTiming");
    const resource = interfaceObject(realm, "PerformanceResourceTiming");
    expect(navigation.prototype instanceof resource).toBe(true);
    const navigationAttributes = [
      "unloadEventStart",
      "domComplete",
      "loadEventEnd",
      "type",
      "redirectCount",
    ];
    for (const name of navigationAttributes) {
      expect(typeof getterOf(navigation.prototype, name), name).toBe("function");
    }

    record(realm, "https://page.test/a.js", 4, {
      initiatorType: "script",
      responseStatus: 200,
      encodedBodySize: 10,
      decodedBodySize: 10,
    });
    const entry = entryAt(realm.performance.getEntriesByType("resource"), 0);
    const json = entry.toJSON();
    const attributes = Object.keys(json);
    expect(attributes.length).toBe(ENTRY_ATTRIBUTES.length + 28);
    for (const name of attributes) {
      expect(json[name], name).toEqual(Reflect.get(entry, name));
      if (ENTRY_ATTRIBUTES.includes(name)) continue;
      expect(typeof getterOf(resource.prototype, name), name).toBe("function");
    }
  });
});

describe("mark and measure serialization", () => {
  it("keeps detail on the entry and out of toJSON", () => {
    const realm = installRealm();
    const mark = realm.performance.mark("m", { detail: { a: 1 } });
    expect(mark.detail).toEqual({ a: 1 });
    expect("detail" in mark.toJSON()).toBe(false);
    const measure = realm.performance.measure("x", { start: 0, end: 1, detail: { b: 2 } });
    expect(measure.detail).toEqual({ b: 2 });
    expect("detail" in measure.toJSON()).toBe(false);
  });
});

describe("Resource Timing buffer", () => {
  it("accepts 250 entries and fires resourcetimingbufferfull on the 251st", () => {
    const realm = installRealm();
    let handlerEvents = 0;
    let listenerEvents = 0;
    realm.performance.onresourcetimingbufferfull = () => {
      handlerEvents++;
    };
    realm.performance.addEventListener("resourcetimingbufferfull", () => {
      listenerEvents++;
    });
    for (let index = 0; index < 250; index++) {
      record(realm, `https://page.test/b/${index}.png`, index);
    }
    expect(realm.performance.getEntriesByType("resource").length).toBe(250);
    expect(handlerEvents).toBe(0);

    record(realm, "https://page.test/b/250.png", 250);
    // The overflow entry waits in the secondary buffer until the buffer-full task runs.
    expect(realm.performance.getEntriesByType("resource").length).toBe(250);
    realm.flush();
    expect(handlerEvents).toBe(1);
    expect(listenerEvents).toBe(1);
    expect(realm.performance.getEntriesByType("resource").length).toBe(250);
  });

  it("drops past a zero-sized buffer yet still delivers the entry to a live observer", () => {
    const realm = installRealm();
    // WebIDL unsigned long: NaN becomes 0, so every resource entry overflows.
    realm.performance.setResourceTimingBufferSize(Number.NaN);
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

    // A mixed observer reports the dropped count once, on first delivery only.
    const mixedDeliveries = observe(realm, { entryTypes: ["resource", "mark"] });
    realm.performance.mark("first");
    realm.flush();
    expect(mixedDeliveries[0]?.droppedEntriesCount).toBe(1);
    realm.performance.mark("second");
    realm.flush();
    expect(mixedDeliveries[1]?.droppedEntriesCount).toBeUndefined();
  });

  function drainAfterHandler(
    handle: (performance: PerformanceView) => void,
    kept: number,
    dropped: number,
  ): void {
    const realm = installRealm();
    realm.performance.setResourceTimingBufferSize(2);
    record(realm, "https://page.test/e/0.png", 0);
    record(realm, "https://page.test/e/1.png", 1);
    realm.performance.onresourcetimingbufferfull = () => {
      handle(realm.performance);
    };
    record(realm, "https://page.test/e/2.png", 2);
    expect(realm.performance.getEntriesByType("resource").length).toBe(2);
    realm.flush();
    expect(realm.performance.getEntriesByType("resource").length).toBe(kept);

    const deliveries = observe(realm, { entryTypes: ["resource", "mark"] });
    realm.performance.mark("probe");
    realm.flush();
    expect(deliveries[0]?.droppedEntriesCount).toBe(dropped);
  }

  it("drains the secondary buffer when the handler clears it", () => {
    drainAfterHandler((performance) => performance.clearResourceTimings(), 1, 0);
  });

  it("drains the secondary buffer when the handler shrinks it", () => {
    drainAfterHandler((performance) => performance.setResourceTimingBufferSize(1), 2, 1);
  });
});

describe("recordResourceTiming", () => {
  it("records one monotonic entry per initiator type with a protocol", () => {
    const realm = installRealm();
    const initiatorTypes = ["script", "xmlhttprequest", "img", "link", "iframe", "fetch"];
    initiatorTypes.forEach((initiatorType, index) => {
      realm.advance(10);
      record(realm, `https://page.test/${initiatorType}`, index * 10, {
        initiatorType,
        responseStatus: 200,
        encodedBodySize: 10,
        decodedBodySize: 10,
      });
    });

    const entries = realm.performance.getEntriesByType("resource");
    expect(entries.length).toBe(initiatorTypes.length);
    for (const [index, initiatorType] of initiatorTypes.entries()) {
      const entry = entryAt(entries, index);
      expect(Reflect.get(entry, "initiatorType")).toBe(initiatorType);
      expect(Reflect.get(entry, "entryType")).toBe("resource");
      expect(Reflect.get(entry, "nextHopProtocol")).toBe("http/1.1");
      expect(Reflect.get(entry, "duration")).toBeGreaterThanOrEqual(0);
      expect(Reflect.get(entry, "responseEnd")).toBe(
        (Reflect.get(entry, "startTime") as number) + (Reflect.get(entry, "duration") as number),
      );
      expect(Reflect.get(entry, "transferSize")).toBeGreaterThanOrEqual(
        Reflect.get(entry, "encodedBodySize") as number,
      );
      expect(Reflect.get(entry, "encodedBodySize")).toBeGreaterThanOrEqual(
        Reflect.get(entry, "decodedBodySize") as number,
      );
      const milestones = TIMING_MILESTONES.map((name) => Reflect.get(entry, name) as number);
      expect(milestones).toEqual([...milestones].sort((left, right) => left - right));
    }

    // An entry with no startTime takes the installed clock; clearResourceTimings drops only
    // resource entries.
    realm.advance(25);
    expect(pageScript.currentPerformanceNow()).toBe(85);
    pageScript.recordResourceTiming({ name: "https://page.test/clock.png", initiatorType: "img" });
    const clockEntry = entryAt(realm.performance.getEntriesByType("resource"), 6);
    expect(Reflect.get(clockEntry, "startTime")).toBe(85);
    realm.performance.mark("kept-mark");
    realm.performance.clearResourceTimings();
    expect(realm.performance.getEntriesByType("resource")).toEqual([]);
    expect(realm.performance.getEntriesByType("mark").length).toBe(1);
    expect(realm.performance.getEntriesByType("navigation").length).toBe(1);
  });

  it("does not invent sizes or status for an opaque cross-origin response", () => {
    // Cross-origin responses without Timing-Allow-Origin arrive with only what their fetch layer
    // could see (zero sizes and status); the entry must not add detail of its own.
    const realm = installRealm();
    record(realm, "https://cdn.test/opaque.png", 1, {
      responseStatus: 0,
      encodedBodySize: 0,
      decodedBodySize: 0,
    });
    const entry = entryAt(realm.performance.getEntriesByType("resource"), 0);
    expect(Reflect.get(entry, "responseStatus")).toBe(0);
    expect(Reflect.get(entry, "transferSize")).toBe(0);
    expect(Reflect.get(entry, "encodedBodySize")).toBe(0);
    expect(Reflect.get(entry, "decodedBodySize")).toBe(0);
  });
});

describe("legacy timing views", () => {
  it("brand-checks the legacy views, pins the constants and anchors now()", () => {
    const realm = installRealm({ timeOrigin: 0, startNow: Date.now() });
    expect(realm.performance.timeOrigin).toBeGreaterThan(0);
    let previous = realm.performance.now();
    for (let step = 0; step < 5; step++) {
      realm.advance(3);
      const current = realm.performance.now();
      expect(current).toBeGreaterThanOrEqual(previous);
      previous = current;
    }

    const timingCtor = interfaceObject(realm, "PerformanceTiming");
    const navigationCtor = interfaceObject(realm, "PerformanceNavigation");
    for (const [ctor, member] of [
      [timingCtor, "navigationStart"],
      [navigationCtor, "type"],
    ] as const) {
      expect(() => getterOf(ctor.prototype, member).call({})).toThrowError(/Illegal invocation/);
    }
    for (const [constant, value] of NAVIGATION_CONSTANTS) {
      for (const target of [navigationCtor, navigationCtor.prototype]) {
        expect(Reflect.get(target, constant), constant).toBe(value);
        expect(Object.getOwnPropertyDescriptor(target, constant), constant).toEqual({
          value,
          writable: false,
          enumerable: true,
          configurable: false,
        });
      }
    }

    const timing = realm.performance.timing;
    expect(Object.prototype.toString.call(timing)).toBe("[object PerformanceTiming]");
    expect(Object.getPrototypeOf(timing)).toBe(timingCtor.prototype);
    const attributes = Object.keys(timing.toJSON());
    expect(attributes.length).toBe(21);
    expect(attributes[0]).toBe("navigationStart");
    expect(attributes[20]).toBe("loadEventEnd");
    const navigationStart = Reflect.get(timing, "navigationStart") as number;
    expect(navigationStart).toBeGreaterThan(0);
    for (const attribute of attributes) {
      expect(Reflect.get(timing, attribute), attribute).toBe(timing.toJSON()[attribute]);
    }
    pageScript.markDocumentPerformanceTiming("domComplete");
    expect(Reflect.get(timing, "domComplete")).toBeGreaterThanOrEqual(navigationStart);
    expect(realm.performance.navigation.toJSON()).toEqual({ type: 0, redirectCount: 0 });
  });
});
