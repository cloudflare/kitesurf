// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Builds DedicatedWorkerGlobalScope APIs, message dispatch, and worker error events.

import type {
  WorkerErrorInfo,
  WorkerStartParams,
  WorkerUpstreamMessage,
} from "@kitesurf/jsrpc-types/dedicated-worker";
import {
  DOMMatrix,
  DOMMatrixReadOnly,
  DOMPoint,
  DOMPointReadOnly,
  DOMQuad,
} from "@kitesurf/dom-shim/geometry";
import { DOMRect, DOMRectReadOnly } from "@kitesurf/dom-shim/rect";
import { installFileApiCompat } from "@kitesurf/page-script/file-api-compat";
import { installMessageChannel } from "@kitesurf/page-script/message-channel";
import { holdsSharedMemory } from "@kitesurf/page-script/shared-memory";
import { installStreamsCompat } from "@kitesurf/page-script/streams-compat";
import { installWebLocks } from "@kitesurf/page-script/web-locks";
import {
  installPerformanceTimeline,
  publishGlobal,
  type PerformanceEventTarget,
} from "@kitesurf/page-script/performance-timeline";
import { installWebCryptoCompat } from "@kitesurf/page-script/webcrypto-compat";
import { isStrippedPageRequestHeader } from "@kitesurf/page-script/http-shared";
import { installUrlStatics } from "./url-statics.ts";
import { installXmlHttpRequest } from "./xhr.ts";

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

const scope: Record<PropertyKey, unknown> = globalThis as Record<PropertyKey, unknown>;
const NativeEvent = Event;
// Capture bound host methods before worker code can replace globals or lose their receiver.
const nativeAddEventListener = globalThis.addEventListener?.bind(globalThis);
const nativeSetTimeout = globalThis.setTimeout.bind(globalThis);
const nativeSetInterval = globalThis.setInterval.bind(globalThis);
const nativeClearTimeout = globalThis.clearTimeout.bind(globalThis);
const nativeClearInterval = globalThis.clearInterval.bind(globalThis);
const NativeURL = URL;
// Captured before page-script's fetch shim replaces the globals, so a page-patched class cannot
// hide the request's headers from the strip below.
const NativeHeaders = Headers;
const NativeRequest = Request;

let hooks: ScopeHooks = { send: () => {} };
let closing = false;
let nameValue = "";
let topLevelDone = false;
let idleCheckScheduled = false;
let activeFetches = 0;
let activeStreams = 0;
// page-script's compat layers and the performance observers deliver on queued tasks, so work
// started at top level needs the worker kept open until its task runs.
let activeQueuedTasks = 0;
const activeTimers = new Set<unknown>();

function hasMessageListener(): boolean {
  if (isListener(handlers.get("message"))) return true;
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
    activeStreams > 0 ||
    activeQueuedTasks > 0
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
      activeQueuedTasks === 0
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
// HTML EventHandler storage: null or the exact non-null object the script assigned. Only callable
// handlers are invoked on dispatch; a non-callable object is stored and returned but never called.
const handlers = new Map<string, unknown>();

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
  if (isListener(handler)) list.unshift({ fn: handler, record: null });
  for (const { fn, record } of list) {
    if (invokeListener(fn, record, type, event, handler)) handled = true;
    // stopImmediatePropagation() and stopPropagation() both end this dispatch.
    if (event.cancelBubble === true) break;
  }
  return handled || event.defaultPrevented;
}

/** Runs one listener, honoring once/removed records and the 5-argument onerror form. */
function invokeListener(
  fn: Listener,
  record: ListenerRecord | null,
  type: string,
  event: Event,
  handler: unknown,
): boolean {
  if (record !== null) {
    if (record.removed) return false;
    if (record.once) removeListener(type, record.src);
  }
  try {
    if (fn === handler && type === "error" && event instanceof ErrorEventClass) {
      const cancelled =
        fn.call(scope, event.message, event.filename, event.lineno, event.colno, event.error) ===
        true;
      if (!cancelled) return false;
      // HTML's onerror return value cancels the event; preventDefault is the same signal.
      if (event.cancelable) event.preventDefault();
      return true;
    }
    fn.call(scope, event);
  } catch (error) {
    if (type !== "error") reportException(error);
  }
  return false;
}

