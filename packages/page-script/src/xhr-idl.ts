// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Owns the XMLHttpRequest WebIDL hierarchy. Interface objects, readyState constants and event
// handler attributes live where the IDL puts them (on the prototypes, enumerable), while every
// per-instance value stays in a WeakMap so no own data property leaks onto an instance.
// https://xhr.spec.whatwg.org/

import { decodeHtmlBytes, encodingFromContentType } from "@kitesurf/dom-shim/html-encoding";
import type { BrowserEnvEventTarget } from "./browser-env-idl.ts";
import { extractMimeType, serializeMimeType } from "./mime-type.ts";
import { newHeaders } from "./native-http.ts";
import { ksGlobal, ksGlobalByKey, shimEventCtor, state } from "./state.ts";
import type { ShimEventCtors } from "./state.ts";
import { trustedFetch } from "./trusted-fetch.ts";

const UNSENT = 0;
const OPENED = 1;
const HEADERS_RECEIVED = 2;
const LOADING = 3;
const DONE = 4;

const XHR_CONSTANTS = {
  UNSENT,
  OPENED,
  HEADERS_RECEIVED,
  LOADING,
  DONE,
} as const;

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

// Every header the Fetch spec reserves from page script, plus the forbidden prefix rules.
const FORBIDDEN_REQUEST_HEADERS = new Set([
  "accept-charset",
  "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method",
  "available-dictionary",
  "connection",
  "content-length",
  "cookie",
  "cookie2",
  "date",
  "dictionary-id",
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

const METHOD_OVERRIDE_HEADERS = new Set([
  "x-http-method",
  "x-http-method-override",
  "x-method-override",
]);
const FORBIDDEN_METHODS = new Set(["CONNECT", "TRACE", "TRACK"]);
const NORMALIZED_METHODS = new Set(["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"]);

const HTTP_TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const HTTP_WHITESPACE_EDGES = /^[ \t\r\n]+|[ \t\r\n]+$/g;
const INVALID_HEADER_VALUE = /[\0\r\n]/;
const NON_BYTE_STRING = /[^\u0000-\u00ff]/;

// A page may replace any of these globals before it issues a request.
const NativeTextDecoder = ksGlobal.TextDecoder;
const NativeTextEncoder = ksGlobal.TextEncoder;
const nativeSetTimeout = setTimeout;
const nativeClearTimeout = clearTimeout;

// Distinguishes the shim's own `super()` calls from page code that tries to construct an
// interface whose IDL says it is not constructible.
const INTERNAL_CONSTRUCT_TOKEN = Symbol("ks-xhr-internal");

const XML_DECLARATION_LIMIT = 256;
const XML_ENCODING_PATTERN =
  /^<\?xml[\t\n\r ][^?]*encoding[\t\n\r ]*=[\t\n\r ]*(?:"([^"]+)"|'([^']+)')/;

const XML_FALLBACK_MIME: XhrMimeType = {
  serialized: "text/xml",
  essence: "text/xml",
  charset: null,
};

const OCTET_STREAM_MIME: XhrMimeType = {
  serialized: "application/octet-stream",
  essence: "application/octet-stream",
  charset: null,
};

export interface XhrMimeType {
  /** The MIME type serialized by the MIME Sniffing standard. */
  serialized: string;
  /** The serialized type/subtype, lowercased. */
  essence: string;
  /** The canonical encoding named by a `charset` parameter, or null when absent or unusable. */
  charset: string | null;
}

export interface XhrProgressEventInit {
  lengthComputable?: boolean;
  loaded?: number;
  total?: number;
}

export type XhrProgressEventCtor = new (type: string, init?: XhrProgressEventInit) => Event;

export interface XhrEventTargetCtor {
  new (): BrowserEnvEventTarget;
  readonly prototype: object;
}

export interface XhrInstallDeps {
  /** Base EventTarget constructor; defaults to `ksGlobal.EventTarget`. */
  EventTarget?: XhrEventTargetCtor;
  /**
   * Parses an XML document response. Supplied by `globals.ts` from `XmlDocument.parse` and
   * `xmlDocumentFromHandle`. When omitted, XML document responses are `null`.
   */
  parseXml?: (bytes: Uint8Array, charset: string | null, url: string, essence: string) => unknown;
  /** Fetch implementation; defaults to `trustedFetch`. */
  fetch?: typeof trustedFetch;
  /** Override Window vs Worker detection, which defaults to probing `ksGlobal.document`. */
  isWindow?: boolean;
  /** Optional ProgressEvent constructor; defaults to the shim's, then `ksGlobal.ProgressEvent`. */
  ProgressEvent?: XhrProgressEventCtor;
}

/**
 * The interface-object shape the XHR constructors satisfy: a non-generic subclass constructor
 * is not assignable to workers-types' generic `typeof EventTarget`.
 */
export type XhrInterfaceObject = abstract new (...args: never[]) => EventTarget;

export interface XhrInterfaces {
  XMLHttpRequestEventTarget: XhrInterfaceObject;
  XMLHttpRequestUpload: XhrInterfaceObject;
  XMLHttpRequest: new () => EventTarget;
}

interface XhrContext {
  readonly fetch: typeof trustedFetch;
  readonly parseXml: XhrInstallDeps["parseXml"];
  readonly isWindow: boolean;
  readonly progressEvent: XhrProgressEventCtor | undefined;
}

interface RequestHeaderEntry {
  name: string;
  value: string;
}

interface PreparedBody {
  payload: BodyInit | null;
  byteLength: number;
  defaultContentType: string | null;
  adjustCharset: boolean;
}

interface XhrState {
  readyState: number;
  status: number;
  statusText: string;
  responseURL: string;
  timeout: number;
  withCredentials: boolean;
  upload: EventTarget;
  responseType: string;
  text: string;
  buf: ArrayBuffer | null;
  resHeaders: Headers | null;
  // Combining duplicates here both matches the XHR spec and bounds the list by unique names.
  reqHeaders: Map<string, RequestHeaderEntry>;
  sent: boolean;
  async: boolean;
  abortedFlag: boolean;
  timedOut: boolean;
  method: string;
  url: string;
  overrideMime: XhrMimeType | null;
  uploadListenerFlag: boolean;
  uploadComplete: boolean;
  gen: number;
  ctrl: AbortController | null;
  timeoutTimer: number | null;
  jsonCache: unknown;
  blobCache: Blob | null | undefined;
  documentCache: unknown;
}

type KsEventInstance = InstanceType<ShimEventCtors["Event"]>;

type HandlerSlot = { fn: object; wrapper: (this: EventTarget, event: Event) => unknown };
const eventHandlerSlots = new WeakMap<object, Map<string, HandlerSlot>>();
const xhrStates = new WeakMap<object, XhrState>();

function isHttpWhitespaceCode(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0d || code === 0x20;
}

function trimHttpWhitespace(value: string): string {
  return value.replace(HTTP_WHITESPACE_EDGES, "");
}

/** The next top-level `;`, ignoring separators inside quoted parameter values. */
function nextParameterSeparator(value: string, from: number): number {
  let quoted = false;
  for (let index = from; index < value.length; index += 1) {
    const char = value[index];
    if (char === "\\") {
      index += 1;
      continue;
    }
    if (char === '"') {
      quoted = !quoted;
      continue;
    }
    if (!quoted && char === ";") return index;
  }
  return -1;
}

/** The raw `charset` parameter of a serialized MIME type, or null when it has none. */
function charsetParameterOf(serialized: string): string | null {
  let start = serialized.indexOf(";");
  while (start >= 0) {
    const end = nextParameterSeparator(serialized, start + 1);
    const segment = serialized.slice(start + 1, end < 0 ? serialized.length : end);
    const equals = segment.indexOf("=");
    if (equals > 0 && segment.slice(0, equals) === "charset") return segment.slice(equals + 1);
    start = end;
  }
  return null;
}

function adjustCharsetParameter(segment: string): string {
  const equals = segment.indexOf("=");
  if (equals < 0) return segment;
  if (segment.slice(0, equals).trim().toLowerCase() !== "charset") return segment;
  let start = equals + 1;
  while (start < segment.length && isHttpWhitespaceCode(segment.charCodeAt(start))) start += 1;
  let end = segment.length;
  while (end > start && isHttpWhitespaceCode(segment.charCodeAt(end - 1))) end -= 1;
  if (end === start) return segment;
  const token = segment.slice(start, end);
  const quoted = token.length >= 2 && token[0] === '"' && token[token.length - 1] === '"';
  const value = quoted ? token.slice(1, -1) : token;
  if (value.toLowerCase() === "utf-8") return segment;
  return segment.slice(0, start) + "UTF-8" + segment.slice(end);
}

/** Replace only a non-UTF-8 `charset` parameter value, keeping the rest of the header verbatim. */
export function adjustContentTypeCharsetToUtf8(headerValue: string): string {
  let separator = nextParameterSeparator(headerValue, 0);
  if (separator < 0) return headerValue;
  let out = headerValue.slice(0, separator);
  let start = separator + 1;
  for (;;) {
    const end = nextParameterSeparator(headerValue, start);
    const segment = headerValue.slice(start, end < 0 ? headerValue.length : end);
    out += ";" + adjustCharsetParameter(segment);
    if (end < 0) return out;
    start = end + 1;
  }
}

export function parseXhrMimeType(input: string): XhrMimeType | null {
  const serialized = serializeMimeType(input);
  if (serialized === "") return null;
  return {
    serialized,
    essence: serialized.split(";", 1)[0] ?? serialized,
    charset: encodingFromContentType(serialized),
  };
}

/** Sniff an XML declaration's encoding from the first 256 bytes; ASCII-readable means UTF-8. */
export function sniffXmlEncoding(bytes: Uint8Array): string | null {
  const limit = Math.min(bytes.length, XML_DECLARATION_LIMIT);
  let prefix = "";
  for (let index = 0; index < limit; index += 1) {
    prefix += String.fromCharCode(bytes[index]);
  }
  const match = XML_ENCODING_PATTERN.exec(prefix);
  const label = match?.[1] ?? match?.[2];
  if (label === undefined) return null;
  try {
    const encoding = new NativeTextDecoder(label).encoding;
    return encoding === "utf-16be" || encoding === "utf-16le" ? "utf-8" : encoding;
  } catch {
    return null;
  }
}

/** Fetch's forbidden request headers, including value-dependent method-override headers. */
export function isForbiddenXhrRequestHeader(name: string, value: string): boolean {
  const normalized = name.toLowerCase();
  if (FORBIDDEN_REQUEST_HEADERS.has(normalized)) return true;
  if (normalized.startsWith("proxy-") || normalized.startsWith("sec-")) return true;
  if (!METHOD_OVERRIDE_HEADERS.has(normalized)) return false;
  for (const token of value.split(",")) {
    if (FORBIDDEN_METHODS.has(trimHttpWhitespace(token).toUpperCase())) return true;
  }
  return false;
}

// https://html.spec.whatwg.org/multipage/webappapis.html#event-handler-attributes
// The handler is a listener added when first set, so dispatch runs it in registration order with
// target and currentTarget set. [LegacyTreatNonObjectAsNull] keeps a non-callable object in the
// slot, which then does nothing when the event fires.
const xhrEventTargetBrands = new WeakSet<object>();

function defineEventHandlerAttributes(
  brand: abstract new (...args: never[]) => EventTarget,
  types: readonly string[],
  hasBrand: (receiver: object) => boolean,
): void {
  for (const type of types) {
    Object.defineProperty(brand.prototype, "on" + type, {
      configurable: true,
      enumerable: true,
      get(this: unknown) {
        if (typeof this !== "object" || this === null || !hasBrand(this)) {
          throw new TypeError("Illegal invocation");
        }
        return eventHandlerSlots.get(this)?.get(type)?.fn ?? null;
      },
      set(this: unknown, value: unknown) {
        if (typeof this !== "object" || this === null || !hasBrand(this)) {
          throw new TypeError("Illegal invocation");
        }
        let slots = eventHandlerSlots.get(this);
        const slot = slots?.get(type);
        if (value === null || (typeof value !== "object" && typeof value !== "function")) {
          if (slot && slots) {
            slots.delete(type);
            (this as EventTarget).removeEventListener(type, slot.wrapper);
          }
          return;
        }
        if (slot) {
          slot.fn = value;
          return;
        }
        if (!slots) {
          slots = new Map();
          eventHandlerSlots.set(this, slots);
        }
        const wrapper = function (this: EventTarget, event: Event) {
          const fn = eventHandlerSlots.get(this)?.get(type)?.fn;
          if (typeof fn !== "function") return;
          if (fn.call(this, event) === false) event.preventDefault();
        };
        slots.set(type, { fn: value, wrapper });
        (this as EventTarget).addEventListener(type, wrapper);
      },
    });
  }
}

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

function fireEvent(target: EventTarget, type: string): void {
  let event: KsEventInstance | null = null;
  try {
    event = new (shimEventCtor("Event"))(type);
  } catch {}
  if (event === null) return;
  try {
    Reflect.apply(target.dispatchEvent, target, [event]);
  } catch {}
}

// https://xhr.spec.whatwg.org/#fire-a-progress-event
function fireProgressEvent(
  ctx: XhrContext,
  target: EventTarget,
  type: string,
  loaded: number,
  total: number,
): void {
  const lengthComputable = total > 0 && Number.isFinite(total);
  let event: object | null = null;
  const ProgressEventCtor = ctx.progressEvent;
  if (ProgressEventCtor !== undefined) {
    try {
      event = new ProgressEventCtor(type, {
        lengthComputable,
        loaded,
        total: lengthComputable ? total : 0,
      });
    } catch {}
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

function setReadyState(target: EventTarget, s: XhrState, value: number): void {
  s.readyState = value;
  fireEvent(target, "readystatechange");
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

function isForbiddenResponseHeader(name: string): boolean {
  const normalized = name.toLowerCase();
  return normalized === "set-cookie" || normalized === "set-cookie2";
}

function headerMime(s: XhrState): string | null {
  try {
    return s.resHeaders?.get("content-type") ?? null;
  } catch {
    return null;
  }
}

function isXmlEssence(essence: string): boolean {
  return essence === "text/xml" || essence === "application/xml" || essence.endsWith("+xml");
}

// https://xhr.spec.whatwg.org/#final-mime-type: an override wins; otherwise the response MIME type,
// falling back to text/xml when the Content-Type is missing or unparseable.
function finalMime(s: XhrState): XhrMimeType {
  if (s.overrideMime !== null) return s.overrideMime;
  return parseXhrMimeType(extractMimeType(headerMime(s))) ?? XML_FALLBACK_MIME;
}

function mimeFor(s: XhrState): string {
  return finalMime(s).serialized;
}

function bomEncoding(bytes: Uint8Array): string | null {
  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    return "utf-8";
  }
  if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) return "utf-16be";
  if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) return "utf-16le";
  return null;
}

function decodeBytes(bytes: Uint8Array, label: string): string {
  try {
    return new NativeTextDecoder(label).decode(bytes);
  } catch {
    return new NativeTextDecoder("utf-8").decode(bytes);
  }
}

function finalEssence(overrideMime: XhrMimeType | null, responseMime: string | null): string {
  if (overrideMime !== null) return overrideMime.essence;
  return parseXhrMimeType(extractMimeType(responseMime))?.essence ?? XML_FALLBACK_MIME.essence;
}

// https://xhr.spec.whatwg.org/#text-response: BOM, then the response charset, then the override
// charset. An override that names a charset replaces the response's even when it is unusable.
function xhrTextResponse(
  buf: ArrayBuffer,
  responseType: string,
  overrideMime: XhrMimeType | null,
  responseMime: string | null,
): string {
  const bytes = new Uint8Array(buf);
  if (responseType === "json") return decodeBytes(bytes, "utf-8");
  const bom = bomEncoding(bytes);
  if (bom !== null) return decodeBytes(bytes, bom);
  const overrideCharset =
    overrideMime !== null && charsetParameterOf(overrideMime.serialized) !== null
      ? overrideMime.charset
      : undefined;
  let label =
    overrideCharset !== undefined
      ? overrideCharset
      : encodingFromContentType(extractMimeType(responseMime));
  if (
    label === null &&
    responseType === "" &&
    isXmlEssence(finalEssence(overrideMime, responseMime))
  ) {
    label = sniffXmlEncoding(bytes);
  }
  return decodeBytes(bytes, label ?? "utf-8");
}

// The parser a document response needs: XML for an XML MIME type, HTML for text/html with
// responseType "document", and none otherwise.
function documentKind(s: XhrState): "xml" | "html" | null {
  const responseType = s.responseType;
  if (responseType !== "" && responseType !== "document") return null;
  const { essence } = finalMime(s);
  if (isXmlEssence(essence)) return "xml";
  return essence === "text/html" && responseType === "document" ? "html" : null;
}

// https://xhr.spec.whatwg.org/#document-response
function parseDocument(s: XhrState, parseXml: XhrInstallDeps["parseXml"]): unknown {
  // A network error, a HEAD request and a null-body status have no body, so no document.
  if (s.resHeaders === null || s.method === "HEAD") return null;
  if (s.status === 204 || s.status === 205 || s.status === 304) return null;
  const kind = documentKind(s);
  const bytes = s.buf;
  if (kind === null || bytes === null) return null;
  const url = s.responseURL || s.url;
  if (kind === "xml") {
    if (bytes.byteLength === 0) return null;
    if (!parseXml) return null;
    const charset =
      s.overrideMime?.charset ?? encodingFromContentType(extractMimeType(headerMime(s)));
    return parseXml(new Uint8Array(bytes), charset, url, finalMime(s).essence);
  }
  const DOMParserCtor = ksGlobal.DOMParser;
  if (typeof DOMParserCtor !== "function") return null;
  // An override charset replaces the header's; an unusable one lets the meta prescan decide.
  let contentType = headerMime(s) ?? "";
  if (s.overrideMime !== null && charsetParameterOf(s.overrideMime.serialized) !== null) {
    contentType =
      s.overrideMime.charset === null ? "text/html" : "text/html;charset=" + s.overrideMime.charset;
  }
  const { html, charset } = decodeHtmlBytes(new Uint8Array(bytes), contentType);
  try {
    const doc: unknown = new DOMParserCtor().parseFromString(html, "text/html");
    if (typeof doc !== "object" || doc === null) return null;
    // The document's URL and characterSet come from the response, not the page.
    Object.defineProperty(doc, "_baseUrl", { value: url, configurable: true, writable: true });
    Object.defineProperty(doc, "_characterSet", {
      value: charset,
      configurable: true,
      writable: true,
    });
    return doc;
  } catch {
    return null;
  }
}

function documentResponse(s: XhrState, parseXml: XhrInstallDeps["parseXml"]): unknown {
  if (s.readyState !== DONE) return null;
  if (s.documentCache === undefined) s.documentCache = parseDocument(s, parseXml);
  return s.documentCache;
}

function normalizeMethod(value: unknown): string {
  const method = value === null || value === undefined ? "" : String(value);
  if (!HTTP_TOKEN.test(method)) {
    throw domException(
      "XMLHttpRequest.open: invalid method " + JSON.stringify(method),
      "SyntaxError",
    );
  }
  const upper = method.toUpperCase();
  return NORMALIZED_METHODS.has(upper) ? upper : method;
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

function serializeDocumentBody(body: object): string | null {
  const SerializerCtor = ksGlobal.XMLSerializer;
  if (typeof SerializerCtor === "function") {
    try {
      const serializer = new SerializerCtor();
      const serialize = Reflect.get(serializer, "serializeToString");
      if (typeof serialize === "function") {
        const markup: unknown = Reflect.apply(serialize, serializer, [body]);
        if (typeof markup === "string") return markup;
      }
    } catch {}
  }
  const documentElement: unknown = Reflect.get(body, "documentElement");
  if (typeof documentElement === "object" && documentElement !== null) {
    const outer: unknown = Reflect.get(documentElement, "outerHTML");
    if (typeof outer === "string") return outer;
  }
  return null;
}

// https://xhr.spec.whatwg.org/#the-send()-method body extraction and Content-Type negotiation.
function prepareRequestBody(body: unknown, method: string): PreparedBody {
  if (method === "GET" || method === "HEAD" || body === null || body === undefined) {
    return { payload: null, byteLength: 0, defaultContentType: null, adjustCharset: false };
  }
  const encoder = new NativeTextEncoder();
  if (typeof body === "string") {
    // TextEncoder replaces unpaired surrogates with U+FFFD, which is the USVString conversion.
    const bytes = encoder.encode(body);
    return {
      payload: bytes,
      byteLength: bytes.byteLength,
      defaultContentType: "text/plain;charset=UTF-8",
      adjustCharset: true,
    };
  }
  if (typeof URLSearchParams === "function" && body instanceof URLSearchParams) {
    const bytes = encoder.encode(body.toString());
    return {
      payload: bytes,
      byteLength: bytes.byteLength,
      defaultContentType: "application/x-www-form-urlencoded;charset=UTF-8",
      adjustCharset: true,
    };
  }
  const BlobCtor = ksGlobal.Blob;
  if (typeof BlobCtor === "function" && body instanceof BlobCtor) {
    return {
      payload: body,
      byteLength: body.size,
      defaultContentType: body.type !== "" ? body.type : null,
      adjustCharset: false,
    };
  }
  if (body instanceof ArrayBuffer) {
    const copy = new Uint8Array(body).slice();
    return {
      payload: copy,
      byteLength: copy.byteLength,
      defaultContentType: null,
      adjustCharset: false,
    };
  }
  if (ArrayBuffer.isView(body)) {
    const copy = new Uint8Array(body.buffer, body.byteOffset, body.byteLength).slice();
    return {
      payload: copy,
      byteLength: copy.byteLength,
      defaultContentType: null,
      adjustCharset: false,
    };
  }
  const FormDataCtor = ksGlobal.FormData;
  if (typeof FormDataCtor === "function" && body instanceof FormDataCtor) {
    return { payload: body, byteLength: 0, defaultContentType: null, adjustCharset: false };
  }
  if (typeof body === "object" && body !== null && Reflect.get(body, "nodeType") === 9) {
    const bytes = encoder.encode(serializeDocumentBody(body) ?? "");
    const isHtml = Reflect.get(body, "contentType") === "text/html";
    return {
      payload: bytes,
      byteLength: bytes.byteLength,
      defaultContentType: isHtml ? "text/html;charset=UTF-8" : "application/xml;charset=UTF-8",
      adjustCharset: true,
    };
  }
  const bytes = encoder.encode(String(body));
  return {
    payload: bytes,
    byteLength: bytes.byteLength,
    defaultContentType: "text/plain;charset=UTF-8",
    adjustCharset: true,
  };
}

function asProgressEventCtor(value: unknown): XhrProgressEventCtor | undefined {
  // SAFETY: only a function is used, and fireProgressEvent catches a mismatched signature.
  return typeof value === "function" ? (value as XhrProgressEventCtor) : undefined;
}

function resolveProgressEventCtor(
  override: XhrInstallDeps["ProgressEvent"],
): XhrProgressEventCtor | undefined {
  if (override !== undefined) return override;
  try {
    return asProgressEventCtor(shimEventCtor("ProgressEvent"));
  } catch {}
  return asProgressEventCtor(ksGlobalByKey.ProgressEvent);
}

// page-script installs XHR in its Window realm; a worker host passes isWindow: false. Probing
// `document` is unreliable because the Workers runtime has WorkerGlobalScope but no document.
function detectWindow(): boolean | undefined {
  try {
    if (typeof ksGlobal.document === "object" && ksGlobal.document !== null) return true;
  } catch {}
  return undefined;
}

// https://xhr.spec.whatwg.org/#request-error-steps
function finishError(
  ctx: XhrContext,
  target: EventTarget,
  s: XhrState,
  gen: number,
  kind: string,
): void {
  if (s.gen !== gen) return;
  const live = (): boolean => s.gen === gen;
  s.sent = false;
  resetResponseState(s);
  setReadyState(target, s, DONE);
  if (!live()) return;
  if (s.uploadListenerFlag && !s.uploadComplete) {
    s.uploadComplete = true;
    fireProgressEvent(ctx, s.upload, kind, 0, 0);
    if (!live()) return;
    fireProgressEvent(ctx, s.upload, "loadend", 0, 0);
    if (!live()) return;
  }
  fireProgressEvent(ctx, target, kind, 0, 0);
  if (!live()) return;
  fireProgressEvent(ctx, target, "loadend", 0, 0);
}

async function runBlobRequest(
  ctx: XhrContext,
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
      finishError(ctx, target, s, gen, "error");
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
    setReadyState(target, s, HEADERS_RECEIVED);
    if (!live()) return;
    const responseType = s.responseType;
    s.buf = buf;
    if (wantsText(s)) {
      s.text = xhrTextResponse(buf, responseType, s.overrideMime, blob.type || null);
    }
    setReadyState(target, s, LOADING);
    if (!live()) return;
    fireProgressEvent(ctx, target, "progress", buf.byteLength, buf.byteLength);
    if (!live()) return;
    setReadyState(target, s, DONE);
    if (!live()) return;
    s.sent = false;
    fireProgressEvent(ctx, target, "load", buf.byteLength, buf.byteLength);
    if (!live()) return;
    fireProgressEvent(ctx, target, "loadend", buf.byteLength, buf.byteLength);
  } catch {
    if (!live()) return;
    finishError(ctx, target, s, gen, "error");
  }
}

function wantsText(s: XhrState): boolean {
  // A document response decodes the bytes itself, so only these types read text.
  const responseType = s.responseType;
  return responseType === "" || responseType === "text" || responseType === "json";
}

function runFetchRequest(
  ctx: XhrContext,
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
      const response = await ctx.fetch(url, init, { resourceType: "XHR", initiator: "script" });
      const buffer = await response.arrayBuffer();
      clearTimeoutTimer(s);
      if (!live()) return;
      if (prepared.payload !== null && s.uploadListenerFlag && !s.uploadComplete) {
        s.uploadComplete = true;
        fireProgressEvent(ctx, s.upload, "progress", prepared.byteLength, prepared.byteLength);
        if (!live()) return;
        fireProgressEvent(ctx, s.upload, "load", prepared.byteLength, prepared.byteLength);
        if (!live()) return;
        fireProgressEvent(ctx, s.upload, "loadend", prepared.byteLength, prepared.byteLength);
        if (!live()) return;
      }
      s.status = response.status;
      s.statusText = response.statusText || "";
      s.responseURL = stripFragment(response.url || url);
      s.resHeaders = response.headers;
      setReadyState(target, s, HEADERS_RECEIVED);
      if (!live()) return;
      // responseType is fixed from LOADING on. A document is parsed from the bytes.
      const responseType = s.responseType;
      if (responseType === "arraybuffer" || responseType === "blob" || documentKind(s) !== null) {
        s.buf = buffer;
      }
      if (wantsText(s)) {
        s.text = xhrTextResponse(buffer, responseType, s.overrideMime, headerMime(s));
      }
      setReadyState(target, s, LOADING);
      if (!live()) return;
      const total = declaredContentLength(response.headers) ?? buffer.byteLength;
      fireProgressEvent(ctx, target, "progress", buffer.byteLength, total);
      if (!live()) return;
      setReadyState(target, s, DONE);
      if (!live()) return;
      s.sent = false;
      fireProgressEvent(ctx, target, "load", buffer.byteLength, total);
      if (!live()) return;
      fireProgressEvent(ctx, target, "loadend", buffer.byteLength, total);
    } catch {
      clearTimeoutTimer(s);
      if (!live()) return;
      if (s.abortedFlag) return;
      finishError(ctx, target, s, gen, s.timedOut ? "timeout" : "error");
    }
  })();
}

