// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Web Locks behavior for the realm-agnostic page-script module: WebIDL shape, FIFO granting,
// steal, AbortSignal cancellation, snapshots, and the per-origin bounds. The module has no
// imports, so engine's stricter tsconfig checks it through this file.

import { describe, expect, it } from "vitest";

import {
  createWebLocksCoordinator,
  installWebLocks,
  resetWebLocksStore,
  type LockManagerSnapshotValue,
  type WebLocksCoordinator,
  type WebLocksHandle,
} from "../../page-script/src/web-locks.ts";

interface LockManagerLike {
  request(name: string, callbackOrOptions?: unknown, maybeCallback?: unknown): Promise<unknown>;
  query(): Promise<LockManagerSnapshotValue>;
}

interface LockLike {
  readonly name: string;
  readonly mode: string;
}

interface Realm {
  readonly handle: WebLocksHandle;
  readonly coordinator: WebLocksCoordinator;
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly locks: LockManagerLike;
}

interface RealmOptions {
  readonly origin?: string;
  readonly coordinator?: WebLocksCoordinator;
  readonly clientId?: string;
  readonly fullyActive?: () => boolean;
}

let nameCounter = 0;

function uniqueName(prefix = "lock"): string {
  nameCounter += 1;
  return `${prefix}-${nameCounter}`;
}

function neverSettles(): Promise<never> {
  return new Promise<never>(() => {});
}

function isLockManager(value: unknown): value is LockManagerLike {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "request") === "function" &&
    typeof Reflect.get(value, "query") === "function"
  );
}

function isLock(value: unknown): value is LockLike {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "name") === "string" &&
    typeof Reflect.get(value, "mode") === "string"
  );
}

function requireInterface(value: Function | null): Function {
  if (value === null) throw new Error("interface was not installed");
  return value;
}

function methodOf(proto: object, name: string): Function {
  const method = Reflect.get(proto, name);
  if (typeof method !== "function") throw new Error(`missing method ${name}`);
  return method;
}

function getterOf(proto: object, name: string): Function {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  const get = descriptor?.get;
  if (typeof get !== "function") throw new Error(`missing getter ${name}`);
  return get;
}

async function rejectionName(promise: Promise<unknown>): Promise<string> {
  try {
    await promise;
  } catch (error) {
    if (typeof error !== "object" || error === null) return "";
    const name: unknown = Reflect.get(error, "name");
    return typeof name === "string" ? name : "";
  }
  return "resolved";
}

function createRealm(options: RealmOptions = {}): Realm {
  const global: Record<PropertyKey, unknown> = {};
  const navigatorProto: object = {};
  const navigator: object = Object.create(navigatorProto);
  const coordinator = options.coordinator ?? createWebLocksCoordinator();
  const origin = options.origin ?? "https://example.test";
  const handle = installWebLocks({
    global,
    navigator,
    navigatorProto,
    AbortSignal,
    DOMException,
    isSecureContext: true,
    getOrigin: () => origin,
    isFullyActive: options.fullyActive,
    clientId: options.clientId,
    coordinator,
  });
  const locks = Reflect.get(navigator, "locks");
  if (!isLockManager(locks)) throw new Error("navigator.locks was not installed");
  return { handle, coordinator, global, navigator, locks };
}

