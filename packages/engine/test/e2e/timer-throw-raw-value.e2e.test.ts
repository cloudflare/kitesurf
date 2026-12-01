// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A page timer that throws a value that is not an Error must not take the CDP client down with
// it: the page reports the throw as a pageerror and keeps running.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Starts a 0 ms timer that marks itself as run and then runs `statement`, so a later read of the
// flag also proves the throw already happened.
async function throwInTimer(page: Page, statement: string): Promise<string[]> {
  const pageErrors: string[] = [];
  page.on("pageerror", (error) => pageErrors.push(error.message));
  await setContent(
    page,
    `<script>
      setTimeout(function () {
        window.__timerRan = true;
        ${statement}
      }, 0);
    </script>`,
  );
  await page.waitForFunction("window.__timerRan === true", { timeout: 10_000 });
  return pageErrors;
}

test("a timer that throws a plain object reports a pageerror and the page keeps running", async ({
  page,
}) => {
  const pageErrors = await throwInTimer(page, "throw { a: 1 };");
  await expect.poll(() => pageErrors.length, { timeout: 10_000 }).toBeGreaterThanOrEqual(1);
  expect(await page.evaluate(() => 1)).toBe(1);
});

test("a timer that throws a string reports a pageerror and the page keeps running", async ({
  page,
}) => {
  const pageErrors = await throwInTimer(page, 'throw "boom";');
  await expect.poll(() => pageErrors.length, { timeout: 10_000 }).toBeGreaterThanOrEqual(1);
  expect(await page.evaluate(() => 1)).toBe(1);
});

test("a timer that throws an Error keeps its message", async ({ page }) => {
  const pageErrors = await throwInTimer(page, 'throw new Error("named");');
  await expect
    .poll(() => pageErrors.some((message) => message.includes("named")), { timeout: 10_000 })
    .toBe(true);
  expect(await page.evaluate(() => 1)).toBe(1);
});

// Negative control: a timer that returns normally reports nothing.
test("a timer that does not throw reports no pageerror", async ({ page }) => {
  const pageErrors = await throwInTimer(page, "return;");
  // A reported throw reaches the client within the next command's reply, and this wait already
  // round-tripped; the extra delay covers the page's own wake path.
  await new Promise((resolve) => setTimeout(resolve, 300));
  expect(pageErrors).toEqual([]);
});
