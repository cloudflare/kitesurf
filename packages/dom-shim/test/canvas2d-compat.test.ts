// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Canvas 2D compat: spaced text draws, font-state save/restore, and MIME-aware
// toDataURL/toBlob. Negative controls cover the zero-spacing fast path, the
// argument guards, and every export fallback.
import { describe, expect, it } from "vitest";
import type { CanvasExportHooks } from "../src/canvas2d-compat.js";
import {
  installAllCanvas2DCompat,
  installCanvas2DCompat,
  installCanvasExportCompat,
  normalizeCanvasMimeType,
  normalizeCanvasQuality,
  parseFontShorthandModifiers,
  parseFontSizePx,
  resolveSpacingPx,
  segmentGraphemeClusters,
} from "../src/canvas2d-compat.js";

interface FakeProps {
  font: string;
  letterSpacing: string;
  wordSpacing: string;
  fontKerning: string;
  fontStretch: string;
  fontVariantCaps: string;
  textRendering: string;
  textAlign: string;
  direction: string;
}

interface FakeDraw {
  op: string;
  text: string;
  x: number;
  y: number;
}

function defaultProps(): FakeProps {
  return {
    font: "10px sans-serif",
    letterSpacing: "0px",
    wordSpacing: "0px",
    fontKerning: "auto",
    fontStretch: "normal",
    fontVariantCaps: "normal",
    textRendering: "auto",
    textAlign: "start",
    direction: "ltr",
  };
}

class FakeContext {
  props: FakeProps = defaultProps();
  stack: FakeProps[] = [];
  draws: FakeDraw[] = [];
  measures: string[] = [];
  saves = 0;
  restores = 0;
  resets = 0;
  translates: Array<[number, number]> = [];
  scales: Array<[number, number]> = [];
  advances = new Map<string, number>();

  get font(): string {
    return this.props.font;
  }
  set font(value: string) {
    this.props.font = String(value);
  }
  get letterSpacing(): string {
    return this.props.letterSpacing;
  }
  set letterSpacing(value: string) {
    this.props.letterSpacing = String(value);
  }
  get wordSpacing(): string {
    return this.props.wordSpacing;
  }
  set wordSpacing(value: string) {
    this.props.wordSpacing = String(value);
  }
  get fontKerning(): string {
    return this.props.fontKerning;
  }
  set fontKerning(value: string) {
    this.props.fontKerning = String(value);
  }
  get fontStretch(): string {
    return this.props.fontStretch;
  }
  set fontStretch(value: string) {
    this.props.fontStretch = String(value);
  }
  get fontVariantCaps(): string {
    return this.props.fontVariantCaps;
  }
  set fontVariantCaps(value: string) {
    this.props.fontVariantCaps = String(value);
  }
  get textRendering(): string {
    return this.props.textRendering;
  }
  set textRendering(value: string) {
    this.props.textRendering = String(value);
  }
  get textAlign(): string {
    return this.props.textAlign;
  }
  set textAlign(value: string) {
    this.props.textAlign = String(value);
  }
  get direction(): string {
    return this.props.direction;
  }
  set direction(value: string) {
    this.props.direction = String(value);
  }

  fillText(text: string, x: number, y: number, _maxWidth?: number): void {
    this.draws.push({ op: "fill", text: String(text), x: Number(x), y: Number(y) });
  }
  strokeText(text: string, x: number, y: number, _maxWidth?: number): void {
    this.draws.push({ op: "stroke", text: String(text), x: Number(x), y: Number(y) });
  }
  measureText(text: string): { width: number } {
    this.measures.push(text);
    return { width: this.advances.get(text) ?? 1 };
  }
  save(): void {
    this.saves++;
    this.stack.push({ ...this.props });
  }
  restore(): void {
    this.restores++;
    const saved = this.stack.pop();
    if (saved) this.props = saved;
  }
  reset(): void {
    this.resets++;
    this.props = defaultProps();
    this.stack.length = 0;
  }
  translate(x: number, y: number): void {
    this.translates.push([x, y]);
  }
  scale(x: number, y: number): void {
    this.scales.push([x, y]);
  }
}

