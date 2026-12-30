// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Decodes HTML bytes using a BOM, response charset, and meta charset sniffing.

const NativeTextDecoder = TextDecoder;
const decoderProto = NativeTextDecoder.prototype;
const nativeTextDecoderDecode = decoderProto.decode;
const nativeTextDecoderEncoding = Object.getOwnPropertyDescriptor(decoderProto, "encoding")?.get;
const nativeSetHas = Set.prototype.has;
const nativeStringTrim = String.prototype.trim;
const nativeStringToLowerCase = String.prototype.toLowerCase;
const nativeRegExpExec = RegExp.prototype.exec;
const CHARSET_IN_CONTENT_TYPE = /charset\s*=\s*"?([^\s;"]+)"?/i;
const NativeTextEncoder = TextEncoder;
// The page can replace these methods, and must not see the bytes of a cross-origin stylesheet.
const nativeApply = Reflect.apply;
const nativeEncode = TextEncoder.prototype.encode;
const nativeSubarray = Uint8Array.prototype.subarray;
const META_CHARSET_SNIFF_BYTES = 1024;

function decodeText(decoder: TextDecoder, bytes: Uint8Array): string {
  return Reflect.apply(nativeTextDecoderDecode, decoder, [bytes]) as string;
}

function decoderEncoding(decoder: TextDecoder): string {
  if (typeof nativeTextDecoderEncoding !== "function") throw new Error("no encoding getter");
  return Reflect.apply(nativeTextDecoderEncoding, decoder, []) as string;
}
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
export function decodeHtmlBytes(
  bytes: Uint8Array,
  contentType: string,
  fallbackEncoding?: string,
): DecodedHtmlBytes {
  const decode = (label: string, body: Uint8Array) => {
    const decoder = new NativeTextDecoder(label);
    return { html: decodeText(decoder, body), charset: decoderEncoding(decoder) };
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
  const fallback =
    fallbackEncoding === undefined ? "utf-8" : (getEncoding(fallbackEncoding) ?? "utf-8");
  const encoding =
    (headerLabel === null ? null : getEncoding(headerLabel)) ??
    sniffMetaEncoding(bytes) ??
    fallback;
  if (encoding === "replacement") {
    return { html: bytes.length === 0 ? "" : "\uFFFD", charset: encoding };
  }
  const decoded = decode(encoding, bytes);
  return encoding === "utf-8" ? { ...decoded, utf8Bytes: bytes } : decoded;
}

function getEncoding(label: string): string | null {
  const trimmed = Reflect.apply(
    nativeStringToLowerCase,
    Reflect.apply(nativeStringTrim, label, []),
    [],
  );
  if (Reflect.apply(nativeSetHas, REPLACEMENT_LABELS, [trimmed])) return "replacement";
  try {
    return decoderEncoding(new NativeTextDecoder(trimmed));
  } catch {
    return null;
  }
}

function parseCharsetFromContentType(contentType: string): string | null {
  const match = Reflect.apply(nativeRegExpExec, CHARSET_IN_CONTENT_TYPE, [contentType]);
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
  if (bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) {
    return nativeApply(nativeSubarray, bytes, [3]);
  }
  const encoding = stylesheetEncoding(bytes, contentType, environment);
  if (encoding === "utf-8") return bytes;
  if (encoding === "replacement") {
    return nativeApply(nativeEncode, new NativeTextEncoder(), [bytes.length ? "\uFFFD" : ""]);
  }
  const text = nativeApply(nativeTextDecoderDecode, new NativeTextDecoder(encoding), [bytes]);
  return nativeApply(nativeEncode, new NativeTextEncoder(), [text]);
}

function stylesheetEncoding(bytes: Uint8Array, contentType: string, environment: string): string {
  if (bytes[0] === 0xfe && bytes[1] === 0xff) return "utf-16be";
  if (bytes[0] === 0xff && bytes[1] === 0xfe) return "utf-16le";
  const header = parseCharsetFromContentType(contentType);
  const protocol = header === null ? null : getEncoding(header);
  if (protocol) return protocol;
  let fallback = environment.toLowerCase();
  if (bytes[0] === 0x40 && bytes[1] === 0x63) {
    const head = nativeApply(nativeSubarray, bytes, [0, 1024]);
    const prefix = nativeApply(nativeTextDecoderDecode, new NativeTextDecoder("latin1"), [head]);
    const label = nativeApply(nativeRegExpExec, /^@charset "([^"]+)";/, [prefix])?.[1];
    if (label) fallback = getEncoding(label) ?? fallback;
  }
  return fallback === "utf-16le" || fallback === "utf-16be" ? "utf-8" : fallback;
}

