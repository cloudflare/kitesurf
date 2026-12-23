// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Builds DedicatedWorkerGlobalScope APIs, message dispatch, and worker error events.

import type {
  WorkerErrorInfo,
  WorkerStartParams,
  WorkerUpstreamMessage,
} from "@kitesurf/jsrpc-types/dedicated-worker";
import { installMessageChannel } from "@kitesurf/page-script/message-channel";
import { holdsSharedMemory } from "@kitesurf/page-script/shared-memory";

type Listener = (this: unknown, ...args: unknown[]) => unknown;

function isListener(value: unknown): value is Listener {
  return typeof value === "function";
}

function hasHandleEvent(value: unknown): value is { handleEvent(event: unknown): unknown } {
  return (
    typeof value === "object" &&
    value !== null &&
    "handleEvent" in value &&
    typeof value.handleEvent === "function"
  );
}

function isIterable(value: unknown): value is Iterable<unknown> {
  return (
    (typeof value === "object" || typeof value === "function") &&
    value !== null &&
    Symbol.iterator in value &&
    typeof value[Symbol.iterator] === "function"
  );
}

interface ScopeHooks {
  send(message: WorkerUpstreamMessage): void;
}

const scope: object = globalThis;
const NativeEvent = Event;
// Capture bound host methods before worker code can replace globals or lose their receiver.
const nativeAddEventListener = globalThis.addEventListener?.bind(globalThis);
const nativeSetTimeout = globalThis.setTimeout.bind(globalThis);
const nativeSetInterval = globalThis.setInterval.bind(globalThis);
const nativeClearTimeout = globalThis.clearTimeout.bind(globalThis);
const nativeClearInterval = globalThis.clearInterval.bind(globalThis);
const NativeURL = URL;

let hooks: ScopeHooks = { send: () => {} };
let closing = false;
let nameValue = "";
let topLevelDone = false;
let idleCheckScheduled = false;
let activeFetches = 0;
let activeStreams = 0;
const activeTimers = new Set<unknown>();

function hasMessageListener(): boolean {
  if (handlers.get("message")) return true;
  const list = listeners.get("message");
  return list !== undefined && list.length > 0;
}

// Reclaim a finished worker that has no message listener, pending timers,
// in-flight fetches/body reads, or open EventSource/WebSocket streams.
// https://html.spec.whatwg.org/multipage/workers.html#the-worker's-lifetime
function scheduleIdleCloseCheck(): void {
  if (
    !topLevelDone ||
    closing ||
    idleCheckScheduled ||
    hasMessageListener() ||
    activeTimers.size > 0 ||
    activeFetches > 0 ||
    activeStreams > 0
  ) {
    return;
  }
  idleCheckScheduled = true;
  nativeSetTimeout(() => {
    idleCheckScheduled = false;
    if (
      topLevelDone &&
      !closing &&
      !hasMessageListener() &&
      activeTimers.size === 0 &&
      activeFetches === 0 &&
      activeStreams === 0
    ) {
      workerClose();
    }
  }, 0);
}

export function markTopLevelDone(): void {
  topLevelDone = true;
  scheduleIdleCloseCheck();
}

export function trackActiveRequest(delta: 1 | -1): void {
  activeFetches = Math.max(0, activeFetches + delta);
  if (delta < 0) scheduleIdleCloseCheck();
}

interface ListenerRecord {
  fn: Listener;
  src: unknown;
  once: boolean;
  removed: boolean;
}
const listeners = new Map<string, ListenerRecord[]>();
const handlers = new Map<string, Listener | null>();

function addListener(type: string, listener: unknown, options: unknown): void {
  let fn: Listener | null = null;
  if (isListener(listener)) {
    fn = listener;
  } else if (hasHandleEvent(listener)) {
    fn = function (event: unknown) {
      return listener.handleEvent(event);
    };
  }
  if (!fn) return;
  const opts: { once?: unknown; signal?: unknown } =
    options && typeof options === "object" ? options : {};
  const signal = opts.signal instanceof AbortSignal ? opts.signal : undefined;
  if (signal?.aborted) return;
  const list = listeners.get(type) ?? [];
  if (list.some((r) => r.src === listener)) return;
  const record: ListenerRecord = { fn, src: listener, once: !!opts.once, removed: false };
  list.push(record);
  listeners.set(type, list);
  signal?.addEventListener?.("abort", () => removeListener(type, listener), { once: true });
}

