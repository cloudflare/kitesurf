// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Worker-realm API parity: URL statics, reportError, createImageBitmap option checks, and thin
// worker wiring over the shared page-script Web Locks implementation.

import {
  createWebLocksCoordinator,
  installWebLocks as installSharedWebLocks,
  type LockModeValue,
} from "@kitesurf/page-script/web-locks";

type UnknownRecord = Record<PropertyKey, unknown>;

const INSTALLED = Symbol.for("kitesurf.workerCompat");
const REPORT_ERROR_INSTALLED = Symbol.for("kitesurf.workerCompat.reportError");
const IMAGE_BITMAP_PATCHED = Symbol.for("kitesurf.workerCompat.createImageBitmap");

const IMAGE_ORIENTATIONS: readonly string[] = ["from-image", "flipY", "none"];
const PREMULTIPLY_ALPHA_VALUES: readonly string[] = ["none", "premultiply", "default"];
const COLOR_SPACE_CONVERSION_VALUES: readonly string[] = ["none", "default"];
const RESIZE_QUALITY_VALUES: readonly string[] = ["pixelated", "low", "medium", "high"];

export type DomExceptionConstructor = new (message?: string, name?: string) => Error;

/** ProgressEventInit is absent from the workers lib; mirror the DOM dictionary. */
export interface WorkerProgressEventInit extends EventInit {
  readonly lengthComputable?: boolean;
  readonly loaded?: number;
  readonly total?: number;
}

export type ProgressEventConstructor = new (type: string, init?: WorkerProgressEventInit) => Event;

/** ErrorEventInit is absent from the workers lib; mirror the DOM dictionary. */
export interface WorkerErrorEventInit extends EventInit {
  readonly message?: string;
  readonly filename?: string;
  readonly lineno?: number;
  readonly colno?: number;
  readonly error?: unknown;
}

export type ErrorEventConstructor = new (type: string, init?: WorkerErrorEventInit) => Event;
export type UrlConstructor = new (url: string, base?: string) => URL;
export type RequestConstructor = new (input: unknown, init?: unknown) => Request;
export type ResponseConstructor = new (body?: unknown, init?: unknown) => Response;
export type HeadersConstructor = new (init?: unknown) => Headers;
export type FetchFunction = (input: unknown, init?: unknown) => Promise<Response>;

// --- Shared helpers -----------------------------------------------------------

function isObject(value: unknown): value is UnknownRecord {
  return typeof value === "object" && value !== null;
}

function readConstructor<T>(target: object, key: PropertyKey): T | undefined {
  const value: unknown = Reflect.get(target, key);
  if (typeof value !== "function") return undefined;
  return value as T;
}

function toStringValue(value: unknown, context: string): string {
  if (typeof value === "symbol") {
    throw new TypeError(`${context}: a Symbol cannot be converted to a string.`);
  }
  return String(value);
}

function canRedefine(target: object, key: PropertyKey): boolean {
  const descriptor = Object.getOwnPropertyDescriptor(target, key);
  return descriptor === undefined || descriptor.configurable === true;
}

function defineGlobal(
  target: UnknownRecord,
  key: PropertyKey,
  value: unknown,
  enumerable: boolean,
): void {
  if (!canRedefine(target, key)) return;
  Object.defineProperty(target, key, { value, writable: true, enumerable, configurable: true });
}

function defineOperation(owner: object, name: string, operation: Function, length: number): void {
  Object.defineProperty(operation, "name", { value: name, configurable: true });
  Object.defineProperty(operation, "length", { value: length, configurable: true });
  if (!canRedefine(owner, name)) return;
  Object.defineProperty(owner, name, {
    value: operation,
    writable: true,
    enumerable: false,
    configurable: true,
  });
}

const nativeSetTimeout = globalThis.setTimeout.bind(globalThis);

function defaultQueueTask(task: () => void): void {
  nativeSetTimeout(task, 0);
}

