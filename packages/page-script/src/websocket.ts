// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs the page WebSocket facade over workerd's WebSocket-upgrade fetch.

import { ksGlobal, ksGlobalByKey, shimEventCtor, state } from "./state.ts";
import { markTrustedWebSocketUpgrade } from "./fetch-shim.ts";
import { isBadPort } from "./http-shared.ts";

type AnyFn = (...args: unknown[]) => unknown;

const CONNECTING = 0;
const OPEN = 1;
const CLOSING = 2;
const CLOSED = 3;
const WEBSOCKET_NORMAL_CLOSURE_CODE = 1000;
const WEBSOCKET_ABNORMAL_CLOSURE_CODE = 1006;
const MAX_CLOSE_REASON_BYTES = 123;
// RFC 9110 tchar / RFC 6455 subprotocol token.
const PROTOCOL_TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

function toDomString(value: unknown): string {
  if (typeof value === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return String(value);
}

const REPLACEMENT_CHARACTER = "\uFFFD";
const UNPAIRED_SURROGATE =
  /[\uD800-\uDBFF](?![\uDC00-\uDFFF])|(?<![\uD800-\uDBFF])[\uDC00-\uDFFF]/g;

function toUsvString(value: unknown): string {
  return toDomString(value).replace(UNPAIRED_SURROGATE, REPLACEMENT_CHARACTER);
}

function trimHttpWhitespace(value: string): string {
  return value.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, "");
}

// HTML [LegacyTreatNonObjectAsNull]: retain objects, drop every other primitive.
function toEventHandlerValue(value: unknown): object | null {
  if (typeof value === "function") return value;
  if (typeof value === "object" && value !== null) return value;
  return null;
}

const nativeTextEncoder = new TextEncoder();
const NativeAbortController = AbortController;
const nativeSetTimeout = setTimeout;

interface BlobLike {
  readonly size: number;
  arrayBuffer(): Promise<ArrayBuffer>;
}

function isBlobLike(value: unknown): value is BlobLike {
  return (
    value !== null &&
    typeof value === "object" &&
    typeof Reflect.get(value, "arrayBuffer") === "function" &&
    typeof Reflect.get(value, "size") === "number"
  );
}

function mkEvent(type: string, fields: Record<string, unknown>): any {
  let ev: any;
  try {
    ev = new (shimEventCtor("Event"))(type);
  } catch {
    ev = { type };
  }
  for (const [k, v] of Object.entries(fields)) {
    try {
      ev[k] = v;
    } catch {}
  }
  return ev;
}

function domException(message: string, name: string): Error {
  return new ksGlobal.DOMException(message, name);
}

function normalizeProtocols(protocols: unknown): string[] {
  if (protocols === undefined) return [];
  if (typeof protocols === "string") return [protocols];
  if (protocols !== null && (typeof protocols === "object" || typeof protocols === "function")) {
    const iterator: unknown = Reflect.get(protocols, Symbol.iterator);
    if (typeof iterator === "function") {
      return Array.from(protocols as Iterable<unknown>, (value) => toDomString(value));
    }
  }
  return [toDomString(protocols)];
}

function validateProtocols(protocolList: string[]): void {
  const seen = new Set<string>();
  for (const protocol of protocolList) {
    if (!PROTOCOL_TOKEN_PATTERN.test(protocol)) {
      throw domException(
        `Failed to construct 'WebSocket': The subprotocol '${protocol}' is invalid.`,
        "SyntaxError",
      );
    }
    if (seen.has(protocol)) {
      throw domException(
        `Failed to construct 'WebSocket': The subprotocol '${protocol}' is duplicated.`,
        "SyntaxError",
      );
    }
    seen.add(protocol);
  }
}

function validateCloseCode(code: unknown): number | undefined {
  if (code === undefined) return undefined;
  const num = Number(code);
  let closeCode: number;
  if (Number.isNaN(num) || num <= 0) closeCode = 0;
  else if (num >= 65535) closeCode = 65535;
  else {
    const fl = Math.floor(num);
    const frac = num - fl;
    closeCode = frac > 0.5 ? fl + 1 : frac < 0.5 ? fl : fl % 2 === 0 ? fl : fl + 1;
  }
  if (closeCode !== WEBSOCKET_NORMAL_CLOSURE_CODE && (closeCode < 3000 || closeCode > 4999)) {
    throw domException(
      `Failed to execute 'close' on 'WebSocket': The close code must be either 1000, or between 3000 and 4999. ${closeCode} is neither.`,
      "InvalidAccessError",
    );
  }
  return closeCode;
}

