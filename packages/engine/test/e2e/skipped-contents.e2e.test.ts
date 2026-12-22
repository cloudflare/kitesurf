// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML = `<!DOCTYPE html><style>
body { margin: 0; font: 10px/10px monospace; }
</style>
<details id=a><p id=p>hid<b id=b>den</b></p></details>
<details id=s><summary>S</summary><input id=i></details>
<div id=cv style="content-visibility:hidden"><span id=cs>cv</span></div>
<script>
  const byId = (id) => document.getElementById(id);
  const innerTexts = ["a", "p", "cv", "cs", "s"].map((id) => byId(id).innerText);
  const visibility = ["p", "b", "i", "cs"].map((id) => byId(id).checkVisibility());
  const rectCounts = ["p", "b", "i", "cs"].map((id) => byId(id).getClientRects().length);
  byId("i").focus();
  window.__skipped = JSON.stringify({
    innerTexts,
    visibility,
    rectCounts,
    activeElementId: document.activeElement?.id ?? "",
  });
</script>`;

test("skipped contents stay hidden for the page", async ({ page }) => {
  await page.setViewport({ width: 800, height: 600 });
  await setContent(page, HTML, { waitUntil: "domcontentloaded" });

  expect(await page.evaluate("JSON.parse(window.__skipped)")).toEqual({
    innerTexts: ["", "", "", "", "S"],
    visibility: [false, false, false, false],
    rectCounts: [1, 1, 1, 1],
    activeElementId: "",
  });
}, 60_000);
