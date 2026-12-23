// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Applies document encodings to URL-query and form-data serialization.

import { opts } from "./state.js";

const SPECIAL_QUERY_SET = 0;
const FORM_URLENCODED_SET = 1;

const NON_ASCII = /[^\x00-\x7f]/;
const ISO_2022_JP_ESCAPES = /[\x0e\x0f\x1b]/;

function needsEncoder(s: string, encoding: string): boolean {
  return NON_ASCII.test(s) || (encoding === "ISO-2022-JP" && ISO_2022_JP_ESCAPES.test(s));
}

const ENCODED_QUERY_PROTOCOLS = new Set(["http:", "https:", "ftp:", "file:"]);

export function documentCharacterSet(): string {
  return opts?.characterSet || "UTF-8";
}

export function encodingForLabel(label: string): string | undefined {
  return opts?.encodingName?.(label);
}

function encodesAsUtf8(encoding: string): boolean {
  return (
    encoding === "UTF-8" ||
    encoding === "UTF-16LE" ||
    encoding === "UTF-16BE" ||
    encoding === "replacement"
  );
}

export function outputEncoding(encoding: string): string {
  return encodesAsUtf8(encoding) ? "UTF-8" : encoding;
}

export function characterSetOf(node: unknown): string {
  if (typeof node !== "object" || node === null || !("ownerDocument" in node)) {
    return "UTF-8";
  }
  const doc = node.ownerDocument;
  if (typeof doc !== "object" || doc === null || !("characterSet" in doc)) {
    return "UTF-8";
  }
  const cs = doc.characterSet;
  return typeof cs === "string" && cs ? cs : "UTF-8";
}

// A scan, not `/[\x00-\x20]+$/`, which backtracks quadratically on long interior runs.
function trimC0ControlOrSpace(s: string): string {
  let start = 0;
  let end = s.length;
  while (start < end && s.charCodeAt(start) <= 0x20) start++;
  while (end > start && s.charCodeAt(end - 1) <= 0x20) end--;
  return s.slice(start, end);
}

export function encodingParseUrl(
  input: string,
  base: string | URL | undefined,
  encoding: string,
): URL {
  const url = new URL(input, base);
  if (encodesAsUtf8(encoding) || !needsEncoder(input, encoding)) return url;
  if (!ENCODED_QUERY_PROTOCOLS.has(url.protocol)) return url;
  const encode = opts?.percentEncodeAfterEncoding;
  if (!encode) return url;
  const clean = trimC0ControlOrSpace(input).replace(/[\t\n\r]/g, "");
  const q = clean.indexOf("?");
  if (q < 0) return url;
  const hash = clean.indexOf("#");
  if (hash >= 0 && hash < q) return url;
  const end = hash < 0 ? clean.length : hash;
  const query = clean.slice(q + 1, end);
  if (!needsEncoder(query, encoding)) return url;
  const encoded = encode(encoding, query, SPECIAL_QUERY_SET, false);
  return new URL(clean.slice(0, q + 1) + encoded + clean.slice(end), base);
}

export function parseUrlForNode(node: unknown, input: string, base: string | URL | undefined): URL {
  if (!NON_ASCII.test(input) && !ISO_2022_JP_ESCAPES.test(input)) {
    return new URL(input, base);
  }
  return encodingParseUrl(input, base, characterSetOf(node));
}

export function urlencodedSerialize(
  entries: ReadonlyArray<readonly [string, string]>,
  encoding: string,
): string {
  const encode = opts?.percentEncodeAfterEncoding;
  if (encodesAsUtf8(encoding) || !encode) {
    const params = new URLSearchParams();
    for (const [n, v] of entries) params.append(n, v);
    return params.toString();
  }
  let out = "";
  for (const [n, v] of entries) {
    if (out) out += "&";
    out +=
      encode(encoding, n, FORM_URLENCODED_SET, true) +
      "=" +
      encode(encoding, v, FORM_URLENCODED_SET, true);
  }
  return out;
}

