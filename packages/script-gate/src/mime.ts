// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses and classifies MIME types: the WHATWG MIME type algorithm, essence and charset
// extraction, script/module classification, and nosniff checks.

const JS_MIME_ESSENCES = new Set([
  "application/ecmascript",
  "application/javascript",
  "application/x-ecmascript",
  "application/x-javascript",
  "text/ecmascript",
  "text/javascript",
  "text/javascript1.0",
  "text/javascript1.1",
  "text/javascript1.2",
  "text/javascript1.3",
  "text/javascript1.4",
  "text/javascript1.5",
  "text/jscript",
  "text/livescript",
  "text/x-ecmascript",
  "text/x-javascript",
]);

// HTTP token code points (Fetch, "HTTP token code point").
const HTTP_TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;

function isHttpWhitespaceCode(codePoint: number): boolean {
  return codePoint === 0x09 || codePoint === 0x0a || codePoint === 0x0d || codePoint === 0x20;
}

function isHttpWhitespace(char: string): boolean {
  return isHttpWhitespaceCode(char.charCodeAt(0));
}

function trimHttpWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isHttpWhitespace(value.charAt(start))) start += 1;
  while (end > start && isHttpWhitespace(value.charAt(end - 1))) end -= 1;
  return value.slice(start, end);
}

/** Splits a header value into list values; a quoted string is never split.
 * Mirrors Fetch's "get, decode, and split a header value", keeping quotes and escapes.
 */
export function splitHeaderValues(header: string): string[] {
  const values: string[] = [];
  let start = 0;
  let index = 0;
  while (index < header.length) {
    const char = header[index];
    if (char === '"') {
      index += 1;
      while (index < header.length) {
        const inner = header[index];
        index += 1;
        if (inner === "\\") index += 1;
        else if (inner === '"') break;
      }
    } else if (char === ",") {
      values.push(header.slice(start, index));
      index += 1;
      start = index;
    } else {
      index += 1;
    }
  }
  values.push(header.slice(start));
  return values;
}

/** Parses one value's essence with the WHATWG MIME parsing algorithm; null on failure or a
 * `*` wildcard. Parameters never make that algorithm fail, so they are not parsed.
 */
export function parseMimeTypeEssence(input: string): string | null {
  const value = trimHttpWhitespace(input);
  const slash = value.indexOf("/");
  if (slash < 0) return null;
  const type = value.slice(0, slash);
  if (!HTTP_TOKEN.test(type)) return null;
  const semicolon = value.indexOf(";", slash + 1);
  let end = semicolon < 0 ? value.length : semicolon;
  // Only trailing whitespace is removed from the subtype; leading whitespace fails the parse.
  while (end > slash + 1 && isHttpWhitespace(value.charAt(end - 1))) end -= 1;
  const subtype = value.slice(slash + 1, end);
  if (!HTTP_TOKEN.test(subtype)) return null;

  const essence = `${type}/${subtype}`.toLowerCase();
  return essence === "*/*" ? null : essence;
}

/** Returns the essence of the last valid MIME type in a Content-Type header, as Fetch does;
 * `""` when no value parses. A wildcard `*` type is not a usable MIME type.
 */
export function mimeEssence(contentType: string | null | undefined): string {
  if (!contentType) return "";
  let essence = "";
  for (const value of splitHeaderValues(contentType)) {
    const parsed = parseMimeTypeEssence(value);
    if (parsed !== null) essence = parsed;
  }
  return essence;
}

/** The media type before any `;` parameter, trimmed and case-preserved; `""` when absent. */
export function mimeMediaType(value: string | null | undefined): string {
  if (typeof value !== "string") return "";
  const semicolon = value.indexOf(";");
  const mediaType = semicolon < 0 ? value : value.slice(0, semicolon);
  return mediaType.trim();
}

/** The lowercased media type before parameters, or null when absent or empty. */
export function mediaTypeEssence(contentType: string | null | undefined): string | null {
  const essence = mimeMediaType(contentType).toLowerCase();
  return essence || null;
}

/** Whether a Content-Type is the XHTML XML media type, which selects the XML parser. */
export function isXhtmlType(contentType: string | null | undefined): boolean {
  return mediaTypeEssence(contentType) === "application/xhtml+xml";
}

export type DomParserMime =
  | "text/html"
  | "application/xhtml+xml"
  | "image/svg+xml"
  | "application/xml";

