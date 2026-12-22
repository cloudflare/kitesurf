// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const SITE = "https://ks.invalid";
const OTHER = "https://ks-other.invalid";
const LOAD = { waitUntil: "load", timeout: 15_000 } as const;

type FramePage = typeof globalThis & { __messages: string[]; __loads: number };

const doc = (origin: string, script: string) =>
  `${origin}/__fixtures/policy-doc.html?body=${encodeURIComponent(`<script>${script}</script>`)}`;

const arrived = (origin: string) => doc(origin, `parent.postMessage("arrived", "*")`);

// A page with one frame. It keeps what the frame's documents say, with their origin, and counts
// the load events of the iframe.
const framing = (child: string) =>
  `${SITE}/__fixtures/policy-doc.html?body=${encodeURIComponent(
    `<script>
      __messages = [];
      __loads = 0;
      onmessage = (event) => __messages.push(event.origin + " " + event.data);
    </script><iframe src="${child}" onload="__loads++"></iframe>`,
  )}`;

const messages = (page: Page) => page.evaluate(() => (globalThis as FramePage).__messages);
const said = (page: Page) => expect.poll(() => messages(page), { timeout: 15_000 });

const tellFrame = (page: Page, message: string) =>
  page.evaluate((data: string) => {
    (globalThis as FramePage).__loads = 0;
    document.querySelector("iframe")!.contentWindow!.postMessage(data, "*");
  }, message);

const LISTENS = `
  parent.postMessage("ready", "*");
  onmessage = (event) => {
    if (event.data === "reload") location.reload();
    else location.href = event.data;
  };
`;

for (const origin of [OTHER, SITE]) {
  test(`a frame's script takes it to a document of ${origin}`, async ({ page, cdpSession }) => {
    await page.goto(framing(doc(OTHER, LISTENS)), LOAD);
    await said(page).toEqual([`${OTHER} ready`]);
    await cdpSession.send("Page.enable");
    const navigated: string[] = [];
    cdpSession.on("Page.frameNavigated", (e) => navigated.push(e.frame.url));

    await tellFrame(page, arrived(origin));
    await said(page).toEqual([`${OTHER} ready`, `${origin} arrived`]);
    await expect
      .poll(() => page.evaluate(() => (globalThis as FramePage).__loads), { timeout: 15_000 })
      .toBe(1);
    expect(navigated).toEqual([arrived(origin)]);
    const readable = await page.evaluate(() => {
      const { contentDocument, contentWindow } = document.querySelector("iframe")!;
      return [contentDocument, String(contentWindow!.location)];
    });
    expect(readable).toEqual([null, ""]);
  });
}

test("a frame that redirects while it loads ends at the other document", async ({ page }) => {
  await page.goto(framing(doc(OTHER, `location.href = ${JSON.stringify(arrived(OTHER))}`)), LOAD);
  await said(page).toEqual([`${OTHER} arrived`]);
});

test("a frame's script can reload it, and a loop of reloads stops", async ({ page }) => {
  await page.goto(framing(doc(OTHER, LISTENS)), LOAD);
  await said(page).toEqual([`${OTHER} ready`]);
  await tellFrame(page, "reload");
  await said(page).toEqual([`${OTHER} ready`, `${OTHER} ready`]);

  const loops = `parent.postMessage("again", "*"); onload = () => location.reload();`;
  await page.goto(framing(doc(OTHER, loops)), LOAD);
  await said(page).toHaveLength(4);
  await new Promise((resolve) => setTimeout(resolve, 1_500));
  expect(await messages(page)).toHaveLength(4);
});