export function encodeHtmlBytes(encoding: string, s: string): Uint8Array | undefined {
  if (encodesAsUtf8(encoding)) return undefined;
  return opts?.encodeHtml?.(encoding, s);
}

// TextDecoder / TextDecoderStream conformance shims. Workerd's native decoders mishandle an
// undefined fatal flag, replacement encodings, a second byte order mark, a fatal streaming
// error's leftover state, and a truncated UTF-16 code unit at end of stream; the wrappers below
// fix exactly those and delegate every other encoding.

interface TextDecoderConstructorLike {
  new (label?: string, options?: { fatal: boolean; ignoreBOM: boolean }): TextDecoder;
}

const SHIM_MARKER = Symbol.for("kitesurf.textEncodingShims");

// WHATWG Encoding §4.2: these labels all select the replacement encoding.
const REPLACEMENT_LABELS = new Set([
  "csiso2022kr",
  "hz-gb-2312",
  "iso-2022-cn",
  "iso-2022-cn-ext",
  "iso-2022-kr",
  "replacement",
]);

const X_USER_DEFINED_LABELS = new Set(["x-user-defined"]);

// ISO-8859-8-I shares ISO-8859-8's decoder but reports its own name.
const ISO_8859_8_I_LABELS = new Set(["csiso88598i", "iso-8859-8-i", "logical"]);

const UTF8_BOM: readonly number[] = [0xef, 0xbb, 0xbf];
const UTF16LE_BOM: readonly number[] = [0xff, 0xfe];
const UTF16BE_BOM: readonly number[] = [0xfe, 0xff];

const EMPTY_BOM: readonly number[] = [];
const EMPTY_BYTES = new Uint8Array(0);
const USER_DEFINED_CHUNK = 8192;

let NativeDecoder: TextDecoderConstructorLike | null = null;
let NativeTransform: typeof TransformStream | null = null;

interface DecoderState {
  /** The name the encoding attribute reports. */
  readonly encoding: string;
  /** The label the native decoder was built from, for resetting it. */
  readonly nativeEncoding: string;
  readonly fatal: boolean;
  readonly ignoreBOM: boolean;
  /** Whether this decoder sniffs a leading byte order mark itself. */
  readonly sniffBom: boolean;
  readonly bom: readonly number[];
  native: TextDecoder | null;
  bomSeen: boolean;
  /** Up to `bom.length` leading bytes held while deciding whether they are the BOM. */
  readonly pending: number[];
  /** The held low byte of a UTF-16 code unit split across chunks, or -1. */
  tailByte: number;
  /** Whether the replacement decoder already emitted its one U+FFFD. */
  emittedError: boolean;
}

interface StreamState {
  readonly encoding: string;
  readonly fatal: boolean;
  readonly ignoreBOM: boolean;
  readonly readable: ReadableStream<string>;
  readonly writable: WritableStream<ArrayBuffer | ArrayBufferView>;
}

const decoderStates = new WeakMap<object, DecoderState>();
const streamStates = new WeakMap<object, StreamState>();

function stateOf(self: unknown): DecoderState {
  const state = typeof self === "object" && self !== null ? decoderStates.get(self) : undefined;
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function streamStateOf(self: unknown): StreamState {
  const state = typeof self === "object" && self !== null ? streamStates.get(self) : undefined;
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

function isAsciiWhitespace(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20;
}

// The Encoding Standard trims and ASCII-lowercases a label before matching it. Unicode
// lowercasing would turn U+212A into "k" and wrongly accept "Koi8-r" spelled with a Kelvin sign.
function normalizeLabel(label: unknown): string {
  const text = String(label);
  let start = 0;
  let end = text.length;
  while (start < end && isAsciiWhitespace(text.charCodeAt(start))) start++;
  while (end > start && isAsciiWhitespace(text.charCodeAt(end - 1))) end--;
  let normalized = "";
  for (let index = start; index < end; index++) {
    const code = text.charCodeAt(index);
    normalized += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : text[index];
  }
  if (NON_ASCII.test(normalized)) {
    throw new RangeError(`The encoding label provided ('${text}') is invalid.`);
  }
  return normalized;
}

function decoderOptions(options: unknown): { fatal: boolean; ignoreBOM: boolean } {
  if (options === undefined || options === null) return { fatal: false, ignoreBOM: false };
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError("The provided value is not of type 'TextDecoderOptions'.");
  }
  // WebIDL dictionary conversion reads each member, so a throwing getter propagates.
  const fatal: unknown = Reflect.get(options, "fatal");
  const ignoreBOM: unknown = Reflect.get(options, "ignoreBOM");
  return { fatal: Boolean(fatal), ignoreBOM: Boolean(ignoreBOM) };
}

function decodeStreamOption(options: unknown): boolean {
  if (options === undefined || options === null) return false;
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError("The provided value is not of type 'TextDecodeOptions'.");
  }
  return Boolean(Reflect.get(options, "stream"));
}

