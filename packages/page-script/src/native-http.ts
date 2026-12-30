// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Owns the package's captured HTTP intrinsics. The privileged transport stamps headers and
// releases opaque responses after page code has run, so every request/response read or write on
// that path uses these captures instead of a page-mutable global or prototype.

import { ksGlobal } from "./state.ts";

declare global {
  interface Uint8ArrayConstructor {
    fromBase64(value: string): Uint8Array<ArrayBuffer>;
  }

  interface Uint8Array<TArrayBuffer extends ArrayBufferLike = ArrayBufferLike> {
    toBase64(): string;
  }
}

// Captured before page scripts run; installRequestShim() replaces the public Request later.
export const nativeApply = Reflect.apply;
const nativeConstruct = Reflect.construct;
const nativeDefineProperty = Object.defineProperty;
const nativeGetOwnPropertyDescriptor = Object.getOwnPropertyDescriptor;
const nativeHasOwnProperty = Object.prototype.hasOwnProperty;
const nativeGetPrototypeOf = Object.getPrototypeOf;
const nativeCreate = Object.create;
const nativeOwnKeys = Reflect.ownKeys;
const nativeReflectGet = Reflect.get;
const nativeObject = Object;
const NativePromise: PromiseConstructor = ksGlobal.Promise;
export const NativeUint8Array: Uint8ArrayConstructor = ksGlobal.Uint8Array;
const nativeFromBase64 = NativeUint8Array.fromBase64;
const typedArrayTagGetter = nativeGetOwnPropertyDescriptor(
  nativeGetPrototypeOf(NativeUint8Array.prototype),
  Symbol.toStringTag,
)?.get;

export function isNativeUint8Array(value: unknown): value is Uint8Array {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof typedArrayTagGetter === "function" &&
    nativeApply(typedArrayTagGetter, value, []) === "Uint8Array"
  );
}

const NativeHeaders: typeof Headers | undefined = ksGlobal.Headers;
const NativeResponse: typeof Response | undefined = ksGlobal.Response;
const headersProto: Headers | undefined = NativeHeaders?.prototype;
const nativeGet = headersProto?.get;
const nativeSet = headersProto?.set;
const nativeHas = headersProto?.has;
const nativeDelete = headersProto?.delete;
const nativeAppend = headersProto?.append;
const nativeForEach = headersProto?.forEach;

const NativeRequest: typeof Request | undefined = ksGlobal.Request;
const requestProto: Request | undefined = NativeRequest?.prototype;
const responseProto: Response | undefined = ksGlobal.Response?.prototype;

type NativeGetter = (this: unknown) => unknown;
type NativeMethod = (this: unknown, ...args: unknown[]) => unknown;

// Body and header accessors live on shared mixin prototypes in some runtimes, so look up the
// nearest own descriptor along the native chain instead of assuming Request.prototype owns it.
function findDescriptor(proto: object | undefined, name: string): PropertyDescriptor | undefined {
  const MAX_PROTOTYPE_DEPTH = 8;
  let current = proto;
  for (let depth = 0; current && depth < MAX_PROTOTYPE_DEPTH; depth++) {
    const descriptor = nativeGetOwnPropertyDescriptor(current, name);
    if (descriptor) return descriptor;
    current = nativeGetPrototypeOf(current) as object | undefined;
  }
  return undefined;
}

function protoGetter(proto: object | undefined, name: string): NativeGetter | undefined {
  if (!proto) return undefined;
  const descriptor = findDescriptor(proto, name);
  return typeof descriptor?.get === "function" ? descriptor.get : undefined;
}

function protoMethod(proto: object | undefined, name: string): NativeMethod | undefined {
  if (!proto) return undefined;
  const descriptor = findDescriptor(proto, name);
  return typeof descriptor?.value === "function" ? descriptor.value : undefined;
}

const nativeRequestHeaders = protoGetter(requestProto, "headers");
const nativeRequestUrl = protoGetter(requestProto, "url");
const nativeRequestMethod = protoGetter(requestProto, "method");
const nativeRequestRedirect = protoGetter(requestProto, "redirect");
const nativeRequestCache = protoGetter(requestProto, "cache");
const nativeRequestBody = protoGetter(requestProto, "body");
const nativeRequestSignal = protoGetter(requestProto, "signal");
const nativeRequestArrayBuffer = protoMethod(requestProto, "arrayBuffer");

