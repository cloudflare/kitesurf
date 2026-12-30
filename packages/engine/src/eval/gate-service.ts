// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
// Serves runtime gate requests from the document's recorded policy and fetches approved bodies.
import {
  checkScriptBeforeFetch, checkScriptRedirect, checkScriptResponse, checkStyleBeforeFetch,
  checkStyleIntegrity, checkStyleResponse, checkWorkerRedirect, cspAllowsInlineHandler, cspAllowsWorker,
  inlineBodyHashes, inlineHashAlgorithms, parseCspPolicies, responseIsOpaque,
  type ScriptGateContext, type ScriptGateDecision, type StyleGateDecision,
} from "@kitesurf/script-gate";
import { KITESURF_CORS_VERDICT_HEADER, KITESURF_NOSNIFF_HEADER } from "@kitesurf/script-gate/gateway-headers";
import type { DocumentGate, GateModuleType, GateReply, GateRequest } from "@kitesurf/jsrpc-types/page-script";
import { MAX_DOCUMENT_BYTES, readCapped } from "../read-capped.ts";
import { walkRedirects } from "./redirect-walk.ts";
import type { SandboxOutboundOverride } from "./outbound.ts";
export interface GateServiceOptions {
  gate: DocumentGate; sandboxOutbound: SandboxOutboundOverride; connectionId?: string;
  mainFrameId?: string; extraHeaders?: Record<string, string>; cookieKey?: string; quirksMode?: boolean;
}
export interface GateService { handle(request: GateRequest): Promise<GateReply>; }
type Fetched =
  | { ok: true; bytes: Uint8Array; headers: Headers; finalUrl: string }
  | { ok: false; message: string };
const decoder = new TextDecoder("utf-8", { fatal: false, ignoreBOM: false });
function refused(requestId: string, reason: string, message: string, reportOnly?: string): GateReply {
  return reportOnly === undefined ? { requestId, allowed: false, reason, message }
    : { requestId, allowed: false, reason, message, reportOnly };
}
function absoluteUrl(value: string): string | null {
  try { return new URL(value).toString(); } catch { return null; }
}
function originOf(v: string): string { try { return new URL(v).origin; } catch { return ""; } }
const HANDLER_MESSAGE_SUFFIX =
  " Either the 'unsafe-inline' keyword, a hash ('sha256-...'), or a nonce ('nonce-...') is required to " +
  "enable inline execution. Note that hashes do not apply to event handlers, style attributes and " +
  "javascript: navigations unless the 'unsafe-hashes' keyword is present.";
