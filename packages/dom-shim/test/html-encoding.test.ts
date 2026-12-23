// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Covers HTML byte decoding meta charset sniffing and unterminated markup.

import { describe, expect, it } from "vitest";
import { decodeHtmlBytes } from "../src/html-encoding.js";

const SNIFF_INPUT_BYTES = 262_144;

function repeated(pattern: string): Uint8Array {
  return new TextEncoder().encode(pattern.repeat(SNIFF_INPUT_BYTES / pattern.length));
}

describe("decodeHtmlBytes meta charset sniffing", () => {
  // 256 KiB of unterminated markup guards against a quadratic scan that rescans to the
  // end of the buffer from every "<".
  it.each(["<", "<!", "<!--", "<script>"])(
    "returns UTF-8 for 256 KiB of unterminated %s",
    (pattern) => {
      const bytes = repeated(pattern);
      const decoded = decodeHtmlBytes(bytes, "text/html");
      expect(decoded.charset).toBe("utf-8");
      expect(decoded.html.length).toBe(bytes.length);
    },
  );

  it("skips comments and raw text before a meta declaration", () => {
    const html =
      "<head><!-- <meta charset=windows-1251> --><script>x</script>" +
      "<meta charset=windows-1252></head>";
    const decoded = decodeHtmlBytes(new TextEncoder().encode(html), "text/html");
    expect(decoded.charset).toBe("windows-1252");
  });

  it.each(["noscript", "svg", "template"])("reads a declaration inside %s", (tag) => {
    const html = `<${tag}><meta charset=windows-1251></${tag}>`;
    const decoded = decodeHtmlBytes(new TextEncoder().encode(html), "text/html");
    expect(decoded.charset).toBe("windows-1251");
  });

  it.each([
    ["in the head", "<head>", "windows-1251"],
    ["after body content", "<body><p>", "utf-8"],
  ])("handles a declaration past 1 KiB %s", (_name, start, expected) => {
    const html = `${start}<script>${" ".repeat(2000)}</script><meta charset=windows-1251>`;
    const decoded = decodeHtmlBytes(new TextEncoder().encode(html), "text/html");
    expect(decoded.charset).toBe(expected);
  });
});
