// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";

import {
  installPermissionsCompat,
  type PermissionsCompatEnv,
} from "../../page-script/src/permissions-compat.ts";

interface PermissionsLike {
  query(permissionDesc?: unknown): Promise<PermissionStatusLike>;
}

interface PermissionStatusLike extends EventTarget {
  readonly state: "granted" | "denied" | "prompt";
  readonly name: string;
  onchange: unknown;
}

interface Realm {
  readonly handle: ReturnType<typeof installPermissionsCompat>;
  readonly navigator: { readonly permissions: PermissionsLike };
  readonly scope: Record<PropertyKey, unknown>;
}

function view<T extends object>(value: object): T {
  return value as T;
}

function createRealm(secure: boolean): Realm {
  class TestNavigator {}
  const navigator: object = new TestNavigator();
  const scope: Record<PropertyKey, unknown> = {};
  const env: PermissionsCompatEnv = {
    global: scope,
    navigator,
    navigatorProto: TestNavigator.prototype,
    EventTarget,
    isSecureContext: secure,
  };
  return {
    handle: installPermissionsCompat(env),
    navigator: view<{ readonly permissions: PermissionsLike }>(navigator),
    scope,
  };
}

function queryStatus(realm: Realm, name: string): Promise<PermissionStatusLike> {
  return realm.navigator.permissions.query({ name });
}

function methodOf(target: object, name: string): Function {
  const value = Reflect.get(target, name);
  if (typeof value !== "function") throw new Error(`${name} is not a function`);
  return value;
}

function accessorOf(target: object, name: string, kind: "get" | "set"): Function {
  const fn = Object.getOwnPropertyDescriptor(target, name)?.[kind];
  if (fn === undefined) throw new Error(`${name} has no ${kind}`);
  return fn;
}

const ALL_PERMISSIONS =
  "camera geolocation microphone notifications persistent-storage push accelerometer ambient-light-sensor background-fetch background-sync bluetooth gyroscope magnetometer midi nfc screen-wake-lock display-capture speaker-selection xr-spatial-tracking".split(
    " ",
  );

describe("Permissions compatibility", () => {
  it("exposes metadata, illegal constructors and SameObject navigator.permissions", () => {
    const realm = createRealm(true);
    const Permissions = realm.scope.Permissions as Function;
    const PermissionStatus = realm.scope.PermissionStatus as Function;
    expect(() => Reflect.construct(Permissions, [])).toThrow(TypeError);
    expect(() => Reflect.construct(PermissionStatus, [])).toThrow(TypeError);
    expect([Reflect.get(Permissions, "length"), Reflect.get(PermissionStatus, "length")]).toEqual([
      0, 0,
    ]);
    expect(Object.prototype.toString.call(Permissions.prototype)).toBe("[object Permissions]");
    expect(Object.prototype.toString.call(PermissionStatus.prototype)).toBe(
      "[object PermissionStatus]",
    );
    expect(methodOf(Permissions.prototype, "query")).toHaveProperty("length", 1);
    const permissions = realm.navigator.permissions;
    expect(realm.navigator.permissions).toBe(permissions);
    expect(Object.prototype.toString.call(permissions)).toBe("[object Permissions]");
  });

  it("rejects invalid descriptors and answers fixed states per name", async () => {
    const realm = createRealm(true);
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
    for (const name of ALL_PERMISSIONS) {
      const status = await queryStatus(realm, name);
      expect([status.name, status.state]).toEqual([name, "prompt"]);
      expect(status instanceof (realm.scope.PermissionStatus as Function)).toBe(true);
      expect(status instanceof EventTarget).toBe(true);
    }
    const insecure = createRealm(false);
    expect((await queryStatus(insecure, "notifications")).state).toBe("denied");
    expect((await queryStatus(insecure, "push")).state).toBe("denied");
    expect((await queryStatus(insecure, "geolocation")).state).toBe("prompt");
    expect(realm.handle.getPermissionState("geolocation")).toBe("prompt");
    realm.handle.reset();
  });

  it("brand-checks query and PermissionStatus members", async () => {
    const realm = createRealm(true);
    const Permissions = realm.scope.Permissions as Function;
    const PermissionStatus = realm.scope.PermissionStatus as Function;
    expect(() =>
      Reflect.apply(methodOf(Permissions.prototype, "query"), {}, [{ name: "geolocation" }]),
    ).toThrow(TypeError);
    const status = await queryStatus(realm, "geolocation");
    const prototype = PermissionStatus.prototype;
    for (const [name, kind] of [
      ["state", "get"],
      ["name", "get"],
      ["onchange", "get"],
      ["onchange", "set"],
    ] as const) {
      expect(() => Reflect.apply(accessorOf(prototype, name, kind), {}, [() => {}])).toThrow(
        TypeError,
      );
    }
    const handler = (): void => {};
    status.onchange = handler;
    expect(status.onchange).toBe(handler);
    status.onchange = null;
    expect(status.onchange).toBeNull();
    const handlerObject = {};
    status.onchange = handlerObject;
    expect(status.onchange).toBe(handlerObject);
    status.onchange = 42;
    expect(status.onchange).toBeNull();
  });
});
