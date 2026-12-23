// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The CSS text scanners every CSSOM module shares, the conditional-rules grammar
// (@media conditions, CSS.supports conditions), and the media query parser and
// serializer. Stateless, so untrusted stylesheets cannot grow unbounded caches.

import { asciiLowercase, cssString } from "./util/strings.js";
import { toDOMString } from "./webidl-binding.js";

// ---------------------------------------------------------------------------
// Shared scanners

/** CSS Syntax whitespace, narrower than JavaScript's `\s`. */
export function isCssWhitespaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

// Scans both ends instead of matching an anchored alternation: a regex retries the `$`
// alternative at every offset of a long inner whitespace run, which is quadratic.
export function trimCssWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isCssWhitespaceCode(value.charCodeAt(start))) start++;
  while (end > start && isCssWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

/**
 * A table lookup that ignores Object.prototype, so a key such as `constructor` read
 * from untrusted CSS text is missing instead of being a function.
 */
export function lookupTable<T>(table: Readonly<Record<string, T>>, key: string): T | undefined {
  return Object.hasOwn(table, key) ? table[key] : undefined;
}

/** A CSS ident code point: letters, digits, `-`, `_`, and anything at or above U+0080. */
export function isCssIdentCode(code: number): boolean {
  return (
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    code === 0x2d ||
    code === 0x5f ||
    code >= 0x80
  );
}

/** The index just past the quoted string that starts at `start`, or -1 when unterminated. */
export function cssStringEnd(text: string, start: number): number {
  const quote = text[start];
  let i = start + 1;
  while (i < text.length) {
    if (text[i] === "\\") i += 2;
    else if (text[i] === quote) return i + 1;
    else i++;
  }
  return -1;
}

/** The same, but an unterminated string runs to the end of the text. */
export function skipCssString(text: string, start: number): number {
  const end = cssStringEnd(text, start);
  return end < 0 ? text.length : end;
}

function commentEnd(text: string, start: number): number {
  const close = text.indexOf("*/", start + 2);
  return close < 0 ? text.length : close + 2;
}

/**
 * The index just past the quoted string, comment or escape that starts at `start`, -1
 * when a string is unterminated, or `start` itself when there is none of the three.
 */
export function cssTokenEnd(text: string, start: number): number {
  const ch = text[start];
  if (ch === '"' || ch === "'") return cssStringEnd(text, start);
  if (ch === "\\") return start + 2;
  if (ch === "/" && text[start + 1] === "*") return commentEnd(text, start);
  return start;
}

/** The same, with an unterminated string running to the end of the text. */
export function skipCssToken(text: string, start: number): number {
  const end = cssTokenEnd(text, start);
  return end < 0 ? text.length : end;
}

/** Drops comments, writing a space so the tokens on either side stay separate. */
export function stripCssComments(text: string): string {
  let out = "";
  let i = 0;
  while (i < text.length) {
    if (text[i] === "/" && text[i + 1] === "*") {
      out += " ";
      i = commentEnd(text, i);
      continue;
    }
    const skipped = skipCssToken(text, i);
    if (skipped !== i) {
      out += text.slice(i, skipped);
      i = skipped;
      continue;
    }
    out += text[i];
    i++;
  }
  return out;
}

// Collapses whitespace runs outside quoted strings to one space, trimming both ends.
// Escapes are copied whole, so an escaped space stays part of the ident.
export function collapseCssWhitespace(text: string): string {
  let out = "";
  let pendingSpace = false;
  let i = 0;
  while (i < text.length) {
    const skipped = skipCssToken(text, i);
    if (skipped !== i) {
      if (pendingSpace && out !== "") out += " ";
      pendingSpace = false;
      out += text.slice(i, skipped);
      i = skipped;
      continue;
    }
    if (isCssWhitespaceCode(text.charCodeAt(i))) {
      pendingSpace = true;
      i++;
      continue;
    }
    if (pendingSpace && out !== "") out += " ";
    pendingSpace = false;
    out += text[i];
    i++;
  }
  return out;
}

/** The index of the `)` that closes the `(` at `open`, or -1 when unbalanced. */
export function matchingParenEnd(text: string, open: number): number {
  let depth = 0;
  let i = open;
  while (i < text.length) {
    const skipped = skipCssToken(text, i);
    if (skipped !== i) {
      i = skipped;
      continue;
    }
    if (text[i] === "(") depth++;
    else if (text[i] === ")") {
      depth--;
      if (depth === 0) return i;
    }
    i++;
  }
  return -1;
}

/** The index of the first `needle` outside brackets and quoted strings, or -1. */
export function topLevelIndexOf(text: string, needle: string): number {
  let depth = 0;
  let i = 0;
  while (i < text.length) {
    const skipped = skipCssToken(text, i);
    if (skipped !== i) {
      i = skipped;
      continue;
    }
    const ch = text[i];
    if (ch === "(" || ch === "[" || ch === "{") depth++;
    else if (ch === ")" || ch === "]" || ch === "}") {
      if (depth > 0) depth--;
    } else if (depth === 0 && ch === needle) {
      return i;
    }
    i++;
  }
  return -1;
}

/** Splits at top-level commas, trimming each part; brackets and strings stay whole. */
export function splitTopLevelCommas(text: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  let i = 0;
  while (i < text.length) {
    const skipped = skipCssToken(text, i);
    if (skipped !== i) {
      i = skipped;
      continue;
    }
    const ch = text[i];
    if (ch === "(" || ch === "[" || ch === "{") depth++;
    else if (ch === ")" || ch === "]" || ch === "}") {
      if (depth > 0) depth--;
    } else if (ch === "," && depth === 0) {
      parts.push(trimCssWhitespace(text.slice(start, i)));
      start = i + 1;
    }
    i++;
  }
  parts.push(trimCssWhitespace(text.slice(start)));
  return parts;
}

/** The first index at or after `start` that is not CSS whitespace. */
export function skipCssWhitespace(text: string, start: number): number {
  let i = start;
  while (i < text.length && isCssWhitespaceCode(text.charCodeAt(i))) i++;
  return i;
}

// Matches `keyword` at `start` when it ends on a token boundary, ASCII case-insensitively.
export function matchesKeyword(text: string, start: number, keyword: string): boolean {
  const end = start + keyword.length;
  if (end > text.length) return false;
  if (asciiLowercase(text.slice(start, end)) !== keyword) return false;
  return !isCssIdentCode(text.charCodeAt(end));
}

// True for `name(` at the start of `text`, the shape of a query function token.
export function startsWithFunction(text: string, name: string): boolean {
  if (text[name.length] !== "(") return false;
  return asciiLowercase(text.slice(0, name.length)) === name;
}

// The ident written immediately before `end`, ASCII-lowercased; "" when there is none.
export function identBefore(text: string, end: number): string {
  let start = end;
  while (start > 0 && isCssIdentCode(text.charCodeAt(start - 1))) start--;
  return asciiLowercase(text.slice(start, end));
}

/** True when every parenthesis closes and every quoted string terminates. */
export function hasBalancedParens(text: string): boolean {
  let depth = 0;
  let i = 0;
  while (i < text.length) {
    const skipped = cssTokenEnd(text, i);
    if (skipped < 0) return false;
    if (skipped !== i) {
      i = skipped;
      continue;
    }
    if (text[i] === "(") depth++;
    else if (text[i] === ")") {
      depth--;
      if (depth < 0) return false;
    }
    i++;
  }
  return depth === 0;
}

// ---------------------------------------------------------------------------
// CSS strings and idents

/** CSSOM "serialize a string", quotes included. */
export { cssString as serializeCssString };

// CSSOM "serialize an identifier", which CSS.escape also is. Named `escape` so the CSS
// namespace member keeps its WebIDL name; astral pairs and lone surrogates pass through
// as code units.
export const escapeIdentifier = function escape(ident: string): string {
  if (arguments.length < 1) {
    throw new TypeError(
      "Failed to execute 'escape' on 'CSS': 1 argument required, but only 0 present.",
    );
  }
  const text = toDOMString(ident);
  let out = "";
  for (let index = 0; index < text.length; index++) {
    const code = text.charCodeAt(index);
    if (code === 0x0000) {
      out += "\uFFFD";
      continue;
    }
    const control = (code >= 0x0001 && code <= 0x001f) || code === 0x007f;
    const leadingDigit =
      (index === 0 && code >= 0x0030 && code <= 0x0039) ||
      (index === 1 && code >= 0x0030 && code <= 0x0039 && text.charCodeAt(0) === 0x002d);
    if (control || leadingDigit) {
      out += "\\" + code.toString(16) + " ";
      continue;
    }
    if (index === 0 && text.length === 1 && code === 0x002d) {
      out += "\\-";
      continue;
    }
    out += isCssIdentCode(code) ? text[index] : "\\" + text[index];
  }
  return out;
};

// ---------------------------------------------------------------------------
// Conditional rules grammar

/** A three-valued condition result; `unknown` propagates through and/or/not. */
export type CssConditionResult = boolean | "unknown";

export function conditionNot(value: CssConditionResult): CssConditionResult {
  return value === "unknown" ? "unknown" : !value;
}

export function conditionAnd(
  left: CssConditionResult,
  right: CssConditionResult,
): CssConditionResult {
  if (left === false || right === false) return false;
  if (left === "unknown" || right === "unknown") return "unknown";
  return true;
}

export function conditionOr(
  left: CssConditionResult,
  right: CssConditionResult,
): CssConditionResult {
  if (left === true || right === true) return true;
  if (left === "unknown" || right === "unknown") return "unknown";
  return false;
}

/** A cursor over condition text, shared with the media query parser. */
interface CssTextCursor {
  readonly text: string;
  index: number;
}

/** Skips CSS whitespace at the cursor. */
function skipCursorWhitespace(cursor: CssTextCursor): void {
  cursor.index = skipCssWhitespace(cursor.text, cursor.index);
}

/**
 * Reads one keyword ident at the cursor, ASCII-lowercased, or null. A word directly
 * followed by `(` is a function token, so `not(color: red)` never reads as `not`.
 */
function readCursorWord(cursor: CssTextCursor): string | null {
  const start = cursor.index;
  let end = start;
  while (end < cursor.text.length && isCssIdentCode(cursor.text.charCodeAt(end))) end++;
  if (end === start || cursor.text[end] === "(") return null;
  cursor.index = end;
  return asciiLowercase(cursor.text.slice(start, end));
}

// What the grammar builds at its leaves and how it combines them: booleans for
// CSS.supports, syntax nodes for the media query parser.
export interface CssConditionHooks<T> {
  readonly depthLimit: number;
  /** Builds the value of one `(...)` that is not itself a condition. */
  readonly leaf: (inner: string) => T;
  /** Builds the value of an `ident(...)` function token. */
  readonly fn: (name: string, argument: string) => T;
  readonly not: (operand: T) => T;
  readonly and: (left: T, right: T) => T;
  readonly or: (left: T, right: T) => T;
}

interface ConditionState<T> extends CssTextCursor {
  readonly hooks: CssConditionHooks<T>;
  depth: number;
}

function parseConditionInParens<T>(state: ConditionState<T>): T | null {
  skipCursorWhitespace(state);
  const start = state.index;
  if (state.text[start] === "(") {
    const close = matchingParenEnd(state.text, start);
    if (close < 0) return null;
    state.index = close + 1;
    if (state.depth >= state.hooks.depthLimit) return null;
    const inner = state.text.slice(start + 1, close);
    const condition = parseCssConditionText(inner, state.hooks, state.depth + 1);
    return condition ?? state.hooks.leaf(inner);
  }
  // An `ident(...)` function token. The name is read here, not by readCursorWord,
  // which rejects a word followed by `(`.
  let end = start;
  while (end < state.text.length && isCssIdentCode(state.text.charCodeAt(end))) end++;
  if (end === start || state.text[end] !== "(") return null;
  const close = matchingParenEnd(state.text, end);
  if (close < 0) return null;
  state.index = close + 1;
  return state.hooks.fn(
    asciiLowercase(state.text.slice(start, end)),
    state.text.slice(end + 1, close),
  );
}

function parseCondition<T>(state: ConditionState<T>, allowOr: boolean): T | null {
  skipCursorWhitespace(state);
  const start = state.index;
  const leading = readCursorWord(state);
  if (leading === "not") {
    const operand = parseConditionInParens(state);
    return operand === null ? null : state.hooks.not(operand);
  }
  state.index = start;
  let result = parseConditionInParens(state);
  if (result === null) return null;
  let combinator: "and" | "or" | null = null;
  while (true) {
    skipCursorWhitespace(state);
    if (state.index >= state.text.length) break;
    const word = readCursorWord(state);
    if (word !== "and" && word !== "or") return null;
    if (word === "or" && !allowOr) return null;
    if (combinator !== null && combinator !== word) return null;
    combinator = word;
    const operand = parseConditionInParens(state);
    if (operand === null) return null;
    result = word === "and" ? state.hooks.and(result, operand) : state.hooks.or(result, operand);
  }
  return result;
}

/**
 * Parses a `<media-condition>` or `<supports-condition>` into its tree; null when the text is
 * not a condition. `allowOr` is false after a media type, which forbids a top-level `or`.
 */
export function parseCssConditionText<T>(
  text: string,
  hooks: CssConditionHooks<T>,
  depth = 0,
  allowOr = true,
): T | null {
  const state: ConditionState<T> = { text, hooks, index: 0, depth };
  const result = parseCondition(state, allowOr);
  if (result === null) return null;
  skipCursorWhitespace(state);
  return state.index === text.length ? result : null;
}

// ---------------------------------------------------------------------------
// Media queries

export type ComparisonOperator = "<" | "<=" | ">" | ">=" | "=";

/** One side of a range comparison, as `operator value`. */
export interface MediaBound {
  readonly operator: ComparisonOperator;
  readonly value: string;
}

/** A parsed media feature: the inside of one `(...)`. */
export type MediaFeature =
  | { readonly kind: "named"; readonly name: string; readonly value: string | null }
  | {
      readonly kind: "single";
      readonly name: string;
      readonly operator: ComparisonOperator;
      readonly value: string;
    }
  | {
      readonly kind: "double";
      readonly name: string;
      readonly lower: MediaBound;
      readonly upper: MediaBound;
    }
  | { readonly kind: "function"; readonly text: string }
  | { readonly kind: "invalid" };

/** A parsed `<media-condition>`: a feature, a `not`, or an `and`/`or` chain. */
export type MediaCondition =
  | MediaFeature
  | { readonly kind: "not"; readonly operand: MediaCondition }
  | { readonly kind: "and" | "or"; readonly operands: MediaCondition[] };

/** One parsed `<media-query>`: a media type with an optional condition, or a bare condition. */
export interface ParsedMediaQuery {
  readonly modifier: "" | "only" | "not";
  readonly mediaType: string | null;
  readonly condition: MediaCondition | null;
}

const MAX_MEDIA_QUERY_DEPTH = 32;

// A `not`/`and`/`or` condition needs its own parentheses when nested; a feature has them.
export function isFeature(node: MediaCondition): node is MediaFeature {
  return node.kind !== "not" && node.kind !== "and" && node.kind !== "or";
}

// Appends to the chain in place: the nodes come from this parse and are never shared,
// so a long `and` chain stays linear.
function appendOperand(
  kind: "and" | "or",
  left: MediaCondition,
  right: MediaCondition,
): MediaCondition {
  if (left.kind === "and" && kind === "and") {
    left.operands.push(right);
    return left;
  }
  if (left.kind === "or" && kind === "or") {
    left.operands.push(right);
    return left;
  }
  return { kind, operands: [left, right] };
}

const FORBIDDEN_MEDIA_TYPES = new Set(["only", "not", "and", "or", "layer"]);
const COMPARISON_OPERATORS: Readonly<Record<string, ComparisonOperator>> = {
  "<": "<",
  "<=": "<=",
  ">": ">",
  ">=": ">=",
  "=": "=",
};
const FLIPPED_OPERATOR: Readonly<Record<ComparisonOperator, ComparisonOperator>> = {
  "<": ">",
  "<=": ">=",
  ">": "<",
  ">=": "<=",
  "=": "=",
};

function parseCssIdent(raw: string, caseSensitive: boolean): string | null {
  if (raw === "" || /^-?[0-9]/.test(raw)) return null;
  let unescaped = "";
  let i = 0;
  while (i < raw.length) {
    const ch = raw[i] ?? "";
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
        if (i < raw.length && isCssWhitespaceCode(raw.charCodeAt(i))) i++;
      } else {
        unescaped += raw[i];
        i++;
      }
      continue;
    }
    const code = ch.charCodeAt(0);
    if (!isCssIdentCode(code)) return null;
    unescaped +=
      !caseSensitive && code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : ch;
    i++;
  }
  return escapeIdentifier(unescaped);
}

