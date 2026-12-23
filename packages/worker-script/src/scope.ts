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
import {
  installBroadcastChannel,
  installMessageChannel,
} from "@kitesurf/page-script/message-channel";
import { installFileApiCompat } from "@kitesurf/page-script/file-api-compat";
import { installStreamsCompat } from "@kitesurf/page-script/streams-compat";
import { installUrlPatternShim } from "@kitesurf/page-script/urlpattern-shim";
import { installWebCryptoCompat } from "@kitesurf/page-script/webcrypto-compat";
import { holdsSharedMemory } from "@kitesurf/page-script/shared-memory";
import { installWorkerCanvas } from "./worker-canvas.ts";
import { installWorkerCompat } from "./worker-compat.ts";

export { ImageDataClass } from "./worker-canvas.ts";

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

function recordOf<T>(store: WeakMap<object, T>, value: unknown): T {
  const record = store.get(value as object);
  if (record === undefined) throw new TypeError("Illegal invocation");
  return record;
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
// PerformanceObserver deliveries run on their own native task; the worker must outlive a scheduled
// delivery, but an observer with nothing pending never keeps it alive.
let activePerfFlushes = 0;
let activeCompatTasks = 0;
const activeTimers = new Set<unknown>();

function hasMessageListener(): boolean {
  if (typeof handlers.get("message") === "function") return true;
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
    activePerfFlushes > 0 ||
    activeCompatTasks > 0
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
      activePerfFlushes === 0 &&
      activeCompatTasks === 0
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
    // ErrorEventInit defaults bubbles/composed/cancelable to false; reportException opts in to
    // cancelable so an uncaught error can be cancelled by its listener.
    super(String(type), eventInitOptions(init));
    this.message = String(init.message ?? "");
    this.filename = String(init.filename ?? "");
    this.lineno = Number(init.lineno ?? 0) >>> 0;
    this.colno = Number(init.colno ?? 0) >>> 0;
    this.error = "error" in init ? init.error : null;
  }
}

// The worker realm has no PromiseRejectionEvent, CloseEvent, ProgressEvent or CustomEvent; these
// classes carry the WebIDL shape those worker interfaces expose.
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

  initCustomEvent(type: string, bubbles?: unknown, cancelable?: unknown, detail?: unknown): void {
    Object.defineProperty(this, "type", { value: String(type), configurable: true });
    Object.defineProperty(this, "detail", { value: detail, configurable: true });
    void bubbles;
    void cancelable;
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

Object.defineProperty(ErrorEventClass.prototype, Symbol.toStringTag, {
  value: "ErrorEvent",
  writable: false,
  enumerable: false,
  configurable: true,
});
Object.defineProperty(MessageEventClass.prototype, Symbol.toStringTag, {
  value: "MessageEvent",
  writable: false,
  enumerable: false,
  configurable: true,
});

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
    const startTime = workerPerformanceNow();
    if (!script) throw networkError();
    if ("error" in script) throw script.muted ? networkError() : script.error;
    if (!script.muted) {
      script.run();
      recordWorkerResourceTiming({
        name: href,
        startTime,
        duration: workerPerformanceNow() - startTime,
        initiatorType: "other",
        responseStatus: 200,
      });
      continue;
    }
    try {
      script.run();
    } catch {
      throw networkError();
    }
    recordWorkerResourceTiming({
      name: href,
      startTime,
      duration: workerPerformanceNow() - startTime,
      initiatorType: "other",
      responseStatus: 200,
    });
  }
}

function defineValue(key: string, value: unknown, writable = true): void {
  Object.defineProperty(scope, key, { value, writable, configurable: true, enumerable: true });
}

// WebIDL publishes interface members as enumerable, configurable properties on the prototype.
function exposeInterfaceMembers(prototype: object, names: readonly string[]): void {
  for (const name of names) {
    const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
    if (descriptor?.configurable === true) {
      Object.defineProperty(prototype, name, { ...descriptor, enumerable: true });
    }
  }
}

function setOperationLength(prototype: object, name: string, length: number): void {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
  const value: unknown = descriptor?.value;
  if (typeof value !== "function") return;
  Object.defineProperty(value, "length", { value: length, configurable: true });
}

function setInterfaceLength(ctor: object, length: number): void {
  Object.defineProperty(ctor, "length", { value: length, configurable: true });
}

