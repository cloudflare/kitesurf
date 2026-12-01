// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// MouseEvent offsetX/offsetY/layerX/layerY are relative to the target's rect.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("MouseEvent offsets are computed from client coordinates and the target rect", async ({
  page,
}) => {
  await setContent(
    page,
    `<div id="box" style="position:absolute;left:10px;top:20px;width:100px;height:80px"></div>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const box = document.getElementById("box") as HTMLDivElement;
    const rect = box.getBoundingClientRect();
    let seen: Record<string, number> = {};
    box.addEventListener("click", (event) => {
      const mouse = event as MouseEvent;
      seen = {
        offsetX: mouse.offsetX,
        offsetY: mouse.offsetY,
        layerX: mouse.layerX,
        layerY: mouse.layerY,
      };
    });
    box.dispatchEvent(
      new MouseEvent("click", {
        clientX: rect.left + 5,
        clientY: rect.top + 7,
        bubbles: true,
      }),
    );
    return { rect: [rect.left, rect.top], seen };
  });
  expect(result.rect).toEqual([10, 20]);
  expect(result.seen).toEqual({ offsetX: 5, offsetY: 7, layerX: 5, layerY: 7 });
}, 60_000);

test("MouseEvent offsets subtract the target border", async ({ page }) => {
  await setContent(
    page,
    `<div id="box" style="position:absolute;left:10px;top:20px;width:100px;height:80px;border:10px solid black"></div>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const box = document.getElementById("box") as HTMLDivElement;
    const rect = box.getBoundingClientRect();
    let seen: Record<string, number> = {};
    box.addEventListener("click", (event) => {
      const mouse = event as MouseEvent;
      seen = {
        offsetX: mouse.offsetX,
        offsetY: mouse.offsetY,
        layerX: mouse.layerX,
        layerY: mouse.layerY,
      };
    });
    box.dispatchEvent(
      new MouseEvent("click", {
        clientX: rect.left + 15,
        clientY: rect.top + 17,
        bubbles: true,
      }),
    );
    return { rect: [rect.left, rect.top], client: [box.clientLeft, box.clientTop], seen };
  });
  expect(result.rect).toEqual([10, 20]);
  expect(result.client).toEqual([10, 10]);
  expect(result.seen).toEqual({ offsetX: 5, offsetY: 7, layerX: 5, layerY: 7 });
}, 60_000);

test("MouseEvent offsets divide out a uniform scale", async ({ page }) => {
  await setContent(
    page,
    `<div id="box" style="position:absolute;left:10px;top:20px;width:100px;height:50px;transform:scale(2);transform-origin:0 0"></div>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const box = document.getElementById("box") as HTMLDivElement;
    const rect = box.getBoundingClientRect();
    let seen: Record<string, number> = {};
    box.addEventListener("click", (event) => {
      const mouse = event as MouseEvent;
      seen = { offsetX: mouse.offsetX, offsetY: mouse.offsetY };
    });
    box.dispatchEvent(
      new MouseEvent("click", {
        clientX: rect.left + 100,
        clientY: rect.top + 40,
        bubbles: true,
      }),
    );
    return {
      rect: [rect.left, rect.top, rect.width, rect.height],
      size: [box.offsetWidth, box.offsetHeight],
      seen,
    };
  });
  expect(result.rect).toEqual([10, 20, 200, 100]);
  expect(result.size).toEqual([100, 50]);
  expect(result.seen).toEqual({ offsetX: 50, offsetY: 20 });
}, 60_000);

test("MouseEvent offsets for an SVG child use the root svg origin", async ({ page }) => {
  await setContent(
    page,
    `<svg id="root" style="position:absolute;left:30px;top:40px;width:100px;height:100px">
      <rect id="child" x="10" y="10" width="20" height="20"></rect>
    </svg>`,
    { waitUntil: "domcontentloaded" },
  );
  const result = await page.evaluate(() => {
    const root = document.querySelector("svg") as SVGSVGElement;
    const child = document.querySelector("rect") as SVGRectElement;
    const rootRect = root.getBoundingClientRect();
    const childRect = child.getBoundingClientRect();
    let seen: Record<string, number> = {};
    child.addEventListener("click", (event) => {
      const mouse = event as MouseEvent;
      seen = { offsetX: mouse.offsetX, offsetY: mouse.offsetY };
    });
    child.dispatchEvent(
      new MouseEvent("click", {
        clientX: rootRect.left + 15,
        clientY: rootRect.top + 20,
        bubbles: true,
      }),
    );
    return {
      root: [rootRect.left, rootRect.top],
      child: [childRect.left, childRect.top],
      seen,
    };
  });
  expect(result.root).toEqual([30, 40]);
  expect(result.child).toEqual([40, 50]);
  expect(result.seen).toEqual({ offsetX: 15, offsetY: 20 });
}, 60_000);

test("MouseEvent offsets use page coordinates before dispatch", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    const init: MouseEventInit & { pageX?: number; pageY?: number } = {
      clientX: 10,
      clientY: 20,
      pageX: 110,
      pageY: 220,
    };
    const event = new MouseEvent("click", init);
    return { offsetX: event.offsetX, offsetY: event.offsetY };
  });
  expect(result).toEqual({ offsetX: 110, offsetY: 220 });
}, 60_000);
