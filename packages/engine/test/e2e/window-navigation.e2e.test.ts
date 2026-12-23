// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Scripts feature-check the Navigation API with `"navigation" in window`,
// then call navigation.addEventListener and inspect currentEntry/entries().
import { expect, test } from "./harness";
import { setContent } from "./set-content";

test("window.navigation exposes Navigation and stays in sync with history", async ({ page }) => {
  await setContent(
    page,
    `<script>
      window.__checked = "skipped";
      if ("navigation" in window && window.navigation) {
        window.navigation.addEventListener("navigate", function () {});
        window.__checked = "listened";
      }
    </script>`,
    { waitUntil: "domcontentloaded" },
  );
  const res = await page.evaluate(() => {
    interface NavLike {
      currentEntry?: { url?: string; getState(): unknown } | null;
      entries(): unknown[];
    }
    const nav = Reflect.get(window, "navigation") as NavLike | undefined;
    const checked = Reflect.get(globalThis, "__checked");
    const beforeLen = nav ? nav.entries().length : -1;
    history.pushState({ a: 1 }, "", "#pushed");
    const afterLen = nav ? nav.entries().length : -1;
    const pushedUrl = nav?.currentEntry?.url ?? "";
    const navStateAfterHistoryPush = nav?.currentEntry?.getState();
    return {
      checked,
      beforeLen,
      afterLen,
      hasHash: pushedUrl.endsWith("#pushed"),
      navStateAfterHistoryPush,
      historyStateA: history.state?.a ?? null,
    };
  });
  expect(res.checked).toBe("listened");
  expect(res.afterLen).toBe(res.beforeLen + 1);
  expect(res.hasHash).toBe(true);
  // HTML §7.4.2.1: history.state and navigation entry state are separate slots.
  expect(res.navStateAfterHistoryPush).toBeUndefined();
  expect(res.historyStateA).toBe(1);
});
