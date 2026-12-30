// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { registerCookieJar, unregisterCookieJar } from "../src/cdp/cookie-jar-registry.ts";
import { createCookieJar } from "../src/cookies.ts";
import {
  createSandboxOutboundOverride,
  type SandboxOutboundOverride,
} from "../src/eval/outbound.ts";
import {
  LinkPrefetchCollector,
  LinkTagScanner,
  createEarlyStylesheetPrefetch,
  scanLinkPrefetches,
  type ScannedStylesheetLink,
  startStylesheetPrefetch,
} from "../src/eval/prefetch-stylesheets.ts";
import { inFlightReadBytes } from "../src/read-capped.ts";

// The prefetch job takes the links the caller scanned, so tests scan the same source the navigate
// path does.
function scannedLinksOf(html: string, baseUrl: string): ScannedStylesheetLink[] {
  return scanLinkPrefetches(html, baseUrl).stylesheets;
}

function stubOutbound(
  responses: Record<string, { status: number; body: string; headers?: Record<string, string> }>,
): { override: SandboxOutboundOverride; calls: string[] } {
  const calls: string[] = [];
  const fetcher: Fetcher = {
    async fetch(input: RequestInfo | URL): Promise<Response> {
      const req = input instanceof Request ? input : new Request(input);
      calls.push(req.url);
      const entry = responses[req.url];
      if (!entry) return new Response("missing", { status: 404 });
      return new Response(entry.body, {
        status: entry.status,
        headers: { "content-type": "text/css", ...(entry.headers ?? {}) },
      });
    },
  } as Fetcher;
  const override: SandboxOutboundOverride = {
    external: false,
    parent: () => fetcher,
    loaded: () => fetcher,
    session: () => ({ outbound: async () => new Response("", { status: 404 }), cancelBodies() {} }),
    final: () => Promise.resolve(new Response("", { status: 404 })),
  };
  return { override, calls };
}

const tick = (ms = 20) => new Promise((r) => setTimeout(r, ms));

function plainOverride(fetcher: Fetcher): SandboxOutboundOverride {
  const empty = () => new Response("", { status: 404 });
  return {
    external: false,
    parent: () => fetcher,
    loaded: () => fetcher,
    session: () => ({ outbound: async () => empty(), cancelBodies() {} }),
    final: async () => empty(),
  };
}

function earlyJob(override: SandboxOutboundOverride, cspHeaders: string[] = []) {
  return createEarlyStylesheetPrefetch({
    pageUrl: "https://example.com/",
    pageOrigin: "https://example.com",
    connectionId: "",
    mainFrameId: "f1",
    mainLoaderId: "l1",
    extraHeaders: {},
    cookieKey: "",
    cspHeaders,
    sandboxOutbound: override,
  });
}

function classicScript(
  url: string,
  flags: { async?: boolean; defer?: boolean; kind?: "classic" | "module" } = {},
) {
  return {
    url,
    kind: flags.kind ?? ("classic" as const),
    async: !!flags.async,
    defer: !!flags.defer,
    crossOrigin: null,
    integrity: null,
    nonce: null,
  };
}

function gatedFetcher() {
  const calls: string[] = [];
  const gates: Array<() => void> = [];
  const fetcher: Fetcher = {
    async fetch(input: RequestInfo | URL): Promise<Response> {
      const url = input instanceof Request ? input.url : String(input);
      calls.push(url);
      if (url.includes("/slow")) {
        await new Promise<void>((resolve) => gates.push(resolve));
        return new Response("a{}", { status: 200, headers: { "content-type": "text/css" } });
      }
      const type = url.endsWith(".js") ? "application/javascript" : "font/woff2";
      return new Response("x", { status: 200, headers: { "content-type": type } });
    },
    connect(): Socket {
      throw new Error("unexpected connect");
    },
  };
  return { override: plainOverride(fetcher), gates, calls };
}

