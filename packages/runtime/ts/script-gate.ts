// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Synchronous document-policy gate for page code without a URL.

import type { DocumentGate } from "@kitesurf/jsrpc-types/page-script";
import { textEncoder } from "./constants.ts";
import { arrayPush, stringTrim } from "../../script-gate/src/intrinsics.ts";
import { sha2Base64 } from "../../script-gate/src/sha2.ts";
import {
  cspAllowsEval,
  cspAllowsInlineHandler,
  cspAllowsScript,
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
  "documentUrl" | "policies" | "sandboxScripts" | "scriptExecutionDisabled" | "hideNonceAttribute"
>;

function refusal(message: string): GateReply {
  return { allowed: false, message };
}

function inlineHashes(body: string, algorithms: readonly SriAlgorithm[]): string[] | null {
  try {
    const bytes = textEncoder.encode(body);
    const out: string[] = [];
    for (const algorithm of algorithms) {
      arrayPush(out, `${algorithm}-${sha2Base64(algorithm, bytes)}`);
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

export function appendPolicy(gate: DocumentGatePolicy | null, content: string): boolean {
  if (gate === null) return false;
  const text = stringTrim(content);
  if (text.length === 0) return false;
  arrayPush(gate.policies.enforced, text);
  return true;
}

export function decideDocumentGate(
  gate: DocumentGatePolicy | null,
  kind: string,
  body: string,
  nonce: string | null,
): GateReply {
  if (gate === null) return refusal("Refused to execute script: the document gate is unavailable.");
  if (gate.scriptExecutionDisabled || !gate.sandboxScripts) {
    return refusal("Refused to execute script: disabled or sandboxed without allow-scripts.");
  }
  const policies = parseCspPolicies(gate.policies.enforced, false);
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
