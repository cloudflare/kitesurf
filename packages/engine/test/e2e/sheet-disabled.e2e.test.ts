// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const RED = "rgb(255, 0, 0)";
const LIME = "rgb(0, 255, 0)";
const BLACK = "rgb(0, 0, 0)";

const href = (color: string): string =>
  `data:text/css,${encodeURIComponent(`#t { color: ${color} }`)}`;

test("a style element is disabled through its sheet and has no attribute", async ({ page }) => {
  await setContent(page, "<style>#t { color: red }</style><p id='t'>text</p>");
  const result = await page.evaluate(() => {
    const style = document.querySelector("style");
    const target = document.getElementById("t");
    if (!style?.sheet || !target) throw new Error("the page is incomplete");
    const { sheet } = style;
    const seen: unknown[] = [];
    const note = () => {
      const { color } = getComputedStyle(target);
      seen.push([style.disabled, sheet.disabled, style.hasAttribute("disabled"), color]);
    };
    note();
    style.disabled = true;
    note();
    sheet.insertRule("#t { margin: 1px }", 0);
    note();
    sheet.disabled = false;
    note();
    const detached = document.createElement("style");
    detached.disabled = true;
    return { seen, detached: detached.disabled };
  });
  expect(result).toEqual({
    seen: [
      [false, false, false, RED],
      [true, true, false, BLACK],
      [true, true, false, BLACK],
      [false, false, false, RED],
    ],
    detached: false,
  });
});

test("a disabled link has no sheet, and enabling it loads a new one", async ({ page }) => {
  await setContent(page, `<link rel="stylesheet" href="${href("red")}"><p id="t">text</p>`);
  const result = await page.evaluate(async () => {
    const link = document.querySelector("link");
    const target = document.getElementById("t");
    if (!link?.sheet || !target) throw new Error("the page is incomplete");
    const color = () => getComputedStyle(target).color;
    const { sheet: old } = link;
    old.disabled = true;
    const throughSheet = [link.disabled, color()];
    old.disabled = false;

    link.disabled = true;
    const disabled = [link.sheet, old.ownerNode, document.styleSheets.length, color()];
    const loaded = new Promise((resolve) => link.addEventListener("load", resolve));
    link.disabled = false;
    await loaded;
    const { sheet } = link;
    const isNew = sheet !== null && sheet !== old && sheet === document.styleSheets[0];
    return { throughSheet, disabled, isNew, isDisabled: sheet?.disabled, color: color() };
  });
  expect(result).toEqual({
    throughSheet: [false, BLACK],
    disabled: [null, null, 0, BLACK],
    isNew: true,
    isDisabled: false,
    color: RED,
  });
});

test("a theme switcher moves between alternate sheets", async ({ page }) => {
  await setContent(
    page,
    `<link rel="stylesheet" title="light" href="${href("red")}">
     <link rel="alternate stylesheet" title="dark" href="${href("lime")}">
     <p id="t">text</p>`,
  );
  const states = () =>
    page.evaluate(() => {
      const target = document.getElementById("t");
      const sheets = [...document.styleSheets].map((sheet) => [sheet.title, sheet.disabled]);
      return [target && getComputedStyle(target).color, ...sheets];
    });
  await expect.poll(states).toEqual([RED, ["light", false], ["dark", true]]);

  await page.evaluate(() => {
    for (const link of document.querySelectorAll("link")) {
      link.disabled = true;
      if (link.title === "dark") link.disabled = false;
    }
  });
  await expect.poll(states).toEqual([LIME, ["dark", false]]);
});
