// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1: clipped/transparent screenshots and live CDP DOM mutation events.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { decodePng } from "./png";
import { setContent } from "./set-content";

const PAGE = `<!doctype html>
<html><head><title>drop-v8-paint</title>
<style>html,body{margin:0;padding:0;background:#fff}#box{position:absolute;left:0;top:0;width:120px;height:40px;background:#c00}</style>
</head><body><div id="box"></div></body></html>`;

const TRANSPARENT_PAGE = `<!doctype html>
<html><head><title>drop-v8-transparent</title>
<style>html,body{margin:0;padding:0}#box{position:absolute;left:0;top:0;width:40px;height:40px;background:#c00}</style>
</head><body><div id="box"></div></body></html>`;

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", {
    expression,
    returnByValue: true,
  });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

async function capturePng(cdp: CDPSession, params: Record<string, unknown> = {}) {
  const shot = await cdp.send("Page.captureScreenshot", { format: "png", ...params });
  expect(typeof shot.data).toBe("string");
  const bytes = Uint8Array.from(atob(shot.data), (c) => c.charCodeAt(0));
  return decodePng(bytes);
}

test("KITESURF_DROP_V8 captureScreenshot honors clip", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);
    const png = await capturePng(cdp, {
      clip: { x: 10, y: 10, width: 60, height: 30, scale: 1 },
    });
    expect(png.width).toBe(60);
    expect(png.height).toBe(30);
    const off = (5 * png.width + 5) * 4;
    expect(png.data[off]).toBeGreaterThan(180);
    expect(png.data[off + 1]).toBeLessThan(40);
    expect(png.data[off + 2]).toBeLessThan(40);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 captureScreenshot honors omitBackground", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, TRANSPARENT_PAGE);
    const png = await capturePng(cdp, { omitBackground: true });
    const boxOff = (10 * png.width + 10) * 4;
    expect(png.data[boxOff]).toBeGreaterThan(180);
    expect(png.data[boxOff + 1]).toBeLessThan(40);
    expect(png.data[boxOff + 2]).toBeLessThan(40);
    expect(png.data[boxOff + 3]).toBe(255);
    const emptyOff = (100 * png.width + 100) * 4;
    expect(png.data[emptyOff + 3]).toBe(0);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 streams live CDP DOM mutation events", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await setContent(page, PAGE);
    const events: Array<{ method: string; params: { name?: string; value?: string } }> = [];
    const methods = [
      "DOM.attributeModified",
      "DOM.childNodeInserted",
      "DOM.childNodeRemoved",
    ];
    for (const method of methods) {
      cdp.on(method, (params) => {
        events.push({ method, params: params as { name?: string; value?: string } });
      });
    }
    await cdp.send("DOM.enable", {});
    const doc = await cdp.send("DOM.getDocument", { depth: -1 });
    expect(doc.root.nodeId).toBeGreaterThan(0);

    await evaluate(cdp, "document.getElementById('box').setAttribute('data-x', '1'); null");
    await evaluate(cdp, "document.body.appendChild(document.createElement('div')); null");
    await evaluate(
      cdp,
      "var b = document.getElementById('box'); b.parentNode.removeChild(b); null",
    );

    await expect
      .poll(() => events.find((e) => e.method === "DOM.attributeModified"), { timeout: 5_000 })
      .toBeTruthy();
    const attr = events.find((e) => e.method === "DOM.attributeModified")!;
    expect(attr.params.name).toBe("data-x");
    expect(attr.params.value).toBe("1");
    await expect
      .poll(() => events.find((e) => e.method === "DOM.childNodeInserted"), { timeout: 5_000 })
      .toBeTruthy();
    await expect
      .poll(() => events.find((e) => e.method === "DOM.childNodeRemoved"), { timeout: 5_000 })
      .toBeTruthy();
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 renders visible UA system-font text glyphs into PNG screenshots", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.setViewport({ width: 320, height: 120 });
    await setContent(
      page,
      `<!doctype html><html><body style="margin:0;background:#fff;color:#000;font:bold 48px sans-serif">HELLO</body></html>`,
    );
    const png = await capturePng(cdp);
    expect(png.width).toBe(320);
    expect(png.height).toBe(120);
    let darkPixels = 0;
    for (let i = 0; i < png.data.length; i += 4) {
      if (png.data[i]! < 80 && png.data[i + 1]! < 80 && png.data[i + 2]! < 80) darkPixels++;
    }
    expect(darkPixels).toBeGreaterThan(200);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 mouseWheel scrolls viewport and repaints scrolled region", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.setViewport({ width: 120, height: 100 });
    await setContent(
      page,
      `<!doctype html><html><body style="margin:0"><div style="height:120px;background:#c00"></div><div style="height:200px;background:#00c"></div></body></html>`,
    );
    const before = await capturePng(cdp);
    const mid = (50 * before.width + 60) * 4;
    expect(before.data[mid]).toBeGreaterThan(180);
    expect(before.data[mid + 2]).toBeLessThan(40);

    await cdp.send("Input.dispatchMouseEvent", {
      type: "mouseWheel",
      x: 60,
      y: 50,
      deltaX: 0,
      deltaY: 140,
    });
    const after = await capturePng(cdp);
    expect(after.data[mid]).toBeLessThan(40);
    expect(after.data[mid + 2]).toBeGreaterThan(180);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 paints real Canvas 2D vector shapes into PNG screenshots", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.setViewport({ width: 160, height: 120 });
    await setContent(
      page,
      `<!doctype html><html><body style="margin:0;background:#fff"><canvas id="c" width="160" height="120"></canvas><script>
        var ctx = document.getElementById('c').getContext('2d');
        ctx.fillStyle = '#00aa00';
        ctx.fillRect(10, 10, 60, 60);
        ctx.fillStyle = '#0000cc';
        ctx.beginPath();
        ctx.arc(115, 50, 25, 0, Math.PI * 2);
        ctx.fill();
      </script></body></html>`,
    );
    const png = await capturePng(cdp);
    const green = (40 * png.width + 40) * 4;
    expect(png.data[green]).toBeLessThan(40);
    expect(png.data[green + 1]).toBeGreaterThan(140);
    expect(png.data[green + 2]).toBeLessThan(40);
    const blue = (50 * png.width + 115) * 4;
    expect(png.data[blue]).toBeLessThan(40);
    expect(png.data[blue + 1]).toBeLessThan(40);
    expect(png.data[blue + 2]).toBeGreaterThan(160);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 reshapes evicted offscreen table and paragraph text on scroll", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.setViewport({ width: 320, height: 120 });
    await setContent(
      page,
      `<!doctype html><html><body style="margin:0;background:#fff;color:#000;font-size:20px">
        <div style="height:2000px">Top spacer</div>
        <table><tr><td>Far scrolled table text</td></tr></table>
        <p>Far scrolled paragraph text</p>
      </body></html>`,
    );
    await cdp.send("Input.dispatchMouseEvent", {
      type: "mouseWheel",
      x: 100,
      y: 60,
      deltaX: 0,
      deltaY: 2000,
    });
    const png = await capturePng(cdp);
    let darkPixels = 0;
    for (let i = 0; i < png.data.length; i += 4) {
      if (png.data[i]! < 80 && png.data[i + 1]! < 80 && png.data[i + 2]! < 80) darkPixels++;
    }
    expect(darkPixels).toBeGreaterThan(150);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
