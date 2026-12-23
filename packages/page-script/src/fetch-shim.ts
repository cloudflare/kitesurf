// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Wraps page fetch with gateway metadata, request validation, redirects, and response handling.

import { isDisallowedError } from "./defer-shim.ts";
import {
  cancelResponseBody,
  copyOwnEnumerable,
  defineOwn,
  hdrAppend,
  hdrDelete,
  hdrEntries,
  hdrGet,
  hdrHas,
  hdrSet,
  newHeaders,
  newNativePromise,
  newResponse,
  readerCancel,
  readerRead,
  requestHeaders,
  responseBody,
  responseHeaderGet,
  responseHeaderHas,
  responseHeaders,
  responseStatus,
  responseText,
  streamCancel,
  streamGetReader,
} from "./native-http.ts";
import { ksGlobal, ksGlobalByKey, state } from "./state.ts";
import { takeTrustedRequestMeta, type TrustedRequestMeta } from "./trusted-fetch.ts";
import { routeViaSession } from "./session-outbound.ts";
import { extractMimeType, serializeMimeType, setBlobMimeType } from "./mime-type.ts";
import { determineReferrer, parseReferrerPolicy } from "@kitesurf/script-gate/referrer-policy";
import { integrityMatches, parseIntegrity } from "@kitesurf/script-gate/sri";

// Capture before page code can replace Reflect.apply.
// Iterator calls keep the page-supplied method's receiver.
const nativeReflectApply = Reflect.apply;
const NativeUint8ArrayConstructor = Uint8Array;
const nativeTextEncoder = new TextEncoder();
// ignoreBOM keeps a leading U+FEFF, as the URL Standard urlencoded parser requires.
const nativeTextDecoder = new TextDecoder("utf-8", { fatal: false, ignoreBOM: true });
// Captured before page code can replace the constructors; urlencoded bodies parse through it.
const NativeURLSearchParams = URLSearchParams;
// The realm's own Uint8Array, reached through a value page code cannot swap for a subclass.
const NativeBufferUint8Array: Uint8ArrayConstructor = nativeTextEncoder.encode("")
  .constructor as Uint8ArrayConstructor;
const nativeJsonStringify = JSON.stringify;

/** A completed fetch, shaped for PerformanceResourceTiming's fetch entry. */
export interface FetchTimingSample {
  name: string;
  startTime: number;
  duration: number;
  initiatorType: string;
  responseStatus: number;
  contentType: string;
  encodedBodySize: number;
  decodedBodySize: number;
  transferSize: number;
}

let fetchTimingHook: ((sample: FetchTimingSample) => void) | null = null;

/** The performance timeline owns the receiver; this module only reports completed fetches. */
export function setFetchTimingHook(hook: ((sample: FetchTimingSample) => void) | null): void {
  fetchTimingHook = hook;
}

function fetchNowMs(): number {
  const performance = ksGlobal.performance;
  if (performance && typeof performance.now === "function") return performance.now();
  return Date.now();
}

function fetchInitiatorType(meta: TrustedRequestMeta | undefined): string {
  if (!meta) return "fetch";
  if (meta.resourceType === "XHR") return "xmlhttprequest";
  return "fetch";
}

function emitFetchTiming(
  response: Response,
  url: string,
  startTime: number,
  initiatorType: string,
  opaque: boolean,
): void {
  const hook = fetchTimingHook;
  if (!hook) return;
  const headers = responseHeaders(response);
  const contentType = opaque ? "" : (hdrGet(headers, "content-type") ?? "");
  const declaredLength = opaque ? 0 : Number(hdrGet(headers, "content-length") ?? "0");
  const bodySize = Number.isFinite(declaredLength) && declaredLength > 0 ? declaredLength : 0;
  const visibleStatus: unknown = Reflect.get(response, "status");
  const sample: FetchTimingSample = {
    name: url,
    startTime,
    duration: Math.max(0, fetchNowMs() - startTime),
    initiatorType,
    responseStatus: opaque
      ? 0
      : typeof visibleStatus === "number"
        ? visibleStatus
        : responseStatus(response),
    contentType,
    encodedBodySize: bodySize,
    decodedBodySize: bodySize,
    transferSize: bodySize,
  };
  try {
    hook(sample);
  } catch {}
}

export function pageOriginFromUrl(href: string): string {
  if (!href) return "";
  try {
    const url = new URL(href);
    if (url.protocol !== "http:" && url.protocol !== "https:") return "";
    if (!url.host) return "";
    return url.protocol + "//" + url.host;
  } catch {
    return "";
  }
}

const METHOD_OVERRIDE_HEADERS = new Set([
  "x-http-method",
  "x-http-method-override",
  "x-method-override",
]);

// Fetch §forbidden-request-header: names a page may never set on an outgoing request.
const FORBIDDEN_REQUEST_HEADER_NAMES = new Set([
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

const FETCH_FORBIDDEN_METHODS = new Set(["CONNECT", "TRACE", "TRACK"]);

function valueHasForbiddenMethod(value: string): boolean {
  if (typeof value !== "string") return false;
  const parts = value.split(",");
  for (const raw of parts) {
    const tok = raw.replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, "").toUpperCase();
    if (FETCH_FORBIDDEN_METHODS.has(tok)) return true;
  }
  return false;
}

function isForbiddenRequestHeaderName(lowerName: string): boolean {
  return (
    FORBIDDEN_REQUEST_HEADER_NAMES.has(lowerName) ||
    lowerName.startsWith("proxy-") ||
    lowerName.startsWith("sec-")
  );
}

// A method-override header is only forbidden when it names a method Fetch refuses.
function isForbiddenRequestHeader(name: string, value: string): boolean {
  const lowerName = name.toLowerCase();
  if (isForbiddenRequestHeaderName(lowerName)) return true;
  return METHOD_OVERRIDE_HEADERS.has(lowerName) && valueHasForbiddenMethod(value);
}

const MAX_HEADER_BYTE_STRING_CODE_POINT = 0xff;

function toHeaderByteString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  const string = String(value);
  for (let index = 0; index < string.length; index++) {
    if (string.charCodeAt(index) > MAX_HEADER_BYTE_STRING_CODE_POINT) {
      throw new TypeError("Header names and values must contain only byte code points");
    }
  }
  return string;
}

// RFC 9110 token: the only characters a header name or method may contain.
const HTTP_TOKEN_PATTERN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
const INVALID_HEADER_VALUE_BYTES = /[\0\r\n]/;

function isHttpWhitespaceCode(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0d || code === 0x20;
}

