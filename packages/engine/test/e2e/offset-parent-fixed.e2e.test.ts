// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const html = `<!doctype html>
<meta charset="utf-8">
<style>
  body { margin: 0 }
  .cb { margin: 40px 0 0 50px; width: 200px; height: 120px; border: 5px solid #999 }
  .fixed { position: fixed; left: 12px; top: 8px; width: 20px; height: 20px }
</style>
<div id="a" class="fixed"></div>
<div id="wrap-b" style="margin: 10px; position: relative; width: 100px; height: 40px">
  <div id="b" class="fixed"></div>
</div>
<div id="wrap-c" class="cb" style="transform: translateX(10px)">
  <div id="c" class="fixed"></div>
</div>
<div id="wrap-d" class="cb" style="perspective: 10px">
  <div id="d" class="fixed"></div>
</div>
<div id="wrap-e" class="cb" style="filter: opacity(25%)">
  <div id="e" class="fixed"></div>
</div>
<div id="wrap-f" class="cb" style="contain: paint">
  <div id="f" class="fixed"></div>
</div>`;

test("a fixed box's offsetParent is its fixed containing block", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, html, { waitUntil: "domcontentloaded" });

  expect(
    await page.evaluate(() => {
      const $ = (id: string) => document.getElementById(id)!;
      const parentId = (el: HTMLElement) =>
        el.offsetParent ? (el.offsetParent as HTMLElement).id || el.offsetParent.tagName : null;
      return {
        a: parentId($("a")),
        b: parentId($("b")),
        c: parentId($("c")),
        d: parentId($("d")),
        e: parentId($("e")),
        f: parentId($("f")),
        cOffsets: [$("c").offsetLeft, $("c").offsetTop],
      };
    }),
  ).toEqual({
    a: null,
    b: null,
    c: "wrap-c",
    d: "wrap-d",
    e: "wrap-e",
    f: "wrap-f",
    cOffsets: [12, 8],
  });
}, 120_000);
