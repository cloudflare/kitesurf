// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Worker-realm parity: URL statics, reportError, Web Locks and the createImageBitmap option
// checks, installed on a fresh mock worker global. The worker-script and page-script modules load
// through vi.importActual, so engine's tsconfig never checks them.

import { beforeAll, describe, expect, it, vi } from "vitest";

interface ProgressEventInitLike extends EventInit {
  lengthComputable?: boolean;
  loaded?: number;
  total?: number;
}

interface ErrorEventInitLike extends EventInit {
  message?: string;
  filename?: string;
  lineno?: number;
  colno?: number;
  error?: unknown;
}

interface FileApiEnvLike {
  global: Record<PropertyKey, unknown>;
  EventTarget?: new () => unknown;
  ProgressEvent?: new (type: string, init?: ProgressEventInitLike) => Event;
  DOMException?: new (message?: string, name?: string) => Error;
  queueTask?: (task: () => void) => void;
}

interface InstallersLike {
  installStreamsCompat?: (target: Record<PropertyKey, unknown>) => void;
  installFileApiCompat?: (env: FileApiEnvLike) => void;
  installUrlPatternShim?: (targetGlobal: object) => void;
  installWebCryptoCompat?: (targetGlobal: object) => void;
}

interface WorkerCompatOptionsLike {
  origin?: string;
  scriptUrl?: string;
  installers?: InstallersLike;
  EventTarget?: new () => unknown;
  ProgressEvent?: new (type: string, init?: ProgressEventInitLike) => Event;
  ErrorEvent?: new (type: string, init?: ErrorEventInitLike) => Event;
  DOMException?: new (message?: string, name?: string) => Error;
  queueTask?: (task: () => void) => void;
  dispatchError?: (event: Event) => boolean;
}

interface ReportErrorOptionsLike {
  scriptUrl?: string;
  ErrorEvent?: new (type: string, init?: ErrorEventInitLike) => Event;
  dispatchError?: (event: Event) => boolean;
}

interface LockLike {
  readonly name: string;
  readonly mode: string;
}

interface LockInfoLike {
  readonly name: string;
  readonly mode: string;
  readonly clientId: string;
}

interface LockSnapshotLike {
  readonly held: LockInfoLike[];
  readonly pending: LockInfoLike[];
}

interface LockOptionsLike {
  mode?: "exclusive" | "shared";
  ifAvailable?: boolean;
  steal?: boolean;
  signal?: AbortSignal;
}

interface LockManagerLike {
  request(name: string, callback: (lock: LockLike | null) => unknown): Promise<unknown>;
  request(
    name: string,
    options: LockOptionsLike,
    callback: (lock: LockLike | null) => unknown,
  ): Promise<unknown>;
  query(): Promise<LockSnapshotLike>;
}

interface WorkerCompatHandleLike {
  lockManager: LockManagerLike;
  reset(): void;
}

interface WorkerCompatModule {
  installWorkerCompat(
    target: Record<PropertyKey, unknown>,
    options?: WorkerCompatOptionsLike,
  ): WorkerCompatHandleLike;
  installUrlStatics(target: Record<PropertyKey, unknown>): void;
  installReportError(target: Record<PropertyKey, unknown>, options?: ReportErrorOptionsLike): void;
  installWebLocks(
    target: Record<PropertyKey, unknown>,
    options?: { origin?: string },
  ): LockManagerLike;
  patchWorkerCreateImageBitmap(target: Record<PropertyKey, unknown>): void;
}

interface FileReaderLike {
  readyState: number;
  result: string | ArrayBuffer | null;
  error: Error | null;
  readAsText(blob: Blob, encoding?: string): void;
  abort(): void;
  addEventListener(
    type: string,
    listener: (event: Event) => void,
    options?: { once?: boolean },
  ): void;
  removeEventListener(type: string, listener: (event: Event) => void): void;
}

interface UrlStaticLike {
  new (url: string, base?: string): URL;
  parse(url: unknown, base?: unknown): URL | null;
  canParse(url: unknown, base?: unknown): boolean;
}

interface UrlPatternLike {
  generate(component: string, groups?: unknown): string;
}

interface UrlPatternConstructorLike {
  new (input?: unknown, baseURL?: string): UrlPatternLike;
  compareComponent(component: string, left: unknown, right: unknown): number;
}