// Fetch strips HTTP whitespace from both ends of a value. Pointer scanning keeps a megabyte
// header value linear instead of letting a backtracking trim regex rescan it.
function normalizeHeaderValue(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isHttpWhitespaceCode(value.charCodeAt(start))) start++;
  while (end > start && isHttpWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

function toHeaderName(value: unknown): string {
  const name = toHeaderByteString(value);
  if (!HTTP_TOKEN_PATTERN.test(name)) {
    throw new TypeError(`Invalid header name: ${name}`);
  }
  return name;
}

function toHeaderValue(value: unknown): string {
  const normalized = normalizeHeaderValue(toHeaderByteString(value));
  if (INVALID_HEADER_VALUE_BYTES.test(normalized)) {
    throw new TypeError("Header values must not contain NUL, CR or LF");
  }
  return normalized;
}

function isObjectLike(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

// A Headers method's receiver brand check: the interface prototype is in the receiver's chain.
function isHeadersInstance(value: unknown, proto: object): value is Headers {
  return isObjectLike(value) && proto.isPrototypeOf(value);
}

function isIteratorResult(value: unknown): value is object {
  return isObjectLike(value);
}

// Read page-supplied iterator methods once and validate steps before accessing their fields.
function iterableFromMethod(target: object, method: Function): Iterable<unknown> {
  return {
    [Symbol.iterator]() {
      const iterator: unknown = nativeReflectApply(method, target, []);
      if (!isObjectLike(iterator)) {
        throw new TypeError("Sequence iterator is not an object");
      }
      const nextMethod: unknown = Reflect.get(iterator, "next", iterator);
      if (typeof nextMethod !== "function") {
        throw new TypeError("Sequence iterator next is not callable");
      }
      return {
        next(): IteratorResult<unknown> {
          const step: unknown = nativeReflectApply(nextMethod, iterator, []);
          if (!isIteratorResult(step)) {
            throw new TypeError("Iterator result is not an object");
          }
          const done: unknown = Reflect.get(step, "done", step);
          if (done) {
            return { done: true, value: undefined };
          }
          return { done: false, value: Reflect.get(step, "value", step) };
        },
        return(): IteratorResult<unknown> {
          // IteratorClose calls the source iterator's return with that iterator as receiver.
          const closeMethod: unknown = Reflect.get(iterator, "return", iterator);
          if (closeMethod === undefined || closeMethod === null) {
            return { done: true, value: undefined };
          }
          if (typeof closeMethod !== "function") {
            throw new TypeError("Sequence iterator return is not callable");
          }
          const closed: unknown = nativeReflectApply(closeMethod, iterator, []);
          if (!isIteratorResult(closed)) {
            throw new TypeError("Iterator result is not an object");
          }
          return { done: true, value: undefined };
        },
      };
    },
  };
}

function arrayFromUnknown(value: unknown): unknown[] {
  if (!isObjectLike(value)) {
    throw new TypeError("Sequence value is not iterable");
  }
  const iteratorMethod: unknown = Reflect.get(value, Symbol.iterator, value);
  if (typeof iteratorMethod !== "function") {
    throw new TypeError("Sequence value is not iterable");
  }
  const result: unknown = nativeReflectApply(Array.from, Array, [
    iterableFromMethod(value, iteratorMethod),
  ]);
  if (!Array.isArray(result)) {
    throw new TypeError("Sequence conversion did not return an array");
  }
  const values: unknown[] = result;
  return values;
}

// A record init is converted with own enumerable string keys only; a lone Symbol.toStringTag
// is still validated as a name so a page cannot smuggle a non-token key through.
function ownSymbolTagKey(record: object): symbol | undefined {
  const descriptor = Reflect.getOwnPropertyDescriptor(record, Symbol.toStringTag);
  return descriptor?.enumerable === true ? Symbol.toStringTag : undefined;
}

function normalizeHeaderInit(init: unknown): string[][] | null | undefined {
  if (init === null) return null;
  if (init === undefined) return undefined;
  if (!isObjectLike(init)) {
    throw new TypeError("Headers init must be an object");
  }
  const record: object = Object(init);
  const iterator: unknown = Reflect.get(record, Symbol.iterator, init);
  if (typeof iterator === "function") {
    const sequence = iterableFromMethod(record, iterator);
    return Array.from(sequence, (entry) => {
      const pair = arrayFromUnknown(entry);
      if (pair.length !== 2) {
        throw new TypeError("Header sequence entries must contain two values");
      }
      return [toHeaderName(pair[0]), toHeaderValue(pair[1])];
    });
  }

  const keys = Reflect.ownKeys(record);
  const symbolKey = keys.length === 0 ? ownSymbolTagKey(record) : undefined;
  if (symbolKey !== undefined) toHeaderName(symbolKey);
  const pairs: string[][] = [];
  for (const key of keys) {
    const descriptor = Reflect.getOwnPropertyDescriptor(record, key);
    if (!descriptor || descriptor.enumerable !== true) continue;
    const name = toHeaderName(key);
    pairs.push([name, toHeaderValue(Reflect.get(record, key, record))]);
  }
  return pairs;
}

function withNormalizedHeaderInit(init: unknown, nativeMethod?: string): unknown {
  if (!isObjectLike(init)) return init;
  let headersRead = false;
  let normalizedHeaders: string[][] | null | undefined;
  const source = init;
  const target: object = Object.create(null);
  return new Proxy(target, {
    get(_target, property) {
      if (property === "headers") {
        if (!headersRead) {
          normalizedHeaders = normalizeHeaderInit(Reflect.get(source, property, source));
          headersRead = true;
        }
        return normalizedHeaders;
      }
      // workerd only accepts its own method set, so a custom method reaches it as POST while
      // the Request keeps reporting the page's original spelling.
      if (property === "method" && nativeMethod !== undefined) return nativeMethod;
      const value: unknown = Reflect.get(source, property, source);
      return value;
    },
  });
}

const SHIM_MARKER = "__ksWrapped";

function isShimInstalled(constructor: unknown): boolean {
  return typeof constructor === "function" && Reflect.get(constructor, SHIM_MARKER) === true;
}

function markShimInstalled(constructor: Function): void {
  Reflect.set(constructor, SHIM_MARKER, true);
}

// Every wrapper exposes the native prototype, constructor, length and name, as a WebIDL
// interface object does; the marker keeps a second install from wrapping its own output.
function defineWrapper(Wrapper: Function, native: Function, name: string, length: number): void {
  const proto = native.prototype;
  Wrapper.prototype = proto;
  Object.defineProperty(proto, "constructor", {
    value: Wrapper,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(Wrapper, "prototype", {
    value: proto,
    writable: false,
    enumerable: false,
    configurable: false,
  });
  Object.defineProperty(Wrapper, "length", {
    value: length,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(Wrapper, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  markShimInstalled(Wrapper);
}

// The Fetch spec keeps a guard beside every Headers object; workerd exposes no equivalent, so
// the shim records the guards for the objects the page can build itself.
type HeadersGuard = "immutable" | "request" | "request-no-cors" | "response";

const headerGuards = new WeakMap<object, HeadersGuard>();

// Each successful mutation bumps the instance's epoch, so an iterator reuses its last header
// snapshot until the list changes instead of re-reading it on every step (O(N²)).
const headerEpochs = new WeakMap<object, number>();

function headersEpoch(headers: object): number {
  return headerEpochs.get(headers) ?? 0;
}

function bumpHeadersEpoch(headers: object): void {
  headerEpochs.set(headers, headersEpoch(headers) + 1);
}

// The WebSocket facade's own upgrade init is the only caller allowed to send Upgrade and
// Sec-WebSocket-Protocol through the shim's forbidden-header stripping. Page fetches never get it.
const trustedWebSocketUpgradeInits = new WeakSet<object>();

export function markTrustedWebSocketUpgrade<T extends object>(init: T): T {
  trustedWebSocketUpgradeInits.add(init);
  return init;
}

const WEBSOCKET_UPGRADE_HEADER_NAMES = new Set(["upgrade", "sec-websocket-protocol"]);

function isTrustedUpgradeHeader(name: string, preserveUpgradeHeaders: boolean): boolean {
  return preserveUpgradeHeaders && WEBSOCKET_UPGRADE_HEADER_NAMES.has(name.toLowerCase());
}

const FORBIDDEN_RESPONSE_HEADER_NAMES = new Set(["set-cookie", "set-cookie2"]);

// Fetch §no-CORS-safelisted request-header: no-cors requests may carry only these four names.
const NO_CORS_SAFELISTED_HEADER_NAMES = new Set([
  "accept",
  "accept-language",
  "content-language",
  "content-type",
]);

// A CORS-safelisted request-header adds `range`; it is never no-cors-safelisted.
const CORS_SAFELISTED_REQUEST_HEADER_NAMES = new Set([...NO_CORS_SAFELISTED_HEADER_NAMES, "range"]);

const CORS_SAFELISTED_CONTENT_TYPE_ESSENCES = new Set([
  "application/x-www-form-urlencoded",
  "multipart/form-data",
  "text/plain",
]);

// Fetch's CORS-unsafe request-header bytes: controls, DEL, and the separators a header parser
// could re-read.
const CORS_UNSAFE_REQUEST_HEADER_BYTE = /[\x00-\x08\x0A-\x1F\x7F"()<>?:@\[\\\]{}]/;
// accept-language and content-language accept only this smaller byte set.
const CORS_LANGUAGE_HEADER_PATTERN = /^[0-9A-Za-z *,\-.;=]*$/;
const MAX_CORS_SAFELISTED_HEADER_VALUE_LENGTH = 128;
// Fetch §CORS-preflight: the combined value of every CORS-safelisted request header.
const MAX_COMBINED_CORS_SAFELISTED_VALUE_LENGTH = 1024;

// Fetch's "simple range header value": `bytes=` then a numeric range whose start is not past
// its end. Only the CORS preflight check consults it; no-cors requests never carry range.
function isSimpleRangeHeaderValue(value: string): boolean {
  if (!/^bytes=[0-9]*-[0-9]*$/.test(value)) return false;
  const range = value.slice("bytes=".length);
  const dash = range.indexOf("-");
  const startText = range.slice(0, dash);
  const endText = range.slice(dash + 1);
  if (startText === "") return endText !== "";
  if (endText === "") return true;
  return Number(startText) <= Number(endText);
}

function isCorsSafelistedRequestHeader(name: string, value: string): boolean {
  if (!CORS_SAFELISTED_REQUEST_HEADER_NAMES.has(name)) return false;
  if (value.length > MAX_CORS_SAFELISTED_HEADER_VALUE_LENGTH) return false;
  switch (name) {
    case "accept":
      return !CORS_UNSAFE_REQUEST_HEADER_BYTE.test(value);
    case "accept-language":
    case "content-language":
      return CORS_LANGUAGE_HEADER_PATTERN.test(value);
    case "content-type": {
      if (CORS_UNSAFE_REQUEST_HEADER_BYTE.test(value)) return false;
      const essence = value.split(";")[0].trim().toLowerCase();
      return CORS_SAFELISTED_CONTENT_TYPE_ESSENCES.has(essence);
    }
    case "range":
      return isSimpleRangeHeaderValue(value);
    default:
      return false;
  }
}

function isNoCorsSafelistedRequestHeader(name: string, value: string): boolean {
  return NO_CORS_SAFELISTED_HEADER_NAMES.has(name) && isCorsSafelistedRequestHeader(name, value);
}

// The value total the no-cors guard caps at 1024 bytes. A set replaces the pending name's value;
// an append joins it with ", " exactly as Headers does.
function combinedCorsSafelistedLength(
  headers: Headers,
  pendingName?: string,
  pendingValue?: string,
  mode: "set" | "append" = "set",
): number {
  const target = pendingName?.toLowerCase();
  const fragment = pendingValue ?? "";
  let total = 0;
  let sawPending = false;
  for (const [name, value] of hdrEntries(headers)) {
    const lowerName = name.toLowerCase();
    if (!NO_CORS_SAFELISTED_HEADER_NAMES.has(lowerName)) continue;
    if (target !== undefined && lowerName === target) {
      sawPending = true;
      total += mode === "append" ? value.length + 2 + fragment.length : fragment.length;
      continue;
    }
    total += value.length;
  }
  if (target !== undefined && !sawPending) total += fragment.length;
  return total;
}

function sanitizeRequestHeaders(
  headers: Headers,
  guard: HeadersGuard,
  preserveUpgradeHeaders = false,
): void {
  let noCorsCombinedLength = 0;
  for (const [name, value] of hdrEntries(headers)) {
    if (isForbiddenRequestHeader(name, value)) {
      if (!isTrustedUpgradeHeader(name, preserveUpgradeHeaders)) hdrDelete(headers, name);
      continue;
    }
    if (guard !== "request-no-cors") continue;
    if (!isNoCorsSafelistedRequestHeader(name.toLowerCase(), value)) {
      hdrDelete(headers, name);
      continue;
    }
    // Fetch §2.2.2 also caps the combined value of every no-cors-safelisted header at 1024
    // bytes; a header that would push the total past it never enters the request's list.
    noCorsCombinedLength += value.length;
    if (noCorsCombinedLength > MAX_COMBINED_CORS_SAFELISTED_VALUE_LENGTH) {
      hdrDelete(headers, name);
      noCorsCombinedLength -= value.length;
    }
  }
}

function hasForbiddenRequestHeader(headers: Headers): boolean {
  for (const [name, value] of hdrEntries(headers)) {
    if (isForbiddenRequestHeader(name, value)) return true;
  }
  return false;
}

// Engine-owned carriers the gateway trusts; a page fetch may never smuggle one in.
const INTERNAL_REQUEST_HEADER_PREFIX = "x-kitesurf-";

function stripInternalRequestHeaders(headers: Headers): void {
  for (const [name] of hdrEntries(headers)) {
    if (name.toLowerCase().startsWith(INTERNAL_REQUEST_HEADER_PREFIX)) hdrDelete(headers, name);
  }
}

function mutableHeadersGuard(headers: Headers): HeadersGuard | undefined {
  const guard = headerGuards.get(headers);
  if (guard === "immutable") throw new TypeError("Can't modify immutable headers.");
  return guard;
}

interface HeadersMethods {
  get: Function;
  has: Function;
  set: Function;
  append: Function;
  delete: Function;
  getSetCookie?: Function;
}

function captureHeadersMethods(proto: object): HeadersMethods | null {
  const get: unknown = Reflect.get(proto, "get");
  const has: unknown = Reflect.get(proto, "has");
  const set: unknown = Reflect.get(proto, "set");
  const append: unknown = Reflect.get(proto, "append");
  const remove: unknown = Reflect.get(proto, "delete");
  const getSetCookie: unknown = Reflect.get(proto, "getSetCookie");
  if (
    typeof get !== "function" ||
    typeof has !== "function" ||
    typeof set !== "function" ||
    typeof append !== "function" ||
    typeof remove !== "function"
  ) {
    return null;
  }
  return {
    get,
    has,
    set,
    append,
    delete: remove,
    getSetCookie: typeof getSetCookie === "function" ? getSetCookie : undefined,
  };
}

function isForbiddenResponseHeader(name: string): boolean {
  return FORBIDDEN_RESPONSE_HEADER_NAMES.has(name.toLowerCase());
}

function isRequestGuard(guard: HeadersGuard | undefined): boolean {
  return guard === "request" || guard === "request-no-cors";
}

// workerd lacks Headers.getSetCookie on some paths; a response guard hides Set-Cookie entirely.
function collectSetCookieValues(headers: Headers): string[] {
  const values: string[] = [];
  for (const [name, value] of hdrEntries(headers)) {
    if (name.toLowerCase() === "set-cookie") values.push(value);
  }
  return values;
}

function installHeadersMethods(proto: Headers, native: HeadersMethods): void {
  proto.get = function get(this: Headers, name: string): string | null {
    if (arguments.length < 1) throw new TypeError("Headers.get requires a header name");
    const headerName = toHeaderName(name);
    // A "response" guard hides forbidden response headers even when an engine path stored one.
    if (headerGuards.get(this) === "response" && isForbiddenResponseHeader(headerName)) return null;
    return nativeReflectApply(native.get, this, [headerName]);
  };

  proto.has = function has(this: Headers, name: string): boolean {
    if (arguments.length < 1) throw new TypeError("Headers.has requires a header name");
    const headerName = toHeaderName(name);
    if (headerGuards.get(this) === "response" && isForbiddenResponseHeader(headerName))
      return false;
    return nativeReflectApply(native.has, this, [headerName]);
  };

  const nativeGetSetCookie = native.getSetCookie;
  const getSetCookie = function getSetCookie(this: Headers): string[] {
    if (!isHeadersInstance(this, proto)) throw new TypeError("Illegal invocation");
    if (headerGuards.get(this) === "response") return [];
    if (nativeGetSetCookie) return nativeReflectApply(nativeGetSetCookie, this, []) as string[];
    return collectSetCookieValues(this);
  };
  Object.defineProperty(getSetCookie, "name", { value: "getSetCookie", configurable: true });
  Object.defineProperty(getSetCookie, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "getSetCookie", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: getSetCookie,
  });

  proto.set = function set(this: Headers, name: string, value: string): void {
    if (arguments.length < 2) throw new TypeError("Headers.set requires a name and value");
    const headerName = toHeaderName(name);
    const headerValue = toHeaderValue(value);
    const guard = mutableHeadersGuard(this);
    if (isRequestGuard(guard) && isForbiddenRequestHeader(headerName, headerValue)) return;
    if (guard === "request-no-cors") {
      const lowerName = headerName.toLowerCase();
      if (!isNoCorsSafelistedRequestHeader(lowerName, headerValue)) return;
      if (
        combinedCorsSafelistedLength(this, lowerName, headerValue, "set") >
        MAX_COMBINED_CORS_SAFELISTED_VALUE_LENGTH
      ) {
        return;
      }
    }
    if (guard === "response" && isForbiddenResponseHeader(headerName)) {
      return;
    }
    nativeReflectApply(native.set, this, [headerName, headerValue]);
    bumpHeadersEpoch(this);
  };

  proto.append = function append(this: Headers, name: string, value: string): void {
    if (arguments.length < 2) throw new TypeError("Headers.append requires a name and value");
    const headerName = toHeaderName(name);
    const headerValue = toHeaderValue(value);
    const guard = mutableHeadersGuard(this);
    if (isRequestGuard(guard) && isForbiddenRequestHeader(headerName, headerValue)) return;
    if (guard === "request-no-cors") {
      const lowerName = headerName.toLowerCase();
      const existing = hdrGet(this, headerName);
      const combined = existing === null ? headerValue : `${existing}, ${headerValue}`;
      if (!isNoCorsSafelistedRequestHeader(lowerName, combined)) return;
      if (
        combinedCorsSafelistedLength(this, lowerName, headerValue, "append") >
        MAX_COMBINED_CORS_SAFELISTED_VALUE_LENGTH
      ) {
        return;
      }
    }
    if (guard === "response" && isForbiddenResponseHeader(headerName)) {
      return;
    }
    nativeReflectApply(native.append, this, [headerName, headerValue]);
    bumpHeadersEpoch(this);
  };

  const deleteHeader = function (this: Headers, name: string): void {
    if (arguments.length < 1) throw new TypeError("Headers.delete requires a header name");
    const headerName = toHeaderName(name);
    const guard = mutableHeadersGuard(this);
    if (isRequestGuard(guard) && isForbiddenRequestHeaderName(headerName.toLowerCase())) return;
    if (guard === "response" && isForbiddenResponseHeader(headerName)) return;
    if (
      guard === "request-no-cors" &&
      !NO_CORS_SAFELISTED_HEADER_NAMES.has(headerName.toLowerCase())
    ) {
      return;
    }
    nativeReflectApply(native.delete, this, [headerName]);
    bumpHeadersEpoch(this);
  };
  Object.defineProperty(deleteHeader, "name", { value: "delete" });
  proto.delete = deleteHeader;
}

type HeadersIterationKind = "key" | "value" | "key+value";

interface HeadersIteratorState {
  headers: Headers;
  kind: HeadersIterationKind;
  index: number;
  epoch: number;
  entries: Array<[string, string]>;
}

const headersIteratorStates = new WeakMap<object, HeadersIteratorState>();

// Fetch's Headers iterator is a positional cursor over the live header list, so a delete shifts
// the remaining pairs under it. The cached snapshot is re-read only when a mutation bumped the
// instance's epoch, which keeps an unmutated iteration O(N) and a mutated one fully live.
function createHeadersIteratorPrototype(): object {
  const arrayIteratorPrototype = Object.getPrototypeOf([][Symbol.iterator]());
  const iteratorPrototype: object = Object.create(Object.getPrototypeOf(arrayIteratorPrototype));
  Object.defineProperty(iteratorPrototype, "next", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: function next(this: object): IteratorResult<unknown> {
      const state = headersIteratorStates.get(this);
      if (!state) throw new TypeError("Illegal invocation");
      const epoch = headersEpoch(state.headers);
      if (epoch !== state.epoch) {
        state.entries = hdrEntries(state.headers);
        state.epoch = epoch;
      }
      const hideForbidden = headerGuards.get(state.headers) === "response";
      for (;;) {
        const entries = state.entries;
        if (state.index >= entries.length) return { done: true, value: undefined };
        const [name, value] = entries[state.index];
        state.index += 1;
        if (hideForbidden && isForbiddenResponseHeader(name)) continue;
        if (state.kind === "key") return { done: false, value: name };
        if (state.kind === "value") return { done: false, value };
        return { done: false, value: [name, value] };
      }
    },
  });
  Object.defineProperty(iteratorPrototype, Symbol.iterator, {
    configurable: true,
    enumerable: false,
    writable: true,
    value: function iterator(this: object): object {
      return this;
    },
  });
  return iteratorPrototype;
}

function installHeadersIterator(proto: Headers): void {
  const iteratorPrototype = createHeadersIteratorPrototype();

  const create = function create<T>(
    headers: Headers,
    kind: HeadersIterationKind,
  ): IterableIterator<T> {
    const iterator: IterableIterator<T> = Object.create(iteratorPrototype);
    headersIteratorStates.set(iterator, {
      headers,
      kind,
      index: 0,
      epoch: -1,
      entries: [],
    });
    return iterator;
  };

  proto.keys = function keys(this: Headers): IterableIterator<string> {
    return create<string>(this, "key");
  };
  proto.values = function values(this: Headers): IterableIterator<string> {
    return create<string>(this, "value");
  };
  proto.entries = function entries(this: Headers): IterableIterator<[string, string]> {
    return create<[string, string]>(this, "key+value");
  };
  Object.defineProperty(proto, Symbol.iterator, {
    configurable: true,
    enumerable: false,
    writable: true,
    value: proto.entries,
  });
  const forEach = function forEach(
    this: Headers,
    callback: (value: string, key: string, headers: Headers) => void,
    thisArg?: unknown,
  ): void {
    if (typeof callback !== "function") {
      throw new TypeError("Headers.forEach requires a callback function");
    }
    // The iterator re-reads the live header list when a mutation bumps the epoch, so mutations
    // during the callback are observed exactly as Fetch specifies.
    const iterator = create<[string, string]>(this, "key+value");
    for (;;) {
      const step = iterator.next();
      if (step.done) return;
      nativeReflectApply(callback, thisArg, [step.value[1], step.value[0], this]);
    }
  };
  Object.defineProperty(forEach, "length", { value: 1 });
  proto.forEach = forEach;
}

function removeHeadersMethod(proto: object, name: string): void {
  let current: object | null = proto;
  while (current && current !== Object.prototype) {
    if (Object.prototype.hasOwnProperty.call(current, name)) {
      Reflect.deleteProperty(current, name);
      return;
    }
    current = Object.getPrototypeOf(current) as object | null;
  }
}

function headersInitPairs(init: unknown): string[][] | undefined {
  // Unlike a RequestInit member, the constructor argument may not be null.
  if (init === null) throw new TypeError("Headers init must not be null");
  const pairs = normalizeHeaderInit(init);
  return pairs === null ? undefined : pairs;
}

function installHeadersConstructor(NativeHeaders: typeof Headers): void {
  function WrappedHeaders(this: unknown, init?: unknown): unknown {
    if (!new.target) {
      throw new TypeError("Failed to construct 'Headers': Please use the 'new' operator.");
    }
    return Reflect.construct(NativeHeaders, [headersInitPairs(init)], new.target);
  }
  defineWrapper(WrappedHeaders, NativeHeaders, "Headers", 0);
  ksGlobalByKey.Headers = WrappedHeaders;
}

function installHeadersShim(): void {
  const NativeHeaders = ksGlobal.Headers;
  if (typeof NativeHeaders !== "function" || isShimInstalled(NativeHeaders)) return;
  const proto = NativeHeaders.prototype;
  const native = captureHeadersMethods(proto);
  if (!native) return;
  // Workerd exposes a non-standard getAll(); Fetch has no such method.
  removeHeadersMethod(proto, "getAll");
  installHeadersMethods(proto, native);
  installHeadersIterator(proto);
  installHeadersConstructor(NativeHeaders);
}

const VALID_CACHE_MODES = new Set([
  "default",
  "no-store",
  "reload",
  "no-cache",
  "force-cache",
  "only-if-cached",
]);

function isWorkerdCacheMode(value: string): value is "no-store" | "no-cache" {
  return value === "no-store" || value === "no-cache";
}

// Set by installRequestShim: the prototype of every Request the shim constructs. A Request is a
// valid RequestInit source, but its members are prototype getters, so spreading one copies nothing.
let requestPrototype: object | null = null;
// Set by installResponseShim so Body methods can brand-check a Response receiver.
let responsePrototype: object | null = null;

function isRequestInstance(value: object): boolean {
  return requestPrototype !== null && requestPrototype.isPrototypeOf(value);
}

function isResponseInstance(value: object): boolean {
  return responsePrototype !== null && responsePrototype.isPrototypeOf(value);
}

// Fetch's bodyUsed is true once the body is disturbed. Workerd only reports its own disturbance,
// so the shim records the bodies it hands to a reader before the first read lands.
const disturbedRequests = new WeakSet<object>();
const disturbedResponses = new WeakSet<object>();
const requestHasBody = new WeakMap<object, boolean>();

function isRequestDisturbed(request: object): boolean {
  return disturbedRequests.has(request) || Reflect.get(request, "bodyUsed") === true;
}

function markBodyDisturbed(receiver: object): void {
  if (isRequestInstance(receiver)) disturbedRequests.add(receiver);
  else if (isResponseInstance(receiver)) disturbedResponses.add(receiver);
}

// Workerd rejects the cache modes, the "error" redirect mode, and non-empty integrity values it
// cannot honour; the shim validates and reports them on the Request instead.
function stripUnsupportedRequestInit(init: object): object {
  // A Request used as init keeps body, method and headers behind getters, so read its members.
  const source = isRequestInstance(init) ? requestInitMembers(init) : init;
  const cache: unknown = Reflect.get(source, "cache");
  const integrity: unknown = Reflect.get(source, "integrity");
  const redirect: unknown = Reflect.get(source, "redirect");
  const stripCache = cache !== undefined && !isWorkerdCacheMode(String(cache));
  const stripIntegrity = integrity !== undefined && String(integrity) !== "";
  const stripRedirect = redirect !== undefined && String(redirect) === "error";
  if (!stripCache && !stripIntegrity && !stripRedirect) return source;
  const strippedInit: Record<string, unknown> = { ...source };
  if (stripCache) delete strippedInit.cache;
  if (stripIntegrity) delete strippedInit.integrity;
  if (stripRedirect) delete strippedInit.redirect;
  return strippedInit;
}

const FORBIDDEN_REQUEST_METHODS = new Set(["CONNECT", "TRACE", "TRACK"]);
// Fetch §2.2.1 normalizes exactly these six to uppercase; any other token keeps the caller's case.
const NORMALIZED_HTTP_METHODS = new Set(["DELETE", "GET", "HEAD", "OPTIONS", "POST", "PUT"]);

function normalizeHttpMethod(raw: string): string {
  if (!HTTP_TOKEN_PATTERN.test(raw)) {
    throw new TypeError(`Invalid HTTP method string: ${raw}`);
  }
  const upper = raw.toUpperCase();
  if (FORBIDDEN_REQUEST_METHODS.has(upper)) {
    throw new TypeError(`Failed to construct 'Request': '${raw}' HTTP method is unsupported.`);
  }
  return NORMALIZED_HTTP_METHODS.has(upper) ? upper : raw;
}

function resolveRequestInput(input: unknown): unknown {
  if (isObjectLike(input) && isRequestInstance(input)) return input;
  if (typeof input === "string" || isObjectLike(input)) {
    const text = String(input);
    if (state.pageUrl) {
      try {
        return new URL(text, state.pageUrl).toString();
      } catch {
        return text;
      }
    }
    return text;
  }
  return input;
}

function requestUrlHasCredentials(resolvedInput: unknown): boolean {
  if (typeof resolvedInput !== "string" && !(resolvedInput instanceof URL)) return false;
  let url: URL;
  try {
    url = new URL(String(resolvedInput), state.pageUrl || undefined);
  } catch {
    // The native constructor reports a URL it cannot parse.
    return false;
  }
  return url.username !== "" || url.password !== "";
}

function installRequestShim(): typeof Request {
  const RealRequest = ksGlobal.Request;
  if (typeof RealRequest !== "function" || isShimInstalled(RealRequest)) return RealRequest;
  requestPrototype = RealRequest.prototype;

  function WrappedRequest(this: unknown, input: unknown, init?: unknown): Request {
    if (!new.target) {
      throw new TypeError("Failed to construct 'Request': Please use the 'new' operator.");
    }
    const resolvedInput = resolveRequestInput(input);
    if (init !== undefined && init !== null && !isObjectLike(init)) {
      throw new TypeError("Failed to construct 'Request': init must be an object.");
    }
    const requestInit: object | undefined = isObjectLike(init) ? init : undefined;
    const method = resolvedRequestMethod(input, requestInit);
    if (FORBIDDEN_REQUEST_METHODS.has(method.toUpperCase())) {
      throw new TypeError(`Failed to construct 'Request': '${method}' HTTP method is unsupported.`);
    }
    // workerd rejects any method outside its own set, so a custom one reaches it as POST and the
    // shim keeps the page's spelling for the `method` attribute.
    const nativeMethod = nativeRequestMethod(method);
    if (requestUrlHasCredentials(resolvedInput)) {
      throw new TypeError(
        "Failed to construct 'Request': Request URL must not include credentials.",
      );
    }
    const referrerState = requestReferrerState(input, requestInit);
    const initBody: unknown =
      requestInit === undefined ? undefined : Reflect.get(requestInit, "body");
    validateRequestBody(input, requestInit);
    const fields = resolveRequestFields(input, requestInit);
    const hasMethodMember =
      requestInit !== undefined && Reflect.get(requestInit, "method") !== undefined;
    const effectiveInit =
      requestInit === undefined
        ? undefined
        : withNormalizedHeaderInit(
            serializeFormDataBodyInInit(stripUnsupportedRequestInit(requestInit)),
            hasMethodMember ? nativeMethod : undefined,
          );
    const request: Request = Reflect.construct(
      RealRequest,
      [resolvedInput, effectiveInit],
      new.target ?? RealRequest,
    );
    // A Request constructed from another Request's body marks the source disturbed immediately;
    // the new Request reads through a proxy, so the source stream stays readable.
    if (
      initBody == null &&
      isObjectLike(input) &&
      isRequestInstance(input) &&
      (inputRequestBody(input) != null || requestHasBody.get(input) === true)
    ) {
      disturbedRequests.add(input);
    }
    requestReferrers.set(request, referrerState);
    snapshotRequestBlob(request, input);
    requestFields.set(request, fields);
    requestMethods.set(request, method);
    requestHasBody.set(request, inputRequestBody(request) != null);
    const headerList = request.headers;
    const guard: HeadersGuard = fields.mode === "no-cors" ? "request-no-cors" : "request";
    // A Request copied from another Request keeps that Request's guard; the shim only sanitizes
    // headers the page supplied, so a forbidden name already on the source is left to its guard.
    let inputCarriesForbidden = false;
    if (isObjectLike(input) && isRequestInstance(input)) {
      try {
        // isRequestInstance checked the prototype, so the object is a Request here.
        inputCarriesForbidden = hasForbiddenRequestHeader(requestHeaders(input as Request));
      } catch {}
    }
    if (inputCarriesForbidden) return request;
    const initCarriesForbidden = hasForbiddenRequestHeader(headerList);
    sanitizeRequestHeaders(headerList, guard);
    if (!initCarriesForbidden) headerGuards.set(headerList, guard);
    return request;
  }
  defineWrapper(WrappedRequest, RealRequest, "Request", 1);
  // Through the untyped view: a function constructor over RealRequest.prototype, which
  // TypeScript cannot see as `typeof Request`.
  ksGlobalByKey.Request = WrappedRequest;
  patchFormDataRealmCrossing(RealRequest.prototype);
  patchBodyBlobMimeType(RealRequest.prototype);
  installBodyPromiseMethods(RealRequest.prototype);
  installBodyBytes(RealRequest.prototype);
  installBodyMixinOwnProperties(RealRequest.prototype);
  installBodyText(RealRequest.prototype);
  installBodyJson(RealRequest.prototype);
  installBodyTextStream(RealRequest.prototype, isRequestInstance);
  installRequestAttributes(RealRequest.prototype);
  return ksGlobal.Request;
}

// Fetch's Request attributes. Workerd reports only some of them and ignores the matching
// RequestInit members, so the shim resolves them once and keeps them beside the native Request.
type RequestStringField =
  | "mode"
  | "credentials"
  | "cache"
  | "redirect"
  | "destination"
  | "priority"
  | "integrity"
  | "duplex";
type RequestBooleanField = "keepalive" | "isReloadNavigation" | "isHistoryNavigation";

interface RequestFields {
  mode: string;
  credentials: string;
  cache: string;
  redirect: string;
  destination: string;
  priority: string;
  integrity: string;
  duplex: string;
  keepalive: boolean;
  isReloadNavigation: boolean;
  isHistoryNavigation: boolean;
}

const STRING_REQUEST_FIELDS: readonly RequestStringField[] = [
  "mode",
  "credentials",
  "cache",
  "redirect",
  "destination",
  "priority",
  "integrity",
  "duplex",
];

const BOOLEAN_REQUEST_FIELDS: readonly RequestBooleanField[] = [
  "keepalive",
  "isReloadNavigation",
  "isHistoryNavigation",
];

const REQUEST_FIELD_DEFAULTS: Readonly<RequestFields> = Object.freeze({
  mode: "cors",
  credentials: "same-origin",
  cache: "default",
  redirect: "follow",
  destination: "",
  priority: "auto",
  integrity: "",
  duplex: "half",
  keepalive: false,
  isReloadNavigation: false,
  isHistoryNavigation: false,
});

const requestFields = new WeakMap<object, RequestFields>();
// The method the shim resolved, so a custom method keeps the page's original casing ("TacO").
const requestMethods = new WeakMap<object, string>();

type NativeRequestFieldGetter = (this: object) => unknown;

const nativeRequestFieldGetters = new Map<string, NativeRequestFieldGetter>();
const installedRequestFieldGetters = new Set<NativeRequestFieldGetter>();

const REQUEST_MODES = new Set(["same-origin", "no-cors", "cors"]);
const REQUEST_CREDENTIALS_MODES = new Set(["omit", "same-origin", "include"]);
const REQUEST_REDIRECT_MODES = new Set(["follow", "error", "manual"]);
const REQUEST_PRIORITIES = new Set(["high", "low", "auto"]);
const REQUEST_DUPLEX_MODES = new Set(["half", "full"]);
const NO_CORS_REQUEST_METHODS = new Set(["GET", "HEAD", "POST"]);
// workerd's Request constructor accepts only these methods and reports a rejected one as POST.
const WORKERD_REQUEST_METHODS = new Set([
  "CHECKOUT",
  "COPY",
  "DELETE",
  "GET",
  "HEAD",
  "LOCK",
  "MERGE",
  "MKACTIVITY",
  "MKCOL",
  "MOVE",
  "NOTIFY",
  "OPTIONS",
  "PATCH",
  "POST",
  "PROPFIND",
  "PROPPATCH",
  "PURGE",
  "PUT",
  "REPORT",
  "SEARCH",
  "SUBSCRIBE",
  "UNLOCK",
  "UNSUBSCRIBE",
]);

function toRequestMethod(value: unknown): string {
  return normalizeHttpMethod(toHeaderByteString(value));
}

function nativeRequestMethod(method: string): string {
  const upper = method.toUpperCase();
  return WORKERD_REQUEST_METHODS.has(upper) ? upper : "POST";
}

function resolvedRequestMethod(input: unknown, init: unknown): string {
  const initMethod: unknown = isObjectLike(init) ? Reflect.get(init, "method") : undefined;
  if (initMethod !== undefined) return toRequestMethod(initMethod);
  if (isObjectLike(input) && isRequestInstance(input)) {
    try {
      const inputMethod: unknown = Reflect.get(input, "method");
      if (typeof inputMethod === "string") return toRequestMethod(inputMethod);
    } catch {}
  }
  return "GET";
}

function inputRequestBody(input: unknown): unknown {
  if (!isObjectLike(input) || !isRequestInstance(input)) return undefined;
  try {
    return Reflect.get(input, "body");
  } catch {
    return undefined;
  }
}

function isLockedStream(body: unknown): boolean {
  return isStreamBody(body) && (body as ReadableStream<Uint8Array>).locked;
}

// Fetch §request-constructor: reject a body a GET/HEAD cannot carry and one the shim cannot read.
function validateRequestBody(input: unknown, init: unknown): void {
  const method = resolvedRequestMethod(input, init);
  const initBody: unknown = isObjectLike(init) ? Reflect.get(init, "body") : undefined;
  const inputIsRequest = isObjectLike(input) && isRequestInstance(input);
  const inputBody = inputRequestBody(input);
  const inputHasBody = inputIsRequest && (inputBody != null || requestHasBody.get(input) === true);
  if ((method === "GET" || method === "HEAD") && (initBody != null || inputHasBody)) {
    throw new TypeError(
      "Failed to construct 'Request': Request with GET/HEAD method cannot have body.",
    );
  }
  if (isLockedStream(initBody)) {
    throw new TypeError("Failed to construct 'Request': Request body stream is locked.");
  }
  if (inputIsRequest && initBody == null && inputHasBody) {
    if (isRequestDisturbed(input)) {
      throw new TypeError(
        "Failed to construct 'Request': Cannot construct a Request with a Request object that has already been used.",
      );
    }
    if (isLockedStream(inputBody)) {
      throw new TypeError("Failed to construct 'Request': Request body stream is locked.");
    }
  }
}

function findPropertyDescriptor(proto: object, name: string): PropertyDescriptor | undefined {
  const MAX_PROTOTYPE_DEPTH = 8;
  let current: object | null = proto;
  for (let depth = 0; current && depth < MAX_PROTOTYPE_DEPTH; depth++) {
    const descriptor = Object.getOwnPropertyDescriptor(current, name);
    if (descriptor) return descriptor;
    current = Object.getPrototypeOf(current) as object | null;
  }
  return undefined;
}

function findPrototypeGetter(proto: object, name: string): NativeRequestFieldGetter | undefined {
  const descriptor = findPropertyDescriptor(proto, name);
  return typeof descriptor?.get === "function" ? descriptor.get : undefined;
}

// An installed getter is the shim's own; reading through it would recurse or re-read the value
// the shim already resolved.
function readNativeField(getter: NativeRequestFieldGetter | undefined, receiver: object): unknown {
  if (!getter || installedRequestFieldGetters.has(getter)) return undefined;
  try {
    return nativeReflectApply(getter, receiver, []);
  } catch (error) {
    // A native getter's TypeError is the page's (an illegal receiver), not a missing value.
    if (error instanceof TypeError) throw error;
    return undefined;
  }
}

function readNativeFieldSafe(
  getter: NativeRequestFieldGetter | undefined,
  receiver: object,
): unknown {
  if (!getter || installedRequestFieldGetters.has(getter)) return undefined;
  try {
    return nativeReflectApply(getter, receiver, []);
  } catch {
    return undefined;
  }
}

function initialRequestFields(input: unknown): RequestFields {
  const stored = isObjectLike(input) ? requestFields.get(input) : undefined;
  if (stored) return { ...stored };
  const fields: RequestFields = { ...REQUEST_FIELD_DEFAULTS };
  if (!isObjectLike(input)) return fields;
  for (const name of STRING_REQUEST_FIELDS) {
    const value = readNativeFieldSafe(nativeRequestFieldGetters.get(name), input);
    if (typeof value === "string") fields[name] = value;
  }
  for (const name of BOOLEAN_REQUEST_FIELDS) {
    const value = readNativeFieldSafe(nativeRequestFieldGetters.get(name), input);
    if (typeof value === "boolean") fields[name] = value;
  }
  return fields;
}

function invalidRequestEnumValue(value: string, typeName: string): TypeError {
  return new TypeError(
    `Failed to construct 'Request': The provided value '${value}' is not a valid enum value of type ${typeName}.`,
  );
}

function readEnumMember(
  init: object,
  name: string,
  allowed: ReadonlySet<string>,
  typeName: string,
): string | null {
  const raw: unknown = Reflect.get(init, name);
  if (raw === undefined) return null;
  const value = String(raw);
  if (!allowed.has(value)) throw invalidRequestEnumValue(value, typeName);
  return value;
}

function readModeMember(init: object): string | null {
  const raw: unknown = Reflect.get(init, "mode");
  if (raw === undefined) return null;
  const value = String(raw);
  if (value === "navigate") {
    throw new TypeError("Failed to construct 'Request': The 'navigate' mode is not supported.");
  }
  if (!REQUEST_MODES.has(value)) throw invalidRequestEnumValue(value, "RequestMode");
  return value;
}

function resolveRequestFields(input: unknown, init: unknown): RequestFields {
  const fields = initialRequestFields(input);
  if (!isObjectLike(init)) return fields;

  if (Reflect.get(init, "window") != null) {
    throw new TypeError("Failed to construct 'Request': The 'window' member is not supported.");
  }

  const mode = readModeMember(init);
  if (mode !== null) fields.mode = mode;
  const credentials = readEnumMember(
    init,
    "credentials",
    REQUEST_CREDENTIALS_MODES,
    "RequestCredentials",
  );
  if (credentials !== null) fields.credentials = credentials;
  const redirect = readEnumMember(init, "redirect", REQUEST_REDIRECT_MODES, "RequestRedirect");
  if (redirect !== null) fields.redirect = redirect;
  const priority = readEnumMember(init, "priority", REQUEST_PRIORITIES, "RequestPriority");
  if (priority !== null) fields.priority = priority;
  const cache = readEnumMember(init, "cache", VALID_CACHE_MODES, "RequestCache");
  if (cache !== null) fields.cache = cache;
  const duplex = readEnumMember(init, "duplex", REQUEST_DUPLEX_MODES, "RequestDuplex");
  if (duplex === "full") {
    throw new TypeError("Failed to construct 'Request': The 'full' duplex mode is not supported.");
  }
  if (duplex !== null) fields.duplex = duplex;

  if (fields.cache === "only-if-cached" && fields.mode !== "same-origin") {
    throw new TypeError(
      "Failed to construct 'Request': 'only-if-cached' can be set only if 'mode' is 'same-origin'.",
    );
  }

  const keepalive: unknown = Reflect.get(init, "keepalive");
  if (keepalive !== undefined) fields.keepalive = Boolean(keepalive);
  const integrity: unknown = Reflect.get(init, "integrity");
  if (integrity !== undefined) fields.integrity = String(integrity);

  if (
    fields.mode === "no-cors" &&
    !NO_CORS_REQUEST_METHODS.has(resolvedRequestMethod(input, init))
  ) {
    throw new TypeError(
      "Failed to construct 'Request': mode 'no-cors' only permits GET, HEAD and POST.",
    );
  }

  const initBody: unknown = Reflect.get(init, "body");
  // Fetch requires an explicit duplex when the caller supplies a stream body; an inherited
  // stream body already carries the duplex its own Request was built with.
  if (isStreamBody(initBody) && duplex === null) {
    throw new TypeError(
      "Failed to construct 'Request': a stream body requires 'duplex' to be 'half'.",
    );
  }
  const body = initBody !== undefined ? initBody : inputRequestBody(input);
  if (fields.keepalive && isStreamBody(body)) {
    throw new TypeError(
      "Failed to construct 'Request': keepalive requests cannot have a stream body.",
    );
  }

  return fields;
}

// Fetch validates RequestInit.priority but exposes no priority attribute on Request, so the shim
// keeps the value in its own record without defining a prototype getter for it.
const REQUEST_ATTRIBUTE_FIELDS: readonly RequestStringField[] = STRING_REQUEST_FIELDS.filter(
  (name) => name !== "priority",
);

function installRequestFieldAttributes(proto: object): void {
  const defineFieldAttribute = (
    name: RequestStringField | RequestBooleanField,
    fallback: string | boolean,
    accepts: (value: unknown) => boolean,
  ): void => {
    const nativeGetter = findPrototypeGetter(proto, name);
    if (nativeGetter && !installedRequestFieldGetters.has(nativeGetter)) {
      nativeRequestFieldGetters.set(name, nativeGetter);
    }
    const getter = function (this: object): unknown {
      if (!isRequestInstance(this)) throw new TypeError("Illegal invocation");
      const fields = requestFields.get(this);
      if (fields) return fields[name];
      const value = readNativeField(nativeGetter, this);
      return accepts(value) ? value : fallback;
    };
    installedRequestFieldGetters.add(getter);
    Object.defineProperty(proto, name, {
      configurable: true,
      enumerable: true,
      get: getter,
    });
  };
  for (const name of REQUEST_ATTRIBUTE_FIELDS) {
    defineFieldAttribute(name, REQUEST_FIELD_DEFAULTS[name], (value) => typeof value === "string");
  }
  for (const name of BOOLEAN_REQUEST_FIELDS) {
    defineFieldAttribute(name, REQUEST_FIELD_DEFAULTS[name], (value) => typeof value === "boolean");
  }
}

// The native `method` getter reports workerd's normalized spelling, so the shim keeps the
// resolved method and falls back to the native value only for a Request it did not build.
function installRequestMethodAttribute(proto: object): void {
  const nativeGetter = findPrototypeGetter(proto, "method");
  const getter = function (this: object): string {
    if (!isRequestInstance(this)) throw new TypeError("Illegal invocation");
    const method = requestMethods.get(this);
    if (method !== undefined) return method;
    const value = readNativeField(nativeGetter, this);
    return typeof value === "string" ? value : "GET";
  };
  installedRequestFieldGetters.add(getter);
  Object.defineProperty(proto, "method", {
    configurable: true,
    enumerable: true,
    get: getter,
  });
}

// Fetch reports bodyUsed for a body the shim has handed to a reader before the first read lands.
// The native getter still supplies the brand check and any disturbance the runtime tracked.
function installBodyUsedAttribute(
  proto: object,
  isReceiver: (value: object) => boolean,
  disturbed: WeakSet<object>,
): void {
  const nativeGetter = findPrototypeGetter(proto, "bodyUsed");
  const getter = function (this: object): boolean {
    if (!isReceiver(this)) throw new TypeError("Illegal invocation");
    if (disturbed.has(this)) return true;
    const value = readNativeFieldSafe(nativeGetter, this);
    return value === true;
  };
  installedRequestFieldGetters.add(getter);
  Object.defineProperty(proto, "bodyUsed", {
    configurable: true,
    enumerable: true,
    get: getter,
  });
}

function installRequestAttributes(proto: object): void {
  installRequestReferrerAttributes(proto);
  installRequestFieldAttributes(proto);
  installRequestMethodAttribute(proto);
  installBodyUsedAttribute(proto, isRequestInstance, disturbedRequests);
  const realClone: unknown = Reflect.get(proto, "clone");
  if (typeof realClone !== "function") return;
  Reflect.set(proto, "clone", function clone(this: Request): unknown {
    if (isRequestDisturbed(this)) {
      throw new TypeError("Failed to execute 'clone' on 'Request': Request body is already used.");
    }
    if (this.body?.locked) {
      throw new TypeError("Failed to execute 'clone' on 'Request': Request body is locked.");
    }
    const copy: unknown = nativeReflectApply(realClone, this, []);
    if (!isObjectLike(copy)) return copy;
    const referrer = requestReferrers.get(this);
    if (referrer) requestReferrers.set(copy, { ...referrer });
    const blob = requestBlobs.get(this);
    if (blob) requestBlobs.set(copy, blob);
    const fields = requestFields.get(this);
    if (fields) requestFields.set(copy, { ...fields });
    const method = requestMethods.get(this);
    if (method !== undefined) requestMethods.set(copy, method);
    requestHasBody.set(copy, requestHasBody.get(this) === true);
    const guard = headerGuards.get(this.headers);
    const clonedHeaders: unknown = Reflect.get(copy, "headers");
    if (guard && isObjectLike(clonedHeaders)) headerGuards.set(clonedHeaders, guard);
    return copy;
  });
}

// workerd's Request omits `referrer` and `referrerPolicy`, so the shim keeps them per instance and
// sends a page-unforgeable `x-kitesurf-referrer` carrier with same-origin referrers only.
interface RequestReferrerState {
  // "client", "no-referrer", or a same-origin URL.
  referrer: string;
  policy: string;
  // Whether the page named the member, so fetch knows to send a carrier instead of leaving the
  // document's Referrer-Policy to the gateway.
  explicitReferrer: boolean;
  explicitPolicy: boolean;
}
const requestReferrers = new WeakMap<object, RequestReferrerState>();
// A Request built from a blob: URL keeps the Blob it resolved, so revoking the URL before fetch
// does not break a request that already opened it.
const requestBlobs = new WeakMap<object, Blob>();

function snapshotRequestBlob(request: Request, input: unknown): void {
  const inherited = isObjectLike(input) ? requestBlobs.get(input) : undefined;
  if (inherited) {
    requestBlobs.set(request, inherited);
    return;
  }
  const href = request.url;
  if (!BLOB_URL_PATTERN.test(href)) return;
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return;
  }
  url.hash = "";
  const blob = state.blobUrls.get(url.href);
  if (blob) requestBlobs.set(request, blob);
}

const REFERRER_POLICY_VALUES = new Set([
  "",
  "no-referrer",
  "no-referrer-when-downgrade",
  "same-origin",
  "origin",
  "strict-origin",
  "origin-when-cross-origin",
  "strict-origin-when-cross-origin",
  "unsafe-url",
]);

// RequestInit members; any of them present makes `init` non-empty,
// which resets an input Request's referrer to the client default.
const REQUEST_INIT_MEMBERS = [
  "method",
  "headers",
  "body",
  "referrer",
  "referrerPolicy",
  "mode",
  "credentials",
  "cache",
  "redirect",
  "integrity",
  "keepalive",
  "signal",
  "duplex",
  "priority",
  "window",
];

// Read a Request as the RequestInit dictionary a constructor treats it as: its members live
// behind prototype getters, so a spread copy would drop body, method and headers.
function requestInitMembers(request: object): Record<string, unknown> {
  const init: Record<string, unknown> = {};
  for (const name of REQUEST_INIT_MEMBERS) {
    const value: unknown = Reflect.get(request, name, request);
    if (value !== undefined) init[name] = value;
  }
  return init;
}

function requestReferrerState(input: unknown, init: unknown): RequestReferrerState {
  const inherited = input && typeof input === "object" ? requestReferrers.get(input) : undefined;
  const next: RequestReferrerState = inherited
    ? { ...inherited }
    : { referrer: "client", policy: "", explicitReferrer: false, explicitPolicy: false };
  if (!init || typeof init !== "object") return next;
  const member = (key: string): unknown => Reflect.get(init, key);
  if (REQUEST_INIT_MEMBERS.some((k) => member(k) !== undefined)) {
    next.referrer = "client";
    next.policy = "";
    next.explicitReferrer = false;
    next.explicitPolicy = false;
  }
  const referrerInit = member("referrer");
  if (referrerInit !== undefined) {
    const value = String(referrerInit);
    next.explicitReferrer = true;
    if (value === "") {
      next.referrer = "no-referrer";
    } else {
      let parsed: URL;
      try {
        parsed = new URL(value, state.pageUrl || undefined);
      } catch {
        throw new TypeError(
          `Failed to construct 'Request': Referrer '${value}' is not a valid URL.`,
        );
      }
      let pageOrigin = state.documentOrigin;
      // about:client, or a cross-origin URL, falls back to the client.
      next.referrer =
        parsed.href === "about:client" || parsed.origin !== pageOrigin ? "client" : parsed.href;
    }
  }
  const policyInit = member("referrerPolicy");
  if (policyInit !== undefined) {
    const policy = String(policyInit);
    if (!REFERRER_POLICY_VALUES.has(policy)) {
      throw new TypeError(
        `Failed to construct 'Request': The provided value '${policy}' is not a valid enum value of type ReferrerPolicy.`,
      );
    }
    next.policy = policy;
    next.explicitPolicy = true;
  }
  return next;
}

function installRequestReferrerAttributes(proto: object): void {
  if (Object.prototype.hasOwnProperty.call(proto, "referrer")) return;
  Object.defineProperty(proto, "referrer", {
    configurable: true,
    enumerable: true,
    get(this: object) {
      if (!isRequestInstance(this)) throw new TypeError("Illegal invocation");
      const r = requestReferrers.get(this)?.referrer ?? "client";
      if (r === "no-referrer") return "";
      return r === "client" ? "about:client" : r;
    },
  });
  Object.defineProperty(proto, "referrerPolicy", {
    configurable: true,
    enumerable: true,
    get(this: object) {
      if (!isRequestInstance(this)) throw new TypeError("Illegal invocation");
      return requestReferrers.get(this)?.policy ?? "";
    },
  });
}

// A statusText must be an HTTP reason-phrase: HTAB, SP, VCHAR and obs-text only.
const INVALID_REASON_PHRASE_BYTE = /[^\t\x20-\x7E\x80-\xFF]/;

function toReasonPhrase(value: unknown): string {
  const text = toHeaderByteString(value);
  if (INVALID_REASON_PHRASE_BYTE.test(text)) {
    throw new TypeError("Failed to construct 'Response': statusText is not a valid reason-phrase.");
  }
  return text;
}

const NULL_BODY_STATUSES = new Set([101, 103, 204, 205, 304]);

// WebIDL converts the status with ToNumber, then EnforceRange to an unsigned short.
function responseInitStatus(init: unknown): number | undefined {
  if (!isObjectLike(init)) return undefined;
  const status: unknown = Reflect.get(init, "status");
  if (status === undefined) return undefined;
  const numeric = Number(status);
  if (!Number.isFinite(numeric)) return 0;
  const integer = Math.trunc(numeric);
  return ((integer % 65536) + 65536) % 65536;
}

function validateResponseInit(init: unknown): string | undefined {
  if (!isObjectLike(init)) return undefined;
  const status = responseInitStatus(init);
  if (status !== undefined && (status < 200 || status > 599)) {
    throw new RangeError(
      `Failed to construct 'Response': The status provided (${status}) is outside the range [200, 599].`,
    );
  }
  const statusText: unknown = Reflect.get(init, "statusText");
  if (statusText !== undefined) return toReasonPhrase(statusText);
  return undefined;
}

// A null-body status response never carries a body, so the constructor must reject one. A locked
// stream cannot be extracted either, and Fetch rejects it before reading anything.
function validateResponseBody(status: number | undefined, body: unknown): void {
  if (body != null && status !== undefined && NULL_BODY_STATUSES.has(status)) {
    throw new TypeError(
      "Failed to construct 'Response': Response with null body status cannot have body.",
    );
  }
  if (isLockedStream(body)) {
    throw new TypeError("Failed to construct 'Response': Response body stream is locked.");
  }
}

function markResponseHeadersImmutable(response: Response): Response {
  headerGuards.set(response.headers, "immutable");
  return response;
}

// workerd's statusText getter reports the reason phrase a redirect fills in, and clone does not
// carry an own override, so the page-visible value lives beside the response.
const responseStatusTexts = new WeakMap<object, string>();
const STATUS_TEXT_LINE_BREAK = /[\r\n]/;

function setResponseStatusText(response: object, statusText: string): void {
  if (STATUS_TEXT_LINE_BREAK.test(statusText)) {
    throw new TypeError("Failed to construct 'Response': statusText is not a valid reason-phrase.");
  }
  responseStatusTexts.set(response, statusText);
}

function installResponseStatusText(proto: object): void {
  const nativeGetter = findPrototypeGetter(proto, "statusText");
  const getter = function (this: object): string {
    const stored = responseStatusTexts.get(this);
    if (stored !== undefined) return stored;
    const value = readNativeFieldSafe(nativeGetter, this);
    return typeof value === "string" ? value : "";
  };
  installedRequestFieldGetters.add(getter);
  Object.defineProperty(proto, "statusText", {
    configurable: true,
    enumerable: true,
    get: getter,
  });
}

// Workerd leaves the statics' Headers mutable, so their guards are recorded here.
function wrapResponseStatics(target: object, RealResponse: typeof Response): void {
  const realError: unknown = RealResponse.error;
  if (typeof realError === "function") {
    const error = function error(): Response {
      return markResponseHeadersImmutable(nativeReflectApply(realError, RealResponse, []));
    };
    Object.defineProperty(error, "name", { value: "error", configurable: true });
    Object.defineProperty(error, "length", { value: 0, configurable: true });
    Object.defineProperty(target, "error", {
      configurable: true,
      enumerable: true,
      writable: true,
      value: error,
    });
  }
  const realRedirect: unknown = RealResponse.redirect;
  if (typeof realRedirect === "function") {
    const redirect = function redirect(url: string | URL, status?: number): Response {
      // Fetch resolves the URL against the document's base URL; the native static does not.
      let resolvedUrl: string;
      try {
        resolvedUrl = new URL(String(url), state.document?.baseURI || state.pageUrl || undefined)
          .href;
      } catch {
        throw new TypeError(
          `Failed to execute 'redirect' on 'Response': Invalid URL: ${String(url)}`,
        );
      }
      if (status !== undefined && !REDIRECT_STATUSES.has(Number(status))) {
        throw new RangeError(
          `Failed to execute 'redirect' on 'Response': Invalid status code: ${String(status)}`,
        );
      }
      const response = nativeReflectApply(realRedirect, RealResponse, [
        resolvedUrl,
        status,
      ]) as Response;
      // Fetch specifies an empty statusText; workerd fills in the status reason phrase.
      setResponseStatusText(response, "");
      return markResponseHeadersImmutable(response);
    };
    Object.defineProperty(redirect, "name", { value: "redirect", configurable: true });
    Object.defineProperty(redirect, "length", { value: 1, configurable: true });
    Object.defineProperty(target, "redirect", {
      configurable: true,
      enumerable: true,
      writable: true,
      value: redirect,
    });
  }
}

const BODY_MIXIN_MEMBERS = [
  "arrayBuffer",
  "blob",
  "bytes",
  "formData",
  "json",
  "text",
  "body",
  "bodyUsed",
];

// workerd keeps the Body mixin on an intermediate prototype; WebIDL puts its members on Request
// and Response themselves, which the IDL checks read with getOwnPropertyDescriptor.
// Each interface including the mixin gets distinct accessor function objects per WebIDL §3.7.
function installBodyMixinOwnProperties(proto: object): void {
  for (const name of BODY_MIXIN_MEMBERS) {
    if (Object.prototype.hasOwnProperty.call(proto, name)) continue;
    const descriptor = findPropertyDescriptor(proto, name);
    if (!descriptor) continue;
    if ("get" in descriptor || "set" in descriptor) {
      const origGet = descriptor.get;
      const origSet = descriptor.set;
      const wrapped: PropertyDescriptor = {
        configurable: descriptor.configurable,
        enumerable: descriptor.enumerable,
      };
      if (origGet) {
        const get = function (this: unknown): unknown {
          return nativeReflectApply(origGet, this, []);
        };
        Object.defineProperty(get, "name", { value: origGet.name || `get ${name}` });
        wrapped.get = get;
      }
      if (origSet) {
        const set = function (this: unknown, value: unknown): void {
          nativeReflectApply(origSet, this, [value]);
        };
        Object.defineProperty(set, "name", { value: origSet.name || `set ${name}` });
        wrapped.set = set;
      }
      Object.defineProperty(proto, name, wrapped);
    } else {
      Object.defineProperty(proto, name, descriptor);
    }
  }
}

// Body.bytes() builds its Uint8Array in the receiver's realm. A value from another realm reports
// that realm's constructor, whose own Function constructor yields its global; a realm that forbids
// code generation keeps the shim's captured constructor.
const realmUint8Arrays = new WeakMap<Function, Uint8ArrayConstructor>();

function realmUint8ArrayConstructor(receiver: object): Uint8ArrayConstructor {
  const constructor: unknown = Reflect.get(receiver, "constructor");
  if (typeof constructor !== "function") return NativeUint8ArrayConstructor;
  const cached = realmUint8Arrays.get(constructor);
  if (cached) return cached;
  let resolved = NativeUint8ArrayConstructor;
  const realmFunction: unknown = Reflect.get(constructor, "constructor");
  if (typeof realmFunction === "function" && realmFunction !== Function) {
    try {
      const makeRealmGlobal: unknown = Reflect.apply(realmFunction, undefined, ["return this"]);
      if (typeof makeRealmGlobal === "function") {
        const realmGlobal: unknown = Reflect.apply(makeRealmGlobal, undefined, []);
        const candidate: unknown = isObjectLike(realmGlobal)
          ? Reflect.get(realmGlobal, "Uint8Array")
          : undefined;
        if (typeof candidate === "function") resolved = candidate as Uint8ArrayConstructor;
      }
    } catch {}
  }
  realmUint8Arrays.set(constructor, resolved);
  return resolved;
}

// A promise-returning Body method rejects with a TypeError when its receiver is not a Request or
// Response. workerd's native methods throw that synchronously, which idlharness reports as an
// uncaught exception instead of a rejected promise, so the shim converts the throw to a rejection
// and otherwise passes any receiver the interface brand check accepts straight through.
const BODY_PROMISE_METHODS = ["arrayBuffer", "bytes", "json"] as const;

function installBodyPromiseMethods(proto: object): void {
  for (const name of BODY_PROMISE_METHODS) {
    const native: unknown = Reflect.get(proto, name);
    if (typeof native !== "function") continue;
    const method = function (this: unknown): Promise<unknown> {
      try {
        return nativeReflectApply(native, this, []) as Promise<unknown>;
      } catch (error) {
        return newNativePromise<never>((_resolve, reject) => reject(error));
      }
    };
    Object.defineProperty(method, "name", { value: name });
    Object.defineProperty(method, "length", { value: 0 });
    Object.defineProperty(proto, name, {
      configurable: true,
      enumerable: true,
      writable: true,
      value: method,
    });
  }
}

// A string chunk stream over the same bytes; a streaming TextDecoder keeps BOM handling across
// chunk boundaries.
function bodyTextStream(body: ReadableStream<Uint8Array>): ReadableStream<string> {
  const reader = streamGetReader(body);
  const decoder = new TextDecoder("utf-8", { fatal: false, ignoreBOM: false });
  return new ReadableStream<string>({
    async pull(controller) {
      try {
        for (;;) {
          const step = await readerRead(reader);
          if (step.done) {
            const tail = decoder.decode();
            if (tail !== "") controller.enqueue(tail);
            controller.close();
            return;
          }
          const chunk = step.value;
          if (!(chunk instanceof Uint8Array)) continue;
          const text = decoder.decode(chunk, { stream: true });
          if (text !== "") {
            controller.enqueue(text);
            return;
          }
        }
      } catch (error) {
        readerCancel(reader, error);
        controller.error(new TypeError("Failed to read body"));
      }
    },
    cancel(reason) {
      readerCancel(reader, reason);
    },
  });
}

// The native body getter bypasses a clone's own copied `body`, so text() keeps reading the branch
// the runtime teed for it.
function installBodyText(proto: object): void {
  const nativeText: unknown = Reflect.get(proto, "text");
  if (typeof nativeText !== "function") return;
  const nativeArrayBuffer: unknown = Reflect.get(proto, "arrayBuffer");
  const bodyGetter = findPrototypeGetter(proto, "body");
  const text = function text(this: object): Promise<string> {
    // When Object.prototype.then is poisoned, any JS Promise<ArrayBuffer> is hijacked by
    // ECMA-262 PromiseResolve; delegate straight to native text() whose C++ Promise resolves
    // directly to a primitive string.
    if ("then" in Object.prototype) {
      return nativeReflectApply(nativeText, this, []) as Promise<string>;
    }
    return (async (): Promise<string> => {
      let body: unknown;
      try {
        body = bodyGetter ? nativeReflectApply(bodyGetter, this, []) : Reflect.get(this, "body");
      } catch (error) {
        throw error instanceof TypeError ? error : new TypeError("Illegal invocation");
      }
      if (Reflect.get(this, "bodyUsed") === true) {
        throw new TypeError("Body has already been consumed");
      }
      if (body === null || body === undefined) return "";
      if (!isStreamBody(body) || typeof nativeArrayBuffer !== "function") {
        return (await nativeReflectApply(nativeText, this, [])) as string;
      }
      if (body.locked) throw new TypeError("Body stream is locked");
      markBodyDisturbed(this);
      // Reading via native arrayBuffer() preserves exact stream error propagation, bad-chunk
      // rejection, and split-chunk UTF-8 BOM decoding.
      const buffer = (await nativeReflectApply(nativeArrayBuffer, this, [])) as ArrayBuffer;
      return new TextDecoder("utf-8", { fatal: false, ignoreBOM: false }).decode(
        new Uint8Array(buffer),
      );
    })();
  };
  Object.defineProperty(text, "name", { value: "text", configurable: true });
  Object.defineProperty(text, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "text", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: text,
  });
}

// Fetch §textStream: throw on an unusable body, return a fresh closed stream for a null body, and
// otherwise pipe the byte stream through a UTF-8 decoder that ignores Content-Type.
function installBodyTextStream(proto: object, isReceiver: (value: object) => boolean): void {
  if (Object.prototype.hasOwnProperty.call(proto, "textStream")) return;
  const textStream = function textStream(this: object): ReadableStream<string> {
    if (!isReceiver(this)) throw new TypeError("Illegal invocation");
    const body: unknown = Reflect.get(this, "body");
    if (Reflect.get(this, "bodyUsed") === true) {
      throw new TypeError("Body has already been consumed");
    }
    if (body === null || body === undefined) {
      return new ReadableStream<string>({
        start(controller) {
          controller.close();
        },
      });
    }
    if (!isStreamBody(body)) throw new TypeError("Body is not a readable stream");
    if (body.locked) throw new TypeError("Body stream is locked");
    markBodyDisturbed(this);
    return bodyTextStream(body);
  };
  Object.defineProperty(textStream, "name", { value: "textStream", configurable: true });
  Object.defineProperty(textStream, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "textStream", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: textStream,
  });
}

// Body.json() decodes the bytes itself so a UTF-8 BOM split across chunks is still stripped;
// the native json() sees the BOM as content and rejects. The same receiver checks and bodyUsed
// disturbance as text() apply.
function installBodyJson(proto: object): void {
  const nativeJson: unknown = Reflect.get(proto, "json");
  if (typeof nativeJson !== "function") return;
  const nativeArrayBuffer: unknown = Reflect.get(proto, "arrayBuffer");
  const bodyGetter = findPrototypeGetter(proto, "body");
  const json = function json(this: object): Promise<unknown> {
    // See text(): a poisoned Object.prototype.then hijacks any JS promise resolved with an object,
    // so delegate to native json() whose promise resolves to a parsed value directly.
    if ("then" in Object.prototype) {
      try {
        return nativeReflectApply(nativeJson, this, []) as Promise<unknown>;
      } catch (error) {
        return newNativePromise<never>((_resolve, reject) => reject(error));
      }
    }
    return (async (): Promise<unknown> => {
      let body: unknown;
      try {
        body = bodyGetter ? nativeReflectApply(bodyGetter, this, []) : Reflect.get(this, "body");
      } catch (error) {
        throw error instanceof TypeError ? error : new TypeError("Illegal invocation");
      }
      if (Reflect.get(this, "bodyUsed") === true) {
        throw new TypeError("Body has already been consumed");
      }
      if (body === null || body === undefined) {
        return await nativeReflectApply(nativeJson, this, []);
      }
      if (!isStreamBody(body) || typeof nativeArrayBuffer !== "function") {
        return await nativeReflectApply(nativeJson, this, []);
      }
      if (body.locked) throw new TypeError("Body stream is locked");
      markBodyDisturbed(this);
      const buffer = (await nativeReflectApply(nativeArrayBuffer, this, [])) as ArrayBuffer;
      const decoded = new TextDecoder("utf-8", { fatal: false, ignoreBOM: false }).decode(
        new NativeUint8ArrayConstructor(buffer),
      );
      return JSON.parse(decoded);
    })();
  };
  Object.defineProperty(json, "name", { value: "json", configurable: true });
  Object.defineProperty(json, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "json", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: json,
  });
}

function installBodyBytes(proto: object): void {
  const arrayBuffer: unknown = Reflect.get(proto, "arrayBuffer");
  if (typeof arrayBuffer !== "function") return;
  // The native bytes(), captured before this install replaces it, is the poisoning-safe path.
  const nativeBytesDescriptor = findPropertyDescriptor(proto, "bytes");
  const nativeBytes =
    typeof nativeBytesDescriptor?.value === "function" ? nativeBytesDescriptor.value : undefined;
  const bytes = function bytes(this: object): Promise<Uint8Array> {
    const receiver: object | null = isObjectLike(this) ? this : null;
    if (receiver !== null && "then" in Object.prototype && nativeBytes !== undefined) {
      if (Object.getPrototypeOf(receiver) === proto) {
        try {
          return nativeReflectApply(nativeBytes, receiver, []) as Promise<Uint8Array>;
        } catch (error) {
          return newNativePromise<never>((_resolve, reject) => reject(error));
        }
      }
    }
    let pending: Promise<ArrayBuffer>;
    try {
      pending = nativeReflectApply(arrayBuffer, this, []) as Promise<ArrayBuffer>;
    } catch (error) {
      return newNativePromise<never>((_resolve, reject) => reject(error));
    }
    return pending.then((buffer) => {
      try {
        const Uint8ArrayConstructor =
          receiver !== null && Object.getPrototypeOf(receiver) === proto
            ? NativeUint8ArrayConstructor
            : realmUint8ArrayConstructor(receiver ?? proto);
        return new Uint8ArrayConstructor(buffer);
      } catch {
        // A realm constructor the shim cannot invoke keeps its own realm's Uint8Array.
        return new NativeUint8ArrayConstructor(buffer);
      }
    });
  };
  Object.defineProperty(bytes, "name", { value: "bytes", configurable: true });
  Object.defineProperty(bytes, "length", { value: 0, configurable: true });
  Object.defineProperty(proto, "bytes", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: bytes,
  });
}

// A tee hands the same chunk object to both branches, so a cloned response must deep-copy every
// chunk it reads. A zero high-water mark keeps the copy from pulling until the page reads it, so
// taking `.body` does not disturb the response's native body.
function copyChunkStream(stream: ReadableStream<Uint8Array>): ReadableStream<Uint8Array> {
  const structuredCloneFn: unknown = ksGlobal.structuredClone;
  let reader: ReadableStreamDefaultReader<Uint8Array> | null = null;
  const read = (): ReadableStreamDefaultReader<Uint8Array> => (reader ??= streamGetReader(stream));
  return new ReadableStream<Uint8Array>(
    {
      async pull(controller) {
        const step = await readerRead(read());
        if (step.done) {
          controller.close();
          return;
        }
        const chunk =
          typeof structuredCloneFn === "function"
            ? (nativeReflectApply(structuredCloneFn, ksGlobal, [step.value]) as Uint8Array)
            : step.value;
        controller.enqueue(chunk);
      },
      cancel(reason) {
        return reader === null ? streamCancel(stream, reason) : reader.cancel(reason);
      },
    },
    { highWaterMark: 0 },
  );
}

// The clone's body reads through a copying stream; the copy is built on first access and cached,
// so a body read through `.text()` and friends keeps the native body it always had.
function defineCopiedBody(copy: Response): void {
  const body = responseBody(copy);
  if (!body) return;
  let copied: ReadableStream<Uint8Array> | null = null;
  defineOwn(copy, "body", {
    get() {
      copied ??= copyChunkStream(body);
      return copied;
    },
    configurable: true,
    enumerable: true,
  });
}

function installResponseClone(proto: object): void {
  const realClone: unknown = Reflect.get(proto, "clone");
  if (typeof realClone !== "function") return;
  const clone = function clone(this: Response): Response {
    if (this.bodyUsed) {
      throw new TypeError(
        "Failed to execute 'clone' on 'Response': Response body is already used.",
      );
    }
    if (this.body?.locked) {
      throw new TypeError("Failed to execute 'clone' on 'Response': Response body is locked.");
    }
    const copy = nativeReflectApply(realClone, this, []) as Response;
    // The shim's values are own data properties, which the native clone does not copy. `headers`
    // is included so a status-carrying response's filtered header list shadows the native one that
    // still holds x-kitesurf-status.
    for (const name of ["type", "url", "redirected", "status", "ok", "headers"]) {
      const descriptor = Object.getOwnPropertyDescriptor(this, name);
      if (descriptor && "value" in descriptor) {
        defineOwn(copy, name, {
          value: descriptor.value,
          configurable: true,
          enumerable: true,
        });
      }
    }
    const statusText = responseStatusTexts.get(this);
    if (statusText !== undefined) setResponseStatusText(copy, statusText);
    const guard = headerGuards.get(this.headers);
    if (guard) headerGuards.set(copy.headers, guard);
    defineCopiedBody(copy);
    return copy;
  };
  Object.defineProperty(clone, "name", { value: "clone" });
  Object.defineProperty(clone, "length", { value: 0 });
  Reflect.set(proto, "clone", clone);
}

// Response.json serializes the value once and builds the response through the wrapper, so its
// guards, status and statusText validation still apply.
function installResponseJson(target: Function): void {
  const json = function json(data: unknown, init?: unknown): Response {
    const text = nativeJsonStringify(data);
    if (text === undefined) {
      throw new TypeError("Failed to execute 'json' on 'Response': data is not JSON-serializable.");
    }
    const source = init === undefined || init === null ? {} : init;
    if (!isObjectLike(source)) {
      throw new TypeError("Failed to execute 'json' on 'Response': init must be an object.");
    }
    const headers = newHeaders(Reflect.get(source, "headers"));
    if (!hdrHas(headers, "content-type")) hdrSet(headers, "content-type", "application/json");
    const effectiveInit = {
      status: Reflect.get(source, "status"),
      statusText: Reflect.get(source, "statusText"),
      headers,
    };
    return Reflect.construct(target, [text, effectiveInit], target) as Response;
  };
  Object.defineProperty(json, "name", { value: "json", configurable: true });
  Object.defineProperty(json, "length", { value: 1, configurable: true });
  Object.defineProperty(target, "json", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: json,
  });
}

