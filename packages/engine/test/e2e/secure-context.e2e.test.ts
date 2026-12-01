// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// window.isSecureContext follows the committed document origin, so loopback http and https are
// secure, a non-localhost http origin is not, and an opaque data: origin is not.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The fixture worker serves by pathname, so the hostname only selects the origin.
const FIXTURE_PATH = "/__fixtures/entity-parse.html";

function readIsSecureContext(page: Page): Promise<boolean> {
  return page.evaluate(() => window.isSecureContext);
}

test("loopback http is a secure context", async ({ page }) => {
  await page.goto(`http://127.0.0.1:8787${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(true);
}, 120_000);

test("https is a secure context", async ({ page }) => {
  await page.goto(`https://ks.invalid${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(true);
}, 120_000);

test("a non-localhost http origin is not a secure context", async ({ page }) => {
  await page.goto(`http://example.test${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(false);
}, 120_000);

// A domain whose name starts with "127." is not an address in 127.0.0.0/8.
test("a domain host that starts with 127. is not a secure context", async ({ page }) => {
  await page.goto(`http://127.example.test:8787${FIXTURE_PATH}`, { waitUntil: "load" });
  expect(await readIsSecureContext(page)).toBe(false);
}, 120_000);

test("a data: page is not a secure context", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  expect(await readIsSecureContext(page)).toBe(false);
}, 120_000);

test("isSecureContext is a readonly enumerable accessor", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  const descriptor = await page.evaluate(() => {
    const own = Object.getOwnPropertyDescriptor(window, "isSecureContext");
    if (own === undefined) return null;
    return {
      hasGetter: typeof own.get === "function",
      hasSetter: typeof own.set === "function",
      hasValue: "value" in own,
      enumerable: own.enumerable,
      configurable: own.configurable,
    };
  });
  expect(descriptor).toEqual({
    hasGetter: true,
    hasSetter: false,
    hasValue: false,
    enumerable: true,
    configurable: true,
  });
}, 120_000);

// Negative control: an insecure context must not disable SubtleCrypto.
test("crypto.subtle stays available on a data: page", async ({ page }) => {
  await setContent(page, "<p>x</p>");
  expect(await page.evaluate(() => typeof crypto.subtle)).toBe("object");
}, 120_000);
