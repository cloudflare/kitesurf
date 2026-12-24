// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Web Locks behavior for the realm-agnostic page-script module: WebIDL shape, FIFO granting,
// steal, AbortSignal cancellation, snapshots, and the per-origin bounds.

import { describe, expect, it } from "vitest";

import {
  installWebLocks,
  type LockManagerSnapshotValue,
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
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly locks: LockManagerLike;
}

let nameCounter = 0;
function uniqueName(prefix = "lock"): string {
  nameCounter += 1;
  return `${prefix}-${nameCounter}`;
}
function neverSettles(): Promise<never> {
  return new Promise<never>(() => {});
}
function deferred(): { promise: Promise<void>; resolve: () => void } {
  let resolve = (): void => {};
  const promise = new Promise<void>((res) => {
    resolve = () => res();
  });
  return { promise, resolve };
}
function isLock(value: unknown): value is LockLike {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "name") === "string" &&
    typeof Reflect.get(value, "mode") === "string"
  );
}
function requireFunction(value: unknown): Function {
  if (typeof value !== "function") throw new Error("interface was not installed");
  return value;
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
function createRealm(
  options: { origin?: string; clientId?: string; fullyActive?: () => boolean } = {},
): Realm {
  const global: Record<PropertyKey, unknown> = {};
  const navigatorProto: object = {};
  const navigator: object = Object.create(navigatorProto);
  const origin = options.origin ?? `https://${uniqueName("origin")}.test`;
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
  });
  return { handle, global, navigator, locks: Reflect.get(navigator, "locks") as LockManagerLike };
}

describe("WebIDL surface", () => {
  it("exposes interfaces, locks getter, brand checks, and Lock instances", async () => {
    const realm = createRealm();
    const LockManager = requireFunction(realm.global.LockManager);
    const Lock = requireFunction(realm.global.Lock);
    expect([LockManager.name, Lock.name, LockManager.length, Lock.length]).toEqual([
      "LockManager",
      "Lock",
      0,
      0,
    ]);
    expect(() => Reflect.construct(LockManager, [])).toThrow(TypeError);
    expect(() => Reflect.construct(Lock, [])).toThrow(TypeError);
    expect(Reflect.get(LockManager.prototype, Symbol.toStringTag)).toBe("LockManager");
    expect(Reflect.get(Lock.prototype, Symbol.toStringTag)).toBe("Lock");
    const request = requireFunction(Reflect.get(LockManager.prototype, "request"));
    const query = requireFunction(Reflect.get(LockManager.prototype, "query"));
    expect([request.length, query.length]).toEqual([2, 0]);
    expect(realm.locks instanceof LockManager).toBe(true);
    const descriptor = Object.getOwnPropertyDescriptor(
      Object.getPrototypeOf(realm.navigator),
      "locks",
    );
    expect(descriptor?.enumerable).toBe(true);
    expect(await rejectionName(request.call({}, uniqueName(), () => undefined))).toBe("TypeError");
    expect(await rejectionName(query.call({}))).toBe("TypeError");
    expect(() =>
      requireFunction(Object.getOwnPropertyDescriptor(Lock.prototype, "name")?.get).call({}),
    ).toThrow(TypeError);
    const name = uniqueName();
    const lock = await realm.locks.request(name, (granted: unknown) => granted);
    expect(isLock(lock)).toBe(true);
    if (!isLock(lock)) return;
    expect([lock instanceof Lock, lock.name, lock.mode]).toEqual([true, name, "exclusive"]);
  });
});

