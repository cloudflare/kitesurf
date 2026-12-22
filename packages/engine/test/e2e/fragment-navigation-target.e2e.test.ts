// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A fragment navigation moves `:target` before the page can look, and pushState does not move it.
// https://html.spec.whatwg.org/multipage/browsing-the-web.html#scroll-to-the-fragment-identifier
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const MARKUP =
  "<!doctype html><style>:target{color:rgb(255,0,0)}</style>" +
  ["a", "b", "c"]
    .map(
      (id) =>
        `<a id="to-${id}" href="#${id}" style="display:block;height:20px">${id}</a>` +
        `<p id="${id}">${id}</p>`,
    )
    .join("");

type TargetPage = typeof globalThis & { __red: () => string; __redAtHashchange: string[] };

async function openPage(page: Page): Promise<void> {
  await setContent(page, MARKUP);
  await page.evaluate(() => {
    const own = globalThis as TargetPage;
    own.__red = () =>
      ["a", "b", "c"]
        .filter((id) => {
          const color = getComputedStyle(document.getElementById(id)!).color;
          return color === "rgb(255, 0, 0)";
        })
        .join(",");
    own.__redAtHashchange = [];
    addEventListener("hashchange", () => own.__redAtHashchange.push(own.__red()));
  });
}

const red = (page: Page) => page.evaluate(() => (globalThis as TargetPage).__red());
const redAtHashchange = (page: Page) =>
  page.evaluate(() => (globalThis as TargetPage).__redAtHashchange);

test("clicking a fragment link moves :target to the element it names", async ({ page }) => {
  await openPage(page);
  expect(await red(page)).toBe("");

  await page.click("#to-a");
  await expect.poll(() => redAtHashchange(page)).toEqual(["a"]);
  await page.click("#to-b");
  await expect.poll(() => redAtHashchange(page)).toEqual(["a", "b"]);
  expect(await red(page)).toBe("b");
});

test("scripted navigations move :target at once and pushState leaves it", async ({ page }) => {
  await openPage(page);
  const seen = await page.evaluate(() => {
    const { __red } = globalThis as TargetPage;
    const steps: Array<[string, () => void]> = [
      ["hash", () => (location.hash = "#a")],
      ["assign", () => location.assign("#b")],
      ["pushState", () => history.pushState(null, "", "#c")],
      ["replaceState", () => history.replaceState(null, "", "#a")],
      ["push again", () => history.pushState(null, "", "#c")],
      ["back", () => history.back()],
      ["forward", () => history.forward()],
      ["click()", () => document.getElementById("to-b")!.click()],
      ["empty", () => (location.hash = "")],
    ];
    return steps.map(([name, run]) => {
      run();
      return `${name}: ${__red()}`;
    });
  });
  expect(seen).toEqual([
    "hash: a",
    "assign: b",
    "pushState: b",
    "replaceState: b",
    "push again: b",
    "back: a",
    "forward: c",
    "click(): b",
    "empty: ",
  ]);
});
