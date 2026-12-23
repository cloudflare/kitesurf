// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The @view-transition CSSOM rule.

import type * as Idl from "./idl/types.generated.js";
import { RULE_META, WIDE_KEYWORDS, readIdent, ruleState } from "./css-property-registration.js";
import { trimCssWhitespace } from "./cssom-rules.js";
import { asciiLowercase, parseDeclarationText, splitDeclarations } from "./util/strings.js";
import { finalizeInterface } from "./webidl.js";

const MAX_VIEW_TRANSITION_TYPES = 256;

const INTERNAL_CONSTRUCT = Symbol("ks-view-transition-rule-internal");

// --- @view-transition CSSOM rule -------------------------------------------

/** The descriptors `@view-transition` contributes to a CSSViewTransitionRule. */
export interface ParsedViewTransitionRule {
  readonly navigation: string | null;
  readonly types: readonly string[];
}

interface CSSViewTransitionRuleState extends ParsedViewTransitionRule {
  readonly parentRule: Idl.CSSRule | null;
  readonly parentStyleSheet: Idl.CSSStyleSheet | null;
}

const viewTransitionRuleStates = new WeakMap<object, CSSViewTransitionRuleState>();

/** The `@view-transition` rule object. */
export class CSSViewTransitionRuleCls {
  constructor(token?: unknown) {
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
  }

  get type(): number {
    ruleState(viewTransitionRuleStates, this);
    return 0;
  }

  // The navigation descriptor's initial value is `none`; an omitted descriptor
  // serializes away but still reads as the initial value.
  get navigation(): string {
    return ruleState(viewTransitionRuleStates, this).navigation ?? "none";
  }

  get types(): readonly string[] {
    return ruleState(viewTransitionRuleStates, this).types;
  }

  get parentRule(): Idl.CSSRule | null {
    return ruleState(viewTransitionRuleStates, this).parentRule;
  }

  get parentStyleSheet(): Idl.CSSStyleSheet | null {
    return ruleState(viewTransitionRuleStates, this).parentStyleSheet;
  }

  get cssText(): string {
    const state = ruleState(viewTransitionRuleStates, this);
    const parts: string[] = [];
    if (state.navigation !== null) parts.push(`navigation: ${state.navigation};`);
    if (state.types.length > 0) parts.push(`types: ${state.types.join(" ")};`);
    return parts.length === 0 ? "@view-transition { }" : `@view-transition { ${parts.join(" ")} }`;
  }

  // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
  set cssText(_value: string) {}
}

finalizeInterface(CSSViewTransitionRuleCls, {
  ...RULE_META,
  name: "CSSViewTransitionRule",
});

export interface CSSViewTransitionRuleInit extends Partial<ParsedViewTransitionRule> {
  readonly parentRule?: Idl.CSSRule | null;
  readonly parentStyleSheet?: Idl.CSSStyleSheet | null;
}

/** Builds a CSSViewTransitionRule from parsed descriptors. */
export function createCSSViewTransitionRule(
  init: CSSViewTransitionRuleInit,
): CSSViewTransitionRuleCls {
  const types = Object.freeze((init.types ?? []).slice(0, MAX_VIEW_TRANSITION_TYPES));
  const rule = new CSSViewTransitionRuleCls(INTERNAL_CONSTRUCT);
  viewTransitionRuleStates.set(rule, {
    navigation: init.navigation ?? null,
    types,
    parentRule: init.parentRule ?? null,
    parentStyleSheet: init.parentStyleSheet ?? null,
  });
  return rule;
}

// A `types` descriptor is a space-separated <custom-ident> list; one bad token drops
// the whole declaration so the earlier valid value (or the default) survives.
function parseViewTransitionTypes(value: string): readonly string[] | null {
  const text = trimCssWhitespace(value);
  if (text === "") return [];
  const tokens = text.split(/[ \t\n\r\f]+/);
  if (tokens.length > MAX_VIEW_TRANSITION_TYPES) return null;
  const types: string[] = [];
  for (const token of tokens) {
    const ident = readIdent(token);
    if (ident === null) return null;
    const lowered = asciiLowercase(ident);
    if (lowered === "none" || WIDE_KEYWORDS.has(lowered)) return null;
    types.push(ident);
  }
  return types;
}

/** Parses an `@view-transition { ... }` descriptor block. */
export function parseViewTransitionRule(declText: string): ParsedViewTransitionRule {
  let navigation: string | null = null;
  let types: readonly string[] = [];
  for (const declaration of splitDeclarations(declText)) {
    const parsed = parseDeclarationText(declaration);
    if (parsed === null) continue;
    const descriptor = asciiLowercase(parsed.name);
    const value = trimCssWhitespace(parsed.value);
    if (descriptor === "navigation") {
      const lowered = asciiLowercase(value);
      if (lowered === "auto" || lowered === "none") navigation = lowered;
    } else if (descriptor === "types") {
      types = parseViewTransitionTypes(value) ?? types;
    }
  }
  return { navigation, types };
}