function parseMediaFeatureName(raw: string): string | null {
  return parseCssIdent(raw, raw.startsWith("--"));
}

// ASCII-lowercases outside strings and collapses the whitespace runs. A comparison
// operator in a feature is parsed as one, so the value text needs no respacing.
function normalizeFeatureText(inner: string): string {
  let lowered = "";
  let i = 0;
  while (i < inner.length) {
    const skipped = skipCssToken(inner, i);
    if (skipped !== i) {
      lowered += inner.slice(i, skipped);
      i = skipped;
      continue;
    }
    const code = inner.charCodeAt(i);
    lowered += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : inner[i];
    i++;
  }
  return collapseCssWhitespace(lowered);
}

// Splits a range feature on its top-level comparison operators, so a value that
// contains spaces or a function such as `calc(1px + 2px)` stays one operand.
function splitComparisonOperands(text: string): string[] {
  const parts: string[] = [];
  let start = 0;
  let i = 0;
  while (i < text.length) {
    const ch = text[i];
    if (ch === "(") {
      const close = matchingParenEnd(text, i);
      i = close < 0 ? text.length : close + 1;
      continue;
    }
    const skipped = skipCssToken(text, i);
    if (skipped !== i) {
      i = skipped;
      continue;
    }
    if (ch === "<" || ch === ">" || ch === "=") {
      const operator = ch !== "=" && text[i + 1] === "=" ? ch + "=" : ch;
      parts.push(trimCssWhitespace(text.slice(start, i)), operator);
      i += operator.length;
      start = i;
      continue;
    }
    i++;
  }
  parts.push(trimCssWhitespace(text.slice(start)));
  return parts;
}