// workerd's native EventTarget invokes an `on<type>` property itself, which would double-fire the
// FileReader handler wrappers. The page realm supplies dom-shim's EventTarget, which does not, so
// the mock worker realm uses this equivalent listener list instead.
class TestEventTarget {
  #listeners = new Map<string, Array<{ listener: (event: Event) => void; once: boolean }>>();
  addEventListener(
    type: string,
    listener: (event: Event) => void,
    options?: { once?: boolean },
  ): void {
    const record = { listener, once: options?.once === true };
    const list = this.#listeners.get(type);
    if (list === undefined) this.#listeners.set(type, [record]);
    else list.push(record);
  }
  removeEventListener(type: string, listener: (event: Event) => void): void {
    const list = this.#listeners.get(type);
    if (list === undefined) return;
    this.#listeners.set(
      type,
      list.filter((record) => record.listener !== listener),
    );
  }
  dispatchEvent(event: Event): boolean {
    const list = this.#listeners.get(event.type);
    if (list !== undefined) {
      for (const record of list.slice()) {
        if (record.once) this.removeEventListener(event.type, record.listener);
        record.listener.call(this, event);
      }
    }
    return true;
  }
}

class TestProgressEvent extends Event {
  readonly lengthComputable: boolean;
  readonly loaded: number;
  readonly total: number;
  constructor(type: string, init: ProgressEventInitLike = {}) {
    super(type, { bubbles: init.bubbles ?? false, cancelable: init.cancelable ?? false });
    this.lengthComputable = init.lengthComputable ?? false;
    this.loaded = init.loaded ?? 0;
    this.total = init.total ?? 0;
  }
}

class TestErrorEvent extends Event {
  readonly message: string;
  readonly filename: string;
  readonly lineno: number;
  readonly colno: number;
  readonly error: unknown;
  constructor(type: string, init: ErrorEventInitLike = {}) {
    super(type, { bubbles: init.bubbles ?? false, cancelable: init.cancelable ?? false });
    this.message = init.message ?? "";
    this.filename = init.filename ?? "";
    this.lineno = init.lineno ?? 0;
    this.colno = init.colno ?? 0;
    this.error = init.error ?? null;
  }
}

class RawFileList {
  [index: number]: File;
  declare readonly length: number;
  constructor(files: File[]) {
    Object.assign(this, files);
    Object.defineProperty(this, "length", {
      value: files.length,
      writable: false,
      enumerable: false,
    });
  }
  item(index: number): File | null {
    const offset = Number(index) >>> 0;
    return offset < this.length ? (this[offset] ?? null) : null;
  }
  [Symbol.iterator](): Iterator<File> {
    let index = 0;
    return {
      next: (): IteratorResult<File> => {
        if (index >= this.length) return { done: true, value: undefined };
        const value = this[index] as File;
        index += 1;
        return { done: false, value };
      },
    };
  }
}

class TestFileReaderSync {
  readAsText(): string {
    return "";
  }
}

class TestWorkerNavigator {}

interface ImageBitmapCall {
  readonly source: unknown;
  readonly args: unknown[];
}

const imageBitmapCalls: ImageBitmapCall[] = [];

// Mirrors worker-canvas's arity check: extra arguments must be 0, 1 or at least 4.
function fakeCreateImageBitmap(source: unknown, ...args: unknown[]): Promise<unknown> {
  if (args.length !== 0 && args.length !== 1 && args.length < 4) {
    throw new TypeError("Failed to execute 'createImageBitmap': 1, 2 or 5 arguments required.");
  }
  imageBitmapCalls.push({ source, args });
  return Promise.resolve({ source, args });
}

const NATIVE_GLOBALS = [
  "Event",
  "EventTarget",
  "DOMException",
  "Blob",
  "File",
  "URL",
  "URLPattern",
  "crypto",
  "CryptoKey",
  "structuredClone",
  "fetch",
  "Request",
  "Response",
  "Headers",
  "ReadableStream",
  "ReadableStreamDefaultReader",
  "ReadableStreamBYOBReader",
  "ReadableStreamDefaultController",
  "ReadableByteStreamController",
  "ReadableStreamBYOBRequest",
  "WritableStream",
  "WritableStreamDefaultWriter",
  "WritableStreamDefaultController",
  "TransformStream",
  "TransformStreamDefaultController",
  "CountQueuingStrategy",
  "ByteLengthQueuingStrategy",
  "TextDecoder",
  "TextEncoder",
  "btoa",
  "atob",
  "AbortController",
  "AbortSignal",
] as const;