installCanvas2DCompat(FakeContext.prototype);

function newContext(): FakeContext {
  return new FakeContext();
}

function tick(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 5));
}

describe("resolveSpacingPx", () => {
  it("resolves absolute lengths and font-relative units", () => {
    expect(resolveSpacingPx("0px", 10)).toBe(0);
    expect(resolveSpacingPx("3px", 10)).toBe(3);
    expect(resolveSpacingPx("-1px", 10)).toBe(-1);
    expect(resolveSpacingPx("1PT", 10)).toBeCloseTo(96 / 72);
    expect(resolveSpacingPx("1pc", 10)).toBe(16);
    expect(resolveSpacingPx("1in", 10)).toBe(96);
    expect(resolveSpacingPx("2.54cm", 10)).toBeCloseTo(96);
    expect(resolveSpacingPx("25.4mm", 10)).toBeCloseTo(96);
    expect(resolveSpacingPx("1q", 10)).toBeCloseTo(96 / 101.6);
    expect(resolveSpacingPx("1em", 20)).toBe(20);
    expect(resolveSpacingPx("1rem", 20)).toBe(16);
    expect(resolveSpacingPx("1rem", 20, 32)).toBe(32);
    expect(resolveSpacingPx("1ex", 20)).toBe(10);
    expect(resolveSpacingPx("1ch", 20)).toBe(10);
    expect(resolveSpacingPx("1ic", 20)).toBe(20);
  });

  it("returns zero for keywords, percentages, and layout-dependent units", () => {
    expect(resolveSpacingPx("normal", 10)).toBe(0);
    expect(resolveSpacingPx("10%", 10)).toBe(0);
    expect(resolveSpacingPx("2vw", 10)).toBe(0);
    expect(resolveSpacingPx("", 10)).toBe(0);
    expect(resolveSpacingPx("garbage", 10)).toBe(0);
  });
});

describe("parseFontSizePx", () => {
  it("reads the numeric size out of a serialized font", () => {
    expect(parseFontSizePx("10px sans-serif")).toBe(10);
    expect(parseFontSizePx("italic small-caps bold 20.5px/1.2 serif")).toBe(20.5);
    expect(parseFontSizePx("12pt serif")).toBeCloseTo(16);
    expect(parseFontSizePx("medium serif")).toBe(16);
  });

  it("defaults to 10px when the font is unparseable", () => {
    expect(parseFontSizePx("not-a-font")).toBe(10);
    expect(parseFontSizePx("")).toBe(10);
    expect(parseFontSizePx('10px "unterminated')).toBe(10);
  });
});

describe("parseFontShorthandModifiers", () => {
  it("derives fontVariantCaps and fontStretch from the prefix tokens", () => {
    expect(parseFontShorthandModifiers("31px serif")).toEqual({
      fontVariantCaps: "normal",
      fontStretch: "normal",
    });
    expect(parseFontShorthandModifiers("small-caps condensed 20px serif")).toEqual({
      fontVariantCaps: "small-caps",
      fontStretch: "condensed",
    });
    expect(parseFontShorthandModifiers('italic ultra-expanded 10px "Times New Roman"')).toEqual({
      fontVariantCaps: "normal",
      fontStretch: "ultra-expanded",
    });
  });

  it("ignores family tokens that look like modifiers", () => {
    expect(parseFontShorthandModifiers("10px condensed")).toEqual({
      fontVariantCaps: "normal",
      fontStretch: "normal",
    });
  });
});

describe("segmentGraphemeClusters", () => {
  it("keeps surrogate pairs and emoji whole", () => {
    expect(segmentGraphemeClusters("a👍b")).toEqual(["a", "👍", "b"]);
    expect(segmentGraphemeClusters("")).toEqual([]);
  });
});