function installResponseShim(): void {
  const RealResponse = ksGlobal.Response;
  if (typeof RealResponse !== "function" || isShimInstalled(RealResponse)) return;
  responsePrototype = RealResponse.prototype;

  function WrappedResponse(this: unknown, body?: unknown, init?: unknown): Response {
    if (!new.target) {
      throw new TypeError("Failed to construct 'Response': Please use the 'new' operator.");
    }
    const status = responseInitStatus(init);
    const statusText = validateResponseInit(init);
    validateResponseBody(status, body);
    const effectiveBody = body instanceof FormData ? formDataToMultipartBlob(body) : body;
    const effectiveInit = withNormalizedHeaderInit(init);
    const response: Response = Reflect.construct(
      RealResponse,
      [effectiveBody, effectiveInit],
      new.target ?? RealResponse,
    );
    setResponseStatusText(response, statusText ?? "");
    headerGuards.set(response.headers, "response");
    return response;
  }
  defineWrapper(WrappedResponse, RealResponse, "Response", 0);
  for (const propertyName of Object.getOwnPropertyNames(RealResponse)) {
    if (
      propertyName === "length" ||
      propertyName === "name" ||
      propertyName === "prototype" ||
      propertyName === "error" ||
      propertyName === "redirect" ||
      propertyName === "json"
    ) {
      continue;
    }
    try {
      const descriptor = Object.getOwnPropertyDescriptor(RealResponse, propertyName);
      if (descriptor) Object.defineProperty(WrappedResponse, propertyName, descriptor);
    } catch {}
  }
  wrapResponseStatics(WrappedResponse, RealResponse);
  installResponseJson(WrappedResponse);
  installResponseStatusText(RealResponse.prototype);
  installResponseClone(RealResponse.prototype);
  installBodyPromiseMethods(RealResponse.prototype);
  installBodyBytes(RealResponse.prototype);
  installBodyMixinOwnProperties(RealResponse.prototype);
  installBodyText(RealResponse.prototype);
  installBodyJson(RealResponse.prototype);
  installBodyTextStream(RealResponse.prototype, isResponseInstance);
  installBodyUsedAttribute(RealResponse.prototype, isResponseInstance, disturbedResponses);
  // Through the untyped view: a function constructor over RealResponse.prototype with its
  // statics copied on, which TypeScript cannot see as `typeof Response`.
  ksGlobalByKey.Response = WrappedResponse;
  patchFormDataRealmCrossing(RealResponse.prototype);
  patchBodyBlobMimeType(RealResponse.prototype);
}

