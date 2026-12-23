// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The Observable API and EventTarget#when. The WPT dom/observable tests are the
// contract here; only the operators and conversion paths they exercise exist.

import { KsErrorEvent } from "./events/event.js";
import { ksGlobal } from "./state.js";
import { finalizeInterface } from "./webidl.js";

interface Observer {
  next?: (value: unknown) => void;
  error?: (error: unknown) => void;
  complete?: () => void;
}

interface SubscribeOptions {
  signal?: AbortSignal;
}

interface Producer {
  observable: Observable;
  subscriber: Subscriber;
}

type Mapper = (value: unknown, index: number) => unknown;
type Predicate = (value: unknown, index: number) => unknown;
type Reducer = (accumulator: unknown, value: unknown, index: number) => unknown;
type Visitor = (value: unknown, index: number) => void;
type CatchCallback = (error: unknown) => unknown;

const INTERNAL = Symbol("ks-observable-internal");
const producers = new WeakMap<Observable, Producer>();

// Closing a subscription is an abort algorithm on the subscription's signal, so
// it runs before that signal fires "abort". The platform exposes no abort
// algorithms to script, so hooks run from a bridge on AbortController.prototype.abort;
// a listener is the fallback for AbortSignal.timeout() and AbortSignal.any().
const ownedSignals = new WeakSet<AbortSignal>();
const closeHooks = new WeakMap<AbortSignal, Array<(reason: unknown) => void>>();

let abortBridgeInstalled = false;

function isAbortSignal(value: unknown): value is AbortSignal {
  return (
    isObject(value) &&
    typeof Reflect.get(value, "aborted") === "boolean" &&
    typeof Reflect.get(value, "addEventListener") === "function"
  );
}

// Idempotent: a document may finalize more than once, and a page can load the
// shim repeatedly, so only the first wrap is kept.
// https://dom.spec.whatwg.org/#abortsignal-signal-abort
export function installAbortAlgorithmBridge(): void {
  if (abortBridgeInstalled) return;
  const controller: unknown = AbortController;
  if (typeof controller !== "function") return;
  const proto: unknown = Reflect.get(controller, "prototype");
  if (!isObject(proto)) return;
  const nativeAbort: unknown = Reflect.get(proto, "abort");
  if (typeof nativeAbort !== "function") return;
  abortBridgeInstalled = true;
  try {
    Object.defineProperty(proto, "abort", {
      value: function abort(this: AbortController, ...args: unknown[]): void {
        const signal: unknown = Reflect.get(this, "signal");
        if (!isAbortSignal(signal) || signal.aborted) {
          Reflect.apply(nativeAbort, this, args);
          return;
        }
        const hasReason = args.length > 0 && args[0] !== undefined;
        const reason = hasReason ? args[0] : defaultAbortReason();
        // Run the abort algorithms first, then mark the signal aborted and fire
        // its event, so a throwing algorithm still leaves the signal aborted.
        let hookError: unknown;
        let hookThrew = false;
        try {
          runCloseHooks(signal, reason);
        } catch (error) {
          hookError = error;
          hookThrew = true;
        }
        Reflect.apply(nativeAbort, this, hasReason ? [reason] : []);
        if (hookThrew) throw hookError;
      },
      writable: true,
      configurable: true,
      enumerable: false,
    });
  } catch {
    // A page can freeze the prototype. The listener fallback still closes
    // subscriptions, only after the signal's own "abort" event.
  }
}

// The returned disposer removes the hook, so a subscription that closes normally
// does not leave a registration behind on its parent signal.
function addCloseHook(signal: AbortSignal, hook: (reason: unknown) => void): () => void {
  installAbortAlgorithmBridge();
  const hooks = closeHooks.get(signal);
  if (hooks === undefined) closeHooks.set(signal, [hook]);
  else hooks.push(hook);
  return () => {
    const current = closeHooks.get(signal);
    if (current === undefined) return;
    const index = current.indexOf(hook);
    if (index !== -1) current.splice(index, 1);
    if (current.length === 0) closeHooks.delete(signal);
  };
}

// Every algorithm runs even when one throws; the first error is rethrown so the
// caller still observes it.
function runCloseHooks(signal: AbortSignal, reason: unknown): void {
  const hooks = closeHooks.get(signal);
  if (hooks === undefined) return;
  closeHooks.delete(signal);
  let firstError: unknown;
  let threw = false;
  for (const hook of hooks) {
    try {
      hook(reason);
    } catch (error) {
      if (!threw) {
        firstError = error;
        threw = true;
      }
    }
  }
  if (threw) throw firstError;
}

function defaultAbortReason(): DOMException {
  return new DOMException("signal is aborted without reason", "AbortError");
}

