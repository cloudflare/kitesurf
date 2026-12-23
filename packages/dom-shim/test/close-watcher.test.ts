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

function track(watcher: CloseWatcher): string[] {
  const events: string[] = [];
  watcher.addEventListener("cancel", (event) => events.push(`cancel:${event.cancelable}`));
  watcher.addEventListener("close", () => events.push("close"));
  return events;
}

it("is an EventTarget with the pinned CloseWatcher shape", () => {
  const watcher = new CloseWatcher();
  vi.stubGlobal("EventTarget", KsEventTarget);
  expect([
    watcher instanceof EventTarget,
    Object.getPrototypeOf(CloseWatcher),
    Object.getPrototypeOf(CloseWatcher.prototype),
  ]).toEqual([true, KsEventTarget, KsEventTarget.prototype]);
  expect([
    CloseWatcher.name,
    CloseWatcher.length,
    Object.prototype.toString.call(CloseWatcher.prototype),
  ]).toEqual(["CloseWatcher", 0, "[object CloseWatcher]"]);
  for (const name of ["requestClose", "close", "destroy"]) {
    const descriptor = Object.getOwnPropertyDescriptor(CloseWatcher.prototype, name);
    expect([descriptor?.enumerable, descriptor?.value.length]).toEqual([true, 0]);
  }
  for (const name of ["oncancel", "onclose"]) {
    const descriptor = Object.getOwnPropertyDescriptor(CloseWatcher.prototype, name);
    expect([descriptor?.enumerable, typeof descriptor?.get, typeof descriptor?.set]).toEqual([
      true,
      "function",
      "function",
    ]);
  }
});

it("requestClose fires cancel then close and preventDefault suppresses close", () => {
  const first = new CloseWatcher();
  const firstEvents = track(first);
  first.requestClose();
  expect(firstEvents).toEqual(["cancel:true", "close"]);
  const second = new CloseWatcher();
  const secondEvents = track(second);
  second.addEventListener("cancel", (event) => event.preventDefault());
  second.requestClose();
  expect([secondEvents, second._isActive()]).toEqual([["cancel:true"], true]);
});

it("guards reentrant requestClose and marks inactive before close dispatch", () => {
  const first = new CloseWatcher();
  const events: string[] = [];
  first.oncancel = () => {
    events.push("cancel");
    first.requestClose();
  };
  first.onclose = () => events.push("close");
  first.requestClose();
  const second = new CloseWatcher();
  const secondEvents: string[] = [];
  let activeDuringClose: boolean | null = null;
  second.oncancel = () => secondEvents.push("cancel");
  second.onclose = () => {
    secondEvents.push("close");
    activeDuringClose = second._isActive();
    second.requestClose();
    secondEvents.push("after-request");
  };
  second.requestClose();
  expect([events, activeDuringClose, secondEvents]).toEqual([
    ["cancel", "close"],
    false,
    ["cancel", "close", "after-request"],
  ]);
});

it("destroy prevents both events", () => {
  const destroyed = new CloseWatcher();
  const destroyedEvents = track(destroyed);
  destroyed.destroy();
  destroyed.requestClose();
  processCloseWatcherCloseRequest();
  expect([destroyedEvents, destroyed._isActive()]).toEqual([[], false]);
});

it("constructs inactive for an already-aborted signal", () => {
  const watcher = new CloseWatcher({ signal: AbortSignal.abort() });
  const events = track(watcher);
  watcher.requestClose();
  processCloseWatcherCloseRequest();
  expect([events, watcher._isActive()]).toEqual([[], false]);
});

it("destroys when the signal aborts later", () => {
  const controller = new AbortController();
  const watcher = new CloseWatcher({ signal: controller.signal });
  const events = track(watcher);
  controller.abort();
  watcher.requestClose();
  processCloseWatcherCloseRequest();
  expect([events, watcher._isActive()]).toEqual([[], false]);
});

it("fires close only once when the signal aborts after a close", () => {
  const controller = new AbortController();
  const watcher = new CloseWatcher({ signal: controller.signal });
  const events = track(watcher);
  watcher.requestClose();
  controller.abort();
  expect(events).toEqual(["cancel:true", "close"]);
});

it("lets a new watcher open a fresh group after the signal aborts", () => {
  const controller = new AbortController();
  new CloseWatcher({ signal: controller.signal });
  controller.abort();
  const fresh = new CloseWatcher();
  const events: string[] = [];
  fresh.oncancel = () => events.push("cancel");
  fresh.onclose = () => events.push("close");
  processCloseWatcherCloseRequest();
  expect(events).toEqual(["cancel", "close"]);
});

it("rejects a signal that is not an AbortSignal", () => {
  expect(() => new CloseWatcher({ signal: {} as AbortSignal })).toThrow(TypeError);
});