// One comparison operand: a feature name on one side, a value on the other.
function singleComparison(left: string, operatorText: string, right: string): MediaFeature {
  const operator = lookupTable(COMPARISON_OPERATORS, operatorText);
  if (operator === undefined) return { kind: "invalid" };
  const name = parseMediaFeatureName(left);
  const value = normalizeFeatureText(right);
  if (name !== null && value !== "") return { kind: "single", name, operator, value };
  // `600px <= width` is `width >= 600px`.
  const flipped = parseMediaFeatureName(right);
  const flippedValue = normalizeFeatureText(left);
  const flippedOperator = lookupTable(FLIPPED_OPERATOR, operator);
  if (flipped === null || flippedValue === "" || flippedOperator === undefined) {
    return { kind: "invalid" };
  }
  return { kind: "single", name: flipped, operator: flippedOperator, value: flippedValue };
}

// Parses the inside of one `(...)` as a media feature.
function parseMediaFeature(inner: string): MediaFeature {
  const text = trimCssWhitespace(inner);
  if (text === "") return { kind: "invalid" };
  const colon = topLevelIndexOf(text, ":");
  if (colon >= 0) {
    const name = parseMediaFeatureName(trimCssWhitespace(text.slice(0, colon)));
    const value = normalizeFeatureText(trimCssWhitespace(text.slice(colon + 1)));
    if (name === null || value === "") return { kind: "invalid" };
    return { kind: "named", name, value };
  }
  const parts = splitComparisonOperands(text);
  if (parts.length === 1) {
    const name = parseMediaFeatureName(text);
    return name === null ? { kind: "invalid" } : { kind: "named", name, value: null };
  }
  if (parts.length === 3) return singleComparison(parts[0] ?? "", parts[1] ?? "", parts[2] ?? "");
  if (parts.length === 5) return parseRangePair(parts);
  return { kind: "invalid" };
}