/** DOMParser's supported type for a Content-Type, defaulting to text/html. */
export function pickDomParserMime(contentType: string | null | undefined): DomParserMime {
  const mediaType = mediaTypeEssence(contentType);
  if (mediaType === "text/html") return "text/html";
  if (mediaType === "application/xhtml+xml") return "application/xhtml+xml";
  if (mediaType === "image/svg+xml") return "image/svg+xml";
  if (mediaType === "application/xml" || mediaType === "text/xml") return "application/xml";
  return "text/html";
}

const CHARSET_PARAM = /;\s*charset\s*=\s*"?([^";\s]+)/i;

/** The `charset` parameter of a Content-Type, or null when it has none. */
export function mimeCharset(contentType: string | null | undefined): string | null {
  return CHARSET_PARAM.exec(contentType || "")?.[1] ?? null;
}

function isHttpTokenCodePoint(codePoint: number): boolean {
  return (
    (codePoint >= 0x30 && codePoint <= 0x39) ||
    (codePoint >= 0x41 && codePoint <= 0x5a) ||
    (codePoint >= 0x61 && codePoint <= 0x7a) ||
    codePoint === 0x21 ||
    (codePoint >= 0x23 && codePoint <= 0x27) ||
    (codePoint >= 0x2a && codePoint <= 0x2b) ||
    (codePoint >= 0x2d && codePoint <= 0x2e) ||
    (codePoint >= 0x5e && codePoint <= 0x60) ||
    codePoint === 0x7c ||
    codePoint === 0x7e
  );
}

function codePointLength(codePoint: number): number {
  return codePoint > 0xffff ? 2 : 1;
}

function codePointAt(value: string, position: number): number {
  const codePoint = value.codePointAt(position);
  if (codePoint === undefined) {
    throw new RangeError("Code point position is out of bounds");
  }
  return codePoint;
}

function hasOnlyCodePoints(value: string, predicate: (codePoint: number) => boolean): boolean {
  for (let position = 0; position < value.length;) {
    const codePoint = codePointAt(value, position);
    if (!predicate(codePoint)) return false;
    position += codePointLength(codePoint);
  }
  return true;
}

