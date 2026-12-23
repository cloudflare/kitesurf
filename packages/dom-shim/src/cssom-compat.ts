// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSOM compatibility helpers: CSS.escape, CSS.supports, MediaList parsing,
// StyleSheet reflection, and DOMQuad bounds. Stateless, so untrusted input
// cannot grow a cache.

import { normalizeMediaQueryList, serializeMediaQuery } from "./cssom-rules.js";
import { asciiLowercase } from "./util/strings.js";

const MAX_SUPPORTS_LENGTH = 32768;
const MAX_SUPPORTS_DEPTH = 64;

function isCssWhitespaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

function trimCssWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isCssWhitespaceCode(value.charCodeAt(start))) start++;
  while (end > start && isCssWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

// WebIDL DOMString conversion, which throws on a Symbol instead of stringifying it.
function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

// The index just past the quoted string starting at `start`, or -1 when unterminated.
function quotedEnd(text: string, start: number): number {
  const quote = text[start];
  let index = start + 1;
  while (index < text.length) {
    if (text[index] === "\\") {
      index += 2;
      continue;
    }
    if (text[index] === quote) return index + 1;
    index++;
  }
  return -1;
}

// The index of the `)` closing the `(` at `open`, or -1.
function matchingParenEnd(text: string, open: number): number {
  let depth = 0;
  let index = open;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(text, index);
      if (end < 0) return -1;
      index = end;
      continue;
    }
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0) return index;
    }
    index++;
  }
  return -1;
}

function topLevelIndexOf(text: string, needle: string): number {
  let depth = 0;
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(text, index);
      index = end < 0 ? text.length : end;
      continue;
    }
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") depth++;
    else if (ch === ")" || ch === "]" || ch === "}") {
      if (depth > 0) depth--;
    } else if (depth === 0 && ch === needle) {
      return index;
    }
    index++;
  }
  return -1;
}

function splitTopLevelCommas(text: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(text, index);
      index = end < 0 ? text.length : end;
      continue;
    }
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      if (depth > 0) depth--;
    } else if (ch === "," && depth === 0) {
      parts.push(text.slice(start, index));
      start = index + 1;
    }
    index++;
  }
  parts.push(text.slice(start));
  return parts;
}

// --- CSS.escape -------------------------------------------------------------

function isIdentifierCode(code: number): boolean {
  return (
    code >= 0x0080 ||
    code === 0x002d ||
    code === 0x005f ||
    (code >= 0x0030 && code <= 0x0039) ||
    (code >= 0x0041 && code <= 0x005a) ||
    (code >= 0x0061 && code <= 0x007a)
  );
}

// CSSOM "serialize an identifier". Named `escape` so the CSS namespace member
// keeps its WebIDL name; astral pairs and lone surrogates pass through as code units.
const escapeIdentifier = function escape(ident: string): string {
  if (arguments.length < 1) {
    throw new TypeError(
      "Failed to execute 'escape' on 'CSS': 1 argument required, but only 0 present.",
    );
  }
  const text = toDomString(ident);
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
    out += isIdentifierCode(code) ? text[index] : "\\" + text[index];
  }
  return out;
};

