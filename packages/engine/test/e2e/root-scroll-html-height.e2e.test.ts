// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML = `<!DOCTYPE html><style>html{height:300vh;margin:0}body{margin:0}</style><script>
window.__scrollEvents = 0;
document.addEventListener("scroll", () => {
  window.__scrollEvents = (window.__scrollEvents || 0) + 1;
});
</script>`;

test("root element height past the viewport is scrollable", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, HTML, { waitUntil: "domcontentloaded" });

  const result = await page.evaluate(() => {
    const se = document.scrollingElement!;
    const scrollHeight = se.scrollHeight;
    const clientHeight = se.clientHeight;
    se.scrollTop = 100;
    return { scrollHeight, clientHeight, scrollTop: se.scrollTop };
  });
  expect(result).toEqual({ scrollHeight: 1800, clientHeight: 600, scrollTop: 100 });
  await expect
    .poll(() => page.evaluate(() => Number(Reflect.get(window, "__scrollEvents")) || 0), {
      timeout: 5_000,
    })
    .toBe(1);
}, 60_000);