describe("scanLinkPrefetches", () => {
  it("extracts render-blocking stylesheet links and skips comments, noscript, print, and disabled", () => {
    const html = `<!doctype html><head>
      <!-- <link rel="stylesheet" href="/commented.css"> -->
      <noscript><link rel="stylesheet" href="/noscript.css"></noscript>
      <template><link rel="stylesheet" href="/template.css"></template>
      <textarea><link rel="stylesheet" href="/textarea.css"></textarea>
      <title><link rel="stylesheet" href="/title.css"></title>
      <iframe><link rel="stylesheet" href="/iframe-fallback.css"></iframe>
      <template><template></template><link rel="stylesheet" href="/nested-template.css"></template>
      <div data-html='<link rel="stylesheet" href="/attr.css">'></div>
      <script>const s = '<link rel="stylesheet" href="/in-script.css">';</script>
      <link rel="stylesheet" href="/a.css?x=1&amp;y=2">
      <link rel="stylesheet" href="/b.css" crossorigin>
      <link rel="stylesheet" href="/c.css" crossorigin="use-credentials" media="screen">
      <link rel="stylesheet" href="/print.css" media="print">
      <link rel="alternate stylesheet" href="/alt.css">
      <link rel="stylesheet" href="/disabled.css" disabled>
      <link rel="stylesheet" href="/a.css?x=1&amp;y=2">
    </head>`;
    const scanned = scanLinkPrefetches(html, "https://example.com/dir/page");
    expect(scanned.stylesheets).toEqual([
      { url: "https://example.com/a.css?x=1&y=2", corsMode: "no-cors" },
      { url: "https://example.com/b.css", corsMode: "cors" },
      { url: "https://example.com/c.css", corsMode: "cors" },
    ]);
    expect(scanned.preloadScripts).toEqual([]);
  });

  it("resolves later links of a document in pieces against its first base", () => {
    const collector = new LinkPrefetchCollector("https://example.com/dir/page");
    const scanner = new LinkTagScanner(
      (attrs) => collector.visit(attrs),
      undefined,
      (href) => collector.setBase(new URL(href, "https://example.com/dir/page").href),
    );
    const html =
      '<link rel="stylesheet" href="a.css"><base target="_top"><base href="/one/">' +
      '<link rel="stylesheet" href="b.css"><base href="/two/"><link rel="stylesheet" href="c.css">';
    for (let at = 0; at < html.length; at += 7) scanner.push(html.slice(at, at + 7));
    expect(collector.stylesheets.map((link) => link.url)).toEqual([
      "https://example.com/dir/a.css",
      "https://example.com/one/b.css",
      "https://example.com/one/c.css",
    ]);
  });

  it("decodes character references once, so an escaped ampersand stays escaped", () => {
    const html = `<link rel="stylesheet" href="/d.css?a=1&#38;amp;b=2"><link rel="stylesheet" href="/e.css?a=1&#38;b=2">`;
    expect(scanLinkPrefetches(html, "https://example.com/dir/page").stylesheets).toEqual([
      { url: "https://example.com/d.css?a=1&amp;b=2", corsMode: "no-cors" },
      { url: "https://example.com/e.css?a=1&b=2", corsMode: "no-cors" },
    ]);
  });

  it("extracts preload as=script links while skipping non-script preloads, comments, and textarea", () => {
    const html = `<!doctype html><head>
      <!-- <link rel="preload" as="script" href="/commented.js"> -->
      <textarea><link rel="preload" as="script" href="/in-textarea.js"></textarea>
      <iframe><link rel="preload" as="script" href="/in-iframe.js"></iframe>
      <template><template></template><link rel="preload" as="script" href="/in-nested-template.js"></template>
      <div data-x='<link rel="preload" as="script" href="/in-attr.js">'></div>
      <link rel="preload" as="style" href="/style.css">
      <link rel="preload" as="script" href="/chunk-a.js">
      <link rel="preload" as="script" href="/chunk-a.js">
      <link rel="preload" as="SCRIPT" href="https://cdn.example.com/chunk-b.js?v=1&amp;x=2">
    </head>`;
    const scanned = scanLinkPrefetches(html, "https://example.com/app/");
    expect(scanned.preloadScripts).toEqual([
      "https://example.com/chunk-a.js",
      "https://cdn.example.com/chunk-b.js?v=1&x=2",
    ]);
    expect(scanned.stylesheets).toEqual([]);
  });

  it("extracts head stylesheet and preload links from documents larger than 4 MB and respects plaintext", () => {
    const bigBody = "<p>hello</p>".repeat(400_000); // ~4.8 MB
    const html = `<!doctype html><head>
      <LINK REL="stylesheet" HREF="/head.css" crossorigin>
      <link rel="preload" as="script" href="/boot.js">
      <plaintext><link rel="stylesheet" href="/after-plaintext.css">
    </head><body>${bigBody}</body>`;
    const scanned = scanLinkPrefetches(html, "https://example.com/spec/");
    expect(scanned.stylesheets).toEqual([
      { url: "https://example.com/head.css", corsMode: "cors" },
    ]);
    expect(scanned.preloadScripts).toEqual(["https://example.com/boot.js"]);
  });

  it("applies the same filter and skip rules to stylesheet and preload links in one pass", () => {
    const html = `<noscript><link rel="stylesheet" href="/n.css"></noscript>
      <template><template></template><link rel="stylesheet" href="/t.css"><link rel="preload" as="script" href="/t.js"></template>
      <link rel="alternate stylesheet" href="/alt.css">
      <link rel="stylesheet" href="/p.css" media="print">
      <link rel="stylesheet" href="/d.css" disabled>
      <link rel="stylesheet" href="/ok.css">
      <link rel="preload" as="script" href="/ok.js">`;
    expect(scanLinkPrefetches(html, "https://example.com/")).toEqual({
      stylesheets: [{ url: "https://example.com/ok.css", corsMode: "no-cors" }],
      preloadScripts: ["https://example.com/ok.js"],
      preloadStyles: [],
      preloadFonts: [],
      modulePreloads: [],
      scripts: [],
    });
  });

  it("reports scripts, modulepreload and style/font preloads, skipping hidden and unknown tags", () => {
    const html = `<!doctype html><head>
      <!-- <script src="/comment.js"></script> -->
      <noscript><script src="/noscript.js"></script></noscript>
      <template><script src="/template.js"></script></template>
      <textarea><script src="/textarea.js"></script></textarea>
      <title><script src="/title.js"></script></title>
      <script>const s = '<script src="/in-script.js"></script>';</script>
      <script src="/block.js"></script>
      <script src="/nomodule.js" nomodule></script>
      <script src="/unknown.js" type="application/json"></script>
      <script src="/async.js" async></script>
      <script src="/defer.js" defer></script>
      <script src="/mod.js" type="module"></script>
      <base href="/sub/">
      <script src="after-base.js" crossorigin integrity="sha256-x"></script>
      <link rel="modulepreload" href="m.js">
      <link rel="preload" as="style" href="s.css">
      <link rel="preload" as="font" href="f.woff2" crossorigin>
      <link rel="preload" as="script" href="p.js">
    </head>`;
    const scanned = scanLinkPrefetches(html, "https://example.com/dir/page");
    expect(scanned.scripts.map((s) => [s.url, s.kind, s.async, s.defer])).toEqual([
      ["https://example.com/block.js", "classic", false, false],
      ["https://example.com/async.js", "classic", true, false],
      ["https://example.com/defer.js", "classic", false, true],
      ["https://example.com/mod.js", "module", false, false],
      ["https://example.com/sub/after-base.js", "classic", false, false],
    ]);
    expect(scanned.scripts[4]?.crossOrigin).toBe("");
    expect(scanned.scripts[4]?.integrity).toBe("sha256-x");
    expect(scanned.modulePreloads).toEqual([
      { url: "https://example.com/sub/m.js", corsMode: "no-cors" },
    ]);
    expect(scanned.preloadStyles).toEqual([
      { url: "https://example.com/sub/s.css", corsMode: "no-cors" },
    ]);
    expect(scanned.preloadFonts).toEqual([
      { url: "https://example.com/sub/f.woff2", corsMode: "cors" },
    ]);
    expect(scanned.preloadScripts).toEqual(["https://example.com/sub/p.js"]);
  });

  it("only ends a raw script block on a complete closing tag name", () => {
    const markup =
      `<script type="application/json">{"example":"</scriptx><link rel=stylesheet href=/ghost.css>"}</script>` +
      `<link rel=stylesheet href=/real.css>`;
    for (const html of [markup, markup + " ".repeat(4 * 1024 * 1024)]) {
      expect(scanLinkPrefetches(html, "https://example.com/").stylesheets).toEqual([
        { url: "https://example.com/real.css", corsMode: "no-cors" },
      ]);
    }
  });
});

