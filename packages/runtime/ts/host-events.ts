// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Host-event absorption, subresource delivery, sockets, workers and flush loop.

import { base64ToBytes, bytesToBase64 } from "./base64.ts";
import {
  FORM_SUBMIT_BINDING,
  IMAGE_FETCH_CONCURRENCY,
  MAX_WORKER_IMPORT_ATTEMPTS,
  MAX_WORKER_IMPORT_BYTES,
  MAX_WORKER_IMPORT_TOTAL_BYTES,
  MAX_WORKER_IMPORTS,
  RELOAD_HOOK_BINDING,
  textDecoder,
} from "./constants.ts";
import { decodeCryptoArgs, encodeCryptoResultValue } from "./crypto-codec.ts";
import { decodeHtmlAttr } from "./html-css-scan.ts";
import { hasFrameContext } from "./query-dom-diagnostics.ts";
import {
  bodyBuffer,
  decodeDataUrl,
  errorMessage,
  followRedirects,
  getHeader,
  isCrossOriginUrl,
  isEventStreamResponse,
  originOfUrl,
  parseWaveWindException,
  readEventStreamPrefix,
  sendOutbound,
  setHeader,
} from "./http.ts";
import { importScriptsLiterals } from "./js-modules.ts";
import {
  buildModuleBundleForEntry,
  cancelResponseBody,
  fetchModuleSource,
  loadPendingImageUrl,
  readPageBlobText,
} from "./subresources.ts";
import type {
  FlushHostOptions,
  FlushHostResult,
  FollowRedirectsResult,
  HeaderPair,
  JsonRecord,
  SessionHost,
} from "./types.ts";

interface AbsorbedHostEvents {
  bindings: unknown[];
  formSubmits: string[];
  count: number;
  reload: boolean;
  attachedFrames: JsonRecord[];
}

interface ScriptLoadPayload extends JsonRecord {
  id: unknown;
  ok: boolean;
  source: string;
  error: string | null;
}

interface WorkerScriptSource {
  source: string;
  finalUrl: string;
}

interface WorkerImport {
  url: string;
  source: string;
  muted: boolean;
}

interface ReopenedScriptMeta {
  url: string;
  type: string;
}

interface ReopenedScriptAttrs {
  src: string;
  type: string;
  nomodule: boolean;
}

const EXECUTABLE_SCRIPT_TYPES = new Set<string>([
  "text/javascript",
  "application/javascript",
  "application/ecmascript",
  "text/ecmascript",
  "module",
]);

function isRecord(value: unknown): value is JsonRecord {
  return value !== null && typeof value === "object";
}

