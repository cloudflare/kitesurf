// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// window.visualViewport is a real VisualViewport EventTarget.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("window.visualViewport is a VisualViewport instance", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const viewport = window.visualViewport as VisualViewport;
    let illegalConstructor = "";
    try {
      new VisualViewport();
    } catch (error) {
      illegalConstructor = (error as { name?: string }).name || "";
    }
    return {
      same: window.visualViewport === globalThis.visualViewport,
      isVisualViewport: viewport instanceof VisualViewport,
      isEventTarget: viewport instanceof EventTarget,
      width: viewport.width === window.innerWidth,
      height: viewport.height === window.innerHeight,
      offset: [viewport.offsetLeft, viewport.offsetTop, viewport.scale],
      page: [viewport.pageLeft, viewport.pageTop],
      handlers: ["onresize", "onscroll", "onscrollend"].map(
        (name) => typeof Reflect.get(viewport, name) !== "undefined",
      ),
      illegalConstructor,
    };
  });
  expect(result.same).toBe(true);
  expect(result.isVisualViewport).toBe(true);
  expect(result.isEventTarget).toBe(true);
  expect(result.width).toBe(true);
  expect(result.height).toBe(true);
  expect(result.offset).toEqual([0, 0, 1]);
  expect(result.page).toEqual([0, 0]);
  expect(result.handlers).toEqual([true, true, true]);
  expect(result.illegalConstructor).toBe("TypeError");
}, 60_000);

test("visualViewport dispatches resize after a viewport change", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const initial = await page.evaluate(() => {
    const viewport = window.visualViewport as VisualViewport;
    const scope = globalThis as typeof globalThis & {
      __vv: VisualViewport;
      __vvEvents: Array<Record<string, unknown>>;
    };
    scope.__vv = viewport;
    scope.__vvEvents = [];
    viewport.addEventListener("resize", () => {
      scope.__vvEvents.push({ type: "resize", width: viewport.width, height: viewport.height });
    });
    viewport.onresize = () => {
      scope.__vvEvents.push({ type: "onresize", width: viewport.width, height: viewport.height });
    };
    return { width: viewport.width, height: viewport.height };
  });
  expect(initial).toEqual({ width: 800, height: 600 });

  await page.setViewport({ width: 400, height: 300 });
  const after = await page.evaluate(() => {
    const scope = globalThis as typeof globalThis & {
      __vv: VisualViewport;
      __vvEvents: Array<Record<string, unknown>>;
    };
    return {
      width: scope.__vv.width,
      height: scope.__vv.height,
      events: scope.__vvEvents.slice(),
    };
  });
  expect(after.width).toBe(400);
  expect(after.height).toBe(300);
  expect(after.events).toEqual([
    { type: "resize", width: 400, height: 300 },
    { type: "onresize", width: 400, height: 300 },
  ]);
}, 60_000);
