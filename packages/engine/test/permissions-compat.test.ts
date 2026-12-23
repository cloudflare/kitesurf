// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Permissions and Notifications compatibility: query descriptors, the PermissionStatus event
// model, Notification construction and lifecycle, worker-realm gating, and store bounds. The
// page-script module is self-contained, so it loads directly under engine's strict tsconfig.

import { beforeEach, describe, expect, it } from "vitest";

import {
  installPermissionsCompat,
  resetPermissionsStore,
} from "../../page-script/src/permissions-compat.ts";
import type {
  PermissionsCompatEnv,
  PermissionsCompatHandle,
  PermissionsEventTargetLike,
  PermissionStateValue,
} from "../../page-script/src/permissions-compat.ts";

interface ListenerRecord {
  readonly listener: Function;
  readonly once: boolean;
}

// workerd's native EventTarget invokes an `on<type>` property itself, which would double-fire the
// compat handler wrappers. The page realm supplies dom-shim's EventTarget, which does not, so the
// test realm uses this listener list instead.
class TestEventTarget implements PermissionsEventTargetLike {
  #listeners = new Map<string, ListenerRecord[]>();

  addEventListener(type: string, listener: unknown, options?: unknown): void {
    if (typeof listener !== "function") return;
    const once =
      options !== null && typeof options === "object" && Reflect.get(options, "once") === true;
    const record: ListenerRecord = { listener, once };
    const records = this.#listeners.get(type);
    if (records === undefined) this.#listeners.set(type, [record]);
    else records.push(record);
  }

  removeEventListener(type: string, listener: unknown): void {
    const records = this.#listeners.get(type);
    if (records === undefined) return;
    this.#listeners.set(
      type,
      records.filter((record) => record.listener !== listener),
    );
  }

  dispatchEvent(event: unknown): boolean {
    if (event === null || typeof event !== "object") return true;
    const type = String(Reflect.get(event, "type"));
    const records = this.#listeners.get(type);
    if (records === undefined) return true;
    for (const record of records.slice()) {
      if (record.once) this.removeEventListener(type, record.listener);
      Reflect.apply(record.listener, this, [event]);
    }
    return true;
  }
}

interface TaskQueue {
  queueTask(task: () => void): void;
  flush(): void;
}

function createTaskQueue(): TaskQueue {
  const tasks: Array<() => void> = [];
  return {
    queueTask(task: () => void): void {
      tasks.push(task);
    },
    flush(): void {
      while (tasks.length > 0) {
        const task = tasks.shift();
        if (task !== undefined) task();
      }
    },
  };
}

interface PermissionsLike {
  query(permissionDesc?: unknown): Promise<PermissionStatusLike>;
}

interface PermissionStatusLike extends PermissionsEventTargetLike {
  readonly state: PermissionStateValue;
  readonly name: string;
  onchange: unknown;
}

interface NavigatorLike {
  readonly permissions: PermissionsLike;
}

interface NotificationLike extends PermissionsEventTargetLike {
  readonly title: string;
  readonly dir: string;
  readonly lang: string;
  readonly body: string;
  readonly navigate: string;
  readonly tag: string;
  readonly image: string;
  readonly icon: string;
  readonly badge: string;
  readonly timestamp: number;
  readonly renotify: boolean;
  readonly silent: boolean | null;
  readonly requireInteraction: boolean;
  readonly data: unknown;
  readonly actions: readonly Readonly<Record<string, string>>[];
  onclick: unknown;
  onshow: unknown;
  onerror: unknown;
  onclose: unknown;
  close(): void;
}

interface RealmOptions {
  readonly origin: string;
  readonly secure: boolean;
  readonly realm?: "window" | "worker";
  readonly baseUrl?: string;
  readonly initialPermissions?: Readonly<Record<string, PermissionStateValue>>;
}

interface Realm {
  readonly handle: PermissionsCompatHandle;
  readonly navigator: NavigatorLike;
  readonly queue: TaskQueue;
  readonly scope: Record<PropertyKey, unknown>;
}

function createRealm(options: RealmOptions): Realm {
  class TestNavigator {}
  const navigator: object = new TestNavigator();
  const scope: Record<PropertyKey, unknown> = {};
  const queue = createTaskQueue();
  const env: PermissionsCompatEnv = {
    global: scope,
    navigator,
    navigatorProto: TestNavigator.prototype,
    realm: options.realm ?? "window",
    EventTarget: TestEventTarget,
    Event: Event,
    isSecureContext: options.secure,
    getOrigin: () => options.origin,
    getBaseUrl: () => options.baseUrl ?? "https://example.test/",
    queueTask: queue.queueTask,
    initialPermissions: options.initialPermissions,
  };
  const handle = installPermissionsCompat(env);
  return { handle, navigator: navigator as NavigatorLike, queue, scope };
}

