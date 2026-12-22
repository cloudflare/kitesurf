// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fetch.fulfillRequest responses carry the same CORS verdict as network responses, so an
// integrity-pinned classic script and module run when a client fulfills them.
import type { CDPSession, Page } from "@cloudflare/puppeteer";
import { expect, test } from "./harness";

const ORIGIN = "https://ks.invalid";
const BASE = "https://ks-other.invalid/fulfill-integrity";

async function sri(source: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-384", new TextEncoder().encode(source));
  let bin = "";
  for (const byte of new Uint8Array(digest)) bin += String.fromCharCode(byte);
  return `sha384-${btoa(bin)}`;
}

const docUrl = (body: string): string => {
  const url = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  url.searchParams.set("body", body);
  return url.toString();
};

async function runFulfilled(
  page: Page,
  cdp: CDPSession,
  kind: "classic" | "module",
): Promise<{ events: string[]; ran: boolean }> {
  const source = kind === "classic" ? "window.__FULFILLED_CLASSIC = 1;\n" : "window.__FULFILLED_MODULE = 1;\n";
  const url = `${BASE}/${kind}.js`;
  const integrity = await sri(source);
  const marker = kind === "classic" ? "__FULFILLED_CLASSIC" : "__FULFILLED_MODULE";
  const type = kind === "module" ? "module" : "";
  const body = `<script>
    window.__events = [];
    var s = document.createElement("script");
    ${type ? `s.type = ${JSON.stringify(type)};` : ""}
    s.src = ${JSON.stringify(url)};
    s.integrity = ${JSON.stringify(integrity)};
    s.crossOrigin = "anonymous";
    s.addEventListener("load", function () {
      window.__events.push("load:" + Boolean(window[${JSON.stringify(marker)}]));
    });
    s.addEventListener("error", function () { window.__events.push("error"); });
    document.head.appendChild(s);
  </script>`;

  cdp.on("Fetch.requestPaused", (event) => {
    const paused = event as { requestId: string; request: { url: string } };
    if (paused.request.url !== url) return;
    void cdp.send("Fetch.fulfillRequest", {
      requestId: paused.requestId,
      responseCode: 200,
      responseHeaders: [
        { name: "content-type", value: "text/javascript" },
        { name: "access-control-allow-origin", value: ORIGIN },
      ],
      body: btoa(source),
    });
  });
  await cdp.send("Fetch.enable", {
    patterns: [{ urlPattern: "https://ks-other.invalid/fulfill-integrity/*" }],
  });
  try {
    await page.goto(docUrl(body), { waitUntil: "load" });
    await page.waitForFunction(
      () => ((globalThis as { __events?: string[] }).__events ?? []).length >= 1,
      { timeout: 15_000 },
    );
    const events = (await page.evaluate(
      () => (globalThis as { __events?: string[] }).__events ?? [],
    )) as string[];
    const ran = await page.evaluate(
      (key: string) => Boolean(Reflect.get(globalThis, key)),
      marker,
    );
    return { events, ran };
  } finally {
    await cdp.send("Fetch.disable");
  }
}

test("a fulfilled classic script with an integrity pin runs", async ({ page, cdpSession }) => {
  expect(await runFulfilled(page, cdpSession, "classic")).toEqual({
    events: ["load:true"],
    ran: true,
  });
}, 60_000);

test("a fulfilled module with an integrity pin runs", async ({ page, cdpSession }) => {
  expect(await runFulfilled(page, cdpSession, "module")).toEqual({
    events: ["load:true"],
    ran: true,
  });
}, 60_000);
