// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Synchronous document-policy gate for page code without a URL.

import type { DocumentGate } from "@kitesurf/jsrpc-types/page-script";
import { bytesToBase64 } from "./base64.ts";
import { textEncoder } from "./constants.ts";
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
  "documentUrl" | "policies" | "sandboxScripts" | "scriptExecutionDisabled"
>;

function refusal(message: string): GateReply {
  return { allowed: false, message };
}

const primes: bigint[] = [];
for (let n = 2; primes.length < 80; n++) {
  if (primes.every((p) => p * p > BigInt(n) || n % Number(p) !== 0)) primes.push(BigInt(n));
}

function intRoot(value: bigint, degree: bigint): bigint {
  let x = 1n << BigInt(Math.ceil(value.toString(2).length / Number(degree)));
  for (;;) {
    const next = ((degree - 1n) * x + value / x ** (degree - 1n)) / degree;
    if (next >= x) return x;
    x = next;
  }
}

function fracRoot(p: bigint, cube: boolean, bits: number): bigint {
  const degree = cube ? 3n : 2n;
  return intRoot(p << (BigInt(bits) * degree), degree) & ((1n << BigInt(bits)) - 1n);
}

interface Sha2Params {
  rounds: number;
  s0: readonly number[];
  s1: readonly number[];
  S0: readonly number[];
  S1: readonly number[];
  k: bigint[];
}

const sha2Cache: Record<number, Sha2Params> = {};

function sha2Params(bits: number): Sha2Params {
  const cached = sha2Cache[bits];
  if (cached) return cached;
  const rounds = bits === 32 ? 64 : 80;
  return (sha2Cache[bits] = {
    rounds,
    s0: bits === 32 ? [7, 18, 3] : [1, 8, 7],
    s1: bits === 32 ? [17, 19, 10] : [19, 61, 6],
    S0: bits === 32 ? [2, 13, 22] : [28, 34, 39],
    S1: bits === 32 ? [6, 11, 25] : [14, 18, 41],
    k: primes.slice(0, rounds).map((p) => fracRoot(p, true, bits)),
  });
}

function sha2Base64(message: Uint8Array, bits: number, ivStart: number): string {
  const mask = (1n << BigInt(bits)) - 1n;
  const wordBytes = bits / 8;
  const block = wordBytes * 16;
  const lengthBytes = bits === 32 ? 8 : 16;
  const params = sha2Params(bits);
  const h = primes.slice(ivStart, ivStart + 8).map((p) => fracRoot(p, false, bits));
  const paddedLength = Math.ceil((message.length + 1 + lengthBytes) / block) * block;
  const padded = new Uint8Array(paddedLength);
  padded.set(message);
  padded[message.length] = 0x80;
  let bitLength = BigInt(message.length) * 8n;
  for (let i = 0; i < lengthBytes; i++) {
    padded[paddedLength - 1 - i] = Number(bitLength & 0xffn);
    bitLength >>= 8n;
  }
  const rotr = (x: bigint, n: number): bigint =>
    ((x >> BigInt(n)) | (x << BigInt(bits - n))) & mask;
  const w = new Array<bigint>(params.rounds);
  for (let offset = 0; offset < paddedLength; offset += block) {
    for (let i = 0; i < 16; i++) {
      let word = 0n;
      for (let j = 0; j < wordBytes; j++) {
        word = (word << 8n) | BigInt(padded[offset + i * wordBytes + j]!);
      }
      w[i] = word;
    }
    for (let i = 16; i < params.rounds; i++) {
      const x = w[i - 15]!;
      const y = w[i - 2]!;
      const s0 = rotr(x, params.s0[0]) ^ rotr(x, params.s0[1]) ^ (x >> BigInt(params.s0[2]));
      const s1 = rotr(y, params.s1[0]) ^ rotr(y, params.s1[1]) ^ (y >> BigInt(params.s1[2]));
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) & mask;
    }
    let [a, b, c, d, e, f, g, hh] = h;
    for (let i = 0; i < params.rounds; i++) {
      const S1 = rotr(e, params.S1[0]) ^ rotr(e, params.S1[1]) ^ rotr(e, params.S1[2]);
      const ch = (e & f) ^ (~e & g);
      const t1 = (hh + S1 + ch + params.k[i]! + w[i]!) & mask;
      const S0 = rotr(a, params.S0[0]) ^ rotr(a, params.S0[1]) ^ rotr(a, params.S0[2]);
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const t2 = (S0 + maj) & mask;
      [hh, g, f, e, d, c, b, a] = [g, f, e, (d + t1) & mask, c, b, a, (t1 + t2) & mask];
    }
    const next = [a, b, c, d, e, f, g, hh];
    for (let i = 0; i < 8; i++) h[i] = (h[i]! + next[i]!) & mask;
  }
  const words = ivStart === 8 ? 6 : h.length;
  const out = new Uint8Array(words * wordBytes);
  for (let i = 0; i < words; i++) {
    for (let j = 0; j < wordBytes; j++) {
      out[i * wordBytes + j] = Number((h[i]! >> BigInt(bits - 8 - j * 8)) & 0xffn);
    }
  }
  return bytesToBase64(out);
}

function inlineHashes(body: string, algorithms: readonly SriAlgorithm[]): string[] | null {
  try {
    const bytes = textEncoder.encode(body);
    const out: string[] = [];
    for (const algorithm of algorithms) {
      const bits = algorithm === "sha256" ? 32 : 64;
      const ivStart = algorithm === "sha384" ? 8 : 0;
      out.push(`${algorithm}-${sha2Base64(bytes, bits, ivStart)}`);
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
