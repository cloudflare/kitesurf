// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { normalizeMediaQueryList, serializeMediaQuery } from "../src/cssom-rules.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  CSSRuleList,
  MediaQueryListEvent,
  StyleSheetList,
  createMatchMedia,
  evaluateMediaQueryList,
} from "../src/media-query-cssom.js";
import type { MediaEnvironment } from "../src/media-query-cssom.js";
import {
  appendMediaListMedium,
  createCssSupports,
  cssEscape,
  deleteMediaListMedium,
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
} from "../src/cssom-compat.js";

function mediaEnv(overrides: Partial<MediaEnvironment> = {}): MediaEnvironment {
  return { getWidth: () => 1024, getHeight: () => 768, ...overrides };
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
  ];

  it("serializes each query", () => {
    for (const [input, expected] of cases) {
      expect(serializeMediaQuery(input), input).toBe(expected);
    }
  });

  it("normalizes a query list", () => {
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

  it("keeps case inside quoted strings", () => {
    expect(serializeMediaQuery('(min-width: 1px) and (color: "RED")')).toBe(
      '(min-width: 1px) and (color: "RED")',
    );
  });
});

describe("MediaQueryList.media", () => {
  it("serializes the normalized media query list", () => {
    const controller = createMatchMedia(mediaEnv());
    expect(controller.matchMedia("all and (min-width: 1px)").media).toBe("(min-width: 1px)");
    expect(controller.matchMedia("SCREEN and (MIN-WIDTH:10px)").media).toBe(
      "screen and (min-width: 10px)",
    );
    expect(controller.matchMedia("screen, print").media).toBe("screen, print");
  });

  it("serializes an invalid query as not all", () => {
    const controller = createMatchMedia(mediaEnv());
    expect(controller.matchMedia("screen and").media).toBe("not all");
    expect(controller.matchMedia("(min-width: 1px").media).toBe("not all");
  });

  it("keeps the empty query empty and matching", () => {
    const controller = createMatchMedia(mediaEnv());
    const list = controller.matchMedia("");
    expect(list.media).toBe("");
    expect(list.matches).toBe(true);
  });
});

describe("aspect-ratio media features", () => {
  const env = mediaEnv();

  it("compares against the viewport ratio", () => {
    expect(evaluateMediaQueryList("(aspect-ratio: 4/3)", env)).toBe(true);
    expect(evaluateMediaQueryList("(aspect-ratio: 16/9)", env)).toBe(false);
    expect(evaluateMediaQueryList("(min-aspect-ratio: 1/1)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-aspect-ratio: 2/1)", env)).toBe(false);
    expect(evaluateMediaQueryList("(max-aspect-ratio: 2/1)", env)).toBe(true);
    expect(evaluateMediaQueryList("(max-aspect-ratio: 1/1)", env)).toBe(false);
    expect(evaluateMediaQueryList("(device-aspect-ratio: 4/3)", env)).toBe(true);
  });

  it("supports range syntax", () => {
    expect(evaluateMediaQueryList("(aspect-ratio >= 4/3)", env)).toBe(true);
    expect(evaluateMediaQueryList("(aspect-ratio > 4/3)", env)).toBe(false);
    expect(evaluateMediaQueryList("(aspect-ratio = 4/3)", env)).toBe(true);
    expect(evaluateMediaQueryList("(1/1 <= aspect-ratio <= 2/1)", env)).toBe(true);
  });

  it("rejects a zero or negative denominator", () => {
    // Negative control: an invalid ratio never matches.
    expect(evaluateMediaQueryList("(aspect-ratio: 1/0)", env)).toBe(false);
    expect(evaluateMediaQueryList("(min-aspect-ratio: 1/0)", env)).toBe(false);
    expect(evaluateMediaQueryList("(aspect-ratio: -4/3)", env)).toBe(false);
  });
});