describe("WebIDL surface", () => {
  it("exposes illegal-constructor interfaces with IDL lengths and tags", () => {
    const realm = createRealm();
    const LockManager = requireInterface(realm.handle.LockManager);
    const Lock = requireInterface(realm.handle.Lock);
    expect(LockManager.name).toBe("LockManager");
    expect(Lock.name).toBe("Lock");
    expect(LockManager.length).toBe(0);
    expect(Lock.length).toBe(0);
    expect(() => Reflect.construct(LockManager, [])).toThrow(TypeError);
    expect(() => Reflect.construct(Lock, [])).toThrow(TypeError);
    expect(Reflect.get(LockManager.prototype, Symbol.toStringTag)).toBe("LockManager");
    expect(Reflect.get(Lock.prototype, Symbol.toStringTag)).toBe("Lock");
    const request = methodOf(LockManager.prototype, "request");
    const query = methodOf(LockManager.prototype, "query");
    expect(request.length).toBe(2);
    expect(query.length).toBe(0);
    expect(realm.locks instanceof LockManager).toBe(true);
    expect(Reflect.get(realm.global, "LockManager")).toBe(LockManager);
    expect(Reflect.get(realm.global, "Lock")).toBe(Lock);
  });

  it("installs the locks getter on the navigator prototype", () => {
    const realm = createRealm();
    const proto = Object.getPrototypeOf(realm.navigator);
    const descriptor = Object.getOwnPropertyDescriptor(proto, "locks");
    expect(descriptor?.enumerable).toBe(true);
    expect(Reflect.get(realm.navigator, "locks")).toBe(realm.handle.locks);
  });

  it("brand-checks request, query and the Lock attributes", async () => {
    const realm = createRealm();
    const LockManager = requireInterface(realm.handle.LockManager);
    const Lock = requireInterface(realm.handle.Lock);
    const request = methodOf(LockManager.prototype, "request");
    const query = methodOf(LockManager.prototype, "query");
    expect(await rejectionName(request.call({}, uniqueName(), () => undefined))).toBe("TypeError");
    expect(await rejectionName(query.call({}))).toBe("TypeError");
    expect(() => getterOf(Lock.prototype, "name").call({})).toThrow(TypeError);
    expect(() => getterOf(Lock.prototype, "mode").call({})).toThrow(TypeError);
  });

  it("hands out Lock instances that report the granted name and mode", async () => {
    const realm = createRealm();
    const Lock = requireInterface(realm.handle.Lock);
    const name = uniqueName();
    const lock = await realm.locks.request(name, (granted: unknown) => granted);
    expect(isLock(lock)).toBe(true);
    if (!isLock(lock)) return;
    expect(lock instanceof Lock).toBe(true);
    expect(lock.name).toBe(name);
    expect(lock.mode).toBe("exclusive");
    const shared = await realm.locks.request(
      name,
      { mode: "shared" },
      (granted: unknown) => granted,
    );
    expect(isLock(shared)).toBe(true);
    if (isLock(shared)) expect(shared.mode).toBe("shared");
  });
});

