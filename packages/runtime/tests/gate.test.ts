// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import assert from "node:assert/strict";
import { describe, it } from "node:test";
import type { GateReply, GateRequest } from "@kitesurf/jsrpc-types/page-script";
import { gateRequest, gateUrl, nextGateRequestId } from "../ts/gate.ts";
import {
  deliverWorkerEvents,
  executeReopenedExternalScripts,
  fetchPendingScriptLoad,
} from "../ts/host-events.ts";
import {
  buildModuleBundleForEntry,
  preloadSubresource,
  prepareModuleScripts,
} from "../ts/subresources.ts";
import type { JsonRecord, SessionHost } from "../ts/types.ts";

type GateReplyFn = (request: GateRequest) => GateReply | Promise<GateReply>;

function gateStub(reply: GateReplyFn) {
  const calls: GateRequest[] = [];
  return {
    calls,
    gate: {
      async request(request: GateRequest) {
        calls.push(request);
        return await reply(request);
      },
    },
  };
}

const refused = (request: GateRequest): GateReply => ({
  requestId: request.requestId,
  allowed: false,
  reason: "csp",
  message: "blocked",
});
const allowed = (request: GateRequest, body: string): GateReply => ({
  requestId: request.requestId,
  allowed: true,
  body,
});
const failing: GateReplyFn = () => {
  throw new Error("down");
};
const malformed = async (): Promise<GateReply> => ({ requestId: "wrong", allowed: true });

function fakeSession(
  overrides: Record<string, unknown> = {},
  baseUrl = "https://example.com/dir/page",
) {
  const outboundCalls: unknown[] = [];
  const ksCalls: Array<{ method: string; params: JsonRecord | undefined }> = [];
  const upstreamEvents: Array<{ event: string; params: unknown }> = [];
  const expressions: string[] = [];
  const loadEvents: string[] = [];
  const attributes = [
    "src",
    "a.js",
    "nonce",
    "n1",
    "integrity",
    "sha256-x",
    "crossorigin",
    "use-credentials",
  ];
  const wasm = {
    cdp(method: string, params?: JsonRecord) {
      if (method === "DOM.getDocument") return { result: { root: { nodeId: 1 } } };
      if (method === "DOM.querySelectorAll") return { result: { nodeIds: [10] } };
      if (method === "DOM.getAttributes") return { result: { attributes } };
      if (method === "Runtime.evaluate") {
        expressions.push(String(params?.expression ?? ""));
        return { result: { result: { value: "" } } };
      }
      return { result: {} };
    },
  };
  const base = {
    closed: false,
    gateSeq: 0,
    gate: null,
    url: "https://example.com/page",
    userAgent: "",
    scriptLoadUrls: new Set<string>(),
    reopenedScripts: new Set<unknown>(),
    preloaded: new Set<string>(),
    preloadTasks: new Map<string, Promise<unknown>>(),
    wasm,
    outbound: async (request: unknown) => {
      outboundCalls.push(request);
      return new Response("");
    },
    ksCall(method: string, params?: JsonRecord) {
      ksCalls.push({ method, params });
      if (method === "__ks.documentBaseUrl") return { url: baseUrl };
      return { ok: true };
    },
    upstream: async (message: { event: string; params: unknown }) => {
      upstreamEvents.push(message);
    },
    dispatchLoadEventForNode(_nodeId: number, eventType = "load") {
      loadEvents.push(eventType);
    },
  };
  // oxlint-disable-next-line kitesurf/no-chained-type-assertions -- only fields these calls read are faked.
  const session = { ...base, ...overrides } as unknown as SessionHost;
  return { session, outboundCalls, ksCalls, upstreamEvents, expressions, loadEvents };
}

describe("gate", () => {
  it("resolves against the live base and refuses a missing, failed or malformed gate", async () => {
    const fake = fakeSession();
    assert.equal(gateUrl(fake.session, "a.js"), "https://example.com/dir/a.js");
    assert.equal(gateUrl(fake.session, "https://other.test/x.js"), "https://other.test/x.js");
    assert.deepEqual(fake.expressions, []);
    const request: GateRequest = {
      requestId: nextGateRequestId(fake.session),
      kind: "worker",
      url: "https://example.com/a.js",
      module: false,
    };
    const missing = await gateRequest(fake.session, request);
    assert.equal(missing.allowed, false);
    for (const reply of [failing, malformed]) {
      const log = gateStub(reply);
      const result = await gateRequest({ ...fake.session, gate: log.gate }, request);
      assert.equal(result.allowed, false);
    }
  });
});