function removeListener(type: string, listener: unknown): void {
  const list = listeners.get(type);
  if (!list) return;
  const i = list.findIndex((r) => r.src === listener);
  const record = list[i];
  if (!record) return;
  record.removed = true;
  list.splice(i, 1);
  if (type === "message") scheduleIdleCloseCheck();
}

function defineEventTarget(event: Event): void {
  for (const key of ["target", "currentTarget", "srcElement"]) {
    try {
      Object.defineProperty(event, key, { value: scope, configurable: true });
    } catch {}
  }
}

export function dispatchOnScope(type: string, event: Event): boolean {
  defineEventTarget(event);
  let handled = false;
  const handler = handlers.get(type);
  const records = (listeners.get(type) ?? []).slice();
  const list: Array<{ fn: Listener; record: ListenerRecord | null }> = records.map((record) => ({
    fn: record.fn,
    record,
  }));
  if (handler) list.unshift({ fn: handler, record: null });
  for (const { fn, record } of list) {
    if (record) {
      if (record.removed) continue;
      if (record.once) removeListener(type, record.src);
    }
    try {
      if (fn === handler && type === "error" && event instanceof ErrorEventClass) {
        if (
          fn.call(scope, event.message, event.filename, event.lineno, event.colno, event.error) ===
          true
        ) {
          handled = true;
        }
        continue;
      }
      fn.call(scope, event);
    } catch (error) {
      if (type !== "error") reportException(error);
    }
  }
  return handled || event.defaultPrevented;
}

export class ErrorEventClass extends NativeEvent {
  message: string;
  filename: string;
  lineno: number;
  colno: number;
  error: unknown;
  constructor(type: string, init: Partial<WorkerErrorInfo> & { error?: unknown } = {}) {
    super(type, { cancelable: true });
    this.message = String(init.message ?? "");
    this.filename = String(init.filename ?? "");
    this.lineno = Number(init.lineno ?? 0) | 0;
    this.colno = Number(init.colno ?? 0) | 0;
    this.error = init.error;
  }
}

// HTML's ImageData: `new ImageData(w, h)` or `new ImageData(data, w, h?)`.
export class ImageDataClass {
  readonly data: Uint8ClampedArray;
  readonly width: number;
  readonly height: number;
  readonly colorSpace = "srgb";
  constructor(a: unknown, b: unknown, c?: unknown) {
    if (a instanceof Uint8ClampedArray) {
      if (a.length === 0 || a.length % 4 !== 0) {
        throw new DOMException(
          "The input data length is not a nonzero multiple of 4.",
          "InvalidStateError",
        );
      }
      const w = Number(b) >>> 0;
      if (w === 0 || (a.length / 4) % w !== 0) {
        throw new DOMException(
          "The input data length is not a multiple of (4 * width).",
          "IndexSizeError",
        );
      }
      const h = c === undefined ? a.length / 4 / w : Number(c) >>> 0;
      if (h * w * 4 !== a.length) {
        throw new DOMException(
          "The input data length is not equal to (4 * width * height).",
          "IndexSizeError",
        );
      }
      this.data = a;
      this.width = w;
      this.height = h;
      return;
    }
    const w = Number(a) >>> 0;
    const h = Number(b) >>> 0;
    if (w === 0 || h === 0) {
      throw new DOMException("The source width and height must be non-zero.", "IndexSizeError");
    }
    this.data = new Uint8ClampedArray(w * h * 4);
    this.width = w;
    this.height = h;
  }
}
Object.defineProperty(ImageDataClass, "name", { value: "ImageData" });

export class MessageEventClass extends NativeEvent {
  data: unknown;
  origin: string;
  lastEventId: string;
  source: null;
  ports: readonly unknown[];
  constructor(type: string, init: { data?: unknown; origin?: string; lastEventId?: string } = {}) {
    super(type);
    this.data = init.data;
    this.origin = init.origin ?? "";
    this.lastEventId = init.lastEventId ?? "";
    this.source = null;
    this.ports = Object.freeze([]);
  }
}

