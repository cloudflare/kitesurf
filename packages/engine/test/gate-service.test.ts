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

function gate(overrides: Parameters<typeof buildDocumentGate>[0] extends infer T ? Partial<T> : never = {}): DocumentGate {
  return buildDocumentGate({
    documentUrl: PAGE,
    gateId: "gate-1",
    frameId: "frame-1",
    sources: { scan: scan() },
    ...overrides,
  });
}

function service(documentGate: DocumentGate, responses: Record<string, Response>) {
  const externalOutbound: ExternalOutbound = {
    async fetch(request) {
      const response = responses[new URL(request.url).pathname];
      if (!response) return new Response("not found", { status: 404 });
      return response;
    },
  };
  const sandboxOutbound = createSandboxOutboundOverride(exports, env, externalOutbound);
  return createGateService({ gate: documentGate, sandboxOutbound });
}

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
      parserScripts: [{ allowed: true, body: "1" }],
    });
    documentScan.metaCsp.push("default-src 'none'");
    documentScan.metaCsp[0] = "script-src 'none'";
    documentScan.baseHref = "/moved/";

    expect(documentGate.policies.enforced).toEqual(["script-src 'self'"]);
    expect(documentGate.baseUrl).toBe("https://example.com/base/");
    expect(documentGate.sandboxScripts).toBe(true);
    expect(documentGate.evalAllowed).toBe(false);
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
    const reply = await svc.handle(scriptRequest("req-snapshot", { url: "app.js" }));
    expect(reply.allowed).toBe(true);
  });
});
