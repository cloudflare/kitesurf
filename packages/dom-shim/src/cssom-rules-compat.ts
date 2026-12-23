// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Modern CSSOM rules: live list adapters, @scope, CSS nested declarations,
// @starting-style, and the @layer and @container prelude parsers. Per-rule state
// lives in WeakMaps, so untrusted stylesheets cannot grow unbounded caches.

import type * as Idl from "./idl/types.generated.js";
import type { CSSRuleList, StyleSheetList } from "./media-query-cssom.js";
import { createCSSRuleList, createStyleSheetList } from "./media-query-cssom.js";
import { asciiLowercase } from "./util/strings.js";
import { finalizeInterface } from "./webidl.js";

// ---------------------------------------------------------------------------
// Bounds and keywords

const MAX_LAYER_NAMES = 128;
const MAX_CONTAINER_CONDITIONS = 32;

const CSS_WIDE_KEYWORDS: ReadonlySet<string> = new Set([
  "initial",
  "inherit",
  "unset",
  "revert",
  "revert-layer",
  "default",
]);

// A container name is a <custom-ident>: `none` and the boolean keywords are not.
const FORBIDDEN_CONTAINER_NAMES: ReadonlySet<string> = new Set([
  "none",
  "and",
  "not",
  "or",
  ...CSS_WIDE_KEYWORDS,
]);

// A CSS <ident>; `--x` is a valid ident, so the `--` branch comes first.
const IDENT_TOKEN = /^(?:--|-?[A-Za-z_\u0080-\uFFFF])[A-Za-z0-9_\u0080-\uFFFF-]*$/;

// A selector may not end on a combinator or a comma (relative selectors may start on one).
const TRAILING_COMBINATOR: ReadonlySet<string> = new Set([">", "+", "~", ","]);

// ---------------------------------------------------------------------------
// Shared scanners

function isCssWhitespace(ch: string): boolean {
  return ch === " " || ch === "\t" || ch === "\n" || ch === "\r" || ch === "\f";
}

function isIdentChar(ch: string): boolean {
  return (
    (ch >= "a" && ch <= "z") ||
    (ch >= "A" && ch <= "Z") ||
    (ch >= "0" && ch <= "9") ||
    ch === "-" ||
    ch === "_" ||
    ch >= "\u0080"
  );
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

// The index just past the comment starting at `start`, or text.length when unterminated.
function commentEnd(text: string, start: number): number {
  const close = text.indexOf("*/", start + 2);
  return close < 0 ? text.length : close + 2;
}

// Drops comments, writing a space so the tokens on either side stay separate.
function stripCssComments(text: string): string {
  let out = "";
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(text, index);
      const stop = end < 0 ? text.length : end;
      out += text.slice(index, stop);
      index = stop;
      continue;
    }
    if (ch === "\\") {
      out += text.slice(index, index + 2);
      index += 2;
      continue;
    }
    if (ch === "/" && text[index + 1] === "*") {
      out += " ";
      index = commentEnd(text, index);
      continue;
    }
    out += ch;
    index++;
  }
  return out;
}

function skipWhitespace(text: string, start: number): number {
  let index = start;
  while (index < text.length && isCssWhitespace(text[index])) index++;
  return index;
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
    if (ch === "/" && text[index + 1] === "*") {
      index = commentEnd(text, index);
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

function splitTopLevelCommas(text: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(text, index);
      if (end < 0) return [text];
      index = end;
      continue;
    }
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === "(" || ch === "[" || ch === "{") depth++;
    else if (ch === ")" || ch === "]" || ch === "}") {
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

// Matches `keyword` at `start` when it ends on a token boundary, ASCII case-insensitively.
function matchesKeyword(text: string, start: number, keyword: string): boolean {
  const end = start + keyword.length;
  if (end > text.length) return false;
  if (asciiLowercase(text.slice(start, end)) !== keyword) return false;
  const next = text[end];
  return next === undefined || !isIdentChar(next);
}

// True for `name(` at the start of `text`, the shape of a query function token.
function startsWithFunction(text: string, name: string): boolean {
  if (text[name.length] !== "(") return false;
  return asciiLowercase(text.slice(0, name.length)) === name;
}

function hasBalancedParens(text: string): boolean {
  let depth = 0;
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(text, index);
      if (end < 0) return false;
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
      if (depth < 0) return false;
    }
    index++;
  }
  return depth === 0;
}