function parseRangePair(parts: readonly string[]): MediaFeature {
  const [lowerValue = "", lowerOperator = "", nameText = "", upperOperator = "", upperValue = ""] =
    parts;
  const name = parseMediaFeatureName(nameText);
  const lower = normalizeFeatureText(lowerValue);
  const upper = normalizeFeatureText(upperValue);
  if (name === null || lower === "" || upper === "") return { kind: "invalid" };
  const lowerOp = lookupTable(COMPARISON_OPERATORS, lowerOperator);
  const upperOp = lookupTable(COMPARISON_OPERATORS, upperOperator);
  if (lowerOp === undefined || upperOp === undefined) return { kind: "invalid" };
  // Both operators point the same way, and neither is `=`.
  const ascending = lowerOp === "<" || lowerOp === "<=";
  const descending = lowerOp === ">" || lowerOp === ">=";
  const sameDirection =
    (ascending && (upperOp === "<" || upperOp === "<=")) ||
    (descending && (upperOp === ">" || upperOp === ">="));
  if (!sameDirection) return { kind: "invalid" };
  return {
    kind: "double",
    name,
    lower: { operator: lowerOp, value: lower },
    upper: { operator: upperOp, value: upper },
  };
}

const MEDIA_CONDITION_HOOKS: CssConditionHooks<MediaCondition> = {
  depthLimit: MAX_MEDIA_QUERY_DEPTH,
  leaf: parseMediaFeature,
  fn: (name, argument) => ({ kind: "function", text: `${name}(${argument})` }),
  not: (operand) => ({ kind: "not", operand }),
  and: (left, right) => appendOperand("and", left, right),
  or: (left, right) => appendOperand("or", left, right),
};

