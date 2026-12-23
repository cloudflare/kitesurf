// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Navigator surfaces the page realm still lacks: StorageManager, a real sendBeacon, the
// user-activation wiring seam, and the remaining Navigator interfaces. Deliberately
// import-free so page-script, worker-script and the unit tests can each load it directly.

export interface NavEventTargetLike {
  addEventListener(type: string, listener: unknown, options?: unknown): void;
  removeEventListener(type: string, listener: unknown, options?: unknown): void;
  dispatchEvent(event: unknown): boolean;
}

export interface UserActivationTrackerLike {
  notifyActivation(): void;
  consumeTransientActivation(): boolean;
  reset(): void;
  readonly hasBeenActive: boolean;
  readonly isActive: boolean;
}

export interface UserActivationBridge {
  /** Notifies tracker iff trusted input event is an HTML activation-triggering input event. */
  notifyTrustedInput(eventType: string, key?: string): boolean;
  consumeTransientActivation(): boolean;
  reset(): void;
  readonly tracker: UserActivationTrackerLike;
}

export interface SendBeaconFetchInit {
  readonly method: "POST";
  readonly body?: unknown;
  readonly headers?: Readonly<Record<string, string>>;
  readonly mode: "cors" | "no-cors";
  readonly credentials: "include";
  readonly keepalive: true;
}

export interface SendBeaconDeps {
  readonly getBaseUrl: () => string;
  readonly fetch: (url: string, init: SendBeaconFetchInit) => Promise<unknown>;
  readonly isReadableStream?: (value: unknown) => boolean;
  readonly isBlob?: (value: unknown) => value is { readonly size: number; readonly type: string };
  readonly isFormData?: (value: unknown) => value is Iterable<[string, unknown]>;
  readonly isURLSearchParams?: (value: unknown) => value is { toString(): string };
  /** Optional shared keepalive byte counter hooks (to coordinate with fetch-shim). */
  readonly reserveKeepaliveBytes?: (bytes: number) => boolean;
  readonly releaseKeepaliveBytes?: (bytes: number) => void;
}

export interface NavigatorCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly navigatorProto?: object;
  readonly realm?: "window" | "worker";
  readonly EventTarget: {
    new (): NavEventTargetLike;
    readonly prototype: NavEventTargetLike;
  };
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly isSecureContext: boolean | (() => boolean);
  readonly getOrigin: () => string;
  readonly getBaseUrl: () => string;
  readonly fetch?: (url: string, init: SendBeaconFetchInit) => Promise<unknown>;
  readonly queueTask?: (task: () => void) => void;
  readonly getWebdriver?: () => boolean;
  readonly getDeviceMemory?: () => number;
  readonly getStorageUsageBytes?: () => number;
  readonly getStorageQuotaBytes?: () => number;
  readonly queryPersistentStoragePermission?: () => "granted" | "denied" | "prompt";
  readonly activationTracker?: UserActivationTrackerLike;
}

export interface NavigatorCompatHandle {
  readonly sendBeacon: ((url: unknown, data?: unknown) => boolean) | null;
  readonly userActivationBridge: UserActivationBridge | null;
  readonly interfaces: Readonly<Record<string, Function>>;
  readonly inflightBeaconBytes: () => number;
  reset(): void;
}

type CompatConstructor = Function & { readonly prototype: object };
type CompatGetter = (this: unknown) => unknown;
type CompatSetter = (this: unknown, value?: unknown) => void;
type CompatMethod = (this: unknown, ...args: unknown[]) => unknown;
type CompatCallback = (argument: unknown) => void;
type CompatTask = () => void;

interface BeaconPayload {
  readonly body: unknown;
  readonly bytes: number;
  readonly contentType: string | null;
  readonly multipart: boolean;
}

interface HandlerState {
  readonly target: NavEventTargetLike;
  readonly handlers: Map<string, CompatCallback>;
}

interface ServiceWorkerState extends HandlerState {
  ready: Promise<never> | null;
}

interface CredentialState {
  readonly id: string;
  readonly type: string;
  readonly name: string;
  readonly iconURL: string;
  readonly password: string;
  readonly provider: string;
  readonly protocol: string;
}

interface PositionErrorState {
  readonly code: number;
  readonly message: string;
}

interface CoordinatesState {
  readonly accuracy: number;
  readonly latitude: number;
  readonly longitude: number;
  readonly altitude: number | null;
  readonly altitudeAccuracy: number | null;
  readonly heading: number | null;
  readonly speed: number | null;
}

interface PositionState {
  readonly coords: object;
  readonly timestamp: number;
}

interface InstallContext {
  readonly env: NavigatorCompatEnv;
  readonly realm: "window" | "worker";
  readonly secure: boolean;
  readonly isOpaqueOrigin: () => boolean;
  readonly queueTask: (task: CompatTask) => void;
  readonly interfaces: Record<string, Function>;
  readonly resetters: CompatTask[];
}

interface NavigatorMembers {
  readonly target: object;
  readonly brand: object | null;
}

const INTERNAL_CONSTRUCT = Symbol("kitesurfNavigatorCompatInternalConstruct");
const ILLEGAL_CONSTRUCTOR = "Illegal constructor";
const ILLEGAL_INVOCATION = "Illegal invocation";

