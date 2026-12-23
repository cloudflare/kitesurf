// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements CloseWatcher and the per-document manager that groups watchers for close requests.

import type * as Idl from "./idl/types.generated.js";
import { KsEventTarget } from "./node-base.js";
import { dispatchTrustedOnKey } from "./events/dispatch.js";
import { KsEvent, isEventDefaultPrevented } from "./events/event.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

export interface CloseWatcherOptions {
  signal?: AbortSignal;
}

// The manager decides how many close requests a page's current user interaction may open: one
// group per interaction, and every watcher created while that interaction is still fresh joins
// the last group so a single close request closes the whole group.
// https://html.spec.whatwg.org/multipage/interaction.html#close-watcher-manager
class CloseWatcherManager {
  groups: CloseWatcher[][] = [];
  allowedNumberOfGroups = 1;
  nextUserInteractionAllowsANewGroup = true;
  hasHistoryActionActivation = false;
}

let manager = new CloseWatcherManager();

// A new document reuses the isolate, so the previous document's watchers must not answer for it.
export function resetCloseWatcherManager(): void {
  manager = new CloseWatcherManager();
}

// Told by shape, as events/dispatch.ts does for addEventListener options: the page can replace the
// AbortSignal global, and an instanceof check would then miss a signal made before it did.
function isAbortSignal(value: unknown): value is AbortSignal {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "aborted") === "boolean" &&
    typeof Reflect.get(value, "addEventListener") === "function"
  );
}

function signalFromOptions(options: unknown): AbortSignal | undefined {
  if (options === null || (typeof options !== "object" && typeof options !== "function")) {
    return undefined;
  }
  const raw: unknown = Reflect.get(options, "signal");
  if (raw === undefined) return undefined;
  if (!isAbortSignal(raw)) {
    throw new TypeError(
      "Failed to construct 'CloseWatcher': member signal is not of type AbortSignal.",
    );
  }
  return raw;
}

function addCloseWatcher(watcher: CloseWatcher): void {
  if (manager.groups.length < manager.allowedNumberOfGroups) manager.groups.push([]);
  const group = manager.groups[manager.groups.length - 1];
  if (!group) return;
  group.push(watcher);
  manager.nextUserInteractionAllowsANewGroup = true;
}

function removeCloseWatcher(watcher: CloseWatcher): void {
  for (const group of manager.groups) {
    const index = group.indexOf(watcher);
    if (index < 0) continue;
    group.splice(index, 1);
    break;
  }
  // The spec removes every empty group, not just trailing ones: a hole left in the
  // middle inflates groups.length, which makes a later cancel non-cancelable.
  // https://html.spec.whatwg.org/multipage/interaction.html#close-watcher-manager
  manager.groups = manager.groups.filter((group) => group.length > 0);
}

/** Grants the page one more close request group for this user interaction. */
export function notifyCloseWatcherUserActivation(): void {
  manager.hasHistoryActionActivation = true;
  if (!manager.nextUserInteractionAllowsANewGroup) return;
  manager.allowedNumberOfGroups += 1;
  manager.nextUserInteractionAllowsANewGroup = false;
}

/**
 * Runs one close request over the top group, newest watcher first, until one cancels or the group
 * closes. A prevented cancel consumes the interaction's activation.
 */
export function processCloseWatcherCloseRequest(): void {
  if (manager.groups.length === 0) return;
  // One close request has one permission to be prevented: every watcher in the group sees the
  // same answer, even after an earlier one in the group closes and shrinks the manager.
  // https://html.spec.whatwg.org/multipage/interaction.html#close-watcher-manager
  const canPreventClose =
    manager.groups.length < manager.allowedNumberOfGroups && manager.hasHistoryActionActivation;
  const group = manager.groups[manager.groups.length - 1];
  // A cancel listener can close or destroy another watcher in this group, so walk a snapshot and
  // skip the ones that left it.
  const pending = group.slice();
  for (let index = pending.length - 1; index >= 0; index--) {
    const watcher = pending[index];
    if (!group.includes(watcher)) continue;
    if (watcher._requestToClose(canPreventClose)) {
      manager.hasHistoryActionActivation = false;
      break;
    }
  }
  // The spec decrements once per close request, after the walk, not once per
  // watcher that closed, and it still decrements when a cancel was prevented.
  // https://html.spec.whatwg.org/multipage/interaction.html#close-watcher-manager
  if (manager.allowedNumberOfGroups > 1) manager.allowedNumberOfGroups -= 1;
}