describe("acquire, ifAvailable, and steal", () => {
  it("grants shared locks together and queues trailing shared behind exclusive", async () => {
    const realm = createRealm();
    const name = uniqueName();
    const sharedHeld = deferred();
    const sharedGranted = deferred();
    const exclusiveHeld = deferred();
    const exclusiveRan = deferred();
    const order: string[] = [];
    let sharedGrants = 0;
    for (let index = 0; index < 3; index += 1) {
      realm.locks.request(name, { mode: "shared" }, () => {
        order.push(`shared-${index}`);
        sharedGrants += 1;
        if (sharedGrants === 3) sharedGranted.resolve();
        return sharedHeld.promise;
      });
    }
    const exclusive = realm.locks.request(name, () => {
      order.push("exclusive");
      exclusiveRan.resolve();
      return exclusiveHeld.promise;
    });
    const trailing: Promise<unknown>[] = [];
    for (let index = 0; index < 3; index += 1) {
      trailing.push(
        realm.locks.request(name, { mode: "shared" }, () => order.push(`trailing-${index}`)),
      );
    }
    await sharedGranted.promise;
    const blocked = await realm.locks.query();
    expect(blocked.held.map((info) => info.mode)).toEqual(["shared", "shared", "shared"]);
    expect(blocked.pending.map((info) => info.mode)).toEqual([
      "exclusive",
      "shared",
      "shared",
      "shared",
    ]);
    sharedHeld.resolve();
    await exclusiveRan.promise;
    exclusiveHeld.resolve();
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

  it("preserves names, returns promises asynchronously, and rejects exact thrown values", async () => {
    const realm = createRealm();
    for (const name of ["", "abc\x00def", "\uD800", "\uDC00", "\uFFFF"]) {
      const lock = await realm.locks.request(name, (granted: unknown) => granted);
      expect(isLock(lock)).toBe(true);
      if (isLock(lock)) expect(lock.name).toBe(name);
    }
    for (const name of ["-", "-foo"]) {
      expect(await rejectionName(realm.locks.request(name, () => undefined))).toBe(
        "NotSupportedError",
      );
    }
    let ran = false;
    const promise = realm.locks.request(uniqueName(), () => {
      ran = true;
      return 123;
    });
    expect(ran).toBe(false);
    expect(await promise).toBe(123);
    const holding = deferred();
    const order: string[] = [];
    const returned = realm.locks.request(uniqueName(), () => holding.promise);
    returned.then(() => order.push("returned"));
    holding.promise.then(() => order.push("holding"));
    holding.resolve();
    await returned;
    expect(order).toEqual(["holding", "returned"]);
    const thrown = { thrown: true };
    await expect(
      realm.locks.request(uniqueName(), () => {
        throw thrown;
      }),
    ).rejects.toBe(thrown);
    let thenInvoked = false;
    const thenable = {
      then: () => {
        thenInvoked = true;
      },
    };
    await expect(
      realm.locks.request(uniqueName(), async () => {
        throw thenable;
      }),
    ).rejects.toBe(thenable);
    expect(thenInvoked).toBe(false);
  });

  it("rejects bad callbacks, modes, options, and conflicts", async () => {
    const realm = createRealm();
    const name = uniqueName();
    for (const callback of [undefined, null, 123, "abc", [], {}, new Promise(() => {})]) {
      expect(await rejectionName(realm.locks.request(name, callback))).toBe("TypeError");
    }
    expect(await rejectionName(realm.locks.request(name))).toBe("TypeError");
    expect(
      await rejectionName(realm.locks.request(uniqueName(), { mode: "foo" }, () => undefined)),
    ).toBe("TypeError");
    expect(await rejectionName(realm.locks.request(uniqueName(), 5, () => undefined))).toBe(
      "TypeError",
    );
    const controller = new AbortController();
    for (const options of [
      { steal: true, ifAvailable: true },
      { mode: "shared", steal: true },
      { signal: controller.signal, steal: true },
      { signal: controller.signal, ifAvailable: true },
    ]) {
      expect(await rejectionName(realm.locks.request(name, options, () => undefined))).toBe(
        "NotSupportedError",
      );
    }
  });

  it("grants ifAvailable, null grants, steal, and linear pending queues", async () => {
    const realm = createRealm();
    const name = uniqueName();
    expect(
      isLock(await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) => lock)),
    ).toBe(true);
    realm.locks.request(name, () => neverSettles());
    await realm.locks.query();
    expect(
      await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) => lock),
    ).toBeNull();
    expect(
      await realm.locks.request(name, { ifAvailable: true }, (lock: unknown) =>
        lock === null ? 123 : 0,
      ),
    ).toBe(123);
    const sharedName = uniqueName();
    realm.locks.request(sharedName, { mode: "shared" }, () => neverSettles());
    await realm.locks.query();
    expect(
      isLock(
        await realm.locks.request(
          sharedName,
          { mode: "shared", ifAvailable: true },
          (l: unknown) => l,
        ),
      ),
    ).toBe(true);
    expect(
      await realm.locks.request(sharedName, { ifAvailable: true }, (l: unknown) => l),
    ).toBeNull();
    expect(await realm.locks.request(uniqueName(), { steal: true }, () => "free")).toBe("free");
    const stealName = uniqueName();
    const original = realm.locks.request(stealName, () => neverSettles());
    original.catch(() => undefined);
    await realm.locks.query();
    const order: string[] = [];
    const pending = realm.locks.request(stealName, () => order.push("pending"));
    const stolen = realm.locks.request(stealName, { steal: true }, () => {
      expect(order).toEqual([]);
      order.push("steal");
    });
    await stolen;
    await pending;
    expect(order).toEqual(["steal", "pending"]);
    expect(await rejectionName(original)).toBe("AbortError");
    const firstSteal = realm.locks.request(stealName, { steal: true }, () => neverSettles());
    firstSteal.catch(() => undefined);
    expect(await realm.locks.request(stealName, { steal: true }, () => "last")).toBe("last");
    expect(await rejectionName(firstSteal)).toBe("AbortError");
    const linearName = uniqueName();
    const held = realm.locks.request(linearName, () => neverSettles());
    held.catch(() => undefined);
    await realm.locks.query();
    const controllers: AbortController[] = [];
    const aborted: Promise<unknown>[] = [];
    for (let index = 0; index < 128; index += 1) {
      const controller = new AbortController();
      controllers.push(controller);
      aborted.push(realm.locks.request(linearName, { signal: controller.signal }, () => undefined));
    }
    for (const controller of controllers) controller.abort();
    await Promise.all(aborted.map((entry) => rejectionName(entry)));
    expect((await realm.locks.query()).pending).toHaveLength(0);
    realm.handle.reset();
  });
});

