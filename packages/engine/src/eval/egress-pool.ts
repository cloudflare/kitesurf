// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Temporary FL helper-invocation pool: multiplexes outbound fetches across up to N
// reusable WebSocket helper invocations on this Worker (N * 6 header-waiting slots).

import type { ExternalOutbound } from "./external-outbound.ts";

export const EGRESS_HELPER_PATH = "/__ks-egress-helper";
const EGRESS_TOKEN_HEADER = "x-ks-egress-token";
const EGRESS_HOP_HEADER = "x-ks-egress-hop";

const DEFAULT_POOL_SIZE = 8;
const MAX_POOL_SIZE = 16;
const SLOTS_PER_HELPER = 6;
const INITIAL_WARM_HELPERS = 2;
const MAX_CONCURRENT_CONNECTS = 3;
const MAX_DIRECT_WAITING = 3;
const CONNECT_TIMEOUT_MS = 5_000;
const MAX_CONSECUTIVE_FAILURES = 3;
const MAX_WS_CHUNK_BYTES = 256 * 1024;
const MAX_REQUEST_BODY_BYTES = 16 * 1024 * 1024;

const FRAME_CHUNK = 1;
const FRAME_EOF = 2;
const FRAME_HEADER_BYTES = 5;

const NULL_BODY_STATUS = new Set([101, 204, 205, 304]);

// Auth headers forwarded only to our own origin so Access-protected deployments pass through FL.
const ACCESS_AUTH_HEADERS = [
  "cookie",
  "cf-access-client-id",
  "cf-access-client-secret",
  "cf-access-token",
] as const;

type HelperReqMsg = {
  t: "req";
  id: number;
  url: string;
  method: string;
  headers: Array<[string, string]>;
  redirect: "follow" | "error" | "manual";
  hasBody: boolean;
};

type HelperAbortMsg = {
  t: "abort";
  id: number;
};

type HelperResMsg = {
  t: "res";
  id: number;
  status: number;
  statusText: string;
  headers: Array<[string, string]>;
  hasBody: boolean;
};

type HelperErrMsg = {
  t: "err";
  id: number;
  message: string;
};

type ClientToHelperMsg = HelperReqMsg | HelperAbortMsg;
type HelperToClientMsg = HelperResMsg | HelperErrMsg;

export interface EgressPoolEnv {
  KITESURF_EGRESS_HELPER_TOKEN?: string;
  KITESURF_EGRESS_POOL_SIZE?: string;
}

export interface FlEgressPoolStats {
  poolSize: number;
  helpersOpen: number;
  helpersOpened: number;
  helperReqs: number;
  directReqs: number;
  peakWaiting: number;
  peakHelperWaiting: number;
  connectFailures: number;
  degraded: boolean;
}

export interface FlEgressPool extends ExternalOutbound {
  close(): void;
  stats(): FlEgressPoolStats;
}

function timingSafeEqualString(a: string, b: string): boolean {
  const enc = new TextEncoder();
  const ab = enc.encode(a);
  const bb = enc.encode(b);
  const len = Math.max(ab.byteLength, bb.byteLength);
  let diff = ab.byteLength ^ bb.byteLength;
  for (let i = 0; i < len; i++) {
    diff |= (ab[i] ?? 0) ^ (bb[i] ?? 0);
  }
  return diff === 0;
}

function encodeDataFrame(kind: number, id: number, chunk?: Uint8Array): Uint8Array {
  const payloadLen = chunk ? chunk.byteLength : 0;
  const out = new Uint8Array(FRAME_HEADER_BYTES + payloadLen);
  out[0] = kind;
  out[1] = (id >>> 24) & 0xff;
  out[2] = (id >>> 16) & 0xff;
  out[3] = (id >>> 8) & 0xff;
  out[4] = id & 0xff;
  if (chunk && payloadLen > 0) out.set(chunk, FRAME_HEADER_BYTES);
  return out;
}

