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
let workerOrigin = "null";
let topLevelDone = false;
let idleCheckScheduled = false;
let activeFetches = 0;
let activeStreams = 0;
let activeFileReads = 0;
const activeTimers = new Set<unknown>();
const activeBroadcastChannels = new Set<object>();

function hasMessageListener(): boolean {
  if (handlers.get("message")) return true;
  const list = listeners.get("message");
  return list !== undefined && list.length > 0;
}

// Reclaim a finished worker that has no message listener, pending timers,
// in-flight fetches/body reads, open EventSource/WebSocket streams, or active BroadcastChannels.
// https://html.spec.whatwg.org/multipage/workers.html#the-worker's-lifetime
function scheduleIdleCloseCheck(): void {
  if (
    !topLevelDone ||
    closing ||
    idleCheckScheduled ||
    hasMessageListener() ||
    activeTimers.size > 0 ||
    activeFetches > 0 ||
    activeStreams > 0 ||
    activeFileReads > 0 ||
    activeBroadcastChannels.size > 0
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
      activeStreams === 0 &&
      activeFileReads === 0 &&
      activeBroadcastChannels.size === 0
    ) {
      workerClose();
    }
  }, 0);
}

export function markTopLevelDone(): void {
  topLevelDone = true;
  scheduleIdleCloseCheck();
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

export function markWorkerEventTrusted(event: unknown, trusted = true): void {
  if (!event || typeof event !== "object") return;
  try {
    Object.defineProperty(event, "isTrusted", {
      value: trusted,
      writable: false,
      enumerable: true,
      configurable: true,
    });
  } catch {}
}

export function reportException(error: unknown): void {
  const info = errorInfo(error, scriptUrl);
  const event = new ErrorEventClass("error", { ...info, error });
  markWorkerEventTrusted(event, true);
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
  workerOrigin = params.origin || "null";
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
    markWorkerEventTrusted(event, false);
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
  defineValue("BroadcastChannel", WorkerBroadcastChannel);
  if (!("FileReader" in scope)) defineValue("FileReader", WorkerFileReader);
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
  installMessageChannel(
    scope,
    () => MessageEventClass,
    undefined,
    undefined,
    undefined,
    markWorkerEventTrusted,
  );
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

interface BroadcastListenerEntry {
  type: string;
  src: unknown;
  fn: Listener;
  once: boolean;
  handler: boolean;
}

const broadcastChannelsByName = new Map<string, Set<WorkerBroadcastChannel>>();

class WorkerBroadcastChannel extends EventTarget {
  private readonly _name: string;
  _closed = false;
  private _listeners: BroadcastListenerEntry[] = [];
  private _onmessage: Listener | null = null;
  private _onmessageerror: Listener | null = null;

  constructor(name?: unknown) {
    super();
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to construct 'BroadcastChannel': 1 argument required, but only 0 present.",
      );
    }
    this._name = String(name);
    let peers = broadcastChannelsByName.get(this._name);
    if (!peers) {
      peers = new Set();
      broadcastChannelsByName.set(this._name, peers);
    }
    peers.add(this);
  }

  get name(): string {
    return this._name;
  }

  get onmessage(): Listener | null {
    return this._onmessage;
  }

  set onmessage(handler: unknown) {
    const next = isListener(handler) ? handler : null;
    this._onmessage = this._setHandler("message", this._onmessage, next);
  }

  get onmessageerror(): Listener | null {
    return this._onmessageerror;
  }

  set onmessageerror(handler: unknown) {
    const next = isListener(handler) ? handler : null;
    this._onmessageerror = this._setHandler("messageerror", this._onmessageerror, next);
  }

  private _hasActiveListener(): boolean {
    if (this._onmessage || this._onmessageerror) return true;
    return this._listeners.some(
      (entry) => entry.type === "message" || entry.type === "messageerror",
    );
  }

  private _syncActive(): void {
    if (!this._closed && this._hasActiveListener()) {
      activeBroadcastChannels.add(this);
    } else if (activeBroadcastChannels.delete(this)) {
      scheduleIdleCloseCheck();
    }
  }

  private _setHandler(
    type: "message" | "messageerror",
    current: Listener | null,
    next: Listener | null,
  ): Listener | null {
    const index = this._listeners.findIndex((entry) => entry.handler && entry.type === type);
    if (next === null) {
      if (index >= 0) this._listeners.splice(index, 1);
    } else if (current !== null && index >= 0) {
      const existing = this._listeners[index];
      if (existing) {
        existing.fn = next;
        existing.src = next;
      }
    } else {
      this._listeners.push({ type, src: next, fn: next, once: false, handler: true });
    }
    this._syncActive();
    return next;
  }

  addEventListener(type: string, listener: unknown, options?: unknown): void {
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
      options && typeof options === "object"
        ? (options as { once?: unknown; signal?: unknown })
        : {};
    const signal = opts.signal instanceof AbortSignal ? opts.signal : undefined;
    if (signal?.aborted) return;
    const key = String(type);
    if (
      this._listeners.some(
        (entry) => !entry.handler && entry.type === key && entry.src === listener,
      )
    ) {
      return;
    }
    this._listeners.push({ type: key, src: listener, fn, once: !!opts.once, handler: false });
    this._syncActive();
    signal?.addEventListener?.("abort", () => this.removeEventListener(key, listener), {
      once: true,
    });
  }

  removeEventListener(type: string, listener: unknown): void {
    const key = String(type);
    const index = this._listeners.findIndex(
      (entry) => !entry.handler && entry.type === key && entry.src === listener,
    );
    if (index >= 0) {
      this._listeners.splice(index, 1);
      this._syncActive();
    }
  }

  dispatchEvent(event: Event): boolean {
    markWorkerEventTrusted(event, false);
    return this._dispatch(event);
  }

  private _dispatch(event: Event): boolean {
    for (const prop of ["target", "currentTarget", "srcElement"] as const) {
      try {
        Object.defineProperty(event, prop, {
          value: this,
          configurable: true,
          enumerable: true,
        });
      } catch {}
    }
    const type = event.type;
    for (const entry of this._listeners.slice()) {
      if (entry.type !== type) continue;
      if (entry.once) this.removeEventListener(type, entry.src);
      try {
        entry.fn.call(this, event);
      } catch (error) {
        reportException(error);
      }
    }
    return !event.defaultPrevented;
  }

  _receive(origin: string, data: unknown): void {
    if (closing || this._closed) return;
    const cloned = structuredClone(data);
    const event = new MessageEventClass("message", { data: cloned, origin });
    markWorkerEventTrusted(event, true);
    this._dispatch(event);
  }

  postMessage(message?: unknown): void {
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'postMessage' on 'BroadcastChannel': " +
          "1 argument required, but only 0 present.",
      );
    }
    if (this._closed) {
      throw new DOMException("BroadcastChannel is closed", "InvalidStateError");
    }
    const cloned = structuredClone(message);
    const peers = broadcastChannelsByName.get(this._name);
    if (peers) {
      for (const peer of [...peers]) {
        if (peer === this) continue;
        nativeSetTimeout(() => {
          if (!closing && !peer._closed) peer._receive(workerOrigin, cloned);
        }, 0);
      }
    }
    if (workerOrigin !== "null" && workerOrigin !== "") {
      hooks.send({
        event: "worker.broadcastChannelPost",
        params: { name: this._name, data: cloned },
      });
    }
  }

  close(): void {
    if (this._closed) return;
    this._closed = true;
    const peers = broadcastChannelsByName.get(this._name);
    if (peers) {
      peers.delete(this);
      if (peers.size === 0) broadcastChannelsByName.delete(this._name);
    }
    this._syncActive();
  }
}