// ErrorEventInit defaults bubbles/composed/cancelable to false; reportException opts in to
// cancelable so an uncaught error can be cancelled by its listener.
function eventInitOptions(init: unknown): {
  cancelable: boolean;
  bubbles: boolean;
  composed: boolean;
} {
  const source = typeof init === "object" && init !== null ? init : {};
  return {
    cancelable: Reflect.get(source, "cancelable") === true,
    bubbles: Reflect.get(source, "bubbles") === true,
    composed: Reflect.get(source, "composed") === true,
  };
}

export class ErrorEventClass extends NativeEvent {
  message: string;
  filename: string;
  lineno: number;
  colno: number;
  error: unknown;
  constructor(
    type: string,
    init: Partial<WorkerErrorInfo> & {
      error?: unknown;
      cancelable?: boolean;
      bubbles?: boolean;
      composed?: boolean;
    } = {},
  ) {
    super(String(type), eventInitOptions(init));
    this.message = String(init.message ?? "");
    this.filename = String(init.filename ?? "");
    this.lineno = Number(init.lineno ?? 0) >>> 0;
    this.colno = Number(init.colno ?? 0) >>> 0;
    this.error = "error" in init ? init.error : null;
  }
}

// The worker realm has no PromiseRejectionEvent, CloseEvent, ProgressEvent or CustomEvent; these
// classes carry the init dictionary those worker interfaces expose.
export class PromiseRejectionEventClass extends NativeEvent {
  readonly promise: unknown;
  readonly reason: unknown;
  constructor(type: string, init?: unknown) {
    if (arguments.length < 2) {
      throw new TypeError("Failed to construct 'PromiseRejectionEvent': 2 arguments required.");
    }
    super(String(type), eventInitOptions(init));
    const source = typeof init === "object" && init !== null ? init : {};
    this.promise = Reflect.get(source, "promise");
    this.reason = Reflect.get(source, "reason");
  }
}

export class CloseEventClass extends NativeEvent {
  readonly wasClean: boolean;
  readonly code: number;
  readonly reason: string;
  constructor(type: string, init?: unknown) {
    super(String(type), eventInitOptions(init));
    const source = typeof init === "object" && init !== null ? init : {};
    this.wasClean = Reflect.get(source, "wasClean") === true;
    const code = Reflect.get(source, "code");
    this.code = code === undefined ? 0 : Number(code) | 0;
    const reason = Reflect.get(source, "reason");
    this.reason = reason === undefined ? "" : String(reason);
  }
}

export class ProgressEventClass extends NativeEvent {
  readonly lengthComputable: boolean;
  readonly loaded: number;
  readonly total: number;
  constructor(type: string, init?: unknown) {
    super(String(type), eventInitOptions(init));
    const source = typeof init === "object" && init !== null ? init : {};
    this.lengthComputable = Reflect.get(source, "lengthComputable") === true;
    const loaded = Reflect.get(source, "loaded");
    this.loaded = loaded === undefined ? 0 : Number(loaded);
    const total = Reflect.get(source, "total");
    this.total = total === undefined ? 0 : Number(total);
  }
}

export class CustomEventClass extends NativeEvent {
  detail: unknown;
  constructor(type: string, init?: unknown) {
    super(String(type), eventInitOptions(init));
    const source = typeof init === "object" && init !== null ? init : {};
    this.detail = Reflect.get(source, "detail");
  }
}

interface MessageEventInitLike {
  data?: unknown;
  origin?: string;
  lastEventId?: string;
  source?: unknown;
  ports?: readonly unknown[];
  userActivation?: unknown;
  bubbles?: boolean;
  cancelable?: boolean;
  composed?: boolean;
}

const trustedWorkerEvents = new WeakSet<object>();

