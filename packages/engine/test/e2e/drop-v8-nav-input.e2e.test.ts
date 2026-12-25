// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1 navigation, history, form submission and wheel input coverage.
import { env } from "cloudflare:test";
import type { CDPSession, Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const ORIGIN = "https://ks.invalid";
const POLICY_DOC = `${ORIGIN}/__fixtures/policy-doc.html`;

async function evaluate(cdp: CDPSession, expression: string): Promise<unknown> {
  const reply = await cdp.send("Runtime.evaluate", { expression, returnByValue: true });
  expect(reply.exceptionDetails).toBeFalsy();
  return reply.result.value;
}

async function clickAt(cdp: CDPSession, x: number, y: number): Promise<void> {
  await cdp.send("Input.dispatchMouseEvent", {
    type: "mousePressed",
    x,
    y,
    button: "left",
    clickCount: 1,
  });
  await cdp.send("Input.dispatchMouseEvent", {
    type: "mouseReleased",
    x,
    y,
    button: "left",
    clickCount: 1,
  });
}

function fixtureUrl(body: string): string {
  return `${POLICY_DOC}?body=${encodeURIComponent(body)}`;
}

async function gotoBody(page: Page, body: string): Promise<string> {
  const url = fixtureUrl(body);
  await page.goto(url, { waitUntil: "load", timeout: 30_000 });
  return url;
}

const BOX_STYLE = "display:block;width:120px;height:40px;position:absolute;left:0;top:0";

test("KITESURF_DROP_V8 clicking a link navigates to the target page", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await gotoBody(page, `<a id="link" href="/__fixtures/events.html" style="${BOX_STYLE}">go</a>`);
    await clickAt(cdp, 20, 20);
    await expect
      .poll(() => page.url(), { timeout: 15_000 })
      .toBe(`${ORIGIN}/__fixtures/events.html`);
    expect(await evaluate(cdp, "document.title")).toBe("kitesurf events fixture");
    expect(await evaluate(cdp, "document.getElementById('hdr').textContent")).toBe("events");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 clicking a hash link updates the URL and fires hashchange", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    const body =
      `<a id="hash" href="#section2" style="${BOX_STYLE}">jump</a>` +
      `<div id="section2">two</div>` +
      `<script>window.__hashEvents=[];` +
      `window.addEventListener("hashchange",function(){` +
      `window.__hashEvents.push(location.hash);});` +
      `</script>`;
    const base = await gotoBody(page, body);
    await clickAt(cdp, 20, 20);
    await expect
      .poll(() => page.url(), { timeout: 15_000 })
      .toBe(`${base}#section2`);
    expect(await evaluate(cdp, "location.hash")).toBe("#section2");
    expect(await evaluate(cdp, "window.__hashEvents.join(',')")).toBe("#section2");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 history.pushState updates the page URL", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await gotoBody(page, `<p id="p">start</p>`);
    await evaluate(cdp, 'history.pushState({ p: 1 }, "", "/pushed"); true');
    await expect
      .poll(() => page.url(), { timeout: 15_000 })
      .toBe(`${ORIGIN}/pushed`);
    expect(await evaluate(cdp, "location.pathname")).toBe("/pushed");
    expect(await evaluate(cdp, "history.state.p")).toBe(1);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 submitting a GET form navigates with its query", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    const body =
      `<form action="/__fixtures/form-echo" method="GET">` +
      `<input name="q" value="wind">` +
      `<button id="go" type="submit" style="${BOX_STYLE};top:80px">Go</button>` +
      `</form>`;
    await gotoBody(page, body);
    await clickAt(cdp, 20, 100);
    await expect
      .poll(() => page.url(), { timeout: 15_000 })
      .toBe(`${ORIGIN}/__fixtures/form-echo?q=wind`);
    expect(await evaluate(cdp, "document.getElementById('query').textContent")).toBe("?q=wind");
    expect(await evaluate(cdp, "document.getElementById('method').textContent")).toBe("GET");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 mouse wheel scrolling updates window.scrollY", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await gotoBody(
      page,
      `<style>html,body{margin:0;padding:0}</style>` +
        `<div style="height:3000px;width:100%">tall</div>`,
    );
    await cdp.send("Input.dispatchMouseEvent", {
      type: "mouseWheel",
      x: 10,
      y: 10,
      deltaX: 0,
      deltaY: 300,
    });
    await expect.poll(() => evaluate(cdp, "window.scrollY"), { timeout: 15_000 }).toBe(300);
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
