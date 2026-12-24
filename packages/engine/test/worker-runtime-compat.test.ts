// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers the worker global's interface objects, its location and navigator members, the XHR and
// File API constructors, the Performance Timeline and ErrorEvent/MessageEvent dispatch. The
// module loads through vi.importActual so installScope runs against this isolate's globalThis.

import { afterAll, afterEach, beforeAll, describe, expect, it, vi } from "vitest";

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

interface WorkerScopeModule {
  installScope(params: WorkerStartParamsLike, send: (message: unknown) => void): void;
  deliverToScope(data: unknown): void;
  reportException(error: unknown): void;
}

interface EntryView {
  readonly name: string;
  readonly entryType: string;
  readonly duration: number;
}

interface PerformanceView {
  toJSON(): Record<string, unknown>;
  mark(name: string, options?: { startTime?: number }): unknown;
  measure(name: string, start?: unknown, end?: unknown): EntryView;
  getEntries(): EntryView[];
  getEntriesByType(entryType: string): EntryView[];
  getEntriesByName(name: string): EntryView[];
  clearMarks(name?: string): void;
  clearMeasures(name?: string): void;
}

interface ObserverView {
  observe(init: unknown): void;
  takeRecords(): EntryView[];
  disconnect(): void;
}

const sent = vi.fn();
const realFetch = globalThis.fetch;
const upstreamFetch = vi.fn(
  (_input: unknown, _init?: { headers?: ConstructorParameters<typeof Headers>[0] }) =>
    Promise.resolve(new Response("body", { headers: { "content-type": "text/plain" } })),
);

function sentHeaderNames(call: number): string[] {
  const init = upstreamFetch.mock.calls[call]?.[1];
  return [...new Headers(init?.headers).keys()];
}

let scopeModule: WorkerScopeModule;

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

function tick(ms = 25): Promise<void> {
  return new Promise<void>((resolve) => {
    setTimeout(resolve, ms);
  });
}

beforeAll(async () => {
  // The scope wraps the fetch that exists when installScope runs, so the stub must be in place.
  globalThis.fetch = upstreamFetch;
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
  sent.mockClear();
  Reflect.set(globalThis, "onerror", null);
});

