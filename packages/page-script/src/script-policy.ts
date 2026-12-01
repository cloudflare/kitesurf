// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runtime inserts use the shared gate before fetch and after response metadata arrives.

import {
  buildScriptGateContext,
  checkScriptBeforeFetch,
  checkScriptRedirect,
  checkScriptResponse,
  cspAllowsInlineHandler,
  cspAllowsScript,
  scriptGateIsNoop,
  inlineHashAlgorithms,
  type ScriptGateContext,
  type ScriptGateDecision,
  type ModuleType,
} from "@kitesurf/script-gate";
import type { NavigateOptions } from "@kitesurf/jsrpc-types/page-script";
import { startupCsp, startupMetaCsp } from "./startup-probe.ts";
import { reportCspViolation } from "./reporting.ts";
import { state } from "./state.ts";

let cached: ScriptGateContext | null = null;
let cachedUrl = "";
// The navigating document's terminal policy, when the engine supplies one. Frame isolates and
// failed bakes have no startup policy, so the legacy plan would otherwise gate on nothing.
let navigationPolicy: NavigateOptions["scriptPolicy"] | undefined;

export function setNavigationScriptPolicy(policy: NavigateOptions["scriptPolicy"]): void {
  navigationPolicy = policy;
  cached = null;
  cachedUrl = "";
}

function gateContext(): ScriptGateContext {
  const documentUrl = state.documentUrl || state.pageUrl || "";
  if (cached && cachedUrl === documentUrl) return cached;
  cachedUrl = documentUrl;
  cached = buildScriptGateContext(
    documentUrl,
    navigationPolicy ?? {
      cspHeaders: Array.isArray(startupCsp) ? startupCsp : [],
      metaCsp: Array.isArray(startupMetaCsp) ? startupMetaCsp : [],
    },
  );
  return cached;
}

export interface InsertedScriptMetadata {
  url: string | null;
  integrity?: string | null;
  nonce?: string | null;
  body?: string;
  module?: boolean;
  expectedModuleType?: ModuleType;
}

async function scriptAllowed(
  meta: InsertedScriptMetadata,
  runtimeInserted: boolean,
): Promise<ScriptGateDecision> {
  if (state.scriptExecutionDisabled) {
    return { allowed: false, reason: "disabled" };
  }
  if (!state.sandbox.scripts) {
    return {
      allowed: false,
      reason: "sandbox",
      message: "Refused to execute script because the iframe sandbox omits allow-scripts.",
    };
  }
  const ctx = gateContext();
  if (scriptGateIsNoop(ctx)) return { allowed: true };
  return checkScriptBeforeFetch(ctx, {
    url: meta.url,
    integrity: meta.integrity ?? null,
    nonce: meta.nonce ?? null,
    runtimeInserted,
    ...(meta.body === undefined ? {} : { body: meta.body }),
  });
}

export function insertedScriptAllowed(meta: InsertedScriptMetadata): Promise<ScriptGateDecision> {
  return scriptAllowed(meta, true);
}

/** A parser-inserted script: 'strict-dynamic' does not admit it the way an insert does. */
export function parserScriptAllowed(meta: InsertedScriptMetadata): Promise<ScriptGateDecision> {
  return scriptAllowed(meta, false);
}

export function inlineInsertDecisionSync(meta: InsertedScriptMetadata): ScriptGateDecision | null {
  if (state.scriptExecutionDisabled) {
    return { allowed: false, reason: "disabled" };
  }
  if (!state.sandbox.scripts) {
    return {
      allowed: false,
      reason: "sandbox",
      message: "Refused to execute inline script because the iframe sandbox omits allow-scripts.",
    };
  }
  const ctx = gateContext();
  if (scriptGateIsNoop(ctx)) return { allowed: true };
  // Hash policies need async WebCrypto; null sends the caller to the deferred gate.
  if (inlineHashAlgorithms(ctx.policies).length > 0) return null;
  if (inlineHashAlgorithms(ctx.reportOnlyPolicies).length > 0) return null;
  const verdict = cspAllowsScript(ctx.policies, {
    url: null,
    documentUrl: ctx.documentUrl,
    nonce: meta.nonce ?? null,
    runtimeInserted: true,
  });
  if (verdict.allowed) {
    const ro = cspAllowsScript(ctx.reportOnlyPolicies, {
      url: null,
      documentUrl: ctx.documentUrl,
      nonce: meta.nonce ?? null,
      runtimeInserted: true,
    });
    return ro.allowed
      ? { allowed: true }
      : {
          allowed: true,
          reportOnly:
            `[Report Only] Refused to execute inline script because it ` +
            `violates the following Content Security Policy directive: ` +
            `"${ro.directive}".`,
        };
  }
  return {
    allowed: false,
    reason: "csp",
    message:
      `Refused to execute inline script because it violates the ` +
      `following Content Security Policy directive: ` +
      `"${verdict.directive}". Either the 'unsafe-inline' keyword, a ` +
      `hash, or a nonce is required to enable inline execution.`,
  };
}

