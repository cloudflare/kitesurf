// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the Workers runtime surface Track 08 fixes: the worker Performance Timeline and
// PerformanceObserver, the expected and excluded WorkerGlobalScope interface objects,
// WorkerLocation/WorkerNavigator descriptors, and ErrorEvent/MessageEvent dispatch. The module
// loads through vi.importActual so installScope runs against this isolate's globalThis.

import { afterEach, beforeAll, describe, expect, it, vi } from "vitest";

interface WorkerNavigatorInfoLike {
  userAgent: string;
  language: string;
  languages: string[];
  platform: string;
}

interface WorkerStartParamsLike {
  url: string;
  baseUrl: string;
  origin: string;
  name: string;
  navigator: WorkerNavigatorInfoLike;
  connectionId: string;
  frameId: string;
  cookieKey: string;
  timeOrigin: number;
  importBase: string;
  imports: Array<{ url: string; muted: boolean }>;
}

interface ImportedScriptLike {
  run(): void;
  muted: boolean;
}

interface WorkerScopeModule {
  installScope(params: WorkerStartParamsLike, send: (message: unknown) => void): void;
  registerImportedScript(url: string, script: ImportedScriptLike): void;
  deliverToScope(data: unknown): void;
  reportException(error: unknown): void;
}

interface EntryView {
  readonly id: number;
  readonly name: string;
  readonly entryType: string;
  readonly startTime: number;
  readonly duration: number;
  readonly navigationId: number;
  toJSON(): Record<string, unknown>;
}

interface ResourceEntryView extends EntryView {
  readonly initiatorType: string;
  readonly nextHopProtocol: string;
  readonly responseStatus: number;
  readonly transferSize: number;
}

interface MarkView extends EntryView {
  readonly detail: unknown;
}

interface EntryListView {
  getEntries(): EntryView[];
  getEntriesByType(entryType: string): EntryView[];
  getEntriesByName(name: string, entryType?: string): EntryView[];
}

interface ObserverView {
  observe(init: unknown): void;
  takeRecords(): EntryView[];
  disconnect(): void;
}

interface PerformanceView {
  readonly timeOrigin: number;
  now(): number;
  mark(name: string, options?: unknown): MarkView;
  measure(name: string, start?: unknown, end?: unknown): MarkView;
  getEntries(): EntryView[];
  getEntriesByType(entryType: string): EntryView[];
  getEntriesByName(name: string, entryType?: string): EntryView[];
  clearMarks(name?: string): void;
  clearMeasures(name?: string): void;
  clearResourceTimings(): void;
  setResourceTimingBufferSize(maxSize: number): void;
  toJSON(): Record<string, unknown>;
}

interface Delivery {
  entries: EntryView[];
  droppedEntriesCount: number | undefined;
  self: unknown;
  observer: unknown;
  list: unknown;
}

interface ObserverRecord {
  observer: ObserverView;
  deliveries: Delivery[];
}

const sent = vi.fn();
const observers: ObserverView[] = [];

let scopeModule: WorkerScopeModule;
let scriptRan = false;

function globalValue(name: string): unknown {
  return Reflect.get(globalThis, name);
}

function globalFunction(name: string): (...args: unknown[]) => unknown {
  const value = globalValue(name);
  if (typeof value !== "function") throw new Error(`${name} is not a function`);
  return value as (...args: unknown[]) => unknown;
}

function interfaceObject(name: string): Function {
  const value = globalValue(name);
  if (typeof value !== "function") throw new Error(`${name} is not a published interface object`);
  return value;
}

function isInstance(value: unknown, name: string): boolean {
  const ctor = globalValue(name);
  return typeof ctor === "function" && value instanceof ctor;
}

function performance(): PerformanceView {
  return globalValue("performance") as PerformanceView;
}

function errorName(run: () => unknown): string {
  try {
    run();
    return "";
  } catch (error) {
    return typeof error === "object" && error !== null && "name" in error ? String(error.name) : "";
  }
}

