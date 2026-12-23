// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs Permissions and Notifications compatibility: descriptor-checked PermissionStatus
// queries, a bounded per-origin permission store with change events, and the Notification
// constructor, attributes, and async show/error/close lifecycle.

export type PermissionStateValue = "granted" | "denied" | "prompt";
export type NotificationPermissionValue = "default" | "denied" | "granted";
export type NotificationDirectionValue = "auto" | "ltr" | "rtl";

export interface PermissionsEventTargetLike {
  addEventListener(type: string, listener: unknown, options?: unknown): void;
  removeEventListener(type: string, listener: unknown, options?: unknown): void;
  dispatchEvent(event: unknown): boolean;
}

export interface PermissionsEventLike {
  readonly type: string;
  preventDefault(): void;
}

export interface PermissionsCompatEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly navigatorProto?: object;
  readonly realm?: "window" | "worker";
  readonly EventTarget: {
    new (): PermissionsEventTargetLike;
    readonly prototype: PermissionsEventTargetLike;
  };
  readonly Event: {
    new (type: string, init?: { bubbles?: boolean; cancelable?: boolean }): PermissionsEventLike;
    readonly prototype: PermissionsEventLike;
  };
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly isSecureContext: boolean | (() => boolean);
  readonly getOrigin?: () => string;
  readonly getBaseUrl?: () => string;
  readonly queueTask?: (task: () => void) => void;
  readonly cloneData?: (value: unknown) => unknown;
  /** Optional initial overrides (e.g. from CDP Browser.setPermission). */
  readonly initialPermissions?: Readonly<Record<string, PermissionStateValue>>;
}

export interface PermissionsCompatHandle {
  readonly Permissions: Function;
  readonly PermissionStatus: Function;
  readonly Notification: Function;
  readonly permissions: object;
  getPermissionState(name: string): PermissionStateValue;
  setPermissionState(name: string, state: PermissionStateValue): void;
  reset(): void;
}

// Core, at-risk, and extended standard permission names. Unknown names reject from query().
const KNOWN_PERMISSIONS: ReadonlySet<string> = new Set([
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
  "clipboard-read",
  "clipboard-write",
  "storage-access",
  "top-level-storage-access",
  "window-management",
  "local-fonts",
  "idle-detection",
  "compute-pressure",
  "captured-surface-control",
  "periodic-background-sync",
  "payment-handler",
]);

const MAX_PERMISSION_ORIGINS = 64;
const MAX_STATUS_SUBSCRIBERS_PER_ORIGIN = 256;
const MAX_ACTIVE_NOTIFICATIONS_PER_ORIGIN = 64;
const MAX_NOTIFICATION_ACTIONS = 2;

const INSTALL_TOKEN = Symbol("kitesurf.permissionsCompat");

interface EventHandlerRecord {
  readonly target: PermissionsEventTargetLike;
}

interface HandlerSlot {
  fn: unknown;
  readonly wrapper: (event: PermissionsEventLike) => void;
}

interface OriginRecord {
  readonly states: Map<string, PermissionStateValue>;
  readonly entries: Set<StatusRecord>;
  readonly idle: Set<StatusRecord>;
  readonly notifications: Map<string, NotificationRecord>;
}

interface StatusRecord {
  readonly target: PermissionsEventTargetLike;
  readonly name: string;
  readonly origin: OriginRecord;
  readonly listeners: Map<string, Set<unknown>>;
  state: PermissionStateValue;
  listenerCount: number;
}

interface NotificationRecord extends EventHandlerRecord {
  readonly origin: OriginRecord;
  readonly title: string;
  readonly dir: NotificationDirectionValue;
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
  closed: boolean;
  shown: boolean;
  activeKey: string | null;
}

const origins = new Map<string, OriginRecord>();
const statusRecords = new WeakMap<object, StatusRecord>();
const notificationRecords = new WeakMap<object, NotificationRecord>();
const statusHandlerSlots = new WeakMap<object, Map<string, HandlerSlot>>();
const notificationHandlerSlots = new WeakMap<object, Map<string, HandlerSlot>>();
const EMPTY_ACTIONS: readonly Readonly<Record<string, string>>[] = Object.freeze([]);
const NativeURL = URL;

