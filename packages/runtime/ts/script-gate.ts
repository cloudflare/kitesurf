// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Synchronous document-policy gate for page code without a URL.

// `createHash` needs nodejs_compat: the engine does not load this runtime yet, so the
// worker that loads it must be created with nodejs_compat.
import { createHash } from "node:crypto";
import type { DocumentGate } from "@kitesurf/jsrpc-types/page-script";
import { textEncoder } from "./constants.ts";
import {
  cspAllowsEval,
  cspAllowsInlineHandler,
  cspAllowsScript,
  cspAllowsStyleAttribute,
  cspAllowsStyleElement,
  inlineHashAlgorithms,
  parseCspPolicies,
  type CspPolicy,
} from "../../script-gate/src/csp.ts";
import type { SriAlgorithm } from "../../script-gate/src/sri.ts";

export interface GateReply {
  allowed: boolean;
  message?: string;
}

export type DocumentGatePolicy = Pick<
  DocumentGate,
  "documentUrl" | "policies" | "sandboxScripts" | "scriptExecutionDisabled"
>;

function refusal(message: string): GateReply {
  return { allowed: false, message };
}

function inlineHashes(body: string, algorithms: readonly SriAlgorithm[]): string[] | null {
  try {
    const bytes = textEncoder.encode(body);
    const out: string[] = [];
    for (const algorithm of algorithms) {
      out.push(`${algorithm}-${createHash(algorithm).update(bytes).digest("base64")}`);
    }
    return out;
  } catch {
    return null;
  }
}

function evalReply(policies: readonly CspPolicy[]): GateReply {
  const verdict = cspAllowsEval(policies);
  if (verdict.allowed) return { allowed: true };
  return refusal(
    `Evaluating a string as JavaScript violates the following Content Security Policy ` +
      `directive because 'unsafe-eval' is not an allowed source of script: ` +
      `${verdict.directive ?? ""}.`,
  );
}

export function decideDocumentGate(
  gate: DocumentGatePolicy | null,
  kind: string,
  body: string,
  nonce: string | null,
): GateReply {
  if (gate === null) return refusal("Refused to execute script: the document gate is unavailable.");
  const policies = parseCspPolicies(gate.policies.enforced, false);
  if (kind === "style-element" || kind === "style-attribute") {
    const directive = kind === "style-element" ? "style" : "style-attribute";
    const hashes = inlineHashes(body, inlineHashAlgorithms(policies, directive));
    if (hashes === null) return refusal("Refused to apply style: digest failed.");
    const verdict =
      kind === "style-attribute"
        ? cspAllowsStyleAttribute(policies, hashes)
        : cspAllowsStyleElement(
            policies,
            { url: null, documentUrl: gate.documentUrl, nonce },
            hashes,
          );
    if (verdict.allowed) return { allowed: true };
    const subject = kind === "style-element" ? "inline style" : "style attribute";
    return refusal(`Refused to apply ${subject}: "${verdict.directive ?? ""}".`);
  }
  if (gate.scriptExecutionDisabled || !gate.sandboxScripts) {
    return refusal("Refused to execute script: disabled or sandboxed without allow-scripts.");
  }
  if (kind === "eval" || kind === "function" || kind === "timer") return evalReply(policies);
  if (kind === "handler") {
    const hashes = inlineHashes(body, inlineHashAlgorithms(policies, "handler"));
    if (hashes === null) return refusal("Refused to execute inline event handler: digest failed.");
    const verdict = cspAllowsInlineHandler(policies, hashes);
    if (verdict.allowed) return { allowed: true };
    return refusal(`Refused to execute inline event handler: "${verdict.directive ?? ""}".`);
  }
  if (kind === "javascript-url" || kind === "inline-script") {
    const javascriptUrl = kind === "javascript-url";
    const source = javascriptUrl ? `javascript:${body}` : body;
    const hashes = inlineHashes(source, inlineHashAlgorithms(policies, "script"));
    if (hashes === null) return refusal("Refused to execute script: inline script digest failed.");
    const verdict = cspAllowsScript(
      policies,
      {
        url: null,
        documentUrl: gate.documentUrl,
        nonce: javascriptUrl ? null : nonce,
        runtimeInserted: !javascriptUrl,
        ...(javascriptUrl ? { inlineKind: "javascript-url" as const } : {}),
      },
      hashes,
    );
    if (verdict.allowed) return { allowed: true };
    const label = javascriptUrl ? "JavaScript URL" : "inline script";
    return refusal(`Refused to execute ${label}: "${verdict.directive ?? ""}".`);
  }
  return refusal("Refused to execute script: unknown gate kind.");
}