function decodeDataFrame(
  data: ArrayBuffer | ArrayBufferView,
): { kind: number; id: number; payload: Uint8Array } | null {
  const bytes =
    data instanceof ArrayBuffer
      ? new Uint8Array(data)
      : new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
  if (bytes.byteLength < FRAME_HEADER_BYTES) return null;
  const kind = bytes[0]!;
  const id =
    ((bytes[1]! << 24) | (bytes[2]! << 16) | (bytes[3]! << 8) | bytes[4]!) >>> 0;
  return { kind, id, payload: bytes.subarray(FRAME_HEADER_BYTES) };
}

function sendBodyFrames(ws: WebSocket, id: number, bytes: Uint8Array): void {
  for (let offset = 0; offset < bytes.byteLength; offset += MAX_WS_CHUNK_BYTES) {
    const end = Math.min(bytes.byteLength, offset + MAX_WS_CHUNK_BYTES);
    ws.send(encodeDataFrame(FRAME_CHUNK, id, bytes.subarray(offset, end)));
  }
  ws.send(encodeDataFrame(FRAME_EOF, id));
}

function concatChunks(chunks: Uint8Array[]): Uint8Array {
  if (chunks.length === 0) return new Uint8Array(0);
  if (chunks.length === 1) return chunks[0]!;
  let total = 0;
  for (const c of chunks) total += c.byteLength;
  const out = new Uint8Array(total);
  let offset = 0;
  for (const c of chunks) {
    out.set(c, offset);
    offset += c.byteLength;
  }
  return out;
}

function collectResponseHeaders(headers: Headers): Array<[string, string]> {
  const out: Array<[string, string]> = [];
  headers.forEach((value, key) => {
    if (key.toLowerCase() !== "set-cookie") out.push([key, value]);
  });
  if (typeof headers.getSetCookie === "function") {
    for (const sc of headers.getSetCookie()) {
      out.push(["set-cookie", sc]);
    }
  }
  return out;
}

function abortReason(signal?: AbortSignal | null): Error {
  if (signal?.reason instanceof Error) return signal.reason;
  if (signal?.reason !== undefined) return new Error(String(signal.reason));
  return new DOMException("The operation was aborted.", "AbortError");
}

function parsePoolSize(raw: string | undefined): number {
  const n = Number.parseInt((raw ?? "").trim(), 10);
  if (!Number.isFinite(n) || n <= 0) return DEFAULT_POOL_SIZE;
  return Math.min(MAX_POOL_SIZE, Math.max(1, n));
}

