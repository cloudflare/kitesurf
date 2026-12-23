// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Web Locks for the Window and Worker realms: one per-origin table per isolate, FIFO grant order,
// and AbortSignal cancellation. The module imports nothing so both realms install the same code.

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

export interface WebLocksCoordinator {
  releaseClient(origin: string, clientId: string): void;
  reset(origin?: string): void;
  stats(origin?: string): { origins: number; held: number; pending: number };
}

export interface WebLocksEnv {
  readonly global: Record<PropertyKey, unknown>;
  readonly navigator: object;
  readonly navigatorProto?: object;
  readonly AbortSignal?: { readonly prototype: object };
  readonly DOMException?: new (message?: string, name?: string) => Error;
  readonly isSecureContext: boolean | (() => boolean);
  /** Returns serialized origin string, or "" / "null" for an opaque origin. */
  readonly getOrigin: () => string;
  readonly isFullyActive?: () => boolean;
  readonly clientId?: string;
  /** Optional shared coordinator across Window/Worker/iframe clients in the same isolate. */
  readonly coordinator?: WebLocksCoordinator;
  /** Optional microtask/task scheduler (defaults to captured queueMicrotask). */
  readonly schedule?: (task: () => void) => void;
}

export interface WebLocksHandle {
  readonly LockManager: Function | null;
  readonly Lock: Function | null;
  readonly locks: object | null;
  readonly clientId: string;
  readonly coordinator: WebLocksCoordinator;
  releaseClient(): void;
  reset(): void;
}

const MAX_LOCK_ORIGINS = 64;
const MAX_HELD_LOCKS_PER_ORIGIN = 1024;
const MAX_PENDING_REQUESTS_PER_ORIGIN = 4096;
// A head offset is cheap until the dead prefix dominates the array; compaction reindexes then.
const QUEUE_COMPACT_HEAD = 32;
const ILLEGAL_CONSTRUCTOR = "Illegal constructor";
const ILLEGAL_INVOCATION = "Illegal invocation";

const CONSTRUCT_TOKEN = {};

type Scheduler = (task: () => void) => void;
type Settle = (value: unknown) => void;
type DomExceptionFactory = (message: string, name: string) => unknown;
type DomExceptionConstructor = new (message?: string, name?: string) => Error;
type LockCallback = (lock: object | null) => unknown;

const NativePromise: PromiseConstructor = globalThis.Promise;
const nativeQueueMicrotask: Scheduler = globalThis.queueMicrotask.bind(globalThis);

interface Deferred {
  readonly promise: Promise<unknown>;
  readonly resolve: Settle;
  readonly reject: (reason: unknown) => void;
}

interface LockState {
  readonly name: string;
  readonly mode: LockModeValue;
}

interface ManagerState {
  readonly env: WebLocksEnv;
  readonly coordinator: WebLocksCoordinator;
  readonly clientId: string;
  readonly origin: () => string;
  readonly fullyActive: () => boolean | undefined;
  readonly makeLock: (name: string, mode: LockModeValue) => object;
  readonly domException: DomExceptionFactory;
}

interface HeldLock {
  readonly name: string;
  readonly mode: LockModeValue;
  readonly clientId: string;
  readonly deferred: Deferred;
  settled: boolean;
}

interface PendingQueue {
  items: (PendingRequest | null)[];
  head: number;
  liveCount: number;
}

interface PendingRequest {
  readonly name: string;
  readonly mode: LockModeValue;
  readonly clientId: string;
  readonly callback: LockCallback;
  readonly deferred: Deferred;
  readonly signal: AbortSignalLike | null;
  readonly makeLock: (name: string, mode: LockModeValue) => object;
  onAbort: (() => void) | null;
  queue: PendingQueue | null;
  slot: number;
}

interface OriginLockTable {
  readonly heldByName: Map<string, Set<HeldLock>>;
  readonly heldOrder: Set<HeldLock>;
  readonly pendingByName: Map<string, PendingQueue>;
  pendingOrder: Set<PendingRequest>;
  readonly scheduledNames: Set<string>;
  pendingCount: number;
}

