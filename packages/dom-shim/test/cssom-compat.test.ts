// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { normalizeMediaQueryList, serializeMediaQuery } from "../src/cssom-rules.js";
import type * as Idl from "../src/idl/types.generated.js";
import { CSSRuleList, StyleSheetList } from "../src/cssom-modern-rules.js";
import { createMatchMedia } from "../src/media-query-cssom.js";
import {
  appendMediaListMedium,
  createCssSupports,
  cssEscape,
  deleteMediaListMedium,
  installCssNamespace,
  parseMediaListText,
  patchStyleSheetProperties,
} from "../src/cssom-compat.js";

function mediaEnv(): { getWidth: () => number; getHeight: () => number } {
  return { getWidth: () => 1024, getHeight: () => 768 };
}

function fakeRule(cssText: string): Idl.CSSRule {
  return { cssText, parentRule: null, parentStyleSheet: null, type: 1 };
}

// The lists only carry sheet references; they never read a member of one.
function fakeSheet(): Idl.CSSStyleSheet {
  return {} as Idl.CSSStyleSheet;
}

describe("media query normalization", () => {
  const cases: ReadonlyArray<readonly [string, string]> = [
    ["", "not all"],
    ["screen", "screen"],
    ["SCREEN", "screen"],
    ["all", "all"],
    ["all and (min-width: 1px)", "(min-width: 1px)"],
    ["SCREEN and (MIN-WIDTH:10px)", "screen and (min-width: 10px)"],
    ["( min-width : 100px )", "(min-width: 100px)"],
    ["(min-width:100px)", "(min-width: 100px)"],
    ["(width>=600px)", "(width >= 600px)"],
    ["(400px <= width <= 1000px)", "(400px <= width <= 1000px)"],
    ["only screen", "only screen"],
    ["not screen", "not screen"],
    ["not all and (min-width: 1px)", "not all and (min-width: 1px)"],
    ["only all", "only all"],
    ["screen and", "not all"],
    ["(min-width: 1px", "not all"],
    ["only not screen", "not all"],
    ["(color) and", "not all"],
    ["()", "not all"],
    ["(min-width: )", "not all"],
    // Case inside a quoted string is kept.
    ['(min-width: 1px) and (color: "RED")', '(min-width: 1px) and (color: "RED")'],
    // A nested condition, `not` after a media type, and a function token are media
    // conditions, not invalid queries.
    ["((min-width: 100px) or (max-width: 50px))", "(min-width: 100px) or (max-width: 50px)"],
    ["screen and not (color)", "screen and not (color)"],
    ["style(--x: y)", "style(--x: y)"],
    // A value-first comparison serializes name-first.
    ["(600px <= width)", "(width >= 600px)"],
    ["(width = 600px)", "(width = 600px)"],
    // A value with spaces or a function stays one operand.
    ["(16 / 9 <= aspect-ratio)", "(aspect-ratio >= 16 / 9)"],
    ["(calc(1px + 2px) <= width)", "(width >= calc(1px + 2px))"],
    // A range pair needs two operators pointing the same way, and neither may be "=".
    ["(400px < width > 100px)", "not all"],
    ["(400px <= width = 1000px)", "not all"],
    ["(width = 600px = 700px)", "not all"],
  ];

  it("serializes each query and normalizes a query list", () => {
    for (const [input, expected] of cases) {
      expect(serializeMediaQuery(input), input).toBe(expected);
    }
    expect(normalizeMediaQueryList("")).toEqual([]);
    expect(normalizeMediaQueryList("   ")).toEqual([]);
    expect(normalizeMediaQueryList("screen, print")).toEqual(["screen", "print"]);
    expect(normalizeMediaQueryList("ALL AND (MIN-WIDTH:1px), PRINT")).toEqual([
      "(min-width: 1px)",
      "print",
    ]);
    expect(normalizeMediaQueryList("screen and")).toEqual(["not all"]);
    // A comma inside a parenthesized feature is not a list separator.
    expect(normalizeMediaQueryList("(color), (monochrome)")).toEqual(["(color)", "(monochrome)"]);
  });
});

