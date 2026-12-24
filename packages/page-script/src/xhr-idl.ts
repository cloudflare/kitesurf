// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Owns the XMLHttpRequest WebIDL hierarchy. Interface objects, readyState constants and event
// handler attributes live where the IDL puts them (on the prototypes, enumerable), while every
// per-instance value stays in a WeakMap so no own data property leaks onto an instance.
// https://xhr.spec.whatwg.org/

import {
  FORBIDDEN_METHODS,
  HTTP_TOKEN_PATTERN,
  INVALID_HEADER_VALUE_BYTES,
  isForbiddenRequestHeader,
  isForbiddenResponseHeader,
  NORMALIZED_HTTP_METHODS,
  trimHttpWhitespace,
} from "./http-shared.ts";
import { newHeaders } from "./native-http.ts";
import { ksGlobal, ksGlobalByKey, shimEventCtor, state } from "./state.ts";
import { trustedFetch } from "./trusted-fetch.ts";
import { defineEventHandlerAttributes, hasEventHandlerSlots } from "./xhr-event-handlers.ts";
import { prepareRequestBody, type PreparedBody } from "./xhr-request-body.ts";
import {
  OCTET_STREAM_MIME,
  adjustContentTypeCharsetToUtf8,
  documentKind,
  documentResponse,
  parseXhrMimeType,
  responseValue,
  xhrTextResponse,
  type XhrParseXml,
  type XhrResponseState,
} from "./xhr-response.ts";

const UNSENT = 0;
const OPENED = 1;
const HEADERS_RECEIVED = 2;
const LOADING = 3;
const DONE = 4;

const XHR_CONSTANTS = { UNSENT, OPENED, HEADERS_RECEIVED, LOADING, DONE } as const;
const RESPONSE_TYPES = new Set(["", "arraybuffer", "blob", "document", "json", "text"]);
const EVENT_TARGET_HANDLER_TYPES = [
  "loadstart",
  "progress",
  "abort",
  "error",
  "load",
  "timeout",
  "loadend",
] as const;
const XHR_ATTRIBUTES = [
  "readyState",
  "timeout",
  "withCredentials",
  "upload",
  "responseURL",
  "status",
  "statusText",
  "responseType",
  "response",
  "responseText",
  "responseXML",
] as const;
const XHR_OPERATIONS = [
  "open",
  "setRequestHeader",
  "send",
  "abort",
  "getResponseHeader",
  "getAllResponseHeaders",
  "overrideMimeType",
] as const;

const NON_BYTE_STRING = /[^\u0000-\u00ff]/;
const nativeSetTimeout = setTimeout;
const nativeClearTimeout = clearTimeout;
const INTERNAL_CONSTRUCT_TOKEN = Symbol("ks-xhr-internal");

export interface XhrProgressEventInit {
  lengthComputable?: boolean;
  loaded?: number;
  total?: number;
}

type XhrProgressEventCtor = new (type: string, init?: XhrProgressEventInit) => Event;

export interface XhrInstallDeps {
  /** Base EventTarget constructor; defaults to `ksGlobal.EventTarget`. */
  EventTarget?: { new (): object; readonly prototype: object };
  /**
   * Parses an XML document response. Supplied by `globals.ts` from `XmlDocument.parse` and
   * `xmlDocumentFromHandle`. When omitted, XML document responses are `null`.
   */
  parseXml?: XhrParseXml;
}

export type XhrInterfaceObject = abstract new (...args: never[]) => EventTarget;

export interface XhrInterfaces {
  XMLHttpRequestEventTarget: XhrInterfaceObject;
  XMLHttpRequestUpload: XhrInterfaceObject;
  XMLHttpRequest: new () => EventTarget;
}

interface RequestHeaderEntry {
  name: string;
  value: string;
}

interface XhrState extends XhrResponseState {
  statusText: string;
  timeout: number;
  withCredentials: boolean;
  upload: EventTarget;
  // Combining duplicates here both matches the XHR spec and bounds the list by unique names.
  reqHeaders: Map<string, RequestHeaderEntry>;
  sent: boolean;
  async: boolean;
  abortedFlag: boolean;
  timedOut: boolean;
  uploadListenerFlag: boolean;
  uploadComplete: boolean;
  gen: number;
  ctrl: AbortController | null;
  timeoutTimer: number | null;
}

