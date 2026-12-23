// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A script document.write() inserts sits at the parser's insertion point, so CSP3 keeps it on
// parser metadata: 'strict-dynamic' does not admit it and only a nonce or a hash does, while a
// script the page creates and appends still rides the trust of the script that inserted it.
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const ORIGIN = "https://ks.invalid";
const OTHER = "https://ks-other.invalid";
const NONCE = "n0nce";

const scriptUrl = (tag: string): string => `${ORIGIN}/__fixtures/policy-script.js?tag=${tag}`;
const moduleUrl = (file: string): string => `${ORIGIN}/__fixtures/inserted-module/${file}`;
const viaRedirect = (to: string): string =>
  `${ORIGIN}/__fixtures/loud-redirect?to=${encodeURIComponent(to)}`;

const docUrl = (csp: string, body: string): string => {
  const u = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  u.searchParams.set("csp", csp);
  u.searchParams.set("body", body);
  return u.toString();
};

// The writer is inline, so a nonce-only policy admits it. Escaping the literal's `</` keeps the
// written markup from ending the writer's own element, as the parser would read it.
const writer = (markup: string, prelude = ""): string => {
  const literal = JSON.stringify(markup).replaceAll("</", "<\\/");
  return `<script nonce="${NONCE}">${prelude}document.write(${literal});</script>`;
};

const scriptTag = (tag: string, attrs = ""): string =>
  `<script${attrs} src="${scriptUrl(tag)}"></script>`;

// A refused element still reports its failure to the page, so count those alongside the runs.
const COUNT_SCRIPT_ERRORS =
  `window.__ksErrors = 0;` +
  `addEventListener("error", function (e) {` +
  `var t = e.target;` +
  `if (t && String(t.tagName).toUpperCase() === "SCRIPT") window.__ksErrors++;` +
  `}, true);`;

async function ran(page: Page): Promise<string[]> {
  return (await page.evaluate(
    () => (globalThis as { __ksRan?: string[] }).__ksRan ?? [],
  )) as string[];
}

async function scriptErrors(page: Page): Promise<number> {
  return (await page.evaluate(
    () => (globalThis as { __ksErrors?: number }).__ksErrors ?? 0,
  )) as number;
}

async function settle(page: Page): Promise<void> {
  await page.evaluate(() => new Promise((r) => setTimeout(r, 500)));
}

test("'strict-dynamic' admits a written script only by its nonce", async ({ page }) => {
  const body = writer(
    scriptTag("plain") + scriptTag("nonced", ` nonce="${NONCE}"`),
    COUNT_SCRIPT_ERRORS,
  );
  await page.goto(docUrl(`script-src 'nonce-${NONCE}' 'strict-dynamic'`, body), {
    waitUntil: "load",
  });
  await settle(page);
  expect(await ran(page)).toEqual(["nonced"]);
  expect(await scriptErrors(page)).toBe(1);
});

test("'strict-dynamic' drops the host source for a written script", async ({ page }) => {
  const body = writer(scriptTag("same-origin") + scriptTag("nonced", ` nonce="${NONCE}"`));
  await page.goto(docUrl(`script-src ${ORIGIN} 'nonce-${NONCE}' 'strict-dynamic'`, body), {
    waitUntil: "load",
  });
  await settle(page);
  expect(await ran(page)).toEqual(["nonced"]);
});

test("a host source admits a written script without 'strict-dynamic'", async ({ page }) => {
  await page.goto(docUrl(`script-src ${ORIGIN} 'nonce-${NONCE}'`, writer(scriptTag("host"))), {
    waitUntil: "load",
  });
  await settle(page);
  expect(await ran(page)).toEqual(["host"]);
});

test("a created script still rides the trust of the script that inserted it", async ({ page }) => {
  const body =
    `<script nonce="${NONCE}">` +
    `var s = document.createElement("script");` +
    `s.src = ${JSON.stringify(scriptUrl("created"))};` +
    `document.head.appendChild(s);` +
    `</script>`;
  await page.goto(docUrl(`script-src 'nonce-${NONCE}' 'strict-dynamic'`, body), {
    waitUntil: "load",
  });
  await settle(page);
  expect(await ran(page)).toEqual(["created"]);
});

test("a written script's redirect is rechecked as a parser script's", async ({ page }) => {
  const offList = viaRedirect(`${OTHER}/__fixtures/policy-script.js?tag=off-list`);
  const allowed = viaRedirect(scriptUrl("redirected"));
  const body = writer(`<script src="${offList}"></script><script src="${allowed}"></script>`);
  await page.goto(docUrl(`script-src ${ORIGIN} 'nonce-${NONCE}'`, body), { waitUntil: "load" });
  await settle(page);
  expect(await ran(page)).toEqual(["redirected"]);
});

test("a nonce admits a written script wherever its fetch redirects", async ({ page }) => {
  const target = `${OTHER}/__fixtures/policy-script.js?tag=nonced-redirect`;
  const body = writer(`<script nonce="${NONCE}" src="${viaRedirect(target)}"></script>`);
  await page.goto(docUrl(`script-src ${ORIGIN} 'nonce-${NONCE}' 'strict-dynamic'`, body), {
    waitUntil: "load",
  });
  await settle(page);
  expect(await ran(page)).toEqual(["nonced-redirect"]);
});

test("a written inline script needs its nonce", async ({ page }) => {
  const body = writer(
    `<script nonce="${NONCE}">globalThis.__ksRan = ["inline-nonced"];</script>` +
      `<script>globalThis.__ksRan = (globalThis.__ksRan || []).concat(["inline-plain"]);</script>`,
  );
  await page.goto(docUrl(`script-src 'nonce-${NONCE}' 'strict-dynamic'`, body), {
    waitUntil: "load",
  });
  await settle(page);
  expect(await ran(page)).toEqual(["inline-nonced"]);
});

test("'strict-dynamic' admits a written module only by its nonce", async ({ page }) => {
  const body = writer(
    `<script type="module" src="${moduleUrl("throws.js")}"></script>` +
      `<script type="module" nonce="${NONCE}" src="${moduleUrl("tool.js")}"></script>`,
  );
  await page.goto(docUrl(`script-src 'nonce-${NONCE}' 'strict-dynamic'`, body), {
    waitUntil: "load",
  });
  const modules = () =>
    page.evaluate(() =>
      ((globalThis as { __insertedModule?: string[] }).__insertedModule ?? []).slice().sort(),
    );
  await page.waitForFunction(
    () => ((globalThis as { __insertedModule?: string[] }).__insertedModule ?? []).length > 0,
    { timeout: 20_000 },
  );
  await settle(page);
  expect(await modules()).toEqual(["tool"]);
});
