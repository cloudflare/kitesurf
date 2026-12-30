// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses and classifies MIME types: the WHATWG MIME type algorithm, essence and charset
// extraction, script/module classification, and nosniff checks.

import {
  arrayPush,
  mapForEach,
  mapGet,
  mapHas,
  mapSet,
  NativeMap,
  regExpExec,
  setHas,
  stringCharAt,
  stringCharCodeAt,
  stringCodePointAt,
  stringEndsWith,
  stringFromCodePoint,
  stringIndexOf,
  stringSlice,
  stringStartsWith,
  stringToLowerCase,
  stringTrim,
} from "./intrinsics.ts";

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
  return isHttpWhitespaceCode(stringCharCodeAt(char, 0));
}

function trimHttpWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isHttpWhitespace(stringCharAt(value, start))) start += 1;
  while (end > start && isHttpWhitespace(stringCharAt(value, end - 1))) end -= 1;
  return stringSlice(value, start, end);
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
      arrayPush(values, stringSlice(header, start, index));
      index += 1;
      start = index;
    } else {
      index += 1;
    }
  }
  arrayPush(values, stringSlice(header, start));
  return values;
}

/** Parses one value's essence with the WHATWG MIME parsing algorithm; null on failure or a
 * `*` wildcard. Parameters never make that algorithm fail, so they are not parsed.
 */
export function parseMimeTypeEssence(input: string): string | null {
  const value = trimHttpWhitespace(input);
  const slash = stringIndexOf(value, "/");
  if (slash < 0) return null;
  const type = stringSlice(value, 0, slash);
  if (regExpExec(HTTP_TOKEN, type) === null) return null;
  const semicolon = stringIndexOf(value, ";", slash + 1);
  let end = semicolon < 0 ? value.length : semicolon;
  // Only trailing whitespace is removed from the subtype; leading whitespace fails the parse.
  while (end > slash + 1 && isHttpWhitespace(stringCharAt(value, end - 1))) end -= 1;
  const subtype = stringSlice(value, slash + 1, end);
  if (regExpExec(HTTP_TOKEN, subtype) === null) return null;

  const essence = stringToLowerCase(`${type}/${subtype}`);
  return essence === "*/*" ? null : essence;
}

/** Returns the essence of the last valid MIME type in a Content-Type header, as Fetch does;
 * `""` when no value parses. A wildcard `*` type is not a usable MIME type.
 */
export function mimeEssence(contentType: string | null | undefined): string {
  if (!contentType) return "";
  let essence = "";
  const values = splitHeaderValues(contentType);
  for (let valueIndex = 0; valueIndex < values.length; valueIndex++) {
    const parsed = parseMimeTypeEssence(values[valueIndex] ?? "");
    if (parsed !== null) essence = parsed;
  }
  return essence;
}

/** The media type before any `;` parameter, trimmed and case-preserved; `""` when absent. */
export function mimeMediaType(value: string | null | undefined): string {
  if (typeof value !== "string") return "";
  const semicolon = stringIndexOf(value, ";");
  const mediaType = semicolon < 0 ? value : stringSlice(value, 0, semicolon);
  return stringTrim(mediaType);
}