function tick(ms = 25): Promise<void> {
  return new Promise<void>((resolve) => {
    setTimeout(resolve, ms);
  });
}

async function stubFetch(input: unknown): Promise<Response> {
  return new Response(`ok:${String(input)}`, {
    status: 200,
    headers: { "content-type": "text/plain" },
  });
}

function createObserver(): ObserverView {
  const observer = Reflect.construct(interfaceObject("PerformanceObserver"), [
    () => {},
  ]) as ObserverView;
  observers.push(observer);
  return observer;
}

function observe(init: unknown): ObserverRecord {
  const deliveries: Delivery[] = [];
  const callback = function (
    this: unknown,
    list: EntryListView,
    observer: unknown,
    options: { droppedEntriesCount?: number },
  ): void {
    deliveries.push({
      entries: list.getEntries(),
      droppedEntriesCount: options.droppedEntriesCount,
      self: this,
      observer,
      list,
    });
  };
  const observer = Reflect.construct(interfaceObject("PerformanceObserver"), [
    callback,
  ]) as ObserverView;
  observer.observe(init);
  observers.push(observer);
  return { observer, deliveries };
}

function entryNames(deliveries: readonly Delivery[]): string[] {
  return deliveries.flatMap((delivery) => delivery.entries.map((entry) => entry.name));
}

beforeAll(async () => {
  // installScope wraps the global fetch; stub it first so the Resource Timing assertions run
  // without outbound network access.
  Object.defineProperty(globalThis, "fetch", {
    value: stubFetch,
    writable: true,
    configurable: true,
  });
  scopeModule = (await vi.importActual("../../worker-script/src/scope.ts")) as WorkerScopeModule;
  scopeModule.installScope(
    {
      url: "https://worker.test/worker.js",
      baseUrl: "https://page.test/",
      origin: "https://page.test",
      name: "runtime-compat",
      navigator: {
        userAgent: "Mozilla/5.0 (Macintosh) kitesurf-worker",
        language: "en-US",
        languages: ["en-US", "en"],
        platform: "MacIntel",
      },
      connectionId: "worker-runtime-compat",
      frameId: "",
      cookieKey: "",
      timeOrigin: 0,
      importBase: "https://worker.test/worker.js",
      imports: [],
    },
    sent,
  );
});

afterEach(() => {
  for (const observer of observers.splice(0)) observer.disconnect();
  sent.mockClear();
  Reflect.set(globalThis, "onerror", null);
  const perf = performance();
  perf.clearMarks();
  perf.clearMeasures();
  perf.clearResourceTimings();
  perf.setResourceTimingBufferSize(250);
});

