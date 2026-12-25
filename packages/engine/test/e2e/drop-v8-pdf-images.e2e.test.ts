// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1: real <img> paint resources and Page.printToPDF.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

// 8x8 opaque green PNG.
const GREEN_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAgAAAAICAYAAADED76LAAAAD0lEQVR4nGNg+E8AjgwFAIMXf4H6lHc8AAAAAElFTkSuQmCC";

const PAGE = `<!doctype html>
<html><head><title>drop-v8-pdf-images</title>
<style>html,body{margin:0;padding:0;background:#fff}#pic{display:block;width:40px;height:40px}</style>
</head><body><img id="pic" src="data:image/png;base64,${GREEN_PNG_BASE64}"><p id="text">drop-v8 pdf</p></body></html>`;

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", { expression, returnByValue: true });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

test("KITESURF_DROP_V8 paints real <img> pixels from getPaintResources", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);
    expect(await evaluate(cdp, "document.getElementById('pic').naturalWidth")).toBe(8);
    expect(await evaluate(cdp, "document.getElementById('pic').naturalHeight")).toBe(8);

    const shot = await cdp.send("Page.captureScreenshot", { format: "png" });
    expect(typeof shot.data).toBe("string");
    const png = await decodePng(Uint8Array.from(atob(shot.data), (c) => c.charCodeAt(0)));
    expect(png.width).toBeGreaterThan(40);
    expect(png.height).toBeGreaterThan(40);
    const imgOff = (20 * png.width + 20) * 4;
    expect(png.data[imgOff + 1]).toBeGreaterThan(180);
    expect(png.data[imgOff]).toBeLessThan(80);
    expect(png.data[imgOff + 2]).toBeLessThan(80);
    const bgOff = (120 * png.width + 120) * 4;
    expect(png.data[bgOff]).toBeGreaterThan(240);
    expect(png.data[bgOff + 1]).toBeGreaterThan(240);
    expect(png.data[bgOff + 2]).toBeGreaterThan(240);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 Page.printToPDF returns a PDF document", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);
    const reply = await cdp.send("Page.printToPDF", {});
    expect(typeof reply.data).toBe("string");
    expect(reply.data.startsWith("JVBERi0x")).toBe(true);
    const bytes = Uint8Array.from(atob(reply.data), (c) => c.charCodeAt(0));
    expect(bytes.length).toBeGreaterThan(500);
    expect(new TextDecoder().decode(bytes.subarray(0, 8))).toContain("%PDF-1.");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
