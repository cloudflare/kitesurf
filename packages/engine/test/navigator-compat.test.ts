// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";

import {
  createSendBeacon,
  installNavigatorCompat,
  type NavigatorCompatEnv,
  type SendBeaconFetchInit,
} from "../../page-script/src/navigator-compat.ts";

const BASE_URL = "https://example.test/page.html";
type SendBeaconFetch = (url: string, init: SendBeaconFetchInit) => Promise<unknown>;

interface Nav {
  readonly deviceMemory?: number;
  readonly connection?: EventTarget & {
    readonly type: string;
    readonly effectiveType: string;
    readonly downlinkMax: number;
    readonly downlink: number;
    readonly rtt: number;
    readonly saveData: boolean;
    onchange: ((event: unknown) => void) | null;
  };
  readonly geolocation?: {
    getCurrentPosition(success: unknown, error?: unknown): void;
    watchPosition(success: unknown, error?: unknown): number;
    clearWatch(watchId: number): void;
  };
}

interface Harness {
  readonly handle: ReturnType<typeof installNavigatorCompat>;
  readonly navigator: Nav;
  readonly global: Record<PropertyKey, unknown>;
  readonly tasks: (() => void)[];
  flush(): void;
}

function view<T extends object>(value: object): T {
  return value as T;
}

function createHarness(
  options: {
    secure?: boolean;
    realm?: "window" | "worker";
    withFetch?: boolean;
    fetch?: SendBeaconFetch;
  } = {},
): Harness {
  const navigatorProto: Record<PropertyKey, unknown> = {};
  const navigator: Record<PropertyKey, unknown> = Object.create(navigatorProto);
  const global: Record<PropertyKey, unknown> = {};
  const tasks: (() => void)[] = [];
  const env: NavigatorCompatEnv = {
    global,
    navigator,
    navigatorProto,
    realm: options.realm ?? "window",
    EventTarget,
    isSecureContext: options.secure ?? true,
    getBaseUrl: () => BASE_URL,
    ...(options.withFetch === false
      ? {}
      : { fetch: options.fetch ?? (() => Promise.resolve(undefined)) }),
    queueTask: (task) => {
      tasks.push(task);
    },
  };
  return {
    handle: installNavigatorCompat(env),
    navigator: view<Nav>(navigator),
    global,
    tasks,
    flush(): void {
      while (tasks.length > 0) tasks.shift()?.();
    },
  };
}

function errorName(run: () => void): string {
  try {
    run();
  } catch (error) {
    return error instanceof Error ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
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
    release = () => resolve(undefined);
  });
  return { fetch: () => promise, resolve: release };
}

function recordingFetch() {
  const calls: { url: string; init: SendBeaconFetchInit }[] = [];
  return {
    calls,
    fetch: (url: string, init: SendBeaconFetchInit) => {
      calls.push({ url, init });
      return Promise.resolve(undefined);
    },
  };
}

function lastCall(calls: readonly { url: string; init: SendBeaconFetchInit }[]) {
  const call = calls.at(-1);
  if (call === undefined) throw new Error("fetch was not called");
  return call;
}

describe("navigator.sendBeacon", () => {
  const beaconWith = (fetch: SendBeaconFetch) =>
    createSendBeacon({ getBaseUrl: () => BASE_URL, fetch });

  it("posts with keepalive and maps payloads", () => {
    const recorder = recordingFetch();
    const beacon = beaconWith(recorder.fetch);
    expect(beacon.sendBeacon("/beacon", "hi!")).toBe(true);
    const call = lastCall(recorder.calls);
    expect(call.url).toBe("https://example.test/beacon");
    expect(call.init).toMatchObject({
      method: "POST",
      keepalive: true,
      credentials: "include",
      mode: "no-cors",
      body: "hi!",
    });
    expect(call.init.headers).toEqual({ "Content-Type": "text/plain;charset=UTF-8" });
    const buffer = new TextEncoder().encode("hi").buffer;
    expect(beacon.sendBeacon("/buffer", buffer)).toBe(true);
    expect(bytesOf(lastCall(recorder.calls).init.body)).toEqual([104, 105]);
    const backing = new ArrayBuffer(4);
    new Uint8Array(backing).set([9, 8, 7, 6]);
    expect(beacon.sendBeacon("/view", new Uint16Array(backing, 2, 1))).toBe(true);
    expect(bytesOf(lastCall(recorder.calls).init.body)).toEqual([7, 6]);
    expect(beacon.sendBeacon("/blob-text", new Blob(["hi"], { type: "text/plain" }))).toBe(true);
    expect(lastCall(recorder.calls).init.headers).toEqual({ "Content-Type": "text/plain" });
    expect(
      beacon.sendBeacon("/blob-binary", new Blob(["hi"], { type: "application/octet-stream" })),
    ).toBe(true);
    expect(lastCall(recorder.calls).init.mode).toBe("cors");
    const params = new URLSearchParams("key1=value1&key2=value2");
    expect(beacon.sendBeacon("/params", params)).toBe(true);
    expect(lastCall(recorder.calls).init).toMatchObject({
      body: "key1=value1&key2=value2",
      mode: "no-cors",
    });
    const form = new FormData();
    form.append("payload", new Blob(["hi"]));
    expect(beacon.sendBeacon("/form", form)).toBe(true);
    expect(lastCall(recorder.calls).init.body).toBe(form);
    expect(lastCall(recorder.calls).init.headers).toBeUndefined();
  });

  it("enforces the 64 KiB keepalive quota, zero-byte cap and rejected-fetch release", async () => {
    const pending = pendingFetch();
    const beacon = beaconWith(pending.fetch);
    const maxPayload = "a".repeat(65536);
    expect(beacon.sendBeacon("/max", maxPayload)).toBe(true);
    expect(beacon.inflightBytes()).toBe(65536);
    expect(beacon.sendBeacon("/over", "a".repeat(65537))).toBe(false);
    expect(beacon.sendBeacon("/one", "x")).toBe(false);
    pending.resolve();
    await flushTimers();
    expect(beacon.inflightBytes()).toBe(0);
    const capped = beaconWith(pendingFetch().fetch);
    for (let index = 0; index < 128; index++) expect(capped.sendBeacon("/empty", "")).toBe(true);
    expect(capped.sendBeacon("/empty", "")).toBe(false);
    const rejecting = beaconWith(() => Promise.reject(new Error("network down")));
    expect(rejecting.sendBeacon("/beacon", "x")).toBe(true);
    await flushTimers();
    expect(rejecting.inflightBytes()).toBe(0);
  });

  it("rejects streams, invalid URLs, non-http schemes and detached buffers", () => {
    const beacon = beaconWith(() => Promise.resolve(undefined));
    expect(errorName(() => beacon.sendBeacon("/stream", new ReadableStream()))).toBe("TypeError");
    expect(errorName(() => beacon.sendBeacon("https://"))).toBe("TypeError");
    expect(errorName(() => beacon.sendBeacon("ftp://example.test/beacon"))).toBe("TypeError");
    expect(errorName(() => Reflect.apply(beacon.sendBeacon, undefined, []))).toBe("TypeError");
    const detached = new ArrayBuffer(4);
    structuredClone(detached, { transfer: [detached] });
    expect(errorName(() => beacon.sendBeacon("/detached", detached))).toBe("TypeError");
  });

  it("wires the installed sendBeacon and resets inflight counters", () => {
    const recorder = recordingFetch();
    const harness = createHarness({ fetch: recorder.fetch });
    expect(harness.handle.sendBeacon?.("/beacon", "hi!")).toBe(true);
    expect(harness.handle.inflightBeaconBytes()).toBe(3);
    harness.handle.reset();
    expect(harness.handle.inflightBeaconBytes()).toBe(0);
    expect(createHarness({ withFetch: false }).handle.sendBeacon).toBeNull();
  });
});

