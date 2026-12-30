// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parser-inserted <script defer> classic scripts and non-async <script type="module"> scripts
// share one post-parse queue and execute in document order before DOMContentLoaded.

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const ORIGIN = "https://ks.invalid";

const dataJs = (source: string): string => `data:text/javascript,${encodeURIComponent(source)}`;

const docUrl = (body: string): string => {
  const url = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  url.searchParams.set("body", body);
  return url.toString();
};

const scriptUrl = (tag: string): string => {
  const url = new URL(`${ORIGIN}/__fixtures/policy-script.js`);
  url.searchParams.set("tag", tag);
  return url.toString();
};

async function waitForWindowLoad(page: Page): Promise<string[]> {
  await page.waitForFunction(
    () => ((globalThis as { __log?: string[] }).__log ?? []).includes("window-load"),
    { timeout: 20_000 },
  );
  return (await page.evaluate(() => (globalThis as { __log?: string[] }).__log ?? [])) as string[];
}

const RECORDER = `<script>
window.__log = [];
document.addEventListener("DOMContentLoaded", function () { __log.push("dcl"); });
window.addEventListener("load", function () { __log.push("window-load"); });
</script>`;

test("module followed by defer runs module first, then defer, then DOMContentLoaded", async ({
  page,
}) => {
  const bootModule = dataJs(
    'window.__boot = { ready: () => "ok" };' +
      'window.__log.push("module:" + (document.currentScript === null));',
  );
  const bridgeDefer = dataJs(
    'window.__log.push("defer:" + window.__boot.ready() + ":" + ' +
      "(document.currentScript && document.currentScript.id));",
  );
  const body =
    RECORDER +
    `<script id="boot" type="module" src="${bootModule}"></script>` +
    `<script id="bridge" defer src="${bridgeDefer}" onload="__log.push('onload:bridge')"></script>`;

  await page.goto(docUrl(body), { waitUntil: "load" });
  expect(await waitForWindowLoad(page)).toEqual([
    "module:true",
    "defer:ok:bridge",
    "onload:bridge",
    "dcl",
    "window-load",
  ]);
}, 60_000);

test("interleaved defer and module scripts run in exact document order", async ({ page }) => {
  const d1 = dataJs(
    'window.__log.push("d1:" + (document.currentScript && document.currentScript.id));',
  );
  const m1 = dataJs('window.__log.push("m1:" + (document.currentScript === null));');
  const d2 = dataJs(
    'window.__log.push("d2:" + (document.currentScript && document.currentScript.id));',
  );
  const m2 = 'window.__log.push("m2:" + (document.currentScript === null));';
  const d3 = dataJs(
    'window.__log.push("d3:" + (document.currentScript && document.currentScript.id));',
  );
  const body =
    RECORDER +
    `<script id="d1" defer src="${d1}" onload="__log.push('onload:d1')"></script>` +
    `<script id="m1" type="module" src="${m1}"></script>` +
    `<script id="d2" defer src="${d2}" onload="__log.push('onload:d2')"></script>` +
    `<script id="m2" type="module">${m2}</script>` +
    `<script id="d3" defer src="${d3}" onload="__log.push('onload:d3')"></script>`;

  await page.goto(docUrl(body), { waitUntil: "load" });
  expect(await waitForWindowLoad(page)).toEqual([
    "d1:d1",
    "onload:d1",
    "m1:true",
    "d2:d2",
    "onload:d2",
    "m2:true",
    "d3:d3",
    "onload:d3",
    "dcl",
    "window-load",
  ]);
}, 60_000);

test("parser-blocking classic scripts still run before both defer and module scripts", async ({
  page,
}) => {
  const r1Onload = "__log.push('onload:r1:' + __ksRan.join(','))";
  const d1Onload = "__log.push('onload:d1:' + __ksRan.join(','))";
  const body =
    RECORDER +
    `<script>__log.push("inline-1");</script>` +
    `<script id="m1" type="module">__log.push("m1");</script>` +
    `<script id="r1" src="${scriptUrl("r1")}" onload="${r1Onload}"></script>` +
    `<script id="d1" defer src="${scriptUrl("d1")}" onload="${d1Onload}"></script>` +
    `<script>__log.push("inline-2");</script>` +
    `<script id="m2" type="module">__log.push("m2");</script>`;

  await page.goto(docUrl(body), { waitUntil: "load" });
  expect(await waitForWindowLoad(page)).toEqual([
    "inline-1",
    "onload:r1:r1",
    "inline-2",
    "m1",
    "onload:d1:r1,d1",
    "m2",
    "dcl",
    "window-load",
  ]);
}, 60_000);

test("failed module and defer scripts fire error in document order", async ({ page }) => {
  const dAfterBadMod = dataJs('window.__log.push("d-after-bad-mod");');
  const body =
    RECORDER +
    `<script id="bad-mod" type="module" src="${ORIGIN}/__fixtures/no-such-module.js"` +
    ` onload="__log.push('onload:bad-mod')" onerror="__log.push('onerror:bad-mod')"></script>` +
    `<script id="d-ok" defer src="${dAfterBadMod}" onload="__log.push('onload:d-ok')"></script>` +
    `<script id="bad-defer" defer src="${ORIGIN}/__fixtures/no-such-defer.js"` +
    ` onload="__log.push('onload:bad-defer')" onerror="__log.push('onerror:bad-defer')"></script>` +
    `<script id="m-ok" type="module">__log.push("m-after-bad-defer");</script>`;

  await page.goto(docUrl(body), { waitUntil: "load" });
  expect(await waitForWindowLoad(page)).toEqual([
    "onerror:bad-mod",
    "d-after-bad-mod",
    "onload:d-ok",
    "onerror:bad-defer",
    "m-after-bad-defer",
    "dcl",
    "window-load",
  ]);
}, 60_000);