describe("startStylesheetPrefetch", () => {
  it("serves prefetched 200 stylesheets once for matching cors mode and skips CSP-restricted docs", async () => {
    const { override, calls } = stubOutbound({
      "https://example.com/a.css": {
        status: 200,
        body: "body { color: red; }",
        headers: { "x-kitesurf-cors": "clean" },
      },
      "https://example.com/redir.css": {
        status: 302,
        body: "",
        headers: { location: "https://example.com/a.css" },
      },
    });
    const html = `<link rel="stylesheet" href="/a.css"><link rel="stylesheet" href="/redir.css">`;

    // CSP restricting style-src disables speculative prefetch.
    const blocked = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(html, "https://example.com/"),
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: ["style-src 'self'"],
      sandboxOutbound: override,
    });
    expect(blocked).toBeNull();
    expect(calls).toEqual([]);

    const prefetched = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(html, "https://example.com/"),
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: [],
      sandboxOutbound: override,
    });
    expect(prefetched).not.toBeNull();

    const makeReq = (url: string, corsMode = "no-cors", credentials = "same-origin") => ({
      url,
      method: "GET",
      headers: [
        ["x-kitesurf-resource-type", "Stylesheet"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-stylesheet-cors", corsMode],
        ["x-kitesurf-credentials", credentials],
      ] as Array<[string, string]>,
      body: null,
    });

    // Wrong corsMode or credentials mode misses cleanly without consuming the real entry.
    expect(prefetched!.take(makeReq("https://example.com/a.css", "cors"))).toBeNull();
    expect(prefetched!.take(makeReq("https://example.com/a.css", "no-cors", "include"))).toBeNull();

    const hit = await prefetched!.take(makeReq("https://example.com/a.css"));
    expect(hit).not.toBeNull();
    expect(await hit!.text()).toBe("body { color: red; }");
    expect(hit!.headers.get("x-kitesurf-cors")).toBe("clean");

    // One-shot: second request misses.
    expect(prefetched!.take(makeReq("https://example.com/a.css"))).toBeNull();

    // A redirect is handed over once, so the page follows it instead of fetching it again.
    const redir = await prefetched!.take(makeReq("https://example.com/redir.css"));
    expect(redir).not.toBeNull();
    expect(redir!.status).toBe(302);
    expect(redir!.headers.get("location")).toBe("https://example.com/a.css");
    expect(prefetched!.take(makeReq("https://example.com/redir.css"))).toBeNull();
    // One upstream request per stylesheet, the redirect included.
    expect(calls.filter((url) => url.endsWith("/a.css"))).toHaveLength(1);
    expect(calls.filter((url) => url.endsWith("/redir.css"))).toHaveLength(1);

    prefetched!.cancel();
  });

  it("does not send jar cookies on anonymous cross-origin stylesheet prefetch", async () => {
    const connId = "stylesheet-cookie-regression";
    const jar = createCookieJar();
    jar.setFromHeader("https://sheet.test/", "sid=dummy; Secure; SameSite=None; Path=/");
    registerCookieJar(connId, jar);
    const seen: Array<string | null> = [];
    const sandboxOutbound = createSandboxOutboundOverride(
      {
        SandboxOutbound() {
          throw new Error("Unexpected loaded-worker fetch");
        },
      },
      { FONT_ASSETS: { fetch: async () => new Response(null, { status: 404 }) } },
      {
        fetch: async (req) => {
          seen.push(req.headers.get("cookie"));
          return new Response("a {}", {
            headers: {
              "content-type": "text/css",
              "access-control-allow-origin": "*",
            },
          });
        },
      },
    );
    const html = '<link rel="stylesheet" crossorigin href="https://sheet.test/a.css">';
    const job = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(html, "https://page.test/"),
      pageUrl: "https://page.test/",
      pageOrigin: "https://page.test",
      connectionId: connId,
      cookieKey: connId,
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cspHeaders: [],
      sandboxOutbound,
    });
    try {
      const hit = await job?.take({
        url: "https://sheet.test/a.css",
        method: "GET",
        headers: [
          ["x-kitesurf-resource-type", "Stylesheet"],
          ["x-kitesurf-initiator", "parser"],
          ["x-kitesurf-stylesheet-cors", "cors"],
          ["x-kitesurf-credentials", "same-origin"],
        ],
        body: null,
      });
      expect(hit).not.toBeNull();
      expect(seen).toEqual([null]);
    } finally {
      job?.cancel();
      unregisterCookieJar(connId);
    }
  });

  it("charges parked stylesheet body chunks against the shared read budget before EOF", async () => {
    const initial = inFlightReadBytes();
    let finish = () => {};
    let markBuffered = () => {};
    const buffered = new Promise<void>((resolve) => {
      markBuffered = resolve;
    });
    let first = true;
    const body = new ReadableStream<Uint8Array>(
      {
        start(controller) {
          finish = () => controller.close();
        },
        pull(controller) {
          if (first) {
            first = false;
            controller.enqueue(new Uint8Array(1024));
          } else {
            markBuffered();
          }
        },
      },
      { highWaterMark: 0 },
    );
    const sandboxOutbound = createSandboxOutboundOverride(
      {
        SandboxOutbound() {
          throw new Error("Unexpected loaded-worker fetch");
        },
      },
      { FONT_ASSETS: { fetch: async () => new Response(null, { status: 404 }) } },
      {
        fetch: async () => new Response(body, { headers: { "content-type": "text/css" } }),
      },
    );
    const html = '<link rel="stylesheet" href="https://sheet.test/slow.css">';
    const job = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(html, "https://page.test/"),
      pageUrl: "https://page.test/",
      pageOrigin: "https://page.test",
      connectionId: "stylesheet-budget-regression",
      cookieKey: "stylesheet-budget-regression",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cspHeaders: [],
      sandboxOutbound,
    });
    try {
      await buffered;
      expect(inFlightReadBytes() - initial).toBe(1024);
    } finally {
      finish();
      job?.cancel();
    }
  });

  it("streams stylesheets over the batch budget or content-length cap without refetching", async () => {
    const threeMbA = `/*a*/${"a".repeat(3 * 1024 * 1024)}`;
    const threeMbB = `/*b*/${"b".repeat(3 * 1024 * 1024)}`;
    const fiveMb = `/*c*/${"c".repeat(5 * 1024 * 1024)}`;
    const { override, calls } = stubOutbound({
      "https://example.com/one.css": { status: 200, body: threeMbA },
      "https://example.com/two.css": { status: 200, body: threeMbB },
      "https://example.com/huge.css": {
        status: 200,
        body: fiveMb,
        headers: { "content-length": String(fiveMb.length) },
      },
    });
    const html = [
      '<link rel="stylesheet" href="/one.css">',
      '<link rel="stylesheet" href="/two.css">',
      '<link rel="stylesheet" href="/huge.css">',
    ].join("");
    const prefetched = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(html, "https://example.com/"),
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: [],
      sandboxOutbound: override,
    });
    expect(prefetched).not.toBeNull();
    const makeReq = (url: string) => ({
      url,
      method: "GET",
      headers: [
        ["x-kitesurf-resource-type", "Stylesheet"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-stylesheet-cors", "no-cors"],
        ["x-kitesurf-credentials", "same-origin"],
      ] as Array<[string, string]>,
      body: null,
    });
    try {
      const [r1, r2, r3] = await Promise.all([
        prefetched!.take(makeReq("https://example.com/one.css")),
        prefetched!.take(makeReq("https://example.com/two.css")),
        prefetched!.take(makeReq("https://example.com/huge.css")),
      ]);
      expect(r1?.status).toBe(200);
      expect(r2?.status).toBe(200);
      expect(r3?.status).toBe(200);
      expect(await r1!.text()).toBe(threeMbA);
      expect(await r2!.text()).toBe(threeMbB);
      expect(await r3!.text()).toBe(fiveMb);
      expect(calls.filter((u) => u.endsWith("/one.css"))).toHaveLength(1);
      expect(calls.filter((u) => u.endsWith("/two.css"))).toHaveLength(1);
      expect(calls.filter((u) => u.endsWith("/huge.css"))).toHaveLength(1);
    } finally {
      prefetched!.cancel();
    }
  });

  it("cancels unclaimed streaming stylesheet bodies on cancel()", async () => {
    let streamCancelled = false;
    let bodyReady = () => {};
    const fetched = new Promise<void>((resolve) => {
      bodyReady = resolve;
    });
    const body = new ReadableStream<Uint8Array>({
      cancel() {
        streamCancelled = true;
      },
    });
    const fetcher: Fetcher = {
      async fetch(): Promise<Response> {
        bodyReady();
        return new Response(body, {
          status: 200,
          headers: {
            "content-type": "text/css",
            "content-length": String(5 * 1024 * 1024),
          },
        });
      },
      connect(): Socket {
        throw new Error("unexpected connect");
      },
    };
    const override: SandboxOutboundOverride = {
      external: false,
      parent: () => fetcher,
      loaded: () => fetcher,
      session: () => ({
        outbound: async () => new Response("", { status: 404 }),
        cancelBodies() {},
      }),
      final: () => Promise.resolve(new Response("", { status: 404 })),
    };
    const html = '<link rel="stylesheet" href="/huge.css">';
    const job = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(html, "https://example.com/"),
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: [],
      sandboxOutbound: override,
    });
    await fetched;
    job!.cancel();
    await new Promise((r) => setTimeout(r, 10));
    expect(streamCancelled).toBe(true);
  });

  it("cancels a claimed-but-unread streaming stylesheet body on cancel()", async () => {
    let streamCancelled = false;
    const body = new ReadableStream<Uint8Array>({
      start(c) {
        c.enqueue(new Uint8Array(1024));
      },
      cancel() {
        streamCancelled = true;
      },
    });
    const fetcher: Fetcher = {
      async fetch(): Promise<Response> {
        return new Response(body, {
          status: 404,
          headers: {
            "content-type": "text/css",
            "content-length": String(5 * 1024 * 1024),
          },
        });
      },
      connect(): Socket {
        throw new Error("unexpected connect");
      },
    };
    const override: SandboxOutboundOverride = {
      external: false,
      parent: () => fetcher,
      loaded: () => fetcher,
      session: () => ({
        outbound: async () => new Response("", { status: 404 }),
        cancelBodies() {},
      }),
      final: () => Promise.resolve(new Response("", { status: 404 })),
    };
    const html = '<link rel="stylesheet" href="/gone.css">';
    const job = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(html, "https://example.com/"),
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: [],
      sandboxOutbound: override,
    });
    const resp = await job!.take({
      url: "https://example.com/gone.css",
      method: "GET",
      headers: [
        ["x-kitesurf-resource-type", "Stylesheet"],
        ["x-kitesurf-initiator", "parser"],
        ["x-kitesurf-stylesheet-cors", "no-cors"],
        ["x-kitesurf-credentials", "same-origin"],
      ],
      body: null,
    });
    expect(resp?.status).toBe(404);
    job!.cancel();
    await new Promise((r) => setTimeout(r, 10));
    expect(streamCancelled).toBe(true);
  });

  it("prefetches scripts, modules and fonts early and hands each fetch over once", async () => {
    const { override, calls } = stubOutbound({
      "https://example.com/a.js": {
        status: 200,
        body: "console.log(1)",
        headers: { "content-type": "application/javascript" },
      },
      "https://example.com/m.js": {
        status: 200,
        body: "export const x = 1;",
        headers: { "content-type": "application/javascript" },
      },
      "https://example.com/f.woff2": {
        status: 200,
        body: "font",
        headers: { "content-type": "font/woff2" },
      },
    });
    const job = createEarlyStylesheetPrefetch({
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: [],
      sandboxOutbound: override,
    });
    const script = {
      url: "https://example.com/a.js",
      kind: "classic" as const,
      async: false,
      defer: false,
      crossOrigin: null,
      integrity: null,
      nonce: null,
    };
    job.addScript(script);
    job.addResource("Module", "https://example.com/m.js", "cors");
    job.addResource("Font", "https://example.com/f.woff2", "no-cors");
    job.finalize([], [], {
      modules: [{ url: "https://example.com/m.js", corsMode: "cors" }],
      fonts: [{ url: "https://example.com/f.woff2", corsMode: "no-cors" }],
      scripts: [script],
      metaCsp: [],
    });
    const desc = {
      src: "https://example.com/a.js",
      kind: "classic" as const,
      defer: false,
      async: false,
      body: "",
    };
    const fetched = await job.takeScript(desc, "https://example.com/");
    expect(fetched?.prefetchedSource).toBe("console.log(1)");
    expect(job.takeScript(desc, "https://example.com/")).toBeNull();
    const mod = await job.takeModule("https://example.com/m.js");
    expect(await mod?.text()).toBe("export const x = 1;");
    const font = await job.take({
      url: "https://example.com/f.woff2",
      method: "GET",
      headers: [
        ["x-kitesurf-resource-type", "Font"],
        ["x-kitesurf-initiator", "parser"],
      ],
      body: null,
    });
    expect(await font?.text()).toBe("font");
    expect(calls.filter((u) => u.endsWith("/a.js"))).toHaveLength(1);
    expect(calls.filter((u) => u.endsWith("/m.js"))).toHaveLength(1);
    expect(calls.filter((u) => u.endsWith("/f.woff2"))).toHaveLength(1);
    job.cancel();
  });

  it("cancels early script fetches when a later CSP meta forbids scripts", () => {
    const { override, calls } = stubOutbound({});
    const job = createEarlyStylesheetPrefetch({
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: [],
      sandboxOutbound: override,
    });
    const script = {
      url: "https://example.com/blocked.js",
      kind: "classic" as const,
      async: true,
      defer: false,
      crossOrigin: null,
      integrity: null,
      nonce: null,
    };
    job.addScript(script);
    job.finalize([], [], { scripts: [script], metaCsp: ["script-src 'none'"] });
    expect(calls).toEqual([]);
    expect(
      job.takeScript(
        {
          src: "https://example.com/blocked.js",
          kind: "classic",
          defer: false,
          async: true,
          body: "",
        },
        "https://example.com/",
      ),
    ).toBeNull();
    job.cancel();
  });

  it("starts async, defer and module scripts before finalize", async () => {
    const { override, calls } = gatedFetcher();
    const job = earlyJob(override);
    job.addScript(classicScript("https://example.com/a.js", { async: true }));
    job.addScript(classicScript("https://example.com/d.js", { defer: true }));
    job.addScript(classicScript("https://example.com/m.js", { kind: "module" }));
    await tick();
    for (const path of ["/a.js", "/d.js", "/m.js"]) {
      expect(calls.some((u) => u.endsWith(path))).toBe(true);
    }
    job.cancel();
  });

  it("runs a blocking script before a waiting async one", async () => {
    const { override, gates, calls } = gatedFetcher();
    const job = earlyJob(override);
    for (let i = 0; i < 8; i++)
      job.addLinks([{ url: `https://example.com/slow${i}.css`, corsMode: "no-cors" }]);
    await tick(10);
    job.addScript(classicScript("https://example.com/async.js", { async: true }));
    job.addScript(classicScript("https://example.com/slow-block.js"));
    gates.shift()!();
    await tick();
    expect(calls).toContain("https://example.com/slow-block.js");
    expect(calls).not.toContain("https://example.com/async.js");
    for (const gate of gates.splice(0)) gate();
    job.cancel();
  });

  it("checks meta CSP before fetching later scripts and fetches allowed ones once", async () => {
    const { override, calls } = gatedFetcher();
    const job = earlyJob(override);
    const bad = classicScript("https://other.test/bad.js");
    const ok = classicScript("https://example.com/ok.js");
    job.addMetaCsp("script-src 'self'");
    job.addScript(bad);
    job.addScript(ok);
    await tick();
    expect(calls).not.toContain("https://other.test/bad.js");
    job.finalize([], [], { scripts: [bad, ok], metaCsp: ["script-src 'self'"] });
    const desc = {
      src: "https://example.com/ok.js",
      kind: "classic" as const,
      defer: false,
      async: false,
      body: "",
    };
    expect((await job.takeScript(desc, "https://example.com/"))?.prefetchedSource).toBe("x");
    expect(calls.filter((u) => u.endsWith("/ok.js"))).toHaveLength(1);
    job.cancel();
  });

  it("does not fetch an entry still waiting when a meta CSP blocks it", async () => {
    const { override, gates, calls } = gatedFetcher();
    const job = earlyJob(override);
    for (let i = 0; i < 8; i++)
      job.addLinks([{ url: `https://example.com/slow${i}.css`, corsMode: "no-cors" }]);
    await tick(10);
    job.addResource("Font", "https://example.com/f.woff2", "no-cors");
    job.addMetaCsp("font-src 'none'");
    for (const gate of gates.splice(0)) gate();
    await tick();
    expect(calls).not.toContain("https://example.com/f.woff2");
    job.cancel();
  });

  it("blocks a font and a module when the header CSP forbids them", async () => {
    const { override, calls } = gatedFetcher();
    const job = earlyJob(override, ["font-src 'none'; script-src 'none'"]);
    job.addResource("Font", "https://example.com/f.woff2", "no-cors");
    job.addResource("Module", "https://example.com/m.js", "cors");
    job.finalize([], [], {
      modules: [{ url: "https://example.com/m.js", corsMode: "cors" }],
      fonts: [{ url: "https://example.com/f.woff2", corsMode: "no-cors" }],
    });
    await tick();
    expect(calls).toEqual([]);
    job.cancel();
  });

  it("cancels every unused response body when entries are dropped", async () => {
    let cancelled = 0;
    const fetcher: Fetcher = {
      async fetch() {
        const body = new ReadableStream<Uint8Array>({
          pull() {
            return new Promise(() => {});
          },
          cancel() {
            cancelled++;
          },
        });
        return new Response(body, {
          status: 200,
          headers: { "content-type": "font/woff2" },
        });
      },
      connect(): Socket {
        throw new Error("unexpected connect");
      },
    };
    const job = earlyJob(plainOverride(fetcher));
    job.addResource("Font", "https://example.com/f.woff2", "no-cors");
    job.addResource("Module", "https://example.com/m.js", "cors");
    await tick(10);
    job.finalize([], [], { fonts: [], modules: [] });
    await tick(10);
    expect(cancelled).toBe(2);
    job.cancel();
  });
  it("stops buffering once replay streams saturate the 4 MiB batch budget", async () => {
    const pullsByUrl = new Map<string, number>();
    const chunk = new Uint8Array(2 * 1024 * 1024);
    const fetcher: Fetcher = {
      async fetch(input: RequestInfo | URL): Promise<Response> {
        const url =
          typeof input === "string" ? input : input instanceof URL ? input.href : input.url;
        let sent = 0;
        const body = new ReadableStream<Uint8Array>(
          {
            pull(c) {
              pullsByUrl.set(url, (pullsByUrl.get(url) ?? 0) + 1);
              if (sent < 3) {
                sent++;
                c.enqueue(chunk);
              } else {
                c.close();
              }
            },
          },
          { highWaterMark: 0 },
        );
        return new Response(body, {
          status: 200,
          headers: { "content-type": "text/css" },
        });
      },
      connect(): Socket {
        throw new Error("unexpected connect");
      },
    };
    const override: SandboxOutboundOverride = {
      external: false,
      parent: () => fetcher,
      loaded: () => fetcher,
      session: () => ({
        outbound: async () => new Response("", { status: 404 }),
        cancelBodies() {},
      }),
      final: () => Promise.resolve(new Response("", { status: 404 })),
    };
    // 16 links (> MAX_PREFETCH_CONCURRENCY=8): wave 1 saturates the 4 MiB batch
    // budget and keeps those replay bytes charged, so wave 2 must not pull any chunks.
    const links = Array.from(
      { length: 16 },
      (_, i) => `<link rel="stylesheet" href="/s${i}.css">`,
    ).join("");
    const job = startStylesheetPrefetch({
      scannedLinks: scannedLinksOf(links, "https://example.com/"),
      pageUrl: "https://example.com/",
      pageOrigin: "https://example.com",
      connectionId: "",
      mainFrameId: "f1",
      mainLoaderId: "l1",
      extraHeaders: {},
      cookieKey: "",
      cspHeaders: [],
      sandboxOutbound: override,
    });
    await new Promise((r) => setTimeout(r, 50));
    const wave2Pulls = Array.from(
      { length: 8 },
      (_, i) => pullsByUrl.get(`https://example.com/s${i + 8}.css`) ?? 0,
    );
    expect(wave2Pulls).toEqual([0, 0, 0, 0, 0, 0, 0, 0]);
    job!.cancel();
  });
});
