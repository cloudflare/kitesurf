// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A canvas must take the taint of an SVG from the URL that answered, not from the `src`,
// because a same-origin URL can redirect to another origin.
import { expect, test } from "./harness";

const SVG = "/__fixtures/svg-document.svg?kind=sized";
for (const [label, src] of [
  ["direct cross-origin", `https://ks-alt.invalid${SVG}`],
  [
    "redirected cross-origin",
    `/__fixtures/loud-redirect?to=${encodeURIComponent(`https://ks-alt.invalid${SVG}`)}`,
  ],
  [
    "redirected same-origin",
    `/__fixtures/loud-redirect?to=${encodeURIComponent(`https://ks.invalid${SVG}`)}`,
  ],
  ["direct same-origin", SVG],
] as const) {
  test(`SVG ${label}`, async ({ page }) => {
    await page.goto("https://ks.invalid/__fixtures/lifecycle.html", {
      waitUntil: "domcontentloaded",
    });
    const out = await page.evaluate(`(async () => {
      const img = new Image();
      const loaded = await new Promise((r) => { img.onload = () => r(true); img.onerror = () => r(false); img.src = ${JSON.stringify(src)}; });
      const c = document.createElement("canvas"); c.width = c.height = 8;
      const ctx = c.getContext("2d");
      ctx.drawImage(img, 0, 0, 8, 8);
      try { return loaded + ":" + Array.from(ctx.getImageData(4, 4, 1, 1).data).join(); } catch (e) { return loaded + ":" + e.name; }
    })()`);
    if (label.endsWith("cross-origin")) expect(out).toBe("true:SecurityError");
    else expect(out).toMatch(/^true:\d/);
  }, 60_000);
}