function patchBodyBlobMimeType(prototype: object): void {
  if (Reflect.get(prototype, "__ksMimeTypeBlobPatched", prototype)) return;
  const nativeBlob: unknown = Reflect.get(prototype, "blob", prototype);
  if (typeof nativeBlob !== "function") return;
  const headersGetter = Object.getOwnPropertyDescriptor(prototype, "headers")?.get;
  const blob = async function blob(this: Response): Promise<Blob> {
    const headers: unknown =
      typeof headersGetter === "function"
        ? nativeReflectApply(headersGetter, this, [])
        : this.headers;
    if (!(headers instanceof Headers)) {
      throw new TypeError("Body.blob() requires a Request or Response");
    }
    const mimeType = extractMimeType(hdrGet(headers, "content-type"));
    const result: unknown = await nativeReflectApply(nativeBlob, this, []);
    if (!(result instanceof Blob)) {
      throw new TypeError("Body.blob() did not return a Blob");
    }
    setBlobMimeType(result, mimeType);
    // A Blob from another realm fails the page's `instanceof Blob`; copy it into the page realm.
    const PageBlob = ksGlobal.Blob;
    if (typeof PageBlob === "function" && !PageBlob.prototype.isPrototypeOf(result)) {
      try {
        const buffer = await result.arrayBuffer();
        const rebuilt = new PageBlob([buffer], { type: result.type });
        setBlobMimeType(rebuilt, mimeType);
        return rebuilt;
      } catch {}
    }
    return result;
  };
  if (
    !Reflect.set(prototype, "blob", blob, prototype) ||
    !Reflect.set(prototype, "__ksMimeTypeBlobPatched", true, prototype)
  ) {
    throw new TypeError("Cannot patch Body.blob()");
  }
}

