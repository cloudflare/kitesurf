// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { CSSOM_GLOBALS } from "../src/collections.js";
import {
  CSSNestedDeclarationsCls,
  CSSScopeRuleCls,
  CSSStartingStyleRuleCls,
  MODERN_CSSOM_RULE_INTERFACES,
  createCSSNestedDeclarations,
  createCSSScopeRule,
  createCSSStartingStyleRule,
  createLiveCSSRuleList,
  createLiveStyleSheetList,
  isValidLayerName,
  linkModernCssRuleParents,
  parseContainerPrelude,
  parseLayerBlockPrelude,
  parseLayerStatementPrelude,
  parseScopePrelude,
  parseStartingStylePrelude,
} from "../src/cssom-rules-compat.js";
import type * as Idl from "../src/idl/types.generated.js";
import { CSSRuleList, StyleSheetList } from "../src/media-query-cssom.js";

linkModernCssRuleParents({
  CSSRule: CSSOM_GLOBALS.CSSRule,
  CSSGroupingRule: CSSOM_GLOBALS.CSSGroupingRule,
});

function fakeRule(type: number, cssText: string): Idl.CSSRule {
  return { type, cssText, parentRule: null, parentStyleSheet: null };
}

// The list only carries sheet references; it never reads a member of one.
function fakeSheet(): Idl.CSSStyleSheet {
  return {} as Idl.CSSStyleSheet;
}

// Calls a constructor the page cannot: WebIDL interfaces reject `new X()`.
function constructWithoutArgs(target: Function): unknown {
  return Reflect.construct(target, []);
}

function errorNameOf(run: () => void): string {
  try {
    run();
  } catch (error) {
    if (error instanceof Error) return error.name;
    return String(error);
  }
  throw new Error("expected the call to throw");
}

class FakeStyleDeclaration implements Idl.CSSStyleDeclaration {
  cssText = "";
  readonly [index: number]: string;
  get length(): number {
    return this.cssText === "" ? 0 : 1;
  }
  item(index: number): string {
    return Number(index) === 0 ? this.cssText : "";
  }
  getPropertyValue(_property: string): string {
    return "";
  }
  getPropertyPriority(_property: string): string {
    return "";
  }
  setProperty(_property: string, _value: string, _priority?: string): void {}
  removeProperty(_property: string): string {
    return "";
  }
  readonly parentRule: Idl.CSSRule | null = null;
}

