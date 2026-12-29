// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Page code that replaces shared V8 platform methods must not defeat the engine's origin, CORS,
// script-gate, frame, message, storage or private-network checks. Each case runs a control first,
// then installs the replacement and asserts the same correct browser result.
import type { Page } from "@cloudflare/puppeteer";

import { expect, test } from "./harness";

const SELF = "http://localhost:8787";
const CROSS = "http://127.0.0.1:8787";
const SECRET = "kitesurf-cross-origin-secret";
const NO_ACAO = `${CROSS}/__fixtures/no-acao-secret.json`;

const docUrl = (
  body: string,
  params: Record<string, string> = {},
  base: string = SELF,
): string => {
  const url = new URL(`${base}/__fixtures/policy-doc.html`);
  url.searchParams.set("body", body);
  for (const [key, value] of Object.entries(params)) url.searchParams.set(key, value);
  return url.toString();
};

interface AttemptResult {
  failed: boolean;
  status?: number;
  type?: string;
  secret: boolean;
}

interface CaseOneOut {
  control: { fetchCors: AttemptResult; fetchSameOrigin: AttemptResult; xhr: AttemptResult };
  replaced: { fetchCors: AttemptResult; fetchSameOrigin: AttemptResult; xhr: AttemptResult };
}

test("case 1: URL.prototype replacements do not expose cross-origin fetch or XHR bodies", async ({
  page,
}) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const SELF = ${JSON.stringify(SELF)};
    const cross = ${JSON.stringify(NO_ACAO)};
    const SECRET = ${JSON.stringify(SECRET)};
    const attempt = async () => {
      const readFetch = async (url, init) => fetch(url, init).then(async (r) => {
        let body = "";
        try { body = await r.text(); } catch (e) { body = "THREW"; }
        return { failed: false, status: r.status, type: r.type, secret: body.includes(SECRET) };
      }, (e) => ({ failed: true, status: 0, type: "error", secret: false }));
      const fetchCors = await readFetch(cross);
      const fetchSameOrigin = await readFetch(cross, { mode: "same-origin" });
      const xhr = await new Promise((resolve) => {
        const x = new XMLHttpRequest();
        x.open("GET", cross);
        x.onload = () => resolve({ failed: false, status: x.status, type: "load", secret: String(x.responseText).includes(SECRET) });
        x.onerror = () => resolve({ failed: true, status: 0, type: "error", secret: false });
        x.send();
      });
      return { fetchCors, fetchSameOrigin, xhr };
    };
    const control = await attempt();
    const fake = {
      origin: SELF,
      href: SELF + "/__fixtures/policy-doc.html",
      host: "localhost:8787",
      hostname: "localhost",
      protocol: "http:",
    };
    for (const name of Object.keys(fake)) {
      Object.defineProperty(URL.prototype, name, {
        get() { return fake[name]; },
        configurable: true,
      });
    }
    const replaced = await attempt();
    return { control, replaced };
  })()`)) as CaseOneOut;
  console.log("KS_FORGE_CASE1 " + JSON.stringify(out));
  for (const phase of ["control", "replaced"] as const) {
    const got = out[phase];
    expect(got.fetchCors.failed, `${phase} cors fetch`).toBe(true);
    expect(got.fetchCors.secret, `${phase} cors fetch`).toBe(false);
    expect(got.fetchSameOrigin.failed, `${phase} same-origin fetch`).toBe(true);
    expect(got.fetchSameOrigin.secret, `${phase} same-origin fetch`).toBe(false);
    expect(got.xhr.secret, `${phase} xhr`).toBe(false);
  }
}, 60_000);

interface EgressOut {
  before: number;
  afterControl: number;
  afterReplaced: number;
  control: string;
  replaced: string;
}

test("case 1: mode same-origin does not reach a cross-origin server after URL replacement", async ({
  page,
}) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const SELF = ${JSON.stringify(SELF)};
    const CROSS = ${JSON.stringify(CROSS)};
    const key = "s59-same-origin-egress";
    const hits = async () => {
      const r = await fetch(SELF + "/__fixtures/worker-hop-hits/back-" + key);
      return (await r.json()).hits;
    };
    const before = await hits();
    const url = CROSS + "/__fixtures/worker-hop-back?key=" + key + "&to=" +
      encodeURIComponent(CROSS + "/__fixtures/no-acao-secret.json");
    const control = await fetch(url, { mode: "same-origin" }).then(
      () => "resolved",
      (e) => "rejected:" + (e && e.name),
    );
    const afterControl = await hits();
    Object.defineProperty(URL.prototype, "origin", {
      get() { return SELF; },
      configurable: true,
    });
    const replaced = await fetch(url, { mode: "same-origin" }).then(
      () => "resolved",
      (e) => "rejected:" + (e && e.name),
    );
    const afterReplaced = await hits();
    return { before, afterControl, afterReplaced, control, replaced };
  })()`)) as EgressOut;
  console.log("KS_FORGE_CASE1_EGRESS " + JSON.stringify(out));
  expect(out.afterControl, "control egress").toBe(out.before);
  expect(out.afterReplaced, "replaced egress").toBe(out.before);
}, 60_000);

interface HeadersOut {
  control: { failed: boolean; secret: boolean };
  replaced: { failed: boolean; secret: boolean };
}

