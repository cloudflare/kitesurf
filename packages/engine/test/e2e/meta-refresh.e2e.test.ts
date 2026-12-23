// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, test } from "./harness";

const TARGET = "https://ks.invalid/__fixtures/keyboard.html";
const RELATIVE = "https://ks.invalid/__fixtures/meta-refresh?case=relative";
const BASE_QUOTED = "https://ks.invalid/__fixtures/meta-refresh/nested/page";
const FIRST_WINS = "https://ks.invalid/__fixtures/meta-refresh?case=first-wins";
const SELF_LOOP = "https://ks.invalid/__fixtures/meta-refresh?case=self-loop";
const IGNORED = "https://ks.invalid/__fixtures/meta-refresh?case=ignored";
const DYNAMIC = "https://ks.invalid/__fixtures/meta-refresh?case=dynamic";

type MetaRefreshTestGlobal = typeof globalThis & { __ks_meta_js?: number };

test("meta refresh navigates to relative, base-relative, and first valid targets", async ({
  page,
}) => {
  const cases: ReadonlyArray<readonly [string, string]> = [
    [RELATIVE, `${TARGET}?from=relative`],
    [BASE_QUOTED, `${TARGET}?from=base`],
    [FIRST_WINS, `${TARGET}?from=first`],
    [DYNAMIC, `${TARGET}?from=dynamic`],
  ];
  for (const [startUrl, expectedUrl] of cases) {
    await page.goto(startUrl, { waitUntil: "domcontentloaded" }).catch(() => {});
    await page
      .waitForFunction(
        (want: string) => location.href === want && !!document.querySelector("#i"),
        { timeout: 15_000 },
        expectedUrl,
      )
      .catch(() => {});
    const landed = await page.evaluate(() => ({
      url: location.href,
      hasInput: !!document.querySelector("#i"),
      h1: document.querySelector("h1")?.textContent?.trim() ?? "",
    }));
    expect(landed, `refresh from ${startUrl}`).toEqual({
      url: expectedUrl,
      hasInput: true,
      h1: "keyboard",
    });
  }
}, 120_000);

test("meta refresh self-reload loop is capped and leaves the last document live", async ({
  page,
  cdpSession: cdp,
}) => {
  await cdp.send("Network.enable");
  let documentLoads = 0;
  cdp.on("Network.requestWillBeSent", (e) => {
    const ev = e as { request: { url: string }; type?: string };
    if (ev.type === "Document" && ev.request.url === SELF_LOOP) documentLoads++;
  });

  await page.goto(SELF_LOOP, { waitUntil: "domcontentloaded" }).catch(() => {});

  let stableFor = 0;
  let last = -1;
  for (let waited = 0; waited < 60_000 && stableFor < 5_000; waited += 500) {
    await new Promise((r) => setTimeout(r, 500));
    stableFor = documentLoads === last ? stableFor + 500 : 0;
    last = documentLoads;
  }

  expect(documentLoads).toBe(4);
  expect(await page.evaluate(() => document.querySelector("#hdr")?.textContent ?? "")).toBe(
    "meta-refresh-loop",
  );
}, 120_000);

test("malformed, non-refresh, and unsafe-scheme meta tags are ignored", async ({
  page,
  cdpSession: cdp,
}) => {
  await cdp.send("Network.enable");
  let documentLoads = 0;
  cdp.on("Network.requestWillBeSent", (e) => {
    const ev = e as { type?: string };
    if (ev.type === "Document") documentLoads++;
  });

  await page.goto(IGNORED, { waitUntil: "load" });
  await new Promise((r) => setTimeout(r, 500));

  const state = await page.evaluate(() => ({
    url: location.href,
    hdr: document.querySelector("#hdr")?.textContent ?? "",
    ranJs: (globalThis as MetaRefreshTestGlobal).__ks_meta_js ?? null,
  }));
  expect(documentLoads).toBe(1);
  expect(state).toEqual({
    url: IGNORED,
    hdr: "stayed",
    ranJs: null,
  });
}, 120_000);
