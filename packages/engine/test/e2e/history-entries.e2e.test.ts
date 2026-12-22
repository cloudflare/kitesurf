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

test("a move inside a document comes in a later task, and two of them go two back", async ({
  page,
}) => {
  await page.goto(PAGE, LOAD);
  const seen = await page.evaluate(async () => {
    history.pushState(1, "", "#1");
    history.pushState(2, "", "#2");
    const popped: unknown[] = [];
    addEventListener("popstate", (event) => popped.push(event.state));
    history.back();
    history.back();
    const atOnce = [location.hash, history.state];
    await new Promise((resolve) => setTimeout(resolve, 200));
    return { atOnce, popped, after: [location.hash, history.state] };
  });
  expect(seen).toEqual({ atOnce: ["#2", 2], popped: [1, null], after: ["", null] });
});

test("a state written in pagehide is kept", async ({ page }) => {
  await page.goto(noting("a"), LOAD);
  const leaveNote = (left: string) =>
    page.evaluate((note: string) => {
      addEventListener("pagehide", () => history.replaceState({ left: note }, ""));
    }, left);
  await leaveNote("for b");
  await page.goto(noting("b"), LOAD);
  await page.evaluate(() => history.back());
  await lands(page).toMatchObject({ title: "a", state: { left: "for b" } });

  await leaveNote("by a reload");
  await page.reload(LOAD);
  await lands(page).toMatchObject({ title: "a", state: { left: "by a reload" }, type: "reload" });
});

// A page with a frame of another origin that goes back when it is told to. The frame reports a
// popstate of its own, and later that it has asked.
const framing = (attributes: string) => {
  const child = doc(
    `<script>
      onpopstate = () => parent.postMessage("popped in the frame", "*");
      onmessage = (event) => {
        if (event.data === "push, then back") history.pushState(1, "", "#own");
        history.back();
        setTimeout(() => parent.postMessage("asked", "*"), 500);
      };
    </script>`,
    "https://ks-other.invalid",
  );
  return doc(`<script>
    document.title = "parent";
    onpopstate = () => (document.title = "popped in the page");
    onmessage = (event) => (document.title += ", " + event.data);
  </script><iframe ${attributes} src="${child}"></iframe>`);
};

async function tellFrame(page: Page, attributes: string, message: string): Promise<void> {
  await page.goto(noting("a"), LOAD);
  await page.goto(framing(attributes), LOAD);
  if (message === "back, after a push of the page") {
    await page.evaluate(() => history.pushState(1, "", "#page"));
  }
  await page.evaluate((data: string) => {
    document.querySelector("iframe")!.contentWindow!.postMessage(data, "*");
  }, message);
}

test("history.back() in a frame moves the tab when the frame has no entry there", async ({
  page,
}) => {
  await tellFrame(page, "", "back");
  await lands(page).toMatchObject({ title: "a", length: 3, type: "back_forward" });
});

const STAYS: Array<[name: string, attributes: string, message: string, title: string]> = [
  ["a frame's own entry", "", "push, then back", "parent, popped in the frame, asked"],
  ["an entry of the page", "", "back, after a push of the page", "popped in the page, asked"],
  ["nothing from a sandbox", 'sandbox="allow-scripts"', "back", "parent, asked"],
];

for (const [name, attributes, message, title] of STAYS) {
  test(`history.back() in a frame reaches ${name}, and the page stays`, async ({ page }) => {
    await tellFrame(page, attributes, message);
    await lands(page).toMatchObject({ title });
  });
}

const FRAME_DOCUMENTS = {
  "the page's origin": [doc("<p>one</p>"), doc("<p>two</p>")],
  "another origin": [
    doc("<p>one</p>", "https://ks-other.invalid"),
    doc("<p>two</p>", "https://ks-other.invalid"),
  ],
} as const;

const NAVIGATE_FRAME = {
  "its src": (page: Page, url: string) =>
    page.evaluate((to: string) => {
      document.querySelector("iframe")!.src = to;
    }, url),
  "its window's location": (page: Page, url: string) =>
    page.evaluate((to: string) => {
      document.querySelector("iframe")!.contentWindow!.location.href = to;
    }, url),
};

async function openFramed(page: Page, frame: string, script = ""): Promise<void> {
  await page.goto(noting("a"), LOAD);
  await page.goto(doc(`<iframe src="${frame}"></iframe><script>${script}</script>`), LOAD);
}

const frameIsAt = (cdp: CDPSession) =>
  expect.poll(
    async () => {
      const { frameTree } = await cdp.send("Page.getFrameTree");
      return frameTree.childFrames?.[0]?.frame.url;
    },
    { timeout: 15_000 },
  );

for (const [origin, [one, two]] of Object.entries(FRAME_DOCUMENTS)) {
  for (const [way, navigate] of Object.entries(NAVIGATE_FRAME)) {
    test(`back undoes a frame's navigation by ${way} to ${origin}`, async ({
      page,
      cdpSession: cdp,
    }) => {
      await openFramed(page, one);
      await page.evaluate(() => {
        const log: string[] = [];
        (globalThis as HistoryPage).__log = log;
        history.replaceState({ page: 1 }, "");
        addEventListener("popstate", () => log.push("popstate"));
      });
      const seen = () =>
        page.evaluate(() => [
          history.length,
          history.state,
          (globalThis as HistoryPage).__log ?? null,
        ]);

      await navigate(page, two);
      await frameIsAt(cdp).toBe(two);
      await expect.poll(seen).toEqual([4, { page: 1 }, []]);
      const { entries, currentIndex } = await cdp.send("Page.getNavigationHistory");
      expect(entries.slice(-2).map(({ url }) => url)).toEqual([page.url(), page.url()]);
      expect(currentIndex).toBe(3);

      await page.evaluate(() => history.back());
      await frameIsAt(cdp).toBe(one);
      expect(await seen()).toEqual([4, { page: 1 }, []]);
      await page.evaluate(() => history.forward());
      await frameIsAt(cdp).toBe(two);
      expect(await seen()).toEqual([4, { page: 1 }, []]);
    });
  }
}

