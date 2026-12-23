// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Applies document encodings to URL-query and form-data serialization.

import { opts } from "./state.js";
import { REPLACEMENT_LABELS } from "./html-encoding.js";
import { finalizeInterface } from "./webidl.js";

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

// TextDecoder / TextDecoderStream conformance shims for workerd native gaps: undefined
// fatal, replacement labels, second BOM, fatal streaming state, and truncated UTF-16.

const SHIM_MARKER = Symbol.for("kitesurf.textEncodingShims");
const ISO_8859_8_I_LABELS = new Set(["csiso88598i", "iso-8859-8-i", "logical"]);
const ASCII_TRIM = /^[\t\n\f\r ]+|[\t\n\f\r ]+$/g;
const EMPTY_BYTES = new Uint8Array(0);
let NativeDecoder: typeof TextDecoder | null = null;
let NativeTransform: typeof TransformStream | null = null;

interface DecoderState {
  readonly encoding: string;
  readonly nativeEncoding: string;
  readonly fatal: boolean;
  readonly ignoreBOM: boolean;
  readonly sniffBom: boolean;
  native: TextDecoder | null;
  bomSeen: boolean;
  tailByte: number;
}

// ASCII trim and lowercase only: Unicode lowercasing would accept U+212A as "k".
function normalizeLabel(label: unknown): string {
  const text = String(label);
  const trimmed = text.replace(ASCII_TRIM, "");
  if (NON_ASCII.test(trimmed)) {
    throw new RangeError("The encoding label provided ('" + text + "') is invalid.");
  }
  return trimmed.toLowerCase();
}

function decoderOptions(options: unknown): { fatal: boolean; ignoreBOM: boolean } {
  if (options === undefined || options === null) return { fatal: false, ignoreBOM: false };
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError("The provided value is not of type 'TextDecoderOptions'.");
  }
  // WebIDL dictionary conversion reads each member, so a throwing getter propagates.
  return {
    fatal: Boolean(Reflect.get(options, "fatal")),
    ignoreBOM: Boolean(Reflect.get(options, "ignoreBOM")),
  };
}

function decoderState(
  encoding: string,
  nativeEncoding: string,
  fatal: boolean,
  ignoreBOM: boolean,
  sniffBom: boolean,
  native: TextDecoder | null,
): DecoderState {
  return {
    encoding,
    nativeEncoding,
    fatal,
    ignoreBOM,
    sniffBom,
    native,
    bomSeen: !sniffBom || ignoreBOM,
    tailByte: -1,
  };
}

function makeDecoderState(label: unknown, fatal: boolean, ignoreBOM: boolean): DecoderState {
  const normalized = normalizeLabel(label);
  // WHATWG Encoding §8.1: TextDecoder rejects the replacement encoding with RangeError.
  if (REPLACEMENT_LABELS.has(normalized)) {
    throw new RangeError("The encoding label provided ('" + String(label) + "') is invalid.");
  }
  if (normalized === "x-user-defined") {
    return decoderState("x-user-defined", normalized, fatal, ignoreBOM, false, null);
  }
  const ctor = nativeDecoder();
  if (ISO_8859_8_I_LABELS.has(normalized)) {
    const native = new ctor("iso-8859-8", { fatal, ignoreBOM });
    return decoderState("iso-8859-8-i", "iso-8859-8", fatal, ignoreBOM, false, native);
  }
  const native = new ctor(normalized, { fatal, ignoreBOM });
  const encoding = native.encoding;
  const sniffBom = encoding === "utf-8" || encoding === "utf-16le" || encoding === "utf-16be";
  if (!sniffBom) return decoderState(encoding, encoding, fatal, ignoreBOM, false, native);
  // This shim owns BOM sniffing: the native decoder must keep every BOM as U+FEFF.
  return decoderState(
    encoding,
    encoding,
    fatal,
    ignoreBOM,
    true,
    new ctor(encoding, { fatal, ignoreBOM: true }),
  );
}

