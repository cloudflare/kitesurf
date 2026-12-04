// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";

import { scanSourceFonts } from "../../page-script/src/source-scan.ts";

const SVG_TEXT = "<svg viewBox='0 0 10 10'><text x=1 y=5>Label</text></svg>";

describe("scanSourceFonts outline consumers", () => {
  it("does not count a <canvas> written inside a quoted attribute value", () => {
    const scan = scanSourceFonts(`<p title="Use the HTML <canvas> element">x</p>`);
    expect(scan.outline).toBe(false);
    expect(scan.outlineText).toBeNull();
  });

  it("counts a real <canvas>, and one in a script's markup string", () => {
    for (const html of [
      `<p title="<canvas>">x</p><canvas width=10></canvas>`,
      `<script>document.body.innerHTML = "<canvas></canvas>";</script>`,
    ]) {
      const scan = scanSourceFonts(html);
      expect(scan.outline, html).toBe(true);
      // A canvas may draw any text, so every face keeps its outline file.
      expect(scan.outlineText, html).toBeNull();
    }
  });

  it("names only the faces SVG text uses when it is the only outline consumer", () => {
    const scan = scanSourceFonts(`<p lang=ja>日本語のテキスト ∑ 한국어</p>${SVG_TEXT}`);
    expect(scan.outline).toBe(true);
    expect(scan.cjk).toBe(true);
    expect(scan.cjkRegions).toEqual(["JP"]);
    expect(scan.outlineText).toEqual({
      symbols: false,
      symbols2: false,
      math: false,
      emoji: false,
      cjk: false,
      cjkRegions: [],
      scripts: [],
    });
  });

  it("gives Han in SVG text the page's regional faces", () => {
    const scan = scanSourceFonts(
      `<html lang=ja><svg><svg><g></g></svg><text>漢字 &#x10D0;</text></svg></html>`,
    );
    expect(scan.outlineText?.cjk).toBe(true);
    expect(scan.outlineText?.cjkRegions).toEqual(["JP"]);
    // Text after a nested <svg> still belongs to the outer one.
    expect(scan.outlineText?.scripts).toEqual(["Geor"]);
  });
});
