// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";
import type { Page } from "@cloudflare/puppeteer";

// An SVG whose clipPath elements form a sibling chain: each links to the next through
// its own clip-path attribute. usvg's CycleSearch only stops cycles, not acyclic chains,
// and clippath::convert recurses once per link (usvg-0.51.0/src/parser/clippath.rs:49-61).
function clipChain(links: number, withShapes: boolean): string {
  const parts: string[] = [`<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>`];
  for (let i = 0; i < links; i++) {
    const next = i + 1 < links ? ` clip-path="url(#c${i + 1})"` : "";
    const shape = withShapes ? `<rect width="10" height="10"/>` : "";
    parts.push(`<clipPath id="c${i}"${next}>${shape}</clipPath>`);
  }
  parts.push(`</defs><rect width="10" height="10" clip-path="url(#c0)"/></svg>`);
  return parts.join("");
}

// Same shape through linked <mask> elements (usvg-0.51.0/src/parser/mask.rs:87-96).
function maskChain(links: number, withShapes: boolean): string {
  const parts: string[] = [`<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>`];
  for (let i = 0; i < links; i++) {
    const next = i + 1 < links ? ` mask="url(#m${i + 1})"` : "";
    const shape = withShapes ? `<rect width="10" height="10"/>` : "";
    parts.push(`<mask id="m${i}"${next}>${shape}</mask>`);
  }
  parts.push(`</defs><rect width="10" height="10" mask="url(#m0)"/></svg>`);
  return parts.join("");
}

// feImage href -> element -> filter -> feImage chain
// (usvg-0.51.0/src/parser/filter.rs:659-674 re-enters filter::convert via convert_element).
function feImageChain(links: number): string {
  const parts: string[] = [`<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>`];
  for (let i = 0; i < links; i++) {
    parts.push(`<filter id="f${i}"><feImage href="#g${i}"/></filter>`);
    const filter = i + 1 < links ? ` filter="url(#f${i + 1})"` : "";
    parts.push(`<g id="g${i}"${filter}><rect width="1" height="1"/></g>`);
  }
  parts.push(`</defs><rect width="10" height="10" filter="url(#f0)"/></svg>`);
  return parts.join("");
}

async function insertAndPaint(page: Page, svg: string): Promise<number[]> {
  return page.evaluate((source) => {
    const host = document.getElementById("host")!;
    host.innerHTML = source;
    const el = host.querySelector("svg")!;
    const r = el.getBoundingClientRect();
    return [r.width, r.height];
  }, svg);
}

test("small linked clipPath chain renders and the page survives", async ({ page }) => {
  await setContent(page, `<div id="host"></div><p id="after">ok</p>`);
  const size = await insertAndPaint(page, clipChain(4, true));
  expect(size).toEqual([10, 10]);
  await page.screenshot();
  expect(await page.evaluate(() => document.getElementById("after")!.textContent)).toBe("ok");
}, 60_000);

test("long acyclic clipPath chain does not overflow the converter stack", async ({ page }) => {
  await setContent(page, `<div id="host"></div><p id="after">ok</p>`);
  const size = await insertAndPaint(page, clipChain(12000, false));
  expect(size).toEqual([10, 10]);
  await page.screenshot();
  expect(await page.evaluate(() => 1 + 1)).toBe(2);
  expect(await page.evaluate(() => document.getElementById("after")!.textContent)).toBe("ok");
}, 60_000);

test("small linked mask chain renders and the page survives", async ({ page }) => {
  await setContent(page, `<div id="host"></div><p id="after">ok</p>`);
  const size = await insertAndPaint(page, maskChain(4, true));
  expect(size).toEqual([10, 10]);
  await page.screenshot();
  expect(await page.evaluate(() => document.getElementById("after")!.textContent)).toBe("ok");
}, 60_000);

test("long acyclic mask chain does not overflow the converter stack", async ({ page }) => {
  await setContent(page, `<div id="host"></div><p id="after">ok</p>`);
  const size = await insertAndPaint(page, maskChain(12000, false));
  expect(size).toEqual([10, 10]);
  await page.screenshot();
  expect(await page.evaluate(() => 1 + 1)).toBe(2);
  expect(await page.evaluate(() => document.getElementById("after")!.textContent)).toBe("ok");
}, 60_000);

test("long feImage/filter chain does not overflow the converter stack", async ({ page }) => {
  await setContent(page, `<div id="host"></div><p id="after">ok</p>`);
  const size = await insertAndPaint(page, feImageChain(6000));
  expect(size).toEqual([10, 10]);
  await page.screenshot();
  expect(await page.evaluate(() => 1 + 1)).toBe(2);
  expect(await page.evaluate(() => document.getElementById("after")!.textContent)).toBe("ok");
}, 60_000);

// Groups between the links add converter frames that the reference depth does not count.
function nestedClipChain(links: number, groups: number): string {
  let defs = "";
  for (let i = 0; i < links; i++) {
    const next =
      i + 1 < links
        ? `<g clip-path="url(#n${i + 1})"><rect width="10" height="10"/></g>`
        : `<rect width="10" height="10"/>`;
    defs += `<mask id="n${i}">${"<g opacity='.9'>".repeat(groups)}${next.replace("clip-path", "mask")}${"</g>".repeat(groups)}</mask>`;
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><defs>${defs}</defs><rect width="10" height="10" mask="url(#n0)"/></svg>`;
}
for (const [links, groups] of [
  [2, 450],
  [2, 490],
  [9, 95],
  [30, 17],
  [60, 1],
  [60, 100],
  [60, 450],
] as const) {
  test(`mask chain of ${links} with ${groups} nested groups each`, async ({ page }) => {
    await setContent(page, `<div id="host"></div><p id="after">ok</p>`);
    await insertAndPaint(page, nestedClipChain(links, groups));
    await page.screenshot();
    expect(await page.evaluate(() => document.getElementById("after")!.textContent)).toBe("ok");
  }, 60_000);
}