describe("MediaQueryList.media", () => {
  it("serializes the query list, an invalid query as not all, and keeps the empty query", () => {
    const controller = createMatchMedia(mediaEnv());
    expect(controller.matchMedia("all and (min-width: 1px)").media).toBe("(min-width: 1px)");
    expect(controller.matchMedia("SCREEN and (MIN-WIDTH:10px)").media).toBe(
      "screen and (min-width: 10px)",
    );
    expect(controller.matchMedia("screen, print").media).toBe("screen, print");
    expect(controller.matchMedia("screen and").media).toBe("not all");
    expect(controller.matchMedia("(min-width: 1px").media).toBe("not all");
    expect(controller.matchMedia("").media).toBe("");
    expect(controller.matchMedia("").matches).toBe(true);
  });

  it("matches lengths only with a unit, or as a bare zero", () => {
    const controller = createMatchMedia(mediaEnv());
    expect(controller.matchMedia("(min-width: 100px)").matches).toBe(true);
    // A length without a unit is invalid, so the feature is unknown and never matches.
    expect(controller.matchMedia("(min-width: 100)").matches).toBe(false);
    expect(controller.matchMedia("(min-width: 0)").matches).toBe(true);
    // An exponent is part of the number.
    expect(controller.matchMedia("(min-width: 1e2px)").matches).toBe(true);
  });
});

describe("list constructors", () => {
  it("accept an array source and stay unconstructible without one", () => {
    const rules = [fakeRule("a { }")];
    const ruleList = new CSSRuleList(rules);
    expect(ruleList).toBeInstanceOf(CSSRuleList);
    expect(ruleList[0]).toBe(rules[0]);
    // The list tracks the backing array, not a copy.
    rules.push(fakeRule("b { }"));
    expect(ruleList.length).toBe(2);
    expect(ruleList[1]).toBe(rules[1]);
    const sheets = [fakeSheet()];
    const sheetList = new StyleSheetList(sheets);
    expect(sheetList).toBeInstanceOf(StyleSheetList);
    expect(sheetList.item(0)).toBe(sheets[0]);
    // Negative control: a page's `new CSSRuleList()` still throws.
    expect(() => Reflect.construct(CSSRuleList, [])).toThrow(TypeError);
    expect(() => Reflect.construct(StyleSheetList, [])).toThrow(TypeError);
  });
});

// WebIDL coerces every argument, so the escape tests pass non-strings through
// Reflect.apply rather than widening the helper's signature.
function escapeValue(value: unknown): string {
  return Reflect.apply(cssEscape, undefined, [value]);
}

describe("CSS.escape", () => {
  it("requires one argument, exposes length 1, and stringifies primitives", () => {
    expect(cssEscape.length).toBe(1);
    expect(cssEscape.name).toBe("escape");
    expect(() => Reflect.apply(cssEscape, undefined, [])).toThrow(TypeError);
    expect(() => escapeValue(Symbol("x"))).toThrow(TypeError);
    expect(escapeValue(true)).toBe("true");
    expect(escapeValue(false)).toBe("false");
    expect(escapeValue(null)).toBe("null");
    expect(escapeValue(undefined)).toBe("undefined");
    expect(escapeValue(123)).toBe("\\31 23");
    expect(cssEscape("")).toBe("");
  });

  const codePointCases: ReadonlyArray<readonly [string, string]> = [
    // Null bytes become U+FFFD.
    ["\0", "\uFFFD"],
    ["a\0", "a\uFFFD"],
    ["\0b", "\uFFFDb"],
    ["a\0b", "a\uFFFDb"],
    ["\uFFFD", "\uFFFD"],
    ["a\uFFFDb", "a\uFFFDb"],
    // Controls take a hex escape and a trailing space.
    ["\u0001\u0002\u001e\u001f", "\\1 \\2 \\1e \\1f "],
    ["\u007f\u0080", "\\7f \u0080"],
    // Code points at or above U+0080, astral pairs and lone surrogates included, pass through.
    ["\u0080-\u00a9", "\u0080-\u00a9"],
    ["\u00a0\u00a1\u00a2", "\u00a0\u00a1\u00a2"],
    ["hello\u1234world", "hello\u1234world"],
    ["\uD834\uDF06", "\uD834\uDF06"],
    ["\uDF06", "\uDF06"],
    ["\uD834", "\uD834"],
  ];

  const identifierCases: ReadonlyArray<readonly [string, string]> = [
    ["000", "\\30 00"],
    ["a0123456789b", "a0123456789b"],
    ["--a", "--a"],
    ["-", "\\-"],
    ["abcdefghijklmnopqrstuvwxyz", "abcdefghijklmnopqrstuvwxyz"],
    ["ABCDEFGHIJKLMNOPQRSTUVWXYZ", "ABCDEFGHIJKLMNOPQRSTUVWXYZ"],
    ["hello\\world", "hello\\\\world"],
    ["\u0020\u0021xy", "\\ \\!xy"],
  ];

  it("escapes per code point", () => {
    for (const [input, expected] of codePointCases) {
      expect(cssEscape(input), JSON.stringify(input)).toBe(expected);
    }
  });

  it("escapes identifier-unsafe characters and leading digits", () => {
    for (let digit = 0; digit <= 9; digit++) {
      const hex = (0x30 + digit).toString(16);
      expect(cssEscape(`${digit}a`), `${digit}a`).toBe(`\\${hex} a`);
      expect(cssEscape(`-${digit}a`), `-${digit}a`).toBe(`-\\${hex} a`);
      expect(cssEscape(`a${digit}b`), `a${digit}b`).toBe(`a${digit}b`);
    }
    for (const [input, expected] of identifierCases) {
      expect(cssEscape(input), JSON.stringify(input)).toBe(expected);
    }
  });
});

