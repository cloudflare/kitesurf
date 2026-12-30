// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// WebMCP queryDom methods backed by the page ModelContext script.

import type { QueryDomResult } from "@kitesurf/jsrpc-types/query-dom";
import type { JsonRecord } from "./types.ts";

export type EvaluateExpression = (expression: string, opts?: JsonRecord) => Promise<JsonRecord>;

function asRecord(value: unknown): JsonRecord {
  if (value === null || typeof value !== "object") return {};
  return value as JsonRecord;
}

function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

function packedString(packed: JsonRecord): string {
  if (packed.ok === false) {
    const exception = asRecord(packed.exception);
    throw new Error(String(exception.message || "webmcp evaluation failed"));
  }
  if (typeof packed.valueJson !== "string") {
    throw new Error("webmcp evaluation returned no value");
  }
  const value: unknown = JSON.parse(packed.valueJson);
  return typeof value === "string" ? value : "{}";
}

function parseReply<T>(raw: string): T {
  const parsed: unknown = JSON.parse(raw);
  if (parsed === null || typeof parsed !== "object") {
    throw new Error("webmcp reply is not an object");
  }
  return parsed as T;
}

export async function queryDomWebMcp(
  method: string,
  a: JsonRecord,
  evaluateExpression: EvaluateExpression,
): Promise<unknown> {
  switch (method) {
    case "webmcpGetTools": {
      try {
        const revision = typeof a.watchRevision === "number" ? a.watchRevision : 0;
        const packed = await evaluateExpression(`globalThis.__ks_webmcpGetTools(${revision})`, {
          returnByValue: true,
          awaitPromise: false,
        });
        return parseReply<QueryDomResult<"webmcpGetTools">>(packedString(packed));
      } catch (err) {
        return { tools: [], error: errorMessage(err) } satisfies QueryDomResult<"webmcpGetTools">;
      }
    }
    case "webmcpStopWatchingTools": {
      const revision = typeof a.watchRevision === "number" ? a.watchRevision : 0;
      const packed = await evaluateExpression(
        `globalThis.__ks_webmcpStopWatchingTools(${revision})`,
        { returnByValue: true, awaitPromise: false },
      );
      packedString(packed);
      return {} satisfies QueryDomResult<"webmcpStopWatchingTools">;
    }
    case "webmcpCancelTool": {
      const invocationId = typeof a.invocationId === "string" ? a.invocationId : "";
      const packed = await evaluateExpression(
        `globalThis.__ks_webmcpCancelTool(${JSON.stringify(invocationId)})`,
        { returnByValue: true, awaitPromise: false },
      );
      return parseReply<QueryDomResult<"webmcpCancelTool">>(packedString(packed));
    }
    case "webmcpCallTool": {
      const name = String(a.name ?? "");
      const argsJson = JSON.stringify(a.args === undefined ? null : a.args) ?? "null";
      const invocationId = typeof a.invocationId === "string" ? a.invocationId : "";
      const started = await evaluateExpression(
        `globalThis.__ks_webmcpCallTool(${JSON.stringify(name)}, ${JSON.stringify(argsJson)}, ${JSON.stringify(invocationId)})`,
        { returnByValue: true, awaitPromise: true },
      );
      const deferred = started && typeof started === "object" ? started.__ksDeferred : null;
      if (typeof deferred !== "function") {
        packedString(started);
        throw new Error("webmcp call did not return a promise");
      }
      return {
        __ksDeferred: async () => {
          const settled = await (deferred as () => Promise<JsonRecord>)();
          return parseReply<QueryDomResult<"webmcpCallTool">>(packedString(settled));
        },
      };
    }
    default:
      return undefined;
  }
}