const xhrStates = new WeakMap<object, XhrState>();
const xhrEventTargetBrands = new WeakSet<object>();

function makeEnumerable(target: object, names: readonly string[]): void {
  for (const name of names) {
    const descriptor = Object.getOwnPropertyDescriptor(target, name);
    if (descriptor) Object.defineProperty(target, name, { ...descriptor, enumerable: true });
  }
}

function defineGlobal(name: string, value: unknown): void {
  try {
    Object.defineProperty(globalThis, name, {
      value,
      writable: true,
      configurable: true,
      enumerable: false,
    });
  } catch {
    ksGlobalByKey[name] = value;
  }
}

function domException(message: string, name: string): DOMException {
  return new ksGlobal.DOMException(message, name);
}

function requireXhrArguments(operation: string, required: number, actual: number): void {
  if (actual >= required) return;
  const plural = required === 1 ? "argument" : "arguments";
  throw new TypeError(
    `Failed to execute '${operation}' on 'XMLHttpRequest': ${required} ${plural} required, but only ${actual} present.`,
  );
}

function requireXhrState(receiver: unknown): XhrState {
  const instance = typeof receiver === "object" && receiver !== null ? receiver : null;
  const s = instance === null ? undefined : xhrStates.get(instance);
  if (s === undefined) throw new TypeError("Illegal invocation");
  return s;
}

function createXhrState(upload: EventTarget): XhrState {
  return {
    readyState: UNSENT,
    status: 0,
    statusText: "",
    responseURL: "",
    timeout: 0,
    withCredentials: false,
    upload,
    responseType: "",
    text: "",
    buf: null,
    resHeaders: null,
    reqHeaders: new Map(),
    sent: false,
    async: true,
    abortedFlag: false,
    timedOut: false,
    method: "",
    url: "",
    overrideMime: null,
    uploadListenerFlag: false,
    uploadComplete: false,
    gen: 0,
    ctrl: null,
    timeoutTimer: null,
    jsonCache: undefined,
    blobCache: undefined,
    documentCache: undefined,
  };
}

function progressEventCtor(): XhrProgressEventCtor | undefined {
  try {
    return shimEventCtor("ProgressEvent") as XhrProgressEventCtor;
  } catch {
    return undefined;
  }
}

// Fires an Event, or a ProgressEvent when init is given, falling back to Event when the
// ProgressEvent constructor is unavailable or throws.
function fireXhrEvent(target: EventTarget, type: string, init?: XhrProgressEventInit): void {
  let event: object | null = null;
  if (init !== undefined) {
    const ProgressEventCtor = progressEventCtor();
    if (ProgressEventCtor !== undefined) {
      try {
        event = new ProgressEventCtor(type, init);
      } catch {}
    }
  }
  if (event === null) {
    try {
      event = new (shimEventCtor("Event"))(type);
    } catch {}
  }
  if (event === null) return;
  try {
    Reflect.apply(target.dispatchEvent, target, [event]);
  } catch {}
}

// https://xhr.spec.whatwg.org/#fire-a-progress-event
function fireProgressEvent(target: EventTarget, type: string, loaded: number, total: number): void {
  const lengthComputable = total > 0 && Number.isFinite(total);
  fireXhrEvent(target, type, {
    lengthComputable,
    loaded,
    total: lengthComputable ? total : 0,
  });
}

// The single state transition: set readyState and fire readystatechange.
function setReadyState(target: EventTarget, s: XhrState, value: number): void {
  s.readyState = value;
  fireXhrEvent(target, "readystatechange");
}

function clearTimeoutTimer(s: XhrState): void {
  if (s.timeoutTimer === null) return;
  nativeClearTimeout(s.timeoutTimer);
  s.timeoutTimer = null;
}

function resetResponseState(s: XhrState): void {
  s.status = 0;
  s.statusText = "";
  s.responseURL = "";
  s.resHeaders = null;
  s.buf = null;
  s.text = "";
  s.blobCache = undefined;
  s.jsonCache = undefined;
  s.documentCache = undefined;
}