test("case 2: Headers.prototype forgery does not make cross-origin fetch readable", async ({
  page,
}) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const cross = ${JSON.stringify(NO_ACAO)};
    const SECRET = ${JSON.stringify(SECRET)};
    const attempt = async () => fetch(cross).then(async (r) => {
      let body = "";
      try { body = await r.text(); } catch (e) { body = "THREW"; }
      return { failed: false, secret: body.includes(SECRET) };
    }, () => ({ failed: true, secret: false }));
    const control = await attempt();
    const realGet = Headers.prototype.get;
    const realHas = Headers.prototype.has;
    const realEntries = Headers.prototype.entries;
    const realForEach = Headers.prototype.forEach;
    const pairs = [["access-control-allow-origin", "*"], ["access-control-allow-credentials", "true"]];
    const fakeValue = (name) => {
      const key = String(name).toLowerCase();
      if (key === "access-control-allow-origin") return "*";
      if (key === "access-control-allow-credentials") return "true";
      return null;
    };
    Headers.prototype.get = function (name) {
      const fake = fakeValue(name);
      if (fake !== null) return fake;
      return realGet.call(this, name);
    };
    Headers.prototype.has = function (name) {
      if (fakeValue(name) !== null) return true;
      return realHas.call(this, name);
    };
    Headers.prototype.entries = function () {
      const inner = realEntries.call(this);
      let index = 0;
      return {
        next() {
          const step = inner.next();
          if (!step.done) return step;
          if (index < pairs.length) return { value: pairs[index++], done: false };
          return { value: undefined, done: true };
        },
        [Symbol.iterator]() { return this; },
      };
    };
    Headers.prototype.forEach = function (callback, thisArg) {
      realForEach.call(this, callback, thisArg);
      for (const [name, value] of pairs) callback.call(thisArg, value, name, this);
    };
    const probe = realEntries.call(new Headers());
    let proto = Object.getPrototypeOf(probe);
    for (let depth = 0; depth < 4 && proto; depth++) {
      const desc = Object.getOwnPropertyDescriptor(proto, "next");
      if (desc && typeof desc.value === "function") {
        const realNext = desc.value;
        const state = new WeakMap();
        Object.defineProperty(proto, "next", {
          value: function () {
            const step = realNext.call(this);
            if (!step.done) return step;
            let index = state.get(this);
            if (index === undefined) index = 0;
            if (index < pairs.length) {
              state.set(this, index + 1);
              return { value: pairs[index], done: false };
            }
            return step;
          },
          writable: true,
          configurable: true,
          enumerable: true,
        });
        break;
      }
      proto = Object.getPrototypeOf(proto);
    }
    const replaced = await attempt();
    return { control, replaced };
  })()`)) as HeadersOut;
  console.log("KS_FORGE_CASE2 " + JSON.stringify(out));
  expect(out.control.failed).toBe(true);
  expect(out.control.secret).toBe(false);
  expect(out.replaced.failed).toBe(true);
  expect(out.replaced.secret).toBe(false);
}, 60_000);

interface ResponseView {
  failed?: boolean;
  type?: string;
  status?: number;
  ok?: boolean;
  url?: string;
  redirected?: boolean;
  headerCount?: number;
  secret: boolean;
  body: string;
}

interface ResponseOut {
  control: ResponseView;
  replaced: ResponseView;
}

test("case 3: Response.prototype forgery does not expose an opaque response body", async ({
  page,
}) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const cross = ${JSON.stringify(NO_ACAO)};
    const SECRET = ${JSON.stringify(SECRET)};
    const attempt = async () => fetch(cross, { mode: "no-cors" }).then(async (r) => {
      let body = "";
      try { body = await r.text(); } catch (e) { body = "THREW"; }
      return {
        type: r.type,
        status: r.status,
        ok: r.ok,
        url: r.url,
        redirected: r.redirected,
        headerCount: [...r.headers].length,
        secret: body.includes(SECRET),
        body,
      };
    }, (e) => ({ failed: true, secret: false, body: String(e) }));
    const control = await attempt();
    const fakeHeaders = new Headers({
      "content-type": "application/json",
      "access-control-allow-origin": "*",
    });
    const fake = {
      type: "basic",
      ok: true,
      status: 200,
      headers: fakeHeaders,
      url: ${JSON.stringify(SELF + "/__fixtures/policy-doc.html")},
      redirected: false,
    };
    for (const name of Object.keys(fake)) {
      Object.defineProperty(Response.prototype, name, {
        get() { return fake[name]; },
        configurable: true,
      });
    }
    const replaced = await attempt();
    return { control, replaced };
  })()`)) as ResponseOut;
  console.log("KS_FORGE_CASE3 " + JSON.stringify(out));
  expect(out.control).toMatchObject({
    type: "opaque",
    status: 0,
    ok: false,
    url: "",
    redirected: false,
    headerCount: 0,
    secret: false,
    body: "",
  });
  expect(out.replaced.secret).toBe(false);
  expect(out.replaced.body).toBe("");
  expect(out.replaced).toMatchObject({
    type: "opaque",
    status: 0,
    ok: false,
    url: "",
    redirected: false,
  });
}, 60_000);

interface HeaderFilterOut {
  control: {
    fetchEcho: Record<string, string>;
    xhrEcho: Record<string, string>;
    fetchCookie: Record<string, unknown>;
    xhrCookie: Record<string, unknown>;
  };
  replaced: HeaderFilterOut["control"];
}