const nativeResponseUrl = protoGetter(responseProto, "url");
const nativeResponseOk = protoGetter(responseProto, "ok");
const nativeResponseHeaders = protoGetter(responseProto, "headers");
const nativeResponseArrayBuffer = protoMethod(responseProto, "arrayBuffer");
const nativeResponseBodyUsed = protoGetter(responseProto, "bodyUsed");

const nativeResponseStatus = protoGetter(responseProto, "status");
const nativeResponseType = protoGetter(responseProto, "type");
const nativeResponseBody = protoGetter(responseProto, "body");
const nativeResponseText = protoMethod(responseProto, "text");
const nativeStreamCancel = protoMethod(
  typeof ReadableStream === "function" ? ReadableStream.prototype : undefined,
  "cancel",
);
const nativeStreamGetReader = protoMethod(
  typeof ReadableStream === "function" ? ReadableStream.prototype : undefined,
  "getReader",
);
const nativeStreamLocked = protoGetter(
  typeof ReadableStream === "function" ? ReadableStream.prototype : undefined,
  "locked",
);
const nativeReaderRead = protoMethod(
  typeof ReadableStreamDefaultReader === "function"
    ? ReadableStreamDefaultReader.prototype
    : undefined,
  "read",
);
const nativeReaderCancel = protoMethod(
  typeof ReadableStreamDefaultReader === "function"
    ? ReadableStreamDefaultReader.prototype
    : undefined,
  "cancel",
);
const NativeReadableStream: typeof ReadableStream | undefined =
  typeof ReadableStream === "function" ? ReadableStream : undefined;
const nativeResponseStatusText = protoGetter(responseProto, "statusText");
const byteControllerProto: ReadableByteStreamController | undefined =
  typeof ReadableByteStreamController === "function"
    ? ReadableByteStreamController.prototype
    : undefined;
const nativeByteControllerEnqueue = protoMethod(byteControllerProto, "enqueue");
const nativeByteControllerClose = protoMethod(byteControllerProto, "close");
const nativeByteControllerError = protoMethod(byteControllerProto, "error");
const nativeByteControllerByobRequest = protoGetter(byteControllerProto, "byobRequest");
const byobRequestProto: ReadableStreamBYOBRequest | undefined =
  typeof ReadableStreamBYOBRequest === "function" ? ReadableStreamBYOBRequest.prototype : undefined;
const nativeByobView = protoGetter(byobRequestProto, "view");
const nativeByobRespond = protoMethod(byobRequestProto, "respond");
const nativeUint8Set = protoMethod(NativeUint8Array.prototype, "set");
const nativeUint8Subarray = protoMethod(NativeUint8Array.prototype, "subarray");
const nativeToBase64 = protoMethod(NativeUint8Array.prototype, "toBase64");

const NativeBlob: typeof Blob | undefined = ksGlobal.Blob;
const blobProto: Blob | undefined = NativeBlob?.prototype;
const nativeBlobArrayBuffer = protoMethod(blobProto, "arrayBuffer");
const nativeBlobText = protoMethod(blobProto, "text");
const nativeBlobType = protoGetter(blobProto, "type");

const NativeTextDecoder: typeof TextDecoder | undefined = ksGlobal.TextDecoder;
const nativeTextDecoderDecode = protoMethod(NativeTextDecoder?.prototype, "decode");

// A missing capture must fail closed: skipping a stamped header or a body read can change
// authentication, policy, or which bytes the page observes.
function requireIntrinsic<T>(value: T | undefined, name: string): T {
  if (value === undefined) {
    throw new TypeError(`kitesurf: native ${name} is unavailable`);
  }
  return value;
}

// The resource coalescer keeps privileged results in a Map; capture its operations so a page
// hook cannot read, replace or detach an entry.
const nativeMapGet = requireIntrinsic(Map.prototype.get, "Map.prototype.get");
const nativeMapSet = requireIntrinsic(Map.prototype.set, "Map.prototype.set");
const nativeMapDelete = requireIntrinsic(Map.prototype.delete, "Map.prototype.delete");
const nativeWeakMapGet = requireIntrinsic(WeakMap.prototype.get, "WeakMap.prototype.get");
const nativeWeakMapSet = requireIntrinsic(WeakMap.prototype.set, "WeakMap.prototype.set");
const engineResponseUrls = new WeakMap<object, string>();

export function mapGet<K, V>(map: Map<K, V>, key: K): V | undefined {
  return nativeApply(nativeMapGet, map, [key]) as V | undefined;
}

