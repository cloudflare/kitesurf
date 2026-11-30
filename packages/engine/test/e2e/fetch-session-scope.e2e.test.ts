// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// One connection carries a session per page. A page session's Fetch interception pauses only its
// own page's requests, so a sibling page's session can neither see nor answer them.

import { expect, test } from "./harness";

const FIXTURE = "https://ks.invalid/__fixtures/lifecycle.html";

interface RequestPaused {
  requestId: string;
  request: { url: string };
}

const timedFetch = async (path: string) => {
  const t = performance.now();
  await fetch(path);
  return performance.now() - t;
};

test("a page's Fetch interception pauses only its own requests", async ({ browser }) => {
  const a = await browser.newPage();
  const b = await browser.newPage();
  await a.goto(FIXTURE, { waitUntil: "domcontentloaded" });
  await b.goto(FIXTURE, { waitUntil: "domcontentloaded" });
  const cdpA = await a.createCDPSession();
  const cdpB = await b.createCDPSession();
  const pausedA: RequestPaused[] = [];
  const pausedB: RequestPaused[] = [];
  cdpA.on("Fetch.requestPaused", (e) => pausedA.push(e as RequestPaused));
  cdpB.on("Fetch.requestPaused", (e) => pausedB.push(e as RequestPaused));
  await cdpA.send("Fetch.enable", { patterns: [{ urlPattern: "*scoped*" }] });

  // A paused request waits out the 5 s verdict timeout; page B's request is not A's to pause.
  const ms = await b.evaluate(timedFetch, "/__fixtures/lifecycle.html?scoped-b");
  expect(ms).toBeLessThan(2_500);

  // Page B's session can neither end A's interception nor answer A's paused request.
  await cdpB.send("Fetch.disable");
  const status = a.evaluate(`fetch("/__fixtures/lifecycle.html?scoped-a").then((r) => r.status)`);
  await expect.poll(() => pausedA.length, { timeout: 10_000 }).toBe(1);
  const requestId = pausedA[0]?.requestId ?? "";
  await expect(cdpB.send("Fetch.fulfillRequest", { requestId, responseCode: 418 })).rejects.toThrow(
    "Invalid InterceptionId.",
  );
  await expect(
    cdpB.send("Fetch.failRequest", { requestId, errorReason: "Failed" }),
  ).rejects.toThrow("Invalid InterceptionId.");
  await cdpA.send("Fetch.fulfillRequest", { requestId, responseCode: 201, body: "" });
  expect(await status).toBe(201);
  expect(pausedA.map((e) => new URL(e.request.url).search)).toEqual(["?scoped-a"]);
  expect(pausedB).toEqual([]);
}, 120_000);

test("the last attached session of a page pauses its requests", async ({ page }) => {
  await page.goto(FIXTURE, { waitUntil: "domcontentloaded" });
  const older = await page.createCDPSession();
  const newer = await page.createCDPSession();
  const paused: string[] = [];
  for (const [name, cdp] of [
    ["older", older],
    ["newer", newer],
  ] as const) {
    cdp.on("Fetch.requestPaused", (e) => {
      const { requestId } = e as RequestPaused;
      paused.push(name);
      void cdp.send("Fetch.continueRequest", { requestId });
    });
  }
  // Chrome gives the request to the last attached session, whichever enabled first or last.
  const fetchStatus = (query: string) =>
    page.evaluate((q) => fetch(`/__fixtures/lifecycle.html?${q}`).then((r) => r.status), query);
  await older.send("Fetch.enable", { patterns: [{ urlPattern: "*tie*" }] });
  await newer.send("Fetch.enable", { patterns: [{ urlPattern: "*tie*" }] });
  expect(await fetchStatus("tie-1")).toBe(200);
  await older.send("Fetch.enable", { patterns: [{ urlPattern: "*tie*" }] });
  expect(await fetchStatus("tie-2")).toBe(200);
  expect(paused).toEqual(["newer", "newer"]);
}, 120_000);
