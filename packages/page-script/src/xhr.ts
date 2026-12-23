// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Shared async XMLHttpRequest implementation for both Window and DedicatedWorker realms.

import {
  extractMimeType,
  parseMimeType,
  serializeParsedMimeType,
  setBlobMimeType,
} from "./mime-type.ts";
import { newHeaders } from "./native-http.ts";
import { ksGlobal, ksGlobalByKey, shimEventCtor, state } from "./state.ts";
import { trustedFetch } from "./trusted-fetch.ts";

const NativeTextDecoder = TextDecoder;
const nativeSetTimeout = setTimeout;
const nativeClearTimeout = clearTimeout;

const XHR_EVENT_TYPES = [
  "readystatechange",
  "loadstart",
  "progress",
  "abort",
  "error",
  "load",
  "timeout",
  "loadend",
] as const;

const XHR_RESPONSE_TYPES: ReadonlySet<string> = new Set([
  "",
  "arraybuffer",
  "blob",
  "document",
  "json",
  "text",
]);

const FORBIDDEN_REQ_HEADERS = new Set([
  "accept-charset",
  "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method",
  "connection",
  "content-length",
  "cookie",
  "cookie2",
  "date",
  "dnt",
  "expect",
  "host",
  "keep-alive",
  "origin",
  "referer",
  "set-cookie",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "via",
]);

function isForbiddenResponseHeader(name: string): boolean {
  const normalizedName = name.toLowerCase();
  return normalizedName === "set-cookie" || normalizedName === "set-cookie2";
}

function isForbiddenRequestHeader(name: string): boolean {
  const normalizedName = name.toLowerCase();
  if (FORBIDDEN_REQ_HEADERS.has(normalizedName)) return true;
  return normalizedName.startsWith("proxy-") || normalizedName.startsWith("sec-");
}

function charsetOf(mime: string | null | undefined): string | null {
  if (!mime) return null;
  const extracted = extractMimeType(mime);
  const parsed = parseMimeType(extracted || mime);
  return parsed?.parameters.get("charset") ?? null;
}

export function xhrTextResponse(
  buf: ArrayBuffer,
  responseType: string,
  overrideMime: string | undefined,
  responseMime: string | null,
): string {
  const bytes = new Uint8Array(buf);
  let label = "utf-8";
  if (responseType === "json") {
  } else if (bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) label = "utf-8";
  else if (bytes[0] === 0xfe && bytes[1] === 0xff) label = "utf-16be";
  else if (bytes[0] === 0xff && bytes[1] === 0xfe) label = "utf-16le";
  else label = charsetOf(overrideMime) ?? charsetOf(responseMime) ?? "utf-8";
  try {
    return new NativeTextDecoder(label).decode(bytes);
  } catch {
    return new NativeTextDecoder("utf-8").decode(bytes);
  }
}

export interface XhrDocumentParseInput {
  bytes: ArrayBuffer;
  kind: "xml" | "html";
  essence: string;
  charset: string | null;
  url: string;
  responseType: string;
  overrideMimeType: string | undefined;
  headerMime: string | null;
}

export type XhrEventHandlerRegistrar = (
  brand: abstract new (...args: never[]) => EventTarget,
  types: readonly string[],
) => void;

export interface InstallXhrOptions {
  isWorker?: boolean;
  onActivityChange?: (delta: 1 | -1) => void;
  defineEventHandlers?: XhrEventHandlerRegistrar;
  parseDocument?: (input: XhrDocumentParseInput) => unknown;
}

const workerEventHandlerSlots = new WeakMap<object, Map<string, unknown>>();

// Native EventTarget.dispatchEvent automatically invokes `this["on" + event.type]`, so storing
// the handler slot without a duplicate addEventListener fires each handler once.
function defineWorkerEventHandlerAttributes(
  brand: abstract new (...args: never[]) => EventTarget,
  types: readonly string[],
): void {
  for (const type of types) {
    Object.defineProperty(brand.prototype, "on" + type, {
      configurable: true,
      enumerable: true,
      get(this: unknown): unknown {
        if (!(this instanceof brand)) throw new TypeError("Illegal invocation");
        return workerEventHandlerSlots.get(this)?.get(type) ?? null;
      },
      set(this: unknown, value: unknown): void {
        if (!(this instanceof brand)) throw new TypeError("Illegal invocation");
        let slots = workerEventHandlerSlots.get(this);
        if (value === null || (typeof value !== "object" && typeof value !== "function")) {
          slots?.delete(type);
          return;
        }
        if (!slots) {
          slots = new Map();
          workerEventHandlerSlots.set(this, slots);
        }
        slots.set(type, value);
      },
    });
  }
}