Object.defineProperty(WorkerBroadcastChannel, "name", { value: "BroadcastChannel" });
Object.defineProperty(WorkerBroadcastChannel.prototype, Symbol.toStringTag, {
  value: "BroadcastChannel",
  configurable: true,
});

export function deliverBroadcastToScope(name: string, origin: string, data: unknown): void {
  if (closing) return;
  const peers = broadcastChannelsByName.get(name);
  if (!peers) return;
  for (const peer of [...peers]) {
    nativeSetTimeout(() => {
      if (!closing && !peer._closed) peer._receive(origin, data);
    }, 0);
  }
}

type FileReaderEventType = "loadstart" | "progress" | "load" | "abort" | "error" | "loadend";

class WorkerFileReader extends EventTarget {
  static readonly EMPTY = 0;
  static readonly LOADING = 1;
  static readonly DONE = 2;

  readyState = 0;
  result: string | ArrayBuffer | null = null;
  error: unknown = null;

  private _gen = 0;
  private _inFlight = false;
  private _listeners: BroadcastListenerEntry[] = [];
  private _handlers = new Map<FileReaderEventType, Listener | null>();

  get EMPTY(): number {
    return 0;
  }
  get LOADING(): number {
    return 1;
  }
  get DONE(): number {
    return 2;
  }