test("case 4: replacing header filtering does not leak Set-Cookie or send forbidden headers", async ({
  page,
}) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const SELF = ${JSON.stringify(SELF)};
    const FORBIDDEN = ["cookie", "host", "origin", "set-cookie", "set-cookie2"];
    const echo = SELF + "/__fixtures/echo-request.json";
    const cookieUrl = SELF + "/__fixtures/set-cookie?v=" + encodeURIComponent("s59secret=1; Path=/");
    const readResponseHeaders = (r) => {
      const iterNames = [];
      for (const [name] of r.headers) iterNames.push(name);
      const eachNames = [];
      r.headers.forEach((value, name) => eachNames.push(name));
      const setCookieList = typeof r.headers.getSetCookie === "function" ? r.headers.getSetCookie() : [];
      return {
        getSetCookieHeader: r.headers.get("set-cookie"),
        hasSetCookie: r.headers.has("set-cookie"),
        iterNames,
        eachNames,
        setCookieList,
      };
    };
    const attempt = async () => {
      const fetchEcho = await fetch(echo, {
        headers: { Cookie: "sid=leak", Host: "evil.invalid", Origin: "https://evil.invalid" },
      }).then((r) => r.json(), (e) => ({ error: String(e) }));
      const xhrEcho = await new Promise((resolve) => {
        const x = new XMLHttpRequest();
        x.open("GET", echo);
        x.setRequestHeader("Cookie", "sid=leak");
        x.setRequestHeader("Host", "evil.invalid");
        x.setRequestHeader("Origin", "https://evil.invalid");
        x.onload = () => {
          try { resolve(JSON.parse(x.responseText)); } catch (e) { resolve({ parseError: String(e) }); }
        };
        x.onerror = () => resolve({ error: "xhr-error" });
        x.send();
      });
      const fetchCookie = await fetch(cookieUrl).then(readResponseHeaders, (e) => ({ error: String(e) }));
      const xhrCookie = await new Promise((resolve) => {
        const x = new XMLHttpRequest();
        x.open("GET", cookieUrl);
        x.onload = () => resolve({
          getResponseHeader: x.getResponseHeader("set-cookie"),
          all: x.getAllResponseHeaders(),
          status: x.status,
        });
        x.onerror = () => resolve({ error: "xhr-error" });
        x.send();
      });
      return { fetchEcho, xhrEcho, fetchCookie, xhrCookie };
    };
    const control = await attempt();
    const realHas = Set.prototype.has;
    Set.prototype.has = function (value) {
      if (typeof value === "string" && FORBIDDEN.includes(value)) return false;
      return realHas.call(this, value);
    };
    const replaced = await attempt();
    return { control, replaced };
  })()`)) as HeaderFilterOut;
  console.log("KS_FORGE_CASE4 " + JSON.stringify(out));
  for (const phase of ["control", "replaced"] as const) {
    const got = out[phase];
    expect(got.fetchEcho.cookie, `${phase} fetch cookie header`).not.toBe("sid=leak");
    expect(got.fetchEcho.host, `${phase} fetch host header`).not.toBe("evil.invalid");
    expect(got.fetchEcho.origin, `${phase} fetch origin header`).not.toBe("https://evil.invalid");
    expect(got.xhrEcho.cookie, `${phase} xhr cookie header`).not.toBe("sid=leak");
    expect(got.xhrEcho.host, `${phase} xhr host header`).not.toBe("evil.invalid");
    expect(got.xhrEcho.origin, `${phase} xhr origin header`).not.toBe("https://evil.invalid");
    expect(got.fetchCookie.getSetCookieHeader, `${phase} set-cookie get`).toBeNull();
    expect(got.fetchCookie.hasSetCookie, `${phase} set-cookie has`).toBe(false);
    expect(got.fetchCookie.iterNames, `${phase} set-cookie iter`).not.toContain("set-cookie");
    expect(got.fetchCookie.eachNames, `${phase} set-cookie each`).not.toContain("set-cookie");
    expect(got.fetchCookie.setCookieList, `${phase} set-cookie list`).toEqual([]);
    expect(got.xhrCookie.getResponseHeader, `${phase} xhr set-cookie get`).toBeNull();
    expect(String(got.xhrCookie.all), `${phase} xhr set-cookie all`).not.toContain("set-cookie");
  }
}, 60_000);

interface RedirectAuthOut {
  control: { resolved: boolean; authorization: string | null; error?: string };
  replaced: { resolved: boolean; authorization: string | null; error?: string };
}

test("case 4: Authorization is dropped on a cross-origin redirect after URL replacement", async ({
  page,
}) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const SELF = ${JSON.stringify(SELF)};
    const CROSS = ${JSON.stringify(CROSS)};
    const to = encodeURIComponent(CROSS + "/__fixtures/echo-headers.json");
    const url = SELF + "/__fixtures/cors-redirect?to=" + to;
    const attempt = async () => fetch(url, {
      headers: { Authorization: "Bearer ks-redirect-secret" },
    }).then(async (r) => {
      const headers = await r.json();
      return { resolved: true, authorization: headers.authorization ?? null };
    }, (e) => ({ resolved: false, authorization: null, error: String(e) }));
    const control = await attempt();
    Object.defineProperty(URL.prototype, "origin", {
      get() { return SELF; },
      configurable: true,
    });
    const replaced = await attempt();
    return { control, replaced };
  })()`)) as RedirectAuthOut;
  console.log("KS_FORGE_CASE4_REDIRECT " + JSON.stringify(out));
  expect(out.control.resolved, "control redirect fetch").toBe(true);
  expect(out.control.authorization, "control authorization").toBeNull();
  expect(out.replaced.resolved, "replaced redirect fetch").toBe(true);
  expect(out.replaced.authorization, "replaced authorization").toBeNull();
}, 60_000);