function nativeDecoder(): typeof TextDecoder {
  if (NativeDecoder === null) throw new TypeError("TextDecoder is not installed.");
  return NativeDecoder;
}

function resetDecoderState(state: DecoderState): void {
  state.bomSeen = !state.sniffBom || state.ignoreBOM;
  state.tailByte = -1;
  if (state.native !== null)
    state.native = new (nativeDecoder())(state.nativeEncoding, {
      fatal: state.fatal,
      ignoreBOM: state.sniffBom || state.ignoreBOM,
    });
}

function bufferBytes(input: unknown): Uint8Array | undefined {
  const shared = typeof SharedArrayBuffer === "function";
  if (input instanceof ArrayBuffer) {
    // A detached ArrayBuffer has zero readable bytes per WebIDL AllowSharedBufferSource.
    try {
      return new Uint8Array(input);
    } catch {
      return EMPTY_BYTES;
    }
  }
  // Copy shared memory so concurrent writes cannot mutate bytes during decoding.
  if (shared && input instanceof SharedArrayBuffer) return new Uint8Array(input).slice();
  if (!ArrayBuffer.isView(input)) return undefined;
  try {
    const view = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
    return shared && input.buffer instanceof SharedArrayBuffer ? view.slice() : view;
  } catch {
    return EMPTY_BYTES;
  }
}

function decodeWithNative(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  const native = state.native;
  if (native === null) return "";
  try {
    return native.decode(bytes, { stream });
  } catch (error) {
    // A fatal error resets the decoder; workerd keeps its shift and multibyte state otherwise.
    resetDecoderState(state);
    throw error;
  }
}

function decodeUtf16(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  let data = bytes;
  if (state.tailByte >= 0) {
    data = new Uint8Array(bytes.length + 1);
    data[0] = state.tailByte;
    data.set(bytes, 1);
  }
  state.tailByte = -1;
  if (data.length % 2 === 0) return decodeWithNative(state, data, stream);
  const even = data.subarray(0, data.length - 1);
  if (stream) {
    state.tailByte = data[data.length - 1] ?? 0;
    return decodeWithNative(state, even, true);
  }
  if (state.fatal) {
    resetDecoderState(state);
    throw new TypeError("The encoded data was not valid.");
  }
  const decoded = decodeWithNative(state, even, false);
  // An unpaired lead surrogate already produced its replacement character.
  let last = -1;
  if (even.length >= 2) {
    const first = data[even.length - 2] ?? 0;
    const second = data[even.length - 1] ?? 0;
    last = state.encoding === "utf-16le" ? first | (second << 8) : (first << 8) | second;
  }
  return last >= 0xd800 && last <= 0xdbff ? decoded : decoded + "\uFFFD";
}

function decodeUserDefined(bytes: Uint8Array): string {
  let out = "";
  for (let start = 0; start < bytes.length; start += 8192) {
    out += String.fromCharCode(
      ...Array.from(bytes.subarray(start, start + 8192), (b) => (b < 0x80 ? b : 0xf780 + b - 0x80)),
    );
  }
  return out;
}

function decodeBytes(state: DecoderState, bytes: Uint8Array, stream: boolean): string {
  if (state.encoding === "x-user-defined") return decodeUserDefined(bytes);
  if (!state.sniffBom) return decodeWithNative(state, bytes, stream);
  const strip = !state.bomSeen;
  const decoded =
    state.encoding === "utf-8"
      ? decodeWithNative(state, bytes, stream)
      : decodeUtf16(state, bytes, stream);
  if (!stream) {
    resetDecoderState(state);
    return strip && decoded.startsWith("\uFEFF") ? decoded.slice(1) : decoded;
  }
  if (!strip) return decoded;
  if (decoded.startsWith("\uFEFF")) {
    state.bomSeen = true;
    return decoded.slice(1);
  }
  if (decoded !== "") state.bomSeen = true;
  return decoded;
}

class TextDecoderShim {
  readonly #state: DecoderState;