describe("Worker Performance Timeline", () => {
  it("publishes sorted, frozen and cached supportedEntryTypes", () => {
    const PerformanceObserver = interfaceObject("PerformanceObserver");
    const types = Reflect.get(PerformanceObserver, "supportedEntryTypes") as readonly string[];
    expect(Array.from(types)).toEqual(["mark", "measure", "resource"]);
    expect(Object.isFrozen(types)).toBe(true);
    expect(Reflect.get(PerformanceObserver, "supportedEntryTypes")).toBe(types);
    for (let index = 1; index < types.length; index++) {
      expect(types[index - 1]! < types[index]!).toBe(true);
    }
  });

  it("delivers buffered and subsequent marks asynchronously with the observer as this", async () => {
    const perf = performance();
    perf.mark("before");
    const record = observe({ type: "mark", buffered: true });
    expect(record.deliveries).toHaveLength(0);

    perf.mark("after");
    await tick();

    const names = entryNames(record.deliveries);
    expect(names).toContain("before");
    expect(names).toContain("after");
    const first = record.deliveries[0];
    expect(first?.self).toBe(record.observer);
    expect(first?.observer).toBe(record.observer);
    expect(isInstance(first?.list, "PerformanceObserverEntryList")).toBe(true);
    expect(isInstance(first?.entries[0], "PerformanceMark")).toBe(true);
  });

  it("re-observes with buffered and delivers marks recorded before the second observe", async () => {
    const perf = performance();
    perf.mark("early");
    const record = observe({ type: "mark" });
    await tick();
    expect(record.deliveries).toHaveLength(0);

    perf.mark("later");
    await tick();
    expect(entryNames(record.deliveries)).toEqual(["later"]);

    record.observer.observe({ type: "mark", buffered: true });
    await tick();
    expect(entryNames(record.deliveries)).toContain("early");
  });

  it("stacks observed types and forgets them all on disconnect", async () => {
    const perf = performance();
    const record = observe({ type: "mark" });
    record.observer.observe({ type: "measure" });

    perf.mark("stacked-mark");
    perf.measure("stacked-measure", { start: 0, duration: 1 });
    await tick();

    const types = record.deliveries.flatMap((delivery) =>
      delivery.entries.map((entry) => entry.entryType),
    );
    expect(types).toContain("mark");
    expect(types).toContain("measure");

    record.observer.disconnect();
    perf.mark("after-disconnect");
    await tick();
    expect(entryNames(record.deliveries)).not.toContain("after-disconnect");
    // disconnect() also resets the observe() mode, so the other form is allowed again.
    expect(() => record.observer.observe({ entryTypes: ["mark"] })).not.toThrow();
  });

  it("rejects switching between the type and entryTypes forms", () => {
    const byEntryTypes = observe({ entryTypes: ["mark"] }).observer;
    expect(errorName(() => byEntryTypes.observe({ type: "mark" }))).toBe(
      "InvalidModificationError",
    );

    const byType = observe({ type: "mark" }).observer;
    expect(errorName(() => byType.observe({ entryTypes: ["mark"] }))).toBe(
      "InvalidModificationError",
    );
  });

  it("validates the observe() dictionary", () => {
    // Each invalid shape gets a fresh observer so the mode-conflict check cannot answer first.
    const both = observe({ entryTypes: ["mark"] }).observer;
    expect(() => both.observe({ type: "mark", entryTypes: ["mark"] })).toThrow(TypeError);
    const neither = observe({ entryTypes: ["mark"] }).observer;
    expect(() => neither.observe({})).toThrow(TypeError);
    const stringSequence = observe({ entryTypes: ["mark"] }).observer;
    expect(() => stringSequence.observe({ entryTypes: "mark" })).toThrow(TypeError);
    const unknownType = createObserver();
    expect(() => unknownType.observe({ type: "unknown-entry-type" })).not.toThrow();
    const unknownTypes = createObserver();
    expect(() =>
      unknownTypes.observe({ entryTypes: ["mark", "unknown-entry-type"] }),
    ).not.toThrow();
  });

  it("ignores buffered in entryTypes mode", async () => {
    const perf = performance();
    perf.mark("past-entry-types");
    const record = observe({ entryTypes: ["mark"], buffered: true });
    await tick();
    expect(record.deliveries).toHaveLength(0);
  });

  it("takeRecords returns sorted pending entries and suppresses the callback", async () => {
    const perf = performance();
    const record = observe({ type: "mark" });
    perf.mark("t4", { startTime: 30 });
    perf.mark("t5", { startTime: 25 });

    const taken = record.observer.takeRecords();
    expect(taken.map((entry) => entry.name)).toEqual(["t5", "t4"]);
    expect(record.observer.takeRecords()).toEqual([]);
    await tick();
    expect(record.deliveries).toHaveLength(0);
  });

  it("treats entry types and names case-sensitively", async () => {
    const perf = performance();
    perf.mark("case-mark");
    const record = observe({ type: "Mark" });
    await tick();
    expect(record.deliveries).toHaveLength(0);
    expect(perf.getEntriesByType("Mark")).toEqual([]);
    expect(perf.getEntriesByType("MARK")).toEqual([]);
    expect(perf.getEntriesByName("case-mark", "MARK")).toEqual([]);
    expect(perf.getEntriesByType("mark").map((entry) => entry.name)).toContain("case-mark");
  });

  it("exposes PerformanceEntry, mark, measure and resource timing shapes", () => {
    const perf = performance();
    const mark = perf.mark("shape-mark", { startTime: 5, detail: { nested: [1, 2] } });
    expect(isInstance(mark, "PerformanceMark")).toBe(true);
    expect(mark.startTime).toBe(5);
    expect(mark.duration).toBe(0);
    expect(mark.navigationId).toBe(0);
    expect(mark.detail).toEqual({ nested: [1, 2] });
    const markJSON = mark.toJSON();
    expect(Object.keys(markJSON)).toEqual([
      "id",
      "name",
      "entryType",
      "startTime",
      "duration",
      "navigationId",
      "detail",
    ]);
    expect(markJSON["entryType"]).toBe("mark");

    const measure = perf.measure("shape-measure", { start: 5, duration: 10, detail: "d" });
    expect(isInstance(measure, "PerformanceMeasure")).toBe(true);
    expect(measure.duration).toBe(10);
    expect(measure.detail).toBe("d");
    expect(measure.toJSON()["detail"]).toBe("d");

    const PerformanceMark = interfaceObject("PerformanceMark");
    const constructed = Reflect.construct(PerformanceMark, [
      "constructed",
      { startTime: 2, detail: [3] },
    ]) as MarkView;
    expect(constructed.startTime).toBe(2);
    expect(constructed.detail).toEqual([3]);
    expect(() => Reflect.construct(PerformanceMark, ["bad", { startTime: -1 }])).toThrow(TypeError);
    expect(() => Reflect.construct(PerformanceMark, ["bad", { startTime: Infinity }])).toThrow(
      TypeError,
    );
    expect(() => Reflect.construct(interfaceObject("PerformanceEntry"), [])).toThrowError(
      /Illegal constructor/,
    );
    expect(() => Reflect.construct(interfaceObject("PerformanceMeasure"), [])).toThrowError(
      /Illegal constructor/,
    );
    expect(() => Reflect.construct(interfaceObject("PerformanceResourceTiming"), [])).toThrowError(
      /Illegal constructor/,
    );
  });

  it("reports droppedEntriesCount once per observe() for a full resource buffer", async () => {
    const perf = performance();
    perf.clearResourceTimings();
    perf.setResourceTimingBufferSize(0);

    const first = observe({ type: "resource" });
    await globalFunction("fetch")("https://worker.test/dropped-1");
    await tick();
    expect(first.deliveries[0]?.droppedEntriesCount).toBe(1);

    await globalFunction("fetch")("https://worker.test/dropped-2");
    await tick();
    expect(first.deliveries[1]).toBeDefined();
    expect(first.deliveries[1]?.droppedEntriesCount).toBeUndefined();

    const second = observe({ type: "resource" });
    await globalFunction("fetch")("https://worker.test/dropped-3");
    await tick();
    expect(second.deliveries[0]?.droppedEntriesCount).toBe(3);
  });

  it("dispatches resourcetimingbufferfull and drains entries the handler made room for", async () => {
    const perf = performance();
    perf.clearResourceTimings();
    perf.setResourceTimingBufferSize(0);
    const events: string[] = [];
    Reflect.set(perf, "onresourcetimingbufferfull", (event: unknown) => {
      events.push(String(Reflect.get(event as object, "type")));
      perf.setResourceTimingBufferSize(10);
    });

    await globalFunction("fetch")("https://worker.test/buffer-full");
    await tick();

    expect(events).toEqual(["resourcetimingbufferfull"]);
    expect(perf.getEntriesByType("resource").length).toBeGreaterThan(0);
    Reflect.set(perf, "onresourcetimingbufferfull", null);
  });

  it("delivers the dropped count for a buffered resource observer without timeline entries", async () => {
    const perf = performance();
    perf.clearResourceTimings();
    perf.setResourceTimingBufferSize(0);
    await globalFunction("fetch")("https://worker.test/dropped-before-observe");
    await tick();

    const record = observe({ type: "resource", buffered: true });
    await tick();
    expect(record.deliveries).toHaveLength(1);
    expect(record.deliveries[0]?.entries).toEqual([]);
    // droppedEntriesCount is cumulative and never reset by clearResourceTimings().
    expect(record.deliveries[0]?.droppedEntriesCount).toBeGreaterThan(0);
  });

  it("serializes only timeOrigin and hides window-only performance members", () => {
    const perf = performance();
    const json = perf.toJSON();
    expect(Object.keys(json)).toEqual(["timeOrigin"]);
    expect(typeof json["timeOrigin"]).toBe("number");
    expect(perf.now()).toBeGreaterThanOrEqual(0);
    expect("timing" in perf).toBe(false);
    expect("navigation" in perf).toBe(false);
    expect("PerformanceNavigationTiming" in globalThis).toBe(false);
    expect(isInstance(perf, "Performance")).toBe(true);
    expect(isInstance(perf, "EventTarget")).toBe(true);
    expect(() => Reflect.construct(interfaceObject("Performance"), [])).toThrowError(
      /Illegal constructor/,
    );
  });

  it("records importScripts and fetch resource timing entries", async () => {
    const perf = performance();
    perf.clearResourceTimings();
    scopeModule.registerImportedScript("https://worker.test/extra.js", {
      run: () => {
        scriptRan = true;
      },
      muted: false,
    });
    globalFunction("importScripts")("/extra.js");
    expect(scriptRan).toBe(true);

    await globalFunction("fetch")("https://worker.test/fetch-timing");

    const resources = perf.getEntriesByType("resource") as ResourceEntryView[];
    const imported = resources.find((entry) => entry.name === "https://worker.test/extra.js");
    const fetched = resources.find((entry) => entry.name === "https://worker.test/fetch-timing");
    expect(imported?.initiatorType).toBe("other");
    expect(imported?.responseStatus).toBe(200);
    expect(fetched?.initiatorType).toBe("fetch");
    expect(fetched?.responseStatus).toBe(200);
    expect(fetched?.nextHopProtocol).toBe("http/1.1");
    const json = fetched?.toJSON() ?? {};
    expect(Object.keys(json)).toContain("initiatorType");
    expect(Object.keys(json)).toContain("responseEnd");
    expect(Object.keys(json)).toContain("navigationId");
  });
});

