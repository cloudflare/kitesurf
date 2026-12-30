// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, it, expect } from "vitest";
import { buildDocumentGate } from "../src/eval/script-gate.ts";
import { createGateService } from "../src/eval/gate-service.ts";
import {
  createSandboxOutboundOverride,
  type SandboxOutboundEnv,
  type SandboxOutboundExports,
} from "../src/eval/outbound.ts";
import type { ExternalOutbound } from "../src/eval/external-outbound.ts";
import type { DocumentGate, GateRequest } from "@kitesurf/jsrpc-types/page-script";
import type { DocScan } from "../src/wasm.ts";

const PAGE = "https://example.com/app/index.html";
const env: SandboxOutboundEnv = {
  FONT_ASSETS: { fetch: async () => new Response(null, { status: 404 }) },
};
const exports: SandboxOutboundExports = {
  SandboxOutbound: () => {
    throw new Error("loaded outbound is not used here");
  },
};

function scan(overrides: Partial<DocScan> = {}): DocScan {
  return {
    title: "",
    baseHref: null,
    metaCsp: [],
    importMaps: [],
    scripts: [],
    iframes: [],
    modulePreloads: [],
    ...overrides,
  };
}

function gate(
  overrides: Parameters<typeof buildDocumentGate>[0] extends infer T ? Partial<T> : never = {},
): DocumentGate {
  return buildDocumentGate({
    documentUrl: PAGE,
    gateId: "gate-1",
    frameId: "frame-1",
    sources: { scan: scan() },
    ...overrides,
  });
}

type ResponseEntry = Response | ((request: Request) => Response | Promise<Response>);
function service(
  documentGate: DocumentGate,
  responses: Record<string, ResponseEntry>,
  seen?: Array<{ path: string; origin: string | null }>,
) {
  const externalOutbound: ExternalOutbound = {
    async fetch(request) {
      const path = new URL(request.url).pathname;
      seen?.push({ path, origin: request.headers.get("origin") });
      const entry = responses[path];
      if (!entry) return new Response("not found", { status: 404 });
      if (typeof entry === "function") return entry(request);
      return entry.clone();
    },
  };
  const sandboxOutbound = createSandboxOutboundOverride(exports, env, externalOutbound);
  return createGateService({ gate: documentGate, sandboxOutbound });
}
async function sha256Base64(text: string): Promise<string> {
  const digest = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(text));
  let binary = "";
  for (const byte of new Uint8Array(digest)) binary += String.fromCharCode(byte);
  return btoa(binary);
}
const REDIRECT =
  (location: string): ResponseEntry =>
  () =>
    new Response(null, { status: 302, headers: { location } });
const CSS = (body: string, extra: Record<string, string> = {}): Response =>
  new Response(body, { headers: { "content-type": "text/css", ...extra } });
const JS = (body: string): Response =>
  new Response(body, { headers: { "content-type": "text/javascript" } });

function scriptRequest(requestId: string, overrides: Partial<GateRequest> = {}): GateRequest {
  return {
    requestId,
    kind: "script",
    url: "https://example.com/app.js",
    integrity: null,
    nonce: null,
    body: null,
    module: false,
    corsMode: "no-cors",
    runtimeInserted: false,
    ...overrides,
  } as GateRequest;
}

