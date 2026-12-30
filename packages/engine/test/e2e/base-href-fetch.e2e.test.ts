// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";
import { setContent } from "./set-content";

const ORIGIN = "https://ks.invalid";
const CROSS_ORIGIN = "https://ks-other.invalid";
const DEEPER_BASE = `<base href="/__fixtures/nested/deeper/">`;

const docUrl = (body: string): string => {
  const u = new URL(`${ORIGIN}/__fixtures/policy-doc.html`);
  u.searchParams.set("body", body);
  return u.toString();
};

function recordRequests(page: Page): string[] {
  const urls: string[] = [];
  page.on("request", (request) => {
    urls.push(request.url());
  });
  return urls;
}

test("new Request and fetch resolve relative URLs against <base href>", async ({ page }) => {
  const requests = recordRequests(page);
  await page.goto(docUrl(DEEPER_BASE), { waitUntil: "load" });

  const observed = await page.evaluate(async () => {
    const req = new Request("../../echo-headers.json");
    const direct = await fetch("../../echo-headers.json");
    const fromRequest = await fetch(req);

    const base = document.querySelector("base");
    base?.setAttribute("href", "/__fixtures/nested/");
    const reqAfter = new Request("../echo-headers.json?after=1");
    const directAfter = await fetch("../echo-headers.json?after=2");

    return {
      reqUrl: req.url,
      directStatus: direct.status,
      directUrl: direct.url,
      directType: direct.type,
      fromRequestStatus: fromRequest.status,
      fromRequestUrl: fromRequest.url,
      reqAfterUrl: reqAfter.url,
      directAfterStatus: directAfter.status,
      directAfterUrl: directAfter.url,
    };
  });

  expect(observed).toEqual({
    reqUrl: `${ORIGIN}/__fixtures/echo-headers.json`,
    directStatus: 200,
    directUrl: `${ORIGIN}/__fixtures/echo-headers.json`,
    directType: "basic",
    fromRequestStatus: 200,
    fromRequestUrl: `${ORIGIN}/__fixtures/echo-headers.json`,
    reqAfterUrl: `${ORIGIN}/__fixtures/echo-headers.json?after=1`,
    directAfterStatus: 200,
    directAfterUrl: `${ORIGIN}/__fixtures/echo-headers.json?after=2`,
  });
  expect(requests).toContain(`${ORIGIN}/__fixtures/echo-headers.json`);
  expect(requests).toContain(`${ORIGIN}/__fixtures/echo-headers.json?after=2`);
  expect(requests).not.toContain(`${ORIGIN}/echo-headers.json`);
});

test("new Request rejects relative URLs when <base href> carries credentials", async ({ page }) => {
  await page.goto(docUrl(`<base href="https://user:pass@ks.invalid/__fixtures/">`), {
    waitUntil: "load",
  });

  const error = await page.evaluate(() => {
    try {
      new Request("echo-headers.json");
      return null;
    } catch (err) {
      return err instanceof Error ? err.name : String(err);
    }
  });

  expect(error).toBe("TypeError");
});

test("runtime-inserted classic and module scripts resolve against <base href>", async ({
  page,
}) => {
  const requests = recordRequests(page);
  await page.goto(docUrl(DEEPER_BASE), { waitUntil: "load" });

  const observed = await page.evaluate(async () => {
    const loadScript = (src: string, type?: string): Promise<string> =>
      new Promise((resolve) => {
        const script = document.createElement("script");
        if (type) script.type = type;
        script.src = src;
        script.addEventListener("load", () => resolve("load"));
        script.addEventListener("error", () => resolve("error"));
        document.head.appendChild(script);
      });

    const classicEvent = await loadScript("../../policy-script.js?tag=base-classic");
    const moduleEvent = await loadScript("../../inserted-module/tool.js", "module");

    type KsImport = (spec: string) => Promise<{ label?: string }>;
    const ksImport = Reflect.get(globalThis, "__ks_import") as KsImport | undefined;
    const depModule = ksImport ? await ksImport("../../inserted-module/dep.js") : null;

    return {
      classicEvent,
      moduleEvent,
      classicRan: Reflect.get(globalThis, "__ksRan") ?? [],
      moduleRan: Reflect.get(globalThis, "__insertedModule") ?? [],
      depLabel: depModule?.label ?? null,
    };
  });

  expect(observed).toEqual({
    classicEvent: "load",
    moduleEvent: "load",
    classicRan: ["base-classic"],
    moduleRan: ["tool"],
    depLabel: "from-dep",
  });
  expect(requests).toContain(`${ORIGIN}/__fixtures/policy-script.js?tag=base-classic`);
  expect(requests).toContain(`${ORIGIN}/__fixtures/inserted-module/tool.js`);
  expect(requests).toContain(`${ORIGIN}/__fixtures/inserted-module/dep.js`);
  expect(requests).not.toContain(`${ORIGIN}/policy-script.js?tag=base-classic`);
}, 60_000);