function normalizeMethod(value: unknown): string {
  const method = value === null || value === undefined ? "" : String(value);
  if (!HTTP_TOKEN_PATTERN.test(method)) {
    throw domException(
      "XMLHttpRequest.open: invalid method " + JSON.stringify(method),
      "SyntaxError",
    );
  }
  const upper = method.toUpperCase();
  return NORMALIZED_HTTP_METHODS.has(upper) ? upper : method;
}

function resolveUrl(raw: string): URL {
  let base: string | undefined;
  try {
    base = ksGlobal.document?.baseURI;
  } catch {}
  if (base === undefined) {
    // A dedicated worker has no document; its location supplies the base URL.
    try {
      base = ksGlobal.location?.href;
    } catch {}
  }
  try {
    return new URL(raw === "" && !base ? "about:blank" : raw, base);
  } catch {
    throw domException("XMLHttpRequest.open: '" + raw + "' is not a valid URL.", "SyntaxError");
  }
}

function stripFragment(url: string): string {
  const hash = url.indexOf("#");
  return hash < 0 ? url : url.slice(0, hash);
}

function declaredContentLength(headers: Headers | null): number | null {
  if (headers === null) return null;
  let raw: string | null;
  try {
    raw = headers.get("content-length");
  } catch {
    return null;
  }
  if (raw === null) return null;
  const parsed = Number(raw);
  return Number.isFinite(parsed) && parsed >= 0 ? parsed : null;
}

// The abort/error event sequence for the upload and then the request, with a live-generation
// check before each event so a listener that restarts the request stops stale delivery.
function fireRequestErrorEvents(target: EventTarget, s: XhrState, gen: number, kind: string): void {
  const live = (): boolean => s.gen === gen;
  if (!live()) return;
  if (s.uploadListenerFlag && !s.uploadComplete) {
    s.uploadComplete = true;
    fireProgressEvent(s.upload, kind, 0, 0);
    if (!live()) return;
    fireProgressEvent(s.upload, "loadend", 0, 0);
  }
  if (!live()) return;
  fireProgressEvent(target, kind, 0, 0);
  if (!live()) return;
  fireProgressEvent(target, "loadend", 0, 0);
}

// https://xhr.spec.whatwg.org/#request-error-steps
function finishError(target: EventTarget, s: XhrState, gen: number, kind: string): void {
  if (s.gen !== gen) return;
  s.sent = false;
  resetResponseState(s);
  setReadyState(target, s, DONE);
  fireRequestErrorEvents(target, s, gen, kind);
}

async function runBlobRequest(
  target: EventTarget,
  s: XhrState,
  gen: number,
  blob: Blob | undefined,
  url: string,
  method: string,
): Promise<void> {
  const live = (): boolean => s.gen === gen;
  try {
    if (!blob || method !== "GET") {
      finishError(target, s, gen, "error");
      return;
    }
    const buf = await blob.arrayBuffer();
    if (!live()) return;
    s.status = 200;
    s.statusText = "OK";
    s.responseURL = stripFragment(url);
    s.resHeaders = newHeaders({
      "content-type": blob.type || "",
      "content-length": String(blob.size),
    });
    deliverResponse(target, s, gen, buf, buf.byteLength);
  } catch {
    if (!live()) return;
    finishError(target, s, gen, "error");
  }
}

function wantsText(s: XhrState): boolean {
  // A document response decodes the bytes itself, so only these types read text.
  const responseType = s.responseType;
  return responseType === "" || responseType === "text" || responseType === "json";
}