  private _getHandler(type: FileReaderEventType): Listener | null {
    return this._handlers.get(type) ?? null;
  }

  private _setHandler(type: FileReaderEventType, handler: unknown): void {
    const current = this._getHandler(type);
    const next = isListener(handler) ? handler : null;
    const index = this._listeners.findIndex((entry) => entry.handler && entry.type === type);
    if (next === null) {
      if (index >= 0) this._listeners.splice(index, 1);
    } else if (current !== null && index >= 0) {
      const existing = this._listeners[index];
      if (existing) {
        existing.fn = next;
        existing.src = next;
      }
    } else {
      this._listeners.push({ type, src: next, fn: next, once: false, handler: true });
    }
    this._handlers.set(type, next);
  }

  get onloadstart(): Listener | null {
    return this._getHandler("loadstart");
  }
  set onloadstart(handler: unknown) {
    this._setHandler("loadstart", handler);
  }
  get onprogress(): Listener | null {
    return this._getHandler("progress");
  }
  set onprogress(handler: unknown) {
    this._setHandler("progress", handler);
  }
  get onload(): Listener | null {
    return this._getHandler("load");
  }
  set onload(handler: unknown) {
    this._setHandler("load", handler);
  }
  get onabort(): Listener | null {
    return this._getHandler("abort");
  }
  set onabort(handler: unknown) {
    this._setHandler("abort", handler);
  }
  get onerror(): Listener | null {
    return this._getHandler("error");
  }
  set onerror(handler: unknown) {
    this._setHandler("error", handler);
  }
  get onloadend(): Listener | null {
    return this._getHandler("loadend");
  }
  set onloadend(handler: unknown) {
    this._setHandler("loadend", handler);
  }

  addEventListener(type: string, listener: unknown, options?: unknown): void {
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
      options && typeof options === "object"
        ? (options as { once?: unknown; signal?: unknown })
        : {};
    const signal = opts.signal instanceof AbortSignal ? opts.signal : undefined;
    if (signal?.aborted) return;
    const key = String(type);
    if (
      this._listeners.some(
        (entry) => !entry.handler && entry.type === key && entry.src === listener,
      )
    ) {
      return;
    }
    this._listeners.push({ type: key, src: listener, fn, once: !!opts.once, handler: false });
    signal?.addEventListener?.("abort", () => this.removeEventListener(key, listener), {
      once: true,
    });
  }

  removeEventListener(type: string, listener: unknown): void {
    const key = String(type);
    const index = this._listeners.findIndex(
      (entry) => !entry.handler && entry.type === key && entry.src === listener,
    );
    if (index >= 0) this._listeners.splice(index, 1);
  }

  dispatchEvent(event: Event): boolean {
    markWorkerEventTrusted(event, false);
    return this._dispatch(event);
  }

  private _dispatch(event: Event): boolean {
    for (const prop of ["target", "currentTarget", "srcElement"] as const) {
      try {
        Object.defineProperty(event, prop, {
          value: this,
          configurable: true,
          enumerable: true,
        });
      } catch {}
    }
    const type = event.type;
    for (const entry of this._listeners.slice()) {
      if (entry.type !== type) continue;
      if (entry.once) this.removeEventListener(type, entry.src);
      try {
        entry.fn.call(this, event);
      } catch (error) {
        reportException(error);
      }
    }
    return !event.defaultPrevented;
  }

  private _fire(
    type: FileReaderEventType,
    progress?: { lengthComputable: boolean; loaded: number; total: number },
  ): void {
    if (closing) return;
    const event = new NativeEvent(type);
    if (progress) {
      for (const [k, v] of Object.entries(progress)) {
        try {
          Object.defineProperty(event, k, { value: v, configurable: true, enumerable: true });
        } catch {}
      }
    }
    markWorkerEventTrusted(event, true);
    this._dispatch(event);
  }