test("cross-origin <base href> resolves URLs without altering document origin checks", async ({
  page,
}) => {
  await page.goto(docUrl(`<base href="${CROSS_ORIGIN}/__fixtures/">`), { waitUntil: "load" });

  const observed = await page.evaluate(async () => {
    const requestUrl = new Request("echo-headers.json").url;

    const corsResponse = await fetch("echo-headers.json");
    const echoedHeaders = (await corsResponse.json()) as Record<string, string>;

    const sameOriginOutcome = await fetch("echo-headers.json", { mode: "same-origin" }).then(
      () => "resolved",
      (err) => (err instanceof Error ? err.name : String(err)),
    );

    const blockedCorsOutcome = await fetch("no-acao-secret.json").then(
      () => "resolved",
      (err) => (err instanceof Error ? err.name : String(err)),
    );

    const noCorsResponse = await fetch("no-acao-secret.json", { mode: "no-cors" });
    const noCorsBody = await noCorsResponse.text();

    return {
      requestUrl,
      corsUrl: corsResponse.url,
      corsType: corsResponse.type,
      sentOrigin: echoedHeaders.origin ?? "",
      sameOriginOutcome,
      blockedCorsOutcome,
      noCorsType: noCorsResponse.type,
      noCorsStatus: noCorsResponse.status,
      noCorsBody,
    };
  });

  expect(observed).toEqual({
    requestUrl: `${CROSS_ORIGIN}/__fixtures/echo-headers.json`,
    corsUrl: `${CROSS_ORIGIN}/__fixtures/echo-headers.json`,
    corsType: "cors",
    sentOrigin: ORIGIN,
    sameOriginOutcome: "TypeError",
    blockedCorsOutcome: "TypeError",
    noCorsType: "opaque",
    noCorsStatus: 0,
    noCorsBody: "",
  });
}, 60_000);

test("navigator.sendBeacon resolves relative URLs against <base href>", async ({ page }) => {
  await setContent(page, `<base href="${ORIGIN}/__fixtures/"><p>beacon</p>`);
  const withBase = await page.evaluate(() => {
    try {
      return { returned: navigator.sendBeacon("beacon", "ok"), error: null };
    } catch (err) {
      return { returned: false, error: err instanceof Error ? err.name : String(err) };
    }
  });
  expect(withBase).toEqual({ returned: true, error: null });

  await setContent(page, "<p>no base</p>");
  const withoutBase = await page.evaluate(() => {
    try {
      return { returned: navigator.sendBeacon("beacon", "ok"), error: null };
    } catch (err) {
      return { returned: false, error: err instanceof Error ? err.name : String(err) };
    }
  });
  expect(withoutBase).toEqual({ returned: false, error: "TypeError" });
});

test("relative URLs keep resolving against the current document while a navigation is pending", async ({
  page,
  cdpSession: cdp,
}) => {
  await page.goto(docUrl("<p>pending</p>"), { waitUntil: "load" });
  const reply = await cdp.send("Runtime.evaluate", {
    expression: `(() => {
      location.href = ${JSON.stringify(`${CROSS_ORIGIN}/login`)};
      return { baseURI: document.baseURI, requestUrl: new Request("/chunk.js").url };
    })()`,
    returnByValue: true,
  });
  expect(reply.exceptionDetails).toBeUndefined();
  expect(reply.result.value).toEqual({
    baseURI: docUrl("<p>pending</p>"),
    requestUrl: `${ORIGIN}/chunk.js`,
  });
}, 60_000);

test("import() syntax in evaluated and inserted inline scripts resolves against <base href>", async ({
  page,
}) => {
  const requests = recordRequests(page);
  await page.goto(docUrl(DEEPER_BASE), { waitUntil: "load" });

  const evaluated = await page.evaluate(
    `import("../../inserted-module/dep.js?via=evaluate").then((m) => m.label)`,
  );
  const inline = await page.evaluate(
    () =>
      new Promise<string>((resolve) => {
        Reflect.set(globalThis, "__ksInlineImport", resolve);
        const script = document.createElement("script");
        script.textContent = `import("../../inserted-module/dep.js?via=inline").then(
          (m) => globalThis.__ksInlineImport(m.label),
          (e) => globalThis.__ksInlineImport("error: " + e),
        );`;
        document.head.appendChild(script);
      }),
  );

  expect({ evaluated, inline }).toEqual({ evaluated: "from-dep", inline: "from-dep" });
  expect(requests).toContain(`${ORIGIN}/__fixtures/inserted-module/dep.js?via=evaluate`);
  expect(requests).toContain(`${ORIGIN}/__fixtures/inserted-module/dep.js?via=inline`);
}, 60_000);