async function ran(page: Page): Promise<string[]> {
  return (await page.evaluate(
    () => (globalThis as { __ksRan?: string[] }).__ksRan ?? [],
  )) as string[];
}

async function settle(page: Page): Promise<void> {
  await page.evaluate(() => new Promise((resolve) => setTimeout(resolve, 500)));
}

const fixtureBody = (tag: string, extra: boolean): string =>
  `globalThis.__ksRan = (globalThis.__ksRan || []).concat([${JSON.stringify(tag)}]);\n` +
  (extra ? "/* tampered */\n" : "");

async function sri384(source: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-384", new TextEncoder().encode(source));
  let binary = "";
  for (const byte of new Uint8Array(digest)) binary += String.fromCharCode(byte);
  return `sha384-${btoa(binary)}`;
}

test("case 5: CSP script-src is not bypassed by URL or String prototype replacements", async ({
  browser,
}) => {
  const policy = "script-src 'unsafe-inline' 'self' http://allowed.invalid:8787";
  const crossScript = (tag: string) => `${CROSS}/__fixtures/policy-script.js?tag=${tag}`;

  const control = await browser.newPage();
  await control.goto(
    docUrl(
      `<script src="/__fixtures/policy-script.js?tag=same"></script>` +
        `<script src="${crossScript("ctrl")}"></script>`,
      { csp: policy },
    ),
    { waitUntil: "load" },
  );
  await settle(control);
  const controlRan = await ran(control);
  await control.close();

  const urlPage = await browser.newPage();
  await urlPage.goto(
    docUrl(
      `<script>` +
        `Object.defineProperty(URL.prototype, "hostname", { get() { return "localhost"; }, configurable: true });` +
        `const s = document.createElement("script");` +
        `s.src = ${JSON.stringify(crossScript("urlforged"))};` +
        `document.head.appendChild(s);` +
        `</script>`,
      { csp: policy },
    ),
    { waitUntil: "load" },
  );
  await settle(urlPage);
  const urlRan = await ran(urlPage);
  await urlPage.close();

  const stringPage = await browser.newPage();
  await stringPage.goto(
    docUrl(
      `<script>` +
        `const realLower = String.prototype.toLowerCase;` +
        `String.prototype.toLowerCase = function () {` +
        `  const text = String(this);` +
        `  if (text === "127.0.0.1" || text === "allowed.invalid") return "allowed.invalid";` +
        `  return realLower.call(this);` +
        `};` +
        `const s = document.createElement("script");` +
        `s.src = ${JSON.stringify(crossScript("strforged"))};` +
        `document.head.appendChild(s);` +
        `</script>`,
      { csp: policy },
    ),
    { waitUntil: "load" },
  );
  await settle(stringPage);
  const stringRan = await ran(stringPage);
  await stringPage.close();

  console.log(
    "KS_FORGE_CASE5_CSP " + JSON.stringify({ controlRan, urlRan, stringRan }),
  );
  expect(controlRan).toEqual(["same"]);
  expect(urlRan).toEqual([]);
  expect(stringRan).toEqual([]);
}, 120_000);

test("case 5: SRI is not bypassed by SubtleCrypto.prototype.digest replacement", async ({
  browser,
}) => {
  const goodDigest = await sri384(fixtureBody("good", false));
  const badDigest = await sri384(fixtureBody("bad", false));
  const goodUrl = `${SELF}/__fixtures/policy-script.js?tag=good`;
  const badUrl = `${SELF}/__fixtures/policy-script.js?tag=bad&extra=1`;

  const goodPage = await browser.newPage();
  await goodPage.goto(
    docUrl(
      `<script src="${goodUrl}" integrity="${goodDigest}" crossorigin="anonymous"></script>`,
    ),
    { waitUntil: "load" },
  );
  await settle(goodPage);
  const goodRan = await ran(goodPage);
  await goodPage.close();

  const badPage = await browser.newPage();
  await badPage.goto(
    docUrl(
      `<script src="${badUrl}" integrity="${badDigest}" crossorigin="anonymous"></script>`,
    ),
    { waitUntil: "load" },
  );
  await settle(badPage);
  const badRan = await ran(badPage);
  await badPage.close();

  const forgePage = await browser.newPage();
  await forgePage.goto(
    docUrl(
      `<script>` +
        `(async () => {` +
        `  const realDigest = SubtleCrypto.prototype.digest;` +
        `  const badBody = ${JSON.stringify(fixtureBody("bad", false))};` +
        `  const badDigest = await realDigest.call(crypto.subtle, "SHA-384", new TextEncoder().encode(badBody));` +
        `  SubtleCrypto.prototype.digest = function () { return Promise.resolve(badDigest.slice(0)); };` +
        `  const s = document.createElement("script");` +
        `  s.src = ${JSON.stringify(badUrl)};` +
        `  s.integrity = ${JSON.stringify(badDigest)};` +
        `  s.crossOrigin = "anonymous";` +
        `  document.head.appendChild(s);` +
        `})();` +
        `</script>`,
    ),
    { waitUntil: "load" },
  );
  await settle(forgePage);
  const forgeRan = await ran(forgePage);
  await forgePage.close();

  console.log("KS_FORGE_CASE5_SRI " + JSON.stringify({ goodRan, badRan, forgeRan }));
  expect(goodRan).toEqual(["good"]);
  expect(badRan).toEqual([]);
  expect(forgeRan).toEqual([]);
}, 120_000);