describe("text style state", () => {
  it("exposes the spec defaults", () => {
    const ctx = newContext();
    expect(ctx.letterSpacing).toBe("0px");
    expect(ctx.wordSpacing).toBe("0px");
    expect(ctx.fontKerning).toBe("auto");
    expect(ctx.fontStretch).toBe("normal");
    expect(ctx.fontVariantCaps).toBe("normal");
    expect(ctx.textRendering).toBe("auto");
  });

  it("normalizes spacing lengths and ignores invalid values", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1PX";
    expect(ctx.letterSpacing).toBe("1px");
    ctx.letterSpacing = "1EX";
    expect(ctx.letterSpacing).toBe("1ex");
    ctx.wordSpacing = "1EM";
    expect(ctx.wordSpacing).toBe("1em");
    ctx.letterSpacing = "0";
    expect(ctx.letterSpacing).toBe("0px");
    ctx.letterSpacing = "-1px";
    expect(ctx.letterSpacing).toBe("-1px");
    for (const invalid of ["0s", "1min", "1deg", "1pp", "initial", "inherit", "normal", "none"]) {
      ctx.letterSpacing = invalid;
      expect(ctx.letterSpacing).toBe("-1px");
    }
    for (const invalid of [NaN, Infinity, -Infinity]) {
      Reflect.set(ctx, "letterSpacing", invalid);
      expect(ctx.letterSpacing).toBe("-1px");
    }
  });

  it("accepts exact enum values and ignores mixed case or unknown values", () => {
    const ctx = newContext();
    ctx.fontKerning = "none";
    expect(ctx.fontKerning).toBe("none");
    ctx.fontKerning = "NoNe";
    expect(ctx.fontKerning).toBe("none");
    ctx.fontStretch = "ultra-expanded";
    expect(ctx.fontStretch).toBe("ultra-expanded");
    ctx.fontStretch = "ulTra-condensed";
    expect(ctx.fontStretch).toBe("ultra-expanded");
    ctx.fontStretch = "abcd";
    expect(ctx.fontStretch).toBe("ultra-expanded");
    ctx.fontVariantCaps = "all-petite-caps";
    expect(ctx.fontVariantCaps).toBe("all-petite-caps");
    ctx.fontVariantCaps = "Small-Caps";
    expect(ctx.fontVariantCaps).toBe("all-petite-caps");
    ctx.textRendering = "geometricPrecision";
    expect(ctx.textRendering).toBe("geometricPrecision");
    ctx.textRendering = "optimizespeed";
    expect(ctx.textRendering).toBe("geometricPrecision");
  });

  it("restores every text-style field across nested save and restore", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    ctx.wordSpacing = "2px";
    ctx.fontKerning = "none";
    ctx.fontStretch = "condensed";
    ctx.fontVariantCaps = "small-caps";
    ctx.textRendering = "optimizeSpeed";
    ctx.save();
    ctx.letterSpacing = "3px";
    ctx.wordSpacing = "4px";
    ctx.fontKerning = "normal";
    ctx.fontStretch = "expanded";
    ctx.fontVariantCaps = "unicase";
    ctx.textRendering = "auto";
    ctx.save();
    ctx.letterSpacing = "5px";
    ctx.wordSpacing = "6px";
    ctx.fontKerning = "auto";
    ctx.fontStretch = "ultra-expanded";
    ctx.fontVariantCaps = "titling-caps";
    ctx.textRendering = "optimizeLegibility";
    ctx.restore();
    expect(ctx.letterSpacing).toBe("3px");
    expect(ctx.wordSpacing).toBe("4px");
    expect(ctx.fontKerning).toBe("normal");
    expect(ctx.fontStretch).toBe("expanded");
    expect(ctx.fontVariantCaps).toBe("unicase");
    expect(ctx.textRendering).toBe("auto");
    ctx.restore();
    expect(ctx.letterSpacing).toBe("1px");
    expect(ctx.wordSpacing).toBe("2px");
    expect(ctx.fontKerning).toBe("none");
    expect(ctx.fontStretch).toBe("condensed");
    expect(ctx.fontVariantCaps).toBe("small-caps");
    expect(ctx.textRendering).toBe("optimizeSpeed");
  });

  it("treats an empty-stack restore as a no-op", () => {
    const ctx = newContext();
    ctx.letterSpacing = "4px";
    ctx.fontKerning = "none";
    expect(() => ctx.restore()).not.toThrow();
    expect(ctx.letterSpacing).toBe("4px");
    expect(ctx.fontKerning).toBe("none");
    expect(ctx.restores).toBe(1);
  });

  it("resets state, clears the stack, and restores defaults", () => {
    const ctx = newContext();
    ctx.letterSpacing = "5px";
    ctx.fontKerning = "none";
    ctx.fontStretch = "condensed";
    ctx.save();
    ctx.letterSpacing = "6px";
    ctx.reset();
    expect(ctx.letterSpacing).toBe("0px");
    expect(ctx.wordSpacing).toBe("0px");
    expect(ctx.fontKerning).toBe("auto");
    expect(ctx.fontStretch).toBe("normal");
    expect(ctx.fontVariantCaps).toBe("normal");
    expect(ctx.textRendering).toBe("auto");
    ctx.restore();
    expect(ctx.letterSpacing).toBe("0px");
  });

  it("resets fontVariantCaps and fontStretch on a new font but keeps the rest", () => {
    const ctx = newContext();
    ctx.fontVariantCaps = "small-caps";
    ctx.fontStretch = "expanded";
    ctx.fontKerning = "none";
    ctx.textRendering = "optimizeLegibility";
    ctx.letterSpacing = "1em";
    ctx.wordSpacing = "2px";
    ctx.font = "31px serif";
    expect(ctx.fontVariantCaps).toBe("normal");
    expect(ctx.fontStretch).toBe("normal");
    expect(ctx.fontKerning).toBe("none");
    expect(ctx.textRendering).toBe("optimizeLegibility");
    expect(ctx.letterSpacing).toBe("1em");
    expect(ctx.wordSpacing).toBe("2px");
  });

  it("keeps the variant reset when the same font is assigned again", () => {
    const ctx = newContext();
    ctx.font = "10px sans-serif";
    ctx.fontVariantCaps = "small-caps";
    ctx.font = "10px sans-serif";
    expect(ctx.fontVariantCaps).toBe("normal");
  });

  it("syncs fontVariantCaps and fontStretch from the shorthand", () => {
    const ctx = newContext();
    ctx.font = "small-caps condensed 20px serif";
    expect(ctx.fontVariantCaps).toBe("small-caps");
    expect(ctx.fontStretch).toBe("condensed");
  });

  it("leaves all state untouched for an invalid font", () => {
    const ctx = newContext();
    ctx.fontVariantCaps = "small-caps";
    ctx.fontStretch = "expanded";
    ctx.fontKerning = "none";
    ctx.font = "not-a-font";
    expect(ctx.fontVariantCaps).toBe("small-caps");
    expect(ctx.fontStretch).toBe("expanded");
    expect(ctx.fontKerning).toBe("none");
  });
});

