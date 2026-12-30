// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { base64ToBytes } from "./base64.ts";
import {
  EVENT_STREAM_PREFIX_BYTES,
  EVENT_STREAM_PREFIX_MS,
  MAX_REDIRECTS,
  REDIRECT_STATUSES,
  textEncoder,
} from "./constants.ts";
import type {
  DataUrlResult,
  DrainFields,
  FollowRedirectsResult,
  HeaderPair,
  JsonRecord,
  KeyReply,
  OutboundSession,
} from "./types.ts";

interface StreamReadStep {
  done?: boolean;
  timedOut?: boolean;
  value?: Uint8Array;
}

interface StreamReader {
  read(): Promise<StreamReadStep>;
  cancel(): Promise<void>;
}

function joinChunks(chunks: Uint8Array[], total: number): Uint8Array {
  const joined = new Uint8Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    joined.set(chunk, offset);
    offset += chunk.byteLength;
  }
  return joined;
}

function raceRead(reader: StreamReader, remainingMs: number): Promise<StreamReadStep> {
  const readPromise: Promise<StreamReadStep> = reader.read();
  const timeout = new Promise<StreamReadStep>((resolve) => {
    setTimeout(() => resolve({ timedOut: true }), remainingMs);
  });
  return Promise.race<StreamReadStep>([readPromise, timeout]);
}

function isDupable<T>(value: unknown): value is { dup: () => T } {
  if (!value || (typeof value !== "object" && typeof value !== "function")) return false;
  if (!("dup" in value)) return false;
  const dup: unknown = value.dup;
  return typeof dup === "function";
}

async function cancelBody(response: Response | null | undefined): Promise<void> {
  try {
    await response?.body?.cancel?.();
  } catch {}
}

function unquoteJsonLiteral(literal: string): string {
  try {
    const parsed: unknown = JSON.parse(literal);
    return typeof parsed === "string" ? parsed : literal.slice(1, -1);
  } catch {
    return literal.slice(1, -1);
  }
}

export function originOfUrl(href: string): string {
  try {
    return new URL(href).origin;
  } catch {
    return "";
  }
}

export function isEventStreamResponse(response: Response | null | undefined): boolean {
  const contentType = response?.headers?.get?.("content-type") || "";
  return /^\s*text\/event-stream/i.test(contentType);
}

export function hasSseBoundary(bytes: Uint8Array): boolean {
  let newlines = 0;
  for (let i = 0; i < bytes.length; i++) {
    const b = bytes[i];
    if (b === 10) {
      newlines += 1;
      if (newlines >= 2) return true;
    } else if (b === 13) {
      if (bytes[i + 1] === 10) i += 1;
      newlines += 1;
      if (newlines >= 2) return true;
    } else {
      newlines = 0;
    }
  }
  return false;
}

export async function readEventStreamPrefix(
  response: Response | null | undefined,
): Promise<Uint8Array> {
  const stream = response?.body;
  if (!stream || typeof stream.getReader !== "function") {
    return new Uint8Array(0);
  }
  let reader: StreamReader;
  try {
    reader = stream.getReader();
  } catch {
    return new Uint8Array(0);
  }
  const chunks: Uint8Array[] = [];
  let total = 0;
  let boundary = false;
  const deadline = Date.now() + EVENT_STREAM_PREFIX_MS;
  try {
    while (total < EVENT_STREAM_PREFIX_BYTES && !boundary) {
      const remaining = deadline - Date.now();
      if (remaining <= 0) break;
      let step: StreamReadStep | null = null;
      try {
        step = await raceRead(reader, remaining);
      } catch {
        break;
      }
      if (!step || step.timedOut || step.done) break;
      const value = step.value;
      if (!value || value.byteLength === 0) continue;
      const bytes = value instanceof Uint8Array ? value : new Uint8Array(value);
      chunks.push(bytes);
      total += bytes.byteLength;
      boundary = hasSseBoundary(joinChunks(chunks, total));
    }
  } finally {
    try {
      await reader.cancel();
    } catch {}
  }
  return joinChunks(chunks, total);
}

export function dupStub<T>(raw: T): T {
  return isDupable<T>(raw) ? raw.dup() : raw;
}

export function emptyDrain(): DrainFields {
  return { console: [], cookieWrites: [], cdpMutations: [] };
}

export function emptyKeyReply(): KeyReply {
  return {
    ...emptyDrain(),
    defaultPrevented: false,
    navigateTo: null,
    navigatePost: null,
  };
}

export function errorMessage(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}

export function getHeader(headers: readonly HeaderPair[], name: string): string | null {
  const lower = String(name).toLowerCase();
  for (const pair of headers) {
    if (String(pair[0]).toLowerCase() === lower) return String(pair[1]);
  }
  return null;
}

export function setHeader(headers: HeaderPair[], name: string, value: string | null): void {
  const lower = String(name).toLowerCase();
  for (let i = 0; i < headers.length; i++) {
    if (String(headers[i][0]).toLowerCase() === lower) {
      if (value === null) {
        headers.splice(i, 1);
        i--;
      } else {
        headers[i] = [headers[i][0], String(value)];
      }
      return;
    }
  }
  if (value !== null) headers.push([name, String(value)]);
}

export function bodyBuffer(bytes: Uint8Array | null | undefined): ArrayBuffer | null {
  if (!bytes || bytes.byteLength === 0) return null;
  return new Uint8Array(bytes).buffer;
}

export function blockedReason(response: Response | null | undefined): string | null {
  if (!response || Number(response.status) !== 403) return null;
  const headers = response.headers;
  if (!headers || typeof headers.get !== "function") return null;
  return headers.get("x-kitesurf-blocked");
}

