// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML = `<!doctype html>
<style id="s">p { color: rgb(1, 2, 3) }</style>
<p id="p">x</p>
<script>
  window.__styleLoads = 0;
  document.getElementById("s").addEventListener("load", () => {
    window.__styleLoads++;
  });
</script>`;

test("<style> load fires once at load and again after a text change", async ({ page }) => {
  await setContent(page, HTML);
  const atLoad = (await page.evaluate("window.__styleLoads")) as number;
  expect(atLoad).toBe(1);

  const afterChange = await page.evaluate(async () => {
    document.getElementById("s")!.textContent = "p { color: rgb(4, 5, 6) }";
    await new Promise((resolve) => setTimeout(resolve, 50));
    return {
      loads: Number(Reflect.get(window, "__styleLoads")),
      color: getComputedStyle(document.getElementById("p")!).color,
    };
  });
  expect(afterChange).toEqual({ loads: 2, color: "rgb(4, 5, 6)" });

  // A repeat flush of unchanged text must not fire a third load.
  const repeated = await page.evaluate(async () => {
    await new Promise((resolve) => setTimeout(resolve, 20));
    return Number(Reflect.get(window, "__styleLoads"));
  });
  expect(repeated).toBe(2);

  // Removing and re-inserting the <style> runs update-a-style-block and fires load again.
  const afterReconnect = await page.evaluate(async () => {
    const s = document.getElementById("s")!;
    const parent = s.parentNode!;
    parent.removeChild(s);
    parent.appendChild(s);
    await new Promise((resolve) => setTimeout(resolve, 50));
    return Number(Reflect.get(window, "__styleLoads"));
  });
  expect(afterReconnect).toBe(3);
});