describe("live list adapters", () => {
  it("reflects backing mutations through a CSSRuleList", () => {
    const backing: Idl.CSSRule[] = [];
    const list = createLiveCSSRuleList(() => backing);
    expect(list).toBeInstanceOf(CSSRuleList);
    expect(list.length).toBe(0);
    const first = fakeRule(1, ".a { }");
    const second = fakeRule(4, "@media screen { }");
    backing.push(first, second);
    expect(list.length).toBe(2);
    expect(list[0]).toBe(first);
    expect(list.item(1)).toBe(second);
    expect([...list]).toEqual([first, second]);
    expect(list.item(2)).toBeNull();
    expect(list[2]).toBeUndefined();
    backing.shift();
    expect(list.length).toBe(1);
    expect(list.item(0)).toBe(second);
  });

  it("coerces the item index with ToUint32", () => {
    const backing = [fakeRule(1, ".a { }"), fakeRule(1, ".b { }")];
    const list = createLiveCSSRuleList(() => backing);
    const loose = list as { item(index: unknown): Idl.CSSRule | null };
    expect(loose.item("1")).toBe(backing[1]);
    expect(loose.item(1.9)).toBe(backing[1]);
    expect(loose.item(-1)).toBeNull();
  });

  it("wraps a live StyleSheetList, including the empty shadow-root list", () => {
    const sheets: Idl.CSSStyleSheet[] = [];
    const list = createLiveStyleSheetList(() => sheets);
    expect(list).toBeInstanceOf(StyleSheetList);
    expect(list.length).toBe(0);
    const sheet = fakeSheet();
    sheets.push(sheet);
    expect(list.length).toBe(1);
    expect(list.item(0)).toBe(sheet);
    const empty = createLiveStyleSheetList(() => []);
    expect(empty).toBeInstanceOf(StyleSheetList);
    expect(empty.length).toBe(0);
    expect(empty.item(0)).toBeNull();
  });

  it("rejects construction and foreign receivers", () => {
    expect(() => constructWithoutArgs(CSSRuleList)).toThrow(TypeError);
    expect(() => constructWithoutArgs(CSSRuleList)).toThrow("Illegal constructor");
    expect(() => constructWithoutArgs(StyleSheetList)).toThrow("Illegal constructor");
    expect(() => Reflect.apply(CSSRuleList.prototype.item, [], [0])).toThrow(TypeError);
    expect(() => Reflect.apply(CSSRuleList.prototype.item, [], [0])).toThrow("Illegal invocation");
    expect(() => Reflect.apply(StyleSheetList.prototype.item, [], [0])).toThrow(
      "Illegal invocation",
    );
  });

  it("rejects indexed and length writes", () => {
    const backing = [fakeRule(1, ".a { }")];
    const list = createLiveCSSRuleList(() => backing);
    const writable = list as { [index: number]: Idl.CSSRule | null; length: number };
    expect(() => {
      writable[0] = fakeRule(1, ".b { }");
    }).toThrow(TypeError);
    expect(() => {
      writable.length = 4;
    }).toThrow(TypeError);
    expect(list[0]).toBe(backing[0]);
    expect(list.length).toBe(1);
  });
});

describe("parseScopePrelude", () => {
  it("accepts the at-scope-parsing.html valid preludes", () => {
    const cases: ReadonlyArray<readonly [string, string | null, string | null]> = [
      ["", null, null],
      ["(.a)", ".a", null],
      ["(.a + .b)", ".a + .b", null],
      ["(.a:hover)", ".a:hover", null],
      ["(.a:hover, #b, div)", ".a:hover, #b, div", null],
      ["(:is(div, span))", ":is(div, span)", null],
      ["(.a) to (.b)", ".a", ".b"],
      ["(.a)to (.b)", ".a", ".b"],
      ["(.a) to (.b:hover, #c, div)", ".a", ".b:hover, #c, div"],
      ["to (.a)", null, ".a"],
      ["(.a) to (&)", ".a", "&"],
      ["(.a) to (& > &)", ".a", "& > &"],
      ["(.a) to (> .b)", ".a", "> .b"],
      ["(.a) to (+ .b)", ".a", "+ .b"],
      ["(.a) to (~ .b)", ".a", "~ .b"],
    ];
    for (const [prelude, start, end] of cases) {
      expect(parseScopePrelude(prelude)).toEqual({ start, end });
    }
  });

  it("normalizes whitespace around the selectors", () => {
    expect(parseScopePrelude("  (  .a   +   .b  )  ")).toEqual({ start: ".a + .b", end: null });
  });

  it("rejects the at-scope-parsing.html invalid preludes", () => {
    const invalid = [
      "()",
      "to ()",
      "() to ()",
      "(.c <> .d)",
      "(.a, .c <> .d)",
      "(.a <> .b, .c)",
      "(div::before)",
      "(div::after)",
      "(slotted(div))",
      "(.a) to (div::before)",
      "(> &) to (>>)",
      "div",
      "(.a) unknown (.c)",
      "(.a) to unknown (.c)",
      "(.a) 1px (.c)",
      "(.a) to unknown(c)",
      "unknown(.a)",
      "1px",
      "creep",
      ")))",
      "(",
      "( {}",
      "to",
      "}",
      "(.a",
      "(.a to (.b)",
      "( to (.b)",
      "(.a) from (.c)",
    ];
    for (const prelude of invalid) expect(parseScopePrelude(prelude)).toBeNull();
  });

  it("runs the injected selector validator", () => {
    expect(parseScopePrelude("(.a)", () => false)).toBeNull();
    expect(parseScopePrelude("(.a) to (.b)", (selector) => selector !== ".b")).toBeNull();
    expect(parseScopePrelude("(.a) to (.b)", () => true)).toEqual({ start: ".a", end: ".b" });
  });
});

