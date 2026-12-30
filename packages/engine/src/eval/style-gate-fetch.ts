// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
// Shared stylesheet gate: policy before the fetch, each redirect hop, response MIME and SRI.
import {
  checkStyleBeforeFetch, checkStyleIntegrity, checkStyleResponse, responseIsOpaque,
  type ScriptGateContext, type StyleGateDecision,
} from "@kitesurf/script-gate";
export interface StyleGateRequestFacts {
  url: string; nonce: string | null; integrity: string | null; corsMode: "cors" | "no-cors";
}
export interface StyleGateResponseFacts {
  finalUrl: string; bytes: Uint8Array | null;
  contentType: string | null; contentTypeOptions: string | null; corsVerdict: string | null;
}
export interface StyleGateOutcome {
  allowed: boolean; reason?: string; message?: string; reportOnly?: string; readable?: boolean; upgradeTo?: string;
}
function originOf(value: string): string {
  try { return new URL(value).origin; } catch { return ""; }
}
/** Checks CSP and mixed content before the first fetch; carries the URL it upgrades to. */
export async function styleBeforeFetch(ctx: ScriptGateContext, request: StyleGateRequestFacts): Promise<StyleGateOutcome> {
  const before = await checkStyleBeforeFetch(ctx, { url: request.url, nonce: request.nonce, integrity: request.integrity });
  if (!before.allowed) return { allowed: false, reason: before.reason ?? "csp", message: before.message ?? "Stylesheet blocked." };
  return { allowed: true, ...(before.upgradeTo === undefined ? {} : { upgradeTo: before.upgradeTo }),
    ...(before.reportOnly === undefined ? {} : { reportOnly: before.reportOnly }) };
}
/** Rechecks each redirect hop against the same policy, as Chrome does for a stylesheet. */
export function styleRedirectCheck(
  ctx: ScriptGateContext, request: StyleGateRequestFacts, onRefusal: (decision: StyleGateDecision) => void,
): (hopUrl: string) => Promise<string | null> {
  return async (hopUrl: string): Promise<string | null> => {
    const hop = await checkStyleBeforeFetch(ctx, { url: hopUrl, nonce: request.nonce, redirected: true });
    if (hop.allowed) return hop.upgradeTo ?? hopUrl;
    onRefusal(hop);
    return null;
  };
}
/** Checks response MIME, nosniff, CORS readability and integrity on the final bytes. */
export async function styleAfterFetch(
  pageOrigin: string, quirksMode: boolean, request: StyleGateRequestFacts, facts: StyleGateResponseFacts,
): Promise<StyleGateOutcome> {
  const response = checkStyleResponse({ url: facts.finalUrl }, {
    contentType: facts.contentType, contentTypeOptions: facts.contentTypeOptions,
    sameOrigin: pageOrigin !== "" && originOf(facts.finalUrl) === pageOrigin, quirksMode,
    corsVerdict: facts.corsVerdict,
  });
  if (!response.allowed) return { allowed: false, reason: response.reason ?? "csp", message: response.message ?? "Stylesheet blocked." };
  const integrity = await checkStyleIntegrity({ url: facts.finalUrl, integrity: request.integrity }, {
    bytes: facts.bytes ?? new Uint8Array(0), opaque: responseIsOpaque(facts.corsVerdict),
  });
  if (!integrity.allowed) {
    return { allowed: false, reason: integrity.reason ?? "sri-mismatch", message: integrity.message ?? "Stylesheet blocked." };
  }
  return { allowed: true, readable: response.readable !== false };
}