export function mapSet<K, V>(map: Map<K, V>, key: K, value: V): void {
  nativeApply(nativeMapSet, map, [key, value]);
}

export function mapDelete<K, V>(map: Map<K, V>, key: K): void {
  nativeApply(nativeMapDelete, map, [key]);
}

export function base64ToBytes(text: string): Uint8Array {
  const fromBase64 = requireIntrinsic(nativeFromBase64, "Uint8Array.fromBase64");
  return nativeApply(fromBase64, NativeUint8Array, [text]) as Uint8Array;
}

export function bytesToBase64(bytes: Uint8Array): string {
  const toBase64 = requireIntrinsic(nativeToBase64, "Uint8Array.prototype.toBase64");
  return nativeApply(toBase64, bytes, []) as string;
}

type HeadersArg = ConstructorParameters<typeof Headers>[0];

export function newHeaders(init?: HeadersArg): Headers {
  return NativeHeaders ? new NativeHeaders(init) : new Headers(init);
}

export function newResponse(body?: BodyInit | null, init?: ResponseInit): Response {
  return NativeResponse ? new NativeResponse(body, init) : new Response(body, init);
}

export function hdrGet(headers: Headers | null, name: string): string | null {
  if (!headers) return null;
  try {
    return nativeGet ? nativeApply(nativeGet, headers, [name]) : headers.get(name);
  } catch {
    return null;
  }
}

export function hdrHas(headers: Headers, name: string): boolean {
  try {
    return nativeHas ? nativeApply(nativeHas, headers, [name]) : headers.has(name);
  } catch {
    return false;
  }
}

export function hdrSet(headers: Headers, name: string, value: string): void {
  // Engine-owned carriers bypass page-facing filters through these captured methods.
  try {
    if (nativeSet) nativeApply(nativeSet, headers, [name, value]);
    else headers.set(name, value);
  } catch {
    // Omit an invalid carrier rather than failing the request; absent hints are conservative.
  }
}

export function hdrAppend(headers: Headers, name: string, value: string): void {
  try {
    if (nativeAppend) nativeApply(nativeAppend, headers, [name, value]);
    else headers.append(name, value);
  } catch {}
}

export function hdrDelete(headers: Headers, name: string): void {
  try {
    if (nativeDelete) nativeApply(nativeDelete, headers, [name]);
    else headers.delete(name);
  } catch {}
}

/** Native header pairs in iteration order, as own data properties of a fresh array. */
export function hdrEntries(headers: Headers | null): Array<[string, string]> {
  if (!headers) return [];
  const forEach = requireIntrinsic(nativeForEach, "Headers.prototype.forEach");
  const rows: Array<[string, string]> = [];
  let index = 0;
  nativeApply(forEach, headers, [
    (value: string, name: string) => {
      nativeDefineProperty(rows, index, {
        value: [name, value],
        writable: true,
        enumerable: true,
        configurable: true,
      });
      index += 1;
    },
  ]);
  return rows;
}

export function newNativeRequest(
  input: Parameters<typeof globalThis.fetch>[0],
  init?: Parameters<typeof globalThis.fetch>[1],
): Request {
  const ctor = requireIntrinsic(NativeRequest, "Request");
  return nativeConstruct(ctor, [input, init]) as Request;
}

export function requestHeaders(request: Request): Headers {
  const getter = requireIntrinsic(nativeRequestHeaders, "Request.prototype.headers");
  return nativeApply(getter, request, []) as Headers;
}

export function requestUrl(request: Request): string {
  const getter = requireIntrinsic(nativeRequestUrl, "Request.prototype.url");
  return nativeApply(getter, request, []) as string;
}

export function requestMethod(request: Request): string {
  const getter = requireIntrinsic(nativeRequestMethod, "Request.prototype.method");
  return nativeApply(getter, request, []) as string;
}

export function requestRedirect(request: Request): string {
  const getter = requireIntrinsic(nativeRequestRedirect, "Request.prototype.redirect");
  return nativeApply(getter, request, []) as string;
}

export function requestCache(request: Request): string {
  const getter = requireIntrinsic(nativeRequestCache, "Request.prototype.cache");
  return nativeApply(getter, request, []) as string;
}

export function requestBody(request: Request): ReadableStream<Uint8Array> | null {
  const getter = requireIntrinsic(nativeRequestBody, "Request.prototype.body");
  return nativeApply(getter, request, []) as ReadableStream<Uint8Array> | null;
}