function createXhrEvent(name: string): unknown {
  try {
    return new (shimEventCtor("Event"))(name);
  } catch {
    try {
      return new ksGlobal.Event(name);
    } catch {
      return null;
    }
  }
}

function resolveRequestBaseUrl(): string | undefined {
  try {
    const base = ksGlobal.document?.baseURI;
    if (base !== undefined) return base;
  } catch {}
  try {
    return ksGlobal.location?.href;
  } catch {
    return undefined;
  }
}

function isUtf8EncodedBody(body: unknown): boolean {
  if (typeof body === "string") return true;
  if (body instanceof URLSearchParams) return true;
  const RealmUSP: unknown = ksGlobalByKey["URLSearchParams"];
  return typeof RealmUSP === "function" && body instanceof RealmUSP;
}

// XHR send() rewrites a non-UTF-8 charset parameter on an author-set Content-Type to UTF-8 when
// the body is encoded as UTF-8, while leaving an already-UTF-8 header byte-for-byte intact.
function reconcileUtf8ContentType(headers: Headers): void {
  const current = headers.get("content-type");
  if (current === null) return;
  const parsed = parseMimeType(current);
  if (!parsed) return;
  const charset = parsed.parameters.get("charset");
  if (charset === undefined || charset.toLowerCase() === "utf-8") return;
  parsed.parameters.set("charset", "UTF-8");
  headers.set("content-type", serializeParsedMimeType(parsed));
}