// Handles an incoming WebSocket upgrade to /__ks-egress-helper inside a fresh Worker invocation.
export function handleEgressHelperUpgrade(
  request: Request,
  env: EgressPoolEnv,
  ctx: ExecutionContext,
): Response {
  const expected = env.KITESURF_EGRESS_HELPER_TOKEN?.trim() ?? "";
  if (!expected) return new Response("not found", { status: 404 });
  const provided = request.headers.get(EGRESS_TOKEN_HEADER) ?? "";
  if (!provided || !timingSafeEqualString(provided, expected)) {
    return new Response("not found", { status: 404 });
  }
  if (request.headers.get("upgrade")?.toLowerCase() !== "websocket") {
    return new Response("upgrade required", { status: 426 });
  }

  const pair = new WebSocketPair();
  const [client, server] = Object.values(pair) as [WebSocket, WebSocket];
  server.accept();
  try {
    (server as WebSocket & { binaryType?: string }).binaryType = "arraybuffer";
  } catch {}

  interface ActiveServerReq {
    ac: AbortController;
    reader: ReadableStreamDefaultReader<Uint8Array> | null;
    aborted: boolean;
  }
  interface PendingBodyReq {
    msg: HelperReqMsg;
    chunks: Uint8Array[];
    bytes: number;
  }

  const active = new Map<number, ActiveServerReq>();
  const pendingBodies = new Map<number, PendingBodyReq>();
  let closed = false;

  const safeSend = (data: string | Uint8Array): boolean => {
    if (closed) return false;
    try {
      server.send(data);
      return true;
    } catch {
      return false;
    }
  };

  const runFetch = async (msg: HelperReqMsg, bodyBytes: Uint8Array | null): Promise<void> => {
    const entry: ActiveServerReq = { ac: new AbortController(), reader: null, aborted: false };
    active.set(msg.id, entry);
    try {
      const headers = new Headers();
      for (const [k, v] of msg.headers) {
        try {
          headers.append(k, v);
        } catch {}
      }
      const init: RequestInit = {
        method: msg.method,
        headers,
        redirect: msg.redirect,
        signal: entry.ac.signal,
      };
      if (bodyBytes && bodyBytes.byteLength > 0 && msg.method !== "GET" && msg.method !== "HEAD") {
        init.body = bodyBytes;
      }
      const resp = await fetch(msg.url, init);
      if (entry.aborted || closed) {
        void resp.body?.cancel().catch(() => {});
        return;
      }
      const hasBody = resp.body !== null && !NULL_BODY_STATUS.has(resp.status);
      const resMsg: HelperResMsg = {
        t: "res",
        id: msg.id,
        status: resp.status,
        statusText: resp.statusText,
        headers: collectResponseHeaders(resp.headers),
        hasBody,
      };
      if (!safeSend(JSON.stringify(resMsg))) {
        void resp.body?.cancel().catch(() => {});
        return;
      }
      if (!hasBody || !resp.body) {
        void resp.body?.cancel().catch(() => {});
        return;
      }
      const reader = resp.body.getReader();
      entry.reader = reader;
      try {
        while (!entry.aborted && !closed) {
          const { done, value } = await reader.read();
          if (done) break;
          if (!value || value.byteLength === 0) continue;
          for (let offset = 0; offset < value.byteLength; offset += MAX_WS_CHUNK_BYTES) {
            const end = Math.min(value.byteLength, offset + MAX_WS_CHUNK_BYTES);
            if (!safeSend(encodeDataFrame(FRAME_CHUNK, msg.id, value.subarray(offset, end)))) {
              entry.aborted = true;
              break;
            }
          }
        }
      } finally {
        entry.reader = null;
        if (entry.aborted || closed) {
          void reader.cancel().catch(() => {});
        } else {
          safeSend(encodeDataFrame(FRAME_EOF, msg.id));
        }
        try {
          reader.releaseLock();
        } catch {}
      }
    } catch (err) {
      if (!entry.aborted && !closed) {
        const errMsg: HelperErrMsg = {
          t: "err",
          id: msg.id,
          message: err instanceof Error ? err.message : String(err),
        };
        safeSend(JSON.stringify(errMsg));
      }
    } finally {
      active.delete(msg.id);
    }
  };

  const cleanupAll = (): void => {
    if (closed) return;
    closed = true;
    pendingBodies.clear();
    for (const entry of active.values()) {
      entry.aborted = true;
      try {
        entry.ac.abort();
      } catch {}
      void entry.reader?.cancel().catch(() => {});
    }
    active.clear();
  };

  server.addEventListener("message", (ev) => {
    if (closed) return;
    if (typeof ev.data === "string") {
      let msg: ClientToHelperMsg;
      try {
        msg = JSON.parse(ev.data) as ClientToHelperMsg;
      } catch {
        return;
      }
      if (msg.t === "abort") {
        pendingBodies.delete(msg.id);
        const entry = active.get(msg.id);
        if (entry) {
          entry.aborted = true;
          try {
            entry.ac.abort();
          } catch {}
          void entry.reader?.cancel().catch(() => {});
        }
        return;
      }
      if (msg.t === "req") {
        if (msg.hasBody) {
          pendingBodies.set(msg.id, { msg, chunks: [], bytes: 0 });
        } else {
          void runFetch(msg, null);
        }
      }
      return;
    }

    if (ev.data instanceof ArrayBuffer || ArrayBuffer.isView(ev.data)) {
      const frame = decodeDataFrame(ev.data);
      if (!frame) return;
      const pending = pendingBodies.get(frame.id);
      if (!pending) return;
      if (frame.kind === FRAME_CHUNK) {
        pending.bytes += frame.payload.byteLength;
        if (pending.bytes > MAX_REQUEST_BODY_BYTES) {
          pendingBodies.delete(frame.id);
          const errMsg: HelperErrMsg = {
            t: "err",
            id: frame.id,
            message: "request body exceeded helper limit",
          };
          safeSend(JSON.stringify(errMsg));
          return;
        }
        pending.chunks.push(frame.payload.slice());
      } else if (frame.kind === FRAME_EOF) {
        pendingBodies.delete(frame.id);
        void runFetch(pending.msg, concatChunks(pending.chunks));
      }
    }
  });

  const wsLifetime = new Promise<void>((resolve) => {
    server.addEventListener("close", () => {
      cleanupAll();
      resolve();
    });
    server.addEventListener("error", () => {
      cleanupAll();
      resolve();
    });
  });
  ctx.waitUntil(wsLifetime);

  return new Response(null, { status: 101, webSocket: client });
}

