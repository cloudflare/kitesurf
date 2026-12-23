// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// An extra-header or User-Agent override set after a document loaded must reach that document's
// very next request, without a navigation, and clearing it must undo it just as promptly.

import type { Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";

const DOC = "https://ks.invalid/__fixtures/echo-headers.html";
const DEFAULT_NAVIGATOR_UA = "Kitesurf/0.0.1";

/** The headers the fixture saw for a fetch started by the already-loaded document. */
function fetchHeaders(page: Page): Promise<Record<string, string>> {
  return page.evaluate(async () => {
    const res = await fetch("/__fixtures/echo-headers.json");
    return (await res.json()) as Record<string, string>;
  });
}

test("extra HTTP headers set after load reach the next request", async ({ page }) => {
  await page.goto(DOC, { waitUntil: "load" });
  expect((await fetchHeaders(page))["x-live"]).toBeUndefined();

  await page.setExtraHTTPHeaders({ "x-live": "one" });
  expect((await fetchHeaders(page))["x-live"]).toBe("one");

  await page.setExtraHTTPHeaders({ "x-live": "two" });
  expect((await fetchHeaders(page))["x-live"]).toBe("two");

  await page.setExtraHTTPHeaders({});
  expect((await fetchHeaders(page))["x-live"]).toBeUndefined();
}, 120_000);

test("a User-Agent override set after load reaches the next request and navigator", async ({
  page,
}) => {
  const UA = "KitesurfLive/1.0 (e2e test)";
  await page.goto(DOC, { waitUntil: "load" });

  await page.setUserAgent(UA);
  expect((await fetchHeaders(page))["user-agent"]).toBe(UA);
  expect(await page.evaluate(() => navigator.userAgent)).toBe(UA);

  await page.setUserAgent("");
  expect((await fetchHeaders(page))["user-agent"]).not.toBe(UA);
  expect(await page.evaluate(() => navigator.userAgent)).toBe(DEFAULT_NAVIGATOR_UA);
}, 120_000);

test("the Emulation alias updates the loaded document too", async ({ page }) => {
  const UA = "KitesurfEmulationLive/1.0";
  await page.goto(DOC, { waitUntil: "load" });
  const session = await page.target().createCDPSession();

  await session.send("Emulation.setUserAgentOverride", { userAgent: UA });
  expect((await fetchHeaders(page))["user-agent"]).toBe(UA);
  expect(await page.evaluate(() => navigator.userAgent)).toBe(UA);

  await session.send("Emulation.setUserAgentOverride", { userAgent: "" });
  expect(await page.evaluate(() => navigator.userAgent)).toBe(DEFAULT_NAVIGATOR_UA);
}, 120_000);

test("clearing one override keeps the other", async ({ page }) => {
  const UA = "KitesurfBoth/1.0";
  await page.goto(DOC, { waitUntil: "load" });

  await page.setUserAgent(UA);
  await page.setExtraHTTPHeaders({ "x-live": "kept" });

  await page.setExtraHTTPHeaders({});
  const afterHeadersCleared = await fetchHeaders(page);
  expect(afterHeadersCleared["x-live"]).toBeUndefined();
  expect(afterHeadersCleared["user-agent"]).toBe(UA);

  await page.setExtraHTTPHeaders({ "x-live": "kept" });
  await page.setUserAgent("");
  const afterUserAgentCleared = await fetchHeaders(page);
  expect(afterUserAgentCleared["x-live"]).toBe("kept");
  expect(afterUserAgentCleared["user-agent"]).not.toBe(UA);
}, 120_000);

test("x-kitesurf-* extras stay sanitised on a live update", async ({ page }) => {
  await page.goto(DOC, { waitUntil: "load" });
  await page.setExtraHTTPHeaders({
    "x-live": "one",
    "x-kitesurf-resource-type": "Hostile",
    "x-kitesurf-test": "should-not-arrive",
  });
  const headers = await fetchHeaders(page);
  expect(headers["x-live"]).toBe("one");
  expect(headers["x-kitesurf-resource-type"]).not.toBe("Hostile");
  expect(headers["x-kitesurf-test"]).toBeUndefined();
}, 120_000);

test("one page's headers do not reach another page of the same connection", async ({
  browser,
  page,
}) => {
  await page.goto(DOC, { waitUntil: "load" });
  const other = await browser.newPage();
  try {
    await other.goto(DOC, { waitUntil: "load" });
    await page.setExtraHTTPHeaders({ "x-live": "only-here" });
    expect((await fetchHeaders(page))["x-live"]).toBe("only-here");
    expect((await fetchHeaders(other))["x-live"]).toBeUndefined();
  } finally {
    await other.close();
  }
}, 120_000);
