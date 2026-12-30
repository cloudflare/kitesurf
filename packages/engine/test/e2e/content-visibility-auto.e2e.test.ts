// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const SPACER = `<div style="height:10000px"></div>`;

test("measuring inside a skipped auto box matches the browser", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(
    page,
    `<!DOCTYPE html><style>body{margin:0}</style>${SPACER}
     <div id=a style="content-visibility:auto"><div id=b style="height:50px">needle</div></div>`,
  );
  const out = await page.evaluate(() => {
    const a = document.getElementById("a")!;
    const b = document.getElementById("b")!;
    const ra = a.getBoundingClientRect();
    const rb = b.getBoundingClientRect();
    return {
      a: [ra.x, ra.y, ra.width, ra.height],
      b: [rb.x, rb.y, rb.width, rb.height],
      offsetA: a.offsetTop,
      offsetB: b.offsetTop,
      innerA: a.innerText,
      innerB: b.innerText,
    };
  });
  expect(out).toEqual({
    a: [0, 10000, 800, 0],
    b: [0, 10000, 800, 50],
    offsetA: 10000,
    offsetB: 0,
    innerA: "",
    innerB: "",
  });
});

test("focus and scrollIntoView lay out skipped content", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(
    page,
    `<!DOCTYPE html><style>body{margin:0}</style>${SPACER}
     <div id=a1 style="content-visibility:auto"><input id=inp style="height:30px"></div>
     <div id=a2 style="content-visibility:auto"><div id=c style="height:40px">scroll</div></div>`,
  );
  const out = await page.evaluate(() => {
    const height = (id: string) => document.getElementById(id)!.getBoundingClientRect().height;
    const inp = document.getElementById("inp") as HTMLElement;
    inp.focus({ preventScroll: true });
    const focused = { active: document.activeElement === inp, height: height("a1") };
    document.getElementById("c")!.scrollIntoView();
    return { focused, scrolled: height("a2") };
  });
  expect(out).toEqual({ focused: { active: true, height: 36 }, scrolled: 40 });
});

test("a fragment link and find lay out skipped content", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(
    page,
    `<!DOCTYPE html><style>body{margin:0}</style>${SPACER}
     <div id=a style="content-visibility:auto"><div id=target style="height:45px">findme</div></div>
     <a id=link href="#target" style="display:block;height:10px">go</a>`,
  );
  await page.evaluate(() => (document.getElementById("link") as HTMLElement).click());
  await page.waitForFunction(() => location.hash === "#target", { timeout: 5_000 });
  const linked = await page.evaluate(
    () => document.getElementById("a")!.getBoundingClientRect().height,
  );
  expect(linked).toBe(45);
  await page.evaluate(() => window.scrollTo(0, 0));
  const found = await page.evaluate(() => {
    const find = (window as unknown as { find(text: string): boolean }).find.bind(window);
    const result = find("findme");
    const height = document.getElementById("a")!.getBoundingClientRect().height;
    return { result, height, selected: getSelection()?.toString() ?? "" };
  });
  expect(found).toEqual({ result: true, height: 45, selected: "findme" });
});
