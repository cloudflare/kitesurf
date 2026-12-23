// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The modern CSSOM rules: the @scope, @starting-style, @layer and @container
// prelude parsers and the CSSRule interfaces they build. Per-rule state lives in
// WeakMaps, so untrusted stylesheets cannot grow unbounded caches.

import type * as Idl from "./idl/types.generated.js";
import {
  collapseCssWhitespace,
  hasBalancedParens,
  identBefore,
  isCssIdentCode,
  isCssWhitespaceCode,
  matchesKeyword,
  matchingParenEnd,
  skipCssToken,
  skipCssWhitespace,
  splitTopLevelCommas,
  startsWithFunction,
  stripCssComments,
  trimCssWhitespace,
} from "./cssom-rules.js";
import { asciiLowercase } from "./util/strings.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

const INTERNAL_CONSTRUCT = Symbol("kitesurfCssomListInternalConstruct");

// ---------------------------------------------------------------------------
// Live lists

interface IndexedListSource {
  readonly length: () => number;
  readonly item: (index: number) => unknown;
}

// Canonical array indices only: "01" and "-1" are ordinary property names.
function arrayIndex(prop: PropertyKey): number | null {
  if (typeof prop !== "string") return null;
  const parsed = Number(prop);
  if (!Number.isInteger(parsed) || parsed < 0 || String(parsed) !== prop) return null;
  return parsed;
}

// The live indexed surface of CSSRuleList and StyleSheetList, read from the backing getter
// on every access so mutations are visible without copying.
function makeIndexedListProxy<T extends object>(target: T, source: IndexedListSource): T {
  return new Proxy(target, {
    get(listTarget, prop, receiver) {
      const index = arrayIndex(prop);
      if (index !== null) return index < source.length() ? source.item(index) : undefined;
      return Reflect.get(listTarget, prop, receiver);
    },
    has(listTarget, prop) {
      const index = arrayIndex(prop);
      if (index !== null) return index < source.length();
      return Reflect.has(listTarget, prop);
    },
    ownKeys(listTarget) {
      const keys: Array<string | symbol> = [];
      const count = source.length();
      for (let index = 0; index < count; index++) keys.push(String(index));
      for (const key of Reflect.ownKeys(listTarget)) keys.push(key);
      return keys;
    },
    getOwnPropertyDescriptor(listTarget, prop) {
      const index = arrayIndex(prop);
      if (index === null) return Reflect.getOwnPropertyDescriptor(listTarget, prop);
      if (index >= source.length()) return undefined;
      return {
        value: source.item(index),
        writable: false,
        enumerable: true,
        configurable: true,
      };
    },
    set(listTarget, prop, value, receiver) {
      if (arrayIndex(prop) !== null || prop === "length") return false;
      return Reflect.set(listTarget, prop, value, receiver);
    },
    defineProperty(listTarget, prop, descriptor) {
      if (arrayIndex(prop) !== null || prop === "length") return false;
      return Reflect.defineProperty(listTarget, prop, descriptor);
    },
    deleteProperty(listTarget, prop) {
      if (arrayIndex(prop) !== null || prop === "length") return false;
      return Reflect.deleteProperty(listTarget, prop);
    },
  });
}

// A fixed array, or a getter for a list that changes (a sheet's live cssRules).
type ListSource<T extends object> = readonly T[] | (() => readonly T[]);

// The reader a constructor was handed: the shim's internal token plus a getter,
// or a backing array or getter a caller passed directly.
function listReaderFrom<T extends object>(
  source: ListSource<T> | symbol,
  read: (() => readonly T[]) | undefined,
): () => readonly T[] {
  if (typeof source !== "symbol") {
    return typeof source === "function" ? source : () => source;
  }
  if (source !== INTERNAL_CONSTRUCT || typeof read !== "function") {
    throw new TypeError("Illegal constructor");
  }
  return read;
}

function storedListReader<T>(
  readers: WeakMap<object, () => readonly T[]>,
  self: object,
): () => readonly T[] {
  const read = readers.get(self);
  if (!read) throw new TypeError("Illegal invocation");
  return read;
}

function listItemAt<T>(items: readonly T[], index: number): T | null {
  const position = Number(index) >>> 0;
  return position < items.length ? items[position] : null;
}

// Both list interfaces are constructible here for the shim's own wiring; the global
// objects still reject `new CSSRuleList()` with no argument, which is what the IDL
// requires of a page.
function installIndexedList<T extends object, E extends object>(
  self: T,
  read: () => readonly E[],
  readers: WeakMap<object, () => readonly E[]>,
): T {
  readers.set(self, read);
  const proxy = makeIndexedListProxy(self, {
    length: () => read().length,
    item: (index: number) => read()[index],
  });
  readers.set(proxy, read);
  return proxy;
}

