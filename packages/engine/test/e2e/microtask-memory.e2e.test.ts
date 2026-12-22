// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { targetIdForSession } from "./connect";
import { expect, test } from "./harness";
import { setContent } from "./set-content";

interface MemoryStats {
  wasmBytes: number;
  bridge?: {
    boaHeapBytes: number;
    v8Pins: number;
    boaPins: number;
    swapAlloc?: {
      liveBytes: number;
      wasmBytes: number;
    };
  } | null;
}

async function targetSession(page: Page) {
  const session = await page.createCDPSession();
  const targetId = await targetIdForSession(session);
  return { session, targetId };
}

async function forceCollect(page: Page): Promise<void> {
  const { session, targetId } = await targetSession(page);
  await session.send("Kitesurf.boaForceCollect", { targetId });
  await session.detach().catch(() => {});
}

async function memoryStats(page: Page): Promise<MemoryStats> {
  const { session, targetId } = await targetSession(page);
  const stats = (await session.send("Kitesurf.getMemoryStats", { targetId })) as MemoryStats;
  await session.detach().catch(() => {});
  return stats;
}

const MEMORY_PAGE = `<!doctype html><html><head><script>
window.__errors = [];
window.addEventListener("error", function (e) { window.__errors.push(String(e)); });
window.__done = function (n) {
  window.__count = n;
  document.title = "DONE:" + n;
};
</script></head><body><script id="wind-src" type="text/plain">(function(){
  var count = 0;
  var total = 100000;
  var batch = 1000;
  function scheduleBatch() {
    for (var i = 0; i < batch; i++) {
      Promise.resolve().then(function () {
        count++;
        if (count === total) window.__done(count);
        else if (count % batch === 0) scheduleBatch();
      });
    }
  }
  window.startJobs = function () { scheduleBatch(); };
  window.__windReady = true;
})();</script><script>
var s = document.createElement("script");
s.textContent = document.getElementById("wind-src").textContent;
document.head.appendChild(s);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  document.title = "READY";
})();
</script></body></html>`;

test("100,000 Wind jobs release their job storage and roots", async ({ page }) => {
  await setContent(page, MEMORY_PAGE, { timeout: 30_000 });
  await page.waitForFunction("document.title === 'READY'", { timeout: 20_000 });
  await forceCollect(page);
  const before = await memoryStats(page);
  expect(before.bridge, "bridge stats").toBeTruthy();
  const liveBefore = before.bridge?.swapAlloc?.liveBytes ?? 0;
  const heapBefore = before.bridge?.boaHeapBytes ?? 0;

  await page.evaluate("window.startJobs()");
  // No page evaluation between start and the collect here: it could drain a fallback queue.
  await forceCollect(page);
  const after = await memoryStats(page);
  const liveAfter = after.bridge?.swapAlloc?.liveBytes ?? 0;
  const heapAfter = after.bridge?.boaHeapBytes ?? 0;
  console.log(
    `100k jobs memory: live ${liveBefore} -> ${liveAfter}, boaHeap ${heapBefore} -> ${heapAfter}, wasm ${before.wasmBytes} -> ${after.wasmBytes}`,
  );
  expect(liveAfter - liveBefore, "wasm live bytes return near the baseline").toBeLessThan(
    2_000_000,
  );
  expect(heapAfter - heapBefore, "Wind heap bytes return near the baseline").toBeLessThan(
    2_000_000,
  );

  // A polling wait would itself drain a fallback Wind queue; one title read is the check.
  await new Promise((resolve) => setTimeout(resolve, 200));
  expect(await page.title()).toBe("DONE:100000");
  expect(await page.evaluate("window.__count")).toBe(100000);
}, 90_000);

const TIMING_PAGE = `<!doctype html><html><head><script>
window.__time = function (n) {
  return new Promise(function (resolve) {
    var start = performance.now();
    window.__runJobs(n, function () {
      resolve(Math.round((performance.now() - start) * 100) / 100);
    });
  });
};
window.__makeLive = function (n) {
  var keep = [];
  for (var i = 0; i < n; i++) keep.push(window.__makeBridge(i));
  window.__live = keep;
  return keep.length;
};
</script></head><body><script id="wind-src" type="text/plain">(function(){
  window.__makeBridge = function (i) { return { i: i }; };
  window.__runJobs = function (n, done) {
    var left = n;
    function step() {
      left--;
      if (left === 0) done();
    }
    for (var i = 0; i < n; i++) Promise.resolve().then(step);
  };
  window.__windReady = true;
})();</script><script>
var s = document.createElement("script");
s.textContent = document.getElementById("wind-src").textContent;
document.head.appendChild(s);
(function wait() {
  if (!window.__windReady) { setTimeout(wait, 5); return; }
  document.title = "READY";
})();
</script></body></html>`;

test("10,000 Wind jobs do not depend on the number of live bridge objects", async ({ browser }) => {
  const basePage = await browser.newPage();
  const loadedPage = await browser.newPage();
  try {
    await setContent(basePage, TIMING_PAGE, { timeout: 30_000 });
    await setContent(loadedPage, TIMING_PAGE, { timeout: 30_000 });
    await basePage.waitForFunction("document.title === 'READY'", { timeout: 20_000 });
    await loadedPage.waitForFunction("document.title === 'READY'", { timeout: 20_000 });

    const baseMs = (await basePage.evaluate("window.__time(10000)")) as number;
    const live = (await loadedPage.evaluate("window.__makeLive(50000)")) as number;
    expect(live).toBe(50000);
    const loadedMs = (await loadedPage.evaluate("window.__time(10000)")) as number;
    console.log(`10k jobs timing: ${baseMs} ms with 0 bridge objects, ${loadedMs} ms with 50,000`);
    expect(baseMs).toBeGreaterThan(0);
    expect(loadedMs).toBeGreaterThan(0);
    expect(loadedMs).toBeLessThan(baseMs * 5 + 2000);
  } finally {
    await basePage.close();
    await loadedPage.close();
  }
}, 90_000);
