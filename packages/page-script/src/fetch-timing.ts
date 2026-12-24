// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Reports completed page fetches to the performance timeline. The timeline owns the receiver;
// this module only shapes and delivers the sample.

import { hdrGet, responseHeaders, responseStatus } from "./native-http.ts";
import { ksGlobal } from "./state.ts";
import type { TrustedRequestMeta } from "./trusted-fetch.ts";

/** A completed fetch, shaped for PerformanceResourceTiming's fetch entry. */
export interface FetchTimingSample {
  name: string;
  startTime: number;
  duration: number;
  initiatorType: string;
  responseStatus: number;
  contentType: string;
  encodedBodySize: number;
  decodedBodySize: number;
  transferSize: number;
}

let fetchTimingHook: ((sample: FetchTimingSample) => void) | null = null;

export function setFetchTimingHook(hook: ((sample: FetchTimingSample) => void) | null): void {
  fetchTimingHook = hook;
}

export function fetchNowMs(): number {
  const performance = ksGlobal.performance;
  if (performance && typeof performance.now === "function") return performance.now();
  return Date.now();
}

export function fetchInitiatorType(meta: TrustedRequestMeta | undefined): string {
  if (!meta) return "fetch";
  if (meta.resourceType === "XHR") return "xmlhttprequest";
  return "fetch";
}

export function emitFetchTiming(
  response: Response,
  url: string,
  startTime: number,
  initiatorType: string,
  opaque: boolean,
): void {
  const hook = fetchTimingHook;
  if (!hook) return;
  const headers = responseHeaders(response);
  const contentType = opaque ? "" : (hdrGet(headers, "content-type") ?? "");
  const declaredLength = opaque ? 0 : Number(hdrGet(headers, "content-length") ?? "0");
  const bodySize = Number.isFinite(declaredLength) && declaredLength > 0 ? declaredLength : 0;
  const visibleStatus: unknown = Reflect.get(response, "status");
  const sample: FetchTimingSample = {
    name: url,
    startTime,
    duration: Math.max(0, fetchNowMs() - startTime),
    initiatorType,
    responseStatus: opaque
      ? 0
      : typeof visibleStatus === "number"
        ? visibleStatus
        : responseStatus(response),
    contentType,
    encodedBodySize: bodySize,
    decodedBodySize: bodySize,
    transferSize: bodySize,
  };
  try {
    hook(sample);
  } catch {}
}