describe("navigator surfaces", () => {
  it("exposes deviceMemory, NetworkInformation and Geolocation with gating", () => {
    const harness = createHarness();
    expect(harness.navigator.deviceMemory).toBe(8);
    const connection = harness.navigator.connection;
    if (connection === undefined) throw new Error("connection is missing");
    expect(connection).toBe(harness.navigator.connection);
    expect(connection instanceof EventTarget).toBe(true);
    expect(Object.prototype.toString.call(connection)).toBe("[object NetworkInformation]");
    expect([
      connection.type,
      connection.effectiveType,
      connection.downlink,
      connection.downlinkMax,
      connection.rtt,
      connection.saveData,
    ]).toEqual(["unknown", "4g", 10, Infinity, 50, false]);
    const seen: string[] = [];
    const handler = (): void => {
      seen.push("change");
    };
    connection.onchange = handler;
    expect(connection.onchange).toBe(handler);
    connection.dispatchEvent(new Event("change"));
    connection.onchange = null;
    connection.dispatchEvent(new Event("change"));
    expect(seen).toEqual(["change"]);
    expect(harness.global.GeolocationPosition).toBeUndefined();
    expect(harness.global.GeolocationCoordinates).toBeUndefined();
    const geolocation = harness.navigator.geolocation;
    if (geolocation === undefined) throw new Error("geolocation is missing");
    const errors: unknown[] = [];
    geolocation.getCurrentPosition(
      () => {},
      (error: unknown) => errors.push(error),
    );
    expect(errors).toHaveLength(0);
    harness.flush();
    expect(errors).toHaveLength(1);
    const error = errors[0];
    if (typeof error !== "object" || error === null) throw new Error("no position error delivered");
    expect([Reflect.get(error, "code"), Reflect.get(error, "message")]).toEqual([
      1,
      "User denied Geolocation",
    ]);
    const PositionError = harness.global.GeolocationPositionError;
    if (typeof PositionError !== "function") throw new Error("GeolocationPositionError missing");
    expect(error instanceof PositionError).toBe(true);
    expect([
      Reflect.get(PositionError, "PERMISSION_DENIED"),
      Reflect.get(PositionError, "POSITION_UNAVAILABLE"),
      Reflect.get(PositionError, "TIMEOUT"),
    ]).toEqual([1, 2, 3]);
    expect(errorName(() => geolocation.getCurrentPosition("nope"))).toBe("TypeError");
    expect(errorName(() => geolocation.getCurrentPosition(() => {}, "nope"))).toBe("TypeError");
    const watchErrors: unknown[] = [];
    const watchId = geolocation.watchPosition(
      () => {},
      (watchError: unknown) => watchErrors.push(watchError),
    );
    geolocation.clearWatch(watchId);
    harness.flush();
    expect(watchErrors).toHaveLength(0);
    const worker = createHarness({ realm: "worker" });
    const insecure = createHarness({ secure: false });
    expect(worker.navigator.geolocation).toBeUndefined();
    expect(insecure.navigator.deviceMemory).toBeUndefined();
    expect(worker.navigator.deviceMemory).toBe(8);
  });
});
