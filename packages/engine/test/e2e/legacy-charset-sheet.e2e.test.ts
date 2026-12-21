// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("an iso-8859-15 stylesheet still applies", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/latin1-sheet.html", {
    waitUntil: "domcontentloaded",
  });

  const bg = (await page.evaluate(
    () => getComputedStyle(document.getElementById("legacy")!).backgroundColor,
  )) as string;
  expect(bg).toBe("rgb(9, 87, 65)");
}, 120_000);

test("a CSS byte order mark overrides the header and @charset supplies a fallback", async ({
  page,
}) => {
  await setContent(
    page,
    `<!doctype html><link rel="stylesheet" href="data:text/css,%40charset%20%22windows-1250%22%3B%23%C8%7Bvisibility%3Ahidden%7D">
    <link rel="stylesheet" href="data:text/css;charset=windows-1251,%EF%BB%BF%23%C3%A9%7Bvisibility%3Ahidden%7D">
    <div id="Č"></div><div id="é"></div><div id="И"></div>`,
    { waitUntil: "load" },
  );
  expect(
    await page.evaluate(() =>
      Array.from(document.querySelectorAll("div"), (el) => getComputedStyle(el).visibility),
    ),
  ).toEqual(["hidden", "hidden", "visible"]);
});
