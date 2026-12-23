// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Linear CSSOM string and media-query serializers.
// Stateless so untrusted stylesheets cannot grow unbounded caches.

import { asciiLowercase } from "./util/strings.js";

// ---------------------------------------------------------------------------
// Shared scanners

function isCssWhitespace(ch: string): boolean {
  return ch === " " || ch === "\t" || ch === "\n" || ch === "\r" || ch === "\f";
}

// The index just past the quoted string that starts at `start`, or text.length
// when it runs to the end of the text.
function cssStringEnd(text: string, start: number): number {
  const quote = text[start];
  let i = start + 1;
  while (i < text.length) {
    if (text[i] === "\\") {
      i += 2;
      continue;
    }
    if (text[i] === quote) return i + 1;
    i++;
  }
  return text.length;
}

function commentEnd(text: string, start: number): number {
  const close = text.indexOf("*/", start + 2);
  return close < 0 ? text.length : close + 2;
}

// Comments act as whitespace in CSS, so they become a single space.
function stripCssComments(text: string): string {
  let out = "";
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (ch === '"' || ch === "'") {
      const end = cssStringEnd(text, i);
      out += text.slice(i, end);
      i = end;
      continue;
    }
    if (ch === "/" && text[i + 1] === "*") {
      i = commentEnd(text, i);
      out += " ";
      continue;
    }
    out += ch;
    i++;
  }
  return out;
}

// Collapses whitespace runs outside quoted strings to one space, trimming both ends.
function collapseCssWhitespace(text: string): string {
  let out = "";
  let pendingSpace = false;
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (ch === '"' || ch === "'") {
      if (pendingSpace && out !== "") out += " ";
      pendingSpace = false;
      const end = cssStringEnd(text, i);
      out += text.slice(i, end);
      i = end;
      continue;
    }
    if (isCssWhitespace(ch)) {
      pendingSpace = true;
      i++;
      continue;
    }
    if (pendingSpace && out !== "") out += " ";
    pendingSpace = false;
    out += ch;
    i++;
  }
  return out;
}

// The index of the `)` that closes the `(` at `open`, or -1 when unbalanced.
function matchingParenEnd(text: string, open: number): number {
  let depth = 0;
  let i = open;
  while (i < text.length) {
    const ch = text[i];
    if (ch === '"' || ch === "'") {
      i = cssStringEnd(text, i);
      continue;
    }
    if (ch === "/" && text[i + 1] === "*") {
      i = commentEnd(text, i);
      continue;
    }
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  return -1;
}

// The index of the first `needle` outside parentheses and quoted strings, or -1.
function topLevelIndexOf(text: string, needle: string): number {
  let depth = 0;
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (ch === '"' || ch === "'") {
      i = cssStringEnd(text, i);
      continue;
    }
    if (ch === "/" && text[i + 1] === "*") {
      i = commentEnd(text, i);
      continue;
    }
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      if (depth > 0) depth--;
    } else if (depth === 0 && ch === needle) {
      return i;
    }
    i++;
  }
  return -1;
}

function splitTopLevelCommas(text: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (ch === '"' || ch === "'") {
      i = cssStringEnd(text, i);
      continue;
    }
    if (ch === "/" && text[i + 1] === "*") {
      i = commentEnd(text, i);
      continue;
    }
    if (ch === "\\") {
      i += 2;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      if (depth > 0) depth--;
    } else if (ch === "," && depth === 0) {
      parts.push(text.slice(start, i));
      start = i + 1;
    }
    i++;
  }
  parts.push(text.slice(start));
  return parts;
}

const CSS_FEATURE_NAME = /^-{0,2}[a-z_][a-z0-9_-]*$/;

/** CSSOM "serialize a string", quotes included. */
export function serializeCssString(value: string): string {
  let out = '"';
  for (const ch of String(value)) {
    const codePoint = ch.codePointAt(0) ?? 0;
    if (codePoint === 0) out += "\uFFFD";
    else if (codePoint < 0x20 || codePoint === 0x7f) out += "\\" + codePoint.toString(16) + " ";
    else if (ch === '"' || ch === "\\") out += "\\" + ch;
    else out += ch;
  }
  return out + '"';
}

function escapeCssIdent(value: string): string {
  const text = String(value);
  let out = "";
  for (let i = 0; i < text.length; i++) {
    const ch = text[i];
    const codePoint = text.codePointAt(i) ?? 0;
    const isDigit = codePoint >= 0x30 && codePoint <= 0x39;
    if (isDigit && i === 0) {
      out += "\\" + codePoint.toString(16) + " ";
      continue;
    }
    const isIdentChar =
      (codePoint >= 0x41 && codePoint <= 0x5a) ||
      (codePoint >= 0x61 && codePoint <= 0x7a) ||
      isDigit ||
      codePoint === 0x5f ||
      codePoint === 0x2d ||
      codePoint >= 0x80;
    out += isIdentChar ? ch : "\\" + ch;
  }
  return out;
}