export class MessageEventClass extends NativeEvent {
  data: unknown;
  origin: string;
  lastEventId: string;
  source: unknown;
  ports: readonly unknown[];
  userActivation: unknown;
  constructor(type: string, init: MessageEventInitLike = {}) {
    super(String(type), eventInitOptions(init));
    this.data = "data" in init ? init.data : null;
    this.origin = String(init.origin ?? "");
    this.lastEventId = String(init.lastEventId ?? "");
    this.source = init.source ?? null;
    this.ports = Object.freeze(Array.isArray(init.ports) ? init.ports.slice() : []);
    this.userActivation = init.userActivation ?? null;
    try {
      Object.defineProperty(this, "isTrusted", {
        get: () => trustedWorkerEvents.has(this),
        enumerable: true,
        configurable: false,
      });
    } catch {}
  }

  // eslint-disable-next-line max-params -- WebIDL requires this legacy positional signature.
  initMessageEvent(
    type: string,
    bubbles?: unknown,
    cancelable?: unknown,
    data?: unknown,
    origin?: unknown,
    lastEventId?: unknown,
    source?: unknown,
    ports?: unknown,
  ): void {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'initMessageEvent' on 'MessageEvent': 1 argument required, but only 0 present.",
      );
    }
    Object.defineProperty(this, "type", { value: String(type), configurable: true });
    Object.defineProperty(this, "bubbles", { value: bubbles === true, configurable: true });
    Object.defineProperty(this, "cancelable", { value: cancelable === true, configurable: true });
    this.data = data === undefined ? null : data;
    this.origin = String(origin ?? "");
    this.lastEventId = String(lastEventId ?? "");
    this.source = source ?? null;
    this.ports = Object.freeze(Array.isArray(ports) ? ports.slice() : []);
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
  const event = new ErrorEventClass("error", { ...info, error, cancelable: true });
  const handled = dispatchOnScope("error", event);
  if (!handled) {
    try {
      console.error(info.message);
    } catch {}
    hooks.send({ event: "worker.error", params: info });
  }
}

let reporting = false;

