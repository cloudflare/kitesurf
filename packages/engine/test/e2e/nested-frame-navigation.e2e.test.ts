// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { CDPSession, Frame, Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const SITE = "https://ks.invalid";
const OTHER = "https://ks-other.invalid";
const LOAD = { waitUntil: "load", timeout: 15_000 } as const;

type TopGlobals = typeof globalThis & { __messages: string[] };

const escapeAttr = (value: string) =>
  value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

const htmlDoc = (origin: string, body: string) =>
  `${origin}/__fixtures/policy-doc.html?body=${encodeURIComponent(body)}`;

// Leaf document announces its label and history.length to its immediate parent on load.
const leafDoc = (origin: string, label: string, linkHref?: string) => {
  const link = linkHref ? `<a id="go" href="${escapeAttr(linkHref)}">go</a>` : "";
  return htmlDoc(
    origin,
    `<p id="label">${label}</p>${link}<script>
      parent.postMessage(document.getElementById("label").textContent + " " + history.length, "*");
    </script>`,
  );
};

// Script-free same-origin intermediate frames are hosted in the top isolate so the leaf takes the
// single child-isolate slot.
const wrapperDoc = (childUrl: string) =>
  htmlDoc(SITE, `<iframe src="${escapeAttr(childUrl)}"></iframe>`);

const topDoc = (middleUrl: string) =>
  htmlDoc(
    SITE,
    `<script>
      __messages = [];
    </script><iframe src="${escapeAttr(middleUrl)}" onload="document.querySelector('iframe').contentWindow.onmessage = (e) => __messages.push(e.origin + ' ' + e.data)"></iframe>`,
  );

const messages = (page: Page) => page.evaluate(() => (globalThis as TopGlobals).__messages);
const said = (page: Page) => expect.poll(() => messages(page), { timeout: 15_000 });

const waitForLeafLabel = (page: Page, label: string) =>
  expect
    .poll(
      async () => {
        try {
          return await findDeepestFrame(page).evaluate(
            () => document.getElementById("label")?.textContent ?? "",
          );
        } catch {
          return "";
        }
      },
      { timeout: 15_000 },
    )
    .toBe(label);

const findDeepestFrame = (page: Page): Frame => {
  let best = page.mainFrame();
  let bestDepth = 0;
  for (const frame of page.frames()) {
    let depth = 0;
    let cur = frame.parentFrame();
    while (cur) {
      depth++;
      cur = cur.parentFrame();
    }
    if (depth > bestDepth) {
      bestDepth = depth;
      best = frame;
    }
  }
  return best;
};

const frameTreeAtDepth2 = async (cdp: CDPSession) => {
  const { frameTree } = await cdp.send("Page.getFrameTree");
  const middle = frameTree.childFrames?.[0];
  const leaf = middle?.childFrames?.[0];
  return {
    middleId: middle?.frame.id ?? "",
    middleUrl: middle?.frame.url ?? "",
    leafId: leaf?.frame.id ?? "",
    leafUrl: leaf?.frame.url ?? "",
  };
};

// Waits for Page.frameStoppedLoading on the target frame after running action so history updates
// and the new execution context are both committed before the next step.
const runAndWaitStopped = (
  cdp: CDPSession,
  frameId: string,
  action: () => Promise<unknown>,
): Promise<void> =>
  new Promise<void>((resolve, reject) => {
    const timer = setTimeout(() => {
      cdp.off("Page.frameStoppedLoading", onStopped);
      reject(new Error(`timed out waiting for Page.frameStoppedLoading on ${frameId}`));
    }, 15_000);
    const onStopped = (event: { frameId: string }) => {
      if (event.frameId !== frameId) return;
      clearTimeout(timer);
      cdp.off("Page.frameStoppedLoading", onStopped);
      resolve();
    };
    cdp.on("Page.frameStoppedLoading", onStopped);
    void action().catch((err) => {
      clearTimeout(timer);
      cdp.off("Page.frameStoppedLoading", onStopped);
      reject(err);
    });
  });