function queryStatus(realm: Realm, name: string): Promise<PermissionStatusLike> {
  return realm.navigator.permissions.query({ name });
}

function constructNotification(realm: Realm, args: unknown[]): NotificationLike {
  return Reflect.construct(realm.handle.Notification, args) as NotificationLike;
}

function statusPrototypeOf(realm: Realm): object {
  return realm.handle.PermissionStatus.prototype;
}

function methodOf(target: object, name: string): Function {
  const value = Reflect.get(target, name);
  if (typeof value !== "function") throw new Error(`${name} is not a function`);
  return value;
}

function getterOf(target: object, name: string): Function {
  const descriptor = Object.getOwnPropertyDescriptor(target, name);
  const getter = descriptor?.get;
  if (getter === undefined) throw new Error(`${name} has no getter`);
  return getter;
}

function setterOf(target: object, name: string): Function {
  const descriptor = Object.getOwnPropertyDescriptor(target, name);
  const setter = descriptor?.set;
  if (setter === undefined) throw new Error(`${name} has no setter`);
  return setter;
}

function staticOf(realm: Realm, name: string): unknown {
  return Reflect.get(realm.handle.Notification, name);
}

const ALL_PERMISSIONS = [
  "camera",
  "geolocation",
  "microphone",
  "notifications",
  "persistent-storage",
  "push",
  "accelerometer",
  "ambient-light-sensor",
  "background-fetch",
  "background-sync",
  "bluetooth",
  "gyroscope",
  "magnetometer",
  "midi",
  "nfc",
  "screen-wake-lock",
  "display-capture",
  "speaker-selection",
  "xr-spatial-tracking",
] as const;

beforeEach(() => {
  resetPermissionsStore();
});

describe("Permissions interfaces", () => {
  it("exposes illegal constructors, interface metadata, and tags", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    expect(() => Reflect.construct(realm.handle.Permissions, [])).toThrow(TypeError);
    expect(() => Reflect.construct(realm.handle.PermissionStatus, [])).toThrow(TypeError);
    expect(Reflect.get(realm.handle.Permissions, "length")).toBe(0);
    expect(Reflect.get(realm.handle.PermissionStatus, "length")).toBe(0);
    expect(Reflect.get(realm.handle.Notification, "length")).toBe(1);
    expect(Object.prototype.toString.call(realm.handle.Permissions.prototype)).toBe(
      "[object Permissions]",
    );
    expect(Object.prototype.toString.call(statusPrototypeOf(realm))).toBe(
      "[object PermissionStatus]",
    );
    expect(methodOf(realm.handle.Permissions.prototype, "query")).toHaveProperty("length", 1);
  });

  it("returns the same Permissions object for navigator.permissions", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const permissions = realm.navigator.permissions;
    expect(realm.navigator.permissions).toBe(permissions);
    expect(permissions).toBe(realm.handle.permissions);
    expect(Object.prototype.toString.call(permissions)).toBe("[object Permissions]");
  });

  it("rejects invalid query descriptors with TypeError", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const permissions = realm.navigator.permissions;
    await expect(permissions.query()).rejects.toBeInstanceOf(TypeError);
    await expect(permissions.query(null)).rejects.toBeInstanceOf(TypeError);
    await expect(permissions.query({})).rejects.toBeInstanceOf(TypeError);
    await expect(permissions.query({ name: "not-a-real-permission" })).rejects.toBeInstanceOf(
      TypeError,
    );
    await expect(
      permissions.query({ name: "push", userVisibleOnly: "yes" }),
    ).rejects.toBeInstanceOf(TypeError);
  });

  it("resolves every known permission to a PermissionStatus", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    for (const name of ALL_PERMISSIONS) {
      const status = await queryStatus(realm, name);
      expect(status.name).toBe(name);
      expect(status.state).toBe("prompt");
      expect(status instanceof realm.handle.PermissionStatus).toBe(true);
      expect(status instanceof TestEventTarget).toBe(true);
    }
  });

  it("brand-checks query and PermissionStatus accessors", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const query = methodOf(realm.handle.Permissions.prototype, "query");
    expect(() => Reflect.apply(query, {}, [{ name: "geolocation" }])).toThrow(TypeError);

    const status = await queryStatus(realm, "geolocation");
    const prototype = statusPrototypeOf(realm);
    expect(() => Reflect.apply(getterOf(prototype, "state"), {}, [])).toThrow(TypeError);
    expect(() => Reflect.apply(getterOf(prototype, "name"), {}, [])).toThrow(TypeError);
    expect(() => Reflect.apply(getterOf(prototype, "onchange"), {}, [])).toThrow(TypeError);
    expect(() => Reflect.apply(setterOf(prototype, "onchange"), {}, [() => {}])).toThrow(TypeError);
    expect(status.state).toBe("prompt");
    expect(status.name).toBe("geolocation");
  });

  it("reads and writes the store through the handle", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    expect(realm.handle.getPermissionState("geolocation")).toBe("prompt");
    realm.handle.setPermissionState("geolocation", "denied");
    expect(realm.handle.getPermissionState("geolocation")).toBe("denied");
    expect(() => realm.handle.getPermissionState("bogus")).toThrow(TypeError);
    expect(() => realm.handle.setPermissionState("bogus", "granted")).toThrow(TypeError);
  });

  it("applies initial permission overrides", () => {
    const realm = createRealm({
      origin: "https://a.test",
      secure: true,
      initialPermissions: { notifications: "granted", geolocation: "denied" },
    });
    expect(realm.handle.getPermissionState("notifications")).toBe("granted");
    expect(realm.handle.getPermissionState("geolocation")).toBe("denied");
  });
});