function setInterfaceTag(prototype: object, tag: string): void {
  Object.defineProperty(prototype, Symbol.toStringTag, {
    value: tag,
    writable: false,
    enumerable: false,
    configurable: true,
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

/** Installs the Geometry Interfaces on a worker global, leaving existing ones alone. */
function installWorkerGeometry(target: object): void {
  for (const [ctor, name] of WORKER_GEOMETRY_INTERFACES) {
    if (name in target) continue;
    Object.defineProperty(target, name, {
      value: ctor,
      writable: true,
      configurable: true,
      enumerable: false,
    });
    setInterfaceTag(ctor.prototype, name);
  }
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

interface WorkerLocationState {
  href: string;
  origin: string;
  protocol: string;
  host: string;
  hostname: string;
  port: string;
  pathname: string;
  search: string;
  hash: string;
}

const locationStates = new WeakMap<object, WorkerLocationState>();

class WorkerLocation {
  constructor() {
    throw new TypeError("Illegal constructor");
  }

  get href(): string {
    return recordOf(locationStates, this).href;
  }
  get origin(): string {
    return recordOf(locationStates, this).origin;
  }
  get protocol(): string {
    return recordOf(locationStates, this).protocol;
  }
  get host(): string {
    return recordOf(locationStates, this).host;
  }
  get hostname(): string {
    return recordOf(locationStates, this).hostname;
  }
  get port(): string {
    return recordOf(locationStates, this).port;
  }
  get pathname(): string {
    return recordOf(locationStates, this).pathname;
  }
  get search(): string {
    return recordOf(locationStates, this).search;
  }
  get hash(): string {
    return recordOf(locationStates, this).hash;
  }

  toString(): string {
    return recordOf(locationStates, this).href;
  }
}

function createWorkerLocation(url: string): object {
  const parsed = new NativeURL(url);
  const instance = Object.create(WorkerLocation.prototype) as object;
  locationStates.set(instance, {
    href: parsed.href,
    origin: parsed.origin,
    protocol: parsed.protocol,
    host: parsed.host,
    hostname: parsed.hostname,
    port: parsed.port,
    pathname: parsed.pathname,
    search: parsed.search,
    hash: parsed.hash,
  });
  return instance;
}

interface WorkerNavigatorState {
  userAgent: string;
  language: string;
  languages: readonly string[];
  platform: string;
  onLine: boolean;
  hardwareConcurrency: number;
  appName: string;
  appVersion: string;
  appCodeName: string;
  product: string;
  productSub: string;
}

const navigatorStates = new WeakMap<object, WorkerNavigatorState>();

class WorkerNavigator {
  constructor() {
    throw new TypeError("Illegal constructor");
  }

  get userAgent(): string {
    return recordOf(navigatorStates, this).userAgent;
  }
  get language(): string {
    return recordOf(navigatorStates, this).language;
  }
  get languages(): readonly string[] {
    return recordOf(navigatorStates, this).languages;
  }
  get platform(): string {
    return recordOf(navigatorStates, this).platform;
  }
  get onLine(): boolean {
    return recordOf(navigatorStates, this).onLine;
  }
  get hardwareConcurrency(): number {
    return recordOf(navigatorStates, this).hardwareConcurrency;
  }
  get appName(): string {
    return recordOf(navigatorStates, this).appName;
  }
  get appVersion(): string {
    return recordOf(navigatorStates, this).appVersion;
  }
  get appCodeName(): string {
    return recordOf(navigatorStates, this).appCodeName;
  }
  get product(): string {
    return recordOf(navigatorStates, this).product;
  }
  get productSub(): string {
    return recordOf(navigatorStates, this).productSub;
  }
}

function createWorkerNavigator(info: WorkerStartParams["navigator"]): object {
  const instance = Object.create(WorkerNavigator.prototype) as object;
  navigatorStates.set(instance, {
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
  });
  return instance;
}

// WorkerNavigatorID/WorkerNavigatorLanguage members are WebIDL attributes: enumerable getters.
exposeInterfaceMembers(WorkerNavigator.prototype, [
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
]);
// WorkerLocation's URL getters and toString are enumerable interface members too.
exposeInterfaceMembers(WorkerLocation.prototype, [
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
]);

setInterfaceTag(WorkerLocation.prototype, "WorkerLocation");
setInterfaceTag(WorkerNavigator.prototype, "WorkerNavigator");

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
  defineValue("location", createWorkerLocation(params.url), false);
  defineValue("navigator", createWorkerNavigator(params.navigator), false);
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
  defineValue("PromiseRejectionEvent", PromiseRejectionEventClass);
  defineValue("CloseEvent", CloseEventClass);
  defineValue("ProgressEvent", ProgressEventClass);
  if (!("CustomEvent" in scope)) defineValue("CustomEvent", CustomEventClass);
  defineValue("WorkerNavigator", WorkerNavigator);
  defineValue("WorkerLocation", WorkerLocation);
  removeWindowOnlyInterfaces();
  const workerGlobalScope = illegalConstructor("WorkerGlobalScope");
  const dedicatedWorkerGlobalScope = illegalConstructor("DedicatedWorkerGlobalScope");
  Object.setPrototypeOf(dedicatedWorkerGlobalScope.prototype, workerGlobalScope.prototype);
  setInterfaceTag(workerGlobalScope.prototype, "WorkerGlobalScope");
  setInterfaceTag(dedicatedWorkerGlobalScope.prototype, "DedicatedWorkerGlobalScope");
  defineValue("WorkerGlobalScope", workerGlobalScope);
  defineValue("DedicatedWorkerGlobalScope", dedicatedWorkerGlobalScope);
  // The worker isolate has no DOM, so the Geometry Interfaces and the OffscreenCanvas family are
  // pure-JavaScript shims. CanvasRenderingContext2D, HTMLCanvasElement and the Window-only
  // interfaces stay absent (see /workers/semantics/interface-objects/002.worker.html).
  installWorkerGeometry(scope);
  installWorkerCanvas(scope);
  installWorkerInterfaces();
  const WorkerEventTarget = Reflect.get(scope, "EventTarget") as
    | { new (): EventTarget; readonly prototype: object }
    | undefined;
  if (typeof WorkerEventTarget === "function") {
    // DedicatedWorkerGlobalScope.prototype -> WorkerGlobalScope.prototype -> EventTarget.prototype
    Object.setPrototypeOf(workerGlobalScope.prototype, WorkerEventTarget.prototype);
    // workerd's exposed EventTarget constructor is not the native prototype the global inherits
    // from, so `self instanceof EventTarget` needs the global in its brand check.
    allowScopeAsEventTarget(WorkerEventTarget);
    installBroadcastChannel(scope as Record<PropertyKey, unknown>, {
      EventTarget: WorkerEventTarget,
      getOrigin: () => ({ origin: params.origin, opaqueOriginId: params.connectionId }),
      getMessageEventCtor: () => MessageEventClass,
      queueTask: (task) => {
        nativeSetTimeout(task, 0);
      },
    });
  }
  installWorkerPerformance(params.timeOrigin);
  installUncaughtReporting();
  installMessageChannel(scope, () => MessageEventClass);
  installWorkerCompat(scope as Record<PropertyKey, unknown>, {
    origin: params.origin,
    scriptUrl: params.url,
    installers: {
      installStreamsCompat,
      installFileApiCompat,
      installUrlPatternShim,
      installWebCryptoCompat,
    },
    ProgressEvent: ProgressEventClass,
    ErrorEvent: ErrorEventClass,
    queueTask: (task) => {
      activeCompatTasks += 1;
      nativeSetTimeout(() => {
        try {
          task();
        } finally {
          activeCompatTasks = Math.max(0, activeCompatTasks - 1);
          scheduleIdleCloseCheck();
        }
      }, 0);
    },
    dispatchError: (event) => {
      dispatchOnScope("error", event);
      return !event.defaultPrevented;
    },
  });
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

// --- Worker interface objects --------------------------------------------------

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

function defineInterfaceObject(name: string, value: unknown): void {
  Object.defineProperty(scope, name, {
    value,
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

// --- File API ----------------------------------------------------------------

const FILE_LIST_TOKEN = Symbol("kitesurfFileList");
const fileListStates = new WeakMap<object, readonly unknown[]>();

class FileListClass {
  constructor(token: unknown, items: readonly unknown[]) {
    if (token !== FILE_LIST_TOKEN) throw new TypeError("Illegal constructor");
    fileListStates.set(this, Object.freeze(items.slice()));
  }
  get length(): number {
    return recordOf(fileListStates, this).length;
  }
  item(index: unknown): unknown {
    const items = recordOf(fileListStates, this);
    return items[Number(index) >>> 0] ?? null;
  }
  [Symbol.iterator](): IterableIterator<unknown> {
    return recordOf(fileListStates, this)[Symbol.iterator]();
  }
}

const FILE_READER_EMPTY = 0;
const FILE_READER_LOADING = 1;
const FILE_READER_DONE = 2;

const FILE_READER_EVENTS = ["loadstart", "progress", "load", "abort", "error", "loadend"] as const;

interface FileReaderState {
  readyState: number;
  result: unknown;
  error: unknown;
  generation: number;
  handlers: Map<string, ((event: unknown) => void) | null>;
  /** Event types whose handler attribute the realm's own dispatch already invoked. */
  invoked: Set<string>;
}

const fileReaderStates = new WeakMap<object, FileReaderState>();

function asBlob(method: string, value: unknown): Blob {
  if (value instanceof Blob) return value;
  throw new TypeError(
    `Failed to execute '${method}' on 'FileReader': parameter 1 is not of type 'Blob'.`,
  );
}

const BASE64_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

function base64FromBytes(bytes: Uint8Array): string {
  let output = "";
  let index = 0;
  for (; index + 2 < bytes.length; index += 3) {
    const a = bytes[index] ?? 0;
    const b = bytes[index + 1] ?? 0;
    const c = bytes[index + 2] ?? 0;
    output +=
      BASE64_ALPHABET.charAt(a >> 2) +
      BASE64_ALPHABET.charAt(((a & 3) << 4) | (b >> 4)) +
      BASE64_ALPHABET.charAt(((b & 15) << 2) | (c >> 6)) +
      BASE64_ALPHABET.charAt(c & 63);
  }
  const remaining = bytes.length - index;
  if (remaining === 1) {
    const a = bytes[index] ?? 0;
    output += BASE64_ALPHABET.charAt(a >> 2) + BASE64_ALPHABET.charAt((a & 3) << 4) + "==";
  } else if (remaining === 2) {
    const a = bytes[index] ?? 0;
    const b = bytes[index + 1] ?? 0;
    output +=
      BASE64_ALPHABET.charAt(a >> 2) +
      BASE64_ALPHABET.charAt(((a & 3) << 4) | (b >> 4)) +
      BASE64_ALPHABET.charAt((b & 15) << 2) +
      "=";
  }
  return output;
}

function binaryStringFromBytes(bytes: Uint8Array): string {
  const CHUNK = 0x2000;
  let output = "";
  for (let index = 0; index < bytes.length; index += CHUNK) {
    output += String.fromCharCode(...bytes.subarray(index, index + CHUNK));
  }
  return output;
}

// FileAPI §7.2: a worker's FileReader reads asynchronously and reports ProgressEvents.
class FileReaderClass extends EventTarget {
  constructor() {
    super();
    fileReaderStates.set(this, {
      readyState: FILE_READER_EMPTY,
      result: null,
      error: null,
      generation: 0,
      handlers: new Map(),
      invoked: new Set(),
    });
  }
  get readyState(): number {
    return recordOf(fileReaderStates, this).readyState;
  }
  get result(): unknown {
    return recordOf(fileReaderStates, this).result;
  }
  get error(): unknown {
    return recordOf(fileReaderStates, this).error;
  }
  readAsArrayBuffer(blob: unknown): void {
    const read = this._begin("readAsArrayBuffer", blob);
    void read.blob.arrayBuffer().then(
      (buffer) => this._complete(read.generation, buffer),
      (error: unknown) => this._fail(read.generation, error),
    );
  }
  readAsBinaryString(blob: unknown): void {
    const read = this._begin("readAsBinaryString", blob);
    void read.blob.arrayBuffer().then(
      (buffer) => this._complete(read.generation, binaryStringFromBytes(new Uint8Array(buffer))),
      (error: unknown) => this._fail(read.generation, error),
    );
  }
  readAsDataURL(blob: unknown): void {
    const read = this._begin("readAsDataURL", blob);
    const type = read.blob.type || "application/octet-stream";
    void read.blob.arrayBuffer().then(
      (buffer) =>
        this._complete(
          read.generation,
          `data:${type};base64,${base64FromBytes(new Uint8Array(buffer))}`,
        ),
      (error: unknown) => this._fail(read.generation, error),
    );
  }
  readAsText(blob: unknown, encoding?: unknown): void {
    void encoding;
    const read = this._begin("readAsText", blob);
    void read.blob.text().then(
      (text) => this._complete(read.generation, text),
      (error: unknown) => this._fail(read.generation, error),
    );
  }
  abort(): void {
    const state = recordOf(fileReaderStates, this);
    const wasLoading = state.readyState === FILE_READER_LOADING;
    state.generation += 1;
    state.readyState = FILE_READER_DONE;
    state.result = null;
    if (!wasLoading) return;
    this._dispatch("abort");
    this._dispatch("loadend");
  }
  _begin(method: string, blob: unknown): { generation: number; blob: Blob } {
    const state = recordOf(fileReaderStates, this);
    if (state.readyState === FILE_READER_LOADING) {
      throw new DOMException(
        `Failed to execute '${method}' on 'FileReader': The object is already busy reading Blobs.`,
        "InvalidStateError",
      );
    }
    const source = asBlob(method, blob);
    state.generation += 1;
    state.readyState = FILE_READER_LOADING;
    state.result = null;
    state.error = null;
    this._dispatch("loadstart");
    return { generation: state.generation, blob: source };
  }
  _complete(generation: number, result: unknown): void {
    const state = recordOf(fileReaderStates, this);
    if (state.generation !== generation) return;
    state.readyState = FILE_READER_DONE;
    state.result = result;
    this._dispatch("progress");
    this._dispatch("load");
    this._dispatch("loadend");
  }
  _fail(generation: number, error: unknown): void {
    const state = recordOf(fileReaderStates, this);
    if (state.generation !== generation) return;
    state.readyState = FILE_READER_DONE;
    state.error = error;
    this._dispatch("error");
    this._dispatch("loadend");
  }
  _dispatch(type: string): void {
    const state = recordOf(fileReaderStates, this);
    const handler = state.handlers.get(type) ?? null;
    const event = new ProgressEventClass(type);
    state.invoked.delete(type);
    try {
      this.dispatchEvent(event);
    } catch (error) {
      reportException(error);
    }
    // A realm whose EventTarget runs `on<type>` during dispatch already called the wrapper; one
    // that ignores handler attributes (the page shim) needs the handler called here.
    if (handler !== null && !state.invoked.has(type)) {
      try {
        handler.call(this, event);
      } catch (error) {
        reportException(error);
      }
    }
  }
}

// FileAPI §7: FileReaderSync is constructible in workers, but workerd's Blob reads are async, so
// a synchronous read cannot be served and reports NotSupportedError.
class FileReaderSyncClass {
  readAsArrayBuffer(blob: unknown): never {
    return this._unsupported("readAsArrayBuffer", blob);
  }
  readAsBinaryString(blob: unknown): never {
    return this._unsupported("readAsBinaryString", blob);
  }
  readAsDataURL(blob: unknown): never {
    return this._unsupported("readAsDataURL", blob);
  }
  readAsText(blob: unknown, encoding?: unknown): never {
    void encoding;
    return this._unsupported("readAsText", blob);
  }
  _unsupported(method: string, blob: unknown): never {
    asBlob(method, blob);
    throw new DOMException(
      `Failed to execute '${method}' on 'FileReaderSync': Synchronous Blob reads are not supported in this runtime.`,
      "NotSupportedError",
    );
  }
}

// --- XMLHttpRequest ----------------------------------------------------------

const XHR_TOKEN = Symbol("kitesurfXMLHttpRequest");
const XHR_EVENT_TYPES = [
  "loadstart",
  "progress",
  "abort",
  "error",
  "load",
  "timeout",
  "loadend",
] as const;

interface XMLHttpRequestState {
  readyState: number;
  method: string;
  url: string;
  requestHeaders: Map<string, string>;
  responseHeaders: Map<string, string>;
  status: number;
  statusText: string;
  responseType: string;
  response: unknown;
  responseText: string;
  responseURL: string;
  generation: number;
  handlers: Map<string, ((event: unknown) => void) | null>;
  /** Event types whose handler attribute the realm's own dispatch already invoked. */
  invoked: Set<string>;
  upload: XMLHttpRequestUploadClass | null;
}

const xhrStates = new WeakMap<object, XMLHttpRequestState>();

function createXhrState(): XMLHttpRequestState {
  return {
    readyState: 0,
    method: "GET",
    url: "",
    requestHeaders: new Map(),
    responseHeaders: new Map(),
    status: 0,
    statusText: "",
    responseType: "",
    response: null,
    responseText: "",
    responseURL: "",
    generation: 0,
    handlers: new Map(),
    invoked: new Set(),
    upload: null,
  };
}

function xhrRequestBody(method: string, headers: Headers, body: unknown): RequestInit {
  if (body === null || body === undefined || method === "GET" || method === "HEAD") {
    return { method, headers };
  }
  if (typeof body === "string") return { method, headers, body };
  if (body instanceof Blob) return { method, headers, body };
  if (body instanceof ArrayBuffer) return { method, headers, body };
  if (ArrayBuffer.isView(body)) return { method, headers, body };
  if (body instanceof FormData) return { method, headers, body };
  if (body instanceof URLSearchParams) return { method, headers, body };
  throw new DOMException("Unsupported XMLHttpRequest body.", "NotSupportedError");
}

class XMLHttpRequestEventTargetClass extends EventTarget {
  constructor(token: unknown) {
    super();
    if (token !== XHR_TOKEN) throw new TypeError("Illegal constructor");
    xhrStates.set(this, createXhrState());
  }
  _dispatch(type: string): void {
    const state = recordOf(xhrStates, this);
    const handler = state.handlers.get(type) ?? null;
    const event =
      type === "readystatechange" ? new NativeEvent(type) : new ProgressEventClass(type);
    state.invoked.delete(type);
    try {
      this.dispatchEvent(event);
    } catch (error) {
      reportException(error);
    }
    if (handler !== null && !state.invoked.has(type)) {
      try {
        handler.call(this, event);
      } catch (error) {
        reportException(error);
      }
    }
  }
}

class XMLHttpRequestUploadClass extends XMLHttpRequestEventTargetClass {
  constructor(token: unknown) {
    super(token);
  }
}

class XMLHttpRequestClass extends XMLHttpRequestEventTargetClass {
  constructor() {
    super(XHR_TOKEN);
  }
  open(method: unknown, url: unknown, async: unknown = true): void {
    const state = recordOf(xhrStates, this);
    if (async === false) {
      throw new DOMException(
        "Synchronous XMLHttpRequest is not supported in workers.",
        "NotSupportedError",
      );
    }
    state.method = String(method).toUpperCase();
    state.url = String(url);
    state.requestHeaders.clear();
    state.responseHeaders.clear();
    state.status = 0;
    state.statusText = "";
    state.response = null;
    state.responseText = "";
    state.responseURL = "";
    state.generation += 1;
    state.readyState = 1;
    this._dispatch("readystatechange");
  }
  setRequestHeader(name: unknown, value: unknown): void {
    const state = recordOf(xhrStates, this);
    if (state.readyState !== 1) {
      throw new DOMException("The object's state must be OPENED.", "InvalidStateError");
    }
    const header = String(name).toLowerCase();
    const previous = state.requestHeaders.get(header);
    const next = String(value);
    state.requestHeaders.set(header, previous === undefined ? next : `${previous}, ${next}`);
  }
  send(body: unknown = null): void {
    const state = recordOf(xhrStates, this);
    if (state.readyState !== 1) {
      throw new DOMException("The object's state must be OPENED.", "InvalidStateError");
    }
    const fetchFn: unknown = Reflect.get(scope, "fetch");
    if (typeof fetchFn !== "function") {
      throw new DOMException("fetch is not available.", "NotSupportedError");
    }
    const headers = new Headers();
    for (const [name, value] of state.requestHeaders) headers.set(name, value);
    const init = xhrRequestBody(state.method, headers, body);
    const generation = state.generation;
    this._dispatch("loadstart");
    const request = Promise.resolve(Reflect.apply(fetchFn, scope, [state.url, init]));
    void request.then(
      (response: unknown) => {
        if (state.generation !== generation || !(response instanceof Response)) return;
        state.status = response.status;
        state.statusText = response.statusText;
        state.responseURL = response.url;
        state.responseHeaders.clear();
        response.headers.forEach((value, name) => {
          state.responseHeaders.set(name.toLowerCase(), value);
        });
        state.readyState = 2;
        this._dispatch("readystatechange");
        state.readyState = 3;
        this._dispatch("readystatechange");
        const read =
          state.responseType === "arraybuffer"
            ? response.arrayBuffer()
            : state.responseType === "blob"
              ? response.blob()
              : response.text();
        void read.then(
          (value: unknown) => {
            if (state.generation !== generation) return;
            if (typeof value === "string") {
              state.responseText = value;
              state.response = value;
            } else {
              state.response = value;
            }
            state.readyState = 4;
            this._dispatch("readystatechange");
            this._dispatch("load");
            this._dispatch("loadend");
          },
          (error: unknown) => {
            void error;
            if (state.generation !== generation) return;
            state.status = 0;
            state.readyState = 4;
            this._dispatch("readystatechange");
            this._dispatch("error");
            this._dispatch("loadend");
          },
        );
      },
      (error: unknown) => {
        void error;
        if (state.generation !== generation) return;
        state.status = 0;
        state.readyState = 4;
        this._dispatch("readystatechange");
        this._dispatch("error");
        this._dispatch("loadend");
      },
    );
  }
  abort(): void {
    const state = recordOf(xhrStates, this);
    if (state.readyState === 0 || state.readyState === 4) {
      state.readyState = 0;
      return;
    }
    state.generation += 1;
    state.status = 0;
    state.statusText = "";
    state.response = null;
    state.responseText = "";
    state.readyState = 4;
    this._dispatch("readystatechange");
    this._dispatch("abort");
    this._dispatch("loadend");
  }
  getResponseHeader(name: unknown): string | null {
    return recordOf(xhrStates, this).responseHeaders.get(String(name).toLowerCase()) ?? null;
  }
  getAllResponseHeaders(): string {
    let output = "";
    for (const [name, value] of recordOf(xhrStates, this).responseHeaders) {
      output += `${name}: ${value}\r\n`;
    }
    return output;
  }
  get readyState(): number {
    return recordOf(xhrStates, this).readyState;
  }
  get status(): number {
    return recordOf(xhrStates, this).status;
  }
  get statusText(): string {
    return recordOf(xhrStates, this).statusText;
  }
  get response(): unknown {
    return recordOf(xhrStates, this).response;
  }
  get responseText(): string {
    return recordOf(xhrStates, this).responseText;
  }
  get responseURL(): string {
    return recordOf(xhrStates, this).responseURL;
  }
  get responseXML(): null {
    return null;
  }
  get responseType(): string {
    return recordOf(xhrStates, this).responseType;
  }
  set responseType(value: unknown) {
    recordOf(xhrStates, this).responseType = String(value);
  }
  get timeout(): number {
    recordOf(xhrStates, this);
    return 0;
  }
  set timeout(value: unknown) {
    void value;
    recordOf(xhrStates, this);
  }
  get withCredentials(): boolean {
    recordOf(xhrStates, this);
    return false;
  }
  set withCredentials(value: unknown) {
    void value;
    recordOf(xhrStates, this);
  }
  get upload(): XMLHttpRequestUploadClass {
    const state = recordOf(xhrStates, this);
    if (state.upload === null) state.upload = new XMLHttpRequestUploadClass(XHR_TOKEN);
    return state.upload;
  }
}

// --- Worker constructor -------------------------------------------------------

// Nested workers are not supported, but the interface object must exist on a worker global.
class WorkerClass extends EventTarget {
  constructor(_scriptURL?: unknown, _options?: unknown) {
    super();
    throw new DOMException("Nested workers are not supported.", "NotSupportedError");
  }
}

const XHR_CONSTANTS: ReadonlyArray<readonly [string, number]> = [
  ["UNSENT", 0],
  ["OPENED", 1],
  ["HEADERS_RECEIVED", 2],
  ["LOADING", 3],
  ["DONE", 4],
];

const FILE_READER_CONSTANTS: ReadonlyArray<readonly [string, number]> = [
  ["EMPTY", FILE_READER_EMPTY],
  ["LOADING", FILE_READER_LOADING],
  ["DONE", FILE_READER_DONE],
];

function defineConstants(
  target: object,
  constants: ReadonlyArray<readonly [string, number]>,
): void {
  for (const [name, value] of constants) {
    Object.defineProperty(target, name, {
      value,
      writable: false,
      enumerable: true,
      configurable: true,
    });
  }
}

function asEventHandler(value: unknown): ((event: unknown) => void) | null {
  return typeof value === "function" ? (value as (event: unknown) => void) : null;
}

function defineEventHandlerAttributes(prototype: object, types: readonly string[]): void {
  for (const type of types) {
    Object.defineProperty(prototype, "on" + type, {
      configurable: true,
      enumerable: true,
      get(this: object): ((event: unknown) => void) | null {
        return recordOf(fileReaderStates, this).handlers.get(type) ?? null;
      },
      set(this: object, handler: unknown): void {
        const state = recordOf(fileReaderStates, this);
        const callback = asEventHandler(handler);
        if (callback === null) {
          state.handlers.set(type, null);
          return;
        }
        // The stored value wraps the script handler so _dispatch can tell whether the realm's
        // own dispatch already ran it; reading the attribute still yields a function.
        const receiver = this;
        const wrapped = (event: unknown): void => {
          state.invoked.add(type);
          callback.call(receiver, event);
        };
        state.handlers.set(type, wrapped);
      },
    });
  }
}

function installFileApiInterfaces(): void {
  exposeInterfaceMembers(FileListClass.prototype, ["length", "item"]);
  setOperationLength(FileListClass.prototype, "item", 1);
  setInterfaceLength(FileListClass, 0);
  setInterfaceTag(FileListClass.prototype, "FileList");

  exposeInterfaceMembers(FileReaderClass.prototype, [
    "readyState",
    "result",
    "error",
    "readAsArrayBuffer",
    "readAsBinaryString",
    "readAsDataURL",
    "readAsText",
    "abort",
    ...FILE_READER_EVENTS.map((type) => "on" + type),
  ]);
  for (const [name, length] of [
    ["readAsArrayBuffer", 1],
    ["readAsBinaryString", 1],
    ["readAsDataURL", 1],
    ["readAsText", 1],
    ["abort", 0],
  ] as const) {
    setOperationLength(FileReaderClass.prototype, name, length);
  }
  defineEventHandlerAttributes(FileReaderClass.prototype, FILE_READER_EVENTS);
  defineConstants(FileReaderClass, FILE_READER_CONSTANTS);
  defineConstants(FileReaderClass.prototype, FILE_READER_CONSTANTS);
  setInterfaceLength(FileReaderClass, 0);
  setInterfaceTag(FileReaderClass.prototype, "FileReader");

  for (const name of ["readAsArrayBuffer", "readAsBinaryString", "readAsDataURL", "readAsText"]) {
    exposeInterfaceMembers(FileReaderSyncClass.prototype, [name]);
    setOperationLength(FileReaderSyncClass.prototype, name, 1);
  }
  setInterfaceLength(FileReaderSyncClass, 0);
  setInterfaceTag(FileReaderSyncClass.prototype, "FileReaderSync");

  defineInterfaceObject("FileList", FileListClass);
  defineInterfaceObject("FileReader", FileReaderClass);
  defineInterfaceObject("FileReaderSync", FileReaderSyncClass);
}

function installXmlHttpRequestInterfaces(): void {
  for (const type of XHR_EVENT_TYPES) {
    Object.defineProperty(XMLHttpRequestEventTargetClass.prototype, "on" + type, {
      configurable: true,
      enumerable: true,
      get(this: object): ((event: unknown) => void) | null {
        return recordOf(xhrStates, this).handlers.get(type) ?? null;
      },
      set(this: object, handler: unknown): void {
        const state = recordOf(xhrStates, this);
        const callback = asEventHandler(handler);
        if (callback === null) {
          state.handlers.set(type, null);
          return;
        }
        const receiver = this;
        const wrapped = (event: unknown): void => {
          state.invoked.add(type);
          callback.call(receiver, event);
        };
        state.handlers.set(type, wrapped);
      },
    });
  }
  setInterfaceLength(XMLHttpRequestEventTargetClass, 0);
  setInterfaceTag(XMLHttpRequestEventTargetClass.prototype, "XMLHttpRequestEventTarget");

  setInterfaceLength(XMLHttpRequestUploadClass, 0);
  setInterfaceTag(XMLHttpRequestUploadClass.prototype, "XMLHttpRequestUpload");

  exposeInterfaceMembers(XMLHttpRequestClass.prototype, [
    "readyState",
    "status",
    "statusText",
    "response",
    "responseText",
    "responseURL",
    "responseXML",
    "responseType",
    "timeout",
    "withCredentials",
    "upload",
    "onreadystatechange",
    "open",
    "setRequestHeader",
    "send",
    "abort",
    "getResponseHeader",
    "getAllResponseHeaders",
  ]);
  for (const [name, length] of [
    ["open", 2],
    ["setRequestHeader", 2],
    ["send", 0],
    ["abort", 0],
    ["getResponseHeader", 1],
    ["getAllResponseHeaders", 0],
  ] as const) {
    setOperationLength(XMLHttpRequestClass.prototype, name, length);
  }
  Object.defineProperty(XMLHttpRequestClass.prototype, "onreadystatechange", {
    configurable: true,
    enumerable: true,
    get(this: object): ((event: unknown) => void) | null {
      return recordOf(xhrStates, this).handlers.get("readystatechange") ?? null;
    },
    set(this: object, handler: unknown): void {
      const state = recordOf(xhrStates, this);
      const callback = asEventHandler(handler);
      if (callback === null) {
        state.handlers.set("readystatechange", null);
        return;
      }
      const receiver = this;
      const wrapped = (event: unknown): void => {
        state.invoked.add("readystatechange");
        callback.call(receiver, event);
      };
      state.handlers.set("readystatechange", wrapped);
    },
  });
  defineConstants(XMLHttpRequestClass, XHR_CONSTANTS);
  defineConstants(XMLHttpRequestClass.prototype, XHR_CONSTANTS);
  setInterfaceLength(XMLHttpRequestClass, 0);
  setInterfaceTag(XMLHttpRequestClass.prototype, "XMLHttpRequest");

  defineInterfaceObject("XMLHttpRequestEventTarget", XMLHttpRequestEventTargetClass);
  defineInterfaceObject("XMLHttpRequestUpload", XMLHttpRequestUploadClass);
  defineInterfaceObject("XMLHttpRequest", XMLHttpRequestClass);
}

function installWorkerInterfaces(): void {
  installFileApiInterfaces();
  installXmlHttpRequestInterfaces();
  setInterfaceLength(WorkerClass, 1);
  setInterfaceTag(WorkerClass.prototype, "Worker");
  defineInterfaceObject("Worker", WorkerClass);
}

// --- Performance Timeline ------------------------------------------------------

const MAX_PERF_ENTRIES = 4096;
/** Resource Timing §4.5 default primary buffer size. */
const DEFAULT_RESOURCE_TIMING_BUFFER_SIZE = 250;
/** The secondary buffer is bounded so a script that never clears cannot grow the heap. */
const MAX_SECONDARY_RESOURCE_ENTRIES = 10_000;
/** A buffer-full handler that keeps appending entries must not spin the drain loop. */
const MAX_BUFFER_FULL_PASSES = 100;
/** Rough protocol overhead added to encodedBodySize when transferSize is not supplied. */
const TRANSFER_OVERHEAD_BYTES = 300;

// Performance Timeline L2 §3.2: supportedEntryTypes is alphabetically sorted and frozen.
const WORKER_SUPPORTED_ENTRY_TYPES: readonly string[] = Object.freeze([
  "mark",
  "measure",
  "resource",
]);

// User Timing L3 §3.1: a PerformanceTiming attribute name never resolves to a worker mark.
const PERFORMANCE_TIMING_ATTRS: ReadonlySet<string> = new Set([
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

interface PerformanceEntryState {
  id: number;
  name: string;
  entryType: string;
  startTime: number;
  duration: number;
  navigationId: number;
}

type PerformanceEntryInput = Omit<PerformanceEntryState, "id" | "navigationId">;

/** The structural view the timeline sorts and filters without touching brand-checked getters. */
type PerformanceEntryView = {
  readonly name: string;
  readonly entryType: string;
  readonly startTime: number;
  readonly duration: number;
};

type ResourceTimingState = {
  initiatorType: string;
  deliveryType: string;
  nextHopProtocol: string;
  workerStart: number;
  redirectStart: number;
  redirectEnd: number;
  fetchStart: number;
  domainLookupStart: number;
  domainLookupEnd: number;
  connectStart: number;
  connectEnd: number;
  secureConnectionStart: number;
  requestStart: number;
  finalResponseHeadersStart: number;
  firstInterimResponseStart: number;
  responseStart: number;
  responseEnd: number;
  workerRouterEvaluationStart: number;
  workerCacheLookupStart: number;
  workerMatchedRouterSource: string;
  workerFinalRouterSource: string;
  transferSize: number;
  encodedBodySize: number;
  decodedBodySize: number;
  responseStatus: number;
  renderBlockingStatus: string;
  contentType: string;
  contentEncoding: string;
};

type ResourceTimingInit = {
  name: string;
  startTime: number;
  duration: number;
  initiatorType: string;
  nextHopProtocol?: string | undefined;
  deliveryType?: string | undefined;
  responseStatus?: number | undefined;
  contentType?: string | undefined;
  contentEncoding?: string | undefined;
  transferSize?: number | undefined;
  encodedBodySize?: number | undefined;
  decodedBodySize?: number | undefined;
  renderBlockingStatus?: string | undefined;
};

// Set once installWorkerPerformance runs; importScripts and the fetch wrapper report through it.
let workerPerformanceNow = (): number => 0;
let recordWorkerResourceTimingImpl: ((input: ResourceTimingInit) => void) | null = null;

function recordWorkerResourceTiming(input: ResourceTimingInit): void {
  recordWorkerResourceTimingImpl?.(input);
}

const nonNegative = (value: number | undefined): number =>
  typeof value === "number" && Number.isFinite(value) ? Math.max(0, value) : 0;

const NETWORK_PROTOCOLS: ReadonlySet<string> = new Set(["http:", "https:"]);

// resource-timing/test_resource_timing.js requires a non-empty nextHopProtocol for http(s).
function resolveNextHopProtocol(name: string): string {
  try {
    return NETWORK_PROTOCOLS.has(new NativeURL(name).protocol) ? "http/1.1" : "";
  } catch {
    return "";
  }
}

// Every milestone is derived from fetchStart so the Resource Timing §4.4 ordering
// (startTime <= fetchStart <= ... <= responseEnd) holds for every entry.
function createResourceState(init: ResourceTimingInit): ResourceTimingState {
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

// [Default] object toJSON() serializes every regular attribute, inherited ones included.
function resourceStateJSON(state: ResourceTimingState): Record<string, unknown> {
  return {
    initiatorType: state.initiatorType,
    deliveryType: state.deliveryType,
    nextHopProtocol: state.nextHopProtocol,
    workerStart: state.workerStart,
    redirectStart: state.redirectStart,
    redirectEnd: state.redirectEnd,
    fetchStart: state.fetchStart,
    domainLookupStart: state.domainLookupStart,
    domainLookupEnd: state.domainLookupEnd,
    connectStart: state.connectStart,
    connectEnd: state.connectEnd,
    secureConnectionStart: state.secureConnectionStart,
    requestStart: state.requestStart,
    finalResponseHeadersStart: state.finalResponseHeadersStart,
    firstInterimResponseStart: state.firstInterimResponseStart,
    responseStart: state.responseStart,
    responseEnd: state.responseEnd,
    workerRouterEvaluationStart: state.workerRouterEvaluationStart,
    workerCacheLookupStart: state.workerCacheLookupStart,
    workerMatchedRouterSource: state.workerMatchedRouterSource,
    workerFinalRouterSource: state.workerFinalRouterSource,
    transferSize: state.transferSize,
    encodedBodySize: state.encodedBodySize,
    decodedBodySize: state.decodedBodySize,
    responseStatus: state.responseStatus,
    renderBlockingStatus: state.renderBlockingStatus,
    contentType: state.contentType,
    contentEncoding: state.contentEncoding,
  };
}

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

// workerd ships a partial Performance Timeline: its entries never reach its native
// PerformanceObserver, supportedEntryTypes is unsorted and its interface objects are incomplete.
// Install the spec-shaped classes and one timeline over it, bounded so a script that marks in a
// loop cannot grow the worker's heap without limit.
function installWorkerPerformance(createdAt: number): void {
  const nativePerf: unknown = Reflect.get(globalThis, "performance");
  if (typeof nativePerf !== "object" || nativePerf === null) return;
  const nowFn: unknown = Reflect.get(nativePerf, "now");
  if (typeof nowFn !== "function") return;
  const nativeNow = (): number => Number(Reflect.apply(nowFn, nativePerf, []));
  const rawOrigin: unknown = Reflect.get(nativePerf, "timeOrigin");
  const nativeOrigin = typeof rawOrigin === "number" && Number.isFinite(rawOrigin) ? rawOrigin : 0;
  // workerd reports timeOrigin 0 and an epoch-based now(); anchor one worker clock at install so
  // now() is elapsed time and timeOrigin is a non-zero epoch timestamp when one was supplied.
  const current = nativeNow();
  const requested = Number.isFinite(createdAt) ? createdAt - nativeOrigin : current;
  const startedAt = Math.min(requested, current);
  const timeOrigin = nativeOrigin + startedAt;
  const clock = (): number => Math.max(0, nativeNow() - startedAt);
  const cloneDetail = (value: unknown): unknown =>
    value === undefined ? null : structuredClone(value);

  // WebIDL brand check: every attribute and operation throws on a foreign receiver.
  const entryStates = new WeakMap<object, PerformanceEntryState>();
  const ENTRY_TOKEN = Symbol("kitesurfPerformanceEntry");
  let nextEntryId = 1;

  const entryJSON = (state: PerformanceEntryState): Record<string, unknown> => ({
    id: state.id,
    name: state.name,
    entryType: state.entryType,
    startTime: state.startTime,
    duration: state.duration,
    navigationId: state.navigationId,
  });

  class PerformanceEntryClass {
    constructor(token: unknown, input: PerformanceEntryInput) {
      if (token !== ENTRY_TOKEN) throw new TypeError("Illegal constructor");
      entryStates.set(this, { id: nextEntryId++, navigationId: 0, ...input });
    }
    get id(): number {
      return recordOf(entryStates, this).id;
    }
    get name(): string {
      return recordOf(entryStates, this).name;
    }
    get entryType(): string {
      return recordOf(entryStates, this).entryType;
    }
    get startTime(): number {
      return recordOf(entryStates, this).startTime;
    }
    get duration(): number {
      return recordOf(entryStates, this).duration;
    }
    get navigationId(): number {
      return recordOf(entryStates, this).navigationId;
    }
    toJSON(): Record<string, unknown> {
      return entryJSON(recordOf(entryStates, this));
    }
  }

  const readMarkOptions = (
    markOptions: unknown,
    defaultStartTime: number,
  ): { startTime: number; detail: unknown } => {
    if (markOptions === undefined || markOptions === null) {
      return { startTime: defaultStartTime, detail: null };
    }
    if (typeof markOptions !== "object" && typeof markOptions !== "function") {
      throw new TypeError(
        "Failed to construct 'PerformanceMark': The provided value is not of type 'PerformanceMarkOptions'.",
      );
    }
    const options = markOptions as Record<string, unknown>;
    const rawStartTime = options["startTime"];
    let startTime = defaultStartTime;
    if (rawStartTime !== undefined) {
      startTime = Number(rawStartTime);
      if (!Number.isFinite(startTime) || startTime < 0) {
        throw new TypeError(
          "Failed to construct 'PerformanceMark': 'startTime' must be a finite, non-negative number.",
        );
      }
    }
    return { startTime, detail: cloneDetail(options["detail"]) };
  };

  const markDetails = new WeakMap<object, unknown>();
  // performance.mark() must stamp the receiver's clock, but the page-facing constructor takes
  // only two arguments; the token keeps a script-supplied third argument from overriding it.
  const MARK_START_TIME_TOKEN = Symbol("kitesurfPerformanceMarkStartTime");
  type InternalMarkStartTime = { token: typeof MARK_START_TIME_TOKEN; startTime: number };

  class PerformanceMarkClass extends PerformanceEntryClass {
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
      super(ENTRY_TOKEN, {
        name: String(markName),
        entryType: "mark",
        startTime: options.startTime,
        duration: 0,
      });
      markDetails.set(this, options.detail);
    }
    get detail(): unknown {
      if (!markDetails.has(this)) throw new TypeError("Illegal invocation");
      return markDetails.get(this) ?? null;
    }
    toJSON(): Record<string, unknown> {
      return { ...entryJSON(recordOf(entryStates, this)), detail: this.detail };
    }
  }

  const measureDetails = new WeakMap<object, unknown>();
  // Only measure() may mint a PerformanceMeasure: the interface has no constructor in a worker.
  const MEASURE_TOKEN = Symbol("kitesurfPerformanceMeasure");

  class PerformanceMeasureClass extends PerformanceEntryClass {
    constructor(
      token: unknown,
      name: unknown,
      startTime: number,
      duration: number,
      detail: unknown,
    ) {
      if (token !== MEASURE_TOKEN) throw new TypeError("Illegal constructor");
      super(ENTRY_TOKEN, { name: String(name), entryType: "measure", startTime, duration });
      measureDetails.set(this, cloneDetail(detail));
    }
    get detail(): unknown {
      if (!measureDetails.has(this)) throw new TypeError("Illegal invocation");
      return measureDetails.get(this) ?? null;
    }
    toJSON(): Record<string, unknown> {
      return { ...entryJSON(recordOf(entryStates, this)), detail: this.detail };
    }
  }

  const resourceStates = new WeakMap<object, ResourceTimingState>();
  const RESOURCE_TIMING_TOKEN = Symbol("kitesurfPerformanceResourceTiming");

  class PerformanceResourceTimingClass extends PerformanceEntryClass {
    constructor(token: unknown, init: ResourceTimingInit) {
      if (token !== RESOURCE_TIMING_TOKEN) throw new TypeError("Illegal constructor");
      super(ENTRY_TOKEN, {
        name: init.name,
        entryType: "resource",
        startTime: nonNegative(init.startTime),
        duration: nonNegative(init.duration),
      });
      resourceStates.set(this, createResourceState(init));
    }
    get initiatorType(): string {
      return recordOf(resourceStates, this).initiatorType;
    }
    get deliveryType(): string {
      return recordOf(resourceStates, this).deliveryType;
    }
    get nextHopProtocol(): string {
      return recordOf(resourceStates, this).nextHopProtocol;
    }
    get workerStart(): number {
      return recordOf(resourceStates, this).workerStart;
    }
    get redirectStart(): number {
      return recordOf(resourceStates, this).redirectStart;
    }
    get redirectEnd(): number {
      return recordOf(resourceStates, this).redirectEnd;
    }
    get fetchStart(): number {
      return recordOf(resourceStates, this).fetchStart;
    }
    get domainLookupStart(): number {
      return recordOf(resourceStates, this).domainLookupStart;
    }
    get domainLookupEnd(): number {
      return recordOf(resourceStates, this).domainLookupEnd;
    }
    get connectStart(): number {
      return recordOf(resourceStates, this).connectStart;
    }
    get connectEnd(): number {
      return recordOf(resourceStates, this).connectEnd;
    }
    get secureConnectionStart(): number {
      return recordOf(resourceStates, this).secureConnectionStart;
    }
    get requestStart(): number {
      return recordOf(resourceStates, this).requestStart;
    }
    get finalResponseHeadersStart(): number {
      return recordOf(resourceStates, this).finalResponseHeadersStart;
    }
    get firstInterimResponseStart(): number {
      return recordOf(resourceStates, this).firstInterimResponseStart;
    }
    get responseStart(): number {
      return recordOf(resourceStates, this).responseStart;
    }
    get responseEnd(): number {
      return recordOf(resourceStates, this).responseEnd;
    }
    get workerRouterEvaluationStart(): number {
      return recordOf(resourceStates, this).workerRouterEvaluationStart;
    }
    get workerCacheLookupStart(): number {
      return recordOf(resourceStates, this).workerCacheLookupStart;
    }
    get workerMatchedRouterSource(): string {
      return recordOf(resourceStates, this).workerMatchedRouterSource;
    }
    get workerFinalRouterSource(): string {
      return recordOf(resourceStates, this).workerFinalRouterSource;
    }
    get transferSize(): number {
      return recordOf(resourceStates, this).transferSize;
    }
    get encodedBodySize(): number {
      return recordOf(resourceStates, this).encodedBodySize;
    }
    get decodedBodySize(): number {
      return recordOf(resourceStates, this).decodedBodySize;
    }
    get responseStatus(): number {
      return recordOf(resourceStates, this).responseStatus;
    }
    get renderBlockingStatus(): string {
      return recordOf(resourceStates, this).renderBlockingStatus;
    }
    get contentType(): string {
      return recordOf(resourceStates, this).contentType;
    }
    get contentEncoding(): string {
      return recordOf(resourceStates, this).contentEncoding;
    }
    toJSON(): Record<string, unknown> {
      return {
        ...entryJSON(recordOf(entryStates, this)),
        ...resourceStateJSON(recordOf(resourceStates, this)),
      };
    }
  }

  // --- Timeline ---------------------------------------------------------------

  type PerformanceTimeline = {
    entries: PerformanceEntryView[];
    /** Sorted view kept in sync while appends stay in time order; null when it must rebuild. */
    sorted: PerformanceEntryView[] | null;
    /** startTime of the last entry in `sorted`, or -Infinity while `sorted` is null. */
    sortedMaxStartTime: number;
    /** Count of mark/measure entries, which MAX_PERF_ENTRIES bounds. */
    userEntryCount: number;
  };

  const timeline: PerformanceTimeline = {
    entries: [],
    sorted: [],
    sortedMaxStartTime: -Infinity,
    userEntryCount: 0,
  };

  const byStartTime = (a: PerformanceEntryView, b: PerformanceEntryView): number =>
    a.startTime - b.startTime;

  const appendEntry = (entry: PerformanceEntryView): void => {
    timeline.entries.push(entry);
    if (entry.entryType !== "resource") {
      timeline.userEntryCount += 1;
      if (timeline.userEntryCount > MAX_PERF_ENTRIES) {
        const oldest = timeline.entries.findIndex((existing) => existing.entryType !== "resource");
        if (oldest >= 0) {
          timeline.entries.splice(oldest, 1);
          timeline.userEntryCount -= 1;
          timeline.sorted = null;
          timeline.sortedMaxStartTime = -Infinity;
        }
      }
    }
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
  const sortedEntries = (): PerformanceEntryView[] => {
    let sorted = timeline.sorted;
    if (sorted === null) {
      sorted = timeline.entries.slice().sort(byStartTime);
      timeline.sorted = sorted;
      timeline.sortedMaxStartTime =
        sorted.length > 0 ? (sorted[sorted.length - 1]?.startTime ?? -Infinity) : -Infinity;
    }
    return sorted;
  };

  const findMark = (markName: string): PerformanceEntryView | null => {
    const entries = timeline.entries;
    for (let index = entries.length - 1; index >= 0; index--) {
      const entry = entries[index];
      if (entry !== undefined && entry.entryType === "mark" && entry.name === markName) {
        return entry;
      }
    }
    return null;
  };

  const resolveMarkName = (markName: string): number => {
    // User Timing L3 §3.1.2: PerformanceTiming attribute names are only timestamps on Window,
    // even when a worker mark with the same name exists.
    if (PERFORMANCE_TIMING_ATTRS.has(markName)) {
      throw new TypeError(
        `Failed to execute 'measure' on 'Performance': Cannot convert '${markName}' to a timestamp in a worker.`,
      );
    }
    const mark = findMark(markName);
    if (mark !== null) return mark.startTime;
    throw new DOMException(
      `Failed to execute 'measure' on 'Performance': The mark '${markName}' does not exist.`,
      "SyntaxError",
    );
  };

  const resolveOptionTimestamp = (value: unknown, member: "start" | "end"): number => {
    if (typeof value === "string") return resolveMarkName(value);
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

  const clearEntries = (entryType: string, name: unknown): void => {
    const wanted = name === undefined ? undefined : String(name);
    let removed = false;
    for (let index = timeline.entries.length - 1; index >= 0; index--) {
      const entry = timeline.entries[index];
      if (entry === undefined) continue;
      if (entry.entryType !== entryType) continue;
      if (wanted !== undefined && entry.name !== wanted) continue;
      timeline.entries.splice(index, 1);
      if (entryType !== "resource") timeline.userEntryCount -= 1;
      removed = true;
    }
    if (!removed) return;
    // The cached sorted view still holds the removed entries.
    timeline.sorted = null;
    timeline.sortedMaxStartTime = -Infinity;
  };

  // --- Resource Timing buffer -------------------------------------------------

  type ResourceBufferState = {
    maxSize: number;
    /** Count of "resource" entries in the primary timeline. */
    currentCount: number;
    secondary: PerformanceEntryView[];
    bufferFullPending: boolean;
    /** Cumulative entries dropped from the primary buffer; never reset by clearResourceTimings. */
    droppedCount: number;
  };

  const resourceBuffer: ResourceBufferState = {
    maxSize: DEFAULT_RESOURCE_TIMING_BUFFER_SIZE,
    currentCount: 0,
    secondary: [],
    bufferFullPending: false,
    droppedCount: 0,
  };

  const bufferFullHandlers = new WeakMap<
    object,
    { handler: ((event: unknown) => void) | null; invoked: boolean }
  >();

  const dispatchBufferFull = (): void => {
    const event = new NativeEvent("resourcetimingbufferfull");
    const state = bufferFullHandlers.get(performance);
    if (state !== undefined) state.invoked = false;
    try {
      performance.dispatchEvent(event);
    } catch (error) {
      // A throwing listener must not abort the buffer drain; report it like a browser does.
      reportException(error);
    }
    // A realm whose EventTarget ignores `on<type>` properties still runs the handler here; one
    // whose dispatch already ran it (workerd) must not run it twice.
    if (state !== undefined && state.handler !== null && !state.invoked) {
      state.handler.call(performance, event);
    }
  };

  // Resource Timing §4.5 "fire a buffer full event": the handler may clear or resize the buffer,
  // so capacity is re-read after each dispatch. Entries the handler leaves no room for are
  // dropped and counted; entries appended during the callback get their own pass.
  const fireBufferFull = (): void => {
    try {
      for (
        let pass = 0;
        pass < MAX_BUFFER_FULL_PASSES && resourceBuffer.secondary.length > 0;
        pass++
      ) {
        const batch = resourceBuffer.secondary.length;
        dispatchBufferFull();
        const capacity = Math.max(0, resourceBuffer.maxSize - resourceBuffer.currentCount);
        const moved = Math.min(capacity, resourceBuffer.secondary.length);
        for (let index = 0; index < moved; index++) {
          const entry = resourceBuffer.secondary[index];
          if (entry === undefined) continue;
          appendEntry(entry);
          resourceBuffer.currentCount += 1;
        }
        resourceBuffer.secondary.splice(0, moved);
        const dropped = Math.max(0, batch - moved);
        if (dropped > 0) {
          resourceBuffer.secondary.splice(0, dropped);
          resourceBuffer.droppedCount += dropped;
        }
      }
      if (resourceBuffer.secondary.length > 0) {
        resourceBuffer.droppedCount += resourceBuffer.secondary.length;
        resourceBuffer.secondary.length = 0;
      }
    } finally {
      resourceBuffer.bufferFullPending = false;
    }
  };

  const addResourceEntry = (entry: PerformanceEntryView): void => {
    if (resourceBuffer.currentCount < resourceBuffer.maxSize && !resourceBuffer.bufferFullPending) {
      appendEntry(entry);
      resourceBuffer.currentCount += 1;
      notifyObservers(entry);
      return;
    }
    const firstOverflow = !resourceBuffer.bufferFullPending;
    resourceBuffer.bufferFullPending = true;
    if (resourceBuffer.secondary.length >= MAX_SECONDARY_RESOURCE_ENTRIES) {
      resourceBuffer.droppedCount += 1;
    } else {
      resourceBuffer.secondary.push(entry);
    }
    // The buffer-full task is queued before the observer flush, so droppedEntriesCount already
    // includes this entry when an observer sees its first delivery.
    if (firstOverflow) nativeSetTimeout(fireBufferFull, 0);
    notifyObservers(entry);
  };

  // --- PerformanceObserver ----------------------------------------------------

  const entryListRecords = new WeakMap<object, readonly PerformanceEntryView[]>();
  const ENTRY_LIST_TOKEN = Symbol("kitesurfPerformanceObserverEntryList");

  class PerformanceObserverEntryListClass {
    constructor(token: unknown, entries: readonly PerformanceEntryView[]) {
      if (token !== ENTRY_LIST_TOKEN) throw new TypeError("Illegal constructor");
      entryListRecords.set(this, entries);
    }
    getEntries(): PerformanceEntryView[] {
      return recordOf(entryListRecords, this).slice();
    }
    getEntriesByType(entryType?: unknown): PerformanceEntryView[] {
      const wanted = String(entryType);
      return recordOf(entryListRecords, this).filter((entry) => entry.entryType === wanted);
    }
    getEntriesByName(name: unknown, entryType?: unknown): PerformanceEntryView[] {
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return recordOf(entryListRecords, this).filter(
        (entry) =>
          entry.name === wantedName && (wantedType === undefined || entry.entryType === wantedType),
      );
    }
  }

  type ObserverDeliveryOptions = { droppedEntriesCount?: number };
  type ObserverCallback = (
    list: PerformanceObserverEntryListClass,
    observer: PerformanceObserverClass,
    options: ObserverDeliveryOptions,
  ) => void;

  interface ObserverState {
    callback: ObserverCallback;
    entryTypes: Set<string>;
    mode: "entryTypes" | "type" | null;
    pending: PerformanceEntryView[];
    scheduled: boolean;
    generation: number;
    /** Set by observe(): the next delivery reports the dropped-resource count. */
    needsDroppedEntriesCount: boolean;
  }

  const observerStates = new WeakMap<object, ObserverState>();
  const activeObservers = new Set<PerformanceObserverClass>();

  class PerformanceObserverClass {
    constructor(callback: unknown) {
      if (typeof callback !== "function") {
        throw new TypeError(
          "Failed to construct 'PerformanceObserver': The callback provided as parameter 1 is not a function.",
        );
      }
      observerStates.set(this, {
        callback: callback as ObserverCallback,
        entryTypes: new Set(),
        mode: null,
        pending: [],
        scheduled: false,
        generation: 0,
        needsDroppedEntriesCount: false,
      });
    }

    observe(init?: unknown): void {
      const state = recordOf(observerStates, this);
      if (typeof init !== "object" || init === null) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': The provided value is not of type 'PerformanceObserverInit'.",
        );
      }
      const options = init as Record<string, unknown>;
      const type = options["type"];
      const entryTypes = options["entryTypes"];
      const wantsType = type !== undefined;
      const wantsEntryTypes = entryTypes !== undefined;
      if (wantsType === wantsEntryTypes) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': Exactly one of 'type' and 'entryTypes' must be provided.",
        );
      }
      if (wantsType) {
        if (state.mode === "entryTypes") {
          throw new DOMException(
            "Failed to execute 'observe' on 'PerformanceObserver': Cannot switch from 'entryTypes' to 'type'.",
            "InvalidModificationError",
          );
        }
        state.mode = "type";
        const entryType = String(type);
        // Case-sensitive and unknown types are ignored rather than rejected.
        if (!WORKER_SUPPORTED_ENTRY_TYPES.includes(entryType)) return;
        state.entryTypes.add(entryType);
        state.needsDroppedEntriesCount = true;
        activeObservers.add(this);
        if (options["buffered"] === true) {
          const queued = new Set(state.pending);
          let matched = 0;
          for (const entry of timeline.entries) {
            if (entry.entryType !== entryType || queued.has(entry)) continue;
            state.pending.push(entry);
            queued.add(entry);
            matched += 1;
          }
          // A dropped resource entry is not in the timeline, but its count must still deliver.
          if (matched > 0 || (entryType === "resource" && resourceBuffer.droppedCount > 0)) {
            this._schedule();
          }
        }
        return;
      }
      if (state.mode === "type") {
        throw new DOMException(
          "Failed to execute 'observe' on 'PerformanceObserver': Cannot switch from 'type' to 'entryTypes'.",
          "InvalidModificationError",
        );
      }
      // WebIDL sequences reject strings: observe({ entryTypes: "mark" }) throws TypeError.
      if (!isIterable(entryTypes)) {
        throw new TypeError(
          "Failed to execute 'observe' on 'PerformanceObserver': The provided value cannot be converted to a sequence.",
        );
      }
      state.mode = "entryTypes";
      state.needsDroppedEntriesCount = true;
      const nextTypes = new Set<string>();
      for (const value of entryTypes) {
        const entryType = String(value);
        if (WORKER_SUPPORTED_ENTRY_TYPES.includes(entryType)) nextTypes.add(entryType);
      }
      state.entryTypes = nextTypes;
      // The buffered flag is ignored in entryTypes mode: no past entries are delivered.
      if (nextTypes.size > 0) activeObservers.add(this);
      else activeObservers.delete(this);
    }

    takeRecords(): PerformanceEntryView[] {
      const state = recordOf(observerStates, this);
      const snapshot = state.pending.slice().sort(byStartTime);
      state.pending.length = 0;
      return snapshot;
    }

    disconnect(): void {
      const state = recordOf(observerStates, this);
      state.pending.length = 0;
      state.entryTypes = new Set();
      state.mode = null;
      state.scheduled = false;
      state.needsDroppedEntriesCount = false;
      state.generation += 1;
      activeObservers.delete(this);
    }

    _schedule(): void {
      const state = recordOf(observerStates, this);
      if (state.scheduled) return;
      state.scheduled = true;
      const generation = state.generation;
      activePerfFlushes += 1;
      nativeSetTimeout(() => {
        activePerfFlushes = Math.max(0, activePerfFlushes - 1);
        if (generation === state.generation) {
          state.scheduled = false;
          this._flush();
        }
        scheduleIdleCloseCheck();
      }, 0);
    }

    _flush(): void {
      const state = recordOf(observerStates, this);
      const droppedCount = state.needsDroppedEntriesCount
        ? state.entryTypes.has("resource")
          ? resourceBuffer.droppedCount
          : 0
        : undefined;
      // A dropped-entry count is delivered even when the list itself is empty.
      if (state.pending.length === 0 && !(droppedCount !== undefined && droppedCount > 0)) return;
      const snapshot = state.pending.slice().sort(byStartTime);
      state.pending.length = 0;
      const deliveryOptions: ObserverDeliveryOptions =
        droppedCount !== undefined ? { droppedEntriesCount: droppedCount } : {};
      state.needsDroppedEntriesCount = false;
      try {
        // Performance Timeline L2 §4.4: the callback's this value is the observer itself.
        Reflect.apply(state.callback, this, [
          new PerformanceObserverEntryListClass(ENTRY_LIST_TOKEN, snapshot),
          this,
          deliveryOptions,
        ]);
      } catch (error) {
        reportException(error);
      }
    }
  }

  Object.defineProperty(PerformanceObserverClass, "supportedEntryTypes", {
    get: (): readonly string[] => WORKER_SUPPORTED_ENTRY_TYPES,
    enumerable: false,
    configurable: true,
  });

  const notifyObservers = (entry: PerformanceEntryView): void => {
    for (const observer of activeObservers) {
      const state = observerStates.get(observer);
      if (state === undefined || !state.entryTypes.has(entry.entryType)) continue;
      state.pending.push(entry);
      observer._schedule();
    }
  };

  // --- Performance ------------------------------------------------------------

  const PERFORMANCE_TOKEN = Symbol("kitesurfPerformance");
  const performanceStates = new WeakMap<object, { timeOrigin: number; now: () => number }>();

  class PerformanceClass extends EventTarget {
    constructor(token: unknown) {
      super();
      if (token !== PERFORMANCE_TOKEN) throw new TypeError("Illegal constructor");
      performanceStates.set(this, { timeOrigin, now: clock });
    }
    get timeOrigin(): number {
      return recordOf(performanceStates, this).timeOrigin;
    }
    now(): number {
      return recordOf(performanceStates, this).now();
    }
    // Default parameters (not `?`) keep `.length` at the WebIDL arity: mark.length is 1.
    mark(name: unknown, options: unknown = undefined): PerformanceMarkClass {
      recordOf(performanceStates, this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'mark' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      const entry = new PerformanceMarkClass(String(name), options, {
        token: MARK_START_TIME_TOKEN,
        startTime: clock(),
      });
      appendEntry(entry);
      notifyObservers(entry);
      return entry;
    }
    measure(
      name: unknown,
      startOrOptions: unknown = undefined,
      endMark: unknown = undefined,
    ): PerformanceMeasureClass {
      recordOf(performanceStates, this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'measure' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      let startTime = 0;
      let endTime = clock();
      let detail: unknown;
      if (typeof startOrOptions === "object" && startOrOptions !== null) {
        const options = startOrOptions as Record<string, unknown>;
        const hasStart = options["start"] !== undefined;
        const hasEnd = options["end"] !== undefined;
        const hasDuration = options["duration"] !== undefined;
        const hasDetail = options["detail"] !== undefined;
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
        if (hasStart) startTime = resolveOptionTimestamp(options["start"], "start");
        if (hasEnd) endTime = resolveOptionTimestamp(options["end"], "end");
        if (hasDuration) {
          const duration = Number(options["duration"]);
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
          endTime = resolveMarkName(String(endMark));
        }
        detail = options["detail"];
      } else {
        if (startOrOptions !== undefined && startOrOptions !== null) {
          startTime = resolveMarkName(String(startOrOptions));
        }
        if (endMark !== undefined && endMark !== null) {
          endTime = resolveMarkName(String(endMark));
        }
      }
      // Negative durations are legal: a start mark may follow its end mark.
      const entry = new PerformanceMeasureClass(
        MEASURE_TOKEN,
        String(name),
        startTime,
        endTime - startTime,
        detail,
      );
      appendEntry(entry);
      notifyObservers(entry);
      return entry;
    }
    getEntries(): PerformanceEntryView[] {
      recordOf(performanceStates, this);
      return sortedEntries().slice();
    }
    getEntriesByType(entryType?: unknown): PerformanceEntryView[] {
      recordOf(performanceStates, this);
      const wanted = String(entryType);
      return sortedEntries().filter((entry) => entry.entryType === wanted);
    }
    getEntriesByName(name: unknown, entryType?: unknown): PerformanceEntryView[] {
      recordOf(performanceStates, this);
      const wantedName = String(name);
      const wantedType = entryType === undefined ? undefined : String(entryType);
      return sortedEntries().filter(
        (entry) =>
          entry.name === wantedName && (wantedType === undefined || entry.entryType === wantedType),
      );
    }
    clearMarks(name: unknown = undefined): void {
      recordOf(performanceStates, this);
      clearEntries("mark", name);
    }
    clearMeasures(name: unknown = undefined): void {
      recordOf(performanceStates, this);
      clearEntries("measure", name);
    }
    clearResourceTimings(): void {
      recordOf(performanceStates, this);
      clearEntries("resource", undefined);
      resourceBuffer.currentCount = 0;
    }
    setResourceTimingBufferSize(maxSize: unknown): void {
      recordOf(performanceStates, this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'setResourceTimingBufferSize' on 'Performance': 1 argument required, but only 0 present.",
        );
      }
      // WebIDL unsigned long: NaN, Infinity and -0 become 0, negatives wrap modulo 2^32.
      resourceBuffer.maxSize = Number(maxSize) >>> 0;
    }
    get onresourcetimingbufferfull(): ((event: unknown) => void) | null {
      recordOf(performanceStates, this);
      return bufferFullHandlers.get(this)?.handler ?? null;
    }
    set onresourcetimingbufferfull(handler: unknown) {
      recordOf(performanceStates, this);
      if (typeof handler !== "function") {
        bufferFullHandlers.set(this, { handler: null, invoked: false });
        return;
      }
      // The stored value wraps the script handler so dispatchBufferFull can tell whether the
      // realm's own dispatch already invoked it; reading the attribute still yields a function.
      const wrapped = (event: unknown): void => {
        const state = bufferFullHandlers.get(this);
        if (state !== undefined) state.invoked = true;
        handler.call(this, event);
      };
      bufferFullHandlers.set(this, { handler: wrapped, invoked: false });
    }
    toJSON(): { timeOrigin: number } {
      return { timeOrigin: recordOf(performanceStates, this).timeOrigin };
    }
  }

  // WebIDL exposes interface operations and attributes as enumerable properties.
  const performanceInterfaces: ReadonlyArray<{
    readonly name: string;
    readonly ctor: Function;
    readonly length: number;
    readonly members?: readonly string[];
    readonly ops?: ReadonlyArray<readonly [string, number]>;
  }> = [
    {
      name: "PerformanceEntry",
      ctor: PerformanceEntryClass,
      length: 0,
      members: ["id", "name", "entryType", "startTime", "duration", "navigationId", "toJSON"],
      ops: [["toJSON", 0]],
    },
    {
      name: "PerformanceMark",
      ctor: PerformanceMarkClass,
      length: 1,
      members: ["detail", "toJSON"],
      ops: [["toJSON", 0]],
    },
    {
      name: "PerformanceMeasure",
      ctor: PerformanceMeasureClass,
      length: 0,
      members: ["detail", "toJSON"],
      ops: [["toJSON", 0]],
    },
    {
      name: "PerformanceResourceTiming",
      ctor: PerformanceResourceTimingClass,
      length: 0,
      members: [...RESOURCE_ATTRIBUTES, "toJSON"],
      ops: [["toJSON", 0]],
    },
    {
      name: "PerformanceObserver",
      ctor: PerformanceObserverClass,
      length: 1,
    },
    {
      name: "PerformanceObserverEntryList",
      ctor: PerformanceObserverEntryListClass,
      length: 0,
      members: ["getEntries", "getEntriesByType", "getEntriesByName"],
      ops: [
        ["getEntries", 0],
        ["getEntriesByType", 1],
        ["getEntriesByName", 1],
      ],
    },
    {
      name: "Performance",
      ctor: PerformanceClass,
      length: 0,
      members: [
        "timeOrigin",
        "now",
        "toJSON",
        "mark",
        "clearMarks",
        "measure",
        "clearMeasures",
        "getEntries",
        "getEntriesByType",
        "getEntriesByName",
        "clearResourceTimings",
        "setResourceTimingBufferSize",
        "onresourcetimingbufferfull",
      ],
      ops: [
        ["now", 0],
        ["toJSON", 0],
        ["mark", 1],
        ["measure", 1],
        ["clearMarks", 0],
        ["clearMeasures", 0],
        ["getEntries", 0],
        ["getEntriesByType", 1],
        ["getEntriesByName", 1],
        ["clearResourceTimings", 0],
        ["setResourceTimingBufferSize", 1],
      ],
    },
  ];
  for (const spec of performanceInterfaces) {
    if (spec.members !== undefined) exposeInterfaceMembers(spec.ctor.prototype, spec.members);
    if (spec.ops !== undefined) {
      for (const [opName, opLength] of spec.ops) {
        setOperationLength(spec.ctor.prototype, opName, opLength);
      }
    }
    setInterfaceLength(spec.ctor, spec.length);
    setInterfaceTag(spec.ctor.prototype, spec.name);
    Object.defineProperty(scope, spec.name, {
      value: spec.ctor,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  }
  const performance = new PerformanceClass(PERFORMANCE_TOKEN);
  defineValue("performance", performance);

  workerPerformanceNow = clock;
  recordWorkerResourceTimingImpl = (input: ResourceTimingInit): void => {
    addResourceEntry(
      new PerformanceResourceTimingClass(RESOURCE_TIMING_TOKEN, {
        name: input.name,
        startTime: input.startTime,
        duration: input.duration,
        initiatorType: input.initiatorType,
        nextHopProtocol: resolveNextHopProtocol(input.name),
        responseStatus: input.responseStatus,
      }),
    );
  };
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
    const startTime = workerPerformanceNow();
    return trackAsyncFetchOp(() =>
      Promise.resolve(Reflect.apply(currentFetch, this, args)).then((res) => {
        // Resource Timing: every fetch the worker makes becomes a PerformanceResourceTiming entry.
        const resolvedUrl = res instanceof Response ? res.url : "";
        recordWorkerResourceTiming({
          name: resolvedUrl || String(args[0]),
          startTime,
          duration: workerPerformanceNow() - startTime,
          initiatorType: "fetch",
          responseStatus: res instanceof Response ? res.status : 0,
        });
        return wrapResponseBodyReads(res);
      }),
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