// ---------------------------------------------------------------------------
// Media queries

interface MediaQuerySegment {
  readonly kind: "word" | "paren";
  readonly text: string;
}

const FORBIDDEN_MEDIA_TYPES = new Set(["only", "not", "and", "or", "layer"]);

function parseCssIdent(raw: string, caseSensitive: boolean): string | null {
  if (raw === "" || /^-?[0-9]/.test(raw)) return null;
  let unescaped = "";
  let i = 0;
  while (i < raw.length) {
    const ch = raw[i];
    if (ch === "\\") {
      i++;
      if (i >= raw.length || raw[i] === "\n" || raw[i] === "\r" || raw[i] === "\f") return null;
      const hex = /^[0-9a-fA-F]{1,6}/.exec(raw.slice(i));
      if (hex) {
        const codePoint = Number.parseInt(hex[0], 16);
        unescaped +=
          codePoint === 0 || codePoint > 0x10ffff || (codePoint >= 0xd800 && codePoint <= 0xdfff)
            ? "\uFFFD"
            : String.fromCodePoint(codePoint);
        i += hex[0].length;
        if (i < raw.length && isCssWhitespace(raw[i])) i++;
      } else {
        unescaped += raw[i];
        i++;
      }
      continue;
    }
    const code = ch.charCodeAt(0);
    const ok =
      (code >= 0x41 && code <= 0x5a) ||
      (code >= 0x61 && code <= 0x7a) ||
      (code >= 0x30 && code <= 0x39) ||
      code === 0x5f ||
      code === 0x2d ||
      code >= 0x80;
    if (!ok) return null;
    unescaped +=
      !caseSensitive && code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : ch;
    i++;
  }
  return escapeCssIdent(unescaped);
}

function parseMediaFeatureName(raw: string): string | null {
  const isCustom = raw.startsWith("--");
  return parseCssIdent(raw, isCustom);
}

function tokenizeMediaQuery(text: string): MediaQuerySegment[] | null {
  const segments: MediaQuerySegment[] = [];
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (isCssWhitespace(ch)) {
      i++;
      continue;
    }
    if (ch === "(") {
      const end = matchingParenEnd(text, i);
      if (end < 0) return null;
      segments.push({ kind: "paren", text: text.slice(i, end + 1) });
      i = end + 1;
      continue;
    }
    if (ch === ")") return null;
    let j = i;
    while (j < text.length && !isCssWhitespace(text[j]) && text[j] !== "(" && text[j] !== ")") {
      if (text[j] === "\\" && j + 1 < text.length) {
        j += 2;
        continue;
      }
      j++;
    }
    segments.push({ kind: "word", text: text.slice(i, j) });
    i = j;
  }
  return segments;
}

// ASCII-lowercases outside strings, spaces out comparison operators, then
// collapses the whitespace runs the spacing introduced.
function normalizeFeatureText(inner: string): string {
  let lowered = "";
  let i = 0;
  while (i < inner.length) {
    const ch = inner[i];
    if (ch === '"' || ch === "'") {
      const end = cssStringEnd(inner, i);
      lowered += inner.slice(i, end);
      i = end;
      continue;
    }
    if (ch === "<" || ch === ">") {
      const equals = inner[i + 1] === "=" ? "=" : "";
      lowered += " " + ch + equals + " ";
      i += 1 + equals.length;
      continue;
    }
    if (ch === "=") {
      lowered += " = ";
      i++;
      continue;
    }
    const code = inner.charCodeAt(i);
    lowered += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : ch;
    i++;
  }
  return collapseCssWhitespace(lowered);
}

function isComparisonToken(token: string): boolean {
  return token === "<" || token === "<=" || token === ">" || token === ">=" || token === "=";
}

function normalizeRangeFeature(text: string): string | null {
  const tokens = text.split(" ").filter((token) => token !== "");
  if (tokens.length === 3) {
    const [left, operator, right] = tokens;
    if (!isComparisonToken(operator)) return null;
    if (CSS_FEATURE_NAME.test(left) === CSS_FEATURE_NAME.test(right)) return null;
    return tokens.join(" ");
  }
  if (tokens.length === 5) {
    const [lower, lowerOperator, name, upperOperator, upper] = tokens;
    if (!isComparisonToken(lowerOperator) || !isComparisonToken(upperOperator)) return null;
    if (!CSS_FEATURE_NAME.test(name)) return null;
    if (lower === "" || upper === "") return null;
    return tokens.join(" ");
  }
  return null;
}