export function errorInfo(error: unknown, scriptUrl: string): WorkerErrorInfo {
  const e = typeof error === "object" && error !== null ? error : null;
  const message =
    e && "message" in e
      ? `Uncaught ${String(("name" in e ? e.name : undefined) ?? "Error")}: ${String(e.message)}`
      : `Uncaught ${String(error)}`;
  let lineno = 0;
  let colno = 0;
  const stack = e && "stack" in e && typeof e.stack === "string" ? e.stack : "";
  const match = /__ks_worker_script\.js:(\d+):(\d+)/.exec(stack);
  if (match) {
    lineno = Math.max(0, Number(match[1]) - SCRIPT_LINE_OFFSET);
    colno = Number(match[2]);
  }
  return { message, filename: scriptUrl, lineno, colno };
}

export const SCRIPT_LINE_OFFSET = 3;

let scriptUrl = "";

export function reportException(error: unknown): void {
  const info = errorInfo(error, scriptUrl);
  const event = new ErrorEventClass("error", { ...info, error });
  const handled = dispatchOnScope("error", event);
  if (!handled) {
    try {
      console.error(info.message);
    } catch {}
    hooks.send({ event: "worker.error", params: info });
  }
}

export function isClosing(): boolean {
  return closing;
}

function workerPostMessage(message: unknown, transferOrOptions?: unknown): void {
  if (arguments.length === 0) {
    throw new TypeError(
      "Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': 1 argument required, but only 0 present.",
    );
  }
  const data = cloneForPost(message, transferOrOptions);
  hooks.send({ event: "worker.message", params: { data } });
}

export function cloneForPost(message: unknown, transferOrOptions?: unknown): unknown {
  let transfer: unknown[] = [];
  if (transferOrOptions !== undefined && transferOrOptions !== null) {
    if (typeof transferOrOptions !== "object") {
      throw new TypeError("Transfer list must be an object");
    }
    if (isIterable(transferOrOptions)) {
      transfer = Array.from(transferOrOptions);
    } else if ("transfer" in transferOrOptions && transferOrOptions.transfer !== undefined) {
      const list = transferOrOptions.transfer;
      if (!isIterable(list)) throw new TypeError("Transfer list must be iterable");
      transfer = Array.from(list);
    }
  }
  const buffers: ArrayBuffer[] = [];
  for (const item of transfer) {
    if ((typeof item !== "object" && typeof item !== "function") || item === null) {
      throw new TypeError(
        "Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': Transfer list items must be objects",
      );
    }
    if (!(item instanceof ArrayBuffer)) {
      throw new DOMException(
        "Only ArrayBuffers can be transferred to or from a worker",
        "DataCloneError",
      );
    }
    buffers.push(item);
  }
  const data = buffers.length
    ? structuredClone(message, { transfer: buffers })
    : structuredClone(message);
  if (holdsSharedMemory(data)) {
    throw new DOMException(
      "Failed to execute 'postMessage' on 'DedicatedWorkerGlobalScope': SharedArrayBuffer transfer requires self.crossOriginIsolated.",
      "DataCloneError",
    );
  }
  return data;
}

function workerClose(): void {
  if (closing) return;
  closing = true;
  // Announce closure on a later native task so earlier posts can reach the creator.
  queueMicrotask(() => {
    nativeSetTimeout(() => hooks.send({ event: "worker.closed", params: {} }), 0);
  });
}

// A muted script is a cross-origin one: its errors surface as NetworkError, not as themselves.
export type ImportedScript = ({ run: () => void } | { error: unknown }) & { muted: boolean };

// The page prefetched these before the worker started (see WorkerImportedScript), keyed by URL.
const importedScripts = new Map<string, ImportedScript>();
let importBase = "";

export function registerImportedScript(url: string, script: ImportedScript): void {
  importedScripts.set(url, script);
}

