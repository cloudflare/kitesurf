// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
// Serves runtime gate requests from the document's recorded policy and fetches approved bodies.
import {
  checkScriptBeforeFetch, checkScriptRedirect, checkScriptResponse, checkStyleBeforeFetch,
  checkStyleResponse, cspAllowsInlineHandler, cspAllowsWorker, parseCspPolicies, responseIsOpaque,
  type ScriptGateContext, type ScriptGateDecision,
} from "@kitesurf/script-gate";
import { KITESURF_CORS_VERDICT_HEADER, KITESURF_NOSNIFF_HEADER } from "@kitesurf/script-gate/gateway-headers";
import type { DocumentGate, GateReply, GateRequest } from "@kitesurf/jsrpc-types/page-script";
import { MAX_DOCUMENT_BYTES, readCapped } from "../read-capped.ts";
import { walkRedirects } from "./redirect-walk.ts";
import type { SandboxOutboundOverride } from "./outbound.ts";
export interface GateServiceOptions {
  gate: DocumentGate; sandboxOutbound: SandboxOutboundOverride; connectionId?: string;
  mainFrameId?: string; extraHeaders?: Record<string, string>; cookieKey?: string; quirksMode?: boolean;
}
export interface GateService { handle(request: GateRequest): Promise<GateReply>; }
type Fetched = { ok: true; bytes: Uint8Array; headers: Headers } | { ok: false; message: string };
const decoder = new TextDecoder("utf-8", { fatal: false, ignoreBOM: false });
function refused(requestId: string, reason: string, message: string, reportOnly?: string): GateReply {
  return reportOnly === undefined ? { requestId, allowed: false, reason, message }
    : { requestId, allowed: false, reason, message, reportOnly };
}
function resolveUrl(value: string, base: string): string | null {
  try { return new URL(value, base || undefined).toString(); } catch { return null; }
}
function originOf(v: string): string { try { return new URL(v).origin; } catch { return ""; } }
export function createGateService(options: GateServiceOptions): GateService {
  const gate = options.gate;
  const ctx: ScriptGateContext = {
    documentUrl: gate.documentUrl, policies: parseCspPolicies(gate.policies.enforced, false),
    reportOnlyPolicies: parseCspPolicies(gate.policies.reportOnly, false),
    upgradeInsecureRequests: gate.upgradeInsecureRequests,
  };
  const used = new Set<string>();
  async function fetchResource(
    url: string, extra: Record<string, string>, checkRedirect?: (hopUrl: string) => Promise<string | null>,
  ): Promise<Fetched> {
    const pageOrigin = originOf(gate.documentUrl);
    const outbound = options.sandboxOutbound.parent({
      pageOrigin, mainFrameId: options.mainFrameId ?? gate.frameId, mainLoaderId: "",
      extraHeaders: options.extraHeaders ?? {}, connectionId: options.connectionId ?? "",
      cookieKey: options.cookieKey ?? "",
    });
    const headers = {
      "x-kitesurf-page-origin": pageOrigin, "x-kitesurf-allow-cross-origin": "1",
      ...(options.connectionId === undefined ? {} : { "x-kitesurf-connection-id": options.connectionId }),
      ...(options.mainFrameId === undefined && !gate.frameId
        ? {} : { "x-kitesurf-frame-id": options.mainFrameId ?? gate.frameId }),
      ...extra,
    };
    const walk = await walkRedirects({ url, headers, fetchHop: (req) => outbound.fetch(req),
      taintOriginFrom: pageOrigin || undefined, ...(checkRedirect === undefined ? {} : { checkRedirect }) });
    if (!walk.ok) return { ok: false, message: walk.reason === "redirect-blocked"
      ? `Redirect of '${url}' was blocked by policy.` : `Too many redirects for '${url}'.` };
    const response = walk.response;
    if (!response.ok) {
      await response.body?.cancel().catch(() => {});
      return { ok: false, message: `Fetch of '${url}' returned HTTP ${response.status}.` };
    }
    const capped = await readCapped(response.body, MAX_DOCUMENT_BYTES);
    if (capped.bytes === null) {
      await capped.rest.cancel().catch(() => {});
      return { ok: false, message: `Fetch of '${url}' body failed (${capped.failure}).` };
    }
    return { ok: true, bytes: capped.bytes, headers: response.headers };
  }
  function facts(fetched: Extract<Fetched, { ok: true }>) {
    return { contentType: fetched.headers.get("content-type"),
      contentTypeOptions: fetched.headers.get(KITESURF_NOSNIFF_HEADER), bytes: fetched.bytes,
      opaque: responseIsOpaque(fetched.headers.get(KITESURF_CORS_VERDICT_HEADER)) };
  }
  function scriptsBlocked(requestId: string): GateReply | null {
    if (gate.scriptExecutionDisabled) return refused(requestId, "disabled", "Scripts are disabled.");
    if (!gate.sandboxScripts) return refused(requestId, "sandbox", "Sandbox omits allow-scripts.");
    return null;
  }
  async function scriptReply(request: Extract<GateRequest, { kind: "script" }>): Promise<GateReply> {
    const blocked = scriptsBlocked(request.requestId);
    if (blocked) return blocked;
    let url: string | null = null;
    if (request.url !== null) { url = resolveUrl(request.url, gate.baseUrl);
      if (url === null) return refused(request.requestId, "url", `Invalid script URL '${request.url}'.`); }
    const gateReq = { url, integrity: request.integrity, nonce: request.nonce,
      runtimeInserted: request.runtimeInserted, module: request.module };
    const expected = request.expectedModuleType === undefined ? {} : { expectedModuleType: request.expectedModuleType };
    const before = await checkScriptBeforeFetch(ctx, { ...gateReq,
      ...(request.body === null ? {} : { body: request.body }), ...expected });
    if (!before.allowed) return refused(request.requestId, before.reason ?? "csp", before.message ?? "Script blocked.");
    const reportOnly = before.reportOnly === undefined ? {} : { reportOnly: before.reportOnly };
    if (url === null) return { requestId: request.requestId, allowed: true,
      ...(request.body === null ? {} : { body: request.body }), ...reportOnly };
    let redirectRefusal: ScriptGateDecision | null = null;
    const fetched = await fetchResource(
      url, { "x-kitesurf-resource-type": "Script", "x-kitesurf-initiator": "script", "x-kitesurf-script-cors": request.corsMode },
      async (hopUrl) => {
        const hop = checkScriptRedirect(ctx, gateReq, hopUrl);
        if (hop.allowed) return hop.upgradeTo ?? hopUrl;
        redirectRefusal = hop; return null;
      });
    if (!fetched.ok) {
      const refusal: ScriptGateDecision | null = redirectRefusal;
      return refused(request.requestId, refusal?.reason ?? "fetch", refusal?.message ?? fetched.message);
    }
    const response = await checkScriptResponse({ ...gateReq, ...expected }, facts(fetched));
    if (!response.allowed) return refused(request.requestId, response.reason ?? "csp", response.message ?? "Script blocked.");
    return { requestId: request.requestId, allowed: true, body: decoder.decode(fetched.bytes),
      ...(response.moduleType === undefined ? {} : { moduleType: response.moduleType }), ...reportOnly };
  }
  async function styleReply(request: Extract<GateRequest, { kind: "style-link" | "style-import" }>): Promise<GateReply> {
    const url = resolveUrl(request.url, gate.baseUrl);
    if (url === null) return refused(request.requestId, "url", `Invalid stylesheet URL '${request.url}'.`);
    const before = await checkStyleBeforeFetch(ctx, { url });
    if (!before.allowed) return refused(request.requestId, before.reason ?? "csp", before.message ?? "Stylesheet blocked.");
    const corsMode = request.kind === "style-link" ? request.corsMode : "no-cors";
    const fetched = await fetchResource(url, {
      "x-kitesurf-resource-type": "Stylesheet", "x-kitesurf-stylesheet-cors": corsMode });
    if (!fetched.ok) return refused(request.requestId, "fetch", fetched.message);
    const response = checkStyleResponse({ url }, {
      contentType: fetched.headers.get("content-type"),
      contentTypeOptions: fetched.headers.get(KITESURF_NOSNIFF_HEADER),
      sameOrigin: originOf(url) === originOf(gate.documentUrl), quirksMode: options.quirksMode === true,
      corsVerdict: fetched.headers.get(KITESURF_CORS_VERDICT_HEADER) });
    if (!response.allowed) return refused(request.requestId, response.reason ?? "csp", response.message ?? "Stylesheet blocked.");
    return { requestId: request.requestId, allowed: true, body: decoder.decode(fetched.bytes),
      ...(response.readable === undefined ? {} : { readable: response.readable }),
      ...(before.reportOnly === undefined ? {} : { reportOnly: before.reportOnly }) };
  }
  async function workerReply(request: Extract<GateRequest, { kind: "worker" }>): Promise<GateReply> {
    const blocked = scriptsBlocked(request.requestId);
    if (blocked) return blocked;
    const url = resolveUrl(request.url, gate.baseUrl);
    if (url === null) return refused(request.requestId, "url", `Invalid worker URL '${request.url}'.`);
    const verdict = cspAllowsWorker(ctx.policies, { url, documentUrl: gate.documentUrl });
    if (!verdict.allowed) return refused(request.requestId, "csp",
      `Creating a worker from '${url}' violates the Content Security Policy directive: "${verdict.directive}".`);
    const fetched = await fetchResource(url, {
      "x-kitesurf-resource-type": "Script", "x-kitesurf-initiator": "script", "x-kitesurf-script-cors": "same-origin" });
    if (!fetched.ok) return refused(request.requestId, "fetch", fetched.message);
    const response = await checkScriptResponse({ url, module: request.module }, facts(fetched));
    if (!response.allowed) return refused(request.requestId, response.reason ?? "csp", response.message ?? "Worker blocked.");
    return { requestId: request.requestId, allowed: true, body: decoder.decode(fetched.bytes) };
  }
  async function decide(request: GateRequest): Promise<GateReply> {
    switch (request.kind) {
      case "script": return scriptReply(request);
      case "style-link":
      case "style-import": return styleReply(request);
      case "worker": return workerReply(request);
      case "style-element":
      case "style-attribute": {
        const before = await checkStyleBeforeFetch(ctx, {
          url: null, body: request.body, attribute: request.kind === "style-attribute" });
        if (!before.allowed) return refused(request.requestId, before.reason ?? "csp", before.message ?? "Style blocked.");
        return { requestId: request.requestId, allowed: true,
          ...(before.reportOnly === undefined ? {} : { reportOnly: before.reportOnly }) };
      }
      case "handler": {
        const verdict = cspAllowsInlineHandler(ctx.policies);
        if (verdict.allowed) return { requestId: request.requestId, allowed: true };
        return refused(request.requestId, "csp",
          `Refused to execute inline event handler because it violates the Content Security Policy directive: "${verdict.directive}".`);
      }
      case "javascript-url": {
        const before = await checkScriptBeforeFetch(ctx, { url: null, body: request.body, runtimeInserted: false });
        if (!before.allowed) return refused(request.requestId, before.reason ?? "csp", before.message ?? "JavaScript URL blocked.");
        return { requestId: request.requestId, allowed: true };
      }
    }
  }
  return { async handle(request) {
    if (used.has(request.requestId)) return refused(request.requestId, "replayed", "Gate request id was already used.");
    used.add(request.requestId);
    return decide(request);
  } };
}