describe("signal, query, and bounds", () => {
  it("rejects bad or aborted signals, aborts queued requests, and ignores later aborts", async () => {
    const realm = createRealm();
    for (const signal of ["str", 12.34, false, {}, Symbol(), () => undefined, globalThis]) {
      expect(
        await rejectionName(realm.locks.request(uniqueName(), { signal }, () => undefined)),
      ).toBe("TypeError");
    }
    const reason = { reason: "custom" };
    const controller = new AbortController();
    controller.abort(reason);
    let ran = false;
    await expect(
      realm.locks.request(uniqueName(), { signal: controller.signal }, () => {
        ran = true;
      }),
    ).rejects.toBe(reason);
    expect(ran).toBe(false);
    const name = uniqueName();
    const holderRelease = deferred();
    const holderGranted = deferred();
    void realm.locks.request(name, () => {
      holderGranted.resolve();
      return holderRelease.promise;
    });
    await holderGranted.promise;
    const abortController = new AbortController();
    const first = realm.locks.request(name, { signal: abortController.signal }, () => undefined);
    const next = realm.locks.request(name, () => "resolved");
    expect((await realm.locks.query()).pending).toHaveLength(2);
    abortController.abort();
    expect(await rejectionName(first)).toBe("AbortError");
    expect((await realm.locks.query()).pending).toHaveLength(1);
    holderRelease.resolve();
    expect(await next).toBe("resolved");
    expect((await realm.locks.query()).pending).toHaveLength(0);
    const release = deferred();
    const acquired = deferred();
    const laterController = new AbortController();
    const held = realm.locks.request(uniqueName(), { signal: laterController.signal }, () => {
      acquired.resolve();
      return release.promise;
    });
    await acquired.promise;
    laterController.abort();
    release.resolve();
    await expect(held).resolves.toBeUndefined();
  });

  it("reports snapshots and contends across clients", async () => {
    const origin = `https://${uniqueName("shared")}.test`;
    const page = createRealm({ origin, clientId: "page-client" });
    const worker = createRealm({ origin, clientId: "worker-client" });
    const name = uniqueName();
    page.locks.request(name, () => neverSettles());
    await page.locks.query();
    page.locks.request(name, () => undefined);
    const snapshot = await page.locks.query();
    expect([snapshot.held.length, snapshot.pending.length]).toEqual([1, 1]);
    expect([snapshot.held[0]?.clientId, snapshot.pending[0]?.clientId]).toEqual([
      "page-client",
      "page-client",
    ]);
    const contentionName = uniqueName();
    const clientsOf = (locks: { name: string; clientId: string }[]) =>
      locks.filter((info) => info.name === contentionName).map((info) => info.clientId);
    const holding = deferred();
    const pageGranted = deferred();
    const workerHolding = deferred();
    const workerRan = deferred();
    const pageLock = page.locks.request(contentionName, () => {
      pageGranted.resolve();
      return holding.promise;
    });
    const workerLock = worker.locks.request(contentionName, { mode: "shared" }, () => {
      workerRan.resolve();
      return workerHolding.promise;
    });
    await pageGranted.promise;
    const blocked = await page.locks.query();
    expect(clientsOf(blocked.held)).toEqual(["page-client"]);
    expect(clientsOf(blocked.pending)).toEqual(["worker-client"]);
    holding.resolve();
    await pageLock;
    await workerRan.promise;
    expect(clientsOf((await page.locks.query()).held)).toEqual(["worker-client"]);
    workerHolding.resolve();
    await workerLock;
  });

  it("hides locks outside a secure context and rejects opaque or inactive documents", async () => {
    const global: Record<PropertyKey, unknown> = {};
    const navigator: object = {};
    const insecure = installWebLocks({
      global,
      navigator,
      AbortSignal,
      DOMException,
      isSecureContext: false,
      getOrigin: () => "https://example.test",
    });
    expect([insecure.locks, Reflect.get(global, "LockManager")]).toEqual([null, undefined]);
    for (const origin of ["", "null"]) {
      const opaque = createRealm({ origin });
      expect(await rejectionName(opaque.locks.query())).toBe("SecurityError");
    }
    const inactive = createRealm({ fullyActive: () => false });
    expect(await rejectionName(inactive.locks.request(uniqueName(), () => undefined))).toBe(
      "InvalidStateError",
    );
  });

  it("breaks a client's locks on teardown", async () => {
    const teardownOrigin = `https://${uniqueName("teardown")}.test`;
    const first = createRealm({ origin: teardownOrigin, clientId: "first" });
    const second = createRealm({ origin: teardownOrigin, clientId: "second" });
    const name = uniqueName();
    const held = first.locks.request(name, () => neverSettles());
    held.catch(() => undefined);
    const secondRan = deferred();
    second.locks.request(name, () => secondRan.resolve());
    await first.locks.query();
    first.handle.releaseClient();
    expect(await rejectionName(held)).toBe("AbortError");
    await secondRan.promise;
  });

  it("rejects a request past the pending limit and resets the origin table", async () => {
    const cap = createRealm();
    const capName = uniqueName();
    cap.locks.request(capName, () => neverSettles());
    await cap.locks.query();
    for (let index = 0; index < 4096; index += 1) cap.locks.request(capName, () => undefined);
    expect(await rejectionName(cap.locks.request(capName, () => undefined))).toBe(
      "QuotaExceededError",
    );
    cap.handle.reset();
    expect(isLock(await cap.locks.request(capName, (lock: unknown) => lock))).toBe(true);
  });
});