// https://html.spec.whatwg.org/multipage/workers.html#import-scripts-into-worker-global-scope
function importScripts(...urls: unknown[]): void {
  const prefix = "Failed to execute 'importScripts' on 'WorkerGlobalScope': ";
  const hrefs = urls.map((value) => {
    const spec = String(value);
    try {
      return (importBase ? new NativeURL(spec, importBase) : new NativeURL(spec)).href;
    } catch {
      throw new DOMException(`${prefix}The URL '${spec}' is invalid.`, "SyntaxError");
    }
  });
  // Every URL parses before anything runs; the scripts then run in order, so a script that
  // failed to load stops only the ones after it.
  for (const href of hrefs) {
    const script = importedScripts.get(href);
    const networkError = () =>
      new DOMException(`${prefix}The script at '${href}' failed to load.`, "NetworkError");
    if (!script) throw networkError();
    if ("error" in script) throw script.muted ? networkError() : script.error;
    if (!script.muted) {
      script.run();
      continue;
    }
    try {
      script.run();
    } catch {
      throw networkError();
    }
  }
}

function defineValue(key: string, value: unknown, writable = true): void {
  Object.defineProperty(scope, key, { value, writable, configurable: true, enumerable: true });
}

function defineHandler(type: string): void {
  Object.defineProperty(scope, "on" + type, {
    configurable: true,
    enumerable: true,
    get: () => handlers.get(type) ?? null,
    set: (fn: unknown) => {
      handlers.set(type, isListener(fn) ? fn : null);
      if (type === "message" && !isListener(fn)) scheduleIdleCloseCheck();
    },
  });
}

function workerLocation(url: string): Record<string, unknown> {
  const u = new URL(url);
  const loc: Record<string, unknown> = {
    href: u.href,
    origin: u.origin,
    protocol: u.protocol,
    host: u.host,
    hostname: u.hostname,
    port: u.port,
    pathname: u.pathname,
    search: u.search,
    hash: u.hash,
    toString: () => u.href,
  };
  Object.defineProperty(loc, Symbol.toStringTag, { value: "WorkerLocation" });
  return Object.freeze(loc);
}

