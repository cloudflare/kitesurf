// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { CDPSession, Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const SITE = "https://ks.invalid";
const OTHER = "https://ks-other.invalid";
const LOAD = { waitUntil: "load", timeout: 15_000 } as const;

type TopGlobals = typeof globalThis & { __messages: string[]; __leafLoads: number };

const escapeAttr = (value: string) =>
  value.replace(/&/g, "&amp;").replace(/"/g, "&quot;").replace(/</g, "&lt;").replace(/>/g, "&gt;");

const htmlDoc = (origin: string, body: string) =>
  `${origin}/__fixtures/policy-doc.html?body=${encodeURIComponent(body)}`;

const scriptDoc = (origin: string, script: string) => htmlDoc(origin, `<script>${script}</script>`);

// A leaf document that announces its label + history.length and executes navigation commands.
const LEAF_SCRIPT = `
  parent.postMessage(document.getElementById("label").textContent + " " + history.length, "*");
  onmessage = ({ data }) => {
    if (data.by === "href") location.href = data.to;
    else if (data.by === "assign") location.assign(data.to);
    else if (data.by === "replace") location.replace(data.to);
    else if (data.by === "reload") location.reload();
    else if (data.by === "back") history.back();
    else if (data.by === "forward") history.forward();
    else if (data.by === "click") document.getElementById("go").click();
  };
`;

const leafDoc = (origin: string, label: string, linkHref?: string) => {
  const link = linkHref ? `<a id="go" href="${escapeAttr(linkHref)}">go</a>` : "";
  return htmlDoc(origin, `<p id="label">${label}</p>${link}<script>${LEAF_SCRIPT}</script>`);
};

const arrivedDoc = (origin: string, label = "arrived") =>
  scriptDoc(origin, `parent.postMessage("${label} " + history.length, "*")`);

const plainArrivedDoc = (origin: string, label: string) =>
  scriptDoc(origin, `parent.postMessage("${label}", "*")`);

// Middle frame relays commands down to its inner iframe and forwards leaf messages and loads up.
const middleDoc = (origin: string, leafUrl: string) =>
  htmlDoc(
    origin,
    `<script>
      onmessage = (event) => {
        const inner = document.querySelector("iframe");
        if (event.data && event.data.cmd === "toLeaf") {
          inner.contentWindow.postMessage(event.data.payload, "*");
        } else if (event.data && event.data.cmd === "setSrc") {
          inner.src = event.data.url;
        } else if (event.data && event.data.cmd === "setLocation") {
          inner.contentWindow.location.href = event.data.url;
        } else if (typeof event.data === "string") {
          parent.postMessage({ type: "msg", text: event.origin + " " + event.data }, "*");
        }
      };
    </script><iframe src="${escapeAttr(leafUrl)}" onload="parent.postMessage({ type: 'load' }, '*')"></iframe>`,
  );

const topDoc = (middleUrl: string) =>
  htmlDoc(
    SITE,
    `<script>
      __messages = [];
      __leafLoads = 0;
      onmessage = (event) => {
        if (event.data && event.data.type === "msg") __messages.push(event.data.text);
        else if (event.data && event.data.type === "load") __leafLoads++;
      };
    </script><iframe src="${escapeAttr(middleUrl)}"></iframe>`,
  );

const messages = (page: Page) => page.evaluate(() => (globalThis as TopGlobals).__messages);
const said = (page: Page) => expect.poll(() => messages(page), { timeout: 15_000 });
const leafLoads = (page: Page) =>
  expect.poll(() => page.evaluate(() => (globalThis as TopGlobals).__leafLoads), {
    timeout: 15_000,
  });

const postToMiddle = (page: Page, message: Record<string, unknown>) =>
  page.evaluate((data: Record<string, unknown>) => {
    (globalThis as TopGlobals).__leafLoads = 0;
    document.querySelector("iframe")!.contentWindow!.postMessage(data, "*");
  }, message);

const frameUrls = async (cdp: CDPSession) => {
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

for (const [middleOrigin, leafOrigin, destOrigin] of [
  [OTHER, OTHER, SITE],
  [OTHER, SITE, OTHER],
  [SITE, OTHER, SITE],
  [SITE, SITE, OTHER],
] as const) {
  test(`nested frame (${middleOrigin} -> ${leafOrigin}) navigates itself to ${destOrigin}`, async ({
    page,
    cdpSession,
  }) => {
    const startLeaf = leafDoc(leafOrigin, "start");
    const destLeaf = arrivedDoc(destOrigin);
    const middle = middleDoc(middleOrigin, startLeaf);
    await page.goto(topDoc(middle), LOAD);
    await said(page).toEqual([`${leafOrigin} start 1`]);

    const before = await frameUrls(cdpSession);
    expect(before.middleUrl).toBe(middle);
    expect(before.leafUrl).toBe(startLeaf);

    await cdpSession.send("Page.enable");
    const navigated: Array<{ id: string; url: string }> = [];
    cdpSession.on("Page.frameNavigated", (e) => {
      navigated.push({ id: e.frame.id, url: e.frame.url });
    });

    await postToMiddle(page, { cmd: "toLeaf", payload: { by: "href", to: destLeaf } });
    await said(page).toEqual([`${leafOrigin} start 1`, `${destOrigin} arrived 2`]);
    await leafLoads(page).toBe(1);

    const after = await frameUrls(cdpSession);
    expect(after.middleId).toBe(before.middleId);
    expect(after.middleUrl).toBe(middle);
    expect(after.leafId).toBe(before.leafId);
    expect(after.leafUrl).toBe(destLeaf);
    expect(navigated).toEqual([{ id: before.leafId, url: destLeaf }]);
  });
}

test("nested frame supports assign, replace, reload, and history traversal", async ({
  page,
  cdpSession,
}) => {
  const one = leafDoc(OTHER, "one");
  const two = leafDoc(SITE, "two");
  const three = leafDoc(OTHER, "three");
  const middle = middleDoc(OTHER, one);

  await page.goto(topDoc(middle), LOAD);
  await said(page).toEqual([`${OTHER} one 1`]);

  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "assign", to: two } });
  await said(page).toEqual([`${OTHER} one 1`, `${SITE} two 2`]);
  await expect.poll(() => frameUrls(cdpSession).then((f) => f.leafUrl), { timeout: 15_000 }).toBe(
    two,
  );

  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "back" } });
  await said(page).toEqual([`${OTHER} one 1`, `${SITE} two 2`, `${OTHER} one 2`]);
  expect((await frameUrls(cdpSession)).leafUrl).toBe(one);

  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "forward" } });
  await said(page).toEqual([
    `${OTHER} one 1`,
    `${SITE} two 2`,
    `${OTHER} one 2`,
    `${SITE} two 2`,
  ]);
  expect((await frameUrls(cdpSession)).leafUrl).toBe(two);

  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "replace", to: three } });
  await said(page).toEqual([
    `${OTHER} one 1`,
    `${SITE} two 2`,
    `${OTHER} one 2`,
    `${SITE} two 2`,
    `${OTHER} three 2`,
  ]);
  expect((await frameUrls(cdpSession)).leafUrl).toBe(three);

  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "reload" } });
  await said(page).toEqual([
    `${OTHER} one 1`,
    `${SITE} two 2`,
    `${OTHER} one 2`,
    `${SITE} two 2`,
    `${OTHER} three 2`,
    `${OTHER} three 2`,
  ]);
  await leafLoads(page).toBe(1);
  expect((await frameUrls(cdpSession)).leafUrl).toBe(three);
  expect((await frameUrls(cdpSession)).middleUrl).toBe(middle);

  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "back" } });
  await expect.poll(() => frameUrls(cdpSession).then((f) => f.leafUrl), { timeout: 15_000 }).toBe(
    one,
  );
  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "forward" } });
  await expect.poll(() => frameUrls(cdpSession).then((f) => f.leafUrl), { timeout: 15_000 }).toBe(
    three,
  );
});