test("a frame's first load, its removal and a replaced document add nothing", async ({ page }) => {
  const [one, two] = FRAME_DOCUMENTS["the page's origin"];
  await openFramed(page, one);
  const lengths = await page.evaluate(async (url: string) => {
    const loaded = (frame: HTMLIFrameElement, go: () => void) =>
      new Promise<number>((resolve) => {
        frame.addEventListener("load", () => resolve(history.length), { once: true });
        go();
      });
    const frame = document.querySelector("iframe")!;
    const inserted = document.createElement("iframe");
    inserted.src = url;
    const insertion = await loaded(inserted, () => document.body.append(inserted));
    inserted.remove();
    const removal = history.length;
    const redirect = `/__fixtures/cors-redirect?to=${encodeURIComponent(url)}`;
    const to = new URL(redirect, location.href).href;
    const replacement = await loaded(frame, () => frame.contentWindow!.location.replace(to));
    const same = await loaded(frame, () => (frame.src = url));
    return { insertion, removal, replacement, same };
  }, two);
  expect(lengths).toEqual({ insertion: 3, removal: 3, replacement: 3, same: 3 });
});

test("a reload keeps a frame's step, also one that the page's load listener makes", async ({
  page,
  cdpSession: cdp,
}) => {
  const [one, two] = FRAME_DOCUMENTS["the page's origin"];
  const script = `onload = () => (document.querySelector("iframe").src = ${JSON.stringify(two)})`;
  await openFramed(page, one, script);
  await frameIsAt(cdp).toBe(two);
  await lands(page).toMatchObject({ length: 4 });

  await page.reload(LOAD);
  await frameIsAt(cdp).toBe(two);
  await lands(page).toMatchObject({ length: 4, type: "reload" });
  await page.evaluate(() => history.back());
  await frameIsAt(cdp).toBe(one);
  await lands(page).toMatchObject({ length: 4, type: "reload" });
});

test("history.length in a frame is the tab's", async ({ page }) => {
  const frame = doc(
    '<script>parent.postMessage("frame " + history.length, "*")</script>',
    "https://ks-other.invalid",
  );
  await openFramed(page, frame, "onmessage = (event) => (document.title = event.data)");
  await lands(page).toMatchObject({ title: "frame 3", length: 3 });
});

// A frame that says the tab's length when it loads and when it is asked, and that goes where it
// is told to, by location.assign or location.replace.
const MOVING_FRAME = `<script>
  const say = () => parent.postMessage("frame " + history.length, "*");
  onmessage = ({ data }) => (data.to ? location[data.by](data.to) : say());
  say();
</script>`;

const askFrame = (page: Page, message: { by?: "assign" | "replace"; to?: string }) =>
  page.evaluate((data) => {
    document.querySelector("iframe")!.contentWindow!.postMessage(data, "*");
  }, message);

const movingFrames = (origin: string) =>
  ["one", "two", "three"].map((name) => doc(`<p>${name}</p>${MOVING_FRAME}`, origin));

const TITLE_FROM_FRAME = "onmessage = (event) => (document.title = event.data)";

for (const origin of ["https://ks.invalid", "https://ks-other.invalid"]) {
  test(`back undoes what a frame of ${origin} did itself`, async ({ page, cdpSession: cdp }) => {
    const [one, two, three] = movingFrames(origin) as [string, string, string];
    await openFramed(page, one, TITLE_FROM_FRAME);
    const url = page.url();
    await askFrame(page, { by: "assign", to: two });
    await frameIsAt(cdp).toBe(two);
    await lands(page).toMatchObject({ title: "frame 4", length: 4 });

    await page.evaluate(() => history.back());
    await frameIsAt(cdp).toBe(one);
    await lands(page).toMatchObject({ title: "frame 4", length: 4 });
    await page.evaluate(() => history.forward());
    await frameIsAt(cdp).toBe(two);
    await page.reload(LOAD);
    await frameIsAt(cdp).toBe(two);

    await askFrame(page, { by: "replace", to: three });
    await frameIsAt(cdp).toBe(three);
    await lands(page).toMatchObject({ title: "frame 4", length: 4 });
    await page.evaluate(() => history.back());
    await frameIsAt(cdp).toBe(one);
    await page.evaluate(() => history.forward());
    await frameIsAt(cdp).toBe(three);
    expect(page.url()).toBe(url);
  });
}

test("history.length in a frame follows a push of the page", async ({ page }) => {
  const [one] = movingFrames("https://ks-other.invalid");
  await openFramed(page, one!, TITLE_FROM_FRAME);
  await lands(page).toMatchObject({ title: "frame 3", length: 3 });
  await page.evaluate(() => {
    history.pushState(1, "", "#pushed");
    document.querySelector("iframe")!.contentWindow!.postMessage({}, "*");
  });
  await lands(page).toMatchObject({ title: "frame 4", length: 4 });
});