describe("acquire and modes", () => {
  it("grants exclusive locks one at a time and resolves with the callback result", async () => {
    const realm = createRealm();
    const name = uniqueName();
    let release = (): void => {};
    const holding = new Promise<void>((resolve) => {
      release = resolve;
    });
    const order: string[] = [];
    let firstGranted = (): void => {};
    const acquired = new Promise<void>((resolve) => {
      firstGranted = resolve;
    });
    const first = realm.locks.request(name, () => {
      order.push("first");
      firstGranted();
      return holding;
    });
    const second = realm.locks.request(name, () => {
      order.push("second");
      return 123;
    });
    await acquired;
    const snapshot = await realm.locks.query();
    expect(snapshot.held.map((info) => info.name)).toEqual([name]);
    expect(snapshot.pending.map((info) => info.name)).toEqual([name]);
    release();
    await first;
    expect(await second).toBe(123);
    expect(order).toEqual(["first", "second"]);
    expect(realm.coordinator.stats().origins).toBe(0);
  });

  it("grants concurrent shared locks together", async () => {
    const realm = createRealm();
    const name = uniqueName();
    let release = (): void => {};
    const holding = new Promise<void>((resolve) => {
      release = resolve;
    });
    let grants = 0;
    let allGranted = (): void => {};
    const granted = new Promise<void>((resolve) => {
      allGranted = resolve;
    });
    const order: number[] = [];
    const requests = [0, 1, 2].map((index) =>
      realm.locks.request(name, { mode: "shared" }, () => {
        grants += 1;
        order.push(index);
        if (grants === 3) allGranted();
        return holding;
      }),
    );
    await granted;
    const snapshot = await realm.locks.query();
    expect(snapshot.held.map((info) => info.mode)).toEqual(["shared", "shared", "shared"]);
    release();
    await Promise.all(requests);
    expect(order).toEqual([0, 1, 2]);
  });

  it("keeps trailing shared locks behind a queued exclusive lock", async () => {
    const realm = createRealm();
    const name = uniqueName();
    let releaseShared = (): void => {};
    const sharedHeld = new Promise<void>((resolve) => {
      releaseShared = resolve;
    });
    const order: string[] = [];
    let sharedGrants = 0;
    let allShared = (): void => {};
    const sharedGranted = new Promise<void>((resolve) => {
      allShared = resolve;
    });
    for (let index = 0; index < 3; index += 1) {
      realm.locks.request(name, { mode: "shared" }, () => {
        order.push(`shared-${index}`);
        sharedGrants += 1;
        if (sharedGrants === 3) allShared();
        return sharedHeld;
      });
    }
    let releaseExclusive = (): void => {};
    const exclusiveHeld = new Promise<void>((resolve) => {
      releaseExclusive = resolve;
    });
    let exclusiveGranted = (): void => {};
    const exclusiveRan = new Promise<void>((resolve) => {
      exclusiveGranted = resolve;
    });
    const exclusive = realm.locks.request(name, () => {
      order.push("exclusive");
      exclusiveGranted();
      return exclusiveHeld;
    });
    const trailing: Promise<unknown>[] = [];
    for (let index = 0; index < 3; index += 1) {
      trailing.push(
        realm.locks.request(name, { mode: "shared" }, () => {
          order.push(`trailing-${index}`);
        }),
      );
    }
    await sharedGranted;
    const blocked = await realm.locks.query();
    expect(blocked.held).toHaveLength(3);
    expect(blocked.pending.map((info) => info.mode)).toEqual([
      "exclusive",
      "shared",
      "shared",
      "shared",
    ]);
    releaseShared();
    await exclusiveRan;
    const exclusiveOnly = await realm.locks.query();
    expect(exclusiveOnly.held.map((info) => info.mode)).toEqual(["exclusive"]);
    expect(exclusiveOnly.pending).toHaveLength(3);
    releaseExclusive();
    await exclusive;
    await Promise.all(trailing);
    expect(order).toEqual([
      "shared-0",
      "shared-1",
      "shared-2",
      "exclusive",
      "trailing-0",
      "trailing-1",
      "trailing-2",
    ]);
  });

  it("preserves DOMString lock names verbatim", async () => {
    const realm = createRealm();
    const names = ["", "abc\x00def", "\uD800", "\uDC00", "\uDC00\uD800", "\uFFFF"];
    for (const name of names) {
      const lock = await realm.locks.request(name, (granted: unknown) => granted);
      expect(isLock(lock)).toBe(true);
      if (isLock(lock)) expect(lock.name).toBe(name);
    }
    const prefix = uniqueName("surrogate");
    realm.locks.request(`${prefix}\uD800`, () => neverSettles());
    const other = await realm.locks.request(`${prefix}\uFFFD`, (granted: unknown) => granted);
    expect(isLock(other)).toBe(true);
    realm.coordinator.reset();
  });

  it("rejects reserved names but accepts an embedded dash", async () => {
    const realm = createRealm();
    for (const name of ["-", "-foo"]) {
      expect(await rejectionName(realm.locks.request(name, () => undefined))).toBe(
        "NotSupportedError",
      );
    }
    const granted = await realm.locks.request("x-anything", (lock: unknown) => lock);
    expect(isLock(granted)).toBe(true);
  });

  it("returns a promise and never runs the callback synchronously", async () => {
    const realm = createRealm();
    const name = uniqueName();
    let ran = false;
    const promise = realm.locks.request(name, () => {
      ran = true;
      return 123;
    });
    expect(Promise.resolve(promise)).toBe(promise);
    expect(ran).toBe(false);
    expect(await promise).toBe(123);
  });

  it("rejects missing arguments and non-callable callbacks", async () => {
    const realm = createRealm();
    const name = uniqueName();
    expect(await rejectionName(realm.locks.request(name))).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(name, undefined))).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(name, null))).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(name, 123))).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(name, "abc"))).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(name, []))).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(name, {}))).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(name, new Promise(() => {})))).toBe("TypeError");
  });

  it("rejects an invalid mode and non-dictionary options", async () => {
    const realm = createRealm();
    expect(
      await rejectionName(realm.locks.request(uniqueName(), { mode: "foo" }, () => undefined)),
    ).toBe("TypeError");
    expect(
      await rejectionName(realm.locks.request(uniqueName(), { mode: null }, () => undefined)),
    ).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(uniqueName(), 5, () => undefined))).toBe(
      "TypeError",
    );
    const exclusive = await realm.locks.request(
      uniqueName(),
      { mode: "exclusive" },
      (lock: unknown) => lock,
    );
    expect(isLock(exclusive)).toBe(true);
    if (isLock(exclusive)) expect(exclusive.mode).toBe("exclusive");
    const shared = await realm.locks.request(
      uniqueName(),
      { mode: "shared" },
      (lock: unknown) => lock,
    );
    expect(isLock(shared)).toBe(true);
    if (isLock(shared)) expect(shared.mode).toBe("shared");
  });

  it("grants a steal request when the lock is free", async () => {
    const realm = createRealm();
    expect(await realm.locks.request(uniqueName(), { steal: true }, () => "free")).toBe("free");
  });

  it("releases the lock before the returned promise resolves", async () => {
    const realm = createRealm();
    const name = uniqueName();
    let release = (): void => {};
    const holding = new Promise<void>((resolve) => {
      release = resolve;
    });
    const order: string[] = [];
    const returned = realm.locks.request(name, () => holding);
    returned.then(() => {
      order.push("returned");
    });
    holding.then(() => {
      order.push("holding");
    });
    release();
    await returned;
    expect(order).toEqual(["holding", "returned"]);
    const snapshot = await realm.locks.query();
    expect(snapshot.held).toHaveLength(0);
  });

  it("sees a lock as available once the previous release is processed", async () => {
    const realm = createRealm();
    const outer = uniqueName();
    const inner = uniqueName();
    await realm.locks.request(outer, async () => {
      await realm.locks.request(inner, () => undefined);
      const available = await realm.locks.request(
        inner,
        { ifAvailable: true },
        (lock: unknown) => lock,
      );
      expect(isLock(available)).toBe(true);
    });
  });

  it("rejects with the exact thrown value, including a thenable", async () => {
    const realm = createRealm();
    const syncError = { name: "sync" };
    const sync = realm.locks.request(uniqueName(), () => {
      throw syncError;
    });
    await expect(sync).rejects.toBe(syncError);
    const asyncError = { name: "async" };
    const asyncRejection = realm.locks.request(uniqueName(), async () => {
      throw asyncError;
    });
    await expect(asyncRejection).rejects.toBe(asyncError);
    let thenInvoked = false;
    const thenable = {
      then(): void {
        thenInvoked = true;
      },
    };
    const thenableRejection = realm.locks.request(uniqueName(), async () => {
      throw thenable;
    });
    await expect(thenableRejection).rejects.toBe(thenable);
    expect(thenInvoked).toBe(false);
    expect(realm.coordinator.stats().origins).toBe(0);
  });
});

