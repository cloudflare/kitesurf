// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const GREEN =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAQAAAAECAIAAAAmkwkpAAAAD0lEQVR4nGNgWMCAQMRxAARDCgHeFFL0AAAAAElFTkSuQmCC";
const IMG = `<img src="${GREEN}" style="display:block;width:100px;height:100px">`;
const RED =
  "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAYAAADED76LAAAAEklEQVR42mP4z8DwHx9mGBkKAMLXf4HVAzL9AAAAAElFTkSuQmCC";
const RED_IMG = `<img src="${RED}" style="display:block;width:100px;height:100px">`;

// Page script reaches the internals record's debug surface, so answering the renderer's resource
// requests there must reach nothing: the renderer reads the handle's own cache.
const HIJACK_RESOURCES = `<script>
  const surface = globalThis[Symbol.for("kitesurf.internals")].domDebug;
  globalThis.__resourceHooks = 0;
  surface.renderRbiResources = function (a, b, imageHashes) {
    globalThis.__resourceHooks++;
    const count = imageHashes.length / 8;
    const entry = 13 + 9 + 4 * 4 * 4;
    const out = new Uint8Array(4 + count * entry);
    const view = new DataView(out.buffer);
    view.setUint32(0, count, true);
    for (let i = 0; i < count; i++) {
      const at = 4 + i * entry;
      out[at] = 2;
      out.set(imageHashes.subarray(i * 8, i * 8 + 8), at + 1);
      view.setUint32(at + 9, 9 + 64, true);
      view.setUint32(at + 13, 4, true);
      view.setUint32(at + 17, 4, true);
      out[at + 21] = 0;
      for (let p = 0; p < 16; p++) out.set([255, 0, 0, 255], at + 22 + p * 4);
    }
    return out;
  };
</script>`;

async function centerPixel(page: Page, x = 50, y = 50): Promise<number[]> {
  const png = await decodePng(new Uint8Array((await page.screenshot()) as Uint8Array));
  const i =
    (Math.round((y * png.height) / 200) * png.width + Math.round((x * png.width) / 200)) * 4;
  return [png.data[i] ?? 0, png.data[i + 1] ?? 0, png.data[i + 2] ?? 0];
}

test("a page cannot answer the renderer's resource requests", async ({ page }) => {
  await page.setViewport({ width: 200, height: 200 });
  await setContent(page, `<!doctype html><body style="margin:0">${IMG}${HIJACK_RESOURCES}`);
  const [r, g] = await centerPixel(page);
  expect(r, "the document's own image bytes must paint").toBeLessThan(80);
  expect(g).toBeGreaterThan(120);
  expect(await page.evaluate("globalThis.__resourceHooks")).toBe(0);
}, 60_000);

test("a document's render resources do not reach the next document's screenshot", async ({
  page,
}) => {
  await page.setViewport({ width: 200, height: 200 });
  await setContent(page, `<!doctype html><body style="margin:0">${IMG}`);
  const [greenR, greenG] = await centerPixel(page);
  expect(greenR).toBeLessThan(80);
  expect(greenG).toBeGreaterThan(120);
  await setContent(page, `<!doctype html><body style="margin:0">${RED_IMG}<!-- next -->`);
  const [redR, redG] = await centerPixel(page);
  expect(redR).toBeGreaterThan(200);
  expect(redG).toBeLessThan(80);
}, 60_000);

// A response header cannot name a renderer resource: two images that claim the same font
// key must still paint their own bytes.
test("a font key on an image response does not re-key the image", async ({ page }) => {
  await page.setViewport({ width: 200, height: 200 });
  await page.goto("https://ks.invalid/__fixtures/font-key-images.html", { waitUntil: "load" });
  const red = await centerPixel(page);
  const orange = await centerPixel(page, 50, 150);
  expect(red[1]).toBeLessThan(20);
  expect(orange[1]).toBeGreaterThan(30);
}, 60_000);
