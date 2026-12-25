// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1: live async XHR and dedicated Workers through wave-wind.
import { env } from "cloudflare:test";
import type { CDPSession } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", {
    expression,
    returnByValue: true,
  });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

test("KITESURF_DROP_V8 delivers async XMLHttpRequest over SandboxOutbound", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.goto("https://ks.invalid/__fixtures/worker-host.html", {
      waitUntil: "load",
      timeout: 30_000,
    });
    await evaluate(
      cdp,
      `window.__xhrResult = null;` +
        `(function () {` +
        ` var xhr = new XMLHttpRequest();` +
        ` xhr.open("GET", "/__fixtures/xhr-data.txt", true);` +
        ` xhr.onload = function () {` +
        `  window.__xhrResult = xhr.status + ":" + xhr.responseText.trim();` +
        ` };` +
        ` xhr.onerror = function () { window.__xhrResult = "error:" + xhr.status; };` +
        ` xhr.send();` +
        `})();` +
        `"sent"`,
    );
    await expect
      .poll(() => evaluate(cdp, "window.__xhrResult"), { timeout: 5_000 })
      .toBe("200:kitesurf-xhr-ok");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 runs a dedicated Worker and echoes messages", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await page.goto("https://ks.invalid/__fixtures/worker-host.html", {
      waitUntil: "load",
      timeout: 30_000,
    });
    await evaluate(
      cdp,
      `window.__workerReply = null;` +
        `window.__worker = new Worker("/__fixtures/worker-echo.js");` +
        `window.__worker.onmessage = function (e) { window.__workerReply = e.data; };` +
        `window.__worker.onerror = function (e) {` +
        ` window.__workerReply = { error: String(e.message || "error") };` +
        `};` +
        `window.__worker.postMessage("ping");` +
        `"posted"`,
    );
    await expect
      .poll(() => evaluate(cdp, "window.__workerReply"), { timeout: 15_000 })
      .toEqual({
        echo: "ping",
        hops: 1,
        href: "https://ks.invalid/__fixtures/worker-echo.js",
        body: "kitesurf-xhr-ok",
      });
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