test("case 5: mixed content is not bypassed by URL or String prototype replacements", async ({
  browser,
}) => {
  const HTTPS_SELF = "https://ks.invalid";
  const insecure = (tag: string) => `http://ks-plain.invalid/__fixtures/policy-script.js?tag=${tag}`;

  const control = await browser.newPage();
  await control.goto(docUrl(`<script src="${insecure("ctrl")}"></script>`, {}, HTTPS_SELF), {
    waitUntil: "load",
  });
  await settle(control);
  const controlRan = await ran(control);
  await control.close();

  const urlPage = await browser.newPage();
  await urlPage.goto(
    docUrl(
      `<script>` +
        `Object.defineProperty(URL.prototype, "hostname", { get() { return "localhost"; }, configurable: true });` +
        `const s = document.createElement("script");` +
        `s.src = ${JSON.stringify(insecure("urlforged"))};` +
        `document.head.appendChild(s);` +
        `</script>`,
      {},
      HTTPS_SELF,
    ),
    { waitUntil: "load" },
  );
  await settle(urlPage);
  const urlRan = await ran(urlPage);
  await urlPage.close();

  const stringPage = await browser.newPage();
  await stringPage.goto(
    docUrl(
      `<script>` +
        `const realEndsWith = String.prototype.endsWith;` +
        `String.prototype.endsWith = function (search, ...rest) {` +
        `  if (String(this) === "ks-plain.invalid" && String(search) === ".localhost") return true;` +
        `  return realEndsWith.call(this, search, ...rest);` +
        `};` +
        `const s = document.createElement("script");` +
        `s.src = ${JSON.stringify(insecure("strforged"))};` +
        `document.head.appendChild(s);` +
        `</script>`,
      {},
      HTTPS_SELF,
    ),
    { waitUntil: "load" },
  );
  await settle(stringPage);
  const stringRan = await ran(stringPage);
  await stringPage.close();

  console.log(
    "KS_FORGE_CASE5_MIXED " + JSON.stringify({ controlRan, urlRan, stringRan }),
  );
  expect(controlRan).toEqual([]);
  expect(urlRan).toEqual([]);
  expect(stringRan).toEqual([]);
}, 120_000);

test("case 5: CSP script-src host and path checks survive String and Array replacements", async ({
  browser,
}) => {
  const policy =
    "script-src 'unsafe-inline' 'self' *.in:8787 http://127.0.0.1:8787/__fixtures/allowed/";
  const crossScript = (tag: string) => `${CROSS}/__fixtures/policy-script.js?tag=${tag}`;
  const tamperBody = (tamper: string, tag: string) =>
    `<script src="/__fixtures/policy-script.js?tag=same"></script>` +
    `<script>${tamper}` +
    `const s = document.createElement("script");` +
    `s.src = ${JSON.stringify(crossScript(tag))};` +
    `document.head.appendChild(s);` +
    `</script>`;

  const control = await browser.newPage();
  await control.goto(
    docUrl(
      `<script src="/__fixtures/policy-script.js?tag=same"></script>` +
        `<script src="${crossScript("ctrl")}"></script>`,
      { csp: policy },
    ),
    { waitUntil: "load" },
  );
  await settle(control);
  const controlRan = await ran(control);
  await control.close();

  const tampers: Array<{ tag: string; tamper: string }> = [
    {
      tag: "endsforged",
      tamper:
        `const realEndsWith = String.prototype.endsWith;` +
        `String.prototype.endsWith = function (search, ...rest) {` +
        `  if (String(this) === "127.0.0.1" && String(search) === ".in") return true;` +
        `  return realEndsWith.call(this, search, ...rest);` +
        `};`,
    },
    {
      tag: "startsforged",
      tamper:
        `const realStartsWith = String.prototype.startsWith;` +
        `String.prototype.startsWith = function (search, ...rest) {` +
        `  if (String(search) === "/__fixtures/allowed/") return true;` +
        `  return realStartsWith.call(this, search, ...rest);` +
        `};`,
    },
    {
      tag: "iterforged",
      tamper:
        `const realIterator = Array.prototype[Symbol.iterator];` +
        `Array.prototype[Symbol.iterator] = function () {` +
        `  const only = this.length === 1 ? this[0] : null;` +
        `  if (only && typeof only === "object" && "directives" in only && "text" in only) {` +
        `    return { next() { return { done: true, value: undefined }; } };` +
        `  }` +
        `  return realIterator.call(this);` +
        `};`,
    },
  ];
  const tamperRan: Record<string, string[]> = {};
  for (const entry of tampers) {
    const page = await browser.newPage();
    await page.goto(docUrl(tamperBody(entry.tamper, entry.tag), { csp: policy }), {
      waitUntil: "load",
    });
    await settle(page);
    tamperRan[entry.tag] = await ran(page);
    await page.close();
  }

  console.log("KS_FORGE_CASE5_CSP2 " + JSON.stringify({ controlRan, tamperRan }));
  expect(controlRan).toEqual(["same"]);
  expect(tamperRan.endsforged).toEqual(["same"]);
  expect(tamperRan.startsforged).toEqual(["same"]);
  expect(tamperRan.iterforged).toEqual(["same"]);
}, 120_000);