export function createGateService(options: GateServiceOptions): GateService {
  const gate = options.gate;
  const pageOrigin = gate.documentOrigin;
  const ctx: ScriptGateContext = {
    documentUrl: gate.documentUrl, policies: parseCspPolicies(gate.policies.enforced, false),
    reportOnlyPolicies: parseCspPolicies(gate.policies.reportOnly, false),
    upgradeInsecureRequests: gate.upgradeInsecureRequests,
  };
  const used = new Set<string>();
  // A policy that was unknown at prefetch time never judged the redirects of the prefetched bodies.
  let prefetchIsCurrent = true;
  async function fetchResource(
    url: string, extra: Record<string, string>, checkRedirect?: (hopUrl: string) => Promise<string | null>,
  ): Promise<Fetched> {
    const outbound = options.sandboxOutbound.parent({
      pageOrigin, mainFrameId: options.mainFrameId ?? gate.frameId, mainLoaderId: "",
      extraHeaders: options.extraHeaders ?? {}, connectionId: options.connectionId ?? "",
      cookieKey: options.cookieKey ?? "",
      // The gate checks the type of a stylesheet itself, after CORS filtering.
      gated: true,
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
    return { ok: true, bytes: capped.bytes, headers: response.headers, finalUrl: walk.finalUrl };
  }
  function facts(fetched: Extract<Fetched, { ok: true }>) {
    return { contentType: fetched.headers.get("content-type"),
      contentTypeOptions: fetched.headers.get(KITESURF_NOSNIFF_HEADER), bytes: fetched.bytes,
      opaque: responseIsOpaque(fetched.headers.get(KITESURF_CORS_VERDICT_HEADER)) };
  }
  function sameOrigin(url: string): boolean {
    return pageOrigin !== "" && originOf(url) === pageOrigin;
  }
  function scriptsBlocked(requestId: string): GateReply | null {
    if (gate.scriptExecutionDisabled) return refused(requestId, "disabled", "Scripts are disabled.");
    if (!gate.sandboxScripts) return refused(requestId, "sandbox", "Sandbox omits allow-scripts.");
    return null;
  }
  function cachedScript(
    request: Extract<GateRequest, { kind: "script" }>, url: string,
  ): { body: string; moduleType?: GateModuleType } | null {
    if (!prefetchIsCurrent) return null;
    const resource = gate.resources.get(`${url}\u0000${request.corsMode}`);
    if (!resource || !resource.allowed || resource.body === undefined) return null;
    const moduleType = request.expectedModuleType ?? (request.module ? "javascript" : undefined);
    if (resource.moduleType !== moduleType) return null;
    if ((resource.integrity ?? null) !== (request.integrity ?? null)) return null;
    return { body: resource.body, ...(resource.moduleType === undefined ? {} : { moduleType: resource.moduleType }) };
  }
  async function handlerReply(request: Extract<GateRequest, { kind: "handler" }>): Promise<GateReply> {
    const blocked = scriptsBlocked(request.requestId);
    if (blocked) return blocked;
    const hashesFor = async (policies: typeof ctx.policies): Promise<string[]> =>
      await inlineBodyHashes(request.body, inlineHashAlgorithms(policies, "handler"));
    const verdict = cspAllowsInlineHandler(ctx.policies, await hashesFor(ctx.policies));
    if (!verdict.allowed) {
      return refused(request.requestId, "csp",
        `Refused to execute inline event handler because it violates the following Content Security ` +
        `Policy directive: "${verdict.directive}".${HANDLER_MESSAGE_SUFFIX}`);
    }
    if (ctx.reportOnlyPolicies.length > 0) {
      const ro = cspAllowsInlineHandler(ctx.reportOnlyPolicies, await hashesFor(ctx.reportOnlyPolicies));
      if (!ro.allowed) {
        return { requestId: request.requestId, allowed: true,
          reportOnly: `[Report Only] Refused to execute inline event handler because it violates the ` +
            `following Content Security Policy directive: "${ro.directive}".${HANDLER_MESSAGE_SUFFIX}` };
      }
    }
    return { requestId: request.requestId, allowed: true };
  }
  async function scriptReply(request: Extract<GateRequest, { kind: "script" }>): Promise<GateReply> {
    const blocked = scriptsBlocked(request.requestId);
    if (blocked) return blocked;
    let url: string | null = null;
    if (request.url !== null) { url = absoluteUrl(request.url);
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
    const cached = cachedScript(request, before.upgradeTo ?? url);
    if (cached) return { requestId: request.requestId, allowed: true, ...cached, ...reportOnly };
    const redirectRefusal: { decision: ScriptGateDecision | null } = { decision: null };
    const fetched = await fetchResource(
      before.upgradeTo ?? url,
      { "x-kitesurf-resource-type": "Script", "x-kitesurf-initiator": "script", "x-kitesurf-script-cors": request.corsMode },
      async (hopUrl) => {
        const hop = checkScriptRedirect(ctx, gateReq, hopUrl);
        if (hop.allowed) return hop.upgradeTo ?? hopUrl;
        redirectRefusal.decision = hop; return null;
      });
    if (!fetched.ok) {
      const refusal = redirectRefusal.decision;
      return refused(request.requestId, refusal?.reason ?? "fetch", refusal?.message ?? fetched.message);
    }
    const response = await checkScriptResponse({ ...gateReq, ...expected }, facts(fetched));
    if (!response.allowed) return refused(request.requestId, response.reason ?? "csp", response.message ?? "Script blocked.");
    return { requestId: request.requestId, allowed: true, body: decoder.decode(fetched.bytes),
      ...(response.moduleType === undefined ? {} : { moduleType: response.moduleType }), ...reportOnly };
  }
  async function styleReply(request: Extract<GateRequest, { kind: "style-link" | "style-import" }>): Promise<GateReply> {
    const url = absoluteUrl(request.url);
    if (url === null) return refused(request.requestId, "url", `Invalid stylesheet URL '${request.url}'.`);
    const nonce = request.kind === "style-link" ? (request.nonce ?? null) : null;
    const integrity = request.kind === "style-link" ? (request.integrity ?? null) : null;
    const before = await checkStyleBeforeFetch(ctx, { url, nonce });
    if (!before.allowed) return refused(request.requestId, before.reason ?? "csp", before.message ?? "Stylesheet blocked.");
    const corsMode = request.kind === "style-link" ? request.corsMode : "no-cors";
    const redirectRefusal: { decision: StyleGateDecision | null } = { decision: null };
    const fetched = await fetchResource(before.upgradeTo ?? url, {
      "x-kitesurf-resource-type": "Stylesheet", "x-kitesurf-stylesheet-cors": corsMode,
    }, async (hopUrl) => {
      const hop = await checkStyleBeforeFetch(ctx, { url: hopUrl, nonce, redirected: true });
      if (hop.allowed) return hop.upgradeTo ?? hopUrl;
      redirectRefusal.decision = hop; return null;
    });
    if (!fetched.ok) {
      const refusal = redirectRefusal.decision;
      return refused(request.requestId, refusal?.reason ?? "fetch", refusal?.message ?? fetched.message);
    }
    const corsVerdict = fetched.headers.get(KITESURF_CORS_VERDICT_HEADER);
    const response = checkStyleResponse({ url: fetched.finalUrl }, {
      contentType: fetched.headers.get("content-type"),
      contentTypeOptions: fetched.headers.get(KITESURF_NOSNIFF_HEADER),
      sameOrigin: sameOrigin(fetched.finalUrl), quirksMode: options.quirksMode === true,
      corsVerdict });
    if (!response.allowed) return refused(request.requestId, response.reason ?? "csp", response.message ?? "Stylesheet blocked.");
    const integrityVerdict = await checkStyleIntegrity({ url: fetched.finalUrl, integrity }, {
      bytes: fetched.bytes, opaque: responseIsOpaque(corsVerdict) });
    if (!integrityVerdict.allowed) {
      return refused(request.requestId, integrityVerdict.reason ?? "sri-mismatch",
        integrityVerdict.message ?? "Stylesheet blocked.");
    }
    return { requestId: request.requestId, allowed: true, body: decoder.decode(fetched.bytes),
      ...(response.readable === undefined ? {} : { readable: response.readable }),
      ...(before.reportOnly === undefined ? {} : { reportOnly: before.reportOnly }) };
  }
  async function workerReply(request: Extract<GateRequest, { kind: "worker" }>): Promise<GateReply> {
    const blocked = scriptsBlocked(request.requestId);
    if (blocked) return blocked;
    const url = absoluteUrl(request.url);
    if (url === null) return refused(request.requestId, "url", `Invalid worker URL '${request.url}'.`);
    if (!sameOrigin(url)) {
      return refused(request.requestId, "origin",
        `Failed to construct 'Worker': Script at '${url}' cannot be accessed from origin '${pageOrigin || "null"}'.`);
    }
    const verdict = cspAllowsWorker(ctx.policies, { url, documentUrl: gate.documentUrl });
    if (!verdict.allowed) return refused(request.requestId, "csp",
      `Creating a worker from '${url}' violates the Content Security Policy directive: "${verdict.directive}".`);
    const redirectRefusal: { decision: ScriptGateDecision | null; origin: boolean } = { decision: null, origin: false };
    const fetched = await fetchResource(url, {
      "x-kitesurf-resource-type": "Script", "x-kitesurf-initiator": "script", "x-kitesurf-script-cors": "same-origin",
    }, async (hopUrl) => {
      if (!sameOrigin(hopUrl)) { redirectRefusal.origin = true; return null; }
      const hop = checkWorkerRedirect(ctx, url, hopUrl);
      if (hop.allowed) return hop.upgradeTo ?? hopUrl;
      redirectRefusal.decision = hop; return null;
    });
    if (!fetched.ok) {
      if (redirectRefusal.origin) {
        return refused(request.requestId, "origin",
          `Failed to construct 'Worker': Script at '${url}' cannot be accessed from origin '${pageOrigin || "null"}'.`);
      }
      const refusal = redirectRefusal.decision;
      return refused(request.requestId, refusal?.reason ?? "fetch", refusal?.message ?? fetched.message);
    }
    const response = await checkScriptResponse({ url: fetched.finalUrl, module: request.module }, facts(fetched));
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
        const nonce = request.kind === "style-element" ? (request.nonce ?? null) : null;
        const before = await checkStyleBeforeFetch(ctx, {
          url: null, body: request.body, attribute: request.kind === "style-attribute", nonce });
        if (!before.allowed) return refused(request.requestId, before.reason ?? "csp", before.message ?? "Style blocked.");
        return { requestId: request.requestId, allowed: true,
          ...(before.reportOnly === undefined ? {} : { reportOnly: before.reportOnly }) };
      }
      case "handler": return handlerReply(request);
      case "javascript-url": {
        const blocked = scriptsBlocked(request.requestId);
        if (blocked) return blocked;
        const before = await checkScriptBeforeFetch(ctx, { url: null, body: request.body,
          runtimeInserted: false, javascriptUrl: true });
        if (!before.allowed) return refused(request.requestId, before.reason ?? "csp", before.message ?? "JavaScript URL blocked.");
        return { requestId: request.requestId, allowed: true,
          ...(before.reportOnly === undefined ? {} : { reportOnly: before.reportOnly }) };
      }
      case "policy": {
        const added = parseCspPolicies([request.content], false);
        if (added.some((p) => !ctx.policies.some((known) => known.text === p.text))) prefetchIsCurrent = false;
        ctx.policies.push(...added);
        if (added.some((p) => p.directives.has("upgrade-insecure-requests"))) ctx.upgradeInsecureRequests = true;
        return { requestId: request.requestId, allowed: true };
      }
    }
  }
  return { async handle(request) {
    if (typeof request.requestId !== "string" || request.requestId.length === 0) {
      return refused("", "invalid", "Gate request id is invalid.");
    }
    // Ids are scoped to this document's gate so a shared table could not replay another's id.
    const key = `${gate.gateId}\u0000${request.requestId}`;
    if (used.has(key)) return refused(request.requestId, "replayed", "Gate request id was already used.");
    used.add(key);
    return decide(request);
  } };
}
export interface SessionGate {
  request(request: GateRequest): Promise<GateReply>;
  setDocumentGate(gate: DocumentGate): void;
  revoke(): void;
}
function inactiveGate(request: GateRequest, reason: string, message: string): GateReply {
  const requestId = typeof request?.requestId === "string" ? request.requestId : "";
  return refused(requestId, reason, message);
}
/** One document's gate stub, revoked when its navigation ends so it cannot serve another. */
export function createSessionGate(options: Omit<GateServiceOptions, "gate">): SessionGate {
  let service: GateService | null = null;
  let active = true;
  return {
    async request(request) {
      if (!active) return inactiveGate(request, "navigation", "The document gate is no longer active.");
      if (!service) return inactiveGate(request, "gate", "No document gate is installed.");
      return service.handle(request);
    },
    setDocumentGate(gate) {
      if (!active) return;
      service = createGateService({ ...options, gate });
    },
    revoke() { active = false; service = null; },
  };
}