describe("WorkerGlobalScope interface objects", () => {
  it("exposes the expected own interface objects", () => {
    for (const name of [
      "WorkerGlobalScope",
      "DedicatedWorkerGlobalScope",
      "Worker",
      "XMLHttpRequest",
      "XMLHttpRequestEventTarget",
      "XMLHttpRequestUpload",
      "FileReader",
      "FileReaderSync",
      "FileList",
      "Performance",
      "PerformanceObserver",
      "PerformanceObserverEntryList",
      "PerformanceEntry",
      "PerformanceMark",
      "PerformanceMeasure",
      "PerformanceResourceTiming",
    ]) {
      expect(Object.hasOwn(globalThis, name), name).toBe(true);
    }
  });

  it("does not expose Window-only interfaces", () => {
    for (const name of [
      "Navigator",
      "Location",
      "SharedWorker",
      "SharedWorkerGlobalScope",
      "Window",
      "HTMLCanvasElement",
      "CanvasRenderingContext2D",
      "PerformanceNavigationTiming",
      "UIEvent",
      "MouseEvent",
    ]) {
      expect(name in globalThis, name).toBe(false);
    }
  });

  it("parents the global scope on WorkerGlobalScope, DedicatedWorkerGlobalScope and EventTarget", () => {
    expect(isInstance(globalThis, "WorkerGlobalScope")).toBe(true);
    expect(isInstance(globalThis, "DedicatedWorkerGlobalScope")).toBe(true);
    expect(isInstance(globalThis, "EventTarget")).toBe(true);
    const workerGlobalScope = interfaceObject("WorkerGlobalScope");
    const dedicated = interfaceObject("DedicatedWorkerGlobalScope");
    expect(Object.getPrototypeOf(dedicated.prototype)).toBe(workerGlobalScope.prototype);
  });

  it("exposes the XHR, File API and Worker constructors with WebIDL shape", () => {
    const Worker = interfaceObject("Worker");
    expect(Worker.length).toBe(1);
    expect(() => Reflect.construct(Worker, [])).toThrowError(/not supported/i);

    const XMLHttpRequest = interfaceObject("XMLHttpRequest");
    expect(Reflect.get(XMLHttpRequest, "DONE")).toBe(4);
    expect(Reflect.get(XMLHttpRequest.prototype, "UNSENT")).toBe(0);
    const request = Reflect.construct(XMLHttpRequest, []) as {
      readyState: number;
      open(method: string, url: string): void;
      abort(): void;
      upload: unknown;
    };
    expect(request.readyState).toBe(0);
    request.open("GET", "https://worker.test/xhr");
    expect(request.readyState).toBe(1);
    request.abort();
    expect(isInstance(request.upload, "XMLHttpRequestUpload")).toBe(true);
    expect(() => Reflect.construct(interfaceObject("XMLHttpRequestEventTarget"), [])).toThrowError(
      /Illegal constructor/,
    );
    expect(() => Reflect.construct(interfaceObject("XMLHttpRequestUpload"), [])).toThrowError(
      /Illegal constructor/,
    );

    const FileReader = interfaceObject("FileReader");
    expect(Reflect.get(FileReader, "DONE")).toBe(2);
    expect(() => Reflect.construct(FileReader, [])).not.toThrow();
    expect(() => Reflect.construct(interfaceObject("FileReaderSync"), [])).not.toThrow();
    expect(() => Reflect.construct(interfaceObject("FileList"), [])).toThrowError(
      /Illegal constructor/,
    );
  });

  it("reads a Blob through FileReader asynchronously", async () => {
    const FileReader = interfaceObject("FileReader");
    const reader = Reflect.construct(FileReader, []) as {
      readyState: number;
      result: unknown;
      readAsText(blob: unknown): void;
    };
    const loaded: unknown[] = [];
    Reflect.set(reader, "onload", () => {
      loaded.push(reader.result);
    });
    reader.readAsText(new Blob(["hello"], { type: "text/plain" }));
    expect(reader.readyState).toBe(1);
    await tick();
    expect(reader.readyState).toBe(2);
    expect(reader.result).toBe("hello");
    expect(loaded).toEqual(["hello"]);
  });
});

