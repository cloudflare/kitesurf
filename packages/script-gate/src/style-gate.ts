// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
// Applies shared CSP, mixed-content, MIME and nosniff rules to stylesheets and style attributes.
import {
  cspAllowsStyleAttribute, cspAllowsStyleElement, cspAllowsStyleUrl, inlineHashAlgorithms,
  type CspPolicy,
} from "./csp.ts";
import { inlineBodyHashes, isPotentiallyTrustworthy, parseOrNull, type ScriptGateContext } from "./gate.ts";
import { responseIsOpaque } from "./gateway-headers.ts";
import { hasNosniff, mimeEssence } from "./mime.ts";
import { digestBase64, integrityMatches, parseIntegrity } from "./sri.ts";
import { awaitable, nullPrototype, urlProtocol, urlProtocolSet, urlToString } from "./intrinsics.ts";
export type StyleBlockReason = "csp" | "mime" | "nosniff" | "mixed-content" | "sri-mismatch" | "sri-opaque";
export interface StyleGateDecision {
  allowed: boolean; reason?: StyleBlockReason; message?: string; upgradeTo?: string; reportOnly?: string; readable?: boolean;
}
export interface StyleGateRequest {
  url: string | null; nonce?: string | null; body?: string; attribute?: boolean; redirected?: boolean;
  integrity?: string | null;
}
export interface StyleResponseFacts {
  contentType?: string | null; contentTypeOptions?: string | null; sameOrigin?: boolean; quirksMode?: boolean; corsVerdict?: string | null;
}
const ALLOWED: StyleGateDecision = nullPrototype({ allowed: true });
export function checkStyleReadable(corsVerdict: string | null | undefined): boolean {
  return !responseIsOpaque(corsVerdict ?? null);
}
async function hashesFor(request: StyleGateRequest, policies: readonly CspPolicy[]): Promise<string[]> {
  if (request.url !== null || !request.body) return [];
  const directive = request.attribute === true ? "style-attribute" : "style";
  return await awaitable(inlineBodyHashes(request.body, inlineHashAlgorithms(policies, directive)));
}
function evaluateStyle(
  ctx: ScriptGateContext, policies: readonly CspPolicy[], request: StyleGateRequest, hashes: readonly string[],
): { allowed: boolean; directive: string | undefined } {
  if (request.url !== null) {
    const v = cspAllowsStyleUrl(policies, { url: request.url, documentUrl: ctx.documentUrl,
      nonce: request.nonce ?? null, redirected: request.redirected === true });
    return { allowed: v.allowed, directive: v.directive };
  }
  const v = request.attribute === true
    ? cspAllowsStyleAttribute(policies, hashes)
    : cspAllowsStyleElement(policies, { url: null, documentUrl: ctx.documentUrl, nonce: request.nonce ?? null }, hashes);
  return { allowed: v.allowed, directive: v.directive };
}
function refusalMessage(request: StyleGateRequest, directive: string | undefined): string {
  if (request.url === null) {
    const subject = request.attribute === true ? "style attribute" : "inline style";
    return `Refused to apply ${subject} because it violates the Content Security Policy directive: ` +
      `"${directive}". Either the 'unsafe-inline' keyword, a hash or a nonce is required.`;
  }
  return `Refused to load the stylesheet '${request.url}' because it violates the Content Security ` +
    `Policy directive: "${directive}".`;
}
/** Checks CSP and mixed content before fetching a stylesheet or applying inline style.
 *  A null URL means inline `<style>` (or a style attribute when `attribute` is true). */