let notificationKeySeed = 0;

function toDOMString(value: unknown): string {
  if (typeof value === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return String(value);
}

function requireDictionary(options: unknown, interfaceName: string): object | null {
  if (options === undefined || options === null) return null;
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError(
      `Failed to construct '${interfaceName}': The provided value is not of type '${interfaceName}Options'.`,
    );
  }
  return options;
}

function readOptionalString(dictionary: object | null, key: string): string {
  if (dictionary === null) return "";
  const raw = Reflect.get(dictionary, key);
  return raw === undefined || raw === null ? "" : toDOMString(raw);
}

function readDirection(dictionary: object | null): NotificationDirectionValue {
  if (dictionary === null) return "auto";
  const raw = Reflect.get(dictionary, "dir");
  if (raw === undefined) return "auto";
  const dir = toDOMString(raw);
  if (dir === "auto" || dir === "ltr" || dir === "rtl") return dir;
  throw new TypeError(
    `Failed to construct 'Notification': The provided value '${dir}' is not a valid enum value of type NotificationDirection.`,
  );
}

function readTimestamp(dictionary: object | null): number {
  if (dictionary === null) return Date.now();
  const raw = Reflect.get(dictionary, "timestamp");
  if (raw === undefined) return Date.now();
  const numeric = Number(raw);
  if (!Number.isFinite(numeric) || numeric === 0) return 0;
  return Math.trunc(numeric);
}

function convertAction(item: unknown): Readonly<Record<string, string>> {
  if (item === null || (typeof item !== "object" && typeof item !== "function")) {
    throw new TypeError("Failed to construct 'Notification': NotificationAction is not an object.");
  }
  const rawAction = Reflect.get(item, "action");
  const rawTitle = Reflect.get(item, "title");
  if (rawAction === undefined) {
    throw new TypeError(
      "Failed to construct 'Notification': Required member 'action' is undefined.",
    );
  }
  if (rawTitle === undefined) {
    throw new TypeError(
      "Failed to construct 'Notification': Required member 'title' is undefined.",
    );
  }
  const action: Record<string, string> = {
    action: toDOMString(rawAction),
    title: toDOMString(rawTitle),
  };
  const rawIcon = Reflect.get(item, "icon");
  if (rawIcon !== undefined) action.icon = toDOMString(rawIcon);
  const rawNavigate = Reflect.get(item, "navigate");
  if (rawNavigate !== undefined) action.navigate = toDOMString(rawNavigate);
  return Object.freeze(action);
}

function readActions(dictionary: object | null): readonly Readonly<Record<string, string>>[] {
  if (dictionary === null) return EMPTY_ACTIONS;
  const raw = Reflect.get(dictionary, "actions");
  if (raw === undefined) return EMPTY_ACTIONS;
  if (raw === null) {
    throw new TypeError("Failed to construct 'Notification': 'actions' is not iterable.");
  }
  const iteratorMethod = Reflect.get(raw, Symbol.iterator);
  if (typeof iteratorMethod !== "function") {
    throw new TypeError("Failed to construct 'Notification': 'actions' is not iterable.");
  }
  const iterator = Reflect.apply(iteratorMethod, raw, []);
  if (iterator === null || typeof iterator !== "object") {
    throw new TypeError("Failed to construct 'Notification': 'actions' iterator is not an object.");
  }
  const next = Reflect.get(iterator, "next");
  if (typeof next !== "function") {
    throw new TypeError("Failed to construct 'Notification': 'actions' iterator has no next.");
  }
  const actions: Readonly<Record<string, string>>[] = [];
  for (;;) {
    const step = Reflect.apply(next, iterator, []);
    if (step === null || typeof step !== "object") {
      throw new TypeError(
        "Failed to construct 'Notification': 'actions' iterator result is not an object.",
      );
    }
    if (Reflect.get(step, "done") === true) break;
    const converted = convertAction(Reflect.get(step, "value"));
    if (actions.length < MAX_NOTIFICATION_ACTIONS) actions.push(converted);
  }
  return Object.freeze(actions);
}

function dispatchEvent(target: PermissionsEventTargetLike, event: PermissionsEventLike): boolean {
  return target.dispatchEvent(event);
}