// The boundary our own FormData serializer writes.
const SHIM_MULTIPART_BOUNDARY_PREFIX = "----formdata-kitesurf-";

// A multipart Content-Type's boundary, quoted or bare. A boundary the parser cannot name rejects
// instead of letting the native parser guess.
function extractMultipartBoundary(contentType: string): string | null {
  const parameters = contentType.split(";");
  for (let index = 1; index < parameters.length; index++) {
    const parameter = parameters[index].trim();
    const equals = parameter.indexOf("=");
    if (equals < 0) continue;
    if (parameter.slice(0, equals).trim().toLowerCase() !== "boundary") continue;
    let value = parameter.slice(equals + 1).trim();
    if (value.startsWith('"')) {
      value = value.slice(1);
      const close = value.indexOf('"');
      if (close >= 0) value = value.slice(0, close);
    }
    return value === "" ? null : value;
  }
  return null;
}

// Byte-level needle search: multipart parsing scans the body once per delimiter without building
// intermediate strings, so a large part stays linear instead of quadratic.
function bytesAt(bytes: Uint8Array, offset: number, needle: Uint8Array): boolean {
  if (offset < 0 || offset + needle.length > bytes.length) return false;
  for (let index = 0; index < needle.length; index++) {
    if (bytes[offset + index] !== needle[index]) return false;
  }
  return true;
}

function findBytes(bytes: Uint8Array, needle: Uint8Array, from: number): number {
  const last = bytes.length - needle.length;
  for (let index = Math.max(0, from); index <= last; index++) {
    if (bytesAt(bytes, index, needle)) return index;
  }
  return -1;
}

// RFC 7578 transport padding: spaces and tabs only, never other whitespace.
function skipTransportPadding(bytes: Uint8Array, offset: number): number {
  let position = offset;
  while (position < bytes.length && (bytes[position] === 0x20 || bytes[position] === 0x09)) {
    position++;
  }
  return position;
}

function multipartError(): TypeError {
  return new TypeError("Body.formData() could not parse the multipart body");
}

const MULTIPART_CRLF = new NativeBufferUint8Array([0x0d, 0x0a]);
const MULTIPART_DASHES = new NativeBufferUint8Array([0x2d, 0x2d]);
const MULTIPART_HEADER_END = new NativeBufferUint8Array([0x0d, 0x0a, 0x0d, 0x0a]);

interface MultipartHeaders {
  contentType: string;
  disposition: string;
}

function parseMultipartHeaders(bytes: Uint8Array): MultipartHeaders {
  const headers: MultipartHeaders = { contentType: "", disposition: "" };
  let sawLine = false;
  let offset = 0;
  while (offset < bytes.length) {
    const lineEnd = findBytes(bytes, MULTIPART_CRLF, offset);
    // The block's last line has no trailing CRLF: the CRLFCRLF terminator was already consumed.
    const end = lineEnd < 0 ? bytes.length : lineEnd;
    const line = nativeTextDecoder.decode(bytes.subarray(offset, end));
    offset = end + MULTIPART_CRLF.length;
    if (line === "") continue;
    const colon = line.indexOf(":");
    if (colon <= 0) throw multipartError();
    sawLine = true;
    const name = line.slice(0, colon).trim().toLowerCase();
    const value = line.slice(colon + 1).trim();
    if (name === "content-disposition") headers.disposition = value;
    else if (name === "content-type") headers.contentType = value;
  }
  // A part without a header block has no Content-Disposition, so it cannot name a field.
  if (!sawLine) throw multipartError();
  return headers;
}

// `form-data; name="field"; filename="file.txt"`, quoted or bare. A parameter keeps its raw value:
// only the quotes and the trailing parameter separator are removed.
function parseDispositionParameters(disposition: string): {
  name: string | null;
  filename: string | null;
} {
  const parameters = disposition.split(";");
  let name: string | null = null;
  let filename: string | null = null;
  for (let index = 1; index < parameters.length; index++) {
    const parameter = parameters[index];
    const equals = parameter.indexOf("=");
    if (equals < 0) continue;
    const key = parameter.slice(0, equals).trim().toLowerCase();
    let value = parameter.slice(equals + 1).trim();
    if (value.startsWith('"')) {
      value = value.slice(1);
      const close = value.indexOf('"');
      if (close >= 0) value = value.slice(0, close);
    }
    if (key === "name") name = value;
    else if (key === "filename") filename = value;
  }
  return { name, filename };
}

// After the closing `--`: transport padding, then either the end of the body or a CRLF followed by
// an epilogue the parser ignores. Anything else (a third dash, trailing bytes) is a parse error.
function consumeMultipartEpilogue(bytes: Uint8Array, offset: number): void {
  const position = skipTransportPadding(bytes, offset);
  if (position >= bytes.length) return;
  if (!bytesAt(bytes, position, MULTIPART_CRLF)) throw multipartError();
}

