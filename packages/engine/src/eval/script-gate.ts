// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Builds document script policy and gates import maps and scripts before fetch.

import {
  buildScriptGateContext,
  checkScriptBeforeFetch,
  cspAllowsEval,
  scriptGateIsNoop,
  type ScriptGateContext,
} from "@kitesurf/script-gate";
import type { DocumentGate, ImportMapDecision, ParserScriptDecision, ParserStyleDecision,
  ResourceDecision } from "@kitesurf/jsrpc-types/page-script";
import type { SandboxRestrictions } from "@kitesurf/jsrpc-types/sandbox";
import type { DocScan, ParentScriptDescriptor } from "../wasm.ts";

export interface DocumentPolicySources {
  csp?: string | null;
  cspReportOnly?: string | null;
  scan?: DocScan | null;
}

export function documentGateContext(
  documentUrl: string,
  sources: DocumentPolicySources,
): ScriptGateContext {
  return buildScriptGateContext(documentUrl, {
    cspHeaders: [sources.csp],
    cspReportOnlyHeaders: [sources.cspReportOnly],
    metaCsp: sources.scan?.metaCsp ?? [],
  });
}
const UNUSABLE_BASE_SCHEMES = new Set(["data:", "javascript:", "vbscript:"]);

export function documentBaseUrl(pageUrl: string, baseHref: string | null | undefined): string {
  if (!baseHref) return pageUrl;
  try {
    const base = new URL(baseHref, pageUrl || undefined);
    // Chrome ignores data: and javascript: bases, and vbscript: is never usable; the engine's
    // other fetches skip the same three.
    return UNUSABLE_BASE_SCHEMES.has(base.protocol) ? pageUrl : base.toString();
  } catch {
    return pageUrl;
  }
}
export function resolveScriptUrl(src: string, baseUrl: string): string | null {
  if (!src) return null;
  try {
    return baseUrl ? new URL(src, baseUrl).toString() : new URL(src).toString();
  } catch {
    return null;
  }
}
export interface DocumentGateInput {
  documentUrl: string; frameId?: string; gateId?: string; sources?: DocumentPolicySources;
  sandbox?: SandboxRestrictions | null; scriptExecutionDisabled?: boolean; baseHref?: string | null;
  // The embedder's committed origin for about:blank/srcdoc; derived from the URL otherwise.
  documentOrigin?: string;
  // The embedder's origin for about:blank and srcdoc documents when documentOrigin is absent.
  embedderOrigin?: string;
  parserScripts?: readonly ParserScriptDecision[]; parserStyles?: readonly ParserStyleDecision[];
  importMaps?: readonly ImportMapDecision[]; resources?: ReadonlyMap<string, ResourceDecision>;
}
function derivedDocumentOrigin(
  documentUrl: string,
  sandbox: SandboxRestrictions | null | undefined,
  embedderOrigin?: string,
): string {
  if (sandbox && sandbox.sameOrigin === false) return "";
  try {
    const url = new URL(documentUrl);
    if (url.protocol === "blob:") return new URL(url.pathname).origin;
    if (url.protocol === "data:") return "";
    if (url.protocol === "about:") {
      return url.pathname === "blank" || url.pathname === "srcdoc" ? (embedderOrigin ?? "") : "";
    }
    return url.origin;
  } catch {
    return "";
  }
}
/** Builds the immutable per-document gate snapshot before any page script runs. */
export function buildDocumentGate(input: DocumentGateInput): DocumentGate {
  const ctx = documentGateContext(input.documentUrl, input.sources ?? {});
  const copy = <T extends object>(items: readonly T[] | undefined): T[] =>
    (items ?? []).map((item) => ({ ...item }));
  const resources = new Map<string, ResourceDecision>();
  for (const [key, decision] of input.resources ?? []) resources.set(key, { ...decision });
  const sandboxScripts = input.sandbox?.scripts !== false;
  const scriptExecutionDisabled = input.scriptExecutionDisabled === true;
  return {
    gateId: input.gateId ?? crypto.randomUUID(), frameId: input.frameId ?? "", documentUrl: input.documentUrl,
    baseUrl: documentBaseUrl(input.documentUrl, input.baseHref ?? input.sources?.scan?.baseHref ?? null),
    documentOrigin: input.documentOrigin ?? derivedDocumentOrigin(
      input.documentUrl, input.sandbox, input.embedderOrigin),
    policies: { enforced: ctx.policies.map((p) => p.text), reportOnly: ctx.reportOnlyPolicies.map((p) => p.text) },
    upgradeInsecureRequests: ctx.upgradeInsecureRequests, sandboxScripts, scriptExecutionDisabled,
    evalAllowed: cspAllowsEval(ctx.policies).allowed,
    parserScripts: copy(input.parserScripts), parserStyles: copy(input.parserStyles),
    importMaps: copy(input.importMaps), resources,
  };
}

export interface GatedImportMap {
  source: string;
  baseUrl: string;
  scriptDomIndex: number;
}

export async function applyImportMapGate(
  importMaps: readonly DocScan["importMaps"][number][],
  gate: ScriptGateContext,
  pageUrl: string,
): Promise<GatedImportMap[]> {
  const out: GatedImportMap[] = [];
  for (const map of importMaps) {
    if (!scriptGateIsNoop(gate)) {
      const decision = await checkScriptBeforeFetch(gate, {
        url: null,
        nonce: map.nonce,
        body: map.body,
        runtimeInserted: false,
        module: false,
      });
      if (decision.reportOnly) {
        console.warn(`[kitesurf-csp] ${decision.reportOnly}`);
      }
      if (!decision.allowed) {
        console.warn(
          `[kitesurf-csp] blocked (${decision.reason ?? "csp"}) import map: ` +
            (decision.message ?? "blocked by policy"),
        );
        continue;
      }
    }
    out.push({
      source: map.body,
      baseUrl: documentBaseUrl(pageUrl, map.baseHref),
      scriptDomIndex: map.scriptDomIndex,
    });
  }
  return out;
}

