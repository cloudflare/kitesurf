// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterEach, expect, it } from "vitest";
import type { DocumentImpl } from "../src/document.js";
import { captureWindowGlobalBaseline, installWindow } from "../src/window.js";

const NAME = "ksPageGlobalProbe";
const BASELINE_NAME = "ksBaselineGlobalProbe";

afterEach(() => {
  Reflect.deleteProperty(globalThis, NAME);
  Reflect.deleteProperty(globalThis, BASELINE_NAME);
  captureWindowGlobalBaseline();
});

it("shows a page global added after the baseline as a window own property", () => {
  const { window: win } = installWindow({} as DocumentImpl);
  captureWindowGlobalBaseline();
  Reflect.set(globalThis, NAME, 7);

  expect(Object.getOwnPropertyNames(win)).toContain(NAME);
  expect(Object.keys(win)).toContain(NAME);
  expect(Object.getOwnPropertyDescriptor(win, NAME)).toEqual({
    value: 7,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  expect(win[NAME]).toBe(7);
});

it("keeps host globals captured at the baseline off the window's own keys", () => {
  Reflect.defineProperty(globalThis, BASELINE_NAME, {
    value: 1,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  const { window: win } = installWindow({} as DocumentImpl);
  captureWindowGlobalBaseline();

  expect(Object.getOwnPropertyNames(win)).not.toContain(BASELINE_NAME);
});

it("reports a host global's descriptor so declarations see the existing binding", () => {
  Reflect.defineProperty(globalThis, BASELINE_NAME, {
    value: 1,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  const { window: win } = installWindow({} as DocumentImpl);
  captureWindowGlobalBaseline();

  expect(Object.getOwnPropertyDescriptor(win, BASELINE_NAME)).toEqual({
    value: 1,
    writable: true,
    enumerable: true,
    configurable: true,
  });
  expect(win[BASELINE_NAME]).toBe(1);
});
