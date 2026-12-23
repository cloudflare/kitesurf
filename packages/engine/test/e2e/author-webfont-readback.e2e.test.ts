// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { CDPSession, Page } from "@cloudflare/puppeteer";
import type { Protocol } from "devtools-protocol";

import { expect, test } from "./harness";
import { bbox, decodePng } from "./png";
import { waitForTitle } from "./waits";

const FIXTURE = "https://ks.invalid/__fixtures/webfont.html";
const OTHER_ORIGIN_FIXTURE = "http://127.0.0.1:8787/__fixtures/inline-box-model.html";
const OTHER_TARGET_FIXTURE = "https://ks.invalid/__fixtures/inline-box-model.html";
const STORED_FONT_PREFIX = "http://kitesurf-fonts/__stored/";
const FONT_REQUEST_URL = "https://ks.invalid/__fixtures/ks-test-mono.woff2";
const ENGINE_KEY_MARKER = 1n << 63n;

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null;

async function waitTitle(page: Page, want: string): Promise<void> {
  const title = await waitForTitle(page, want, { timeout: 20_000 });
  if (title !== want) throw new Error(`title never became ${want}`);
}

async function engineFontKey(session: CDPSession): Promise<string> {
  const reply: unknown = await session.send("Kitesurf.recordScene", { inlineResources: true });
  if (!isRecord(reply) || typeof reply.resourceBatchB64 !== "string") {
    throw new Error("Kitesurf.recordScene: missing resourceBatchB64");
  }
  const binary = atob(reply.resourceBatchB64);
  const batch = Uint8Array.from(binary, (char) => char.charCodeAt(0));
  const view = new DataView(batch.buffer, batch.byteOffset, batch.byteLength);
  if (batch.byteLength < 4) throw new Error("resource batch: truncated header");
  const count = view.getUint32(0, true);
  let offset = 4;
  for (let index = 0; index < count; index++) {
    if (offset + 13 > batch.byteLength) throw new Error("resource batch: truncated entry");
    const kind = batch[offset] ?? -1;
    const length = view.getUint32(offset + 9, true);
    const payload = offset + 13;
    const end = payload + length;
    if (end > batch.byteLength) throw new Error("resource batch: truncated payload");
    if (kind === 3 && length > 5 && batch[payload] === 1) {
      const name = new TextDecoder().decode(batch.subarray(payload + 5, end));
      if (/^[0-9]+$/.test(name) && BigInt(name) >= ENGINE_KEY_MARKER) return name;
    }
    offset = end;
  }
  throw new Error("resource batch: no engine font key");
}

async function storedRead(page: Page, key: string): Promise<{ status: number; length: number }> {
  const url = JSON.stringify(STORED_FONT_PREFIX + key);
  const raw: unknown = await page.evaluate(`(async () => {
    try {
      const response = await fetch(${url});
      const bytes = await response.arrayBuffer();
      return { status: response.status, length: bytes.byteLength };
    } catch {
      return { status: 0, length: 0 };
    }
  })()`);
  if (!isRecord(raw) || typeof raw.status !== "number" || typeof raw.length !== "number") {
    throw new Error("stored read: expected status and length");
  }
  return { status: raw.status, length: raw.length };
}

async function rectOf(page: Page, id: string): Promise<{ top: number; bottom: number }> {
  const raw: unknown = await page.evaluate(
    `(() => { const r = document.getElementById(${JSON.stringify(id)}).getBoundingClientRect();
       return { top: r.top, bottom: r.bottom }; })()`,
  );
  if (!isRecord(raw) || typeof raw.top !== "number" || typeof raw.bottom !== "number") {
    throw new Error(`#${id} rect: bad reply`);
  }
  return { top: Math.floor(raw.top), bottom: Math.ceil(raw.bottom) };
}

async function redInkIn(
  page: Page,
  y0: number,
  y1: number,
): Promise<{ w: number; h: number } | null> {
  await new Promise((resolve) => setTimeout(resolve, 400));
  const shot = new Uint8Array(await page.screenshot({ type: "png" }));
  const png = await decodePng(shot);
  const box = bbox(png, y0, y1, (r, g, b) => r > 150 && g < 100 && b < 100);
  return box ? { w: box.w, h: box.h } : null;
}

