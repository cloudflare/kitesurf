// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Applies shared CSP, mixed-content, MIME, and SRI rules. The engine prefetchers, module walker,
// inserted scripts and Wind's module fallback all call it, so a refusal cannot be refetched.

import {
  cspAllowsScript,
  cspAllowsWorker,
  inlineHashAlgorithms,
  parseCspPolicies,
  type CspPolicy,
} from "./csp.ts";
import {
  arrayConcat,
  arrayFilter,
  arrayIncludes,
  arrayPush,
  arraySome,
  awaitable,
  mapHas,
  nullPrototype,
  NativeTextEncoder,
  NativeURL,
  stringEndsWith,
  stringStartsWith,
  stringToLowerCase,
  textEncoderEncode,
  urlHostname,
  urlOrigin,
  urlProtocol,
  urlProtocolSet,
  urlToString,
} from "./intrinsics.ts";
import {
  blockedByNosniff,
  blockedScriptMime,
  isModuleMime,
  mimeEssence,
  type ModuleType,
} from "./mime.ts";
import { digestBase64, integrityMatches, parseIntegrity, type SriAlgorithm } from "./sri.ts";

export type ScriptBlockReason =
  | "csp"
  | "sandbox"
  | "disabled"
  | "mime"
  | "mixed-content"
  | "nosniff"
  | "sri-mismatch"
  | "sri-opaque"
  | "sri-no-bytes";

/** Carries allow/block status plus optional report-only text, URL upgrades, or module type. */
export interface ScriptGateDecision {
  allowed: boolean;
  reason?: ScriptBlockReason;
  message?: string;
  upgradeTo?: string;
  reportOnly?: string;
  moduleType?: ModuleType;
}

const ALLOWED: ScriptGateDecision = nullPrototype({ allowed: true });

export interface ScriptGateContext {
  documentUrl: string;
  policies: CspPolicy[];
  reportOnlyPolicies: CspPolicy[];
  upgradeInsecureRequests: boolean;
  /** The check is for a script the page will insert itself, ahead of the insertion: a nonce
   *  source counts as met and the script as runtime-inserted. Hosts and 'none' still bind. */
  aheadOfInsertion?: boolean;
}

export interface ScriptGateSources {
  cspHeaders?: readonly (string | null | undefined)[];
  cspReportOnlyHeaders?: readonly (string | null | undefined)[];
  metaCsp?: readonly (string | null | undefined)[];
}

/** Builds enforced and report-only policies; meta CSP entries are not comma-split. */
export function buildScriptGateContext(
  documentUrl: string,
  sources: ScriptGateSources = {},
): ScriptGateContext {
  // Meta CSP is one policy per tag; its commas must not be split into extra policies.
  const policies = arrayConcat(
    parseCspPolicies(sources.cspHeaders ?? []),
    parseCspPolicies(sources.metaCsp ?? [], false),
  );
  const reportOnlyPolicies = parseCspPolicies(sources.cspReportOnlyHeaders ?? []);
  const upgradeInsecureRequests = arraySome(policies, (policy) =>
    mapHas(policy.directives, "upgrade-insecure-requests"),
  );
  return {
    documentUrl,
    policies,
    reportOnlyPolicies,
    upgradeInsecureRequests,
  };
}

export function scriptGateIsNoop(ctx: ScriptGateContext): boolean {
  return (
    ctx.policies.length === 0 &&
    ctx.reportOnlyPolicies.length === 0 &&
    !stringStartsWith(ctx.documentUrl, "https:")
  );
}

/** Shared facts for both checks; null URLs mean inline code.
 * `runtimeInserted` selects the CSP strict-dynamic behavior. `expectedModuleType` is the type a
 * dynamic import requested, which the response MIME must match.
 */
export interface ScriptGateRequest {
  url: string | null;
  integrity?: string | null;
  nonce?: string | null;
  body?: string;
  runtimeInserted?: boolean;
  module?: boolean;
  expectedModuleType?: ModuleType;
  /** The code is a javascript: URL: hashes need 'unsafe-hashes' and cover the URL. */
  javascriptUrl?: boolean;
}

export function isPotentiallyTrustworthy(url: URL): boolean {
  const protocol = urlProtocol(url);
  if (protocol === "https:" || protocol === "wss:") return true;
  if (protocol === "file:" || protocol === "data:") return true;
  if (protocol === "blob:") {
    const origin = parseOrNull(urlOrigin(url));
    return origin !== null && isPotentiallyTrustworthy(origin);
  }
  const host = stringToLowerCase(urlHostname(url));
  return (
    host === "localhost" ||
    stringEndsWith(host, ".localhost") ||
    host === "127.0.0.1" ||
    host === "[::1]" ||
    host === "::1"
  );
}