function makeDecoderState(label: unknown, fatal: boolean, ignoreBOM: boolean): DecoderState {
  const normalized = normalizeLabel(label);
  // WHATWG Encoding §8.1: TextDecoder rejects the replacement encoding with RangeError.
  if (REPLACEMENT_LABELS.has(normalized)) {
    throw new RangeError(`The encoding label provided ('${String(label)}') is invalid.`);
  }
  if (X_USER_DEFINED_LABELS.has(normalized)) {
    return {
      encoding: "x-user-defined",
      nativeEncoding: normalized,
      fatal,
      ignoreBOM,
      sniffBom: false,
      bom: EMPTY_BOM,
      native: null,
      bomSeen: true,
      pending: [],
      tailByte: -1,
      emittedError: false,
    };
  }
  const ctor = nativeDecoderConstructor();
  let nativeEncoding = normalized;
  let native: TextDecoder;
  if (ISO_8859_8_I_LABELS.has(normalized)) {
    try {
      native = new ctor(normalized, { fatal, ignoreBOM });
    } catch {
      nativeEncoding = "iso-8859-8";
      native = new ctor(nativeEncoding, { fatal, ignoreBOM });
    }
    return {
      encoding: "iso-8859-8-i",
      nativeEncoding,
      fatal,
      ignoreBOM,
      sniffBom: false,
      bom: EMPTY_BOM,
      native,
      bomSeen: true,
      pending: [],
      tailByte: -1,
      emittedError: false,
    };
  }
  // Constructing once validates the label and reports the canonical encoding name.
  native = new ctor(normalized, { fatal, ignoreBOM });
  const encoding = native.encoding;
  const bom = bomFor(encoding);
  if (bom.length === 0) {
    return {
      encoding,
      nativeEncoding: encoding,
      fatal,
      ignoreBOM,
      sniffBom: false,
      bom: EMPTY_BOM,
      native,
      bomSeen: true,
      pending: [],
      tailByte: -1,
      emittedError: false,
    };
  }
  // This shim owns BOM sniffing: the native decoder must keep a second BOM as U+FEFF.
  native = new ctor(encoding, { fatal, ignoreBOM: true });
  return {
    encoding,
    nativeEncoding: encoding,
    fatal,
    ignoreBOM,
    sniffBom: true,
    bom,
    native,
    bomSeen: ignoreBOM,
    pending: [],
    tailByte: -1,
    emittedError: false,
  };
}

function bomFor(encoding: string): readonly number[] {
  if (encoding === "utf-8") return UTF8_BOM;
  if (encoding === "utf-16le") return UTF16LE_BOM;
  if (encoding === "utf-16be") return UTF16BE_BOM;
  return EMPTY_BOM;
}

function nativeDecoderConstructor(): TextDecoderConstructorLike {
  if (NativeDecoder === null) throw new TypeError("TextDecoder is not installed.");
  return NativeDecoder;
}

function nativeTransformConstructor(): typeof TransformStream {
  if (NativeTransform === null) throw new TypeError("TransformStream is unavailable.");
  return NativeTransform;
}