// Serializes one `(...)` media feature, or null when it is not a valid feature.
function serializeFeature(parenText: string): string | null {
  const inner = parenText.slice(1, -1).trim();
  if (inner === "") return null;
  const rawColon = topLevelIndexOf(inner, ":");
  if (rawColon >= 0) {
    const rawName = inner.slice(0, rawColon).trim();
    const rawValue = inner.slice(rawColon + 1).trim();
    const name = parseMediaFeatureName(rawName);
    const value = normalizeFeatureText(rawValue);
    if (name === null || value === "") return null;
    return `(${name}: ${value})`;
  }
  const singleName = parseMediaFeatureName(inner);
  if (singleName !== null) return `(${singleName})`;
  const normalized = normalizeFeatureText(inner);
  if (normalized === "") return null;
  if (CSS_FEATURE_NAME.test(normalized)) return `(${normalized})`;
  const range = normalizeRangeFeature(normalized);
  return range === null ? null : `(${range})`;
}

// A query that starts with `(` or `not (` is a bare media condition.
function serializeConditionSegments(segments: readonly MediaQuerySegment[]): string | null {
  let index = 0;
  let negated = false;
  const first = segments[index];
  if (first.kind === "word" && asciiLowercase(first.text) === "not") {
    negated = true;
    index++;
  }
  const parts: string[] = [];
  let combinator: string | null = null;
  while (index < segments.length) {
    const segment = segments[index];
    if (segment.kind !== "paren") return null;
    const feature = serializeFeature(segment.text);
    if (feature === null) return null;
    parts.push(feature);
    index++;
    if (index >= segments.length) break;
    const operator = segments[index];
    if (operator.kind !== "word") return null;
    const word = asciiLowercase(operator.text);
    if (word !== "and" && word !== "or") return null;
    if (combinator !== null && combinator !== word) return null;
    combinator = word;
    index++;
    if (index >= segments.length) return null;
  }
  if (parts.length === 0) return null;
  // `not` applies to one parenthesized condition, never to a chain.
  if (negated && parts.length > 1) return null;
  const joined = parts.join(` ${combinator ?? "and"} `);
  return negated ? `not ${joined}` : joined;
}

function serializeTypedQuery(segments: readonly MediaQuerySegment[]): string | null {
  let index = 0;
  const first = segments[index];
  if (first.kind !== "word") return null;
  let modifier = "";
  const firstWord = asciiLowercase(first.text);
  if (firstWord === "only" || firstWord === "not") {
    modifier = firstWord;
    index++;
  }
  if (index >= segments.length) return null;
  const typeSegment = segments[index];
  if (typeSegment.kind !== "word") return null;
  const mediaType = parseCssIdent(typeSegment.text, false);
  if (mediaType === null || FORBIDDEN_MEDIA_TYPES.has(mediaType)) return null;
  index++;
  const features: string[] = [];
  while (index < segments.length) {
    const operator = segments[index];
    if (operator.kind !== "word" || asciiLowercase(operator.text) !== "and") return null;
    index++;
    if (index >= segments.length) return null;
    const featureSegment = segments[index];
    if (featureSegment.kind !== "paren") return null;
    const feature = serializeFeature(featureSegment.text);
    if (feature === null) return null;
    features.push(feature);
    index++;
  }
  if (features.length === 0) return modifier === "" ? mediaType : `${modifier} ${mediaType}`;
  const featureText = features.join(" and ");
  if (modifier === "" && mediaType === "all") return featureText;
  if (modifier === "") return `${mediaType} and ${featureText}`;
  return `${modifier} ${mediaType} and ${featureText}`;
}

function parseMediaQuery(raw: string): string | null {
  const segments = tokenizeMediaQuery(stripCssComments(String(raw)));
  if (segments === null || segments.length === 0) return null;
  return segments[0].kind === "paren"
    ? serializeConditionSegments(segments)
    : serializeTypedQuery(segments);
}

/** Serializes one media query, falling back to `not all` when it does not parse. */
export function serializeMediaQuery(query: string): string {
  return parseMediaQuery(query) ?? "not all";
}

/**
 * Normalizes a media query list to its serialized per-query form. An empty list
 * stays empty (and serializes as ""); each unparsable query becomes `not all`.
 */
export function normalizeMediaQueryList(text: string): string[] {
  const source = String(text);
  if (source.trim() === "") return [];
  return splitTopLevelCommas(source).map((part) => parseMediaQuery(part) ?? "not all");
}