interface CoordinatorState {
  readonly origins: Map<string, OriginLockTable>;
  schedule: Scheduler;
  domException: DomExceptionFactory;
}

interface ParsedOptions {
  readonly mode: LockModeValue;
  readonly ifAvailable: boolean;
  readonly steal: boolean;
  readonly signal: AbortSignalLike | null;
}

interface InterfaceParts {
  readonly ctor: Function;
  readonly proto: object;
}

const managerStates = new WeakMap<object, ManagerState>();
const lockStates = new WeakMap<object, LockState>();
const coordinatorStates = new WeakMap<WebLocksCoordinator, CoordinatorState>();

let defaultCoordinator: WebLocksCoordinator | null = null;
let clientIdCounter = 0;

const DEFAULT_OPTIONS: ParsedOptions = {
  mode: "exclusive",
  ifAvailable: false,
  steal: false,
  signal: null,
};

export function createWebLocksCoordinator(): WebLocksCoordinator {
  const state: CoordinatorState = {
    origins: new Map(),
    schedule: nativeQueueMicrotask,
    domException: realmDomException,
  };
  const coordinator: WebLocksCoordinator = {
    releaseClient(origin: string, clientId: string): void {
      releaseClientLocks(state, origin, clientId);
    },
    reset(origin?: string): void {
      resetTables(state, origin);
    },
    stats(origin?: string): { origins: number; held: number; pending: number } {
      return statsOf(state, origin);
    },
  };
  coordinatorStates.set(coordinator, state);
  return coordinator;
}

export function installWebLocks(env: WebLocksEnv): WebLocksHandle {
  const coordinator = env.coordinator ?? sharedCoordinator();
  const state = coordinatorStateOf(coordinator);
  if (env.schedule !== undefined) state.schedule = env.schedule;
  const domException = domExceptionFactory(env.DOMException);
  state.domException = domException;
  const clientId = env.clientId ?? nextClientId();
  const origin = (): string => env.getOrigin();
  const secure =
    typeof env.isSecureContext === "function" ? env.isSecureContext() : env.isSecureContext;
  if (!secure) {
    return {
      LockManager: null,
      Lock: null,
      locks: null,
      clientId,
      coordinator,
      releaseClient(): void {},
      reset(): void {},
    };
  }
  const managerInterface = makeInterface("LockManager");
  const lockInterface = makeInterface("Lock");
  const makeLock = (name: string, mode: LockModeValue): object => {
    const lock: object = Reflect.construct(lockInterface.ctor, [CONSTRUCT_TOKEN]);
    lockStates.set(lock, { name, mode });
    return lock;
  };
  defineMethod(managerInterface.proto, "request", lockManagerRequest, 2);
  defineMethod(managerInterface.proto, "query", lockManagerQuery, 0);
  defineGetter(lockInterface.proto, "name", lockNameGetter);
  defineGetter(lockInterface.proto, "mode", lockModeGetter);
  const locks: object = Reflect.construct(managerInterface.ctor, [CONSTRUCT_TOKEN]);
  managerStates.set(locks, {
    env,
    coordinator,
    clientId,
    origin,
    fullyActive: () => env.isFullyActive?.(),
    makeLock,
    domException,
  });
  defineLocksGetter(env, locks);
  defineGlobal(env.global, "LockManager", managerInterface.ctor);
  defineGlobal(env.global, "Lock", lockInterface.ctor);
  return {
    LockManager: managerInterface.ctor,
    Lock: lockInterface.ctor,
    locks,
    clientId,
    coordinator,
    releaseClient(): void {
      coordinator.releaseClient(origin(), clientId);
    },
    reset(): void {
      coordinator.reset(origin());
    },
  };
}

// The default store is the isolate's shared one, so a page and its same-origin frames contend.
export function resetWebLocksStore(origin?: string): void {
  defaultCoordinator?.reset(origin);
}

function sharedCoordinator(): WebLocksCoordinator {
  defaultCoordinator ??= createWebLocksCoordinator();
  return defaultCoordinator;
}