const SUPPORTED_DECLARATIONS = new Set([
  "color:red",
  "display:block",
  "margin:10px 20px",
  "margin:10px",
  "font:revert",
  "width:min(100px, 50%)",
]);

function isDeclarationSupported(property: string, value: string): boolean {
  if (property.startsWith("--")) return value !== "";
  return SUPPORTED_DECLARATIONS.has(`${property}:${value}`);
}

const supportsCallbacks = {
  isDeclarationSupported,
  isSelectorSupported: (selector: string): boolean => selector === ".a",
  isFontTechSupported: (tech: string): boolean => tech === "color-COLRv1",
  isFontFormatSupported: (format: string): boolean => format === "woff2",
};

const supports = createCssSupports(supportsCallbacks);

function callSupports(args: unknown[]): boolean {
  return Reflect.apply(supports, undefined, args);
}

describe("CSS.supports", () => {
  it("requires an argument, exposes length 1, and rejects Symbols", () => {
    expect(supports.length).toBe(1);
    expect(() => callSupports([])).toThrow(TypeError);
    expect(() => callSupports([Symbol("x")])).toThrow(TypeError);
    expect(() => callSupports(["color", Symbol("x")])).toThrow(TypeError);
  });

  const declarationCases: ReadonlyArray<readonly [string, string, boolean]> = [
    ["color", "red", true],
    ["display", "block", true],
    ["margin", "10px 20px", true],
    ["--my-custom-color", "blue", true],
    // Whitespace is allowed around the value but not around the property name.
    ["  color  ", "red", false],
    ["color", "  red  ", true],
    ["not-a-real-property", "red", false],
    ["color", "rainbow", false],
    ["display", "10px", false],
    // A top-level bang or semicolon is a declaration flag or a second declaration.
    ["margin-top", "!invalid", false],
    ["color", "red !important", false],
    ["color", "red; display: block", false],
    ["color", "red)", false],
    ["--x", "a; b", false],
    ["--x", "var(--y, a;b)", true],
    ["--x", "", false],
  ];

  const conditionCases: ReadonlyArray<readonly [string, boolean]> = [
    ["(color: red)", true],
    ["(color: rainbow)", false],
    ["(not-a-real-property: red)", false],
    ["(color: red !important)", true],
    ["color: red", true],
    ["not-a-real-property: red", false],
    ["color: red; display: block", false],
    [";", false],
    ["not (color: rainbow)", true],
    ["NOT (color: rainbow)", true],
    ["(color: red) and (display: block)", true],
    ["(color: red) or (not-a-real-property: red)", true],
    ["(color: red) and (not-a-real-property: red)", false],
    ["not", false],
    ["(color: red) and", false],
    ["(color: red) or", false],
    // Negative control: `not(` is a function token, not the `not` operator.
    ["not(color: red)", false],
    // Negative control: mixing `and` and `or` without parentheses is invalid.
    ["(color: red) and (display: block) or (color: blue)", false],
    // For supports() an unknown function counts as false, so it negates to true.
    ["not (unknown())", true],
    ["not (bogus-fn(1))", true],
    ["(color: red) or (unknown())", true],
    ["(color: red) and (unknown())", false],
    ["(color: rainbow) or (unknown())", false],
    ["selector(.a)", true],
    ["selector(.b)", false],
    ["font-tech(color-COLRv1)", true],
    ["font-tech(color-SVG)", false],
    ["font-format(woff2)", true],
    ["font-format(woff)", false],
    ["(((color: red)))", true],
    ["not (not (color: red))", true],
    // Object.prototype keys are not functions: the lookup ignores the prototype.
    ["constructor(x)", false],
    ["toString(x)", false],
  ];

  it("accepts and rejects declarations", () => {
    for (const [property, value, expected] of declarationCases) {
      expect(supports(property, value), `${property}: ${value}`).toBe(expected);
    }
  });

  it("evaluates conditions, operators, and function tokens", () => {
    for (const [condition, expected] of conditionCases) {
      expect(supports(condition), condition).toBe(expected);
    }
  });

  it("evaluates nested conditions within the depth and length caps", () => {
    const nested = "(".repeat(60) + "color: red" + ")".repeat(60);
    expect(supports(nested)).toBe(true);
    const tooDeep = "(".repeat(70) + "color: red" + ")".repeat(70);
    expect(supports(tooDeep)).toBe(false);
    const tooLong = "(".repeat(1) + "color: red".padEnd(32769, " ") + ")";
    expect(supports(tooLong)).toBe(false);
  });

  it("validates property names strictly", () => {
    const permissive = createCssSupports({ isDeclarationSupported: () => true });
    for (const name of ["color", "-webkit-transform", "--custom", "_x"]) {
      expect(permissive(name, "red"), name).toBe(true);
    }
    for (const name of ["", "  color  ", "1color", "color:red", "co lor", "--", "--a b"]) {
      expect(permissive(name, "red"), name).toBe(false);
    }
  });

  it("treats a missing callback as unknown rather than false", () => {
    const bare = createCssSupports({ isDeclarationSupported });
    expect(bare("selector(.a)")).toBe(false);
    expect(bare("font-tech(color-COLRv1)")).toBe(false);
    expect(bare("font-format(woff2)")).toBe(false);
  });
});

