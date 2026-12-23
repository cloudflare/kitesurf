// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The CSS Properties & Values API: CSS.registerProperty and the @property CSSOM rule.

import type * as Idl from "./idl/types.generated.js";
import { cssEscape } from "./cssom-compat.js";
import { cssStringEnd, serializeCssString, trimCssWhitespace } from "./cssom-rules.js";
import { asciiLowercase, parseDeclarationText, splitDeclarations } from "./util/strings.js";
import { finalizeInterface } from "./webidl.js";
import { toDOMString } from "./webidl-binding.js";

export const MAX_REGISTERED_PROPERTIES = 4096;

const INTERNAL_CONSTRUCT = Symbol("ks-property-registration-internal");

export const WIDE_KEYWORDS: ReadonlySet<string> = new Set([
  "initial",
  "inherit",
  "unset",
  "revert",
  "revert-layer",
  "default",
]);

const SUPPORTED_SYNTAX_TYPES: ReadonlySet<string> = new Set([
  "length",
  "number",
  "percentage",
  "length-percentage",
  "color",
  "image",
  "url",
  "integer",
  "angle",
  "time",
  "resolution",
  "transform-function",
  "custom-ident",
  "transform-list",
  "string",
]);

// --- CSS token readers -----------------------------------------------------

// CSS identifier with an optional multiplier; escapes exclude whitespace as before.
const CSS_IDENT_COMPONENT =
  /^((?:--|-(?![0-9])|[A-Za-z_\u0080-\uFFFF]|\\[0-9a-fA-F]{1,6}[ \t\n\r\f]?|\\[^ \t\n\r\f0-9a-fA-F])(?:[A-Za-z0-9_\u0080-\uFFFF-]|\\[0-9a-fA-F]{1,6}[ \t\n\r\f]?|\\[^ \t\n\r\f0-9a-fA-F])*)([+#]?)$/;
const CSS_ESCAPE = /\\(?:([0-9a-fA-F]{1,6})[ \t\n\r\f]?|([^ \t\n\r\f0-9a-fA-F])|([\s\S]))/g;

function unescapeCss(text: string): string | null {
  let valid = true;
  const out = text.replace(CSS_ESCAPE, (_, hex: string | undefined, ch: string | undefined) => {
    if (hex === undefined && ch === undefined) {
      valid = false;
      return "";
    }
    if (hex === undefined) return ch ?? "";
    const codePoint = Number.parseInt(hex, 16);
    return codePoint === 0 || codePoint > 0x10ffff || (codePoint >= 0xd800 && codePoint <= 0xdfff)
      ? "\uFFFD"
      : String.fromCodePoint(codePoint);
  });
  return valid ? out : null;
}

export function readIdent(text: string): string | null {
  const match = CSS_IDENT_COMPONENT.exec(text);
  return match !== null && match[2] === "" ? unescapeCss(match[1] ?? "") : null;
}

// --- Syntax string validation ----------------------------------------------

function isValidSyntaxComponent(text: string): boolean {
  const type = /^<([a-z-]+)>([+#]?)$/.exec(text);
  if (type !== null) {
    return (
      SUPPORTED_SYNTAX_TYPES.has(type[1] ?? "") && (type[1] !== "transform-list" || type[2] === "")
    );
  }
  const match = CSS_IDENT_COMPONENT.exec(text);
  if (match === null) return false;
  const ident = unescapeCss(match[1] ?? "");
  return ident !== null && !WIDE_KEYWORDS.has(asciiLowercase(ident));
}

function isValidSyntaxString(raw: string): boolean {
  const text = trimCssWhitespace(raw);
  if (text === "*") return true;
  if (text === "") return false;
  const branches = text.split("|");
  if (branches.length > 64) return false;
  return branches.every((branch) => isValidSyntaxComponent(trimCssWhitespace(branch)));
}

// --- CSS.registerProperty --------------------------------------------------

function domError(message: string, name: string): DOMException {
  return new DOMException(message, name);
}

/** Builds `CSS.registerProperty` for one document. */
export function createRegisterProperty(): (definition: unknown) => void {
  const registered = new Set<string>();
  // Registration is recorded for duplicate and limit checks but does not affect
  // computed values: the cascade ignores registered custom properties.
  return function registerProperty(definition: unknown): void {
    if (!definition || (typeof definition !== "object" && typeof definition !== "function")) {
      throw new TypeError(
        "Failed to execute 'registerProperty' on 'CSS': The provided value is not a PropertyDefinition.",
      );
    }
    // Dictionary members are read in alphabetical order, before any of them is validated.
    if (Reflect.get(definition, "inherits") === undefined) {
      throw new TypeError(
        "Failed to execute 'registerProperty' on 'CSS': Required member inherits is undefined.",
      );
    }
    const rawInitial: unknown = Reflect.get(definition, "initialValue");
    const initialValue = rawInitial === undefined ? null : toDOMString(rawInitial);
    const rawName: unknown = Reflect.get(definition, "name");
    if (rawName === undefined) {
      throw new TypeError(
        "Failed to execute 'registerProperty' on 'CSS': Required member name is undefined.",
      );
    }
    const name = toDOMString(rawName);
    const rawSyntax: unknown = Reflect.get(definition, "syntax");
    const syntax = rawSyntax === undefined ? "*" : toDOMString(rawSyntax);
    if (!name.startsWith("--") || name.length <= 2) {
      throw domError("The name provided is not a valid custom property name.", "SyntaxError");
    }
    if (!isValidSyntaxString(syntax)) {
      throw domError("The syntax provided is not valid.", "SyntaxError");
    }
    if (trimCssWhitespace(syntax) !== "*" && initialValue === null) {
      throw domError("The initial value provided is not valid.", "SyntaxError");
    }
    if (registered.has(name)) {
      throw domError("The name provided has already been registered.", "InvalidModificationError");
    }
    if (registered.size >= MAX_REGISTERED_PROPERTIES) {
      throw domError("Too many custom properties are registered.", "QuotaExceededError");
    }
    registered.add(name);
  };
}

// --- @property CSSOM rule --------------------------------------------------

/** The descriptors `@property` contributes to a CSSPropertyRule. */
export interface ParsedAtPropertyRule {
  readonly name: string;
  readonly syntax: string;
  readonly inherits: boolean;
  readonly initialValue: string | null;
}

interface CSSPropertyRuleState extends ParsedAtPropertyRule {
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
}

const propertyRuleStates = new WeakMap<object, CSSPropertyRuleState>();

export function ruleState<T>(states: WeakMap<object, T>, self: object): T {
  const state = states.get(self);
  if (state === undefined) throw new TypeError("Illegal invocation");
  return state;
}

/** The `@property` rule object; the registry seam does not require it to be constructible. */
export class CSSPropertyRuleCls {
  constructor(token?: unknown) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
  }

  get type(): number {
    ruleState(propertyRuleStates, this);
    return 0;
  }

  get name(): string {
    return ruleState(propertyRuleStates, this).name;
  }

  get syntax(): string {
    return ruleState(propertyRuleStates, this).syntax;
  }

  get inherits(): boolean {
    return ruleState(propertyRuleStates, this).inherits;
  }

  get initialValue(): string | null {
    return ruleState(propertyRuleStates, this).initialValue;
  }

  get parentRule(): Idl.CSSRule | null {
    return ruleState(propertyRuleStates, this).parentRule;
  }

  get parentStyleSheet(): Idl.CSSStyleSheet | null {
    return ruleState(propertyRuleStates, this).parentStyleSheet;
  }

  get cssText(): string {
    const state = ruleState(propertyRuleStates, this);
    const initial = state.initialValue === null ? "" : ` initial-value: ${state.initialValue};`;
    return `@property ${cssEscape(state.name)} { syntax: ${serializeCssString(state.syntax)}; inherits: ${state.inherits};${initial} }`;
  }

  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_value: string) {}
}

export const RULE_META = {
  length: 0,
  brandOps: true,
  brandAttrs: true,
  strictInstance: true,
};

finalizeInterface(CSSPropertyRuleCls, {
  ...RULE_META,
  name: "CSSPropertyRule",
});

export interface CSSPropertyRuleInit extends Omit<ParsedAtPropertyRule, "initialValue"> {
  readonly initialValue?: string | null;
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

/** Builds a CSSPropertyRule from parsed descriptors. */
export function createCSSPropertyRule(init: CSSPropertyRuleInit): CSSPropertyRuleCls {
  const rule = new CSSPropertyRuleCls(INTERNAL_CONSTRUCT);
  propertyRuleStates.set(rule, {
    name: init.name,
    syntax: init.syntax,
    inherits: init.inherits,
    initialValue: init.initialValue ?? null,
    parentRule: init.parentRule ?? null,
    parentStyleSheet: init.parentStyleSheet ?? null,
  });
  return rule;
}

/** Parses one `@property <name> { ... }` prelude and descriptor block. */
export function parseAtPropertyRule(
  prelude: string,
  declText: string,
): ParsedAtPropertyRule | null {
  const name = readIdent(trimCssWhitespace(prelude));
  if (name === null || !name.startsWith("--") || name.length <= 2) return null;
  let syntax = "*";
  let inherits = true;
  let initialValue: string | null = null;
  for (const declaration of splitDeclarations(declText)) {
    const parsed = parseDeclarationText(declaration);
    if (parsed === null) continue;
    const descriptor = asciiLowercase(parsed.name);
    const value = trimCssWhitespace(parsed.value);
    if (descriptor === "syntax") {
      const quote = value[0];
      if (
        (quote === '"' || quote === "'") &&
        cssStringEnd(value, 0) === value.length &&
        !/[\n\r\f]/.test(value)
      ) {
        syntax = unescapeCss(value.slice(1, -1)) ?? syntax;
      }
    } else if (descriptor === "inherits") {
      const lowered = asciiLowercase(value);
      if (lowered === "true" || lowered === "false") inherits = lowered === "true";
    } else if (descriptor === "initial-value" && value !== "") {
      initialValue = value;
    }
  }
  return { name, syntax, inherits, initialValue };
}
