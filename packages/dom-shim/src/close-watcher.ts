/*
 * Copyright (c) 2026 Cloudflare, Inc.
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

// HTML §6.10 Close requests and CloseWatcher.

import { KsEvent } from "./events/event.js";
import type * as Idl from "./idl/types.generated.js";
import { KsEventTarget } from "./node-base.js";
import {
  consumeHistoryActionUserActivation,
  hasHistoryActionActivation,
} from "./user-activation.js";

export interface InternalCloseWatcher {
  isRunningCancelAction: boolean;
  cancelAction: (canPreventClose: boolean) => boolean;
  closeAction: () => void;
  getEnabledState: () => boolean;
}

export interface CloseRequestOutcome {
  processed: boolean;
  consumedActivation: boolean;
}

interface AbortSignalLike {
  readonly aborted: boolean;
  addEventListener(type: string, listener: () => void, options?: { once?: boolean }): void;
  removeEventListener?(type: string, listener: () => void): void;
}

type EventHandlerFn = (event: Idl.Event) => unknown;

let groups: InternalCloseWatcher[][] = [];
let allowedNumberOfGroups = 1;
let nextUserInteractionAllowsNewGroup = true;

export function resetCloseWatcherManager(): void {
  groups = [];
  allowedNumberOfGroups = 1;
  nextUserInteractionAllowsNewGroup = true;
}

export function notifyCloseWatcherUserInteraction(): void {
  if (nextUserInteractionAllowsNewGroup) {
    allowedNumberOfGroups += 1;
    nextUserInteractionAllowsNewGroup = false;
  }
}

function isCloseWatcherActive(watcher: InternalCloseWatcher): boolean {
  for (const group of groups) {
    if (group.includes(watcher)) return true;
  }
  return false;
}

export function establishCloseWatcher(opts: {
  cancelAction: (canPreventClose: boolean) => boolean;
  closeAction: () => void;
  getEnabledState: () => boolean;
}): InternalCloseWatcher {
  const watcher: InternalCloseWatcher = {
    isRunningCancelAction: false,
    cancelAction: opts.cancelAction,
    closeAction: opts.closeAction,
    getEnabledState: opts.getEnabledState,
  };
  if (groups.length < allowedNumberOfGroups) {
    groups.push([watcher]);
  } else {
    const last = groups[groups.length - 1];
    if (last) {
      last.push(watcher);
    } else {
      groups.push([watcher]);
    }
  }
  nextUserInteractionAllowsNewGroup = true;
  return watcher;
}

export function destroyCloseWatcher(watcher: InternalCloseWatcher): void {
  for (let i = groups.length - 1; i >= 0; i--) {
    const group = groups[i]!;
    const idx = group.indexOf(watcher);
    if (idx !== -1) {
      group.splice(idx, 1);
      if (group.length === 0) groups.splice(i, 1);
      return;
    }
  }
}

export function closeCloseWatcher(watcher: InternalCloseWatcher): void {
  if (!isCloseWatcherActive(watcher)) return;
  if (!watcher.getEnabledState()) return;
  destroyCloseWatcher(watcher);
  watcher.closeAction();
}

function requestToCloseInternal(
  watcher: InternalCloseWatcher,
  requireHistoryActionActivation: boolean,
): { shouldProceed: boolean; consumedActivation: boolean } {
  if (!isCloseWatcherActive(watcher)) {
    return { shouldProceed: true, consumedActivation: false };
  }
  if (!watcher.getEnabledState()) {
    return { shouldProceed: true, consumedActivation: false };
  }
  if (watcher.isRunningCancelAction) {
    return { shouldProceed: true, consumedActivation: false };
  }
  const canPreventClose =
    !requireHistoryActionActivation ||
    (groups.length < allowedNumberOfGroups && hasHistoryActionActivation());
  watcher.isRunningCancelAction = true;
  let shouldContinue = true;
  try {
    shouldContinue = watcher.cancelAction(canPreventClose);
  } finally {
    watcher.isRunningCancelAction = false;
  }
  if (!shouldContinue) {
    const consumedActivation = consumeHistoryActionUserActivation();
    return { shouldProceed: false, consumedActivation };
  }
  closeCloseWatcher(watcher);
  return { shouldProceed: true, consumedActivation: false };
}

export function requestToClose(
  watcher: InternalCloseWatcher,
  requireHistoryActionActivation: boolean,
): boolean {
  return requestToCloseInternal(watcher, requireHistoryActionActivation).shouldProceed;
}

export function processCloseWatchers(): CloseRequestOutcome {
  let targetGroup: InternalCloseWatcher[] | null = null;
  for (let i = groups.length - 1; i >= 0; i--) {
    const group = groups[i]!;
    if (group.some((w) => w.getEnabledState())) {
      targetGroup = group;
      break;
    }
  }
  if (!targetGroup) {
    return { processed: false, consumedActivation: false };
  }
  let processed = false;
  let consumedActivation = false;
  const snapshot = targetGroup.slice();
  for (let i = snapshot.length - 1; i >= 0; i--) {
    const watcher = snapshot[i]!;
    if (!isCloseWatcherActive(watcher) || !watcher.getEnabledState()) continue;
    processed = true;
    const result = requestToCloseInternal(watcher, true);
    if (result.consumedActivation) consumedActivation = true;
    if (!result.shouldProceed) break;
  }
  if (allowedNumberOfGroups > 1) {
    allowedNumberOfGroups -= 1;
  }
  return { processed, consumedActivation };
}

function isAbortSignalLike(value: unknown): value is AbortSignalLike {
  if (typeof value !== "object" || value === null) return false;
  return (
    typeof Reflect.get(value, "aborted") === "boolean" &&
    typeof Reflect.get(value, "addEventListener") === "function"
  );
}

function defineEventHandler(proto: object, name: string, eventType: string): void {
  const entries = new WeakMap<
    object,
    { fn: EventHandlerFn; listener: (event: Idl.Event) => void }
  >();
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: object): Idl.EventHandler {
      return (entries.get(this)?.fn as Idl.EventHandler) ?? null;
    },
    set(this: object, value: unknown): void {
      const target = this as KsEventTarget;
      const existing = entries.get(this);
      const next = typeof value === "function" ? (value as EventHandlerFn) : null;
      if (existing && !next) {
        target.removeEventListener(eventType, existing.listener);
        entries.delete(this);
        return;
      }
      if (existing && next) {
        existing.fn = next;
        return;
      }
      if (next) {
        const entry = {
          fn: next,
          listener(event: Idl.Event): void {
            if (Reflect.apply(entry.fn, target, [event]) === false) {
              event.preventDefault();
            }
          },
        };
        entries.set(this, entry);
        target.addEventListener(eventType, entry.listener);
      }
    },
  });
}

export class KsCloseWatcher extends KsEventTarget implements Idl.CloseWatcher {
  declare oncancel: Idl.EventHandler;
  declare onclose: Idl.EventHandler;

  #internal: InternalCloseWatcher | null = null;
  #abortSignal: AbortSignalLike | null = null;
  #abortListener: (() => void) | null = null;

  constructor(options: Idl.CloseWatcherOptions | null = {}) {
    super();
    if (
      options !== undefined &&
      options !== null &&
      typeof options !== "object" &&
      typeof options !== "function"
    ) {
      throw new TypeError(
        "Failed to construct 'CloseWatcher': parameter 1 is not of type 'CloseWatcherOptions'.",
      );
    }
    const rawSignal: unknown =
      options !== undefined && options !== null ? Reflect.get(options, "signal") : undefined;
    let signal: AbortSignalLike | null = null;
    if (rawSignal !== undefined) {
      if (!isAbortSignalLike(rawSignal)) {
        throw new TypeError(
          "Failed to construct 'CloseWatcher': member signal is not of type AbortSignal.",
        );
      }
      signal = rawSignal;
      if (signal.aborted) return;
    }

    this.#internal = establishCloseWatcher({
      cancelAction: (canPreventClose) =>
        this.dispatchEvent(new KsEvent("cancel", { bubbles: false, cancelable: canPreventClose })),
      closeAction: () => {
        this.#detachAbort();
        this.#internal = null;
        this.dispatchEvent(new KsEvent("close", { bubbles: false, cancelable: false }));
      },
      getEnabledState: () => true,
    });

    if (signal) {
      const onAbort = (): void => {
        this.destroy();
      };
      this.#abortSignal = signal;
      this.#abortListener = onAbort;
      signal.addEventListener("abort", onAbort, { once: true });
    }
  }

  #detachAbort(): void {
    if (this.#abortSignal && this.#abortListener) {
      this.#abortSignal.removeEventListener?.("abort", this.#abortListener);
    }
    this.#abortSignal = null;
    this.#abortListener = null;
  }

  requestClose(): void {
    if (this.#internal) {
      requestToClose(this.#internal, false);
    }
  }

  close(): void {
    if (this.#internal) {
      closeCloseWatcher(this.#internal);
    }
  }

  destroy(): void {
    this.#detachAbort();
    if (this.#internal) {
      destroyCloseWatcher(this.#internal);
      this.#internal = null;
    }
  }
}

defineEventHandler(KsCloseWatcher.prototype, "oncancel", "cancel");
defineEventHandler(KsCloseWatcher.prototype, "onclose", "close");
