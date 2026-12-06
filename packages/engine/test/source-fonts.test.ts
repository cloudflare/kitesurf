// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { scanSourceFonts } from "../../page-script/src/source-scan.ts";

describe("scanSourceFonts outline scoping", () => {
  it("keeps full outlines (including non-Latin) for a real <canvas> element", () => {
    const scan = scanSourceFonts("<canvas width=100 height=100></canvas><p>漢字 한글 →</p>");
    expect(scan.outline).toBe(true);
    expect(scan.outlineNonLatin).toBe(true);
    expect(scan.cjk).toBe(true);
    expect(scan.scripts).toContain("Hang");
  });

  it("ignores <canvas> mentions inside quoted HTML attributes", () => {
    const html = '<a title="Use the HTML <img> or <canvas> element">canvas</a><p>漢字 한글 →</p>';
    const scan = scanSourceFonts(html);
    expect(scan.outline).toBe(false);
    expect(scan.outlineNonLatin).toBe(false);
    expect(scan.cjk).toBe(true);
  });

  it("scales linearly on repeated unclosed <svg tokens", () => {
    const html = "<text>" + "<svg ".repeat(40_000) + ">";
    const started = performance.now();
    scanSourceFonts(html);
    expect(performance.now() - started).toBeLessThan(200);
  });

  it("keeps non-Latin faces lazy when static <svg><text> is purely Latin", () => {
    const html =
      "<p>漢字 한글 العربية ∑</p>" +
      '<svg viewBox="0 0 100 20"><text x="0" y="15">Hello 10\u2009px</text></svg>';
    const scan = scanSourceFonts(html);
    expect(scan.outline).toBe(true);
    expect(scan.outlineNonLatin).toBe(false);
    expect(scan.cjk).toBe(true);
  });

  it.each([
    ["CJK in SVG", "<svg><text>漢字</text></svg>"],
    ["Hangul in SVG", "<svg><text>한글</text></svg>"],
    ["symbol in SVG", "<svg><text>→</text></svg>"],
    ["numeric char ref in SVG", "<svg><text>&#x6F22;</text></svg>"],
    ["uncommon named ref in SVG", "<svg><text>&rarr;</text></svg>"],
  ])("requests non-Latin outlines for %s", (_label, html) => {
    const scan = scanSourceFonts(html);
    expect(scan.outline).toBe(true);
    expect(scan.outlineNonLatin).toBe(true);
  });

  it("ignores <text> outside <svg> blocks", () => {
    const scan = scanSourceFonts("<svg><rect/></svg><text>outside</text>");
    expect(scan.outline).toBe(false);
    expect(scan.outlineNonLatin).toBe(false);
  });

  it("handles quoted attribute edge cases for <svg> and <canvas>", () => {
    const svgAttrGt = scanSourceFonts('<svg data-x="a/>b"><text>漢</text></svg>');
    expect(svgAttrGt.outline).toBe(true);
    expect(svgAttrGt.outlineNonLatin).toBe(true);

    const unquotedQuote = scanSourceFonts('<div data=a"b><canvas></canvas></div>');
    expect(unquotedQuote.outline).toBe(true);
    expect(unquotedQuote.outlineNonLatin).toBe(true);

    const quotedCloseTag = scanSourceFonts('<div title="</x><canvas>">t</div>');
    expect(quotedCloseTag.outline).toBe(false);
    expect(quotedCloseTag.outlineNonLatin).toBe(false);
  });
});