test("nested frame navigates itself via link click", async ({ page, cdpSession }) => {
  const dest = arrivedDoc(SITE, "clicked");
  const start = leafDoc(OTHER, "with-link", dest);
  const middle = middleDoc(OTHER, start);

  await page.goto(topDoc(middle), LOAD);
  await said(page).toEqual([`${OTHER} with-link 1`]);

  await postToMiddle(page, { cmd: "toLeaf", payload: { by: "click" } });
  await said(page).toEqual([`${OTHER} with-link 1`, `${SITE} clicked 2`]);
  await leafLoads(page).toBe(1);
  expect(await frameUrls(cdpSession)).toMatchObject({ middleUrl: middle, leafUrl: dest });
});

test("middle frame can navigate its nested child via src and contentWindow.location", async ({
  page,
  cdpSession,
}) => {
  const start = leafDoc(OTHER, "initial");
  const viaSrc = plainArrivedDoc(SITE, "via-src");
  const viaLoc = plainArrivedDoc(OTHER, "via-loc");
  const middle = middleDoc(OTHER, start);

  await page.goto(topDoc(middle), LOAD);
  await said(page).toEqual([`${OTHER} initial 1`]);

  await postToMiddle(page, { cmd: "setSrc", url: viaSrc });
  await said(page).toEqual([`${OTHER} initial 1`, `${SITE} via-src`]);
  expect((await frameUrls(cdpSession)).leafUrl).toBe(viaSrc);

  await postToMiddle(page, { cmd: "setLocation", url: viaLoc });
  await said(page).toEqual([`${OTHER} initial 1`, `${SITE} via-src`, `${OTHER} via-loc`]);
  expect((await frameUrls(cdpSession)).leafUrl).toBe(viaLoc);
});