describe("PermissionStatus change events", () => {
  it("fires addEventListener and onchange handlers in registration order", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const status = await queryStatus(realm, "geolocation");
    const order: string[] = [];
    status.addEventListener("change", () => order.push("listener"));
    status.onchange = () => order.push("handler");
    realm.handle.setPermissionState("geolocation", "granted");
    realm.queue.flush();
    expect(order).toEqual(["listener", "handler"]);
    expect(status.state).toBe("granted");
  });

  it("fires once per real transition and never for a no-op", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const status = await queryStatus(realm, "geolocation");
    let changes = 0;
    status.addEventListener("change", () => {
      changes += 1;
    });
    realm.handle.setPermissionState("geolocation", "granted");
    realm.queue.flush();
    expect(changes).toBe(1);
    expect(status.state).toBe("granted");
    realm.handle.setPermissionState("geolocation", "denied");
    realm.queue.flush();
    expect(changes).toBe(2);
    expect(status.state).toBe("denied");
    realm.handle.setPermissionState("geolocation", "denied");
    realm.queue.flush();
    expect(changes).toBe(2);
  });

  it("notifies every status created for the same permission", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const statusA = await queryStatus(realm, "geolocation");
    const statusB = await queryStatus(realm, "geolocation");
    const seen: string[] = [];
    statusA.addEventListener("change", () => seen.push("a"));
    statusB.addEventListener("change", () => seen.push("b"));
    realm.handle.setPermissionState("geolocation", "granted");
    realm.queue.flush();
    expect(seen).toEqual(["a", "b"]);
    expect(statusA.state).toBe("granted");
    expect(statusB.state).toBe("granted");
  });

  it("detaches a null handler and stores a non-callable object", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const status = await queryStatus(realm, "geolocation");
    const seen: string[] = [];
    status.onchange = () => seen.push("handler");
    expect(status.onchange).toBeInstanceOf(Function);
    status.onchange = null;
    expect(status.onchange).toBeNull();
    realm.handle.setPermissionState("geolocation", "granted");
    realm.queue.flush();
    expect(seen).toEqual([]);

    const handlerObject = {};
    status.onchange = handlerObject;
    expect(status.onchange).toBe(handlerObject);
    expect(() => {
      realm.handle.setPermissionState("geolocation", "denied");
      realm.queue.flush();
    }).not.toThrow();

    status.onchange = 42;
    expect(status.onchange).toBeNull();
  });
});

