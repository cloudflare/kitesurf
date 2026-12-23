// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, beforeEach, expect, it, vi } from "vitest";
import {
  CloseWatcher,
  notifyCloseWatcherUserActivation,
  processCloseWatcherCloseRequest,
  resetCloseWatcherManager,
} from "../src/close-watcher.js";
import { KsEventTarget } from "../src/node-base.js";

beforeEach(() => {
  resetCloseWatcherManager();
});

afterEach(() => {
  vi.unstubAllGlobals();
});

it("is an EventTarget and constructs without options", () => {
  const watcher = new CloseWatcher();
  vi.stubGlobal("EventTarget", KsEventTarget);
  expect(watcher).toBeInstanceOf(EventTarget);
  expect(Object.getPrototypeOf(CloseWatcher)).toBe(KsEventTarget);
  expect(Object.getPrototypeOf(CloseWatcher.prototype)).toBe(KsEventTarget.prototype);
});

it("exposes the pinned CloseWatcher interface shape", () => {
  expect(CloseWatcher.name).toBe("CloseWatcher");
  expect(CloseWatcher.length).toBe(0);
  expect(Object.prototype.toString.call(CloseWatcher.prototype)).toBe("[object CloseWatcher]");
  for (const name of ["requestClose", "close", "destroy"]) {
    const descriptor = Object.getOwnPropertyDescriptor(CloseWatcher.prototype, name);
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.value.length).toBe(0);
  }
  for (const name of ["oncancel", "onclose"]) {
    const descriptor = Object.getOwnPropertyDescriptor(CloseWatcher.prototype, name);
    expect(descriptor?.enumerable).toBe(true);
    expect(typeof descriptor?.get).toBe("function");
    expect(typeof descriptor?.set).toBe("function");
  }
});

it("requestClose() fires cancel then close", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher();
  watcher.addEventListener("cancel", (event) => events.push(`cancel:${event.cancelable}`));
  watcher.addEventListener("close", () => events.push("close"));

  watcher.requestClose();

  expect(events).toEqual(["cancel:true", "close"]);
});

it("preventDefault() on cancel suppresses close", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher();
  watcher.addEventListener("cancel", (event) => {
    events.push(`cancel:${event.cancelable}`);
    event.preventDefault();
  });
  watcher.addEventListener("close", () => events.push("close"));

  watcher.requestClose();

  expect(events).toEqual(["cancel:true"]);
  expect(watcher._isActive()).toBe(true);
});

it("does not recurse when requestClose() runs inside oncancel", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher();
  watcher.oncancel = () => {
    events.push("cancel");
    watcher.requestClose();
  };
  watcher.onclose = () => events.push("close");

  watcher.requestClose();

  expect(events).toEqual(["cancel", "close"]);
});

it("dispatches close after the watcher is inactive", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher();
  let activeDuringClose: boolean | null = null;
  watcher.oncancel = () => events.push("cancel");
  watcher.onclose = () => {
    events.push("close");
    activeDuringClose = watcher._isActive();
    watcher.requestClose();
    events.push("after-request");
  };

  watcher.requestClose();

  expect(activeDuringClose).toBe(false);
  expect(events).toEqual(["cancel", "close", "after-request"]);
});

it("destroy() prevents both events", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher();
  watcher.addEventListener("cancel", () => events.push("cancel"));
  watcher.addEventListener("close", () => events.push("close"));

  watcher.destroy();
  watcher.requestClose();
  processCloseWatcherCloseRequest();

  expect(events).toEqual([]);
  expect(watcher._isActive()).toBe(false);
});

it("constructs inactive for an already-aborted signal", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher({ signal: AbortSignal.abort() });
  watcher.oncancel = () => events.push("cancel");
  watcher.onclose = () => events.push("close");

  watcher.requestClose();
  processCloseWatcherCloseRequest();

  expect(events).toEqual([]);
  expect(watcher._isActive()).toBe(false);
});