/** workerd reports a response URL without its fragment, and an upgrade-insecure-requests
 *  fetch goes to the upgraded URL, so a redirect is only one when the targets differ. */
export interface InsertedRedirectGate {
  /** Passed to the fetch; undefined when no policy applies. */
  check: ((hopUrl: string) => string | null) | undefined;
  /** The refusal of the hop that `check` stopped, if any. */
  refusal: ScriptGateDecision | null;
}

/** Rechecks each redirect hop of an inserted script before it is requested, as the parser
 *  path does. HTTP-redirect fetch reruns main fetch for the new URL, and main fetch asks CSP
 *  whether the request should be blocked: https://fetch.spec.whatwg.org/#http-redirect-fetch
 *  and https://w3c.github.io/webappsec-csp/#should-block-request */
function redirectGate(
  meta: InsertedScriptMetadata,
  runtimeInserted: boolean,
): InsertedRedirectGate {
  const ctx = gateContext();
  const gate: InsertedRedirectGate = { check: undefined, refusal: null };
  if (!meta.url || scriptGateIsNoop(ctx)) return gate;
  // The insert was allowed before the fetch, so the redirect check must see it as
  // runtime-inserted: under 'strict-dynamic' that is the only thing that admits it.
  const request = {
    url: meta.url,
    integrity: meta.integrity ?? null,
    nonce: meta.nonce ?? null,
    runtimeInserted,
    module: meta.module === true,
  };
  gate.check = (hopUrl) => {
    const hop = checkScriptRedirect(ctx, request, hopUrl);
    if (hop.allowed) return hop.upgradeTo ?? hopUrl;
    gate.refusal = hop;
    return null;
  };
  return gate;
}

export function insertedRedirectGate(meta: InsertedScriptMetadata): InsertedRedirectGate {
  return redirectGate(meta, true);
}

export function parserRedirectGate(meta: InsertedScriptMetadata): InsertedRedirectGate {
  return redirectGate(meta, false);
}

function stripFragment(url: string): string {
  const hash = url.indexOf("#");
  return hash === -1 ? url : url.slice(0, hash);
}

async function responseAllowed(
  meta: InsertedScriptMetadata,
  response: {
    contentType: string | null;
    contentTypeOptions: string | null;
    bytes: Uint8Array | null;
    opaque: boolean;
    finalUrl?: string;
  },
  fetchedUrl: string | undefined,
  runtimeInserted: boolean,
): Promise<ScriptGateDecision> {
  if (state.scriptExecutionDisabled) {
    return { allowed: false, reason: "disabled" };
  }
  const ctx = gateContext();
  // The redirect gate checked each hop; this covers a redirect the fetch shim hands to
  // the native fetch (a Location it cannot parse), where only the final URL is known.
  const fetched = fetchedUrl ?? meta.url;
  if (
    fetched &&
    response.finalUrl &&
    !scriptGateIsNoop(ctx) &&
    stripFragment(response.finalUrl) !== stripFragment(fetched)
  ) {
    const redirect = checkScriptRedirect(
      ctx,
      {
        url: meta.url,
        integrity: meta.integrity ?? null,
        nonce: meta.nonce ?? null,
        runtimeInserted,
        module: meta.module === true,
      },
      response.finalUrl,
    );
    if (!redirect.allowed) return redirect;
  }
  return checkScriptResponse(
    {
      url: meta.url,
      integrity: meta.integrity ?? null,
      nonce: meta.nonce ?? null,
      module: meta.module === true,
      ...(meta.expectedModuleType === undefined
        ? {}
        : { expectedModuleType: meta.expectedModuleType }),
    },
    response,
  );
}