// --- URL.parse and URL.canParse (WHATWG URL §6.1) -----------------------------

function probeCanParse(canParse: unknown): boolean {
  if (typeof canParse !== "function") return false;
  try {
    return Reflect.apply(canParse, undefined, [undefined, "aaa:/b"]) === true;
  } catch {
    return false;
  }
}

export function installUrlStatics(target: UnknownRecord): void {
  const value: unknown = Reflect.get(target, "URL");
  if (typeof value !== "function") return;
  const NativeUrl = value as UrlConstructor;
  const nativeParse: unknown = Reflect.get(NativeUrl, "parse");
  if (typeof nativeParse === "function" && probeCanParse(Reflect.get(NativeUrl, "canParse"))) {
    return;
  }

  const parse = function parse(this: unknown, url: unknown, base?: unknown): URL | null {
    void this;
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'parse' on 'URL': 1 argument required, but only 0 present.",
      );
    }
    const urlText = toStringValue(url, "URL.parse");
    const baseText = base === undefined ? undefined : toStringValue(base, "URL.parse");
    try {
      return baseText === undefined ? new NativeUrl(urlText) : new NativeUrl(urlText, baseText);
    } catch {
      return null;
    }
  };
  defineOperation(NativeUrl, "parse", parse, 1);

  const canParse = function canParse(this: unknown, url: unknown, base?: unknown): boolean {
    void this;
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'canParse' on 'URL': 1 argument required, but only 0 present.",
      );
    }
    const urlText = toStringValue(url, "URL.canParse");
    const baseText = base === undefined ? undefined : toStringValue(base, "URL.canParse");
    try {
      if (baseText === undefined) void new NativeUrl(urlText);
      else void new NativeUrl(urlText, baseText);
      return true;
    } catch {
      return false;
    }
  };
  defineOperation(NativeUrl, "canParse", canParse, 1);
}

// --- reportError (HTML §8.1.7.3.6) --------------------------------------------

export interface WorkerReportErrorOptions {
  /** Default filename for the dispatched ErrorEvent. */
  readonly scriptUrl?: string;
  /** ErrorEvent constructor; defaults to target.ErrorEvent, then Event. */
  readonly ErrorEvent?: ErrorEventConstructor;
  /** Scope error dispatcher; defaults to target.dispatchEvent. */
  readonly dispatchError?: (event: Event) => boolean;
}

function reportErrorMessage(error: unknown): string {
  if (isObject(error)) {
    const message: unknown = Reflect.get(error, "message");
    if (typeof message === "string" && message !== "") {
      const name: unknown = Reflect.get(error, "name");
      const label = typeof name === "string" && name !== "" ? name : "Error";
      return `Uncaught ${label}: ${message}`;
    }
  }
  return `Uncaught ${String(error)}`;
}

function createReportErrorEvent(
  constructor: ErrorEventConstructor | undefined,
  error: unknown,
  scriptUrl: string,
): Event {
  const init: WorkerErrorEventInit = {
    message: reportErrorMessage(error),
    filename: scriptUrl,
    lineno: 0,
    colno: 0,
    error,
    cancelable: true,
    bubbles: false,
  };
  if (constructor === undefined) return new Event("error", init);
  return new constructor("error", init);
}

function dispatchReportErrorEvent(
  target: UnknownRecord,
  event: Event,
  dispatchError: ((event: Event) => boolean) | undefined,
): void {
  if (dispatchError !== undefined) {
    dispatchError(event);
    return;
  }
  const dispatch: unknown = Reflect.get(target, "dispatchEvent");
  if (typeof dispatch === "function") Reflect.apply(dispatch, target, [event]);
}