it("destroys when the signal aborts later", () => {
  const controller = new AbortController();
  const events: string[] = [];
  const watcher = new CloseWatcher({ signal: controller.signal });
  watcher.oncancel = () => events.push("cancel");
  watcher.onclose = () => events.push("close");

  controller.abort();
  watcher.requestClose();
  processCloseWatcherCloseRequest();

  expect(events).toEqual([]);
  expect(watcher._isActive()).toBe(false);
});

it("fires close only once when the signal aborts after a close", () => {
  const controller = new AbortController();
  const events: string[] = [];
  const watcher = new CloseWatcher({ signal: controller.signal });
  watcher.oncancel = () => events.push("cancel");
  watcher.onclose = () => events.push("close");

  watcher.requestClose();
  controller.abort();

  expect(events).toEqual(["cancel", "close"]);
});

it("lets a new watcher open a fresh group after the signal aborts", () => {
  const controller = new AbortController();
  new CloseWatcher({ signal: controller.signal });
  controller.abort();

  const events: string[] = [];
  const watcher = new CloseWatcher();
  watcher.oncancel = () => events.push("cancel");
  watcher.onclose = () => events.push("close");

  processCloseWatcherCloseRequest();

  expect(events).toEqual(["cancel", "close"]);
});

it("rejects a signal that is not an AbortSignal", () => {
  expect(() => new CloseWatcher({ signal: {} as AbortSignal })).toThrow(TypeError);
});

it("runs oncancel and onclose in registration order with addEventListener", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher();
  watcher.addEventListener("cancel", () => events.push("listener-1"));
  watcher.oncancel = () => events.push("handler");
  watcher.addEventListener("cancel", () => events.push("listener-2"));
  watcher.onclose = () => events.push("close-handler");
  watcher.addEventListener("close", () => events.push("close-listener"));

  watcher.requestClose();

  expect(events).toEqual([
    "listener-1",
    "handler",
    "listener-2",
    "close-handler",
    "close-listener",
  ]);
  expect(watcher.oncancel).toBeTypeOf("function");
  expect(watcher.onclose).toBeTypeOf("function");
});

it("removes a cleared handler attribute", () => {
  const events: string[] = [];
  const watcher = new CloseWatcher();
  watcher.oncancel = () => events.push("handler");
  watcher.oncancel = null;
  watcher.addEventListener("close", () => events.push("close"));

  watcher.requestClose();

  expect(events).toEqual(["close"]);
  expect(watcher.oncancel).toBe(null);
});

it("consumes activation only when a cancel is prevented", () => {
  const events: Array<{ cancelable: boolean; prevented: boolean }> = [];
  notifyCloseWatcherUserActivation();
  const watcher = new CloseWatcher();
  watcher.addEventListener("cancel", (event) => {
    const prevent = events.length === 0;
    events.push({ cancelable: event.cancelable, prevented: prevent });
    if (prevent) event.preventDefault();
  });

  processCloseWatcherCloseRequest();
  expect(events).toEqual([{ cancelable: true, prevented: true }]);
  expect(watcher._isActive()).toBe(true);

  processCloseWatcherCloseRequest();
  expect(events).toEqual([
    { cancelable: true, prevented: true },
    { cancelable: false, prevented: false },
  ]);
  expect(watcher._isActive()).toBe(false);
});

it("shares one prevent-close permission across a group opened before the activation", () => {
  const events: Array<{ name: string; cancelable: boolean }> = [];
  for (const name of ["watcher1", "watcher2"]) {
    const watcher = new CloseWatcher();
    watcher.addEventListener("cancel", (event) =>
      events.push({ name, cancelable: event.cancelable }),
    );
  }
  notifyCloseWatcherUserActivation();

  processCloseWatcherCloseRequest();

  expect(events).toEqual([
    { name: "watcher2", cancelable: true },
    { name: "watcher1", cancelable: true },
  ]);
});

