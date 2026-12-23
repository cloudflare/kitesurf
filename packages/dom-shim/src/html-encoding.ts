// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Decodes HTML bytes using a BOM, response charset, and meta charset sniffing.

const NativeTextDecoder = TextDecoder;
const META_CHARSET_SNIFF_BYTES = 1024;
// WHATWG Encoding §4.2: these labels all select the replacement encoding.
export const REPLACEMENT_LABELS = new Set([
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

const SKIP_RAW_ELEMENTS = new Set(["script", "style", "title"]);

// Past META_CHARSET_SNIFF_BYTES the scan continues only while every tag so far belongs in
// the head, so a long inline script before the declaration does not hide it.
const HEAD_ELEMENTS = new Set([
  "html",
  "head",
  "meta",
  "link",
  "script",
  "noscript",
  "style",
  "title",
  "base",
  "object",
]);
const MAX_HEAD_SNIFF_BYTES = 64 * 1024;

function findClosingTag(text: string, tag: string, from: number): number {
  let index = from;
  while (index < text.length) {
    const lt = text.indexOf("</", index);
    if (lt < 0) return -1;
    const after = lt + 2 + tag.length;
    const name = text.slice(lt + 2, after).toLowerCase();
    if (name === tag && (after >= text.length || !/[A-Za-z0-9_]/.test(text.charAt(after)))) {
      const gt = text.indexOf(">", after);
      return gt < 0 ? -1 : gt + 1;
    }
    index = lt + 2;
  }
  return -1;
}

function sniffMetaEncoding(bytes: Uint8Array): string | null {
  const text = new NativeTextDecoder("latin1").decode(bytes.subarray(0, MAX_HEAD_SNIFF_BYTES));
  let index = 0;
  let inHead = true;
  while (index < text.length) {
    const lt = text.indexOf("<", index);
    if (lt < 0) break;
    if (!inHead && lt >= META_CHARSET_SNIFF_BYTES) break;
    if (text.startsWith("<!--", lt)) {
      const end = text.indexOf("-->", lt + 4);
      if (end < 0) break;
      index = end + 3;
      continue;
    }
    if (text.startsWith("<!", lt) || text.startsWith("<?", lt)) {
      const gt = text.indexOf(">", lt + 2);
      if (gt < 0) break;
      index = gt + 1;
      continue;
    }
    const closing = text[lt + 1] === "/";
    const nameStart = closing ? lt + 2 : lt + 1;
    let nameEnd = nameStart;
    while (nameEnd < text.length && /[A-Za-z0-9-]/.test(text.charAt(nameEnd))) nameEnd++;
    const gt = text.indexOf(">", nameEnd);
    if (gt < 0) break;
    const tag = text.slice(nameStart, nameEnd).toLowerCase();
    const closesHead = closing && (tag === "head" || tag === "html");
    if (closesHead || !HEAD_ELEMENTS.has(tag)) inHead = false;
    if (closing) {
      index = gt + 1;
      continue;
    }
    if (tag === "meta" && (nameEnd === gt || /[\s/]/.test(text.charAt(nameEnd)))) {
      const label = metaCharsetLabel(text.slice(nameEnd, gt));
      const encoding = label === null ? null : getEncoding(label);
      if (encoding !== null) {
        if (encoding === "utf-16le" || encoding === "utf-16be") return "utf-8";
        if (encoding === "x-user-defined") return "windows-1252";
        return encoding;
      }
      index = gt + 1;
      continue;
    }
    if (SKIP_RAW_ELEMENTS.has(tag)) {
      const close = findClosingTag(text, tag, gt + 1);
      if (close < 0) break;
      index = close;
      continue;
    }
    index = gt + 1;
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
