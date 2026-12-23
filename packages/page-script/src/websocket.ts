// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs the page WebSocket facade over workerd's WebSocket-upgrade fetch.

import { ksGlobal, ksGlobalByKey, shimEventCtor, state } from "./state.ts";
import { markTrustedWebSocketUpgrade } from "./fetch-shim.ts";

const CONNECTING = 0;
const OPEN = 1;
const CLOSING = 2;
const CLOSED = 3;
const WEBSOCKET_NORMAL_CLOSURE_CODE = 1000;
const WEBSOCKET_NO_STATUS_RECEIVED_CODE = 1005;
const WEBSOCKET_ABNORMAL_CLOSURE_CODE = 1006;
const MAX_CLOSE_REASON_BYTES = 123;
const MAX_PENDING_SEND_ITEMS = 1024;
const MAX_PENDING_SEND_BYTES = 64 * 1024 * 1024;
// RFC 9110 tchar / RFC 6455 subprotocol token.
const PROTOCOL_TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

// Fetch standard §2.9 "bad port" table: a WebSocket handshake must never target these.
export const WEBSOCKET_BAD_PORTS: ReadonlySet<number> = new Set([
  0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102,
  103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465,
  512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993,
  995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668,
  6669, 6679, 6697, 10080,
]);

const DEFAULT_TLS_PORT = 443;
const DEFAULT_PLAIN_PORT = 80;

export function isBlockedWebSocketPort(url: URL): boolean {
  const port =
    url.port !== ""
      ? Number(url.port)
      : url.protocol === "wss:" || url.protocol === "https:"
        ? DEFAULT_TLS_PORT
        : DEFAULT_PLAIN_PORT;
  return WEBSOCKET_BAD_PORTS.has(port);
}

// WebIDL DOMString conversion throws for Symbols; String(Symbol()) would return "Symbol()".
function toDomString(value: unknown): string {
  if (typeof value === "symbol") throw new TypeError("Cannot convert a Symbol value to a string");
  return String(value);
}

const HIGH_SURROGATE_START = 0xd800;
const HIGH_SURROGATE_END = 0xdbff;
const LOW_SURROGATE_START = 0xdc00;
const LOW_SURROGATE_END = 0xdfff;
const REPLACEMENT_CHARACTER = "\uFFFD";

function isSurrogateCodeUnit(unit: number): boolean {
  return unit >= HIGH_SURROGATE_START && unit <= LOW_SURROGATE_END;
}

// WebIDL USVString conversion: replace unpaired surrogates with U+FFFD.
function toUsvString(value: unknown): string {
  const text = toDomString(value);
  let firstSurrogate = -1;
  for (let index = 0; index < text.length; index++) {
    if (isSurrogateCodeUnit(text.charCodeAt(index))) {
      firstSurrogate = index;
      break;
    }
  }
  // Common ASCII/BMP path: return the original string with zero allocations.
  if (firstSurrogate === -1) return text;
  let result = "";
  let runStart = 0;
  for (let index = 0; index < text.length; index++) {
    const unit = text.charCodeAt(index);
    if (unit >= HIGH_SURROGATE_START && unit <= HIGH_SURROGATE_END) {
      const next = index + 1 < text.length ? text.charCodeAt(index + 1) : 0;
      if (next >= LOW_SURROGATE_START && next <= LOW_SURROGATE_END) {
        index++;
        continue;
      }
      result += text.slice(runStart, index) + REPLACEMENT_CHARACTER;
      runStart = index + 1;
    } else if (unit >= LOW_SURROGATE_START && unit <= LOW_SURROGATE_END) {
      result += text.slice(runStart, index) + REPLACEMENT_CHARACTER;
      runStart = index + 1;
    }
  }
  return result + text.slice(runStart);
}

function isHttpWhitespaceCode(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0d || code === 0x20;
}

function trimHttpWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isHttpWhitespaceCode(value.charCodeAt(start))) start++;
  while (end > start && isHttpWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return value.slice(start, end);
}

// HTML [LegacyTreatNonObjectAsNull]: retain objects, drop every other primitive.
function toEventHandlerValue(value: unknown): object | null {
  if (typeof value === "function") return value;
  if (typeof value === "object" && value !== null) return value;
  return null;
}

// Captured before page code can replace them.
const nativeTextEncoder = new TextEncoder();
const NativeAbortController = AbortController;
const NativeBlob = Blob;
const nativeSetTimeout = setTimeout;
const nativeClearTimeout = clearTimeout;