const ruleListReaders = new WeakMap<object, () => readonly Idl.CSSRule[]>();

class CSSRuleList implements Idl.CSSRuleList {
  readonly [index: number]: Idl.CSSRule | null;

  constructor(source: ListSource<Idl.CSSRule> | symbol, getRules?: () => readonly Idl.CSSRule[]) {
    if (arguments.length === 0) throw new TypeError("Illegal constructor");
    return installIndexedList(this, listReaderFrom(source, getRules), ruleListReaders);
  }

  get length(): number {
    return storedListReader(ruleListReaders, this)().length;
  }

  item(index: number): Idl.CSSRule | null {
    return listItemAt(storedListReader(ruleListReaders, this)(), index);
  }

  *[Symbol.iterator](): IterableIterator<Idl.CSSRule> {
    yield* storedListReader(ruleListReaders, this)();
  }
}

const sheetListReaders = new WeakMap<object, () => readonly Idl.CSSStyleSheet[]>();

class StyleSheetList implements Idl.StyleSheetList {
  readonly [index: number]: Idl.CSSStyleSheet | null;

  constructor(
    source: ListSource<Idl.CSSStyleSheet> | symbol,
    getSheets?: () => readonly Idl.CSSStyleSheet[],
  ) {
    if (arguments.length === 0) throw new TypeError("Illegal constructor");
    return installIndexedList(this, listReaderFrom(source, getSheets), sheetListReaders);
  }

  get length(): number {
    return storedListReader(sheetListReaders, this)().length;
  }

  item(index: number): Idl.CSSStyleSheet | null {
    return listItemAt(storedListReader(sheetListReaders, this)(), index);
  }

  *[Symbol.iterator](): IterableIterator<Idl.CSSStyleSheet> {
    yield* storedListReader(sheetListReaders, this)();
  }
}

/** Builds a CSSRuleList over a live rule getter. */
function createCSSRuleList(getRules: () => readonly Idl.CSSRule[]): CSSRuleList {
  return new CSSRuleList(INTERNAL_CONSTRUCT, getRules);
}

/** Builds a StyleSheetList over a live stylesheet getter. */
function createStyleSheetList(getSheets: () => readonly Idl.CSSStyleSheet[]): StyleSheetList {
  return new StyleSheetList(INTERNAL_CONSTRUCT, getSheets);
}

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

// Rejects pseudo-elements, empty comma branches, unbalanced brackets, and `<>`/`>>`
// combinator typos.
function isStructurallyValidScopeSelector(selector: string): boolean {
  if (selector === "" || !hasBalancedParens(selector)) return false;
  for (const part of splitTopLevelCommas(selector)) {
    if (part === "") return false;
  }
  let bracketDepth = 0;
  let lastSignificant = "";
  let index = 0;
  while (index < selector.length) {
    const skipped = skipCssToken(selector, index);
    if (skipped !== index) {
      index = skipped;
      lastSignificant = "x";
      continue;
    }
    const ch = selector[index];
    if (ch === ":" && selector[index + 1] === ":") return false;
    if ((ch === "<" || ch === ">") && selector[index + 1] === ">") return false;
    if (ch === "(" && identBefore(selector, index) === "slotted") return false;
    if (ch === "[") bracketDepth++;
    else if (ch === "]") {
      if (bracketDepth === 0) return false;
      bracketDepth--;
    }
    lastSignificant = ch;
    index++;
  }
  return bracketDepth === 0 && !TRAILING_COMBINATOR.has(lastSignificant);
}

/**
 * Parses an `@scope` prelude: `[ ( <start> ) ]? [ to ( <end> ) ]?`. Returns null
 * for anything else, including empty parens, stray keywords, and pseudo-elements.
 */
