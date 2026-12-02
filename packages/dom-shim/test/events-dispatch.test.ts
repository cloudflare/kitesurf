// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it, vi } from "vitest";
import { WINDOW_KEY } from "../src/state.js";
import {
  addListener,
  callbackRealmOf,
  propagationPath,
  reportException,
  tagCallbackRealm,
} from "../src/events/dispatch.js";
import { EMPTY_ROOT_CHAIN } from "../src/events/event.js";

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

it("builds a single window hop for the window target", () => {
  const path = propagationPath(WINDOW_KEY);
  expect(path).toHaveLength(1);
  expect(path[0]).toMatchObject({
    key: WINDOW_KEY,
    target: WINDOW_KEY,
    relatedTarget: null,
    inShadowTree: false,
  });
  expect(path[0].rootChain).toBe(EMPTY_ROOT_CHAIN);
});

it("keeps an object EventTarget as the only hop", () => {
  const target = {
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent() {
      return false;
    },
  };
  const path = propagationPath(target);
  expect(path).toHaveLength(1);
  expect(path[0].key).toBe(target);
  expect(path[0].target).toBe(target);
});

it("reports a throw to the target window's onerror once", () => {
  const calls: unknown[][] = [];
  const win = {
    onerror(...args: unknown[]) {
      calls.push(args);
      return true;
    },
  };
  const thrown = new Error("boom");
  reportException(thrown, win);
  expect(calls).toHaveLength(1);
  expect(calls[0]).toEqual(["Uncaught Error: boom", "", 0, 0, thrown]);
});

it("exposes the error event on the reporting realm", () => {
  let seen: unknown;
  const win = {
    onerror() {
      seen = (this as { event?: unknown }).event;
      return true;
    },
  };
  const thrown = new Error("boom");
  reportException(thrown, win);
  expect(seen).toMatchObject({ type: "error", error: thrown });
});

it("does not report the same throw recursively", () => {
  let calls = 0;
  const win = {
    onerror() {
      calls += 1;
      reportException(new Error("inner"), win);
      return true;
    },
  };
  reportException(new Error("outer"), win);
  expect(calls).toBe(1);
});

it("tags a callback with the window that owns its realm", () => {
  const win = {};
  const fn = () => {};
  expect(callbackRealmOf(fn)).toBeUndefined();
  tagCallbackRealm(fn, win);
  expect(callbackRealmOf(fn)).toBe(win);
});

it("rejects a signal that is not an AbortSignal", () => {
  const options: Record<string, unknown> = {};
  options.signal = 1;
  expect(() => addListener("events-dispatch-test", "click", () => {}, options)).toThrow(TypeError);
});

it("rejects a null signal and ignores an undefined signal", () => {
  expect(() => addListener("events-dispatch-test", "click", () => {}, { signal: null })).toThrow(
    TypeError,
  );
  expect(() =>
    addListener("events-dispatch-test", "click", () => {}, { signal: undefined }),
  ).not.toThrow();
});
