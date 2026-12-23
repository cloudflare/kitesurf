// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Decodes HTML bytes using a BOM, response charset, and meta charset sniffing.

const NativeTextDecoder = TextDecoder;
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

const CANONICAL_ENCODING_NAMES: Readonly<Record<string, string>> = {
  "utf-8": "UTF-8",
  "utf-16le": "UTF-16LE",
  "utf-16be": "UTF-16BE",
  ibm866: "IBM866",
  "iso-8859-2": "ISO-8859-2",
  "iso-8859-3": "ISO-8859-3",
  "iso-8859-4": "ISO-8859-4",
  "iso-8859-5": "ISO-8859-5",
  "iso-8859-6": "ISO-8859-6",
  "iso-8859-7": "ISO-8859-7",
  "iso-8859-8": "ISO-8859-8",
  "iso-8859-8-i": "ISO-8859-8-I",
  "iso-8859-10": "ISO-8859-10",
  "iso-8859-13": "ISO-8859-13",
  "iso-8859-14": "ISO-8859-14",
  "iso-8859-15": "ISO-8859-15",
  "iso-8859-16": "ISO-8859-16",
  "koi8-r": "KOI8-R",
  "koi8-u": "KOI8-U",
  gbk: "GBK",
  big5: "Big5",
  "euc-jp": "EUC-JP",
  "iso-2022-jp": "ISO-2022-JP",
  shift_jis: "Shift_JIS",
  "euc-kr": "EUC-KR",
};

function canonicalEncodingName(name: string): string {
  return CANONICAL_ENCODING_NAMES[name.toLowerCase()] ?? name;
}

/** Uses a BOM, valid response charset, then a meta declaration; defaults to UTF-8. */
export function decodeHtmlBytes(bytes: Uint8Array, contentType: string): DecodedHtmlBytes {
  const decode = (label: string, body: Uint8Array) => {
    const decoder = new NativeTextDecoder(label);
    return { html: decoder.decode(body), charset: canonicalEncodingName(decoder.encoding) };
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

const SKIP_RAW_ELEMENTS = new Set(["script", "style", "title"]);
const SKIP_LATE_ELEMENTS = new Set(["template", "svg", "noscript"]);
const HEAD_ONLY_ELEMENTS = new Set([
  "html",
  "head",
  "base",
  "basefont",
  "bgsound",
  "link",
  "meta",
  "title",
  "noscript",
  "noframes",
  "style",
  "script",
  "template",
]);

function sniffMetaEncoding(bytes: Uint8Array): string | null {
  // Scan up to 256 KiB while still inside `<head>` so a late `<meta charset>` after a large
  // inline script or comment is honored, stopping past 1 KiB once outside `<head>` or inside
  // `<template>`/`<svg>`/`<noscript>`.
  const limit = Math.min(bytes.length, 262_144);
  const text = new NativeTextDecoder("latin1").decode(bytes.subarray(0, limit));
  let i = 0;
  let headClosed = false;
  let lateSkipDepth = 0;
  while (i < text.length) {
    const lt = text.indexOf("<", i);
    if (lt < 0) break;
    if (lt >= META_CHARSET_SNIFF_BYTES && headClosed) break;
    if (text.startsWith("<!--", lt)) {
      const end = text.indexOf("-->", lt + 4);
      i = end < 0 ? text.length : end + 3;
      continue;
    }
    if (text.startsWith("<!", lt) || text.startsWith("<?", lt)) {
      const gt = text.indexOf(">", lt + 2);
      i = gt < 0 ? text.length : gt + 1;
      continue;
    }
    const closing = text[lt + 1] === "/";
    const nameStart = closing ? lt + 2 : lt + 1;
    let nameEnd = nameStart;
    while (nameEnd < text.length && /[A-Za-z0-9-]/.test(text.charAt(nameEnd))) nameEnd++;
    const tag = text.slice(nameStart, nameEnd).toLowerCase();
    const gt = text.indexOf(">", nameEnd);
    if (gt < 0) break;
    if (closing) {
      if (tag === "head") headClosed = true;
      if (SKIP_LATE_ELEMENTS.has(tag) && lateSkipDepth > 0) lateSkipDepth--;
      i = gt + 1;
      continue;
    }
    if (tag === "meta" && (nameEnd === gt || /[\s/]/.test(text.charAt(nameEnd)))) {
      const label =
        lt < META_CHARSET_SNIFF_BYTES || lateSkipDepth === 0
          ? metaCharsetLabel(text.slice(nameEnd, gt))
          : null;
      const encoding = label === null ? null : getEncoding(label);
      if (encoding !== null) {
        if (encoding === "utf-16le" || encoding === "utf-16be") return "utf-8";
        if (encoding === "x-user-defined") return "windows-1252";
        return encoding;
      }
      i = gt + 1;
      continue;
    }
    if (SKIP_RAW_ELEMENTS.has(tag)) {
      const closeRe = new RegExp(`</${tag}\\b[^>]*>`, "i");
      closeRe.lastIndex = 0;
      const rest = text.slice(gt + 1);
      const m = closeRe.exec(rest);
      i = m ? gt + 1 + m.index + m[0].length : text.length;
      continue;
    }
    if (SKIP_LATE_ELEMENTS.has(tag)) {
      const selfClosing = text[gt - 1] === "/";
      if (!selfClosing) lateSkipDepth++;
      i = gt + 1;
      continue;
    }
    if (tag !== "" && !HEAD_ONLY_ELEMENTS.has(tag)) {
      headClosed = true;
    }
    i = gt + 1;
  }
  return null;
}

function decodeNumericCharRefs(value: string): string {
  if (!value.includes("&#")) return value;
  return value.replace(/&#(?:x([0-9a-f]+)|(\d+));?/gi, (full, hex?: string, dec?: string) => {
    const code = hex !== undefined ? parseInt(hex, 16) : parseInt(dec ?? "", 10);
    if (!Number.isFinite(code) || code <= 0 || code > 0x10ffff) return full;
    return String.fromCodePoint(code);
  });
}

function metaCharsetLabel(attributes: string): string | null {
  const attrs = new Map<string, string>();
  for (const m of attributes.matchAll(
    /([^\s"'>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+)))?/g,
  )) {
    const name = (m[1] ?? "").toLowerCase();
    if (!attrs.has(name)) attrs.set(name, decodeNumericCharRefs(m[2] ?? m[3] ?? m[4] ?? ""));
  }
  const charset = attrs.get("charset");
  if (charset !== undefined) return charset;
  if (attrs.get("http-equiv")?.toLowerCase() !== "content-type") return null;
  const pragma = attrs.get("content")?.match(/charset\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s;"']+))/i);
  return pragma ? (pragma[1] ?? pragma[2] ?? pragma[3] ?? null) : null;
}