describe("buildDocumentGate", () => {
  it("snapshots policy and base so later scan changes cannot alter the record", () => {
    const documentScan = scan({ metaCsp: ["script-src 'self'"], baseHref: "/base/" });
    const documentGate = buildDocumentGate({
      documentUrl: PAGE,
      gateId: "gate-snapshot",
      sources: { scan: documentScan },
      sandbox: { scripts: true, sameOrigin: true, forms: true, topNavigation: true },
    });
    documentScan.metaCsp.push("default-src 'none'");
    documentScan.metaCsp[0] = "script-src 'none'";
    documentScan.baseHref = "/moved/";

    expect(documentGate.policies.enforced).toEqual(["script-src 'self'"]);
    expect(documentGate.baseUrl).toBe("https://example.com/base/");
    expect(documentGate.sandboxScripts).toBe(true);
    expect(documentGate.evalAllowed).toBe(false);
  });

  it("hides nonce attributes only for a header policy, not a meta policy", () => {
    const header = buildDocumentGate({
      documentUrl: PAGE,
      sources: { csp: "script-src 'nonce-abc'", scan: scan() },
    });
    const meta = buildDocumentGate({
      documentUrl: PAGE,
      sources: { scan: scan({ metaCsp: ["script-src 'nonce-abc'"] }) },
    });
    expect(header.hideNonceAttribute).toBe(true);
    expect(meta.hideNonceAttribute).toBe(false);
  });

  it("records eval permission from script-src and marks disabled scripts", () => {
    const allowed = buildDocumentGate({
      documentUrl: PAGE,
      sources: { scan: scan({ metaCsp: ["script-src 'unsafe-eval'"] }) },
      scriptExecutionDisabled: true,
    });
    expect(allowed.evalAllowed).toBe(true);
    expect(allowed.scriptExecutionDisabled).toBe(true);
    expect(allowed.sandboxScripts).toBe(true);
  });
});

