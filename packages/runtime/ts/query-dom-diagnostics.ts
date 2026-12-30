// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Extra queryDom methods backed by the runtime engine's diagnostics calls.

import type { QueryDomResult } from "@kitesurf/jsrpc-types/query-dom";
import type { JsonRecord } from "./types.ts";

const MEMPROF_MISSING = "memprof recorder not installed (build with KITESURF_MEMPROF=1)";

export interface DiagnosticSession {
  cdpResult(method: string, params?: JsonRecord): JsonRecord;
}

const frameContexts = new WeakMap<DiagnosticSession, { parentOrigin: string }>();

// A child frame's isolate does not attach cookie writes to its own history events.
export function hasFrameContext(session: DiagnosticSession): boolean {
  return frameContexts.has(session);
}

function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function finiteNumber(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

export function queryDomDiagnostics(
  session: DiagnosticSession,
  method: string,
  a: JsonRecord,
): unknown {
  switch (method) {
    case "setFrameContext": {
      const parentOrigin = String(a.parentOrigin ?? "");
      frameContexts.set(session, { parentOrigin });
      return { ok: true } satisfies QueryDomResult<"setFrameContext">;
    }
    case "boaForceCollect": {
      try {
        const out = session.cdpResult("__ks.boaForceCollect", {});
        return {
          beforeBytes: finiteNumber(out.beforeBytes),
          afterBytes: finiteNumber(out.afterBytes),
          threshold: finiteNumber(out.threshold),
        } satisfies QueryDomResult<"boaForceCollect">;
      } catch (err) {
        return { error: errorMessage(err) } satisfies QueryDomResult<"boaForceCollect">;
      }
    }
    case "getFontFaces": {
      try {
        const out = session.cdpResult("__ks.fontFamilies", {});
        const json = typeof out.json === "string" ? out.json : "[]";
        return { json } satisfies QueryDomResult<"getFontFaces">;
      } catch (err) {
        return { error: errorMessage(err) } satisfies QueryDomResult<"getFontFaces">;
      }
    }
    case "getMemprofDump":
      return { error: MEMPROF_MISSING } satisfies QueryDomResult<"getMemprofDump">;
    case "resetMemprof":
      return { error: MEMPROF_MISSING } satisfies QueryDomResult<"resetMemprof">;
    default:
      return undefined;
  }
}