function trimTrailingHttpWhitespace(value: string): string {
  let end = value.length;
  while (end > 0 && isHttpWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return value.slice(0, end);
}

function isHttpQuotedString(value: string): boolean {
  return hasOnlyCodePoints(
    value,
    (codePoint) =>
      codePoint === 0x09 ||
      (codePoint >= 0x20 && codePoint <= 0x7e) ||
      (codePoint >= 0x80 && codePoint <= 0xff),
  );
}

function serializeParameterValue(value: string): string {
  if (value !== "" && hasOnlyCodePoints(value, isHttpTokenCodePoint)) {
    return value;
  }
  return `"${value.replace(/["\\]/g, "\\$&")}"`;
}

function readQuotedParameterValue(
  input: string,
  start: number,
): { value: string; position: number } {
  let position = start + 1;
  let value = "";
  while (position < input.length) {
    if (input[position] === '"') {
      position++;
      break;
    }
    if (input[position] === "\\") {
      position++;
      if (position >= input.length) {
        value += "\\";
        break;
      }
    }
    const codePoint = codePointAt(input, position);
    value += String.fromCodePoint(codePoint);
    position += codePointLength(codePoint);
  }
  return { value, position };
}

interface ParsedMimeType {
  essence: string;
  parameters: Map<string, string>;
}

function parseMimeType(input: string): ParsedMimeType | null {
  const value = trimHttpWhitespace(input);
  const slash = value.indexOf("/");
  if (slash <= 0) return null;

  const type = value.slice(0, slash);
  if (!hasOnlyCodePoints(type, isHttpTokenCodePoint)) return null;

  let position = slash + 1;
  const semicolon = value.indexOf(";", position);
  const subtypeEnd = semicolon < 0 ? value.length : semicolon;
  const subtype = trimTrailingHttpWhitespace(value.slice(position, subtypeEnd));
  if (subtype === "" || !hasOnlyCodePoints(subtype, isHttpTokenCodePoint)) {
    return null;
  }

  const parameters = new Map<string, string>();
  position = semicolon < 0 ? value.length : semicolon;
  while (position < value.length) {
    position++;
    while (position < value.length) {
      const codePoint = codePointAt(value, position);
      if (!isHttpWhitespaceCode(codePoint)) break;
      position += codePointLength(codePoint);
    }

    const nameStart = position;
    while (position < value.length && value[position] !== ";" && value[position] !== "=") {
      position += codePointLength(codePointAt(value, position));
    }
    const name = value.slice(nameStart, position).toLowerCase();
    if (position < value.length && value[position] === ";") continue;
    if (position < value.length) position++;
    if (position >= value.length) break;

    let parameterValue = "";
    if (value[position] === '"') {
      const quotedValue = readQuotedParameterValue(value, position);
      parameterValue = quotedValue.value;
      position = quotedValue.position;
      while (position < value.length && value[position] !== ";") {
        position += codePointLength(codePointAt(value, position));
      }
    } else {
      const valueStart = position;
      while (position < value.length && value[position] !== ";") {
        position += codePointLength(codePointAt(value, position));
      }
      parameterValue = trimTrailingHttpWhitespace(value.slice(valueStart, position));
      if (parameterValue === "") continue;
    }

    if (
      name !== "" &&
      hasOnlyCodePoints(name, isHttpTokenCodePoint) &&
      isHttpQuotedString(parameterValue) &&
      !parameters.has(name)
    ) {
      parameters.set(name, parameterValue);
    }
  }

  return { essence: `${type.toLowerCase()}/${subtype.toLowerCase()}`, parameters };
}

function serializeParsedMimeType(mimeType: ParsedMimeType): string {
  let serialized = mimeType.essence;
  for (const [name, parameterValue] of mimeType.parameters) {
    serialized += `;${name}=${serializeParameterValue(parameterValue)}`;
  }
  return serialized;
}

export function serializeMimeType(input: string): string {
  const mimeType = parseMimeType(input);
  return mimeType === null ? "" : serializeParsedMimeType(mimeType);
}

/** Fetch "extract a MIME type": the last parseable value wins, keeping the previous same-essence
 * value's charset when it has none. Values arrive comma-joined from `Headers.get()`, so quoted
 * strings must not split, and a wildcard `*` type is never usable.
 */
export function extractMimeType(header: string | null | undefined): string {
  if (!header) return "";
  let mimeType: ParsedMimeType | null = null;
  let essence: string | null = null;
  let charset: string | null = null;
  for (const value of splitHeaderValues(header)) {
    const parsed = parseMimeType(value);
    if (parsed === null || parsed.essence === "*/*") continue;
    if (parsed.essence !== essence) {
      charset = parsed.parameters.get("charset") ?? null;
      essence = parsed.essence;
    } else if (charset !== null && !parsed.parameters.has("charset")) {
      parsed.parameters.set("charset", charset);
    }
    mimeType = parsed;
  }
  return mimeType === null ? "" : serializeParsedMimeType(mimeType);
}

export function normalizeBlobType(input: string): string {
  for (let index = 0; index < input.length; index++) {
    const codePoint = input.charCodeAt(index);
    if (codePoint < 0x20 || codePoint > 0x7e) return "";
  }
  return input.toLowerCase();
}

const NON_SCRIPT_MIME_PREFIXES = ["image/", "audio/", "video/"] as const;

/** Whether the effective MIME type is data a script destination must refuse even without
 * nosniff: images, audio, video and CSV.
 */
export function blockedScriptMime(contentType: string | null | undefined): boolean {
  const essence = mimeEssence(contentType);
  return (
    essence === "text/csv" || NON_SCRIPT_MIME_PREFIXES.some((prefix) => essence.startsWith(prefix))
  );
}

export function isJavaScriptMime(contentType: string | null | undefined): boolean {
  return JS_MIME_ESSENCES.has(mimeEssence(contentType));
}

export function isJsonMime(contentType: string | null | undefined): boolean {
  const essence = mimeEssence(contentType);
  return essence === "application/json" || essence === "text/json" || essence.endsWith("+json");
}

export type ModuleType = "javascript" | "json" | "text";

/** A text module ignores its response's Content-Type and its URL's extension. */
export function isModuleMime(type: ModuleType, contentType: string | null | undefined): boolean {
  if (type === "text") return true;
  return type === "json" ? isJsonMime(contentType) : isJavaScriptMime(contentType);
}

export function hasNosniff(header: string | null | undefined): boolean {
  if (!header) return false;
  // X-Content-Type-Options carries a single token: only the first list value counts, and only
  // HTTP whitespace is trimmed, so a vertical tab or form feed makes the value unusable.
  const [first] = header.split(",", 1);
  return trimHttpWhitespace(first ?? "").toLowerCase() === "nosniff";
}

export function blockedByNosniff(
  contentType: string | null | undefined,
  contentTypeOptions: string | null | undefined,
): boolean {
  if (!hasNosniff(contentTypeOptions)) return false;
  return !isJavaScriptMime(contentType);
}