function resetDecoderState(state: DecoderState): void {
  state.bomSeen = !state.sniffBom || state.ignoreBOM;
  state.pending.length = 0;
  state.tailByte = -1;
  state.emittedError = false;
  if (state.native !== null) {
    state.native = new (nativeDecoderConstructor())(state.nativeEncoding, {
      fatal: state.fatal,
      ignoreBOM: state.sniffBom ? true : state.ignoreBOM,
    });
  }
}

function bufferBytes(input: unknown): Uint8Array | undefined {
  if (input instanceof ArrayBuffer) {
    try {
      return new Uint8Array(input);
    } catch {
      // A detached ArrayBuffer has zero readable bytes per WebIDL AllowSharedBufferSource.
      return EMPTY_BYTES;
    }
  }
  if (typeof SharedArrayBuffer === "function" && input instanceof SharedArrayBuffer) {
    // Copy out of shared memory so concurrent writes cannot mutate the bytes while decoding.
    return new Uint8Array(input).slice();
  }
  if (ArrayBuffer.isView(input)) {
    try {
      const view = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
      if (typeof SharedArrayBuffer === "function" && input.buffer instanceof SharedArrayBuffer) {
        return view.slice();
      }
      return view;
    } catch {
      return EMPTY_BYTES;
    }
  }
  return undefined;
}

function decodeNativeBytes(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  const native = state.native;
  if (native === null) return "";
  try {
    return native.decode(bytes, { stream });
  } catch (error) {
    // A fatal error resets the decoder: workerd keeps its shift and multibyte state otherwise.
    resetDecoderState(state);
    throw error;
  }
}

function concatBytes(first: Uint8Array, second: Uint8Array): Uint8Array {
  if (first.length === 0) return second;
  if (second.length === 0) return first;
  const combined = new Uint8Array(first.length + second.length);
  combined.set(first, 0);
  combined.set(second, first.length);
  return combined;
}

/**
 * Removes one leading byte order mark. Returns the bytes to decode, or null when more bytes are
 * needed to decide.
 */
function stripBom(state: DecoderState, bytes: Uint8Array, stream: boolean): Uint8Array | null {
  const bom = state.bom;
  const pending = state.pending;
  if (pending.length === 0 && bytes.length > 0 && bytes[0] !== bom[0]) {
    // The common case: the stream cannot start with this BOM, so decode without copying.
    state.bomSeen = true;
    return bytes;
  }
  const take = Math.min(bom.length - pending.length, bytes.length);
  for (let index = 0; index < take; index++) pending.push(bytes[index] ?? 0);
  const rest = bytes.subarray(take);
  let matches = true;
  for (let index = 0; index < pending.length; index++) {
    if (pending[index] !== bom[index]) {
      matches = false;
      break;
    }
  }
  if (!matches) {
    const prefix = Uint8Array.from(pending);
    pending.length = 0;
    state.bomSeen = true;
    return concatBytes(prefix, rest);
  }
  if (pending.length === bom.length) {
    pending.length = 0;
    state.bomSeen = true;
    return rest;
  }
  if (stream) return null;
  // At end of stream a partial BOM is ordinary text, not a byte order mark.
  const prefix = Uint8Array.from(pending);
  pending.length = 0;
  state.bomSeen = true;
  return prefix;
}

function lastUtf16Unit(bytes: Uint8Array, evenLength: number, littleEndian: boolean): number {
  if (evenLength < 2) return -1;
  const first = bytes[evenLength - 2] ?? 0;
  const second = bytes[evenLength - 1] ?? 0;
  return littleEndian ? first | (second << 8) : (first << 8) | second;
}

function decodeUtf16(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  let data = bytes;
  if (state.tailByte >= 0) {
    const combined = new Uint8Array(data.length + 1);
    combined[0] = state.tailByte;
    combined.set(data, 1);
    data = combined;
    state.tailByte = -1;
  }
  if (data.length % 2 === 0) return decodeUnicodeBytes(state, data, stream);

  const even = data.subarray(0, data.length - 1);
  const trailing = data[data.length - 1] ?? 0;
  if (stream) {
    state.tailByte = trailing;
    return decodeUnicodeBytes(state, even, true);
  }
  if (state.fatal) {
    resetDecoderState(state);
    throw new TypeError("The encoded data was not valid.");
  }
  const decoded = decodeUnicodeBytes(state, even, false);
  // An unpaired lead surrogate at the end already produced its replacement character; the
  // trailing byte is part of that same incomplete code unit.
  const last = lastUtf16Unit(data, even.length, state.encoding === "utf-16le");
  return last >= 0xd800 && last <= 0xdbff ? decoded : decoded + "\uFFFD";
}