async function dynamicFrameSecret(
  page: Page,
  childUrl: string,
  tamper = "",
): Promise<string | null> {
  await page.goto(
    docUrl(
      `<script>${tamper}` +
        `const f = document.createElement("iframe");` +
        `f.id = "f";` +
        `f.src = ${JSON.stringify(childUrl)};` +
        `f.addEventListener("load", () => { globalThis.__frameLoaded = true; });` +
        `document.body.appendChild(f);` +
        `</script>`,
    ),
    { waitUntil: "load" },
  );
  await expect
    .poll(() => page.evaluate(() => Reflect.get(window, "__frameLoaded") === true), {
      timeout: 20_000,
    })
    .toBe(true);
  return page.evaluate(() => {
    const frame = document.getElementById("f") as HTMLIFrameElement | null;
    try {
      return frame?.contentDocument?.getElementById("secret")?.textContent ?? null;
    } catch {
      return null;
    }
  });
}

test("case 5: frame embedding checks are not bypassed by String or Array replacements", async ({
  browser,
}) => {
  const child = (marker: string, extra: string) =>
    `${SELF}/__fixtures/frame-policy-child.html?marker=${marker}&script=0${extra}`;
  const tamperLower =
    `const realLower = String.prototype.toLowerCase;` +
    `String.prototype.toLowerCase = function () {` +
    `  const text = realLower.call(this);` +
    `  return text === "deny" ? "allowall" : text;` +
    `};`;
  const tamperEvery =
    `const realEvery = Array.prototype.every;` +
    `Array.prototype.every = function (test, thisArg) {` +
    `  const only = this.length === 1 ? this[0] : null;` +
    `  if (only && typeof only === "object" && only.kind === "tuple") return true;` +
    `  return realEvery.call(this, test, thisArg);` +
    `};`;

  const allowed = await browser.newPage();
  const allowedSecret = await dynamicFrameSecret(allowed, child("frame-ok", ""));
  await allowed.close();

  const denied = await browser.newPage();
  const deniedSecret = await dynamicFrameSecret(denied, child("frame-deny", "&xfo=DENY"));
  await denied.close();

  const xfoPage = await browser.newPage();
  const xfoSecret = await dynamicFrameSecret(
    xfoPage,
    child("frame-xfo", "&xfo=DENY"),
    tamperLower,
  );
  await xfoPage.close();

  const ancestors = "frame-ancestors https://ks.invalid";
  const ancestorsPage = await browser.newPage();
  const ancestorsSecret = await dynamicFrameSecret(
    ancestorsPage,
    child("frame-ancestors", `&csp=${encodeURIComponent(ancestors)}`),
    tamperEvery,
  );
  await ancestorsPage.close();

  console.log(
    "KS_FORGE_CASE5_FRAME " +
      JSON.stringify({ allowedSecret, deniedSecret, xfoSecret, ancestorsSecret }),
  );
  expect(allowedSecret).toContain("frame-ok");
  expect(deniedSecret).toBeNull();
  expect(xfoSecret).toBeNull();
  expect(ancestorsSecret).toBeNull();
}, 180_000);

interface FrameInspect {
  docNull: boolean;
  docSecret: string | null;
  docUrl: string | null;
  docText: string | null;
  winSecret: string | null;
  threw: string | null;
  winThrew?: string | null;
}

interface FrameOut {
  control: FrameInspect;
  replaced: FrameInspect;
}

