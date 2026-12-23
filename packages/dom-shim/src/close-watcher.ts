// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements CloseWatcher and the per-document manager that groups watchers for close requests.

import type * as Idl from "./idl/types.generated.js";
import { KsEventTarget } from "./node-base.js";
import { dispatchTrustedOnKey } from "./events/dispatch.js";
import { KsEvent, isEventDefaultPrevented } from "./events/event.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

// One group per user interaction; watchers created while the interaction is fresh join the last
// group so one close request closes the whole group.
interface CloseWatcherManager {
  groups: CloseWatcher[][];
  allowed: number;
  nextAllows: boolean;
  activated: boolean;
}

function createManager(): CloseWatcherManager {
  return { groups: [], allowed: 1, nextAllows: true, activated: false };
}

let manager = createManager();

// A new document reuses the isolate, so the previous document's watchers must not answer for it.
export function resetCloseWatcherManager(): void {
  manager = createManager();
}

// Told by shape: the page can replace AbortSignal, so instanceof would miss an older signal.
function signalFromOptions(options: unknown): AbortSignal | undefined {
  if (options === null || options === undefined) return undefined;
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError(
      "Failed to construct 'CloseWatcher': The provided value is not of type 'CloseWatcherOptions'.",
    );
  }
  const raw: unknown = Reflect.get(options, "signal");
  if (raw === undefined) return undefined;
  if (
    typeof raw !== "object" ||
    raw === null ||
    typeof Reflect.get(raw, "aborted") !== "boolean" ||
    typeof Reflect.get(raw, "addEventListener") !== "function"
  ) {
    throw new TypeError(
      "Failed to construct 'CloseWatcher': member signal is not of type AbortSignal.",
    );
  }
  return raw as AbortSignal;
}

export function notifyCloseWatcherUserActivation(): void {
  manager.activated = true;
  if (manager.nextAllows) {
    manager.allowed += 1;
    manager.nextAllows = false;
  }
}

export function processCloseWatcherCloseRequest(): void {
  if (manager.groups.length === 0) return;
  const canPreventClose = manager.groups.length < manager.allowed && manager.activated;
  const group = manager.groups[manager.groups.length - 1];
  if (!group) return;
  // A cancel listener can close or destroy another watcher in this group.
  const pending = group.slice();
  for (let index = pending.length - 1; index >= 0; index--) {
    const watcher = pending[index];
    if (watcher && group.includes(watcher) && watcher._requestToClose(canPreventClose)) {
      manager.activated = false;
      break;
    }
  }
  if (manager.allowed > 1) manager.allowed -= 1;
}

type HandlerSlot = {
  handler: unknown;
  wrapper: (event: Idl.Event) => void;
};

class CloseWatcher extends KsEventTarget {
  #active = false;
  #runningCancel = false;
  #cleanupAbort: (() => void) | null = null;
  #handlers = new Map<string, HandlerSlot>();

  constructor(options?: { signal?: AbortSignal } | null) {
    super();
    const signal = signalFromOptions(options);
    // An already-aborted signal constructs an inactive watcher that never joins a group.
    if (signal?.aborted) return;
    this.#active = true;
    if (manager.groups.length < manager.allowed) manager.groups.push([]);
    manager.groups[manager.groups.length - 1]?.push(this);
    manager.nextAllows = true;
    if (!signal) return;
    const onAbort = (): void => this.destroy();
    this.#cleanupAbort = (): void => {
      try {
        signal.removeEventListener("abort", onAbort);
      } catch {
        // A page-supplied fake signal can throw from removeEventListener; that must not leave
        // the watcher registered.
      }
    };
    signal.addEventListener("abort", onAbort, { once: true });
  }

  // A programmatic request is always cancelable; grouping only shapes user close requests.
  requestClose(): void {
    this._requestToClose(true);
  }

  close(): void {
    if (!this.#stop()) return;
    // Leave the group before the event so a close listener sees a watcher that is already gone.
    dispatchTrustedOnKey(this, new KsEvent("close", { bubbles: false, cancelable: false }));
  }

  destroy(): void {
    this.#stop();
  }

  // Dispatches cancel and closes unless prevented; the guard keeps a cancel listener's own
  // requestClose() from nesting another dispatch.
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

  get oncancel(): Idl.EventHandler {
    return (this.#handlers.get("cancel")?.handler ?? null) as Idl.EventHandler;
  }

  set oncancel(value: Idl.EventHandler) {
    this.#setHandler("cancel", value);
  }

  get onclose(): Idl.EventHandler {
    return (this.#handlers.get("close")?.handler ?? null) as Idl.EventHandler;
  }

  set onclose(value: Idl.EventHandler) {
    this.#setHandler("close", value);
  }

  // The handler is a real listener added when first set, so it keeps its registration order
  // against addEventListener calls and replacing it never moves it.
  #setHandler(type: string, value: unknown): void {
    const existing = this.#handlers.get(type);
    if (typeof value !== "function" && (typeof value !== "object" || value === null)) {
      this.#handlers.delete(type);
      if (existing) this.removeEventListener(type, existing.wrapper);
      return;
    }
    if (existing) {
      existing.handler = value;
      return;
    }
    const wrapper = (event: Idl.Event): void => {
      const handler = this.#handlers.get(type)?.handler;
      if (handler === undefined) return;
      const callable =
        typeof handler === "function" ? handler : Reflect.get(Object(handler), "handleEvent");
      if (typeof callable !== "function") return;
      const result: unknown = Reflect.apply(
        callable,
        typeof handler === "function" ? this : handler,
        [event],
      );
      if (result === false) event.preventDefault();
    };
    this.#handlers.set(type, { handler: value, wrapper });
    this.addEventListener(type, wrapper);
  }

  #stop(): boolean {
    if (!this.#active) return false;
    this.#active = false;
    this.#cleanupAbort?.();
    const group = manager.groups.find((candidate) => candidate.includes(this));
    if (group) group.splice(group.indexOf(this), 1);
    // Every empty group goes: a middle hole inflates groups.length and blocks a later cancel.
    manager.groups = manager.groups.filter((candidate) => candidate.length > 0);
    return true;
  }
}

finalizeInterface(
  CloseWatcher,
  idlInterfaceMeta("CloseWatcher", { parent: KsEventTarget, brandOps: true, brandAttrs: true }),
);

export { CloseWatcher };