describe("MediaList helpers", () => {
  it("parses a media query list", () => {
    expect(parseMediaListText("SCREEN")).toEqual(["screen"]);
    expect(parseMediaListText("  screen  ,  print  ")).toEqual(["screen", "print"]);
    expect(parseMediaListText("NOT  PRINT")).toEqual(["not print"]);
    expect(parseMediaListText("")).toEqual([]);
    expect(parseMediaListText("   ")).toEqual([]);
    expect(parseMediaListText(null)).toEqual([]);
    expect(parseMediaListText(undefined)).toEqual([]);
    expect(parseMediaListText("screen, bad$, print")).toEqual(["screen", "not all", "print"]);
    expect(parseMediaListText("bad$")).toEqual(["not all"]);
    expect(() => parseMediaListText(Symbol("x"))).toThrow(TypeError);
  });

  it("appends one normalized medium and deduplicates", () => {
    const media = parseMediaListText("screen");
    expect(appendMediaListMedium(media, "print")).toBe(true);
    expect(media).toEqual(["screen", "print"]);
    expect(appendMediaListMedium(media, "SCREEN")).toBe(false);
    expect(appendMediaListMedium(media, "bad$")).toBe(true);
    expect(media).toEqual(["screen", "print", "not all"]);
    // A comma list and an empty medium are not one media query.
    for (const ignored of ["screen, print", "", "   "]) {
      expect(appendMediaListMedium(media, ignored), ignored).toBe(false);
    }
    expect(media).toEqual(["screen", "print", "not all"]);
    const empty: string[] = [];
    expect(appendMediaListMedium(empty, "screen, print")).toBe(false);
    expect(empty).toEqual([]);
  });

  it("deletes every copy of the normalized medium, or throws NotFoundError", () => {
    const media = parseMediaListText("screen, print");
    expect(deleteMediaListMedium(media, "SCREEN")).toBe(true);
    expect(media).toEqual(["print"]);
    const invalid = parseMediaListText("screen, bad$");
    expect(deleteMediaListMedium(invalid, "bad$")).toBe(true);
    expect(invalid).toEqual(["screen"]);
    const duplicates = ["screen", "print", "screen"];
    expect(deleteMediaListMedium(duplicates, "screen")).toBe(true);
    expect(duplicates).toEqual(["print"]);
    const present = parseMediaListText("screen");
    for (const missing of ["print", "bad$", "screen, print"]) {
      expectNotFoundError(() => deleteMediaListMedium(present, missing));
    }
    expect(present).toEqual(["screen"]);
  });
});