interface BlobLike {
  readonly size: number;
  arrayBuffer(): Promise<ArrayBuffer>;
}

interface TextSend {
  kind: "text";
  text: string;
  byteLength: number;
}
interface BytesSend {
  kind: "bytes";
  bytes: Uint8Array;
  byteLength: number;
}
interface BlobSend {
  kind: "blob";
  blob: BlobLike;
  byteLength: number;
}
type SendPayload = TextSend | BytesSend | BlobSend;

interface EventHandlerSlot {
  fn: object;
  wrapper: (event: object) => void;
}

interface CloseRequest {
  code: number | undefined;
  reason: string;
}

interface WebSocketState {
  url: string;
  origin: string;
  readyState: number;
  binaryType: "blob" | "arraybuffer";
  bufferedAmount: number;
  extensions: string;
  protocol: string;
  handlers: Map<string, EventHandlerSlot>;
  socket: WebSocket | null;
  closeRequested: CloseRequest | null;
  connectAbort: AbortController | null;
  settled: boolean;
  sendQueue: SendPayload[];
  pendingSendBytes: number;
  draining: boolean;
  delivery: Promise<void>;
  drainTimers: Set<number>;
}

interface CloseEventState {
  wasClean: boolean;
  code: number;
  reason: string;
}

const wsStates = new WeakMap<object, WebSocketState>();
const closeEventStates = new WeakMap<object, CloseEventState>();

// Resolved inside installWebSocketFacade, once the realm's constructors are installed.
type DispatchImpl = (target: object, event: object) => void;
let dispatchEventImpl: DispatchImpl | null = null;
let eventCtor: Function | null = null;
let messageEventCtor: Function | null = null;
let closeEventCtor: Function | null = null;

function logWarn(message: string): void {
  try {
    console.warn("[kitesurf] " + message);
  } catch {}
}

function logError(message: string, error: unknown): void {
  try {
    console.error("[kitesurf] " + message, error);
  } catch {}
}

function describeError(error: unknown): string {
  if (error !== null && typeof error === "object") {
    const message: unknown = Reflect.get(error, "message");
    if (typeof message === "string") return message;
  }
  return String(error);
}

function domException(message: string, name: string): Error {
  return new ksGlobal.DOMException(message, name);
}

function requireState(receiver: unknown): WebSocketState {
  const wsState =
    receiver !== null && typeof receiver === "object" ? wsStates.get(receiver) : undefined;
  if (!wsState) throw new TypeError("Illegal invocation");
  return wsState;
}

function requireCloseEventState(receiver: unknown): CloseEventState {
  const eventState =
    receiver !== null && typeof receiver === "object" ? closeEventStates.get(receiver) : undefined;
  if (!eventState) throw new TypeError("Illegal invocation");
  return eventState;
}

function constructEvent(ctor: Function | null, args: unknown[]): object {
  if (!ctor) throw new TypeError("WebSocket events are not installed");
  return Reflect.construct(ctor, args);
}

function createSimpleEvent(type: string): object {
  return constructEvent(eventCtor, [type]);
}

function createMessageEvent(data: unknown, origin: string): object {
  return constructEvent(messageEventCtor, ["message", { data, origin }]);
}

function createCloseEvent(code: number, reason: string, wasClean: boolean): object {
  return constructEvent(closeEventCtor, ["close", { code, reason, wasClean }]);
}

function dispatchInternal(ws: object, event: object): void {
  if (state.scriptExecutionDisabled) return;
  const dispatch = dispatchEventImpl;
  if (!dispatch) return;
  dispatch(ws, event);
}

function resolveBaseUrl(): string | undefined {
  try {
    const base = ksGlobal.document?.baseURI;
    if (typeof base === "string" && base !== "") return base;
  } catch {}
  try {
    const href = ksGlobal.location?.href;
    if (typeof href === "string" && href !== "") return href;
  } catch {}
  return undefined;
}

interface ParsedWebSocketUrl {
  href: string;
  origin: string;
  fetchUrl: string;
  blockedPort: boolean;
}