const WINDOW_ONLY_INTERFACES = [
  "Window",
  "Document",
  "Navigator",
  "Location",
  "History",
  "Screen",
  "HTMLCanvasElement",
  "CanvasRenderingContext2D",
  "UIEvent",
  "MouseEvent",
] as const;

let workerCompat: WorkerCompatModule;
let fileApiCompat: { installFileApiCompat(env: FileApiEnvLike): void };
let streamsCompat: { installStreamsCompat(target: Record<PropertyKey, unknown>): void };
let urlPatternShim: { installUrlPatternShim(targetGlobal: object): void };
let webCryptoCompat: { installWebCryptoCompat(targetGlobal: object): void };
let scope: Record<PropertyKey, unknown>;
let handle: WorkerCompatHandleLike;
const dispatchedErrors: Event[] = [];

function createScope(): Record<PropertyKey, unknown> {
  const target: Record<PropertyKey, unknown> = Object.create(null);
  for (const name of NATIVE_GLOBALS) {
    const value: unknown = Reflect.get(globalThis, name);
    if (value !== undefined) target[name] = value;
  }
  target.FileList = RawFileList;
  target.FileReaderSync = TestFileReaderSync;
  target.WorkerNavigator = TestWorkerNavigator;
  target.navigator = Object.create(TestWorkerNavigator.prototype);
  target.ProgressEvent = TestProgressEvent;
  target.ErrorEvent = TestErrorEvent;
  target.createImageBitmap = fakeCreateImageBitmap;
  return target;
}

beforeAll(async () => {
  workerCompat = (await vi.importActual(
    "../../worker-script/src/worker-compat.ts",
  )) as WorkerCompatModule;
  fileApiCompat = (await vi.importActual(
    "../../page-script/src/file-api-compat.ts",
  )) as typeof fileApiCompat;
  streamsCompat = (await vi.importActual(
    "../../page-script/src/streams-compat.ts",
  )) as typeof streamsCompat;
  urlPatternShim = (await vi.importActual(
    "../../page-script/src/urlpattern-shim.ts",
  )) as typeof urlPatternShim;
  webCryptoCompat = (await vi.importActual(
    "../../page-script/src/webcrypto-compat.ts",
  )) as typeof webCryptoCompat;

  scope = createScope();
  handle = workerCompat.installWorkerCompat(scope, {
    origin: "https://worker.test",
    scriptUrl: "https://worker.test/worker.js",
    installers: {
      installStreamsCompat: streamsCompat.installStreamsCompat,
      installFileApiCompat: fileApiCompat.installFileApiCompat,
      installUrlPatternShim: urlPatternShim.installUrlPatternShim,
      installWebCryptoCompat: webCryptoCompat.installWebCryptoCompat,
    },
    EventTarget: TestEventTarget,
    ProgressEvent: TestProgressEvent,
    ErrorEvent: TestErrorEvent,
    DOMException,
    queueTask: (task) => {
      setTimeout(task, 0);
    },
    dispatchError: (event) => {
      dispatchedErrors.push(event);
      return true;
    },
  });
});

function member(target: Record<PropertyKey, unknown>, name: string): unknown {
  return Reflect.get(target, name);
}

function constructorOf<T>(target: Record<PropertyKey, unknown>, name: string): T {
  const value = member(target, name);
  if (typeof value !== "function") throw new Error(`${name} is not installed`);
  return value as T;
}

function apply<T>(operation: unknown, thisArg: unknown, args: unknown[]): T {
  if (typeof operation !== "function") throw new Error("the operation is not a function");
  return Reflect.apply(operation, thisArg, args) as T;
}

function captureError(action: () => void): unknown {
  try {
    action();
  } catch (error) {
    return error;
  }
  return undefined;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, ms);
  });
}

