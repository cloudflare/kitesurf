// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";
import { setContent } from "./set-content";

// Scripts can nest elements past the parser's limit. Each of these restyles all the way down.
// Styles are read above the end, because getComputedStyle gives up 4,096 levels down.
const CSS = `
  #end { text-indent: 5vw }
  #leaf { color: rgb(1, 1, 1); text-indent: 10vw }
  .on #leaf { color: rgb(2, 2, 2) }
  .on ~ #top #leaf { color: rgb(3, 3, 3) }
  @media (max-width: 500px) { #leaf { color: rgb(4, 4, 4) } }`;

for (const depth of [100, 5000, 8000]) {
  const open = async (page: Parameters<typeof setContent>[0]) => {
    await page.setViewport({ width: 800, height: 300 });
    await setContent(page, `<style>${CSS}</style><i id="before"></i><div id="top"></div>`);
    await page.evaluate((levels) => {
      let last: Element = document.getElementById("top")!;
      for (let i = 0; i < levels; i++) {
        last = last.appendChild(document.createElement("div"));
        if (i === Math.floor(levels / 2)) last.id = "leaf";
      }
      last.id = "end";
    }, depth);
  };
  const leaf = () => {
    const style = getComputedStyle(document.getElementById("leaf")!);
    return `${style.color} ${style.textIndent}`;
  };

  test(`a resize restyles viewport units ${depth} levels down`, async ({ page }) => {
    await open(page);
    expect(await page.evaluate(leaf)).toBe("rgb(1, 1, 1) 80px");
    await page.setViewport({ width: 600, height: 300 });
    expect(await page.evaluate(leaf)).toBe("rgb(1, 1, 1) 60px");
    await page.setViewport({ width: 400, height: 300 });
    expect(await page.evaluate(leaf)).toBe("rgb(4, 4, 4) 40px");
  });

  test(`a class above restyles ${depth} levels down`, async ({ page }) => {
    await open(page);
    expect(await page.evaluate(leaf)).toBe("rgb(1, 1, 1) 80px");
    await page.evaluate(() => (document.getElementById("top")!.className = "on"));
    expect(await page.evaluate(leaf)).toBe("rgb(2, 2, 2) 80px");
    await page.evaluate(() => (document.getElementById("before")!.className = "on"));
    expect(await page.evaluate(leaf)).toBe("rgb(3, 3, 3) 80px");
  });

  test(`a new sheet restyles ${depth} levels down`, async ({ page }) => {
    await open(page);
    expect(await page.evaluate(leaf)).toBe("rgb(1, 1, 1) 80px");
    await page.evaluate(() => {
      const sheet = document.createElement("style");
      sheet.textContent = "#leaf { color: rgb(5, 5, 5) }";
      document.head.append(sheet);
    });
    expect(await page.evaluate(leaf)).toBe("rgb(5, 5, 5) 80px");
  });
}