// Fetch §5.2 multipart/form-data parsing over the raw bytes: strict CRLF delimiters, transport
// padding, an optional epilogue, and BOM-preserving UTF-8 field values.
export function parseMultipartFormDataBytes(bytes: Uint8Array, boundary: string): FormData {
  const formData = new FormData();
  if (bytes.length === 0 && boundary.startsWith(SHIM_MULTIPART_BOUNDARY_PREFIX)) {
    return formData;
  }
  const delimiter = nativeTextEncoder.encode("--" + boundary);
  if (!bytesAt(bytes, 0, delimiter)) throw multipartError();
  let offset = skipTransportPadding(bytes, delimiter.length);
  if (bytesAt(bytes, offset, MULTIPART_DASHES)) {
    // `--boundary--` with no parts; anything after the closing delimiter is an epilogue.
    consumeMultipartEpilogue(bytes, offset + MULTIPART_DASHES.length);
    return formData;
  }
  if (!bytesAt(bytes, offset, MULTIPART_CRLF)) throw multipartError();
  offset += MULTIPART_CRLF.length;

  for (;;) {
    const headerEnd = findBytes(bytes, MULTIPART_HEADER_END, offset);
    if (headerEnd < 0) throw multipartError();
    const headers = parseMultipartHeaders(bytes.subarray(offset, headerEnd));
    const { name, filename } = parseDispositionParameters(headers.disposition);
    if (name === null) throw multipartError();

    const partStart = headerEnd + MULTIPART_HEADER_END.length;
    // The next delimiter is CRLF followed by `--boundary` and then either the closing `--` or a
    // CRLF; a part body may contain either marker alone, so keep scanning until both line up.
    let next = findBytes(bytes, MULTIPART_CRLF, partStart);
    let afterDelimiter = -1;
    while (next >= 0) {
      const candidate = skipTransportPadding(
        bytes,
        next + MULTIPART_CRLF.length + delimiter.length,
      );
      if (
        bytesAt(bytes, candidate, MULTIPART_DASHES) ||
        bytesAt(bytes, candidate, MULTIPART_CRLF)
      ) {
        afterDelimiter = candidate;
        break;
      }
      next = findBytes(bytes, MULTIPART_CRLF, next + MULTIPART_CRLF.length);
    }
    if (next < 0 || afterDelimiter < 0) throw multipartError();
    const partBytes = bytes.subarray(partStart, next);

    if (filename !== null) {
      formData.append(
        name,
        new File([partBytes], filename, { type: headers.contentType || "text/plain" }),
      );
    } else {
      formData.append(name, nativeTextDecoder.decode(partBytes));
    }

    if (bytesAt(bytes, afterDelimiter, MULTIPART_DASHES)) {
      consumeMultipartEpilogue(bytes, afterDelimiter + MULTIPART_DASHES.length);
      return formData;
    }
    offset = afterDelimiter + MULTIPART_CRLF.length;
  }
}

function patchFormDataRealmCrossing(prototype: object): void {
  if (Reflect.get(prototype, "__ksFdPatched") === true) return;
  if (typeof Reflect.get(prototype, "formData") !== "function") return;
  const headersGetter = Object.getOwnPropertyDescriptor(prototype, "headers")?.get;
  const formData = async function formData(this: object): Promise<FormData> {
    const headers: unknown =
      typeof headersGetter === "function"
        ? nativeReflectApply(headersGetter, this, [])
        : Reflect.get(this, "headers");
    if (!(headers instanceof Headers)) {
      throw new TypeError("Body.formData() requires a Request or Response");
    }
    const read: unknown = Reflect.get(this, "arrayBuffer");
    // Fetch §5.2 consumes the body before packaging it, so a failing stream propagates its own
    // error and bodyUsed is true on every rejection path.
    const consume = async (): Promise<Uint8Array | null> => {
      if (typeof read !== "function") return null;
      const bytes: unknown = await nativeReflectApply(read, this, []);
      if (bytes instanceof ArrayBuffer) return new NativeUint8ArrayConstructor(bytes);
      if (ArrayBuffer.isView(bytes)) {
        return new NativeUint8ArrayConstructor(bytes.buffer, bytes.byteOffset, bytes.byteLength);
      }
      return null;
    };
    const contentType = hdrGet(headers, "content-type");
    if (contentType === null) {
      await consume();
      throw new TypeError("Body.formData() requires a Content-Type header");
    }
    const essence = contentType.split(";", 1)[0].trim().toLowerCase();
    if (essence === "application/x-www-form-urlencoded") {
      // workerd rejects urlencoded bodies whose charset is not UTF-8. The URL parser already
      // percent-decodes as UTF-8 with replacement, which is what the URL Standard requires, so
      // read the bytes and parse them here instead of handing them to the native parser.
      const bytes = await consume();
      if (bytes === null) throw new TypeError("Body.formData() requires a readable body");
      const pageFormData = new FormData();
      for (const [name, value] of new NativeURLSearchParams(nativeTextDecoder.decode(bytes))) {
        pageFormData.append(name, value);
      }
      return pageFormData;
    }
    if (essence !== "multipart/form-data") {
      await consume();
      throw new TypeError("Body.formData() cannot parse this Content-Type");
    }
    const boundary = extractMultipartBoundary(contentType);
    const bytes = await consume();
    if (boundary === null) throw new TypeError("Body.formData() requires a multipart boundary");
    if (bytes === null) throw new TypeError("Body.formData() requires a readable body");
    return parseMultipartFormDataBytes(bytes, boundary);
  };
  Object.defineProperty(formData, "name", { value: "formData", configurable: true });
  Object.defineProperty(formData, "length", { value: 0, configurable: true });
  Object.defineProperty(prototype, "formData", {
    configurable: true,
    enumerable: true,
    writable: true,
    value: formData,
  });
  Object.defineProperty(prototype, "__ksFdPatched", {
    configurable: true,
    enumerable: false,
    writable: true,
    value: true,
  });
}

type BlobPart = string | Blob;

function formDataToMultipartBlob(formData: FormData): Blob {
  const boundary = SHIM_MULTIPART_BOUNDARY_PREFIX + Math.random().toString(36).slice(2, 18);
  const parts: BlobPart[] = [];
  const dashes = "--";
  const crlf = "\r\n";
  const entries = Array.from(formData.entries());
  if (entries.length === 0) {
    // Keep empty FormData bodies 0 bytes so .text()/.arrayBuffer() resolve empty
    // (matching WPT request/response-consume-empty), while the shim boundary prefix
    // lets parseMultipartFormDataBytes round-trip an empty FormData.
    return new Blob([], {
      type: "multipart/form-data; boundary=" + boundary,
    });
  }
  for (const [name, value] of entries) {
    let header = dashes + boundary + crlf;
    if (typeof value === "string") {
      header +=
        'Content-Disposition: form-data; name="' +
        escapeMultipartName(normalizeMultipartValue(name)) +
        '"' +
        crlf +
        crlf;
      parts.push(header);
      parts.push(normalizeMultipartValue(String(value)));
      parts.push(crlf);
    } else {
      const filename = value.name || "blob";
      const ctype = value.type || "application/octet-stream";
      header +=
        'Content-Disposition: form-data; name="' +
        escapeMultipartName(normalizeMultipartValue(name)) +
        '"; filename="' +
        escapeMultipartName(filename) +
        '"' +
        crlf +
        "Content-Type: " +
        ctype +
        crlf +
        crlf;
      parts.push(header);
      parts.push(value);
      parts.push(crlf);
    }
  }
  parts.push(dashes + boundary + dashes + crlf);
  return new Blob(parts, {
    type: "multipart/form-data; boundary=" + boundary,
  });
}

// Fetch normalizes a multipart field value's line breaks to CRLF. A field name is a value that
// is escaped afterwards; a filename is escaped raw, without that normalization.
function normalizeMultipartValue(value: string): string {
  return value.replace(/\r\n?|\n/g, "\r\n");
}