export function requestSignal(request: Request): AbortSignal | null {
  const getter = requireIntrinsic(nativeRequestSignal, "Request.prototype.signal");
  return nativeApply(getter, request, []) as AbortSignal | null;
}

export function requestArrayBuffer(request: Request): Promise<ArrayBuffer> {
  const method = requireIntrinsic(nativeRequestArrayBuffer, "Request.prototype.arrayBuffer");
  return nativeApply(method, request, []) as Promise<ArrayBuffer>;
}

export function responseOk(response: Response): boolean {
  const value = ownDataValue(response, "ok");
  if (typeof value === "boolean") return value;
  const getter = requireIntrinsic(nativeResponseOk, "Response.prototype.ok");
  return nativeApply(getter, response, []) as boolean;
}

export function responseArrayBuffer(response: Response): Promise<ArrayBuffer> {
  const method = requireIntrinsic(nativeResponseArrayBuffer, "Response.prototype.arrayBuffer");
  return nativeApply(method, response, []) as Promise<ArrayBuffer>;
}

export function blobArrayBuffer(blob: Blob): Promise<ArrayBuffer> {
  const method = requireIntrinsic(nativeBlobArrayBuffer, "Blob.prototype.arrayBuffer");
  return nativeApply(method, blob, []) as Promise<ArrayBuffer>;
}

export function blobText(blob: Blob): Promise<string> {
  const method = requireIntrinsic(nativeBlobText, "Blob.prototype.text");
  return nativeApply(method, blob, []) as Promise<string>;
}

export function blobType(blob: Blob): string {
  const getter = requireIntrinsic(nativeBlobType, "Blob.prototype.type");
  return nativeApply(getter, blob, []) as string;
}

export function decodeBytes(bytes: Uint8Array, encoding = "utf-8"): string {
  const ctor = requireIntrinsic(NativeTextDecoder, "TextDecoder");
  const decoder = nativeConstruct(ctor, [encoding]) as TextDecoder;
  return textDecoderDecode(decoder, bytes);
}

export function textDecoderDecode(
  decoder: TextDecoder,
  bytes: Uint8Array,
  options?: { stream?: boolean },
): string {
  const method = requireIntrinsic(nativeTextDecoderDecode, "TextDecoder.prototype.decode");
  const args: unknown[] = options === undefined ? [bytes] : [bytes, options];
  return nativeApply(method, decoder, args) as string;
}

export function responseHeaders(response: Response | null): Headers | null {
  if (!response) return null;
  try {
    const own = ownDataValue(response, "headers");
    if (typeof own === "object" && own !== null && nativeGetPrototypeOf(own) === headersProto) {
      return own as Headers;
    }
    const headers = nativeResponseHeaders
      ? (nativeApply(nativeResponseHeaders, response, []) as Headers)
      : response.headers;
    return headers ?? null;
  } catch {
    return null;
  }
}

export function responseHeaderGet(response: Response | null, name: string): string | null {
  return hdrGet(responseHeaders(response), name);
}

// Status, url and body reads never fall back to the page-replaceable property: an engine
// response may still carry a cross-origin Location the page must not observe, and a
// page-installed getter would run with that response as its receiver. A missing capture
// fails the fetch closed instead.
function nativeResponseRead<T>(getter: (() => unknown) | undefined, response: Response): T {
  if (!getter) throw new TypeError("Failed to fetch");
  try {
    return nativeApply(getter, response, []) as T;
  } catch {
    throw new TypeError("Failed to fetch");
  }
}

function ownDataValue(target: object, name: string): unknown {
  const descriptor = nativeGetOwnPropertyDescriptor(target, name);
  if (!descriptor) return undefined;
  if (nativeApply(nativeHasOwnProperty, descriptor, ["value"]) !== true) return undefined;
  return descriptor.value;
}

export function responseStatus(response: Response): number {
  const value = ownDataValue(response, "status");
  if (typeof value === "number") return value;
  return nativeResponseRead<number>(nativeResponseStatus, response);
}

export function responseType(response: Response): string {
  const value = ownDataValue(response, "type");
  if (typeof value === "string") return value;
  return nativeResponseRead<string>(nativeResponseType, response);
}

export function responseUrl(response: Response): string {
  return String(nativeResponseRead<string | null>(nativeResponseUrl, response) ?? "");
}

