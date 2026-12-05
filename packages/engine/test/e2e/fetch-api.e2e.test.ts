// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Fetch API behavior the runtime adds on top of WPT's fetch/api suites: opaque redirects, the
// no-cors redirect shell, Headers iteration, and data:/statusText invariants. Each test keeps a
// negative control so a shim that simply rejects everything cannot pass.

import { expect, test } from "./harness";

const PAGE = "https://ks.invalid/__fixtures/policy-doc.html";
const ECHO_HEADERS = "/__fixtures/echo-headers.json";
const REDIRECT = "/__fixtures/cors-redirect";
const CROSS_ORIGIN = "https://ks-other.invalid";
const CROSS_ORIGIN_REDIRECT = `${CROSS_ORIGIN}/__fixtures/loud-redirect`;

interface Attempt<T> {
  value: T | null;
  error: string | null;
}

test("fetch reads the credentials mode stored on a Request object", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  // The gateway strips every x-kitesurf-* carrier before the origin sees the request, so the
  // cookie jar is the observable for a credentials mode.
  const actual = await page.evaluate(
    async ({ echo, jar }: { echo: string; jar: string }) => {
      const cookieOf = async (input: RequestInfo | URL, init?: RequestInit): Promise<string> => {
        const response = await fetch(input, init);
        const headers = (await response.json()) as Record<string, string>;
        return headers.cookie ?? "";
      };
      // A credentialed cross-origin response may store a cookie for the other origin.
      await fetch(jar, { credentials: "include" });
      return {
        include: await cookieOf(new Request(echo, { credentials: "include" })),
        omit: await cookieOf(new Request(echo, { credentials: "omit" })),
        defaulted: await cookieOf(new Request(echo)),
        fromInit: await cookieOf(echo, { credentials: "include" }),
      };
    },
    {
      echo: `${CROSS_ORIGIN}${ECHO_HEADERS}`,
      jar: `${CROSS_ORIGIN}/__fixtures/set-cookie?v=${encodeURIComponent(
        "sid=1; Path=/; SameSite=None; Secure",
      )}`,
    },
  );

  expect(actual.include).toContain("sid=1");
  expect(actual.fromInit).toContain("sid=1");
  expect(actual.omit).toBe("");
  expect(actual.defaulted).toBe("");
}, 60_000);

test("manual redirects are opaque, error redirects reject, and follow still lands", async ({
  page,
}) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(
    async ({ redirect, target }: { redirect: string; target: string }) => {
      const url = new URL(redirect, location.href);
      url.searchParams.set("to", target);
      const requestUrl = url.href;
      const manual = await fetch(requestUrl, { redirect: "manual" });
      let immutable: string = "ok";
      try {
        manual.headers.append("x-probe", "1");
      } catch (error) {
        immutable = (error as Error).name;
      }
      const errorOutcome = await fetch(requestUrl, { redirect: "error" }).then(
        () => "resolved",
        (error) => (error as Error).name,
      );
      const followed = await fetch(requestUrl, { redirect: "follow" });
      return {
        type: manual.type,
        status: manual.status,
        statusText: manual.statusText,
        ok: manual.ok,
        url: manual.url,
        requestUrl,
        headerCount: [...manual.headers].length,
        location: manual.headers.get("location"),
        immutable,
        errorOutcome,
        followStatus: followed.status,
        followType: followed.type,
      };
    },
    { redirect: REDIRECT, target: ECHO_HEADERS },
  );

  expect(actual).toMatchObject({
    type: "opaqueredirect",
    status: 0,
    statusText: "",
    ok: false,
    headerCount: 0,
    location: null,
    immutable: "TypeError",
    errorOutcome: "TypeError",
    followStatus: 200,
    followType: "basic",
  });
  expect(actual.url).toBe(actual.requestUrl);
}, 60_000);

