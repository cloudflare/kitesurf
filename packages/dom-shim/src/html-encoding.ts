// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Decodes HTML bytes using a BOM, response charset, and meta charset sniffing.

const NativeTextDecoder = TextDecoder;
const NativeTextEncoder = TextEncoder;
const META_CHARSET_SNIFF_BYTES = 1024;
const REPLACEMENT_LABELS = new Set([
  "csiso2022kr",
  "hz-gb-2312",
  "iso-2022-cn",
  "iso-2022-cn-ext",
  "iso-2022-kr",
  "replacement",
]);

export interface DecodedHtmlBytes {
  html: string;
  charset: string;
  /** For UTF-8, the exact input bytes after decoder BOM stripping that decode to `html`. */
  utf8Bytes?: Uint8Array;
}

/** Uses a BOM, valid response charset, then a meta declaration; defaults to UTF-8. */
export function decodeHtmlBytes(bytes: Uint8Array, contentType: string): DecodedHtmlBytes {
  const decode = (label: string, body: Uint8Array) => {
    const decoder = new NativeTextDecoder(label);
    return { html: decoder.decode(body), charset: decoder.encoding };
  };

  if (bytes.length >= 3 && bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    const afterFirst = bytes.subarray(3);
    const hasSecondBom =
      afterFirst.length >= 3 &&
      afterFirst[0] === 0xef &&
      afterFirst[1] === 0xbb &&
      afterFirst[2] === 0xbf;
    return {
      ...decode("utf-8", afterFirst),
      utf8Bytes: bytes.subarray(hasSecondBom ? 6 : 3),
    };
  }
  if (bytes.length >= 2 && bytes[0] === 0xff && bytes[1] === 0xfe) {
    return decode("utf-16le", bytes.subarray(2));
  }
  if (bytes.length >= 2 && bytes[0] === 0xfe && bytes[1] === 0xff) {
    return decode("utf-16be", bytes.subarray(2));
  }

  const headerLabel = parseCharsetFromContentType(contentType);
  const encoding =
    (headerLabel === null ? null : getEncoding(headerLabel)) ?? sniffMetaEncoding(bytes) ?? "utf-8";
  if (encoding === "replacement") {
    return { html: bytes.length === 0 ? "" : "\uFFFD", charset: encoding };
  }
  const decoded = decode(encoding, bytes);
  return encoding === "utf-8" ? { ...decoded, utf8Bytes: bytes } : decoded;
}

function getEncoding(label: string): string | null {
  const trimmed = label.trim().toLowerCase();
  if (REPLACEMENT_LABELS.has(trimmed)) return "replacement";
  try {
    return new NativeTextDecoder(trimmed).encoding;
  } catch {
    return null;
  }
}

function parseCharsetFromContentType(contentType: string): string | null {
  const match = contentType.match(/charset\s*=\s*"?([^\s;"]+)"?/i);
  return match?.[1] ?? null;
}

/** The encoding a Content-Type charset parameter names, or null when it is absent or unusable. */
export function encodingFromContentType(contentType: string): string | null {
  const label = parseCharsetFromContentType(contentType);
  const encoding = label === null ? null : getEncoding(label);
  return encoding === "replacement" ? null : encoding;
}

// CSS Syntax recognizes a byte-exact @charset prefix, not a parsed at-rule.
// Both the renderer and CSSOM cache consume UTF-8, so normalize before delivery.
export function stylesheetUtf8Bytes(
  bytes: Uint8Array,
  contentType: string,
  environment: string,
): Uint8Array {
  if (bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) return bytes.subarray(3);
  const encoding = stylesheetEncoding(bytes, contentType, environment);
  if (encoding === "utf-8") return bytes;
  if (encoding === "replacement") {
    return new NativeTextEncoder().encode(bytes.length ? "\uFFFD" : "");
  }
  return new NativeTextEncoder().encode(new NativeTextDecoder(encoding).decode(bytes));
}

function stylesheetEncoding(bytes: Uint8Array, contentType: string, environment: string): string {
  if (bytes[0] === 0xfe && bytes[1] === 0xff) return "utf-16be";
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return "utf-16le";
  const header = parseCharsetFromContentType(contentType);
  const protocol = header === null ? null : getEncoding(header);
  if (protocol) return protocol;
  let fallback = environment.toLowerCase();
  if (bytes[0] === 0x40 && bytes[1] === 0x63) {
    const prefix = new NativeTextDecoder("latin1").decode(bytes.subarray(0, 1024));
    const label = /^@charset "([^"]+)";/.exec(prefix)?.[1];
    if (label) fallback = getEncoding(label) ?? fallback;
  }
  return fallback === "utf-16le" || fallback === "utf-16be" ? "utf-8" : fallback;
}

function sniffMetaEncoding(bytes: Uint8Array): string | null {
  const prefix = new NativeTextDecoder("latin1").decode(
    bytes.subarray(0, META_CHARSET_SNIFF_BYTES),
  );
  for (const tag of prefix.matchAll(/<meta(?=[\s/])([^>]*)/gi)) {
    const label = metaCharsetLabel(tag[1] ?? "");
    const encoding = label === null ? null : getEncoding(label);
    if (encoding === null) continue;
    if (encoding === "utf-16le" || encoding === "utf-16be") return "utf-8";
    if (encoding === "x-user-defined") return "windows-1252";
    return encoding;
  }
  return null;
}

function metaCharsetLabel(attributes: string): string | null {
  const attrs = new Map<string, string>();
  for (const m of attributes.matchAll(
    /([^\s"'>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g,
  )) {
    const name = (m[1] ?? "").toLowerCase();
    if (!attrs.has(name)) attrs.set(name, m[2] ?? m[3] ?? m[4] ?? "");
  }
  const charset = attrs.get("charset");
  if (charset !== undefined) return charset;
  if (attrs.get("http-equiv")?.toLowerCase() !== "content-type") return null;
  const pragma = attrs.get("content")?.match(/charset\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s;"']+))/i);
  return pragma ? (pragma[1] ?? pragma[2] ?? pragma[3] ?? null) : null;
}