function parseWebSocketUrl(url: unknown): ParsedWebSocketUrl {
  const raw = toDomString(url);
  let parsed: URL;
  try {
    parsed = new URL(raw, resolveBaseUrl());
  } catch {
    throw domException(
      `Failed to construct 'WebSocket': The URL '${raw}' is invalid.`,
      "SyntaxError",
    );
  }
  // WHATWG WebSockets step 4: the URL must not carry a fragment.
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
  const href = parsed.href;
  const origin =
    parsed.origin && parsed.origin !== "null"
      ? parsed.origin
      : `${parsed.protocol}//${parsed.host}`;
  const fetchUrl =
    (parsed.protocol === "wss:" ? "https:" : "http:") + href.slice(parsed.protocol.length);
  return { href, origin, fetchUrl, blockedPort: isBlockedWebSocketPort(parsed) };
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

function responseHeader(resp: Response | null | undefined, name: string): string {
  if (!resp) return "";
  try {
    const headers = resp.headers;
    if (!headers || typeof headers.get !== "function") return "";
    const value = headers.get(name);
    return value === null ? "" : value;
  } catch {
    return "";
  }
}

function closeRejectedSocket(socket: WebSocket | null): void {
  if (!socket) return;
  try {
    socket.accept();
  } catch {}
  try {
    socket.close(WEBSOCKET_NORMAL_CLOSURE_CODE, "");
  } catch {}
}

function finishClose(
  ws: object,
  wsState: WebSocketState,
  code: number,
  reason: string,
  wasClean: boolean,
): void {
  if (wsState.settled) return;
  wsState.settled = true;
  wsState.readyState = CLOSED;
  wsState.socket = null;
  wsState.sendQueue.length = 0;
  wsState.pendingSendBytes = 0;
  for (const timer of wsState.drainTimers) nativeClearTimeout(timer);
  wsState.drainTimers.clear();
  abortConnect(wsState);
  wsState.connectAbort = null;
  dispatchInternal(ws, createCloseEvent(code, reason, wasClean));
}

function failConnection(ws: object, wsState: WebSocketState, message: string): void {
  if (wsState.settled) return;
  logWarn(message);
  dispatchInternal(ws, createSimpleEvent("error"));
  finishClose(ws, wsState, WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
}

function abortConnect(wsState: WebSocketState): void {
  const controller = wsState.connectAbort;
  if (!controller) return;
  try {
    controller.abort();
  } catch {}
}

function isBlobLike(value: unknown): value is BlobLike {
  return (
    value !== null &&
    typeof value === "object" &&
    typeof Reflect.get(value, "arrayBuffer") === "function" &&
    typeof Reflect.get(value, "size") === "number"
  );
}

// The page realm's Blob, so a delivered binary frame is `instanceof Blob` for page code.
function toBlob(part: ArrayBuffer | Uint8Array): Blob {
  const BlobConstructor = ksGlobal.Blob;
  if (typeof BlobConstructor === "function") return new BlobConstructor([part]);
  return new NativeBlob([part]);
}

async function convertMessageData(raw: unknown, binaryType: string): Promise<unknown> {
  if (typeof raw === "string") return raw;
  if (raw instanceof ArrayBuffer) {
    return binaryType === "arraybuffer" ? raw : toBlob(raw);
  }
  if (ArrayBuffer.isView(raw)) {
    const bytes = new Uint8Array(raw.buffer, raw.byteOffset, raw.byteLength).slice();
    return binaryType === "arraybuffer" ? bytes.buffer : toBlob(bytes);
  }
  if (isBlobLike(raw)) return binaryType === "blob" ? raw : await raw.arrayBuffer();
  return raw;
}

async function deliverMessage(ws: object, wsState: WebSocketState, raw: unknown): Promise<void> {
  if (wsState.settled) return;
  const data = await convertMessageData(raw, wsState.binaryType);
  if (wsState.settled) return;
  dispatchInternal(ws, createMessageEvent(data, wsState.origin));
}

function queueMessageDelivery(ws: object, wsState: WebSocketState, raw: unknown): void {
  wsState.delivery = wsState.delivery
    .then(() => deliverMessage(ws, wsState, raw))
    .catch((error: unknown) => {
      logWarn("WebSocket message delivery failed: " + describeError(error));
    });
}

function attachSocketListeners(ws: object, wsState: WebSocketState, socket: WebSocket): void {
  socket.addEventListener("message", (event) => {
    queueMessageDelivery(ws, wsState, event.data);
  });
  socket.addEventListener("close", (event) => {
    const code = typeof event.code === "number" ? event.code : WEBSOCKET_NO_STATUS_RECEIVED_CODE;
    finishClose(ws, wsState, code, String(event.reason ?? ""), event.wasClean !== false);
  });
  socket.addEventListener("error", () => {
    if (!wsState.settled) dispatchInternal(ws, createSimpleEvent("error"));
  });
}

function acceptNegotiatedProtocol(
  ws: object,
  wsState: WebSocketState,
  resp: Response,
  socket: WebSocket,
  protocolList: string[],
): boolean {
  const negotiated = trimHttpWhitespace(responseHeader(resp, "sec-websocket-protocol"));
  // RFC 6455 §4.1: the server selects at most one subprotocol token.
  if (negotiated.includes(",")) {
    closeRejectedSocket(socket);
    failConnection(ws, wsState, "WebSocket handshake selected multiple subprotocols");
    return false;
  }
  if (protocolList.length === 0) {
    if (negotiated === "") return true;
    closeRejectedSocket(socket);
    failConnection(ws, wsState, "WebSocket handshake selected an unrequested subprotocol");
    return false;
  }
  if (negotiated !== "" && protocolList.includes(negotiated)) {
    wsState.protocol = negotiated;
    return true;
  }
  closeRejectedSocket(socket);
  failConnection(ws, wsState, "WebSocket handshake selected no requested subprotocol");
  return false;
}

// A blocked port must fail asynchronously: the constructor still returns a CONNECTING socket.
function scheduleBlockedPortFailure(ws: object, wsState: WebSocketState): void {
  const timer = nativeSetTimeout(() => {
    wsState.drainTimers.delete(timer);
    if (wsState.settled) return;
    if (wsState.closeRequested) {
      finishClose(ws, wsState, WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
      return;
    }
    failConnection(ws, wsState, "WebSocket connection failed: port is blocked");
  }, 0);
  wsState.drainTimers.add(timer);
}

async function connect(
  ws: object,
  wsState: WebSocketState,
  parsed: ParsedWebSocketUrl,
  protocolList: string[],
): Promise<void> {
  if (parsed.blockedPort) {
    scheduleBlockedPortFailure(ws, wsState);
    return;
  }
  const abortController = new NativeAbortController();
  wsState.connectAbort = abortController;
  const headers: Record<string, string> = { Upgrade: "websocket" };
  if (protocolList.length > 0) headers["Sec-WebSocket-Protocol"] = protocolList.join(", ");
  // The handshake needs the two headers the fetch shim strips from page requests.
  const init = markTrustedWebSocketUpgrade({ headers, signal: abortController.signal });
  let resp: Response | null | undefined;
  try {
    resp = await ksGlobal.fetch(parsed.fetchUrl, init);
  } catch (error) {
    wsState.connectAbort = null;
    if (wsState.closeRequested) {
      finishClose(ws, wsState, WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
    } else {
      failConnection(ws, wsState, "WebSocket connect failed: " + describeError(error));
    }
    return;
  }
  wsState.connectAbort = null;
  if (wsState.closeRequested) {
    // Closing while CONNECTING is abnormal even when the upgrade completed.
    closeRejectedSocket(resp?.webSocket ?? null);
    finishClose(ws, wsState, WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
    return;
  }
  const socket = resp?.webSocket ?? null;
  if (!socket) {
    failConnection(ws, wsState, "WebSocket upgrade failed: HTTP " + String(resp?.status ?? "?"));
    return;
  }
  if (!acceptNegotiatedProtocol(ws, wsState, resp, socket, protocolList)) return;
  wsState.extensions = responseHeader(resp, "sec-websocket-extensions");
  socket.accept();
  wsState.socket = socket;
  attachSocketListeners(ws, wsState, socket);
  wsState.readyState = OPEN;
  dispatchInternal(ws, createSimpleEvent("open"));
}

function toSendPayload(data: unknown): SendPayload {
  if (data instanceof ArrayBuffer) {
    const bytes = new Uint8Array(data).slice();
    return { kind: "bytes", bytes, byteLength: data.byteLength };
  }
  if (ArrayBuffer.isView(data)) {
    const bytes = new Uint8Array(data.buffer, data.byteOffset, data.byteLength).slice();
    return { kind: "bytes", bytes, byteLength: data.byteLength };
  }
  if (isBlobLike(data)) return { kind: "blob", blob: data, byteLength: data.size };
  const text = toUsvString(data);
  return { kind: "text", text, byteLength: nativeTextEncoder.encode(text).byteLength };
}

function scheduleBufferedAmountDrain(wsState: WebSocketState, byteLength: number): void {
  const timer = nativeSetTimeout(() => {
    wsState.drainTimers.delete(timer);
    wsState.bufferedAmount = Math.max(0, wsState.bufferedAmount - byteLength);
  }, 0);
  wsState.drainTimers.add(timer);
}

async function sendPayload(socket: WebSocket, payload: SendPayload): Promise<void> {
  if (payload.kind === "text") {
    socket.send(payload.text);
    return;
  }
  if (payload.kind === "bytes") {
    socket.send(payload.bytes);
    return;
  }
  const buffer = await payload.blob.arrayBuffer();
  socket.send(buffer);
}

async function drainSendQueue(ws: object, wsState: WebSocketState): Promise<void> {
  if (wsState.draining) return;
  wsState.draining = true;
  try {
    for (;;) {
      const payload = wsState.sendQueue.shift();
      if (!payload) return;
      wsState.pendingSendBytes = Math.max(0, wsState.pendingSendBytes - payload.byteLength);
      if (wsState.readyState !== OPEN || !wsState.socket) return;
      const socket = wsState.socket;
      try {
        await sendPayload(socket, payload);
      } catch (error) {
        logWarn("WebSocket.send failed: " + describeError(error));
        return;
      }
      if (wsState.readyState !== OPEN || wsState.socket !== socket) return;
    }
  } finally {
    wsState.draining = false;
  }
}

function enqueueSend(ws: object, wsState: WebSocketState, payload: SendPayload): void {
  if (
    wsState.sendQueue.length >= MAX_PENDING_SEND_ITEMS ||
    wsState.pendingSendBytes + payload.byteLength > MAX_PENDING_SEND_BYTES
  ) {
    failConnection(ws, wsState, "WebSocket send queue exceeded its bound");
    return;
  }
  wsState.sendQueue.push(payload);
  wsState.pendingSendBytes += payload.byteLength;
  scheduleBufferedAmountDrain(wsState, payload.byteLength);
  void drainSendQueue(ws, wsState);
}

function validateCloseCode(code: unknown): number | undefined {
  if (code === undefined) return undefined;
  // WebIDL [Clamp] unsigned short: NaN -> 0, clamp to [0, 65535], round half to even.
  const num = Number(code);
  let closeCode: number;
  if (Number.isNaN(num) || num <= 0) {
    closeCode = 0;
  } else if (num >= 65535) {
    closeCode = 65535;
  } else {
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

function toUint16(value: unknown): number {
  if (value === undefined) return 0;
  const num = Number(value);
  return Number.isFinite(num) ? Math.trunc(num) & 0xffff : 0;
}

function defineReadonlyAttribute(
  proto: object,
  name: string,
  read: (wsState: WebSocketState) => unknown,
): void {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: unknown): unknown {
      return read(requireState(this));
    },
  });
}

function defineReadWriteAttribute(
  proto: object,
  name: string,
  read: (wsState: WebSocketState) => unknown,
  write: (wsState: WebSocketState, value: unknown) => void,
): void {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: unknown): unknown {
      return read(requireState(this));
    },
    set(this: unknown, value: unknown): void {
      write(requireState(this), value);
    },
  });
}

function invokeEventHandler(
  wsState: WebSocketState,
  receiver: unknown,
  type: string,
  event: object,
): void {
  const handler = wsState.handlers.get(type)?.fn;
  if (typeof handler !== "function") return;
  try {
    Reflect.apply(handler, receiver, [event]);
  } catch (error) {
    logError("WebSocket on" + type + " threw:", error);
  }
}

function setEventHandler(
  wsState: WebSocketState,
  receiver: unknown,
  type: string,
  value: unknown,
  nativeAdd: Function,
  nativeRemove: Function,
): void {
  const stored = toEventHandlerValue(value);
  const existing = wsState.handlers.get(type);
  if (existing) {
    if (existing.fn === stored) return;
    if (stored !== null) {
      existing.fn = stored;
      return;
    }
    wsState.handlers.delete(type);
    Reflect.apply(nativeRemove, receiver, [type, existing.wrapper]);
    return;
  }
  if (stored === null) return;
  const slot: EventHandlerSlot = {
    fn: stored,
    wrapper: (event: object): void => {
      invokeEventHandler(wsState, receiver, type, event);
    },
  };
  wsState.handlers.set(type, slot);
  Reflect.apply(nativeAdd, receiver, [type, slot.wrapper]);
}

function defineEventHandler(
  proto: object,
  type: string,
  nativeAdd: Function,
  nativeRemove: Function,
): void {
  Object.defineProperty(proto, "on" + type, {
    configurable: true,
    enumerable: true,
    get(this: unknown): unknown {
      return requireState(this).handlers.get(type)?.fn ?? null;
    },
    set(this: unknown, value: unknown): void {
      setEventHandler(requireState(this), this, type, value, nativeAdd, nativeRemove);
    },
  });
}

function makeEnumerableMethod(proto: object, name: string): void {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  if (!descriptor || typeof descriptor.value !== "function") return;
  Object.defineProperty(proto, name, {
    value: descriptor.value,
    writable: descriptor.writable ?? true,
    enumerable: true,
    configurable: descriptor.configurable ?? true,
  });
}

function defineConstants(holder: object): void {
  const constants: Array<[string, number]> = [
    ["CONNECTING", CONNECTING],
    ["OPEN", OPEN],
    ["CLOSING", CLOSING],
    ["CLOSED", CLOSED],
  ];
  for (const [name, value] of constants) {
    Object.defineProperty(holder, name, {
      value,
      writable: false,
      enumerable: true,
      configurable: false,
    });
  }
}

export function installWebSocketFacade(): void {
  const EventTargetBase = ksGlobal.EventTarget;
  const nativeAddEventListener = EventTargetBase.prototype.addEventListener;
  const nativeRemoveEventListener = EventTargetBase.prototype.removeEventListener;
  const nativeDispatchEvent = EventTargetBase.prototype.dispatchEvent;

  dispatchEventImpl = (target, event) => {
    if (state.scriptExecutionDisabled) return;
    try {
      Reflect.apply(nativeDispatchEvent, target, [event]);
    } catch (error) {
      logWarn("WebSocket event dispatch failed: " + describeError(error));
    }
  };

  const EventBase = (() => {
    try {
      return shimEventCtor("Event");
    } catch {
      return ksGlobal.Event;
    }
  })();
  eventCtor = EventBase;
  try {
    messageEventCtor = shimEventCtor("MessageEvent");
  } catch {
    messageEventCtor = ksGlobal.MessageEvent;
  }

  const existingCloseEvent = ksGlobalByKey.CloseEvent;
  const hasCompliantCloseEvent =
    typeof existingCloseEvent === "function" &&
    Object.getPrototypeOf(existingCloseEvent) === EventBase;

  if (hasCompliantCloseEvent) {
    closeEventCtor = existingCloseEvent;
  } else {
    class KsCloseEvent extends EventBase {
      constructor(type: unknown, eventInitDict: unknown = undefined) {
        if (arguments.length < 1) {
          throw new TypeError(
            "Failed to construct 'CloseEvent': 1 argument required, but only 0 present.",
          );
        }
        if (
          eventInitDict !== undefined &&
          eventInitDict !== null &&
          typeof eventInitDict !== "object"
        ) {
          throw new TypeError(
            "Failed to construct 'CloseEvent': The provided value is not of type 'CloseEventInit'.",
          );
        }
        super(toDomString(type), eventInitDict as ConstructorParameters<typeof EventBase>[1]);
        const dict: object =
          eventInitDict === undefined || eventInitDict === null ? {} : eventInitDict;
        const reasonValue = Reflect.get(dict, "reason");
        closeEventStates.set(this, {
          wasClean: Boolean(Reflect.get(dict, "wasClean")),
          code: toUint16(Reflect.get(dict, "code")),
          reason: reasonValue === undefined ? "" : toUsvString(reasonValue),
        });
      }
    }

    const closeProto = KsCloseEvent.prototype;
    Object.defineProperty(KsCloseEvent, "name", {
      value: "CloseEvent",
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(KsCloseEvent, "length", {
      value: 1,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(closeProto, Symbol.toStringTag, {
      value: "CloseEvent",
      writable: false,
      enumerable: false,
      configurable: true,
    });
    for (const name of ["wasClean", "code", "reason"] as const) {
      Object.defineProperty(closeProto, name, {
        configurable: true,
        enumerable: true,
        get(this: unknown): unknown {
          return requireCloseEventState(this)[name];
        },
      });
    }

    closeEventCtor = KsCloseEvent;
    try {
      Object.defineProperty(ksGlobal, "CloseEvent", {
        value: KsCloseEvent,
        writable: true,
        configurable: true,
        enumerable: false,
      });
    } catch {
      ksGlobalByKey.CloseEvent = KsCloseEvent;
    }
  }

  class KsWebSocket extends EventTargetBase {
    constructor(url: unknown, protocols: unknown = undefined) {
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to construct 'WebSocket': 1 argument required, but only 0 present.",
        );
      }
      const parsed = parseWebSocketUrl(url);
      const protocolList = normalizeProtocols(protocols);
      validateProtocols(protocolList);
      super();
      const wsState: WebSocketState = {
        url: parsed.href,
        origin: parsed.origin,
        readyState: CONNECTING,
        binaryType: "blob",
        bufferedAmount: 0,
        extensions: "",
        protocol: "",
        handlers: new Map<string, EventHandlerSlot>(),
        socket: null,
        closeRequested: null,
        connectAbort: null,
        settled: false,
        sendQueue: [],
        pendingSendBytes: 0,
        draining: false,
        delivery: Promise.resolve(),
        drainTimers: new Set<number>(),
      };
      wsStates.set(this, wsState);
      void connect(this, wsState, parsed, protocolList);
    }

    close(code: unknown = undefined, reason: unknown = undefined): void {
      const wsState = requireState(this);
      // WebIDL validates both arguments before the ready state short-circuit.
      const closeCode = validateCloseCode(code);
      const closeReason = validateCloseReason(reason);
      if (wsState.readyState === CLOSING || wsState.readyState === CLOSED) return;
      if (wsState.readyState === CONNECTING || !wsState.socket) {
        wsState.closeRequested = { code: closeCode, reason: closeReason };
        wsState.readyState = CLOSING;
        abortConnect(wsState);
        return;
      }
      wsState.readyState = CLOSING;
      try {
        // §9.3: an omitted code with an empty reason sends an empty Close frame.
        if (closeCode === undefined && closeReason === "") {
          wsState.socket.close();
        } else {
          wsState.socket.close(closeCode ?? WEBSOCKET_NORMAL_CLOSURE_CODE, closeReason);
        }
      } catch {
        finishClose(this, wsState, WEBSOCKET_ABNORMAL_CLOSURE_CODE, "", false);
      }
    }

    send(data: unknown): void {
      const wsState = requireState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'send' on 'WebSocket': 1 argument required, but only 0 present.",
        );
      }
      if (wsState.readyState === CONNECTING) {
        throw domException(
          "Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.",
          "InvalidStateError",
        );
      }
      const payload = toSendPayload(data);
      // WHATWG counts every send, including one that never transmits because the socket closed.
      wsState.bufferedAmount += payload.byteLength;
      if (wsState.readyState !== OPEN || !wsState.socket) return;
      enqueueSend(this, wsState, payload);
    }
  }

  const proto = KsWebSocket.prototype;
  Object.defineProperty(KsWebSocket, "name", {
    value: "WebSocket",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(KsWebSocket, "length", {
    value: 1,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(proto, Symbol.toStringTag, {
    value: "WebSocket",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  defineConstants(KsWebSocket);
  defineConstants(proto);

  defineReadonlyAttribute(proto, "url", (wsState) => wsState.url);
  defineReadonlyAttribute(proto, "readyState", (wsState) => wsState.readyState);
  defineReadonlyAttribute(proto, "bufferedAmount", (wsState) => wsState.bufferedAmount);
  defineReadonlyAttribute(proto, "extensions", (wsState) => wsState.extensions);
  defineReadonlyAttribute(proto, "protocol", (wsState) => wsState.protocol);
  defineReadWriteAttribute(
    proto,
    "binaryType",
    (wsState) => wsState.binaryType,
    (wsState, value) => {
      const next = toDomString(value);
      if (next === "blob" || next === "arraybuffer") wsState.binaryType = next;
    },
  );
  for (const type of ["open", "error", "close", "message"] as const) {
    defineEventHandler(proto, type, nativeAddEventListener, nativeRemoveEventListener);
  }
  makeEnumerableMethod(proto, "close");
  makeEnumerableMethod(proto, "send");

  try {
    Object.defineProperty(ksGlobal, "WebSocket", {
      value: KsWebSocket,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  } catch {
    ksGlobalByKey.WebSocket = KsWebSocket;
  }
}