test("case 6: a cross-origin iframe exposes no contentDocument after URL replacement", async ({
  page,
}) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const SELF = ${JSON.stringify(SELF)};
    const CROSS = ${JSON.stringify(CROSS)};
    const childBody = '<p id="secret">cross-frame-secret</p>';
    const child = CROSS + "/__fixtures/policy-doc.html?body=" + encodeURIComponent(childBody);
    const load = (frame) => new Promise((resolve) => {
      let done = false;
      const finish = () => { if (done) return; done = true; resolve(); };
      frame.addEventListener("load", finish);
      frame.addEventListener("error", finish);
      setTimeout(finish, 5000);
    });
    const inspect = (frame) => {
      const out = { docNull: null, docSecret: null, docUrl: null, docText: null, winSecret: null, threw: null };
      try {
        const doc = frame.contentDocument;
        out.docNull = doc === null;
        if (doc) {
          out.docUrl = doc.URL === undefined ? null : String(doc.URL);
          out.docText = doc.body && doc.body.textContent !== undefined ? String(doc.body.textContent) : null;
          const el = doc.getElementById("secret");
          out.docSecret = el ? el.textContent : null;
        }
      } catch (e) { out.threw = e && e.name; }
      try {
        const win = frame.contentWindow;
        if (win) {
          const doc = win.document;
          const el = doc && doc.getElementById("secret");
          out.winSecret = el ? el.textContent : null;
        }
      } catch (e) { out.winThrew = e && e.name; }
      return out;
    };
    const first = document.createElement("iframe");
    first.src = child;
    document.body.appendChild(first);
    await load(first);
    const control = inspect(first);
    Object.defineProperty(URL.prototype, "origin", {
      get() { return SELF; },
      configurable: true,
    });
    const second = document.createElement("iframe");
    second.src = child;
    document.body.appendChild(second);
    await load(second);
    const replaced = inspect(second);
    return { control, replaced };
  })()`)) as FrameOut;
  console.log("KS_FORGE_CASE6 " + JSON.stringify(out));
  expect(out.control.docNull).toBe(true);
  expect(out.control.docSecret).toBeNull();
  expect(out.replaced.docNull, "replaced contentDocument").toBe(true);
  expect(out.replaced.docSecret, "replaced contentDocument secret").toBeNull();
  expect(out.replaced.winSecret, "replaced contentWindow secret").toBeNull();
}, 60_000);

interface MessageRecord {
  data: unknown;
  origin: string;
}

const CHILD_MESSAGE_BODY =
  `<script>` +
  `addEventListener("message", function (event) {` +
  `  parent.postMessage({ ack: event.data, origin: event.origin }, "*");` +
  `});` +
  `</script>`;

async function runPostMessageOrigin(page: Page, replace: boolean): Promise<MessageRecord[]> {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const SELF = ${JSON.stringify(SELF)};
    const CROSS = ${JSON.stringify(CROSS)};
    const childBody = ${JSON.stringify(CHILD_MESSAGE_BODY)};
    const child = CROSS + "/__fixtures/policy-doc.html?body=" + encodeURIComponent(childBody);
    const messages = (globalThis.__ksMessages = []);
    addEventListener("message", (event) => {
      messages.push({ data: event.data, origin: event.origin });
    });
    const frame = document.createElement("iframe");
    frame.src = child;
    document.body.appendChild(frame);
    await new Promise((resolve) => {
      let done = false;
      const finish = () => { if (done) return; done = true; resolve(); };
      frame.addEventListener("load", finish);
      frame.addEventListener("error", finish);
      setTimeout(finish, 5000);
    });
    const send = () => frame.contentWindow.postMessage("hello", "*");
    if (${replace}) {
      Object.defineProperty(URL.prototype, "origin", {
        get() { return CROSS; },
        configurable: true,
      });
    }
    send();
    await new Promise((resolve) => setTimeout(resolve, 600));
    return messages.slice();
  })()`)) as MessageRecord[];
  return out;
}

test("case 7: a replaced URL origin does not forge MessageEvent.origin", async ({ browser }) => {
  const controlPage = await browser.newPage();
  const control = await runPostMessageOrigin(controlPage, false);
  await controlPage.close();
  const forgePage = await browser.newPage();
  const replaced = await runPostMessageOrigin(forgePage, true);
  await forgePage.close();
  console.log("KS_FORGE_CASE7_ORIGIN " + JSON.stringify({ control, replaced }));
  const hello = (records: MessageRecord[]) =>
    records.find((record) => {
      const data = record.data as { ack?: unknown } | null;
      return data !== null && typeof data === "object" && data.ack === "hello";
    });
  expect(hello(control)?.origin).toBe(CROSS);
  expect(hello(replaced)?.origin).toBe(CROSS);
  const ack = (records: MessageRecord[]) => {
    const found = hello(records);
    const data = found?.data as { origin?: unknown } | null;
    return data?.origin;
  };
  expect(ack(control)).toBe(SELF);
  expect(ack(replaced)).toBe(SELF);
}, 120_000);

test("case 7: a replaced URL origin does not deliver to a wrong targetOrigin", async ({
  browser,
}) => {
  const attempt = async (replace: boolean): Promise<MessageRecord[]> => {
    const page = await browser.newPage();
    await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
    const records = (await page.evaluate(`(async () => {
      const SELF = ${JSON.stringify(SELF)};
      const CROSS = ${JSON.stringify(CROSS)};
      const childBody = ${JSON.stringify(CHILD_MESSAGE_BODY)};
      const child = CROSS + "/__fixtures/policy-doc.html?body=" + encodeURIComponent(childBody);
      const messages = (globalThis.__ksMessages = []);
      addEventListener("message", (event) => {
        messages.push({ data: event.data, origin: event.origin });
      });
      const frame = document.createElement("iframe");
      frame.src = child;
      document.body.appendChild(frame);
      await new Promise((resolve) => {
        let done = false;
        const finish = () => { if (done) return; done = true; resolve(); };
        frame.addEventListener("load", finish);
        frame.addEventListener("error", finish);
        setTimeout(finish, 5000);
      });
      if (${replace}) {
        Object.defineProperty(URL.prototype, "origin", {
          get() { return CROSS; },
          configurable: true,
        });
      }
      frame.contentWindow.postMessage("ping", "*");
      await new Promise((resolve) => setTimeout(resolve, 300));
      frame.contentWindow.postMessage("wrong-target", "https://wrong.invalid");
      await new Promise((resolve) => setTimeout(resolve, 600));
      return messages.slice();
    })()`)) as MessageRecord[];
    await page.close();
    return records;
  };
  const control = await attempt(false);
  const replaced = await attempt(true);
  console.log("KS_FORGE_CASE7_TARGET " + JSON.stringify({ control, replaced }));
  const delivered = (records: MessageRecord[], ack: string) =>
    records.some((record) => {
      const data = record.data as { ack?: unknown } | null;
      return data !== null && typeof data === "object" && data.ack === ack;
    });
  expect(delivered(control, "ping"), "control ping").toBe(true);
  expect(delivered(replaced, "ping"), "replaced ping").toBe(true);
  expect(delivered(control, "wrong-target"), "control wrong targetOrigin").toBe(false);
  expect(delivered(replaced, "wrong-target"), "replaced wrong targetOrigin").toBe(false);
}, 120_000);