// HTML §8.1.7.3.6 reportError: report an exception to the global. A listener that reports again
// must not recurse.
function reportError(error: unknown): void {
  if (arguments.length < 1) {
    throw new TypeError(
      "Failed to execute 'reportError': 1 argument required, but only 0 present.",
    );
  }
  if (reporting) return;
  reporting = true;
  try {
    reportException(error);
  } finally {
    reporting = false;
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

// Interface objects are non-enumerable global properties, as WebIDL publishes them.
function defineInterface(name: string, value: unknown): void {
  Object.defineProperty(scope, name, {
    value,
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

function defineHandler(type: string): void {
  Object.defineProperty(scope, "on" + type, {
    configurable: true,
    enumerable: true,
    get: () => handlers.get(type) ?? null,
    set: (fn: unknown) => {
      const stored =
        typeof fn === "function" || (typeof fn === "object" && fn !== null) ? fn : null;
      handlers.set(type, stored);
      if (type === "message" && typeof stored !== "function") scheduleIdleCloseCheck();
    },
  });
}

function workerLocation(url: string, pageOrigin: string): Record<string, unknown> {
  const u = new URL(url);
  const loc: Record<string, unknown> = {
    href: u.href,
    // A dedicated worker is same-origin with its page; the script URL is a carrier.
    origin: pageOrigin || u.origin,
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

function workerNavigator(info: WorkerStartParams["navigator"]): Record<string, unknown> {
  const nav: Record<string, unknown> = {
    userAgent: info.userAgent,
    language: info.language,
    languages: Object.freeze(info.languages.slice()),
    platform: info.platform,
    onLine: true,
    hardwareConcurrency: 1,
    appName: "Netscape",
    appVersion: info.userAgent.replace(/^Mozilla\//, ""),
    appCodeName: "Mozilla",
    product: "Gecko",
    productSub: "20030107",
  };
  Object.defineProperty(nav, Symbol.toStringTag, { value: "WorkerNavigator" });
  return nav;
}

// page-script's Web Locks shim needs a writable navigator to add the locks accessor, so install
// them before the navigator is frozen.
function installWorkerWebLocks(navigator: object, origin: string): void {
  installWebLocks({
    global: scope,
    navigator,
    AbortSignal,
    DOMException,
    isSecureContext: true,
    getOrigin: () => origin,
  });
}

// /workers/semantics/interface-objects/002.worker.html: a worker global must not expose the
// Window-only interface objects that workerd inherits from its host prototype.
const WINDOW_ONLY_INTERFACES = [
  "Navigator",
  "Location",
  "History",
  "Screen",
  "BarProp",
  "External",
  "Window",
  "Document",
  "SharedWorker",
  "SharedWorkerGlobalScope",
  "ServiceWorkerGlobalScope",
  "PerformanceNavigationTiming",
  "HTMLCanvasElement",
  "CanvasRenderingContext2D",
  "CanvasPath",
  "UIEvent",
  "MouseEvent",
] as const;

function removeWindowOnlyInterfaces(): void {
  let cursor: object | null = scope;
  while (cursor !== null && cursor !== Object.prototype) {
    for (const name of WINDOW_ONLY_INTERFACES) {
      const descriptor = Object.getOwnPropertyDescriptor(cursor, name);
      if (descriptor?.configurable === true) Reflect.deleteProperty(cursor, name);
    }
    cursor = Object.getPrototypeOf(cursor) as object | null;
  }
}

// workerd's exposed EventTarget constructor is not the native prototype the global inherits
// from, so `self instanceof EventTarget` needs the global added to its brand check.
function allowScopeAsEventTarget(ctor: object): void {
  const nativeHasInstance: unknown = Reflect.get(Function.prototype, Symbol.hasInstance);
  if (typeof nativeHasInstance !== "function") return;
  if (Reflect.apply(nativeHasInstance, ctor, [scope]) === true) return;
  Object.defineProperty(ctor, Symbol.hasInstance, {
    configurable: true,
    value: function (this: unknown, value: unknown): boolean {
      if (value === scope) return true;
      return Reflect.apply(nativeHasInstance, this, [value]) === true;
    },
  });
}

const WORKER_GEOMETRY_INTERFACES = [
  [DOMPointReadOnly, "DOMPointReadOnly"],
  [DOMPoint, "DOMPoint"],
  [DOMRectReadOnly, "DOMRectReadOnly"],
  [DOMRect, "DOMRect"],
  [DOMQuad, "DOMQuad"],
  [DOMMatrixReadOnly, "DOMMatrixReadOnly"],
  [DOMMatrix, "DOMMatrix"],
] as const;

/** Installs the Geometry Interfaces on the worker global, leaving existing ones alone. */
function installWorkerGeometry(): void {
  for (const [ctor, name] of WORKER_GEOMETRY_INTERFACES) {
    if (name in scope) continue;
    defineInterface(name, ctor);
  }
}

// --- File API ----------------------------------------------------------------

const FILE_LIST_TOKEN = Symbol("kitesurfFileList");

// A worker has no file input, so nothing can produce a FileList, but FileList is exposed in
// workers and its constructor is illegal.
class FileListClass {
  #items: readonly unknown[];
  constructor(token: unknown, items: readonly unknown[]) {
    if (token !== FILE_LIST_TOKEN) throw new TypeError("Illegal constructor");
    this.#items = Object.freeze(items.slice());
  }
  get length(): number {
    return this.#items.length;
  }
  item(index: unknown): unknown {
    return this.#items[Number(index) >>> 0] ?? null;
  }
  [Symbol.iterator](): IterableIterator<unknown> {
    return this.#items[Symbol.iterator]();
  }
}

function asBlob(method: string, value: unknown): Blob {
  if (value instanceof Blob) return value;
  throw new TypeError(
    `Failed to execute '${method}' on 'FileReaderSync': parameter 1 is not of type 'Blob'.`,
  );
}

function unsupportedRead(method: string, blob: unknown): never {
  asBlob(method, blob);
  throw new DOMException(
    `Failed to execute '${method}' on 'FileReaderSync': Synchronous Blob reads are not supported in this runtime.`,
    "NotSupportedError",
  );
}

// FileAPI §7: FileReaderSync is constructible in workers, but workerd's Blob reads are async, so
// a synchronous read cannot be served and reports NotSupportedError.
class FileReaderSyncClass {
  readAsArrayBuffer(blob: unknown): never {
    return unsupportedRead("readAsArrayBuffer", blob);
  }
  readAsBinaryString(blob: unknown): never {
    return unsupportedRead("readAsBinaryString", blob);
  }
  readAsDataURL(blob: unknown): never {
    return unsupportedRead("readAsDataURL", blob);
  }
  readAsText(blob: unknown): never {
    return unsupportedRead("readAsText", blob);
  }
}

// --- Worker constructor -------------------------------------------------------

// Nested workers are not supported, but the interface object must exist on a worker global.
class WorkerClass extends EventTarget {
  constructor() {
    super();
    throw new DOMException("Nested workers are not supported.", "NotSupportedError");
  }
}

function installWorkerInterfaces(): void {
  defineInterface("FileList", FileListClass);
  defineInterface("FileReaderSync", FileReaderSyncClass);
  defineInterface("Worker", WorkerClass);
  installXmlHttpRequest({ ProgressEvent: ProgressEventClass, reportException });
}

// --- page-script compat -------------------------------------------------------

// page-script's compat layers fix workerd gaps the worker realm shares: FileReader and the Blob
// methods over it, stream highWaterMark validation, and CryptoKey structured clone.
function installPageScriptCompat(): void {
  installStreamsCompat(scope);
  installFileApiCompat({
    global: scope,
    ProgressEvent: ProgressEventClass,
    queueTask,
  });
  installWebCryptoCompat(scope);
}

// A queued task keeps the worker open until it runs.
function queueTask(task: () => void): void {
  activeQueuedTasks += 1;
  nativeSetTimeout(() => {
    try {
      task();
    } finally {
      activeQueuedTasks = Math.max(0, activeQueuedTasks - 1);
      scheduleIdleCloseCheck();
    }
  }, 0);
}

export function installScope(params: WorkerStartParams, send: ScopeHooks["send"]): void {
  hooks = { send };
  scriptUrl = params.url;
  importBase = params.importBase;
  nameValue = params.name;
  // WorkerGlobalScope.self is readonly: assignment in sloppy code is a no-op and the getter always
  // returns the global. https://html.spec.whatwg.org/multipage/workers.html#dom-self
  Object.defineProperty(scope, "self", {
    get: () => scope,
    configurable: true,
    enumerable: true,
  });
  defineValue("name", nameValue);
  defineValue("postMessage", workerPostMessage);
  defineValue("close", workerClose);
  defineValue("importScripts", importScripts);
  defineValue("location", workerLocation(params.url, params.origin), false);
  const nav = workerNavigator(params.navigator);
  installWorkerWebLocks(nav, params.origin);
  defineValue("navigator", Object.freeze(nav), false);
  defineValue("addEventListener", (type: string, l: unknown, options?: unknown) =>
    addListener(String(type), l, options),
  );
  defineValue("removeEventListener", (type: string, l: unknown) => removeListener(String(type), l));
  defineValue("dispatchEvent", (event: Event) => {
    if (!(event instanceof NativeEvent)) {
      throw new TypeError(
        "Failed to execute 'dispatchEvent' on 'EventTarget': parameter 1 is not of type 'Event'.",
      );
    }
    dispatchOnScope(event.type, event);
    return !event.defaultPrevented;
  });
  for (const type of [
    "message",
    "messageerror",
    "error",
    "rejectionhandled",
    "unhandledrejection",
    "online",
    "offline",
    "languagechange",
  ]) {
    defineHandler(type);
  }
  defineValue("ErrorEvent", ErrorEventClass);
  defineValue("MessageEvent", MessageEventClass);
  defineValue("ProgressEvent", ProgressEventClass);
  defineValue("PromiseRejectionEvent", PromiseRejectionEventClass);
  // The worker realm's own interfaces: a runtime's inherited CloseEvent/CustomEvent are not
  // own properties of the scope, and the realm's classes carry the worker init dictionaries.
  defineValue("CloseEvent", CloseEventClass);
  defineValue("CustomEvent", CustomEventClass);
  defineValue("reportError", reportError);
  const workerGlobalScope = illegalConstructor("WorkerGlobalScope");
  const dedicatedWorkerGlobalScope = illegalConstructor("DedicatedWorkerGlobalScope");
  Object.setPrototypeOf(dedicatedWorkerGlobalScope.prototype, workerGlobalScope.prototype);
  defineValue("WorkerGlobalScope", workerGlobalScope);
  defineValue("DedicatedWorkerGlobalScope", dedicatedWorkerGlobalScope);
  // workerd has no ImageData. MapLibre's worker serializer tests
  // `x instanceof ImageData` without a typeof guard, so every reply failed.
  if (!("ImageData" in scope)) defineValue("ImageData", ImageDataClass);
  removeWindowOnlyInterfaces();
  installWorkerGeometry();
  installWorkerInterfaces();
  installPageScriptCompat();
  installUrlStatics(NativeURL);
  const WorkerEventTarget = Reflect.get(scope, "EventTarget") as
    | { new (): EventTarget; readonly prototype: object }
    | undefined;
  if (typeof WorkerEventTarget === "function") {
    // DedicatedWorkerGlobalScope.prototype -> WorkerGlobalScope.prototype -> EventTarget.prototype
    Object.setPrototypeOf(workerGlobalScope.prototype, WorkerEventTarget.prototype);
    allowScopeAsEventTarget(WorkerEventTarget);
    installWorkerPerformance(params.timeOrigin, WorkerEventTarget);
  }
  installUncaughtReporting();
  installMessageChannel(scope, () => MessageEventClass);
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

// Resource, navigation and paint entries are page-only, so a worker produces just these.
const WORKER_ENTRY_TYPES: readonly string[] = Object.freeze(["mark", "measure"]);

// The Performance Timeline over the runtime's own clock. The native performance object has only
// now()/timeOrigin, so its clock is the one thing reused; this class replaces it to publish the
// timeline.
function installWorkerPerformance(
  createdAt: number,
  EventTargetCtor: new () => PerformanceEventTarget,
): void {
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
  const core = installPerformanceTimeline(scope, {
    now: () => Math.max(0, nativeNow() - startedAt),
    timeOrigin: nativeOrigin + startedAt,
    schedule: queueTask,
    cloneDetail: (value: unknown) => structuredClone(value),
    domException: DOMException,
    reportException,
    entryTypes: WORKER_ENTRY_TYPES,
    EventTarget: EventTargetCtor,
  });
  publishGlobal(scope, "performance", new core.Performance(core.performanceToken));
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

// Forbidden and engine-owned carriers never leave the worker, whatever headers the script gave
// fetch or its Request; the page's fetch shim strips them too, and this closes a bypass of it.
function stripWorkerRequestHeaders(args: unknown[]): unknown[] {
  const [input, init] = args;
  const initObject =
    typeof init === "object" && init !== null ? (init as Record<PropertyKey, unknown>) : null;
  const initHeaders = initObject === null ? undefined : Reflect.get(initObject, "headers");
  const source = initHeaders ?? (input instanceof NativeRequest ? input.headers : undefined);
  if (source === undefined || source === null) return args;
  const headers = new NativeHeaders(source as HeadersInit);
  let stripped = false;
  for (const name of [...headers.keys()]) {
    if (!isStrippedPageRequestHeader(name.toLowerCase())) continue;
    headers.delete(name);
    stripped = true;
  }
  if (!stripped) return args;
  if (initObject !== null && initHeaders !== undefined) {
    const next = Object.assign(Object.create(Object.getPrototypeOf(initObject)), initObject);
    next.headers = headers;
    return [input, next];
  }
  return [new NativeRequest(input as Request, { headers }), init];
}

function installFetchActivityTracking(): void {
  const currentFetch: unknown = Reflect.get(globalThis, "fetch");
  if (typeof currentFetch !== "function") return;
  defineValue("fetch", function fetch(this: unknown, ...args: unknown[]): Promise<unknown> {
    return trackAsyncFetchOp(() =>
      Promise.resolve(Reflect.apply(currentFetch, this, stripWorkerRequestHeaders(args))).then(
        (res) => wrapResponseBodyReads(res),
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
      const event = new PromiseRejectionEventClass("unhandledrejection", {
        promise: "promise" in native ? native.promise : undefined,
        reason: "reason" in native ? native.reason : undefined,
        cancelable: true,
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
  const event = new MessageEventClass("message", { data });
  // A dispatched message comes from the worker's creator, so it is trusted.
  // https://html.spec.whatwg.org/multipage/comms.html#dom-messageevent-istrusted
  trustedWorkerEvents.add(event);
  dispatchOnScope("message", event);
}