function coordinatorStateOf(coordinator: WebLocksCoordinator): CoordinatorState {
  const state = coordinatorStates.get(coordinator);
  if (state === undefined) throw new TypeError("Unsupported Web Locks coordinator");
  return state;
}

function createTable(): OriginLockTable {
  return {
    heldByName: new Map(),
    heldOrder: new Set(),
    pendingByName: new Map(),
    pendingOrder: new Set(),
    scheduledNames: new Set(),
    pendingCount: 0,
  };
}

function tableFor(state: CoordinatorState, origin: string): OriginLockTable {
  const existing = state.origins.get(origin);
  if (existing !== undefined) {
    state.origins.delete(origin);
    state.origins.set(origin, existing);
    return existing;
  }
  evictIdleOrigin(state);
  const table = createTable();
  state.origins.set(origin, table);
  return table;
}

// Only an idle table is evicted: a live one holds locks, and drained tables are deleted eagerly.
function evictIdleOrigin(state: CoordinatorState): void {
  if (state.origins.size < MAX_LOCK_ORIGINS) return;
  for (const [origin, table] of state.origins) {
    if (table.heldOrder.size > 0 || table.pendingCount > 0) continue;
    state.origins.delete(origin);
    return;
  }
}

function cleanupTable(state: CoordinatorState, origin: string, table: OriginLockTable): void {
  if (table.heldOrder.size > 0 || table.pendingCount > 0 || table.scheduledNames.size > 0) return;
  if (state.origins.get(origin) === table) state.origins.delete(origin);
}

function resetTables(state: CoordinatorState, origin?: string): void {
  if (origin === undefined) {
    state.origins.clear();
    return;
  }
  state.origins.delete(origin);
}

function statsOf(
  state: CoordinatorState,
  origin?: string,
): { origins: number; held: number; pending: number } {
  if (origin !== undefined) {
    const table = state.origins.get(origin);
    if (table === undefined) return { origins: 0, held: 0, pending: 0 };
    return { origins: 1, held: table.heldOrder.size, pending: table.pendingCount };
  }
  let held = 0;
  let pending = 0;
  for (const table of state.origins.values()) {
    held += table.heldOrder.size;
    pending += table.pendingCount;
  }
  return { origins: state.origins.size, held, pending };
}

function releaseClientLocks(state: CoordinatorState, origin: string, clientId: string): void {
  const table = state.origins.get(origin);
  if (table === undefined) return;
  const affected = new Set<string>();
  for (const held of table.heldOrder) {
    if (held.clientId !== clientId) continue;
    held.settled = true;
    removeHeld(table, held);
    affected.add(held.name);
    held.deferred.reject(state.domException("Lock broken by a client teardown.", "AbortError"));
  }
  for (const request of table.pendingOrder) {
    if (request.clientId !== clientId) continue;
    affected.add(request.name);
    removePending(table, request);
    request.deferred.reject(
      state.domException("Lock request aborted by a client teardown.", "AbortError"),
    );
  }
  for (const name of affected) scheduleProcess(state, origin, name);
  cleanupTable(state, origin, table);
}

function isGrantable(table: OriginLockTable, name: string, mode: LockModeValue): boolean {
  const held = table.heldByName.get(name);
  if (held === undefined || held.size === 0) return true;
  if (mode === "exclusive") return false;
  const first = held.values().next();
  if (first.done === true) return true;
  return first.value.mode === "shared";
}

function availableNow(
  table: OriginLockTable | undefined,
  name: string,
  mode: LockModeValue,
): boolean {
  if (table === undefined) return true;
  const queue = table.pendingByName.get(name);
  if (queue !== undefined && queue.liveCount > 0) return false;
  return isGrantable(table, name, mode);
}

function addHeld(table: OriginLockTable, held: HeldLock): void {
  let heldSet = table.heldByName.get(held.name);
  if (heldSet === undefined) {
    heldSet = new Set();
    table.heldByName.set(held.name, heldSet);
  }
  heldSet.add(held);
  table.heldOrder.add(held);
}

