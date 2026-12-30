// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The runtime's one way to ask the document gate for an external resource.
import type { GateReply, GateRequest } from "@kitesurf/jsrpc-types/page-script";
import type { GateSession, SessionHost } from "./types.ts";

function refusal(request: GateRequest, reason: string, message: string): GateReply {
  return { requestId: request.requestId, allowed: false, reason, message };
}

function validReply(value: unknown, requestId: string): value is GateReply {
  if (!value || typeof value !== "object") return false;
  const reply = value as Record<string, unknown>;
  if (reply.requestId !== requestId || typeof reply.allowed !== "boolean") return false;
  if (reply.allowed && reply.body !== undefined && typeof reply.body !== "string") return false;
  if (!reply.allowed && (typeof reply.reason !== "string" || typeof reply.message !== "string")) {
    return false;
  }
  return true;
}

export function nextGateRequestId(session: GateSession): string {
  const next = (Number(session.gateSeq) || 0) + 1;
  session.gateSeq = next;
  return `g${next}`;
}

export async function gateRequest(session: GateSession, request: GateRequest): Promise<GateReply> {
  const stub = session.gate;
  if (!stub || typeof stub.request !== "function") {
    return refusal(request, "unavailable", "The document gate is not available.");
  }
  let reply: unknown;
  try {
    reply = await stub.request(request);
  } catch (err) {
    const reason = err instanceof Error && err.message ? err.message : "gate call failed";
    return refusal(request, "failed", `The document gate failed: ${reason}`);
  }
  if (!validReply(reply, request.requestId)) {
    return refusal(request, "malformed", "The document gate returned a malformed reply.");
  }
  return reply;
}

export function liveBaseUrl(session: SessionHost): string {
  try {
    const reply = session.ksCall("__ks.documentBaseUrl", {});
    if (typeof reply?.url === "string" && reply.url) return reply.url;
  } catch {}
  return session.url || "about:blank";
}

export function gateUrl(session: SessionHost, raw: string): string | null {
  const value = raw.trim();
  if (!value) return null;
  try {
    return new URL(value, liveBaseUrl(session)).href;
  } catch {
    return null;
  }
}
