// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Verifies CSSOM "serialize an identifier" in cssEscape.
// https://drafts.csswg.org/cssom/#serialize-an-identifier
import { expect, test } from "vitest";
import { cssEscape } from "../src/util/strings.js";

test("coerces primitives and preserves empty strings", () => {
  expect(cssEscape(true)).toBe("true");
  expect(cssEscape(false)).toBe("false");
  expect(cssEscape(null)).toBe("null");
  expect(cssEscape(undefined)).toBe("undefined");
  expect(cssEscape(123)).toBe("\\31 23");
  expect(cssEscape("")).toBe("");
});

test("replaces NUL with U+FFFD and preserves literal U+FFFD", () => {
  expect(cssEscape("\0")).toBe("\uFFFD");
  expect(cssEscape("a\0")).toBe("a\uFFFD");
  expect(cssEscape("\0b")).toBe("\uFFFDb");
  expect(cssEscape("a\0b")).toBe("a\uFFFDb");
  expect(cssEscape("\uFFFD")).toBe("\uFFFD");
  expect(cssEscape("a\uFFFDb")).toBe("a\uFFFDb");
});

test("hex-escapes leading digits and hyphen followed by digit", () => {
  for (let d = 0; d <= 9; d++) {
    expect(cssEscape(`${d}a`)).toBe(`\\3${d} a`);
    expect(cssEscape(`-${d}a`)).toBe(`-\\3${d} a`);
    expect(cssEscape(`a${d}b`)).toBe(`a${d}b`);
  }
  expect(cssEscape("123-item")).toBe("\\31 23-item");
  expect(cssEscape("550e8400-e29b-41d4-a716-446655440000")).toBe(
    "\\35 50e8400-e29b-41d4-a716-446655440000",
  );
});

test("escapes a single hyphen but preserves multi-character hyphen prefixes", () => {
  expect(cssEscape("-")).toBe("\\-");
  expect(cssEscape("--")).toBe("--");
  expect(cssEscape("--a")).toBe("--a");
  expect(cssEscape("-a")).toBe("-a");
});

test("hex-escapes ASCII control characters U+0001..U+001F and U+007F", () => {
  expect(cssEscape("\x01\x02\x1e\x1f")).toBe("\\1 \\2 \\1e \\1f ");
  expect(cssEscape("\x7f")).toBe("\\7f ");
  expect(cssEscape("a\nb\tc")).toBe("a\\a b\\9 c");
});

test("preserves non-ASCII code points, astral characters, and lone surrogates verbatim", () => {
  expect(cssEscape("\x80\x2d\x5f\xa9")).toBe("\x80\x2d\x5f\xa9");
  expect(cssEscape("\x7f\x80\x81\x9f\xa0")).toBe("\\7f \x80\x81\x9f\xa0");
  expect(cssEscape("hello\u1234world")).toBe("hello\u1234world");
  expect(cssEscape("café")).toBe("café");
  expect(cssEscape("\uD834\uDF06")).toBe("\uD834\uDF06");
  expect(cssEscape("\uD834")).toBe("\uD834");
  expect(cssEscape("\uDF06")).toBe("\uDF06");
});

test("backslash-escapes ASCII punctuation and preserves safe identifier characters", () => {
  expect(cssEscape("abcdefghijklmnopqrstuvwxyz")).toBe("abcdefghijklmnopqrstuvwxyz");
  expect(cssEscape("ABCDEFGHIJKLMNOPQRSTUVWXYZ")).toBe("ABCDEFGHIJKLMNOPQRSTUVWXYZ");
  expect(cssEscape("a0123456789_-b")).toBe("a0123456789_-b");
  expect(cssEscape("hello\\world")).toBe("hello\\\\world");
  expect(cssEscape("\x20\x21xy")).toBe("\\ \\!xy");
  expect(cssEscape("item:1.2[0]#x")).toBe("item\\:1\\.2\\[0\\]\\#x");
});