function removeHeld(table: OriginLockTable, held: HeldLock): void {
  const heldSet = table.heldByName.get(held.name);
  if (heldSet !== undefined) {
    heldSet.delete(held);
    if (heldSet.size === 0) table.heldByName.delete(held.name);
  }
  table.heldOrder.delete(held);
}

function breakHeldLocks(state: CoordinatorState, table: OriginLockTable, name: string): void {
  const held = table.heldByName.get(name);
  if (held === undefined) return;
  for (const lock of held) {
    lock.settled = true;
    removeHeld(table, lock);
    lock.deferred.reject(
      state.domException("Lock broken by another request with the 'steal' option.", "AbortError"),
    );
  }
}

function createQueue(): PendingQueue {
  return { items: [], head: 0, liveCount: 0 };
}

function queueFor(table: OriginLockTable, name: string): PendingQueue {
  let queue = table.pendingByName.get(name);
  if (queue === undefined) {
    queue = createQueue();
    table.pendingByName.set(name, queue);
  }
  return queue;
}

function enqueueBack(table: OriginLockTable, request: PendingRequest): void {
  const queue = queueFor(table, request.name);
  request.queue = queue;
  request.slot = queue.items.length;
  queue.items.push(request);
  queue.liveCount += 1;
  table.pendingCount += 1;
  table.pendingOrder.add(request);
}

function enqueueFront(table: OriginLockTable, request: PendingRequest): void {
  const queue = queueFor(table, request.name);
  request.queue = queue;
  if (queue.head > 0) {
    queue.head -= 1;
    queue.items[queue.head] = request;
    request.slot = queue.head;
  } else {
    queue.items.unshift(request);
    request.slot = 0;
    reindexQueue(queue, 1);
  }
  queue.liveCount += 1;
  table.pendingCount += 1;
  // A Set cannot prepend, so a steal rebuilds the order that query() reports.
  const ordered = new Set<PendingRequest>([request]);
  for (const pending of table.pendingOrder) ordered.add(pending);
  table.pendingOrder = ordered;
}

function reindexQueue(queue: PendingQueue, from: number): void {
  for (let index = from; index < queue.items.length; index += 1) {
    const item = queue.items[index];
    if (item !== null && item !== undefined) item.slot = index;
  }
}

function peekQueue(queue: PendingQueue): PendingRequest | null {
  while (queue.head < queue.items.length) {
    const item = queue.items[queue.head];
    if (item !== null && item !== undefined) return item;
    queue.items[queue.head] = null;
    queue.head += 1;
  }
  return null;
}

function compactQueue(queue: PendingQueue): void {
  if (queue.head <= QUEUE_COMPACT_HEAD || queue.head * 2 < queue.items.length) return;
  const remaining = queue.items.slice(queue.head);
  queue.items.length = 0;
  for (const item of remaining) queue.items.push(item);
  queue.head = 0;
  reindexQueue(queue, 0);
}

function removePending(table: OriginLockTable, request: PendingRequest): void {
  const queue = request.queue;
  if (queue === null) return;
  request.queue = null;
  const slot = request.slot;
  request.slot = -1;
  if (slot >= 0 && queue.items[slot] === request) {
    queue.items[slot] = null;
    queue.liveCount -= 1;
    table.pendingCount -= 1;
  }
  table.pendingOrder.delete(request);
  const onAbort = request.onAbort;
  if (onAbort !== null) {
    request.signal?.removeEventListener("abort", onAbort);
    request.onAbort = null;
  }
  if (queue.liveCount === 0) {
    if (table.pendingByName.get(request.name) === queue) table.pendingByName.delete(request.name);
    return;
  }
  compactQueue(queue);
}

function scheduleProcess(state: CoordinatorState, origin: string, name: string): void {
  const table = state.origins.get(origin);
  if (table === undefined) return;
  if (table.scheduledNames.has(name)) return;
  table.scheduledNames.add(name);
  state.schedule(() => {
    const current = state.origins.get(origin);
    if (current === undefined) return;
    current.scheduledNames.delete(name);
    processQueue(state, origin, current, name);
  });
}