export function parseOrNull(value: string | null | undefined): URL | null {
  if (!value) return null;
  try {
    return new NativeURL(value);
  } catch {
    return null;
  }
}

/** Checks CSP and mixed content before fetching a script; a null URL means inline code.
 * Report-only violations return `allowed: true` with a `reportOnly` message.
 */
export async function checkScriptBeforeFetch(
  ctx: ScriptGateContext,
  request: ScriptGateRequest,
): Promise<ScriptGateDecision> {
  let url = request.url;
  let upgradedTo: string | null = null;

  if (url !== null) {
    const documentUrl = parseOrNull(ctx.documentUrl);
    const target = parseOrNull(url);
    if (
      documentUrl &&
      target &&
      urlProtocol(documentUrl) === "https:" &&
      !isPotentiallyTrustworthy(target)
    ) {
      if (ctx.upgradeInsecureRequests && urlProtocol(target) === "http:") {
        urlProtocolSet(target, "https:");
        url = urlToString(target);
        upgradedTo = url;
      } else {
        return nullPrototype({
          allowed: false,
          reason: "mixed-content",
          message:
            `Mixed Content: the page at ${ctx.documentUrl} was loaded over ` +
            `HTTPS, but requested an insecure script ${request.url}. ` +
            `This request has been blocked; the content must be served over HTTPS.`,
        });
      }
    }
  }

  if (ctx.policies.length === 0 && ctx.reportOnlyPolicies.length === 0) {
    return upgradedTo === null ? ALLOWED : nullPrototype({ allowed: true, upgradeTo: upgradedTo });
  }

  const javascriptUrl = request.javascriptUrl === true;
  const hashSource = javascriptUrl ? `javascript:${request.body ?? ""}` : (request.body ?? "");
  const enforcedHashAlgorithms =
    url === null && request.body ? inlineHashAlgorithms(ctx.policies) : [];
  let inlineHashes: string[] = [];
  if (url === null && request.body) {
    inlineHashes = await awaitable(inlineBodyHashes(hashSource, enforcedHashAlgorithms));
  }
  const inlineKind = javascriptUrl ? { inlineKind: "javascript-url" as const } : {};

  const verdict = cspAllowsScript(
    ctx.policies,
    {
      url,
      documentUrl: ctx.documentUrl,
      nonce: request.nonce ?? null,
      nonceAssumed: ctx.aheadOfInsertion === true,
      runtimeInserted: request.runtimeInserted === true || ctx.aheadOfInsertion === true,
      ...inlineKind,
    },
    inlineHashes,
  );
  const scriptDescription =
    url === null ? (javascriptUrl ? "JavaScript URL" : "inline script") : `script from '${url}'`;
  if (!verdict.allowed) {
    return nullPrototype({
      allowed: false,
      reason: "csp",
      message:
        `Refused to execute ${scriptDescription} because it violates the following ` +
        `Content Security Policy directive: "${verdict.directive}". ` +
        (url === null
          ? "Either the 'unsafe-inline' keyword, a hash, or a nonce is required to enable inline execution."
          : ""),
    });
  }

  if (ctx.reportOnlyPolicies.length > 0) {
    let reportOnlyHashes = inlineHashes;
    if (url === null && request.body) {
      const reportOnlyAlgorithms = inlineHashAlgorithms(ctx.reportOnlyPolicies);
      const algorithmsToCompute =
        inlineHashes.length > 0
          ? arrayFilter(
              reportOnlyAlgorithms,
              (algorithm) => !arrayIncludes(enforcedHashAlgorithms, algorithm),
            )
          : reportOnlyAlgorithms;
      const additionalHashes = await awaitable(inlineBodyHashes(hashSource, algorithmsToCompute));
      if (additionalHashes.length > 0) {
        reportOnlyHashes = arrayConcat(inlineHashes, additionalHashes);
      }
    }
    const reportOnlyVerdict = cspAllowsScript(
      ctx.reportOnlyPolicies,
      {
        url,
        documentUrl: ctx.documentUrl,
        nonce: request.nonce ?? null,
        nonceAssumed: ctx.aheadOfInsertion === true,
        runtimeInserted: request.runtimeInserted === true || ctx.aheadOfInsertion === true,
        ...inlineKind,
      },
      reportOnlyHashes,
    );
    if (!reportOnlyVerdict.allowed) {
      return nullPrototype({
        allowed: true,
        reportOnly:
          `[Report Only] Refused to execute ${scriptDescription} because it violates ` +
          `the following Content Security Policy directive: ` +
          `"${reportOnlyVerdict.directive}".`,
        ...(upgradedTo === null ? {} : { upgradeTo: upgradedTo }),
      });
    }
  }

  return upgradedTo === null ? ALLOWED : nullPrototype({ allowed: true, upgradeTo: upgradedTo });
}

