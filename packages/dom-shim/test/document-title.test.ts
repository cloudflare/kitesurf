// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { expect, it } from "vitest";
import { stripAndCollapseAsciiWhitespace } from "../src/util/strings.js";

it("strips leading/trailing and collapses internal ASCII whitespace", () => {
  expect(stripAndCollapseAsciiWhitespace("\n   A   B\t C \n")).toBe("A B C");
  expect(stripAndCollapseAsciiWhitespace("  two\t\tspaces  ")).toBe("two spaces");
  expect(stripAndCollapseAsciiWhitespace("\r\n\f\t hello \r\f\n\t world \t\r\n")).toBe(
    "hello world",
  );
});

it("returns an empty string for empty or ASCII-whitespace-only input", () => {
  expect(stripAndCollapseAsciiWhitespace("")).toBe("");
  expect(stripAndCollapseAsciiWhitespace(" \t\n\f\r ")).toBe("");
});

it("preserves non-ASCII whitespace and vertical tab", () => {
  expect(stripAndCollapseAsciiWhitespace("a\u00a0b")).toBe("a\u00a0b");
  expect(stripAndCollapseAsciiWhitespace("  \u00a0a\u00a0\u00a0b\u00a0  ")).toBe(
    "\u00a0a\u00a0\u00a0b\u00a0",
  );
  expect(stripAndCollapseAsciiWhitespace("\u000ba\u000bb\u2003c")).toBe("\u000ba\u000bb\u2003c");
});