function isObject(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

// A detached document has no browsing context (its defaultView is not an object),
// or its frame has been removed from the tree. Only a detached answer is cached:
// a document cannot re-attach, while caching "attached" would survive a frame
// removal and keep delivering to a detached document.
const detachedDocs = new WeakSet<object>();

function isDetachedDocument(): boolean {
  const doc: unknown = ksGlobal.document;
  if (!isObject(doc)) return false;
  if (detachedDocs.has(doc)) return true;
  const view: unknown = Reflect.get(doc, "defaultView");
  if (!isObject(view)) {
    detachedDocs.add(doc);
    return true;
  }
  const frameElement: unknown = Reflect.get(view, "frameElement");
  if (isObject(frameElement) && Reflect.get(frameElement, "isConnected") === false) {
    detachedDocs.add(doc);
    return true;
  }
  return false;
}

// An error listener that throws is reported again; the guard stops that from
// recursing through the same dispatch.
let reportingUnhandled = false;

function reportUnhandled(thrown: unknown, lineno = 1, colno = 1): void {
  if (reportingUnhandled) return;
  reportingUnhandled = true;
  try {
    if (isDetachedDocument()) return;
    const win: unknown = ksGlobal.window;
    if (!isObject(win)) return;
    const dispatch: unknown = Reflect.get(win, "dispatchEvent");
    if (typeof dispatch !== "function") return;
    let message = "Uncaught " + String(thrown);
    try {
      const messageValue: unknown = thrown ? Reflect.get(Object(thrown), "message") : undefined;
      if (messageValue) message = "Uncaught Error: " + String(messageValue);
    } catch {}
    try {
      const event = new KsErrorEvent("error", {
        message,
        error: thrown,
        cancelable: true,
        bubbles: false,
        lineno,
        colno,
      });
      Reflect.apply(dispatch, win, [event]);
    } catch {}
  } finally {
    reportingUnhandled = false;
  }
}

function toObserver(value: unknown): Observer {
  if (value === undefined || value === null) return {};
  if (typeof value === "function") return { next: value as (value: unknown) => void };
  if (!isObject(value)) throw new TypeError("Observable subscriber must be an object or function");
  const observer: Observer = {};
  const next: unknown = Reflect.get(value, "next");
  const error: unknown = Reflect.get(value, "error");
  const complete: unknown = Reflect.get(value, "complete");
  if (next !== undefined) {
    if (typeof next !== "function") throw new TypeError("Subscriber.next must be a function");
    observer.next = next as (value: unknown) => void;
  }
  if (error !== undefined) {
    if (typeof error !== "function") throw new TypeError("Subscriber.error must be a function");
    observer.error = error as (error: unknown) => void;
  }
  if (complete !== undefined) {
    if (typeof complete !== "function")
      throw new TypeError("Subscriber.complete must be a function");
    observer.complete = complete as () => void;
  }
  return observer;
}

function toOptions(value: unknown): SubscribeOptions {
  if (value === undefined || value === null) return {};
  if (!isObject(value)) throw new TypeError("SubscribeOptions must be an object");
  const signal: unknown = Reflect.get(value, "signal");
  if (signal === undefined) return {};
  if (!(signal instanceof AbortSignal))
    throw new TypeError("SubscribeOptions.signal must be an AbortSignal");
  return { signal };
}

function abortReason(signal: AbortSignal | undefined): unknown {
  if (signal && signal.reason !== undefined) return signal.reason;
  return new DOMException("The operation was aborted.", "AbortError");
}

function toUnsignedLongLong(value: unknown): bigint {
  // Number() would silently convert a BigInt, but WebIDL rejects it.
  if (typeof value === "bigint") {
    throw new TypeError("Cannot convert a BigInt value to a number");
  }
  // Let Number() throw for Symbol and for a throwing valueOf.
  const number = Number(value);
  if (!Number.isFinite(number)) return 0n;
  return BigInt.asUintN(64, BigInt(Math.trunc(number)));
}

function asMapper(value: unknown): Mapper {
  if (typeof value !== "function")
    throw new TypeError("Observable operator callback must be a function");
  return value as Mapper;
}

function asPredicate(value: unknown): Predicate {
  if (typeof value !== "function") throw new TypeError("Observable predicate must be a function");
  return value as Predicate;
}

function asReducer(value: unknown): Reducer {
  if (typeof value !== "function") throw new TypeError("Observable reducer must be a function");
  return value as Reducer;
}

function asVisitor(value: unknown): Visitor {
  if (typeof value !== "function") throw new TypeError("Observable visitor must be a function");
  return value as Visitor;
}

function asCatchCallback(value: unknown): CatchCallback {
  if (typeof value !== "function")
    throw new TypeError("Observable catch callback must be a function");
  return value as CatchCallback;
}

function asVoidFunction(value: unknown): () => void {
  if (typeof value !== "function") throw new TypeError("Observable callback must be a function");
  return value as () => void;
}

function getMethod(
  value: object,
  key: symbol,
): ((this: unknown, ...args: unknown[]) => unknown) | undefined {
  const method: unknown = Reflect.get(value, key);
  if (method === undefined || method === null) return undefined;
  if (typeof method !== "function") throw new TypeError(String(key) + " is not a function");
  return method as (this: unknown, ...args: unknown[]) => unknown;
}

function getSyncIterator(value: object): object {
  const method = getMethod(value, Symbol.iterator);
  if (!method) throw new TypeError("Value is not iterable");
  const iterator: unknown = Reflect.apply(method, value, []);
  if (!isObject(iterator)) throw new TypeError("Iterator must be an object");
  return iterator;
}

function getAsyncIterator(value: object): object {
  const asyncMethod = getMethod(value, Symbol.asyncIterator);
  if (asyncMethod) {
    const iterator: unknown = Reflect.apply(asyncMethod, value, []);
    if (!isObject(iterator)) throw new TypeError("Iterator must be an object");
    return iterator;
  }
  const syncMethod = getMethod(value, Symbol.iterator);
  if (!syncMethod) throw new TypeError("Value is not async iterable or iterable");
  const iterator: unknown = Reflect.apply(syncMethod, value, []);
  if (!isObject(iterator)) throw new TypeError("Iterator must be an object");
  return iterator;
}

function closeSyncIterator(iterator: object, reason: unknown): void {
  const returnMethod: unknown = Reflect.get(iterator, "return");
  if (typeof returnMethod !== "function") return;
  const result: unknown = Reflect.apply(returnMethod, iterator, [reason]);
  if (!isObject(result)) throw new TypeError("Iterator.return() must return an Object");
}

function closeAsyncIterator(iterator: object, reason: unknown): void {
  let returnMethod: unknown;
  let result: unknown;
  // A throwing `return` getter is reported asynchronously, like a rejected close.
  try {
    returnMethod = Reflect.get(iterator, "return");
    if (returnMethod === undefined || returnMethod === null) return;
    if (typeof returnMethod !== "function") {
      Promise.reject(new TypeError("Iterator.return is not a function"));
      return;
    }
    result = Reflect.apply(returnMethod, iterator, [reason]);
  } catch (error) {
    Promise.reject(error);
    return;
  }
  Promise.resolve(result).then((value) => {
    if (!isObject(value)) throw new TypeError("Iterator.return() must return an Object");
  });
}

function subscribeSyncIterable(subscriber: Subscriber, value: object): void {
  if (subscriber.signal.aborted) return;
  let iterator: object;
  try {
    iterator = getSyncIterator(value);
  } catch (error) {
    subscriber.error(error);
    return;
  }
  if (subscriber.signal.aborted) return;
  let finished = false;
  let returnCalled = false;
  // Closing the iterator is an abort algorithm on the subscriber's signal, not a
  // teardown: a throwing `return()` must reach the caller of `abort()`, which
  // teardown error reporting would swallow.
  const releaseCloseHook = addCloseHook(subscriber.signal, (reason) => {
    if (finished || returnCalled) return;
    returnCalled = true;
    closeSyncIterator(iterator, reason);
  });
  const stop = (): void => {
    finished = true;
    releaseCloseHook();
  };
  while (!subscriber.signal.aborted) {
    let nextMethod: unknown;
    try {
      nextMethod = Reflect.get(iterator, "next");
    } catch (error) {
      stop();
      subscriber.error(error);
      return;
    }
    if (typeof nextMethod !== "function") {
      stop();
      subscriber.error(new TypeError("Iterator.next is not a function"));
      return;
    }
    let result: unknown;
    try {
      result = Reflect.apply(nextMethod, iterator, []);
    } catch (error) {
      stop();
      subscriber.error(error);
      return;
    }
    if (!isObject(result)) {
      stop();
      subscriber.error(new TypeError("Iterator result must be an object"));
      return;
    }
    let done: unknown;
    try {
      done = Reflect.get(result, "done");
    } catch (error) {
      stop();
      subscriber.error(error);
      return;
    }
    if (done) {
      stop();
      subscriber.complete();
      return;
    }
    let current: unknown;
    try {
      current = Reflect.get(result, "value");
    } catch (error) {
      stop();
      subscriber.error(error);
      return;
    }
    subscriber.next(current);
  }
}

function subscribeAsyncIterable(subscriber: Subscriber, value: object): void {
  if (subscriber.signal.aborted) return;
  let iterator: object;
  try {
    iterator = getAsyncIterator(value);
  } catch (error) {
    subscriber.error(error);
    return;
  }
  if (subscriber.signal.aborted) return;
  let finished = false;
  let returnCalled = false;
  const fail = (error: unknown): void => {
    if (finished) return;
    finished = true;
    subscriber.error(error);
  };
  const failLater = (error: unknown): void => {
    if (finished) return;
    queueMicrotask(() => fail(error));
  };
  subscriber.addTeardown(() => {
    if (finished || returnCalled) return;
    returnCalled = true;
    closeAsyncIterator(iterator, subscriber.signal.reason);
  });
  const step = (): void => {
    let nextMethod: unknown;
    try {
      nextMethod = Reflect.get(iterator, "next");
    } catch (error) {
      failLater(error);
      return;
    }
    if (typeof nextMethod !== "function") {
      failLater(new TypeError("Iterator.next is not a function"));
      return;
    }
    let result: unknown;
    try {
      result = Reflect.apply(nextMethod, iterator, []);
    } catch (error) {
      failLater(error);
      return;
    }
    Promise.resolve(result).then(
      (iterResult) => {
        if (!isObject(iterResult)) {
          fail(new TypeError("Iterator result must be an object"));
          return;
        }
        let done: unknown;
        try {
          done = Reflect.get(iterResult, "done");
        } catch (error) {
          fail(error);
          return;
        }
        if (done) {
          finished = true;
          if (!subscriber.signal.aborted) subscriber.complete();
          return;
        }
        let current: unknown;
        try {
          current = Reflect.get(iterResult, "value");
        } catch (error) {
          fail(error);
          return;
        }
        if (subscriber.signal.aborted) return;
        subscriber.next(current);
        if (!subscriber.signal.aborted) step();
      },
      (error) => {
        if (!subscriber.signal.aborted) fail(error);
      },
    );
  };
  step();
}

export class Subscriber {
  _observer: Observer | null;
  _controller: AbortController;
  _signal: AbortSignal;
  _active = true;
  _teardowns: Array<() => void> = [];
  _parent: Subscriber | null = null;
  _pendingParentFinish: Subscriber | null = null;
  _producer: Producer | null = null;
  _observers: Subscriber[] = [];
  _isProducer = false;
  _teardownsRun = false;
  _reportLineno = 1;
  _reportColno = 1;
  _releaseSignal: (() => void) | null = null;

  constructor(token: symbol, observer?: Observer) {
    if (token !== INTERNAL) throw new TypeError("Illegal constructor");
    this._observer = observer ?? null;
    this._controller = new AbortController();
    this._signal = this._controller.signal;
    ownedSignals.add(this._signal);
  }

  get active(): boolean {
    return this._active;
  }

  get signal(): AbortSignal {
    return this._signal;
  }

  next(value: unknown): void {
    if (this._isProducer) {
      if (this._observers.length === 0) return;
      const snapshot = this._observers.slice();
      for (const subscriber of snapshot) subscriber._emitNext(value);
      return;
    }
    this._emitNext(value);
  }

  error(error: unknown): void {
    if (!this._active && !(this._isProducer && this._observers.length > 0)) {
      reportUnhandled(error, this._reportLineno, this._reportColno);
      return;
    }
    this._closeAll("error", error);
  }

  complete(): void {
    if (!this._active && !(this._isProducer && this._observers.length > 0)) return;
    this._closeAll("complete", undefined);
  }

  addTeardown(teardown: () => void): void {
    if (typeof teardown !== "function") throw new TypeError("Teardown must be a function");
    if (
      this._teardownsRun ||
      (!this._active && !(this._isProducer && this._observers.length > 0))
    ) {
      this._runTeardown(teardown);
      return;
    }
    this._teardowns.push(teardown);
  }

  _setReportLocation(lineno: number, colno: number): void {
    this._reportLineno = lineno;
    this._reportColno = colno;
  }

  _releaseCloseRegistration(): void {
    const release = this._releaseSignal;
    this._releaseSignal = null;
    if (release !== null) release();
  }

  _closeDetached(): void {
    if (!this._active) return;
    this._active = false;
    this._controller.abort();
    this._teardownsRun = true;
  }

  _emitNext(value: unknown): void {
    if (!this._active || this._signal.aborted || isDetachedDocument()) return;
    const observer = this._observer;
    const next = observer?.next;
    if (typeof next !== "function") return;
    try {
      next(value);
    } catch (error) {
      reportUnhandled(error);
    }
  }

  // https://wicg.github.io/observable/#close-a-subscription: mark the
  // subscriber inactive, close dependent subscriptions, abort its signal, then
  // run its teardowns in reverse order.
  _close(reason?: unknown): void {
    if (!this._active) return;
    if (this._isProducer) {
      const index = this._observers.indexOf(this);
      if (index !== -1) this._observers.splice(index, 1);
      if (this._observers.length > 0) {
        // Other subscriptions share this producer, so it stays open for them.
        this._active = false;
        return;
      }
    } else {
      this._detachFromParent();
    }
    this._active = false;
    const effective = reason === undefined ? defaultAbortReason() : reason;
    // An abort algorithm that throws, such as a sync iterator's return(), must
    // not keep the signal aborted-early or the teardowns from running; the
    // caller still receives the error once the close has finished.
    let hookError: unknown;
    let hookThrew = false;
    try {
      runCloseHooks(this._signal, effective);
    } catch (error) {
      hookError = error;
      hookThrew = true;
    }
    this._controller.abort(effective);
    this._finishClose();
    if (hookThrew) throw hookError;
  }

  _finishClose(): void {
    this._releaseCloseRegistration();
    if (this._teardownsRun) return;
    if (this._isProducer) {
      if (this._observers.length === 0) this._finishProducer();
      return;
    }
    this._teardownsRun = true;
    this._runTeardowns();
    const parent = this._pendingParentFinish;
    this._pendingParentFinish = null;
    if (parent) parent._finishProducer();
  }

  _detachFromParent(): void {
    const parent = this._parent;
    if (!parent) return;
    this._parent = null;
    const index = parent._observers.indexOf(this);
    if (index !== -1) parent._observers.splice(index, 1);
    if (parent._observers.length === 0) this._pendingParentFinish = parent;
  }

  _finishProducer(): void {
    this._releaseCloseRegistration();
    if (this._teardownsRun) return;
    this._teardownsRun = true;
    if (!this._signal.aborted) {
      runCloseHooks(this._signal, defaultAbortReason());
      this._controller.abort();
    }
    this._runTeardowns();
    const producer = this._producer;
    this._producer = null;
    if (producer && producers.get(producer.observable) === producer) {
      producers.delete(producer.observable);
    }
  }

  _closeAll(kind: "complete" | "error", value: unknown): void {
    this._releaseCloseRegistration();
    if (!this._isProducer) this._detachFromParent();
    this._active = false;
    const observers = this._isProducer ? this._observers.slice() : [this];
    if (this._isProducer) this._observers.length = 0;
    const effective = kind === "error" ? value : defaultAbortReason();
    runCloseHooks(this._signal, effective);
    this._controller.abort(effective);
    if (this._isProducer) {
      this._finishProducer();
    } else {
      if (!this._teardownsRun) {
        this._teardownsRun = true;
        this._runTeardowns();
      }
      const parent = this._pendingParentFinish;
      this._pendingParentFinish = null;
      if (parent) parent._finishProducer();
    }
    for (const subscriber of observers) {
      if (subscriber !== this) subscriber._closeChild();
    }
    if (isDetachedDocument()) return;
    for (const subscriber of observers) {
      if (kind === "error") subscriber._notifyError(value);
      else subscriber._notifyComplete();
    }
  }

  _closeChild(): void {
    this._releaseCloseRegistration();
    if (!this._active) return;
    this._active = false;
    runCloseHooks(this._signal, defaultAbortReason());
    this._controller.abort();
    if (!this._teardownsRun) {
      this._teardownsRun = true;
      this._runTeardowns();
    }
  }

  _runTeardowns(): void {
    while (this._teardowns.length > 0) {
      const teardown = this._teardowns.pop();
      if (teardown) this._runTeardown(teardown);
    }
  }

  _runTeardown(teardown: () => void): void {
    try {
      teardown();
    } catch (error) {
      reportUnhandled(error);
    }
  }

  _notifyComplete(): void {
    const observer = this._observer;
    this._observer = null;
    const complete = observer?.complete;
    if (typeof complete !== "function") return;
    try {
      complete();
    } catch (error) {
      reportUnhandled(error);
    }
  }

  _notifyError(error: unknown): void {
    const observer = this._observer;
    this._observer = null;
    const handler = observer?.error;
    if (typeof handler !== "function") {
      reportUnhandled(error, this._reportLineno, this._reportColno);
      return;
    }
    try {
      handler(error);
    } catch (thrown) {
      reportUnhandled(thrown);
    }
  }
}

interface PromiseControls {
  resolve(value?: unknown): void;
  reject(reason: unknown): void;
  done(): boolean;
}

function promiseOperator(
  source: Observable,
  options: unknown,
  build: (controls: PromiseControls, getSubscriber: () => Subscriber | null) => Observer,
): Promise<unknown> {
  const { signal } = toOptions(options);
  return new Promise((resolve, reject) => {
    let settled = false;
    let subscriber: Subscriber | null = null;
    let releaseAbort: (() => void) | null = null;
    const finish = (callback: (value?: unknown) => void, value?: unknown): void => {
      if (settled) return;
      settled = true;
      const release = releaseAbort;
      releaseAbort = null;
      if (release !== null) release();
      callback(value);
    };
    const rejectWith = (reason: unknown): void => finish(reject, reason);
    if (signal) {
      if (signal.aborted) finish(reject, abortReason(signal));
      else {
        // Rejecting from the signal's abort algorithms settles the operator
        // promise synchronously inside abort(), alongside the subscriber close.
        const releaseHook = addCloseHook(signal, rejectWith);
        const onAbort = (): void => rejectWith(abortReason(signal));
        signal.addEventListener("abort", onAbort, { once: true });
        releaseAbort = () => {
          releaseHook();
          signal.removeEventListener("abort", onAbort);
        };
      }
    }
    const controls: PromiseControls = {
      resolve: (value) => finish(resolve, value),
      reject: (reason) => finish(reject, reason),
      done: () => settled,
    };
    const observer = build(controls, () => subscriber);
    source._subscribe(observer, signal, (next) => {
      subscriber = next;
    });
  });
}

export class Observable {
  _callback: (subscriber: Subscriber) => void;

  constructor(callback?: (subscriber: Subscriber) => void) {
    if (typeof callback !== "function")
      throw new TypeError("Observable constructor requires a callback");
    this._callback = callback;
  }

  subscribe(observer?: unknown, options?: unknown): undefined {
    const { signal } = toOptions(options);
    this._subscribe(toObserver(observer), signal);
    return undefined;
  }

  _subscribe(
    observer: Observer,
    signal?: AbortSignal,
    onSubscriber?: (subscriber: Subscriber) => void,
  ): Subscriber {
    const subscriber = new Subscriber(INTERNAL, observer);
    if (onSubscriber) onSubscriber(subscriber);
    if (isDetachedDocument()) {
      subscriber._closeDetached();
      return subscriber;
    }
    const aborted = signal !== undefined && signal.aborted;
    if (signal !== undefined && !aborted) {
      // Close from the signal's abort algorithms, so the subscriber's own
      // "abort" event and teardowns run before the signal's. The listener is the
      // fallback for AbortSignal.timeout()/any(); `_close` is idempotent, so the
      // two registrations never close twice.
      const releaseHook = addCloseHook(signal, (reason) => subscriber._close(reason));
      if (ownedSignals.has(signal)) {
        subscriber._releaseSignal = releaseHook;
      } else {
        const onAbort = (): void => subscriber._close(abortReason(signal));
        signal.addEventListener("abort", onAbort, { once: true });
        subscriber._releaseSignal = () => {
          releaseHook();
          signal.removeEventListener("abort", onAbort);
        };
      }
    }
    let producer = producers.get(this);
    if (!producer || !producer.subscriber._active || producer.subscriber._observers.length === 0) {
      producer = { observable: this, subscriber };
      producers.set(this, producer);
      subscriber._isProducer = true;
      subscriber._producer = producer;
      subscriber._observers.push(subscriber);
      if (aborted) subscriber._close(abortReason(signal));
      try {
        Reflect.apply(this._callback, undefined, [subscriber]);
      } catch (error) {
        subscriber.error(error);
      }
      return subscriber;
    }
    subscriber._parent = producer.subscriber;
    producer.subscriber._observers.push(subscriber);
    if (aborted) subscriber._close(abortReason(signal));
    return subscriber;
  }

  static from(value: unknown): Observable {
    if (value instanceof Observable) return value;
    if (!isObject(value)) {
      throw new TypeError(
        "Observable.from() expects an Observable, iterable, async iterable, or Promise",
      );
    }
    if (getMethod(value, Symbol.asyncIterator) !== undefined) {
      return new Observable((subscriber) => subscribeAsyncIterable(subscriber, value));
    }
    if (getMethod(value, Symbol.iterator) !== undefined) {
      return new Observable((subscriber) => subscribeSyncIterable(subscriber, value));
    }
    if (value instanceof Promise) {
      return new Observable((subscriber) => {
        Promise.resolve(value).then(
          (result) => {
            if (subscriber.signal.aborted) return;
            subscriber.next(result);
            subscriber.complete();
          },
          (error) => {
            subscriber._setReportLocation(0, 0);
            subscriber.error(error);
          },
        );
      });
    }
    throw new TypeError(
      "Observable.from() expects an Observable, iterable, async iterable, or Promise",
    );
  }

  takeUntil(value: unknown): Observable {
    const notifier = Observable.from(value);
    return new Observable((subscriber) => {
      let notifierFired = false;
      notifier._subscribe(
        {
          next: () => {
            notifierFired = true;
            subscriber.complete();
          },
          error: () => {
            notifierFired = true;
            subscriber.complete();
          },
          complete: () => {},
        },
        subscriber.signal,
      );
      if (notifierFired) return;
      this._subscribe(
        {
          next: (current) => subscriber.next(current),
          error: (error) => subscriber.error(error),
          complete: () => subscriber.complete(),
        },
        subscriber.signal,
      );
    });
  }

  map(mapper: unknown): Observable {
    const project = asMapper(mapper);
    return new Observable((subscriber) => {
      let index = 0;
      this._subscribe(
        {
          next: (value) => {
            let result: unknown;
            try {
              result = project(value, index++);
            } catch (error) {
              subscriber.error(error);
              return;
            }
            subscriber.next(result);
          },
          error: (error) => subscriber.error(error),
          complete: () => subscriber.complete(),
        },
        subscriber.signal,
      );
    });
  }

  filter(predicate: unknown): Observable {
    const test = asPredicate(predicate);
    return new Observable((subscriber) => {
      let index = 0;
      this._subscribe(
        {
          next: (value) => {
            let keep: unknown;
            try {
              keep = test(value, index++);
            } catch (error) {
              subscriber.error(error);
              return;
            }
            if (keep) subscriber.next(value);
          },
          error: (error) => subscriber.error(error),
          complete: () => subscriber.complete(),
        },
        subscriber.signal,
      );
    });
  }

  take(amount: unknown): Observable {
    const limit = toUnsignedLongLong(amount);
    if (limit === 0n) {
      return new Observable((subscriber) => subscriber.complete());
    }
    return new Observable((subscriber) => {
      let remaining = limit;
      this._subscribe(
        {
          next: (value) => {
            if (remaining <= 0n) return;
            remaining -= 1n;
            subscriber.next(value);
            if (remaining === 0n) subscriber.complete();
          },
          error: (error) => subscriber.error(error),
          complete: () => subscriber.complete(),
        },
        subscriber.signal,
      );
    });
  }

  drop(amount: unknown): Observable {
    const limit = toUnsignedLongLong(amount);
    return new Observable((subscriber) => {
      let remaining = limit;
      this._subscribe(
        {
          next: (value) => {
            if (remaining > 0n) {
              remaining -= 1n;
              return;
            }
            subscriber.next(value);
          },
          error: (error) => subscriber.error(error),
          complete: () => subscriber.complete(),
        },
        subscriber.signal,
      );
    });
  }

  flatMap(mapper: unknown): Observable {
    const project = asMapper(mapper);
    return new Observable((subscriber) => {
      const queue: Observable[] = [];
      let head = 0;
      let index = 0;
      let active = false;
      let sourceDone = false;
      let stopped = false;
      let draining = false;
      const drain = (): void => {
        if (draining) return;
        draining = true;
        try {
          while (!stopped && !active && head < queue.length) {
            const inner = queue[head++];
            if (!inner) break;
            active = true;
            let completedSynchronously = false;
            inner._subscribe(
              {
                next: (value) => subscriber.next(value),
                error: (error) => {
                  active = false;
                  stopped = true;
                  subscriber.error(error);
                },
                complete: () => {
                  active = false;
                  completedSynchronously = true;
                  drain();
                },
              },
              subscriber.signal,
            );
            if (!completedSynchronously) break;
          }
          // Reclaim the consumed prefix so a long-lived source does not grow the
          // array without bound now that entries are not shifted off.
          if (head === queue.length) {
            queue.length = 0;
            head = 0;
          }
          if (!stopped && !active && queue.length === 0 && sourceDone) {
            stopped = true;
            subscriber.complete();
          }
        } finally {
          draining = false;
        }
      };
      subscriber.addTeardown(() => {
        stopped = true;
        queue.length = 0;
        head = 0;
      });
      this._subscribe(
        {
          next: (value) => {
            if (stopped) return;
            let inner: Observable;
            try {
              inner = Observable.from(project(value, index++));
            } catch (error) {
              stopped = true;
              subscriber.error(error);
              return;
            }
            queue.push(inner);
            drain();
          },
          error: (error) => {
            if (stopped) return;
            stopped = true;
            subscriber.error(error);
          },
          complete: () => {
            sourceDone = true;
            drain();
          },
        },
        subscriber.signal,
      );
    });
  }

  switchMap(mapper: unknown): Observable {
    const project = asMapper(mapper);
    return new Observable((subscriber) => {
      let index = 0;
      let sourceDone = false;
      let innerActive = false;
      let stopped = false;
      let innerController: AbortController | null = null;
      const maybeComplete = (): void => {
        if (stopped || !sourceDone || innerActive) return;
        stopped = true;
        subscriber.complete();
      };
      subscriber.addTeardown(() => {
        stopped = true;
        if (innerController) {
          innerController.abort();
          innerController = null;
        }
      });
      this._subscribe(
        {
          next: (value) => {
            if (stopped) return;
            let inner: Observable;
            try {
              inner = Observable.from(project(value, index++));
            } catch (error) {
              stopped = true;
              subscriber.error(error);
              return;
            }
            if (innerController) innerController.abort();
            const controller = new AbortController();
            innerController = controller;
            innerActive = true;
            inner._subscribe(
              {
                next: (current) => subscriber.next(current),
                error: (error) => {
                  innerActive = false;
                  stopped = true;
                  subscriber.error(error);
                },
                complete: () => {
                  innerActive = false;
                  if (innerController === controller) {
                    controller.abort();
                    innerController = null;
                  }
                  maybeComplete();
                },
              },
              AbortSignal.any([subscriber.signal, controller.signal]),
            );
          },
          error: (error) => {
            stopped = true;
            subscriber.error(error);
          },
          complete: () => {
            sourceDone = true;
            maybeComplete();
          },
        },
        subscriber.signal,
      );
    });
  }

  inspect(inspector?: unknown): Observable {
    let handlers: Record<PropertyKey, unknown>;
    if (inspector === undefined || inspector === null) handlers = {};
    else if (typeof inspector === "function") handlers = { next: inspector };
    else if (isObject(inspector)) handlers = inspector as Record<PropertyKey, unknown>;
    else throw new TypeError("Observable inspector must be an object or function");
    return new Observable((subscriber) => {
      let settled = false;
      const onAbort = (reason: unknown): void => {
        if (settled) return;
        const abort = handlers.abort;
        if (typeof abort !== "function") return;
        try {
          Reflect.apply(abort, undefined, [reason]);
        } catch (error) {
          reportUnhandled(error);
        }
      };
      // The inspector's abort callback is an abort algorithm on the subscriber's
      // own signal, so it runs before the source subscription's teardown.
      if (subscriber.signal.aborted) onAbort(subscriber.signal.reason);
      else if (ownedSignals.has(subscriber.signal)) addCloseHook(subscriber.signal, onAbort);
      else {
        subscriber.signal.addEventListener("abort", () => onAbort(subscriber.signal.reason), {
          once: true,
        });
      }
      const subscribeHandler = handlers.subscribe;
      if (typeof subscribeHandler === "function") {
        try {
          Reflect.apply(subscribeHandler, undefined, []);
        } catch (error) {
          settled = true;
          subscriber.error(error);
          return;
        }
      }
      this._subscribe(
        {
          next: (value) => {
            const next = handlers.next;
            if (typeof next === "function") {
              try {
                Reflect.apply(next, undefined, [value]);
              } catch (error) {
                settled = true;
                subscriber.error(error);
                return;
              }
            }
            subscriber.next(value);
          },
          error: (error) => {
            settled = true;
            const handler = handlers.error;
            if (typeof handler === "function") {
              try {
                Reflect.apply(handler, undefined, [error]);
              } catch (thrown) {
                subscriber.error(thrown);
                return;
              }
            }
            subscriber.error(error);
          },
          complete: () => {
            settled = true;
            const handler = handlers.complete;
            if (typeof handler === "function") {
              try {
                Reflect.apply(handler, undefined, []);
              } catch (error) {
                subscriber.error(error);
                return;
              }
            }
            subscriber.complete();
          },
        },
        subscriber.signal,
      );
    });
  }

  catch(callback: unknown): Observable {
    const handler = asCatchCallback(callback);
    return new Observable((subscriber) => {
      this._subscribe(
        {
          next: (value) => subscriber.next(value),
          error: (error) => {
            let result: unknown;
            try {
              result = handler(error);
            } catch (thrown) {
              subscriber.error(thrown);
              return;
            }
            let inner: Observable;
            try {
              inner = Observable.from(result);
            } catch (thrown) {
              subscriber.error(thrown);
              return;
            }
            inner._subscribe(
              {
                next: (current) => subscriber.next(current),
                error: (thrown) => subscriber.error(thrown),
                complete: () => subscriber.complete(),
              },
              subscriber.signal,
            );
          },
          complete: () => subscriber.complete(),
        },
        subscriber.signal,
      );
    });
  }

  finally(callback: unknown): Observable {
    const handler = asVoidFunction(callback);
    return new Observable((subscriber) => {
      subscriber.addTeardown(handler);
      this._subscribe(
        {
          next: (value) => subscriber.next(value),
          error: (error) => subscriber.error(error),
          complete: () => subscriber.complete(),
        },
        subscriber.signal,
      );
    });
  }

  toArray(options?: unknown): Promise<unknown> {
    const values: unknown[] = [];
    return promiseOperator(this, options, (controls) => ({
      next: (value) => {
        values.push(value);
      },
      error: (error) => controls.reject(error),
      complete: () => controls.resolve(values),
    }));
  }

  forEach(visitor: unknown, options?: unknown): Promise<unknown> {
    const visit = asVisitor(visitor);
    const { signal: outerSignal } = toOptions(options);
    // WICG Observable §forEach creates a dependent signal from options.signal so a throwing
    // visitor aborts the subscription without aborting the caller's signal, and an outer abort
    // runs outer abort listeners -> forEach promise rejection -> inner subscriber abort.
    if (outerSignal === undefined) {
      let index = 0;
      return promiseOperator(this, undefined, (controls, getSubscriber) => ({
        next: (value) => {
          try {
            visit(value, index++);
          } catch (error) {
            const subscriber = getSubscriber();
            if (subscriber) subscriber.error(error);
            else controls.reject(error);
          }
        },
        error: (error) => controls.reject(error),
        complete: () => controls.resolve(undefined),
      }));
    }
    const dependentController = new AbortController();
    let index = 0;
    return new Promise((resolve, reject) => {
      let settled = false;
      let subscriber: Subscriber | null = null;
      const cleanup = (): void => {
        outerSignal.removeEventListener("abort", onOuterAbort);
      };
      const finish = (cb: (val?: unknown) => void, val?: unknown): void => {
        if (settled) return;
        settled = true;
        cleanup();
        cb(val);
      };
      const onOuterAbort = (): void => {
        const reason = abortReason(outerSignal);
        finish(reject, reason);
        dependentController.abort(reason);
      };
      if (outerSignal.aborted) {
        const reason = abortReason(outerSignal);
        finish(reject, reason);
        dependentController.abort(reason);
      } else {
        outerSignal.addEventListener("abort", onOuterAbort, { once: true });
      }
      this._subscribe(
        {
          next: (value) => {
            try {
              visit(value, index++);
            } catch (error) {
              if (subscriber) subscriber.error(error);
              else finish(reject, error);
            }
          },
          error: (error) => finish(reject, error),
          complete: () => finish(resolve, undefined),
        },
        dependentController.signal,
        (next) => {
          subscriber = next;
        },
      );
    });
  }

  every(predicate: unknown, options?: unknown): Promise<unknown> {
    const test = asPredicate(predicate);
    let index = 0;
    return promiseOperator(this, options, (controls, getSubscriber) => ({
      next: (value) => {
        let passed: unknown;
        try {
          passed = test(value, index++);
        } catch (error) {
          const subscriber = getSubscriber();
          if (subscriber) subscriber.error(error);
          else controls.reject(error);
          return;
        }
        if (passed) return;
        controls.resolve(false);
        const subscriber = getSubscriber();
        if (subscriber) subscriber.complete();
      },
      error: (error) => controls.reject(error),
      complete: () => controls.resolve(true),
    }));
  }

  first(options?: unknown): Promise<unknown> {
    let hasValue = false;
    return promiseOperator(this, options, (controls, getSubscriber) => ({
      next: (value) => {
        if (controls.done()) return;
        hasValue = true;
        controls.resolve(value);
        const subscriber = getSubscriber();
        if (subscriber) subscriber.complete();
      },
      error: (error) => controls.reject(error),
      complete: () => {
        if (!hasValue) controls.reject(new RangeError("No values in Observable"));
      },
    }));
  }

  last(options?: unknown): Promise<unknown> {
    let hasValue = false;
    let lastValue: unknown;
    return promiseOperator(this, options, (controls) => ({
      next: (value) => {
        hasValue = true;
        lastValue = value;
      },
      error: (error) => controls.reject(error),
      complete: () => {
        if (hasValue) controls.resolve(lastValue);
        else controls.reject(new RangeError("No values in Observable"));
      },
    }));
  }

  find(predicate: unknown, options?: unknown): Promise<unknown> {
    const test = asPredicate(predicate);
    let index = 0;
    return promiseOperator(this, options, (controls, getSubscriber) => ({
      next: (value) => {
        let found: unknown;
        try {
          found = test(value, index++);
        } catch (error) {
          const subscriber = getSubscriber();
          if (subscriber) subscriber.error(error);
          else controls.reject(error);
          return;
        }
        if (!found) return;
        controls.resolve(value);
        const subscriber = getSubscriber();
        if (subscriber) subscriber.complete();
      },
      error: (error) => controls.reject(error),
      complete: () => controls.resolve(undefined),
    }));
  }

  some(predicate: unknown, options?: unknown): Promise<unknown> {
    const test = asPredicate(predicate);
    let index = 0;
    return promiseOperator(this, options, (controls, getSubscriber) => ({
      next: (value) => {
        let passed: unknown;
        try {
          passed = test(value, index++);
        } catch (error) {
          const subscriber = getSubscriber();
          if (subscriber) subscriber.error(error);
          else controls.reject(error);
          return;
        }
        if (!passed) return;
        controls.resolve(true);
        const subscriber = getSubscriber();
        if (subscriber) subscriber.complete();
      },
      error: (error) => controls.reject(error),
      complete: () => controls.resolve(false),
    }));
  }

  reduce(reducer: unknown, ...args: unknown[]): Promise<unknown> {
    const reduceValues = asReducer(reducer);
    const hasSeed = arguments.length >= 2;
    const seed = hasSeed ? args[0] : undefined;
    const options = arguments.length >= 3 ? args[1] : undefined;
    let accumulator = seed;
    let hasAccumulator = hasSeed;
    let index = 0;
    return promiseOperator(this, options, (controls, getSubscriber) => ({
      next: (value) => {
        if (!hasAccumulator) {
          accumulator = value;
          hasAccumulator = true;
          index++;
          return;
        }
        let result: unknown;
        try {
          result = reduceValues(accumulator, value, index++);
        } catch (error) {
          const subscriber = getSubscriber();
          if (subscriber) subscriber.error(error);
          else controls.reject(error);
          return;
        }
        accumulator = result;
      },
      error: (error) => controls.reject(error),
      complete: () => {
        if (!hasAccumulator) {
          controls.reject(new TypeError("Reduce of empty Observable with no initial value"));
          return;
        }
        controls.resolve(accumulator);
      },
    }));
  }
}

export function finalizeObservableInterfaces(): void {
  installAbortAlgorithmBridge();
  finalizeInterface(Observable, {
    name: "Observable",
    length: 1,
    methodLengths: {
      subscribe: 0,
      takeUntil: 1,
      map: 1,
      filter: 1,
      take: 1,
      drop: 1,
      flatMap: 1,
      switchMap: 1,
      inspect: 0,
      catch: 1,
      finally: 1,
      toArray: 0,
      forEach: 1,
      every: 1,
      first: 0,
      last: 0,
      find: 1,
      some: 1,
      reduce: 1,
    },
    staticMethodLengths: { from: 1 },
    brandOps: true,
    promiseOps: ["toArray", "forEach", "every", "first", "last", "find", "some", "reduce"],
  });
  finalizeInterface(Subscriber, {
    name: "Subscriber",
    length: 0,
    methodLengths: { next: 1, error: 1, complete: 0, addTeardown: 1 },
    brandOps: true,
    brandAttrs: true,
  });
}

export function installEventTargetWhen(prototype: object): void {
  if (Object.prototype.hasOwnProperty.call(prototype, "when")) return;
  Object.defineProperty(prototype, "when", {
    value: function when(this: unknown, type: unknown, options?: unknown): Observable {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'when' on 'EventTarget': 1 argument required, but only 0 present.",
        );
      }
      const target = this;
      if (!isObject(target)) throw new TypeError("Illegal invocation");
      if (options !== undefined && options !== null && !isObject(options)) {
        throw new TypeError("EventTarget.when options must be an object");
      }
      const eventType = String(type);
      // Normalize once so only capture/passive reach the listener store; once and
      // signal are deliberately not forwarded.
      const capture = options != null ? Boolean(Reflect.get(options, "capture")) : false;
      const passive = options != null ? Reflect.get(options, "passive") : undefined;
      const listenerOptions = {
        capture,
        ...(passive !== undefined ? { passive: Boolean(passive) } : {}),
      };
      return new Observable((subscriber) => {
        if (isDetachedDocument()) {
          subscriber.complete();
          return;
        }
        const add: unknown = Reflect.get(target, "addEventListener");
        const remove: unknown = Reflect.get(target, "removeEventListener");
        if (typeof add !== "function" || typeof remove !== "function") {
          throw new TypeError("Illegal invocation");
        }
        const handler = (event: Event): void => {
          if (isDetachedDocument()) return;
          subscriber.next(event);
        };
        Reflect.apply(add, target, [eventType, handler, listenerOptions]);
        subscriber.addTeardown(() => {
          Reflect.apply(remove, target, [eventType, handler, capture]);
        });
      });
    },
    writable: true,
    enumerable: true,
    configurable: true,
  });
}