for (const [leafOrigin, destOrigin] of [
  [OTHER, SITE],
  [OTHER, OTHER],
  [SITE, OTHER],
  [SITE, SITE],
] as const) {
  test(`nested leaf frame (${leafOrigin} -> ${destOrigin}) navigates itself via location.href`, async ({
    page,
    cdpSession,
  }) => {
    const startLeaf = leafDoc(leafOrigin, "start");
    const destLeaf = leafDoc(destOrigin, "arrived");
    const middle = wrapperDoc(startLeaf);
    await page.goto(topDoc(middle), LOAD);
    await said(page).toEqual([`${leafOrigin} start 2`]);
    await waitForLeafLabel(page, "start");

    await cdpSession.send("Page.enable");
    const before = await frameTreeAtDepth2(cdpSession);
    expect(before.middleUrl).toBe(middle);
    expect(before.leafUrl).toBe(startLeaf);

    const navigated: Array<{ id: string; url: string }> = [];
    cdpSession.on("Page.frameNavigated", (e) => {
      navigated.push({ id: e.frame.id, url: e.frame.url });
    });

    const leaf = findDeepestFrame(page);
    await runAndWaitStopped(cdpSession, before.leafId, () =>
      leaf.evaluate((url: string) => {
        location.href = url;
      }, destLeaf),
    );

    await said(page).toEqual([`${leafOrigin} start 2`, `${destOrigin} arrived 3`]);
    expect(navigated).toEqual([{ id: before.leafId, url: destLeaf }]);

    const after = await frameTreeAtDepth2(cdpSession);
    expect(after.middleId).toBe(before.middleId);
    expect(after.middleUrl).toBe(middle);
    expect(after.leafId).toBe(before.leafId);
    expect(after.leafUrl).toBe(destLeaf);
    expect(await findDeepestFrame(page).evaluate(() => location.href)).toBe(destLeaf);
  });
}

test("nested leaf frame supports assign, replace, reload, and history back/forward", async ({
  page,
  cdpSession,
}) => {
  const first = leafDoc(OTHER, "first");
  const second = leafDoc(SITE, "second");
  const replaced = leafDoc(OTHER, "replaced");
  const middle = wrapperDoc(first);
  await page.goto(topDoc(middle), LOAD);
  await said(page).toEqual([`${OTHER} first 2`]);
  await waitForLeafLabel(page, "first");

  await cdpSession.send("Page.enable");
  const initial = await frameTreeAtDepth2(cdpSession);

  await runAndWaitStopped(cdpSession, initial.leafId, () =>
    findDeepestFrame(page).evaluate((url: string) => {
      location.assign(url);
    }, second),
  );
  await said(page).toEqual([`${OTHER} first 2`, `${SITE} second 3`]);

  await runAndWaitStopped(cdpSession, initial.leafId, () =>
    findDeepestFrame(page).evaluate((url: string) => {
      location.replace(url);
    }, replaced),
  );
  await said(page).toEqual([`${OTHER} first 2`, `${SITE} second 3`, `${OTHER} replaced 3`]);

  await runAndWaitStopped(cdpSession, initial.leafId, () =>
    findDeepestFrame(page).evaluate(() => {
      location.reload();
    }),
  );
  await said(page).toEqual([
    `${OTHER} first 2`,
    `${SITE} second 3`,
    `${OTHER} replaced 3`,
    `${OTHER} replaced 3`,
  ]);

  await runAndWaitStopped(cdpSession, initial.leafId, () =>
    findDeepestFrame(page).evaluate(() => {
      history.back();
    }),
  );
  await said(page).toEqual([
    `${OTHER} first 2`,
    `${SITE} second 3`,
    `${OTHER} replaced 3`,
    `${OTHER} replaced 3`,
    `${OTHER} first 3`,
  ]);

  await runAndWaitStopped(cdpSession, initial.leafId, () =>
    findDeepestFrame(page).evaluate(() => {
      history.forward();
    }),
  );
  await said(page).toEqual([
    `${OTHER} first 2`,
    `${SITE} second 3`,
    `${OTHER} replaced 3`,
    `${OTHER} replaced 3`,
    `${OTHER} first 3`,
    `${OTHER} replaced 3`,
  ]);

  const finalTree = await frameTreeAtDepth2(cdpSession);
  expect(finalTree.middleId).toBe(initial.middleId);
  expect(finalTree.middleUrl).toBe(middle);
  expect(finalTree.leafId).toBe(initial.leafId);
  expect(finalTree.leafUrl).toBe(replaced);
});