function readText(reader: FileReaderLike, blob: Blob, encoding?: string): Promise<unknown> {
  return new Promise((resolve, reject) => {
    reader.addEventListener("loadend", () => resolve(reader.result), { once: true });
    reader.addEventListener("error", () => reject(reader.error ?? new Error("read failed")), {
      once: true,
    });
    if (encoding === undefined) reader.readAsText(blob);
    else reader.readAsText(blob, encoding);
  });
}

describe("injected page-script compat", () => {
  it("installs URLPattern compareComponent and generate", () => {
    const URLPatternCtor = constructorOf<UrlPatternConstructorLike>(scope, "URLPattern");
    expect(typeof URLPatternCtor.compareComponent).toBe("function");
    const first = new URLPatternCtor({ pathname: "/foo/a" });
    const second = new URLPatternCtor({ pathname: "/foo/b" });
    expect(URLPatternCtor.compareComponent("pathname", first, second)).toBe(-1);
    const pattern = new URLPatternCtor({ pathname: "/foo/:bar" });
    expect(pattern.generate("pathname", { bar: "baz" })).toBe("/foo/baz");
  });

  it("reads text with BOM and charset detection and reports progress", async () => {
    const FileReaderCtor = constructorOf<new () => FileReaderLike>(scope, "FileReader");
    const BlobCtor = constructorOf<typeof Blob>(scope, "Blob");
    const reader = new FileReaderCtor();
    const progress: TestProgressEvent[] = [];
    const done = new Promise<void>((resolve) => {
      reader.addEventListener("progress", (event) => {
        progress.push(event as TestProgressEvent);
      });
      reader.addEventListener("loadend", () => resolve(), { once: true });
    });
    reader.readAsText(new BlobCtor(["hello"]));
    await done;
    expect(progress).toHaveLength(1);
    expect(progress[0]?.lengthComputable).toBe(true);
    expect(progress[0]?.loaded).toBe(5);
    expect(progress[0]?.total).toBe(5);

    const bigEndian = [0xfe, 0xff, 0x00, 0x68, 0x00, 0x69];
    expect(await readText(new FileReaderCtor(), new BlobCtor([new Uint8Array(bigEndian)]))).toBe(
      "hi",
    );
    const bom = new BlobCtor([new Uint8Array([0xef, 0xbb, 0xbf, 0x68])]);
    expect(await readText(new FileReaderCtor(), bom)).toBe("h");
    const windows = new BlobCtor([new Uint8Array([0x80])], {
      type: "text/plain;charset=windows-1252",
    });
    expect(await readText(new FileReaderCtor(), windows)).toBe("\u20ac");
  });

  it("throws InvalidStateError for a concurrent read", () => {
    const FileReaderCtor = constructorOf<new () => FileReaderLike>(scope, "FileReader");
    const BlobCtor = constructorOf<typeof Blob>(scope, "Blob");
    const reader = new FileReaderCtor();
    reader.readAsText(new BlobCtor(["first"]));
    expect(reader.readyState).toBe(1);
    expect(captureError(() => reader.readAsText(new BlobCtor(["second"])))).toMatchObject({
      name: "InvalidStateError",
    });
    reader.abort();
  });

  it("upgrades Blob conversion, slice and text", async () => {
    const BlobCtor = constructorOf<typeof Blob>(scope, "Blob");
    const iterable = (): Iterable<string> => {
      const steps: IteratorResult<string>[] = [
        { done: false, value: "ab" },
        { done: false, value: "cde" },
        { done: true, value: undefined },
      ];
      let index = 0;
      return {
        [Symbol.iterator](): Iterator<string> {
          return {
            next: (): IteratorResult<string> => steps[index++] ?? { done: true, value: undefined },
          };
        },
      };
    };
    expect((Reflect.construct(BlobCtor, [iterable()]) as Blob).size).toBe(5);
    const surrogates = Reflect.construct(BlobCtor, [["abc\uDC00def"]]) as Blob;
    expect(await surrogates.text()).toBe("abc\uFFFDdef");
    const sliced = Reflect.construct(BlobCtor, [["abcd"]]) as Blob;
    expect(await sliced.slice(1.5, 3.5).text()).toBe("cd");
    const bom = new BlobCtor([new Uint8Array([0xef, 0xbb, 0xbf, 0x50])]);
    expect(await bom.text()).toBe("P");
  });

  it("accepts fractional and infinite highWaterMark and validates size first", () => {
    const ReadableStreamCtor = constructorOf<typeof ReadableStream>(scope, "ReadableStream");
    const WritableStreamCtor = constructorOf<typeof WritableStream>(scope, "WritableStream");
    const TransformStreamCtor = constructorOf<typeof TransformStream>(scope, "TransformStream");
    const CountQueuingStrategyCtor = constructorOf<
      new (init: unknown) => { highWaterMark: number }
    >(scope, "CountQueuingStrategy");
    expect(Reflect.construct(ReadableStreamCtor, [{}, { highWaterMark: Infinity }])).toBeInstanceOf(
      ReadableStream,
    );
    expect(Reflect.construct(WritableStreamCtor, [{}, { highWaterMark: 0.5 }])).toBeInstanceOf(
      WritableStream,
    );
    expect(
      Reflect.construct(TransformStreamCtor, [{}, undefined, { highWaterMark: Infinity }]),
    ).toBeInstanceOf(TransformStream);
    expect(new CountQueuingStrategyCtor({ highWaterMark: 0.5 }).highWaterMark).toBe(0.5);

    const strategyError = new Error("strategy");
    const strategy = {
      highWaterMark: NaN,
      get size(): number {
        throw strategyError;
      },
    };
    expect(captureError(() => Reflect.construct(ReadableStreamCtor, [{}, strategy]))).toBe(
      strategyError,
    );
  });

  it("clones a CryptoKey with structuredClone", async () => {
    const generated = await crypto.subtle.generateKey({ name: "AES-GCM", length: 128 }, true, [
      "encrypt",
    ]);
    const key = generated instanceof CryptoKey ? generated : generated.privateKey;
    const clone = apply<{ key: CryptoKey }>(member(scope, "structuredClone"), scope, [{ key }]);
    expect(clone.key).toBeInstanceOf(CryptoKey);
    expect(clone.key.algorithm).toMatchObject({ name: "AES-GCM" });
  });
});