const CSS_PROPERTY_NAME = /^(?:--[^\s:;{}()[\]"']+|-?[A-Za-z_][A-Za-z0-9_-]*)$/;

/** True for a standard or custom property name, with no surrounding whitespace. */
function isValidCssPropertyName(name: string): boolean {
  return CSS_PROPERTY_NAME.test(name);
}

// --- CSS.supports -----------------------------------------------------------

interface CssSupportsCallbacks {
  readonly isDeclarationSupported: (property: string, value: string) => boolean;
  readonly isSelectorSupported?: (selector: string) => boolean;
  readonly isFontTechSupported?: (tech: string) => boolean;
  readonly isFontFormatSupported?: (format: string) => boolean;
}

interface CssNamespaceObject {
  escape(ident: string): string;
  supports(property: string, value: string): boolean;
  supports(conditionText: string): boolean;
  registerProperty?(definition: unknown): void;
}

interface DeclarationValueScan {
  readonly balanced: boolean;
  readonly topLevelSemicolon: boolean;
  readonly lastTopLevelBang: number;
}

// One linear pass over a `<declaration-value>`: bracket balance, top-level `;`,
// and the last top-level `!` (the `!important` candidate).
function scanDeclarationValue(value: string): DeclarationValueScan {
  const open: string[] = [];
  let topLevelSemicolon = false;
  let lastTopLevelBang = -1;
  let index = 0;
  while (index < value.length) {
    const ch = value[index];
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(value, index);
      if (end < 0) return { balanced: false, topLevelSemicolon, lastTopLevelBang };
      index = end;
      continue;
    }
    if (ch === "/" && value[index + 1] === "*") {
      const close = value.indexOf("*/", index + 2);
      index = close < 0 ? value.length : close + 2;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") {
      open.push(ch);
      index++;
      continue;
    }
    if (ch === ")" || ch === "]" || ch === "}") {
      const expected = ch === ")" ? "(" : ch === "]" ? "[" : "{";
      if (open.pop() !== expected) return { balanced: false, topLevelSemicolon, lastTopLevelBang };
      index++;
      continue;
    }
    if (open.length === 0 && ch === ";") topLevelSemicolon = true;
    if (open.length === 0 && ch === "!") lastTopLevelBang = index;
    index++;
  }
  // CSS Syntax §5.4.1: EOF auto-closes unclosed open blocks; only mismatched/stray
  // closing delimiters or unclosed strings make the value unbalanced.
  return { balanced: true, topLevelSemicolon, lastTopLevelBang };
}

const IMPORTANT_TAIL = /^\s*important\s*$/i;

// Drops a trailing `!important`, which the 1-argument form accepts and the
// 2-argument form rejects.
function stripImportant(value: string): string {
  const scan = scanDeclarationValue(value);
  if (scan.lastTopLevelBang < 0) return trimCssWhitespace(value);
  const tail = value.slice(scan.lastTopLevelBang + 1);
  if (!IMPORTANT_TAIL.test(tail)) return trimCssWhitespace(value);
  return trimCssWhitespace(value.slice(0, scan.lastTopLevelBang));
}

type SupportsResult = boolean | "unknown";

interface SupportsState {
  readonly text: string;
  readonly callbacks: CssSupportsCallbacks;
  index: number;
  depth: number;
}

function supportsNot(value: SupportsResult): SupportsResult {
  return value === "unknown" ? "unknown" : !value;
}

function supportsAnd(left: SupportsResult, right: SupportsResult): SupportsResult {
  if (left === false || right === false) return false;
  if (left === "unknown" || right === "unknown") return "unknown";
  return true;
}

function supportsOr(left: SupportsResult, right: SupportsResult): SupportsResult {
  if (left === true || right === true) return true;
  if (left === "unknown" || right === "unknown") return "unknown";
  return false;
}

function isIdentCode(code: number): boolean {
  return (
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    code === 0x2d ||
    code === 0x5f ||
    code >= 0x80
  );
}

function skipSupportsWhitespace(state: SupportsState): void {
  while (state.index < state.text.length) {
    if (!isCssWhitespaceCode(state.text.charCodeAt(state.index))) return;
    state.index++;
  }
}

// A keyword ident, or null. A word directly followed by `(` is a function token,
// so `not(color: red)` never reads as the `not` operator.
function readSupportsWord(state: SupportsState): string | null {
  const start = state.index;
  let index = start;
  while (index < state.text.length && isIdentCode(state.text.charCodeAt(index))) index++;
  if (index === start || state.text[index] === "(") return null;
  state.index = index;
  return asciiLowercase(state.text.slice(start, index));
}

interface SupportsFunction {
  readonly name: string;
  readonly argument: string;
}

function readSupportsFunction(state: SupportsState): SupportsFunction | null {
  const start = state.index;
  let index = start;
  while (index < state.text.length && isIdentCode(state.text.charCodeAt(index))) index++;
  if (index === start || state.text[index] !== "(") return null;
  const end = matchingParenEnd(state.text, index);
  if (end < 0) return null;
  const argument = state.text.slice(index + 1, end);
  state.index = end + 1;
  return { name: asciiLowercase(state.text.slice(start, index)), argument };
}

function evalSupportsFunction(
  fn: SupportsFunction,
  callbacks: CssSupportsCallbacks,
): SupportsResult {
  const argument = trimCssWhitespace(fn.argument);
  if (fn.name === "selector") {
    return callbacks.isSelectorSupported ? callbacks.isSelectorSupported(argument) : "unknown";
  }
  if (fn.name === "font-tech") {
    return callbacks.isFontTechSupported ? callbacks.isFontTechSupported(argument) : "unknown";
  }
  if (fn.name === "font-format") {
    return callbacks.isFontFormatSupported ? callbacks.isFontFormatSupported(argument) : "unknown";
  }
  return "unknown";
}

// A `<declaration>` inside parentheses, or null when the text is not one.
function parseSupportsDeclaration(
  inner: string,
  callbacks: CssSupportsCallbacks,
): SupportsResult | null {
  const text = trimCssWhitespace(inner);
  const colon = topLevelIndexOf(text, ":");
  if (colon < 0) return null;
  const name = trimCssWhitespace(text.slice(0, colon));
  if (!isValidCssPropertyName(name)) return null;
  const value = stripImportant(text.slice(colon + 1));
  if (value === "") return null;
  const scan = scanDeclarationValue(value);
  if (!scan.balanced || scan.topLevelSemicolon) return null;
  return callbacks.isDeclarationSupported(name, value);
}

function parseSupportsInParens(state: SupportsState): SupportsResult | null {
  skipSupportsWhitespace(state);
  const text = state.text;
  const start = state.index;
  if (text[start] === "(") {
    const end = matchingParenEnd(text, start);
    if (end < 0) return null;
    state.index = end + 1;
    if (state.depth >= MAX_SUPPORTS_DEPTH) return null;
    const inner = text.slice(start + 1, end);
    const condition = parseSupportsConditionText(inner, state.callbacks, state.depth + 1);
    if (condition !== null) return condition;
    return parseSupportsDeclaration(inner, state.callbacks) ?? "unknown";
  }
  const fn = readSupportsFunction(state);
  return fn === null ? null : evalSupportsFunction(fn, state.callbacks);
}

function parseSupportsCondition(state: SupportsState, allowOr: boolean): SupportsResult | null {
  skipSupportsWhitespace(state);
  const start = state.index;
  const leading = readSupportsWord(state);
  if (leading === "not") {
    const operand = parseSupportsInParens(state);
    return operand === null ? null : supportsNot(operand);
  }
  state.index = start;
  let result = parseSupportsInParens(state);
  if (result === null) return null;
  let combinator: "and" | "or" | null = null;
  while (true) {
    skipSupportsWhitespace(state);
    if (state.index >= state.text.length) break;
    const word = readSupportsWord(state);
    if (word !== "and" && word !== "or") return null;
    if (word === "or" && !allowOr) return null;
    if (combinator !== null && combinator !== word) return null;
    combinator = word;
    const operand = parseSupportsInParens(state);
    if (operand === null) return null;
    result = word === "and" ? supportsAnd(result, operand) : supportsOr(result, operand);
  }
  return result;
}

function parseSupportsConditionText(
  text: string,
  callbacks: CssSupportsCallbacks,
  depth: number,
): SupportsResult | null {
  const state: SupportsState = { text, callbacks, index: 0, depth };
  const result = parseSupportsCondition(state, true);
  if (result === null) return null;
  skipSupportsWhitespace(state);
  return state.index === text.length ? result : null;
}

function supportsCondition(conditionText: string, callbacks: CssSupportsCallbacks): boolean {
  if (conditionText.length > MAX_SUPPORTS_LENGTH) return false;
  const text = trimCssWhitespace(conditionText);
  if (text === "") return false;
  const parsed = parseSupportsConditionText(text, callbacks, 0);
  if (parsed !== null) return parsed === true;
  return parseSupportsDeclaration(text, callbacks) === true;
}

function supportsDeclaration(
  name: string,
  rawValue: string,
  callbacks: CssSupportsCallbacks,
): boolean {
  if (!isValidCssPropertyName(name)) return false;
  const value = trimCssWhitespace(rawValue);
  if (value === "") return false;
  const scan = scanDeclarationValue(value);
  if (!scan.balanced || scan.topLevelSemicolon) return false;
  // `!important` is a declaration flag, not a `<declaration-value>` token.
  if (!name.startsWith("--") && scan.lastTopLevelBang >= 0) return false;
  return callbacks.isDeclarationSupported(name, value);
}

interface CssSupports {
  (property: string, value: string): boolean;
  (conditionText: string): boolean;
}

/** Builds `CSS.supports`, which takes a declaration or a whole condition. */
function createCssSupports(callbacks: CssSupportsCallbacks): CssSupports {
  // The second parameter is defaulted so `length` stays 1; the real arity comes
  // from `arguments`, which distinguishes `supports(x)` from `supports(x, y)`.
  const supports = function supports(
    property: string,
    value: string | undefined = undefined,
  ): boolean {
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'supports' on 'CSS': 1 argument required, but only 0 present.",
      );
    }
    if (arguments.length >= 2) {
      return supportsDeclaration(toDomString(property), toDomString(value), callbacks);
    }
    return supportsCondition(toDomString(property), callbacks);
  };
  return supports;
}