describe("ifAvailable", () => {
  it("grants a lock when it is free and reports null when it is not", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const free = await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) => lock);
    expect(isLock(free)).toBe(true);
    realm.locks.request(name, () => neverSettles());
    await realm.locks.query();
    expect(
      await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) => lock),
    ).toBeNull();
    const unrelated = await realm.locks.request(
      uniqueName(),
      { ifAvailable: true },
      (lock: unknown) => lock,
    );
    expect(isLock(unrelated)).toBe(true);
    const snapshot = await realm.locks.query();
    expect(snapshot.pending).toHaveLength(0);
    realm.coordinator.reset();
  });

  it("allows a shared request beside a held shared lock but not an exclusive one", async () => {
    const realm = createRealm();
    const name = uniqueName();
    realm.locks.request(name, { mode: "shared" }, () => neverSettles());
    await realm.locks.query();
    const compatible = await realm.locks.request(
      name,
      { mode: "shared", ifAvailable: true },
      (lock: unknown) => lock,
    );
    expect(isLock(compatible)).toBe(true);
    expect(
      await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) => lock),
    ).toBeNull();
    realm.coordinator.reset();
  });

  it("rejects an exclusive request beside a held shared lock", async () => {
    const realm = createRealm();
    const name = uniqueName();
    realm.locks.request(name, { mode: "shared" }, () => neverSettles());
    await realm.locks.query();
    expect(
      await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) => lock),
    ).toBeNull();
    realm.coordinator.reset();
  });

  it("propagates a null-grant callback's return value and thrown value", async () => {
    const realm = createRealm();
    const name = uniqueName();
    realm.locks.request(name, () => neverSettles());
    await realm.locks.query();
    const value = await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) =>
      lock === null ? 123 : "granted",
    );
    expect(value).toBe(123);
    const thrown = { thrown: true };
    const rejection = realm.locks.request(name, { ifAvailable: true }, (lock: unknown) => {
      expect(lock).toBeNull();
      throw thrown;
    });
    await expect(rejection).rejects.toBe(thrown);
    realm.coordinator.reset();
  });

  it("rejects an async null-grant callback's rejection", async () => {
    const realm = createRealm();
    const name = uniqueName();
    realm.locks.request(name, () => neverSettles());
    await realm.locks.query();
    const thrown = { asyncThrown: true };
    const rejection = realm.locks.request(name, { ifAvailable: true }, async (lock: unknown) => {
      expect(lock).toBeNull();
      throw thrown;
    });
    await expect(rejection).rejects.toBe(thrown);
    realm.coordinator.reset();
  });
});