describe("external scripts", () => {
  it("runs the allowed body with absolute url, nonce, integrity and runtimeInserted", async () => {
    const log = gateStub((request) => allowed(request, "ran()"));
    const fake = fakeSession({ gate: log.gate });
    await fetchPendingScriptLoad(fake.session, {
      id: 7,
      url: "a.js",
      isModule: false,
      crossOrigin: "",
      nonce: "n1",
      integrity: "sha256-x",
      runtimeInserted: true,
    });
    const payload = fake.ksCalls.find((c) => c.method === "__ks.deliverScriptLoad")?.params;
    assert.deepEqual(payload, { id: 7, ok: true, source: "ran()", error: null });
    const request = log.calls[0];
    assert.equal(request?.kind, "script");
    if (request?.kind === "script") {
      assert.equal(request.url, "https://example.com/dir/a.js");
      assert.equal(request.nonce, "n1");
      assert.equal(request.integrity, "sha256-x");
      assert.equal(request.corsMode, "no-cors");
      assert.equal(request.runtimeInserted, true);
    }
    assert.equal(fake.outboundCalls.length, 0);
  });

  it("refuses a refused, failed, malformed or missing gate without outbound", async () => {
    for (const reply of [(request: GateRequest) => refused(request), failing, malformed]) {
      const log = gateStub(reply);
      const fake = fakeSession({ gate: log.gate });
      await fetchPendingScriptLoad(fake.session, { id: 8, url: "b.js" });
      const payload = fake.ksCalls.find((c) => c.method === "__ks.deliverScriptLoad")?.params;
      assert.equal(payload?.ok, false);
      assert.equal(payload?.source, "");
      assert.equal(fake.outboundCalls.length, 0);
    }
    const noStub = fakeSession({ gate: null });
    await fetchPendingScriptLoad(noStub.session, { id: 9, url: "c.js" });
    const payload = noStub.ksCalls.find((c) => c.method === "__ks.deliverScriptLoad")?.params;
    assert.equal(payload?.ok, false);
    assert.equal(noStub.outboundCalls.length, 0);
  });

  it("does not preload a classic script itself", async () => {
    const fake = fakeSession();
    const loaded = await preloadSubresource(fake.session, {
      url: "https://example.com/a.js",
      kind: "Script",
    });
    assert.equal(loaded, false);
    assert.equal(fake.outboundCalls.length, 0);
  });
});

describe("reopened scripts", () => {
  it("asks the gate once and evaluates exactly the returned body", async () => {
    const log = gateStub((request) => allowed(request, "reopened()"));
    const fake = fakeSession({ gate: log.gate });
    await executeReopenedExternalScripts(fake.session);
    assert.deepEqual(fake.expressions, ["reopened()"]);
    assert.deepEqual(fake.loadEvents, ["load"]);
    const request = log.calls[0];
    assert.equal(request?.kind, "script");
    if (request?.kind === "script") {
      assert.equal(request.url, "https://example.com/dir/a.js");
      assert.equal(request.nonce, "n1");
      assert.equal(request.integrity, "sha256-x");
      assert.equal(request.corsMode, "cors");
    }
    assert.equal(fake.outboundCalls.length, 0);
  });

  it("fires error and evaluates nothing when refused", async () => {
    const log = gateStub((request) => refused(request));
    const fake = fakeSession({ gate: log.gate });
    await executeReopenedExternalScripts(fake.session);
    assert.deepEqual(fake.expressions, []);
    assert.deepEqual(fake.loadEvents, ["error"]);
    assert.equal(fake.outboundCalls.length, 0);
  });
});

describe("module graph", () => {
  it("asks the gate for dependencies with module CORS and fails on refusal", async () => {
    const okLog = gateStub((request) => allowed(request, "export const dep = 1;"));
    const ok = fakeSession({ gate: okLog.gate });
    const bundle = await buildModuleBundleForEntry(
      ok.session,
      "https://example.com/main.js",
      'import { dep } from "./dep.js";',
    );
    assert.ok(bundle?.includes("export const dep = 1;"));
    const request = okLog.calls[0];
    assert.equal(request?.kind, "script");
    if (request?.kind === "script") {
      assert.equal(request.url, "https://example.com/dep.js");
      assert.equal(request.module, true);
      assert.equal(request.corsMode, "cors");
      assert.equal(request.runtimeInserted, true);
    }
    assert.equal(ok.outboundCalls.length, 0);
    const badLog = gateStub((request) => refused(request));
    const bad = fakeSession({ gate: badLog.gate });
    const failed = await buildModuleBundleForEntry(
      bad.session,
      "https://example.com/main.js",
      'import { dep } from "./dep.js";',
    );
    assert.equal(failed, null);
  });
});