export function installScope(params: WorkerStartParams, send: ScopeHooks["send"]): void {
  hooks = { send };
  scriptUrl = params.url;
  importBase = params.importBase;
  nameValue = params.name;
  defineValue("self", scope);
  defineValue("name", nameValue);
  defineValue("postMessage", workerPostMessage);
  defineValue("close", workerClose);
  defineValue("importScripts", importScripts);
  defineValue("location", workerLocation(params.url), false);
  const nav = {
    userAgent: params.navigator.userAgent,
    language: params.navigator.language,
    languages: Object.freeze(params.navigator.languages.slice()),
    platform: params.navigator.platform,
    onLine: true,
    hardwareConcurrency: 1,
    appName: "Netscape",
    appVersion: params.navigator.userAgent.replace(/^Mozilla\//, ""),
    product: "Gecko",
  };
  Object.defineProperty(nav, Symbol.toStringTag, { value: "WorkerNavigator" });
  defineValue("navigator", Object.freeze(nav), false);
  defineValue("addEventListener", (type: string, l: unknown, options?: unknown) =>
    addListener(String(type), l, options),
  );
  defineValue("removeEventListener", (type: string, l: unknown) => removeListener(String(type), l));
  defineValue("dispatchEvent", (event: Event) => {
    dispatchOnScope(event.type, event);
    return !event.defaultPrevented;
  });
  for (const type of [
    "message",
    "messageerror",
    "error",
    "rejectionhandled",
    "unhandledrejection",
  ]) {
    defineHandler(type);
  }
  defineValue("ErrorEvent", ErrorEventClass);
  defineValue("MessageEvent", MessageEventClass);
  // workerd has no ImageData. MapLibre's worker serializer tests
  // `x instanceof ImageData` without a typeof guard, so every reply failed.
  if (!("ImageData" in scope)) defineValue("ImageData", ImageDataClass);
  const workerGlobalScope = illegalConstructor("WorkerGlobalScope");
  const dedicatedWorkerGlobalScope = illegalConstructor("DedicatedWorkerGlobalScope");
  Object.setPrototypeOf(dedicatedWorkerGlobalScope.prototype, workerGlobalScope.prototype);
  defineValue("WorkerGlobalScope", workerGlobalScope);
  defineValue("DedicatedWorkerGlobalScope", dedicatedWorkerGlobalScope);
  installWorkerClock(params.timeOrigin);
  installUncaughtReporting();
  installFormDataBlobFix();
  installMessageChannel(scope, () => MessageEventClass);
}

// Normalizes Blob/File entries in native FormData.set/append so a plain Blob gets the spec
// default filename "blob" and a renamed File preserves its original lastModified timestamp.
function installFormDataBlobFix(): void {
  const NativeFormData = globalThis.FormData;
  const NativeBlob = globalThis.Blob;
  const NativeFile = globalThis.File;
  if (
    typeof NativeFormData !== "function" ||
    typeof NativeBlob !== "function" ||
    typeof NativeFile !== "function"
  ) {
    return;
  }
  const proto = NativeFormData.prototype;
  const normalize = (value: Blob, hasFilename: boolean, filename: unknown): File => {
    const isFile = value instanceof NativeFile;
    if (isFile && !hasFilename) return value;
    const resolvedName = hasFilename ? String(filename) : "blob";
    const opts: FilePropertyBag = isFile
      ? { type: value.type, lastModified: value.lastModified }
      : { type: value.type };
    return new NativeFile([value], resolvedName, opts);
  };
  for (const method of ["append", "set"] as const) {
    const orig: unknown = Reflect.get(proto, method);
    if (typeof orig !== "function") continue;
    const wrapped = function (
      this: unknown,
      name: unknown,
      value: unknown,
      ...rest: unknown[]
    ): unknown {
      if (arguments.length >= 2 && value instanceof NativeBlob) {
        const filename = rest[0];
        const hasFilename = rest.length >= 1 && filename !== undefined;
        return Reflect.apply(orig, this, [name, normalize(value, hasFilename, filename)]);
      }
      return Reflect.apply(orig, this, arguments);
    };
    Object.defineProperty(wrapped, "name", { value: method, configurable: true });
    Object.defineProperty(proto, method, {
      value: wrapped,
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }
}

function illegalConstructor(name: string): { prototype: object } {
  const cls = class {
    constructor() {
      throw new TypeError("Illegal constructor");
    }
  };
  Object.defineProperty(cls, "name", { value: name });
  Object.defineProperty(cls, Symbol.hasInstance, { value: (v: unknown) => v === scope });
  return cls;
}

function installWorkerClock(createdAt: number): void {
  const perf: unknown = Reflect.get(globalThis, "performance");
  if (typeof perf !== "object" || perf === null || !("now" in perf)) return;
  const nowFn = perf.now;
  if (typeof nowFn !== "function") return;
  const nativeNow = (): number => Number(Reflect.apply(nowFn, perf, []));
  const nativeOrigin =
    "timeOrigin" in perf && typeof perf.timeOrigin === "number" ? perf.timeOrigin : 0;
  const current = nativeNow();
  const requested = Number.isFinite(createdAt) ? createdAt - nativeOrigin : current;
  const startedAt = Math.min(requested, current);
  const timeOrigin = nativeOrigin + startedAt;
  try {
    Object.defineProperty(perf, "now", {
      value: function now() {
        return nativeNow() - startedAt;
      },
      writable: true,
      configurable: true,
      enumerable: true,
    });
    Object.defineProperty(perf, "timeOrigin", {
      get: () => timeOrigin,
      configurable: true,
      enumerable: true,
    });
  } catch (error) {
    console.debug("[kitesurf-worker] could not move performance's time origin:", error);
  }
}

const RESPONSE_BODY_METHODS = ["arrayBuffer", "text", "json", "blob", "bytes", "formData"] as const;

function trackAsyncFetchOp(fn: () => unknown): Promise<unknown> {
  activeFetches += 1;
  try {
    return Promise.resolve(fn()).finally(() => {
      activeFetches -= 1;
      scheduleIdleCloseCheck();
    });
  } catch (error) {
    activeFetches -= 1;
    scheduleIdleCloseCheck();
    throw error;
  }
}

function wrapAsyncIteratorActivity(iterator: unknown): unknown {
  if (!iterator || typeof iterator !== "object") return iterator;
  const origNext: unknown = Reflect.get(iterator, "next");
  if (typeof origNext === "function") {
    Object.defineProperty(iterator, "next", {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...nextArgs: unknown[]) {
        return trackAsyncFetchOp(() => Reflect.apply(origNext, this, nextArgs));
      },
    });
  }
  return iterator;
}

function wrapReadableStreamActivity(body: object): void {
  const origGetReader: unknown = Reflect.get(body, "getReader");
  if (typeof origGetReader === "function") {
    Object.defineProperty(body, "getReader", {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...readerArgs: unknown[]) {
        const reader: unknown = Reflect.apply(origGetReader, this, readerArgs);
        if (!reader || typeof reader !== "object") return reader;
        const origRead: unknown = Reflect.get(reader, "read");
        if (typeof origRead === "function") {
          Object.defineProperty(reader, "read", {
            configurable: true,
            writable: true,
            value: function (this: unknown, ...readArgs: unknown[]) {
              return trackAsyncFetchOp(() => Reflect.apply(origRead, this, readArgs));
            },
          });
        }
        return reader;
      },
    });
  }

  const origPipeTo: unknown = Reflect.get(body, "pipeTo");
  if (typeof origPipeTo === "function") {
    Object.defineProperty(body, "pipeTo", {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...pipeArgs: unknown[]) {
        return trackAsyncFetchOp(() => Reflect.apply(origPipeTo, this, pipeArgs));
      },
    });
  }

  const origPipeThrough: unknown = Reflect.get(body, "pipeThrough");
  if (typeof origPipeThrough === "function") {
    Object.defineProperty(body, "pipeThrough", {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...pipeArgs: unknown[]) {
        const out: unknown = Reflect.apply(origPipeThrough, this, pipeArgs);
        if (out && typeof out === "object") wrapReadableStreamActivity(out);
        return out;
      },
    });
  }

  const origTee: unknown = Reflect.get(body, "tee");
  if (typeof origTee === "function") {
    Object.defineProperty(body, "tee", {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...teeArgs: unknown[]) {
        const pair: unknown = Reflect.apply(origTee, this, teeArgs);
        if (Array.isArray(pair)) {
          for (const branch of pair) {
            if (branch && typeof branch === "object") wrapReadableStreamActivity(branch);
          }
        }
        return pair;
      },
    });
  }

  const origAsyncIter: unknown = Reflect.get(body, Symbol.asyncIterator);
  if (typeof origAsyncIter === "function") {
    Object.defineProperty(body, Symbol.asyncIterator, {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...iterArgs: unknown[]) {
        return wrapAsyncIteratorActivity(Reflect.apply(origAsyncIter, this, iterArgs));
      },
    });
  }
}