function processQueue(
  state: CoordinatorState,
  origin: string,
  table: OriginLockTable,
  name: string,
): void {
  const queue = table.pendingByName.get(name);
  if (queue !== undefined) {
    while (queue.liveCount > 0) {
      const request = peekQueue(queue);
      if (request === null) break;
      if (!isGrantable(table, name, request.mode)) break;
      if (table.heldOrder.size >= MAX_HELD_LOCKS_PER_ORIGIN) {
        removePending(table, request);
        request.deferred.reject(state.domException("Too many held locks.", "QuotaExceededError"));
        continue;
      }
      grantRequest(state, origin, table, request);
    }
  }
  cleanupTable(state, origin, table);
}

function grantRequest(
  state: CoordinatorState,
  origin: string,
  table: OriginLockTable,
  request: PendingRequest,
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
  addHeld(table, held);
  let result: unknown;
  try {
    result = request.callback(lock);
  } catch (error) {
    releaseHeld(state, origin, table, held);
    held.deferred.reject(error);
    return;
  }
  NativePromise.resolve(result).then(
    (value) => {
      if (held.settled) return;
      releaseHeld(state, origin, table, held);
      held.deferred.resolve(value);
    },
    (reason) => {
      if (held.settled) return;
      releaseHeld(state, origin, table, held);
      held.deferred.reject(reason);
    },
  );
}

function releaseHeld(
  state: CoordinatorState,
  origin: string,
  table: OriginLockTable,
  held: HeldLock,
): void {
  if (held.settled) return;
  held.settled = true;
  removeHeld(table, held);
  scheduleProcess(state, origin, held.name);
  cleanupTable(state, origin, table);
}

function abortPending(state: CoordinatorState, origin: string, request: PendingRequest): void {
  const table = state.origins.get(origin);
  if (table === undefined || request.queue === null) return;
  const signal = request.signal;
  const reason =
    signal !== null && signal.reason !== undefined
      ? signal.reason
      : state.domException("The lock request was aborted.", "AbortError");
  removePending(table, request);
  request.deferred.reject(reason);
  scheduleProcess(state, origin, request.name);
  cleanupTable(state, origin, table);
}

function abortReasonOf(domException: DomExceptionFactory, signal: AbortSignalLike): unknown {
  const reason = signal.reason;
  if (reason !== undefined) return reason;
  return domException("The lock request was aborted.", "AbortError");
}

function scheduleNullGrant(
  state: CoordinatorState,
  callback: LockCallback,
  deferred: Deferred,
): void {
  state.schedule(() => {
    let result: unknown;
    try {
      result = callback(null);
    } catch (error) {
      deferred.reject(error);
      return;
    }
    NativePromise.resolve(result).then(
      (value) => {
        deferred.resolve(value);
      },
      (reason) => {
        deferred.reject(reason);
      },
    );
  });
}