it("rejects a primitive options argument and accepts null", () => {
  for (const value of [5, "x", true, Symbol("s")]) {
    expect(() => Reflect.construct(CloseWatcher, [value])).toThrow(TypeError);
  }
  expect(() => Reflect.construct(CloseWatcher, [null])).not.toThrow();
});

it("runs handlers in registration order and removes cleared handlers", () => {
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
  expect([typeof watcher.oncancel, typeof watcher.onclose]).toEqual(["function", "function"]);
  const cleared = new CloseWatcher();
  const clearedEvents: string[] = [];
  cleared.oncancel = () => clearedEvents.push("handler");
  cleared.oncancel = null;
  cleared.addEventListener("close", () => clearedEvents.push("close"));
  cleared.requestClose();
  expect([clearedEvents, cleared.oncancel]).toEqual([["close"], null]);
});

it("consumes activation only when a cancel is prevented and shares permission across a group", () => {
  const events: Array<{ cancelable: boolean; prevented: boolean }> = [];
  notifyCloseWatcherUserActivation();
  const watcher = new CloseWatcher();
  watcher.addEventListener("cancel", (event) => {
    const prevent = events.length === 0;
    events.push({ cancelable: event.cancelable, prevented: prevent });
    if (prevent) event.preventDefault();
  });
  processCloseWatcherCloseRequest();
  expect([events, watcher._isActive()]).toEqual([[{ cancelable: true, prevented: true }], true]);
  processCloseWatcherCloseRequest();
  expect([events, watcher._isActive()]).toEqual([
    [
      { cancelable: true, prevented: true },
      { cancelable: false, prevented: false },
    ],
    false,
  ]);
  const groupEvents: Array<{ name: string; cancelable: boolean }> = [];
  for (const name of ["watcher1", "watcher2"]) {
    const member = new CloseWatcher();
    member.addEventListener("cancel", (event) =>
      groupEvents.push({ name, cancelable: event.cancelable }),
    );
  }
  notifyCloseWatcherUserActivation();
  processCloseWatcherCloseRequest();
  expect(groupEvents).toEqual([
    { name: "watcher2", cancelable: true },
    { name: "watcher1", cancelable: true },
  ]);
});

const GROUPING_CASES: Array<{ sequence: string; names: string[]; cancelable: boolean[] }> = [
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

it("groups watchers for every y/n activation sequence", () => {
  for (const { sequence, names, cancelable } of GROUPING_CASES) {
    resetCloseWatcherManager();
    const events: Array<{ name: string; cancelable: boolean }> = [];
    for (let index = 0; index < sequence.length; index++) {
      if (sequence[index] === "y") notifyCloseWatcherUserActivation();
      const name = `watcher${index + 1}`;
      const watcher = new CloseWatcher();
      watcher.addEventListener("cancel", (event) =>
        events.push({ name, cancelable: event.cancelable }),
      );
    }
    for (let request = 0; request <= sequence.length; request++) processCloseWatcherCloseRequest();
    expect(events.map((event) => event.name)).toEqual(names);
    expect(events.map((event) => event.cancelable)).toEqual(cancelable);
  }
});

it("prunes middle empty groups and decrements allowed groups once per request", () => {
  notifyCloseWatcherUserActivation();
  const first = new CloseWatcher();
  const second = new CloseWatcher();
  const seen: boolean[] = [];
  second.addEventListener("cancel", (event) => seen.push(event.cancelable));
  first.destroy();
  processCloseWatcherCloseRequest();
  expect(seen).toEqual([true]);
  resetCloseWatcherManager();
  notifyCloseWatcherUserActivation();
  const watchers = ["a", "b", "c"].map(() => new CloseWatcher());
  const seenOnce: Array<[string, boolean]> = [];
  for (const [index, watcher] of watchers.entries())
    watcher.addEventListener("cancel", (event) => seenOnce.push([String(index), event.cancelable]));
  notifyCloseWatcherUserActivation();
  processCloseWatcherCloseRequest();
  processCloseWatcherCloseRequest();
  expect(seenOnce.every(([, cancelable]) => cancelable)).toBe(true);
  resetCloseWatcherManager();
  notifyCloseWatcherUserActivation();
  const prevented = new CloseWatcher();
  prevented.addEventListener("cancel", (event) => event.preventDefault());
  processCloseWatcherCloseRequest();
  notifyCloseWatcherUserActivation();
  const after = new CloseWatcher();
  const afterSeen: boolean[] = [];
  after.addEventListener("cancel", (event) => afterSeen.push(event.cancelable));
  processCloseWatcherCloseRequest();
  expect(afterSeen).toEqual([false]);
});