describe("Notification interface and constructor", () => {
  it("reports interface metadata and dictionary defaults", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const notification = constructNotification(realm, ["hello"]);
    expect(notification instanceof realm.handle.Notification).toBe(true);
    expect(notification instanceof TestEventTarget).toBe(true);
    expect(Object.prototype.toString.call(notification)).toBe("[object Notification]");
    expect(notification.title).toBe("hello");
    expect(notification.dir).toBe("auto");
    expect(notification.lang).toBe("");
    expect(notification.body).toBe("");
    expect(notification.tag).toBe("");
    expect(notification.icon).toBe("");
    expect(notification.badge).toBe("");
    expect(notification.image).toBe("");
    expect(notification.navigate).toBe("");
    expect(notification.silent).toBeNull();
    expect(notification.renotify).toBe(false);
    expect(notification.requireInteraction).toBe(false);
    expect(typeof notification.timestamp).toBe("number");
    expect(notification.data).toBeNull();
    expect(notification.actions).toEqual([]);
    expect(staticOf(realm, "maxActions")).toBe(2);
    expect(staticOf(realm, "permission")).toBe("default");
  });

  it("throws for a missing title and invalid dictionary members", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    expect(() => constructNotification(realm, [])).toThrow(TypeError);
    expect(() => constructNotification(realm, ["t", { dir: "sideways" }])).toThrow(TypeError);
    expect(() => constructNotification(realm, ["t", { renotify: true, tag: "" }])).toThrow(
      TypeError,
    );
    expect(() => constructNotification(realm, ["t", { icon: "http://[" }])).toThrow(TypeError);
    expect(() => constructNotification(realm, ["t", { actions: [{ action: "a" }] }])).toThrow(
      TypeError,
    );
  });

  it("normalizes the nullable silent member", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    expect(constructNotification(realm, ["a"]).silent).toBeNull();
    for (const silent of [null, undefined]) {
      expect(constructNotification(realm, ["a", { silent }]).silent).toBeNull();
    }
    for (const silent of [true, 1, "x", {}, []]) {
      expect(constructNotification(realm, ["a", { silent }]).silent).toBe(true);
    }
    for (const silent of [false, 0, "", Number.NaN]) {
      expect(constructNotification(realm, ["a", { silent }]).silent).toBe(false);
    }
  });

  it("clones data and freezes a truncated actions array", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const input = { nested: { value: 1 } };
    const notification = constructNotification(realm, ["a", { data: input }]);
    expect(notification.data).not.toBe(input);
    expect(notification.data).toEqual(input);
    expect(notification.data).toBe(notification.data);

    const actions = [
      { action: "first", title: "First", icon: "icon.png" },
      { action: "second", title: "Second" },
      { action: "third", title: "Third" },
    ];
    const withActions = constructNotification(realm, ["a", { actions }]);
    expect(withActions.actions).toHaveLength(2);
    expect(withActions.actions).toBe(withActions.actions);
    expect(Object.isFrozen(withActions.actions)).toBe(true);
    const first = withActions.actions[0];
    if (first === undefined) throw new Error("missing first action");
    expect(Object.isFrozen(first)).toBe(true);
    expect(first).toEqual({ action: "first", title: "First", icon: "icon.png" });
  });

  it("resolves URL attributes against the base URL", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const notification = constructNotification(realm, [
      "a",
      {
        icon: "icon.png",
        badge: "/badge.png",
        image: "https://cdn.test/image.png",
        navigate: "page.html",
      },
    ]);
    expect(notification.icon).toBe("https://example.test/icon.png");
    expect(notification.badge).toBe("https://example.test/badge.png");
    expect(notification.image).toBe("https://cdn.test/image.png");
    expect(notification.navigate).toBe("https://example.test/page.html");
  });

  it("exposes enumerable event handler attributes", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    for (const name of ["onclick", "onshow", "onerror", "onclose"]) {
      const descriptor = Object.getOwnPropertyDescriptor(realm.handle.Notification.prototype, name);
      expect(descriptor?.enumerable).toBe(true);
      expect(descriptor?.get).toBeInstanceOf(Function);
      expect(descriptor?.set).toBeInstanceOf(Function);
    }
  });
});