describe("spaced text drawing", () => {
  it("takes the direct fast path when both spacings are zero", () => {
    const ctx = newContext();
    ctx.fillText("Hello", 10, 20);
    ctx.strokeText("Hello", 10, 20);
    expect(ctx.draws).toEqual([
      { op: "fill", text: "Hello", x: 10, y: 20 },
      { op: "stroke", text: "Hello", x: 10, y: 20 },
    ]);
    expect(ctx.measures).toHaveLength(0);
    expect(ctx.saves).toBe(0);
    expect(ctx.restores).toBe(0);
    expect(ctx.translates).toHaveLength(0);
  });

  it("emits one draw per cluster with the letterSpacing advance", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    ctx.advances.set("a", 2);
    ctx.advances.set("b", 3);
    ctx.fillText("ab", 10, 20);
    expect(ctx.draws).toEqual([
      { op: "fill", text: "a", x: 0, y: 0 },
      { op: "fill", text: "b", x: 3, y: 0 },
    ]);
    expect(ctx.translates).toEqual([[10, 20]]);
    expect(ctx.saves).toBe(1);
    expect(ctx.restores).toBe(1);
    expect(ctx.letterSpacing).toBe("1px");
    expect(ctx.textAlign).toBe("start");
  });

  it("applies wordSpacing only to space clusters", () => {
    const ctx = newContext();
    ctx.wordSpacing = "4px";
    ctx.advances.set("a", 1);
    ctx.advances.set(" ", 1);
    ctx.advances.set("b", 1);
    ctx.fillText("a b", 0, 0);
    expect(ctx.draws.map((draw) => [draw.text, draw.x])).toEqual([
      ["a", 0],
      [" ", 1],
      ["b", 6],
    ]);
  });

  it("honors negative letterSpacing", () => {
    const ctx = newContext();
    ctx.letterSpacing = "-1px";
    ctx.advances.set("a", 3);
    ctx.advances.set("b", 3);
    ctx.fillText("ab", 0, 0);
    expect(ctx.draws.map((draw) => draw.x)).toEqual([0, 2]);
  });

  it("re-resolves font-relative spacing after a font change", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1em";
    ctx.advances.set("a", 1);
    ctx.fillText("aa", 0, 0);
    expect(ctx.draws[1].x).toBe(11);
    ctx.draws.length = 0;
    ctx.font = "20px serif";
    ctx.fillText("aa", 0, 0);
    expect(ctx.draws[1].x).toBe(21);
  });

  it("offsets clusters by textAlign and direction", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    ctx.advances.set("a", 3);
    const firstX = (): number => ctx.draws[0].x;
    ctx.textAlign = "center";
    ctx.fillText("aa", 0, 0);
    expect(firstX()).toBe(-4);
    ctx.draws.length = 0;
    ctx.textAlign = "right";
    ctx.fillText("aa", 0, 0);
    expect(firstX()).toBe(-8);
    ctx.draws.length = 0;
    ctx.textAlign = "end";
    ctx.fillText("aa", 0, 0);
    expect(firstX()).toBe(-8);
    ctx.draws.length = 0;
    ctx.direction = "rtl";
    ctx.textAlign = "start";
    ctx.fillText("aa", 0, 0);
    expect(firstX()).toBe(-8);
    ctx.draws.length = 0;
    ctx.textAlign = "end";
    ctx.fillText("aa", 0, 0);
    expect(firstX()).toBe(0);
  });

  it("scales horizontally when maxWidth is narrower than the spaced run", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    ctx.advances.set("a", 4);
    ctx.advances.set("b", 4);
    ctx.fillText("ab", 0, 0, 5);
    expect(ctx.scales).toEqual([[0.5, 1]]);
    ctx.scales.length = 0;
    ctx.draws.length = 0;
    ctx.fillText("ab", 0, 0, 10);
    expect(ctx.scales).toHaveLength(0);
  });

  it("ignores non-finite coordinates and unusable maxWidth while spacing is set", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    Reflect.apply(ctx.fillText, ctx, ["a", NaN, 0]);
    Reflect.apply(ctx.fillText, ctx, ["a", 0, Infinity]);
    Reflect.apply(ctx.fillText, ctx, ["a", 0, 0, NaN]);
    Reflect.apply(ctx.fillText, ctx, ["a", 0, 0, 0]);
    Reflect.apply(ctx.strokeText, ctx, ["a", 0, 0, -5]);
    expect(ctx.draws).toHaveLength(0);
    expect(ctx.measures).toHaveLength(0);
  });

  it("throws TypeError when fewer than three arguments are passed", () => {
    const ctx = newContext();
    expect(() => Reflect.apply(ctx.fillText, ctx, ["a", 1])).toThrow(TypeError);
    expect(() => Reflect.apply(ctx.strokeText, ctx, ["a"])).toThrow(TypeError);
  });

  it("draws nothing for empty text while spacing is set", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    ctx.fillText("", 0, 0);
    expect(ctx.draws).toHaveLength(0);
  });

  it("keeps surrogate pairs and emoji as single clusters", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    ctx.advances.set("a", 1);
    ctx.advances.set("👍", 2);
    ctx.fillText("a👍", 0, 0);
    expect(ctx.draws.map((draw) => draw.text)).toEqual(["a", "👍"]);
    expect(ctx.measures).toEqual(["a", "👍"]);
  });

  it("measures a repeated cluster once per call", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    ctx.advances.set("a", 1);
    ctx.fillText("aaa", 0, 0);
    expect(ctx.measures).toEqual(["a"]);
    expect(ctx.draws).toHaveLength(3);
  });

  it("falls back to one native draw above the cluster cap", () => {
    const ctx = newContext();
    ctx.letterSpacing = "1px";
    const text = "a".repeat(513);
    ctx.fillText(text, 5, 6);
    expect(ctx.draws).toEqual([{ op: "fill", text, x: 5, y: 6 }]);
    expect(ctx.measures).toHaveLength(0);
    expect(ctx.saves).toBe(0);
    ctx.draws.length = 0;
    ctx.fillText("a".repeat(512), 0, 0);
    expect(ctx.draws).toHaveLength(512);
  });

  it("strokeText splits clusters too", () => {
    const ctx = newContext();
    ctx.wordSpacing = "3px";
    ctx.advances.set("a", 1);
    ctx.advances.set(" ", 1);
    ctx.strokeText("a ", 0, 0);
    expect(ctx.draws.map((draw) => draw.op)).toEqual(["stroke", "stroke"]);
  });
});