export function createXhrInterfaces(deps?: XhrInstallDeps): XhrInterfaces {
  const EventTargetBase: typeof EventTarget =
    deps?.EventTarget ?? (ksGlobal.EventTarget as typeof EventTarget);
  const ctx: XhrContext = {
    fetch: deps?.fetch ?? trustedFetch,
    parseXml: deps?.parseXml,
    isWindow: deps?.isWindow ?? detectWindow() ?? true,
    progressEvent: resolveProgressEventCtor(deps?.ProgressEvent),
  };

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
      if (ctx.isWindow && !s.async) {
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
      // Unknown values and worker "document" are ignored before the state checks throw.
      if (!RESPONSE_TYPES.has(requested)) return;
      if (!ctx.isWindow && requested === "document") return;
      if (s.readyState === LOADING || s.readyState === DONE) {
        throw domException(
          "XMLHttpRequest.responseType: state is LOADING or DONE",
          "InvalidStateError",
        );
      }
      if (ctx.isWindow && !s.async) {
        throw domException(
          "XMLHttpRequest.responseType: synchronous request",
          "InvalidAccessError",
        );
      }
      s.responseType = requested;
    }

    get response(): unknown {
      const s = requireXhrState(this);
      const responseType = s.responseType;
      if (responseType === "" || responseType === "text") return s.text;
      if (s.readyState !== DONE) return null;
      if (responseType === "arraybuffer") return s.buf;
      if (responseType === "blob") {
        if (s.blobCache === undefined) {
          const BlobCtor = ksGlobal.Blob;
          s.blobCache =
            s.buf !== null && typeof BlobCtor === "function"
              ? new BlobCtor([s.buf], { type: mimeFor(s) })
              : null;
        }
        return s.blobCache;
      }
      if (responseType === "json") {
        if (s.jsonCache === undefined) {
          try {
            s.jsonCache = JSON.parse(s.text);
          } catch {
            s.jsonCache = null;
          }
        }
        return s.jsonCache;
      }
      if (responseType === "document") return documentResponse(s, ctx.parseXml);
      return null;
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
      return documentResponse(s, ctx.parseXml);
    }

    open(
      method: unknown,
      url: unknown,
      async_: unknown = true,
      username: unknown = null,
      password: unknown = null,
    ): void {
      const s = requireXhrState(this);
      if (arguments.length < 2) {
        throw new TypeError(
          "Failed to execute 'open' on 'XMLHttpRequest': 2 arguments required, but only " +
            arguments.length +
            " present.",
        );
      }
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
      if (!requestAsync && ctx.isWindow && (s.timeout !== 0 || s.responseType !== "")) {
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
      s.status = 0;
      s.statusText = "";
      s.responseURL = "";
      s.text = "";
      s.buf = null;
      s.resHeaders = null;
      s.blobCache = undefined;
      s.jsonCache = undefined;
      s.documentCache = undefined;
      setReadyState(this, s, OPENED);
    }

    setRequestHeader(name: unknown, value: unknown): void {
      const s = requireXhrState(this);
      if (arguments.length < 2) {
        throw new TypeError(
          "Failed to execute 'setRequestHeader' on 'XMLHttpRequest': 2 arguments required, but " +
            "only " +
            arguments.length +
            " present.",
        );
      }
      if (s.readyState !== OPENED || s.sent) {
        throw domException(
          "XMLHttpRequest.setRequestHeader: state is not OPENED",
          "InvalidStateError",
        );
      }
      const headerName = name === null || name === undefined ? "" : String(name);
      if (!HTTP_TOKEN.test(headerName)) {
        throw domException(
          "XMLHttpRequest.setRequestHeader: invalid header name " + JSON.stringify(headerName),
          "SyntaxError",
        );
      }
      const headerValue = trimHttpWhitespace(String(value));
      if (INVALID_HEADER_VALUE.test(headerValue) || NON_BYTE_STRING.test(headerValue)) {
        throw domException(
          "XMLHttpRequest.setRequestHeader: invalid header value " + JSON.stringify(headerValue),
          "SyntaxError",
        );
      }
      // SAFETY: SandboxOutbound also blocks forged UA-owned request headers.
      if (isForbiddenXhrRequestHeader(headerName, headerValue)) return;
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
      const method = s.method || "GET";
      const prepared = prepareRequestBody(body, method);
      s.sent = true;
      const gen = (s.gen = (s.gen | 0) + 1);
      const url = s.url;
      s.uploadComplete = false;
      s.uploadListenerFlag = (eventHandlerSlots.get(s.upload)?.size ?? 0) > 0;
      const hasUploadBody = prepared.payload !== null;
      fireProgressEvent(ctx, this, "loadstart", 0, 0);
      if (s.gen !== gen) return;
      if (hasUploadBody && s.uploadListenerFlag) {
        fireProgressEvent(ctx, s.upload, "loadstart", 0, prepared.byteLength);
        if (s.gen !== gen) return;
      }
      if (url.slice(0, 5) === "blob:") {
        void runBlobRequest(ctx, this, s, gen, state.blobUrls.get(url), url, method);
        return;
      }
      runFetchRequest(ctx, this, s, gen, method, url, prepared);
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
        fireEvent(this, "readystatechange");
        if (s.gen === abortGen && s.uploadListenerFlag && !s.uploadComplete) {
          s.uploadComplete = true;
          fireProgressEvent(ctx, s.upload, "abort", 0, 0);
          if (s.gen === abortGen) fireProgressEvent(ctx, s.upload, "loadend", 0, 0);
        }
        if (s.gen === abortGen) fireProgressEvent(ctx, this, "abort", 0, 0);
        if (s.gen === abortGen) fireProgressEvent(ctx, this, "loadend", 0, 0);
      }
      // A listener that re-opened the request keeps its new state; otherwise abort ends at UNSENT.
      if (s.gen === abortGen) {
        s.readyState = UNSENT;
        s.sent = false;
      }
    }

    getResponseHeader(name: unknown): string | null {
      const s = requireXhrState(this);
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'getResponseHeader' on 'XMLHttpRequest': 1 argument required, but " +
            "only " +
            arguments.length +
            " present.",
        );
      }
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
      if (arguments.length < 1) {
        throw new TypeError(
          "Failed to execute 'overrideMimeType' on 'XMLHttpRequest': 1 argument required, but " +
            "only " +
            arguments.length +
            " present.",
        );
      }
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

  defineEventHandlerAttributes(XMLHttpRequestEventTarget, EVENT_TARGET_HANDLER_TYPES, (receiver) =>
    xhrEventTargetBrands.has(receiver),
  );
  defineEventHandlerAttributes(XMLHttpRequest, ["readystatechange"], (receiver) =>
    xhrStates.has(receiver),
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

  return {
    XMLHttpRequestEventTarget,
    XMLHttpRequestUpload,
    XMLHttpRequest,
  };
}

export function installXhr(deps?: XhrInstallDeps): XhrInterfaces {
  const interfaces = createXhrInterfaces(deps);
  for (const [name, value] of Object.entries(interfaces)) defineGlobal(name, value);
  return interfaces;
}