function brandedRecord<T>(value: unknown, records: WeakMap<object, T>): T {
  if (value === null || (typeof value !== "object" && typeof value !== "function")) {
    throw new TypeError("Illegal invocation");
  }
  const record = records.get(value);
  if (record === undefined) throw new TypeError("Illegal invocation");
  return record;
}

function statusRecordOf(value: unknown): StatusRecord {
  return brandedRecord(value, statusRecords);
}

function notificationRecordOf(value: unknown): NotificationRecord {
  return brandedRecord(value, notificationRecords);
}

function captureFlag(options: unknown): boolean {
  if (typeof options === "boolean") return options;
  if (options === null || typeof options !== "object") return false;
  return Reflect.get(options, "capture") === true;
}

function listenerKey(type: string, options: unknown): string {
  return `${captureFlag(options) ? "1" : "0"}:${type}`;
}

// IDL event handler attributes add one listener on the first non-null assignment, so dispatch
// keeps registration order with addEventListener calls. [LegacyTreatNonObjectAsNull] keeps a
// non-callable object in the slot; it does nothing when the event fires.
function defineEventHandlerAttribute<T extends EventHandlerRecord>(
  prototype: object,
  records: WeakMap<object, T>,
  slotsByTarget: WeakMap<object, Map<string, HandlerSlot>>,
  type: string,
): void {
  Object.defineProperty(prototype, `on${type}`, {
    configurable: true,
    enumerable: true,
    get(this: unknown): unknown {
      const record = brandedRecord(this, records);
      return slotsByTarget.get(record.target)?.get(type)?.fn ?? null;
    },
    set(this: unknown, value: unknown): void {
      const record = brandedRecord(this, records);
      const target = record.target;
      let slots = slotsByTarget.get(target);
      const slot = slots?.get(type);
      if (value === null || (typeof value !== "object" && typeof value !== "function")) {
        if (slot !== undefined && slots !== undefined) {
          slots.delete(type);
          target.removeEventListener(type, slot.wrapper);
        }
        return;
      }
      if (slot !== undefined) {
        slot.fn = value;
        return;
      }
      if (slots === undefined) {
        slots = new Map();
        slotsByTarget.set(target, slots);
      }
      const wrapper = (event: PermissionsEventLike): void => {
        const current = slotsByTarget.get(target)?.get(type);
        if (current === undefined || typeof current.fn !== "function") return;
        if (Reflect.apply(current.fn, target, [event]) === false) event.preventDefault();
      };
      slots.set(type, { fn: value, wrapper });
      target.addEventListener(type, wrapper);
    },
  });
}

function firstOther<T>(values: Iterable<T>, exclude: T): T | undefined {
  for (const value of values) if (value !== exclude) return value;
  return undefined;
}

function addSubscriber(origin: OriginRecord, status: StatusRecord): void {
  origin.entries.add(status);
  origin.idle.add(status);
  if (origin.entries.size <= MAX_STATUS_SUBSCRIBERS_PER_ORIGIN) return;
  const victim = firstOther(origin.idle, status) ?? firstOther(origin.entries, status);
  if (victim === undefined) return;
  origin.entries.delete(victim);
  origin.idle.delete(victim);
}

function disposeOrigin(origin: OriginRecord): void {
  for (const notification of origin.notifications.values()) notification.closed = true;
  origin.notifications.clear();
  origin.states.clear();
  origin.entries.clear();
  origin.idle.clear();
}

function ensureOrigin(origin: string): OriginRecord {
  const existing = origins.get(origin);
  if (existing !== undefined) {
    origins.delete(origin);
    origins.set(origin, existing);
    return existing;
  }
  const created: OriginRecord = {
    states: new Map(),
    entries: new Set(),
    idle: new Set(),
    notifications: new Map(),
  };
  origins.set(origin, created);
  while (origins.size > MAX_PERMISSION_ORIGINS) {
    const oldest = origins.keys().next();
    if (oldest.done === true) break;
    const victim = origins.get(oldest.value);
    if (victim !== undefined) disposeOrigin(victim);
    origins.delete(oldest.value);
  }
  return created;
}

