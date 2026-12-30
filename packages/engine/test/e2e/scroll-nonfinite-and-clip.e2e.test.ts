// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML = `<!DOCTYPE html><style>body{margin:0}</style>
<div id="auto" style="overflow:auto;width:100px;height:100px"><div style="width:300px;height:300px"></div></div>
<div id="hidden" style="overflow:hidden;width:100px;height:100px"><div style="width:300px;height:300px"></div></div>
<div id="clip" style="overflow:clip;width:100px;height:100px"><div style="width:300px;height:300px"></div></div>
<div id="contain" style="contain:paint;width:100px;height:100px"><div style="width:300px;height:300px"></div></div>
<div style="height:2000px;width:2000px"></div>`;

test("non-finite scroll writes normalize to zero", async ({ page }) => {
  await setContent(page, HTML, { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(async () => {
    const auto = document.getElementById("auto")!;
    auto.scrollTop = 50;
    auto.scrollTop = Infinity;
    const topAfterInfinity = auto.scrollTop;
    auto.scrollTop = 50;
    auto.scrollTop = NaN;
    const topAfterNaN = auto.scrollTop;
    auto.scrollTop = 50;
    await auto.scrollTo(0, Infinity);
    const scrollToInfinity = auto.scrollTop;
    auto.scrollTop = 50;
    await auto.scrollBy(0, Infinity);
    const scrollByInfinity = auto.scrollTop;
    document.documentElement.scrollTop = 50;
    document.documentElement.scrollTop = Infinity;
    return {
      topAfterInfinity,
      topAfterNaN,
      scrollToInfinity,
      scrollByInfinity,
      pageY: window.scrollY,
    };
  });
  expect(result).toEqual({
    topAfterInfinity: 0,
    topAfterNaN: 0,
    scrollToInfinity: 0,
    scrollByInfinity: 50,
    pageY: 0,
  });
});

test("overflow clip and contain paint reject scroll writes", async ({ page }) => {
  await setContent(page, HTML, { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(async () => {
    const read = async (id: string) => {
      const el = document.getElementById(id)!;
      el.scrollTop = 50;
      const afterTop = el.scrollTop;
      await el.scrollTo(0, 50);
      const afterTo = el.scrollTop;
      await el.scrollBy(0, 50);
      return [afterTop, afterTo, el.scrollTop];
    };
    return {
      clip: await read("clip"),
      contain: await read("contain"),
      hidden: await read("hidden"),
      auto: await read("auto"),
    };
  });
  expect(result).toEqual({
    clip: [0, 0, 0],
    contain: [0, 0, 0],
    hidden: [50, 50, 100],
    auto: [50, 50, 100],
  });
});