describe("steal", () => {
  it("breaks a held lock with AbortError and grants immediately", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const held = realm.locks.request(name, () => neverSettles());
    held.catch(() => undefined);
    await realm.locks.query();
    expect(await realm.locks.request(name, { steal: true }, () => "stolen")).toBe("stolen");
    expect(await rejectionName(held)).toBe("AbortError");
  });

  it("jumps ahead of an already queued request", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const held = realm.locks.request(name, () => neverSettles());
    held.catch(() => undefined);
    await realm.locks.query();
    const order: string[] = [];
    const pending = realm.locks.request(name, () => {
      order.push("pending");
    });
    const stolen = realm.locks.request(name, { steal: true }, () => {
      expect(order).toEqual([]);
      order.push("steal");
    });
    await stolen;
    await pending;
    expect(order).toEqual(["steal", "pending"]);
  });

  it("lets the last stealer win", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const original = realm.locks.request(name, () => neverSettles());
    original.catch(() => undefined);
    await realm.locks.query();
    const firstSteal = realm.locks.request(name, { steal: true }, () => neverSettles());
    firstSteal.catch(() => undefined);
    await realm.locks.query();
    expect(await realm.locks.request(name, { steal: true }, () => "last")).toBe("last");
    expect(await rejectionName(firstSteal)).toBe("AbortError");
    expect(await rejectionName(original)).toBe("AbortError");
  });

  it("rejects every mutually exclusive option combination", async () => {
    const realm = createRealm();
    const controller = new AbortController();
    const name = uniqueName();
    expect(
      await rejectionName(realm.locks.request(name, { steal: true, ifAvailable: true }, () => {})),
    ).toBe("NotSupportedError");
    expect(
      await rejectionName(
        realm.locks.request(name, { mode: "shared", steal: true }, () => undefined),
      ),
    ).toBe("NotSupportedError");
    expect(
      await rejectionName(
        realm.locks.request(name, { signal: controller.signal, steal: true }, () => undefined),
      ),
    ).toBe("NotSupportedError");
    expect(
      await rejectionName(
        realm.locks.request(
          name,
          { signal: controller.signal, ifAvailable: true },
          () => undefined,
        ),
      ),
    ).toBe("NotSupportedError");
  });
});

describe("signal", () => {
  it("rejects a signal that is not an AbortSignal", async () => {
    const realm = createRealm();
    const values: unknown[] = ["str", 12.34, false, {}, Symbol(), () => undefined, globalThis];
    for (const signal of values) {
      const promise = realm.locks.request(uniqueName(), { signal }, () => undefined);
      expect(await rejectionName(promise)).toBe("TypeError");
    }
  });

  it("rejects an already aborted signal with its reason and never runs the callback", async () => {
    const realm = createRealm();
    let ran = false;
    const reason = { reason: "custom" };
    const controller = new AbortController();
    controller.abort(reason);
    const promise = realm.locks.request(uniqueName(), { signal: controller.signal }, () => {
      ran = true;
    });
    await expect(promise).rejects.toBe(reason);
    expect(ran).toBe(false);
  });

  it("rejects an already aborted signal with the default reason", async () => {
    const realm = createRealm();
    const controller = new AbortController();
    controller.abort();
    const promise = realm.locks.request(uniqueName(), { signal: controller.signal }, () => {
      throw new Error("callback must not run");
    });
    await expect(promise).rejects.toBe(controller.signal.reason);
  });

  it("aborts a request synchronously signalled after the call", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const controller = new AbortController();
    let ran = false;
    const promise = realm.locks.request(name, { signal: controller.signal }, () => {
      ran = true;
    });
    controller.abort();
    expect(await rejectionName(promise)).toBe("AbortError");
    expect(ran).toBe(false);
    const later = await realm.locks.request(name, (lock: unknown) => lock);
    expect(isLock(later)).toBe(true);
  });

  it("removes a queued request and grants the next waiter", async () => {
    const realm = createRealm();
    const name = uniqueName();
    realm.locks.request(name, () => neverSettles());
    await realm.locks.query();
    const controller = new AbortController();
    let ran = false;
    const queued = realm.locks.request(name, { signal: controller.signal }, () => {
      ran = true;
    });
    const pending = await realm.locks.query();
    expect(pending.pending).toHaveLength(1);
    controller.abort();
    expect(await rejectionName(queued)).toBe("AbortError");
    expect(ran).toBe(false);
    const drained = await realm.locks.query();
    expect(drained.pending).toHaveLength(0);
    realm.coordinator.reset();
  });

  it("lets an aborted request unblock the next queued request", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const controller = new AbortController();
    let ran = false;
    const first = realm.locks.request(name, { signal: controller.signal }, () => {
      ran = true;
    });
    const next = realm.locks.request(name, () => "resolved");
    controller.abort();
    expect(await rejectionName(first)).toBe("AbortError");
    expect(ran).toBe(false);
    expect(await next).toBe("resolved");
  });

  it("ignores an abort after the lock is granted or released", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const controller = new AbortController();
    let release = (): void => {};
    const holding = new Promise<void>((resolve) => {
      release = resolve;
    });
    let granted = (): void => {};
    const acquired = new Promise<void>((resolve) => {
      granted = resolve;
    });
    const promise = realm.locks.request(name, { signal: controller.signal }, () => {
      granted();
      return holding;
    });
    await acquired;
    controller.abort();
    release();
    await expect(promise).resolves.toBeUndefined();
    const laterController = new AbortController();
    const released = realm.locks.request(name, { signal: laterController.signal }, () => "ok");
    expect(await released).toBe("ok");
    laterController.abort();
    expect(await released).toBe("ok");
  });
});