test("a runtime-inserted classic script under a credentialed <base href> fires error without a request", async ({
  page,
}) => {
  const requests = recordRequests(page);
  await page.goto(docUrl(`<base href="https://user:pass@ks.invalid/__fixtures/">`), {
    waitUntil: "load",
  });

  const observed = await page.evaluate(async () => {
    const event = await new Promise<string>((resolve) => {
      const script = document.createElement("script");
      script.src = "policy-script.js?tag=credentialed-base";
      document.head.appendChild(script);
      // Listeners added after insertion still see the event: it fires on a later task.
      script.addEventListener("load", () => resolve("load"));
      script.addEventListener("error", () => resolve("error"));
      // An event fired synchronously would otherwise hang the test until its timeout.
      setTimeout(() => resolve("none"), 10_000);
    });
    const fetchOutcome = await fetch("echo-headers.json").then(
      () => "resolved",
      (err) => (err instanceof Error ? err.name : String(err)),
    );
    return { event, ran: Reflect.get(globalThis, "__ksRan") ?? [], fetchOutcome };
  });

  expect(observed).toEqual({ event: "error", ran: [], fetchOutcome: "TypeError" });
  expect(requests.some((url) => url.includes("credentialed-base"))).toBe(false);
}, 60_000);

test("XHR and inserted module scripts still load under a credentialed <base href>", async ({
  page,
}) => {
  await page.goto(docUrl(`<base href="https://user:pass@ks.invalid/__fixtures/">`), {
    waitUntil: "load",
  });

  const observed = await page.evaluate(async () => {
    const xhr = await new Promise<{ status: number | string; authorization: string | null }>(
      (resolve) => {
        const req = new XMLHttpRequest();
        req.open("GET", "echo-headers.json");
        req.addEventListener("load", () => {
          let authorization: string | null = "unparsed";
          try {
            const echoed = JSON.parse(req.responseText) as Record<string, string>;
            authorization = echoed.authorization ?? null;
          } catch {}
          resolve({ status: req.status, authorization });
        });
        req.addEventListener("error", () => resolve({ status: "error", authorization: null }));
        req.send();
      },
    );
    const moduleEvent = await new Promise<string>((resolve) => {
      const script = document.createElement("script");
      script.type = "module";
      script.src = "inserted-module/tool.js";
      script.addEventListener("load", () => resolve("load"));
      script.addEventListener("error", () => resolve("error"));
      document.head.appendChild(script);
    });
    return { xhr, moduleEvent, moduleRan: Reflect.get(globalThis, "__insertedModule") ?? [] };
  });

  // The userinfo is stripped, so the origin sees neither credentials nor an Authorization header.
  expect(observed).toEqual({
    xhr: { status: 200, authorization: null },
    moduleEvent: "load",
    moduleRan: ["tool"],
  });
}, 60_000);

test("a runtime-inserted crossorigin classic script loads under a credentialed <base href>", async ({
  page,
}) => {
  const requests = recordRequests(page);
  await page.goto(docUrl(`<base href="https://user:pass@ks.invalid/__fixtures/">`), {
    waitUntil: "load",
  });

  const observed = await page.evaluate(async () => {
    const load = (tag: string, crossOrigin: string): Promise<string> =>
      new Promise((resolve) => {
        const script = document.createElement("script");
        script.setAttribute("crossorigin", crossOrigin);
        script.src = `policy-script.js?tag=${tag}`;
        script.addEventListener("load", () => resolve("load"));
        script.addEventListener("error", () => resolve("error"));
        setTimeout(() => resolve("none"), 10_000);
        document.head.appendChild(script);
      });
    const anonymous = await load("cors-anonymous", "anonymous");
    const empty = await load("cors-empty", "");
    return { anonymous, empty, ran: Reflect.get(globalThis, "__ksRan") ?? [] };
  });

  expect(observed).toEqual({
    anonymous: "load",
    empty: "load",
    ran: ["cors-anonymous", "cors-empty"],
  });
  expect(requests).toContain(`${ORIGIN}/__fixtures/policy-script.js?tag=cors-anonymous`);
  expect(requests.some((url) => url.includes("user:pass@"))).toBe(false);
}, 60_000);