function decodeUnicodeBytes(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  const native = state.native;
  if (native === null) return "";
  let result: string;
  try {
    result = native.decode(bytes, { stream });
  } catch (error) {
    resetDecoderState(state);
    throw error;
  }
  // A non-streaming call finishes the stream, so the decoder resets for the next one.
  if (!stream) resetDecoderState(state);
  return result;
}

function decodeUnicode(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  let data = bytes;
  if (state.sniffBom && !state.bomSeen) {
    const decided = stripBom(state, data, stream);
    if (decided === null) return "";
    data = decided;
  }
  return state.encoding === "utf-8"
    ? decodeUnicodeBytes(state, data, stream)
    : decodeUtf16(state, data, stream);
}

function decodeUserDefined(bytes: Uint8Array): string {
  let decoded = "";
  for (let start = 0; start < bytes.length; start += USER_DEFINED_CHUNK) {
    const end = Math.min(start + USER_DEFINED_CHUNK, bytes.length);
    const units = new Array<number>(end - start);
    for (let index = start; index < end; index++) {
      const byte = bytes[index] ?? 0;
      units[index - start] = byte < 0x80 ? byte : 0xf780 + byte - 0x80;
    }
    decoded += String.fromCharCode(...units);
  }
  return decoded;
}

function decodeBytes(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  if (state.encoding === "x-user-defined") return decodeUserDefined(bytes);
  if (state.sniffBom) return decodeUnicode(state, bytes, stream);
  return decodeNativeBytes(state, bytes, stream);
}

class TextDecoderShim {
  readonly #state: DecoderState;

  constructor(label: unknown = "utf-8", options: unknown = undefined) {
    const normalized = decoderOptions(options);
    this.#state = makeDecoderState(label, normalized.fatal, normalized.ignoreBOM);
    decoderStates.set(this, this.#state);
  }

  get encoding(): string {
    return stateOf(this).encoding;
  }

  get fatal(): boolean {
    return stateOf(this).fatal;
  }

  get ignoreBOM(): boolean {
    return stateOf(this).ignoreBOM;
  }

  decode(input?: unknown, options?: unknown): string {
    const state = stateOf(this);
    const stream = decodeStreamOption(options);
    if (input === undefined) return decodeBytes(state, EMPTY_BYTES, stream);
    const bytes = bufferBytes(input);
    if (bytes !== undefined) return decodeBytes(state, bytes, stream);
    // A bridged (boa) typed array is not a V8 view: only the native decoder can read it.
    const native = state.native;
    if (native === null) {
      throw new TypeError(
        "Failed to execute 'decode' on 'TextDecoder': The provided value is not of type " +
          "'(ArrayBuffer or ArrayBufferView)'.",
      );
    }
    return native.decode(input as ArrayBuffer | ArrayBufferView, { stream });
  }
}

// The IDL makes both decode() arguments optional, so its length is 0, not the class method's 2.
Object.defineProperty(TextDecoderShim.prototype.decode, "length", {
  value: 0,
  writable: false,
  enumerable: false,
  configurable: true,
});

class TextDecoderStreamShim {
  readonly #state: StreamState;