// Collapses whitespace outside strings and drops the ends, so serialization is stable.
function normalizeSelector(text: string): string {
  let out = "";
  let pendingSpace = false;
  let index = 0;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(text, index);
      const stop = end < 0 ? text.length : end;
      out += text.slice(index, stop);
      index = stop;
      pendingSpace = false;
      continue;
    }
    if (ch === "\\") {
      out += text.slice(index, index + 2);
      index += 2;
      pendingSpace = false;
      continue;
    }
    if (isCssWhitespace(ch)) {
      pendingSpace = out !== "";
      index++;
      continue;
    }
    if (pendingSpace) out += " ";
    pendingSpace = false;
    out += ch;
    index++;
  }
  return out;
}

// The ident written immediately before `end`, ASCII-lowercased; "" when there is none.
function identBefore(text: string, end: number): string {
  let start = end;
  while (start > 0 && isIdentChar(text[start - 1])) start--;
  return asciiLowercase(text.slice(start, end));
}

// ---------------------------------------------------------------------------
// Live list adapters

/** A live CSSRuleList over the caller's backing getter, so `instanceof` holds. */
export function createLiveCSSRuleList(getRules: () => readonly Idl.CSSRule[]): CSSRuleList {
  return createCSSRuleList(getRules);
}

/** A live StyleSheetList over the caller's backing getter, so `instanceof` holds. */
export function createLiveStyleSheetList(
  getSheets: () => readonly Idl.CSSStyleSheet[],
): StyleSheetList {
  return createStyleSheetList(getSheets);
}

// ---------------------------------------------------------------------------
// @scope

export interface ParsedScopePrelude {
  readonly start: string | null;
  readonly end: string | null;
}

interface ParenGroup {
  readonly inner: string;
  readonly end: number;
}

function parenGroupAt(text: string, open: number): ParenGroup | null {
  if (text[open] !== "(") return null;
  const close = matchingParenEnd(text, open);
  if (close < 0) return null;
  return { inner: text.slice(open + 1, close), end: close + 1 };
}

// Rejects pseudo-elements, empty comma branches, and `<>`/`>>` combinator typos.
function isStructurallyValidScopeSelector(selector: string): boolean {
  if (selector === "") return false;
  for (const part of splitTopLevelCommas(selector)) {
    if (part.trim() === "") return false;
  }
  let parenDepth = 0;
  let bracketDepth = 0;
  let lastSignificant = "";
  let index = 0;
  while (index < selector.length) {
    const ch = selector[index];
    if (ch === '"' || ch === "'") {
      const end = quotedEnd(selector, index);
      if (end < 0) return false;
      index = end;
      lastSignificant = '"';
      continue;
    }
    if (ch === "\\") {
      index += 2;
      lastSignificant = "x";
      continue;
    }
    if (ch === ":" && selector[index + 1] === ":") return false;
    if (ch === "<" && selector[index + 1] === ">") return false;
    if (ch === ">" && selector[index + 1] === ">") return false;
    if (ch === "(" && identBefore(selector, index) === "slotted") return false;
    if (ch === "(") parenDepth++;
    else if (ch === ")") {
      if (parenDepth === 0) return false;
      parenDepth--;
    } else if (ch === "[") bracketDepth++;
    else if (ch === "]") {
      if (bracketDepth === 0) return false;
      bracketDepth--;
    }
    lastSignificant = ch;
    index++;
  }
  if (parenDepth !== 0 || bracketDepth !== 0) return false;
  return !TRAILING_COMBINATOR.has(lastSignificant);
}

/**
 * Parses an `@scope` prelude: `[ ( <start> ) ]? [ to ( <end> ) ]?`. Returns null
 * for anything else, including empty parens, stray keywords, and pseudo-elements.
 */