function wrapResponseBodyReads(res: unknown): unknown {
  if (!res || typeof res !== "object") return res;
  for (const method of RESPONSE_BODY_METHODS) {
    const orig: unknown = Reflect.get(res, method);
    if (typeof orig !== "function") continue;
    Object.defineProperty(res, method, {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...bodyArgs: unknown[]) {
        return trackAsyncFetchOp(() => Reflect.apply(orig, this, bodyArgs));
      },
    });
  }
  const origClone: unknown = Reflect.get(res, "clone");
  if (typeof origClone === "function") {
    Object.defineProperty(res, "clone", {
      configurable: true,
      writable: true,
      value: function (this: unknown, ...cloneArgs: unknown[]) {
        return wrapResponseBodyReads(Reflect.apply(origClone, this, cloneArgs));
      },
    });
  }
  const body: unknown = Reflect.get(res, "body");
  if (body && typeof body === "object") {
    wrapReadableStreamActivity(body);
  }
  return res;
}

function installFetchActivityTracking(): void {
  const currentFetch: unknown = Reflect.get(globalThis, "fetch");
  if (typeof currentFetch !== "function") return;
  defineValue("fetch", function fetch(this: unknown, ...args: unknown[]): Promise<unknown> {
    return trackAsyncFetchOp(() =>
      Promise.resolve(Reflect.apply(currentFetch, this, args)).then((res) =>
        wrapResponseBodyReads(res),
      ),
    );
  });
}

