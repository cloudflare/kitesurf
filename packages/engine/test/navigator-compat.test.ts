// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `@kitesurf/page-script` has no vitest config of its own, so its unit tests live here and
// import the module directly. navigator-compat.ts is self-contained, so it loads as-is.

import { beforeAll, describe, expect, it, vi } from "vitest";

import { createUserActivationTracker } from "../../page-script/src/browser-env-idl.ts";
import {
  createSendBeacon,
  createUserActivationBridge,
  installNavigatorCompat,
  type NavigatorCompatEnv,
  type NavigatorCompatHandle,
  type SendBeaconFetchInit,
} from "../../page-script/src/navigator-compat.ts";

const BASE_URL = "https://example.test/page.html";
const ORIGIN = "https://example.test";
const DEFAULT_QUOTA_BYTES = 512 * 1024 * 1024;

type PermissionState = "granted" | "denied" | "prompt";
type SendBeaconFetch = (url: string, init: SendBeaconFetchInit) => Promise<unknown>;

interface StorageManagerView {
  persisted(): Promise<boolean>;
  persist?(): Promise<boolean>;
  estimate(): Promise<{ readonly usage: number; readonly quota: number }>;
}

interface NetworkInformationView extends EventTarget {
  readonly type: string;
  readonly effectiveType: string;
  readonly downlinkMax: number;
  readonly downlink: number;
  readonly rtt: number;
  readonly saveData: boolean;
  onchange: ((event: unknown) => void) | null;
}

interface PositionErrorView {
  readonly code: number;
  readonly message: string;
}

interface GeolocationView {
  getCurrentPosition(success: unknown, error?: unknown): void;
  watchPosition(success: unknown, error?: unknown): number;
  clearWatch(watchId: number): void;
}

interface CredentialView {
  readonly id: string;
  readonly type: string;
  readonly password: string;
}

interface CredentialsContainerView {
  get(options?: { readonly signal?: { readonly aborted: boolean } }): Promise<unknown>;
  store(credential: unknown): Promise<unknown>;
  create(options?: { readonly publicKey?: unknown }): Promise<unknown>;
  preventSilentAccess(): Promise<unknown>;
}

interface ServiceWorkerContainerView extends EventTarget {
  readonly controller: unknown;
  readonly ready: Promise<unknown>;
  register(scriptUrl: string): Promise<unknown>;
  getRegistration(clientUrl?: string): Promise<unknown>;
  getRegistrations(): Promise<readonly unknown[]>;
  startMessages(): void;
}

interface NavigatorView {
  readonly storage?: StorageManagerView;
  readonly webdriver?: boolean;
  readonly deviceMemory?: number;
  readonly connection?: NetworkInformationView;
  readonly geolocation?: GeolocationView;
  readonly credentials?: CredentialsContainerView;
  readonly serviceWorker?: ServiceWorkerContainerView;
}

interface HarnessState {
  permission: PermissionState;
}

interface Harness {
  readonly handle: NavigatorCompatHandle;
  readonly navigator: NavigatorView;
  readonly navigatorProto: Record<PropertyKey, unknown>;
  readonly global: Record<PropertyKey, unknown>;
  readonly state: HarnessState;
  readonly tasks: (() => void)[];
  flush(): void;
}

interface HarnessOptions {
  readonly secure?: boolean;
  readonly realm?: "window" | "worker";
  readonly origin?: string;
  readonly webdriver?: boolean;
  readonly deviceMemory?: number;
  readonly usageBytes?: number;
  readonly quotaBytes?: number;
  readonly withFetch?: boolean;
  readonly fetch?: SendBeaconFetch;
}

