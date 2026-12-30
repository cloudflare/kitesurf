// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const INLINE_SPRITE_HTML = `<!doctype html><title>inline</title>
<body style="margin:0">
<div id="wrap"><svg id="icon" width="20" height="20"><use href="#sym"/></svg></div>
<svg style="display:none" aria-hidden="true"><symbol id="sym" viewBox="0 0 10 10"><rect width="10" height="10" fill="#16a34a"/></symbol></svg>
</body>`;

function pageCounts() {
  return {
    elements: document.querySelectorAll("*").length,
    bodyChildren: document.body.children.length,
    lastTag: document.body.lastElementChild?.tagName ?? null,
    lastId: document.body.lastElementChild?.id ?? null,
  };
}

async function pixel(png: Awaited<ReturnType<typeof decodePng>>, x: number, y: number) {
  const i = (y * png.width + x) * 4;
  return [png.data[i]!, png.data[i + 1]!, png.data[i + 2]!];
}

function near(got: number[], want: number[]): boolean {
  return (
    Math.abs(got[0]! - want[0]!) + Math.abs(got[1]! - want[1]!) + Math.abs(got[2]! - want[2]!) < 60
  );
}

test("an external svg sprite stays out of the page document and paints", async ({ page }) => {
  await page.setViewport({ width: 800, height: 400 });
  await page.goto("http://127.0.0.1:8787/__fixtures/sprite-icons.html", {
    waitUntil: "load",
    timeout: 30000,
  });
  await expect
    .poll(
      () =>
        page.evaluate(() =>
          document.getElementById("ext1")?.querySelector("use")?.getAttribute("href"),
        ),
      {
        timeout: 5000,
      },
    )
    .toBe("#dot");

  const counts = await page.evaluate(pageCounts);
  // Chrome on the same fixture: 14 elements, body.lastElementChild is the inline <svg> with no id.
  expect(counts).toEqual({ elements: 14, bodyChildren: 2, lastTag: "svg", lastId: "" });
  expect(await page.evaluate(() => document.querySelectorAll("[data-ks-sprite]").length)).toBe(0);

  const png = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));
  expect(
    near(await pixel(png, 70, 70), [22, 163, 74]),
    `ext href icon rgb(${await pixel(png, 70, 70)})`,
  ).toBe(true);
  expect(
    near(await pixel(png, 190, 70), [37, 99, 235]),
    `ext xlink:href icon rgb(${await pixel(png, 190, 70)})`,
  ).toBe(true);
});

test("an inline svg sprite control keeps the Chrome node count and paints", async ({ page }) => {
  await page.setViewport({ width: 200, height: 200 });
  await setContent(page, INLINE_SPRITE_HTML);

  const counts = await page.evaluate(pageCounts);
  // Chrome on the same markup: 10 elements, body.lastElementChild is the hidden inline <svg>.
  expect(counts).toEqual({ elements: 10, bodyChildren: 2, lastTag: "svg", lastId: "" });

  const png = await decodePng(new Uint8Array(await page.screenshot({ type: "png" })));
  expect(
    near(await pixel(png, 10, 10), [22, 163, 74]),
    `inline icon rgb(${await pixel(png, 10, 10)})`,
  ).toBe(true);
});