export function parseScopePrelude(
  rawPrelude: string,
  validateSelector?: (selector: string) => boolean,
): ParsedScopePrelude | null {
  const text = trimCssWhitespace(stripCssComments(String(rawPrelude)));
  if (text === "") return Object.freeze({ start: null, end: null });
  const validate = validateSelector ?? isStructurallyValidScopeSelector;
  let index = 0;
  let start: string | null = null;
  let end: string | null = null;
  const startGroup = parenGroupAt(text, index);
  if (startGroup !== null) {
    const selector = collapseCssWhitespace(startGroup.inner);
    if (selector === "" || !validate(selector)) return null;
    start = selector;
    index = startGroup.end;
  }
  index = skipCssWhitespace(text, index);
  if (index < text.length) {
    if (!matchesKeyword(text, index, "to")) return null;
    const endGroup = parenGroupAt(text, skipCssWhitespace(text, index + 2));
    if (endGroup === null) return null;
    const selector = collapseCssWhitespace(endGroup.inner);
    if (selector === "" || !validate(selector)) return null;
    end = selector;
    index = endGroup.end;
  }
  if (skipCssWhitespace(text, index) < text.length) return null;
  return Object.freeze({ start, end });
}

// ---------------------------------------------------------------------------
// Grouping rules

interface GroupingRuleState {
  readonly rules: Idl.CSSRule[];
  readonly createRule: ((ruleText: string) => Idl.CSSRule | null) | null;
  readonly onMutate: (() => void) | null;
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
  list: CSSRuleList | null;
}

function cssRuleError(message: string, name: string): DOMException {
  return new DOMException(message, name);
}

// `{\n}` for an empty block, else one child serialization per line.
function serializeChildBlock(rules: readonly Idl.CSSRule[]): string {
  if (rules.length === 0) return " {\n}";
  return " {\n  " + rules.map((rule) => rule.cssText).join("\n  ") + "\n}";
}

function groupingRulesOf(state: GroupingRuleState): CSSRuleList {
  state.list ??= createCSSRuleList(() => state.rules);
  return state.list;
}

// CSSOM parses the rule text before it checks the index, so a bad rule reports SyntaxError.
function parseChildRule(state: GroupingRuleState, ruleText: string): Idl.CSSRule {
  const rule = state.createRule ? state.createRule(ruleText) : null;
  if (rule === null) throw cssRuleError("Failed to parse CSS rule", "SyntaxError");
  return rule;
}

function insertGroupingRule(
  state: GroupingRuleState,
  ruleText: string,
  index: number | undefined,
): number {
  const rule = parseChildRule(state, String(ruleText));
  const position = index === undefined ? 0 : Number(index) >>> 0;
  if (position > state.rules.length) {
    throw cssRuleError("Index out of bounds", "IndexSizeError");
  }
  state.rules.splice(position, 0, rule);
  if (state.onMutate) state.onMutate();
  return position;
}

function deleteGroupingRule(state: GroupingRuleState, index: number): void {
  const position = Number(index) >>> 0;
  if (position >= state.rules.length) {
    throw cssRuleError("Index out of bounds", "IndexSizeError");
  }
  state.rules.splice(position, 1);
  if (state.onMutate) state.onMutate();
}

// ---------------------------------------------------------------------------
// @scope rule

