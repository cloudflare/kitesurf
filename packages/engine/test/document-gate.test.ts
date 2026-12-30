// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, it, expect } from "vitest";
import {
  buildChildDocumentGate,
  buildDocumentGate,
  scriptGateDecisions,
} from "../src/eval/script-gate.ts";
import { createGateService, createSessionGate } from "../src/eval/gate-service.ts";
import {
  createSandboxOutboundOverride,
  type SandboxOutboundEnv,
  type SandboxOutboundExports,
} from "../src/eval/outbound.ts";
import type { ExternalOutbound } from "../src/eval/external-outbound.ts";
import {
  openPageScriptRpcSession,
  type RpcSessionCallable,
  type RpcSessionEntrypoint,
} from "../src/eval/page-script-rpc-session.ts";
import type { GateRequest, OpenSessionInit } from "@kitesurf/jsrpc-types/page-script";
import type { DocScan, ParentScriptDescriptor } from "../src/wasm.ts";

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
function outbound(): { external: ExternalOutbound; fetches: () => number } {
  let count = 0;
  const external: ExternalOutbound = {
    async fetch() {
      count += 1;
      return new Response("window.ok = 1;", {
        headers: { "content-type": "text/javascript" },
      });
    },
  };
  return { external, fetches: () => count };
}
function descriptor(overrides: Partial<ParentScriptDescriptor>): ParentScriptDescriptor {
  return {
    src: null,
    kind: "classic",
    defer: false,
    async: false,
    body: "",
    ...overrides,
  };
}
function handlerRequest(requestId: string): GateRequest {
  return { requestId, kind: "handler", body: "return 1" };
}

