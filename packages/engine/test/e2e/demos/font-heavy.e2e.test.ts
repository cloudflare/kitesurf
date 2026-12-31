// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "../harness";
import type { Protocol } from "devtools-protocol";

test("font-heavy-eagerness", async ({ page, cdpSession }) => {
  const DECLARED = 12;
  const USED = 3;
  await cdpSession.send("Network.enable", {});
  const fontRequests = new Set<string>();
  cdpSession.on("Network.requestWillBeSent", (event: Protocol.Network.RequestWillBeSentEvent) => {
    const url = event.request.url;
    if (url.includes("noto-var-latin-subset.woff2")) fontRequests.add(url);
  });

  await page.goto(
    `http://127.0.0.1:8787/__fixtures/font-heavy.html?declared=${DECLARED}&used=${USED}`,
    { timeout: 20_000 },
  );
  await new Promise((r) => setTimeout(r, 1500));
  await page.screenshot({ type: "png" });

  const mem = await cdpSession.send("Kitesurf.getMemoryStats", {});
  const m = Object.values(mem.byTarget ?? {}).find((t) => (t?.wasmBytes ?? 0) > 0);
  console.log(
    `[font-heavy] declared=${DECLARED} used=${USED} fontFetches=${fontRequests.size}`,
    "urls:",
    [...fontRequests].map((u) => u.split("?")[1]).join(","),
  );
  console.log(
    `[font-heavy] pageScript wasm delta: ${((m?.wasmDeltaBytes ?? 0) / 1048576).toFixed(1)}MB`,
  );

  expect(fontRequests.size, "font fetch count stays within used-face count").toBeLessThanOrEqual(
    USED,
  );
  expect(fontRequests.size, "used faces actually fetched").toBeGreaterThan(0);
});

test("document.fonts.ready waits for an in-flight face", async ({ page }) => {
  const probe = `fonts-ready-heavy-${Date.now()}`;
  await page.goto(`https://ks.invalid/__fixtures/font-defer.html?probe=${probe}&ms=1200`, {
    waitUntil: "domcontentloaded",
    timeout: 20_000,
  });
  const observed = await page.evaluate(async () => {
    const wf = document.getElementById("wf");
    if (!wf) throw new Error("missing #wf");
    wf.getBoundingClientRect();
    const fonts = document.fonts;
    const deadline = Date.now() + 5000;
    while (fonts.status !== "loading" && Date.now() < deadline) {
      await new Promise((resolve) => setTimeout(resolve, 10));
      wf.getBoundingClientRect();
    }
    const statusWhileLoading = fonts.status;
    let resolved = false;
    const readyPromise = fonts.ready.then(() => {
      resolved = true;
    });
    await Promise.resolve();
    const settledEarly = resolved;
    await readyPromise;
    const statusAfter = fonts.status;
    return { statusWhileLoading, settledEarly, statusAfter };
  });

  expect(observed.statusWhileLoading, "status while a face is in flight").toBe("loading");
  expect(observed.settledEarly, "ready did not resolve synchronously").toBe(false);
  expect(observed.statusAfter, "status after the face settles").toBe("loaded");
}, 60_000);
