// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Page source shares the isolate with page-script and can reach the engine's internals record, so
// the record's debug surface is page-writable. Pin that it exposes no way to record a scene, read
// the renderer's resource cache or locate a staged framebuffer, and that shadowing a member on it
// never reaches an engine call.
import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { decodePng, type DecodedPng } from "./png";
import { setContent } from "./set-content";

// Everything the live handle can do that would read a frame's pixels or the resource cache back.
const READER_NAMES = [
  "renderScene",
  "renderSceneRaw",
  "renderSceneRawStaged",
  "stagedScenePtr",
  "renderSceneClip",
  "renderSceneClipRaw",
  "renderSceneRoundtrip",
  "renderSceneStats",
  "renderSceneInlineResources",
  "renderRbiResources",
  "startPdfSceneStream",
  "prepareForPaint",
  "resolveCounts",
];

async function screenshot(page: Page): Promise<DecodedPng> {
  return decodePng(new Uint8Array((await page.screenshot()) as Uint8Array));
}

function at(png: DecodedPng, x: number, y: number): number[] {
  const i = (y * png.width + x) * 4;
  return [png.data[i] ?? 0, png.data[i + 1] ?? 0, png.data[i + 2] ?? 0];
}

test("the debug surface exposes no scene or resource readers", async ({ page }) => {
  await page.setViewport({ width: 200, height: 200 });
  await setContent(
    page,
    `<body style="margin:0"><script>
      const surface = globalThis[Symbol.for("kitesurf.internals")].domDebug;
      const readers = {};
      for (const name of ${JSON.stringify(READER_NAMES)}) readers[name] = typeof surface[name];
      document.body.dataset.probe = JSON.stringify({
        readers,
        plainObject: Object.getPrototypeOf(surface) === Object.prototype,
        pushesBitmaps: typeof surface.setIframeImage === "function",
      });
    </script>`,
  );
  const probe = JSON.parse(await page.evaluate(() => document.body.dataset.probe ?? "null"));
  expect(probe.plainObject, "the live handle must not be the exposed object").toBe(true);
  expect(probe.pushesBitmaps, "a frame bitmap push stays available").toBe(true);
  for (const name of READER_NAMES) {
    expect(probe.readers[name], `${name} is reachable from page source`).toBe("undefined");
  }
});

test("a page cannot read a frame bitmap back through the internals record", async ({ page }) => {
  await page.goto("http://127.0.0.1:8787/__fixtures/iframe-bitmap.html", {
    waitUntil: "domcontentloaded",
    timeout: 30_000,
  });
  const probe = JSON.parse(
    (await page.evaluate(`(() => {
      const surface = globalThis[Symbol.for("kitesurf.internals")].domDebug;
      const rgba = new Uint8Array(200 * 150 * 4);
      for (let i = 0; i < rgba.length; i += 4) {
        rgba[i] = 255;
        rgba[i + 3] = 255;
      }
      const pushed = surface.setIframeImage(document.getElementById("tgt")._id, 200, 150, rgba);
      const reads = {};
      for (const name of ${JSON.stringify(READER_NAMES)}) {
        try {
          reads[name] = typeof surface[name] === "function"
            ? "returned " + String(surface[name](0, 0, 0, 0, false, false)).slice(0, 16)
            : "absent";
        } catch {
          reads[name] = "threw";
        }
      }
      return JSON.stringify({ pushed, reads });
    })()`)) as string,
  );
  expect(probe.pushed, "the bitmap push must reach the handle").toBeGreaterThanOrEqual(0);
  for (const name of READER_NAMES) {
    expect(probe.reads[name], `${name} answered page source`).toBe("absent");
  }
  // The bitmap really is in the handle: it is what the frame paints.
  const png = await screenshot(page);
  const inside = at(png, 120, 95);
  expect(inside[0], `frame pixel rgb(${inside.join(",")})`).toBeGreaterThan(200);
  expect(inside[1]).toBeLessThan(80);
  const outside = at(png, 300, 95);
  expect(outside[0]).toBeGreaterThan(200);
  expect(outside[1]).toBeGreaterThan(200);
}, 60_000);

test("shadowing the debug surface does not reach the engine's own calls", async ({ page }) => {
  await page.setViewport({ width: 200, height: 200 });
  await setContent(
    page,
    `<body style="margin:0">
    <div style="width:200px;height:200px;background:#ff0000"></div>
    <script>
      const surface = globalThis[Symbol.for("kitesurf.internals")].domDebug;
      globalThis.__hits = [];
      for (const name of ${JSON.stringify(READER_NAMES)}) {
        surface[name] = function () {
          globalThis.__hits.push(name);
          return new Uint8Array(0);
        };
      }
      surface.setIframeImage = function () {
        globalThis.__hits.push("setIframeImage");
        return -1;
      };
    </script>`,
  );
  const png = await screenshot(page);
  const centre = at(png, 100, 100);
  expect(centre[0], `painted rgb(${centre.join(",")})`).toBeGreaterThan(200);
  expect(centre[1]).toBeLessThan(80);
  expect(await page.evaluate("globalThis.__hits")).toEqual([]);
}, 60_000);