interface EncodeCall {
  mimeType: string;
  quality: number;
}

interface ExportHarness {
  readonly canvas: {
    width: number;
    height: number;
    toDataURL(type?: string, quality?: unknown): string;
    toBlob(callback: (blob: Blob | null) => void, type?: string, quality?: unknown): void;
  };
  readonly calls: EncodeCall[];
  readonly order: string[];
}

const PNG_BYTES = new Uint8Array([1, 2, 3]);
const PNG_BASE64 = "AQID";

function makeHarness(
  options: {
    readonly jpegSupported?: boolean;
    readonly tainted?: boolean;
    readonly extraHooks?: CanvasExportHooks;
  } = {},
): ExportHarness {
  const calls: EncodeCall[] = [];
  const order: string[] = [];
  const jpegSupported = options.jpegSupported !== false;
  class TestCanvas {
    width = 100;
    height = 50;
    toDataURL(_type?: string, _quality?: unknown): string {
      return "native";
    }
    toBlob(_callback: (blob: Blob | null) => void, _type?: string, _quality?: unknown): void {}
  }
  const hooks: CanvasExportHooks = {
    flushCanvas: () => order.push("flush"),
    ensureOriginClean: () => {
      order.push("clean");
      if (options.tainted) throw new DOMException("tainted", "SecurityError");
    },
    encodeImage: (_canvas, mimeType, quality) => {
      order.push(`encode:${mimeType}`);
      calls.push({ mimeType, quality });
      if (mimeType === "image/png") return PNG_BYTES;
      return jpegSupported ? PNG_BYTES : null;
    },
    ...options.extraHooks,
  };
  installCanvasExportCompat(TestCanvas.prototype, hooks);
  return { canvas: new TestCanvas(), calls, order };
}