/** Rechecks an external script's source list for a redirect target before it is fetched.
 *  Enforced policies only; report-only policies were already reported for the request. */
export function checkScriptRedirect(
  ctx: ScriptGateContext,
  request: ScriptGateRequest,
  redirectUrl: string,
): ScriptGateDecision {
  let url = redirectUrl;
  let upgradedTo: string | null = null;
  const documentUrl = parseOrNull(ctx.documentUrl);
  const target = parseOrNull(redirectUrl);
  if (
    documentUrl &&
    urlProtocol(documentUrl) === "https:" &&
    target &&
    !isPotentiallyTrustworthy(target)
  ) {
    if (ctx.upgradeInsecureRequests && urlProtocol(target) === "http:") {
      urlProtocolSet(target, "https:");
      url = urlToString(target);
      upgradedTo = url;
    } else {
      return nullPrototype({
        allowed: false,
        reason: "mixed-content",
        message:
          `Mixed Content: the page at ${ctx.documentUrl} was loaded over HTTPS, but a ` +
          `script redirected to the insecure ${redirectUrl}. This request has been blocked.`,
      });
    }
  }
  const verdict = cspAllowsScript(ctx.policies, {
    url,
    documentUrl: ctx.documentUrl,
    nonce: request.nonce ?? null,
    nonceAssumed: ctx.aheadOfInsertion === true,
    runtimeInserted: request.runtimeInserted === true || ctx.aheadOfInsertion === true,
    redirected: true,
  });
  if (verdict.allowed)
    return upgradedTo === null ? ALLOWED : nullPrototype({ allowed: true, upgradeTo: upgradedTo });
  return nullPrototype({
    allowed: false,
    reason: "csp",
    message:
      `Refused to load the script '${url}' (a redirect of '${request.url ?? ""}') ` +
      `because it violates the following Content Security Policy directive: ` +
      `"${verdict.directive}".`,
  });
}

/** Rechecks a worker script's redirect target against worker-src and mixed content. */
export function checkWorkerRedirect(
  ctx: ScriptGateContext,
  requestUrl: string,
  redirectUrl: string,
): ScriptGateDecision {
  let url = redirectUrl;
  let upgradedTo: string | null = null;
  const documentUrl = parseOrNull(ctx.documentUrl);
  const target = parseOrNull(redirectUrl);
  if (
    documentUrl &&
    urlProtocol(documentUrl) === "https:" &&
    target &&
    !isPotentiallyTrustworthy(target)
  ) {
    if (ctx.upgradeInsecureRequests && urlProtocol(target) === "http:") {
      urlProtocolSet(target, "https:");
      url = urlToString(target);
      upgradedTo = url;
    } else {
      return nullPrototype({
        allowed: false,
        reason: "mixed-content",
        message:
          `Mixed Content: the page at ${ctx.documentUrl} was loaded over HTTPS, but a ` +
          `worker script redirected to the insecure ${redirectUrl}. This request has been blocked.`,
      });
    }
  }
  const verdict = cspAllowsWorker(ctx.policies, {
    url,
    documentUrl: ctx.documentUrl,
    redirected: true,
  });
  if (verdict.allowed)
    return upgradedTo === null ? ALLOWED : nullPrototype({ allowed: true, upgradeTo: upgradedTo });
  return nullPrototype({
    allowed: false,
    reason: "csp",
    message:
      `Refused to load the worker '${url}' (a redirect of '${requestUrl}') because it violates ` +
      `the following Content Security Policy directive: "${verdict.directive}".`,
  });
}

