// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// XHR response decoding: MIME parsing, charset selection, text and document conversion.

import { decodeHtmlBytes, encodingFromContentType } from "@kitesurf/dom-shim/html-encoding";
import { trimHttpWhitespace } from "./http-shared.ts";
import { extractMimeType, serializeMimeType } from "./mime-type.ts";
import { ksGlobal } from "./state.ts";

export interface XhrMimeType {
  /** The MIME type serialized by the MIME Sniffing standard. */
  serialized: string;
  /** The serialized type/subtype, lowercased. */
  essence: string;
  /** The canonical encoding named by a `charset` parameter, or null when absent or unusable. */
  charset: string | null;
}

export interface XhrResponseState {
  readyState: number;
  status: number;
  responseURL: string;
  url: string;
  method: string;
  responseType: string;
  text: string;
  buf: ArrayBuffer | null;
  resHeaders: Headers | null;
  overrideMime: XhrMimeType | null;
  jsonCache: unknown;
  blobCache: Blob | null | undefined;
  documentCache: unknown;
}

export type XhrParseXml = (
  bytes: Uint8Array,
  charset: string | null,
  url: string,
  essence: string,
) => unknown;

const XML_DECLARATION_LIMIT = 256;
const XML_ENCODING_PATTERN =
  /^<\?xml[\t\n\r ][^?]*encoding[\t\n\r ]*=[\t\n\r ]*(?:"([^"]+)"|'([^']+)')/;
const NativeTextDecoder = ksGlobal.TextDecoder;

const XML_FALLBACK_MIME: XhrMimeType = {
  serialized: "text/xml",
  essence: "text/xml",
  charset: null,
};

export const OCTET_STREAM_MIME: XhrMimeType = {
  serialized: "application/octet-stream",
  essence: "application/octet-stream",
  charset: null,
};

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
  const raw = segment.slice(equals + 1);
  const token = trimHttpWhitespace(raw);
  const unquoted =
    token.length >= 2 && token[0] === '"' && token[token.length - 1] === '"'
      ? token.slice(1, -1)
      : token;
  if (token === "" || unquoted.toLowerCase() === "utf-8") return segment;
  const start = segment.indexOf(token, equals + 1);
  return segment.slice(0, start) + "UTF-8" + segment.slice(start + token.length);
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
function sniffXmlEncoding(bytes: Uint8Array): string | null {
  const limit = Math.min(bytes.length, XML_DECLARATION_LIMIT);
  const prefix = String.fromCharCode(...bytes.subarray(0, limit));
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

function headerMime(s: XhrResponseState): string | null {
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
export function finalMime(s: XhrResponseState): XhrMimeType {
  if (s.overrideMime !== null) return s.overrideMime;
  return parseXhrMimeType(extractMimeType(headerMime(s))) ?? XML_FALLBACK_MIME;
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
export function xhrTextResponse(s: XhrResponseState, buf: ArrayBuffer): string {
  const bytes = new Uint8Array(buf);
  if (s.responseType === "json") return decodeBytes(bytes, "utf-8");
  const bom = bomEncoding(bytes);
  if (bom !== null) return decodeBytes(bytes, bom);
  const overrideCharset =
    s.overrideMime !== null && charsetParameterOf(s.overrideMime.serialized) !== null
      ? s.overrideMime.charset
      : undefined;
  const responseMime = headerMime(s);
  let label =
    overrideCharset !== undefined
      ? overrideCharset
      : encodingFromContentType(extractMimeType(responseMime));
  if (
    label === null &&
    s.responseType === "" &&
    isXmlEssence(finalEssence(s.overrideMime, responseMime))
  ) {
    label = sniffXmlEncoding(bytes);
  }
  return decodeBytes(bytes, label ?? "utf-8");
}

// The parser a document response needs: XML for an XML MIME type, HTML for text/html with
// responseType "document", and none otherwise.
export function documentKind(s: XhrResponseState): "xml" | "html" | null {
  const responseType = s.responseType;
  if (responseType !== "" && responseType !== "document") return null;
  const { essence } = finalMime(s);
  if (isXmlEssence(essence)) return "xml";
  return essence === "text/html" && responseType === "document" ? "html" : null;
}

// https://xhr.spec.whatwg.org/#document-response
function parseDocument(s: XhrResponseState, parseXml: XhrParseXml | undefined): unknown {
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

export function documentResponse(s: XhrResponseState, parseXml: XhrParseXml | undefined): unknown {
  if (s.readyState !== 4) return null;
  if (s.documentCache === undefined) s.documentCache = parseDocument(s, parseXml);
  return s.documentCache;
}

// Converts the buffered bytes to the responseType's value, caching blob, json and document.
export function responseValue(s: XhrResponseState, parseXml: XhrParseXml | undefined): unknown {
  const responseType = s.responseType;
  if (responseType === "" || responseType === "text") return s.text;
  if (s.readyState !== 4) return null;
  if (responseType === "arraybuffer") return s.buf;
  if (responseType === "blob") {
    if (s.blobCache === undefined) {
      const BlobCtor = ksGlobal.Blob;
      s.blobCache =
        s.buf !== null && typeof BlobCtor === "function"
          ? new BlobCtor([s.buf], { type: finalMime(s).serialized })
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
  if (responseType === "document") return documentResponse(s, parseXml);
  return null;
}
