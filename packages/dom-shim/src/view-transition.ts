// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements document.startViewTransition and the ViewTransition promise triple.

import { finalizeInterface } from "./webidl.js";

const INTERNAL_CONSTRUCT = Symbol("kitesurfViewTransitionInternal");
const RUN = Symbol("kitesurfViewTransitionRun");

function deferred<T>() {
  let resolve: (value: T) => void = () => {};
  let reject: (reason?: unknown) => void = () => {};
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

function markAsHandled(promise: Promise<unknown>): void {
  promise.catch(() => {});
}

function isCallback(value: unknown): value is () => unknown {
  return typeof value === "function";
}

function parseOptions(value: unknown): [(() => unknown) | null, string[]] {
  if (value === undefined || value === null) return [null, []];
  if (isCallback(value)) return [value, []];
  if (typeof value !== "object") {
    throw new TypeError(
      "Failed to execute 'startViewTransition': expected a callback or options object.",
    );
  }
  const update: unknown = Reflect.get(value, "update");
  if (update != null && !isCallback(update)) {
    throw new TypeError("Failed to execute 'startViewTransition': 'update' is not callable.");
  }
  const rawTypes: unknown = Reflect.get(value, "types");
  if (rawTypes == null) return [update ?? null, []];
  if (typeof Reflect.get(Object(rawTypes), Symbol.iterator) !== "function") {
    throw new TypeError("Failed to execute 'startViewTransition': 'types' is not iterable.");
  }
  return [update ?? null, Array.from(rawTypes as Iterable<unknown>, String)];
}

/** The ViewTransition object returned by Document.startViewTransition. */
export class ViewTransition {
  #updateCallbackDone = deferred<undefined>();
  #ready = deferred<undefined>();
  #finished = deferred<undefined>();
  #types: Set<string>;
  #skipped = false;

  constructor(token?: unknown, types: readonly string[] = []) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#types = new Set(types);
    // A callback error is reported once, through updateCallbackDone.
    markAsHandled(this.#ready.promise);
    markAsHandled(this.#finished.promise);
  }

  get updateCallbackDone(): Promise<undefined> {
    return this.#updateCallbackDone.promise;
  }
  get ready(): Promise<undefined> {
    return this.#ready.promise;
  }
  get finished(): Promise<undefined> {
    return this.#finished.promise;
  }
  get types(): Set<string> {
    return this.#types;
  }

  skipTransition(): void {
    if (this.#skipped) return;
    this.#skipped = true;
    this.#ready.reject(new DOMException("Transition was skipped", "AbortError"));
  }

  async [RUN](update: (() => unknown) | null): Promise<void> {
    try {
      await update?.();
      this.#updateCallbackDone.resolve(undefined);
    } catch (error) {
      this.#updateCallbackDone.reject(error);
      this.#ready.reject(error);
      this.#finished.reject(error);
      return;
    }
    // Does nothing when skipTransition() has already rejected it.
    this.#ready.resolve(undefined);
    this.#finished.resolve(undefined);
  }
}

finalizeInterface(ViewTransition, {
  name: "ViewTransition",
  length: 0,
  brandOps: true,
  brandAttrs: true,
  strictInstance: true,
  methodLengths: { skipTransition: 0 },
});

const activeTransitions = new WeakMap<object, ViewTransition>();

/** Starts a transition on a Document; the installed method calls this. */
export function startViewTransitionFor(target: object, callbackOptions: unknown): ViewTransition {
  const [update, types] = parseOptions(callbackOptions);
  const existing = activeTransitions.get(target);
  if (existing !== undefined) existing.skipTransition();
  const transition = new ViewTransition(INTERNAL_CONSTRUCT, types);
  activeTransitions.set(target, transition);
  queueMicrotask(() => {
    void transition[RUN](update);
  });
  return transition;
}