  constructor(label: unknown = "utf-8", options: unknown = undefined) {
    // Reading the dictionary once fixes `{ fatal: undefined }`, which workerd turns into true.
    const normalized = decoderOptions(options);
    const decoder = new TextDecoderShim(label, normalized);
    const transformer: Transformer<ArrayBuffer | ArrayBufferView, string> = {
      transform: (chunk, controller): void => {
        if (chunk === undefined) {
          throw new TypeError(
            "Failed to execute 'write' on 'WritableStreamDefaultWriter': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.",
          );
        }
        const text = decoder.decode(chunk, { stream: true });
        if (text !== "") controller.enqueue(text);
      },
      flush: (controller): void => {
        const text = decoder.decode();
        if (text !== "") controller.enqueue(text);
      },
    };
    const stream = new (nativeTransformConstructor())<ArrayBuffer | ArrayBufferView, string>(
      transformer,
    );
    this.#state = {
      encoding: decoder.encoding,
      fatal: decoder.fatal,
      ignoreBOM: decoder.ignoreBOM,
      readable: stream.readable,
      writable: stream.writable,
    };
    streamStates.set(this, this.#state);
  }

  get encoding(): string {
    return streamStateOf(this).encoding;
  }

  get fatal(): boolean {
    return streamStateOf(this).fatal;
  }

  get ignoreBOM(): boolean {
    return streamStateOf(this).ignoreBOM;
  }

  get readable(): ReadableStream<string> {
    return streamStateOf(this).readable;
  }

  get writable(): WritableStream<ArrayBuffer | ArrayBufferView> {
    return streamStateOf(this).writable;
  }
}

function makeEnumerable(proto: object, names: readonly string[]): void {
  for (const name of names) {
    const descriptor = Object.getOwnPropertyDescriptor(proto, name);
    if (descriptor) Object.defineProperty(proto, name, { ...descriptor, enumerable: true });
  }
}

function defineInterface(ctor: object, proto: object, name: string, length: number): void {
  Object.defineProperty(ctor, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(ctor, "length", {
    value: length,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(proto, Symbol.toStringTag, {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
}

function publish(targetGlobal: object, name: string, value: unknown): void {
  try {
    Object.defineProperty(targetGlobal, name, {
      value,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  } catch {
    Reflect.set(targetGlobal, name, value);
  }
}

/** Repairs the WebIDL shape of a native interface the shim does not otherwise wrap. */
function repairNativeInterface(targetGlobal: object, name: string): void {
  const ctor: unknown = Reflect.get(targetGlobal, name);
  if (typeof ctor !== "function") return;
  const proto: unknown = Reflect.get(ctor, "prototype");
  if (typeof proto !== "object" || proto === null) return;
  try {
    defineInterface(ctor, proto, name, 0);
  } catch {}
}

/**
 * Installs conformant TextDecoder and TextDecoderStream interfaces over the realm's natives, and
 * repairs the TextEncoder and TextEncoderStream IDL shape. Idempotent per realm.
 */
export function installTextEncodingShims(targetGlobal: object): void {
  if (Reflect.get(targetGlobal, SHIM_MARKER) === true) return;
  const decoder: unknown = Reflect.get(targetGlobal, "TextDecoder");
  const transform: unknown = Reflect.get(targetGlobal, "TransformStream");
  if (typeof decoder !== "function" || typeof transform !== "function") return;
  NativeDecoder = decoder as TextDecoderConstructorLike;
  NativeTransform = transform as typeof TransformStream;

  makeEnumerable(TextDecoderShim.prototype, ["encoding", "fatal", "ignoreBOM", "decode"]);
  defineInterface(TextDecoderShim, TextDecoderShim.prototype, "TextDecoder", 0);
  makeEnumerable(TextDecoderStreamShim.prototype, [
    "encoding",
    "fatal",
    "ignoreBOM",
    "readable",
    "writable",
  ]);
  defineInterface(TextDecoderStreamShim, TextDecoderStreamShim.prototype, "TextDecoderStream", 0);

  publish(targetGlobal, "TextDecoder", TextDecoderShim);
  publish(targetGlobal, "TextDecoderStream", TextDecoderStreamShim);
  repairNativeInterface(targetGlobal, "TextEncoder");
  repairNativeInterface(targetGlobal, "TextEncoderStream");

  try {
    Object.defineProperty(targetGlobal, SHIM_MARKER, { value: true, configurable: true });
  } catch {}
}
