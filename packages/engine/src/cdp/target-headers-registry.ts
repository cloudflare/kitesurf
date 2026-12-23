// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Maps each live page target to the headers its egress carries, so an extra-header or
// User-Agent override set after a document loaded still reaches that document's requests.

export type EgressHeaders = Record<string, string>;

/** The target fields the registry reads; a TargetState satisfies this structurally. */
export interface TargetEgressState {
  targetId: string;
  extraHttpHeaders: EgressHeaders;
  userAgentOverride: string;
}

const registry = new Map<string, Map<string, EgressHeaders>>();

/** Folds a User-Agent override into a target's extra headers, leaving both inputs alone. */
export function mergeEgressHeaders(
  extraHttpHeaders: EgressHeaders,
  userAgentOverride: string,
): EgressHeaders {
  if (!userAgentOverride) return extraHttpHeaders;
  const merged: EgressHeaders = {};
  for (const [name, value] of Object.entries(extraHttpHeaders)) {
    if (name.toLowerCase() === "user-agent") continue;
    merged[name] = value;
  }
  merged["user-agent"] = userAgentOverride;
  return merged;
}

/** Publishes the headers a target's egress carries from now on, replacing any earlier entry. */
export function registerTargetHeaders(connectionId: string, target: TargetEgressState): void {
  if (!connectionId || !target.targetId) return;
  let byTarget = registry.get(connectionId);
  if (!byTarget) {
    byTarget = new Map();
    registry.set(connectionId, byTarget);
  }
  byTarget.set(
    target.targetId,
    mergeEgressHeaders(target.extraHttpHeaders, target.userAgentOverride),
  );
}

export function unregisterTargetHeaders(connectionId: string, targetId: string): void {
  const byTarget = registry.get(connectionId);
  if (!byTarget) return;
  byTarget.delete(targetId);
  if (byTarget.size === 0) registry.delete(connectionId);
}

export function unregisterConnectionTargetHeaders(connectionId: string): void {
  registry.delete(connectionId);
}

export function getTargetHeaders(
  connectionId: string,
  targetId: string,
): EgressHeaders | undefined {
  return registry.get(connectionId)?.get(targetId);
}

export function __targetHeadersRegistrySize(): number {
  return registry.size;
}