export function installReportError(
  target: UnknownRecord,
  options: WorkerReportErrorOptions = {},
): void {
  const existing: unknown = Reflect.get(target, "reportError");
  if (typeof existing === "function" && Reflect.get(existing, REPORT_ERROR_INSTALLED) === true) {
    return;
  }
  const constructor =
    options.ErrorEvent ?? readConstructor<ErrorEventConstructor>(target, "ErrorEvent");
  const scriptUrl = options.scriptUrl ?? "";
  let reporting = false;

  const reportError = function reportError(this: unknown, error: unknown): void {
    void this;
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'reportError': 1 argument required, but only 0 present.",
      );
    }
    // An error listener that calls reportError again must not recurse.
    if (reporting) return;
    reporting = true;
    try {
      const event = createReportErrorEvent(constructor, error, scriptUrl);
      dispatchReportErrorEvent(target, event, options.dispatchError);
    } finally {
      reporting = false;
    }
  };
  Object.defineProperty(reportError, "length", { value: 1, configurable: true });
  Object.defineProperty(reportError, REPORT_ERROR_INSTALLED, { value: true, configurable: true });
  defineGlobal(target, "reportError", reportError, true);
}

// --- Web Locks API (delegated to @kitesurf/page-script/web-locks) -------------

export type WorkerLockMode = LockModeValue;

export interface WorkerLock {
  readonly name: string;
  readonly mode: WorkerLockMode;
}

export interface WorkerLockInfo {
  readonly name: string;
  readonly mode: WorkerLockMode;
  readonly clientId: string;
}

export interface WorkerLockSnapshot {
  readonly held: readonly WorkerLockInfo[];
  readonly pending: readonly WorkerLockInfo[];
}

export type WorkerLockCallback = (lock: WorkerLock | null) => unknown;

export interface WorkerLockOptions {
  readonly mode?: WorkerLockMode;
  readonly ifAvailable?: boolean;
  readonly steal?: boolean;
  readonly signal?: AbortSignal;
}

export interface WorkerLockManager {
  request(name: string, callback: WorkerLockCallback): Promise<unknown>;
  request(name: string, options: WorkerLockOptions, callback: WorkerLockCallback): Promise<unknown>;
  query(): Promise<WorkerLockSnapshot>;
}

export interface WorkerLocksOptions {
  /** Worker origin string; "null" is an opaque origin. */
  readonly origin?: string;
  readonly clientId?: string;
}

interface LockRealm {
  readonly manager: WorkerLockManager;
  readonly reset: () => void;
}

function installLockManager(target: UnknownRecord, options: WorkerLocksOptions): LockRealm {
  const existingNavigator: unknown = Reflect.get(target, "navigator");
  const navigator = isObject(existingNavigator) ? existingNavigator : {};
  if (!isObject(existingNavigator)) defineGlobal(target, "navigator", navigator, true);

  const workerNavCtor: unknown = Reflect.get(target, "WorkerNavigator");
  const workerNavProto: unknown =
    typeof workerNavCtor === "function" ? Reflect.get(workerNavCtor, "prototype") : undefined;
  const navigatorProto = isObject(workerNavProto) ? workerNavProto : undefined;
  const abortSignalCtor = readConstructor<{ readonly prototype: object }>(target, "AbortSignal");
  const domException =
    readConstructor<DomExceptionConstructor>(target, "DOMException") ?? DOMException;
  const origin = options.origin ?? "https://worker.invalid";

  const handle = installSharedWebLocks({
    global: target,
    navigator,
    ...(navigatorProto !== undefined ? { navigatorProto } : {}),
    ...(abortSignalCtor !== undefined ? { AbortSignal: abortSignalCtor } : {}),
    DOMException: domException,
    isSecureContext: true,
    getOrigin: () => origin,
    ...(options.clientId !== undefined ? { clientId: options.clientId } : {}),
    coordinator: createWebLocksCoordinator(),
  });
  return {
    manager: handle.locks as WorkerLockManager,
    reset: () => {
      handle.releaseClient();
      handle.reset();
    },
  };
}

/** Installs Lock, LockManager and navigator.locks, returning the realm's manager. */
export function installWebLocks(
  target: UnknownRecord,
  options: WorkerLocksOptions = {},
): WorkerLockManager {
  return installLockManager(target, options).manager;
}