describe("canvas export MIME and quality", () => {
  it("defaults to PNG with the identity quality", () => {
    const harness = makeHarness();
    expect(harness.canvas.toDataURL()).toBe(`data:image/png;base64,${PNG_BASE64}`);
    expect(harness.calls).toEqual([{ mimeType: "image/png", quality: 1 }]);
    expect(harness.order).toEqual(["flush", "clean", "encode:image/png"]);
  });

  it("ASCII-lowercases the requested MIME type", () => {
    const harness = makeHarness();
    expect(harness.canvas.toDataURL("ImAgE/JpEg")).toBe(`data:image/jpeg;base64,${PNG_BASE64}`);
    expect(harness.calls).toEqual([{ mimeType: "image/jpeg", quality: 0.92 }]);
    harness.calls.length = 0;
    expect(harness.canvas.toDataURL("  ImAgE/WeBp  ", 0.5)).toBe(
      `data:image/webp;base64,${PNG_BASE64}`,
    );
    expect(harness.calls).toEqual([{ mimeType: "image/webp", quality: 0.5 }]);
  });

  it("falls back to PNG when the requested encoder returns nothing", () => {
    const harness = makeHarness({ jpegSupported: false });
    expect(harness.canvas.toDataURL("image/jpeg")).toBe(`data:image/png;base64,${PNG_BASE64}`);
    expect(harness.calls).toEqual([
      { mimeType: "image/jpeg", quality: 0.92 },
      { mimeType: "image/png", quality: 1 },
    ]);
  });

  it("does not fold a Unicode dotted I onto image/jpeg", () => {
    const harness = makeHarness();
    expect(harness.canvas.toDataURL("\u0130mage/jpeg")).toBe(`data:image/png;base64,${PNG_BASE64}`);
    expect(harness.calls).toEqual([{ mimeType: "image/png", quality: 1 }]);
  });

  it("falls back to PNG for bogus and unrecognised types", () => {
    const harness = makeHarness();
    for (const type of ["bogus", "image/example", "text/plain"]) {
      harness.calls.length = 0;
      expect(harness.canvas.toDataURL(type)).toBe(`data:image/png;base64,${PNG_BASE64}`);
      expect(harness.calls).toEqual([{ mimeType: "image/png", quality: 1 }]);
    }
  });

  it("uses the default quality for non-number and out-of-range values", () => {
    const harness = makeHarness();
    const invalid: unknown[] = [
      "0.01",
      true,
      null,
      undefined,
      {},
      10,
      -10,
      1.01,
      -0.01,
      NaN,
      Infinity,
      -Infinity,
    ];
    for (const quality of invalid) {
      harness.calls.length = 0;
      harness.canvas.toDataURL("image/jpeg", quality);
      expect(harness.calls).toEqual([{ mimeType: "image/jpeg", quality: 0.92 }]);
    }
    for (const quality of [0, 0.5, 1]) {
      harness.calls.length = 0;
      harness.canvas.toDataURL("image/jpeg", quality);
      expect(harness.calls).toEqual([{ mimeType: "image/jpeg", quality }]);
    }
  });

  it("normalizes MIME types and qualities directly", () => {
    expect(normalizeCanvasMimeType(undefined)).toBe("image/png");
    expect(normalizeCanvasMimeType(null)).toBe("image/png");
    expect(normalizeCanvasMimeType(" IMAGE/PNG ")).toBe("image/png");
    expect(normalizeCanvasMimeType("image/webp")).toBe("image/webp");
    expect(normalizeCanvasMimeType("image/gif")).toBe("image/png");
    expect(() => normalizeCanvasMimeType(Symbol("type"))).toThrow(TypeError);
    expect(normalizeCanvasQuality(0.25)).toBe(0.25);
    expect(normalizeCanvasQuality(Infinity)).toBe(0.92);
  });
});