describe("document gate", () => {
  it("serves a prefetched script body through resources for a matching request", async () => {
    const { external, fetches } = outbound();
    const sandboxOutbound = createSandboxOutboundOverride(exports, env, external);
    const descriptors: ParentScriptDescriptor[] = [
      descriptor({
        src: "/app.js",
        resolvedSrc: "https://example.com/app.js",
        prefetchedSource: "window.prefetched = 1;",
      }),
      descriptor({ body: "window.inline = 2;" }),
      descriptor({
        src: "/blocked.js",
        resolvedSrc: "https://example.com/blocked.js",
        blocked: { reason: "csp", message: "blocked by policy" },
      }),
    ];
    const decisions = scriptGateDecisions(descriptors, PAGE);
    expect(decisions.resources.size).toBe(2);
    expect(decisions.resources.get("https://example.com/app.js\u0000no-cors")).toEqual({
      allowed: true,
      url: "https://example.com/app.js",
      body: "window.prefetched = 1;",
    });
    expect(decisions.resources.has("https://example.com/blocked.js\u0000no-cors")).toBe(true);
    const documentGate = buildDocumentGate({
      documentUrl: PAGE,
      frameId: "frame-1",
      sources: { scan: scan() },
      resources: decisions.resources,
    });
    const svc = createGateService({ gate: documentGate, sandboxOutbound });
    const allowed = await svc.handle({
      requestId: "req-1",
      kind: "script",
      url: "https://example.com/app.js",
      integrity: null,
      nonce: null,
      body: null,
      module: false,
      corsMode: "no-cors",
      runtimeInserted: false,
    });
    expect(allowed).toEqual({
      requestId: "req-1",
      allowed: true,
      body: "window.prefetched = 1;",
    });
    expect(fetches()).toBe(0);
    const other = await svc.handle({
      requestId: "req-2",
      kind: "script",
      url: "https://example.com/other.js",
      integrity: null,
      nonce: null,
      body: null,
      module: false,
      corsMode: "no-cors",
      runtimeInserted: false,
    });
    expect(other).toMatchObject({ allowed: true, body: "window.ok = 1;" });
    expect(fetches()).toBe(1);
  });

  it("hands the gate stub beside outbound and refuses it after the session closes", async () => {
    const { external } = outbound();
    const sandboxOutbound = createSandboxOutboundOverride(exports, env, external);
    const handed: { gate?: OpenSessionInit["gate"] } = {};
    let sawOutbound = false;
    const session: Omit<RpcSessionCallable, "close"> & Partial<Pick<RpcSessionCallable, "close">> =
      {
        call: (async () => ({
          url: PAGE,
          title: "",
          nodeCount: 0,
          documentNodeId: 1,
        })) as RpcSessionCallable["call"],
        makeRenderPort: async () => {
          throw new Error("unused");
        },
        [Symbol.dispose]() {},
      };
    const entrypoint: RpcSessionEntrypoint = {
      async openSession(init) {
        handed.gate = init.gate;
        sawOutbound = init.outbound !== undefined;
        return session as RpcSessionCallable;
      },
    };
    const gate = createSessionGate({ sandboxOutbound });
    const documentGate = buildDocumentGate({
      documentUrl: PAGE,
      frameId: "frame-1",
      sources: { scan: scan() },
    });
    gate.setDocumentGate(documentGate);
    const s = openPageScriptRpcSession(entrypoint, {
      gate,
      outbound: async () => new Response(""),
    });
    await s.navigate("<p>first</p>", PAGE);
    expect(sawOutbound).toBe(true);
    const initGate = handed.gate;
    if (!initGate) throw new Error("gate stub was not handed over");
    expect(await initGate.request(handlerRequest("req-1"))).toMatchObject({ allowed: true });
    s.close();
    expect(await initGate.request(handlerRequest("req-2"))).toMatchObject({
      requestId: "req-2",
      allowed: false,
    });
    const nextGate = createSessionGate({ sandboxOutbound });
    nextGate.setDocumentGate(documentGate);
    const next = openPageScriptRpcSession(entrypoint, {
      gate: nextGate,
      outbound: async () => new Response(""),
    });
    await next.navigate("<p>second</p>", PAGE);
    const nextInitGate = handed.gate;
    if (!nextInitGate) throw new Error("second gate stub was not handed over");
    expect(await nextInitGate.request(handlerRequest("req-3"))).toMatchObject({ allowed: true });
    next.close();
  });

  it("cannot install another document's gate on a revoked stub", async () => {
    const { external } = outbound();
    const sandboxOutbound = createSandboxOutboundOverride(exports, env, external);
    const gate = createSessionGate({ sandboxOutbound });
    expect(await gate.request(handlerRequest("req-0"))).toMatchObject({ allowed: false });
    gate.setDocumentGate(
      buildDocumentGate({ documentUrl: PAGE, frameId: "frame-1", sources: { scan: scan() } }),
    );
    expect(await gate.request(handlerRequest("req-1"))).toMatchObject({ allowed: true });
    gate.revoke();
    gate.setDocumentGate(
      buildDocumentGate({ documentUrl: PAGE, frameId: "frame-2", sources: { scan: scan() } }),
    );
    expect(await gate.request(handlerRequest("req-2"))).toMatchObject({
      requestId: "req-2",
      allowed: false,
    });
  });

  it("gives a child frame its own policies and origin, including sandbox and srcdoc", async () => {
    const childScan = scan({
      scripts: [
        {
          src: "https://other.test/x.js",
          kind: "classic",
          defer: false,
          async: false,
          body: "",
          crossOrigin: null,
          integrity: null,
          nonce: null,
          scriptDomIndex: 0,
        },
      ],
    });
    const child = await buildChildDocumentGate({
      documentUrl: "https://child.test/frame.html",
      frameId: "frame-child",
      sources: { csp: "script-src 'self'", scan: childScan },
      sandbox: { scripts: true, sameOrigin: true, forms: true, topNavigation: true },
    });
    expect(child.documentOrigin).toBe("https://child.test");
    expect(child.policies.enforced).toEqual(["script-src 'self'"]);
    expect(child.resources.get("https://other.test/x.js\u0000no-cors")).toMatchObject({
      allowed: false,
      reason: "csp",
    });
    const opaque = await buildChildDocumentGate({
      documentUrl: "https://child.test/frame.html",
      frameId: "frame-sandbox",
      sources: { csp: "script-src 'self'", scan: childScan },
      sandbox: { scripts: true, sameOrigin: false, forms: true, topNavigation: true },
    });
    expect(opaque.documentOrigin).toBe("");
    const srcdoc = await buildChildDocumentGate({
      documentUrl: "about:srcdoc",
      frameId: "frame-srcdoc",
      sources: { scan: scan({ metaCsp: ["script-src 'unsafe-inline'"] }) },
      sandbox: { scripts: true, sameOrigin: true, forms: true, topNavigation: true },
      embedderOrigin: "https://parent.test",
    });
    expect(srcdoc.documentOrigin).toBe("https://parent.test");
    expect(srcdoc.policies.enforced).toEqual(["script-src 'unsafe-inline'"]);
    const opaqueSrcdoc = await buildChildDocumentGate({
      documentUrl: "about:srcdoc",
      frameId: "frame-srcdoc-opaque",
      sources: { scan: scan() },
      sandbox: { scripts: true, sameOrigin: false, forms: true, topNavigation: true },
      embedderOrigin: "https://parent.test",
    });
    expect(opaqueSrcdoc.documentOrigin).toBe("");
  });
});
