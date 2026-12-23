// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import {
  constructInterface,
  defineAccessor,
  defineGlobal,
  defineMethod,
  defineStateGetter,
  domExceptionFactory,
  isObjectLike,
  makeInterface,
  stateOf,
  toDomString,
  type DomExceptionFactory,
} from "@kitesurf/dom-shim/idl-install";

export type LockModeValue = "exclusive" | "shared";

export interface LockInfoSnapshot {
  readonly name: string;
  readonly mode: LockModeValue;
  readonly clientId: string;
}

export interface LockManagerSnapshotValue {
  readonly held: LockInfoSnapshot[];
  readonly pending: LockInfoSnapshot[];
}

export interface AbortSignalLike {
  readonly aborted: boolean;
  readonly reason?: unknown;
  addEventListener(type: "abort", listener: () => void, options?: { once?: boolean }): void;
  removeEventListener(type: "abort", listener: () => void): void;
}

export interface WebLocksEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly navigatorProto?: object;
  readonly AbortSignal?: { readonly prototype: object };
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly isSecureContext: boolean | (() => boolean);
  readonly getOrigin: () => string;
  readonly isFullyActive?: () => boolean;
  readonly clientId?: string;
  readonly coordinator?: object;
}

export interface WebLocksHandle {
  readonly locks: object | null;
  releaseClient(): void;
  reset(): void;
}

const MAX_HELD_LOCKS_PER_ORIGIN = 1024;
const MAX_PENDING_REQUESTS_PER_ORIGIN = 4096;

type LockCallback = (lock: object | null) => unknown;
type ParsedOptions = {
  readonly mode: LockModeValue;
  readonly ifAvailable: boolean;
  readonly steal: boolean;
  readonly signal: AbortSignalLike | null;
};
type Deferred = {
  promise: Promise<unknown>;
  resolve: (value: unknown) => void;
  reject: (reason: unknown) => void;
};
type ManagerState = {
  readonly env: WebLocksEnv;
  readonly origin: string;
  readonly clientId: string;
  readonly fullyActive: () => boolean | undefined;
  readonly makeLock: (name: string, mode: LockModeValue) => object;
};
type HeldLock = {
  readonly name: string;
  readonly mode: LockModeValue;
  readonly clientId: string;
  readonly deferred: Deferred;
  settled: boolean;
};
type PendingRequest = {
  readonly name: string;
  readonly mode: LockModeValue;
  readonly clientId: string;
  readonly callback: LockCallback;
  readonly deferred: Deferred;
  readonly signal: AbortSignalLike | null;
  readonly makeLock: (name: string, mode: LockModeValue) => object;
  onAbort: (() => void) | null;
  queue: Set<PendingRequest> | null;
};
type OriginLockTable = {
  readonly heldOrder: Set<HeldLock>;
  readonly pendingByName: Map<string, Set<PendingRequest>>;
  readonly pending: Set<PendingRequest>;
};
const NativeDOMException = DOMException;
const NativePromise: PromiseConstructor = globalThis.Promise;
const nativeQueueMicrotask = globalThis.queueMicrotask.bind(globalThis);
const origins = new Map<string, OriginLockTable>();
const managerStates = new WeakMap<object, ManagerState>();
const lockStates = new WeakMap<object, { name: string; mode: LockModeValue }>();
let exceptionFactory: DomExceptionFactory = domExceptionFactory(() => NativeDOMException);
let clientIdCounter = 0;

export const createWebLocksCoordinator = (): object => ({});