// Serializes one media feature, or null when it did not parse.
function serializeFeature(feature: MediaFeature): string | null {
  if (feature.kind === "invalid") return null;
  if (feature.kind === "function") return feature.text;
  if (feature.kind === "named") {
    return feature.value === null ? `(${feature.name})` : `(${feature.name}: ${feature.value})`;
  }
  if (feature.kind === "single") {
    return `(${feature.name} ${feature.operator} ${feature.value})`;
  }
  const { lower, upper } = feature;
  return `(${lower.value} ${lower.operator} ${feature.name} ${upper.operator} ${upper.value})`;
}

// A nested condition needs its own parentheses; a feature already has them.
function serializeCondition(condition: MediaCondition): string | null {
  if (isFeature(condition)) return serializeFeature(condition);
  if (condition.kind === "not") {
    const operand = serializeCondition(condition.operand);
    if (operand === null) return null;
    return isFeature(condition.operand) ? `not ${operand}` : `not (${operand})`;
  }
  const parts: string[] = [];
  for (const operand of condition.operands) {
    const text = serializeCondition(operand);
    if (text === null) return null;
    parts.push(isFeature(operand) ? text : `(${text})`);
  }
  return parts.join(` ${condition.kind} `);
}

// True when the next token after the cursor is `(`, so `not (...)` is a condition.
function conditionFollows(cursor: CssTextCursor): boolean {
  return cursor.text[skipCssWhitespace(cursor.text, cursor.index)] === "(";
}