// The shared response delivery sequence: headers received, body, loading, progress, DONE, load
// and loadend, checking the generation before each transition so a stale request stops.
function deliverResponse(
  target: EventTarget,
  s: XhrState,
  gen: number,
  buffer: ArrayBuffer,
  total: number,
): void {
  const live = (): boolean => s.gen === gen;
  setReadyState(target, s, HEADERS_RECEIVED);
  if (!live()) return;
  const responseType = s.responseType;
  // responseType is fixed from LOADING on. A document is parsed from the bytes.
  if (responseType === "arraybuffer" || responseType === "blob" || documentKind(s) !== null) {
    s.buf = buffer;
  }
  if (wantsText(s)) {
    s.text = xhrTextResponse(s, buffer);
  }
  setReadyState(target, s, LOADING);
  if (!live()) return;
  fireProgressEvent(target, "progress", buffer.byteLength, total);
  if (!live()) return;
  setReadyState(target, s, DONE);
  if (!live()) return;
  s.sent = false;
  fireProgressEvent(target, "load", buffer.byteLength, total);
  if (!live()) return;
  fireProgressEvent(target, "loadend", buffer.byteLength, total);
}

function runFetchRequest(
  target: EventTarget,
  s: XhrState,
  gen: number,
  method: string,
  url: string,
  prepared: PreparedBody,
): void {
  const live = (): boolean => s.gen === gen;
  let created: AbortController | null = null;
  try {
    created = new ksGlobal.AbortController();
  } catch {}
  s.ctrl = created;
  if (s.timeout > 0 && created) {
    try {
      s.timeoutTimer = nativeSetTimeout(() => {
        s.timedOut = true;
        try {
          created.abort();
        } catch {}
      }, s.timeout);
    } catch {}
  }
  // A page may replace the Headers global, so the request uses the class captured before page
  // script ran; its prototype's append still drops forbidden method overrides.
  const headers = newHeaders();
  const authorContentType = s.reqHeaders.get("content-type");
  for (const entry of s.reqHeaders.values()) {
    // Never forward page-set headers into the engine-owned x-kitesurf-* carrier namespace.
    if (entry.name.toLowerCase().startsWith("x-kitesurf-")) continue;
    const value =
      authorContentType === entry && prepared.adjustCharset
        ? adjustContentTypeCharsetToUtf8(entry.value)
        : entry.value;
    try {
      headers.append(entry.name, value);
    } catch {}
  }
  if (authorContentType === undefined && prepared.defaultContentType !== null) {
    try {
      headers.set("Content-Type", prepared.defaultContentType);
    } catch {}
  }
  headers.set("x-kitesurf-credentials", s.withCredentials ? "include" : "same-origin");
  const init: RequestInit = { method, headers };
  if (method !== "GET" && method !== "HEAD" && prepared.payload !== null) {
    init.body = prepared.payload;
  }
  if (created) init.signal = created.signal;
  void (async () => {
    try {
      const response = await trustedFetch(url, init, {
        resourceType: "XHR",
        initiator: "script",
      });
      const buffer = await response.arrayBuffer();
      clearTimeoutTimer(s);
      if (!live()) return;
      if (prepared.payload !== null && s.uploadListenerFlag && !s.uploadComplete) {
        s.uploadComplete = true;
        fireProgressEvent(s.upload, "progress", prepared.byteLength, prepared.byteLength);
        if (!live()) return;
        fireProgressEvent(s.upload, "load", prepared.byteLength, prepared.byteLength);
        if (!live()) return;
        fireProgressEvent(s.upload, "loadend", prepared.byteLength, prepared.byteLength);
        if (!live()) return;
      }
      s.status = response.status;
      s.statusText = response.statusText || "";
      s.responseURL = stripFragment(response.url || url);
      s.resHeaders = response.headers;
      const total = declaredContentLength(response.headers) ?? buffer.byteLength;
      deliverResponse(target, s, gen, buffer, total);
    } catch {
      clearTimeoutTimer(s);
      if (!live()) return;
      if (s.abortedFlag) return;
      finishError(target, s, gen, s.timedOut ? "timeout" : "error");
    }
  })();
}