function installCssNamespace(
  targetGlobal: Record<string, unknown>,
  callbacks: CssSupportsCallbacks,
): CssNamespaceObject {
  const namespace: CssNamespaceObject = {
    escape: escapeIdentifier,
    supports: createCssSupports(callbacks),
    registerProperty(): void {},
  };
  Object.defineProperty(namespace, Symbol.toStringTag, {
    value: "CSS",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  targetGlobal.CSS = namespace;
  return namespace;
}

// --- MediaList --------------------------------------------------------------

interface MediaListOperationsHost {
  readMedia(): readonly string[];
  writeMedia(next: readonly string[]): void;
}

/** CSSOM "parse a media query list": serialized queries, invalid ones as `not all`. */
function parseMediaListText(text: unknown): string[] {
  const source = text == null ? "" : toDomString(text);
  return normalizeMediaQueryList(source);
}

/**
 * CSSOM "parse a media query": one serialized query, or null for an empty value
 * or a comma list, which `appendMedium`/`deleteMedium` must not act on.
 */
function parseMediaListSingleQuery(medium: unknown): string | null {
  const source = trimCssWhitespace(toDomString(medium));
  if (source === "") return null;
  if (splitTopLevelCommas(source).length !== 1) return null;
  return serializeMediaQuery(source);
}

/** Appends one normalized medium; false when the call must be a no-op. */
function appendMediaListMedium(media: string[], medium: unknown): boolean {
  const parsed = parseMediaListSingleQuery(medium);
  if (parsed === null || media.includes(parsed)) return false;
  media.push(parsed);
  return true;
}

/** Removes every medium equal to the parsed argument, or throws `NotFoundError`. */
function deleteMediaListMedium(media: string[], medium: unknown): boolean {
  const parsed = parseMediaListSingleQuery(medium);
  const index = parsed === null ? -1 : media.indexOf(parsed);
  if (index < 0) {
    throw new DOMException(
      `Failed to execute 'deleteMedium' on 'MediaList': '${toDomString(medium)}' is not in the media list.`,
      "NotFoundError",
    );
  }
  let write = 0;
  for (let read = 0; read < media.length; read++) {
    if (media[read] === parsed) continue;
    media[write] = media[read];
    write++;
  }
  media.length = write;
  return true;
}

export {
  appendMediaListMedium,
  createCssSupports,
  deleteMediaListMedium,
  escapeIdentifier as cssEscape,
  installCssNamespace,
  installCssomCompat,
  installStyleElementDisabledAccessor,
  installStyleSheetTitleAccessor,
  isValidCssPropertyName,
  normalizeDOMQuadBounds,
  parseMediaListSingleQuery,
  parseMediaListText,
  patchDOMQuadCompat,
  patchStyleSheetProperties,
  resolveStyleSheetTitle,
};
// --- StyleSheet and HTMLStyleElement ---------------------------------------

interface StyleSheetTitleOwner {
  getAttribute(name: string): string | null;
}

interface StyleSheetCompatOptions {
  readonly styleElementPrototype?: object;
  readonly styleSheetPrototype?: object;
  readonly mediaListPrototype?: object;
}

/** CSSOM: a sheet's title is null when the owner has no title or an empty one. */
function resolveStyleSheetTitle(ownerNode: StyleSheetTitleOwner | null): string | null {
  if (ownerNode === null) return null;
  const raw = ownerNode.getAttribute("title");
  return raw === null || raw === "" ? null : raw;
}

function titleOfOwner(owner: object | null): string | null {
  if (owner === null) return null;
  const getAttribute: unknown = Reflect.get(owner, "getAttribute");
  if (typeof getAttribute !== "function") return null;
  const raw: unknown = Reflect.apply(getAttribute, owner, ["title"]);
  return typeof raw === "string" && raw !== "" ? raw : null;
}

interface StyleSheetTitleSource {
  readonly ownerNode?: object | null;
}

// The sheet's title reflects the owner's attribute, so it is null (not "") when
// the owner has no title, and it follows later attribute changes.
function installStyleSheetTitleAccessor(styleSheetPrototype: object): void {
  Object.defineProperty(styleSheetPrototype, "title", {
    configurable: true,
    enumerable: true,
    get(this: StyleSheetTitleSource): string | null {
      return titleOfOwner(this.ownerNode ?? null);
    },
  });
}

interface StyleSheetDisabledLike {
  disabled: boolean;
}

interface StyleElementLike {
  readonly sheet?: StyleSheetDisabledLike | null;
}

// `disabled` forwards to the sheet once one exists; before then it reads false
// and the setter is a no-op.
function installStyleElementDisabledAccessor(styleElementProto: object): void {
  Object.defineProperty(styleElementProto, "disabled", {
    configurable: true,
    enumerable: true,
    get(this: StyleElementLike): boolean {
      const sheet = this.sheet;
      return sheet == null ? false : Boolean(sheet.disabled);
    },
    set(this: StyleElementLike, value: unknown): void {
      const sheet = this.sheet;
      if (sheet == null) return;
      sheet.disabled = Boolean(value);
    },
  });
}

const QUAD_POINT_ATTRIBUTES = ["p1", "p2", "p3", "p4"] as const;

// The four points stay readonly, enumerable, and configurable after finalization.
function patchDOMQuadCompat(quadPrototype: object): void {
  for (const name of QUAD_POINT_ATTRIBUTES) {
    const descriptor = Object.getOwnPropertyDescriptor(quadPrototype, name);
    if (descriptor === undefined || typeof descriptor.get !== "function") continue;
    if (!descriptor.configurable) continue;
    Object.defineProperty(quadPrototype, name, {
      configurable: true,
      enumerable: true,
      get: descriptor.get,
    });
  }
}

/** The bounding rect of a quad, with IEEE `NaN`/`Infinity` propagation preserved. */
function normalizeDOMQuadBounds(quad: {
  readonly p1: { readonly x: number; readonly y: number };
  readonly p2: { readonly x: number; readonly y: number };
  readonly p3: { readonly x: number; readonly y: number };
  readonly p4: { readonly x: number; readonly y: number };
}): { readonly x: number; readonly y: number; readonly width: number; readonly height: number } {
  const { p1, p2, p3, p4 } = quad;
  const left = Math.min(p1.x, p2.x, p3.x, p4.x);
  const right = Math.max(p1.x, p2.x, p3.x, p4.x);
  const top = Math.min(p1.y, p2.y, p3.y, p4.y);
  const bottom = Math.max(p1.y, p2.y, p3.y, p4.y);
  return { x: left, y: top, width: right - left, height: bottom - top };
}

function patchStyleSheetProperties(options: StyleSheetCompatOptions): void {
  if (options.styleElementPrototype) {
    installStyleElementDisabledAccessor(options.styleElementPrototype);
  }
  if (options.styleSheetPrototype) installStyleSheetTitleAccessor(options.styleSheetPrototype);
}

interface CssomCompatOptions {
  readonly cssSupports?: CssSupportsCallbacks;
  readonly styleSheet?: StyleSheetCompatOptions;
}

/** Installs the CSS namespace and the stylesheet patches on a page global. */
function installCssomCompat(
  targetGlobal: Record<string, unknown>,
  options: CssomCompatOptions = {},
): void {
  if (options.cssSupports) installCssNamespace(targetGlobal, options.cssSupports);
  if (options.styleSheet) patchStyleSheetProperties(options.styleSheet);
}

export type {
  CssNamespaceObject,
  CssSupports,
  CssSupportsCallbacks,
  MediaListOperationsHost,
  StyleSheetCompatOptions,
  StyleSheetTitleOwner,
};