export interface CSSScopeRuleCompatInit {
  readonly start?: string | null;
  readonly end?: string | null;
  readonly cssRules?: readonly Idl.CSSRule[];
  readonly createRule?: ((ruleText: string) => Idl.CSSRule | null) | null;
  readonly onMutate?: (() => void) | null;
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

interface ScopeRuleState extends GroupingRuleState {
  readonly start: string | null;
  readonly end: string | null;
}

const scopeRuleStates = new WeakMap<object, ScopeRuleState>();

function scopeRuleStateOf(self: object): ScopeRuleState {
  const state = scopeRuleStates.get(self);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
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
    return groupingRulesOf(scopeRuleStateOf(this));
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
    return insertGroupingRule(scopeRuleStateOf(this), ruleText, index);
  }
  deleteRule(index: number): void {
    deleteGroupingRule(scopeRuleStateOf(this), index);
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
  return trimCssWhitespace(stripCssComments(String(rawPrelude))) === "";
}

export interface CSSStartingStyleRuleCompatInit {
  readonly cssRules?: readonly Idl.CSSRule[];
  readonly createRule?: ((ruleText: string) => Idl.CSSRule | null) | null;
  readonly onMutate?: (() => void) | null;
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

const startingStyleRuleStates = new WeakMap<object, GroupingRuleState>();

function startingStyleRuleStateOf(self: object): GroupingRuleState {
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
    return groupingRulesOf(startingStyleRuleStateOf(this));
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
    return insertGroupingRule(startingStyleRuleStateOf(this), ruleText, index);
  }
  deleteRule(index: number): void {
    deleteGroupingRule(startingStyleRuleStateOf(this), index);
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
  const text = trimCssWhitespace(name);
  if (text === "") return false;
  return text
    .split(".")
    .every(
      (segment) => IDENT_TOKEN.test(segment) && !CSS_WIDE_KEYWORDS.has(asciiLowercase(segment)),
    );
}

/** Parses an `@layer` block prelude: "" (anonymous) or one layer name, else null. */
export function parseLayerBlockPrelude(rawPrelude: string): string | null {
  const text = trimCssWhitespace(stripCssComments(String(rawPrelude)));
  if (text === "") return "";
  return isValidLayerName(text) ? text : null;
}

/** Parses an `@layer` statement prelude into its frozen name list, or null. */
export function parseLayerStatementPrelude(rawPrelude: string): readonly string[] | null {
  const text = trimCssWhitespace(
    trimCssWhitespace(stripCssComments(String(rawPrelude))).replace(/;\s*$/, ""),
  );
  if (text === "") return null;
  const parts = splitTopLevelCommas(text);
  if (parts.length > MAX_LAYER_NAMES) return null;
  if (!parts.every(isValidLayerName)) return null;
  return Object.freeze(parts);
}

// ---------------------------------------------------------------------------
// @container

interface ParsedContainerCondition {
  readonly name: string;
  readonly query: string;
}

export interface ParsedContainerPrelude {
  readonly containerName: string;
  readonly containerQuery: string;
}

const CONTAINER_QUERY_FUNCTIONS = ["style", "scroll-state", "anchored"];

// A container query is a query-in-parens or one of the query functions.
function isContainerQueryStart(text: string): boolean {
  if (text.startsWith("(")) return true;
  return CONTAINER_QUERY_FUNCTIONS.some((name) => startsWithFunction(text, name));
}

// True for a query-in-parens, a style()/scroll-state()/anchored() query, or a `not` of one.
function startsWithContainerQuery(text: string): boolean {
  if (isContainerQueryStart(text)) return true;
  return matchesKeyword(text, 0, "not") && isContainerQueryStart(trimCssWhitespace(text.slice(3)));
}

function isContainerQuery(text: string): boolean {
  return startsWithContainerQuery(text) && hasBalancedParens(text);
}

// One comma branch: either a bare query, or a container name and an optional query.
function parseContainerBranch(branch: string): ParsedContainerCondition | null {
  if (branch === "") return null;
  if (isContainerQuery(branch)) return Object.freeze({ name: "", query: branch });
  let end = 0;
  while (end < branch.length && isCssIdentCode(branch.charCodeAt(end))) end++;
  const name = branch.slice(0, end);
  if (!IDENT_TOKEN.test(name)) return null;
  if (FORBIDDEN_CONTAINER_NAMES.has(asciiLowercase(name))) return null;
  const rest = branch.slice(end);
  const query = trimCssWhitespace(rest);
  if (query === "") return Object.freeze({ name, query: "" });
  // `name(` is a function token, not a name followed by a query.
  if (!isCssWhitespaceCode(rest.charCodeAt(0))) return null;
  if (!isContainerQuery(query)) return null;
  return Object.freeze({ name, query });
}

/**
 * Parses an `@container` prelude. Every comma branch must be valid; the first one
 * supplies the rule's container name and query.
 */
export function parseContainerPrelude(rawPrelude: string): ParsedContainerPrelude | null {
  const text = trimCssWhitespace(stripCssComments(String(rawPrelude)));
  if (text === "") return null;
  const branches = splitTopLevelCommas(text);
  if (branches.length > MAX_CONTAINER_CONDITIONS) return null;
  const conditions = branches.map(parseContainerBranch);
  const first = conditions[0];
  if (first === null) return null;
  if (conditions.includes(null)) return null;
  return Object.freeze({ containerName: first.name, containerQuery: first.query });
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
for (const [name, ctor] of [
  ["CSSRuleList", CSSRuleList],
  ["StyleSheetList", StyleSheetList],
] as const) {
  finalizeInterface(ctor, idlInterfaceMeta(name, { brandOps: true, brandAttrs: true }));
}

/** The interfaces `globals.ts` publishes for the modern CSS rules. */
export const MODERN_CSSOM_RULE_INTERFACES = {
  CSSScopeRule: CSSScopeRuleCls,
  CSSNestedDeclarations: CSSNestedDeclarationsCls,
  CSSStartingStyleRule: CSSStartingStyleRuleCls,
} as const;

export {
  CSSRuleList,
  StyleSheetList,
  createCSSRuleList,
  createStyleSheetList,
  createCSSRuleList as createLiveCSSRuleList,
  createStyleSheetList as createLiveStyleSheetList,
};