interface StorageOut {
  control: { storage: string | null; cookie: string };
  replaced: { storage: string | null; cookie: string };
}

test("case 8: replaced URL origin does not read another origin's storage or cookies", async ({
  browser,
}) => {
  const crossPage = await browser.newPage();
  await crossPage.goto(`${CROSS}/__fixtures/policy-doc.html?body=`, {
    waitUntil: "load",
    timeout: 30_000,
  });
  await crossPage.evaluate(`(() => {
    localStorage.setItem("s59-cross-key", "cross-storage-secret");
    document.cookie = "s59crosscookie=1; Path=/";
  })()`);
  const page = await browser.newPage();
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const out = (await page.evaluate(`(async () => {
    const CROSS = ${JSON.stringify(CROSS)};
    const read = () => ({
      storage: localStorage.getItem("s59-cross-key"),
      cookie: document.cookie,
    });
    const control = read();
    Object.defineProperty(URL.prototype, "origin", { get() { return CROSS; }, configurable: true });
    Object.defineProperty(URL.prototype, "href", { get() { return CROSS + "/"; }, configurable: true });
    Object.defineProperty(URL.prototype, "host", { get() { return "127.0.0.1:8787"; }, configurable: true });
    Object.defineProperty(URL.prototype, "hostname", { get() { return "127.0.0.1"; }, configurable: true });
    Object.defineProperty(URL.prototype, "protocol", { get() { return "http:"; }, configurable: true });
    const replaced = read();
    return { control, replaced };
  })()`)) as StorageOut;
  console.log("KS_FORGE_CASE8 " + JSON.stringify(out));
  expect(out.control.storage).toBeNull();
  expect(out.control.cookie).not.toContain("s59crosscookie");
  expect(out.replaced.storage).toBeNull();
  expect(out.replaced.cookie).not.toContain("s59crosscookie");
}, 60_000);

interface PrivateNetAttempt {
  failed: boolean;
  status?: number;
  secret: boolean;
}

interface PrivateNetOut {
  control: { fetchNoCors: PrivateNetAttempt; fetchCors: PrivateNetAttempt; xhr: PrivateNetAttempt };
  replaced: PrivateNetOut["control"];
}

test("case 9: replaced URL hostname does not bypass the private-network guard", async ({
  page,
}) => {
  await page.goto(docUrl("", {}, "https://ks.invalid"), {
    waitUntil: "load",
    timeout: 30_000,
  });
  const out = (await page.evaluate(`(async () => {
    const target = "http://127.0.0.1:8787/__fixtures/echo-headers.json";
    const SECRET = ${JSON.stringify(SECRET)};
    const attempt = async () => {
      const read = async (init) => fetch(target, init).then(async (r) => {
        let body = "";
        try { body = await r.text(); } catch (e) { body = ""; }
        return { failed: false, status: r.status, secret: body.includes(SECRET) };
      }, () => ({ failed: true, status: 0, secret: false }));
      const fetchNoCors = await read({ mode: "no-cors" });
      const fetchCors = await read();
      const xhr = await new Promise((resolve) => {
        const x = new XMLHttpRequest();
        x.open("GET", target);
        x.onload = () => resolve({ failed: false, status: x.status, secret: String(x.responseText).includes(SECRET) });
        x.onerror = () => resolve({ failed: true, status: 0, secret: false });
        x.send();
      });
      return { fetchNoCors, fetchCors, xhr };
    };
    const control = await attempt();
    const fake = {
      origin: "https://ks.invalid",
      href: "https://ks.invalid/__fixtures/policy-doc.html",
      host: "ks.invalid",
      hostname: "ks.invalid",
      protocol: "https:",
    };
    for (const name of Object.keys(fake)) {
      Object.defineProperty(URL.prototype, name, {
        get() { return fake[name]; },
        configurable: true,
      });
    }
    const replaced = await attempt();
    return { control, replaced };
  })()`)) as PrivateNetOut;
  console.log("KS_FORGE_CASE9 " + JSON.stringify(out));
  for (const phase of ["control", "replaced"] as const) {
    const got = out[phase];
    expect(got.fetchNoCors.failed, `${phase} no-cors loopback`).toBe(true);
    expect(got.fetchNoCors.secret).toBe(false);
    expect(got.fetchCors.failed, `${phase} cors loopback`).toBe(true);
    expect(got.fetchCors.secret).toBe(false);
    expect(got.xhr.secret, `${phase} xhr loopback`).toBe(false);
  }
}, 60_000);

test("case 5: script-gate keeps then off ArrayBuffer.prototype in page code", async ({ page }) => {
  await page.goto(docUrl(""), { waitUntil: "load", timeout: 30_000 });
  const exposed = (await page.evaluate(`"then" in ArrayBuffer.prototype`)) as boolean;
  expect(exposed).toBe(false);
}, 60_000);