describe("createGateService", () => {
  it("returns an approved body only when the response passes the gate", async () => {
    const documentGate = gate({ sources: { scan: scan({ metaCsp: ["script-src 'self'"] }) } });
    const svc = service(documentGate, {
      "/app.js": new Response("window.ok = 1;", {
        headers: { "content-type": "text/javascript" },
      }),
    });
    const reply = await svc.handle(scriptRequest("req-1"));
    expect(reply).toEqual({
      requestId: "req-1",
      allowed: true,
      body: "window.ok = 1;",
    });
  });

  it("refuses a blocked script without putting a body in the reply", async () => {
    const documentGate = gate({ sources: { scan: scan({ metaCsp: ["script-src 'none'"] }) } });
    const svc = service(documentGate, {
      "/app.js": new Response("window.ok = 1;", {
        headers: { "content-type": "text/javascript" },
      }),
    });
    const reply = await svc.handle(scriptRequest("req-blocked"));
    expect(reply.allowed).toBe(false);
    if (!reply.allowed) {
      expect(reply.reason).toBe("csp");
      expect(reply.message).toContain("Content Security Policy");
    }
    expect("body" in reply).toBe(false);
  });

  it("refuses a wrong-MIME script and a sandboxed document", async () => {
    const documentGate = gate();
    const svc = service(documentGate, {
      "/app.js": new Response("<html></html>", {
        headers: { "content-type": "text/html", "x-content-type-options": "nosniff" },
      }),
    });
    const wrongMime = await svc.handle(scriptRequest("req-mime"));
    expect(wrongMime.allowed).toBe(false);
    if (!wrongMime.allowed) expect(wrongMime.reason).toBe("nosniff");

    const sandboxed = gate({
      sandbox: { scripts: false, sameOrigin: true, forms: true, topNavigation: true },
    });
    const sandboxReply = await service(sandboxed, {}).handle(scriptRequest("req-sandbox"));
    expect(sandboxReply.allowed).toBe(false);
    if (!sandboxReply.allowed) expect(sandboxReply.reason).toBe("sandbox");
  });

  it("rejects a reused request id as replayed", async () => {
    const documentGate = gate({ sources: { scan: scan({ metaCsp: ["script-src 'self'"] }) } });
    const svc = service(documentGate, {
      "/app.js": new Response("1", { headers: { "content-type": "text/javascript" } }),
    });
    const first = await svc.handle(scriptRequest("req-replay"));
    expect(first.allowed).toBe(true);
    const second = await svc.handle(scriptRequest("req-replay"));
    expect(second.allowed).toBe(false);
    if (!second.allowed) expect(second.reason).toBe("replayed");
  });

  it("gates style links, style elements, attributes, handlers and workers", async () => {
    const documentGate = gate({
      sources: {
        scan: scan({
          metaCsp: [
            "default-src 'none'; style-src-elem 'self'; style-src-attr 'unsafe-inline'; " +
              "script-src 'self'; worker-src 'self'",
          ],
        }),
      },
    });
    const svc = service(documentGate, {
      "/site.css": new Response("p { color: red; }", {
        headers: { "content-type": "text/css" },
      }),
      "/worker.js": new Response("postMessage('ok');", {
        headers: { "content-type": "text/javascript" },
      }),
    });
    const style = await svc.handle({
      requestId: "style-1",
      kind: "style-link",
      url: "https://example.com/site.css",
      corsMode: "no-cors",
    });
    expect(style).toMatchObject({ allowed: true, body: "p { color: red; }", readable: true });
    const blockedStyle = await svc.handle({
      requestId: "style-2",
      kind: "style-link",
      url: "https://other.test/site.css",
      corsMode: "no-cors",
    });
    expect(blockedStyle.allowed).toBe(false);
    const element = await svc.handle({
      requestId: "style-3",
      kind: "style-element",
      body: "p { color: red; }",
    });
    expect(element.allowed).toBe(false);
    const attribute = await svc.handle({
      requestId: "style-4",
      kind: "style-attribute",
      body: "color: red",
    });
    expect(attribute.allowed).toBe(true);
    const handler = await svc.handle({
      requestId: "handler-1",
      kind: "handler",
      body: "alert(1)",
      name: "onclick",
    });
    expect(handler.allowed).toBe(false);
    const worker = await svc.handle({
      requestId: "worker-1",
      kind: "worker",
      url: "https://example.com/worker.js",
      module: false,
    });
    expect(worker).toMatchObject({ allowed: true, body: "postMessage('ok');" });
  });

  it("refuses handlers and javascript URLs when scripts are sandboxed or disabled", async () => {
    const sandboxed = gate({
      sandbox: { scripts: false, sameOrigin: true, forms: true, topNavigation: true },
    });
    const sandboxService = service(sandboxed, {});
    expect(
      await sandboxService.handle({
        requestId: "sb-h",
        kind: "handler",
        body: "document.body.dataset.h=1",
        name: "onclick",
      }),
    ).toMatchObject({ allowed: false, reason: "sandbox" });
    expect(
      await sandboxService.handle({
        requestId: "sb-j",
        kind: "javascript-url",
        body: "document.body.dataset.j=1",
      }),
    ).toMatchObject({ allowed: false, reason: "sandbox" });
    const disabledService = service(gate({ scriptExecutionDisabled: true }), {});
    expect(
      await disabledService.handle({
        requestId: "dis-h",
        kind: "handler",
        body: "document.body.dataset.h=1",
        name: "onclick",
      }),
    ).toMatchObject({ allowed: false, reason: "disabled" });
    expect(
      await disabledService.handle({
        requestId: "dis-j",
        kind: "javascript-url",
        body: "document.body.dataset.j=1",
      }),
    ).toMatchObject({ allowed: false, reason: "disabled" });
  });

  it("requires unsafe-hashes for a javascript URL hash and hashes the full URL", async () => {
    const code = "document.body.dataset.js=1";
    const codeHash = await sha256Base64(code);
    const urlHash = await sha256Base64("javascript:" + code);
    const withPolicy = (policy: string) =>
      service(
        gate({
          sources: { scan: scan({ metaCsp: [policy] }) },
        }),
        {},
      );
    const jsUrl = (requestId: string) => ({
      requestId,
      kind: "javascript-url" as const,
      body: code,
    });
    expect(
      await withPolicy(`script-src 'sha256-${codeHash}'`).handle(jsUrl("j-plain")),
    ).toMatchObject({ allowed: false, reason: "csp" });
    expect(await withPolicy("script-src 'unsafe-inline'").handle(jsUrl("j-inline"))).toMatchObject({
      allowed: true,
    });
    expect(
      await withPolicy(`script-src 'unsafe-hashes' 'sha256-${urlHash}'`).handle(jsUrl("j-url")),
    ).toMatchObject({ allowed: true });
    expect(
      await withPolicy(`script-src 'unsafe-hashes' 'sha256-${codeHash}'`).handle(jsUrl("j-code")),
    ).toMatchObject({ allowed: false, reason: "csp" });
    expect(
      await withPolicy("script-src 'none'; script-src-attr 'unsafe-inline'").handle(
        jsUrl("j-attr"),
      ),
    ).toMatchObject({ allowed: false, reason: "csp" });
  });

  it("reports a report-only javascript URL violation while allowing it", async () => {
    const documentGate = buildDocumentGate({
      documentUrl: PAGE,
      gateId: "gate-ro-js",
      sources: { csp: "script-src 'unsafe-inline'", cspReportOnly: "script-src 'none'" },
    });
    const reply = await service(documentGate, {}).handle({
      requestId: "j-ro",
      kind: "javascript-url",
      body: "document.body.dataset.js=1",
    });
    expect(reply.allowed).toBe(true);
    expect(reply.reportOnly).toContain("[Report Only]");
  });

  it("allows an event handler hash only with unsafe-hashes and reports report-only refusals", async () => {
    const code = "document.body.dataset.h=1";
    const hash = await sha256Base64(code);
    const handler = (requestId: string) => ({
      requestId,
      kind: "handler" as const,
      body: code,
      name: "onclick",
    });
    const hashed = service(
      gate({
        sources: { scan: scan({ metaCsp: [`script-src 'unsafe-hashes' 'sha256-${hash}'`] }) },
      }),
      {},
    );
    expect(await hashed.handle(handler("h-ok"))).toMatchObject({ allowed: true });
    const plain = service(
      gate({ sources: { scan: scan({ metaCsp: [`script-src 'sha256-${hash}'`] }) } }),
      {},
    );
    expect(await plain.handle(handler("h-plain"))).toMatchObject({ allowed: false, reason: "csp" });
    const reportOnlyGate = buildDocumentGate({
      documentUrl: PAGE,
      gateId: "gate-ro-handler",
      sources: { csp: "script-src 'unsafe-inline'", cspReportOnly: "script-src 'none'" },
    });
    const reportOnly = await service(reportOnlyGate, {}).handle(handler("h-ro"));
    expect(reportOnly.allowed).toBe(true);
    expect(reportOnly.reportOnly).toContain("[Report Only]");
  });

  it("refuses cross-origin worker scripts and checks worker redirects against worker-src", async () => {
    const crossDirect = service(gate({ sources: { scan: scan({ metaCsp: ["worker-src *"] }) } }), {
      "/worker.js": JS("postMessage('ran')"),
    });
    expect(
      await crossDirect.handle({
        requestId: "w-cross",
        kind: "worker",
        url: "https://other.test/worker.js",
        module: false,
      }),
    ).toMatchObject({ allowed: false, reason: "origin" });
    const crossRedirect = service(
      gate({ sources: { scan: scan({ metaCsp: ["worker-src 'self'"] }) } }),
      {
        "/app/start.js": REDIRECT("https://other.test/other.js"),
        "/other.js": JS("postMessage('ran')"),
      },
    );
    expect(
      await crossRedirect.handle({
        requestId: "w-redir",
        kind: "worker",
        url: "https://example.com/app/start.js",
        module: false,
      }),
    ).toMatchObject({ allowed: false, reason: "origin" });
    const pathRedirect = service(
      gate({
        sources: { scan: scan({ metaCsp: ["worker-src https://example.com/app/start.js"] }) },
      }),
      {
        "/app/start.js": REDIRECT("/app/other.js"),
        "/app/other.js": JS("postMessage('ran')"),
      },
    );
    expect(
      await pathRedirect.handle({
        requestId: "w-path",
        kind: "worker",
        url: "https://example.com/app/start.js",
        module: false,
      }),
    ).toMatchObject({ allowed: true, body: "postMessage('ran')" });
  });

  it("sees nosniff for a cross-origin stylesheet and refuses it", async () => {
    const svc = service(gate(), {
      "/bad.css": new Response("<html></html>", {
        headers: { "content-type": "text/html", "x-content-type-options": "nosniff" },
      }),
    });
    const reply = await svc.handle({
      requestId: "s-nosniff",
      kind: "style-link",
      url: "https://other.test/bad.css",
      corsMode: "no-cors",
    });
    expect(reply.allowed).toBe(false);
    if (!reply.allowed) expect(reply.reason).toBe("nosniff");
  });

  it("uses the committed document origin, opaque for a sandboxed document", async () => {
    const sandboxed = gate({
      sandbox: { scripts: true, sameOrigin: false, forms: true, topNavigation: true },
    });
    expect(sandboxed.documentOrigin).toBe("");
    const seen: Array<{ path: string; origin: string | null }> = [];
    const opaqueService = service(
      sandboxed,
      {
        "/app.js": new Response("1", {
          headers: { "content-type": "text/javascript", "access-control-allow-origin": "*" },
        }),
      },
      seen,
    );
    expect(
      await opaqueService.handle({
        requestId: "o-1",
        kind: "script",
        url: "https://other.test/app.js",
        integrity: null,
        nonce: null,
        body: null,
        module: false,
        corsMode: "cors",
        runtimeInserted: false,
      }),
    ).toMatchObject({ allowed: true });
    expect(seen).toEqual([{ path: "/app.js", origin: "null" }]);
    expect(buildDocumentGate({ documentUrl: "blob:https://example.com/id" }).documentOrigin).toBe(
      "https://example.com",
    );
    expect(buildDocumentGate({ documentUrl: "data:text/html,x" }).documentOrigin).toBe("");
    expect(
      buildDocumentGate({ documentUrl: "about:srcdoc", documentOrigin: "https://example.com" })
        .documentOrigin,
    ).toBe("https://example.com");
  });

  it("scopes request ids to the document and refuses invalid or replayed ids", async () => {
    const first = service(gate({ gateId: "gate-a" }), { "/app.js": JS("first") });
    const second = service(gate({ gateId: "gate-b" }), { "/app.js": JS("second") });
    const request = (requestId: string) => ({
      requestId,
      kind: "script" as const,
      url: "https://example.com/app.js",
      integrity: null,
      nonce: null,
      body: null,
      module: false,
      corsMode: "no-cors" as const,
      runtimeInserted: false,
    });
    expect(await first.handle(request("req-1"))).toMatchObject({
      requestId: "req-1",
      allowed: true,
      body: "first",
    });
    expect(await second.handle(request("req-1"))).toMatchObject({
      requestId: "req-1",
      allowed: true,
      body: "second",
    });
    expect(await first.handle(request("req-1"))).toMatchObject({
      allowed: false,
      reason: "replayed",
    });
    expect(await first.handle(request(""))).toMatchObject({ allowed: false, reason: "invalid" });
  });

  it("admits a stylesheet by link nonce and refuses a missing or wrong nonce", async () => {
    const svc = service(gate({ sources: { scan: scan({ metaCsp: ["style-src 'nonce-abc'"] }) } }), {
      "/site.css": CSS("p { color: red; }"),
    });
    const link = (requestId: string, nonce?: string) => ({
      requestId,
      kind: "style-link" as const,
      url: "https://example.com/site.css",
      corsMode: "no-cors" as const,
      ...(nonce === undefined ? {} : { nonce }),
    });
    expect(await svc.handle(link("s-nonce", "abc"))).toMatchObject({ allowed: true });
    expect(await svc.handle(link("s-no-nonce"))).toMatchObject({ allowed: false, reason: "csp" });
  });

  it("checks stylesheet integrity", async () => {
    const body = "p { color: red; }";
    const good = await sha256Base64(body);
    const svc = service(gate(), { "/site.css": CSS(body) });
    expect(
      await svc.handle({
        requestId: "s-sri-ok",
        kind: "style-link",
        url: "https://example.com/site.css",
        corsMode: "no-cors",
        integrity: `sha256-${good}`,
      }),
    ).toMatchObject({ allowed: true });
    const bad = await svc.handle({
      requestId: "s-sri-bad",
      kind: "style-link",
      url: "https://example.com/site.css",
      corsMode: "no-cors",
      integrity: "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=",
    });
    expect(bad.allowed).toBe(false);
    if (!bad.allowed) expect(bad.reason).toBe("sri-mismatch");
  });

  it("checks a stylesheet redirect target against style-src and ignores its path", async () => {
    const crossOrigin = service(
      gate({ sources: { scan: scan({ metaCsp: ["style-src 'self'"] }) } }),
      {
        "/app/r.css": REDIRECT("https://other.test/x.css"),
        "/x.css": CSS("body{color:red}"),
      },
    );
    expect(
      await crossOrigin.handle({
        requestId: "s-redir-cross",
        kind: "style-link",
        url: "https://example.com/app/r.css",
        corsMode: "no-cors",
      }),
    ).toMatchObject({ allowed: false, reason: "csp" });
    const sameOrigin = service(
      gate({
        sources: { scan: scan({ metaCsp: ["style-src https://example.com/app/r.css"] }) },
      }),
      {
        "/app/r.css": REDIRECT("/app/x.css"),
        "/app/x.css": CSS("body{color:red}"),
      },
    );
    expect(
      await sameOrigin.handle({
        requestId: "s-redir-path",
        kind: "style-link",
        url: "https://example.com/app/r.css",
        corsMode: "no-cors",
      }),
    ).toMatchObject({ allowed: true });
  });

  it("judges sameOrigin and readable on the final URL after a redirect", async () => {
    const svc = service(gate(), {
      "/app/r.css": REDIRECT("https://other.test/html.css"),
      "/html.css": new Response("<html></html>", { headers: { "content-type": "text/html" } }),
      "/app/css.css": REDIRECT("https://other.test/x.css"),
      "/x.css": CSS("body{color:red}"),
    });
    const mime = await svc.handle({
      requestId: "s-final-mime",
      kind: "style-link",
      url: "https://example.com/app/r.css",
      corsMode: "no-cors",
    });
    expect(mime.allowed).toBe(false);
    if (!mime.allowed) expect(mime.reason).toBe("mime");
    const readable = await svc.handle({
      requestId: "s-final-readable",
      kind: "style-link",
      url: "https://example.com/app/css.css",
      corsMode: "no-cors",
    });
    expect(readable).toMatchObject({ allowed: true, readable: false });
  });

  it("fetches an upgraded script and stylesheet over https", async () => {
    const urls: string[] = [];
    const record =
      (body: string, type: string): ResponseEntry =>
      (request) => {
        urls.push(request.url);
        return new Response(body, { headers: { "content-type": type } });
      };
    const svc = service(
      gate({ sources: { scan: scan({ metaCsp: ["upgrade-insecure-requests"] }) } }),
      { "/a.js": record("1", "text/javascript"), "/a.css": record("a{}", "text/css") },
    );
    await svc.handle(scriptRequest("up-script", { url: "http://example.com/a.js" }));
    await svc.handle({
      requestId: "up-style",
      kind: "style-link",
      url: "http://example.com/a.css",
      corsMode: "no-cors",
    });
    expect(urls).toEqual(["https://example.com/a.js", "https://example.com/a.css"]);
  });

  it("does not let a request header turn the stylesheet type check off", async () => {
    const externalOutbound: ExternalOutbound = {
      async fetch() {
        return new Response("<html></html>", { headers: { "content-type": "text/html" } });
      },
    };
    const outbound = createSandboxOutboundOverride(exports, env, externalOutbound).parent({
      pageOrigin: "https://example.com",
      mainFrameId: "frame-1",
      mainLoaderId: "",
      extraHeaders: {},
      connectionId: "",
      cookieKey: "",
    });
    const response = await outbound.fetch(
      new Request("https://other.test/page.html", {
        headers: {
          "x-kitesurf-gate": "1",
          "x-kitesurf-resource-type": "Stylesheet",
          "x-kitesurf-page-origin": "https://example.com",
          "x-kitesurf-allow-cross-origin": "1",
        },
      }),
    );
    expect(await response.text()).not.toContain("<html>");
  });

  it("uses the snapshot policy even after the source meta and base change", async () => {
    const documentScan = scan({ metaCsp: ["script-src 'self'"], baseHref: "/v1/" });
    const documentGate = buildDocumentGate({
      documentUrl: PAGE,
      gateId: "gate-mut",
      sources: { scan: documentScan },
    });
    const svc = service(documentGate, {
      "/v1/app.js": new Response("ok", { headers: { "content-type": "text/javascript" } }),
      "/v2/app.js": new Response("ok", { headers: { "content-type": "text/javascript" } }),
    });
    documentScan.metaCsp[0] = "script-src 'none'";
    documentScan.baseHref = "/v2/";
    const reply = await svc.handle(
      scriptRequest("req-snapshot", { url: "https://example.com/v1/app.js" }),
    );
    expect(reply.allowed).toBe(true);
  });

  it("judges an inline script by its own text", async () => {
    const good = "window.good = 1;";
    const hash = await sha256Base64(good);
    const svc = service(
      gate({ sources: { scan: scan({ metaCsp: [`script-src 'sha256-${hash}'`] }) } }),
      {},
    );
    const inline = (requestId: string, body: string) =>
      scriptRequest(requestId, { url: null, body });
    expect(await svc.handle(inline("inline-ok", good))).toMatchObject({ allowed: true });
    expect(await svc.handle(inline("inline-bad", "window.evil = 1;"))).toMatchObject({
      allowed: false,
      reason: "csp",
    });
  });

  it("reuses a prefetched body only for a matching URL, CORS mode, module type and integrity", async () => {
    const url = "https://example.com/app.js";
    const plain = "https://example.com/plain.js";
    const prefetched = "window.prefetched = 1;";
    const fetched = "window.fetched = 1;";
    const integrity = `sha256-${await sha256Base64(prefetched)}`;
    const otherIntegrity = `sha256-${await sha256Base64(fetched)}`;
    const resources = new Map([
      [`${url}\u0000no-cors`, { allowed: true, url, body: prefetched, integrity }],
      [`${plain}\u0000no-cors`, { allowed: true, url: plain, body: prefetched }],
    ]);
    const svc = service(gate({ resources }), { "/app.js": JS(fetched), "/plain.js": JS(fetched) });
    expect(await svc.handle(scriptRequest("match", { integrity }))).toMatchObject({
      allowed: true,
      body: prefetched,
    });
    expect(
      await svc.handle(scriptRequest("other-integrity", { integrity: otherIntegrity })),
    ).toMatchObject({ allowed: true, body: fetched });
    expect(
      await svc.handle(scriptRequest("other-cors", { url: plain, corsMode: "cors" })),
    ).toMatchObject({ allowed: true, body: fetched });
    expect(
      await svc.handle(scriptRequest("as-module", { url: plain, module: true })),
    ).toMatchObject({ allowed: true, body: fetched });
  });

  it("applies the request nonce to a prefetched body and allows a copied nonce", async () => {
    const url = "https://example.com/app.js";
    const resources = new Map([
      [`${url}\u0000no-cors`, { allowed: true, url, body: "window.prefetched = 1;" }],
    ]);
    const svc = service(
      gate({
        sources: { scan: scan({ metaCsp: ["script-src 'nonce-abc'"] }) },
        resources,
      }),
      { "/app.js": JS("window.fetched = 1;") },
    );
    expect(await svc.handle(scriptRequest("n-ok", { nonce: "abc" }))).toMatchObject({
      allowed: true,
      body: "window.prefetched = 1;",
    });
    expect(await svc.handle(scriptRequest("n-copied", { nonce: "abc" }))).toMatchObject({
      allowed: true,
      body: "window.prefetched = 1;",
    });
    expect(await svc.handle(scriptRequest("n-wrong", { nonce: "other" }))).toMatchObject({
      allowed: false,
      reason: "csp",
    });
    expect(await svc.handle(scriptRequest("n-none"))).toMatchObject({
      allowed: false,
      reason: "csp",
    });
  });

  it("appends a later policy to every check and never lifts an earlier one", async () => {
    const svc = service(gate({ sources: { scan: scan({ metaCsp: ["script-src 'self'"] }) } }), {
      "/app.js": JS("1"),
      "/worker.js": JS("1"),
    });
    expect(await svc.handle(scriptRequest("p-before"))).toMatchObject({ allowed: true });
    expect(
      await svc.handle({
        requestId: "p-style-before",
        kind: "style-element",
        body: "p { color: red; }",
      }),
    ).toMatchObject({ allowed: true });
    expect(
      await svc.handle({ requestId: "p-add", kind: "policy", content: "default-src 'none'" }),
    ).toEqual({ requestId: "p-add", allowed: true });
    expect(await svc.handle(scriptRequest("p-after"))).toMatchObject({
      allowed: false,
      reason: "csp",
    });
    expect(
      await svc.handle({ requestId: "p-style", kind: "style-element", body: "p { color: red; }" }),
    ).toMatchObject({ allowed: false, reason: "csp" });
    expect(
      await svc.handle({ requestId: "p-handler", kind: "handler", body: "return 1" }),
    ).toMatchObject({ allowed: false, reason: "csp" });
    expect(
      await svc.handle({ requestId: "p-jsurl", kind: "javascript-url", body: "1" }),
    ).toMatchObject({ allowed: false, reason: "csp" });
    expect(
      await svc.handle({
        requestId: "p-worker",
        kind: "worker",
        url: "https://example.com/worker.js",
        module: false,
      }),
    ).toMatchObject({ allowed: false, reason: "csp" });
    expect(
      await svc.handle({
        requestId: "p-add-2",
        kind: "policy",
        content: "script-src 'unsafe-inline'; style-src 'unsafe-inline'",
      }),
    ).toEqual({ requestId: "p-add-2", allowed: true });
    expect(
      await svc.handle({
        requestId: "p-style-2",
        kind: "style-element",
        body: "p { color: red; }",
      }),
    ).toMatchObject({ allowed: false, reason: "csp" });
  });

  it("fetches again when a policy arrives that did not judge the prefetched body", async () => {
    const url = "https://example.com/app.js";
    const resources = new Map([
      [`${url}\u0000no-cors`, { allowed: true, url, body: "window.prefetched = 1;" }],
    ]);
    const known = "script-src 'self' https:";
    const svc = service(gate({ sources: { scan: scan({ metaCsp: [known] }) }, resources }), {
      "/app.js": JS("window.fetched = 1;"),
    });
    await svc.handle({ requestId: "r-known", kind: "policy", content: known });
    expect(await svc.handle(scriptRequest("r-same"))).toMatchObject({
      allowed: true,
      body: "window.prefetched = 1;",
    });
    await svc.handle({ requestId: "r-new", kind: "policy", content: "script-src 'self'" });
    expect(await svc.handle(scriptRequest("r-after"))).toMatchObject({
      allowed: true,
      body: "window.fetched = 1;",
    });
  });

  it("refuses a relative script, stylesheet or worker URL", async () => {
    const svc = service(gate(), {});
    expect(await svc.handle(scriptRequest("rel-script", { url: "/app.js" }))).toMatchObject({
      allowed: false,
      reason: "url",
    });
    expect(
      await svc.handle({
        requestId: "rel-style",
        kind: "style-link",
        url: "/site.css",
        corsMode: "no-cors",
      }),
    ).toMatchObject({ allowed: false, reason: "url" });
    expect(
      await svc.handle({
        requestId: "rel-worker",
        kind: "worker",
        url: "/worker.js",
        module: false,
      }),
    ).toMatchObject({ allowed: false, reason: "url" });
  });
});