describe("Notification lifecycle and permission interaction", () => {
  it("fires show then close when notifications are granted", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    realm.handle.setPermissionState("notifications", "granted");
    const events: string[] = [];
    const notification = constructNotification(realm, ["hello"]);
    notification.onshow = (event: unknown) => {
      events.push(`show:${Object.prototype.toString.call(event)}`);
    };
    notification.onclose = (event: unknown) => {
      events.push(`close:${Object.prototype.toString.call(event)}`);
    };
    realm.queue.flush();
    expect(events).toEqual(["show:[object Event]"]);
    notification.close();
    realm.queue.flush();
    expect(events).toEqual(["show:[object Event]", "close:[object Event]"]);
    notification.close();
    realm.queue.flush();
    expect(events).toHaveLength(2);
  });

  it("suppresses show when closed immediately after construction", () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    realm.handle.setPermissionState("notifications", "granted");
    const events: string[] = [];
    const notification = constructNotification(realm, ["hello"]);
    notification.onshow = () => events.push("show");
    notification.onerror = () => events.push("error");
    notification.onclose = () => events.push("close");
    notification.close();
    realm.queue.flush();
    expect(events).toEqual(["close"]);
  });

  it("denies notifications in a non-secure context", async () => {
    const realm = createRealm({ origin: "http://a.test", secure: false });
    expect(staticOf(realm, "permission")).toBe("denied");

    const requestPermission = Reflect.get(realm.handle.Notification, "requestPermission");
    expect(typeof requestPermission).toBe("function");
    const callbackValues: string[] = [];
    const result = Reflect.apply(requestPermission, realm.handle.Notification, [
      (value: string) => callbackValues.push(value),
    ]);
    realm.queue.flush();
    await expect(result).resolves.toBe("denied");
    expect(callbackValues).toEqual(["denied"]);

    const throwing = Reflect.apply(requestPermission, realm.handle.Notification, [
      () => {
        throw new Error("callback failure");
      },
    ]);
    realm.queue.flush();
    await expect(throwing).resolves.toBe("denied");

    const events: string[] = [];
    const notification = constructNotification(realm, ["hello"]);
    notification.onerror = () => events.push("error");
    realm.queue.flush();
    expect(events).toEqual(["error"]);

    const status = await queryStatus(realm, "notifications");
    expect(status.state).toBe("denied");
  });
});

describe("Negative controls and bounds", () => {
  it("omits requestPermission in a worker realm", async () => {
    const realm = createRealm({ origin: "https://worker.test", secure: true, realm: "worker" });
    expect("requestPermission" in realm.handle.Notification).toBe(false);
    expect(staticOf(realm, "permission")).toBe("default");
    expect(staticOf(realm, "maxActions")).toBe(2);
    const notification = constructNotification(realm, ["hello"]);
    expect(notification.title).toBe("hello");
    const status = await queryStatus(realm, "geolocation");
    expect(status.name).toBe("geolocation");
    expect(realm.navigator.permissions).toBe(realm.handle.permissions);
  });

  it("isolates permission changes per origin", async () => {
    const realmA = createRealm({ origin: "https://a.test", secure: true });
    const realmB = createRealm({ origin: "https://b.test", secure: true });
    const statusA = await queryStatus(realmA, "geolocation");
    const statusB = await queryStatus(realmB, "geolocation");
    const seen: string[] = [];
    statusA.addEventListener("change", () => seen.push("a"));
    statusB.addEventListener("change", () => seen.push("b"));
    realmA.handle.setPermissionState("geolocation", "granted");
    realmA.queue.flush();
    realmB.queue.flush();
    expect(seen).toEqual(["a"]);
    expect(statusA.state).toBe("granted");
    expect(statusB.state).toBe("prompt");
  });

  it("bounds status subscribers per origin", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    const statuses: PermissionStatusLike[] = [];
    for (let index = 0; index < 300; index += 1) {
      statuses.push(await queryStatus(realm, "geolocation"));
    }
    const fired = new Set<number>();
    statuses.forEach((status, index) => {
      status.addEventListener("change", () => fired.add(index));
    });
    realm.handle.setPermissionState("geolocation", "granted");
    realm.queue.flush();
    expect(fired.size).toBe(256);
    expect(fired.has(0)).toBe(false);
    expect(fired.has(299)).toBe(true);
  });

  it("clears subscribers and active notifications on reset", async () => {
    const realm = createRealm({ origin: "https://a.test", secure: true });
    realm.handle.setPermissionState("notifications", "granted");
    const status = await queryStatus(realm, "geolocation");
    const events: string[] = [];
    status.addEventListener("change", () => events.push("change"));
    const notification = constructNotification(realm, ["hello"]);
    notification.onshow = () => events.push("show");
    notification.onerror = () => events.push("error");
    realm.handle.reset();
    realm.queue.flush();
    expect(events).toEqual([]);
    realm.handle.setPermissionState("geolocation", "granted");
    realm.queue.flush();
    expect(events).toEqual([]);
  });
});