describe("WorkerLocation and WorkerNavigator", () => {
  it("exposes enumerable, brand-checked location members", () => {
    const WorkerLocation = interfaceObject("WorkerLocation");
    const location = globalValue("location") as object;
    expect(location instanceof WorkerLocation).toBe(true);
    for (const name of [
      "href",
      "origin",
      "protocol",
      "host",
      "hostname",
      "port",
      "pathname",
      "search",
      "hash",
      "toString",
    ]) {
      const descriptor = Object.getOwnPropertyDescriptor(WorkerLocation.prototype, name);
      expect(descriptor?.enumerable, name).toBe(true);
      expect(descriptor?.configurable, name).toBe(true);
    }
    const href = Object.getOwnPropertyDescriptor(WorkerLocation.prototype, "href")?.get;
    expect(() => href?.call({})).toThrowError(/Illegal invocation/);
    const toString = Object.getOwnPropertyDescriptor(WorkerLocation.prototype, "toString")?.value;
    if (typeof toString !== "function")
      throw new Error("WorkerLocation.prototype.toString missing");
    expect(Reflect.apply(toString, location, [])).toBe(Reflect.get(location, "href"));
    expect(String(location)).toBe("https://worker.test/worker.js");
    expect(WorkerLocation.length).toBe(0);
    expect(() => Reflect.construct(WorkerLocation, [])).toThrowError(/Illegal constructor/);
  });

  it("exposes enumerable navigator members and no userAgentData", () => {
    const WorkerNavigator = interfaceObject("WorkerNavigator");
    const navigator = globalValue("navigator") as Record<string, unknown>;
    expect(isInstance(navigator, "WorkerNavigator")).toBe(true);
    for (const name of [
      "userAgent",
      "language",
      "languages",
      "platform",
      "onLine",
      "hardwareConcurrency",
      "appName",
      "appVersion",
      "appCodeName",
      "product",
      "productSub",
    ]) {
      const descriptor = Object.getOwnPropertyDescriptor(WorkerNavigator.prototype, name);
      expect(descriptor?.enumerable, name).toBe(true);
    }
    expect(navigator["appCodeName"]).toBe("Mozilla");
    expect(navigator["productSub"]).toBe("20030107");
    expect(navigator["userAgentData"]).toBeUndefined();
    const platform = Object.getOwnPropertyDescriptor(WorkerNavigator.prototype, "platform")?.get;
    expect(() => platform?.call({})).toThrowError(/Illegal invocation/);
    expect(WorkerNavigator.length).toBe(0);
    expect(() => Reflect.construct(WorkerNavigator, [])).toThrowError(/Illegal constructor/);
  });
});