describe("module failures", () => {
  const routes = (allowedRoutes: Record<string, string>) =>
    gateStub((request) => {
      const body =
        request.kind === "script" && request.url ? allowedRoutes[request.url] : undefined;
      return body === undefined ? refused(request) : allowed(request, body);
    });

  it("drops only entries that statically reach a refused module", async () => {
    const log = routes({
      "https://example.com/dir/a.js": 'import "./ok.js";',
      "https://example.com/dir/ok.js": "export const ok = 1;",
      "https://example.com/dir/b.js": 'import "./bad.js";',
    });
    const fake = fakeSession({ gate: log.gate });
    const html = await prepareModuleScripts(
      fake.session,
      '<script type="module" src="a.js"></script><script type="module" src="b.js"></script>',
      "https://example.com/dir/page",
    );
    assert.ok(html.includes('__ksReq("https://example.com/dir/a.js");'));
    assert.ok(!html.includes('__ksReq("https://example.com/dir/b.js");'));
    const entryRequest = log.calls.find((c) => c.kind === "script" && c.url?.endsWith("/a.js"));
    if (entryRequest?.kind === "script") assert.equal(entryRequest.runtimeInserted, false);
  });

  it("lets a refused modulepreload fail nothing", async () => {
    const log = routes({ "https://example.com/dir/main.js": "document.title = 'ok';" });
    const fake = fakeSession({ gate: log.gate });
    const html = await prepareModuleScripts(
      fake.session,
      '<link rel="modulepreload" href="pre.js"><script type="module" src="main.js"></script>',
      "https://example.com/dir/page",
    );
    assert.ok(html.includes('__ksReq("https://example.com/dir/main.js");'));
  });

  it("keeps an entry whose dynamic import of a refused module rejects at run time", async () => {
    const log = routes({
      "https://example.com/dir/main.js":
        'report(import("./dyn.js").then(() => "ok", () => "rejected"));',
    });
    const fake = fakeSession({ gate: log.gate });
    const html = await prepareModuleScripts(
      fake.session,
      '<script type="module" src="main.js"></script>',
      "https://example.com/dir/page",
    );
    const match = /<script>([\s\S]*?)<\/script>/.exec(html);
    assert.ok(match);
    let pending: Promise<string> | null = null;
    const run = new Function("fetch", "report", match[1] ?? "");
    run(
      async () => ({ ok: false, status: 404 }),
      (p: Promise<string>) => {
        pending = p;
      },
    );
    assert.equal(await pending, "rejected");
  });
});

describe("workers", () => {
  it("asks the gate for the module worker and its importScripts", async () => {
    const log = gateStub((request) =>
      request.kind === "worker"
        ? allowed(request, 'importScripts("i.js");')
        : allowed(request, "self.imported = 1;"),
    );
    const fake = fakeSession({ gate: log.gate });
    await deliverWorkerEvents(fake.session, [
      { workerId: 1, kind: "create", url: "w.js", module: true },
    ]);
    const created = fake.upstreamEvents.find((e) => e.event === "kitesurf.workerCreate");
    const params = created?.params as JsonRecord | undefined;
    assert.equal(params?.source, 'importScripts("i.js");');
    assert.deepEqual(params?.imports, [
      { url: "https://example.com/dir/i.js", source: "self.imported = 1;", muted: false },
    ]);
    assert.deepEqual(
      log.calls.map((c) => c.kind),
      ["worker", "script"],
    );
    const worker = log.calls[0];
    assert.equal(worker?.kind, "worker");
    if (worker?.kind === "worker") {
      assert.equal(worker.url, "https://example.com/dir/w.js");
      assert.equal(worker.module, true);
    }
    assert.equal(fake.outboundCalls.length, 0);
  });

  it("fires loadError on a refused or failed worker gate call", async () => {
    for (const reply of [(request: GateRequest) => refused(request), failing]) {
      const log = gateStub(reply);
      const fake = fakeSession({ gate: log.gate });
      await deliverWorkerEvents(fake.session, [{ workerId: 2, kind: "create", url: "w.js" }]);
      const event = fake.ksCalls.find((c) => c.method === "__ks.deliverWorkerEvent")?.params;
      assert.equal(event?.kind, "loadError");
      assert.equal(fake.outboundCalls.length, 0);
    }
  });
});