// Fetch §4.5 keepalive: at most 64 KiB of body may be in flight across the document.
const MAX_BEACON_KEEPALIVE_BYTES = 65536;
// Zero-byte beacons cost nothing, so cap their count instead of letting them pile up.
const MAX_INFLIGHT_BEACONS = 128;
const DEFAULT_STORAGE_QUOTA_BYTES = 512 * 1024 * 1024;
const DEFAULT_DEVICE_MEMORY_GB = 8;
const MAX_GEOLOCATION_WATCHES = 256;

const TEXT_CONTENT_TYPE = "text/plain;charset=UTF-8";
const FORM_URLENCODED_CONTENT_TYPE = "application/x-www-form-urlencoded;charset=UTF-8";
const MULTIPART_CONTENT_TYPE = "multipart/form-data";
const MULTIPART_BOUNDARY_BYTES = 24;
const MULTIPART_NAME_HEADER_BYTES = 'Content-Disposition: form-data; name=""'.length;
const MULTIPART_TYPE_HEADER_BYTES = "Content-Type: ".length;
const GEOLOCATION_DENIED_MESSAGE = "User denied Geolocation";
const SERVICE_WORKER_UNSUPPORTED_MESSAGE = "Service workers are not supported in this environment.";

const PERMISSION_DENIED = 1;
const POSITION_UNAVAILABLE = 2;
const TIMEOUT = 3;
const GEOLOCATION_POSITION_ERROR_CONSTANTS: Readonly<Record<string, number>> = {
  PERMISSION_DENIED,
  POSITION_UNAVAILABLE,
  TIMEOUT,
};

// https://html.spec.whatwg.org/multipage/interaction.html#activation-triggering-input-event
const ACTIVATION_TRIGGER_EVENTS: ReadonlySet<string> = new Set([
  "mousedown",
  "mouseup",
  "pointerdown",
  "pointerup",
  "touchend",
]);

const MODIFIER_KEYS: ReadonlySet<string> = new Set([
  "Shift",
  "Control",
  "Alt",
  "Meta",
  "CapsLock",
  "NumLock",
  "ScrollLock",
  "AltGraph",
  "Fn",
  "FnLock",
  "Symbol",
  "SymbolLock",
]);

const CORS_SAFELISTED_ESSENCES: ReadonlySet<string> = new Set([
  "text/plain",
  "application/x-www-form-urlencoded",
  "multipart/form-data",
]);

const textEncoder = new TextEncoder();

function noop(): void {}

