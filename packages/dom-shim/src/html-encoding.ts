// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Decodes HTML bytes using a BOM, response charset, and meta charset sniffing.

const NativeTextDecoder = TextDecoder;
const META_CHARSET_SNIFF_BYTES = 1024;
const RAWTEXT_PRESCAN_TAGS = new Set([
  "iframe",
  "noembed",
  "noframes",
  "script",
  "style",
  "textarea",
  "title",
  "xmp",
]);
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

function isAsciiWs(b: number | undefined): boolean {
  return b === 0x09 || b === 0x0a || b === 0x0c || b === 0x0d || b === 0x20;
}

function isAsciiAlpha(b: number | undefined): boolean {
  return b !== undefined && ((b >= 0x41 && b <= 0x5a) || (b >= 0x61 && b <= 0x7a));
}

function lowerAscii(b: number): number {
  return b >= 0x41 && b <= 0x5a ? b + 32 : b;
}

function bytesAsciiLower(bytes: Uint8Array, start: number, end: number): string {
  let out = "";
  for (let i = start; i < end; i++) out += String.fromCharCode(lowerAscii(bytes[i] ?? 0));
  return out;
}

function bytesLatin1(bytes: Uint8Array, start: number, end: number): string {
  let out = "";
  for (let i = start; i < end; i++) out += String.fromCharCode(bytes[i] ?? 0);
  return out;
}

function readPrescanAttribute(
  bytes: Uint8Array,
  start: number,
): { attr: { name: string; value: string } | null; pos: number } {
  const len = bytes.length;
  let pos = start;
  while (pos < len && (isAsciiWs(bytes[pos]) || bytes[pos] === 0x2f)) pos++;
  if (pos >= len || bytes[pos] === 0x3e) return { attr: null, pos };
  let name = "";
  let sawEquals = false;
  while (pos < len) {
    const b = bytes[pos] ?? 0;
    if (b === 0x3d && name.length > 0) {
      sawEquals = true;
      pos++;
      break;
    }
    if (isAsciiWs(b) || b === 0x2f || b === 0x3e) break;
    name += String.fromCharCode(lowerAscii(b));
    pos++;
  }
  if (!sawEquals) {
    while (pos < len && isAsciiWs(bytes[pos])) pos++;
    if (pos >= len || bytes[pos] !== 0x3d) return { attr: { name, value: "" }, pos };
    pos++;
  }
  while (pos < len && isAsciiWs(bytes[pos])) pos++;
  if (pos >= len) return { attr: null, pos };
  const quote = bytes[pos];
  if (quote === 0x22 || quote === 0x27) {
    pos++;
    const valStart = pos;
    while (pos < len && bytes[pos] !== quote) pos++;
    if (pos >= len) return { attr: null, pos };
    return { attr: { name, value: bytesLatin1(bytes, valStart, pos) }, pos: pos + 1 };
  }
  const valStart = pos;
  while (pos < len && !isAsciiWs(bytes[pos]) && bytes[pos] !== 0x3e) pos++;
  return { attr: { name, value: bytesLatin1(bytes, valStart, pos) }, pos };
}

function skipPrescanComment(bytes: Uint8Array, start: number): number {
  const len = bytes.length;
  let pos = start + 2;
  while (pos + 2 < len) {
    if (bytes[pos] === 0x2d && bytes[pos + 1] === 0x2d && bytes[pos + 2] === 0x3e) {
      return pos + 3;
    }
    pos++;
  }
  return len;
}

function skipToGt(bytes: Uint8Array, start: number): number {
  const len = bytes.length;
  let pos = start;
  while (pos < len && bytes[pos] !== 0x3e) pos++;
  return pos < len ? pos + 1 : len;
}

function skipRawTextBody(bytes: Uint8Array, start: number, tag: string): number {
  const len = bytes.length;
  const closeTag = "</" + tag;
  let pos = start;
  while (pos < len) {
    if (bytes[pos] !== 0x3c || pos + 1 >= len || bytes[pos + 1] !== 0x2f) {
      pos++;
      continue;
    }
    const end = pos + closeTag.length;
    if (end <= len && bytesAsciiLower(bytes, pos, end) === closeTag) {
      const after = end < len ? bytes[end] : 0x3e;
      if (isAsciiWs(after) || after === 0x2f || after === 0x3e) {
        return skipToGt(bytes, end);
      }
    }
    pos++;
  }
  return len;
}