function isObjectLike(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

// The page realm installs dom-shim's EventTarget before page JS runs, so that is the class
// installNavigatorCompat receives. Workerd's own EventTarget also invokes `on<type>` properties
// itself, which would double-deliver the handlers this module registers.
let RealmEventTarget: NavigatorCompatEnv["EventTarget"];
let RealmEvent: new (type: string) => Event;

beforeAll(async () => {
  const shimNodes = await vi.importActual<{
    KsEventTarget: NavigatorCompatEnv["EventTarget"];
  }>("../../dom-shim/src/node-base.ts");
  const shimEvents = await vi.importActual<{ KsEvent: new (type: string) => Event }>(
    "../../dom-shim/src/events/event.ts",
  );
  RealmEventTarget = shimNodes.KsEventTarget;
  RealmEvent = shimEvents.KsEvent;
});

// Factories hand back `object`; each test narrows to the shape it exercises.
function view<T extends object>(value: object): T {
  return value as T;
}

function createHarness(options: HarnessOptions = {}): Harness {
  const navigatorProto: Record<PropertyKey, unknown> = {};
  const navigator: Record<PropertyKey, unknown> = Object.create(navigatorProto);
  const global: Record<PropertyKey, unknown> = {};
  const tasks: (() => void)[] = [];
  const state: HarnessState = { permission: "prompt" };
  const tracker = createUserActivationTracker();
  const env: NavigatorCompatEnv = {
    global,
    navigator,
    navigatorProto,
    realm: options.realm ?? "window",
    EventTarget: RealmEventTarget,
    DOMException,
    isSecureContext: options.secure ?? true,
    getOrigin: () => options.origin ?? ORIGIN,
    getBaseUrl: () => BASE_URL,
    ...(options.withFetch === false
      ? {}
      : { fetch: options.fetch ?? (() => Promise.resolve(undefined)) }),
    queueTask: (task) => {
      tasks.push(task);
    },
    getWebdriver: () => options.webdriver ?? true,
    ...(options.deviceMemory === undefined
      ? {}
      : { getDeviceMemory: () => options.deviceMemory ?? 0 }),
    getStorageUsageBytes: () => options.usageBytes ?? 0,
    ...(options.quotaBytes === undefined
      ? {}
      : { getStorageQuotaBytes: () => options.quotaBytes ?? 0 }),
    queryPersistentStoragePermission: () => state.permission,
    activationTracker: tracker,
  };
  const handle = installNavigatorCompat(env);
  return {
    handle,
    navigator: view<NavigatorView>(navigator),
    navigatorProto,
    global,
    state,
    tasks,
    flush(): void {
      while (tasks.length > 0) tasks.shift()?.();
    },
  };
}

function descriptorOf(holder: object, key: string | symbol): PropertyDescriptor {
  const found = Object.getOwnPropertyDescriptor(holder, key);
  if (found === undefined) throw new Error(`missing own property ${String(key)}`);
  return found;
}

function getterOf(holder: object, key: string): Function {
  const get = descriptorOf(holder, key).get;
  if (get === undefined) throw new Error(`${key} has no getter`);
  return get;
}

function methodOf(holder: object, key: string): Function {
  const value = descriptorOf(holder, key).value;
  if (typeof value !== "function") throw new Error(`${key} is not a method`);
  return value;
}

function prototypeOf(ctor: Function): object {
  const proto: unknown = Reflect.get(ctor, "prototype");
  if (!isObjectLike(proto)) throw new Error("interface has no prototype");
  return proto;
}

function interfaceCtor(harness: Harness, name: string): Function {
  const ctor = harness.global[name];
  if (typeof ctor !== "function") throw new Error(`${name} is not exposed`);
  return ctor;
}

function callableOf(holder: object, key: string): Function {
  const value: unknown = Reflect.get(holder, key);
  if (typeof value !== "function") throw new Error(`${key} is not callable`);
  return value;
}

function propertyOf(holder: object, key: string): unknown {
  return Reflect.get(holder, key);
}

function constructWith(ctor: Function, args: readonly unknown[]): object {
  const instance: unknown = Reflect.construct(ctor, args);
  if (!isObjectLike(instance)) throw new Error("constructor returned no object");
  return instance;
}

function errorName(run: () => void): string {
  try {
    run();
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
}

async function rejectionOf(promise: Promise<unknown>): Promise<Error> {
  try {
    await promise;
  } catch (error) {
    if (error instanceof Error) return error;
    throw new Error(`rejected with a non-Error: ${String(error)}`);
  }
  throw new Error("expected the promise to reject");
}

async function rejectionName(promise: Promise<unknown>): Promise<string> {
  return (await rejectionOf(promise)).name;
}

function bytesOf(body: unknown): readonly number[] {
  if (!(body instanceof Uint8Array)) throw new Error("body is not a Uint8Array");
  return Array.from(body);
}

function flushTimers(): Promise<void> {
  return new Promise<void>((resolve) => {
    setTimeout(resolve, 0);
  });
}

function pendingFetch(): { fetch: SendBeaconFetch; resolve(): void } {
  let release: () => void = () => {};
  const promise = new Promise<unknown>((resolve) => {
    release = () => {
      resolve(undefined);
    };
  });
  return { fetch: () => promise, resolve: release };
}

function recordingFetch(): {
  calls: { url: string; init: SendBeaconFetchInit }[];
  fetch: SendBeaconFetch;
} {
  const calls: { url: string; init: SendBeaconFetchInit }[] = [];
  return {
    calls,
    fetch: (url, init) => {
      calls.push({ url, init });
      return Promise.resolve(undefined);
    },
  };
}

function persistOf(storage: StorageManagerView): () => Promise<boolean> {
  const persist = storage.persist;
  if (persist === undefined) throw new Error("persist is missing");
  return () => persist.call(storage);
}

function lastCall(calls: readonly { url: string; init: SendBeaconFetchInit }[]): {
  url: string;
  init: SendBeaconFetchInit;
} {
  const call = calls.at(-1);
  if (call === undefined) throw new Error("fetch was not called");
  return call;
}

describe("StorageManager", () => {
  it("exposes a same-object branded interface with an illegal constructor", () => {
    const harness = createHarness({ usageBytes: 2048, quotaBytes: 4096 });
    const StorageManager = interfaceCtor(harness, "StorageManager");
    const storage = harness.navigator.storage;

    expect(storage).toBeDefined();
    expect(storage).toBe(harness.navigator.storage);
    expect(storage instanceof StorageManager).toBe(true);
    expect(Object.prototype.toString.call(storage)).toBe("[object StorageManager]");
    expect(errorName(() => Reflect.construct(StorageManager, []))).toBe("TypeError");
    expect(errorName(() => getterOf(harness.navigatorProto, "storage").call({}))).toBe("TypeError");
  });

  it("brands its methods and reports usage and quota", async () => {
    const harness = createHarness({ usageBytes: 2048, quotaBytes: 4096 });
    const storage = harness.navigator.storage;
    if (storage === undefined) throw new Error("storage is missing");

    expect(await storage.estimate()).toEqual({ usage: 2048, quota: 4096 });
    const estimate = methodOf(prototypeOf(interfaceCtor(harness, "StorageManager")), "estimate");
    expect(errorName(() => estimate.call({}))).toBe("TypeError");
  });

  it("clamps negative and non-finite byte counts and defaults the quota", async () => {
    const harness = createHarness({ usageBytes: -5 });
    const storage = harness.navigator.storage;
    if (storage === undefined) throw new Error("storage is missing");

    expect(await storage.estimate()).toEqual({ usage: 0, quota: DEFAULT_QUOTA_BYTES });
  });

  it("reflects the persistent-storage permission in persisted() and persist()", async () => {
    const denied = createHarness();
    denied.state.permission = "denied";
    const deniedStorage = denied.navigator.storage;
    if (deniedStorage === undefined) throw new Error("storage is missing");
    expect(await deniedStorage.persisted()).toBe(false);
    expect(await persistOf(deniedStorage)()).toBe(false);

    const granted = createHarness();
    granted.state.permission = "granted";
    const grantedStorage = granted.navigator.storage;
    if (grantedStorage === undefined) throw new Error("storage is missing");
    expect(await grantedStorage.persisted()).toBe(true);
    expect(await persistOf(grantedStorage)()).toBe(true);
    granted.state.permission = "denied";
    expect(await grantedStorage.persisted()).toBe(true);
  });

  it("rejects every method with a TypeError on an opaque origin", async () => {
    for (const origin of ["", "null"]) {
      const harness = createHarness({ origin });
      const storage = harness.navigator.storage;
      if (storage === undefined) throw new Error("storage is missing");
      expect(await rejectionOf(storage.estimate())).toBeInstanceOf(TypeError);
      expect(await rejectionOf(storage.persisted())).toBeInstanceOf(TypeError);
      expect(await rejectionOf(persistOf(storage)())).toBeInstanceOf(TypeError);
    }
  });

  it("omits persist() in the worker realm", () => {
    const harness = createHarness({ realm: "worker" });
    const proto = prototypeOf(interfaceCtor(harness, "StorageManager"));

    expect(Object.getOwnPropertyDescriptor(proto, "persist")).toBeUndefined();
    expect(typeof methodOf(proto, "estimate")).toBe("function");
    expect(typeof methodOf(proto, "persisted")).toBe("function");
  });

  it("is absent outside a secure context", () => {
    const harness = createHarness({ secure: false });

    expect(harness.navigator.storage).toBeUndefined();
    expect(harness.global["StorageManager"]).toBeUndefined();
  });
});

describe("navigator.sendBeacon", () => {
  function beaconWith(fetch: SendBeaconFetch): ReturnType<typeof createSendBeacon> {
    return createSendBeacon({ getBaseUrl: () => BASE_URL, fetch });
  }

  it("posts with keepalive and included credentials", () => {
    const recorder = recordingFetch();
    const beacon = beaconWith(recorder.fetch);

    expect(beacon.sendBeacon("/beacon", "hi!")).toBe(true);
    const call = lastCall(recorder.calls);
    expect(call.url).toBe("https://example.test/beacon");
    expect(call.init.method).toBe("POST");
    expect(call.init.keepalive).toBe(true);
    expect(call.init.credentials).toBe("include");
    expect(call.init.mode).toBe("no-cors");
  });

  it("maps null, undefined, string, buffer, blob, params and form payloads", () => {
    const recorder = recordingFetch();
    const beacon = beaconWith(recorder.fetch);

    expect(beacon.sendBeacon("/null", null)).toBe(true);
    expect(lastCall(recorder.calls).init.body).toBeUndefined();
    expect(lastCall(recorder.calls).init.headers).toBeUndefined();

    expect(beacon.sendBeacon("/missing")).toBe(true);
    expect(lastCall(recorder.calls).init.body).toBeUndefined();
    expect(lastCall(recorder.calls).init.headers).toBeUndefined();

    expect(beacon.sendBeacon("/text", "hi!")).toBe(true);
    expect(lastCall(recorder.calls).init.body).toBe("hi!");
    expect(lastCall(recorder.calls).init.headers).toEqual({
      "Content-Type": "text/plain;charset=UTF-8",
    });

    const buffer = new TextEncoder().encode("hi").buffer;
    expect(beacon.sendBeacon("/buffer", buffer)).toBe(true);
    expect(bytesOf(lastCall(recorder.calls).init.body)).toEqual([104, 105]);
    expect(lastCall(recorder.calls).init.headers).toBeUndefined();

    const backing = new ArrayBuffer(4);
    new Uint8Array(backing).set([9, 8, 7, 6]);
    expect(beacon.sendBeacon("/view", new Uint16Array(backing, 2, 1))).toBe(true);
    expect(bytesOf(lastCall(recorder.calls).init.body)).toEqual([7, 6]);
    expect(lastCall(recorder.calls).init.headers).toBeUndefined();

    expect(beacon.sendBeacon("/blob-text", new Blob(["hi"], { type: "text/plain" }))).toBe(true);
    expect(lastCall(recorder.calls).init.mode).toBe("no-cors");
    expect(lastCall(recorder.calls).init.headers).toEqual({ "Content-Type": "text/plain" });

    const binary = new Blob(["hi"], { type: "application/octet-stream" });
    expect(beacon.sendBeacon("/blob-binary", binary)).toBe(true);
    expect(lastCall(recorder.calls).init.mode).toBe("cors");

    expect(beacon.sendBeacon("/blob-untyped", new Blob(["hi"]))).toBe(true);
    expect(lastCall(recorder.calls).init.mode).toBe("no-cors");
    expect(lastCall(recorder.calls).init.headers).toBeUndefined();

    const params = new URLSearchParams("key1=value1&key2=value2");
    expect(beacon.sendBeacon("/params", params)).toBe(true);
    expect(lastCall(recorder.calls).init.body).toBe("key1=value1&key2=value2");
    expect(lastCall(recorder.calls).init.headers).toEqual({
      "Content-Type": "application/x-www-form-urlencoded;charset=UTF-8",
    });
    expect(lastCall(recorder.calls).init.mode).toBe("no-cors");

    const form = new FormData();
    form.append("payload", new Blob(["hi"]));
    expect(beacon.sendBeacon("/form", form)).toBe(true);
    expect(lastCall(recorder.calls).init.body).toBe(form);
    expect(lastCall(recorder.calls).init.headers).toBeUndefined();
    expect(lastCall(recorder.calls).init.mode).toBe("no-cors");
  });

  it("enforces the 64 KiB keepalive quota per payload and across inflight beacons", async () => {
    const pending = pendingFetch();
    const beacon = beaconWith(pending.fetch);
    const maxPayload = "a".repeat(65536);

    expect(beacon.sendBeacon("/max", maxPayload)).toBe(true);
    expect(beacon.inflightBytes()).toBe(65536);
    expect(beacon.sendBeacon("/over", "a".repeat(65537))).toBe(false);
    expect(beacon.sendBeacon("/empty", "")).toBe(true);
    expect(beacon.sendBeacon("/one", "x")).toBe(false);

    pending.resolve();
    await flushTimers();
    expect(beacon.inflightBytes()).toBe(0);
    expect(beacon.sendBeacon("/again", maxPayload)).toBe(true);
  });

  it("caps zero-byte inflight beacons", () => {
    const pending = pendingFetch();
    const beacon = beaconWith(pending.fetch);

    for (let index = 0; index < 128; index++) {
      expect(beacon.sendBeacon("/empty", "")).toBe(true);
    }
    expect(beacon.sendBeacon("/empty", "")).toBe(false);
  });

  it("releases the quota of a rejected fetch without an unhandled rejection", async () => {
    const beacon = beaconWith(() => Promise.reject(new Error("network down")));

    expect(beacon.sendBeacon("/beacon", "x")).toBe(true);
    await flushTimers();
    expect(beacon.inflightBytes()).toBe(0);
  });

  it("resets inflight counters", () => {
    const pending = pendingFetch();
    const beacon = beaconWith(pending.fetch);

    expect(beacon.sendBeacon("/max", "a".repeat(65536))).toBe(true);
    expect(beacon.inflightBytes()).toBe(65536);
    beacon.reset();
    expect(beacon.inflightBytes()).toBe(0);
    expect(beacon.sendBeacon("/max", "a".repeat(65536))).toBe(true);
  });

  it("rejects streams, invalid URLs, non-http schemes and detached buffers", () => {
    const beacon = beaconWith(() => Promise.resolve(undefined));

    expect(errorName(() => beacon.sendBeacon("/stream", new ReadableStream()))).toBe("TypeError");
    expect(errorName(() => beacon.sendBeacon("https://"))).toBe("TypeError");
    expect(errorName(() => beacon.sendBeacon("ftp://example.test/beacon"))).toBe("TypeError");
    expect(errorName(() => beacon.sendBeacon("javascript:void 0"))).toBe("TypeError");
    expect(errorName(() => Reflect.apply(beacon.sendBeacon, undefined, []))).toBe("TypeError");

    const detached = new ArrayBuffer(4);
    structuredClone(detached, { transfer: [detached] });
    expect(errorName(() => beacon.sendBeacon("/detached", detached))).toBe("TypeError");
  });

  it("is null when the environment provides no fetch", () => {
    const harness = createHarness({ withFetch: false });

    expect(harness.handle.sendBeacon).toBeNull();
    expect(harness.handle.inflightBeaconBytes()).toBe(0);
  });

  it("wires the installed sendBeacon and its inflight accounting", () => {
    const recorder = recordingFetch();
    const harness = createHarness({ fetch: recorder.fetch });

    expect(harness.handle.sendBeacon).not.toBeNull();
    expect(harness.handle.sendBeacon?.("/beacon", "hi!")).toBe(true);
    expect(recorder.calls).toHaveLength(1);
    expect(harness.handle.inflightBeaconBytes()).toBe(3);
  });
});

describe("userActivation bridge", () => {
  it("activates on trusted activation-triggering input events", () => {
    for (const eventType of ["mousedown", "mouseup", "pointerdown", "pointerup", "touchend"]) {
      const tracker = createUserActivationTracker();
      const bridge = createUserActivationBridge(tracker);

      expect(bridge.notifyTrustedInput(eventType)).toBe(true);
      expect(tracker.hasBeenActive).toBe(true);
      expect(tracker.isActive).toBe(true);
      expect(bridge.tracker).toBe(tracker);
    }
  });

  it("activates on non-modifier keydown only", () => {
    const tracker = createUserActivationTracker();
    const bridge = createUserActivationBridge(tracker);

    expect(bridge.notifyTrustedInput("keydown", "Enter")).toBe(true);
    expect(tracker.isActive).toBe(true);
  });

  it("never activates on Escape, modifiers, keyup, or non-activating events", () => {
    const tracker = createUserActivationTracker();
    const bridge = createUserActivationBridge(tracker);

    expect(bridge.notifyTrustedInput("keydown", "Escape")).toBe(false);
    expect(bridge.notifyTrustedInput("keydown", "Shift")).toBe(false);
    expect(bridge.notifyTrustedInput("keydown", "Control")).toBe(false);
    expect(bridge.notifyTrustedInput("keyup", "Enter")).toBe(false);
    expect(bridge.notifyTrustedInput("mousemove")).toBe(false);
    expect(bridge.notifyTrustedInput("scroll")).toBe(false);
    expect(bridge.notifyTrustedInput("click")).toBe(false);
    expect(tracker.hasBeenActive).toBe(false);
    expect(tracker.isActive).toBe(false);
  });

  it("consumes transient activation and resets sticky activation", () => {
    const tracker = createUserActivationTracker();
    const bridge = createUserActivationBridge(tracker);

    bridge.notifyTrustedInput("pointerdown");
    expect(bridge.consumeTransientActivation()).toBe(true);
    expect(tracker.isActive).toBe(false);
    expect(tracker.hasBeenActive).toBe(true);

    bridge.reset();
    expect(tracker.isActive).toBe(false);
    expect(tracker.hasBeenActive).toBe(false);
  });

  it("is null when the environment provides no activation tracker", () => {
    const handle = installNavigatorCompat({
      global: {},
      navigator: {},
      EventTarget: RealmEventTarget,
      isSecureContext: false,
      getOrigin: () => ORIGIN,
      getBaseUrl: () => BASE_URL,
    });

    expect(handle.userActivationBridge).toBeNull();
  });
});

describe("remaining navigator surfaces", () => {
  it("exposes webdriver and deviceMemory as prototype getters", () => {
    const harness = createHarness({ webdriver: false });

    expect(harness.navigator.webdriver).toBe(false);
    expect(harness.navigator.deviceMemory).toBe(8);
    const webdriver = getterOf(harness.navigatorProto, "webdriver");
    expect(webdriver.call(harness.navigator)).toBe(false);
    expect(errorName(() => webdriver.call({}))).toBe("TypeError");
    expect(createHarness().navigator.webdriver).toBe(true);
    expect(createHarness({ deviceMemory: 4 }).navigator.deviceMemory).toBe(4);
  });

  it("omits webdriver in the worker realm and deviceMemory outside a secure context", () => {
    const worker = createHarness({ realm: "worker" });
    const insecure = createHarness({ secure: false });

    expect(worker.navigator.webdriver).toBeUndefined();
    expect(worker.navigator.deviceMemory).toBe(8);
    expect(insecure.navigator.deviceMemory).toBeUndefined();
  });

  it("exposes a same-object NetworkInformation that is an EventTarget", () => {
    const harness = createHarness();
    const NetworkInformation = interfaceCtor(harness, "NetworkInformation");
    const connection = harness.navigator.connection;

    expect(connection).toBeDefined();
    if (connection === undefined) throw new Error("connection is missing");
    expect(connection).toBe(harness.navigator.connection);
    expect(connection instanceof NetworkInformation).toBe(true);
    expect(connection instanceof RealmEventTarget).toBe(true);
    expect(Object.prototype.toString.call(connection)).toBe("[object NetworkInformation]");
    expect(errorName(() => Reflect.construct(NetworkInformation, []))).toBe("TypeError");

    expect(connection.type).toBe("unknown");
    expect(connection.effectiveType).toBe("4g");
    expect(connection.downlink).toBe(10);
    expect(connection.downlinkMax).toBe(Infinity);
    expect(connection.rtt).toBe(50);
    expect(connection.saveData).toBe(false);
  });

  it("routes onchange through EventTarget registration", () => {
    const harness = createHarness();
    const connection = harness.navigator.connection;
    if (connection === undefined) throw new Error("connection is missing");

    const seen: string[] = [];
    const handler = (): void => {
      seen.push("change");
    };
    connection.onchange = handler;
    expect(connection.onchange).toBe(handler);
    connection.dispatchEvent(new RealmEvent("change"));
    expect(seen).toEqual(["change"]);

    connection.onchange = null;
    expect(connection.onchange).toBeNull();
    connection.dispatchEvent(new RealmEvent("change"));
    expect(seen).toEqual(["change"]);
  });

  it("delivers a GeolocationPositionError asynchronously", () => {
    const harness = createHarness();
    const geolocation = harness.navigator.geolocation;
    if (geolocation === undefined) throw new Error("geolocation is missing");

    const errors: unknown[] = [];
    geolocation.getCurrentPosition(
      () => {},
      (error: unknown) => {
        errors.push(error);
      },
    );
    expect(errors).toHaveLength(0);

    harness.flush();
    expect(errors).toHaveLength(1);
    const error = errors[0];
    if (!isObjectLike(error)) throw new Error("no position error delivered");
    const positionError = view<PositionErrorView>(error);
    expect(positionError.code).toBe(1);
    expect(positionError.message).toBe("User denied Geolocation");
    expect(error instanceof interfaceCtor(harness, "GeolocationPositionError")).toBe(true);
    const PositionErrorCtor = interfaceCtor(harness, "GeolocationPositionError");
    expect(propertyOf(PositionErrorCtor, "PERMISSION_DENIED")).toBe(1);
    expect(propertyOf(PositionErrorCtor, "POSITION_UNAVAILABLE")).toBe(2);
    expect(propertyOf(PositionErrorCtor, "TIMEOUT")).toBe(3);
    expect(propertyOf(prototypeOf(PositionErrorCtor), "PERMISSION_DENIED")).toBe(1);
  });

  it("validates geolocation callbacks and suppresses cleared watches", () => {
    const harness = createHarness();
    const geolocation = harness.navigator.geolocation;
    if (geolocation === undefined) throw new Error("geolocation is missing");

    expect(errorName(() => geolocation.getCurrentPosition("nope"))).toBe("TypeError");
    expect(errorName(() => geolocation.getCurrentPosition(() => {}, "nope"))).toBe("TypeError");
    expect(errorName(() => geolocation.watchPosition("nope"))).toBe("TypeError");

    const errors: unknown[] = [];
    const watchId = geolocation.watchPosition(
      () => {},
      (error: unknown) => {
        errors.push(error);
      },
    );
    expect(watchId).toBeGreaterThan(0);
    geolocation.clearWatch(watchId);
    harness.flush();
    expect(errors).toHaveLength(0);
  });

  it("exposes CredentialsContainer and the credential hierarchy", async () => {
    const harness = createHarness();
    const credentials = harness.navigator.credentials;
    if (credentials === undefined) throw new Error("credentials is missing");
    const CredentialsContainer = interfaceCtor(harness, "CredentialsContainer");
    const Credential = interfaceCtor(harness, "Credential");
    const PasswordCredential = interfaceCtor(harness, "PasswordCredential");

    expect(credentials).toBe(harness.navigator.credentials);
    expect(credentials instanceof CredentialsContainer).toBe(true);
    expect(Object.prototype.toString.call(credentials)).toBe("[object CredentialsContainer]");
    expect(errorName(() => Reflect.construct(CredentialsContainer, []))).toBe("TypeError");
    expect(errorName(() => Reflect.construct(Credential, []))).toBe("TypeError");
    expect(await callableOf(Credential, "isConditionalMediationAvailable").call(undefined)).toBe(
      false,
    );

    expect(await credentials.get()).toBeNull();
    expect(await credentials.create()).toBeNull();
    expect(await credentials.preventSilentAccess()).toBeUndefined();
    expect(await rejectionName(credentials.get({ signal: { aborted: true } }))).toBe("AbortError");
    expect(await rejectionName(credentials.create({ publicKey: {} }))).toBe("NotSupportedError");
    expect(await rejectionOf(credentials.store({}))).toBeInstanceOf(TypeError);

    const credential = view<CredentialView>(
      constructWith(PasswordCredential, [{ id: "user", password: "secret" }]),
    );
    expect(credential.id).toBe("user");
    expect(credential.type).toBe("password");
    expect(credential.password).toBe("secret");
    expect(await credentials.store(credential)).toBeUndefined();
  });

  it("exposes a ServiceWorkerContainer that rejects registration", async () => {
    const harness = createHarness();
    const serviceWorker = harness.navigator.serviceWorker;
    if (serviceWorker === undefined) throw new Error("serviceWorker is missing");
    const ServiceWorkerContainer = interfaceCtor(harness, "ServiceWorkerContainer");

    expect(serviceWorker).toBe(harness.navigator.serviceWorker);
    expect(serviceWorker instanceof ServiceWorkerContainer).toBe(true);
    expect(serviceWorker instanceof RealmEventTarget).toBe(true);
    expect(Object.prototype.toString.call(serviceWorker)).toBe("[object ServiceWorkerContainer]");
    expect(errorName(() => Reflect.construct(ServiceWorkerContainer, []))).toBe("TypeError");

    expect(serviceWorker.controller).toBeNull();
    expect(serviceWorker.ready).toBe(serviceWorker.ready);
    expect(serviceWorker.ready).toBeInstanceOf(Promise);
    expect(await serviceWorker.getRegistration()).toBeUndefined();
    const registrations = await serviceWorker.getRegistrations();
    expect(registrations).toEqual([]);
    expect(Object.isFrozen(registrations)).toBe(true);
    serviceWorker.startMessages();

    expect(await rejectionName(serviceWorker.register("/sw.js"))).toBe("SecurityError");
    expect(await rejectionOf(serviceWorker.register("https://"))).toBeInstanceOf(TypeError);
  });

  it("is absent outside a secure context", () => {
    const harness = createHarness({ secure: false });

    expect(harness.navigator.credentials).toBeUndefined();
    expect(harness.navigator.serviceWorker).toBeUndefined();
    expect(harness.global["CredentialsContainer"]).toBeUndefined();
    expect(harness.global["ServiceWorkerContainer"]).toBeUndefined();
    expect(harness.global["GeolocationPosition"]).toBeUndefined();
    expect(harness.global["GeolocationCoordinates"]).toBeUndefined();
    expect(harness.global["Geolocation"]).toBeDefined();
    expect(harness.global["GeolocationPositionError"]).toBeDefined();
  });

  it("zeroes beacon accounting on handle reset", () => {
    const pending = pendingFetch();
    const harness = createHarness({ fetch: pending.fetch });

    expect(harness.handle.sendBeacon?.("/max", "a".repeat(65536))).toBe(true);
    expect(harness.handle.inflightBeaconBytes()).toBe(65536);
    harness.handle.reset();
    expect(harness.handle.inflightBeaconBytes()).toBe(0);
  });
});
