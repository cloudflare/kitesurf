// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

async function colorsThroughEdits(page: Page, id: string): Promise<string[]> {
  await page.waitForFunction(() => {
    const sheet = document.styleSheets[0];
    return sheet !== undefined && sheet.cssRules.length > 0;
  });
  return page.evaluate((target) => {
    const sheet = document.styleSheets[0];
    const element = document.getElementById(target);
    if (!element || !sheet) throw new Error("the fixture has no such element");
    const colors = [getComputedStyle(element).color];
    const step = (edit: () => void): void => {
      edit();
      colors.push(getComputedStyle(element).color);
    };
    const [rule] = sheet.cssRules;
    if (!(rule instanceof CSSStyleRule)) throw new Error("the sheet starts with a style rule");
    const { selectorText } = rule;
    const important = `@media print { #${target} { color: rgb(7, 8, 9) !important } }`;

    step(() => sheet.insertRule(`#${target}#${target} { color: rgb(1, 2, 3) }`, 0));
    step(() => sheet.deleteRule(0));
    step(() => rule.style.setProperty("color", "rgb(4, 5, 6)"));
    step(() => {
      rule.selectorText = "#nothing";
    });
    step(() => {
      rule.selectorText = selectorText;
    });
    step(() => sheet.insertRule(important, sheet.cssRules.length));
    step(() => {
      const media = sheet.cssRules[sheet.cssRules.length - 1];
      if (media instanceof CSSMediaRule) media.media.mediaText = "screen";
    });
    step(() => {
      sheet.disabled = true;
    });
    step(() => {
      sheet.disabled = false;
    });
    return colors;
  }, id);
}

test("edits of a linked sheet reach the page", async ({ page }) => {
  const fixtures: Array<[string, string, string]> = [
    ["external-sheet.html", "x", "rgb(0, 128, 0)"],
    ["cors-sheet-clean.html", "target", "rgb(0, 0, 255)"],
  ];
  for (const [file, id, authored] of fixtures) {
    await page.goto(`https://ks.invalid/__fixtures/${file}`, { waitUntil: "domcontentloaded" });
    expect(await colorsThroughEdits(page, id)).toEqual([
      authored,
      "rgb(1, 2, 3)",
      authored,
      "rgb(4, 5, 6)",
      "rgb(0, 0, 0)",
      "rgb(4, 5, 6)",
      "rgb(4, 5, 6)",
      "rgb(7, 8, 9)",
      "rgb(0, 0, 0)",
      "rgb(7, 8, 9)",
    ]);
  }
}, 120_000);