describe("CSSScopeRule", () => {
  it("exposes the pinned interface shape", () => {
    const rule = createCSSScopeRule({ start: ".a" });
    expect(rule).toBeInstanceOf(CSSScopeRuleCls);
    expect(rule).toBeInstanceOf(CSSOM_GLOBALS.CSSGroupingRule);
    expect(rule).toBeInstanceOf(CSSOM_GLOBALS.CSSRule);
    expect(rule.type).toBe(0);
    expect(rule.start).toBe(".a");
    expect(rule.end).toBeNull();
    expect(rule.cssRules).toBeInstanceOf(CSSRuleList);
    expect(rule.cssRules).toBe(rule.cssRules);
    expect(rule.parentRule).toBeNull();
    expect(rule.parentStyleSheet).toBeNull();
    expect(rule.cssText).toBe("@scope (.a) {\n}");
    expect(MODERN_CSSOM_RULE_INTERFACES.CSSScopeRule).toBe(CSSScopeRuleCls);
    expect(CSSScopeRuleCls.name).toBe("CSSScopeRule");
    expect(CSSScopeRuleCls.length).toBe(0);
  });

  it("serializes both selectors and its child rules", () => {
    const rule = createCSSScopeRule({
      start: ".a",
      end: ".b",
      createRule: (text) => (text === "color: red;" ? fakeRule(1, text) : null),
    });
    expect(rule.insertRule("color: red;")).toBe(0);
    expect(rule.cssRules.length).toBe(1);
    expect(rule.cssRules.item(0)?.cssText).toBe("color: red;");
    expect(rule.cssText).toBe("@scope (.a) to (.b) {\n  color: red;\n}");
    expect(rule.insertRule("color: red;", 1)).toBe(1);
    expect(rule.cssRules.length).toBe(2);
    rule.deleteRule(0);
    expect(rule.cssRules.length).toBe(1);
  });

  it("raises the WebIDL errors for bad inserts and indexes", () => {
    const rule = createCSSScopeRule({
      createRule: (text) => (text === "color: red;" ? fakeRule(1, text) : null),
    });
    expect(errorNameOf(() => rule.insertRule("bogus"))).toBe("SyntaxError");
    expect(errorNameOf(() => rule.deleteRule(99))).toBe("IndexSizeError");
    // CSSOM parses first, so a valid rule past the end reports the index error.
    expect(errorNameOf(() => rule.insertRule("color: red;", 1))).toBe("IndexSizeError");
    expect(rule.cssRules.length).toBe(0);
    expect(rule.cssText).toBe("@scope {\n}");
    // A grouping rule with no parser cannot accept any child.
    expect(errorNameOf(() => createCSSScopeRule().insertRule("color: red;"))).toBe("SyntaxError");
    // https://drafts.csswg.org/cssom/#dom-cssrule-csstext: setting does nothing.
    rule.cssText = "@scope (.x) {\n}";
    expect(rule.cssText).toBe("@scope {\n}");
  });

  it("rejects construction and foreign receivers", () => {
    expect(() => constructWithoutArgs(CSSScopeRuleCls)).toThrow(TypeError);
    expect(() => constructWithoutArgs(CSSScopeRuleCls)).toThrow("Illegal constructor");
    expect(() => Reflect.apply(CSSScopeRuleCls.prototype.insertRule, {}, ["color: red;"])).toThrow(
      "Illegal invocation",
    );
    const foreign = Object.create(CSSScopeRuleCls.prototype) as CSSScopeRuleCls;
    expect(() => foreign.cssText).toThrow("Illegal invocation");
    expect(() => foreign.start).toThrow("Illegal invocation");
  });
});