function normalizeMetaEncoding(label: string): string | null {
  const encoding = getEncoding(label);
  if (encoding === null) return null;
  if (encoding === "utf-16le" || encoding === "utf-16be") return "utf-8";
  if (encoding === "x-user-defined") return "windows-1252";
  return encoding;
}

function extractPragmaCharset(content: string): string | null {
  const match = content.match(/charset\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s;"']+))/i);
  return match ? (match[1] ?? match[2] ?? match[3] ?? null) : null;
}

function scanMetaTag(bytes: Uint8Array, start: number): { encoding: string | null; pos: number } {
  const len = bytes.length;
  let pos = start;
  const seen = new Set<string>();
  let gotPragma = false;
  let needPragma: boolean | null = null;
  let charset: string | null = null;
  while (pos < len) {
    const step = readPrescanAttribute(bytes, pos);
    pos = step.pos;
    if (step.attr === null) break;
    if (seen.has(step.attr.name)) continue;
    seen.add(step.attr.name);
    if (step.attr.name === "http-equiv") {
      if (step.attr.value.trim().toLowerCase() === "content-type") gotPragma = true;
    } else if (step.attr.name === "content" && charset === null) {
      const extracted = extractPragmaCharset(step.attr.value);
      if (extracted !== null) {
        charset = extracted;
        needPragma = true;
      }
    } else if (step.attr.name === "charset") {
      charset = step.attr.value;
      needPragma = false;
    }
  }
  if (pos < len && bytes[pos] === 0x3e) pos++;
  if (needPragma === null || (needPragma && !gotPragma) || charset === null) {
    return { encoding: null, pos };
  }
  return { encoding: normalizeMetaEncoding(charset), pos };
}

// Prescans the first 1024 bytes per the HTML encoding prescan algorithm, skipping comments,
// markup declarations, and rawtext/RCDATA bodies so embedded <meta> text is ignored.
function sniffMetaEncoding(bytes: Uint8Array): string | null {
  const len = bytes.length;
  const scanEnd = Math.min(len, META_CHARSET_SNIFF_BYTES);
  let pos = 0;
  while (pos < scanEnd) {
    if (bytes[pos] !== 0x3c) {
      pos++;
      continue;
    }
    if (
      pos + 3 < len &&
      bytes[pos + 1] === 0x21 &&
      bytes[pos + 2] === 0x2d &&
      bytes[pos + 3] === 0x2d
    ) {
      pos = skipPrescanComment(bytes, pos);
      continue;
    }
    if (pos + 1 >= len) break;
    const next = bytes[pos + 1];
    if (next === 0x21 || next === 0x3f || next === 0x2f) {
      pos = skipToGt(bytes, pos + 2);
      continue;
    }
    if (!isAsciiAlpha(next)) {
      pos++;
      continue;
    }
    const nameStart = pos + 1;
    let nameEnd = nameStart;
    while (
      nameEnd < len &&
      !isAsciiWs(bytes[nameEnd]) &&
      bytes[nameEnd] !== 0x2f &&
      bytes[nameEnd] !== 0x3e
    ) {
      nameEnd++;
    }
    const tag = bytesAsciiLower(bytes, nameStart, nameEnd);
    pos = nameEnd;
    if (tag === "meta" && pos < len && (isAsciiWs(bytes[pos]) || bytes[pos] === 0x2f)) {
      const meta = scanMetaTag(bytes, pos);
      if (meta.encoding !== null) return meta.encoding;
      pos = meta.pos;
      continue;
    }
    while (pos < len) {
      const step = readPrescanAttribute(bytes, pos);
      pos = step.pos;
      if (step.attr === null) break;
    }
    if (pos < len && bytes[pos] === 0x3e) pos++;
    if (RAWTEXT_PRESCAN_TAGS.has(tag)) pos = skipRawTextBody(bytes, pos, tag);
  }
  return null;
}