test("nested leaf frame link click navigates only the leaf frame", async ({ page, cdpSession }) => {
  const dest = leafDoc(SITE, "clicked");
  const start = leafDoc(OTHER, "start", dest);
  const middle = wrapperDoc(start);
  await page.goto(topDoc(middle), LOAD);
  await said(page).toEqual([`${OTHER} start 2`]);
  await waitForLeafLabel(page, "start");

  await cdpSession.send("Page.enable");
  const before = await frameTreeAtDepth2(cdpSession);

  await runAndWaitStopped(cdpSession, before.leafId, () =>
    findDeepestFrame(page).evaluate(() => {
      document.querySelector<HTMLAnchorElement>("#go")!.click();
    }),
  );
  await said(page).toEqual([`${OTHER} start 2`, `${SITE} clicked 3`]);

  const after = await frameTreeAtDepth2(cdpSession);
  expect(after.middleId).toBe(before.middleId);
  expect(after.middleUrl).toBe(middle);
  expect(after.leafId).toBe(before.leafId);
  expect(after.leafUrl).toBe(dest);
});

test("depth-3 nested frame navigates itself without disturbing outer or middle frames", async ({
  page,
  cdpSession,
}) => {
  const start = leafDoc(OTHER, "d3-start");
  const dest = leafDoc(SITE, "d3-dest");
  const middle = wrapperDoc(start);
  const outer = wrapperDoc(middle);
  await page.goto(topDoc(outer), LOAD);

  await cdpSession.send("Page.enable");
  const readDepth3 = async () => {
    const { frameTree } = await cdpSession.send("Page.getFrameTree");
    const f1 = frameTree.childFrames?.[0];
    const f2 = f1?.childFrames?.[0];
    const f3 = f2?.childFrames?.[0];
    return {
      outerId: f1?.frame.id ?? "",
      outerUrl: f1?.frame.url ?? "",
      middleId: f2?.frame.id ?? "",
      middleUrl: f2?.frame.url ?? "",
      leafId: f3?.frame.id ?? "",
      leafUrl: f3?.frame.url ?? "",
    };
  };

  await expect.poll(() => readDepth3().then((t) => t.leafUrl), { timeout: 15_000 }).toBe(start);
  await waitForLeafLabel(page, "d3-start");

  const before = await readDepth3();
  await runAndWaitStopped(cdpSession, before.leafId, () =>
    findDeepestFrame(page).evaluate((url: string) => {
      location.href = url;
    }, dest),
  );

  const after = await readDepth3();
  expect(after.outerId).toBe(before.outerId);
  expect(after.outerUrl).toBe(outer);
  expect(after.middleId).toBe(before.middleId);
  expect(after.middleUrl).toBe(middle);
  expect(after.leafId).toBe(before.leafId);
  expect(after.leafUrl).toBe(dest);
  expect(
    await findDeepestFrame(page).evaluate(() => ({
      label: document.getElementById("label")?.textContent ?? "",
      href: location.href,
      historyLength: history.length,
    })),
  ).toEqual({ label: "d3-dest", href: dest, historyLength: 3 });

  await runAndWaitStopped(cdpSession, before.leafId, () =>
    findDeepestFrame(page).evaluate(() => {
      history.back();
    }),
  );
  expect((await readDepth3()).leafUrl).toBe(start);
});