// Their content is text, so a tag in it does not count.
const TEXT_ONLY_TAGS = new Set([
  "iframe",
  "noembed",
  "noframes",
  "script",
  "style",
  "textarea",
  "title",
  "xmp",
]);
// The head goes on after these. Any other tag ends it.
const HEAD_TAGS = new Set([
  "base",
  "link",
  "meta",
  "noscript",
  "object",
  "script",
  "style",
  "title",
]);

function sniffMetaEncoding(bytes: Uint8Array): string | null {
  const latin1 = new NativeTextDecoder("latin1");
  const start = decodeText(latin1, bytes.subarray(0, META_CHARSET_SNIFF_BYTES));
  const found = declaredEncoding(start);
  if (found !== undefined || bytes.length <= META_CHARSET_SNIFF_BYTES) return found ?? null;
  return declaredEncoding(decodeText(latin1, bytes)) ?? null;
}

/**
 * The encoding a meta tag of `text` declares, or null when none does. Tags count while the head
 * goes on, and always in the first bytes. Undefined when `text` ends before that is settled.
 */
function declaredEncoding(text: string): string | null | undefined {
  let inHead = true;
  let at = 0;
  while (true) {
    const open = text.indexOf("<", at);
    if (open < 0) return undefined;
    if (!inHead && open >= META_CHARSET_SNIFF_BYTES) return null;
    if (text.startsWith("<!--", open)) {
      at = endOf(text, "-->", open + 2);
      continue;
    }
    const tag = /<(\/?)([a-z][^\s/>]*)/iy;
    tag.lastIndex = open;
    const match = tag.exec(text);
    if (match === null) {
      at = /[!?/]/.test(text[open + 1] ?? "") ? endOf(text, ">", open) : open + 1;
      continue;
    }
    const isClosing = match[1] === "/";
    const name = (match[2] ?? "").toLowerCase();
    const close = tagEnd(text, tag.lastIndex);
    if (close >= text.length) return undefined;
    if (!isClosing && name === "meta") {
      const encoding = metaEncoding(text.slice(tag.lastIndex, close));
      if (encoding !== null) return encoding;
    }
    const isRoot = !isClosing && (name === "html" || name === "head");
    if (!isRoot && !HEAD_TAGS.has(name)) inHead = false;
    at = close + 1;
    if (!isClosing && TEXT_ONLY_TAGS.has(name)) {
      const end = new RegExp(`</${name}(?=[\\s/>])`, "gi");
      end.lastIndex = at;
      at = end.exec(text)?.index ?? text.length;
    }
  }
}

function endOf(text: string, mark: string, from: number): number {
  const index = text.indexOf(mark, from);
  return index < 0 ? text.length : index + mark.length;
}

// Labels are ASCII, so other characters cannot make one.
function asciiReference(reference: string, digits: string): string {
  const code = Number(digits.replace(/^x/i, "0x"));
  return code < 0x80 ? String.fromCharCode(code) : reference;
}

function metaEncoding(attributes: string): string | null {
  const label = metaCharsetLabel(attributes.replace(/&#(x[0-9a-f]+|[0-9]+);?/gi, asciiReference));
  const encoding = label === null ? null : getEncoding(label);
  if (encoding === "utf-16le" || encoding === "utf-16be") return "utf-8";
  return encoding === "x-user-defined" ? "windows-1252" : encoding;
}

function tagEnd(text: string, from: number): number {
  let quote = "";
  for (let i = from; i < text.length; i++) {
    const c = text[i] ?? "";
    if (quote !== "") {
      if (c === quote) quote = "";
    } else if (c === '"' || c === "'") {
      quote = c;
    } else if (c === ">") {
      return i;
    }
  }
  return text.length;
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