describe("query", () => {
  it("reports held and pending lock dictionaries", async () => {
    const realm = createRealm();
    const name = uniqueName();
    realm.locks.request(name, () => neverSettles());
    await realm.locks.query();
    realm.locks.request(name, () => undefined);
    const snapshot = await realm.locks.query();
    expect(Object.hasOwn(snapshot, "held")).toBe(true);
    expect(Object.hasOwn(snapshot, "pending")).toBe(true);
    expect(snapshot.held).toHaveLength(1);
    expect(snapshot.pending).toHaveLength(1);
    const heldInfo = snapshot.held[0];
    const pendingInfo = snapshot.pending[0];
    expect(heldInfo?.name).toBe(name);
    expect(heldInfo?.mode).toBe("exclusive");
    expect(heldInfo?.clientId).toBe(realm.handle.clientId);
    expect(pendingInfo?.name).toBe(name);
    expect(pendingInfo?.clientId).toBe(realm.handle.clientId);
    expect(Object.hasOwn(heldInfo ?? {}, "clientId")).toBe(true);
    realm.coordinator.reset();
  });

  it("reports the same clientId for locks held by one client", async () => {
    const realm = createRealm();
    const first = uniqueName();
    const second = uniqueName();
    realm.locks.request(first, () => neverSettles());
    realm.locks.request(second, { mode: "shared" }, () => neverSettles());
    await realm.locks.query();
    const snapshot = await realm.locks.query();
    expect(snapshot.held.map((info) => info.clientId)).toEqual([
      realm.handle.clientId,
      realm.handle.clientId,
    ]);
    realm.coordinator.reset();
  });

  it("contends on one coordinator across clients with distinct ids", async () => {
    const coordinator = createWebLocksCoordinator();
    const page = createRealm({ coordinator, clientId: "page-client" });
    const worker = createRealm({ coordinator, clientId: "worker-client" });
    expect(page.handle.clientId).not.toBe(worker.handle.clientId);
    const name = uniqueName();
    let release = (): void => {};
    const holding = new Promise<void>((resolve) => {
      release = resolve;
    });
    let pageGranted = (): void => {};
    const pageAcquired = new Promise<void>((resolve) => {
      pageGranted = resolve;
    });
    const pageLock = page.locks.request(name, () => {
      pageGranted();
      return holding;
    });
    let workerGranted = (): void => {};
    const workerRan = new Promise<void>((resolve) => {
      workerGranted = resolve;
    });
    let releaseWorker = (): void => {};
    const workerHolding = new Promise<void>((resolve) => {
      releaseWorker = resolve;
    });
    const workerLock = worker.locks.request(name, { mode: "shared" }, () => {
      workerGranted();
      return workerHolding;
    });
    await pageAcquired;
    const blocked = await page.locks.query();
    expect(blocked.held.map((info) => info.clientId)).toEqual(["page-client"]);
    expect(blocked.pending.map((info) => info.clientId)).toEqual(["worker-client"]);
    release();
    await pageLock;
    await workerRan;
    const shared = await page.locks.query();
    expect(shared.held.map((info) => info.clientId)).toEqual(["worker-client"]);
    releaseWorker();
    await workerLock;
    expect(page.coordinator.stats().origins).toBe(0);
  });
});