function expectNotFoundError(call: () => unknown): void {
  let caught: unknown;
  try {
    call();
  } catch (error) {
    caught = error;
  }
  expect(caught).toBeInstanceOf(DOMException);
  expect((caught as DOMException).name).toBe("NotFoundError");
}

describe("StyleSheet compat helpers", () => {
  function titleOwner(title: string | null): { getAttribute(name: string): string | null } {
    return {
      getAttribute(name: string): string | null {
        return name === "title" ? title : null;
      },
    };
  }

  it("installs a live title accessor that reads the owner's attribute", () => {
    const proto: object = {};
    patchStyleSheetProperties({ styleSheetPrototype: proto });
    const sheet: { ownerNode?: object | null; readonly title?: string | null } = {
      ownerNode: titleOwner(""),
    };
    Object.setPrototypeOf(sheet, proto);
    expect(sheet.title).toBeNull();
    sheet.ownerNode = titleOwner("My Sheet");
    expect(sheet.title).toBe("My Sheet");
    sheet.ownerNode = titleOwner("");
    expect(sheet.title).toBeNull();
    sheet.ownerNode = titleOwner(null);
    expect(sheet.title).toBeNull();
    // An owner that is missing, or has no getAttribute, has no title.
    sheet.ownerNode = null;
    expect(sheet.title).toBeNull();
    sheet.ownerNode = {};
    expect(sheet.title).toBeNull();
  });

  it("forwards HTMLStyleElement.disabled to the sheet once it exists", () => {
    const proto: object = {};
    patchStyleSheetProperties({ styleElementPrototype: proto });
    const sheet = { disabled: false };
    const element = Object.create(proto) as {
      sheet: { disabled: boolean } | null;
      disabled: boolean;
    };
    element.sheet = null;
    element.disabled = true;
    expect(element.disabled).toBe(false);
    element.sheet = sheet;
    expect(element.disabled).toBe(false);
    element.disabled = true;
    expect(element.disabled).toBe(true);
    expect(sheet.disabled).toBe(true);
    sheet.disabled = false;
    expect(element.disabled).toBe(false);
    expect(Object.getOwnPropertyDescriptor(proto, "disabled")).toBeDefined();
    expect(Object.getOwnPropertyDescriptor(proto, "title")).toBeUndefined();
    // Negative control: neither prototype is required.
    expect(() => patchStyleSheetProperties({})).not.toThrow();
  });
});

describe("installCssNamespace", () => {
  it("installs a CSS namespace object", () => {
    const target: Record<string, unknown> = {};
    const namespace = installCssNamespace(target, supportsCallbacks);
    expect(target.CSS).toBe(namespace);
    expect(Object.getPrototypeOf(namespace)).toBe(Object.prototype);
    expect(Object.prototype.toString.call(namespace)).toBe("[object CSS]");
    const tag = Object.getOwnPropertyDescriptor(namespace, Symbol.toStringTag);
    expect(tag?.value).toBe("CSS");
    expect(tag?.writable).toBe(false);
    expect(tag?.enumerable).toBe(false);
    expect(tag?.configurable).toBe(true);
    expect(namespace.escape("a b")).toBe("a\\ b");
    expect(namespace.supports("color", "red")).toBe(true);
    expect(namespace.supports("(color: red)")).toBe(true);
    expect(typeof namespace.registerProperty).toBe("function");
  });
});
