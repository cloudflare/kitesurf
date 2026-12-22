// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A fragment navigation moves `:target` before the page can look, and pushState does not move it.
// https://html.spec.whatwg.org/multipage/browsing-the-web.html#scroll-to-the-fragment-identifier
import type { CDPSession, Page } from "@cloudflare/puppeteer";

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

async function engineHistory(cdp: CDPSession) {
  const { entries, currentIndex } = await cdp.send("Page.getNavigationHistory");
  const fragments = entries.map((entry) => entry.url.split("#")[1] ?? "");
  return { entries: fragments.slice(-4), current: fragments[currentIndex] };
}

test("back and forward move between link, script and pushState entries", async ({
  page,
  cdpSession,
}) => {
  await openPage(page);
  const start = await page.evaluate(() => history.length);
  await page.click("#to-a");
  await expect.poll(() => redAtHashchange(page)).toEqual(["a"]);

  const seen = await page.evaluate(() => {
    const { __red } = globalThis as TargetPage;
    location.hash = "#b";
    history.pushState({ step: 3 }, "", "#c");
    const visit = (move: () => void) => {
      move();
      return [location.hash, __red(), history.state?.step ?? null];
    };
    return {
      length: history.length,
      visits: [
        visit(() => history.back()),
        visit(() => history.back()),
        visit(() => history.back()),
        visit(() => history.forward()),
        visit(() => history.go(2)),
      ],
    };
  });
  expect(seen).toEqual({
    length: start + 3,
    visits: [
      ["#b", "b", null],
      ["#a", "a", null],
      ["", "", null],
      ["#a", "a", null],
      ["#c", "c", 3],
    ],
  });

  const entries = ["", "a", "b", "c"];
  await expect.poll(() => engineHistory(cdpSession)).toEqual({ entries, current: "c" });
  await page.evaluate(() => history.go(-2));
  await expect.poll(() => engineHistory(cdpSession)).toEqual({ entries, current: "a" });
});

test("the page and the engine keep the same 50 newest entries", async ({ page, cdpSession }) => {
  await openPage(page);
  const seen = await page.evaluate(() => {
    for (let step = 1; step <= 70; step++) history.pushState({ step }, "", `#${step}`);
    const { length } = history;
    let moves = 0;
    for (let last = ""; last !== location.hash; moves++) {
      last = location.hash;
      history.back();
    }
    return { length, moves: moves - 1, hash: location.hash, step: history.state.step };
  });
  expect(seen).toEqual({ length: 50, moves: 49, hash: "#21", step: 21 });
  await expect
    .poll(async () => {
      const { entries, currentIndex } = await cdpSession.send("Page.getNavigationHistory");
      return [entries.length, currentIndex, entries[0]?.url.split("#")[1]];
    })
    .toEqual([50, 0, "21"]);
});
