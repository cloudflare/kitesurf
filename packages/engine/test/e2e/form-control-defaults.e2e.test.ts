// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MACOS = "?ks_font_profile=macos";

const MARKUP = `<style>
  body { margin: 0; }
</style>
<input id="text">
<textarea id="ta"></textarea>
<input id="cb" type="checkbox">
<input id="rng" type="range">`;

test("form controls keep their default styles and natural sizes", async ({ page }) => {
  await setContent(page, MARKUP);
  const result = await page.evaluate(() => {
    const rect = (id: string): [number, number] => {
      const r = document.getElementById(id)!.getBoundingClientRect();
      return [r.width, r.height];
    };
    const style = getComputedStyle(document.getElementById("text")!);
    const cb = getComputedStyle(document.getElementById("cb")!);
    const rng = getComputedStyle(document.getElementById("rng")!);
    return {
      fontSize: style.fontSize,
      fontFamily: style.fontFamily,
      paddingTop: style.paddingTop,
      paddingLeft: style.paddingLeft,
      borderTopWidth: style.borderTopWidth,
      borderTopStyle: style.borderTopStyle,
      borderTopColor: style.borderTopColor,
      boxSizing: style.boxSizing,
      backgroundColor: style.backgroundColor,
      text: rect("text"),
      ta: rect("ta"),
      cb: rect("cb"),
      rng: rect("rng"),
      cbMargin: [cb.marginTop, cb.marginRight, cb.marginBottom, cb.marginLeft],
      rngMargin: [rng.marginTop, rng.marginRight, rng.marginBottom, rng.marginLeft],
    };
  });

  expect(result.fontSize).toBe("13.3333px");
  expect(result.fontFamily.startsWith("Arial")).toBe(true);
  expect(result.paddingTop).toBe("1px");
  expect(result.paddingLeft).toBe("2px");
  expect(result.borderTopWidth).toBe("2px");
  expect(result.borderTopStyle).toBe("inset");
  expect(result.borderTopColor).toBe("rgb(118, 118, 118)");
  // The page has no doctype, and a text field has other box sizing in quirks mode.
  expect(result.boxSizing).toBe("border-box");
  expect(result.backgroundColor).toBe("rgb(255, 255, 255)");
  expect(result.text).toEqual([156, 24]);
  expect(result.ta).toEqual([182, 42]);
  expect(result.cb).toEqual([13, 13]);
  expect(result.cbMargin).toEqual(["3px", "3px", "3px", "4px"]);
  expect(result.rng).toEqual([129, 16]);
  expect(result.rngMargin).toEqual(["2px", "2px", "2px", "2px"]);
}, 120_000);

test("the macos profile resolves Arial to Arimo for a text field", async ({ browserFactory }) => {
  const browser = await browserFactory({ query: MACOS });
  const page = (await browser.pages())[0] ?? (await browser.newPage());
  await setContent(page, MARKUP);
  const rect = await page.evaluate(() => {
    const r = document.getElementById("text")!.getBoundingClientRect();
    return [r.width, r.height];
  });
  expect(rect).toEqual([153, 21]);
}, 120_000);
