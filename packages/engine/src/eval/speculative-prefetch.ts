// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Runs speculative prefetches with a short deadline and fixed concurrency.

import { anyInterceptionMatches } from "../cdp/fetch-interception.ts";
import { getOutboundFilters, shouldBlock } from "../cdp/outbound-filter-registry.ts";

export const SPECULATIVE_DEADLINE_MS = 1_000;
export const SPECULATIVE_CONCURRENCY = 2;

export function maySpeculate(connectionId: string, url: string): boolean {
  if (anyInterceptionMatches(connectionId, url, "Script")) return false;
  const filters = getOutboundFilters(connectionId);
  return !filters || !shouldBlock(filters, url, "Script").blocked;
}

/** Fetches `items` until all have settled, `deadlineMs` has passed or `until` settles. The rest
 *  is aborted and left out. */
export async function prefetchBestEffort<T, R>(
  items: readonly T[],
  fetchOne: (item: T, signal: AbortSignal) => Promise<R>,
  deadlineMs = SPECULATIVE_DEADLINE_MS,
  concurrency = SPECULATIVE_CONCURRENCY,
  until?: Promise<unknown>,
): Promise<R[]> {
  const ctrl = new AbortController();
  const settled: R[] = [];
  let next = 0;
  const lane = async (): Promise<void> => {
    while (!ctrl.signal.aborted && next < items.length) {
      const item = items[next++];
      if (item === undefined) continue;
      try {
        const out = await fetchOne(item, ctrl.signal);
        if (!ctrl.signal.aborted) settled.push(out);
      } catch {}
    }
  };
  let timer: ReturnType<typeof setTimeout> | undefined;
  const deadline = new Promise<void>((resolve) => {
    timer = setTimeout(resolve, deadlineMs);
  });
  const lanes = Array.from({ length: Math.min(concurrency, items.length) }, lane);
  await Promise.race([Promise.all(lanes), deadline, ...(until ? [until] : [])]);
  clearTimeout(timer);
  ctrl.abort();
  return settled;
}
