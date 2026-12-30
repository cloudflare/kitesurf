// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML = `<!DOCTYPE html><style>
html, body { overflow: hidden; margin: 0; }
#div { position: fixed; top: 0; right: 0; bottom: 0; left: 0; overflow: scroll; }
</style><div id=div><div id=inner style="height: 200vh"></div></div>`;

test("fixed box inside zero-height overflow-hidden root is hit", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, HTML, { waitUntil: "domcontentloaded" });

  expect(await page.evaluate(() => document.elementFromPoint(400, 300)?.id)).toBe("inner");

  await page.evaluate(() => {
    const div = document.getElementById("div")!;
    div.addEventListener(
      "wheel",
      (event) => {
        const target = event.target as HTMLElement;
        Reflect.set(window, "__wheelTarget", target.id || target.tagName);
      },
      { passive: false },
    );
  });
  await page.mouse.move(400, 300);
  await page.mouse.wheel({ deltaY: 100 });
  await expect
    .poll(() => page.evaluate(() => Reflect.get(window, "__wheelTarget")), { timeout: 5_000 })
    .toBe("inner");
}, 60_000);