test("no-cors keeps manual redirects opaque on both origins", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(
    async ({ redirect, crossOrigin }: { redirect: string; crossOrigin: string }) => {
      const sameOrigin = new URL(redirect, location.href);
      sameOrigin.searchParams.set("to", "/__fixtures/echo-headers.json");
      const cross = new URL(crossOrigin);
      cross.searchParams.set("to", "/__fixtures/echo-headers.json");
      const sameOriginResult = await fetch(sameOrigin.href, {
        mode: "no-cors",
        redirect: "manual",
      });
      const crossOriginResult = await fetch(cross.href, {
        mode: "no-cors",
        redirect: "manual",
      }).then(
        (response) => ({ type: response.type, status: response.status }),
        (error) => ({ type: (error as Error).name, status: -1 }),
      );
      const followControl = await fetch(cross.href, { mode: "no-cors", redirect: "follow" });
      return {
        sameOriginType: sameOriginResult.type,
        sameOriginStatus: sameOriginResult.status,
        crossOriginResult,
        followControlType: followControl.type,
      };
    },
    { redirect: REDIRECT, crossOrigin: CROSS_ORIGIN_REDIRECT },
  );

  expect(actual).toEqual({
    sameOriginType: "opaqueredirect",
    sameOriginStatus: 0,
    // Fetch §4.1 and WPT redirect-mode.any.js: a cross-origin no-cors request with a manual
    // redirect mode is a network error, so the redirect never reaches the page.
    crossOriginResult: { type: "TypeError", status: -1 },
    followControlType: "opaque",
  });
}, 60_000);

test("Headers iteration follows the live list", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(() => {
    const headers = new Headers({ a: "1", b: "2", c: "3" });
    const iterator = headers.entries();
    const first = iterator.next().value;
    headers.delete("a");
    const second = iterator.next().value;
    headers.append("d", "4");
    const third = iterator.next().value;
    const done = iterator.next().done;

    const forEachSeen: string[] = [];
    const mutated = new Headers({ a: "1", b: "2" });
    mutated.forEach((_value, key) => {
      forEachSeen.push(key);
      if (key === "a") mutated.append("c", "3");
    });
    return { first, second, third, done, forEachSeen };
  });

  expect(actual).toEqual({
    first: ["a", "1"],
    second: ["c", "3"],
    third: ["d", "4"],
    done: true,
    forEachSeen: ["a", "b", "c"],
  });
});

test("data: responses are basic and statusText is a ByteString reason phrase", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(async () => {
    const attempt = (construct: () => unknown): Attempt<true> => {
      try {
        construct();
        return { value: true, error: null };
      } catch (error) {
        return { value: null, error: (error as Error).name };
      }
    };
    const response = await fetch("data:,hello");
    const text = await response.text();
    const invalidData = await fetch("data:notadataurl").then(
      () => "resolved",
      (error) => (error as Error).name,
    );
    return {
      type: response.type,
      status: response.status,
      statusText: response.statusText,
      text,
      invalidData,
      newlineStatusText: attempt(() => new Response("", { statusText: "\n" })),
      nonByteStatusText: attempt(() => new Response("", { statusText: "\u0100" })),
      validStatusText: attempt(() => new Response("", { statusText: "OK" })),
    };
  });

  expect(actual).toEqual({
    type: "basic",
    status: 200,
    statusText: "OK",
    text: "hello",
    invalidData: "TypeError",
    newlineStatusText: { value: null, error: "TypeError" },
    nonByteStatusText: { value: null, error: "TypeError" },
    validStatusText: { value: true, error: null },
  });
}, 60_000);

test("a page cannot forge the x-kitesurf-credentials carrier", async ({ page }) => {
  await page.goto(PAGE, { waitUntil: "load" });
  const actual = await page.evaluate(
    async ({ echo, jar }: { echo: string; jar: string }) => {
      const cookieOf = async (init?: RequestInit): Promise<string> => {
        const response = await fetch(echo, init);
        const headers = (await response.json()) as Record<string, string>;
        return headers.cookie ?? "";
      };
      await fetch(jar, { credentials: "include" });
      return {
        // Positive control: an include request sends the jar's cookie, so the observable works.
        include: await cookieOf({ credentials: "include" }),
        // The page asks to omit credentials but forges the engine's carrier. A page fetch must
        // strip it before the gateway reads it, so no cookie leaves the isolate.
        forged: await cookieOf({
          credentials: "omit",
          headers: { "x-kitesurf-credentials": "include" },
        }),
      };
    },
    {
      echo: `${CROSS_ORIGIN}${ECHO_HEADERS}`,
      jar: `${CROSS_ORIGIN}/__fixtures/set-cookie?v=${encodeURIComponent(
        "sid=forged; Path=/; SameSite=None; Secure",
      )}`,
    },
  );

  expect(actual.include).toContain("sid=forged");
  expect(actual.forged).toBe("");
}, 60_000);