function createDeferred(): Deferred {
  let resolve: Settle = (): void => {};
  let reject: (reason: unknown) => void = (): void => {};
  const promise = new NativePromise<unknown>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function managerOf(receiver: unknown): ManagerState | null {
  if (receiver === null) return null;
  if (typeof receiver !== "object" && typeof receiver !== "function") return null;
  return managerStates.get(receiver) ?? null;
}

function lockManagerRequest(this: unknown, ...args: unknown[]): Promise<unknown> {
  try {
    return startRequest(managerOf(this), args);
  } catch (error) {
    return NativePromise.reject(error);
  }
}

function startRequest(manager: ManagerState | null, args: readonly unknown[]): Promise<unknown> {
  if (manager === null) throw new TypeError(ILLEGAL_INVOCATION);
  if (manager.fullyActive() === false) {
    throw manager.domException("Document is not fully active.", "InvalidStateError");
  }
  const origin = manager.origin();
  if (isOpaqueOrigin(origin)) {
    throw manager.domException("Lock request is not allowed in an opaque origin.", "SecurityError");
  }
  if (args.length < 2) {
    throw new TypeError(
      `Failed to execute 'request' on 'LockManager': 2 arguments required, but only ${args.length} present.`,
    );
  }
  const name = String(args[0]);
  const options = parseOptions(manager.env, args.length >= 3 ? args[1] : undefined);
  const callback = args.length >= 3 ? args[2] : args[1];
  if (!isLockCallback(callback)) {
    throw new TypeError(
      "Failed to execute 'request' on 'LockManager': parameter 2 is not of type 'LockGrantedCallback'.",
    );
  }
  if (name.startsWith("-")) {
    throw manager.domException('Lock names starting with "-" are reserved.', "NotSupportedError");
  }
  if (options.steal && options.ifAvailable) {
    throw manager.domException(
      "The 'steal' and 'ifAvailable' options are mutually exclusive.",
      "NotSupportedError",
    );
  }
  if (options.steal && options.mode !== "exclusive") {
    throw manager.domException(
      "The 'steal' option is only supported for exclusive locks.",
      "NotSupportedError",
    );
  }
  if (options.signal !== null && options.steal) {
    throw manager.domException(
      "The 'signal' and 'steal' options are mutually exclusive.",
      "NotSupportedError",
    );
  }
  if (options.signal !== null && options.ifAvailable) {
    throw manager.domException(
      "The 'signal' and 'ifAvailable' options are mutually exclusive.",
      "NotSupportedError",
    );
  }
  const signal = options.signal;
  if (signal !== null && signal.aborted) {
    return NativePromise.reject(abortReasonOf(manager.domException, signal));
  }
  const state = coordinatorStateOf(manager.coordinator);
  const existing = state.origins.get(origin);
  if (options.ifAvailable && !availableNow(existing, name, options.mode)) {
    const deferred = createDeferred();
    scheduleNullGrant(state, callback, deferred);
    return deferred.promise;
  }
  const table = existing ?? tableFor(state, origin);
  if (table.pendingCount >= MAX_PENDING_REQUESTS_PER_ORIGIN) {
    cleanupTable(state, origin, table);
    throw manager.domException("Too many pending lock requests.", "QuotaExceededError");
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
    slot: -1,
  };
  if (signal !== null) {
    const onAbort = (): void => {
      abortPending(state, origin, request);
    };
    request.onAbort = onAbort;
    signal.addEventListener("abort", onAbort, { once: true });
  }
  if (options.steal) {
    breakHeldLocks(state, table, name);
    enqueueFront(table, request);
  } else {
    enqueueBack(table, request);
  }
  scheduleProcess(state, origin, name);
  return deferred.promise;
}

function parseOptions(env: WebLocksEnv, value: unknown): ParsedOptions {
  if (value === undefined || value === null) return DEFAULT_OPTIONS;
  if (typeof value !== "object" && typeof value !== "function") {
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
  if (signal !== null && !isAbortSignal(signal, env.AbortSignal)) {
    throw new TypeError(
      "Failed to execute 'request' on 'LockManager': Failed to read the 'signal' property from 'LockOptions': The provided value is not of type 'AbortSignal'.",
    );
  }
  return {
    mode,
    ifAvailable: Boolean(Reflect.get(value, "ifAvailable")),
    steal: Boolean(Reflect.get(value, "steal")),
    signal,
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
  if (ctor !== undefined) return Object.prototype.isPrototypeOf.call(ctor.prototype, value);
  return (
    typeof Reflect.get(value, "aborted") === "boolean" &&
    typeof Reflect.get(value, "addEventListener") === "function" &&
    typeof Reflect.get(value, "removeEventListener") === "function"
  );
}

function isOpaqueOrigin(origin: string): boolean {
  return origin === "" || origin === "null" || origin.startsWith("opaque:");
}

function lockManagerQuery(this: unknown): Promise<LockManagerSnapshotValue> {
  try {
    return querySnapshot(managerOf(this));
  } catch (error) {
    return NativePromise.reject(error);
  }
}

function querySnapshot(manager: ManagerState | null): Promise<LockManagerSnapshotValue> {
  if (manager === null) throw new TypeError(ILLEGAL_INVOCATION);
  if (manager.fullyActive() === false) {
    throw manager.domException("Document is not fully active.", "InvalidStateError");
  }
  const origin = manager.origin();
  if (isOpaqueOrigin(origin)) {
    throw manager.domException("Lock query is not allowed in an opaque origin.", "SecurityError");
  }
  const state = coordinatorStateOf(manager.coordinator);
  const table = state.origins.get(origin);
  const held: LockInfoSnapshot[] = [];
  const pending: LockInfoSnapshot[] = [];
  if (table !== undefined) {
    for (const lock of table.heldOrder) {
      held.push({ name: lock.name, mode: lock.mode, clientId: lock.clientId });
    }
    for (const request of table.pendingOrder) {
      pending.push({ name: request.name, mode: request.mode, clientId: request.clientId });
    }
  }
  return NativePromise.resolve({ held, pending });
}

function lockNameGetter(this: unknown): string {
  return lockStateOf(this).name;
}

function lockModeGetter(this: unknown): LockModeValue {
  return lockStateOf(this).mode;
}

function lockStateOf(receiver: unknown): LockState {
  if (receiver === null || (typeof receiver !== "object" && typeof receiver !== "function")) {
    throw new TypeError(ILLEGAL_INVOCATION);
  }
  const state = lockStates.get(receiver);
  if (state === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return state;
}

function makeInterface(name: string): InterfaceParts {
  const ctor: Function = function (token?: unknown): void {
    if (token !== CONSTRUCT_TOKEN) throw new TypeError(ILLEGAL_CONSTRUCTOR);
  };
  Object.defineProperty(ctor, "name", { value: name, configurable: true });
  Object.defineProperty(ctor, "length", { value: 0, configurable: true });
  const proto: object = ctor.prototype;
  Object.defineProperty(proto, Symbol.toStringTag, { value: name, configurable: true });
  return { ctor, proto };
}

function defineMethod(proto: object, name: string, method: Function, length: number): void {
  Object.defineProperty(method, "name", { value: name, configurable: true });
  Object.defineProperty(method, "length", { value: length, configurable: true });
  Object.defineProperty(proto, name, {
    value: method,
    writable: true,
    configurable: true,
    enumerable: true,
  });
}

function defineGetter(proto: object, name: string, get: (this: unknown) => unknown): void {
  Object.defineProperty(get, "name", { value: `get ${name}`, configurable: true });
  Object.defineProperty(proto, name, { get, configurable: true, enumerable: true });
}

function defineAccessor(target: object, name: string, get: () => object): void {
  Object.defineProperty(target, name, { get, configurable: true, enumerable: true });
}

function defineLocksGetter(env: WebLocksEnv, locks: object): void {
  const get = (): object => locks;
  const proto = env.navigatorProto;
  if (proto === undefined) {
    defineAccessor(env.navigator, "locks", get);
    return;
  }
  defineAccessor(proto, "locks", get);
  if (!Object.prototype.isPrototypeOf.call(proto, env.navigator)) {
    defineAccessor(env.navigator, "locks", get);
  }
}

function defineGlobal(global: Record<PropertyKey, unknown>, key: string, value: unknown): void {
  Object.defineProperty(global, key, {
    value,
    writable: true,
    configurable: true,
    enumerable: true,
  });
}

function domExceptionFactory(ctor: DomExceptionConstructor | undefined): DomExceptionFactory {
  if (ctor !== undefined) {
    return (message: string, name: string): Error => new ctor(message, name);
  }
  return realmDomException;
}

function realmDomException(message: string, name: string): unknown {
  const ctor: unknown = Reflect.get(globalThis, "DOMException");
  if (typeof ctor === "function") return Reflect.construct(ctor, [message, name]);
  const fallback = new Error(message);
  fallback.name = name;
  return fallback;
}

function nextClientId(): string {
  clientIdCounter += 1;
  const random = Math.floor(Math.random() * 0x100000000).toString(36);
  return `client-${clientIdCounter.toString(36)}-${random}`;
}
