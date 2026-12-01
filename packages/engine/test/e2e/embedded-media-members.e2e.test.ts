// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// HTMLIFrameElement.allow reflects its attribute, HTMLImageElement.x/y are the
// viewport border-box offsets, and an undecoded video reports 0.
// https://html.spec.whatwg.org/#dom-iframe-allow
// https://html.spec.whatwg.org/#dom-img-x
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("iframe.allow reflects and an undecoded video reports no intrinsic size", async ({ page }) => {
  await setContent(
    page,
    `<!doctype html><script>
      const iframe = document.createElement("iframe");
      iframe.allow = "fullscreen";
      const allow = iframe.getAttribute("allow");
      iframe.removeAttribute("allow");
      const video = document.createElement("video");
      globalThis.__embed = { allow, empty: iframe.allow, vw: video.videoWidth, vh: video.videoHeight };
    </script>`,
    { waitUntil: "load" },
  );

  expect(await page.evaluate(() => Reflect.get(globalThis, "__embed"))).toEqual({
    allow: "fullscreen",
    empty: "",
    vw: 0,
    vh: 0,
  });
}, 60_000);

test("image.x and image.y are the border-box offsets from the viewport", async ({ page }) => {
  await page.setViewport({ width: 600, height: 300 });
  await setContent(
    page,
    `<!doctype html><style>body { margin: 0 }</style>
    <img id="pic" style="position: absolute; left: 40px; top: 30px; width: 20px; height: 10px">`,
    { waitUntil: "load" },
  );

  const report = await page.evaluate(() => {
    const pic = document.getElementById("pic") as HTMLImageElement;
    const rect = pic.getBoundingClientRect();
    return { x: pic.x, y: pic.y, left: rect.left, top: rect.top };
  });

  expect(report.x).toBe(report.left);
  expect(report.y).toBe(report.top);
  expect(report.x).toBe(40);
  expect(report.y).toBe(30);
}, 60_000);