export function insertedResponseAllowed(
  meta: InsertedScriptMetadata,
  response: {
    contentType: string | null;
    contentTypeOptions: string | null;
    bytes: Uint8Array | null;
    opaque: boolean;
    finalUrl?: string;
  },
  fetchedUrl?: string,
): Promise<ScriptGateDecision> {
  return responseAllowed(meta, response, fetchedUrl, true);
}

export function parserResponseAllowed(
  meta: InsertedScriptMetadata,
  response: {
    contentType: string | null;
    contentTypeOptions: string | null;
    bytes: Uint8Array | null;
    opaque: boolean;
    finalUrl?: string;
  },
  fetchedUrl?: string,
): Promise<ScriptGateDecision> {
  return responseAllowed(meta, response, fetchedUrl, false);
}

/** Whether the document's CSP and sandbox let inline on* attributes compile, without logging. */
export function inlineHandlersRun(): boolean {
  if (state.scriptExecutionDisabled || !state.sandbox.scripts) return false;
  const ctx = gateContext();
  return ctx.policies.length === 0 || cspAllowsInlineHandler(ctx.policies).allowed;
}

/** Whether the document's CSP and sandbox let an inline on* attribute compile; logs a refusal. */
export function inlineHandlerAllowed(attributeName: string): boolean {
  if (state.scriptExecutionDisabled) return false;
  if (!state.sandbox.scripts) {
    try {
      console.error(
        `Refused to execute inline event handler ${attributeName} because the document's ` +
          `sandbox does not allow scripts.`,
      );
    } catch {}
    return false;
  }
  const ctx = gateContext();
  if (ctx.policies.length === 0) return true;
  const verdict = cspAllowsInlineHandler(ctx.policies);
  if (verdict.allowed) return true;
  try {
    console.error(
      `Refused to execute inline event handler ${attributeName} because it violates the ` +
        `following Content Security Policy directive: "${verdict.directive}". Either the ` +
        `'unsafe-inline' keyword, or a hash with 'unsafe-hashes', is required.`,
    );
  } catch {}
  return false;
}

// The gate keeps the violated directive inside its human-readable message, not a typed field.
function directiveFromMessage(message: string | undefined): string {
  const match = message === undefined ? null : /"([a-z][a-z-]*)/i.exec(message);
  return match?.[1] ?? "";
}

export function reportBlocked(decision: ScriptGateDecision): void {
  if (decision.reason === "disabled") return;
  try {
    console.error(decision.message ?? "Script blocked by policy.");
  } catch {}
  if (decision.reason === "csp") {
    reportCspViolation({
      blockedURL: "",
      disposition: "enforce",
      documentURL: state.documentUrl,
      effectiveDirective: directiveFromMessage(decision.message),
      originalPolicy: "",
      sample: decision.message ?? "",
    });
  }
}

export function reportOnly(decision: ScriptGateDecision): void {
  if (!decision.reportOnly) return;
  try {
    console.warn(decision.reportOnly);
  } catch {}
  reportCspViolation({
    blockedURL: "",
    disposition: "report",
    documentURL: state.documentUrl,
    effectiveDirective: directiveFromMessage(decision.reportOnly),
    originalPolicy: "",
    sample: decision.reportOnly,
  });
}

// Module URLs whose gated fetch failed or was blocked, keyed by the requested module type.
// The rejection text names only the URL, so a match ignores the type: a failed typed import and
// a later plain `import(u)` share one URL and both fire error. The lifecycle event follows this
// set, not the rejection text: a module that threw while evaluating names no URL.
const failedModuleUrls = new Set<string>();
const MODULE_REFUSED_PREFIX = "module refused for ";

function moduleFailureKey(moduleType: ModuleType, url: string): string {
  return `${moduleType}\0${url}`;
}

export function markModuleFetchFailed(url: string, moduleType: ModuleType = "javascript"): void {
  failedModuleUrls.add(moduleFailureKey(moduleType, url));
}

export function importHitFailedFetch(reason: string): boolean {
  if (!reason.includes(MODULE_REFUSED_PREFIX)) return false;
  // A failed fetch is recorded under the module type it was requested as. The rejection text
  // carries only the URL, so any recorded type can match it: `import(u)` after a failed
  // `import(u, { with: { type: "json" } })` must still fire error, and the reverse.
  for (const key of failedModuleUrls) {
    const separator = key.indexOf("\0");
    if (separator < 0) continue;
    if (reason.includes(MODULE_REFUSED_PREFIX + key.slice(separator + 1))) return true;
  }
  return false;
}