/**
 * Parses one `<media-query>`: a bare media condition, or a media type with an optional
 * `and <media-condition-without-or>`. Returns null when the text is not a media query.
 */
function parseMediaQuery(raw: string): ParsedMediaQuery | null {
  const text = trimCssWhitespace(stripCssComments(String(raw)));
  if (text === "") return null;
  const cursor: CssTextCursor = { text, index: 0 };
  skipCursorWhitespace(cursor);
  const lead = readCursorWord(cursor);
  // `(`, a function token, and `not (` all start a bare media condition.
  if (text[0] === "(" || lead === null || (lead === "not" && conditionFollows(cursor))) {
    const condition = parseCssConditionText(text, MEDIA_CONDITION_HOOKS);
    return condition === null ? null : { modifier: "", mediaType: null, condition };
  }
  const modifier = lead === "not" || lead === "only" ? lead : "";
  if (modifier !== "") skipCursorWhitespace(cursor);
  const typeWord = modifier === "" ? lead : readCursorWord(cursor);
  if (typeWord === null) return null;
  const mediaType = parseCssIdent(typeWord, false);
  if (mediaType === null || FORBIDDEN_MEDIA_TYPES.has(mediaType)) return null;
  skipCursorWhitespace(cursor);
  if (cursor.index >= text.length) return { modifier, mediaType, condition: null };
  if (readCursorWord(cursor) !== "and") return null;
  const condition = parseCssConditionText(
    text.slice(cursor.index),
    MEDIA_CONDITION_HOOKS,
    0,
    false,
  );
  if (condition === null) return null;
  return { modifier, mediaType, condition };
}

/** Serializes one parsed media query, or `not all` when it did not parse. */
export function serializeParsedMediaQuery(query: ParsedMediaQuery | null): string {
  if (query === null) return "not all";
  const condition = query.condition === null ? null : serializeCondition(query.condition);
  if (query.condition !== null && condition === null) return "not all";
  if (query.mediaType === null) return condition ?? "not all";
  if (condition === null) {
    return query.modifier === "" ? query.mediaType : `${query.modifier} ${query.mediaType}`;
  }
  if (query.modifier === "" && query.mediaType === "all") return condition;
  if (query.modifier === "") return `${query.mediaType} and ${condition}`;
  return `${query.modifier} ${query.mediaType} and ${condition}`;
}

/** Parses a media query list. An empty list stays empty; an unparsable part is null. */
export function parseMediaQueryList(text: string): Array<ParsedMediaQuery | null> {
  const source = String(text);
  if (source.trim() === "") return [];
  return splitTopLevelCommas(source).map(parseMediaQuery);
}

/** Serializes one media query, falling back to `not all` when it does not parse. */
export function serializeMediaQuery(query: string): string {
  return serializeParsedMediaQuery(parseMediaQuery(query));
}

/**
 * Normalizes a media query list to its serialized per-query form. An empty list
 * stays empty (and serializes as ""); each unparsable query becomes `not all`.
 */
export function normalizeMediaQueryList(text: string): string[] {
  return parseMediaQueryList(text).map(serializeParsedMediaQuery);
}