export function createXhrInterfaces(deps?: XhrInstallDeps): XhrInterfaces {
  const EventTargetBase = (deps?.EventTarget ?? ksGlobal.EventTarget) as typeof EventTarget;
  const parseXml = deps?.parseXml;

  class XMLHttpRequestEventTarget extends EventTargetBase {
    constructor(...args: unknown[]) {
      if (args[0] !== INTERNAL_CONSTRUCT_TOKEN) throw new TypeError("Illegal constructor");
      super();
      xhrEventTargetBrands.add(this);
    }
  }

  class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {
    constructor(...args: unknown[]) {
      if (args[0] !== INTERNAL_CONSTRUCT_TOKEN) throw new TypeError("Illegal constructor");
      super(INTERNAL_CONSTRUCT_TOKEN);
    }
  }

  class XMLHttpRequest extends XMLHttpRequestEventTarget {
    constructor() {
      super(INTERNAL_CONSTRUCT_TOKEN);
      xhrStates.set(this, createXhrState(new XMLHttpRequestUpload(INTERNAL_CONSTRUCT_TOKEN)));
    }

    get readyState(): number {
      return requireXhrState(this).readyState;
    }

    get timeout(): number {
      return requireXhrState(this).timeout;
    }

    set timeout(value: unknown) {
      const s = requireXhrState(this);
      if (!s.async) {
        throw domException("XMLHttpRequest.timeout: synchronous request", "InvalidAccessError");
      }
      s.timeout = Number(value) >>> 0;
    }

    get withCredentials(): boolean {
      return requireXhrState(this).withCredentials;
    }

    set withCredentials(value: unknown) {
      const s = requireXhrState(this);
      if ((s.readyState !== UNSENT && s.readyState !== OPENED) || s.sent) {
        throw domException(
          "XMLHttpRequest.withCredentials: state is not UNSENT or OPENED",
          "InvalidStateError",
        );
      }
      s.withCredentials = Boolean(value);
    }

    get upload(): EventTarget {
      return requireXhrState(this).upload;
    }

    get responseURL(): string {
      return requireXhrState(this).responseURL;
    }

    get status(): number {
      return requireXhrState(this).status;
    }

    get statusText(): string {
      return requireXhrState(this).statusText;
    }

    get responseType(): string {
      return requireXhrState(this).responseType;
    }

    set responseType(value: unknown) {
      const s = requireXhrState(this);
      if (typeof value === "symbol")
        throw new TypeError("Cannot convert a Symbol value to a string");
      const requested = String(value);
      // Unknown values are ignored before the state checks throw.
      if (!RESPONSE_TYPES.has(requested)) return;
      if (s.readyState === LOADING || s.readyState === DONE) {
        throw domException(
          "XMLHttpRequest.responseType: state is LOADING or DONE",
          "InvalidStateError",
        );
      }
      if (!s.async) {
        throw domException(
          "XMLHttpRequest.responseType: synchronous request",
          "InvalidAccessError",
        );
      }
      s.responseType = requested;
    }

    get response(): unknown {
      return responseValue(requireXhrState(this), parseXml);
    }

    get responseText(): string {
      const s = requireXhrState(this);
      if (s.responseType !== "" && s.responseType !== "text") {
        throw domException(
          "XMLHttpRequest.responseText: responseType is '" + s.responseType + "'",
          "InvalidStateError",
        );
      }
      return s.text;
    }

    get responseXML(): unknown {
      const s = requireXhrState(this);
      if (s.responseType !== "" && s.responseType !== "document") {
        throw domException(
          "XMLHttpRequest.responseXML: responseType is '" + s.responseType + "'",
          "InvalidStateError",
        );
      }
      return documentResponse(s, parseXml);
    }

    open(
      method: unknown,
      url: unknown,
      async_: unknown = true,
      username: unknown = null,
      password: unknown = null,
    ): void {
      const s = requireXhrState(this);
      requireXhrArguments("open", 2, arguments.length);
      const requestMethod = normalizeMethod(method);
      if (FORBIDDEN_METHODS.has(requestMethod.toUpperCase())) {
        throw domException(
          "XMLHttpRequest.open: forbidden method " + requestMethod,
          "SecurityError",
        );
      }
      const requestAsync = async_ !== false;
      const raw = url === null || url === undefined ? "about:blank" : String(url);
      const resolved = resolveUrl(raw);
      if (username !== null && username !== undefined) {
        if ((resolved.protocol === "http:" || resolved.protocol === "https:") && resolved.host) {
          resolved.username = String(username);
          if (password !== null && password !== undefined) {
            resolved.password = String(password);
          }
        }
      }
      if (!requestAsync && (s.timeout !== 0 || s.responseType !== "")) {
        throw domException(
          "XMLHttpRequest.open: synchronous request cannot use timeout, withCredentials or " +
            "responseType",
          "InvalidAccessError",
        );
      }
      try {
        s.ctrl?.abort();
      } catch {}
      s.ctrl = null;
      clearTimeoutTimer(s);
      s.gen = (s.gen | 0) + 1;
      s.method = requestMethod;
      s.url = resolved.toString();
      s.async = requestAsync;
      s.reqHeaders = new Map();
      s.sent = false;
      s.abortedFlag = false;
      s.timedOut = false;
      s.uploadListenerFlag = false;
      s.uploadComplete = false;
      resetResponseState(s);
      setReadyState(this, s, OPENED);
    }

    setRequestHeader(name: unknown, value: unknown): void {
      const s = requireXhrState(this);
      requireXhrArguments("setRequestHeader", 2, arguments.length);
      if (s.readyState !== OPENED || s.sent) {
        throw domException(
          "XMLHttpRequest.setRequestHeader: state is not OPENED",
          "InvalidStateError",
        );
      }
      const headerName = name === null || name === undefined ? "" : String(name);
      if (!HTTP_TOKEN_PATTERN.test(headerName)) {
        throw domException(
          "XMLHttpRequest.setRequestHeader: invalid header name " + JSON.stringify(headerName),
          "SyntaxError",
        );
      }
      const headerValue = trimHttpWhitespace(String(value));
      if (INVALID_HEADER_VALUE_BYTES.test(headerValue) || NON_BYTE_STRING.test(headerValue)) {
        throw domException(
          "XMLHttpRequest.setRequestHeader: invalid header value " + JSON.stringify(headerValue),
          "SyntaxError",
        );
      }
      // SAFETY: SandboxOutbound also blocks forged UA-owned request headers.
      if (isForbiddenRequestHeader(headerName, headerValue)) return;
      const key = headerName.toLowerCase();
      const existing = s.reqHeaders.get(key);
      if (existing) existing.value += ", " + headerValue;
      else s.reqHeaders.set(key, { name: headerName, value: headerValue });
    }

    send(body: unknown = null): void {
      const s = requireXhrState(this);
      if (s.readyState !== OPENED || s.sent) {
        throw domException("XMLHttpRequest.send: state is not OPENED", "InvalidStateError");
      }
      // Sync XHR cannot be supported: workerd has no primitive that blocks the JS thread on
      // network I/O (no Atomics.wait, threads or nested event loop). The sync WPTs are SKIP.
      if (!s.async) {
        s.sent = true;
        try {
          console.warn("[kitesurf] sync XHR is not supported; send() ignored");
        } catch {}
        return;
      }
      const method = s.method;
      const prepared = prepareRequestBody(body, method);
      s.sent = true;
      const gen = (s.gen = (s.gen | 0) + 1);
      const url = s.url;
      s.uploadComplete = false;
      s.uploadListenerFlag = hasEventHandlerSlots(s.upload);
      const hasUploadBody = prepared.payload !== null;
      fireProgressEvent(this, "loadstart", 0, 0);
      if (s.gen !== gen) return;
      if (hasUploadBody && s.uploadListenerFlag) {
        fireProgressEvent(s.upload, "loadstart", 0, prepared.byteLength);
        if (s.gen !== gen) return;
      }
      if (url.slice(0, 5) === "blob:") {
        void runBlobRequest(this, s, gen, state.blobUrls.get(url), url, method);
        return;
      }
      runFetchRequest(this, s, gen, method, url, prepared);
    }

    abort(): void {
      const s = requireXhrState(this);
      s.abortedFlag = true;
      const abortGen = (s.gen = (s.gen | 0) + 1);
      try {
        s.ctrl?.abort();
      } catch {}
      s.ctrl = null;
      clearTimeoutTimer(s);
      const wasActive =
        (s.readyState === OPENED && s.sent) ||
        s.readyState === HEADERS_RECEIVED ||
        s.readyState === LOADING;
      // A network error's response has no status, headers or URL, before any event observes it.
      resetResponseState(s);
      if (wasActive) {
        s.sent = false;
        s.readyState = DONE;
        fireXhrEvent(this, "readystatechange");
        fireRequestErrorEvents(this, s, abortGen, "abort");
      }
      // A listener that re-opened the request keeps its new state; otherwise abort ends at UNSENT.
      if (s.gen === abortGen) {
        s.readyState = UNSENT;
        s.sent = false;
      }
    }

    getResponseHeader(name: unknown): string | null {
      const s = requireXhrState(this);
      requireXhrArguments("getResponseHeader", 1, arguments.length);
      if (!s.resHeaders) return null;
      const headerName = name === null || name === undefined ? "" : String(name);
      if (isForbiddenResponseHeader(headerName)) return null;
      try {
        return s.resHeaders.get(headerName);
      } catch {
        return null;
      }
    }

    getAllResponseHeaders(): string {
      const s = requireXhrState(this);
      if (!s.resHeaders) return "";
      const rows: Array<[string, string]> = [];
      try {
        for (const [headerName, headerValue] of s.resHeaders.entries()) {
          if (isForbiddenResponseHeader(headerName)) continue;
          rows.push([headerName, headerValue]);
        }
      } catch {}
      rows.sort((left, right) => compareHeaderNames(left[0], right[0]));
      let out = "";
      for (const [headerName, headerValue] of rows) {
        out += headerName + ": " + headerValue + "\r\n";
      }
      return out;
    }

    overrideMimeType(mime: unknown): void {
      const s = requireXhrState(this);
      requireXhrArguments("overrideMimeType", 1, arguments.length);
      if (s.readyState === LOADING || s.readyState === DONE) {
        throw domException(
          "XMLHttpRequest.overrideMimeType: state is LOADING or DONE",
          "InvalidStateError",
        );
      }
      const raw = mime === null || mime === undefined ? "" : String(mime);
      // XHR §4.5.7: any unparseable MIME type (including empty) becomes application/octet-stream.
      s.overrideMime = parseXhrMimeType(raw) ?? OCTET_STREAM_MIME;
    }
  }

  function compareHeaderNames(left: string, right: string): number {
    const a = left.toLowerCase();
    const b = right.toLowerCase();
    if (a < b) return -1;
    return a > b ? 1 : 0;
  }

  for (const [name, value] of Object.entries(XHR_CONSTANTS)) {
    const descriptor: PropertyDescriptor = {
      value,
      writable: false,
      enumerable: true,
      configurable: false,
    };
    Object.defineProperty(XMLHttpRequest, name, descriptor);
    Object.defineProperty(XMLHttpRequest.prototype, name, descriptor);
  }

  defineEventHandlerAttributes(
    XMLHttpRequestEventTarget,
    EVENT_TARGET_HANDLER_TYPES,
    (receiver) => xhrEventTargetBrands.has(receiver),
    EventTargetBase,
  );
  defineEventHandlerAttributes(
    XMLHttpRequest,
    ["readystatechange"],
    (receiver) => xhrStates.has(receiver),
    EventTargetBase,
  );
  // Class members are non-enumerable; the IDL lists these as enumerable prototype members.
  makeEnumerable(XMLHttpRequest.prototype, [...XHR_ATTRIBUTES, ...XHR_OPERATIONS]);

  for (const [constructor, name] of [
    [XMLHttpRequestEventTarget, "XMLHttpRequestEventTarget"],
    [XMLHttpRequestUpload, "XMLHttpRequestUpload"],
    [XMLHttpRequest, "XMLHttpRequest"],
  ] as const) {
    Object.defineProperty(constructor, "name", {
      value: name,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(constructor, "length", {
      value: 0,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    Object.defineProperty(constructor.prototype, Symbol.toStringTag, {
      value: name,
      writable: false,
      enumerable: false,
      configurable: true,
    });
  }

  return { XMLHttpRequestEventTarget, XMLHttpRequestUpload, XMLHttpRequest };
}

export function installXhr(deps?: XhrInstallDeps): XhrInterfaces {
  const interfaces = createXhrInterfaces(deps);
  for (const [name, value] of Object.entries(interfaces)) defineGlobal(name, value);
  return interfaces;
}
