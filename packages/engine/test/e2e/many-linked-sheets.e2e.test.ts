// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SHEETS = 40;

test("a page can read and edit every one of many linked sheets", async ({ page, cdpSession }) => {
  const links = Array.from({ length: SHEETS }, (_, index) => {
    const css = `/* sheet ${index} */ #t { --s${index}: ${index} } .é${index} { top: 0 }`;
    return `<link rel="stylesheet" href="data:text/css,${encodeURIComponent(css)}">`;
  });
  await setContent(page, `<!doctype html>${links.join("")}<p id="t">text</p>`);
  const lastValue = () =>
    page.evaluate(
      (name) => {
        const target = document.getElementById("t");
        return target && getComputedStyle(target).getPropertyValue(name).trim();
      },
      `--s${SHEETS - 1}`,
    );
  await expect.poll(lastValue).toBe(String(SHEETS - 1));

  const result = await page.evaluate(() => {
    const sheets = [...document.styleSheets];
    const target = document.getElementById("t");
    const [first] = sheets;
    if (!target || !first) throw new Error("the page has no target");
    const counts = new Set(sheets.map((sheet) => sheet.cssRules.length));
    const last = first.cssRules[first.cssRules.length - 1];
    first.insertRule("#t { color: rgb(1, 2, 3) }", 0);
    return {
      counts: [...counts],
      last: last instanceof CSSStyleRule ? last.selectorText : "",
      color: getComputedStyle(target).color,
      kept: getComputedStyle(target).getPropertyValue("--s0").trim(),
    };
  });
  expect(result).toEqual({ counts: [2], last: ".é0", color: "rgb(1, 2, 3)", kept: "0" });

  const added: string[] = [];
  cdpSession.on("CSS.styleSheetAdded", ({ header }) => {
    if (header.sourceURL.startsWith("data:text/css")) added.push(header.styleSheetId);
  });
  await cdpSession.send("DOM.enable");
  await cdpSession.send("CSS.enable");
  await expect.poll(() => added.length).toBe(SHEETS);
  const texts = await Promise.all(
    added.map((styleSheetId) => cdpSession.send("CSS.getStyleSheetText", { styleSheetId })),
  );
  expect(texts.filter(({ text }) => !text.includes("/* sheet "))).toEqual([]);
});
