// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";

const CHUNKED_DOC = "https://ks.invalid/__fixtures/chunked-doc.html";
const encoder = new TextEncoder();

function chunkedUrl(body: string, cuts: number[], extra = ""): string {
  const encoded = encodeURIComponent(body).replace(/\+/g, "%2B");
  return `${CHUNKED_DOC}?body=${encoded}&cuts=${cuts.join(",")}${extra}`;
}

// Byte offset of `needle` in the UTF-8 body plus `delta`.
function cutAt(body: string, needle: string, delta: number): number {
  const at = body.indexOf(needle);
  if (at < 0) throw new Error(`body has no ${needle}`);
  return encoder.encode(body.slice(0, at)).byteLength + delta;
}

async function domOf(page: Page, url: string): Promise<string> {
  await page.goto(url, { waitUntil: "load" });
  return page.evaluate(() => document.documentElement.outerHTML);
}

test("a document in slow chunks with a character cut in two parses whole", async ({ page }) => {
  await page.goto("https://ks.invalid/__fixtures/chunked-utf8.html", { waitUntil: "load" });
  expect(
    await page.evaluate(() => document.title + "|" + document.getElementById("text")?.textContent),
  ).toBe("Chunked €|café €");
});

test("a multi-byte character cut by a chunk border matches one chunk", async ({ page }) => {
  const body = '<!doctype html><title>cut</title><p id="text">café €</p>';
  const cut = cutAt(body, "€", 1);
  const single = await domOf(page, chunkedUrl(body, []));
  const chunked = await domOf(page, chunkedUrl(body, [cut, cut + 1]));
  expect(chunked).toBe(single);
  expect(chunked).toContain('<p id="text">café €</p>');
}, 60_000);

test("a CRLF cut by a chunk border matches one chunk", async ({ page }) => {
  const body = '<!doctype html><p id="text">a\r\nb</p>';
  const cut = cutAt(body, "\r\n", 1);
  const single = await domOf(page, chunkedUrl(body, []));
  const chunked = await domOf(page, chunkedUrl(body, [cut]));
  expect(chunked).toBe(single);
  expect(await page.evaluate(() => document.getElementById("text")?.textContent)).toBe("a\nb");
}, 60_000);

test("a script end tag cut by a chunk border matches one chunk and runs", async ({ page }) => {
  const body =
    '<!doctype html><title>cut</title><p id="s">done</p>' +
    '<script>document.getElementById("s").dataset.cut = "1";</script>';
  const cut = cutAt(body, "</script>", 4);
  const single = await domOf(page, chunkedUrl(body, []));
  const chunked = await domOf(page, chunkedUrl(body, [cut]));
  expect(chunked).toBe(single);
  expect(await page.evaluate(() => document.getElementById("s")?.dataset.cut)).toBe("1");
}, 60_000);

test("a body that stops with a network error half way fails the navigation", async ({
  cdpSession: cdp,
}) => {
  const url = chunkedUrl(
    '<!doctype html><title>cut</title><p id="t">half</p>',
    [30],
    "&fail=1&ms=10",
  );
  const nav = await cdp.send("Page.navigate", { url });
  expect(nav.errorText).toBe("net::ERR_CONNECTION_CLOSED");
}, 60_000);

test("a navigation replaced while the body arrives keeps the new page", async ({
  page,
  cdpSession: cdp,
}) => {
  const slow = chunkedUrl(
    '<!doctype html><title>first</title><p id="first">first</p>',
    [20],
    "&ms=400",
  );
  const first = cdp.send("Page.navigate", { url: slow });
  await new Promise((resolve) => setTimeout(resolve, 150));
  const second = await cdp.send("Page.navigate", {
    url: "data:text/html,<title>second</title><p id=second>second</p>",
  });
  const firstReply = await first;
  expect(firstReply.errorText).toMatch(/^net::ERR_/);
  expect(second.errorText).toBeUndefined();
  await page.waitForFunction(() => document.getElementById("second") !== null, { timeout: 15_000 });
  expect(
    await page.evaluate(() => document.title + "|" + document.getElementById("second")?.textContent),
  ).toBe("second|second");
}, 120_000);

test("an empty body matches one chunk", async ({ page }) => {
  const single = await domOf(page, chunkedUrl("", []));
  const chunked = await domOf(page, chunkedUrl("", [0]));
  expect(chunked).toBe(single);
  expect(chunked).toBe("<html><head></head><body></body></html>");
}, 60_000);