// --- createImageBitmap option validation -------------------------------------

function validateEnumOption(
  options: object,
  name: string,
  allowed: readonly string[],
  typeName: string,
): void {
  const value: unknown = Reflect.get(options, name);
  if (value === undefined) return;
  const text = toStringValue(value, `createImageBitmap ${name}`);
  if (allowed.includes(text)) return;
  throw new TypeError(
    `Failed to execute 'createImageBitmap': The provided value '${text}' is not a valid enum value of type ${typeName}.`,
  );
}

function validateImageBitmapOptions(options: unknown): void {
  if (!isObject(options) && typeof options !== "function") {
    throw new TypeError(
      "Failed to execute 'createImageBitmap': the options argument is not an object.",
    );
  }
  validateEnumOption(options, "imageOrientation", IMAGE_ORIENTATIONS, "ImageOrientation");
  validateEnumOption(options, "premultiplyAlpha", PREMULTIPLY_ALPHA_VALUES, "PremultiplyAlpha");
  validateEnumOption(
    options,
    "colorSpaceConversion",
    COLOR_SPACE_CONVERSION_VALUES,
    "ColorSpaceConversion",
  );
  validateEnumOption(options, "resizeQuality", RESIZE_QUALITY_VALUES, "ResizeQuality");
}

/**
 * Wraps the realm's createImageBitmap so synchronous arity and enum errors become rejections.
 * Idempotent per target through a symbol marker on the installed function.
 */
export function patchWorkerCreateImageBitmap(target: UnknownRecord): void {
  const original: unknown = Reflect.get(target, "createImageBitmap");
  if (typeof original !== "function") return;
  if (Reflect.get(original, IMAGE_BITMAP_PATCHED) === true) return;

  const createImageBitmap = async function createImageBitmap(
    this: unknown,
    source: unknown,
    ...rest: unknown[]
  ): Promise<unknown> {
    void this;
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'createImageBitmap': 1 argument required, but only 0 present.",
      );
    }
    const total = 1 + rest.length;
    let optionsValue: unknown;
    if (total === 2) optionsValue = rest[0];
    else if (total >= 6) optionsValue = rest[4];
    if (optionsValue !== undefined && optionsValue !== null) {
      validateImageBitmapOptions(optionsValue);
    }
    return Reflect.apply(original, target, [source, ...rest]);
  };
  Object.defineProperty(createImageBitmap, "name", { value: "createImageBitmap" });
  Object.defineProperty(createImageBitmap, "length", { value: 1, configurable: true });
  Object.defineProperty(createImageBitmap, IMAGE_BITMAP_PATCHED, {
    value: true,
    configurable: true,
  });
  defineGlobal(target, "createImageBitmap", createImageBitmap, false);
}

// --- installWorkerCompat -----------------------------------------------------

export interface WorkerFileApiCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly EventTarget?: typeof EventTarget;
  readonly ProgressEvent?: ProgressEventConstructor;
  readonly DOMException?: DomExceptionConstructor;
  readonly queueTask?: (task: () => void) => void;
}

export interface WorkerCompatInstallers {
  readonly installStreamsCompat?: (target: Record<PropertyKey, unknown>) => void;
  readonly installFileApiCompat?: (env: WorkerFileApiCompatEnv) => void;
  readonly installUrlPatternShim?: (targetGlobal: object) => void;
  readonly installWebCryptoCompat?: (targetGlobal: object) => void;
}

