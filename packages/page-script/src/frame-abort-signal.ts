// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Frame-scoped AbortSignal: a timeout belongs to the child window and stops when the frame detaches.

import { ksGlobal } from "./state.js";

interface FrameTimers {
  timers: Set<ReturnType<typeof setTimeout>>;
  cancel: (handle: ReturnType<typeof setTimeout>) => void;
}

const timersByWindow = new WeakMap<object, FrameTimers>();

// Gives a same-origin child window an AbortSignal whose timeout uses a timer this module can
// cancel. The constructor shares the native prototype, so signals remain native AbortSignals.
export function installFrameAbortSignal(contentWindow: Record<string, unknown>): void {
  const Native = ksGlobal.AbortSignal;
  const Controller = ksGlobal.AbortController;
  const schedule = ksGlobal.setTimeout;
  const cancel = ksGlobal.clearTimeout;
  if (typeof Native !== "function" || typeof Controller !== "function") return;
  if (typeof schedule !== "function" || typeof cancel !== "function") return;
  const timers = new Set<ReturnType<typeof setTimeout>>();
  timersByWindow.set(contentWindow, { timers, cancel: (handle) => cancel(handle) });
  function FrameAbortSignal() {
    throw new TypeError("Illegal constructor");
  }
  Object.defineProperty(FrameAbortSignal, "name", {
    value: "AbortSignal",
    configurable: true,
  });
  FrameAbortSignal.prototype = Native.prototype;
  Object.setPrototypeOf(FrameAbortSignal, Native);
  function timeout(milliseconds: unknown): AbortSignal {
    const delay = Number(milliseconds);
    if (!Number.isFinite(delay) || delay < 0 || delay > Number.MAX_SAFE_INTEGER) {
      throw new TypeError("The timeout must be a non-negative finite number.");
    }
    const controller = new Controller();
    const signal = controller.signal;
    let handle: ReturnType<typeof setTimeout>;
    handle = schedule(() => {
      timers.delete(handle);
      controller.abort(new ksGlobal.DOMException("signal timed out", "TimeoutError"));
    }, delay);
    timers.add(handle);
    return signal;
  }
  Object.defineProperty(FrameAbortSignal, "timeout", {
    value: timeout,
    writable: true,
    configurable: true,
  });
  contentWindow.AbortSignal = FrameAbortSignal;
}

// Stops the frame's pending AbortSignal.timeout timers when its window is discarded.
export function releaseFrameAbortSignal(contentWindow: unknown): void {
  if (typeof contentWindow !== "object" || contentWindow === null) return;
  const entry = timersByWindow.get(contentWindow);
  if (!entry) return;
  timersByWindow.delete(contentWindow);
  for (const handle of entry.timers) {
    try {
      entry.cancel(handle);
    } catch {}
  }
  entry.timers.clear();
}