// A closed connection cannot issue a page fetch; the unit test covers that refusal.
test("the font readback route serves only the page that stored the font", async ({
  browser,
  page,
  cdpSession,
}) => {
  await page.goto(FIXTURE, { waitUntil: "domcontentloaded", timeout: 30_000 });
  await waitTitle(page, "FONTSETTLED");
  const key = await engineFontKey(cdpSession);

  const own = await storedRead(page, key);
  expect(own.status, "the storing page reads its font back").toBe(200);
  expect(own.length).toBeGreaterThan(1000);

  const otherOrigin = await browser.newPage();
  const otherTarget = await browser.newPage();
  try {
    await otherOrigin.goto(OTHER_ORIGIN_FIXTURE, { waitUntil: "load", timeout: 30_000 });
    expect(
      (await storedRead(otherOrigin, key)).status,
      "another origin on the same connection",
    ).toBe(404);

    await otherTarget.goto(OTHER_TARGET_FIXTURE, { waitUntil: "load", timeout: 30_000 });
    expect((await storedRead(otherTarget, key)).status, "another target on the connection").toBe(
      404,
    );
  } finally {
    await otherOrigin.close();
    await otherTarget.close();
  }
}, 120_000);

test("a cross-origin navigation in the same target cannot read the old page's fonts", async ({
  page,
  cdpSession,
}) => {
  await page.goto(FIXTURE, { waitUntil: "domcontentloaded", timeout: 30_000 });
  await waitTitle(page, "FONTSETTLED");
  const key = await engineFontKey(cdpSession);
  expect((await storedRead(page, key)).status, "the old page reads its font").toBe(200);

  await page.goto(OTHER_ORIGIN_FIXTURE, { waitUntil: "load", timeout: 30_000 });
  expect((await storedRead(page, key)).status, "the new origin cannot read the old font").toBe(404);
}, 120_000);

test("a dropped stored font is fetched again for late canvas text", async ({
  page,
  cdpSession,
}) => {
  const fontRequests: string[] = [];
  const evictRequests = new Set<string>();
  cdpSession.on("Network.requestWillBeSent", (event: Protocol.Network.RequestWillBeSentEvent) => {
    const url = event.request.url;
    if (url === FONT_REQUEST_URL) fontRequests.push(url);
    if (url.includes("?evict=")) evictRequests.add(url);
  });
  await cdpSession.send("Network.enable", {});

  await page.setViewport({ width: 600, height: 400 });
  await page.goto(FIXTURE, { waitUntil: "domcontentloaded", timeout: 30_000 });
  await waitTitle(page, "FONTSETTLED");
  const key = await engineFontKey(cdpSession);
  expect((await storedRead(page, key)).status, "the font is stored before eviction").toBe(200);

  await page.evaluate(`(() => {
    const faces = [];
    const spans = [];
    for (let index = 0; index < 270; index++) {
      faces.push('@font-face { font-family: "Evict' + index + '"; src: url("/__fixtures/ks-test-mono.woff2?evict=' + index + '"); }');
      spans.push('<span style="font-family: Evict' + index + ', sans-serif">Evict ' + index + '</span>');
    }
    const style = document.createElement("style");
    style.textContent = faces.join("\\n");
    document.head.appendChild(style);
    const host = document.createElement("div");
    // The canvas comes after these lines, and the screenshot only shows the viewport.
    host.style.cssText = "height: 1px; overflow: hidden";
    host.innerHTML = spans.join("");
    document.body.appendChild(host);
    document.body.getBoundingClientRect();
  })()`);

  await expect
    .poll(
      async () => {
        const status: unknown = await page.evaluate("document.fonts.status");
        return status === "loaded" ? evictRequests.size : -1;
      },
      { timeout: 60_000 },
    )
    .toBeGreaterThanOrEqual(270);
  expect((await storedRead(page, key)).status, "the stored font was evicted").toBe(404);

  const requestsBeforeDraw = fontRequests.length;
  await page.evaluate(() => {
    (window as typeof window & { __drawBrandCanvas(): void }).__drawBrandCanvas();
  });
  await waitTitle(page, "BRANDDRAWN");
  await expect
    .poll(() => fontRequests.length, { timeout: 20_000 })
    .toBeGreaterThan(requestsBeforeDraw);
  const brand = await rectOf(page, "brand");
  const ink = await redInkIn(page, brand.top, brand.bottom);
  expect(ink, "late canvas text has no author-font ink").not.toBeNull();
  if (!ink) throw new Error("unreachable");
  expect(ink.w).toBeGreaterThan(80);
}, 120_000);
