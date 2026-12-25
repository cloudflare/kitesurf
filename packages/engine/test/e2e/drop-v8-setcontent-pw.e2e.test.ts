// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// KITESURF_DROP_V8=1 replays load after document.open/write/close and settles interval promises.
import { env } from "cloudflare:test";

import { expect, test } from "./harness";

test("KITESURF_DROP_V8 document.open/write/close fires load and replaces the document", async ({
  browserFactory,
}) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    await cdp.send("Page.enable");
    const loadFired = new Promise<boolean>((resolve) => {
      const timer = setTimeout(() => resolve(false), 12_000);
      cdp.once("Page.loadEventFired", () => {
        clearTimeout(timer);
        resolve(true);
      });
    });
    const reply = await cdp.send("Runtime.evaluate", {
      expression:
        "document.open();" +
        "document.write('<!doctype html><html><body><p id=x>reopened</p></body></html>');" +
        "document.close();",
      returnByValue: true,
    });
    expect(reply.exceptionDetails).toBeFalsy();
    expect(await loadFired).toBe(true);
    const text = await cdp.send("Runtime.evaluate", {
      expression: "document.getElementById('x').textContent",
      returnByValue: true,
    });
    expect(text.exceptionDetails).toBeFalsy();
    expect(text.result.value).toBe("reopened");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);

test("KITESURF_DROP_V8 awaitPromise settles a setInterval promise", async ({ browserFactory }) => {
  const browser = await browserFactory({ engine: env.ENGINE_DROP_V8 });
  const page = await browser.newPage();
  const cdp = await page.createCDPSession();
  try {
    const reply = await cdp.send("Runtime.evaluate", {
      expression:
        "new Promise(r => { let n = 0; const id = setInterval(() => {" +
        " if (++n === 3) { clearInterval(id); r('done'); } }, 20); })",
      awaitPromise: true,
      returnByValue: true,
    });
    expect(reply.exceptionDetails).toBeFalsy();
    expect(reply.result.value).toBe("done");
  } finally {
    await cdp.detach().catch(() => {});
    await page.close();
  }
}, 120_000);
