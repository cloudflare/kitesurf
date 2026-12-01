// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// navigator.storage exposes Chrome's StorageManager; estimate() sums the localStorage entries.
// A data: URL is an opaque origin where localStorage throws, so these run on the fixture origin.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";

const FIXTURE_URL = "http://127.0.0.1:8787/__fixtures/accessibility.html";

async function openFixture(page: Page): Promise<void> {
  await page.goto(FIXTURE_URL, { waitUntil: "load" });
}

test("navigator.storage is a StorageManager", async ({ page }) => {
  await openFixture(page);
  const result = await page.evaluate(() => ({
    isInstance: navigator.storage instanceof StorageManager,
    tag: Object.prototype.toString.call(navigator.storage),
  }));
  expect(result.isInstance).toBe(true);
  expect(result.tag).toBe("[object StorageManager]");
}, 120_000);

test("estimate() reports numbers with usage within quota", async ({ page }) => {
  await openFixture(page);
  const estimate = await page.evaluate(() => navigator.storage.estimate());
  if (typeof estimate.quota !== "number" || typeof estimate.usage !== "number") {
    throw new Error(`estimate() did not return numbers: ${JSON.stringify(estimate)}`);
  }
  expect(estimate.quota).toBeGreaterThan(0);
  expect(estimate.usage).toBeGreaterThanOrEqual(0);
  expect(estimate.usage).toBeLessThanOrEqual(estimate.quota);
}, 120_000);

test("estimate() usage grows with the localStorage entries", async ({ page }) => {
  await openFixture(page);
  const measurement = await page.evaluate(async () => {
    localStorage.removeItem("k");
    const before = (await navigator.storage.estimate()).usage ?? 0;
    localStorage.setItem("k", "v".repeat(1000));
    const after = (await navigator.storage.estimate()).usage ?? 0;
    return { before, after };
  });
  expect(measurement.after - measurement.before).toBeGreaterThanOrEqual(2000);
}, 120_000);

test("persisted() resolves false", async ({ page }) => {
  await openFixture(page);
  expect(await page.evaluate(() => navigator.storage.persisted())).toBe(false);
}, 120_000);

test("persist() resolves false", async ({ page }) => {
  await openFixture(page);
  expect(await page.evaluate(() => navigator.storage.persist())).toBe(false);
}, 120_000);

test("new StorageManager() throws a TypeError", async ({ page }) => {
  await openFixture(page);
  const outcome = await page.evaluate(() => {
    try {
      new StorageManager();
      return "did-not-throw";
    } catch (error) {
      return error instanceof TypeError ? "TypeError" : String(error);
    }
  });
  expect(outcome).toBe("TypeError");
}, 120_000);

// Negative control: localStorage still stores and returns values, so the estimate() growth above
// comes from the entries and not from a storage path that silently throws.
test("localStorage still stores and returns values", async ({ page }) => {
  await openFixture(page);
  const stored = await page.evaluate(() => {
    localStorage.setItem("k", "stored-value");
    const value = localStorage.getItem("k");
    localStorage.removeItem("k");
    return value;
  });
  expect(stored).toBe("stored-value");
}, 120_000);