describe("URL.parse and URL.canParse", () => {
  const CASES: ReadonlyArray<readonly [unknown, unknown, boolean]> = [
    [undefined, undefined, false],
    ["aaa:b", undefined, true],
    [undefined, "aaa:b", false],
    [undefined, "https://test:test/", false],
    ["aaa:/b", undefined, true],
    [undefined, "aaa:/b", true],
    ["https://test:test", undefined, false],
    ["a", "https://b/", true],
  ];

  it("matches the WPT canParse and parse matrix", () => {
    const UrlCtor = constructorOf<UrlStaticLike>(scope, "URL");
    for (const [url, base, expected] of CASES) {
      expect(UrlCtor.canParse(url, base)).toBe(expected);
      const parsed = UrlCtor.parse(url, base);
      if (!expected) {
        expect(parsed).toBeNull();
        continue;
      }
      expect(parsed?.href).toBe(
        new URL(String(url), base === undefined ? undefined : String(base)).href,
      );
    }
  });

  it("returns a unique object, rejects Symbols and requires an argument", () => {
    const UrlCtor = constructorOf<UrlStaticLike>(scope, "URL");
    expect(UrlCtor.parse("https://example/")).not.toBe(UrlCtor.parse("https://example/"));
    expect(() => UrlCtor.parse(Symbol("x"))).toThrow(TypeError);
    expect(() => UrlCtor.canParse(Symbol("x"))).toThrow(TypeError);
    expect(() => apply(UrlCtor.parse, UrlCtor, [])).toThrow(TypeError);
    expect(() => apply(UrlCtor.canParse, UrlCtor, [])).toThrow(TypeError);
  });

  it("installs both statics on a URL constructor that has neither", () => {
    class BareUrl {
      readonly href: string;
      constructor(url: string, base?: string) {
        this.href = base === undefined ? new URL(url).href : new URL(url, base).href;
      }
    }
    const target: Record<PropertyKey, unknown> = Object.create(null);
    target["URL"] = BareUrl;
    workerCompat.installUrlStatics(target);
    const parse = Reflect.get(BareUrl, "parse");
    const canParse = Reflect.get(BareUrl, "canParse");
    expect(Reflect.get(parse as object, "name")).toBe("parse");
    expect(Reflect.get(parse as object, "length")).toBe(1);
    expect(Reflect.get(canParse as object, "length")).toBe(1);
    expect(apply<boolean>(canParse, BareUrl, [undefined, "aaa:/b"])).toBe(true);
    expect(apply<boolean>(canParse, BareUrl, [undefined, "aaa:b"])).toBe(false);
    expect(apply<boolean>(canParse, BareUrl, ["https://test:test"])).toBe(false);
    expect(apply<{ href: string } | null>(parse, BareUrl, ["a", "https://b/"])?.href).toBe(
      new URL("a", "https://b/").href,
    );
    expect(apply<unknown>(parse, BareUrl, ["https://test:test"])).toBeNull();
    expect(() => apply(parse, BareUrl, [Symbol("x")])).toThrow(TypeError);
    expect(() => apply(parse, BareUrl, [])).toThrow(TypeError);
    expect(apply<object>(parse, BareUrl, ["https://example/"])).not.toBe(
      apply<object>(parse, BareUrl, ["https://example/"]),
    );
  });
});

