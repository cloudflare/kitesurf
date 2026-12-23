// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSOM compatibility helpers: CSS.supports, MediaList parsing, and StyleSheet
// reflection. Stateless, so untrusted input cannot grow a cache.

import {
  conditionAnd,
  conditionNot,
  conditionOr,
  cssTokenEnd,
  escapeIdentifier,
  lookupTable,
  normalizeMediaQueryList,
  parseCssConditionText,
  serializeMediaQuery,
  splitTopLevelCommas,
  topLevelIndexOf,
  trimCssWhitespace,
  type CssConditionHooks,
  type CssConditionResult,
} from "./cssom-rules.js";
import { toDOMString } from "./webidl-binding.js";

const MAX_SUPPORTS_LENGTH = 32768;
const MAX_SUPPORTS_DEPTH = 64;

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

export interface DeclarationValueScan {
  readonly balanced: boolean;
  readonly topLevelSemicolon: boolean;
  readonly lastTopLevelBang: number;
}

// One linear pass over a `<declaration-value>`: bracket balance, top-level `;`,
// and the last top-level `!` (the `!important` candidate).
export function scanDeclarationValue(value: string): DeclarationValueScan {
  const open: string[] = [];
  let topLevelSemicolon = false;
  let lastTopLevelBang = -1;
  let index = 0;
  while (index < value.length) {
    const end = cssTokenEnd(value, index);
    if (end < 0) return { balanced: false, topLevelSemicolon, lastTopLevelBang };
    if (end !== index) {
      index = end;
      continue;
    }
    const ch = value[index];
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

type SupportsResult = CssConditionResult;

const SUPPORTS_FUNCTIONS: Readonly<
  Record<string, (callbacks: CssSupportsCallbacks, argument: string) => SupportsResult>
> = {
  selector: (callbacks, argument) => callbacks.isSelectorSupported?.(argument) ?? "unknown",
  "font-tech": (callbacks, argument) => callbacks.isFontTechSupported?.(argument) ?? "unknown",
  "font-format": (callbacks, argument) => callbacks.isFontFormatSupported?.(argument) ?? "unknown",
};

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

// An unknown function token, or a non-declaration in parens, is "unknown", which
// propagates through and/or/not rather than counting as false.
function supportsHooks(callbacks: CssSupportsCallbacks): CssConditionHooks<SupportsResult> {
  return {
    depthLimit: MAX_SUPPORTS_DEPTH,
    leaf: (inner) => parseSupportsDeclaration(inner, callbacks) ?? "unknown",
    fn: (name, argument) => {
      const evaluate = lookupTable(SUPPORTS_FUNCTIONS, name);
      return evaluate ? evaluate(callbacks, trimCssWhitespace(argument)) : "unknown";
    },
    not: conditionNot,
    and: conditionAnd,
    or: conditionOr,
  };
}

function supportsCondition(conditionText: string, callbacks: CssSupportsCallbacks): boolean {
  if (conditionText.length > MAX_SUPPORTS_LENGTH) return false;
  const text = trimCssWhitespace(conditionText);
  if (text === "") return false;
  const parsed = parseCssConditionText(text, supportsHooks(callbacks));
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
      return supportsDeclaration(toDOMString(property), toDOMString(value), callbacks);
    }
    return supportsCondition(toDOMString(property), callbacks);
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

/** CSSOM "parse a media query list": serialized queries, invalid ones as `not all`. */
function parseMediaListText(text: unknown): string[] {
  const source = text == null ? "" : toDOMString(text);
  return normalizeMediaQueryList(source);
}

/**
 * CSSOM "parse a media query": one serialized query, or null for an empty value
 * or a comma list, which `appendMedium`/`deleteMedium` must not act on.
 */
function parseMediaListSingleQuery(medium: unknown): string | null {
  const source = trimCssWhitespace(toDOMString(medium));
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
      `Failed to execute 'deleteMedium' on 'MediaList': '${toDOMString(medium)}' is not in the media list.`,
      "NotFoundError",
    );
  }
  for (let index = media.length - 1; index >= 0; index--) {
    if (media[index] === parsed) media.splice(index, 1);
  }
  return true;
}

// --- StyleSheet and HTMLStyleElement ---------------------------------------

interface StyleSheetCompatOptions {
  readonly styleElementPrototype?: object;
  readonly styleSheetPrototype?: object;
}

/** CSSOM: a sheet's title is null when the owner has no title or an empty one. */
function resolveStyleSheetTitle(owner: object | null): string | null {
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
      return resolveStyleSheetTitle(this.ownerNode ?? null);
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

function patchStyleSheetProperties(options: StyleSheetCompatOptions): void {
  if (options.styleElementPrototype) {
    installStyleElementDisabledAccessor(options.styleElementPrototype);
  }
  if (options.styleSheetPrototype) installStyleSheetTitleAccessor(options.styleSheetPrototype);
}

export {
  appendMediaListMedium,
  createCssSupports,
  deleteMediaListMedium,
  escapeIdentifier as cssEscape,
  installCssNamespace,
  parseMediaListText,
  patchStyleSheetProperties,
};