// A learned script passes the gate again, with its element's nonce, when the page inserts it.
// Its prefetch has no nonce to show, so one is taken as given; hosts and 'none' still bind it.
export function learnedScriptGate(gate: ScriptGateContext): ScriptGateContext {
  return { ...gate, aheadOfInsertion: true };
}

export async function applyPreFetchScriptGate(
  descriptors: readonly ParentScriptDescriptor[],
  gate: ScriptGateContext,
  baseUrl: string,
): Promise<ParentScriptDescriptor[]> {
  const out = descriptors.map((d) => ({ ...d }));
  if (scriptGateIsNoop(gate)) return out;

  await Promise.all(
    out.map(async (d) => {
      if (d.injected === true) return;
      const url = d.src ? resolveScriptUrl(d.src, baseUrl) : null;
      if (d.src && url === null) return;
      const decision = await checkScriptBeforeFetch(gate, {
        url,
        integrity: d.integrity ?? null,
        nonce: d.nonce ?? null,
        body: d.src ? "" : (d.body ?? ""),
        runtimeInserted: false,
        module: d.kind === "module",
      });
      if (decision.reportOnly) {
        console.warn(`[kitesurf-csp] ${decision.reportOnly}`);
      }
      if (!decision.allowed) {
        d.blocked = {
          reason: decision.reason ?? "csp",
          message: decision.message ?? "blocked by policy",
        };
        return;
      }
      if (decision.upgradeTo) d.resolvedSrc = decision.upgradeTo;
    }),
  );
  return out;
}
function descriptorUrl(d: ParentScriptDescriptor, baseUrl: string): string | undefined {
  if (!d.src) return undefined;
  const resolved = resolveScriptUrl(d.src, baseUrl);
  if (d.kind === "module") return resolved ?? d.resolvedSrc;
  return d.resolvedSrc ?? resolved ?? undefined;
}
function descriptorCorsMode(d: ParentScriptDescriptor): "cors" | "no-cors" {
  return d.kind === "module" || d.crossOrigin != null ? "cors" : "no-cors";
}
export interface ScriptGateDecisions {
  parserScripts: ParserScriptDecision[];
  resources: Map<string, ResourceDecision>;
}
/** Turns the prefetch gate's decisions into the document gate's parser scripts and resources. */
export function scriptGateDecisions(
  descriptors: readonly ParentScriptDescriptor[],
  baseUrl: string,
): ScriptGateDecisions {
  const parserScripts: ParserScriptDecision[] = [];
  const resources = new Map<string, ResourceDecision>();
  for (const d of descriptors) {
    if (d.injected) continue;
    const url = descriptorUrl(d, baseUrl);
    const common = {
      ...(url === undefined ? {} : { url }),
      kind: d.kind,
      ...(d.kind === "module" ? { moduleType: "javascript" as const } : {}),
    };
    let decision: ParserScriptDecision;
    if (d.blocked) {
      decision = { allowed: false, reason: d.blocked.reason, message: d.blocked.message, ...common };
    } else if (d.prefetchError) {
      decision = { allowed: false, reason: "fetch", message: d.prefetchError, ...common };
    } else {
      const body = d.src ? d.prefetchedSource : d.body;
      decision = { allowed: true, ...(body === undefined ? {} : { body }), ...common };
    }
    parserScripts.push(decision);
    if (url === undefined) continue;
    if (!decision.allowed || decision.body !== undefined) {
      const resource: ResourceDecision = decision.allowed
        ? { allowed: true, url, ...(decision.body === undefined ? {} : { body: decision.body }),
            ...(decision.moduleType === undefined ? {} : { moduleType: decision.moduleType }) }
        : { allowed: false, url, reason: decision.reason ?? "csp",
            message: decision.message ?? "Script blocked." };
      resources.set(`${url}\u0000${descriptorCorsMode(d)}`, resource);
    }
  }
  return { parserScripts, resources };
}
export interface ChildDocumentGateInput {
  documentUrl: string;
  frameId: string;
  sources: DocumentPolicySources;
  sandbox?: SandboxRestrictions | null;
  scriptExecutionDisabled?: boolean;
  embedderOrigin?: string;
  descriptors?: readonly ParentScriptDescriptor[];
}
/** Builds a child frame's own gate from its own document, policies and sandbox. */
export async function buildChildDocumentGate(
  input: ChildDocumentGateInput,
): Promise<DocumentGate> {
  const scan = input.sources.scan;
  const gateContext = documentGateContext(input.documentUrl, input.sources);
  const baseUrl = documentBaseUrl(input.documentUrl, scan?.baseHref);
  const gated = await applyPreFetchScriptGate(
    input.descriptors ?? scan?.scripts ?? [], gateContext, baseUrl);
  const importMaps = await applyImportMapGate(scan?.importMaps ?? [], gateContext, input.documentUrl);
  const decisions = scriptGateDecisions(gated, baseUrl);
  return buildDocumentGate({
    documentUrl: input.documentUrl, frameId: input.frameId, sources: input.sources,
    sandbox: input.sandbox, scriptExecutionDisabled: input.scriptExecutionDisabled,
    embedderOrigin: input.embedderOrigin,
    parserScripts: decisions.parserScripts, importMaps, resources: decisions.resources,
  });
}