export function parseScopePrelude(
  rawPrelude: string,
  validateSelector?: (selector: string) => boolean,
): ParsedScopePrelude | null {
  const text = stripCssComments(String(rawPrelude)).trim();
  if (text === "") return Object.freeze({ start: null, end: null });
  const validate = validateSelector ?? isStructurallyValidScopeSelector;
  let index = 0;
  let start: string | null = null;
  let end: string | null = null;
  const startGroup = parenGroupAt(text, index);
  if (startGroup !== null) {
    const selector = normalizeSelector(startGroup.inner);
    if (selector === "" || !validate(selector)) return null;
    start = selector;
    index = startGroup.end;
  }
  index = skipWhitespace(text, index);
  if (index < text.length) {
    if (!matchesKeyword(text, index, "to")) return null;
    const endGroup = parenGroupAt(text, skipWhitespace(text, index + 2));
    if (endGroup === null) return null;
    const selector = normalizeSelector(endGroup.inner);
    if (selector === "" || !validate(selector)) return null;
    end = selector;
    index = endGroup.end;
  }
  if (skipWhitespace(text, index) < text.length) return null;
  return Object.freeze({ start, end });
}

export interface CSSScopeRuleCompatInit {
  readonly start?: string | null;
  readonly end?: string | null;
  readonly cssRules?: readonly Idl.CSSRule[];
  readonly createRule?: ((ruleText: string) => Idl.CSSRule | null) | null;
  readonly onMutate?: (() => void) | null;
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

interface ScopeRuleState {
  readonly start: string | null;
  readonly end: string | null;
  readonly rules: Idl.CSSRule[];
  readonly createRule: ((ruleText: string) => Idl.CSSRule | null) | null;
  readonly onMutate: (() => void) | null;
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
  list: CSSRuleList | null;
}

const scopeRuleStates = new WeakMap<object, ScopeRuleState>();

function scopeRuleStateOf(self: object): ScopeRuleState {
  const state = scopeRuleStates.get(self);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

// `{\n}` for an empty block, else one child serialization per line.
function serializeChildBlock(rules: readonly Idl.CSSRule[]): string {
  if (rules.length === 0) return " {\n}";
  return " {\n  " + rules.map((rule) => rule.cssText).join("\n  ") + "\n}";
}

function cssRuleError(message: string, name: string): DOMException {
  return new DOMException(message, name);
}

/** The `CSSScopeRule` interface object; `CSSScopeRuleCls` itself is not constructible. */
export class CSSScopeRuleCls {
  constructor() {
    throw new TypeError("Illegal constructor");
  }
  get type(): number {
    scopeRuleStateOf(this);
    return 0;
  }
  get start(): string | null {
    return scopeRuleStateOf(this).start;
  }
  get end(): string | null {
    return scopeRuleStateOf(this).end;
  }
  get cssRules(): CSSRuleList {
    const state = scopeRuleStateOf(this);
    state.list ??= createLiveCSSRuleList(() => state.rules);
    return state.list;
  }
  get parentRule(): Idl.CSSRule | null {
    return scopeRuleStateOf(this).parentRule;
  }
  get parentStyleSheet(): Idl.CSSStyleSheet | null {
    return scopeRuleStateOf(this).parentStyleSheet;
  }
  get cssText(): string {
    const state = scopeRuleStateOf(this);
    const start = state.start === null ? "" : ` (${state.start})`;
    const end = state.end === null ? "" : ` to (${state.end})`;
    return `@scope${start}${end}${serializeChildBlock(state.rules)}`;
  }
  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_value: string) {}
  insertRule(ruleText: string, index?: number): number {
    const state = scopeRuleStateOf(this);
    const create = state.createRule;
    if (create === null) throw cssRuleError("Failed to parse CSS rule", "SyntaxError");
    const rule = create(String(ruleText));
    if (rule === null) throw cssRuleError("Failed to parse CSS rule", "SyntaxError");
    const position = index === undefined ? 0 : Number(index) >>> 0;
    if (position > state.rules.length) {
      throw cssRuleError("Index out of bounds", "IndexSizeError");
    }
    state.rules.splice(position, 0, rule);
    if (state.onMutate) state.onMutate();
    return position;
  }
  deleteRule(index: number): void {
    const state = scopeRuleStateOf(this);
    const position = Number(index) >>> 0;
    if (position >= state.rules.length) {
      throw cssRuleError("Index out of bounds", "IndexSizeError");
    }
    state.rules.splice(position, 1);
    if (state.onMutate) state.onMutate();
  }
}

/** Builds a `@scope` rule over the given start and end selectors. */
export function createCSSScopeRule(init: CSSScopeRuleCompatInit = {}): CSSScopeRuleCls {
  const rule = Object.create(CSSScopeRuleCls.prototype) as CSSScopeRuleCls;
  scopeRuleStates.set(rule, {
    start: init.start ?? null,
    end: init.end ?? null,
    rules: init.cssRules ? [...init.cssRules] : [],
    createRule: init.createRule ?? null,
    onMutate: init.onMutate ?? null,
    parentRule: init.parentRule ?? null,
    parentStyleSheet: init.parentStyleSheet ?? null,
    list: null,
  });
  return rule;
}

// ---------------------------------------------------------------------------
// CSS nesting declarations

export interface CSSNestedDeclarationsCompatInit {
  readonly style: Idl.CSSStyleDeclaration;
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

interface NestedDeclarationsState {
  readonly style: Idl.CSSStyleDeclaration;
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
}

const nestedDeclarationsStates = new WeakMap<object, NestedDeclarationsState>();

function nestedDeclarationsStateOf(self: object): NestedDeclarationsState {
  const state = nestedDeclarationsStates.get(self);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

/** The `CSSNestedDeclarations` interface object; not constructible. */
export class CSSNestedDeclarationsCls {
  constructor() {
    throw new TypeError("Illegal constructor");
  }
  get type(): number {
    nestedDeclarationsStateOf(this);
    return 0;
  }
  get style(): Idl.CSSStyleDeclaration {
    return nestedDeclarationsStateOf(this).style;
  }
  // [PutForwards=cssText]: a page assigns a string, which replaces the block.
  set style(value: Idl.CSSStyleDeclaration | string) {
    nestedDeclarationsStateOf(this).style.cssText = String(value ?? "");
  }
  get parentRule(): Idl.CSSRule | null {
    return nestedDeclarationsStateOf(this).parentRule;
  }
  get parentStyleSheet(): Idl.CSSStyleSheet | null {
    return nestedDeclarationsStateOf(this).parentStyleSheet;
  }
  get cssText(): string {
    return nestedDeclarationsStateOf(this).style.cssText;
  }
  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_value: string) {}
}

/** Builds a `CSSNestedDeclarations` rule over an existing declaration block. */
export function createCSSNestedDeclarations(
  init: CSSNestedDeclarationsCompatInit,
): CSSNestedDeclarationsCls {
  const rule = Object.create(CSSNestedDeclarationsCls.prototype) as CSSNestedDeclarationsCls;
  nestedDeclarationsStates.set(rule, {
    style: init.style,
    parentRule: init.parentRule ?? null,
    parentStyleSheet: init.parentStyleSheet ?? null,
  });
  return rule;
}

// ---------------------------------------------------------------------------
// @starting-style

/** True when the prelude is empty once comments and whitespace are removed. */
export function parseStartingStylePrelude(rawPrelude: string): boolean {
  return stripCssComments(String(rawPrelude)).trim() === "";
}

export interface CSSStartingStyleRuleCompatInit {
  readonly cssRules?: readonly Idl.CSSRule[];
  readonly createRule?: ((ruleText: string) => Idl.CSSRule | null) | null;
  readonly onMutate?: (() => void) | null;
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

interface StartingStyleRuleState {
  readonly rules: Idl.CSSRule[];
  readonly createRule: ((ruleText: string) => Idl.CSSRule | null) | null;
  readonly onMutate: (() => void) | null;
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
  list: CSSRuleList | null;
}

const startingStyleRuleStates = new WeakMap<object, StartingStyleRuleState>();

function startingStyleRuleStateOf(self: object): StartingStyleRuleState {
  const state = startingStyleRuleStates.get(self);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

/** The `CSSStartingStyleRule` interface object; not constructible. */
export class CSSStartingStyleRuleCls {
  constructor() {
    throw new TypeError("Illegal constructor");
  }
  get type(): number {
    startingStyleRuleStateOf(this);
    return 0;
  }
  get cssRules(): CSSRuleList {
    const state = startingStyleRuleStateOf(this);
    state.list ??= createLiveCSSRuleList(() => state.rules);
    return state.list;
  }
  get parentRule(): Idl.CSSRule | null {
    return startingStyleRuleStateOf(this).parentRule;
  }
  get parentStyleSheet(): Idl.CSSStyleSheet | null {
    return startingStyleRuleStateOf(this).parentStyleSheet;
  }
  get cssText(): string {
    return `@starting-style${serializeChildBlock(startingStyleRuleStateOf(this).rules)}`;
  }
  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_value: string) {}
  insertRule(ruleText: string, index?: number): number {
    const state = startingStyleRuleStateOf(this);
    const create = state.createRule;
    if (create === null) throw cssRuleError("Failed to parse CSS rule", "SyntaxError");
    const rule = create(String(ruleText));
    if (rule === null) throw cssRuleError("Failed to parse CSS rule", "SyntaxError");
    const position = index === undefined ? 0 : Number(index) >>> 0;
    if (position > state.rules.length) {
      throw cssRuleError("Index out of bounds", "IndexSizeError");
    }
    state.rules.splice(position, 0, rule);
    if (state.onMutate) state.onMutate();
    return position;
  }
  deleteRule(index: number): void {
    const state = startingStyleRuleStateOf(this);
    const position = Number(index) >>> 0;
    if (position >= state.rules.length) {
      throw cssRuleError("Index out of bounds", "IndexSizeError");
    }
    state.rules.splice(position, 1);
    if (state.onMutate) state.onMutate();
  }
}

/** Builds an `@starting-style` grouping rule. */
export function createCSSStartingStyleRule(
  init: CSSStartingStyleRuleCompatInit = {},
): CSSStartingStyleRuleCls {
  const rule = Object.create(CSSStartingStyleRuleCls.prototype) as CSSStartingStyleRuleCls;
  startingStyleRuleStates.set(rule, {
    rules: init.cssRules ? [...init.cssRules] : [],
    createRule: init.createRule ?? null,
    onMutate: init.onMutate ?? null,
    parentRule: init.parentRule ?? null,
    parentStyleSheet: init.parentStyleSheet ?? null,
    list: null,
  });
  return rule;
}

// ---------------------------------------------------------------------------
// @layer

/** True for a `<layer-name>`: dot-separated CSS idents, none a CSS-wide keyword. */
export function isValidLayerName(name: string): boolean {
  const text = name.trim();
  if (text === "") return false;
  for (const segment of text.split(".")) {
    if (!IDENT_TOKEN.test(segment)) return false;
    if (CSS_WIDE_KEYWORDS.has(asciiLowercase(segment))) return false;
  }
  return true;
}

/** Parses an `@layer` block prelude: "" (anonymous) or one layer name, else null. */
export function parseLayerBlockPrelude(rawPrelude: string): string | null {
  const text = stripCssComments(String(rawPrelude)).trim();
  if (text === "") return "";
  return isValidLayerName(text) ? text : null;
}

/** Parses an `@layer` statement prelude into its frozen name list, or null. */
export function parseLayerStatementPrelude(rawPrelude: string): readonly string[] | null {
  const text = stripCssComments(String(rawPrelude)).trim().replace(/;\s*$/, "").trim();
  if (text === "") return null;
  const parts = splitTopLevelCommas(text);
  if (parts.length > MAX_LAYER_NAMES) return null;
  const names: string[] = [];
  for (const part of parts) {
    const name = part.trim();
    if (!isValidLayerName(name)) return null;
    names.push(name);
  }
  return Object.freeze(names);
}

// ---------------------------------------------------------------------------
// @container

export interface ParsedContainerCondition {
  readonly name: string;
  readonly query: string;
}

export interface ParsedContainerPrelude {
  readonly conditionText: string;
  readonly containerName: string;
  readonly containerQuery: string;
  readonly conditions: readonly ParsedContainerCondition[];
}

// True for a query-in-parens, a style()/scroll-state()/anchored() query, or a `not` of one.
function startsWithContainerQuery(text: string): boolean {
  if (text.startsWith("(")) return true;
  if (
    startsWithFunction(text, "style") ||
    startsWithFunction(text, "scroll-state") ||
    startsWithFunction(text, "anchored")
  ) {
    return true;
  }
  if (!matchesKeyword(text, 0, "not")) return false;
  const rest = text.slice(3).trim();
  if (rest.startsWith("(")) return true;
  return (
    startsWithFunction(rest, "style") ||
    startsWithFunction(rest, "scroll-state") ||
    startsWithFunction(rest, "anchored")
  );
}

function isContainerQuery(text: string): boolean {
  return startsWithContainerQuery(text) && hasBalancedParens(text);
}

function conditionTextOf(condition: ParsedContainerCondition): string {
  if (condition.name === "") return condition.query;
  return `${condition.name} ${condition.query}`;
}

// One comma branch: either a bare query, or a container name and an optional query.
function parseContainerBranch(branch: string): ParsedContainerCondition | null {
  if (branch === "") return null;
  if (isContainerQuery(branch)) return Object.freeze({ name: "", query: branch });
  let end = 0;
  while (end < branch.length && isIdentChar(branch[end])) end++;
  const name = branch.slice(0, end);
  if (!IDENT_TOKEN.test(name)) return null;
  if (FORBIDDEN_CONTAINER_NAMES.has(asciiLowercase(name))) return null;
  const rest = branch.slice(end);
  const query = rest.trim();
  if (query === "") return Object.freeze({ name, query: "" });
  // `name(` is a function token, not a name followed by a query.
  if (!isCssWhitespace(rest[0])) return null;
  if (!isContainerQuery(query)) return null;
  return Object.freeze({ name, query });
}

/** Parses an `@container` prelude into its per-condition names and queries. */
export function parseContainerPrelude(rawPrelude: string): ParsedContainerPrelude | null {
  const text = stripCssComments(String(rawPrelude)).trim();
  if (text === "") return null;
  const branches = splitTopLevelCommas(text);
  if (branches.length > MAX_CONTAINER_CONDITIONS) return null;
  const conditions: ParsedContainerCondition[] = [];
  for (const branch of branches) {
    const condition = parseContainerBranch(branch.trim());
    if (condition === null) return null;
    conditions.push(condition);
  }
  const [first] = conditions;
  return Object.freeze({
    conditionText: conditions.map(conditionTextOf).join(", "),
    containerName: first.name,
    containerQuery: first.query,
    conditions: Object.freeze(conditions),
  });
}

// ---------------------------------------------------------------------------
// Interface wiring

/** The interface objects the modern rules must inherit from. */
export interface ModernCssRuleParentInterfaces {
  readonly CSSRule: { readonly prototype: object };
  readonly CSSGroupingRule: { readonly prototype: object };
}

function linkParent(
  child: { readonly prototype: object },
  parent: { readonly prototype: object },
): void {
  if (Object.getPrototypeOf(child) !== parent) Object.setPrototypeOf(child, parent);
  if (Object.getPrototypeOf(child.prototype) !== parent.prototype) {
    Object.setPrototypeOf(child.prototype, parent.prototype);
  }
}

/**
 * Points the modern rule interfaces at the collection's `CSSRule` and
 * `CSSGroupingRule`, so `instanceof` holds for their instances.
 */
export function linkModernCssRuleParents(parents: ModernCssRuleParentInterfaces): void {
  linkParent(CSSScopeRuleCls, parents.CSSGroupingRule);
  linkParent(CSSStartingStyleRuleCls, parents.CSSGroupingRule);
  linkParent(CSSNestedDeclarationsCls, parents.CSSRule);
}

finalizeInterface(CSSScopeRuleCls, {
  name: "CSSScopeRule",
  length: 0,
  brandOps: true,
  brandAttrs: true,
});
finalizeInterface(CSSNestedDeclarationsCls, {
  name: "CSSNestedDeclarations",
  length: 0,
  brandAttrs: true,
});
finalizeInterface(CSSStartingStyleRuleCls, {
  name: "CSSStartingStyleRule",
  length: 0,
  brandOps: true,
  brandAttrs: true,
});

/** The interfaces `globals.ts` publishes for the modern CSS rules. */
export const MODERN_CSSOM_RULE_INTERFACES = {
  CSSScopeRule: CSSScopeRuleCls,
  CSSNestedDeclarations: CSSNestedDeclarationsCls,
  CSSStartingStyleRule: CSSStartingStyleRuleCls,
} as const;