// The y/n sequences are the WPT user-activation cases: 'y' means a user interaction preceded that
// watcher's construction, so its cancel may be prevented only while the manager still has room.
const GROUPING_CASES: Array<{
  sequence: string;
  names: string[];
  cancelable: boolean[];
}> = [
  { sequence: "n", names: ["watcher1"], cancelable: [false] },
  { sequence: "nn", names: ["watcher2", "watcher1"], cancelable: [false, false] },
  {
    sequence: "nnn",
    names: ["watcher3", "watcher2", "watcher1"],
    cancelable: [false, false, false],
  },
  { sequence: "y", names: ["watcher1"], cancelable: [true] },
  { sequence: "yy", names: ["watcher2", "watcher1"], cancelable: [true, true] },
  { sequence: "yn", names: ["watcher2", "watcher1"], cancelable: [false, false] },
  { sequence: "ny", names: ["watcher2", "watcher1"], cancelable: [false, false] },
  {
    sequence: "yyn",
    names: ["watcher3", "watcher2", "watcher1"],
    cancelable: [false, false, false],
  },
  {
    sequence: "nyyn",
    names: ["watcher4", "watcher3", "watcher2", "watcher1"],
    cancelable: [false, false, false, false],
  },
];

for (const { sequence, names, cancelable } of GROUPING_CASES) {
  it(`groups watchers for the sequence ${sequence}`, () => {
    const events: Array<{ name: string; cancelable: boolean }> = [];
    for (let index = 0; index < sequence.length; index++) {
      if (sequence[index] === "y") notifyCloseWatcherUserActivation();
      const name = `watcher${index + 1}`;
      const watcher = new CloseWatcher();
      watcher.addEventListener("cancel", (event) =>
        events.push({ name, cancelable: event.cancelable }),
      );
    }

    for (let request = 0; request <= sequence.length; request++) {
      processCloseWatcherCloseRequest();
    }

    expect(events.map((event) => event.name)).toEqual(names);
    expect(events.map((event) => event.cancelable)).toEqual(cancelable);
  });
}

it("prunes an empty group that is not the last one", () => {
  // One activation allows two groups. Destroying the first leaves a hole in the
  // middle; if it is not pruned, groups.length stays 2 and the second watcher's
  // cancel becomes non-cancelable when the spec makes it cancelable.
  notifyCloseWatcherUserActivation();
  const first = new CloseWatcher();
  const second = new CloseWatcher();
  const seen: boolean[] = [];
  second.addEventListener("cancel", (event) => seen.push(event.cancelable));
  first.destroy();
  processCloseWatcherCloseRequest();
  expect(seen).toEqual([true]);
});

it("decrements the allowed group count once per close request", () => {
  // Two watchers in one group must not each consume a group slot.
  notifyCloseWatcherUserActivation();
  const watchers = ["a", "b", "c"].map(() => new CloseWatcher());
  const seen: Array<[string, boolean]> = [];
  for (const [index, watcher] of watchers.entries()) {
    watcher.addEventListener("cancel", (event) => seen.push([String(index), event.cancelable]));
  }
  notifyCloseWatcherUserActivation();
  processCloseWatcherCloseRequest();
  processCloseWatcherCloseRequest();
  expect(seen.every(([, cancelable]) => cancelable)).toBe(true);
});

it("still decrements the allowed group count when a cancel is prevented", () => {
  notifyCloseWatcherUserActivation();
  const first = new CloseWatcher();
  first.addEventListener("cancel", (event) => event.preventDefault());
  processCloseWatcherCloseRequest();
  notifyCloseWatcherUserActivation();
  const second = new CloseWatcher();
  const seen: boolean[] = [];
  second.addEventListener("cancel", (event) => seen.push(event.cancelable));
  processCloseWatcherCloseRequest();
  expect(seen).toEqual([false]);
});
