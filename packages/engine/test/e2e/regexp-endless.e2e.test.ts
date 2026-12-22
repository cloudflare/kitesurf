// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// An endless regular expression must spend the page's fuel, fail, and leave the page alive.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("an endless regular expression stops with an error and the page stays alive", async ({
  page,
}) => {
  await setContent(page, "<!doctype html><title>alive</title>");
  await expect(
    page.evaluate(() => {
      window.eval("/(a*)*$/.test('a'.repeat(5000) + '!')");
    }),
  ).rejects.toThrow(/RuntimeLimitError: reached the maximum number of iteration loops/);
  expect(
    await page.evaluate(() => window.eval("/x*y/.test('x'.repeat(1000000))")),
  ).toBe(false);
  expect(await page.evaluate(() => document.title)).toBe("alive");
}, 60_000);