describe("bounds and negative controls", () => {
  it("does not expose locks outside a secure context", () => {
    const global: Record<PropertyKey, unknown> = {};
    const navigatorProto: object = {};
    const navigator: object = Object.create(navigatorProto);
    const handle = installWebLocks({
      global,
      navigator,
      navigatorProto,
      AbortSignal,
      DOMException,
      isSecureContext: false,
      getOrigin: () => "https://example.test",
    });
    expect(handle.LockManager).toBeNull();
    expect(handle.Lock).toBeNull();
    expect(handle.locks).toBeNull();
    expect(Reflect.get(navigator, "locks")).toBeUndefined();
    expect(Reflect.get(global, "LockManager")).toBeUndefined();
    expect(Reflect.get(global, "Lock")).toBeUndefined();
  });

  it("rejects request and query in an opaque origin", async () => {
    for (const origin of ["", "null"]) {
      const realm = createRealm({ origin });
      expect(await rejectionName(realm.locks.request(uniqueName(), () => undefined))).toBe(
        "SecurityError",
      );
      expect(await rejectionName(realm.locks.query())).toBe("SecurityError");
    }
  });

  it("rejects request and query when the document is not fully active", async () => {
    const realm = createRealm({ fullyActive: () => false });
    expect(await rejectionName(realm.locks.request(uniqueName(), () => undefined))).toBe(
      "InvalidStateError",
    );
    expect(await rejectionName(realm.locks.query())).toBe("InvalidStateError");
  });

  it("breaks a client's locks and unblocks another client on teardown", async () => {
    const coordinator = createWebLocksCoordinator();
    const first = createRealm({ coordinator, clientId: "first" });
    const second = createRealm({ coordinator, clientId: "second" });
    const name = uniqueName();
    const held = first.locks.request(name, () => neverSettles());
    held.catch(() => undefined);
    let secondGranted = (): void => {};
    const secondRan = new Promise<void>((resolve) => {
      secondGranted = resolve;
    });
    const waiting = second.locks.request(name, () => {
      secondGranted();
    });
    await first.locks.query();
    first.handle.releaseClient();
    expect(await rejectionName(held)).toBe("AbortError");
    await secondRan;
    await waiting;
    expect(second.coordinator.stats().origins).toBe(0);
  });

  it("rejects a request past the pending queue cap", async () => {
    const realm = createRealm();
    const name = uniqueName();
    realm.locks.request(name, () => neverSettles());
    await realm.locks.query();
    for (let index = 0; index < 4096; index += 1) {
      realm.locks.request(name, () => undefined);
    }
    const overflow = realm.locks.request(name, () => undefined);
    expect(await rejectionName(overflow)).toBe("QuotaExceededError");
    realm.coordinator.reset();
  });

  it("drops the origin table once every lock is released", async () => {
    const realm = createRealm();
    const name = uniqueName();
    await realm.locks.request(name, () => undefined);
    expect(realm.coordinator.stats()).toEqual({ origins: 0, held: 0, pending: 0 });
    await realm.locks.request(name, { mode: "shared" }, () => undefined);
    expect(realm.coordinator.stats()).toEqual({ origins: 0, held: 0, pending: 0 });
  });

  it("resets the shared default store", async () => {
    const global: Record<PropertyKey, unknown> = {};
    const navigatorProto: object = {};
    const navigator: object = Object.create(navigatorProto);
    const handle = installWebLocks({
      global,
      navigator,
      navigatorProto,
      AbortSignal,
      DOMException,
      isSecureContext: true,
      getOrigin: () => "https://default-store.test",
    });
    if (handle.locks === null) throw new Error("locks was not installed");
    const locks = handle.locks;
    if (!isLockManager(locks)) throw new Error("locks was not installed");
    locks.request(uniqueName(), () => neverSettles());
    await locks.query();
    expect(handle.coordinator.stats().origins).toBe(1);
    resetWebLocksStore();
    expect(handle.coordinator.stats().origins).toBe(0);
  });
});