describe("CSSRuleList and StyleSheetList instances", () => {
  it("builds a real CSSRuleList over an array", () => {
    const rules = [fakeRule("a { }"), fakeRule("b { }")];
    const list = new CSSRuleList(rules);
    expect(list).toBeInstanceOf(CSSRuleList);
    expect(list.length).toBe(2);
    expect(list.item(0)).toBe(rules[0]);
    expect(list[0]).toBe(rules[0]);
    expect(list.item(-1)).toBeNull();
    expect(list.item(999)).toBeNull();
    expect([...list]).toEqual(rules);
    // The list tracks the backing array, not a copy.
    rules.push(fakeRule("c { }"));
    expect(list.length).toBe(3);
    expect(list[2]).toBe(rules[2]);
  });

  it("builds a real StyleSheetList over an array", () => {
    const sheets = [fakeSheet()];
    const list = new StyleSheetList(sheets);
    expect(list).toBeInstanceOf(StyleSheetList);
    expect(list.length).toBe(1);
    expect(list.item(0)).toBe(sheets[0]);
    expect(list.item(-1)).toBeNull();
    expect(list.item(999)).toBeNull();
    expect([...list]).toEqual(sheets);
  });

  it("stays unconstructible without a source", () => {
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
  it("requires one argument and exposes length 1", () => {
    expect(cssEscape.length).toBe(1);
    expect(cssEscape.name).toBe("escape");
    expect(() => Reflect.apply(cssEscape, undefined, [])).toThrow(TypeError);
    expect(() => escapeValue(Symbol("x"))).toThrow(TypeError);
  });

  it("stringifies primitives", () => {
    expect(escapeValue(true)).toBe("true");
    expect(escapeValue(false)).toBe("false");
    expect(escapeValue(null)).toBe("null");
    expect(escapeValue(undefined)).toBe("undefined");
    expect(escapeValue(123)).toBe("\\31 23");
    expect(cssEscape("")).toBe("");
  });

  it("replaces null bytes with U+FFFD", () => {
    expect(cssEscape("\0")).toBe("\uFFFD");
    expect(cssEscape("a\0")).toBe("a\uFFFD");
    expect(cssEscape("\0b")).toBe("\uFFFDb");
    expect(cssEscape("a\0b")).toBe("a\uFFFDb");
    expect(cssEscape("\uFFFD")).toBe("\uFFFD");
    expect(cssEscape("a\uFFFDb")).toBe("a\uFFFDb");
  });

  it("escapes leading digits as hex plus a space", () => {
    for (let digit = 0; digit <= 9; digit++) {
      const hex = (0x30 + digit).toString(16);
      expect(cssEscape(`${digit}a`), `${digit}a`).toBe(`\\${hex} a`);
      expect(cssEscape(`-${digit}a`), `-${digit}a`).toBe(`-\\${hex} a`);
      expect(cssEscape(`a${digit}b`), `a${digit}b`).toBe(`a${digit}b`);
    }
    expect(cssEscape("000")).toBe("\\30 00");
  });

  it("keeps the double dash and escapes a lone dash", () => {
    expect(cssEscape("--a")).toBe("--a");
    expect(cssEscape("-")).toBe("\\-");
  });

  it("escapes controls and preserves code points at or above U+0080", () => {
    expect(cssEscape("\u0001\u0002\u001e\u001f")).toBe("\\1 \\2 \\1e \\1f ");
    expect(cssEscape("\u007f\u0080")).toBe("\\7f \u0080");
    expect(cssEscape("\u0080-\u00a9")).toBe("\u0080-\u00a9");
    expect(cssEscape("\u00a0\u00a1\u00a2")).toBe("\u00a0\u00a1\u00a2");
    expect(cssEscape("a0123456789b")).toBe("a0123456789b");
    expect(cssEscape("abcdefghijklmnopqrstuvwxyz")).toBe("abcdefghijklmnopqrstuvwxyz");
    expect(cssEscape("ABCDEFGHIJKLMNOPQRSTUVWXYZ")).toBe("ABCDEFGHIJKLMNOPQRSTUVWXYZ");
    expect(cssEscape("hello\\world")).toBe("hello\\\\world");
    expect(cssEscape("hello\u1234world")).toBe("hello\u1234world");
    expect(cssEscape("\u0020\u0021xy")).toBe("\\ \\!xy");
  });

  it("preserves astral pairs and lone surrogates", () => {
    expect(cssEscape("\uD834\uDF06")).toBe("\uD834\uDF06");
    expect(cssEscape("\uDF06")).toBe("\uDF06");
    expect(cssEscape("\uD834")).toBe("\uD834");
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
  it("requires an argument and exposes length 1", () => {
    expect(supports.length).toBe(1);
    expect(() => callSupports([])).toThrow(TypeError);
  });

  it("accepts valid two-argument declarations", () => {
    expect(supports("color", "red")).toBe(true);
    expect(supports("display", "block")).toBe(true);
    expect(supports("margin", "10px 20px")).toBe(true);
    expect(supports("--my-custom-color", "blue")).toBe(true);
  });

  it("rejects invalid two-argument declarations", () => {
    expect(supports("not-a-real-property", "red")).toBe(false);
    expect(supports("color", "rainbow")).toBe(false);
    expect(supports("display", "10px")).toBe(false);
  });

  it("rejects whitespace around the property name only", () => {
    expect(supports("  color  ", "red")).toBe(false);
    expect(supports("color", "  red  ")).toBe(true);
  });

  it("rejects a top-level bang or semicolon in the value", () => {
    expect(supports("margin-top", "!invalid")).toBe(false);
    expect(supports("color", "red !important")).toBe(false);
    expect(supports("color", "red; display: block")).toBe(false);
    expect(supports("color", "red)")).toBe(false);
    expect(supports(";")).toBe(false);
    expect(supports("--x", "a; b")).toBe(false);
    expect(supports("--x", "var(--y, a;b)")).toBe(true);
    expect(supports("--x", "")).toBe(false);
  });

  it("coerces with WebIDL DOMString and rejects Symbols", () => {
    expect(() => callSupports([Symbol("x")])).toThrow(TypeError);
    expect(() => callSupports(["color", Symbol("x")])).toThrow(TypeError);
  });

  it("evaluates conditions in parentheses", () => {
    expect(supports("(color: red)")).toBe(true);
    expect(supports("(color: rainbow)")).toBe(false);
    expect(supports("(not-a-real-property: red)")).toBe(false);
    expect(supports("(color: red !important)")).toBe(true);
  });

  it("evaluates logical operators", () => {
    expect(supports("not (color: rainbow)")).toBe(true);
    expect(supports("NOT (color: rainbow)")).toBe(true);
    expect(supports("(color: red) and (display: block)")).toBe(true);
    expect(supports("(color: red) or (not-a-real-property: red)")).toBe(true);
    expect(supports("(color: red) and (not-a-real-property: red)")).toBe(false);
    expect(supports("not")).toBe(false);
    expect(supports("(color: red) and")).toBe(false);
    expect(supports("(color: red) or")).toBe(false);
    // Negative control: `not(` is a function token, not the `not` operator.
    expect(supports("not(color: red)")).toBe(false);
    // Negative control: mixing `and` and `or` without parentheses is invalid.
    expect(supports("(color: red) and (display: block) or (color: blue)")).toBe(false);
  });

  it("accepts a bare declaration without parentheses", () => {
    expect(supports("color: red")).toBe(true);
    expect(supports("not-a-real-property: red")).toBe(false);
    expect(supports("color: red; display: block")).toBe(false);
    expect(supports(";")).toBe(false);
  });

  it("evaluates selector, font-tech, and font-format", () => {
    expect(supports("selector(.a)")).toBe(true);
    expect(supports("selector(.b)")).toBe(false);
    expect(supports("font-tech(color-COLRv1)")).toBe(true);
    expect(supports("font-tech(color-SVG)")).toBe(false);
    expect(supports("font-format(woff2)")).toBe(true);
    expect(supports("font-format(woff)")).toBe(false);
    const bare = createCssSupports({ isDeclarationSupported });
    expect(bare("selector(.a)")).toBe(false);
    expect(bare("font-tech(color-COLRv1)")).toBe(false);
    expect(bare("font-format(woff2)")).toBe(false);
  });

  it("uses Kleene three-valued logic", () => {
    expect(supports("not (unknown())")).toBe(false);
    expect(supports("(color: red) or (unknown())")).toBe(true);
    expect(supports("(color: red) and (unknown())")).toBe(false);
    expect(supports("(color: rainbow) or (unknown())")).toBe(false);
  });

  it("evaluates nested conditions within the depth cap", () => {
    expect(supports("(((color: red)))")).toBe(true);
    expect(supports("not (not (color: red))")).toBe(true);
    const nested = "(".repeat(60) + "color: red" + ")".repeat(60);
    expect(supports(nested)).toBe(true);
    const tooDeep = "(".repeat(70) + "color: red" + ")".repeat(70);
    expect(supports(tooDeep)).toBe(false);
    const tooLong = "(".repeat(1) + "color: red".padEnd(32769, " ") + ")";
    expect(supports(tooLong)).toBe(false);
  });

  it("validates property names strictly", () => {
    for (const name of ["color", "-webkit-transform", "--custom", "_x"]) {
      expect(isValidCssPropertyName(name), name).toBe(true);
    }
    for (const name of ["", "  color  ", "1color", "color:red", "co lor", "--", "--a b"]) {
      expect(isValidCssPropertyName(name), name).toBe(false);
    }
  });
});

describe("MediaList helpers", () => {
  it("parses and normalizes a media query list", () => {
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

  it("parses one medium, or null for an empty value or a comma list", () => {
    expect(parseMediaListSingleQuery("SCREEN")).toBe("screen");
    expect(parseMediaListSingleQuery(" screen ")).toBe("screen");
    expect(parseMediaListSingleQuery("bad$")).toBe("not all");
    expect(parseMediaListSingleQuery("screen, print")).toBeNull();
    expect(parseMediaListSingleQuery("")).toBeNull();
    expect(parseMediaListSingleQuery("   ")).toBeNull();
  });

  it("appends one normalized medium and deduplicates", () => {
    const media = parseMediaListText("screen");
    expect(appendMediaListMedium(media, "print")).toBe(true);
    expect(media).toEqual(["screen", "print"]);
    expect(appendMediaListMedium(media, "SCREEN")).toBe(false);
    expect(media).toEqual(["screen", "print"]);
    expect(appendMediaListMedium(media, "bad$")).toBe(true);
    expect(media).toEqual(["screen", "print", "not all"]);
  });

  it("ignores a comma list and an empty medium", () => {
    const media = parseMediaListText("screen");
    expect(appendMediaListMedium(media, "screen, print")).toBe(false);
    expect(appendMediaListMedium(media, "")).toBe(false);
    expect(appendMediaListMedium(media, "   ")).toBe(false);
    expect(media).toEqual(["screen"]);
    const empty: string[] = [];
    expect(appendMediaListMedium(empty, "screen, print")).toBe(false);
    expect(empty).toEqual([]);
  });

  it("deletes by normalized form", () => {
    const media = parseMediaListText("screen, print");
    expect(deleteMediaListMedium(media, "SCREEN")).toBe(true);
    expect(media).toEqual(["print"]);
    const invalid = parseMediaListText("screen, bad$");
    expect(deleteMediaListMedium(invalid, "bad$")).toBe(true);
    expect(invalid).toEqual(["screen"]);
  });

  it("removes every duplicate of the parsed medium", () => {
    const media = ["screen", "print", "screen"];
    expect(deleteMediaListMedium(media, "screen")).toBe(true);
    expect(media).toEqual(["print"]);
  });

  it("throws NotFoundError when the medium is absent", () => {
    const media = parseMediaListText("screen");
    expectNotFoundError(() => deleteMediaListMedium(media, "print"));
    expectNotFoundError(() => deleteMediaListMedium(media, "bad$"));
    expectNotFoundError(() => deleteMediaListMedium(media, "screen, print"));
    expect(media).toEqual(["screen"]);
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

describe("media query units, boolean features, and MQ4 conditions", () => {
  const env = mediaEnv();

  it("parses CSS physical and font-relative units", () => {
    expect(evaluateMediaQueryList("(min-width: 1in)", env)).toBe(true);
    expect(evaluateMediaQueryList("(max-width: 1in)", env)).toBe(false);
    expect(evaluateMediaQueryList("(min-width: 1cm)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1mm)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1q)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1pt)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1pc)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1ch)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1ex)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1vmin)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1vmax)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 1IN)", env)).toBe(true);
    expect(evaluateMediaQueryList("(width: 0)", env)).toBe(false);
    expect(evaluateMediaQueryList("(width: 0px)", env)).toBe(false);
  });

  it("accepts the x resolution unit case-insensitively", () => {
    expect(evaluateMediaQueryList("(resolution: 1x)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-resolution: 2x)", env)).toBe(false);
    expect(evaluateMediaQueryList("(min-resolution: 96DPI)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-resolution: 1DPPX)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-resolution: 37.7953DPCM)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-resolution: -1dppx)", env)).toBe(false);
  });

  it("evaluates boolean media features", () => {
    expect(evaluateMediaQueryList("(width)", env)).toBe(true);
    expect(evaluateMediaQueryList("(height)", env)).toBe(true);
    expect(evaluateMediaQueryList("(aspect-ratio)", env)).toBe(true);
    expect(evaluateMediaQueryList("(color)", env)).toBe(true);
    expect(evaluateMediaQueryList("(monochrome)", env)).toBe(false);
    expect(evaluateMediaQueryList("(orientation)", env)).toBe(true);
    expect(evaluateMediaQueryList("(hover)", env)).toBe(true);
    expect(evaluateMediaQueryList("(any-hover)", env)).toBe(true);
    expect(evaluateMediaQueryList("(pointer)", env)).toBe(true);
    expect(evaluateMediaQueryList("(resolution)", env)).toBe(true);
    expect(evaluateMediaQueryList("(prefers-reduced-motion)", env)).toBe(false);
    expect(evaluateMediaQueryList("(prefers-contrast)", env)).toBe(false);
    expect(evaluateMediaQueryList("(forced-colors)", env)).toBe(false);
    // Negative control: a zero-sized viewport has no width, height, or ratio.
    const empty = mediaEnv({ getWidth: () => 0, getHeight: () => 0 });
    expect(evaluateMediaQueryList("(width)", empty)).toBe(false);
    expect(evaluateMediaQueryList("(height)", empty)).toBe(false);
    expect(evaluateMediaQueryList("(aspect-ratio)", empty)).toBe(false);
    expect(evaluateMediaQueryList("(color)", mediaEnv({ getColorBits: () => 0 }))).toBe(false);
  });

  it("evaluates monochrome with a zero bit depth", () => {
    expect(evaluateMediaQueryList("(monochrome: 0)", env)).toBe(true);
    expect(evaluateMediaQueryList("(monochrome: 1)", env)).toBe(false);
    expect(evaluateMediaQueryList("(min-monochrome: 1)", env)).toBe(false);
    expect(evaluateMediaQueryList("(max-monochrome: 0)", env)).toBe(true);
  });

  it("evaluates MQ4 conditions with or and nested not", () => {
    expect(evaluateMediaQueryList("not (min-width: 1000px)", env)).toBe(false);
    expect(evaluateMediaQueryList("not (min-width: 2000px)", env)).toBe(true);
    expect(evaluateMediaQueryList("((min-width: 100px) or (max-width: 50px))", env)).toBe(true);
    expect(evaluateMediaQueryList("((min-width: 2000px) or (max-width: 50px))", env)).toBe(false);
    expect(evaluateMediaQueryList("(min-width: 100px) or (max-width: 50px)", env)).toBe(true);
    expect(evaluateMediaQueryList("(min-width: 2000px) or (max-width: 50px)", env)).toBe(false);
    expect(evaluateMediaQueryList("(min-width: 100px) and (max-width: 2000px)", env)).toBe(true);
    expect(evaluateMediaQueryList("not ((min-width: 2000px) or (max-width: 50px))", env)).toBe(
      true,
    );
    expect(evaluateMediaQueryList("NOT (min-width: 2000px)", env)).toBe(true);
    expect(evaluateMediaQueryList("screen and (min-width: 600px)", env)).toBe(true);
    // Negative control: `and` and `or` never mix at one level.
    expect(evaluateMediaQueryList("(min-width: 1px) and (color) or (monochrome)", env)).toBe(false);
  });

  it("treats an invalid query as not all, even under not", () => {
    // Regression: `not bad$` used to negate a failed parse into true.
    expect(evaluateMediaQueryList("not bad$", env)).toBe(false);
    expect(evaluateMediaQueryList("bad$", env)).toBe(false);
    expect(evaluateMediaQueryList("screen and", env)).toBe(false);
    expect(evaluateMediaQueryList("not (min-width: banana)", env)).toBe(false);
    expect(evaluateMediaQueryList("not (unknown())", env)).toBe(false);
    // Negative control: the empty query list still matches.
    expect(evaluateMediaQueryList("", env)).toBe(true);
    expect(evaluateMediaQueryList("   ", env)).toBe(true);
  });

  it("rejects a non-object or Symbol init on MediaQueryListEvent", () => {
    expect(() => Reflect.construct(MediaQueryListEvent, ["change", 5])).toThrow(TypeError);
    expect(() => Reflect.construct(MediaQueryListEvent, ["change", "x"])).toThrow(TypeError);
    expect(() => Reflect.construct(MediaQueryListEvent, ["change", true])).toThrow(TypeError);
    expect(() =>
      Reflect.construct(MediaQueryListEvent, ["change", { media: Symbol("m") }]),
    ).toThrow(TypeError);
    const event = new MediaQueryListEvent("change", null);
    expect(event.media).toBe("");
    expect(event.matches).toBe(false);
    const named = new MediaQueryListEvent("change", { media: "screen", matches: true });
    expect(named.media).toBe("screen");
    expect(named.matches).toBe(true);
  });

  it("accepts an EventListenerObject and deduplicates it", () => {
    let width = 1024;
    const controller = createMatchMedia(mediaEnv({ getWidth: () => width }));
    const list = controller.matchMedia("(min-width: 600px)");
    const seen: Idl.Event[] = [];
    const listener = {
      handleEvent(event: Idl.Event): void {
        seen.push(event);
      },
    };
    list.addListener(listener);
    list.addListener(listener);
    width = 400;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(1);
    list.removeListener(listener);
    width = 1024;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(1);
  });
});

describe("StyleSheet compat helpers", () => {
  function titleOwner(title: string | null): { getAttribute(name: string): string | null } {
    return {
      getAttribute(name: string): string | null {
        return name === "title" ? title : null;
      },
    };
  }

  it("resolves a null, empty, or present title", () => {
    expect(resolveStyleSheetTitle(null)).toBeNull();
    expect(resolveStyleSheetTitle(titleOwner(null))).toBeNull();
    expect(resolveStyleSheetTitle(titleOwner(""))).toBeNull();
    expect(resolveStyleSheetTitle(titleOwner("My Sheet"))).toBe("My Sheet");
  });

  it("installs a live title accessor on the sheet prototype", () => {
    let title: string | null = "";
    const owner = {
      getAttribute(name: string): string | null {
        return name === "title" ? title : null;
      },
    };
    const sheet: { ownerNode?: object | null; readonly title?: string | null } = {
      ownerNode: owner,
    };
    installStyleSheetTitleAccessor(sheet);
    expect(sheet.title).toBeNull();
    title = "My Sheet";
    expect(sheet.title).toBe("My Sheet");
    title = "";
    expect(sheet.title).toBeNull();
    const orphan: { ownerNode?: object | null; readonly title?: string | null } = {};
    installStyleSheetTitleAccessor(orphan);
    expect(orphan.title).toBeNull();
  });

  it("forwards HTMLStyleElement.disabled to the sheet once it exists", () => {
    const proto: object = {};
    installStyleElementDisabledAccessor(proto);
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
  });

  it("patches the prototypes it is given", () => {
    const styleElementProto: object = {};
    const styleSheetProto: object = {};
    patchStyleSheetProperties({
      styleElementPrototype: styleElementProto,
      styleSheetPrototype: styleSheetProto,
    });
    expect(Object.getOwnPropertyDescriptor(styleElementProto, "disabled")).toBeDefined();
    expect(Object.getOwnPropertyDescriptor(styleSheetProto, "title")).toBeDefined();
    // Negative control: a prototype outside the option's two slots is left alone.
    const untouched: object = {};
    expect(() => patchStyleSheetProperties({ mediaListPrototype: untouched })).not.toThrow();
    expect(Object.getOwnPropertyDescriptor(untouched, "disabled")).toBeUndefined();
    expect(Object.getOwnPropertyDescriptor(untouched, "title")).toBeUndefined();
  });
});

describe("DOMQuad compat helpers", () => {
  function point(x: number, y: number): { x: number; y: number } {
    return { x, y };
  }

  it("returns the bounding box of a quad", () => {
    const bounds = normalizeDOMQuadBounds({
      p1: point(10, 20),
      p2: point(40, 20),
      p3: point(40, 60),
      p4: point(10, 60),
    });
    expect(bounds).toEqual({ x: 10, y: 20, width: 30, height: 40 });
  });

  it("normalizes a negative width and height", () => {
    const bounds = normalizeDOMQuadBounds({
      p1: point(10, 20),
      p2: point(-20, 20),
      p3: point(-20, -20),
      p4: point(10, -20),
    });
    expect(bounds).toEqual({ x: -20, y: -20, width: 30, height: 40 });
  });

  it("propagates NaN and Infinity", () => {
    const nan = normalizeDOMQuadBounds({
      p1: point(Number.NaN, 0),
      p2: point(1, 1),
      p3: point(2, 2),
      p4: point(3, 3),
    });
    expect(Number.isNaN(nan.x)).toBe(true);
    expect(Number.isNaN(nan.width)).toBe(true);
    const infinite = normalizeDOMQuadBounds({
      p1: point(Number.POSITIVE_INFINITY, 0),
      p2: point(Number.POSITIVE_INFINITY, 0),
      p3: point(Number.POSITIVE_INFINITY, 0),
      p4: point(Number.POSITIVE_INFINITY, 0),
    });
    expect(infinite.x).toBe(Number.POSITIVE_INFINITY);
    expect(Number.isNaN(infinite.width)).toBe(true);
    expect(infinite.height).toBe(0);
  });

  it("returns a fresh bounds object each call", () => {
    const quad = { p1: point(0, 0), p2: point(1, 0), p3: point(1, 1), p4: point(0, 1) };
    expect(normalizeDOMQuadBounds(quad)).not.toBe(normalizeDOMQuadBounds(quad));
  });

  it("keeps the quad points readonly, enumerable, and configurable", () => {
    const proto: object = {
      get p1(): { x: number; y: number } {
        return point(0, 0);
      },
      get p3(): { x: number; y: number } {
        return point(0, 0);
      },
      get p4(): { x: number; y: number } {
        return point(0, 0);
      },
    };
    Object.defineProperty(proto, "p2", {
      get: () => point(0, 0),
      enumerable: false,
      configurable: true,
    });
    patchDOMQuadCompat(proto);
    for (const name of ["p1", "p2", "p3", "p4"]) {
      const descriptor = Object.getOwnPropertyDescriptor(proto, name);
      expect(descriptor?.enumerable, name).toBe(true);
      expect(descriptor?.configurable, name).toBe(true);
      expect(descriptor?.set, name).toBeUndefined();
      expect(typeof descriptor?.get, name).toBe("function");
    }
    // Negative control: a non-configurable getter is left exactly as it is.
    const frozen: object = {};
    Object.defineProperty(frozen, "p1", {
      get: () => point(0, 0),
      enumerable: false,
      configurable: false,
    });
    expect(() => patchDOMQuadCompat(frozen)).not.toThrow();
    expect(Object.getOwnPropertyDescriptor(frozen, "p1")?.enumerable).toBe(false);
    const bare: object = {};
    patchDOMQuadCompat(bare);
    expect(Object.getOwnPropertyDescriptor(bare, "p1")).toBeUndefined();
  });
});

describe("installCssNamespace and installCssomCompat", () => {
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

  it("installs the namespace and the stylesheet patches together", () => {
    const target: Record<string, unknown> = {};
    const styleElementProto: object = {};
    const styleSheetProto: object = {};
    installCssomCompat(target, {
      cssSupports: supportsCallbacks,
      styleSheet: {
        styleElementPrototype: styleElementProto,
        styleSheetPrototype: styleSheetProto,
      },
    });
    expect(target.CSS).toBeDefined();
    expect(Object.getOwnPropertyDescriptor(styleElementProto, "disabled")).toBeDefined();
    expect(Object.getOwnPropertyDescriptor(styleSheetProto, "title")).toBeDefined();
  });

  it("does nothing without options", () => {
    const target: Record<string, unknown> = {};
    installCssomCompat(target);
    expect(target.CSS).toBeUndefined();
  });
});
