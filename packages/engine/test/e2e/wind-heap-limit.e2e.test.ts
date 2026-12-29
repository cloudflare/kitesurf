// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("an endless loop stops with an error while other pages and the engine answer", async ({
  browserFactory,
}) => {
  const browser = await browserFactory();
  const looping = await browser.newPage();
  const other = await browser.newPage();
  await setContent(looping, "<title>loop</title>");
  await setContent(other, "<title>other</title>");
  await expect(looping.evaluate("for (;;);")).rejects.toThrow(
    /RuntimeLimitError: reached the maximum number of iteration loops/,
  );
  expect(await looping.evaluate("[document.title, 1 + 1]")).toEqual(["loop", 2]);
  expect(await other.evaluate("[document.title, 1 + 1]")).toEqual(["other", 2]);
  expect(await browser.version()).not.toBe("");
}, 60_000);

test("a million awaits in one task are not stopped", async ({ page }) => {
  await setContent(page, "<title>awaits</title>");
  const total = await page.evaluate(`(async () => {
    let total = 0;
    for (let i = 0; i < 1000000; i++) total += await 1;
    return total;
  })()`);
  expect(total).toBe(1000000);
}, 120_000);

test("a page that keeps 90 MiB of buffers is not stopped", async ({ page }) => {
  await setContent(page, "<title>keep</title>");
  const kept = await page.evaluate(`(() => {
    const keep = [];
    for (let i = 0; i < 90; i++) keep.push(new Uint8Array(1024 * 1024));
    globalThis.__keep = keep;
    return keep.length;
  })()`);
  expect(kept).toBe(90);
  expect(await page.evaluate("[globalThis.__keep.length, document.title]")).toEqual([90, "keep"]);
}, 120_000);

test("a page that makes much garbage but keeps little is not stopped", async ({ page }) => {
  await setContent(page, "<title>garbage</title>");
  const total = await page.evaluate(`(() => {
    let total = 0;
    for (let i = 0; i < 200000; i++) {
      const a = [];
      for (let j = 0; j < 16; j++) a.push({ j });
      total += a.length;
    }
    return total;
  })()`);
  expect(total).toBe(3200000);
  expect(await page.evaluate("document.title")).toBe("garbage");
}, 180_000);