test("cross-origin middle isolate discovers static child iframe and updates it via src", async ({
  page,
  cdpSession,
}) => {
  const inner1 = htmlDoc(OTHER, `<p id="inner">one</p>`);
  const inner2 = htmlDoc(OTHER, `<p id="inner">two</p>`);
  const middle = htmlDoc(
    OTHER,
    `<script>
      onmessage = (event) => {
        if (event.data && event.data.setSrc) {
          document.querySelector("iframe").src = event.data.setSrc;
        }
      };
    </script><iframe src="${escapeAttr(inner1)}" onload="parent.postMessage(this.contentDocument.getElementById('inner').textContent, '*')"></iframe>`,
  );
  const top = htmlDoc(
    SITE,
    `<script>
      __messages = [];
      onmessage = (e) => __messages.push(e.origin + " " + e.data);
    </script><iframe src="${escapeAttr(middle)}"></iframe>`,
  );

  await page.goto(top, LOAD);
  await said(page).toEqual([`${OTHER} one`]);

  await cdpSession.send("Page.enable");
  const before = await frameTreeAtDepth2(cdpSession);
  expect(before.middleUrl).toBe(new URL(middle).href);
  expect(before.leafUrl).toBe(inner1);

  const navigated: Array<{ id: string; url: string }> = [];
  cdpSession.on("Page.frameNavigated", (e) => {
    navigated.push({ id: e.frame.id, url: e.frame.url });
  });

  await page.evaluate((url: string) => {
    document.querySelector("iframe")!.contentWindow!.postMessage({ setSrc: url }, "*");
  }, inner2);

  await said(page).toEqual([`${OTHER} one`, `${OTHER} two`]);
  expect(navigated).toEqual([{ id: before.leafId, url: inner2 }]);

  const after = await frameTreeAtDepth2(cdpSession);
  expect(after.middleId).toBe(before.middleId);
  expect(after.middleUrl).toBe(new URL(middle).href);
  expect(after.leafId).toBe(before.leafId);
  expect(after.leafUrl).toBe(inner2);
});

// The middle frame says whether it can read the document of the frame it embeds.
const probingMiddle = (childUrl: string) =>
  htmlDoc(
    OTHER,
    `<script>
      const say = (frame) => {
        let seen = null;
        try { seen = frame.contentDocument; } catch {}
        parent.postMessage(seen ? "read " + seen.body.textContent.trim() : "blocked", "*");
      };
    </script><iframe src="${escapeAttr(childUrl)}" onload="say(this)"></iframe>`,
  );

const listeningTop = (middleUrl: string) =>
  htmlDoc(
    SITE,
    `<script>
      __messages = [];
      onmessage = (e) => __messages.push(e.origin + " " + e.data);
    </script><iframe src="${escapeAttr(middleUrl)}"></iframe>`,
  );

const secretOfTop = htmlDoc(SITE, "<p>secret</p>");

for (const [name, childUrl, expected] of [
  ["its own origin", htmlDoc(OTHER, "<p>mine</p>"), "read mine"],
  ["the origin of the top page", secretOfTop, "blocked"],
  [
    "its own origin redirecting to that of the top page",
    `${OTHER}/__fixtures/cors-redirect?to=${encodeURIComponent(secretOfTop)}`,
    "blocked",
  ],
  ["a data: URL", "data:text/html,<p>opaque</p>", "blocked"],
] as const) {
  test(`cross-origin middle frame embeds ${name}: ${expected}`, async ({ page }) => {
    await page.goto(listeningTop(probingMiddle(childUrl)), LOAD);
    await said(page).toEqual([`${OTHER} ${expected}`]);
  });
}

test("evaluating in a frame that a child isolate hosts runs in that frame", async ({ page }) => {
  await page.goto(listeningTop(probingMiddle(htmlDoc(OTHER, `<p id="mine">mine</p>`))), LOAD);
  await said(page).toEqual([`${OTHER} read mine`]);
  const text = await findDeepestFrame(page).evaluate(
    () => document.getElementById("mine")?.textContent ?? "wrong document",
  );
  expect(text).toBe("mine");
});
