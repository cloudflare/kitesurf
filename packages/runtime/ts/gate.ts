// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Sends one document gate request; every missing, failed or malformed reply is a refusal.
import type { GateReply, GateRequest } from "@kitesurf/jsrpc-types/page-script";
import type { SessionHost } from "./types.ts";

export async function gateRequest(session: SessionHost, request: GateRequest): Promise<GateReply> {
  const refused = (message: string): GateReply => ({
    requestId: request.requestId,
    allowed: false,
    reason: "gate",
    message,
  });
  if (!session.gate) return refused("No document gate is available.");
  try {
    const reply = await session.gate.request(request);
    if (!reply || reply.requestId !== request.requestId) {
      return refused("The document gate returned a malformed reply.");
    }
    if (reply.allowed === true) return reply;
    if (
      reply.allowed === false &&
      typeof reply.reason === "string" &&
      typeof reply.message === "string"
    ) {
      return reply;
    }
    return refused("The document gate returned a malformed reply.");
  } catch {
    return refused("The document gate request failed.");
  }
}
