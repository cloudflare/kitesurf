// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// A document's own `Content-Security-Policy: sandbox` directive restricts it the way an iframe's
// sandbox attribute restricts a child: without allow-scripts it runs nothing, and without
// allow-same-origin its origin is opaque, closing its cookies and web storage. Only the enforcing
// HTTP header counts, and a later navigation carrying none is unrestricted again.
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const ORIGIN = "https://ks.invalid";

const docUrl = (params: Record<string, string>): string => {
  const u = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  for (const [k, v] of Object.entries(params)) u.searchParams.set(k, v);
  return u.toString();
};

const RAN_PUSH = "(globalThis.__ksRan = globalThis.__ksRan || []).push";
const inline = (tag: string): string => `<script>${RAN_PUSH}(${JSON.stringify(tag)})</script>`;
const EXTERNAL = `<script src="/__fixtures/policy-script.js?tag=external"></script>`;
const SCRIPTS = inline("inline") + EXTERNAL;

const UNRESTRICTED = {
  ran: ["inline", "external"],
  windowOrigin: ORIGIN,
  selfOrigin: ORIGIN,
  locationOrigin: ORIGIN,
  cookieRead: "",
  cookieWrite: "ok",
  cookieRoundTrip: "probe=1",
  localStorage: "1",
  sessionStorage: "1",
};

interface Probe {
  ran: string[];
  windowOrigin: string;
  selfOrigin: string;
  locationOrigin: string;
  cookieRead: string;
  cookieWrite: string;
  cookieRoundTrip: string;
  localStorage: string;
  sessionStorage: string;
}

// Everything the sandbox decides, read from the page rather than from a script it runs: a
// document without allow-scripts must report the same way as one that simply chose not to run.
async function probe(page: Page): Promise<Probe> {
  return (await page.evaluate(() => {
    const attempt = (read: () => string): string => {
      try {
        return read();
      } catch (e) {
        return (e as { name?: string }).name ?? "threw";
      }
    };
    return {
      ran: (globalThis as { __ksRan?: string[] }).__ksRan ?? [],
      windowOrigin: window.origin,
      selfOrigin: self.origin,
      locationOrigin: location.origin,
      cookieRead: attempt(() => document.cookie),
      cookieWrite: attempt(() => {
        document.cookie = "probe=1; path=/";
        return "ok";
      }),
      cookieRoundTrip: attempt(() => document.cookie),
      localStorage: attempt(() => {
        localStorage.setItem("probe", "1");
        return localStorage.getItem("probe") ?? "";
      }),
      sessionStorage: attempt(() => {
        sessionStorage.setItem("probe", "1");
        return sessionStorage.getItem("probe") ?? "";
      }),
    };
  })) as Probe;
}

test("CSP sandbox blocks scripts, cookies, and storage with opaque origin", async ({ page }) => {
  await page.goto(docUrl({ csp: "sandbox", body: SCRIPTS }), { waitUntil: "load" });
  expect(await probe(page)).toEqual({
    ran: [],
    windowOrigin: "null",
    selfOrigin: "null",
    locationOrigin: "null",
    cookieRead: "SecurityError",
    cookieWrite: "SecurityError",
    cookieRoundTrip: "SecurityError",
    localStorage: "SecurityError",
    sessionStorage: "SecurityError",
  });
}, 60_000);

test("CSP sandbox allow-scripts: scripts run, but the origin stays opaque", async ({ page }) => {
  await page.goto(docUrl({ csp: "sandbox allow-scripts", body: SCRIPTS }), {
    waitUntil: "load",
  });
  expect(await probe(page)).toEqual({
    ran: ["inline", "external"],
    windowOrigin: "null",
    selfOrigin: "null",
    locationOrigin: "null",
    cookieRead: "SecurityError",
    cookieWrite: "SecurityError",
    cookieRoundTrip: "SecurityError",
    localStorage: "SecurityError",
    sessionStorage: "SecurityError",
  });
}, 60_000);

test("CSP sandbox allow-scripts allow-same-origin keeps origin and storage", async ({ page }) => {
  await page.goto(docUrl({ csp: "sandbox allow-scripts allow-same-origin", body: SCRIPTS }), {
    waitUntil: "load",
  });
  expect(await probe(page)).toEqual(UNRESTRICTED);
}, 60_000);

test("a later navigation without sandbox restores scripts, origin, and storage", async ({
  page,
}) => {
  await page.goto(docUrl({ csp: "sandbox", body: SCRIPTS }), { waitUntil: "load" });
  expect(await probe(page)).toMatchObject({
    ran: [],
    windowOrigin: "null",
    localStorage: "SecurityError",
  });

  await page.goto(docUrl({ body: SCRIPTS }), { waitUntil: "load" });
  expect(await probe(page)).toEqual(UNRESTRICTED);
}, 120_000);

test("a sandbox delivered by <meta> or report-only is not enforced", async ({ page }) => {
  const meta = `<meta http-equiv="Content-Security-Policy" content="sandbox">` + inline("inline");
  await page.goto(docUrl({ body: meta }), { waitUntil: "load" });
  expect(await probe(page)).toMatchObject({
    ran: ["inline"],
    windowOrigin: ORIGIN,
    cookieWrite: "ok",
    localStorage: "1",
  });

  await page.goto(docUrl({ cspReportOnly: "sandbox", body: inline("inline") }), {
    waitUntil: "load",
  });
  expect(await probe(page)).toMatchObject({
    ran: ["inline"],
    windowOrigin: ORIGIN,
    localStorage: "1",
  });
}, 120_000);