class CloseWatcher extends KsEventTarget {
  #active = false;
  #runningCancel = false;
  #signal: AbortSignal | null = null;
  #abortHandler: (() => void) | null = null;
  #handlers = new Map<string, unknown>();
  #handlerWrappers = new Map<string, (event: Idl.Event) => void>();

  constructor(options?: CloseWatcherOptions | null) {
    super();
    const signal = signalFromOptions(options);
    // An already-aborted signal constructs an inactive watcher that never joins a group.
    if (signal?.aborted) return;
    if (signal) this.#signal = signal;
    this.#active = true;
    addCloseWatcher(this);
    if (!signal) return;
    const onAbort = () => this.destroy();
    this.#abortHandler = onAbort;
    signal.addEventListener("abort", onAbort, { once: true });
  }

  // A programmatic request is always cancelable; the grouping rules only shape close requests
  // that arrive from user interaction.
  requestClose(): void {
    this._requestToClose(true);
  }

  close(): void {
    if (!this.#active) return;
    this.#detachAbort();
    this.#active = false;
    // Leave the group before the event so a close listener sees a watcher that is already gone.
    removeCloseWatcher(this);
    dispatchTrustedOnKey(this, new KsEvent("close", { bubbles: false, cancelable: false }));
  }

  destroy(): void {
    if (!this.#active) return;
    this.#detachAbort();
    this.#active = false;
    removeCloseWatcher(this);
  }

  get oncancel(): Idl.EventHandler {
    return this.#handler("cancel");
  }
  set oncancel(value: Idl.EventHandler) {
    this.#setHandler("cancel", value);
  }
  get onclose(): Idl.EventHandler {
    return this.#handler("close");
  }
  set onclose(value: Idl.EventHandler) {
    this.#setHandler("close", value);
  }

  // The manager's entry point: dispatch `cancel` and close unless the page prevented it. The
  // re-entrancy guard keeps a cancel listener's own requestClose() from nesting another dispatch.
  _requestToClose(canPreventClose: boolean): boolean {
    if (!this.#active || this.#runningCancel) return false;
    this.#runningCancel = true;
    let prevented = false;
    try {
      const event = new KsEvent("cancel", { bubbles: false, cancelable: canPreventClose });
      dispatchTrustedOnKey(this, event);
      prevented = isEventDefaultPrevented(event);
    } finally {
      this.#runningCancel = false;
    }
    if (!prevented && this.#active) this.close();
    return prevented;
  }

  _isActive(): boolean {
    return this.#active;
  }

  #detachAbort(): void {
    const signal = this.#signal;
    const handler = this.#abortHandler;
    this.#abortHandler = null;
    if (!signal || !handler) return;
    // A page-supplied fake signal can throw from removeEventListener; that must
    // not abort close() and leave the watcher registered.
    try {
      if (typeof Reflect.get(signal, "removeEventListener") === "function") {
        signal.removeEventListener("abort", handler);
      }
    } catch {}
  }

  #handler(type: string): Idl.EventHandler {
    const handler = this.#handlers.get(type);
    return handler === undefined ? null : (handler as Idl.EventHandler);
  }

  // The handler is a real listener added when first set, so it keeps its registration order
  // against addEventListener calls and replacing it never moves it.
  #setHandler(type: string, value: unknown): void {
    const wrapper = this.#handlerWrappers.get(type);
    if (typeof value !== "function" && (typeof value !== "object" || value === null)) {
      this.#handlers.delete(type);
      if (!wrapper) return;
      this.#handlerWrappers.delete(type);
      this.removeEventListener(type, wrapper);
      return;
    }
    this.#handlers.set(type, value);
    if (wrapper) return;
    const added = (event: Idl.Event) => this.#invokeHandler(type, event);
    this.#handlerWrappers.set(type, added);
    this.addEventListener(type, added);
  }

  #invokeHandler(type: string, event: Idl.Event): void {
    const handler = this.#handlers.get(type);
    if (handler === undefined) return;
    let result: unknown;
    if (typeof handler === "function") {
      result = Reflect.apply(handler, this, [event]);
    } else {
      const handleEvent: unknown = Reflect.get(Object(handler), "handleEvent");
      if (typeof handleEvent !== "function") return;
      result = Reflect.apply(handleEvent, handler, [event]);
    }
    if (result === false) event.preventDefault();
  }
}

finalizeInterface(
  CloseWatcher,
  idlInterfaceMeta("CloseWatcher", { parent: KsEventTarget, brandOps: true, brandAttrs: true }),
);

export { CloseWatcher };