describe("reportError", () => {
  it("requires one argument", () => {
    expect(() => apply(member(scope, "reportError"), scope, [])).toThrow(TypeError);
  });

  it("dispatches a cancelable non-bubbling ErrorEvent with the thrown error", () => {
    dispatchedErrors.length = 0;
    const error = new Error("boom");
    apply(member(scope, "reportError"), scope, [error]);
    expect(dispatchedErrors).toHaveLength(1);
    const event = dispatchedErrors[0] as TestErrorEvent;
    expect(event.type).toBe("error");
    expect(event.cancelable).toBe(true);
    expect(event.bubbles).toBe(false);
    expect(event.error).toBe(error);
    expect(event.message).toBe("Uncaught Error: boom");
    expect(event.filename).toBe("https://worker.test/worker.js");
  });

  it("does not recurse when a listener reports again", () => {
    const target: Record<PropertyKey, unknown> = Object.create(null);
    let calls = 0;
    workerCompat.installReportError(target, {
      ErrorEvent: TestErrorEvent,
      dispatchError: () => {
        calls += 1;
        apply(member(target, "reportError"), target, [new Error("nested")]);
        return true;
      },
    });
    apply(member(target, "reportError"), target, [new Error("outer")]);
    expect(calls).toBe(1);
  });

  it("falls back to target.dispatchEvent", () => {
    const target: Record<PropertyKey, unknown> = Object.create(null);
    const events: Event[] = [];
    target["dispatchEvent"] = (event: Event): boolean => {
      events.push(event);
      return true;
    };
    workerCompat.installReportError(target, { ErrorEvent: TestErrorEvent });
    apply(member(target, "reportError"), target, ["plain"]);
    expect(events).toHaveLength(1);
    expect((events[0] as TestErrorEvent).message).toBe("Uncaught plain");
  });
});

describe("Web Locks", () => {
  it("serializes exclusive locks and reports held and pending", async () => {
    const manager = handle.lockManager;
    const order: string[] = [];
    const first = manager.request("exclusive", async (lock) => {
      order.push("first-start");
      expect(lock?.mode).toBe("exclusive");
      await delay(10);
      order.push("first-end");
      return "first";
    });
    const second = manager.request("exclusive", (lock) => {
      order.push("second-start");
      expect(lock).not.toBeNull();
      return "second";
    });
    await delay(0);
    const snapshot = await manager.query();
    expect(snapshot.held.map((info) => info.name)).toContain("exclusive");
    expect(snapshot.pending.map((info) => info.name)).toContain("exclusive");
    await expect(first).resolves.toBe("first");
    await expect(second).resolves.toBe("second");
    expect(order).toEqual(["first-start", "first-end", "second-start"]);
  });

  it("exposes brand-checked interfaces and navigator.locks", () => {
    const LockCtor = constructorOf<new () => unknown>(scope, "Lock");
    const LockManagerCtor = constructorOf<new () => unknown>(scope, "LockManager");
    expect(() => new LockCtor()).toThrow(TypeError);
    expect(() => new LockManagerCtor()).toThrow(TypeError);
    expect(Object.prototype.toString.call(handle.lockManager)).toBe("[object LockManager]");
    const prototype = Reflect.get(LockCtor, "prototype") as object;
    const descriptor = Object.getOwnPropertyDescriptor(prototype, "name");
    expect(() => apply(descriptor?.get, {}, [])).toThrow(TypeError);
    const navigator = member(scope, "navigator") as object;
    expect(Reflect.get(navigator, "locks")).toBe(handle.lockManager);
    const navigatorPrototype = Reflect.get(
      constructorOf<object>(scope, "WorkerNavigator"),
      "prototype",
    ) as object;
    expect(Object.getOwnPropertyDescriptor(navigatorPrototype, "locks")?.get).toBeTypeOf(
      "function",
    );
  });

  it("rejects requests and queries from an opaque origin", async () => {
    const target: Record<PropertyKey, unknown> = Object.create(null);
    const manager = workerCompat.installWebLocks(target, { origin: "null" });
    await expect(manager.request("x", () => null)).rejects.toMatchObject({
      name: "SecurityError",
    });
    await expect(manager.query()).rejects.toMatchObject({ name: "SecurityError" });
  });
});

