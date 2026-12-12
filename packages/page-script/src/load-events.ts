// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Dispatches the <style> load event after the element's stylesheet is applied.
// HTML fires it asynchronously, once per insertion or text update, so the
// document's own window load listener still observes the initial styles.
// https://html.spec.whatwg.org/multipage/semantics.html#update-a-style-block

import { getInternalState } from "./internal-state.js";
import { ksEventCtors, state } from "./state.ts";
import type { ShimElement, ShimNode } from "./types.ts";

// Capture microtask scheduling at bootstrap so page script replacing globalThis.queueMicrotask
// cannot latch `scheduled` or retain elements in `pending`.
const nativeQueueMicrotask: (cb: () => void) => void =
  typeof globalThis.queueMicrotask === "function"
    ? globalThis.queueMicrotask.bind(globalThis)
    : (cb: () => void) => {
        void Promise.resolve().then(cb);
      };

// Styles already reported by an earlier initial flush or mutation so a repeat
// flushStyleLoadEvents() pass does not double-fire without a new mutation.
const reportedStyles = new WeakSet<object>();

function isElementLike(value: unknown): value is ShimElement {
  return typeof value === "object" && value !== null;
}

function styleElementOf(value: unknown): ShimElement | null {
  if (!isElementLike(value)) return null;
  const tag = value.tagName;
  return typeof tag === "string" && tag.toUpperCase() === "STYLE" ? value : null;
}

function styleIsConnected(element: ShimElement): boolean {
  return Reflect.get(element, "isConnected") === true;
}

function dispatchStyleLoad(element: ShimElement): void {
  if (!styleIsConnected(element)) return;
  reportedStyles.add(element);
  const EventConstructor = ksEventCtors.Event;
  if (typeof EventConstructor !== "function") return;
  let event: unknown;
  try {
    event = new EventConstructor("load", { bubbles: false, cancelable: false });
  } catch {
    return;
  }
  try {
    state.dispatchTrustedEvent(element as ShimNode, event);
  } catch {
    try {
      element.dispatchEvent(event);
    } catch {}
  }
}

/** Fires load for every connected <style> that has not been reported yet. */
export function flushStyleLoadEvents(): void {
  const document = state.document;
  if (!document) return;
  let styles: ArrayLike<ShimElement>;
  let length: number;
  try {
    styles = document.querySelectorAll("style");
    length = Math.min(styles.length >>> 0, 100_000);
  } catch {
    return;
  }
  // Snapshot the length: the loop dispatches load events, and a listener that adds <style>
  // nodes would otherwise grow the live list under it.
  for (let i = 0; i < length; i++) {
    const element = styles[i];
    if (element && !reportedStyles.has(element)) dispatchStyleLoad(element);
  }
}

/**
 * Installs the direct dom-shim <style> mutation hook; the initial styles fire
 * from `flushStyleLoadEvents` at the load boundary.
 */
export function installStyleLoadEvents(): void {
  const pending = new Set<ShimElement>();
  let scheduled = false;
  const flushPending = (): void => {
    const batch: ShimElement[] = [];
    try {
      for (const element of pending) batch.push(element);
    } finally {
      pending.clear();
      scheduled = false;
    }
    for (const element of batch) dispatchStyleLoad(element);
  };

  getInternalState().afterStyleChange = (value: unknown): void => {
    const element = styleElementOf(value);
    if (!element) return;
    pending.add(element);
    if (scheduled) return;
    scheduled = true;
    try {
      nativeQueueMicrotask(flushPending);
    } catch {
      scheduled = false;
      pending.clear();
    }
  };
}