export function recordResponseUrl(response: Response, url: string): void {
  nativeApply(nativeWeakMapSet, engineResponseUrls, [response, url]);
}

/** The URL the engine assigned to a response, ignoring a page-defined own `url` property. */
export function responseEngineUrl(response: Response): string {
  const recorded = nativeApply(nativeWeakMapGet, engineResponseUrls, [response]) as
    | string
    | undefined;
  if (recorded !== undefined) return recorded;
  return responseUrl(response);
}

/**
 * The URL after redirects. The page fetch shim records the followed URL as an own `url` property;
 * the native accessor only reports a URL the runtime itself assigned to the response.
 */
export function responseFollowedUrl(response: Response): string {
  const value = ownDataValue(response, "url");
  if (typeof value === "string" && value !== "") return value;
  return responseUrl(response);
}

export function responseBody(response: Response): ReadableStream<Uint8Array> | null {
  const getter = requireIntrinsic(nativeResponseBody, "Response.prototype.body");
  return nativeApply(getter, response, []) as ReadableStream<Uint8Array> | null;
}

export function responseBodyUsed(response: Response): boolean {
  return nativeResponseRead<boolean>(nativeResponseBodyUsed, response);
}

export function responseBodyLocked(response: Response): boolean {
  const body = responseBody(response);
  if (!body) return false;
  const getter = requireIntrinsic(nativeStreamLocked, "ReadableStream.prototype.locked");
  return nativeApply(getter, body, []) as boolean;
}

export function streamGetReader<T>(stream: ReadableStream<T>): ReadableStreamDefaultReader<T> {
  const method = requireIntrinsic(nativeStreamGetReader, "ReadableStream.prototype.getReader");
  return nativeApply(method, stream, []) as ReadableStreamDefaultReader<T>;
}

export function streamCancel<T>(stream: ReadableStream<T>, reason?: unknown): Promise<void> {
  if (!nativeStreamCancel) return Promise.resolve();
  return nativeApply(nativeStreamCancel, stream, [reason]) as Promise<void>;
}

export function readerRead<T>(
  reader: ReadableStreamDefaultReader<T>,
): Promise<ReadableStreamReadResult<T>> {
  const method = requireIntrinsic(nativeReaderRead, "ReadableStreamDefaultReader.prototype.read");
  return nativeApply(method, reader, []) as Promise<ReadableStreamReadResult<T>>;
}

export function readerCancel<T>(reader: ReadableStreamDefaultReader<T>, reason: unknown): void {
  const method = requireIntrinsic(
    nativeReaderCancel,
    "ReadableStreamDefaultReader.prototype.cancel",
  );
  const cancelled = nativeApply(method, reader, [reason]) as Promise<void>;
  void cancelled.catch(() => {});
}

export function byteControllerClose(controller: ReadableByteStreamController): void {
  const method = requireIntrinsic(
    nativeByteControllerClose,
    "ReadableByteStreamController.prototype.close",
  );
  nativeApply(method, controller, []);
  const byob = nativeByteControllerByobRequest
    ? (nativeApply(
        nativeByteControllerByobRequest,
        controller,
        [],
      ) as ReadableStreamBYOBRequest | null)
    : null;
  if (byob && nativeByobRespond) nativeApply(nativeByobRespond, byob, [0]);
}

export function byteControllerError(
  controller: ReadableByteStreamController,
  reason: unknown,
): void {
  const method = requireIntrinsic(
    nativeByteControllerError,
    "ReadableByteStreamController.prototype.error",
  );
  nativeApply(method, controller, [reason]);
}