describe("canvas export zero-size and taint rules", () => {
  it("returns data:, for a zero-width or zero-height canvas", () => {
    const harness = makeHarness();
    harness.canvas.width = 0;
    expect(harness.canvas.toDataURL()).toBe("data:,");
    expect(harness.calls).toHaveLength(0);
    harness.canvas.width = 100;
    harness.canvas.height = 0;
    expect(harness.canvas.toDataURL("image/jpeg")).toBe("data:,");
    expect(harness.calls).toHaveLength(0);
  });

  it("delivers a null blob asynchronously for a zero-size canvas", async () => {
    const harness = makeHarness();
    harness.canvas.width = 0;
    let received: Blob | null | undefined;
    harness.canvas.toBlob((blob) => {
      received = blob;
    });
    expect(received).toBeUndefined();
    await tick();
    expect(received).toBeNull();
  });

  it("throws SecurityError synchronously for a tainted canvas", () => {
    const harness = makeHarness({ tainted: true });
    expect(captureError(() => harness.canvas.toDataURL())).toMatchObject({
      name: "SecurityError",
    });
    let called = false;
    expect(
      captureError(() =>
        harness.canvas.toBlob(() => {
          called = true;
        }),
      ),
    ).toMatchObject({ name: "SecurityError" });
    expect(called).toBe(false);
    harness.canvas.width = 0;
    expect(captureError(() => harness.canvas.toDataURL("image/jpeg"))).toMatchObject({
      name: "SecurityError",
    });
    expect(harness.calls).toHaveLength(0);
  });

  it("rejects a missing or non-function toBlob callback", () => {
    const harness = makeHarness();
    expect(() => Reflect.apply(harness.canvas.toBlob, harness.canvas, [])).toThrow(TypeError);
    expect(() => Reflect.apply(harness.canvas.toBlob, harness.canvas, ["nope"])).toThrow(TypeError);
    expect(harness.calls).toHaveLength(0);
  });

  it("rejects a receiver that is not a canvas", () => {
    const harness = makeHarness();
    expect(() => Reflect.apply(harness.canvas.toDataURL, {}, [])).toThrow(TypeError);
    expect(() => Reflect.apply(harness.canvas.toBlob, {}, [() => {}])).toThrow(TypeError);
  });
});