  private _finishRead(checkIdle = true): void {
    if (!this._inFlight) return;
    this._inFlight = false;
    activeFileReads = Math.max(0, activeFileReads - 1);
    if (checkIdle) scheduleIdleCloseCheck();
  }

  private _read(
    blob: unknown,
    readType: "text" | "arrayBuffer" | "dataURL" | "binaryString",
    encoding?: string,
  ): void {
    if (this.readyState === 1) {
      throw new DOMException(
        "Failed to execute read on 'FileReader': The object is already busy reading Blobs.",
        "InvalidStateError",
      );
    }
    if (!(blob instanceof Blob)) {
      throw new TypeError(
        "Failed to execute read on 'FileReader': parameter 1 is not of type 'Blob'.",
      );
    }
    const gen = ++this._gen;
    this.readyState = 1;
    this.result = null;
    this.error = null;
    if (!this._inFlight) {
      this._inFlight = true;
      activeFileReads += 1;
    }
    const later = (task: () => void): void => {
      nativeSetTimeout(() => {
        if (closing || this._gen !== gen) return;
        task();
      }, 0);
    };
    queueMicrotask(() => {
      if (closing || this._gen !== gen) return;
      this._fire("loadstart");
    });
    void blob
      .arrayBuffer()
      .then((buffer: ArrayBuffer) => {
        if (closing || this._gen !== gen) return;
        const bytes = new Uint8Array(buffer);
        let value: string | ArrayBuffer;
        if (readType === "arrayBuffer") {
          value = buffer;
        } else if (readType === "text") {
          try {
            value = new TextDecoder(encoding || "utf-8").decode(bytes);
          } catch {
            value = "";
          }
        } else {
          let binary = "";
          for (let i = 0; i < bytes.length; i++) {
            const b = bytes[i];
            if (b !== undefined) binary += String.fromCharCode(b);
          }
          if (readType === "binaryString") {
            value = binary;
          } else {
            const mediaType = blob.type || "application/octet-stream";
            value = `data:${mediaType};base64,${btoa(binary)}`;
          }
        }
        later(() => {
          this.result = value;
          this.readyState = 2;
          this._finishRead(false);
          this._fire("progress", {
            lengthComputable: true,
            loaded: bytes.length,
            total: bytes.length,
          });
          if (this._gen === gen) this._fire("load");
          if (this._gen === gen) this._fire("loadend");
          scheduleIdleCloseCheck();
        });
      })
      .catch((error: unknown) => {
        if (closing || this._gen !== gen) return;
        later(() => {
          this.error = error;
          this.readyState = 2;
          this._finishRead(false);
          this._fire("error");
          if (this._gen === gen) this._fire("loadend");
          scheduleIdleCloseCheck();
        });
      });
  }

  readAsText(blob: unknown, encoding?: string): void {
    this._read(blob, "text", encoding);
  }

  readAsArrayBuffer(blob: unknown): void {
    this._read(blob, "arrayBuffer");
  }

  readAsDataURL(blob: unknown): void {
    this._read(blob, "dataURL");
  }

  readAsBinaryString(blob: unknown): void {
    this._read(blob, "binaryString");
  }

  abort(): void {
    if (this.readyState === 0) {
      this.result = null;
      return;
    }
    if (this.readyState === 2) return;
    const abortGen = ++this._gen;
    this.readyState = 2;
    this.result = null;
    this._finishRead(false);
    this._fire("abort");
    if (this._gen === abortGen) this._fire("loadend");
    scheduleIdleCloseCheck();
  }
}

Object.defineProperty(WorkerFileReader, "name", { value: "FileReader" });
Object.defineProperty(WorkerFileReader.prototype, Symbol.toStringTag, {
  value: "FileReader",
  configurable: true,
});

export function deliverToScope(data: unknown, includeUserActivation = false): void {
  if (closing) return;
  const event = new MessageEventClass("message", { data });
  const userActivation = includeUserActivation
    ? Object.freeze({ isActive: false, hasBeenActive: false })
    : null;
  try {
    Object.defineProperty(event, "userActivation", {
      value: userActivation,
      configurable: true,
      enumerable: true,
    });
  } catch {}
  markWorkerEventTrusted(event, true);
  dispatchOnScope("message", event);
}
