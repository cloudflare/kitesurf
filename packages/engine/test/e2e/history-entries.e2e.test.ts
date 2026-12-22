// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A move between two entries of one document keeps the page and its state, whether a script or a
// client asks for it. https://html.spec.whatwg.org/#apply-the-history-step
import type { CDPSession, Page } from "@cloudflare/puppeteer";
import type { Protocol } from "devtools-protocol";

import { expect, test } from "./harness";

const LOADED = "/__fixtures/lifecycle.html";
const PAGE = `https://ks.invalid${LOADED}`;
const OTHER = "https://ks.invalid/__fixtures/events.html";
const LOAD = { waitUntil: "load", timeout: 15_000 } as const;

type HistoryPage = typeof globalThis & { __log?: string[] };

const read = (page: Page, from: number) =>
  page.evaluate((start: number) => {
    const isRed = (id: string) => {
      const element = document.getElementById(id);
      return element !== null && getComputedStyle(element).color === "rgb(255, 0, 0)";
    };
    return {
      at: location.pathname + location.hash,
      step: history.state?.step ?? null,
      length: history.length,
      scroll: scrollY,
      target: ["one", "two"].filter(isRed).join(),
      events: (globalThis as HistoryPage).__log?.slice(start) ?? null,
    };
  }, from);

// Four entries, each left at its own scroll position: the loaded page, a fragment, a pushState
// route, and a pushState entry that replaceState then changed.
async function openEntries(page: Page): Promise<void> {
  await page.goto(PAGE, LOAD);
  await page.evaluate(() => {
    const log: string[] = [];
    (globalThis as HistoryPage).__log = log;
    document.body.innerHTML =
      "<style>:target{color:rgb(255,0,0)}</style>" +
      '<p id="one">one</p><p id="two">two</p><div style="height:3000px"></div>';
    addEventListener("popstate", (event) => log.push(`popstate ${JSON.stringify(event.state)}`));
    addEventListener("hashchange", (event) => {
      const [from, to] = [event.oldURL, event.newURL].map((url) => new URL(url).hash);
      log.push(`hashchange ${from}>${to} at ${scrollY}`);
    });
    history.replaceState({ step: 0 }, "");
    scrollTo(0, 100);
    location.hash = "#one";
    scrollTo(0, 200);
    history.pushState({ step: 2 }, "", "/route");
    scrollTo(0, 300);
    history.pushState(null, "", "/draft");
    history.replaceState({ step: 3 }, "", "/last#two");
    scrollTo(0, 400);
  });
  await expect.poll(async () => (await read(page, 0)).events?.length).toBe(2);
}

const MOVES = [
  {
    delta: -1,
    lands: { at: "/route", step: 2, scroll: 300, target: "" },
    events: ['popstate {"step":2}', "hashchange #two> at 300"],
  },
  {
    delta: -1,
    lands: { at: `${LOADED}#one`, step: null, scroll: 200, target: "one" },
    events: ["popstate null", "hashchange >#one at 200"],
  },
  {
    delta: -1,
    lands: { at: LOADED, step: 0, scroll: 100, target: "" },
    events: ['popstate {"step":0}', "hashchange #one> at 100"],
  },
  {
    delta: 2,
    lands: { at: "/route", step: 2, scroll: 300, target: "" },
    events: ['popstate {"step":2}'],
  },
  {
    delta: 1,
    lands: { at: "/last#two", step: 3, scroll: 400, target: "two" },
    events: ['popstate {"step":3}', "hashchange >#two at 400"],
  },
];

async function currentEntry(cdp: CDPSession): Promise<string> {
  const { entries, currentIndex } = await cdp.send("Page.getNavigationHistory");
  const { pathname, hash } = new URL(entries[currentIndex]!.url);
  return pathname + hash;
}

const MOVERS: Record<string, (page: Page, cdp: CDPSession, delta: number) => Promise<void>> = {
  "history.go": (page, _cdp, delta) => page.evaluate((by: number) => history.go(by), delta),
  "Page.navigateToHistoryEntry": async (_page, cdp, delta) => {
    const { entries, currentIndex } = await cdp.send("Page.getNavigationHistory");
    const entryId = entries[currentIndex + delta]!.id;
    await cdp.send("Page.navigateToHistoryEntry", { entryId });
  },
};

for (const [name, move] of Object.entries(MOVERS)) {
  test(`${name} moves between the entries of a document inside it`, async ({
    page,
    cdpSession: cdp,
  }) => {
    await openEntries(page);
    await expect.poll(() => currentEntry(cdp)).toBe("/last#two");
    await cdp.send("Page.enable");
    const reported: string[] = [];
    cdp.on("Page.navigatedWithinDocument", (e: Protocol.Page.NavigatedWithinDocumentEvent) => {
      const { pathname, hash } = new URL(e.url);
      reported.push(pathname + hash);
    });
    cdp.on("Page.frameNavigated", (e: Protocol.Page.FrameNavigatedEvent) => {
      reported.push(`loaded ${e.frame.url}`);
    });

    let logged = 2;
    for (const { delta, lands, events } of MOVES) {
      const from = logged;
      await move(page, cdp, delta);
      await expect.poll(() => read(page, from)).toEqual({ ...lands, length: 4, events });
      await expect.poll(() => currentEntry(cdp)).toBe(lands.at);
      logged = from + events.length;
    }
    expect(reported).toEqual(MOVES.map(({ lands }) => lands.at));
  });
}

test("back restores the scroll position on the route that popstate renders", async ({ page }) => {
  await page.goto(PAGE, LOAD);
  await page.evaluate(() => {
    const render = () => {
      const height = location.pathname === "/detail" ? 10 : 3000;
      document.body.innerHTML = `<div style="height:${height}px"></div>`;
    };
    addEventListener("popstate", render);
    render();
    scrollTo(0, 900);
    history.pushState(null, "", "/detail");
    render();
    scrollTo(0, 0);
  });
  await page.goBack();
  await expect.poll(() => page.evaluate(() => [location.pathname, scrollY])).toEqual([LOADED, 900]);
});

test("back leaves the scroll position to a page that took it over", async ({ page }) => {
  await page.goto(PAGE, LOAD);
  await page.evaluate(() => {
    document.body.innerHTML = '<div style="height:3000px"></div>';
    history.scrollRestoration = "manual";
    scrollTo(0, 900);
    history.pushState(null, "", "/detail");
    scrollTo(0, 50);
  });
  await page.goBack();
  await expect.poll(() => page.evaluate(() => [location.pathname, scrollY])).toEqual([LOADED, 50]);
});

test("back loads an entry of another document, or one from before a reload", async ({ page }) => {
  const mark = () =>
    page.evaluate(() => {
      (globalThis as HistoryPage).__log = [];
    });
  const seen = () =>
    page.evaluate(() => [location.href, (globalThis as HistoryPage).__log !== undefined]);

  await page.goto(PAGE, LOAD);
  await page.evaluate(() => history.pushState(null, "", "#pushed"));
  await page.goto(OTHER, LOAD);
  await mark();
  await page.goBack(LOAD);
  expect(await seen()).toEqual([`${PAGE}#pushed`, false]);

  await page.reload(LOAD);
  await mark();
  await page.goBack(LOAD);
  expect(await seen()).toEqual([PAGE, false]);
});