describe("canvas export toBlob delivery", () => {
  it("delivers the encoded blob asynchronously with its MIME type", async () => {
    const harness = makeHarness();
    let received: Blob | null | undefined;
    harness.canvas.toBlob(
      (blob) => {
        received = blob;
      },
      "image/jpeg",
      0.5,
    );
    expect(received).toBeUndefined();
    await tick();
    expect(received).not.toBeNull();
    expect(received?.type).toBe("image/jpeg");
    expect(harness.calls).toEqual([{ mimeType: "image/jpeg", quality: 0.5 }]);
  });

  it("captures the pixels at call time, before later draws mutate the canvas", async () => {
    const harness = makeHarness();
    let received: Blob | null | undefined;
    harness.canvas.toBlob((blob) => {
      received = blob;
    });
    harness.canvas.width = 0;
    await tick();
    expect(received).not.toBeNull();
    expect(received?.type).toBe("image/png");
  });
});

describe("installers", () => {
  it("installs the context wrappers once per prototype", () => {
    class TinyContext {
      props: FakeProps = defaultProps();
      get letterSpacing(): string {
        return this.props.letterSpacing;
      }
      set letterSpacing(value: string) {
        this.props.letterSpacing = String(value);
      }
    }
    installCanvas2DCompat(TinyContext.prototype);
    const before = Object.getOwnPropertyDescriptor(TinyContext.prototype, "letterSpacing")?.set;
    installCanvas2DCompat(TinyContext.prototype);
    const after = Object.getOwnPropertyDescriptor(TinyContext.prototype, "letterSpacing")?.set;
    expect(after).toBe(before);
    const ctx = new TinyContext();
    ctx.letterSpacing = "2PX";
    expect(ctx.letterSpacing).toBe("2px");
  });

  it("installs the export wrappers once per prototype", () => {
    const harness = makeHarness();
    installCanvasExportCompat(Object.getPrototypeOf(harness.canvas), {});
    harness.canvas.toDataURL();
    expect(harness.calls).toHaveLength(1);
  });

  it("wires both surfaces through the aggregate installer", () => {
    class AggregateContext {
      props: FakeProps = defaultProps();
      get letterSpacing(): string {
        return this.props.letterSpacing;
      }
      set letterSpacing(value: string) {
        this.props.letterSpacing = String(value);
      }
    }
    class AggregateCanvas {
      width = 10;
      height = 10;
      toDataURL(): string {
        return "native";
      }
      toBlob(): void {}
    }
    const calls: EncodeCall[] = [];
    installAllCanvas2DCompat({
      Context2DPrototype: AggregateContext.prototype,
      HTMLCanvasElementPrototype: AggregateCanvas.prototype,
      exportHooks: {
        encodeImage: (_canvas, mimeType, quality) => {
          calls.push({ mimeType, quality });
          return PNG_BYTES;
        },
      },
    });
    const ctx = new AggregateContext();
    ctx.letterSpacing = "3PX";
    expect(ctx.letterSpacing).toBe("3px");
    expect(new AggregateCanvas().toDataURL()).toBe(`data:image/png;base64,${PNG_BASE64}`);
    expect(calls).toEqual([{ mimeType: "image/png", quality: 1 }]);
  });

  it("does nothing when the aggregate installer gets no targets", () => {
    expect(() => installAllCanvas2DCompat()).not.toThrow();
  });
});

function captureError(run: () => void): unknown {
  try {
    run();
  } catch (error) {
    return error;
  }
  return undefined;
}