describe("CSSNestedDeclarations", () => {
  it("forwards style assignment to the declaration block", () => {
    const style = new FakeStyleDeclaration();
    const rule = createCSSNestedDeclarations({ style });
    expect(rule).toBeInstanceOf(CSSNestedDeclarationsCls);
    expect(rule).toBeInstanceOf(CSSOM_GLOBALS.CSSRule);
    expect(rule.type).toBe(0);
    expect(rule.style).toBe(style);
    expect(rule.style).toBe(rule.style);
    rule.style = "color: green;";
    expect(style.cssText).toBe("color: green;");
    expect(rule.cssText).toBe("color: green;");
    rule.cssText = "ignored";
    expect(rule.cssText).toBe("color: green;");
    expect(rule.parentRule).toBeNull();
    expect(CSSNestedDeclarationsCls.name).toBe("CSSNestedDeclarations");
    expect(CSSNestedDeclarationsCls.length).toBe(0);
  });

  it("rejects construction and foreign receivers", () => {
    expect(() => constructWithoutArgs(CSSNestedDeclarationsCls)).toThrow(TypeError);
    expect(() => constructWithoutArgs(CSSNestedDeclarationsCls)).toThrow("Illegal constructor");
    const foreign = Object.create(CSSNestedDeclarationsCls.prototype) as CSSNestedDeclarationsCls;
    expect(() => foreign.cssText).toThrow("Illegal invocation");
    expect(() => foreign.style).toThrow("Illegal invocation");
  });
});

describe("CSSStartingStyleRule", () => {
  it("accepts only an empty prelude", () => {
    expect(parseStartingStylePrelude("")).toBe(true);
    expect(parseStartingStylePrelude(" /* c */ ")).toBe(true);
    expect(parseStartingStylePrelude("foo")).toBe(false);
    expect(parseStartingStylePrelude(" to (.a)")).toBe(false);
  });

  it("builds a grouping rule over its children", () => {
    const rule = createCSSStartingStyleRule({
      createRule: (text) => (text === "color: red;" ? fakeRule(1, text) : null),
    });
    expect(rule).toBeInstanceOf(CSSStartingStyleRuleCls);
    expect(rule).toBeInstanceOf(CSSOM_GLOBALS.CSSGroupingRule);
    expect(rule).toBeInstanceOf(CSSOM_GLOBALS.CSSRule);
    expect(rule.type).toBe(0);
    expect(rule.cssRules).toBeInstanceOf(CSSRuleList);
    expect(rule.cssRules).toBe(rule.cssRules);
    expect(rule.cssText).toBe("@starting-style {\n}");
    rule.insertRule("color: red;");
    expect(rule.cssText).toBe("@starting-style {\n  color: red;\n}");
    rule.deleteRule(0);
    expect(rule.cssRules.length).toBe(0);
    expect(errorNameOf(() => rule.insertRule("bogus"))).toBe("SyntaxError");
    expect(errorNameOf(() => rule.deleteRule(9))).toBe("IndexSizeError");
    expect(CSSStartingStyleRuleCls.name).toBe("CSSStartingStyleRule");
    expect(MODERN_CSSOM_RULE_INTERFACES.CSSStartingStyleRule).toBe(CSSStartingStyleRuleCls);
  });

  it("rejects construction", () => {
    expect(() => constructWithoutArgs(CSSStartingStyleRuleCls)).toThrow(TypeError);
    expect(() => constructWithoutArgs(CSSStartingStyleRuleCls)).toThrow("Illegal constructor");
  });
});