export async function inlineBodyHashes(
  body: string,
  algorithms: readonly SriAlgorithm[],
): Promise<string[]> {
  if (algorithms.length === 0) return [];
  const bytes = textEncoderEncode(new NativeTextEncoder(), body);
  const digests: string[] = [];
  for (let index = 0; index < algorithms.length; index++) {
    const digest = await awaitable(digestBase64(bytes, algorithms[index]!));
    if (digest !== null) arrayPush(digests, digest);
  }
  return digests;
}

export interface ScriptResponseFacts {
  contentType?: string | null;
  contentTypeOptions?: string | null;
  bytes?: Uint8Array | null;
  opaque?: boolean;
}

function moduleTypeLabel(type: ModuleType): string {
  if (type === "json") return "JSON";
  if (type === "text") return "text";
  return "JavaScript";
}

/** Checks response MIME, nosniff, and SRI after fetch.
 * Opaque or unavailable bytes block execution when integrity metadata is present.
 * Successful module checks include the selected `moduleType`.
 */
export async function checkScriptResponse(
  request: ScriptGateRequest,
  response: ScriptResponseFacts,
): Promise<ScriptGateDecision> {
  const url = request.url ?? "";
  const moduleType: ModuleType =
    request.expectedModuleType === "text"
      ? "text"
      : request.module === true && isModuleMime("json", response.contentType)
        ? "json"
        : "javascript";

  // A dynamic import's requested type must match the response, before any body is used: a JSON
  // request must never receive a JavaScript module. A text request accepts any Content-Type.
  if (request.expectedModuleType !== undefined && request.expectedModuleType !== moduleType) {
    return nullPrototype({
      allowed: false,
      reason: "mime",
      message:
        `Failed to load module script: expected a ` +
        `${moduleTypeLabel(request.expectedModuleType)} module script but the ` +
        `server responded with a MIME type of "${mimeEssence(response.contentType)}" for '${url}'.`,
    });
  }

  // A script destination never executes image, audio, video or CSV data, nosniff or not. A text
  // module ignores its Content-Type, so this refusal does not apply to it.
  if (moduleType !== "text" && blockedScriptMime(response.contentType)) {
    return nullPrototype({
      allowed: false,
      reason: "mime",
      message:
        `Refused to execute script from '${url}' because its MIME type ` +
        `('${mimeEssence(response.contentType)}') is not executable.`,
    });
  }

  if (
    moduleType === "javascript" &&
    blockedByNosniff(response.contentType, response.contentTypeOptions)
  ) {
    const essence = mimeEssence(response.contentType);
    return nullPrototype({
      allowed: false,
      reason: "nosniff",
      message:
        `Refused to execute script from '${url}' because its MIME type ` +
        `('${essence}') is not executable, and strict MIME type checking ` +
        `is enabled.`,
    });
  }

  if (request.module === true && !isModuleMime(moduleType, response.contentType)) {
    return nullPrototype({
      allowed: false,
      reason: "mime",
      message:
        `Failed to load module script: expected a JavaScript-or-wasm ` +
        `module script but the server responded with a MIME type of ` +
        `"${mimeEssence(response.contentType)}" for '${url}'.`,
    });
  }

  const allowed: ScriptGateDecision =
    request.module === true ? nullPrototype({ allowed: true, moduleType }) : ALLOWED;

  const metadata = parseIntegrity(request.integrity);
  const strongest = metadata[0];
  if (!strongest) return allowed;

  if (response.opaque === true) {
    return nullPrototype({
      allowed: false,
      reason: "sri-opaque",
      message:
        `Failed to find a valid digest in the 'integrity' attribute for ` +
        `resource '${url}' with computed SHA-256 integrity '<opaque>'. ` +
        `The resource has been blocked: an integrity check requires a ` +
        `CORS-enabled fetch, so the element needs a 'crossorigin' attribute.`,
    });
  }

  const bytes = response.bytes;
  if (!bytes) {
    return nullPrototype({
      allowed: false,
      reason: "sri-no-bytes",
      message:
        `Refused to execute script from '${url}': its 'integrity' ` +
        `attribute could not be checked because the response body was ` +
        `not available for hashing.`,
    });
  }

  if (await awaitable(integrityMatches(bytes, metadata))) return allowed;

  const actual = await awaitable(digestBase64(bytes, strongest.algorithm));
  return nullPrototype({
    allowed: false,
    reason: "sri-mismatch",
    message:
      `Failed to find a valid digest in the 'integrity' attribute for ` +
      `resource '${url}' with computed integrity '${actual ?? "<unavailable>"}'. ` +
      `The resource has been blocked.`,
  });
}