export function installWebLocks(env: WebLocksEnv): WebLocksHandle {
  exceptionFactory = domExceptionFactory(() => env.DOMException ?? NativeDOMException);
  const clientId = env.clientId ?? `client-${(clientIdCounter += 1)}`;
  const origin = env.getOrigin();
  const secure =
    typeof env.isSecureContext === "function" ? env.isSecureContext() : env.isSecureContext;
  if (!secure) {
    return { locks: null, releaseClient(): void {}, reset(): void {} };
  }
  const managerInterface = makeInterface("LockManager");
  const lockInterface = makeInterface("Lock");
  const makeLock = (name: string, mode: LockModeValue): object => {
    const lock = constructInterface(lockInterface);
    lockStates.set(lock, { name, mode });
    return lock;
  };
  defineMethod(managerInterface.prototype, "request", lockManagerRequest, 2);
  defineMethod(managerInterface.prototype, "query", lockManagerQuery, 0);
  defineStateGetter(lockInterface.prototype, "name", lockStates, (state) => state.name);
  defineStateGetter(lockInterface.prototype, "mode", lockStates, (state) => state.mode);
  const locks = constructInterface(managerInterface);
  managerStates.set(locks, {
    env,
    origin,
    clientId,
    fullyActive: () => env.isFullyActive?.(),
    makeLock,
  });
  const getLocks = (): object => locks;
  if (env.navigatorProto === undefined) defineAccessor(env.navigator, "locks", getLocks);
  else defineAccessor(env.navigatorProto, "locks", getLocks);
  defineGlobal(env.global, "LockManager", managerInterface);
  defineGlobal(env.global, "Lock", lockInterface);
  return {
    locks,
    releaseClient(): void {
      releaseClientLocks(origin, clientId);
    },
    reset(): void {
      origins.delete(origin);
    },
  };
}

function cleanupTable(origin: string, table: OriginLockTable): void {
  if (table.heldOrder.size === 0 && table.pending.size === 0 && origins.get(origin) === table) {
    origins.delete(origin);
  }
}

function releaseClientLocks(origin: string, clientId: string): void {
  const table = origins.get(origin);
  if (table === undefined) return;
  const affected = new Set<string>();
  for (const held of [...table.heldOrder]) {
    if (held.clientId !== clientId) continue;
    held.settled = true;
    table.heldOrder.delete(held);
    affected.add(held.name);
    held.deferred.reject(exceptionFactory("Lock broken by a client teardown.", "AbortError"));
  }
  for (const request of [...table.pending]) {
    if (request.clientId !== clientId) continue;
    affected.add(request.name);
    removePending(table, request);
    request.deferred.reject(
      exceptionFactory("Lock request aborted by a client teardown.", "AbortError"),
    );
  }
  for (const name of affected) scheduleProcess(origin, name);
  cleanupTable(origin, table);
}

function isGrantable(table: OriginLockTable, name: string, mode: LockModeValue): boolean {
  for (const lock of table.heldOrder) {
    if (lock.name !== name) continue;
    if (mode === "exclusive" || lock.mode !== "shared") return false;
  }
  return true;
}

function removePending(table: OriginLockTable, request: PendingRequest): void {
  const queue = request.queue;
  if (queue === null) return;
  request.queue = null;
  queue.delete(request);
  table.pending.delete(request);
  if (queue.size === 0 && table.pendingByName.get(request.name) === queue) {
    table.pendingByName.delete(request.name);
  }
  const onAbort = request.onAbort;
  if (onAbort !== null) {
    request.signal?.removeEventListener("abort", onAbort);
    request.onAbort = null;
  }
}

function scheduleProcess(origin: string, name: string): void {
  nativeQueueMicrotask(() => {
    const table = origins.get(origin);
    if (table !== undefined) processQueue(origin, table, name);
  });
}

function processQueue(origin: string, table: OriginLockTable, name: string): void {
  const queue = table.pendingByName.get(name);
  while (queue !== undefined && queue.size > 0) {
    const request = queue.values().next().value;
    if (request === undefined || !isGrantable(table, name, request.mode)) break;
    if (table.heldOrder.size >= MAX_HELD_LOCKS_PER_ORIGIN) {
      removePending(table, request);
      request.deferred.reject(exceptionFactory("Too many held locks.", "QuotaExceededError"));
      continue;
    }
    grantRequest(origin, table, request);
  }
  cleanupTable(origin, table);
}

function runCallback(
  callback: LockCallback,
  lock: object | null,
  deferred: Deferred,
  release: () => boolean,
): void {
  try {
    NativePromise.resolve(callback(lock)).then(
      (value) => {
        if (release()) deferred.resolve(value);
      },
      (reason) => {
        if (release()) deferred.reject(reason);
      },
    );
  } catch (error) {
    release();
    deferred.reject(error);
  }
}