function escapeMultipartName(value: string): string {
  return String(value).replace(/"/g, "%22").replace(/\r/g, "%0D").replace(/\n/g, "%0A");
}

function serializeFormDataBodyInInit(init: unknown): unknown {
  if (!isObjectLike(init)) return init;
  const body: unknown = Reflect.get(init, "body");
  if (!(body instanceof FormData)) return init;
  const blob = formDataToMultipartBlob(body);
  const serializedInit: Record<string, unknown> = { ...(init as Record<string, unknown>) };
  serializedInit.body = blob;
  return serializedInit;
}

function isRetriableInternalError(error: unknown): boolean {
  const message = (error as { message?: unknown } | null | undefined)?.message;
  return String(message ?? error).startsWith("internal error");
}

function abortReason(signal: AbortSignal): unknown {
  return signal.reason ?? new DOMException("The operation was aborted.", "AbortError");
}

function requestUrlString(resolved: unknown, inputRequest: PageRequest | null): string {
  if (typeof resolved === "string") return resolved;
  if (resolved instanceof URL) return resolved.toString();
  return inputRequest ? inputRequest.url : "";
}

const CARRIED_STATUS_HEADER = "x-kitesurf-status";
const STATUS_CARRIER = 599;

function restoreCarriedStatus(response: Response): Response {
  const carried = responseHeaderGet(response, CARRIED_STATUS_HEADER);
  if (carried === null) return response;
  const authentic = responseStatus(response) === STATUS_CARRIER;
  const actualStatus = authentic ? Number(carried) : NaN;
  const visibleHeaders = newHeaders();
  for (const [name, value] of hdrEntries(responseHeaders(response))) {
    if (name.toLowerCase() !== CARRIED_STATUS_HEADER) {
      hdrAppend(visibleHeaders, name, value);
    }
  }
  try {
    Object.defineProperty(response, "headers", {
      value: visibleHeaders,
      configurable: true,
      enumerable: true,
    });
    headerGuards.set(visibleHeaders, "immutable");
    Object.freeze(visibleHeaders);
    if (Number.isFinite(actualStatus) && actualStatus > 0) {
      Object.defineProperty(response, "status", {
        value: actualStatus,
        configurable: true,
        enumerable: true,
      });
      Object.defineProperty(response, "ok", {
        value: actualStatus >= 200 && actualStatus <= 299,
        configurable: true,
        enumerable: true,
      });
    }
  } catch {}
  return response;
}

const MAX_REDIRECTS = 20;

const MAX_REPLAYABLE_BODY_BYTES = 1024 * 1024;

async function snapshotRequestBody(
  body: ReadableStream<Uint8Array>,
  cap: number,
  signal?: AbortSignal,
): Promise<{ replayable: Uint8Array | null; body: Uint8Array | ReadableStream<Uint8Array> }> {
  const reader = body.getReader();
  const chunks: Uint8Array[] = [];
  let total = 0;
  for (;;) {
    signal?.throwIfAborted?.();
    let readResult: { done?: boolean; value?: Uint8Array };
    try {
      readResult = await reader.read();
    } catch (e) {
      try {
        console.error("[kitesurf] request body stream errored:", e);
      } catch {}
      throw new TypeError("Failed to fetch");
    }
    if (readResult.done) {
      const bodyBytes = concatChunks(chunks, total);
      return { replayable: bodyBytes, body: bodyBytes };
    }
    const chunk = readResult.value;
    if (chunk === undefined) continue;
    if (!(chunk instanceof Uint8Array)) {
      try {
        reader.cancel();
      } catch {}
      throw new TypeError("Failed to fetch");
    }
    chunks.push(chunk);
    total += chunk.byteLength;
    if (total > cap) {
      const consumedChunks = chunks.slice();
      const replayStream = new ReadableStream<Uint8Array>({
        start(controller) {
          for (const consumedChunk of consumedChunks) controller.enqueue(consumedChunk);
        },
        async pull(controller) {
          try {
            const readResult = await reader.read();
            if (readResult.done) controller.close();
            else if (readResult.value) controller.enqueue(readResult.value);
          } catch (e) {
            controller.error(e);
          }
        },
        cancel(reason) {
          return reader.cancel(reason);
        },
      });
      return { replayable: null, body: replayStream };
    }
  }
}

// Workerd omits these Request fields; page-provided values stay untrusted until narrowed.
interface PageRequestFields {
  credentials?: unknown;
  mode?: unknown;
  referrer?: unknown;
  referrerPolicy?: unknown;
}
type KsRequestInit = RequestInit & PageRequestFields & { duplex?: "half" };
type PageRequest = Request & PageRequestFields;

function isStreamBody(body: unknown): body is ReadableStream<Uint8Array> {
  return typeof ReadableStream === "function" && body instanceof ReadableStream;
}

// Fetch §4.5 keepalive: at most 64 KiB of request body may be in flight across the document.
const MAX_KEEPALIVE_BYTES = 65536;
let keepaliveInflightBytes = 0;

/** Starts a new document's keepalive budget when the isolate is reused across navigations. */
export function resetKeepaliveInflightBytes(): void {
  keepaliveInflightBytes = 0;
}

function utf8ByteLength(value: string): number {
  for (let index = 0; index < value.length; index++) {
    if (value.charCodeAt(index) > 0x7f) return nativeTextEncoder.encode(value).byteLength;
  }
  return value.length;
}

function measureBodyByteLength(body: unknown): number {
  if (body === null || body === undefined) return 0;
  if (typeof body === "string") return utf8ByteLength(body);
  if (body instanceof Blob) return body.size;
  if (body instanceof ArrayBuffer) return body.byteLength;
  if (ArrayBuffer.isView(body)) return body.byteLength;
  if (body instanceof URLSearchParams) return utf8ByteLength(body.toString());
  if (body instanceof FormData) return formDataToMultipartBlob(body).size;
  return 0;
}

function concatChunks(chunks: Uint8Array[], total: number): Uint8Array {
  const combinedBytes = new Uint8Array(total);
  let outputOffset = 0;
  for (const chunk of chunks) {
    combinedBytes.set(chunk, outputOffset);
    outputOffset += chunk.byteLength;
  }
  return combinedBytes;
}

// Fetch §5.4: only these statuses are redirect statuses.
const REDIRECT_STATUSES = new Set([301, 302, 303, 307, 308]);

// Fetch §2.9 bad ports: a request to one of these is a network error before any connection.
export const FETCH_BAD_PORTS: ReadonlySet<number> = new Set([
  0, 1, 7, 9, 11, 13, 15, 17, 19, 20, 21, 22, 23, 25, 37, 42, 43, 53, 69, 77, 79, 87, 95, 101, 102,
  103, 104, 109, 110, 111, 113, 115, 117, 119, 123, 135, 137, 139, 143, 161, 179, 389, 427, 465,
  512, 513, 514, 515, 526, 530, 531, 532, 540, 548, 554, 556, 563, 587, 601, 636, 989, 990, 993,
  995, 1719, 1720, 1723, 2049, 3659, 4045, 4190, 5060, 5061, 6000, 6566, 6665, 6666, 6667, 6668,
  6669, 6679, 6697, 10080,
]);

function effectiveFetchPort(url: URL): number | null {
  if (url.port !== "") {
    const port = Number(url.port);
    return Number.isInteger(port) ? port : null;
  }
  switch (url.protocol) {
    case "http:":
    case "ws:":
      return 80;
    case "https:":
    case "wss:":
      return 443;
    case "ftp:":
      return 21;
    default:
      return null;
  }
}

/** Fetch §2.9: whether a request URL names a port a browser refuses to connect to. */
export function isFetchBadPort(url: URL): boolean {
  const port = effectiveFetchPort(url);
  if (port === null) return false;
  // An ftp: URL's default port is 21, which the list blocks for every other scheme only.
  if (url.protocol === "ftp:" && port === 21) return false;
  return FETCH_BAD_PORTS.has(port);
}

const DATA_URL_PATTERN = /^data:/i;
const BLOB_URL_PATTERN = /^blob:/i;

// One request's referrer decision: the source URL, the init policy, and the policy a redirect
// response added. Fetch combines the two policies for each hop.
interface RequestReferrer {
  source: string;
  policy: string;
  redirectPolicy: string;
  none: boolean;
  // False when neither `referrer` nor `referrerPolicy` came from the page, so the gateway's
  // document policy decides and no carrier is sent.
  explicit: boolean;
}

interface RedirectContext {
  pageOrigin: string;
  headers: Headers;
  init: KsRequestInit;
  /** The page's method, before workerd's method set forced a stand-in. */
  requestMethod: string;
  redirectMode: string;
  mode: string;
  inputRequest: PageRequest | null;
  checkRedirect: ((url: string) => string | null) | undefined;
  referrer: RequestReferrer;
}

function redirectDowngradesToGet(status: number, method: string): boolean {
  if (status === 303) return method !== "GET" && method !== "HEAD";
  return (status === 301 || status === 302) && method === "POST";
}

function defineOwnValues(target: object, values: Array<[string, unknown]>): void {
  for (const [name, value] of values) {
    defineOwn(target, name, { value, configurable: true, enumerable: true });
  }
}

// Fetch strips the fragment from every response URL it exposes.
function stripUrlFragment(href: string): string {
  try {
    const url = new URL(href);
    url.hash = "";
    return url.href;
  } catch {
    return href;
  }
}

// Fetch §4.4: an opaque-redirect filtered response reports status 0, keeps the request URL, and
// exposes no headers or body, so a 3xx's Location, Set-Cookie and body never reach the page.
function opaqueRedirect(response: Response, url: string): Response {
  const opaqueResponse = newResponse(null, { status: 200 });
  const headers = newHeaders();
  headerGuards.set(headers, "immutable");
  defineOwnValues(opaqueResponse, [
    ["type", "opaqueredirect"],
    ["status", 0],
    ["ok", false],
    ["url", stripUrlFragment(url)],
    ["redirected", false],
    ["headers", headers],
  ]);
  setResponseStatusText(opaqueResponse, "");
  return opaqueResponse;
}

async function throwIfBlocked(response: Response): Promise<void> {
  const blockedReason = responseHeaderGet(response, "x-kitesurf-blocked");
  if (responseStatus(response) === 403 && blockedReason) {
    // A CORS block rejects before any body read, and its diagnostic names the blocked
    // target: never hand it to a page-visible console callback.
    if (blockedReason === "cors") {
      cancelResponseBody(response);
      throw new TypeError("Failed to fetch");
    }
    throw new TypeError(await responseText(response));
  }
}

// Fetch §main fetch: a request whose URL is not same-origin with the page origin is cross-origin.
function isSameOriginWithPage(url: string, pageOrigin: string): boolean {
  if (!pageOrigin) return false;
  try {
    return new URL(url).origin === pageOrigin;
  } catch {
    return false;
  }
}

async function followRedirects(
  realFetch: typeof globalThis.fetch,
  first: Response,
  firstUrl: string,
  {
    pageOrigin,
    headers,
    init,
    requestMethod,
    redirectMode,
    mode,
    checkRedirect,
    referrer,
  }: RedirectContext,
): Promise<{ response: Response; url: string; hops: number; tainting: "basic" | "cors" }> {
  // The shim owns redirects so each hop receives updated origin and referrer carriers.
  let response = first;
  let currentUrl = firstUrl;
  let hops = 0;
  let tainting: "basic" | "cors" = "basic";
  try {
    if (currentUrl && pageOrigin && new URL(currentUrl).origin !== pageOrigin) {
      tainting = "cors";
    }
  } catch {}
  let opaqueOrigin = !pageOrigin;
  let method = requestMethod;
  const signal = init.signal ?? undefined;
  let keepBody = true;

  for (;;) {
    const isRedirect = REDIRECT_STATUSES.has(responseStatus(response));
    // A redirect's body is never exposed on error/manual or followed hops; left unread, the
    // stream stays open across RPC and pins the isolate. Fetch §http-redirect-fetch checks
    // redirect mode before Location, so a 3xx without Location still errors or returns opaque.
    if (isRedirect && redirectMode === "error") {
      cancelResponseBody(response);
      throw new TypeError("Failed to fetch");
    }
    if (isRedirect && redirectMode === "manual") {
      cancelResponseBody(response);
      // Fetch §main fetch: a cross-origin no-cors request only follows redirects; any other
      // redirect mode is a network error before the redirect response is exposed.
      if (mode === "no-cors" && !isSameOriginWithPage(currentUrl, pageOrigin)) {
        throw new TypeError("Failed to fetch");
      }
      return { response: opaqueRedirect(response, currentUrl), url: currentUrl, hops, tainting };
    }
    // Fetch §http-redirect-fetch: a 3xx without a Location header is returned to the page, but
    // one carrying an empty or whitespace-only Location is a network error in follow mode.
    if (!isRedirect) return { response, url: currentUrl, hops, tainting };
    const hasLocation = responseHeaderHas(response, "location");
    const rawLocation = responseHeaderGet(response, "location");
    if (!hasLocation && rawLocation === null) return { response, url: currentUrl, hops, tainting };
    cancelResponseBody(response);
    if (rawLocation === null || rawLocation.trim() === "") {
      throw new TypeError("Failed to fetch");
    }
    const location = rawLocation;
    // Fetch §http-redirect-fetch: a redirect response's Referrer-Policy applies to the next hop,
    // combined with the init policy.
    const hopPolicy = parseReferrerPolicy(responseHeaderGet(response, "referrer-policy"));
    if (hopPolicy !== "") referrer.redirectPolicy = hopPolicy;
    if (hops >= MAX_REDIRECTS) throw new TypeError("Failed to fetch");
    signal?.throwIfAborted?.();

    if (location.includes("\uFFFD")) {
      // A policy callback cannot vet an unparseable target, and the handoff below follows it
      // natively; refuse instead of fetching an unchecked hop.
      if (checkRedirect) throw new TypeError("Failed to fetch");
      if ((method !== "GET" && method !== "HEAD") || init.body != null) {
        throw new TypeError("Failed to fetch");
      }
      const handoff: KsRequestInit = copyOwnEnumerable<KsRequestInit>(init);
      defineOwn(handoff, "redirect", {
        value: "follow",
        writable: true,
        enumerable: true,
        configurable: true,
      });
      const followed = await realFetch(currentUrl, handoff);
      await throwIfBlocked(followed);
      return { response: followed, url: currentUrl, hops, tainting };
    }
    let redirectTarget: URL;
    try {
      redirectTarget = new URL(location, currentUrl);
    } catch {
      throw new TypeError("Failed to fetch");
    }
    if (redirectTarget.protocol !== "http:" && redirectTarget.protocol !== "https:") {
      throw new TypeError("Failed to fetch");
    }
    if (isFetchBadPort(redirectTarget)) throw new TypeError("Failed to fetch");
    if (mode !== "no-cors" && (redirectTarget.username !== "" || redirectTarget.password !== "")) {
      throw new TypeError("Failed to fetch");
    }
    if (checkRedirect) {
      // Before the hop is requested, so a refused target is never contacted.
      const next = checkRedirect(redirectTarget.toString());
      if (next === null) throw new TypeError("Failed to fetch");
      if (next !== redirectTarget.toString()) redirectTarget = new URL(next);
    }
    let currentHopOrigin = "";
    try {
      currentHopOrigin = new URL(currentUrl).origin;
    } catch {}
    if (tainting === "cors" && redirectTarget.origin !== currentHopOrigin) opaqueOrigin = true;
    if (redirectTarget.origin !== currentHopOrigin) hdrDelete(headers, "authorization");

    if (redirectDowngradesToGet(responseStatus(response), method)) {
      method = "GET";
      delete init.body;
      keepBody = false;
      for (const name of [
        "content-encoding",
        "content-language",
        "content-length",
        "content-location",
        "content-type",
      ]) {
        hdrDelete(headers, name);
      }
      hdrDelete(headers, "x-kitesurf-method");
    }
    if (keepBody && isStreamBody(init.body)) {
      throw new TypeError("Failed to fetch");
    }
    const hopOrigin = opaqueOrigin ? "" : pageOrigin;
    hdrSet(headers, "x-kitesurf-page-origin", opaqueOrigin ? "null" : hopOrigin);
    hdrDelete(headers, "Origin");
    if (opaqueOrigin) {
      // A hop after a cross-origin leg reports an opaque origin, which serializes as "null" rather
      // than being dropped, so the gateway sees the same Origin a browser would send.
      if (mode === "cors" || (method !== "GET" && method !== "HEAD")) {
        hdrSet(headers, "Origin", "null");
      }
    } else if (hopOrigin) {
      const isCrossOrigin = redirectTarget.origin !== hopOrigin;
      if (isCrossOrigin || (method !== "GET" && method !== "HEAD")) {
        hdrSet(headers, "Origin", hopOrigin);
      }
    }
    currentUrl = redirectTarget.toString();
    applyReferrerCarrier(headers, referrer, currentUrl);
    if (opaqueOrigin || (pageOrigin !== "" && redirectTarget.origin !== pageOrigin)) {
      tainting = "cors";
    }
    hops += 1;
    // workerd accepts only its own method set, so a custom method travels as a stand-in plus the
    // page's spelling in x-kitesurf-method for the engine to honour.
    const hopMethod = nativeRequestMethod(method);
    if (hopMethod !== method) hdrSet(headers, "x-kitesurf-method", method);
    else hdrDelete(headers, "x-kitesurf-method");
    init.method = hopMethod;
    init.headers = headers;
    response = await realFetch(currentUrl, init);
    await throwIfBlocked(response);
  }
}

// Resolve the request's referrer once, then derive each hop's carrier from it. A page-set
// referrer only counts when it is same-origin; anything else falls back to the client default.
function resolveRequestReferrer(
  init: unknown,
  inputRequest: PageRequest | null,
  pageOrigin: string,
): RequestReferrer {
  const initPolicy =
    init !== null && typeof init === "object" ? Reflect.get(init, "referrerPolicy") : undefined;
  const inputPolicy = inputRequest ? Reflect.get(inputRequest, "referrerPolicy") : undefined;
  const policy = String(initPolicy ?? inputPolicy ?? "").toLowerCase();
  const initReferrer =
    init !== null && typeof init === "object" ? Reflect.get(init, "referrer") : undefined;
  const inputReferrer = inputRequest ? Reflect.get(inputRequest, "referrer") : undefined;
  const raw = initReferrer ?? inputReferrer;
  // An input Request always exposes default values, so its explicit members come from the shim's
  // recorded state; a plain init is explicit exactly when the member is present.
  const inputState = inputRequest ? requestReferrers.get(inputRequest) : undefined;
  const explicit =
    initReferrer !== undefined ||
    initPolicy !== undefined ||
    inputState?.explicitReferrer === true ||
    inputState?.explicitPolicy === true;
  if (raw === undefined || raw === null) {
    return { source: state.pageUrl, policy, redirectPolicy: "", none: false, explicit };
  }
  const value = String(raw);
  if (value === "") return { source: "", policy, redirectPolicy: "", none: true, explicit };
  let parsed: URL;
  try {
    parsed = new URL(value, state.pageUrl || undefined);
  } catch {
    return { source: state.pageUrl, policy, redirectPolicy: "", none: false, explicit };
  }
  if (parsed.href === "about:client" || pageOrigin === "" || parsed.origin !== pageOrigin) {
    return { source: state.pageUrl, policy, redirectPolicy: "", none: false, explicit };
  }
  return { source: parsed.href, policy, redirectPolicy: "", none: false, explicit };
}

// Fetch combines a redirect's policy with the init policy by taking the stricter of the two
// serialized referrers, which is the shorter one.
function mostRestrictiveReferrer(first: string, second: string): string {
  if (first === "" || second === "") return "";
  return first.length <= second.length ? first : second;
}

function referrerCarrier(referrer: RequestReferrer, targetUrl: string): string {
  if (referrer.none || !referrer.source) return "no-referrer";
  let target: string;
  try {
    target = new URL(targetUrl, state.pageUrl || undefined).href;
  } catch {
    return "no-referrer";
  }
  const initValue = determineReferrer(referrer.source, target, referrer.policy);
  const value = (() => {
    if (referrer.redirectPolicy === "") return initValue;
    const redirectValue = determineReferrer(referrer.source, target, referrer.redirectPolicy);
    if (referrer.policy === "") return redirectValue;
    return mostRestrictiveReferrer(initValue, redirectValue);
  })();
  return value === "" ? "no-referrer" : value;
}

function applyReferrerCarrier(
  headers: Headers,
  referrer: RequestReferrer,
  targetUrl: string,
): void {
  // Without a page-supplied referrer or policy the gateway applies the document's policy itself.
  if (!referrer.explicit) return;
  hdrSet(headers, "x-kitesurf-referrer", referrerCarrier(referrer, targetUrl));
}

// data: URL Fetch §6: the MIME type before the first comma and the body after it, percent-decoded
// or base64-decoded in one pass, then handed to the page as a byte array.
function isAsciiWhitespace(codePoint: number): boolean {
  return (
    codePoint === 9 || codePoint === 10 || codePoint === 12 || codePoint === 13 || codePoint === 32
  );
}

function trimAsciiWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isAsciiWhitespace(value.charCodeAt(start))) start++;
  while (end > start && isAsciiWhitespace(value.charCodeAt(end - 1))) end--;
  return value.slice(start, end);
}

function hexDigitValue(codePoint: number): number {
  if (codePoint >= 48 && codePoint <= 57) return codePoint - 48;
  if (codePoint >= 65 && codePoint <= 70) return codePoint - 65 + 10;
  if (codePoint >= 97 && codePoint <= 102) return codePoint - 97 + 10;
  return -1;
}

function percentDecodeBytes(value: string): Uint8Array {
  const encoded = nativeTextEncoder.encode(value);
  const decoded = new NativeBufferUint8Array(encoded.length);
  let output = 0;
  for (let index = 0; index < encoded.length; index++) {
    const byte = encoded[index];
    if (byte === 37 && index + 2 < encoded.length) {
      const high = hexDigitValue(encoded[index + 1]);
      const low = hexDigitValue(encoded[index + 2]);
      if (high >= 0 && low >= 0) {
        decoded[output++] = (high << 4) | low;
        index += 2;
        continue;
      }
    }
    decoded[output++] = byte;
  }
  return decoded.slice(0, output);
}

function base64Value(codePoint: number): number {
  if (codePoint >= 65 && codePoint <= 90) return codePoint - 65;
  if (codePoint >= 97 && codePoint <= 122) return codePoint - 97 + 26;
  if (codePoint >= 48 && codePoint <= 57) return codePoint - 48 + 52;
  if (codePoint === 43) return 62;
  if (codePoint === 47) return 63;
  return -1;
}

// The forgiving-base64 decode from Infra: ASCII whitespace is skipped, one trailing group of
// padding is ignored, and a length that cannot be a valid encoding fails.
function forgivingBase64Decode(input: Uint8Array): Uint8Array | null {
  let significant = 0;
  let lastSignificant = -1;
  for (let index = 0; index < input.length; index++) {
    if (isAsciiWhitespace(input[index])) continue;
    significant++;
    lastSignificant = index;
  }
  let padding = 0;
  if (significant % 4 === 0) {
    for (let index = lastSignificant; index >= 0 && padding < 2; index--) {
      if (isAsciiWhitespace(input[index])) continue;
      if (input[index] !== 61) break;
      padding++;
    }
  }
  const dataLength = significant - padding;
  const remainder = dataLength % 4;
  if (remainder === 1) return null;
  const outputLength =
    Math.floor(dataLength / 4) * 3 + (remainder === 2 ? 1 : remainder === 3 ? 2 : 0);
  const output = new NativeBufferUint8Array(outputLength);
  let buffer = 0;
  let bits = 0;
  let written = 0;
  let consumed = 0;
  for (let index = 0; index < input.length && consumed < dataLength; index++) {
    const byte = input[index];
    if (isAsciiWhitespace(byte)) continue;
    const value = base64Value(byte);
    if (value < 0) return null;
    buffer = (buffer << 6) | value;
    bits += 6;
    consumed++;
    if (bits === 24) {
      output[written++] = (buffer >> 16) & 255;
      output[written++] = (buffer >> 8) & 255;
      output[written++] = buffer & 255;
      buffer = 0;
      bits = 0;
    }
  }
  if (bits === 12) {
    output[written++] = (buffer >> 4) & 255;
  } else if (bits === 18) {
    output[written++] = (buffer >> 10) & 255;
    output[written++] = (buffer >> 2) & 255;
  }
  return written === outputLength ? output : output.slice(0, written);
}

function processDataUrl(url: URL): { mimeType: string; body: Uint8Array } | null {
  const serialized = url.href;
  const input = serialized.startsWith("data:") ? serialized.slice("data:".length) : serialized;
  const comma = input.indexOf(",");
  if (comma === -1) return null;
  let mimeType = trimAsciiWhitespace(input.slice(0, comma));
  const encodedBody = input.slice(comma + 1);
  let body = percentDecodeBytes(encodedBody);
  if (/;[ ]*base64$/i.test(mimeType)) {
    const decoded = forgivingBase64Decode(body);
    if (decoded === null) return null;
    body = decoded;
    mimeType = mimeType.slice(0, mimeType.length - "base64".length);
    mimeType = mimeType.replace(/ +$/, "");
    mimeType = mimeType.slice(0, -1);
  }
  if (mimeType.startsWith(";")) mimeType = "text/plain" + mimeType;
  let serializedMimeType = serializeMimeType(mimeType);
  if (serializedMimeType === "") serializedMimeType = "text/plain;charset=US-ASCII";
  return { mimeType: serializedMimeType, body };
}

function dataUrlResponse(urlString: string, method: string): Response {
  let url: URL;
  try {
    url = new URL(urlString);
  } catch {
    throw new TypeError("Failed to fetch");
  }
  if (url.protocol !== "data:") throw new TypeError("Failed to fetch");
  url.hash = "";
  const processed = processDataUrl(url);
  if (!processed) throw new TypeError("Failed to fetch");
  const headers = newHeaders();
  hdrSet(headers, "content-type", processed.mimeType);
  const response = newResponse(method === "HEAD" ? null : processed.body, {
    status: 200,
    statusText: "OK",
    headers,
  });
  defineOwnValues(response, [
    ["type", "basic"],
    ["url", url.href],
    ["redirected", false],
    ["status", 200],
    ["ok", true],
  ]);
  setResponseStatusText(response, "OK");
  headerGuards.set(response.headers, "immutable");
  return response;
}

type ByteRange =
  | { kind: "none" }
  | { kind: "unsatisfiable" }
  | { kind: "satisfiable"; start: number; end: number };

// One `bytes=` range, as the Fetch spec's blob: handler accepts it; anything else is
// unsatisfiable rather than silently ignored. RFC 9110 allows OWS around `=` and `-`.
function parseByteRange(value: string | null, size: number): ByteRange {
  if (value === null) return { kind: "none" };
  const match = /^bytes[\t ]*=[\t ]*(\d*)[\t ]*-[\t ]*(\d*)[\t ]*$/.exec(value);
  if (!match) return { kind: "unsatisfiable" };
  const [, startText, endText] = match;
  if (startText === "" && endText === "") return { kind: "unsatisfiable" };
  if (size <= 0) return { kind: "unsatisfiable" };
  let start: number;
  let end: number;
  if (startText === "") {
    const suffixLength = Number(endText);
    if (!Number.isInteger(suffixLength) || suffixLength <= 0) return { kind: "unsatisfiable" };
    start = Math.max(0, size - suffixLength);
    end = size - 1;
  } else {
    start = Number(startText);
    end = endText === "" ? size - 1 : Math.min(Number(endText), size - 1);
  }
  if (!Number.isInteger(start) || !Number.isInteger(end) || start > end || start >= size) {
    return { kind: "unsatisfiable" };
  }
  return { kind: "satisfiable", start, end };
}

// Fetch's blob: scheme fetch: same-origin only, GET only, and a Range that cannot be satisfied
// rejects instead of returning the whole blob.
function blobUrlResponse(
  urlString: string,
  method: string,
  rangeHeaders: Headers,
  blobOverride?: Blob,
): Response {
  if (method !== "GET") throw new TypeError("Failed to fetch");
  let url: URL;
  try {
    url = new URL(urlString);
  } catch {
    throw new TypeError("Failed to fetch");
  }
  if (url.protocol !== "blob:") throw new TypeError("Failed to fetch");
  url.hash = "";
  const blob = blobOverride ?? state.blobUrls.get(url.href);
  if (!blob) throw new TypeError("Failed to fetch");
  const expectedOrigin = state.documentOrigin === "" ? "null" : state.documentOrigin;
  if (url.origin !== expectedOrigin) throw new TypeError("Failed to fetch");
  const range = parseByteRange(hdrGet(rangeHeaders, "range"), blob.size);
  if (range.kind === "unsatisfiable") throw new TypeError("Failed to fetch");
  const headers = newHeaders();
  hdrSet(headers, "content-type", serializeMimeType(blob.type));
  let body = blob;
  let status = 200;
  let statusText = "OK";
  if (range.kind === "satisfiable") {
    body = blob.slice(range.start, range.end + 1, blob.type);
    status = 206;
    statusText = "Partial Content";
    hdrSet(headers, "content-range", `bytes ${range.start}-${range.end}/${blob.size}`);
  }
  hdrSet(headers, "content-length", String(body.size));
  const response = newResponse(body, { status, statusText, headers });
  defineOwnValues(response, [
    ["type", "basic"],
    ["url", url.href],
    ["redirected", false],
    ["status", status],
    ["ok", status >= 200 && status <= 299],
  ]);
  setResponseStatusText(response, statusText);
  headerGuards.set(response.headers, "immutable");
  return response;
}