afterAll(() => {
  globalThis.fetch = realFetch;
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

  it("exposes the XHR, File API and Worker constructors", () => {
    const Worker = interfaceObject("Worker");
    expect(() => Reflect.construct(Worker, [])).toThrowError(/not supported/i);

    const XMLHttpRequest = interfaceObject("XMLHttpRequest");
    expect(Reflect.get(XMLHttpRequest, "DONE")).toBe(4);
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
    const sync = Reflect.construct(interfaceObject("FileReaderSync"), []) as {
      readAsText(blob: unknown): void;
    };
    expect(() => sync.readAsText(new Blob(["hi"]))).toThrowError(/not supported/i);
    expect(() => sync.readAsText("not a blob")).toThrowError(TypeError);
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

describe("Worker Performance Timeline", () => {
  it("records, reads and clears marks and measures", () => {
    const perf = performance();
    perf.clearMarks();
    perf.clearMeasures();
    perf.mark("a", { startTime: 10 });
    perf.mark("b", { startTime: 25 });
    expect(perf.measure("m", "a", "b").duration).toBe(15);
    expect(perf.getEntriesByType("mark").map((entry) => entry.name)).toEqual(["a", "b"]);
    expect(perf.getEntriesByName("m").map((entry) => entry.entryType)).toEqual(["measure"]);
    perf.clearMarks("a");
    expect(perf.getEntriesByType("mark").map((entry) => entry.name)).toEqual(["b"]);
    perf.clearMarks();
    perf.clearMeasures();
    expect(perf.getEntries()).toHaveLength(0);
    expect(() => perf.mark("navigationStart")).toThrowError(/PerformanceTiming/);
    expect(() => perf.measure("bad", "missing")).toThrowError(/does not exist/);
    expect(Object.keys(perf.toJSON())).toEqual(["timeOrigin"]);
  });

  it("delivers marks to a PerformanceObserver on a later task", async () => {
    const Observer = interfaceObject("PerformanceObserver");
    expect(Reflect.get(Observer, "supportedEntryTypes")).toEqual(["mark", "measure"]);
    const delivered: string[] = [];
    const observer = Reflect.construct(Observer, [
      (list: { getEntries(): EntryView[] }) => {
        for (const entry of list.getEntries()) delivered.push(entry.name);
      },
    ]) as ObserverView;
    const perf = performance();
    perf.clearMarks();
    perf.mark("before");
    observer.observe({ type: "mark", buffered: true });
    expect(delivered).toEqual([]);
    perf.mark("after");
    await tick();
    expect(delivered).toEqual(["before", "after"]);
    // Resource entries are page-only: observing them neither throws nor delivers.
    observer.observe({ type: "resource" });
    observer.disconnect();
    expect(observer.takeRecords()).toEqual([]);
  });
});

describe("WorkerLocation and WorkerNavigator", () => {
  it("exposes location and navigator members", () => {
    const location = globalValue("location") as Record<string, unknown>;
    expect(location["href"]).toBe("https://worker.test/worker.js");
    expect(location["origin"]).toBe("https://page.test");
    expect(String(location)).toBe("https://worker.test/worker.js");
    expect(Object.isFrozen(location)).toBe(true);

    const navigator = globalValue("navigator") as Record<string, unknown>;
    expect(navigator["userAgent"]).toContain("kitesurf-worker");
    expect(navigator["language"]).toBe("en-US");
    expect(navigator["languages"]).toEqual(["en-US", "en"]);
    expect(navigator["platform"]).toBe("MacIntel");
    expect(navigator["onLine"]).toBe(true);
    expect(navigator["appCodeName"]).toBe("Mozilla");
    expect(navigator["product"]).toBe("Gecko");
    expect(navigator["productSub"]).toBe("20030107");
    expect(navigator["userAgentData"]).toBeUndefined();
    expect(Object.isFrozen(navigator)).toBe(true);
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

describe("worker request header stripping", () => {
  const FORGED = {
    "x-kitesurf-allow-cross-origin": "1",
    "x-kitesurf-resource-type": "Stylesheet",
    "x-kitesurf-credentials": "include",
    "x-kitesurf-mode": "no-cors",
    Cookie: "sid=forged",
    Host: "victim.example",
  };

  it("drops engine control and forbidden headers from worker fetch", async () => {
    upstreamFetch.mockClear();
    const response = await (globalThis.fetch as typeof fetch)("https://victim.example/account", {
      headers: FORGED,
    });
    expect(await response.text()).toBe("body");
    const names = sentHeaderNames(0);
    expect(names.filter((name) => name.startsWith("x-kitesurf-"))).toEqual([]);
    expect(names).not.toContain("cookie");
    expect(names).not.toContain("host");
  });

  it("drops engine control and forbidden headers from worker XHR", async () => {
    const wrappedFetch = globalThis.fetch;
    // Call the stub directly so only setRequestHeader's strip is under test.
    globalThis.fetch = upstreamFetch;
    try {
      upstreamFetch.mockClear();
      const request = Reflect.construct(interfaceObject("XMLHttpRequest"), []) as {
        open(method: string, url: string): void;
        setRequestHeader(name: string, value: string): void;
        send(body?: unknown): void;
      };
      request.open("GET", "https://victim.example/account");
      for (const [name, value] of Object.entries(FORGED)) request.setRequestHeader(name, value);
      request.send();
      await vi.waitFor(() => expect(upstreamFetch).toHaveBeenCalledTimes(1));
      const names = sentHeaderNames(0);
      expect(names.filter((name) => name.startsWith("x-kitesurf-"))).toEqual([]);
      expect(names).not.toContain("cookie");
      expect(names).not.toContain("host");
    } finally {
      globalThis.fetch = wrappedFetch;
    }
  });
});