interface PendingClientReq {
  id: number;
  request: Request;
  bodyBytes: Uint8Array | null;
  canRetry: boolean;
  headersReceived: boolean;
  aborted: boolean;
  resolveHeaders: (resp: Response) => void;
  rejectHeaders: (err: unknown) => void;
  controller: ReadableStreamDefaultController<Uint8Array> | null;
  onAbort: (() => void) | null;
}

interface HelperConn {
  id: number;
  ws: WebSocket;
  waitingHeaders: number;
  active: Map<number, PendingClientReq>;
  alive: boolean;
}

interface QueuedWaiter {
  request: Request;
  bodyBytes: Uint8Array | null;
  resolve: (resp: Response) => void;
  reject: (err: unknown) => void;
  onAbort: (() => void) | null;
}

// Creates a session-scoped pool of reusable FL helper WebSocket invocations, or undefined when off.
export function createFlEgressPool(
  sessionRequest: Request,
  env: EgressPoolEnv,
  opts?: {
    helperUrl?: string;
    connectFetch?: (url: string, init: RequestInit) => Promise<Response>;
    directFetch?: (request: Request) => Promise<Response>;
  },
): FlEgressPool | undefined {
  const token = env.KITESURF_EGRESS_HELPER_TOKEN?.trim() ?? "";
  if (!token) return undefined;
  // Never spawn a pool from inside a helper invocation.
  if (sessionRequest.headers.get(EGRESS_HOP_HEADER) === "1") return undefined;

  let helperUrl = opts?.helperUrl;
  if (!helperUrl) {
    try {
      const origin = new URL(sessionRequest.url).origin;
      if (!origin || origin === "null") return undefined;
      helperUrl = `${origin}${EGRESS_HELPER_PATH}`;
    } catch {
      return undefined;
    }
  }

  const poolSize = parsePoolSize(env.KITESURF_EGRESS_POOL_SIZE);
  const connectFetch = opts?.connectFetch ?? ((url, init) => fetch(url, init));
  const directFetch = opts?.directFetch ?? ((req) => fetch(req));

  const authHeaders: Array<[string, string]> = [];
  for (const name of ACCESS_AUTH_HEADERS) {
    const val = sessionRequest.headers.get(name);
    if (val) authHeaders.push([name, val]);
  }

  const helpers: HelperConn[] = [];
  const waiters: QueuedWaiter[] = [];
  let nextReqId = 1;
  let nextHelperId = 1;
  let connecting = 0;
  let directWaiting = 0;
  let totalHelperWaiting = 0;
  let helpersOpened = 0;
  let helperReqs = 0;
  let directReqs = 0;
  let peakWaiting = 0;
  let peakHelperWaiting = 0;
  let connectFailures = 0;
  let consecutiveFailures = 0;
  let degraded = false;
  let closed = false;

  const updatePeaks = (): void => {
    const total = totalHelperWaiting + directWaiting;
    if (total > peakWaiting) peakWaiting = total;
    if (totalHelperWaiting > peakHelperWaiting) peakHelperWaiting = totalHelperWaiting;
  };

  const pickHelper = (): HelperConn | null => {
    let best: HelperConn | null = null;
    for (const h of helpers) {
      if (!h.alive || h.waitingHeaders >= SLOTS_PER_HELPER) continue;
      if (
        !best ||
        h.waitingHeaders < best.waitingHeaders ||
        (h.waitingHeaders === best.waitingHeaders && h.active.size < best.active.size)
      ) {
        best = h;
      }
    }
    return best;
  };

  const cleanupSignal = (entry: PendingClientReq): void => {
    if (entry.onAbort && entry.request.signal) {
      entry.request.signal.removeEventListener("abort", entry.onAbort);
      entry.onAbort = null;
    }
  };

  const runDirect = async (
    request: Request,
    bodyBytes: Uint8Array | null,
  ): Promise<Response> => {
    directReqs++;
    directWaiting++;
    updatePeaks();
    try {
      const req =
        bodyBytes !== null
          ? new Request(request.url, {
              method: request.method,
              headers: request.headers,
              body: bodyBytes,
              redirect: request.redirect,
              signal: request.signal,
            })
          : request;
      return await directFetch(req);
    } finally {
      directWaiting = Math.max(0, directWaiting - 1);
      pumpWaiters();
    }
  };

  const dispatchOnHelper = (
    helper: HelperConn,
    request: Request,
    bodyBytes: Uint8Array | null,
    canRetry: boolean,
  ): Promise<Response> => {
    const id = nextReqId++;
    helperReqs++;
    helper.waitingHeaders++;
    totalHelperWaiting++;
    updatePeaks();

    return new Promise<Response>((resolveHeaders, rejectHeaders) => {
      const entry: PendingClientReq = {
        id,
        request,
        bodyBytes,
        canRetry,
        headersReceived: false,
        aborted: false,
        resolveHeaders,
        rejectHeaders,
        controller: null,
        onAbort: null,
      };

      const sendAbort = (): void => {
        if (!helper.alive) return;
        const msg: HelperAbortMsg = { t: "abort", id };
        try {
          helper.ws.send(JSON.stringify(msg));
        } catch {}
      };

      if (request.signal) {
        const onAbort = (): void => {
          if (entry.aborted) return;
          entry.aborted = true;
          cleanupSignal(entry);
          sendAbort();
          const err = abortReason(request.signal);
          if (!entry.headersReceived) {
            entry.headersReceived = true;
            helper.waitingHeaders = Math.max(0, helper.waitingHeaders - 1);
            totalHelperWaiting = Math.max(0, totalHelperWaiting - 1);
            helper.active.delete(id);
            rejectHeaders(err);
            pumpWaiters();
          } else {
            helper.active.delete(id);
            try {
              entry.controller?.error(err);
            } catch {}
            entry.controller = null;
          }
        };
        entry.onAbort = onAbort;
        request.signal.addEventListener("abort", onAbort, { once: true });
      }

      helper.active.set(id, entry);

      const reqHeaders: Array<[string, string]> = [];
      request.headers.forEach((v, k) => reqHeaders.push([k, v]));
      const redirect: "follow" | "error" | "manual" =
        request.redirect === "follow" || request.redirect === "error"
          ? request.redirect
          : "manual";
      const reqMsg: HelperReqMsg = {
        t: "req",
        id,
        url: request.url,
        method: request.method,
        headers: reqHeaders,
        redirect,
        hasBody: bodyBytes !== null && bodyBytes.byteLength > 0,
      };

      try {
        helper.ws.send(JSON.stringify(reqMsg));
        if (bodyBytes && bodyBytes.byteLength > 0) {
          sendBodyFrames(helper.ws, id, bodyBytes);
        }
      } catch (err) {
        helper.active.delete(id);
        cleanupSignal(entry);
        if (!entry.headersReceived) {
          entry.headersReceived = true;
          helper.waitingHeaders = Math.max(0, helper.waitingHeaders - 1);
          totalHelperWaiting = Math.max(0, totalHelperWaiting - 1);
        }
        retireHelper(helper);
        if (canRetry && !entry.aborted) {
          void runDirect(request, bodyBytes).then(resolveHeaders, rejectHeaders);
        } else {
          rejectHeaders(err);
        }
        pumpWaiters();
      }
    });
  };

  const retireHelper = (helper: HelperConn): void => {
    if (!helper.alive) return;
    helper.alive = false;
    const idx = helpers.indexOf(helper);
    if (idx !== -1) helpers.splice(idx, 1);
    try {
      helper.ws.close(1011, "helper retired");
    } catch {}

    const entries = [...helper.active.values()];
    helper.active.clear();
    totalHelperWaiting = Math.max(0, totalHelperWaiting - helper.waitingHeaders);
    helper.waitingHeaders = 0;

    for (const entry of entries) {
      cleanupSignal(entry);
      if (entry.aborted) continue;
      if (!entry.headersReceived) {
        entry.headersReceived = true;
        if (entry.canRetry && !closed) {
          void runDirect(entry.request, entry.bodyBytes).then(
            entry.resolveHeaders,
            entry.rejectHeaders,
          );
        } else {
          entry.rejectHeaders(new TypeError("kitesurf: egress helper connection closed"));
        }
      } else {
        try {
          entry.controller?.error(new TypeError("kitesurf: egress helper stream closed"));
        } catch {}
        entry.controller = null;
      }
    }
    pumpWaiters();
  };

  const handleHelperMessage = (helper: HelperConn, data: unknown): void => {
    if (typeof data === "string") {
      let msg: HelperToClientMsg;
      try {
        msg = JSON.parse(data) as HelperToClientMsg;
      } catch {
        return;
      }
      const entry = helper.active.get(msg.id);
      if (!entry) return;

      if (msg.t === "err") {
        cleanupSignal(entry);
        helper.active.delete(msg.id);
        const err = new TypeError(msg.message || "kitesurf: egress helper fetch failed");
        if (!entry.headersReceived) {
          entry.headersReceived = true;
          helper.waitingHeaders = Math.max(0, helper.waitingHeaders - 1);
          totalHelperWaiting = Math.max(0, totalHelperWaiting - 1);
          entry.rejectHeaders(err);
          pumpWaiters();
        } else {
          try {
            entry.controller?.error(err);
          } catch {}
          entry.controller = null;
        }
        return;
      }

      if (msg.t === "res") {
        if (!entry.headersReceived) {
          entry.headersReceived = true;
          helper.waitingHeaders = Math.max(0, helper.waitingHeaders - 1);
          totalHelperWaiting = Math.max(0, totalHelperWaiting - 1);
          pumpWaiters();
        }
        const headers = new Headers();
        for (const [k, v] of msg.headers) {
          try {
            headers.append(k, v);
          } catch {}
        }
        if (!msg.hasBody || NULL_BODY_STATUS.has(msg.status)) {
          cleanupSignal(entry);
          helper.active.delete(msg.id);
          entry.resolveHeaders(
            new Response(null, { status: msg.status, statusText: msg.statusText, headers }),
          );
          return;
        }
        const stream = new ReadableStream<Uint8Array>({
          start(controller) {
            entry.controller = controller;
          },
          cancel() {
            entry.aborted = true;
            entry.controller = null;
            cleanupSignal(entry);
            helper.active.delete(msg.id);
            if (helper.alive) {
              const abortMsg: HelperAbortMsg = { t: "abort", id: msg.id };
              try {
                helper.ws.send(JSON.stringify(abortMsg));
              } catch {}
            }
          },
        });
        entry.resolveHeaders(
          new Response(stream, { status: msg.status, statusText: msg.statusText, headers }),
        );
      }
      return;
    }

    if (data instanceof ArrayBuffer || ArrayBuffer.isView(data)) {
      const frame = decodeDataFrame(data);
      if (!frame) return;
      const entry = helper.active.get(frame.id);
      if (!entry || !entry.controller) return;
      if (frame.kind === FRAME_CHUNK) {
        if (frame.payload.byteLength > 0) {
          try {
            entry.controller.enqueue(frame.payload.slice());
          } catch {}
        }
      } else if (frame.kind === FRAME_EOF) {
        const ctrl = entry.controller;
        entry.controller = null;
        cleanupSignal(entry);
        helper.active.delete(frame.id);
        try {
          ctrl.close();
        } catch {}
      }
    }
  };

  const spawnHelper = async (): Promise<void> => {
    if (closed || degraded) return;
    if (helpers.length + connecting >= poolSize) return;
    if (connecting >= MAX_CONCURRENT_CONNECTS) return;
    connecting++;
    const helperId = nextHelperId++;
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(), CONNECT_TIMEOUT_MS);
    try {
      const headers = new Headers();
      headers.set("Upgrade", "websocket");
      headers.set(EGRESS_TOKEN_HEADER, token);
      headers.set(EGRESS_HOP_HEADER, "1");
      for (const [k, v] of authHeaders) headers.set(k, v);
      const resp = await connectFetch(helperUrl, {
        method: "GET",
        headers,
        redirect: "manual",
        signal: ac.signal,
      });
      clearTimeout(timer);
      if (closed) {
        try {
          resp.webSocket?.close(1000, "session closed");
        } catch {}
        void resp.body?.cancel().catch(() => {});
        return;
      }
      if (resp.status !== 101 || !resp.webSocket) {
        void resp.body?.cancel().catch(() => {});
        throw new Error(`status=${resp.status}`);
      }
      const ws = resp.webSocket;
      ws.accept();
      try {
        (ws as WebSocket & { binaryType?: string }).binaryType = "arraybuffer";
      } catch {}
      const helper: HelperConn = {
        id: helperId,
        ws,
        waitingHeaders: 0,
        active: new Map(),
        alive: true,
      };
      ws.addEventListener("message", (ev) => handleHelperMessage(helper, ev.data));
      ws.addEventListener("close", () => retireHelper(helper));
      ws.addEventListener("error", () => retireHelper(helper));
      helpers.push(helper);
      helpersOpened++;
      consecutiveFailures = 0;
      if (helpersOpened === 1 || helpersOpened === poolSize) {
        console.log(
          `[ks-egress-pool] helper ready open=${helpers.length}/${poolSize} url=${helperUrl}`,
        );
      }
    } catch (err) {
      clearTimeout(timer);
      connectFailures++;
      consecutiveFailures++;
      if (consecutiveFailures === 1 || consecutiveFailures === MAX_CONSECUTIVE_FAILURES) {
        console.warn(
          `[ks-egress-pool] helper connect failed (${consecutiveFailures}/${MAX_CONSECUTIVE_FAILURES}): ` +
            `${err instanceof Error ? err.message : String(err)}`,
        );
      }
      if (consecutiveFailures >= MAX_CONSECUTIVE_FAILURES && helpers.length === 0) {
        degraded = true;
      }
    } finally {
      connecting = Math.max(0, connecting - 1);
      pumpWaiters();
      maybeGrowPool();
    }
  };

  const maybeGrowPool = (): void => {
    if (closed || degraded) return;
    const neededHelpers = Math.min(
      poolSize,
      Math.max(
        INITIAL_WARM_HELPERS,
        Math.ceil((totalHelperWaiting + waiters.length + 2) / SLOTS_PER_HELPER),
      ),
    );
    while (helpers.length + connecting < neededHelpers && connecting < MAX_CONCURRENT_CONNECTS) {
      void spawnHelper();
    }
  };

  const pumpWaiters = (): void => {
    while (waiters.length > 0) {
      if (closed) {
        const w = waiters.shift()!;
        if (w.onAbort && w.request.signal) w.request.signal.removeEventListener("abort", w.onAbort);
        w.reject(new TypeError("kitesurf: egress pool closed"));
        continue;
      }
      if (degraded) {
        const w = waiters.shift()!;
        if (w.onAbort && w.request.signal) w.request.signal.removeEventListener("abort", w.onAbort);
        void runDirect(w.request, w.bodyBytes).then(w.resolve, w.reject);
        continue;
      }
      const helper = pickHelper();
      if (helper) {
        const w = waiters.shift()!;
        if (w.onAbort && w.request.signal) w.request.signal.removeEventListener("abort", w.onAbort);
        const canRetry = w.request.method === "GET" || w.request.method === "HEAD";
        void dispatchOnHelper(helper, w.request, w.bodyBytes, canRetry).then(w.resolve, w.reject);
        continue;
      }
      if (directWaiting < MAX_DIRECT_WAITING && helpers.length === 0) {
        const w = waiters.shift()!;
        if (w.onAbort && w.request.signal) w.request.signal.removeEventListener("abort", w.onAbort);
        void runDirect(w.request, w.bodyBytes).then(w.resolve, w.reject);
        continue;
      }
      break;
    }
  };

  // Pre-warm initial helpers in the background so the first subresource burst finds them open.
  maybeGrowPool();

  return {
    async fetch(request: Request): Promise<Response> {
      if (
        closed ||
        degraded ||
        request.headers.get("upgrade")?.toLowerCase() === "websocket"
      ) {
        directReqs++;
        return directFetch(request);
      }
      if (request.signal?.aborted) {
        throw abortReason(request.signal);
      }

      let bodyBytes: Uint8Array | null = null;
      if (request.method !== "GET" && request.method !== "HEAD" && request.body !== null) {
        const cl = Number.parseInt(request.headers.get("content-length") ?? "", 10);
        if (Number.isFinite(cl) && cl > MAX_REQUEST_BODY_BYTES) {
          directReqs++;
          return directFetch(request);
        }
        const buf = new Uint8Array(await request.arrayBuffer());
        if (buf.byteLength > MAX_REQUEST_BODY_BYTES) {
          return runDirect(request, buf);
        }
        bodyBytes = buf;
      }

      const helper = pickHelper();
      maybeGrowPool();
      if (helper) {
        const canRetry = request.method === "GET" || request.method === "HEAD";
        return dispatchOnHelper(helper, request, bodyBytes, canRetry);
      }
      // Keep direct cold-start latency at 0 ms while the initial helpers finish connecting.
      if (directWaiting < MAX_DIRECT_WAITING) {
        return runDirect(request, bodyBytes);
      }

      return new Promise<Response>((resolve, reject) => {
        const waiter: QueuedWaiter = { request, bodyBytes, resolve, reject, onAbort: null };
        if (request.signal) {
          const onAbort = (): void => {
            const idx = waiters.indexOf(waiter);
            if (idx !== -1) waiters.splice(idx, 1);
            reject(abortReason(request.signal));
          };
          waiter.onAbort = onAbort;
          request.signal.addEventListener("abort", onAbort, { once: true });
        }
        waiters.push(waiter);
        maybeGrowPool();
      });
    },

    close(): void {
      if (closed) return;
      closed = true;
      console.log(
        `[ks-egress-pool] closed helpersOpened=${helpersOpened} helperReqs=${helperReqs} ` +
          `directReqs=${directReqs} peakWaiting=${peakWaiting} ` +
          `peakHelperWaiting=${peakHelperWaiting} failures=${connectFailures} degraded=${degraded}`,
      );
      while (waiters.length > 0) {
        const w = waiters.shift()!;
        if (w.onAbort && w.request.signal) w.request.signal.removeEventListener("abort", w.onAbort);
        w.reject(new TypeError("kitesurf: egress pool closed"));
      }
      for (const h of [...helpers]) {
        retireHelper(h);
      }
    },

    stats(): FlEgressPoolStats {
      return {
        poolSize,
        helpersOpen: helpers.length,
        helpersOpened,
        helperReqs,
        directReqs,
        peakWaiting,
        peakHelperWaiting,
        connectFailures,
        degraded,
      };
    },
  };
}
