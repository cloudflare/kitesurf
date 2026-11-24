// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSOM-View §7 scrolls an axis only when the element's overflow makes that
// axis scrollable: https://drafts.csswg.org/cssom-view/#dom-element-scrollto
// The scrollTop/scrollLeft setters already gate on the computed overflow, so
// scrollTo and the scroll/scrollBy wrappers around it must gate the same way.

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// The box is smaller than its content on both axes, so a gated offset can only
// stay at 0 because of the overflow check, not because there is nothing to
// scroll.
const shell = (overflow: string) => `<!doctype html>
<style>
  body { margin: 0 }
  #box { width: 300px; height: 200px; ${overflow} }
  #content { width: 600px; height: 500px }
</style>
<div id="box"><div id="content"></div></div>`;

interface ScrollCall {
  method: "scroll" | "scrollTo" | "scrollBy";
  x: number;
  y: number;
  /** Pass a `ScrollToOptions` object to `scrollTo` instead of a coordinate pair. */
  options?: boolean;
}

interface ScrollResult {
  /** The box's offsets after each call, in order. */
  states: Array<{ scrollLeft: number; scrollTop: number }>;
  scrollEvents: number;
  scrollWidth: number;
  scrollHeight: number;
}

async function runScrollCalls(
  page: Page,
  overflow: string,
  calls: ScrollCall[],
): Promise<ScrollResult> {
  await setContent(page, shell(overflow), { waitUntil: "domcontentloaded" });

  return page.evaluate(async (calls) => {
    const box = document.getElementById("box")!;
    let scrollEvents = 0;
    box.addEventListener("scroll", () => {
      scrollEvents++;
    });

    const states: Array<{ scrollLeft: number; scrollTop: number }> = [];
    for (const { method, x, y, options } of calls) {
      if (options) await box.scrollTo({ left: x, top: y });
      else if (method === "scroll") await box.scroll(x, y);
      else if (method === "scrollBy") await box.scrollBy(x, y);
      else await box.scrollTo(x, y);
      states.push({ scrollLeft: box.scrollLeft, scrollTop: box.scrollTop });
    }

    return { states, scrollEvents, scrollWidth: box.scrollWidth, scrollHeight: box.scrollHeight };
  }, calls);
}

test("scroll, scrollTo and scrollBy leave a non-scrollable box at offset 0", async ({ page }) => {
  await page.setViewport({ width: 1000, height: 700 });

  const result = await runScrollCalls(page, "overflow: visible", [
    { method: "scroll", x: 50, y: 60 },
    { method: "scrollTo", x: 50, y: 60 },
    { method: "scrollTo", x: 50, y: 60, options: true },
    { method: "scrollBy", x: 20, y: 30 },
  ]);

  expect([result.scrollWidth, result.scrollHeight]).toEqual([600, 500]);
  expect(result.states).toEqual([
    { scrollLeft: 0, scrollTop: 0 },
    { scrollLeft: 0, scrollTop: 0 },
    { scrollLeft: 0, scrollTop: 0 },
    { scrollLeft: 0, scrollTop: 0 },
  ]);
  expect(result.scrollEvents).toBe(0);
});

test("a single-axis scroll container scrolls only the axis that overflows", async ({ page }) => {
  await page.setViewport({ width: 1000, height: 700 });

  // `overflow-y: visible` next to a scrollable `overflow-x` computes to auto,
  // so that pairing is a two-axis scroller. Only `clip` leaves the other axis
  // non-scrollable (CSS Overflow 3), which is the gated case.
  const gated = await runScrollCalls(page, "overflow-x: hidden; overflow-y: clip", [
    { method: "scrollTo", x: 50, y: 60 },
  ]);
  expect([gated.scrollWidth, gated.scrollHeight]).toEqual([600, 500]);
  expect(gated.states).toEqual([{ scrollLeft: 50, scrollTop: 0 }]);

  const escalated = await runScrollCalls(page, "overflow-x: hidden; overflow-y: visible", [
    { method: "scrollTo", x: 50, y: 60 },
  ]);
  expect(escalated.states).toEqual([{ scrollLeft: 50, scrollTop: 60 }]);
});

test("overflow: hidden still scrolls programmatically", async ({ page }) => {
  await page.setViewport({ width: 1000, height: 700 });

  const result = await runScrollCalls(page, "overflow: hidden", [
    { method: "scroll", x: 50, y: 60 },
    { method: "scrollBy", x: 10, y: 20 },
  ]);

  expect(result.states).toEqual([
    { scrollLeft: 50, scrollTop: 60 },
    { scrollLeft: 60, scrollTop: 80 },
  ]);
});

test("overflow: auto scrolls and fires a scroll event", async ({ page }) => {
  await page.setViewport({ width: 1000, height: 700 });

  const result = await runScrollCalls(page, "overflow: auto", [
    { method: "scrollTo", x: 40, y: 30 },
  ]);

  expect(result.states).toEqual([{ scrollLeft: 40, scrollTop: 30 }]);
  expect(result.scrollEvents).toBeGreaterThan(0);
});

test("documentElement.scrollTo still scrolls the viewport", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, `<!doctype html><style>body { margin: 0; height: 3000px }</style>`, {
    waitUntil: "domcontentloaded",
  });

  const scrollY = await page.evaluate(async () => {
    await document.documentElement.scrollTo(0, 100);
    return window.scrollY;
  });

  expect(scrollY).toBe(100);
});