function arrayValue(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

function recordArray(value: unknown): JsonRecord[] {
  return arrayValue(value) as JsonRecord[];
}

function recordField(record: unknown, key: string): unknown {
  if (!isRecord(record)) return undefined;
  return record[key];
}

function nestedRecord(record: unknown, key: string): JsonRecord | null {
  const value = recordField(record, key);
  return isRecord(value) ? value : null;
}

function stringValue(value: unknown, fallback = ""): string {
  return typeof value === "string" ? value : fallback;
}

function nonEmptyString(value: unknown, fallback: string): string {
  return typeof value === "string" && value ? value : fallback;
}

function backgroundScriptIds(session: SessionHost): Map<unknown, unknown> {
  return session.backgroundScriptLoadIds;
}

function reopenedScriptIds(session: SessionHost): Set<unknown> {
  return session.reopenedScripts;
}

function imageStateMap(session: SessionHost): Map<number, string> {
  return session.imageStates;
}

function pendingCookieWrites(session: SessionHost): unknown[] {
  return session.pendingCookieWrites;
}

function withNavigationCookies(
  session: SessionHost,
  event: string,
  params: JsonRecord,
): JsonRecord {
  const navigates =
    event === "kitesurf.formSubmitNavigate" ||
    (event === "kitesurf.traverseHistory" && !hasFrameContext(session)) ||
    (event === "kitesurf.navigatedWithinDocument" && params.kind === "navigate");
  if (!navigates) return params;
  const cookieWrites = session.pendingCookieWrites.splice(0);
  if (cookieWrites.length === 0) return params;
  return { ...params, cookieWrites };
}

function capForDeadline(capMs: number, deadlineMs: number): number {
  return deadlineMs > 0 ? Math.max(10, Math.min(capMs, deadlineMs - Date.now())) : capMs;
}

function delay(ms: number): Promise<void> {
  return new Promise<void>((resolve) => setTimeout(resolve, ms));
}

function isCrossOriginItem(session: SessionHost, item: JsonRecord): boolean {
  const url = item.url;
  if (typeof url !== "string" || !url) return false;
  if (/^(data|blob):/i.test(url)) return false;
  return isCrossOriginUrl(url, session.url);
}

function absorbDocumentReopened(session: SessionHost, events: JsonRecord): number {
  if (events.documentReopened !== true) return 0;
  session.pendingDocumentReopened = true;
  session.reopenedNeedsLoad = true;
  session.imageStates.clear();
  session.reopenedScripts.clear();
  session.scriptLoadUrls.clear();
  return 1;
}

function absorbFrameEvent(
  session: SessionHost,
  rawFrameEvent: unknown,
  attachedFrames: JsonRecord[],
): number {
  const frame = isRecord(rawFrameEvent) ? rawFrameEvent : null;
  if (!frame) return 0;
  const frameId = stringValue(frame.frameId);
  if (!frameId) return 0;
  if (frame.kind === "detached") {
    session.detachedFrames.add(frameId);
    session.emitUpstream("kitesurf.frameDetached", { frameId });
    return 1;
  }
  if (frame.kind !== "attached") return 0;
  if (session.initialNavigateFlush && frame.fromDocument === true) return 1;
  const url = nonEmptyString(frame.url, "about:blank");
  const ownerBackendNodeId =
    typeof frame.ownerBackendNodeId === "number" ? frame.ownerBackendNodeId : -1;
  const params: JsonRecord = {
    frameId,
    ownerBackendNodeId,
    url,
    name: stringValue(frame.name),
    id: stringValue(frame.id),
    sandbox: typeof frame.sandbox === "string" ? frame.sandbox : null,
  };
  if (typeof frame.loading === "string") params.loading = frame.loading;
  session.emitUpstream("kitesurf.frameAttached", params);
  attachedFrames.push(frame);
  return 1;
}

function absorbFrameEvents(
  session: SessionHost,
  events: JsonRecord,
): {
  attachedFrames: JsonRecord[];
  count: number;
} {
  const attachedFrames: JsonRecord[] = [];
  let count = 0;
  for (const frameEvent of arrayValue(events.frameEvents)) {
    count += absorbFrameEvent(session, frameEvent, attachedFrames);
  }
  return { attachedFrames, count };
}

function absorbConsoleEntries(session: SessionHost, events: JsonRecord): number {
  let count = 0;
  for (const rawEntry of arrayValue(events.console)) {
    const entry = isRecord(rawEntry) ? rawEntry : null;
    const text = String(entry?.text ?? "");
    const rawLevel = nonEmptyString(entry?.level, "log");
    const level = rawLevel === "warn" ? "warning" : rawLevel;
    session.pendingConsole.push({
      level,
      args: [
        {
          ok: true,
          type: "string",
          valueJson: JSON.stringify(text),
          description: text,
          serializationError: null,
        },
      ],
      timestamp: Date.now(),
    });
    count += 1;
  }
  return count;
}

function absorbCookieWrites(session: SessionHost, events: JsonRecord): number {
  let count = 0;
  for (const write of arrayValue(events.cookieWrites)) {
    if (typeof write !== "string") continue;
    pendingCookieWrites(session).push(write);
    count += 1;
  }
  return count;
}

function absorbStorageEvents(session: SessionHost, events: JsonRecord): number {
  let count = 0;
  for (const rawEvent of arrayValue(events.storageEvents)) {
    const storageEvent = isRecord(rawEvent) ? rawEvent : null;
    if (!storageEvent) continue;
    const ops = arrayValue(storageEvent.ops);
    const seq = typeof storageEvent.seq === "number" ? storageEvent.seq : 0;
    const event =
      storageEvent.area === "session" ? "kitesurf.sessionStorage" : "kitesurf.localStorage";
    session.emitUpstream(event, { ops, seq });
    count += 1;
  }
  return count;
}

function absorbModelContextEvents(session: SessionHost, events: JsonRecord): number {
  let count = 0;
  for (const raw of arrayValue(events.modelContextEvents)) {
    const item = isRecord(raw) ? raw : null;
    const event = typeof item?.event === "string" ? item.event : "";
    if (!event) continue;
    const params = isRecord(item?.params) ? item.params : {};
    session.emitUpstream(event, params);
    count += 1;
  }
  return count;
}

function absorbBindings(
  session: SessionHost,
  events: JsonRecord,
): { bindings: unknown[]; formSubmits: string[]; reload: boolean; count: number } {
  const bindings: unknown[] = [];
  const formSubmits: string[] = [];
  let reload = false;
  let count = 0;
  for (const item of arrayValue(events.bindings)) {
    const record = isRecord(item) ? item : null;
    if (record?.name === RELOAD_HOOK_BINDING) {
      reload = true;
      count += 1;
      continue;
    }
    if (record?.name === FORM_SUBMIT_BINDING) {
      if (typeof record.payload === "string") formSubmits.push(record.payload);
      count += 1;
      continue;
    }
    bindings.push(item);
    count += 1;
  }
  return { bindings, formSubmits, reload, count };
}

function absorbSameDocumentNavigations(session: SessionHost, events: JsonRecord): number {
  let count = 0;
  for (const rawNav of arrayValue(events.sameDocumentNavigations)) {
    const nav = isRecord(rawNav) ? rawNav : null;
    if (!nav) continue;
    if (session.bufferingNavs) session.bufferedSameDocNavs.push(nav);
    else {
      const event = "kitesurf.navigatedWithinDocument";
      session.emitUpstream(event, withNavigationCookies(session, event, nav));
    }
    count += 1;
  }
  return count;
}

function absorbHistoryTraversals(session: SessionHost, events: JsonRecord): number {
  let count = 0;
  for (const delta of arrayValue(events.historyTraversals)) {
    if (typeof delta !== "number") continue;
    const event = "kitesurf.traverseHistory";
    session.emitUpstream(event, withNavigationCookies(session, event, { delta }));
    count += 1;
  }
  return count;
}

function absorbExceptions(session: SessionHost, events: JsonRecord): number {
  const exceptions = arrayValue(events.exceptions);
  let count = 0;
  for (const rawException of exceptions) {
    const ex = isRecord(rawException) ? rawException : null;
    const rawMessage = String(ex?.message ?? "Uncaught");
    const parsed = parseWaveWindException(rawMessage);
    const explicitStack = stringValue(ex?.stack);
    const explicitClass = stringValue(ex?.className);
    const entry = {
      timestamp: Date.now(),
      text: "Uncaught",
      scriptId: "",
      url: nonEmptyString(ex?.url, session.url),
      className: stringValue(parsed.className) || explicitClass || "Error",
      message: stringValue(parsed.message) || rawMessage || "Uncaught",
      stack: explicitStack || stringValue(parsed.stack) || "",
    };
    session.pendingExceptions.push(entry);
    count += 1;
  }
  if (exceptions.length > 0 && !session.bufferingNavs) {
    session.emitUpstream("kitesurf.exceptionsPending", {});
  }
  return count;
}

function absorbHostEventsDetailed(
  session: SessionHost,
  events: JsonRecord | null | undefined,
): AbsorbedHostEvents {
  if (!events || typeof events !== "object") {
    return { bindings: [], formSubmits: [], count: 0, reload: false, attachedFrames: [] };
  }
  let count = absorbDocumentReopened(session, events);
  const frames = absorbFrameEvents(session, events);
  count += frames.count;
  count += absorbConsoleEntries(session, events);
  count += absorbCookieWrites(session, events);
  count += absorbStorageEvents(session, events);
  count += absorbModelContextEvents(session, events);
  const bound = absorbBindings(session, events);
  count += bound.count;
  count += absorbSameDocumentNavigations(session, events);
  count += absorbHistoryTraversals(session, events);
  count += absorbExceptions(session, events);
  return {
    bindings: bound.bindings,
    formSubmits: bound.formSubmits,
    count,
    reload: bound.reload,
    attachedFrames: frames.attachedFrames,
  };
}

export function absorbHostEvents(
  session: SessionHost,
  events: JsonRecord | null | undefined,
): boolean {
  return absorbHostEventsDetailed(session, events).count > 0;
}

function requestHeadersFrom(item: JsonRecord): HeaderPair[] {
  const headers: HeaderPair[] = [];
  for (const pair of arrayValue(item.headers)) {
    if (Array.isArray(pair) && pair.length >= 2) {
      headers.push([String(pair[0]), String(pair[1])]);
    }
  }
  return headers;
}

function ensureResourceTypeHeader(headers: HeaderPair[], fallback: string): void {
  const present = headers.some(([name]) => name.toLowerCase() === "x-kitesurf-resource-type");
  if (!present) headers.push(["x-kitesurf-resource-type", fallback]);
}

function requestMethod(item: JsonRecord): string {
  return nonEmptyString(item.method, "GET");
}

function requestBodyBytes(item: JsonRecord, method: string): Uint8Array | null {
  if (!item.bodyBase64 || method === "GET" || method === "HEAD") return null;
  const decoded = base64ToBytes(String(item.bodyBase64));
  return decoded.byteLength > 0 ? decoded : null;
}

function responseHeadersFrom(response: Response | null | undefined): HeaderPair[] {
  const headers: HeaderPair[] = [];
  if (!response?.headers || typeof response.headers.forEach !== "function") return headers;
  response.headers.forEach((value, key) => {
    const name = String(key);
    if (name.toLowerCase().startsWith("x-kitesurf-")) return;
    headers.push([name, String(value)]);
  });
  return headers;
}

async function readFetchBody(
  session: SessionHost,
  response: Response,
  eventStream: boolean,
): Promise<Uint8Array | null> {
  if (eventStream) return readEventStreamPrefix(response);
  const bytes: Uint8Array | null = await session.readResponseBytes(response);
  if (!bytes) {
    if (session.closed) return null;
    throw new TypeError("Failed to fetch");
  }
  return bytes;
}

export async function deliverPendingFetch(session: SessionHost, item: JsonRecord): Promise<void> {
  const id = item.id;
  const url = stringValue(item.url);
  const method = requestMethod(item);
  const reqHeaders = requestHeadersFrom(item);
  const redirectMode = (getHeader(reqHeaders, "x-kitesurf-redirect") || "follow").toLowerCase();
  setHeader(reqHeaders, "x-kitesurf-redirect", null);
  ensureResourceTypeHeader(reqHeaders, "Fetch");
  const resourceType = getHeader(reqHeaders, "x-kitesurf-resource-type") || "Fetch";
  const bodyBytes = requestBodyBytes(item, method);
  try {
    const initial = await session.raceClosed<Response | null>(
      sendOutbound(session, url, method, reqHeaders, bodyBuffer(bodyBytes)),
      null,
    );
    if (!initial) {
      if (session.closed) return;
      throw new TypeError("Failed to fetch");
    }
    const followed = await session.raceClosed<FollowRedirectsResult | null>(
      followRedirects(session, initial, url, method, reqHeaders, bodyBytes, redirectMode),
      null,
    );
    if (!followed) {
      if (session.closed) return;
      throw new TypeError("Failed to fetch");
    }
    const response = followed.response;
    const respHeaders = responseHeadersFrom(response);
    const eventStream = resourceType === "EventSource" || isEventStreamResponse(response);
    const body = await readFetchBody(session, response, eventStream);
    if (!body) {
      if (session.closed) return;
      throw new TypeError("Failed to fetch");
    }
    session.ksCall("__ks.deliverFetch", {
      id,
      ok: true,
      status: Number(response.status) || 0,
      statusText: String(response.statusText || ""),
      url: followed.url,
      headers: respHeaders,
      bodyBase64: bytesToBase64(body),
      error: null,
    });
  } catch (err) {
    session.ksCall("__ks.deliverFetch", {
      id,
      ok: false,
      status: 0,
      statusText: "",
      url,
      headers: [],
      bodyBase64: "",
      error: errorMessage(err),
    });
  }
}

export async function deliverPendingXhr(session: SessionHost, item: JsonRecord): Promise<void> {
  const id = item.id;
  const url = stringValue(item.url);
  const method = requestMethod(item);
  const reqHeaders = requestHeadersFrom(item);
  setHeader(reqHeaders, "x-kitesurf-redirect", null);
  ensureResourceTypeHeader(reqHeaders, "XHR");
  const bodyBytes = requestBodyBytes(item, method);
  try {
    const initial = await session.raceClosed<Response | null>(
      sendOutbound(session, url, method, reqHeaders, bodyBuffer(bodyBytes)),
      null,
    );
    if (!initial) {
      if (session.closed) return;
      throw new TypeError("Failed to fetch");
    }
    const followed = await session.raceClosed<FollowRedirectsResult | null>(
      followRedirects(session, initial, url, method, reqHeaders, bodyBytes, "follow"),
      null,
    );
    if (!followed) {
      if (session.closed) return;
      throw new TypeError("Failed to fetch");
    }
    const response = followed.response;
    const respHeaders = responseHeadersFrom(response);
    const body: Uint8Array | null = await session.readResponseBytes(response);
    if (!body) {
      if (session.closed) return;
      throw new TypeError("Failed to fetch");
    }
    respHeaders.push(["x-kitesurf-final-url", followed.url]);
    session.ksCall("__ks.deliverXhr", {
      id,
      ok: true,
      status: Number(response.status) || 0,
      statusText: String(response.statusText || ""),
      url: followed.url,
      headers: respHeaders,
      bodyBase64: bytesToBase64(body),
      error: null,
    });
  } catch (err) {
    session.ksCall("__ks.deliverXhr", {
      id,
      ok: false,
      status: 0,
      statusText: "",
      url,
      headers: [],
      bodyBase64: "",
      error: errorMessage(err),
    });
  }
}

function cryptoErrorName(err: unknown): string {
  if (isRecord(err)) {
    const name = err.name;
    if (typeof name === "string" && name) return name;
  }
  return "OperationError";
}

function cryptoErrorMessage(err: unknown): string {
  if (isRecord(err)) {
    const message = err.message;
    if (typeof message === "string" && message) return message;
  }
  return errorMessage(err);
}

function reportCryptoError(session: SessionHost, id: number, err: unknown): void {
  const name = cryptoErrorName(err);
  const message = cryptoErrorMessage(err);
  try {
    session.ksCall("__ks.deliverCryptoResult", {
      id,
      ok: false,
      error: { name, message },
    });
  } catch {}
}

async function handleCryptoItem(
  session: SessionHost,
  subtle: SubtleCrypto | undefined,
  item: JsonRecord,
): Promise<void> {
  const id = Number(item.id) || 0;
  const op = typeof item.op === "string" ? item.op : "";
  try {
    if (!id) throw new Error("Invalid crypto request id");
    const opFn: unknown = subtle ? Reflect.get(subtle, op) : undefined;
    if (!subtle || typeof opFn !== "function") {
      throw new Error("Unsupported crypto.subtle operation: " + op);
    }
    const args = decodeCryptoArgs(
      Array.isArray(item.args) ? item.args : [],
      session.cryptoKeys,
    ) as unknown[];
    const call = opFn as (...callArgs: unknown[]) => Promise<unknown>;
    const result = await call.call(subtle, ...args);
    const encoded = encodeCryptoResultValue(result, session);
    session.ksCall("__ks.deliverCryptoResult", { id, ok: true, result: encoded });
  } catch (err) {
    reportCryptoError(session, id, err);
  }
}

export async function deliverPendingCrypto(
  session: SessionHost,
  items: JsonRecord[],
): Promise<void> {
  const subtle = typeof crypto !== "undefined" ? crypto.subtle : undefined;
  for (const item of items) {
    if (!isRecord(item)) continue;
    await handleCryptoItem(session, subtle, item);
  }
}

export function scheduleHostFlush(session: SessionHost): void {
  if (session.closed || session.hostFlushScheduled) return;
  session.hostFlushScheduled = true;
  void session
    .withLock(() => {
      session.hostFlushScheduled = false;
      if (session.closed) return undefined;
      return flushHostEvents(session, { pumpAsync: false });
    })
    .catch(() => {
      session.hostFlushScheduled = false;
    });
}

export function deliverPageSocketEvent(
  session: SessionHost,
  payload: JsonRecord,
  flush: boolean,
): void {
  if (session.closed) return;
  try {
    session.ksCall("__ks.deliverWsEvent", payload);
  } catch {}
  if (flush) scheduleHostFlush(session);
}

function responseWebSocket(response: Response | null): WebSocket | null {
  if (!response) return null;
  const candidate = response as Response & { webSocket?: WebSocket | null };
  return candidate.webSocket ?? null;
}

function failPageSocket(session: SessionHost, id: number, message: string): void {
  try {
    console.warn("[kitesurf] WebSocket connect failed: " + message);
  } catch {}
  session.wsCloseRequests.delete(id);
  session.wsSockets.delete(id);
  deliverPageSocketEvent(session, { id, kind: "error" }, true);
  deliverPageSocketEvent(
    session,
    { id, kind: "close", code: 1006, reason: "", wasClean: false },
    true,
  );
}

async function handlePageSocketMessage(
  session: SessionHost,
  id: number,
  raw: unknown,
  epoch: number,
): Promise<void> {
  if (session.closed || epoch !== session.pageEpoch) return;
  let data: unknown = raw;
  const blobLike =
    data !== null &&
    typeof data === "object" &&
    typeof (data as { arrayBuffer?: unknown }).arrayBuffer === "function" &&
    !(data instanceof ArrayBuffer) &&
    !ArrayBuffer.isView(data);
  if (blobLike) {
    try {
      data = await (data as { arrayBuffer: () => Promise<ArrayBuffer> }).arrayBuffer();
    } catch {
      return;
    }
    if (session.closed || epoch !== session.pageEpoch) return;
  }
  if (typeof data === "string") {
    deliverPageSocketEvent(session, { id, kind: "message", text: data }, true);
    return;
  }
  if (data instanceof ArrayBuffer) {
    const view = new Uint8Array(data);
    deliverPageSocketEvent(session, { id, kind: "message", dataBase64: bytesToBase64(view) }, true);
    return;
  }
  if (ArrayBuffer.isView(data)) {
    const view = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
    deliverPageSocketEvent(session, { id, kind: "message", dataBase64: bytesToBase64(view) }, true);
    return;
  }
  if (data !== undefined && data !== null) {
    deliverPageSocketEvent(session, { id, kind: "message", text: String(data) }, true);
  }
}

function attachPageSocketListeners(
  session: SessionHost,
  id: number,
  socket: WebSocket,
  epoch: number,
): void {
  let delivery: Promise<void> = Promise.resolve();
  const enqueue = (task: () => Promise<void> | void): void => {
    delivery = delivery.then(task).catch(() => {});
  };
  const stale = (): boolean => session.closed || epoch !== session.pageEpoch;
  socket.addEventListener("message", (event: MessageEvent) => {
    const raw: unknown = event?.data;
    enqueue(() => {
      if (stale()) return undefined;
      return handlePageSocketMessage(session, id, raw, epoch);
    });
  });
  socket.addEventListener("error", () => {
    enqueue(() => {
      if (!stale()) deliverPageSocketEvent(session, { id, kind: "error" }, true);
    });
  });
  socket.addEventListener("close", (event: CloseEvent) => {
    session.wsSockets.delete(id);
    const code = typeof event?.code === "number" ? event.code : 1005;
    const reason = String(event?.reason ?? "");
    const wasClean = event?.wasClean !== false;
    const payload: JsonRecord = { id, kind: "close", code, reason, wasClean };
    enqueue(() => {
      if (!stale()) deliverPageSocketEvent(session, payload, true);
    });
  });
}

async function connectPageSocket(session: SessionHost, item: JsonRecord): Promise<void> {
  const id = Number(item.id) || 0;
  if (!id) return;
  const epoch = session.pageEpoch;
  const rawUrl = stringValue(item.url);
  const protocols = Array.isArray(item.protocols)
    ? item.protocols.map(String).filter((value) => value.length > 0)
    : [];
  let fetchUrl = rawUrl;
  try {
    const parsed = new URL(rawUrl);
    if (parsed.protocol === "ws:") parsed.protocol = "http:";
    else if (parsed.protocol === "wss:") parsed.protocol = "https:";
    fetchUrl = parsed.toString();
  } catch {
    failPageSocket(session, id, "invalid URL");
    return;
  }
  const headers: Record<string, string> = { Upgrade: "websocket" };
  if (protocols.length > 0) headers["Sec-WebSocket-Protocol"] = protocols.join(", ");
  try {
    const response = await fetch(fetchUrl, { headers, redirect: "manual" });
    const socket = responseWebSocket(response);
    if (!socket) {
      await cancelResponseBody(response);
      failPageSocket(session, id, "WebSocket upgrade failed: HTTP " + (response?.status ?? "?"));
      return;
    }
    if (session.closed || epoch !== session.pageEpoch) {
      closeRejectedSocket(socket);
      return;
    }
    let protocol = "";
    try {
      protocol = String(response?.headers?.get?.("sec-websocket-protocol") ?? "") || "";
    } catch {}
    socket.accept();
    session.wsSockets.set(id, socket);
    attachPageSocketListeners(session, id, socket, epoch);
    const pendingClose = session.wsCloseRequests.get(id);
    if (pendingClose) session.wsCloseRequests.delete(id);
    deliverPageSocketEvent(session, { id, kind: "open", protocol }, true);
    if (pendingClose) {
      try {
        socket.close(pendingClose.code, pendingClose.reason);
      } catch {}
    }
  } catch (err) {
    session.wsSockets.delete(id);
    failPageSocket(session, id, errorMessage(err));
  }
}

function closeRejectedSocket(socket: WebSocket): void {
  try {
    socket.accept();
  } catch {}
  try {
    socket.close();
  } catch {}
}

function sendPageSocket(session: SessionHost, item: JsonRecord): void {
  const id = Number(item.id) || 0;
  const socket = session.wsSockets.get(id);
  if (!socket) return;
  try {
    if (typeof item.text === "string") socket.send(item.text);
    else if (typeof item.dataBase64 === "string") {
      socket.send(base64ToBytes(item.dataBase64));
    }
  } catch {}
}

function closePageSocket(session: SessionHost, item: JsonRecord): void {
  const id = Number(item.id) || 0;
  const socket = session.wsSockets.get(id);
  const rawCode = Number(item.code);
  const code = Number.isFinite(rawCode) && rawCode > 0 ? rawCode : 1000;
  const reason = typeof item.reason === "string" ? item.reason : "";
  if (!socket) {
    session.wsCloseRequests.set(id, { code, reason });
    return;
  }
  try {
    socket.close(code, reason);
  } catch {
    deliverPageSocketEvent(
      session,
      { id, kind: "close", code: 1006, reason: "", wasClean: false },
      true,
    );
  }
}

export async function handleWsEvents(session: SessionHost, events: JsonRecord[]): Promise<void> {
  for (const item of events) {
    if (!isRecord(item)) continue;
    const kind = typeof item.kind === "string" ? item.kind : "";
    try {
      if (kind === "open") await connectPageSocket(session, item);
      else if (kind === "send") sendPageSocket(session, item);
      else if (kind === "close") closePageSocket(session, item);
    } catch {}
  }
}

export function closePageSockets(session: SessionHost): void {
  for (const socket of session.wsSockets.values()) {
    try {
      socket.close(1000, "");
    } catch {}
  }
  session.wsSockets.clear();
  session.wsCloseRequests.clear();
}

function readWorkerName(session: SessionHost, workerId: number): string {
  try {
    const resp = session.wasm.cdp("Runtime.evaluate", {
      expression: `(globalThis.__ksWorkerNames && globalThis.__ksWorkerNames[${workerId}]) || ""`,
      returnByValue: true,
      awaitPromise: false,
      skipDrain: true,
    });
    const inner = nestedRecord(recordField(resp, "result"), "result");
    const value = inner?.value;
    return typeof value === "string" ? value : "";
  } catch {
    return "";
  }
}

async function fetchWorkerScriptSource(
  session: SessionHost,
  url: string,
  cors: boolean,
): Promise<WorkerScriptSource | null> {
  if (/^data:/i.test(url)) {
    const decoded = decodeDataUrl(url);
    if (!decoded) return null;
    return { source: textDecoder.decode(decoded.bytes), finalUrl: url };
  }
  if (/^blob:/i.test(url)) {
    const source = readPageBlobText(session, url);
    if (source === null) return null;
    return { source, finalUrl: url };
  }
  const headers: HeaderPair[] = [
    ["x-kitesurf-resource-type", "Script"],
    ["x-kitesurf-allow-cross-origin", "1"],
    ["x-kitesurf-script-cors", cors ? "cors" : "no-cors"],
    ["x-kitesurf-credentials", cors ? "same-origin" : "include"],
    ["accept", "*/*"],
  ];
  try {
    const initial = await sendOutbound(session, url, "GET", headers, null);
    if (!initial) return null;
    const followed = await followRedirects(session, initial, url, "GET", headers, null, "follow");
    const response = followed.response;
    if (!response) return null;
    const status = Number(response.status) || 0;
    if (response.ok === false || status >= 400) {
      await cancelResponseBody(response);
      return null;
    }
    const bytes = new Uint8Array(await response.arrayBuffer());
    return { source: textDecoder.decode(bytes), finalUrl: followed.url || url };
  } catch {
    return null;
  }
}

async function loadWorkerImports(
  session: SessionHost,
  source: string,
  base: string,
  pageOrigin: string,
): Promise<WorkerImport[]> {
  const imports: WorkerImport[] = [];
  const seen = new Set<string>();
  let bytes = 0;
  let sources = [source];
  while (sources.length > 0 && imports.length < MAX_WORKER_IMPORTS) {
    const urls = collectWorkerImportUrls(sources, base, seen);
    if (urls.length === 0) break;
    const loaded = await Promise.all(
      urls.map(async (url) => ({
        url,
        script: await fetchWorkerScriptSource(session, url, false),
      })),
    );
    sources = [];
    for (const entry of loaded) {
      const added = addWorkerImport(entry, pageOrigin, imports, bytes);
      if (!added) continue;
      bytes += added.source.length;
      sources.push(added.source);
    }
  }
  return imports;
}

function collectWorkerImportUrls(sources: string[], base: string, seen: Set<string>): string[] {
  const urls: string[] = [];
  for (const text of sources) {
    for (const spec of importScriptsLiterals(text)) {
      let href: string;
      try {
        href = new URL(spec, base).href;
      } catch {
        continue;
      }
      if (seen.has(href) || seen.size >= MAX_WORKER_IMPORT_ATTEMPTS) continue;
      seen.add(href);
      urls.push(href);
    }
  }
  return urls;
}

function addWorkerImport(
  entry: { url: string; script: WorkerScriptSource | null },
  pageOrigin: string,
  imports: WorkerImport[],
  bytes: number,
): WorkerScriptSource | null {
  if (!entry.script || imports.length >= MAX_WORKER_IMPORTS) return null;
  const size = entry.script.source.length;
  if (size > MAX_WORKER_IMPORT_BYTES || bytes + size > MAX_WORKER_IMPORT_TOTAL_BYTES) {
    return null;
  }
  const finalOrigin = originOfUrl(entry.script.finalUrl || entry.url);
  const muted = pageOrigin !== "" && finalOrigin !== pageOrigin;
  imports.push({ url: entry.url, source: entry.script.source, muted });
  return entry.script;
}

export async function deliverWorkerEvents(
  session: SessionHost,
  events: JsonRecord[],
): Promise<void> {
  for (const ev of events) {
    if (!isRecord(ev)) continue;
    const workerId = Number(ev.workerId) || 0;
    if (!workerId) continue;
    if (ev.kind === "create") await deliverWorkerCreate(session, workerId, ev);
    else if (ev.kind === "postMessage") await deliverWorkerPostMessage(session, workerId, ev);
    else if (ev.kind === "terminate") {
      try {
        await session.upstream?.({
          event: "kitesurf.workerTerminate",
          params: { workerId },
        });
      } catch {}
    }
  }
}

const DEFAULT_WORKER_USER_AGENT =
  "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36";

async function deliverWorkerCreate(
  session: SessionHost,
  workerId: number,
  ev: JsonRecord,
): Promise<void> {
  const url = stringValue(ev.url);
  const pageOrigin = originOfUrl(session.url);
  const loaded = await fetchWorkerScriptSource(session, url, true);
  if (!loaded) {
    try {
      session.ksCall("__ks.deliverWorkerEvent", { workerId, kind: "loadError" });
    } catch {}
    return;
  }
  const importBase = loaded.finalUrl || url;
  const imports = await loadWorkerImports(session, loaded.source, importBase, pageOrigin);
  const name = readWorkerName(session, workerId);
  try {
    await session.upstream?.({
      event: "kitesurf.workerCreate",
      params: {
        workerId,
        url,
        name,
        source: loaded.source,
        importBase,
        imports,
        navigator: {
          userAgent: session.userAgent || DEFAULT_WORKER_USER_AGENT,
          language: "en-US",
          languages: ["en-US"],
          platform: "Cloudflare Workers",
        },
      },
    });
  } catch {}
}

async function deliverWorkerPostMessage(
  session: SessionHost,
  workerId: number,
  ev: JsonRecord,
): Promise<void> {
  let data: unknown = null;
  if (typeof ev.dataJson === "string") {
    try {
      data = JSON.parse(ev.dataJson);
    } catch {
      data = null;
    }
  }
  try {
    await session.upstream?.({
      event: "kitesurf.workerPostMessage",
      params: { workerId, data },
    });
  } catch {}
}

function readReopenedScriptAttrs(session: SessionHost, nodeId: number): ReopenedScriptAttrs | null {
  let attrs: unknown[] = [];
  try {
    const result = session.wasm.cdp("DOM.getAttributes", { nodeId });
    const list = recordField(recordField(result, "result"), "attributes");
    attrs = Array.isArray(list) ? list : [];
  } catch {
    return null;
  }
  let src = "";
  let type = "";
  let nomodule = false;
  for (let i = 0; i + 1 < attrs.length; i += 2) {
    const name = String(attrs[i]).toLowerCase();
    if (name === "src") src = decodeHtmlAttr(String(attrs[i + 1]));
    else if (name === "type")
      type = String(attrs[i + 1])
        .trim()
        .toLowerCase();
    else if (name === "nomodule") nomodule = true;
  }
  return { src, type, nomodule };
}

function prepareReopenedScript(
  session: SessionHost,
  nodeId: number,
  baseUrl: string,
): ReopenedScriptMeta | null {
  if (reopenedScriptIds(session).has(nodeId)) return null;
  const attrs = readReopenedScriptAttrs(session, nodeId);
  if (!attrs) return null;
  const src = attrs.src.trim();
  if (!src || attrs.nomodule) return null;
  if (attrs.type && !EXECUTABLE_SCRIPT_TYPES.has(attrs.type)) return null;
  let url: string;
  try {
    url = new URL(src, baseUrl).href;
  } catch {
    return null;
  }
  if (!/^https?:/i.test(url) && !/^data:/i.test(url)) return null;
  if (session.scriptLoadUrls.has(url)) return null;
  reopenedScriptIds(session).add(nodeId);
  return { url, type: attrs.type };
}

function evaluateReopenedExpression(session: SessionHost, expression: string): void {
  if (!expression.trim()) return;
  try {
    session.wasm.cdp("Runtime.evaluate", {
      expression,
      returnByValue: true,
      awaitPromise: false,
    });
  } catch {}
}

async function runReopenedScript(
  session: SessionHost,
  nodeId: number,
  meta: ReopenedScriptMeta,
): Promise<void> {
  let source: string | null = null;
  if (/^data:/i.test(meta.url)) {
    const decoded = decodeDataUrl(meta.url);
    if (decoded) source = textDecoder.decode(decoded.bytes);
  } else {
    source = await fetchModuleSource(session, meta.url);
  }
  if (source === null) {
    session.dispatchLoadEventForNode(nodeId, "error");
    return;
  }
  let expression = source;
  if (meta.type === "module") {
    expression = await buildModuleBundleForEntry(session, meta.url, source);
  }
  evaluateReopenedExpression(session, expression);
  session.dispatchLoadEventForNode(nodeId, "load");
}

function reopenedRootId(session: SessionHost): number {
  try {
    const doc = session.wasm.cdp("DOM.getDocument", { depth: 0 });
    const root = nestedRecord(recordField(doc, "result"), "root");
    const nodeId = root?.nodeId;
    return typeof nodeId === "number" ? nodeId : 0;
  } catch {
    return 0;
  }
}

function reopenedScriptIdsForFrame(session: SessionHost, rootId: number): number[] | null {
  try {
    const found = session.wasm.cdp("DOM.querySelectorAll", {
      nodeId: rootId,
      selector: "script",
    });
    const list = recordField(recordField(found, "result"), "nodeIds");
    return Array.isArray(list) ? (list as number[]) : [];
  } catch {
    return null;
  }
}

export async function executeReopenedExternalScripts(session: SessionHost): Promise<void> {
  const rootId = reopenedRootId(session);
  if (!rootId) return;
  const ids = reopenedScriptIdsForFrame(session, rootId);
  if (ids === null) return;
  const baseUrl =
    session.url && session.url !== "about:blank"
      ? session.url
      : session.readLocationHref() || session.url;
  for (const nodeId of ids) {
    if (session.closed) return;
    const meta = prepareReopenedScript(session, nodeId, baseUrl);
    if (!meta) continue;
    await runReopenedScript(session, nodeId, meta);
  }
}

export async function loadReopenedDocumentResources(session: SessionHost): Promise<void> {
  if (session.closed) return;
  if (session.reopenedDepth >= 4) return;
  session.reopenedDepth += 1;
  try {
    await executeReopenedExternalScripts(session);
    await session.loadPendingImages();
  } finally {
    session.reopenedDepth -= 1;
  }
}

function trackBackgroundPreloadTask(
  session: SessionHost,
  promise: Promise<unknown>,
): Promise<unknown> {
  session.activeAsyncDeliveries += 1;
  const tracked = Promise.resolve(promise)
    .catch(() => {})
    .finally(() => {
      session.activeAsyncDeliveries = Math.max(0, session.activeAsyncDeliveries - 1);
    });
  session.pendingPreloads.push(tracked);
  return tracked;
}

export function trackBackgroundPreload(session: SessionHost, promise: Promise<unknown>): void {
  trackBackgroundPreloadTask(session, promise);
}

export function trackBackgroundScriptLoad(session: SessionHost, item: JsonRecord): boolean {
  const id = item.id;
  const token = {};
  const ids = backgroundScriptIds(session);
  if (typeof id === "number") ids.set(id, token);
  const task = fetchPendingScriptLoadPayload(session, item)
    .then((payload) => {
      if (session.closed || !payload) return;
      session.ksCall("__ks.deliverScriptLoad", payload);
    })
    .finally(() => {
      if (typeof id === "number" && ids.get(id) === token) ids.delete(id);
    });
  trackBackgroundPreloadTask(session, task);
  return true;
}

async function fetchPendingScriptLoadPayload(
  session: SessionHost,
  item: JsonRecord,
): Promise<ScriptLoadPayload | null> {
  const id = item.id;
  const url = stringValue(item.url);
  const isModule = item.isModule === true;
  const crossOrigin = stringValue(item.crossOrigin).trim().toLowerCase();
  if (url) session.scriptLoadUrls.add(url);
  const corsMode = isModule || crossOrigin ? "cors" : "no-cors";
  const credentials =
    crossOrigin === "use-credentials" ? "include" : corsMode === "cors" ? "same-origin" : "include";
  const headers: HeaderPair[] = [
    ["x-kitesurf-resource-type", "Script"],
    ["x-kitesurf-allow-cross-origin", "1"],
    ["x-kitesurf-script-cors", corsMode],
    ["x-kitesurf-credentials", credentials],
    ["accept", "*/*"],
  ];
  try {
    let text: string | null = null;
    if (/^data:/i.test(url)) {
      const decoded = decodeDataUrl(url);
      text = decoded ? textDecoder.decode(decoded.bytes) : null;
    } else if (/^blob:/i.test(url)) {
      text = readPageBlobText(session, url);
    } else {
      const followed = await session.fetchOutboundResource(url, headers, "follow");
      const response = followed?.response;
      if (!response || response.ok === false) {
        await cancelResponseBody(response ?? null);
        return { id, ok: false, source: "", error: `Failed to load script at ${url}` };
      }
      text = await session.readResponseText(response);
    }
    if (session.closed) return null;
    if (text === null) throw new TypeError(`Failed to load script at ${url}`);
    if (isModule) {
      try {
        text = await buildModuleBundleForEntry(session, url, text);
      } catch {}
    }
    return { id, ok: true, source: text, error: null };
  } catch (err) {
    if (session.closed) return null;
    return { id, ok: false, source: "", error: errorMessage(err) };
  }
}

export async function fetchPendingScriptLoad(
  session: SessionHost,
  item: JsonRecord,
): Promise<void> {
  const payload = await fetchPendingScriptLoadPayload(session, item);
  if (session.closed || !payload) return;
  session.ksCall("__ks.deliverScriptLoad", payload);
}

export async function deliverPendingStyleLoad(
  session: SessionHost,
  item: JsonRecord,
): Promise<void> {
  const id = item.id;
  const url = stringValue(item.url);
  const headers: HeaderPair[] = [
    ["x-kitesurf-resource-type", "Stylesheet"],
    ["x-kitesurf-allow-cross-origin", "1"],
    ["x-kitesurf-stylesheet-cors", "no-cors"],
    ["x-kitesurf-credentials", "same-origin"],
  ];
  try {
    const followed = await session.fetchOutboundResource(url, headers, "follow");
    const response = followed?.response;
    if (!response || response.ok === false) {
      await cancelResponseBody(response ?? null);
      if (session.closed) return;
      session.ksCall("__ks.deliverStyleLoad", {
        id,
        ok: false,
        css: "",
        url,
        error: `Failed to load style at ${url}`,
      });
      return;
    }
    const text: string | null = await session.readResponseText(response);
    if (session.closed) return;
    if (text === null) throw new TypeError(`Failed to load style at ${url}`);
    session.ksCall("__ks.deliverStyleLoad", {
      id,
      ok: true,
      css: text,
      url,
      error: null,
    });
  } catch (err) {
    if (session.closed) return;
    session.ksCall("__ks.deliverStyleLoad", {
      id,
      ok: false,
      css: "",
      url,
      error: errorMessage(err),
    });
  }
}

function preloadDataImage(session: SessionHost, url: string): boolean {
  const decoded = decodeDataUrl(url);
  if (!decoded || decoded.bytes.byteLength === 0) return false;
  session.wasm.preload(url, 200, decoded.contentType, decoded.bytes);
  session.preloaded.add(url);
  return true;
}

async function loadPendingImageFromUrl(session: SessionHost, url: string): Promise<boolean> {
  if (/^data:/i.test(url)) return preloadDataImage(session, url);
  if (/^https?:/i.test(url)) return loadPendingImageUrl(session, url);
  return false;
}

export async function deliverPendingImageLoad(
  session: SessionHost,
  item: JsonRecord,
): Promise<void> {
  const id = item.id;
  const url = stringValue(item.url);
  let ok = false;
  if (url) {
    try {
      ok = await loadPendingImageFromUrl(session, url);
    } catch {
      ok = false;
    }
  }
  if (session.closed) return;
  if (ok) {
    if (typeof item.nodeId === "number" && item.nodeId > 0) {
      imageStateMap(session).set(item.nodeId, url);
    }
    session.markPaintDirty();
  }
  session.ksCall("__ks.deliverImageLoad", { id, ok, url });
}

async function processAbsorbedEvents(
  session: SessionHost,
  absorbed: AbsorbedHostEvents,
): Promise<void> {
  await session.sendUpstreamQueue();
  emitBindingEvents(session, absorbed.bindings);
  emitFormSubmitEvents(session, absorbed.formSubmits);
  if (absorbed.formSubmits.length > 0) await session.sendUpstreamQueue();
  if (absorbed.reload) {
    session.reloadSerial += 1;
    const event = "kitesurf.navigatedWithinDocument";
    session.emitUpstream(
      event,
      withNavigationCookies(session, event, {
        url: session.url,
        previousUrl: session.url,
        navigationType: "other",
        kind: "navigate",
        historyHandling: "reload",
      }),
    );
    await session.sendUpstreamQueue();
  }
  if (absorbed.attachedFrames.length > 0) {
    for (const frame of absorbed.attachedFrames) await session.installAttachedFrame(frame);
    await session.sendUpstreamQueue();
  }
}

function emitBindingEvents(session: SessionHost, bindings: unknown[]): void {
  for (const item of bindings) {
    const record = isRecord(item) ? item : null;
    const name = typeof record?.name === "string" ? record.name : "";
    if (!name) continue;
    const payload =
      typeof record?.payload === "string" ? record.payload : String(record?.payload ?? "");
    try {
      void Promise.resolve(
        session.upstream?.({ event: "kitesurf.bindingCalled", params: { name, payload } }),
      ).catch(() => {});
    } catch {}
  }
}

function emitFormSubmitEvents(session: SessionHost, formSubmits: string[]): void {
  for (const raw of formSubmits) {
    let data: unknown = null;
    try {
      data = JSON.parse(raw);
    } catch {
      data = null;
    }
    if (!isRecord(data) || typeof data.url !== "string" || !data.url) continue;
    const params: JsonRecord = { url: data.url };
    if (typeof data.postData === "string") {
      params.postData = data.postData;
      params.postContentType = typeof data.postContentType === "string" ? data.postContentType : "";
    }
    const event = "kitesurf.formSubmitNavigate";
    session.emitUpstream(event, withNavigationCookies(session, event, params));
  }
}

async function processWorkerEvents(session: SessionHost, events: JsonRecord): Promise<boolean> {
  const workerEvents = recordArray(events.workerEvents);
  if (workerEvents.length === 0) return false;
  try {
    await deliverWorkerEvents(session, workerEvents);
  } catch {}
  return true;
}

async function deliverLoadBatch(
  session: SessionHost,
  inlineScriptLoads: JsonRecord[],
  pendingStyleLoads: JsonRecord[],
  pendingImageLoads: JsonRecord[],
): Promise<void> {
  session.activeAsyncDeliveries += 1;
  let fetchedScripts: ScriptLoadPayload[] = [];
  try {
    const tasks: Promise<unknown>[] = [
      Promise.all(inlineScriptLoads.map((item) => fetchPendingScriptLoadPayload(session, item))),
    ];
    for (const item of pendingStyleLoads) {
      tasks.push(deliverPendingStyleLoad(session, item));
    }
    for (const item of pendingImageLoads) {
      tasks.push(deliverPendingImageLoad(session, item));
    }
    const results = await Promise.all(tasks);
    fetchedScripts = results[0] as ScriptLoadPayload[];
  } finally {
    session.activeAsyncDeliveries = Math.max(0, session.activeAsyncDeliveries - 1);
  }
  for (const payload of fetchedScripts) {
    if (session.closed || !payload) break;
    session.ksCall("__ks.deliverScriptLoad", payload);
  }
}

async function processPendingLoads(session: SessionHost, events: JsonRecord): Promise<boolean> {
  const pendingScriptLoads = recordArray(events.pendingScriptLoads);
  const backgroundIds = backgroundScriptIds(session);
  const freshScriptLoads = pendingScriptLoads.filter((item) => !backgroundIds.has(item?.id));
  const pendingStyleLoads = recordArray(events.pendingStyleLoads);
  const pendingImageLoads = recordArray(events.pendingImageLoads);
  let inlineScriptLoads = freshScriptLoads;
  if (session.initialNavigateFlush && freshScriptLoads.length > 0) {
    inlineScriptLoads = [];
    for (const item of freshScriptLoads) {
      if (isCrossOriginItem(session, item)) {
        trackBackgroundScriptLoad(session, item);
        continue;
      }
      inlineScriptLoads.push(item);
    }
  }
  const hasScripts = freshScriptLoads.length > 0;
  if (!hasScripts && pendingStyleLoads.length === 0 && pendingImageLoads.length === 0) {
    return false;
  }
  const hasInline =
    inlineScriptLoads.length > 0 || pendingStyleLoads.length > 0 || pendingImageLoads.length > 0;
  if (hasInline) {
    await deliverLoadBatch(session, inlineScriptLoads, pendingStyleLoads, pendingImageLoads);
  }
  return true;
}

async function raceFetchTasks(
  session: SessionHost,
  inlineFetches: JsonRecord[],
  capMs: number,
): Promise<void> {
  const tasks = inlineFetches.map((item) => {
    session.activeAsyncDeliveries += 1;
    return deliverPendingFetch(session, item)
      .catch(() => {})
      .finally(() => {
        session.activeAsyncDeliveries = Math.max(0, session.activeAsyncDeliveries - 1);
      });
  });
  let timedOut = false;
  const timeout = new Promise<void>((resolve) => {
    setTimeout(() => {
      timedOut = true;
      resolve();
    }, capMs);
  });
  await Promise.race([Promise.allSettled(tasks), timeout]);
  if (timedOut) {
    for (const task of tasks) session.pendingPreloads.push(task);
  }
}

async function processPendingFetches(
  session: SessionHost,
  events: JsonRecord,
  pumpAsync: boolean,
  deadlineMs: number,
): Promise<boolean> {
  const pending = recordArray(events.pendingFetches);
  if (pending.length === 0) return false;
  const capMs = capForDeadline(session.initialNavigateFlush || pumpAsync ? 8000 : 1500, deadlineMs);
  const inlineFetches: JsonRecord[] = [];
  for (const item of pending) {
    if (session.initialNavigateFlush && isCrossOriginItem(session, item)) {
      trackBackgroundPreload(session, deliverPendingFetch(session, item));
    } else {
      inlineFetches.push(item);
    }
  }
  if (inlineFetches.length > 0) await raceFetchTasks(session, inlineFetches, capMs);
  return true;
}

async function runXhrBatches(session: SessionHost, items: JsonRecord[]): Promise<void> {
  try {
    for (let i = 0; i < items.length; i += IMAGE_FETCH_CONCURRENCY) {
      if (session.closed) break;
      const slice = items.slice(i, i + IMAGE_FETCH_CONCURRENCY);
      await Promise.allSettled(
        slice.map((item) => deliverPendingXhr(session, item).catch(() => {})),
      );
    }
  } finally {
    session.activeAsyncDeliveries = Math.max(0, session.activeAsyncDeliveries - 1);
  }
}

async function raceXhrBatch(
  session: SessionHost,
  inlineXhrs: JsonRecord[],
  capMs: number,
): Promise<void> {
  session.activeAsyncDeliveries += 1;
  const batchRun = runXhrBatches(session, inlineXhrs);
  let timedOut = false;
  const timeout = new Promise<void>((resolve) => {
    setTimeout(() => {
      timedOut = true;
      resolve();
    }, capMs);
  });
  await Promise.race([batchRun, timeout]);
  if (timedOut) session.pendingPreloads.push(batchRun.catch(() => {}));
}

async function processPendingXhrs(
  session: SessionHost,
  events: JsonRecord,
  pumpAsync: boolean,
  deadlineMs: number,
): Promise<boolean> {
  const pending = recordArray(events.pendingXhrs);
  if (pending.length === 0) return false;
  const capMs = capForDeadline(
    session.initialNavigateFlush || pumpAsync ? 10000 : 2000,
    deadlineMs,
  );
  const inlineXhrs: JsonRecord[] = [];
  for (const item of pending) {
    if (session.initialNavigateFlush && isCrossOriginItem(session, item)) {
      trackBackgroundPreload(session, deliverPendingXhr(session, item));
    } else {
      inlineXhrs.push(item);
    }
  }
  if (inlineXhrs.length > 0) await raceXhrBatch(session, inlineXhrs, capMs);
  return true;
}

async function processPendingCrypto(session: SessionHost, events: JsonRecord): Promise<boolean> {
  const pending = recordArray(events.pendingCrypto);
  if (pending.length === 0) return false;
  await deliverPendingCrypto(session, pending);
  return true;
}

async function processPendingWsEvents(
  session: SessionHost,
  events: JsonRecord,
  pumpAsync: boolean,
  deadlineMs: number,
): Promise<boolean> {
  const pending = recordArray(events.pendingWsEvents);
  if (pending.length === 0) return false;
  const capMs = capForDeadline(session.initialNavigateFlush || pumpAsync ? 8000 : 1500, deadlineMs);
  const timeout = new Promise<void>((resolve) => setTimeout(resolve, capMs));
  await Promise.race([handleWsEvents(session, pending).catch(() => {}), timeout]);
  return true;
}

function processCdpMutations(session: SessionHost): boolean {
  if (!session.cdpDomActive) return false;
  const drained = session.ksCall("__ks.drainMutations", {});
  const mutations = recordArray(drained?.mutations);
  if (mutations.length === 0) return false;
  for (const mutation of mutations) {
    const hydrated = session.hydrateCdpMutation(mutation);
    if (hydrated) session.pendingMutations.push(hydrated);
  }
  return true;
}

interface FlushRoundResult {
  busy: boolean;
  didAsync: boolean;
  continueLoop: boolean;
}

async function flushRound(
  session: SessionHost,
  events: JsonRecord,
  pumpAsync: boolean,
  deadlineMs: number,
): Promise<FlushRoundResult> {
  const absorbed = absorbHostEventsDetailed(session, events);
  let busy = absorbed.count > 0 || absorbed.attachedFrames.length > 0;
  await processAbsorbedEvents(session, absorbed);
  const handledStages = [
    await processWorkerEvents(session, events),
    await processPendingLoads(session, events),
    await processPendingFetches(session, events, pumpAsync, deadlineMs),
    await processPendingXhrs(session, events, pumpAsync, deadlineMs),
    await processPendingCrypto(session, events),
    await processPendingWsEvents(session, events, pumpAsync, deadlineMs),
  ];
  const didAsync = handledStages.some((handled) => handled);
  if (didAsync) return { busy: true, didAsync: true, continueLoop: true };
  if (processCdpMutations(session)) {
    return { busy: true, didAsync: false, continueLoop: true };
  }
  return { busy, didAsync: false, continueLoop: false };
}

interface FlushHostData extends FlushHostResult {
  busy: boolean;
  fired: number;
  nextTimerMs: number | null;
}

export async function flushHostEvents(
  session: SessionHost,
  opts?: FlushHostOptions,
): Promise<FlushHostResult> {
  const pumpAsync = opts?.pumpAsync ?? false;
  const maxTimerWaitMs = opts?.maxTimerWaitMs ?? 2000;
  const deadlineMs = opts?.deadlineMs ?? 0;
  let busy = false;
  let firedTotal = 0;
  let remainingMs = maxTimerWaitMs;
  let nextTimerMs: number | null = null;
  let asyncStarted = false;
  for (let round = 0; round < 32; round++) {
    if (deadlineMs > 0 && Date.now() >= deadlineMs) break;
    const events = session.ksCall("__ks.drainHostEvents", {});
    if (!events || typeof events !== "object") break;
    const result = await flushRound(session, events, pumpAsync, deadlineMs);
    if (result.busy) busy = true;
    if (result.continueLoop) {
      if (result.didAsync) asyncStarted = true;
      continue;
    }
    nextTimerMs = typeof events.nextTimerMs === "number" ? events.nextTimerMs : null;
    if (!pumpAsync || nextTimerMs === null || nextTimerMs > maxTimerWaitMs) break;
    const waitMs = Math.max(nextTimerMs, 0);
    if (waitMs > remainingMs) break;
    await delay(Math.min(waitMs, 50));
    const pumped: JsonRecord = session.ksCall("__ks.pumpTimers", { advanceMs: waitMs }) || {};
    session.timerClockAt = Date.now();
    remainingMs -= waitMs;
    const fired = typeof pumped.fired === "number" ? pumped.fired : 0;
    if (fired <= 0) break;
    firedTotal += fired;
    busy = true;
  }
  await processReopenedLoad(session);
  const data: FlushHostData = {
    asyncStarted,
    busy,
    fired: firedTotal,
    nextTimerMs,
  };
  return data;
}

async function processReopenedLoad(session: SessionHost): Promise<void> {
  if (!session.reopenedNeedsLoad || session.reopenedProcessing) return;
  session.reopenedNeedsLoad = false;
  session.reopenedProcessing = true;
  try {
    await loadReopenedDocumentResources(session);
    if (!session.closed) await flushHostEvents(session, { pumpAsync: false });
  } finally {
    session.reopenedProcessing = false;
  }
}