describe("ErrorEvent and MessageEvent", () => {
  it("defaults ErrorEvent init members like WebIDL", () => {
    const ErrorEvent = interfaceObject("ErrorEvent");
    const event = Reflect.construct(ErrorEvent, ["error"]) as {
      cancelable: boolean;
      error: unknown;
      lineno: number;
      colno: number;
      message: string;
    };
    expect(event.cancelable).toBe(false);
    expect(event.error).toBeNull();
    expect(event.lineno).toBe(0);
    expect(event.colno).toBe(0);
    expect(event.message).toBe("");
  });

  it("dispatches a cancelable error event and lets onerror cancel it", () => {
    const seen: Array<{ cancelable: boolean; error: unknown }> = [];
    globalFunction("addEventListener")("error", (event: unknown) => {
      seen.push({
        cancelable: Reflect.get(event as object, "cancelable") === true,
        error: Reflect.get(event as object, "error"),
      });
    });

    scopeModule.reportException(new Error("boom"));
    expect(sent).toHaveBeenCalledTimes(1);
    expect(seen[0]?.cancelable).toBe(true);
    expect(seen[0]?.error).toBeInstanceOf(Error);

    sent.mockClear();
    Reflect.set(globalThis, "onerror", () => true);
    scopeModule.reportException(new Error("handled"));
    expect(sent).not.toHaveBeenCalled();
  });

  it("lets a listener's preventDefault cancel an uncaught error", () => {
    globalFunction("addEventListener")("error", (event: unknown) => {
      Reflect.apply(
        Reflect.get(event as object, "preventDefault") as (this: unknown) => void,
        event,
        [],
      );
    });
    scopeModule.reportException(new Error("prevented"));
    expect(sent).not.toHaveBeenCalled();
  });

  it("delivers a trusted MessageEvent with frozen ports", () => {
    const received: Array<{ data: unknown; isTrusted: unknown; ports: unknown }> = [];
    globalFunction("addEventListener")("message", (event: unknown) => {
      received.push({
        data: Reflect.get(event as object, "data"),
        isTrusted: Reflect.get(event as object, "isTrusted"),
        ports: Reflect.get(event as object, "ports"),
      });
    });
    scopeModule.deliverToScope("hi");
    expect(received).toHaveLength(1);
    expect(received[0]?.data).toBe("hi");
    expect(received[0]?.isTrusted).toBe(true);
    expect(Object.isFrozen(received[0]?.ports)).toBe(true);
    expect(isInstance(received[0]?.ports, "Array")).toBe(true);
  });

  it("requires an argument for initMessageEvent", () => {
    const MessageEvent = interfaceObject("MessageEvent");
    const event = Reflect.construct(MessageEvent, ["message"]) as {
      initMessageEvent(...args: unknown[]): void;
      data: unknown;
    };
    expect(event.data).toBeNull();
    expect(() => event.initMessageEvent()).toThrow(TypeError);
    event.initMessageEvent(
      "other",
      false,
      false,
      { value: 1 },
      "https://worker.test",
      "",
      null,
      [],
    );
    expect(event.data).toEqual({ value: 1 });
  });
});
