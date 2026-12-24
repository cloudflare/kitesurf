// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs Permissions compatibility: descriptor-checked PermissionStatus queries that answer
// each known permission name with a fixed state.

import {
  constructInterface,
  defineAccessor,
  defineGlobal,
  defineMethod,
  defineStateGetter,
  makeInterface,
  stateOf,
} from "@kitesurf/dom-shim/idl-install";

export type PermissionStateValue = "granted" | "denied" | "prompt";

export interface PermissionsCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly navigatorProto?: object;
  // The realm's EventTarget: the page shim's, not the host's generic type.
  readonly EventTarget: { new (): EventTarget; readonly prototype: EventTarget };
  readonly isSecureContext: boolean | (() => boolean);
}

// Core, at-risk, and extended standard permission names. Unknown names reject from query().
const KNOWN_PERMISSIONS: ReadonlySet<string> = new Set(
  (
    "camera geolocation microphone notifications persistent-storage push accelerometer " +
    "ambient-light-sensor background-fetch background-sync bluetooth gyroscope magnetometer " +
    "midi nfc screen-wake-lock display-capture speaker-selection xr-spatial-tracking " +
    "clipboard-read clipboard-write storage-access top-level-storage-access window-management " +
    "local-fonts idle-detection compute-pressure captured-surface-control " +
    "periodic-background-sync payment-handler"
  ).split(" "),
);

type StatusRecord = { name: string; state: PermissionStateValue; onchange: unknown };

const statusRecords = new WeakMap<object, StatusRecord>();

export function installPermissionsCompat(env: PermissionsCompatEnv): {
  readonly getPermissionState: (name: string) => PermissionStateValue;
  reset(): void;
} {
  const isSecure = (): boolean =>
    typeof env.isSecureContext === "function" ? env.isSecureContext() : env.isSecureContext;
  const defaultState = (name: string): PermissionStateValue =>
    !isSecure() && (name === "notifications" || name === "push") ? "denied" : "prompt";

  const PermissionStatus = makeInterface(
    "PermissionStatus",
    (newTarget) => Reflect.construct(env.EventTarget, [], newTarget),
    env.EventTarget,
  );
  const proto = PermissionStatus.prototype;
  for (const name of ["addEventListener", "removeEventListener"] as const) {
    defineMethod(
      proto,
      name,
      function (this: unknown, ...args: unknown[]): void {
        stateOf(statusRecords, this);
        Reflect.apply(env.EventTarget.prototype[name] as Function, this, args);
      },
      3,
    );
  }
  defineStateGetter(proto, "state", statusRecords, (state) => state.state);
  defineStateGetter(proto, "name", statusRecords, (state) => state.name);
  defineAccessor(
    proto,
    "onchange",
    function (this: unknown): unknown {
      return stateOf(statusRecords, this).onchange;
    },
    function (this: unknown, value: unknown): void {
      const record = stateOf(statusRecords, this);
      record.onchange =
        value !== null && (typeof value === "object" || typeof value === "function") ? value : null;
    },
  );
  const createStatus = (name: string): object => {
    const instance = constructInterface(PermissionStatus);
    statusRecords.set(instance, { name, state: defaultState(name), onchange: null });
    return instance;
  };

  const rejectQuery = (reason: string): Promise<never> =>
    Promise.reject(new TypeError(`Failed to execute 'query' on 'Permissions': ${reason}`));
  const queryPermission = (permissionDesc: unknown, argumentCount: number): Promise<object> => {
    if (argumentCount < 1) return rejectQuery("1 argument required, but only 0 present.");
    if (permissionDesc === null || typeof permissionDesc !== "object") {
      return rejectQuery("The provided value is not of type 'PermissionDescriptor'.");
    }
    const rawName: unknown = Reflect.get(permissionDesc, "name");
    if (rawName === undefined) {
      return rejectQuery(
        "Failed to read the 'name' property from 'PermissionDescriptor': Required member is undefined.",
      );
    }
    const name = String(rawName);
    if (!KNOWN_PERMISSIONS.has(name)) {
      return rejectQuery(
        `The provided value '${name}' is not a valid enum value of type PermissionName.`,
      );
    }
    if (name === "push") {
      const userVisibleOnly: unknown = Reflect.get(permissionDesc, "userVisibleOnly");
      if (userVisibleOnly !== undefined && typeof userVisibleOnly !== "boolean") {
        return rejectQuery("The provided value for 'userVisibleOnly' is not of type 'boolean'.");
      }
    }
    return Promise.resolve(createStatus(name));
  };

  const permissionInstances = new WeakSet<object>();
  const Permissions = makeInterface("Permissions");
  defineMethod(
    Permissions.prototype,
    "query",
    function query(this: unknown, permissionDesc?: unknown): Promise<object> {
      if (this === null || typeof this !== "object" || !permissionInstances.has(this))
        throw new TypeError("Illegal invocation");
      return queryPermission(permissionDesc, arguments.length);
    },
    1,
  );

  const navigatorPermissions = new WeakMap<object, object>();
  const permissionsInstance = constructInterface(Permissions);
  permissionInstances.add(permissionsInstance);
  navigatorPermissions.set(env.navigator, permissionsInstance);
  const navProto = env.navigatorProto ?? Object.getPrototypeOf(env.navigator);
  if (navProto !== null) {
    defineAccessor(navProto, "permissions", function (this: unknown): object {
      if (
        this === null ||
        typeof this !== "object" ||
        !Object.prototype.isPrototypeOf.call(navProto, this)
      )
        throw new TypeError("Illegal invocation");
      let existing = navigatorPermissions.get(this);
      if (existing === undefined) {
        existing = constructInterface(Permissions);
        permissionInstances.add(existing);
        navigatorPermissions.set(this, existing);
      }
      return existing;
    });
  }

  defineGlobal(env.global, "Permissions", Permissions);
  defineGlobal(env.global, "PermissionStatus", PermissionStatus);

  return {
    getPermissionState: defaultState,
    reset(): void {},
  };
}
