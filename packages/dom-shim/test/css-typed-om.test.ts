// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { CSSStyleValue, CSSUnitValue, StylePropertyMap } from "../src/css-typed-om.js";
import { initState } from "../src/state.js";

// CSSStyleValue.parse needs the canonicalizer the engine supplies.
function canonicalizeInlineStyle(css: string): Array<{ name: string; value: string }> {
  const colon = css.indexOf(":");
  if (colon < 0) return [];
  return [{ name: css.slice(0, colon).trim(), value: css.slice(colon + 1).trim() }];
}

describe("CSS Typed OM table lookups", () => {
  it("does not read Object.prototype keys as border-width keywords", () => {
    initState({} as DomHandle, "about:blank", "", {
      pageUrl: "about:blank",
      initialCookieString: "",
      canonicalizeInlineStyle,
    });
    const parsed = CSSStyleValue.parse("border-top-width", "constructor");
    expect(parsed).not.toBeInstanceOf(CSSUnitValue);
    expect(parsed.toString()).toBe("constructor");
    // Negative control: a real keyword still reifies to pixels.
    expect(CSSStyleValue.parse("border-top-width", "thin").toString()).toBe("1px");
  });

  it("does not read Object.prototype keys as shorthand longhands", () => {
    const declaration = { cssText: "", getPropertyValue: () => "", removeProperty: () => "" };
    const map = new StylePropertyMap(() => declaration);
    expect(() => map.delete("constructor")).not.toThrow();
    expect(() => map.delete("toString")).not.toThrow();
  });
});