export function byteControllerEnqueue(
  controller: ReadableByteStreamController,
  chunk: Uint8Array,
): void {
  if (chunk.byteLength === 0) return;
  const byob = nativeByteControllerByobRequest
    ? (nativeApply(
        nativeByteControllerByobRequest,
        controller,
        [],
      ) as ReadableStreamBYOBRequest | null)
    : null;
  if (byob && nativeByobView && nativeByobRespond && nativeUint8Set && nativeUint8Subarray) {
    const view = nativeApply(nativeByobView, byob, []) as ArrayBufferView | null;
    if (view && view.byteLength > 0) {
      const target = nativeConstruct(NativeUint8Array, [
        view.buffer,
        view.byteOffset,
        view.byteLength,
      ]) as Uint8Array;
      const n = Math.min(view.byteLength, chunk.byteLength);
      const head =
        n < chunk.byteLength
          ? (nativeApply(nativeUint8Subarray, chunk, [0, n]) as Uint8Array)
          : chunk;
      nativeApply(nativeUint8Set, target, [head, 0]);
      nativeApply(nativeByobRespond, byob, [n]);
      if (n < chunk.byteLength) {
        const tail = nativeApply(nativeUint8Subarray, chunk, [n]) as Uint8Array;
        // A byte-stream enqueue detaches the buffer it is handed; copy so a chunk that
        // shares its buffer with another view (a tee'd body, a reused scratch buffer) survives.
        const copy = nativeConstruct(NativeUint8Array, [tail]) as Uint8Array;
        const enqueue = requireIntrinsic(
          nativeByteControllerEnqueue,
          "ReadableByteStreamController.prototype.enqueue",
        );
        nativeApply(enqueue, controller, [copy]);
      }
      return;
    }
  }
  const method = requireIntrinsic(
    nativeByteControllerEnqueue,
    "ReadableByteStreamController.prototype.enqueue",
  );
  nativeApply(method, controller, [chunk]);
}

export function newNativeByteReadableStream(source: {
  start?: (controller: ReadableByteStreamController) => void;
  pull?: (controller: ReadableByteStreamController) => Promise<void> | void;
  cancel?: (reason?: unknown) => Promise<void> | void;
}): ReadableStream<Uint8Array> {
  const ctor = requireIntrinsic(NativeReadableStream, "ReadableStream");
  // Null-prototype source and strategy prevent Object.prototype poisoning from affecting creation.
  const safeSource = nativeCreate(null) as Record<string, unknown>;
  safeSource.type = "bytes";
  if (source.start) safeSource.start = source.start;
  if (source.pull) safeSource.pull = source.pull;
  if (source.cancel) safeSource.cancel = source.cancel;
  const safeStrategy = nativeCreate(null) as Record<string, unknown>;
  return nativeConstruct(ctor, [safeSource, safeStrategy]) as ReadableStream<Uint8Array>;
}

/** A response with `body` and the status, status text and headers of `source`. */
export function newNativeResponseLike(
  body: ReadableStream<Uint8Array>,
  source: Response,
): Response {
  const ctor = requireIntrinsic(NativeResponse, "Response");
  const statusText = requireIntrinsic(nativeResponseStatusText, "Response.prototype.statusText");
  const init = nativeCreate(null) as Record<string, unknown>;
  init.status = responseStatus(source);
  init.statusText = nativeApply(statusText, source, []) as string;
  init.headers = responseHeaders(source);
  return nativeConstruct(ctor, [body, init]) as Response;
}

export async function responseText(response: Response): Promise<string> {
  if (!nativeResponseText) throw new TypeError("Failed to fetch");
  return (await nativeApply(nativeResponseText, response, [])) as string;
}

/** Drop an engine response's body without handing it to a page callback. */
export function cancelResponseBody(response: Response): void {
  try {
    if (!nativeResponseBody || !nativeStreamCancel) return;
    const body: unknown = nativeApply(nativeResponseBody, response, []);
    if (!body) return;
    const cancelled = nativeApply(nativeStreamCancel, body, []) as Promise<void> | undefined;
    if (cancelled && typeof cancelled.catch === "function") void cancelled.catch(() => {});
  } catch {}
}

/** Defines an own property through the captured intrinsic, so no inherited setter runs. */
export function defineOwn(target: object, key: PropertyKey, descriptor: PropertyDescriptor): void {
  nativeDefineProperty(target, key, descriptor);
}

export function newNativePromise<T>(
  executor: (
    resolve: (value: T | PromiseLike<T>) => void,
    reject: (reason?: unknown) => void,
  ) => void,
): Promise<T> {
  return new NativePromise<T>(executor);
}

/** Copies own enumerable properties (getters included) onto a null-prototype object. */
export function copyOwnEnumerable<T extends object>(source: object | null | undefined): T {
  const target = nativeCreate(null) as T;
  if (source === null || source === undefined) return target;
  const from: object = nativeObject(source);
  const keys = nativeOwnKeys(from);
  for (let i = 0; i < keys.length; i++) {
    const key = keys[i];
    const descriptor = nativeGetOwnPropertyDescriptor(from, key);
    if (!descriptor || descriptor.enumerable !== true) continue;
    nativeDefineProperty(target, key, {
      value: nativeReflectGet(from, key),
      writable: true,
      enumerable: true,
      configurable: true,
    });
  }
  return target;
}