function trackOpenStream(streamName: "EventSource" | "WebSocket"): void {
  const BaseCtor: unknown = Reflect.get(globalThis, streamName);
  if (typeof BaseCtor !== "function") return;
  const TrackedStream = new Proxy(BaseCtor, {
    construct(target, argArray, newTarget): object {
      const instance: unknown = Reflect.construct(target, argArray, newTarget);
      if (!instance || typeof instance !== "object") {
        throw new TypeError(`${streamName} constructor did not return an object`);
      }
      activeStreams += 1;
      let released = false;
      const release = () => {
        if (released) return;
        released = true;
        activeStreams = Math.max(0, activeStreams - 1);
        scheduleIdleCloseCheck();
      };
      const origClose: unknown = Reflect.get(instance, "close");
      if (typeof origClose === "function") {
        Object.defineProperty(instance, "close", {
          configurable: true,
          writable: true,
          value: function (this: unknown, ...closeArgs: unknown[]) {
            release();
            return Reflect.apply(origClose, this, closeArgs);
          },
        });
      }
      const addEvt: unknown = Reflect.get(instance, "addEventListener");
      if (typeof addEvt === "function") {
        Reflect.apply(addEvt, instance, ["close", release, { once: true }]);
        if (streamName === "EventSource") {
          Reflect.apply(addEvt, instance, [
            "error",
            () => {
              // EventSource.CLOSED === 2; EventSource does not dispatch a "close" event.
              if (Reflect.get(instance, "readyState") === 2) release();
            },
          ]);
        }
      }
      return instance;
    },
  });
  defineValue(streamName, TrackedStream);
}

function installUncaughtReporting(): void {
  const wrap = (cb: unknown): unknown => {
    if (typeof cb !== "function") return cb;
    return function (this: unknown, ...args: unknown[]) {
      if (closing) return;
      try {
        return Reflect.apply(cb, this, args);
      } catch (error) {
        reportException(error);
      }
    };
  };
  defineValue(
    "setTimeout",
    function setTimeout(cb: unknown, ms?: number, ...args: unknown[]): unknown {
      const wrapped = wrap(cb);
      let handle: unknown;
      handle = Reflect.apply(nativeSetTimeout, globalThis, [
        function (this: unknown, ...cbArgs: unknown[]) {
          activeTimers.delete(handle);
          try {
            if (typeof wrapped === "function") return Reflect.apply(wrapped, this, cbArgs);
          } finally {
            scheduleIdleCloseCheck();
          }
        },
        ms,
        ...args,
      ]);
      activeTimers.add(handle);
      return handle;
    },
  );
  defineValue(
    "setInterval",
    function setInterval(cb: unknown, ms?: number, ...args: unknown[]): unknown {
      const handle = Reflect.apply(nativeSetInterval, globalThis, [wrap(cb), ms, ...args]);
      activeTimers.add(handle);
      return handle;
    },
  );
  defineValue("clearTimeout", function clearTimeout(id?: unknown): void {
    activeTimers.delete(id);
    Reflect.apply(nativeClearTimeout, globalThis, [id]);
    scheduleIdleCloseCheck();
  });
  defineValue("clearInterval", function clearInterval(id?: unknown): void {
    activeTimers.delete(id);
    Reflect.apply(nativeClearInterval, globalThis, [id]);
    scheduleIdleCloseCheck();
  });
  installFetchActivityTracking();
  trackOpenStream("EventSource");
  trackOpenStream("WebSocket");
  try {
    nativeAddEventListener?.("unhandledrejection", (native: Event) => {
      const event = new NativeEvent("unhandledrejection", { cancelable: true });
      Object.defineProperty(event, "reason", {
        value: "reason" in native ? native.reason : undefined,
      });
      Object.defineProperty(event, "promise", {
        value: "promise" in native ? native.promise : undefined,
      });
      const handled = dispatchOnScope("unhandledrejection", event);
      if (handled) native.preventDefault();
    });
  } catch (error) {
    console.debug("[kitesurf-worker] could not listen for unhandledrejection:", error);
  }
}

export function deliverToScope(data: unknown): void {
  if (closing) return;
  dispatchOnScope("message", new MessageEventClass("message", { data }));
}