export function installXMLHttpRequest(options?: InstallXhrOptions): void {
  if (typeof ksGlobalByKey["XMLHttpRequest"] === "function") return;

  const isWorker = options?.isWorker === true;
  const onActivityChange = options?.onActivityChange;
  const parseDocumentHook = options?.parseDocument;
  const registerEventHandlers = options?.defineEventHandlers ?? defineWorkerEventHandlerAttributes;

  const EventTargetConstructor: typeof EventTarget = globalThis.EventTarget;

  class XMLHttpRequestCls extends EventTargetConstructor {
    declare readyState: number;
    declare status: number;
    declare statusText: string;
    declare responseURL: string;
    declare timeout: number;
    declare withCredentials: boolean;
    declare upload: unknown;
    declare _responseType: string;
    declare _text: string;
    declare _buf: ArrayBuffer | null;
    declare _resHeaders: Headers | null;
    declare _reqHeaders: Array<[string, string]>;
    declare _sent: boolean;
    declare _async: boolean;
    declare _abortedFlag: boolean;
    declare _timedOut: boolean;
    declare _method: string;
    declare _url: string;
    declare _overrideMimeType: string | undefined;
    declare _gen: number;
    declare _ctrl: AbortController | null | undefined;
    declare _jsonCache: unknown;
    declare _blobCache: unknown;
    declare _documentCache: unknown;
    declare _releaseActivity: (() => void) | null;

    constructor() {
      super();
      this.readyState = 0;
      this.status = 0;
      this.statusText = "";
      this.responseURL = "";
      this.timeout = 0;
      this.withCredentials = false;
      this.upload = new EventTargetConstructor();
      this._responseType = "";
      this._text = "";
      this._buf = null;
      this._resHeaders = null;
      this._reqHeaders = [];
      this._sent = false;
      this._async = true;
      this._abortedFlag = false;
      this._timedOut = false;
      this._method = "";
      this._url = "";
      this._overrideMimeType = undefined;
      this._gen = 0;
      this._ctrl = null;
      this._releaseActivity = null;
    }

    _fire(name: string): void {
      const event = createXhrEvent(name);
      if (event) {
        try {
          Reflect.apply(this.dispatchEvent, this, [event]);
        } catch {}
      }
    }

    _rsc(nextState: number): void {
      this.readyState = nextState;
      this._fire("readystatechange");
    }

    _endActivity(): void {
      const release = this._releaseActivity;
      this._releaseActivity = null;
      if (release) release();
    }

    get responseType(): string {
      return this._responseType;
    }

    set responseType(v: string) {
      if (isWorker && v === "document") return;
      if (!XHR_RESPONSE_TYPES.has(v)) return;
      if (this.readyState === 3 || this.readyState === 4) {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.responseType: state is LOADING or DONE",
          "InvalidStateError",
        );
      }
      if (!isWorker && !this._async && this.readyState !== 0) {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.responseType: synchronous request in Window",
          "InvalidAccessError",
        );
      }
      this._responseType = v;
    }

    get response(): unknown {
      const responseType = this._responseType;
      if (responseType === "" || responseType === "text") return this._text;
      if (this.readyState !== 4) return null;
      if (responseType === "arraybuffer") return this._buf;
      if (responseType === "blob") {
        if (this._blobCache === undefined) {
          const BlobCtor = ksGlobal.Blob;
          if (this._buf && typeof BlobCtor === "function") {
            const mime = this._finalMimeString();
            const blob = new BlobCtor([this._buf], { type: mime });
            setBlobMimeType(blob, mime);
            this._blobCache = blob;
          } else {
            this._blobCache = null;
          }
        }
        return this._blobCache;
      }
      if (responseType === "json") {
        if (this._jsonCache === undefined) {
          try {
            this._jsonCache = JSON.parse(this._text);
          } catch {
            this._jsonCache = null;
          }
        }
        return this._jsonCache;
      }
      if (responseType === "document") return this._documentResponse();
      return null;
    }

    get responseText(): string {
      const responseType = this._responseType;
      if (responseType !== "" && responseType !== "text") {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.responseText: responseType is '" + responseType + "'",
          "InvalidStateError",
        );
      }
      return this._text;
    }

    get responseXML(): unknown {
      const responseType = this._responseType;
      if (responseType !== "" && responseType !== "document") {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.responseXML: responseType is '" + responseType + "'",
          "InvalidStateError",
        );
      }
      return this._documentResponse();
    }

    // https://xhr.spec.whatwg.org/#document-response
    _documentResponse(): unknown {
      if (isWorker || this.readyState !== 4) return null;
      if (this._documentCache === undefined) this._documentCache = this._parseDocument();
      return this._documentCache;
    }

    _parseDocument(): unknown {
      if (!parseDocumentHook) return null;
      // A network error, a HEAD request and a null-body status have no body, so no document.
      if (this._resHeaders === null || this._method === "HEAD") return null;
      if (this.status === 204 || this.status === 205 || this.status === 304) return null;
      const kind = this._documentKind();
      const bytes = this._buf;
      if (kind === null || bytes === null) return null;
      const { essence, charset } = this._finalMime();
      return parseDocumentHook({
        bytes,
        kind,
        essence,
        charset,
        url: this.responseURL || this._url,
        responseType: this._responseType,
        overrideMimeType: this._overrideMimeType,
        headerMime: this._headerMime(),
      });
    }

    // The parser a document response needs: XML for an XML MIME type, HTML for text/html with
    // responseType "document", and none otherwise.
    _documentKind(): "xml" | "html" | null {
      if (isWorker) return null;
      const responseType = this._responseType;
      if (responseType !== "" && responseType !== "document") return null;
      const { essence } = this._finalMime();
      if (essence === "text/xml" || essence === "application/xml" || essence.endsWith("+xml")) {
        return "xml";
      }
      return essence === "text/html" && responseType === "document" ? "html" : null;
    }

    // https://xhr.spec.whatwg.org/#final-mime-type: an invalid override becomes
    // application/octet-stream; a missing or invalid Content-Type becomes text/xml.
    _finalMimeString(): string {
      if (this._overrideMimeType !== undefined) return this._overrideMimeType;
      return extractMimeType(this._headerMime()) || "text/xml";
    }

    _finalMime(): { essence: string; charset: string | null } {
      const parsed = parseMimeType(this._finalMimeString());
      if (!parsed) return { essence: "text/xml", charset: null };
      return { essence: parsed.essence, charset: parsed.parameters.get("charset") ?? null };
    }

    _headerMime(): string | null {
      try {
        return this._resHeaders?.get("content-type") ?? null;
      } catch {
        return null;
      }
    }

    open(method: unknown, url: unknown, async_?: unknown): void {
      const requestMethod = String(method == null ? "" : method).toUpperCase();
      if (requestMethod === "CONNECT" || requestMethod === "TRACE" || requestMethod === "TRACK") {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.open: forbidden method " + requestMethod,
          "SecurityError",
        );
      }
      const raw = url == null || url === "" ? "about:blank" : String(url);
      let resolved: URL;
      try {
        resolved = new URL(raw, resolveRequestBaseUrl());
      } catch {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.open: '" + raw + "' is not a valid URL.",
          "SyntaxError",
        );
      }
      if (!isWorker && async_ === false && (this.timeout !== 0 || this._responseType !== "")) {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.open: synchronous request with timeout or responseType in Window",
          "InvalidAccessError",
        );
      }
      try {
        this._ctrl?.abort();
      } catch {}
      this._endActivity();
      this._gen = (this._gen | 0) + 1;
      this._method = requestMethod;
      this._url = resolved.toString();
      this._async = async_ !== false;
      this._reqHeaders = [];
      this._sent = false;
      this._abortedFlag = false;
      this._timedOut = false;
      this.status = 0;
      this.statusText = "";
      this._text = "";
      this._buf = null;
      this._resHeaders = null;
      this._blobCache = undefined;
      this._jsonCache = undefined;
      this._documentCache = undefined;
      this._rsc(1);
    }

    setRequestHeader(name: unknown, value: unknown): void {
      if (this.readyState !== 1 || this._sent) {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.setRequestHeader: state is not OPENED",
          "InvalidStateError",
        );
      }
      // SAFETY: SandboxOutbound also blocks forged UA-owned request headers.
      if (this._reqHeaders && !isForbiddenRequestHeader(String(name))) {
        this._reqHeaders.push([String(name), String(value)]);
      }
    }

    _finishError(gen: number, kind: string): void {
      if (this._gen !== gen) return;
      this.status = 0;
      this._rsc(4);
      this._fire(kind);
      this._fire("loadend");
    }

    _sendBlob(gen: number, url: string, method: string, releaseActivity: () => void): void {
      const blob = state.blobUrls.get(url);
      void (async () => {
        try {
          if (!blob || method !== "GET") {
            this._finishError(gen, "error");
            return;
          }
          const buf = await blob.arrayBuffer();
          if (this._gen !== gen) return;
          this.status = 200;
          this.statusText = "OK";
          this.responseURL = url;
          this._resHeaders = newHeaders({
            "content-type": blob.type || "",
            "content-length": String(blob.size ?? 0),
          });
          this._rsc(2);
          this._rsc(3);
          this._buf = buf;
          if (this._wantsText()) {
            this._text = xhrTextResponse(
              buf,
              this._responseType,
              this._overrideMimeType,
              blob.type || null,
            );
          }
          this._rsc(4);
          this._fire("load");
          this._fire("loadend");
        } catch {
          this._finishError(gen, "error");
        } finally {
          releaseActivity();
        }
      })();
    }

    send(body?: unknown): void {
      if (this.readyState !== 1 || this._sent) {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.send: state is not OPENED",
          "InvalidStateError",
        );
      }
      // Sync XHR cannot be supported: workerd has no primitive that blocks the JS thread on
      // network I/O (no Atomics.wait, threads or nested event loop). The sync WPTs are SKIP.
      if (!this._async) {
        this._sent = true;
        try {
          console.warn("[kitesurf] sync XHR is not supported; send() ignored");
        } catch {}
        return;
      }
      this._sent = true;
      const gen = (this._gen = (this._gen | 0) + 1);
      const url = this._url;
      const method = this._method || "GET";
      let released = false;
      const releaseActivity = (): void => {
        if (released) return;
        released = true;
        if (this._releaseActivity === releaseActivity) this._releaseActivity = null;
        onActivityChange?.(-1);
      };
      this._releaseActivity = releaseActivity;
      onActivityChange?.(1);
      this._fire("loadstart");
      if (url && url.slice(0, 5) === "blob:") {
        this._sendBlob(gen, url, method, releaseActivity);
        return;
      }
      let ctrl: AbortController | null = null;
      try {
        ctrl = new ksGlobal.AbortController();
      } catch {}
      this._ctrl = ctrl;
      let timeoutTimer: ReturnType<typeof setTimeout> | null = null;
      if (this.timeout > 0 && ctrl) {
        try {
          timeoutTimer = nativeSetTimeout(() => {
            this._timedOut = true;
            try {
              ctrl.abort();
            } catch {}
          }, this.timeout);
        } catch {}
      }
      // A page may replace the Headers global, so the request uses the class captured before
      // page script ran; its prototype's append still drops forbidden method overrides.
      const headers = newHeaders();
      for (const [n, v] of this._reqHeaders || []) {
        try {
          headers.append(n, v);
        } catch {}
      }
      headers.set("x-kitesurf-credentials", this.withCredentials ? "include" : "same-origin");
      const init: RequestInit = { method, headers };
      if (method !== "GET" && method !== "HEAD" && body != null) {
        if (isUtf8EncodedBody(body)) reconcileUtf8ContentType(headers);
        init.body = body as BodyInit;
      }
      if (ctrl) init.signal = ctrl.signal;
      void (async () => {
        try {
          const response = await trustedFetch(url, init, {
            resourceType: "XHR",
            initiator: "script",
          });
          const responseBuffer = await response.arrayBuffer();
          if (timeoutTimer !== null) nativeClearTimeout(timeoutTimer);
          if (this._gen !== gen) return;
          this.status = response.status;
          this.statusText = response.statusText || "";
          this.responseURL = response.url || url;
          this._resHeaders = response.headers;
          this._rsc(2);
          this._rsc(3);
          // responseType is fixed from LOADING on. A document is parsed from the bytes.
          const responseType = this._responseType;
          if (
            responseType === "arraybuffer" ||
            responseType === "blob" ||
            this._documentKind() !== null
          ) {
            this._buf = responseBuffer;
          }
          if (this._wantsText()) {
            this._text = xhrTextResponse(
              responseBuffer,
              responseType,
              this._overrideMimeType,
              response.headers.get("content-type"),
            );
          }
          this._rsc(4);
          this._fire("load");
          this._fire("loadend");
        } catch {
          if (timeoutTimer !== null) nativeClearTimeout(timeoutTimer);
          if (this._gen !== gen || this._abortedFlag) return;
          this._finishError(gen, this._timedOut ? "timeout" : "error");
        } finally {
          releaseActivity();
        }
      })();
    }

    // A document response decodes the bytes itself, so only these types read text.
    _wantsText(): boolean {
      const responseType = this._responseType;
      return responseType === "" || responseType === "text" || responseType === "json";
    }

    abort(): void {
      this._abortedFlag = true;
      this._gen = (this._gen | 0) + 1;
      try {
        this._ctrl?.abort();
      } catch {}
      this._endActivity();
      if (this._sent && this.readyState !== 4) {
        this.readyState = 4;
        this._fire("readystatechange");
        this._fire("abort");
        this._fire("loadend");
      }
      this.readyState = 0;
      this._sent = false;
      this.status = 0;
    }

    overrideMimeType(mime: unknown): void {
      if (this.readyState === 3 || this.readyState === 4) {
        throw new ksGlobal.DOMException(
          "XMLHttpRequest.overrideMimeType: state is LOADING or DONE",
          "InvalidStateError",
        );
      }
      const parsed = parseMimeType(String(mime == null ? "" : mime));
      this._overrideMimeType = parsed
        ? serializeParsedMimeType(parsed)
        : "application/octet-stream";
    }

    getResponseHeader(name: unknown): string | null {
      const responseHeaders = this._resHeaders;
      if (!responseHeaders) return null;
      if (isForbiddenResponseHeader(String(name))) return null;
      try {
        return responseHeaders.get(String(name));
      } catch {
        return null;
      }
    }

    getAllResponseHeaders(): string {
      const responseHeaders = this._resHeaders;
      if (!responseHeaders) return "";
      let out = "";
      try {
        for (const [headerName, headerValue] of responseHeaders.entries()) {
          if (isForbiddenResponseHeader(headerName)) continue;
          out += headerName + ": " + headerValue + "\r\n";
        }
      } catch {}
      return out;
    }
  }

  const XHR_CONSTS = { UNSENT: 0, OPENED: 1, HEADERS_RECEIVED: 2, LOADING: 3, DONE: 4 };
  for (const [name, value] of Object.entries(XHR_CONSTS)) {
    Reflect.set(XMLHttpRequestCls, name, value);
    Reflect.set(XMLHttpRequestCls.prototype, name, value);
  }
  registerEventHandlers(XMLHttpRequestCls, XHR_EVENT_TYPES);
  try {
    Object.defineProperty(XMLHttpRequestCls, "name", { value: "XMLHttpRequest" });
  } catch {}
  ksGlobalByKey["XMLHttpRequest"] = XMLHttpRequestCls;
  if (typeof ksGlobalByKey["XMLHttpRequestEventTarget"] !== "function") {
    ksGlobalByKey["XMLHttpRequestEventTarget"] = EventTargetConstructor;
  }
  if (typeof ksGlobal.XMLHttpRequestUpload !== "function") {
    ksGlobal.XMLHttpRequestUpload = EventTargetConstructor;
  }
}