describe("createImageBitmap", () => {
  it("rejects invalid arity and enum values instead of throwing", async () => {
    const createImageBitmap = member(scope, "createImageBitmap");
    expect(Reflect.get(createImageBitmap as object, "name")).toBe("createImageBitmap");
    expect(Reflect.get(createImageBitmap as object, "length")).toBe(1);
    const source = {};
    await expect(apply<Promise<unknown>>(createImageBitmap, scope, [])).rejects.toBeInstanceOf(
      TypeError,
    );
    await expect(
      apply<Promise<unknown>>(createImageBitmap, scope, [source, {}, 0]),
    ).rejects.toBeInstanceOf(TypeError);
    for (const options of [
      { imageOrientation: "sideways" },
      { premultiplyAlpha: "maybe" },
      { colorSpaceConversion: "srgb" },
      { resizeQuality: "ultra" },
    ]) {
      await expect(
        apply<Promise<unknown>>(createImageBitmap, scope, [source, options]),
      ).rejects.toBeInstanceOf(TypeError);
    }
    const callsBefore = imageBitmapCalls.length;
    await expect(
      apply<Promise<unknown>>(createImageBitmap, scope, [
        source,
        {
          imageOrientation: "flipY",
          premultiplyAlpha: "none",
          colorSpaceConversion: "none",
          resizeQuality: "high",
        },
      ]),
    ).resolves.toBeDefined();
    expect(imageBitmapCalls.length).toBe(callsBefore + 1);
  });
});

describe("negative controls", () => {
  it("is idempotent per target", () => {
    const wrapper = member(scope, "createImageBitmap");
    const again = workerCompat.installWorkerCompat(scope, { origin: "https://worker.test" });
    expect(again).toBe(handle);
    expect(member(scope, "createImageBitmap")).toBe(wrapper);
    const navigator = member(scope, "navigator") as object;
    expect(Reflect.get(navigator, "locks")).toBe(handle.lockManager);
  });

  it("leaves FileReaderSync intact and constructible", () => {
    expect(member(scope, "FileReaderSync")).toBe(TestFileReaderSync);
    const FileReaderSyncCtor = constructorOf<new () => { readAsText(): string }>(
      scope,
      "FileReaderSync",
    );
    expect(new FileReaderSyncCtor().readAsText()).toBe("");
  });

  it("does not create Window-only interface objects", () => {
    for (const name of WINDOW_ONLY_INTERFACES) {
      expect(Object.hasOwn(scope, name), name).toBe(false);
    }
  });

  it("keeps the real worker globals it replaces configurable", () => {
    for (const name of ["reportError", "createImageBitmap"]) {
      const descriptor = Object.getOwnPropertyDescriptor(globalThis, name);
      expect(descriptor === undefined || descriptor.configurable === true, name).toBe(true);
    }
  });

  it("aborts pending lock requests on reset", async () => {
    const target: Record<PropertyKey, unknown> = Object.create(null);
    target.DOMException = DOMException;
    const isolated = workerCompat.installWorkerCompat(target, { origin: "https://worker.test" });
    const held = isolated.lockManager.request("held", () => new Promise(() => {}));
    const pending = isolated.lockManager.request("held", () => "never");
    await delay(0);
    isolated.reset();
    await expect(held).rejects.toMatchObject({ name: "AbortError" });
    await expect(pending).rejects.toMatchObject({ name: "AbortError" });
  });
});