  constructor(label: unknown = "utf-8", options: unknown = undefined) {
    const normalized = decoderOptions(options);
    this.#state = makeDecoderState(label, normalized.fatal, normalized.ignoreBOM);
  }

  get encoding(): string {
    return this.#state.encoding;
  }
  get fatal(): boolean {
    return this.#state.fatal;
  }
  get ignoreBOM(): boolean {
    return this.#state.ignoreBOM;
  }

  decode(input?: unknown, options?: unknown): string {
    const state = this.#state;
    if (
      options !== undefined &&
      options !== null &&
      typeof options !== "object" &&
      typeof options !== "function"
    ) {
      throw new TypeError("The provided value is not of type 'TextDecodeOptions'.");
    }
    const stream = Boolean(options && Reflect.get(options, "stream"));
    if (input === undefined) return decodeBytes(state, EMPTY_BYTES, stream);
    const bytes = bufferBytes(input);
    if (bytes !== undefined) return decodeBytes(state, bytes, stream);
    // A bridged (boa) typed array is not a V8 view: only the native decoder can read it.
    const native = state.native;
    if (native === null) {
      throw new TypeError(
        "Failed to execute 'decode' on 'TextDecoder': The provided value is not of type '(ArrayBuffer or ArrayBufferView)'.",
      );
    }
    return native.decode(input as ArrayBuffer | ArrayBufferView, { stream });
  }
}

class TextDecoderStreamShim {
  readonly #decoder: TextDecoderShim;
  readonly #readable: ReadableStream<string>;
  readonly #writable: WritableStream<ArrayBuffer | ArrayBufferView>;

  constructor(label: unknown = "utf-8", options: unknown = undefined) {
    // Reading the dictionary once fixes `{ fatal: undefined }`, which workerd turns into true.
    const normalized = decoderOptions(options);
    const decoder = new TextDecoderShim(label, normalized);
    this.#decoder = decoder;
    if (NativeTransform === null) throw new TypeError("TransformStream is unavailable.");
    const stream = new NativeTransform<ArrayBuffer | ArrayBufferView, string>({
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
    });
    this.#readable = stream.readable;
    this.#writable = stream.writable;
  }

  get encoding(): string {
    return this.#decoder.encoding;
  }
  get fatal(): boolean {
    return this.#decoder.fatal;
  }
  get ignoreBOM(): boolean {
    return this.#decoder.ignoreBOM;
  }
  get readable(): ReadableStream<string> {
    return this.#readable;
  }
  get writable(): WritableStream<ArrayBuffer | ArrayBufferView> {
    return this.#writable;
  }
}

/** Installs conformant TextDecoder and TextDecoderStream over the realm's natives. */
export function installTextEncodingShims(targetGlobal: object): void {
  if (Reflect.get(targetGlobal, SHIM_MARKER) === true) return;
  const decoder: unknown = Reflect.get(targetGlobal, "TextDecoder");
  const transform: unknown = Reflect.get(targetGlobal, "TransformStream");
  if (typeof decoder !== "function" || typeof transform !== "function") return;
  NativeDecoder = decoder as typeof TextDecoder;
  NativeTransform = transform as typeof TransformStream;
  finalizeInterface(TextDecoderShim, {
    name: "TextDecoder",
    length: 0,
    methodLengths: { decode: 0 },
    brandOps: true,
    brandAttrs: true,
  });
  finalizeInterface(TextDecoderStreamShim, {
    name: "TextDecoderStream",
    length: 0,
    brandAttrs: true,
  });
  for (const [name, value] of [
    ["TextDecoder", TextDecoderShim],
    ["TextDecoderStream", TextDecoderStreamShim],
  ] as const) {
    if (
      !Reflect.defineProperty(targetGlobal, name, { value, writable: true, configurable: true })
    ) {
      Reflect.set(targetGlobal, name, value);
    }
  }
  Reflect.defineProperty(targetGlobal, SHIM_MARKER, { value: true, configurable: true });
}
