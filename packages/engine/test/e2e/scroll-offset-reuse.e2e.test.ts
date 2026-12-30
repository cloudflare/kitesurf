// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const HTML = `<!DOCTYPE html><style>body{margin:0}</style><div id=container></div><script>
function setup() {
  const c = document.getElementById("container");
  c.innerHTML = "";
  const t = document.createElement("div");
  const ch = document.createElement("div");
  t.style = "overflow:scroll;height:100px;width:100px;scrollbar-width:none";
  ch.style = "height:200px;width:200px";
  t.appendChild(ch);
  c.appendChild(t);
  return t;
}
const a = setup();
a.scrollTop = 10;
a.scrollLeft = 10;
const b = setup();
window.__result = b.scrollTop + "," + b.scrollLeft;
</script>`;

test("a recreated scroller starts at offset 0", async ({ page }) => {
  await setContent(page, HTML, { waitUntil: "domcontentloaded" });
  expect(await page.evaluate(() => Reflect.get(window, "__result"))).toBe("0,0");
}, 60_000);