// Fetch §4.1 subresource integrity: verify the response's bytes before the page sees them. Only a
// request that named integrity metadata pays for the buffered copy.
async function verifyResponseIntegrity(
  integrity: string,
  response: Response,
  opaque: boolean,
): Promise<void> {
  if (integrity === "") return;
  const metadata = parseIntegrity(integrity);
  if (metadata.length === 0) return;
  // An opaque response exposes no bytes, so non-empty integrity can never be satisfied.
  if (opaque) {
    cancelResponseBody(response);
    throw new TypeError("Failed to fetch");
  }
  const copy = response.clone();
  const buffer = await copy.arrayBuffer();
  if (await integrityMatches(new NativeUint8ArrayConstructor(buffer), metadata)) return;
  cancelResponseBody(response);
  throw new TypeError("Failed to fetch");
}

export function installFetchShim(): void {
  installHeadersShim();
  // Page script may replace the Request global; fetch must still recognise a request built with
  // the constructor installed here, as a browser's fetch never consults the global.
  const EngineRequest = installRequestShim();
  installResponseShim();
  const nativeFetch = globalThis.fetch;
  if (typeof nativeFetch !== "function") return;
  const realFetch = routeViaSession(nativeFetch);
  const kitesurfFetchImpl = async function fetch(
    input: Parameters<typeof globalThis.fetch>[0],
    init?: Parameters<typeof globalThis.fetch>[1],
  ): Promise<Response> {
    let resolved: typeof input = input;
    if (!(isObjectLike(input) && isRequestInstance(input))) {
      if (typeof input === "string" || isObjectLike(input)) {
        const text = String(input);
        resolved = (state.pageUrl ? new URL(text, state.pageUrl).toString() : text) as typeof input;
      }
    }
    const inputRequest =
      typeof EngineRequest === "function" && input instanceof EngineRequest
        ? (input as PageRequest)
        : null;
    if (init !== undefined && init !== null && !isObjectLike(init)) {
      throw new TypeError("Failed to fetch: init must be an object.");
    }
    const initBody: unknown = isObjectLike(init) ? Reflect.get(init, "body") : undefined;
    validateRequestBody(inputRequest, init);
    // A fetch takes the request's body; mark it disturbed before any microtask so bodyUsed is true
    // as soon as fetch() is called. The snapshot below still reads the untouched native stream.
    if (inputRequest && initBody == null) {
      if (isRequestDisturbed(inputRequest)) {
        throw new TypeError("Failed to fetch: Request body is already used.");
      }
      if (requestHasBody.get(inputRequest) === true) disturbedRequests.add(inputRequest);
    }
    // A Request object's own attributes are authoritative: fetch must not silently fall back to
    // the defaults for a request the page configured.
    const fields = resolveRequestFields(inputRequest, init);
    if (fields.cache === "only-if-cached") {
      throw new TypeError("Failed to fetch: no cached response for 'only-if-cached' request.");
    }
    const resolvedUrl = requestUrlString(resolved, inputRequest);
    const requestMethod = resolvedRequestMethod(input, init);
    if (FORBIDDEN_REQUEST_METHODS.has(requestMethod.toUpperCase())) {
      throw new TypeError(
        `Failed to construct 'Request': '${requestMethod}' HTTP method is unsupported.`,
      );
    }
    // A data: or blob: request never reaches the network; an already-aborted signal rejects it
    // before any body is built.
    if (DATA_URL_PATTERN.test(resolvedUrl) || BLOB_URL_PATTERN.test(resolvedUrl)) {
      const earlySignal =
        (init && isObjectLike(init) ? init.signal : undefined) ?? inputRequest?.signal ?? undefined;
      if (earlySignal?.aborted) throw abortReason(earlySignal);
    }
    if (DATA_URL_PATTERN.test(resolvedUrl)) {
      const response = dataUrlResponse(resolvedUrl, requestMethod);
      await verifyResponseIntegrity(fields.integrity, response, false);
      return response;
    }
    if (BLOB_URL_PATTERN.test(resolvedUrl)) {
      const initHeaders = init && isObjectLike(init) ? Reflect.get(init, "headers") : undefined;
      const blobRequestHeaders = newHeaders(initHeaders ?? inputRequest?.headers);
      const requestBlob = inputRequest ? requestBlobs.get(inputRequest) : undefined;
      const response = blobUrlResponse(resolvedUrl, requestMethod, blobRequestHeaders, requestBlob);
      await verifyResponseIntegrity(fields.integrity, response, false);
      return response;
    }
    // Fetch §2.9: a bad port is a network error before any request reaches the network.
    let parsedRequestUrl: URL | null = null;
    try {
      parsedRequestUrl = new URL(resolvedUrl, state.pageUrl || undefined);
    } catch {}
    if (parsedRequestUrl && isFetchBadPort(parsedRequestUrl)) {
      throw new TypeError("Failed to fetch");
    }
    const origin = state.documentOrigin;
    // Fetch §main fetch: mode "same-origin" is a network error before egress when the target is
    // cross-origin with the page.
    if (fields.mode === "same-origin" && !isSameOriginWithPage(resolvedUrl, origin)) {
      throw new TypeError("Failed to fetch");
    }
    const initMaybeCoerced = serializeFormDataBodyInInit(
      stripUnsupportedRequestInit(isObjectLike(init) ? init : {}),
    ) as KsRequestInit | undefined;
    // Own-enumerable copy on a null prototype: the untrusted init's getters still run, but no
    // later write of the stamped headers can reach a page-defined inherited setter.
    const mergedInit: KsRequestInit = copyOwnEnumerable<KsRequestInit>(initMaybeCoerced);
    // workerd accepts only its own method set; a custom method travels as a stand-in plus the
    // page's spelling in x-kitesurf-method for the engine to honour.
    mergedInit.method = nativeRequestMethod(requestMethod);
    if (mergedInit.cache === undefined && isWorkerdCacheMode(fields.cache)) {
      mergedInit.cache = fields.cache;
    }
    const outboundHeaders = newHeaders(
      mergedInit.headers ?? (inputRequest ? inputRequest.headers : {}),
    );
    // Page-supplied forbidden headers never leave the isolate; a no-cors request also drops
    // anything outside the CORS safelist. The session adds the outbound jar's cookies after this
    // point, so sanitizing here preserves them.
    const trustedWebSocketUpgrade = isObjectLike(init) && trustedWebSocketUpgradeInits.has(init);
    sanitizeRequestHeaders(
      outboundHeaders,
      fields.mode === "no-cors" ? "request-no-cors" : "request",
      trustedWebSocketUpgrade,
    );
    // Only metadata in the private WeakMap may set engine-owned request attribution. A page fetch
    // carries none, so its x-kitesurf-* carriers are untrusted and stripped before the engine
    // stamps its own; an engine subresource fetch keeps the carriers it set deliberately.
    const trustedMeta = takeTrustedRequestMeta(init);
    if (!trustedMeta) stripInternalRequestHeaders(outboundHeaders);
    if (nativeRequestMethod(requestMethod) !== requestMethod) {
      hdrSet(outboundHeaders, "x-kitesurf-method", requestMethod);
    } else {
      hdrDelete(outboundHeaders, "x-kitesurf-method");
    }
    hdrSet(outboundHeaders, "x-kitesurf-page-origin", origin);
    if (state.connectionId) {
      hdrSet(outboundHeaders, "x-kitesurf-connection-id", state.connectionId);
    } else {
      hdrDelete(outboundHeaders, "x-kitesurf-connection-id");
    }
    if (state.mainFrameId) {
      hdrSet(outboundHeaders, "x-kitesurf-frame-id", state.mainFrameId);
    } else {
      hdrDelete(outboundHeaders, "x-kitesurf-frame-id");
    }
    if (state.cookieKey) {
      hdrSet(outboundHeaders, "x-kitesurf-cookie-key", state.cookieKey);
    } else {
      hdrDelete(outboundHeaders, "x-kitesurf-cookie-key");
    }
    hdrSet(outboundHeaders, "x-kitesurf-initiator", trustedMeta?.initiator || "script");
    hdrSet(outboundHeaders, "x-kitesurf-resource-type", trustedMeta?.resourceType || "Fetch");
    if (!hdrHas(outboundHeaders, "x-kitesurf-credentials")) {
      hdrSet(
        outboundHeaders,
        "x-kitesurf-credentials",
        fields.credentials === "omit" || fields.credentials === "include"
          ? fields.credentials
          : "same-origin",
      );
    }
    hdrSet(outboundHeaders, "x-kitesurf-mode", fields.mode === "no-cors" ? "no-cors" : "cors");
    // Only applyCacheMode (session-outbound.ts) may mark the headers a cache mode adds.
    hdrDelete(outboundHeaders, "x-kitesurf-cache-mode");
    // SAFETY: strip page-supplied referrer carriers before deriving the trusted page referrer.
    hdrDelete(outboundHeaders, "x-kitesurf-referrer");
    const referrer = resolveRequestReferrer(initMaybeCoerced, inputRequest, origin);
    applyReferrerCarrier(outboundHeaders, referrer, requestUrlString(resolved, inputRequest));
    if (origin && !hdrHas(outboundHeaders, "Origin")) {
      let requestOrigin = "";
      try {
        const resolvedRequestUrl = requestUrlString(resolved, inputRequest);
        if (resolvedRequestUrl) {
          requestOrigin = new URL(resolvedRequestUrl, state.pageUrl || undefined).origin;
        }
      } catch {}
      const isCrossOrigin = requestOrigin !== "" && requestOrigin !== origin;
      const isSafeMethod = requestMethod === "GET" || requestMethod === "HEAD";
      if (isCrossOrigin || !isSafeMethod) {
        hdrSet(outboundHeaders, "Origin", origin);
      }
    }
    defineOwn(mergedInit, "headers", {
      value: outboundHeaders,
      writable: true,
      enumerable: true,
      configurable: true,
    });
    mergedInit.redirect = "manual";
    if (inputRequest && inputRequest.body && mergedInit.body == null) {
      const snap = await snapshotRequestBody(
        inputRequest.body as ReadableStream<Uint8Array>,
        MAX_REPLAYABLE_BODY_BYTES,
        mergedInit.signal ?? inputRequest.signal ?? undefined,
      );
      const replayable = snap.replayable !== null;
      mergedInit.body = snap.body;
      if (!replayable) mergedInit.duplex = "half";
      mergedInit.method = mergedInit.method ?? inputRequest.method;
      mergedInit.signal = mergedInit.signal ?? inputRequest.signal;
      resolved = inputRequest.url;
    } else if (isStreamBody(mergedInit.body)) {
      const snap = await snapshotRequestBody(
        mergedInit.body as ReadableStream<Uint8Array>,
        MAX_REPLAYABLE_BODY_BYTES,
        mergedInit.signal ?? undefined,
      );
      mergedInit.body = snap.body;
      if (snap.replayable === null) mergedInit.duplex = "half";
    }
    const keepalive = fields.keepalive;
    let keepaliveBytes = 0;
    if (keepalive) {
      keepaliveBytes = measureBodyByteLength(mergedInit.body);
      if (
        keepaliveBytes > MAX_KEEPALIVE_BYTES ||
        keepaliveInflightBytes + keepaliveBytes > MAX_KEEPALIVE_BYTES
      ) {
        throw new TypeError("Failed to fetch: keepalive body exceeds 64KiB quota.");
      }
      keepaliveInflightBytes += keepaliveBytes;
    }
    const fetchStartTime = fetchNowMs();
    let response: Response;
    try {
      try {
        response = await realFetch(resolved, mergedInit);
      } catch (error) {
        const retryMethod = String(
          mergedInit.method ?? inputRequest?.method ?? "GET",
        ).toUpperCase();
        const methodOk =
          retryMethod === "GET" ||
          retryMethod === "HEAD" ||
          retryMethod === "OPTIONS" ||
          retryMethod === "POST";
        const bodiless = mergedInit.body == null && inputRequest?.body == null;
        const aborted = mergedInit.signal?.aborted === true;
        if (!isRetriableInternalError(error) || !methodOk || !bodiless || aborted) throw error;
        response = await realFetch(resolved, mergedInit);
      }
    } finally {
      // Fetch releases the pending bytes once the request is finished, on success or failure.
      if (keepalive) keepaliveInflightBytes = Math.max(0, keepaliveInflightBytes - keepaliveBytes);
    }
    const blockedReason = responseHeaderGet(response, "x-kitesurf-blocked");
    if (responseStatus(response) === 403 && blockedReason) {
      // See followRedirects: CORS rejects before the body is read, and no page-visible
      // console callback receives the diagnostic.
      if (blockedReason === "cors") {
        cancelResponseBody(response);
        throw new TypeError("Failed to fetch");
      }
      throw new TypeError(await responseText(response));
    }
    const hopStart = requestUrlString(resolved, inputRequest);
    const followed = await followRedirects(realFetch, response, hopStart, {
      pageOrigin: origin,
      headers: outboundHeaders,
      init: mergedInit,
      requestMethod,
      redirectMode: fields.redirect,
      mode: fields.mode,
      inputRequest,
      checkRedirect: trustedMeta?.checkRedirect,
      referrer,
    });
    response = followed.response;
    response = restoreCarriedStatus(response);
    const networkHeaders = responseHeaders(response);
    if (networkHeaders) headerGuards.set(networkHeaders, "immutable");
    if (followed.hops > 0) {
      try {
        // Fetch strips the fragment from a redirected response's URL.
        let responseUrl = followed.url;
        try {
          const parsedUrl = new URL(responseUrl);
          parsedUrl.hash = "";
          responseUrl = parsedUrl.href;
        } catch {}
        Object.defineProperty(response, "url", {
          value: responseUrl,
          configurable: true,
          enumerable: true,
        });
        Object.defineProperty(response, "redirected", {
          value: true,
          configurable: true,
          enumerable: true,
        });
      } catch {}
    }
    // Subresource integrity runs before the response reaches the page; an opaque or opaque-redirect
    // response has no readable bytes, so non-empty metadata can never match it.
    const opaqueResponse =
      (response.type as string) === "opaqueredirect" ||
      (followed.tainting === "cors" && fields.mode === "no-cors");
    await verifyResponseIntegrity(fields.integrity, response, opaqueResponse);
    const initiatorType = fetchInitiatorType(trustedMeta);
    const shouldEmitTiming = !trustedMeta || trustedMeta.resourceType === "XHR";
    const finalRequestUrl = followed.url || requestUrlString(resolved, inputRequest);
    try {
      if ((response.type as string) === "opaqueredirect") {
        if (shouldEmitTiming) {
          emitFetchTiming(response, finalRequestUrl, fetchStartTime, initiatorType, true);
        }
        return response;
      }
      let computedType: "basic" | "cors" | "opaque" = "basic";
      if (DATA_URL_PATTERN.test(finalRequestUrl)) {
        // Fetch taints a data: response "basic": there is no network origin to compare.
        computedType = "basic";
      } else if (followed.tainting === "cors") {
        computedType = fields.mode === "no-cors" ? "opaque" : "cors";
      } else if (finalRequestUrl && state.pageUrl) {
        const requestOrigin = new URL(finalRequestUrl, state.pageUrl).origin;
        const pageOrigin = state.documentOrigin;
        if (requestOrigin !== pageOrigin) computedType = "cors";
      }
      if (computedType === "opaque") {
        // The page can never read an opaque response's body; end it for the same reason.
        cancelResponseBody(response);
        if (shouldEmitTiming) {
          emitFetchTiming(response, finalRequestUrl, fetchStartTime, initiatorType, true);
        }
        const OPAQUE_RESPONSE_CONSTRUCTION_STATUS = 400;
        const opaqueHeaders = newHeaders();
        headerGuards.set(opaqueHeaders, "immutable");
        const opaque = newResponse(null, {
          status: OPAQUE_RESPONSE_CONSTRUCTION_STATUS,
          headers: opaqueHeaders,
        });
        // Return the opaque response even if a property cannot be redefined: it still carries no
        // body and no headers, so a partial definition cannot leak the engine's response.
        try {
          defineOwnValues(opaque, [
            ["type", "opaque"],
            ["status", 0],
            ["ok", false],
            ["url", ""],
            ["redirected", false],
          ]);
        } catch {}
        setResponseStatusText(opaque, "");
        return opaque;
      }
      Object.defineProperty(response, "type", {
        value: computedType,
        configurable: true,
        enumerable: true,
        writable: false,
      });
      if (shouldEmitTiming) {
        emitFetchTiming(response, finalRequestUrl, fetchStartTime, initiatorType, false);
      }
    } catch {}
    return response;
  };

  (globalThis as { fetch: typeof fetch }).fetch = async function fetch(
    input: Parameters<typeof globalThis.fetch>[0],
    init?: Parameters<typeof globalThis.fetch>[1],
  ): Promise<Response> {
    try {
      return await kitesurfFetchImpl(input, init);
    } catch (error) {
      if (error instanceof TypeError) throw error;
      const aborted =
        (init as KsRequestInit | undefined)?.signal?.aborted === true ||
        (typeof EngineRequest === "function" &&
          input instanceof EngineRequest &&
          input.signal?.aborted === true);
      const errorName = (error as { name?: unknown } | null | undefined)?.name;
      if (aborted || errorName === "AbortError") throw error;
      if (isDisallowedError(error)) throw error;
      try {
        console.error("[kitesurf] fetch network error:", error);
      } catch {}
      throw new TypeError("Failed to fetch");
    }
  };
}