/** The lowercased media type before parameters, or null when absent or empty. */
export function mediaTypeEssence(contentType: string | null | undefined): string | null {
  const essence = stringToLowerCase(mimeMediaType(contentType));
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
  return regExpExec(CHARSET_PARAM, contentType || "")?.[1] ?? null;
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
  const codePoint = stringCodePointAt(value, position);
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
  while (end > 0 && isHttpWhitespaceCode(stringCharCodeAt(value, end - 1))) end--;
  return stringSlice(value, 0, end);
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
  let escaped = '"';
  for (let index = 0; index < value.length; index++) {
    const char = stringCharAt(value, index);
    if (char === '"' || char === "\\") escaped += "\\";
    escaped += char;
  }
  return `${escaped}"`;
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
    value += stringFromCodePoint(codePoint);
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
  const slash = stringIndexOf(value, "/");
  if (slash <= 0) return null;

  const type = stringSlice(value, 0, slash);
  if (!hasOnlyCodePoints(type, isHttpTokenCodePoint)) return null;

  let position = slash + 1;
  const semicolon = stringIndexOf(value, ";", position);
  const subtypeEnd = semicolon < 0 ? value.length : semicolon;
  const subtype = trimTrailingHttpWhitespace(stringSlice(value, position, subtypeEnd));
  if (subtype === "" || !hasOnlyCodePoints(subtype, isHttpTokenCodePoint)) {
    return null;
  }

  const parameters = new NativeMap<string, string>();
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
    const name = stringToLowerCase(stringSlice(value, nameStart, position));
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
      parameterValue = trimTrailingHttpWhitespace(stringSlice(value, valueStart, position));
      if (parameterValue === "") continue;
    }

    if (
      name !== "" &&
      hasOnlyCodePoints(name, isHttpTokenCodePoint) &&
      isHttpQuotedString(parameterValue) &&
      !mapHas(parameters, name)
    ) {
      mapSet(parameters, name, parameterValue);
    }
  }

  return {
    essence: `${stringToLowerCase(type)}/${stringToLowerCase(subtype)}`,
    parameters,
  };
}

function serializeParsedMimeType(mimeType: ParsedMimeType): string {
  let serialized = mimeType.essence;
  mapForEach(mimeType.parameters, (parameterValue: string, name: string) => {
    serialized += `;${name}=${serializeParameterValue(parameterValue)}`;
  });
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
  const values = splitHeaderValues(header);
  for (let valueIndex = 0; valueIndex < values.length; valueIndex++) {
    const parsed = parseMimeType(values[valueIndex] ?? "");
    if (parsed === null || parsed.essence === "*/*") continue;
    if (parsed.essence !== essence) {
      charset = mapGet(parsed.parameters, "charset") ?? null;
      essence = parsed.essence;
    } else if (charset !== null && !mapHas(parsed.parameters, "charset")) {
      mapSet(parsed.parameters, "charset", charset);
    }
    mimeType = parsed;
  }
  return mimeType === null ? "" : serializeParsedMimeType(mimeType);
}

export function normalizeBlobType(input: string): string {
  for (let index = 0; index < input.length; index++) {
    const codePoint = stringCharCodeAt(input, index);
    if (codePoint < 0x20 || codePoint > 0x7e) return "";
  }
  return stringToLowerCase(input);
}

const NON_SCRIPT_MIME_PREFIXES = ["image/", "audio/", "video/"] as const;

/** Whether the effective MIME type is data a script destination must refuse even without
 * nosniff: images, audio, video and CSV.
 */
export function blockedScriptMime(contentType: string | null | undefined): boolean {
  const essence = mimeEssence(contentType);
  if (essence === "text/csv") return true;
  for (let prefixIndex = 0; prefixIndex < NON_SCRIPT_MIME_PREFIXES.length; prefixIndex++) {
    const prefix = NON_SCRIPT_MIME_PREFIXES[prefixIndex];
    if (prefix !== undefined && stringStartsWith(essence, prefix)) return true;
  }
  return false;
}

export function isJavaScriptMime(contentType: string | null | undefined): boolean {
  return setHas(JS_MIME_ESSENCES, mimeEssence(contentType));
}

export function isJsonMime(contentType: string | null | undefined): boolean {
  const essence = mimeEssence(contentType);
  return (
    essence === "application/json" || essence === "text/json" || stringEndsWith(essence, "+json")
  );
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
  const comma = stringIndexOf(header, ",");
  const first = comma < 0 ? header : stringSlice(header, 0, comma);
  return stringToLowerCase(trimHttpWhitespace(first)) === "nosniff";
}

export function blockedByNosniff(
  contentType: string | null | undefined,
  contentTypeOptions: string | null | undefined,
): boolean {
  if (!hasNosniff(contentTypeOptions)) return false;
  return !isJavaScriptMime(contentType);
}
