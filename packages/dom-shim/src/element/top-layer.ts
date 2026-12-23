// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared machinery for <dialog>, popover and <details>: ToggleEvent construction and
// coalesced queueing, close watcher attachment, focus save/restore and top-layer cleanup.

import { CloseWatcher } from "../close-watcher.js";
import { dispatchTrustedEvent } from "../events/dispatch.js";
import type { KsEvent } from "../events/event.js";
import { documentImpl } from "../state.js";
import type { Element } from "./element.js";

export type ToggleState = "open" | "closed";

type ToggleEventInit = {
  bubbles?: boolean;
  cancelable?: boolean;
  oldState?: string;
  newState?: string;
  source?: Element | null;
};

type ToggleEventCtor = new (type: string, init?: ToggleEventInit) => KsEvent;

let ToggleEvent: ToggleEventCtor | null = null;

/** Registers the ToggleEvent constructor the dialog, popover and details modules dispatch. */
export function setToggleEventConstructor(ctor: ToggleEventCtor | null): void {
  ToggleEvent = ctor;
}

/** Builds the ToggleEvent the dialog, popover and details algorithms dispatch. */
export function createToggleEvent(
  type: string,
  oldState: string,
  newState: string,
  source: Element | null,
  cancelable: boolean,
): KsEvent {
  if (ToggleEvent === null) throw new TypeError("ToggleEvent constructor is not registered.");
  return new ToggleEvent(type, { bubbles: false, cancelable, oldState, newState, source });
}

export interface ToggleQueue {
  pendingToggleTask: ReturnType<typeof setTimeout> | null;
  pendingOldState: ToggleState | null;
  pendingSource: Element | null;
}

// The coalesced ToggleEvent shared by <dialog>, popover and <details>: the first transition's
// old state survives, the source is the latest, and the new state is read when the task runs.
export function queueToggleEvent(
  target: Element,
  queue: ToggleQueue,
  oldState: ToggleState,
  source: Element | null,
  isOpen: () => boolean,
): void {
  if (queue.pendingToggleTask !== null) clearTimeout(queue.pendingToggleTask);
  else queue.pendingOldState = oldState;
  queue.pendingSource = source;
  queue.pendingToggleTask = setTimeout(() => {
    queue.pendingToggleTask = null;
    const savedOldState = queue.pendingOldState ?? "closed";
    const savedSource = queue.pendingSource;
    queue.pendingOldState = null;
    queue.pendingSource = null;
    dispatchTrustedEvent(
      target,
      createToggleEvent("toggle", savedOldState, isOpen() ? "open" : "closed", savedSource, false),
    );
  }, 0);
}

export interface CloseWatcherSlot {
  closeWatcher: CloseWatcher | null;
}

export function destroyCloseWatcher(slot: CloseWatcherSlot): void {
  slot.closeWatcher?.destroy();
  slot.closeWatcher = null;
}

export function attachCloseWatcher(slot: CloseWatcherSlot, onClose: () => void): void {
  destroyCloseWatcher(slot);
  const watcher = new CloseWatcher();
  watcher.addEventListener("close", onClose);
  slot.closeWatcher = watcher;
}

/** The active element of the shim document, or null before a document exists. */
export function currentActiveElement(): Element | null {
  const doc = documentImpl;
  return doc === null ? null : doc.activeElement;
}

/** Focuses a connected previously focused element, ignoring a focus that throws. */
export function restoreFocus(el: Element | null): void {
  if (el === null || !el.isConnected) return;
  try {
    el.focus();
  } catch {
    // Page code can replace focus(); a throwing focus must not abort close.
  }
}

/** Collects the matching elements first, then clears them, so removal cannot skip a neighbour. */
export function clearMatching<T>(
  elements: Iterable<T>,
  matches: (el: T) => boolean,
  clear: (el: T) => void,
): void {
  const removed: T[] = [];
  for (const el of elements) if (matches(el)) removed.push(el);
  for (const el of removed) clear(el);
}