export async function checkStyleBeforeFetch(ctx: ScriptGateContext, request: StyleGateRequest): Promise<StyleGateDecision> {
  let url = request.url;
  let upgradedTo: string | undefined;
  if (url !== null) {
    const documentUrl = parseOrNull(ctx.documentUrl);
    const target = parseOrNull(url);
    if (documentUrl && target && urlProtocol(documentUrl) === "https:" && !isPotentiallyTrustworthy(target)) {
      if (ctx.upgradeInsecureRequests && urlProtocol(target) === "http:") {
        urlProtocolSet(target, "https:"); url = urlToString(target); upgradedTo = url;
      } else {
        return nullPrototype({ allowed: false, reason: "mixed-content",
          message: `Mixed Content: the page at ${ctx.documentUrl} was loaded over HTTPS, but requested ` +
            `an insecure stylesheet ${url}. This request has been blocked.` });
      }
    }
  }
  const effective = url === request.url ? request : { ...request, url };
  const allowedResult = upgradedTo === undefined ? ALLOWED : nullPrototype({ allowed: true, upgradeTo: upgradedTo });
  if (ctx.policies.length === 0 && ctx.reportOnlyPolicies.length === 0) return allowedResult;
  const enforced = evaluateStyle(ctx, ctx.policies, effective, await hashesFor(effective, ctx.policies));
  if (!enforced.allowed) {
    return nullPrototype({ allowed: false, reason: "csp", message: refusalMessage(effective, enforced.directive) });
  }
  if (ctx.reportOnlyPolicies.length > 0) {
    const ro = evaluateStyle(ctx, ctx.reportOnlyPolicies, effective, await hashesFor(effective, ctx.reportOnlyPolicies));
    if (!ro.allowed) {
      return nullPrototype({ allowed: true, reportOnly: `[Report Only] ` + refusalMessage(effective, ro.directive),
        ...(upgradedTo === undefined ? {} : { upgradeTo: upgradedTo }) });
    }
  }
  return allowedResult;
}
/** Checks a stylesheet body against the link's integrity attribute. */
export async function checkStyleIntegrity(
  request: StyleGateRequest,
  response: { bytes: Uint8Array; opaque: boolean },
): Promise<StyleGateDecision> {
  const metadata = parseIntegrity(request.integrity ?? null);
  const strongest = metadata[0];
  if (!strongest) return ALLOWED;
  const url = request.url ?? "";
  if (response.opaque) {
    return nullPrototype({ allowed: false, reason: "sri-opaque",
      message: `Failed to find a valid digest in the 'integrity' attribute for resource '${url}' ` +
        `with computed integrity '<opaque>'. The resource has been blocked.` });
  }
  if (await awaitable(integrityMatches(response.bytes, metadata))) return ALLOWED;
  const actual = await awaitable(digestBase64(response.bytes, strongest.algorithm));
  return nullPrototype({ allowed: false, reason: "sri-mismatch",
    message: `Failed to find a valid digest in the 'integrity' attribute for resource '${url}' ` +
      `with computed ${strongest.algorithm.toUpperCase()} integrity '${actual ?? "<unavailable>"}'. ` +
      `The resource has been blocked.` });
}
/** Checks stylesheet response MIME, nosniff and readability after fetch.
 *  Quirks mode accepts a same-origin non-CSS type without nosniff, as Chrome does. */
export function checkStyleResponse(request: StyleGateRequest, response: StyleResponseFacts): StyleGateDecision {
  const url = request.url ?? "";
  const essence = mimeEssence(response.contentType);
  const readable = checkStyleReadable(response.corsVerdict);
  if (essence !== "text/css") {
    if (hasNosniff(response.contentTypeOptions)) {
      return nullPrototype({ allowed: false, reason: "nosniff", readable,
        message: `Refused to apply style from '${url}' because its MIME type ('${essence}') is not a ` +
          `supported stylesheet MIME type, and strict MIME checking is enabled.` });
    }
    const sameOrigin = response.sameOrigin !== false;
    const quirksAllows = sameOrigin && response.quirksMode === true;
    const crossNoType = !sameOrigin && (essence === "" || essence === "application/x-unknown-content-type");
    if (!quirksAllows && !crossNoType) {
      return nullPrototype({ allowed: false, reason: "mime", readable,
        message: `Refused to apply style from '${url}' because its MIME type ('${essence}') is not a ` +
          `supported stylesheet MIME type.` });
    }
  }
  return nullPrototype({ allowed: true, readable });
}
