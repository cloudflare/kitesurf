// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// window.screen is a real Screen instance.
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("window.screen is a Screen instance", async ({ page }) => {
  await setContent(page, "<div></div>", { waitUntil: "domcontentloaded" });
  const result = await page.evaluate(() => {
    let illegalConstructor = "";
    try {
      new Screen();
    } catch (error) {
      illegalConstructor = (error as { name?: string }).name || "";
    }
    return {
      same: window.screen === screen,
      isScreen: screen instanceof Screen,
      width: screen.width === window.innerWidth,
      height: screen.height === window.innerHeight,
      avail: [screen.availWidth === screen.width, screen.availHeight === screen.height],
      depths: [screen.colorDepth, screen.pixelDepth],
      orientation: [screen.orientation.type, screen.orientation.angle],
      illegalConstructor,
    };
  });
  expect(result.same).toBe(true);
  expect(result.isScreen).toBe(true);
  expect(result.width).toBe(true);
  expect(result.height).toBe(true);
  expect(result.avail).toEqual([true, true]);
  expect(result.depths).toEqual([24, 24]);
  expect(result.orientation).toEqual(["landscape-primary", 0]);
  expect(result.illegalConstructor).toBe("TypeError");
}, 60_000);