function grantRequest(
  origin: string,
  table: OriginLockTable,
  request: PendingRequest,
  deferCallback = false,
): void {
  removePending(table, request);
  const held: HeldLock = {
    name: request.name,
    mode: request.mode,
    clientId: request.clientId,
    deferred: request.deferred,
    settled: false,
  };
  const lock = request.makeLock(held.name, held.mode);
  table.heldOrder.add(held);
  const start = (): void => {
    runCallback(request.callback, lock, held.deferred, () => releaseHeld(origin, table, held));
  };
  if (deferCallback) {
    nativeQueueMicrotask(() => {
      if (origins.get(origin) === table) start();
    });
  } else start();
}

function releaseHeld(origin: string, table: OriginLockTable, held: HeldLock): boolean {
  if (held.settled) return false;
  held.settled = true;
  table.heldOrder.delete(held);
  scheduleProcess(origin, held.name);
  cleanupTable(origin, table);
  return true;
}

function createDeferred(): Deferred {
  let resolve: (value: unknown) => void = (): void => {};
  let reject: (reason: unknown) => void = (): void => {};
  const promise = new NativePromise<unknown>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function checkOrigin(manager: ManagerState, action: "request" | "query"): string {
  if (manager.fullyActive() === false) {
    throw exceptionFactory("Document is not fully active.", "InvalidStateError");
  }
  if (manager.origin === "" || manager.origin === "null" || manager.origin.startsWith("opaque:")) {
    throw exceptionFactory(`Lock ${action} is not allowed in an opaque origin.`, "SecurityError");
  }
  return manager.origin;
}

function lockManagerRequest(this: unknown, ...args: unknown[]): Promise<unknown> {
  try {
    return startRequest(stateOf(managerStates, this), args);
  } catch (error) {
    return NativePromise.reject(error);
  }
}

function startRequest(manager: ManagerState, args: readonly unknown[]): Promise<unknown> {
  const origin = checkOrigin(manager, "request");
  if (args.length < 2) {
    throw new TypeError(
      `Failed to execute 'request' on 'LockManager': 2 arguments required, but only ${args.length} present.`,
    );
  }
  const name = toDomString(args[0]);
  const options = parseOptions(manager.env, args.length >= 3 ? args[1] : undefined);
  const callback = args.length >= 3 ? args[2] : args[1];
  if (!isLockCallback(callback)) {
    throw new TypeError(
      "Failed to execute 'request' on 'LockManager': parameter 2 is not of type 'LockGrantedCallback'.",
    );
  }
  const notSupported = (message: string): never => {
    throw exceptionFactory(message, "NotSupportedError");
  };
  if (name.startsWith("-")) notSupported('Lock names starting with "-" are reserved.');
  if (options.steal && options.ifAvailable) {
    notSupported("The 'steal' and 'ifAvailable' options are mutually exclusive.");
  }
  if (options.steal && options.mode !== "exclusive") {
    notSupported("The 'steal' option is only supported for exclusive locks.");
  }
  if (options.signal !== null && options.steal) {
    notSupported("The 'signal' and 'steal' options are mutually exclusive.");
  }
  if (options.signal !== null && options.ifAvailable) {
    notSupported("The 'signal' and 'ifAvailable' options are mutually exclusive.");
  }
  const signal = options.signal;
  if (signal !== null && signal.aborted) {
    return NativePromise.reject(
      signal.reason !== undefined
        ? signal.reason
        : exceptionFactory("The lock request was aborted.", "AbortError"),
    );
  }
  const existing = origins.get(origin);
  const pendingQueue = existing?.pendingByName.get(name);
  const blockedByPending = pendingQueue !== undefined && pendingQueue.size > 0;
  const blockedByHeld = existing !== undefined && !isGrantable(existing, name, options.mode);
  if (options.ifAvailable && (blockedByPending || blockedByHeld)) {
    const deferred = createDeferred();
    nativeQueueMicrotask(() => runCallback(callback, null, deferred, () => true));
    return deferred.promise;
  }
  let table = existing;
  if (table === undefined) {
    table = { heldOrder: new Set(), pendingByName: new Map(), pending: new Set() };
    origins.set(origin, table);
  }
  if (table.pending.size >= MAX_PENDING_REQUESTS_PER_ORIGIN) {
    cleanupTable(origin, table);
    throw exceptionFactory("Too many pending lock requests.", "QuotaExceededError");
  }
  const deferred = createDeferred();
  const request: PendingRequest = {
    name,
    mode: options.mode,
    clientId: manager.clientId,
    callback,
    deferred,
    signal,
    makeLock: manager.makeLock,
    onAbort: null,
    queue: null,
  };
  if (signal !== null) {
    const onAbort = (): void => {
      if (request.queue === null) return;
      const reason =
        signal.reason !== undefined
          ? signal.reason
          : exceptionFactory("The lock request was aborted.", "AbortError");
      removePending(table, request);
      request.deferred.reject(reason);
      scheduleProcess(origin, request.name);
      cleanupTable(origin, table);
    };
    request.onAbort = onAbort;
    signal.addEventListener("abort", onAbort, { once: true });
  }
  if (options.steal) {
    for (const lock of [...table.heldOrder]) {
      if (lock.name !== name) continue;
      lock.settled = true;
      table.heldOrder.delete(lock);
      lock.deferred.reject(
        exceptionFactory("Lock broken by another request with the 'steal' option.", "AbortError"),
      );
    }
    grantRequest(origin, table, request, true);
  } else {
    let queue = table.pendingByName.get(name);
    if (queue === undefined) {
      queue = new Set();
      table.pendingByName.set(name, queue);
    }
    request.queue = queue;
    queue.add(request);
    table.pending.add(request);
    scheduleProcess(origin, name);
  }
  return deferred.promise;
}

function parseOptions(env: WebLocksEnv, value: unknown): ParsedOptions {
  if (value === undefined || value === null) {
    return { mode: "exclusive", ifAvailable: false, steal: false, signal: null };
  }
  if (!isObjectLike(value)) {
    throw new TypeError(
      "Failed to execute 'request' on 'LockManager': The provided value is not of type 'LockOptions'.",
    );
  }
  const rawMode: unknown = Reflect.get(value, "mode");
  const mode = rawMode === undefined ? "exclusive" : String(rawMode);
  if (mode !== "exclusive" && mode !== "shared") {
    throw new TypeError(
      `Failed to execute 'request' on 'LockManager': The provided value '${mode}' is not a valid enum value of type LockMode.`,
    );
  }
  const rawSignal: unknown = Reflect.get(value, "signal");
  const signal = rawSignal === undefined ? null : rawSignal;
  const abortSignal = signal !== null && isAbortSignal(signal, env.AbortSignal) ? signal : null;
  if (signal !== null && abortSignal === null) {
    throw new TypeError(
      "Failed to execute 'request' on 'LockManager': Failed to read the 'signal' property from 'LockOptions': The provided value is not of type 'AbortSignal'.",
    );
  }
  return {
    mode,
    ifAvailable: Boolean(Reflect.get(value, "ifAvailable")),
    steal: Boolean(Reflect.get(value, "steal")),
    signal: abortSignal,
  };
}

function isLockCallback(value: unknown): value is LockCallback {
  return typeof value === "function";
}

function isAbortSignal(
  value: unknown,
  ctor: { readonly prototype: object } | undefined,
): value is AbortSignalLike {
  if (typeof value !== "object" || value === null) return false;
  return ctor !== undefined && Object.prototype.isPrototypeOf.call(ctor.prototype, value);
}

function lockManagerQuery(this: unknown): Promise<LockManagerSnapshotValue> {
  try {
    const manager = stateOf(managerStates, this);
    const origin = checkOrigin(manager, "query");
    const table = origins.get(origin);
    const held: LockInfoSnapshot[] = [];
    const pending: LockInfoSnapshot[] = [];
    if (table !== undefined) {
      for (const lock of table.heldOrder) {
        held.push({ name: lock.name, mode: lock.mode, clientId: lock.clientId });
      }
      for (const request of table.pending) {
        pending.push({ name: request.name, mode: request.mode, clientId: request.clientId });
      }
    }
    return NativePromise.resolve({ held, pending });
  } catch (error) {
    return NativePromise.reject(error);
  }
}
