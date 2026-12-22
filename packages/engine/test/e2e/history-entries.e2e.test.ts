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
      reported.push(`${e.navigationType} ${pathname}${hash}`);
    });
    cdp.on("Page.frameNavigated", (e: Protocol.Page.FrameNavigatedEvent) => {
      reported.push(`loaded ${e.frame.url}`);
    });

    let logged = 2;
    for (const { delta, lands, events } of MOVES) {
      const from = logged;
      await move(page, cdp, delta);
      await expect.poll(() => read(page, from)).toEqual({ ...lands, length: 5, events });
      await expect.poll(() => currentEntry(cdp)).toBe(lands.at);
      logged = from + events.length;
    }
    expect(reported).toEqual(MOVES.map(({ lands }) => `fragment ${lands.at}`));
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

test("a reload keeps the entries, and back moves inside the new document", async ({ page }) => {
  await page.goto(PAGE, LOAD);
  await page.evaluate(() => {
    document.body.innerHTML = '<div style="height:3000px"></div>';
    history.scrollRestoration = "manual";
    history.replaceState({ n: 0, at: new Date(0) }, "");
    history.pushState({ n: 1 }, "", "#1");
    history.scrollRestoration = "auto";
  });
  await page.reload(LOAD);
  const seen = await page.evaluate(async () => {
    const entry = () => [location.hash, history.state?.n, history.scrollRestoration];
    const before = [history.length, ...entry()];
    const popped = new Promise<unknown>((resolve) => {
      addEventListener("popstate", (event) => resolve(event.state), { once: true });
    });
    history.back();
    const state = (await popped) as { n: number; at: Date };
    const [navigation] = performance.getEntriesByType("navigation");
    return {
      before,
      after: [history.length, ...entry()],
      popped: [state.n, state.at instanceof Date && state.at.getTime()],
      type: (navigation as PerformanceNavigationTiming).type,
    };
  });
  expect(seen).toEqual({
    before: [3, "#1", 1, "auto"],
    after: [3, "", 0, "manual"],
    popped: [0, 0],
    type: "reload",
  });
});

const doc = (body: string, origin = "https://ks.invalid") =>
  `${origin}/__fixtures/policy-doc.html?body=${encodeURIComponent(body)}`;

// Notes what happens to a document in the tab's sessionStorage, which outlives it. The tall
// element lets the page scroll.
const noting = (name: string) =>
  doc(`<div style="height:3000px"></div><script>
    document.title = "${name}";
    const note = (what) => {
      sessionStorage.log = (sessionStorage.log ?? "") + "${name}:" + what + " ";
    };
    note("load");
    for (const type of ["beforeunload", "pagehide", "popstate"]) {
      addEventListener(type, () => note(type));
    }
  </script>`);

const describePage = (page: Page) =>
  page
    .evaluate(() => {
      const [navigation] = performance.getEntriesByType("navigation");
      return {
        title: document.title,
        state: history.state,
        length: history.length,
        scroll: scrollY,
        type: (navigation as PerformanceNavigationTiming).type,
      };
    })
    .catch(() => null);

const lands = (page: Page) => expect.poll(() => describePage(page), { timeout: 15_000 });

async function openTwoDocuments(page: Page): Promise<void> {
  await page.goto(noting("a"), LOAD);
  await page.evaluate(() => {
    history.replaceState({ s: 1 }, "");
    scrollTo(0, 500);
  });
  await page.goto(noting("b"), LOAD);
  await page.evaluate(() => (sessionStorage.log = ""));
}

test("history.back() loads the entry of another document with its state and scroll", async ({
  page,
  cdpSession: cdp,
}) => {
  await openTwoDocuments(page);
  await cdp.send("Page.enable");
  const reported: string[] = [];
  cdp.on("Page.frameStartedNavigating", (e) => reported.push(e.navigationType));
  cdp.on("Page.frameNavigated", () => reported.push("navigated"));

  const atOnce = await page.evaluate(() => {
    const { length } = history;
    history.back();
    return [length, document.title, history.length];
  });
  expect(atOnce).toEqual([3, "b", 3]);
  await lands(page).toEqual({
    title: "a",
    state: { s: 1 },
    length: 3,
    scroll: 500,
    type: "back_forward",
  });
  expect(await page.evaluate(() => sessionStorage.log)).toBe("b:beforeunload b:pagehide a:load ");
  expect(reported).toEqual(["historyDifferentDocument", "navigated"]);

  await page.evaluate(() => history.forward());
  await lands(page).toMatchObject({ title: "b", state: null, length: 3, type: "back_forward" });
});

test("history.go reloads for 0 and ignores a step past the ends", async ({ page }) => {
  await openTwoDocuments(page);
  await page.evaluate(() => {
    (globalThis as HistoryPage).__log = [];
    history.go(-99);
    history.go(1);
  });
  await new Promise((resolve) => setTimeout(resolve, 500));
  expect(await page.evaluate(() => (globalThis as HistoryPage).__log)).toEqual([]);

  await page.evaluate(() => history.go(0));
  await lands(page).toMatchObject({ title: "b", length: 3, type: "reload" });
});

test("two history.back() calls in one task go back once", async ({ page }) => {
  await openTwoDocuments(page);
  await page.evaluate(() => {
    history.back();
    history.back();
  });
  await lands(page).toMatchObject({ title: "a", length: 3 });
  await new Promise((resolve) => setTimeout(resolve, 500));
  await lands(page).toMatchObject({ title: "a", length: 3 });
});

test("a document that another replaced is no entry to go back to", async ({ page }) => {
  await page.goto(noting("a"), LOAD);
  await page.goto(noting("b"), LOAD);
  await page.evaluate((url: string) => location.replace(url), noting("c"));
  await lands(page).toMatchObject({ title: "c", length: 3 });
  await page.evaluate(() => history.back());
  await lands(page).toMatchObject({ title: "a", length: 3 });
});

// The second entry holds a state of the first origin, but loading it again ends at the other one:
// its URL redirects there.
test("a document sees no URL or state of another origin's entries", async ({ page }) => {
  const other = OTHER.replace("ks.invalid", "ks-other.invalid");
  const redirected = `${other}?redirected`;
  await page.goto(PAGE, LOAD);
  await page.evaluate((url: string) => {
    history.replaceState({ secret: 1 }, "");
    const redirect = `/__fixtures/cors-redirect?to=${encodeURIComponent(url)}`;
    history.pushState({ secret: 2 }, "", redirect);
  }, redirected);
  const seen = () =>
    page.evaluate(() => [location.href, history.length, history.state]).catch(() => null);

  await page.goto(other, LOAD);
  expect(await seen()).toEqual([other, 4, null]);
  await page.evaluate(() => history.back());
  await expect.poll(seen, { timeout: 15_000 }).toEqual([redirected, 4, null]);
  await page.evaluate(() => history.go(-1));
  await expect.poll(seen, { timeout: 15_000 }).toEqual([PAGE, 4, { secret: 1 }]);
});

test("a child frame's history.back() leaves the tab where it is", async ({ page }) => {
  const child = doc(
    '<script>history.back(); setTimeout(() => parent.postMessage("asked", "*"), 500)</script>',
    "https://ks-other.invalid",
  );
  await page.goto(noting("a"), LOAD);
  const parent = doc(`<script>
    document.title = "parent";
    addEventListener("message", (event) => (document.title = event.data));
  </script><iframe src="${child}"></iframe>`);
  await page.goto(parent, LOAD);
  await lands(page).toMatchObject({ title: "asked", length: 3 });
});