function resetOrigin(origin: string): void {
  const record = origins.get(origin);
  if (record === undefined) return;
  disposeOrigin(record);
  origins.delete(origin);
}

/** Clears every per-origin permission subscriber and active notification, or just one origin. */
export function resetPermissionsStore(origin?: string): void {
  if (origin === undefined) {
    for (const record of origins.values()) disposeOrigin(record);
    origins.clear();
    return;
  }
  resetOrigin(origin);
}

export function installPermissionsCompat(env: PermissionsCompatEnv): PermissionsCompatHandle {
  const BaseEventTarget = env.EventTarget;
  const EventCtor = env.Event;

  const isSecure = (): boolean =>
    typeof env.isSecureContext === "function" ? env.isSecureContext() : env.isSecureContext;
  const originKey = (): string => env.getOrigin?.() ?? "";
  const baseUrl = (): string => env.getBaseUrl?.() ?? "";
  const nativeSetTimeout = setTimeout.bind(globalThis);
  const queueTask =
    env.queueTask ??
    ((task: () => void): void => {
      nativeSetTimeout(task, 0);
    });
  const nativeStructuredClone = typeof structuredClone === "function" ? structuredClone : null;
  const cloneData =
    env.cloneData ??
    ((value: unknown): unknown =>
      nativeStructuredClone === null ? value : nativeStructuredClone(value));

  const defaultState = (name: string): PermissionStateValue =>
    !isSecure() && (name === "notifications" || name === "push") ? "denied" : "prompt";
  const originRecord = (): OriginRecord => ensureOrigin(originKey());
  const getState = (name: string): PermissionStateValue =>
    originRecord().states.get(name) ?? defaultState(name);
  const notificationPermission = (): NotificationPermissionValue => {
    if (!isSecure()) return "denied";
    const state = getState("notifications");
    if (state === "granted") return "granted";
    if (state === "denied") return "denied";
    return "default";
  };

  const setPermissionState = (name: string, nextState: PermissionStateValue): void => {
    if (!KNOWN_PERMISSIONS.has(name)) {
      throw new TypeError(`Failed to execute 'setPermissionState': '${name}' is not a permission.`);
    }
    if (nextState !== "granted" && nextState !== "denied" && nextState !== "prompt") {
      throw new TypeError(`Failed to execute 'setPermissionState': invalid state '${nextState}'.`);
    }
    const record = originRecord();
    const previous = record.states.get(name) ?? defaultState(name);
    if (previous === nextState) return;
    record.states.set(name, nextState);
    const subscribers: StatusRecord[] = [];
    for (const entry of record.entries) if (entry.name === name) subscribers.push(entry);
    if (subscribers.length === 0) return;
    queueTask(() => {
      for (const entry of subscribers) {
        if (!record.entries.has(entry)) continue;
        entry.state = nextState;
        dispatchEvent(entry.target, new EventCtor("change"));
      }
    });
  };

  if (env.initialPermissions !== undefined) {
    const record = originRecord();
    for (const [name, state] of Object.entries(env.initialPermissions)) {
      if (KNOWN_PERMISSIONS.has(name)) record.states.set(name, state);
    }
  }

  class PermissionStatus extends BaseEventTarget {
    constructor(token?: symbol) {
      super();
      if (token !== INSTALL_TOKEN) throw new TypeError("Illegal constructor");
    }
  }

  const statusPrototype = PermissionStatus.prototype;
  Object.defineProperty(PermissionStatus, "length", { configurable: true, value: 0 });
  const baseAddEventListener = BaseEventTarget.prototype.addEventListener;
  const baseRemoveEventListener = BaseEventTarget.prototype.removeEventListener;

  const addStatusEventListener = function addEventListener(
    this: unknown,
    type: string,
    listener: unknown,
    options?: unknown,
  ): void {
    const record = statusRecordOf(this);
    const key = listenerKey(String(type), options);
    let listeners = record.listeners.get(key);
    if (listeners === undefined) {
      listeners = new Set();
      record.listeners.set(key, listeners);
    }
    if (!listeners.has(listener)) {
      listeners.add(listener);
      record.listenerCount += 1;
      record.origin.idle.delete(record);
    }
    baseAddEventListener.call(record.target, type, listener, options);
  };

  const removeStatusEventListener = function removeEventListener(
    this: unknown,
    type: string,
    listener: unknown,
    options?: unknown,
  ): void {
    const record = statusRecordOf(this);
    const key = listenerKey(String(type), options);
    const listeners = record.listeners.get(key);
    if (listeners !== undefined && listeners.delete(listener)) {
      record.listenerCount -= 1;
      if (listeners.size === 0) record.listeners.delete(key);
      if (record.listenerCount === 0 && record.origin.entries.has(record)) {
        record.origin.idle.add(record);
      }
    }
    baseRemoveEventListener.call(record.target, type, listener, options);
  };

  Object.defineProperty(statusPrototype, "addEventListener", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: addStatusEventListener,
  });
  Object.defineProperty(statusPrototype, "removeEventListener", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: removeStatusEventListener,
  });
  Object.defineProperty(statusPrototype, "state", {
    configurable: true,
    enumerable: true,
    get(this: unknown): PermissionStateValue {
      return statusRecordOf(this).state;
    },
  });
  Object.defineProperty(statusPrototype, "name", {
    configurable: true,
    enumerable: true,
    get(this: unknown): string {
      return statusRecordOf(this).name;
    },
  });
  defineEventHandlerAttribute(statusPrototype, statusRecords, statusHandlerSlots, "change");
  Object.defineProperty(statusPrototype, Symbol.toStringTag, {
    configurable: true,
    value: "PermissionStatus",
  });

  const createStatus = (name: string): object => {
    const record = originRecord();
    const instance = new PermissionStatus(INSTALL_TOKEN);
    const status: StatusRecord = {
      target: instance,
      name,
      origin: record,
      listeners: new Map(),
      state: record.states.get(name) ?? defaultState(name),
      listenerCount: 0,
    };
    statusRecords.set(instance, status);
    addSubscriber(record, status);
    return instance;
  };

  const queryPermission = (permissionDesc: unknown, argumentCount: number): Promise<object> => {
    if (argumentCount < 1) {
      return Promise.reject(
        new TypeError(
          "Failed to execute 'query' on 'Permissions': 1 argument required, but only 0 present.",
        ),
      );
    }
    if (permissionDesc === null || typeof permissionDesc !== "object") {
      return Promise.reject(
        new TypeError(
          "Failed to execute 'query' on 'Permissions': The provided value is not of type 'PermissionDescriptor'.",
        ),
      );
    }
    const rawName: unknown = Reflect.get(permissionDesc, "name");
    if (rawName === undefined) {
      return Promise.reject(
        new TypeError(
          "Failed to execute 'query' on 'Permissions': Failed to read the 'name' property from 'PermissionDescriptor': Required member is undefined.",
        ),
      );
    }
    const name = String(rawName);
    if (!KNOWN_PERMISSIONS.has(name)) {
      return Promise.reject(
        new TypeError(
          `Failed to execute 'query' on 'Permissions': The provided value '${name}' is not a valid enum value of type PermissionName.`,
        ),
      );
    }
    if (name === "push") {
      const userVisibleOnly: unknown = Reflect.get(permissionDesc, "userVisibleOnly");
      if (userVisibleOnly !== undefined && typeof userVisibleOnly !== "boolean") {
        return Promise.reject(
          new TypeError(
            "Failed to execute 'query' on 'Permissions': The provided value for 'userVisibleOnly' is not of type 'boolean'.",
          ),
        );
      }
    }
    return Promise.resolve(createStatus(name));
  };

  const permissionInstances = new WeakSet<object>();

  class Permissions {
    constructor() {
      throw new TypeError("Illegal constructor");
    }
  }

  const query = function query(this: unknown, permissionDesc?: unknown): Promise<object> {
    if (this === null || typeof this !== "object" || !permissionInstances.has(this)) {
      throw new TypeError("Illegal invocation");
    }
    return queryPermission(permissionDesc, arguments.length);
  };
  Object.defineProperty(Permissions.prototype, "query", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: query,
  });
  Object.defineProperty(Permissions.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "Permissions",
  });

  const createPermissions = (): object => {
    const instance = Object.create(Permissions.prototype);
    permissionInstances.add(instance);
    return instance;
  };

  const navigatorPermissions = new WeakMap<object, object>();
  const permissionsInstance = createPermissions();
  navigatorPermissions.set(env.navigator, permissionsInstance);
  const navigatorPrototype: object | null =
    env.navigatorProto ?? Object.getPrototypeOf(env.navigator);
  if (
    navigatorPrototype !== null &&
    (typeof navigatorPrototype === "object" || typeof navigatorPrototype === "function")
  ) {
    const proto = navigatorPrototype;
    Object.defineProperty(proto, "permissions", {
      configurable: true,
      enumerable: true,
      get(this: unknown): object {
        if (
          this === null ||
          typeof this !== "object" ||
          Reflect.apply(Object.prototype.isPrototypeOf, proto, [this]) !== true
        ) {
          throw new TypeError("Illegal invocation");
        }
        const existing = navigatorPermissions.get(this);
        if (existing !== undefined) return existing;
        const created = createPermissions();
        navigatorPermissions.set(this, created);
        return created;
      },
    });
  }

  const readUrlAttribute = (dictionary: object | null, key: string): string => {
    if (dictionary === null) return "";
    const raw = Reflect.get(dictionary, key);
    if (raw === undefined) return "";
    return new NativeURL(toDOMString(raw), baseUrl()).href;
  };
  const readData = (dictionary: object | null): unknown => {
    if (dictionary === null) return null;
    const raw = Reflect.get(dictionary, "data");
    if (raw === undefined || raw === null) return null;
    return cloneData(raw);
  };

  const createNotificationRecord = (
    target: PermissionsEventTargetLike,
    rawTitle: unknown,
    rawOptions: unknown,
  ): NotificationRecord => {
    const title = toDOMString(rawTitle);
    const dictionary = requireDictionary(rawOptions, "Notification");
    const tag = readOptionalString(dictionary, "tag");
    const renotify = dictionary !== null && Boolean(Reflect.get(dictionary, "renotify"));
    if (renotify && tag === "") {
      throw new TypeError(
        "Failed to construct 'Notification': The 'renotify' option requires a non-empty 'tag'.",
      );
    }
    const rawSilent = dictionary === null ? undefined : Reflect.get(dictionary, "silent");
    return {
      target,
      origin: originRecord(),
      title,
      dir: readDirection(dictionary),
      lang: readOptionalString(dictionary, "lang"),
      body: readOptionalString(dictionary, "body"),
      navigate: readUrlAttribute(dictionary, "navigate"),
      tag,
      image: readUrlAttribute(dictionary, "image"),
      icon: readUrlAttribute(dictionary, "icon"),
      badge: readUrlAttribute(dictionary, "badge"),
      timestamp: readTimestamp(dictionary),
      renotify,
      silent: rawSilent === undefined || rawSilent === null ? null : Boolean(rawSilent),
      requireInteraction:
        dictionary !== null && Boolean(Reflect.get(dictionary, "requireInteraction")),
      data: readData(dictionary),
      actions: readActions(dictionary),
      closed: false,
      shown: false,
      activeKey: null,
    };
  };

  const closeSilently = (record: NotificationRecord): void => {
    record.closed = true;
    if (record.activeKey !== null) record.origin.notifications.delete(record.activeKey);
  };

  const registerNotification = (record: NotificationRecord): void => {
    const active = record.origin.notifications;
    if (record.tag !== "") {
      const previous = active.get(record.tag);
      if (previous !== undefined) closeSilently(previous);
    }
    let key = record.tag;
    if (key === "") {
      notificationKeySeed += 1;
      key = `#${notificationKeySeed}`;
    }
    record.activeKey = key;
    active.set(key, record);
    while (active.size > MAX_ACTIVE_NOTIFICATIONS_PER_ORIGIN) {
      const oldest = active.keys().next();
      if (oldest.done === true) break;
      const victim = active.get(oldest.value);
      if (victim === undefined || victim === record) break;
      closeSilently(victim);
    }
  };

  const scheduleShow = (record: NotificationRecord): void => {
    queueTask(() => {
      if (record.closed) return;
      if (!isSecure() || notificationPermission() !== "granted") {
        dispatchEvent(record.target, new EventCtor("error"));
        return;
      }
      record.shown = true;
      dispatchEvent(record.target, new EventCtor("show"));
    });
  };

  class Notification extends BaseEventTarget {
    constructor(title?: unknown, options?: unknown) {
      super();
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'Notification': 1 argument required, but only 0 present.",
        );
      }
      const record = createNotificationRecord(this, title, options);
      notificationRecords.set(this, record);
      registerNotification(record);
      scheduleShow(record);
    }
  }

  Object.defineProperty(Notification, "length", { configurable: true, value: 1 });

  const closeNotification = function close(this: unknown): void {
    const record = notificationRecordOf(this);
    if (record.closed) return;
    record.closed = true;
    if (record.activeKey !== null) record.origin.notifications.delete(record.activeKey);
    const target = record.target;
    queueTask(() => {
      dispatchEvent(target, new EventCtor("close"));
    });
  };
  Object.defineProperty(Notification.prototype, "close", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: closeNotification,
  });

  const notificationAttributes: ReadonlyArray<
    readonly [string, (record: NotificationRecord) => unknown]
  > = [
    ["title", (record) => record.title],
    ["dir", (record) => record.dir],
    ["lang", (record) => record.lang],
    ["body", (record) => record.body],
    ["navigate", (record) => record.navigate],
    ["tag", (record) => record.tag],
    ["image", (record) => record.image],
    ["icon", (record) => record.icon],
    ["badge", (record) => record.badge],
    ["timestamp", (record) => record.timestamp],
    ["renotify", (record) => record.renotify],
    ["silent", (record) => record.silent],
    ["requireInteraction", (record) => record.requireInteraction],
    ["data", (record) => record.data],
    ["actions", (record) => record.actions],
  ];
  for (const [attribute, read] of notificationAttributes) {
    Object.defineProperty(Notification.prototype, attribute, {
      configurable: true,
      enumerable: true,
      get(this: unknown): unknown {
        return read(notificationRecordOf(this));
      },
    });
  }
  for (const type of ["click", "show", "error", "close"]) {
    defineEventHandlerAttribute(
      Notification.prototype,
      notificationRecords,
      notificationHandlerSlots,
      type,
    );
  }
  Object.defineProperty(Notification.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "Notification",
  });

  Object.defineProperty(Notification, "permission", {
    configurable: true,
    enumerable: true,
    get(): NotificationPermissionValue {
      return notificationPermission();
    },
  });
  Object.defineProperty(Notification, "maxActions", {
    configurable: true,
    enumerable: true,
    get(): number {
      return MAX_NOTIFICATION_ACTIONS;
    },
  });

  if (env.realm !== "worker") {
    const requestPermission = function requestPermission(
      deprecatedCallback?: unknown,
    ): Promise<NotificationPermissionValue> {
      const result: NotificationPermissionValue =
        isSecure() && notificationPermission() === "granted" ? "granted" : "denied";
      return new Promise<NotificationPermissionValue>((resolve) => {
        queueTask(() => {
          if (typeof deprecatedCallback === "function") {
            try {
              Reflect.apply(deprecatedCallback, undefined, [result]);
            } catch {
              // A deprecated callback's own failure must not reject the permission promise.
            }
          }
          resolve(result);
        });
      });
    };
    Object.defineProperty(Notification, "requestPermission", {
      configurable: true,
      enumerable: true,
      writable: true,
      value: requestPermission,
    });
  }

  for (const [name, value] of [
    ["Permissions", Permissions],
    ["PermissionStatus", PermissionStatus],
    ["Notification", Notification],
  ] as const) {
    Object.defineProperty(env.global, name, {
      configurable: true,
      enumerable: false,
      writable: true,
      value,
    });
  }

  return {
    Permissions,
    PermissionStatus,
    Notification,
    permissions: permissionsInstance,
    getPermissionState(name: string): PermissionStateValue {
      if (!KNOWN_PERMISSIONS.has(name)) {
        throw new TypeError(
          `Failed to execute 'getPermissionState': '${name}' is not a permission.`,
        );
      }
      return getState(name);
    },
    setPermissionState,
    reset(): void {
      resetOrigin(originKey());
    },
  };
}