function isObjectLike(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

function isCompatCallback(value: unknown): value is CompatCallback {
  return typeof value === "function";
}

function hasBrand(proto: object, receiver: unknown): boolean {
  if (!isObjectLike(receiver)) return false;
  return Object.prototype.isPrototypeOf.call(proto, receiver);
}

function stateOf<S>(states: WeakMap<object, S>, receiver: unknown): S {
  if (!isObjectLike(receiver)) throw new TypeError(ILLEGAL_INVOCATION);
  const state = states.get(receiver);
  if (state === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return state;
}

function byteCount(value: number): number {
  if (!Number.isFinite(value)) return 0;
  return Math.max(0, Math.trunc(value));
}

function utf8ByteLength(value: string): number {
  for (let index = 0; index < value.length; index++) {
    if (value.charCodeAt(index) > 0x7f) return textEncoder.encode(value).byteLength;
  }
  return value.length;
}

function defineGetter(proto: object, name: string, get: CompatGetter): void {
  Object.defineProperty(get, "name", { value: `get ${name}`, configurable: true });
  Object.defineProperty(proto, name, { get, configurable: true, enumerable: true });
}

function defineAccessor(proto: object, name: string, get: CompatGetter, set: CompatSetter): void {
  Object.defineProperty(get, "name", { value: `get ${name}`, configurable: true });
  Object.defineProperty(set, "name", { value: `set ${name}`, configurable: true });
  Object.defineProperty(proto, name, { get, set, configurable: true, enumerable: true });
}

function defineMethod(proto: object, name: string, length: number, method: CompatMethod): void {
  Object.defineProperty(method, "name", { value: name, configurable: true });
  Object.defineProperty(method, "length", { value: length, configurable: true });
  Object.defineProperty(proto, name, {
    value: method,
    writable: true,
    configurable: true,
    enumerable: true,
  });
}

function defineBrandedGetter<S>(
  proto: object,
  name: string,
  states: WeakMap<object, S>,
  read: (state: S) => unknown,
): void {
  defineGetter(proto, name, function (this: unknown): unknown {
    return read(stateOf(states, this));
  });
}

function defineBrandedMethod<S>(
  proto: object,
  name: string,
  states: WeakMap<object, S>,
  length: number,
  run: (state: S, args: readonly unknown[]) => unknown,
): void {
  defineMethod(proto, name, length, function (this: unknown, ...args: unknown[]): unknown {
    return run(stateOf(states, this), args);
  });
}

function defineEventHandler<S extends HandlerState>(
  proto: object,
  name: string,
  states: WeakMap<object, S>,
  type: string,
): void {
  defineAccessor(
    proto,
    name,
    function (this: unknown): CompatCallback | null {
      return stateOf(states, this).handlers.get(type) ?? null;
    },
    function (this: unknown, value?: unknown): void {
      const state = stateOf(states, this);
      const previous = state.handlers.get(type);
      if (previous !== undefined) {
        state.target.removeEventListener(type, previous);
        state.handlers.delete(type);
      }
      if (!isCompatCallback(value)) return;
      state.target.addEventListener(type, value);
      state.handlers.set(type, value);
    },
  );
}

function makeInterface(
  name: string,
  initialize?: (newTarget: Function) => unknown,
): CompatConstructor {
  const ctor = function (this: unknown, token?: unknown): unknown {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError(ILLEGAL_CONSTRUCTOR);
    return initialize?.(new.target ?? ctor);
  };
  Object.defineProperty(ctor, "name", { value: name, configurable: true });
  Object.defineProperty(ctor, "length", { value: 0, configurable: true });
  return ctor;
}

function makeConstructible(
  name: string,
  length: number,
  build: (args: readonly unknown[]) => unknown,
): CompatConstructor {
  const ctor = function (this: unknown, ...args: unknown[]): unknown {
    if (new.target === undefined) {
      throw new TypeError(`Failed to construct '${name}': Please use the 'new' operator.`);
    }
    return build(args);
  };
  Object.defineProperty(ctor, "name", { value: name, configurable: true });
  Object.defineProperty(ctor, "length", { value: length, configurable: true });
  return ctor;
}

function createPrototypeInstance(proto: object): object {
  const instance: unknown = Object.create(proto);
  if (!isObjectLike(instance)) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  return instance;
}

function instantiate(ctor: CompatConstructor): object {
  const instance: unknown = Reflect.construct(ctor, [INTERNAL_CONSTRUCT]);
  if (!isObjectLike(instance)) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  return instance;
}

function finalizeInterface(
  ctor: CompatConstructor,
  name: string,
  parent?: CompatConstructor,
): void {
  const proto = ctor.prototype;
  Object.defineProperty(ctor, "name", { value: name, configurable: true });
  Object.defineProperty(proto, Symbol.toStringTag, {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  if (parent === undefined) return;
  Object.setPrototypeOf(ctor, parent);
  Object.setPrototypeOf(proto, parent.prototype);
}

function defineConstants(
  ctor: CompatConstructor,
  constants: Readonly<Record<string, number>>,
): void {
  for (const [name, value] of Object.entries(constants)) {
    for (const holder of [ctor, ctor.prototype]) {
      Object.defineProperty(holder, name, {
        value,
        writable: false,
        enumerable: true,
        configurable: false,
      });
    }
  }
}

function isNavEventTarget(value: object): value is NavEventTargetLike {
  return (
    typeof Reflect.get(value, "addEventListener") === "function" &&
    typeof Reflect.get(value, "removeEventListener") === "function" &&
    typeof Reflect.get(value, "dispatchEvent") === "function"
  );
}

function asEventTarget(value: object): NavEventTargetLike {
  if (!isNavEventTarget(value)) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  return value;
}

function createDomException(ctx: InstallContext, message: string, name: string): Error {
  const DOMExceptionCtor = ctx.env.DOMException;
  if (DOMExceptionCtor !== undefined) return new DOMExceptionCtor(message, name);
  const error = new Error(message);
  error.name = name;
  return error;
}

function registerInterface(ctx: InstallContext, name: string, ctor: CompatConstructor): void {
  ctx.interfaces[name] = ctor;
  Object.defineProperty(ctx.env.global, name, {
    value: ctor,
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

function defineNavigatorGetter(members: NavigatorMembers, name: string, read: () => unknown): void {
  const brand = members.brand;
  defineGetter(members.target, name, function (this: unknown): unknown {
    if (brand !== null && !hasBrand(brand, this)) throw new TypeError(ILLEGAL_INVOCATION);
    return read();
  });
}

// --- userActivation -------------------------------------------------------------------------

export function createUserActivationBridge(
  tracker: UserActivationTrackerLike,
): UserActivationBridge {
  const activate = (): boolean => {
    tracker.notifyActivation();
    return true;
  };

  return {
    notifyTrustedInput(eventType: string, key?: string): boolean {
      if (ACTIVATION_TRIGGER_EVENTS.has(eventType)) return activate();
      const keydown = eventType === "keydown";
      if (keydown && key !== "Escape" && (key === undefined || !MODIFIER_KEYS.has(key))) {
        return activate();
      }
      return false;
    },
    consumeTransientActivation(): boolean {
      return tracker.consumeTransientActivation();
    },
    reset(): void {
      tracker.reset();
    },
    get tracker(): UserActivationTrackerLike {
      return tracker;
    },
  };
}

// --- sendBeacon -----------------------------------------------------------------------------

function defaultIsReadableStream(value: unknown): boolean {
  if (!isObjectLike(value)) return false;
  if (Object.prototype.toString.call(value) === "[object ReadableStream]") return true;
  return typeof Reflect.get(value, "getReader") === "function" && "locked" in value;
}

function defaultIsBlob(value: unknown): value is { readonly size: number; readonly type: string } {
  if (!isObjectLike(value)) return false;
  if (Object.prototype.toString.call(value) === "[object Blob]") return true;
  return (
    typeof Reflect.get(value, "size") === "number" &&
    typeof Reflect.get(value, "type") === "string" &&
    typeof Reflect.get(value, "slice") === "function"
  );
}

function defaultIsFormData(value: unknown): value is Iterable<[string, unknown]> {
  if (!isObjectLike(value)) return false;
  if (Object.prototype.toString.call(value) === "[object FormData]") return true;
  return (
    typeof Reflect.get(value, "append") === "function" &&
    typeof Reflect.get(value, "entries") === "function" &&
    typeof Reflect.get(value, Symbol.iterator) === "function"
  );
}

function defaultIsURLSearchParams(value: unknown): value is { toString(): string } {
  if (!isObjectLike(value)) return false;
  if (Object.prototype.toString.call(value) === "[object URLSearchParams]") return true;
  return (
    typeof Reflect.get(value, "append") === "function" &&
    typeof Reflect.get(value, "sort") === "function" &&
    typeof Reflect.get(value, "toString") === "function"
  );
}

function snapshotBuffer(buffer: ArrayBufferLike, offset: number, length: number): Uint8Array {
  try {
    return new Uint8Array(buffer, offset, length).slice();
  } catch {
    throw new TypeError(
      "Failed to execute 'sendBeacon' on 'Navigator': The provided ArrayBuffer is detached.",
    );
  }
}

function multipartByteLength(entries: Iterable<[string, unknown]>, deps: SendBeaconDeps): number {
  const isBlob = deps.isBlob ?? defaultIsBlob;
  let total = 0;
  for (const [name, value] of entries) {
    total += 2 + MULTIPART_BOUNDARY_BYTES + 2;
    total += MULTIPART_NAME_HEADER_BYTES + utf8ByteLength(name) + 2;
    if (isBlob(value)) {
      total += 2;
      if (value.type !== "") total += MULTIPART_TYPE_HEADER_BYTES + utf8ByteLength(value.type) + 2;
      total += byteCount(value.size) + 2;
    } else {
      total += 2 + utf8ByteLength(String(value)) + 2;
    }
  }
  // Closing boundary. The exact boundary is generated by fetch, so this stays an estimate.
  return total + 2 + MULTIPART_BOUNDARY_BYTES + 4;
}

function extractBeaconBody(data: unknown, deps: SendBeaconDeps): BeaconPayload {
  if (data === undefined || data === null) {
    return { body: undefined, bytes: 0, contentType: null, multipart: false };
  }
  if (typeof data === "string") {
    return {
      body: data,
      bytes: utf8ByteLength(data),
      contentType: TEXT_CONTENT_TYPE,
      multipart: false,
    };
  }
  if (data instanceof ArrayBuffer) {
    const copy = snapshotBuffer(data, 0, data.byteLength);
    return { body: copy, bytes: copy.byteLength, contentType: null, multipart: false };
  }
  if (ArrayBuffer.isView(data)) {
    const copy = snapshotBuffer(data.buffer, data.byteOffset, data.byteLength);
    return { body: copy, bytes: copy.byteLength, contentType: null, multipart: false };
  }
  const isBlob = deps.isBlob ?? defaultIsBlob;
  if (isBlob(data)) {
    return {
      body: data,
      bytes: byteCount(data.size),
      contentType: data.type !== "" ? data.type : null,
      multipart: false,
    };
  }
  const isURLSearchParams = deps.isURLSearchParams ?? defaultIsURLSearchParams;
  if (isURLSearchParams(data)) {
    const encoded = data.toString();
    return {
      body: encoded,
      bytes: utf8ByteLength(encoded),
      contentType: FORM_URLENCODED_CONTENT_TYPE,
      multipart: false,
    };
  }
  const isFormData = deps.isFormData ?? defaultIsFormData;
  if (isFormData(data)) {
    return {
      body: data,
      bytes: multipartByteLength(data, deps),
      contentType: MULTIPART_CONTENT_TYPE,
      multipart: true,
    };
  }
  const coerced = String(data);
  return {
    body: coerced,
    bytes: utf8ByteLength(coerced),
    contentType: TEXT_CONTENT_TYPE,
    multipart: false,
  };
}

function mimeEssence(contentType: string | null): string | null {
  if (contentType === null) return null;
  const separator = contentType.indexOf(";");
  const essence = separator === -1 ? contentType : contentType.slice(0, separator);
  return essence.trim().toLowerCase();
}

function beaconMode(contentType: string | null): "cors" | "no-cors" {
  const essence = mimeEssence(contentType);
  if (essence === null) return "no-cors";
  return CORS_SAFELISTED_ESSENCES.has(essence) ? "no-cors" : "cors";
}

function resolveBeaconUrl(url: unknown, getBaseUrl: () => string): URL {
  const target = String(url);
  let parsed: URL;
  try {
    parsed = new URL(target, getBaseUrl());
  } catch {
    throw new TypeError(
      `Failed to execute 'sendBeacon' on 'Navigator': The URL '${target}' is invalid.`,
    );
  }
  if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
    throw new TypeError(
      "Failed to execute 'sendBeacon' on 'Navigator': The URL scheme must be http or https.",
    );
  }
  return parsed;
}

export function createSendBeacon(deps: SendBeaconDeps): {
  sendBeacon(url: unknown, data?: unknown): boolean;
  inflightBytes(): number;
  reset(): void;
} {
  const isReadableStream = deps.isReadableStream ?? defaultIsReadableStream;
  let inflightCount = 0;
  let inflightBytes = 0;

  const release = (bytes: number): void => {
    inflightCount = Math.max(0, inflightCount - 1);
    inflightBytes = Math.max(0, inflightBytes - bytes);
    deps.releaseKeepaliveBytes?.(bytes);
  };

  return {
    sendBeacon(url: unknown, data?: unknown): boolean {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'sendBeacon' on 'Navigator': 1 argument required, but only 0 present.",
        );
      }
      const parsed = resolveBeaconUrl(url, deps.getBaseUrl);
      if (isReadableStream(data)) {
        throw new TypeError(
          "Failed to execute 'sendBeacon' on 'Navigator': sendBeacon() with a Stream is not supported.",
        );
      }
      const payload = extractBeaconBody(data, deps);
      if (inflightCount >= MAX_INFLIGHT_BEACONS) return false;
      if (payload.bytes > MAX_BEACON_KEEPALIVE_BYTES) return false;
      if (deps.reserveKeepaliveBytes !== undefined) {
        if (!deps.reserveKeepaliveBytes(payload.bytes)) return false;
      } else if (inflightBytes + payload.bytes > MAX_BEACON_KEEPALIVE_BYTES) {
        return false;
      }
      const headers =
        payload.contentType === null || payload.multipart
          ? undefined
          : { "Content-Type": payload.contentType };
      const init: SendBeaconFetchInit = {
        method: "POST",
        body: payload.body,
        ...(headers === undefined ? {} : { headers }),
        mode: beaconMode(payload.contentType),
        credentials: "include",
        keepalive: true,
      };
      inflightCount += 1;
      inflightBytes += payload.bytes;
      let result: Promise<unknown>;
      try {
        result = deps.fetch(parsed.href, init);
      } catch {
        release(payload.bytes);
        return false;
      }
      // A rejected beacon must not surface as an unhandled rejection or leak its quota.
      void Promise.resolve(result)
        .then(noop, noop)
        .finally(() => release(payload.bytes));
      return true;
    },
    inflightBytes(): number {
      return inflightBytes;
    },
    reset(): void {
      inflightCount = 0;
      inflightBytes = 0;
    },
  };
}

// --- StorageManager -------------------------------------------------------------------------

interface StorageManagerInterface {
  readonly ctor: CompatConstructor;
  create(): object;
  reset(): void;
}

function buildStorageManager(ctx: InstallContext): StorageManagerInterface {
  const states = new WeakMap<object, true>();
  let persisted = false;

  const rejectOpaque = (method: string): Promise<never> =>
    Promise.reject(
      new TypeError(`Failed to execute '${method}' on 'StorageManager': The origin is opaque.`),
    );

  const StorageManager = makeInterface("StorageManager");
  const proto = StorageManager.prototype;

  defineBrandedMethod(proto, "persisted", states, 0, () => {
    if (ctx.isOpaqueOrigin()) return rejectOpaque("persisted");
    const granted = ctx.env.queryPersistentStoragePermission?.() === "granted";
    return Promise.resolve(persisted || granted);
  });
  if (ctx.realm !== "worker") {
    defineBrandedMethod(proto, "persist", states, 0, () => {
      if (ctx.isOpaqueOrigin()) return rejectOpaque("persist");
      if (ctx.env.queryPersistentStoragePermission?.() === "granted") {
        persisted = true;
        return Promise.resolve(true);
      }
      return Promise.resolve(false);
    });
  }
  defineBrandedMethod(proto, "estimate", states, 0, () => {
    if (ctx.isOpaqueOrigin()) return rejectOpaque("estimate");
    return Promise.resolve({
      usage: byteCount(ctx.env.getStorageUsageBytes?.() ?? 0),
      quota: byteCount(ctx.env.getStorageQuotaBytes?.() ?? DEFAULT_STORAGE_QUOTA_BYTES),
    });
  });
  finalizeInterface(StorageManager, "StorageManager");

  return {
    ctor: StorageManager,
    create(): object {
      const instance = instantiate(StorageManager);
      states.set(instance, true);
      return instance;
    },
    reset(): void {
      persisted = false;
    },
  };
}

// --- NetworkInformation ---------------------------------------------------------------------

function buildNetworkInformation(ctx: InstallContext): {
  readonly ctor: CompatConstructor;
  create(): object;
} {
  const states = new WeakMap<object, HandlerState>();
  const NetworkInformation = makeInterface("NetworkInformation", (newTarget) =>
    Reflect.construct(ctx.env.EventTarget, [], newTarget),
  );
  const proto = NetworkInformation.prototype;

  defineBrandedGetter(proto, "type", states, () => "unknown");
  defineBrandedGetter(proto, "effectiveType", states, () => "4g");
  defineBrandedGetter(proto, "downlinkMax", states, () => Infinity);
  defineBrandedGetter(proto, "downlink", states, () => 10);
  defineBrandedGetter(proto, "rtt", states, () => 50);
  defineBrandedGetter(proto, "saveData", states, () => false);
  defineEventHandler(proto, "onchange", states, "change");
  finalizeInterface(NetworkInformation, "NetworkInformation", ctx.env.EventTarget);

  return {
    ctor: NetworkInformation,
    create(): object {
      const instance = instantiate(NetworkInformation);
      states.set(instance, { target: asEventTarget(instance), handlers: new Map() });
      return instance;
    },
  };
}

// --- Geolocation ----------------------------------------------------------------------------

function buildPositionErrorInterface(): {
  readonly ctor: CompatConstructor;
  create(code: number, message: string): object;
} {
  const states = new WeakMap<object, PositionErrorState>();
  const GeolocationPositionError = makeInterface("GeolocationPositionError");
  const proto = GeolocationPositionError.prototype;

  defineBrandedGetter(proto, "code", states, (state) => state.code);
  defineBrandedGetter(proto, "message", states, (state) => state.message);
  finalizeInterface(GeolocationPositionError, "GeolocationPositionError");
  defineConstants(GeolocationPositionError, GEOLOCATION_POSITION_ERROR_CONSTANTS);

  return {
    ctor: GeolocationPositionError,
    create(code: number, message: string): object {
      const instance = instantiate(GeolocationPositionError);
      states.set(instance, { code, message });
      return instance;
    },
  };
}

function buildGeolocationPositionInterfaces(): {
  readonly position: CompatConstructor;
  readonly coordinates: CompatConstructor;
} {
  const coordinateStates = new WeakMap<object, CoordinatesState>();
  const positionStates = new WeakMap<object, PositionState>();

  const GeolocationCoordinates = makeInterface("GeolocationCoordinates");
  const coordinatesProto = GeolocationCoordinates.prototype;
  defineBrandedGetter(coordinatesProto, "accuracy", coordinateStates, (state) => state.accuracy);
  defineBrandedGetter(coordinatesProto, "latitude", coordinateStates, (state) => state.latitude);
  defineBrandedGetter(coordinatesProto, "longitude", coordinateStates, (state) => state.longitude);
  defineBrandedGetter(coordinatesProto, "altitude", coordinateStates, (state) => state.altitude);
  defineBrandedGetter(
    coordinatesProto,
    "altitudeAccuracy",
    coordinateStates,
    (state) => state.altitudeAccuracy,
  );
  defineBrandedGetter(coordinatesProto, "heading", coordinateStates, (state) => state.heading);
  defineBrandedGetter(coordinatesProto, "speed", coordinateStates, (state) => state.speed);
  finalizeInterface(GeolocationCoordinates, "GeolocationCoordinates");

  const GeolocationPosition = makeInterface("GeolocationPosition");
  const positionProto = GeolocationPosition.prototype;
  defineBrandedGetter(positionProto, "coords", positionStates, (state) => state.coords);
  defineBrandedGetter(positionProto, "timestamp", positionStates, (state) => state.timestamp);
  finalizeInterface(GeolocationPosition, "GeolocationPosition");

  return { position: GeolocationPosition, coordinates: GeolocationCoordinates };
}

function buildGeolocation(ctx: InstallContext): {
  readonly ctor: CompatConstructor;
  readonly errorCtor: CompatConstructor;
  create(): object;
  reset(): void;
} {
  const states = new WeakMap<object, true>();
  const watches = new Set<number>();
  const positionError = buildPositionErrorInterface();
  let nextWatchId = 0;

  const validateCallbacks = (method: string, args: readonly unknown[]): void => {
    if (args.length < 1) {
      throw new TypeError(
        `Failed to execute '${method}' on 'Geolocation': 1 argument required, but only 0 present.`,
      );
    }
    if (!isCompatCallback(args[0])) {
      throw new TypeError(
        `Failed to execute '${method}' on 'Geolocation': The callback provided as parameter 1 is not a function.`,
      );
    }
    const errorCallback = args[1];
    if (errorCallback !== undefined && errorCallback !== null && !isCompatCallback(errorCallback)) {
      throw new TypeError(
        `Failed to execute '${method}' on 'Geolocation': The callback provided as parameter 2 is not a function.`,
      );
    }
  };

  const deniedError = (): object =>
    positionError.create(PERMISSION_DENIED, GEOLOCATION_DENIED_MESSAGE);

  const Geolocation = makeInterface("Geolocation");
  const proto = Geolocation.prototype;

  defineBrandedMethod(proto, "getCurrentPosition", states, 1, (_state, args) => {
    validateCallbacks("getCurrentPosition", args);
    const errorCallback = args[1];
    if (!isCompatCallback(errorCallback)) return undefined;
    const denied = deniedError();
    ctx.queueTask(() => {
      errorCallback(denied);
    });
    return undefined;
  });
  defineBrandedMethod(proto, "watchPosition", states, 1, (_state, args) => {
    validateCallbacks("watchPosition", args);
    nextWatchId += 1;
    const watchId = nextWatchId;
    if (watches.size >= MAX_GEOLOCATION_WATCHES) return watchId;
    watches.add(watchId);
    const errorCallback = args[1];
    if (!isCompatCallback(errorCallback)) return watchId;
    const denied = deniedError();
    ctx.queueTask(() => {
      if (!watches.has(watchId)) return;
      errorCallback(denied);
    });
    return watchId;
  });
  defineBrandedMethod(proto, "clearWatch", states, 1, (_state, args) => {
    watches.delete(Number(args[0]) | 0);
    return undefined;
  });
  finalizeInterface(Geolocation, "Geolocation");

  return {
    ctor: Geolocation,
    errorCtor: positionError.ctor,
    create(): object {
      const instance = instantiate(Geolocation);
      states.set(instance, true);
      return instance;
    },
    reset(): void {
      watches.clear();
    },
  };
}

// --- Credentials ----------------------------------------------------------------------------

function readString(init: object, key: string): string {
  const value = Reflect.get(init, key);
  return typeof value === "string" ? value : "";
}

function readRequiredString(init: object, key: string, owner: string): string {
  const value = Reflect.get(init, key);
  if (value === undefined) {
    throw new TypeError(
      `Failed to construct '${owner}': Failed to read the '${key}' property from 'CredentialInit': Required member is undefined.`,
    );
  }
  return String(value);
}

function buildCredentials(ctx: InstallContext): {
  readonly ctor: CompatConstructor;
  createContainer(): object;
} {
  const credentialStates = new WeakMap<object, CredentialState>();
  const containerStates = new WeakMap<object, true>();

  const Credential = makeInterface("Credential");
  defineBrandedGetter(Credential.prototype, "id", credentialStates, (state) => state.id);
  defineBrandedGetter(Credential.prototype, "type", credentialStates, (state) => state.type);
  Object.defineProperty(Credential, "isConditionalMediationAvailable", {
    value: function isConditionalMediationAvailable(): Promise<boolean> {
      return Promise.resolve(false);
    },
    writable: true,
    configurable: true,
    enumerable: false,
  });
  finalizeInterface(Credential, "Credential");

  const PasswordCredential = makeConstructible("PasswordCredential", 1, (args) => {
    const init = args[0];
    if (!isObjectLike(init)) {
      throw new TypeError(
        "Failed to construct 'PasswordCredential': The provided value is not an object.",
      );
    }
    const instance = createPrototypeInstance(PasswordCredential.prototype);
    credentialStates.set(instance, {
      id: readRequiredString(init, "id", "PasswordCredential"),
      type: "password",
      name: readString(init, "name"),
      iconURL: readString(init, "iconURL"),
      password: readString(init, "password"),
      provider: "",
      protocol: "",
    });
    return instance;
  });
  defineBrandedGetter(
    PasswordCredential.prototype,
    "password",
    credentialStates,
    (s) => s.password,
  );
  defineBrandedGetter(PasswordCredential.prototype, "name", credentialStates, (s) => s.name);
  defineBrandedGetter(PasswordCredential.prototype, "iconURL", credentialStates, (s) => s.iconURL);
  finalizeInterface(PasswordCredential, "PasswordCredential", Credential);

  const FederatedCredential = makeConstructible("FederatedCredential", 1, (args) => {
    const init = args[0];
    if (!isObjectLike(init)) {
      throw new TypeError(
        "Failed to construct 'FederatedCredential': The provided value is not an object.",
      );
    }
    const instance = createPrototypeInstance(FederatedCredential.prototype);
    credentialStates.set(instance, {
      id: readRequiredString(init, "id", "FederatedCredential"),
      type: "federated",
      name: readString(init, "name"),
      iconURL: readString(init, "iconURL"),
      password: "",
      provider: readRequiredString(init, "provider", "FederatedCredential"),
      protocol: readString(init, "protocol"),
    });
    return instance;
  });
  defineBrandedGetter(
    FederatedCredential.prototype,
    "provider",
    credentialStates,
    (s) => s.provider,
  );
  defineBrandedGetter(
    FederatedCredential.prototype,
    "protocol",
    credentialStates,
    (s) => s.protocol,
  );
  defineBrandedGetter(FederatedCredential.prototype, "name", credentialStates, (s) => s.name);
  defineBrandedGetter(FederatedCredential.prototype, "iconURL", credentialStates, (s) => s.iconURL);
  finalizeInterface(FederatedCredential, "FederatedCredential", Credential);

  const CredentialsContainer = makeInterface("CredentialsContainer");
  const proto = CredentialsContainer.prototype;

  defineBrandedMethod(proto, "get", containerStates, 0, (_state, args) => {
    const options = args[0];
    if (isObjectLike(options)) {
      const signal = Reflect.get(options, "signal");
      if (isObjectLike(signal) && Reflect.get(signal, "aborted") === true) {
        return Promise.reject(createDomException(ctx, "The operation was aborted.", "AbortError"));
      }
    }
    return Promise.resolve(null);
  });
  defineBrandedMethod(proto, "store", containerStates, 1, (_state, args) => {
    if (!hasBrand(Credential.prototype, args[0])) {
      return Promise.reject(
        new TypeError(
          "Failed to execute 'store' on 'CredentialsContainer': The provided value is not of type 'Credential'.",
        ),
      );
    }
    return Promise.resolve(undefined);
  });
  defineBrandedMethod(proto, "create", containerStates, 0, (_state, args) => {
    const options = args[0];
    if (isObjectLike(options) && Reflect.get(options, "publicKey") !== undefined) {
      return Promise.reject(
        createDomException(
          ctx,
          "Public key credentials are not supported in this environment.",
          "NotSupportedError",
        ),
      );
    }
    return Promise.resolve(null);
  });
  defineBrandedMethod(proto, "preventSilentAccess", containerStates, 0, () =>
    Promise.resolve(undefined),
  );
  finalizeInterface(CredentialsContainer, "CredentialsContainer");

  registerInterface(ctx, "Credential", Credential);
  registerInterface(ctx, "PasswordCredential", PasswordCredential);
  registerInterface(ctx, "FederatedCredential", FederatedCredential);
  registerInterface(ctx, "CredentialsContainer", CredentialsContainer);

  return {
    ctor: CredentialsContainer,
    createContainer(): object {
      const instance = instantiate(CredentialsContainer);
      containerStates.set(instance, true);
      return instance;
    },
  };
}

// --- ServiceWorkerContainer -----------------------------------------------------------------

function buildServiceWorkerContainer(ctx: InstallContext): {
  readonly ctor: CompatConstructor;
  create(): object;
} {
  const states = new WeakMap<object, ServiceWorkerState>();
  const emptyRegistrations: readonly unknown[] = Object.freeze([]);
  const ServiceWorkerContainer = makeInterface("ServiceWorkerContainer", (newTarget) =>
    Reflect.construct(ctx.env.EventTarget, [], newTarget),
  );
  const proto = ServiceWorkerContainer.prototype;

  defineBrandedGetter(proto, "controller", states, () => null);
  defineBrandedGetter(proto, "ready", states, (state) => {
    state.ready ??= new Promise<never>(() => {});
    return state.ready;
  });
  defineBrandedMethod(proto, "getRegistration", states, 0, () => Promise.resolve(undefined));
  defineBrandedMethod(proto, "getRegistrations", states, 0, () =>
    Promise.resolve(emptyRegistrations),
  );
  defineBrandedMethod(proto, "register", states, 1, (_state, args) => {
    if (args.length < 1) {
      throw new TypeError(
        "Failed to execute 'register' on 'ServiceWorkerContainer': 1 argument required, but only 0 present.",
      );
    }
    const scriptUrl = String(args[0]);
    try {
      new URL(scriptUrl, ctx.env.getBaseUrl());
    } catch {
      return Promise.reject(
        new TypeError(
          `Failed to execute 'register' on 'ServiceWorkerContainer': The URL '${scriptUrl}' is invalid.`,
        ),
      );
    }
    return Promise.reject(
      createDomException(ctx, SERVICE_WORKER_UNSUPPORTED_MESSAGE, "SecurityError"),
    );
  });
  defineBrandedMethod(proto, "startMessages", states, 0, () => undefined);
  defineEventHandler(proto, "oncontrollerchange", states, "controllerchange");
  defineEventHandler(proto, "onmessage", states, "message");
  defineEventHandler(proto, "onmessageerror", states, "messageerror");
  finalizeInterface(ServiceWorkerContainer, "ServiceWorkerContainer", ctx.env.EventTarget);

  return {
    ctor: ServiceWorkerContainer,
    create(): object {
      const instance = instantiate(ServiceWorkerContainer);
      states.set(instance, { target: asEventTarget(instance), handlers: new Map(), ready: null });
      return instance;
    },
  };
}

// --- install --------------------------------------------------------------------------------

function readSecureContext(value: boolean | (() => boolean)): boolean {
  return typeof value === "function" ? value() : value;
}

function installNavigatorStorage(ctx: InstallContext, members: NavigatorMembers): void {
  const storage = buildStorageManager(ctx);
  registerInterface(ctx, "StorageManager", storage.ctor);
  const instance = storage.create();
  defineNavigatorGetter(members, "storage", () => instance);
  ctx.resetters.push(storage.reset);
}

function installNavigatorGeolocation(ctx: InstallContext, members: NavigatorMembers): void {
  const geolocation = buildGeolocation(ctx);
  registerInterface(ctx, "Geolocation", geolocation.ctor);
  registerInterface(ctx, "GeolocationPositionError", geolocation.errorCtor);
  if (ctx.secure) {
    const position = buildGeolocationPositionInterfaces();
    registerInterface(ctx, "GeolocationPosition", position.position);
    registerInterface(ctx, "GeolocationCoordinates", position.coordinates);
  }
  const instance = geolocation.create();
  defineNavigatorGetter(members, "geolocation", () => instance);
  ctx.resetters.push(geolocation.reset);
}

function installNavigatorCredentials(ctx: InstallContext, members: NavigatorMembers): void {
  const credentials = buildCredentials(ctx);
  const instance = credentials.createContainer();
  defineNavigatorGetter(members, "credentials", () => instance);
}

function installNavigatorServiceWorker(ctx: InstallContext, members: NavigatorMembers): void {
  const container = buildServiceWorkerContainer(ctx);
  registerInterface(ctx, "ServiceWorkerContainer", container.ctor);
  const instance = container.create();
  defineNavigatorGetter(members, "serviceWorker", () => instance);
}

export function installNavigatorCompat(env: NavigatorCompatEnv): NavigatorCompatHandle {
  const realm = env.realm ?? "window";
  const secure = readSecureContext(env.isSecureContext);
  const interfaces: Record<string, Function> = {};
  const resetters: CompatTask[] = [];
  const ctx: InstallContext = {
    env,
    realm,
    secure,
    isOpaqueOrigin: () => {
      const origin = env.getOrigin();
      return origin === "" || origin === "null" || origin.startsWith("opaque:");
    },
    queueTask:
      env.queueTask ??
      ((task: CompatTask): void => {
        queueMicrotask(task);
      }),
    interfaces,
    resetters,
  };
  const proto = env.navigatorProto;
  const members: NavigatorMembers = {
    target: proto ?? env.navigator,
    brand: proto ?? null,
  };

  if (realm !== "worker") {
    defineNavigatorGetter(members, "webdriver", () => Boolean(env.getWebdriver?.() ?? true));
  }
  if (secure) {
    defineNavigatorGetter(
      members,
      "deviceMemory",
      () => env.getDeviceMemory?.() ?? DEFAULT_DEVICE_MEMORY_GB,
    );
  }

  const network = buildNetworkInformation(ctx);
  registerInterface(ctx, "NetworkInformation", network.ctor);
  const connection = network.create();
  defineNavigatorGetter(members, "connection", () => connection);

  if (realm !== "worker") installNavigatorGeolocation(ctx, members);
  if (secure) installNavigatorStorage(ctx, members);
  if (secure && realm !== "worker") installNavigatorCredentials(ctx, members);
  if (secure) installNavigatorServiceWorker(ctx, members);

  let beacon: ReturnType<typeof createSendBeacon> | null = null;
  if (env.fetch !== undefined) {
    beacon = createSendBeacon({ getBaseUrl: env.getBaseUrl, fetch: env.fetch });
    ctx.resetters.push(() => {
      beacon?.reset();
    });
  }

  const tracker = env.activationTracker;
  return {
    sendBeacon: beacon === null ? null : beacon.sendBeacon.bind(beacon),
    userActivationBridge: tracker === undefined ? null : createUserActivationBridge(tracker),
    interfaces,
    inflightBeaconBytes: () => beacon?.inflightBytes() ?? 0,
    reset(): void {
      for (const reset of resetters) reset();
    },
  };
}