function validateCloseReason(reason: unknown): string {
  if (reason === undefined) return "";
  const closeReason = toUsvString(reason);
  if (nativeTextEncoder.encode(closeReason).byteLength > MAX_CLOSE_REASON_BYTES) {
    throw domException(
      "Failed to execute 'close' on 'WebSocket': The close reason must not be greater than 123 UTF-8 bytes.",
      "SyntaxError",
    );
  }
  return closeReason;
}

function responseHeader(resp: Response | null | undefined, name: string): string {
  try {
    const headers = resp?.headers;
    const get = headers?.get;
    if (typeof get !== "function") return "";
    const value: unknown = Reflect.apply(get, headers, [name]);
    return value === null || value === undefined ? "" : String(value);
  } catch {
    return "";
  }
}

export function installWebSocketFacade(): void {
  class KsWebSocket {
    static CONNECTING = CONNECTING;
    static OPEN = OPEN;
    static CLOSING = CLOSING;
    static CLOSED = CLOSED;

    readyState = CONNECTING;
    private _origin = "";
    _binaryType = "blob";
    bufferedAmount = 0;
    extensions = "";
    protocol = "";
    url: string;

    private _handlers = new Map<string, unknown>();
    private _listeners = new Map<string, Set<AnyFn>>();
    private _socket: WebSocket | null = null;
    private _closeRequested: { code?: number; reason?: string } | null = null;
    private _settled = false;
    private _abort: AbortController | null = null;

    constructor(url: unknown, protocols?: unknown) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'WebSocket': 1 argument required, but only 0 present.",
        );
      }
      const raw = toDomString(url);
      let base: string | undefined;
      try {
        base = ksGlobal.document?.baseURI;
      } catch {}
      let parsed: URL;
      try {
        parsed = new URL(raw, base);
      } catch {
        throw domException(
          `Failed to construct 'WebSocket': The URL '${raw}' is invalid.`,
          "SyntaxError",
        );
      }
      if (parsed.hash !== "" || parsed.href.includes("#")) {
        throw domException(
          "Failed to construct 'WebSocket': The URL contains a fragment identifier.",
          "SyntaxError",
        );
      }
      if (parsed.protocol === "http:") parsed.protocol = "ws:";
      else if (parsed.protocol === "https:") parsed.protocol = "wss:";
      else if (parsed.protocol !== "ws:" && parsed.protocol !== "wss:") {
        throw domException(
          `Failed to construct 'WebSocket': The URL's scheme must be either 'ws' or 'wss'. '${parsed.protocol}' is not allowed.`,
          "SyntaxError",
        );
      }
      const protocolList = normalizeProtocols(protocols);
      validateProtocols(protocolList);
      this.url = parsed.href;
      this._origin = parsed.origin || `${parsed.protocol}//${parsed.host}`;
      if (isBadPort(parsed)) {
        this._scheduleBlockedPortFailure();
        return;
      }
      const fetchUrl =
        (parsed.protocol === "wss:" ? "https:" : "http:") + this.url.slice(parsed.protocol.length);
      void this._connect(fetchUrl, protocolList);
    }

    get binaryType(): string {
      return this._binaryType;
    }

    set binaryType(value: unknown) {
      const next = toDomString(value);
      if (next === "blob" || next === "arraybuffer") this._binaryType = next;
    }

    get onopen(): unknown {
      return this._handlers.get("open") ?? null;
    }

    set onopen(value: unknown) {
      this._handlers.set("open", toEventHandlerValue(value));
    }

    get onmessage(): unknown {
      return this._handlers.get("message") ?? null;
    }

    set onmessage(value: unknown) {
      this._handlers.set("message", toEventHandlerValue(value));
    }

    get onerror(): unknown {
      return this._handlers.get("error") ?? null;
    }

    set onerror(value: unknown) {
      this._handlers.set("error", toEventHandlerValue(value));
    }

    get onclose(): unknown {
      return this._handlers.get("close") ?? null;
    }

    set onclose(value: unknown) {
      this._handlers.set("close", toEventHandlerValue(value));
    }

    private _scheduleBlockedPortFailure(): void {
      nativeSetTimeout(() => {
        if (this._settled) return;
        if (this._closeRequested) {
          this._finishClose(WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
          return;
        }
        this._fail("WebSocket connection failed: port is blocked");
      }, 0);
    }

    private async _connect(fetchUrl: string, protocolList: string[]): Promise<void> {
      const abortController = new NativeAbortController();
      this._abort = abortController;
      try {
        const headers: Record<string, string> = { Upgrade: "websocket" };
        if (protocolList.length > 0) headers["Sec-WebSocket-Protocol"] = protocolList.join(", ");
        // The facade's handshake needs the two headers the fetch shim strips from page requests.
        const init = markTrustedWebSocketUpgrade({ headers, signal: abortController.signal });
        const resp: Response | null | undefined = await (ksGlobal.fetch as typeof globalThis.fetch)(
          fetchUrl,
          init,
        );
        this._abort = null;
        if (this._closeRequested) {
          this._closeRejectedSocket(resp?.webSocket ?? null);
          this._finishClose(WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
          return;
        }
        const socket = resp?.webSocket ?? null;
        if (!socket) {
          this._fail("WebSocket upgrade failed: HTTP " + String(resp?.status ?? "?"));
          return;
        }
        if (!this._acceptProtocol(resp, socket, protocolList)) return;
        this.extensions = responseHeader(resp, "sec-websocket-extensions");
        socket.accept();
        this._socket = socket;
        this._attachSocket(socket);
        this.readyState = OPEN;
        this._emit("open", mkEvent("open", {}));
      } catch (err) {
        this._abort = null;
        if (this._closeRequested) {
          this._finishClose(WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
          return;
        }
        this._fail(
          "WebSocket connect failed: " + ((err as { message?: unknown })?.message ?? String(err)),
        );
      }
    }

    private _acceptProtocol(
      resp: Response | null | undefined,
      socket: WebSocket,
      protocolList: string[],
    ): boolean {
      const negotiated = trimHttpWhitespace(responseHeader(resp, "sec-websocket-protocol"));
      if (negotiated.includes(",")) {
        this._closeRejectedSocket(socket);
        this._fail("WebSocket handshake selected multiple subprotocols");
        return false;
      }
      if (protocolList.length === 0) {
        if (negotiated === "") return true;
        this._closeRejectedSocket(socket);
        this._fail("WebSocket handshake selected an unrequested subprotocol");
        return false;
      }
      if (negotiated !== "" && protocolList.includes(negotiated)) {
        this.protocol = negotiated;
        return true;
      }
      this._closeRejectedSocket(socket);
      this._fail("WebSocket handshake selected no requested subprotocol");
      return false;
    }

    private _attachSocket(socket: WebSocket): void {
      socket.addEventListener("message", (ev) => {
        void this._deliver(ev?.data);
      });
      socket.addEventListener("close", (ev) => {
        this._finishClose(
          typeof ev?.code === "number" ? ev.code : 1005,
          String(ev?.reason ?? ""),
          ev?.wasClean !== false,
        );
      });
      socket.addEventListener("error", () => {
        if (!this._settled) this._emit("error", mkEvent("error", {}));
      });
    }

    private async _deliver(raw: unknown): Promise<void> {
      if (this._settled) return;
      let data = raw;
      if (typeof raw !== "string") {
        if (this._binaryType === "arraybuffer") {
          if (isBlobLike(raw)) data = await raw.arrayBuffer();
          else if (ArrayBuffer.isView(raw)) {
            data = new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength).slice().buffer;
          }
        } else if (raw instanceof ArrayBuffer) {
          const BlobConstructor = ksGlobal.Blob;
          data = typeof BlobConstructor === "function" ? new BlobConstructor([raw]) : raw;
        } else if (ArrayBuffer.isView(raw)) {
          const bytes = new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength).slice();
          const BlobConstructor = ksGlobal.Blob;
          data = typeof BlobConstructor === "function" ? new BlobConstructor([bytes]) : bytes;
        }
      }
      if (this._settled) return;
      this._emit("message", mkEvent("message", { data, origin: this._origin }));
    }

    private _closeRejectedSocket(socket: WebSocket | null): void {
      if (!socket) return;
      try {
        socket.accept();
      } catch {}
      try {
        socket.close(WEBSOCKET_NORMAL_CLOSURE_CODE, "");
      } catch {}
    }

    private _fail(message: string): void {
      if (this._settled) return;
      try {
        console.warn("[kitesurf] " + message);
      } catch {}
      this._emit("error", mkEvent("error", { message }));
      this._finishClose(WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
    }

    private _finishClose(code: number, reason: string, wasClean: boolean): void {
      if (this._settled) return;
      this._settled = true;
      this.readyState = CLOSED;
      this._abort = null;
      this._emit("close", mkEvent("close", { code, reason, wasClean }));
    }

    private _emit(type: string, event: any): void {
      if (state.scriptExecutionDisabled) return;
      try {
        event.target = event.currentTarget = this;
      } catch {}
      const handler = this._handlers.get(type);
      if (typeof handler === "function") {
        try {
          handler.call(this, event);
        } catch (error) {
          try {
            console.error("[kitesurf] WebSocket on" + type + " threw:", error);
          } catch {}
        }
      }
      const listeners = this._listeners.get(type);
      if (listeners) {
        for (const listener of Array.from(listeners)) {
          try {
            listener.call(this, event);
          } catch (error) {
            try {
              console.error("[kitesurf] WebSocket listener threw:", error);
            } catch {}
          }
        }
      }
    }

    addEventListener(type: string, listener: AnyFn): void {
      if (typeof listener !== "function") return;
      let listeners = this._listeners.get(String(type));
      if (!listeners) {
        listeners = new Set();
        this._listeners.set(String(type), listeners);
      }
      listeners.add(listener);
    }

    removeEventListener(type: string, listener: AnyFn): void {
      this._listeners.get(String(type))?.delete(listener);
    }

    dispatchEvent(event: any): boolean {
      this._emit(String(event?.type ?? ""), event);
      return true;
    }

    send(data: unknown): void {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'send' on 'WebSocket': 1 argument required, but only 0 present.",
        );
      }
      if (this.readyState === CONNECTING) {
        throw domException(
          "Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.",
          "InvalidStateError",
        );
      }
      let payload: unknown;
      let byteLength: number;
      if (data instanceof ArrayBuffer) {
        payload = new Uint8Array(data).slice();
        byteLength = data.byteLength;
      } else if (ArrayBuffer.isView(data)) {
        payload = new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice();
        byteLength = data.byteLength;
      } else if (isBlobLike(data)) {
        payload = data;
        byteLength = data.size;
      } else {
        const text = toUsvString(data);
        payload = text;
        byteLength = nativeTextEncoder.encode(text).byteLength;
      }
      this.bufferedAmount += byteLength;
      nativeSetTimeout(() => {
        this.bufferedAmount = Math.max(0, this.bufferedAmount - byteLength);
      }, 0);
      if (this.readyState !== OPEN || !this._socket) return;
      const socket = this._socket;
      if (isBlobLike(payload)) {
        void payload.arrayBuffer().then((buffer) => {
          try {
            socket.send(buffer);
          } catch (e) {
            try {
              console.warn("[kitesurf] WebSocket.send failed:", e);
            } catch {}
          }
        });
        return;
      }
      try {
        socket.send(payload as Parameters<WebSocket["send"]>[0]);
      } catch (e) {
        try {
          console.warn("[kitesurf] WebSocket.send failed:", e);
        } catch {}
      }
    }

    close(code?: unknown, reason?: unknown): void {
      const closeCode = validateCloseCode(code);
      const closeReason = validateCloseReason(reason);
      if (this.readyState === CLOSED || this.readyState === CLOSING) return;
      if (this.readyState === CONNECTING || !this._socket) {
        this._closeRequested = { code: closeCode, reason: closeReason };
        this.readyState = CLOSING;
        try {
          this._abort?.abort();
        } catch {}
        return;
      }
      this.readyState = CLOSING;
      try {
        if (closeCode === undefined && closeReason === "") this._socket.close();
        else this._socket.close(closeCode ?? WEBSOCKET_NORMAL_CLOSURE_CODE, closeReason);
      } catch {
        this._finishClose(WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
      }
    }
  }

  for (const [k, v] of Object.entries({ CONNECTING, OPEN, CLOSING, CLOSED })) {
    (KsWebSocket.prototype as any)[k] = v;
  }
  try {
    Object.defineProperty(KsWebSocket, "name", { value: "WebSocket" });
  } catch {}
  // Through the untyped view: the page's WebSocket has no workerd-only READY_STATE_* statics, so
  // it isn't `typeof WebSocket`.
  ksGlobalByKey.WebSocket = KsWebSocket;
}
