// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Scripts can nest past the parser's limit, and :has() invalidation recurses once per level.
for (const depth of [100, 5000]) {
  test(`:has() follows a change ${depth} levels down`, async ({ page }) => {
    await setContent(
      page,
      `<style>
        #top { color: rgb(1, 1, 1) } #top:has(.on) { color: rgb(2, 2, 2) }
        #top:has(.on) .leaf { color: rgb(3, 3, 3) }
      </style><div id="top"></div><p id="after">x</p>`,
    );
    const colors = await page.evaluate((levels) => {
      const top = document.getElementById("top")!;
      let last: Element = top;
      for (let i = 0; i < levels; i++) last = last.appendChild(document.createElement("div"));
      const color = () => getComputedStyle(top).color;
      const seen = [color()];
      last.className = "on";
      seen.push(color());
      last.className = "";
      seen.push(color());
      const added = document.createElement("i");
      added.className = "on";
      last.append(added);
      seen.push(color());
      added.remove();
      seen.push(color());
      return seen;
    }, depth);
    const off = "rgb(1, 1, 1)";
    const on = "rgb(2, 2, 2)";
    expect(colors).toEqual([off, on, off, on, off]);
    expect(await page.evaluate(() => document.getElementById("after")!.textContent)).toBe("x");
  });
}
