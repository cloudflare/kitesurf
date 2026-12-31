// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "../harness";

test("document.fonts.ready waits for an in-flight face", async ({ page }) => {
  const probe = `fonts-ready-blank-${Date.now()}`;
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