export interface WorkerCompatOptions {
  /** Worker origin string (e.g. "https://example.test" or "null" for opaque). */
  readonly origin?: string;
  /** Worker script URL (used as default filename for reportError ErrorEvent). */
  readonly scriptUrl?: string;
  /** Injected page-script compat installers wired by scope.ts / tests. */
  readonly installers?: WorkerCompatInstallers;
  /** EventTarget constructor for FileReader (defaults to target.EventTarget). */
  readonly EventTarget?: typeof EventTarget;
  /** ProgressEvent constructor (defaults to target.ProgressEvent, fallback Event). */
  readonly ProgressEvent?: ProgressEventConstructor;
  /** ErrorEvent constructor (defaults to target.ErrorEvent). */
  readonly ErrorEvent?: ErrorEventConstructor;
  /** DOMException constructor (defaults to target.DOMException). */
  readonly DOMException?: DomExceptionConstructor;
  /** Task scheduler for async callbacks (defaults to captured setTimeout(fn, 0)). */
  readonly queueTask?: (task: () => void) => void;
  /** Scope error dispatcher (e.g. scope.ts dispatchOnScope("error", ev)). */
  readonly dispatchError?: (event: Event) => boolean;
}

export interface WorkerCompatHandle {
  readonly lockManager: WorkerLockManager;
  readonly reset: () => void;
}

const handles = new WeakMap<object, WorkerCompatHandle>();

function isCompatHandle(value: unknown): value is WorkerCompatHandle {
  if (!isObject(value)) return false;
  return (
    typeof Reflect.get(value, "reset") === "function" &&
    isObject(Reflect.get(value, "lockManager"))
  );
}

function buildFileApiEnv(
  target: UnknownRecord,
  options: WorkerCompatOptions,
  eventTarget: typeof EventTarget | undefined,
  progressEvent: ProgressEventConstructor | undefined,
  domException: DomExceptionConstructor | undefined,
): WorkerFileApiCompatEnv {
  return {
    global: target,
    ...(eventTarget !== undefined ? { EventTarget: eventTarget } : {}),
    ...(progressEvent !== undefined ? { ProgressEvent: progressEvent } : {}),
    ...(domException !== undefined ? { DOMException: domException } : {}),
    queueTask: options.queueTask ?? defaultQueueTask,
  };
}

/**
 * Installs worker-realm API parity onto a DedicatedWorkerGlobalScope-like target.
 * Safe to call repeatedly: returns the existing handle on subsequent calls.
 */
export function installWorkerCompat(
  target: UnknownRecord,
  options: WorkerCompatOptions = {},
): WorkerCompatHandle {
  const existing = handles.get(target);
  if (existing !== undefined) return existing;
  const marked: unknown = Reflect.get(target, INSTALLED);
  if (isCompatHandle(marked)) {
    handles.set(target, marked);
    return marked;
  }

  installUrlStatics(target);

  const installers = options.installers;
  installers?.installStreamsCompat?.(target);
  const eventTarget =
    options.EventTarget ?? readConstructor<typeof EventTarget>(target, "EventTarget");
  const progressEvent =
    options.ProgressEvent ?? readConstructor<ProgressEventConstructor>(target, "ProgressEvent");
  const domException =
    options.DOMException ?? readConstructor<DomExceptionConstructor>(target, "DOMException");
  installers?.installFileApiCompat?.(
    buildFileApiEnv(target, options, eventTarget, progressEvent, domException),
  );
  installers?.installUrlPatternShim?.(target);
  installers?.installWebCryptoCompat?.(target);

  installReportError(target, {
    ...(options.scriptUrl !== undefined ? { scriptUrl: options.scriptUrl } : {}),
    ...(options.ErrorEvent !== undefined ? { ErrorEvent: options.ErrorEvent } : {}),
    ...(options.dispatchError !== undefined ? { dispatchError: options.dispatchError } : {}),
  });

  const lockRealm = installLockManager(target, {
    ...(options.origin !== undefined ? { origin: options.origin } : {}),
  });
  patchWorkerCreateImageBitmap(target);

  const handle: WorkerCompatHandle = {
    lockManager: lockRealm.manager,
    reset: () => {
      lockRealm.reset();
    },
  };
  handles.set(target, handle);
  if (canRedefine(target, INSTALLED)) {
    Object.defineProperty(target, INSTALLED, {
      value: handle,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }
  return handle;
}