export async function throwIfBlocked(response: Response | null | undefined): Promise<void> {
  const reason = blockedReason(response);
  if (!reason || !response) return;
  if (reason === "cors") {
    await cancelBody(response);
    throw new TypeError("Failed to fetch");
  }
  let text = "";
  try {
    text = await response.text();
  } catch {}
  throw new TypeError(text || "Failed to fetch");
}

export async function sendOutbound(
  session: OutboundSession,
  url: string,
  method: string,
  headers: HeaderPair[],
  body: ArrayBuffer | null,
): Promise<Response> {
  if (session.outbound) return session.outbound({ url, method, headers, body });
  const init: RequestInit = { method, headers, body, redirect: "manual" };
  return fetch(url, init);
}

export async function followRedirects(
  session: OutboundSession,
  first: Response,
  url: string,
  method: string,
  headers: HeaderPair[],
  bodyBytes: Uint8Array | null,
  redirectMode: string,
): Promise<FollowRedirectsResult> {
  let response = first;
  let currentUrl = url;
  let currentMethod = method;
  let currentHeaders = headers.map((pair): HeaderPair => [String(pair[0]), String(pair[1])]);
  let currentBody =
    bodyBytes && currentMethod !== "GET" && currentMethod !== "HEAD" ? bodyBytes : null;
  let hops = 0;
  for (;;) {
    await throwIfBlocked(response);
    const status = Number(response.status) || 0;
    if (!REDIRECT_STATUSES.has(status)) break;
    const location = response.headers?.get?.("location");
    if (location === null || location === undefined) break;
    if (redirectMode === "error") {
      await cancelBody(response);
      throw new TypeError("Failed to fetch");
    }
    if (redirectMode === "manual") break;
    await cancelBody(response);
    if (location === "") throw new TypeError("Failed to fetch");
    let target: URL;
    try {
      target = new URL(location, currentUrl);
    } catch {
      throw new TypeError("Failed to fetch");
    }
    if (target.protocol !== "http:" && target.protocol !== "https:") {
      throw new TypeError("Failed to fetch");
    }
    if (hops >= MAX_REDIRECTS) throw new TypeError("Failed to fetch");
    let currentOrigin = "";
    try {
      currentOrigin = new URL(currentUrl).origin;
    } catch {}
    if (target.origin !== currentOrigin) setHeader(currentHeaders, "authorization", null);
    const rewriteToGet =
      status === 303 || ((status === 301 || status === 302) && currentMethod === "POST");
    if (rewriteToGet) {
      currentMethod = status === 303 && currentMethod === "HEAD" ? "HEAD" : "GET";
      currentBody = null;
      for (const name of [
        "content-encoding",
        "content-language",
        "content-length",
        "content-location",
        "content-type",
      ]) {
        setHeader(currentHeaders, name, null);
      }
    }
    currentUrl = target.toString();
    hops += 1;
    response = await sendOutbound(
      session,
      currentUrl,
      currentMethod,
      currentHeaders,
      bodyBuffer(currentBody),
    );
    if (!response) throw new TypeError("Failed to fetch");
  }
  // Keep both names: types.ts declares finalUrl, worker.js callers read url.
  const result: FollowRedirectsResult & { url: string } = {
    response,
    finalUrl: currentUrl,
    url: currentUrl,
    redirected: hops > 0,
  };
  return result;
}

export function isCrossOriginUrl(target: string, base: string): boolean {
  try {
    const targetUrl = new URL(target, base || undefined);
    const baseUrl = new URL(base || "about:blank");
    return targetUrl.origin !== baseUrl.origin;
  } catch {
    return false;
  }
}

export function parseWaveWindException(raw: unknown): JsonRecord {
  const text = String(raw ?? "");
  const messageMatch = /(?:^|[{\s,])message:\s*("(?:[^"\\]|\\.)*")/.exec(text);
  const message = messageMatch ? unquoteJsonLiteral(messageMatch[1]) : text;
  const stackMatch = /stack:\s*Some\(("(?:[^"\\]|\\.)*")\)/.exec(text);
  const stack = stackMatch ? unquoteJsonLiteral(stackMatch[1]) : "";
  const kindMatch = /kind:\s*([A-Za-z]+)/.exec(text);
  return { message, stack, className: kindMatch ? kindMatch[1] : "" };
}

export function packEngineImageRef(headers: Headers | null | undefined): Uint8Array | null {
  const keyStr = headers?.get?.("x-kitesurf-resource-key");
  if (!headers || !keyStr) return null;
  const w = Number(headers.get("x-kitesurf-image-width")) || 0;
  const h = Number(headers.get("x-kitesurf-image-height")) || 0;
  if (w <= 0 || h <= 0) return null;
  try {
    const key = BigInt(keyStr);
    if (key === 0n) return null;
    const buf = new ArrayBuffer(16);
    const dv = new DataView(buf);
    dv.setBigUint64(0, key, true);
    dv.setUint32(8, w >>> 0, true);
    dv.setUint32(12, h >>> 0, true);
    return new Uint8Array(buf);
  } catch {
    return null;
  }
}

export function decodeDataUrl(url: string): DataUrlResult | null {
  if (!/^data:/i.test(url)) return null;
  const comma = url.indexOf(",");
  if (comma < 0) return null;
  const meta = url.slice(5, comma);
  const data = url.slice(comma + 1);
  const contentType = meta.split(";")[0].trim() || "application/octet-stream";
  try {
    const bytes = /;base64(?:;|$)/i.test(meta)
      ? base64ToBytes(data)
      : textEncoder.encode(decodeURIComponent(data));
    return { contentType, bytes };
  } catch {
    return null;
  }
}