describe("@layer preludes", () => {
  it("validates layer names", () => {
    expect(isValidLayerName("framework.base")).toBe(true);
    expect(isValidLayerName("valid-name")).toBe(true);
    expect(isValidLayerName("--custom")).toBe(true);
    expect(isValidLayerName("123")).toBe(false);
    expect(isValidLayerName("foo.123")).toBe(false);
    expect(isValidLayerName("-")).toBe(false);
    expect(isValidLayerName(".a")).toBe(false);
    expect(isValidLayerName("a.")).toBe(false);
    expect(isValidLayerName("a..b")).toBe(false);
    expect(isValidLayerName("initial")).toBe(false);
    expect(isValidLayerName("a.inherit")).toBe(false);
  });

  it("parses block preludes", () => {
    expect(parseLayerBlockPrelude("")).toBe("");
    expect(parseLayerBlockPrelude(" /* x */ ")).toBe("");
    expect(parseLayerBlockPrelude("framework.base")).toBe("framework.base");
    expect(parseLayerBlockPrelude("a, b")).toBeNull();
    expect(parseLayerBlockPrelude("a b")).toBeNull();
    expect(parseLayerBlockPrelude("initial")).toBeNull();
    expect(parseLayerBlockPrelude("a..b")).toBeNull();
  });

  it("parses statement preludes into a frozen name list", () => {
    expect(parseLayerStatementPrelude("reset, base.theme, utilities")).toEqual([
      "reset",
      "base.theme",
      "utilities",
    ]);
    expect(parseLayerStatementPrelude("a;")).toEqual(["a"]);
    expect(Object.isFrozen(parseLayerStatementPrelude("a"))).toBe(true);
    expect(parseLayerStatementPrelude("a,;")).toBeNull();
    expect(parseLayerStatementPrelude("a..b;")).toBeNull();
    expect(parseLayerStatementPrelude(";")).toBeNull();
    expect(parseLayerStatementPrelude("")).toBeNull();
  });
});

describe("parseContainerPrelude", () => {
  it("parses unnamed, negated, named, and style queries", () => {
    expect(parseContainerPrelude("(min-width: 400px)")).toEqual({
      conditionText: "(min-width: 400px)",
      containerName: "",
      containerQuery: "(min-width: 400px)",
      conditions: [{ name: "", query: "(min-width: 400px)" }],
    });
    expect(parseContainerPrelude("not (width < 400px)")).toMatchObject({
      containerName: "",
      containerQuery: "not (width < 400px)",
      conditionText: "not (width < 400px)",
    });
    expect(parseContainerPrelude("card (inline-size >= 300px)")).toMatchObject({
      containerName: "card",
      containerQuery: "(inline-size >= 300px)",
    });
    expect(parseContainerPrelude("style(--theme: dark)")).toMatchObject({
      containerName: "",
      containerQuery: "style(--theme: dark)",
    });
    expect(parseContainerPrelude("name not (width <= 500px)")).toMatchObject({
      containerName: "name",
      containerQuery: "not (width <= 500px)",
    });
    expect(parseContainerPrelude("--foo")).toMatchObject({ containerName: "--foo" });
  });

  it("freezes the multi-condition list", () => {
    const parsed = parseContainerPrelude("card (width > 200px), (height > 100px)");
    expect(parsed?.conditions.length).toBe(2);
    expect(Object.isFrozen(parsed?.conditions)).toBe(true);
    expect(parsed?.conditions[0]).toEqual({ name: "card", query: "(width > 200px)" });
    expect(parsed?.conditions[1]).toEqual({ name: "", query: "(height > 100px)" });
    expect(parsed?.conditionText).toBe("card (width > 200px), (height > 100px)");
  });

  it("rejects invalid preludes", () => {
    const invalid = [
      "",
      "none (width > 0)",
      "and (width > 0)",
      "or (width > 0)",
      "(unclosed",
      "(width),",
      ",(width)",
      "(width),,(height)",
      "foo(width > 0)",
    ];
    for (const prelude of invalid) expect(parseContainerPrelude(prelude)).toBeNull();
  });
});
