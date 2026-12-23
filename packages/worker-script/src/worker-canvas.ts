// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Standalone OffscreenCanvas and Canvas 2D for the dedicated-worker realm. The worker isolate has
// no DOM and no core wasm, so this module carries a pure-JavaScript RGBA rasterizer (paths,
// strokes, gradients, patterns, Porter-Duff compositing, shadows) and a PNG encoder/decoder.
// Nothing here touches the page realm.

import { DOMMatrix } from "@kitesurf/dom-shim/geometry";

const MAX_PIXELS = 4096 * 4096;
const MAX_PATH_VERTICES = 65536;
const MAX_DASH_SEGMENTS = 10000;
const MAX_SAVE_DEPTH = 1024;
const SUBSAMPLES = 4;
const PNG_TYPE = "image/png";

const NativeDOMException = DOMException;

function domException(message: string, name: string): Error {
  try {
    return new NativeDOMException(message, name);
  } catch {
    return Object.assign(new Error(message), { name });
  }
}

function clamp(value: number, min: number, max: number): number {
  return value < min ? min : value > max ? max : value;
}

function clamp01(value: number): number {
  return value < 0 ? 0 : value > 1 ? 1 : value;
}

function toUnrestrictedDouble(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("Cannot convert value to a number");
  }
  return Number(value);
}

function toFiniteDouble(value: unknown, context: string): number {
  const number = toUnrestrictedDouble(value);
  if (!Number.isFinite(number)) throw new TypeError(`${context}: the value must be finite`);
  return number;
}

function toLong(value: unknown): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError("Cannot convert value to a number");
  }
  const number = Number(value);
  if (!Number.isFinite(number)) return 0;
  return Math.trunc(number) | 0;
}

function toUnsignedLongEnforceRange(value: unknown, context: string, max: number): number {
  if (typeof value === "bigint" || typeof value === "symbol") {
    throw new TypeError(`${context}: the value is not a number`);
  }
  const number = Number(value);
  if (!Number.isFinite(number)) throw new TypeError(`${context}: the value is out of range`);
  const truncated = Math.trunc(number);
  if (truncated < 0 || truncated > max)
    throw new TypeError(`${context}: the value is out of range`);
  return truncated;
}

function enumValue(
  source: unknown,
  name: string,
  allowed: readonly string[],
  fallback: string,
  context: string,
): string {
  if (source === undefined || source === null) return fallback;
  if (typeof source !== "object" && typeof source !== "function") {
    throw new TypeError(`${context}: the value is not a dictionary`);
  }
  const raw = Reflect.get(source, name);
  if (raw === undefined) return fallback;
  const text = String(raw);
  for (const value of allowed) if (value === text) return value;
  throw new TypeError(`${context}: '${text}' is not a valid ${name}`);
}

// --- Colors -----------------------------------------------------------------

interface Rgba {
  /** Red in 0..255 (fractional while interpolating). */
  r: number;
  /** Green in 0..255. */
  g: number;
  /** Blue in 0..255. */
  b: number;
  /** Alpha in 0..1. */
  a: number;
}

const TRANSPARENT_BLACK: Rgba = { r: 0, g: 0, b: 0, a: 0 };
const OPAQUE_BLACK: Rgba = { r: 0, g: 0, b: 0, a: 1 };

// CSS Color 4 named colors as 0xRRGGBB.
const NAMED_COLORS: Readonly<Record<string, number>> = {
  aliceblue: 0xf0f8ff,
  antiquewhite: 0xfaebd7,
  aqua: 0x00ffff,
  aquamarine: 0x7fffd4,
  azure: 0xf0ffff,
  beige: 0xf5f5dc,
  bisque: 0xffe4c4,
  black: 0x000000,
  blanchedalmond: 0xffebcd,
  blue: 0x0000ff,
  blueviolet: 0x8a2be2,
  brown: 0xa52a2a,
  burlywood: 0xdeb887,
  cadetblue: 0x5f9ea0,
  chartreuse: 0x7fff00,
  chocolate: 0xd2691e,
  coral: 0xff7f50,
  cornflowerblue: 0x6495ed,
  cornsilk: 0xfff8dc,
  crimson: 0xdc143c,
  cyan: 0x00ffff,
  darkblue: 0x00008b,
  darkcyan: 0x008b8b,
  darkgoldenrod: 0xb8860b,
  darkgray: 0xa9a9a9,
  darkgreen: 0x006400,
  darkgrey: 0xa9a9a9,
  darkkhaki: 0xbdb76b,
  darkmagenta: 0x8b008b,
  darkolivegreen: 0x556b2f,
  darkorange: 0xff8c00,
  darkorchid: 0x9932cc,
  darkred: 0x8b0000,
  darksalmon: 0xe9967a,
  darkseagreen: 0x8fbc8f,
  darkslateblue: 0x483d8b,
  darkslategray: 0x2f4f4f,
  darkslategrey: 0x2f4f4f,
  darkturquoise: 0x00ced1,
  darkviolet: 0x9400d3,
  deeppink: 0xff1493,
  deepskyblue: 0x00bfff,
  dimgray: 0x696969,
  dimgrey: 0x696969,
  dodgerblue: 0x1e90ff,
  firebrick: 0xb22222,
  floralwhite: 0xfffaf0,
  forestgreen: 0x228b22,
  fuchsia: 0xff00ff,
  gainsboro: 0xdcdcdc,
  ghostwhite: 0xf8f8ff,
  gold: 0xffd700,
  goldenrod: 0xdaa520,
  gray: 0x808080,
  green: 0x008000,
  greenyellow: 0xadff2f,
  grey: 0x808080,
  honeydew: 0xf0fff0,
  hotpink: 0xff69b4,
  indianred: 0xcd5c5c,
  indigo: 0x4b0082,
  ivory: 0xfffff0,
  khaki: 0xf0e68c,
  lavender: 0xe6e6fa,
  lavenderblush: 0xfff0f5,
  lawngreen: 0x7cfc00,
  lemonchiffon: 0xfffacd,
  lightblue: 0xadd8e6,
  lightcoral: 0xf08080,
  lightcyan: 0xe0ffff,
  lightgoldenrodyellow: 0xfafad2,
  lightgray: 0xd3d3d3,
  lightgreen: 0x90ee90,
  lightgrey: 0xd3d3d3,
  lightpink: 0xffb6c1,
  lightsalmon: 0xffa07a,
  lightseagreen: 0x20b2aa,
  lightskyblue: 0x87cefa,
  lightslategray: 0x778899,
  lightslategrey: 0x778899,
  lightsteelblue: 0xb0c4de,
  lightyellow: 0xffffe0,
  lime: 0x00ff00,
  limegreen: 0x32cd32,
  linen: 0xfaf0e6,
  magenta: 0xff00ff,
  maroon: 0x800000,
  mediumaquamarine: 0x66cdaa,
  mediumblue: 0x0000cd,
  mediumorchid: 0xba55d3,
  mediumpurple: 0x9370db,
  mediumseagreen: 0x3cb371,
  mediumslateblue: 0x7b68ee,
  mediumspringgreen: 0x00fa9a,
  mediumturquoise: 0x48d1cc,
  mediumvioletred: 0xc71585,
  midnightblue: 0x191970,
  mintcream: 0xf5fffa,
  mistyrose: 0xffe4e1,
  moccasin: 0xffe4b5,
  navajowhite: 0xffdead,
  navy: 0x000080,
  oldlace: 0xfdf5e6,
  olive: 0x808000,
  olivedrab: 0x6b8e23,
  orange: 0xffa500,
  orangered: 0xff4500,
  orchid: 0xda70d6,
  palegoldenrod: 0xeee8aa,
  palegreen: 0x98fb98,
  paleturquoise: 0xafeeee,
  palevioletred: 0xdb7093,
  papayawhip: 0xffefd5,
  peachpuff: 0xffdab9,
  peru: 0xcd853f,
  pink: 0xffc0cb,
  plum: 0xdda0dd,
  powderblue: 0xb0e0e6,
  purple: 0x800080,
  rebeccapurple: 0x663399,
  red: 0xff0000,
  rosybrown: 0xbc8f8f,
  royalblue: 0x4169e1,
  saddlebrown: 0x8b4513,
  salmon: 0xfa8072,
  sandybrown: 0xf4a460,
  seagreen: 0x2e8b57,
  seashell: 0xfff5ee,
  sienna: 0xa0522d,
  silver: 0xc0c0c0,
  skyblue: 0x87ceeb,
  slateblue: 0x6a5acd,
  slategray: 0x708090,
  slategrey: 0x708090,
  snow: 0xfffafa,
  springgreen: 0x00ff7f,
  steelblue: 0x4682b4,
  tan: 0xd2b48c,
  teal: 0x008080,
  thistle: 0xd8bfd8,
  tomato: 0xff6347,
  turquoise: 0x40e0d0,
  violet: 0xee82ee,
  wheat: 0xf5deb3,
  white: 0xffffff,
  whitesmoke: 0xf5f5f5,
  yellow: 0xffff00,
  yellowgreen: 0x9acd32,
};

function fromRgbInt(value: number, alpha = 1): Rgba {
  return { r: (value >> 16) & 0xff, g: (value >> 8) & 0xff, b: value & 0xff, a: alpha };
}

function parseHexColor(digits: string): Rgba | null {
  if (!/^[0-9a-f]+$/.test(digits)) return null;
  if (digits.length === 3 || digits.length === 4) {
    const r = parseInt(digits.charAt(0) + digits.charAt(0), 16);
    const g = parseInt(digits.charAt(1) + digits.charAt(1), 16);
    const b = parseInt(digits.charAt(2) + digits.charAt(2), 16);
    const a = digits.length === 4 ? parseInt(digits.charAt(3) + digits.charAt(3), 16) / 255 : 1;
    return { r, g, b, a };
  }
  if (digits.length === 6 || digits.length === 8) {
    const r = parseInt(digits.slice(0, 2), 16);
    const g = parseInt(digits.slice(2, 4), 16);
    const b = parseInt(digits.slice(4, 6), 16);
    const a = digits.length === 8 ? parseInt(digits.slice(6, 8), 16) / 255 : 1;
    return { r, g, b, a };
  }
  return null;
}

interface ColorArguments {
  parts: string[];
  alpha: string | null;
}

function splitColorArguments(body: string): ColorArguments | null {
  const trimmed = body.trim();
  if (trimmed === "") return null;
  const slash = trimmed.indexOf("/");
  if (slash !== -1) {
    const alpha = trimmed.slice(slash + 1).trim();
    const parts = trimmed
      .slice(0, slash)
      .split(/[\s,]+/)
      .filter((part) => part !== "");
    if (alpha === "" || parts.length !== 3) return null;
    return { parts, alpha };
  }
  if (trimmed.includes(",")) {
    const parts = trimmed.split(",").map((part) => part.trim());
    if (parts.length !== 3 && parts.length !== 4) return null;
    return { parts: parts.slice(0, 3), alpha: parts.length === 4 ? (parts[3] ?? null) : null };
  }
  const parts = trimmed.split(/\s+/).filter((part) => part !== "");
  if (parts.length !== 3 && parts.length !== 4) return null;
  return { parts: parts.slice(0, 3), alpha: parts.length === 4 ? (parts[3] ?? null) : null };
}

function parseAlpha(text: string | null): number {
  if (text === null) return 1;
  const value = text.trim().toLowerCase();
  if (value === "none") return 0;
  const percent = value.endsWith("%");
  const number = Number(percent ? value.slice(0, -1) : value);
  if (!Number.isFinite(number)) return Number.NaN;
  return clamp01(percent ? number / 100 : number);
}

function parseRgbChannel(text: string): number {
  const value = text.trim().toLowerCase();
  if (value === "none") return 0;
  if (value.endsWith("%")) {
    const number = Number(value.slice(0, -1));
    return Number.isFinite(number) ? clamp((number / 100) * 255, 0, 255) : Number.NaN;
  }
  const number = Number(value);
  return Number.isFinite(number) ? clamp(number, 0, 255) : Number.NaN;
}

function parseHue(text: string): number {
  const value = text.trim().toLowerCase();
  if (value === "none") return 0;
  const match = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)(deg|rad|grad|turn)?$/.exec(value);
  if (match === null) return Number.NaN;
  const number = Number(match[1]);
  if (!Number.isFinite(number)) return Number.NaN;
  switch (match[2] ?? "") {
    case "rad":
      return (number * 180) / Math.PI;
    case "grad":
      return number * 0.9;
    case "turn":
      return number * 360;
    default:
      return number;
  }
}

function parsePercentage(text: string): number {
  const value = text.trim().toLowerCase();
  if (value === "none") return 0;
  const percent = value.endsWith("%");
  const number = Number(percent ? value.slice(0, -1) : value);
  if (!Number.isFinite(number)) return Number.NaN;
  return percent ? number : number;
}

function hslToRgb(hue: number, saturation: number, lightness: number): Rgba {
  const h = ((hue % 360) + 360) % 360;
  const s = clamp01(saturation);
  const l = clamp01(lightness);
  const c = (1 - Math.abs(2 * l - 1)) * s;
  const x = c * (1 - Math.abs(((h / 60) % 2) - 1));
  const m = l - c / 2;
  let r = 0;
  let g = 0;
  let b = 0;
  if (h < 60) {
    r = c;
    g = x;
  } else if (h < 120) {
    r = x;
    g = c;
  } else if (h < 180) {
    g = c;
    b = x;
  } else if (h < 240) {
    g = x;
    b = c;
  } else if (h < 300) {
    r = x;
    b = c;
  } else {
    r = c;
    b = x;
  }
  return { r: (r + m) * 255, g: (g + m) * 255, b: (b + m) * 255, a: 1 };
}

function hwbToRgb(hue: number, whiteness: number, blackness: number): Rgba {
  const w = clamp01(whiteness);
  const b = clamp01(blackness);
  if (w + b >= 1) {
    const gray = (w / (w + b)) * 255;
    return { r: gray, g: gray, b: gray, a: 1 };
  }
  const rgb = hslToRgb(hue, 1, 0.5);
  const scale = 1 - w - b;
  return {
    r: rgb.r * scale + w * 255,
    g: rgb.g * scale + w * 255,
    b: rgb.b * scale + w * 255,
    a: 1,
  };
}

function parseColorFunction(text: string): Rgba | null {
  const match = /^(rgba?|hsla?|hwb)\(([\s\S]*)\)$/.exec(text);
  if (match === null) return null;
  const name = match[1] ?? "";
  const args = splitColorArguments(match[2] ?? "");
  if (args === null) return null;
  const alpha = parseAlpha(args.alpha);
  if (Number.isNaN(alpha)) return null;
  const parts = args.parts;
  if (name === "rgb" || name === "rgba") {
    const r = parseRgbChannel(parts[0] ?? "");
    const g = parseRgbChannel(parts[1] ?? "");
    const b = parseRgbChannel(parts[2] ?? "");
    if (Number.isNaN(r) || Number.isNaN(g) || Number.isNaN(b)) return null;
    return { r, g, b, a: alpha };
  }
  if (name === "hsl" || name === "hsla") {
    const hue = parseHue(parts[0] ?? "");
    const saturation = parsePercentage(parts[1] ?? "") / 100;
    const lightness = parsePercentage(parts[2] ?? "") / 100;
    if (Number.isNaN(hue) || Number.isNaN(saturation) || Number.isNaN(lightness)) return null;
    const rgb = hslToRgb(hue, saturation, lightness);
    return { ...rgb, a: alpha };
  }
  const hue = parseHue(parts[0] ?? "");
  const whiteness = parsePercentage(parts[1] ?? "") / 100;
  const blackness = parsePercentage(parts[2] ?? "") / 100;
  if (Number.isNaN(hue) || Number.isNaN(whiteness) || Number.isNaN(blackness)) return null;
  const rgb = hwbToRgb(hue, whiteness, blackness);
  return { ...rgb, a: alpha };
}

/** Parses a CSS color. Invalid colors return null, which callers treat as "ignore the write". */
function parseColor(input: string): Rgba | null {
  const text = input.trim().toLowerCase();
  if (text === "") return null;
  if (text === "transparent") return { ...TRANSPARENT_BLACK };
  // OffscreenCanvas has no element to inherit a color from.
  if (text === "currentcolor") return { ...OPAQUE_BLACK };
  if (text.startsWith("#")) return parseHexColor(text.slice(1));
  if (Object.hasOwn(NAMED_COLORS, text)) {
    const value = NAMED_COLORS[text];
    return value === undefined ? null : fromRgbInt(value);
  }
  return parseColorFunction(text);
}

function serializeAlpha(alpha: number): string {
  const rounded = Math.round(clamp01(alpha) * 1000) / 1000;
  return String(rounded);
}

function hexByte(value: number): string {
  const byte = clamp(Math.round(value), 0, 255);
  return byte.toString(16).padStart(2, "0");
}

function serializeColor(color: Rgba): string {
  if (color.a >= 1) return `#${hexByte(color.r)}${hexByte(color.g)}${hexByte(color.b)}`;
  const r = clamp(Math.round(color.r), 0, 255);
  const g = clamp(Math.round(color.g), 0, 255);
  const b = clamp(Math.round(color.b), 0, 255);
  return `rgba(${r}, ${g}, ${b}, ${serializeAlpha(color.a)})`;
}

function mixColor(from: Rgba, to: Rgba, t: number): Rgba {
  return {
    r: from.r + (to.r - from.r) * t,
    g: from.g + (to.g - from.g) * t,
    b: from.b + (to.b - from.b) * t,
    a: from.a + (to.a - from.a) * t,
  };
}

// --- Surfaces and compositing -----------------------------------------------

interface Surface {
  width: number;
  height: number;
  /** Non-premultiplied RGBA bytes, row-major. */
  pixels: Uint8ClampedArray;
}

function allocatePixels(width: number, height: number): Uint8ClampedArray {
  if (
    !Number.isFinite(width) ||
    !Number.isFinite(height) ||
    width < 0 ||
    height < 0 ||
    width * height > MAX_PIXELS
  ) {
    throw new RangeError(`Canvas surface dimensions ${width}x${height} exceed maximum pixel bound`);
  }
  return new Uint8ClampedArray(width * height * 4);
}

function blendChannel(mode: string, backdrop: number, source: number): number {
  switch (mode) {
    case "multiply":
      return backdrop * source;
    case "screen":
      return backdrop + source - backdrop * source;
    case "overlay":
      return backdrop <= 0.5 ? 2 * backdrop * source : 1 - 2 * (1 - backdrop) * (1 - source);
    case "darken":
      return Math.min(backdrop, source);
    case "lighten":
      return Math.max(backdrop, source);
    case "difference":
      return Math.abs(backdrop - source);
    case "exclusion":
      return backdrop + source - 2 * backdrop * source;
    default:
      return source;
  }
}

function isBlendMode(mode: string): boolean {
  return (
    mode === "multiply" ||
    mode === "screen" ||
    mode === "overlay" ||
    mode === "darken" ||
    mode === "lighten" ||
    mode === "difference" ||
    mode === "exclusion"
  );
}

/** Composites one source pixel over the destination at `index`. */
function blendPixel(
  pixels: Uint8ClampedArray,
  index: number,
  source: Rgba,
  coverage: number,
  mode: string,
): void {
  const sa = clamp01(source.a * coverage);
  const da = (pixels[index + 3] ?? 0) / 255;
  if (sa <= 0 && mode !== "copy" && mode !== "clear") {
    if (
      mode !== "source-over" &&
      mode !== "destination-over" &&
      mode !== "destination-in" &&
      mode !== "destination-out" &&
      mode !== "destination-atop" &&
      mode !== "xor" &&
      mode !== "lighter"
    ) {
      return;
    }
    if (mode === "source-over" || mode === "destination-over" || mode === "lighter") return;
  }
  const sr = (clamp(source.r, 0, 255) / 255) * sa;
  const sg = (clamp(source.g, 0, 255) / 255) * sa;
  const sb = (clamp(source.b, 0, 255) / 255) * sa;
  const dr = ((pixels[index] ?? 0) / 255) * da;
  const dg = ((pixels[index + 1] ?? 0) / 255) * da;
  const db = ((pixels[index + 2] ?? 0) / 255) * da;

  let or: number;
  let og: number;
  let ob: number;
  let oa: number;
  if (isBlendMode(mode)) {
    const cb = da > 0 ? dr / da : 0;
    const cg = da > 0 ? dg / da : 0;
    const cbb = da > 0 ? db / da : 0;
    const cr =
      (1 - da) * (clamp(source.r, 0, 255) / 255) +
      da * blendChannel(mode, cb, clamp(source.r, 0, 255) / 255);
    const cgv =
      (1 - da) * (clamp(source.g, 0, 255) / 255) +
      da * blendChannel(mode, cg, clamp(source.g, 0, 255) / 255);
    const cbv =
      (1 - da) * (clamp(source.b, 0, 255) / 255) +
      da * blendChannel(mode, cbb, clamp(source.b, 0, 255) / 255);
    or = sa * cr + dr * (1 - sa);
    og = sa * cgv + dg * (1 - sa);
    ob = sa * cbv + db * (1 - sa);
    oa = sa + da * (1 - sa);
  } else {
    switch (mode) {
      case "copy":
        or = sr;
        og = sg;
        ob = sb;
        oa = sa;
        break;
      case "destination-over":
        or = dr + sr * (1 - da);
        og = dg + sg * (1 - da);
        ob = db + sb * (1 - da);
        oa = da + sa * (1 - da);
        break;
      case "source-in":
        or = sr * da;
        og = sg * da;
        ob = sb * da;
        oa = sa * da;
        break;
      case "source-out":
        or = sr * (1 - da);
        og = sg * (1 - da);
        ob = sb * (1 - da);
        oa = sa * (1 - da);
        break;
      case "source-atop":
        or = sr * da + dr * (1 - sa);
        og = sg * da + dg * (1 - sa);
        ob = sb * da + db * (1 - sa);
        oa = da;
        break;
      case "destination-in":
        or = dr * sa;
        og = dg * sa;
        ob = db * sa;
        oa = da * sa;
        break;
      case "destination-out":
        or = dr * (1 - sa);
        og = dg * (1 - sa);
        ob = db * (1 - sa);
        oa = da * (1 - sa);
        break;
      case "destination-atop":
        or = dr * sa + sr * (1 - da);
        og = dg * sa + sg * (1 - da);
        ob = db * sa + sb * (1 - da);
        oa = sa;
        break;
      case "lighter":
        or = Math.min(1, sr + dr);
        og = Math.min(1, sg + dg);
        ob = Math.min(1, sb + db);
        oa = Math.min(1, sa + da);
        break;
      case "xor":
        or = sr * (1 - da) + dr * (1 - sa);
        og = sg * (1 - da) + dg * (1 - sa);
        ob = sb * (1 - da) + db * (1 - sa);
        oa = sa * (1 - da) + da * (1 - sa);
        break;
      case "clear":
        or = 0;
        og = 0;
        ob = 0;
        oa = 0;
        break;
      default:
        or = sr + dr * (1 - sa);
        og = sg + dg * (1 - sa);
        ob = sb + db * (1 - sa);
        oa = sa + da * (1 - sa);
        break;
    }
  }
  if (oa <= 0) {
    pixels[index] = 0;
    pixels[index + 1] = 0;
    pixels[index + 2] = 0;
    pixels[index + 3] = 0;
    return;
  }
  pixels[index] = Math.round(clamp(or / oa, 0, 1) * 255);
  pixels[index + 1] = Math.round(clamp(og / oa, 0, 1) * 255);
  pixels[index + 2] = Math.round(clamp(ob / oa, 0, 1) * 255);
  pixels[index + 3] = Math.round(clamp01(oa) * 255);
}

// --- Paint sources ----------------------------------------------------------

interface GradientStop {
  offset: number;
  color: Rgba;
}

interface GradientRecord {
  type: "linear" | "radial" | "conic";
  x0: number;
  y0: number;
  r0: number;
  x1: number;
  y1: number;
  r1: number;
  startAngle: number;
  stops: GradientStop[];
}

interface PatternRecord {
  surface: Surface;
  repetition: string;
  transform: Matrix2D;
}

const gradientRecords = new WeakMap<object, GradientRecord>();
const patternRecords = new WeakMap<object, PatternRecord>();

type Paint =
  | { kind: "color"; color: Rgba }
  | { kind: "gradient"; instance: object }
  | { kind: "pattern"; instance: object };

function solidPaint(color: Rgba): Paint {
  return { kind: "color", color };
}

function sampleStops(stops: GradientStop[], t: number): Rgba | null {
  if (stops.length === 0) return null;
  const first = stops[0];
  if (first === undefined) return null;
  if (t <= first.offset) return first.color;
  let previous = first;
  for (let index = 1; index < stops.length; index++) {
    const stop = stops[index];
    if (stop === undefined) continue;
    if (t <= stop.offset) {
      const span = stop.offset - previous.offset;
      const local = span <= 0 ? 1 : (t - previous.offset) / span;
      return mixColor(previous.color, stop.color, local);
    }
    previous = stop;
  }
  return previous.color;
}

function gradientParameter(gradient: GradientRecord, x: number, y: number): number {
  if (gradient.type === "conic") {
    const angle = Math.atan2(y - gradient.y0, x - gradient.x0) - gradient.startAngle;
    const turn = ((angle % (Math.PI * 2)) + Math.PI * 2) % (Math.PI * 2);
    return turn / (Math.PI * 2);
  }
  if (gradient.type === "linear") {
    const dx = gradient.x1 - gradient.x0;
    const dy = gradient.y1 - gradient.y0;
    const lengthSquared = dx * dx + dy * dy;
    if (lengthSquared === 0) return Number.NaN;
    return ((x - gradient.x0) * dx + (y - gradient.y0) * dy) / lengthSquared;
  }
  const dx = gradient.x1 - gradient.x0;
  const dy = gradient.y1 - gradient.y0;
  const dr = gradient.r1 - gradient.r0;
  const px = x - gradient.x0;
  const py = y - gradient.y0;
  if (dx === 0 && dy === 0) {
    // Concentric circles: the parameter is the distance ratio, not a quadratic root.
    if (dr === 0) return Number.NaN;
    return (Math.hypot(px, py) - gradient.r0) / dr;
  }
  const a = dx * dx + dy * dy - dr * dr;
  const b = -2 * (px * dx + py * dy + gradient.r0 * dr);
  const c = px * px + py * py - gradient.r0 * gradient.r0;
  if (Math.abs(a) < 1e-12) {
    if (b === 0) return Number.NaN;
    return -c / b;
  }
  const discriminant = b * b - 4 * a * c;
  if (discriminant < 0) return Number.NaN;
  const root = Math.sqrt(discriminant);
  const first = (-b - root) / (2 * a);
  const second = (-b + root) / (2 * a);
  return Math.max(first, second);
}

function gradientColorAt(gradient: GradientRecord, x: number, y: number): Rgba | null {
  const t = gradientParameter(gradient, x, y);
  if (!Number.isFinite(t)) return null;
  return sampleStops(gradient.stops, t);
}

function wrap(value: number, size: number): number {
  const remainder = value % size;
  return remainder < 0 ? remainder + size : remainder;
}

function patternColorAt(pattern: PatternRecord, x: number, y: number): Rgba | null {
  const width = pattern.surface.width;
  const height = pattern.surface.height;
  if (width <= 0 || height <= 0) return null;
  const inverse = invertMatrix(pattern.transform) ?? identityMatrix2D();
  let px = inverse.a * x + inverse.c * y + inverse.e;
  let py = inverse.b * x + inverse.d * y + inverse.f;
  switch (pattern.repetition) {
    case "repeat-x":
      if (py < 0 || py >= height) return null;
      px = wrap(px, width);
      break;
    case "repeat-y":
      if (px < 0 || px >= width) return null;
      py = wrap(py, height);
      break;
    case "no-repeat":
      if (px < 0 || px >= width || py < 0 || py >= height) return null;
      break;
    default:
      px = wrap(px, width);
      py = wrap(py, height);
      break;
  }
  const ix = clamp(Math.floor(px), 0, width - 1);
  const iy = clamp(Math.floor(py), 0, height - 1);
  const offset = (iy * width + ix) * 4;
  const pixels = pattern.surface.pixels;
  return {
    r: pixels[offset] ?? 0,
    g: pixels[offset + 1] ?? 0,
    b: pixels[offset + 2] ?? 0,
    a: (pixels[offset + 3] ?? 0) / 255,
  };
}

type PaintSampler = (x: number, y: number) => Rgba | null;

/** Resolves a paint once per draw, so gradients and patterns are not looked up per pixel. */
function makeSampler(paint: Paint, inverse: Matrix2D): PaintSampler {
  if (paint.kind === "color") {
    const color = paint.color;
    return () => color;
  }
  if (paint.kind === "gradient") {
    const gradient = gradientRecords.get(paint.instance);
    if (gradient === undefined) return () => null;
    return (x, y) =>
      gradientColorAt(
        gradient,
        inverse.a * x + inverse.c * y + inverse.e,
        inverse.b * x + inverse.d * y + inverse.f,
      );
  }
  const pattern = patternRecords.get(paint.instance);
  if (pattern === undefined) return () => null;
  return (x, y) =>
    patternColorAt(
      pattern,
      inverse.a * x + inverse.c * y + inverse.e,
      inverse.b * x + inverse.d * y + inverse.f,
    );
}

// --- Matrix helpers ---------------------------------------------------------

/** The 2D subset of a DOMMatrix, which CanvasPattern.setTransform and the CTM both use. */
interface Matrix2D {
  a: number;
  b: number;
  c: number;
  d: number;
  e: number;
  f: number;
}

type MatrixInit = NonNullable<Parameters<typeof DOMMatrix.fromMatrix>[0]>;

/** A DOMMatrix2DInit bag: every member is optional, so any object or function qualifies. */
function isMatrixInit(value: unknown): value is MatrixInit {
  return typeof value === "function" || (typeof value === "object" && value !== null);
}

function identityMatrix2D(): Matrix2D {
  return { a: 1, b: 0, c: 0, d: 1, e: 0, f: 0 };
}

/**
 * Reads a `DOMMatrix2DInit` (or a DOMMatrix instance) into a 2D matrix, applying the
 * alias-conflict rule: `a` and `m11` may both appear only when they agree.
 */
function resolveMatrix2D(init: unknown): Matrix2D {
  if (init === undefined || init === null) return identityMatrix2D();
  if (!isMatrixInit(init)) throw new TypeError("DOMMatrixInit must be an object");
  const matrix = DOMMatrix.fromMatrix(init);
  return { a: matrix.a, b: matrix.b, c: matrix.c, d: matrix.d, e: matrix.e, f: matrix.f };
}

function multiplyMatrix(left: Matrix2D, right: Matrix2D): Matrix2D {
  return {
    a: left.a * right.a + left.c * right.b,
    b: left.b * right.a + left.d * right.b,
    c: left.a * right.c + left.c * right.d,
    d: left.b * right.c + left.d * right.d,
    e: left.a * right.e + left.c * right.f + left.e,
    f: left.b * right.e + left.d * right.f + left.f,
  };
}

function invertMatrix(matrix: Matrix2D): Matrix2D | null {
  const determinant = matrix.a * matrix.d - matrix.b * matrix.c;
  if (determinant === 0 || !Number.isFinite(determinant)) return null;
  return {
    a: matrix.d / determinant,
    b: -matrix.b / determinant,
    c: -matrix.c / determinant,
    d: matrix.a / determinant,
    e: (matrix.c * matrix.f - matrix.d * matrix.e) / determinant,
    f: (matrix.b * matrix.e - matrix.a * matrix.f) / determinant,
  };
}

function isAxisAligned(matrix: Matrix2D): boolean {
  return matrix.b === 0 && matrix.c === 0;
}

function matrixScale(matrix: Matrix2D): number {
  return Math.sqrt(Math.abs(matrix.a * matrix.d - matrix.b * matrix.c));
}

function transformPoints(points: number[], matrix: Matrix2D): number[] {
  const result: number[] = [];
  for (let index = 0; index + 1 < points.length; index += 2) {
    const x = points[index] ?? 0;
    const y = points[index + 1] ?? 0;
    result.push(matrix.a * x + matrix.c * y + matrix.e, matrix.b * x + matrix.d * y + matrix.f);
  }
  return result;
}

// --- Path geometry ----------------------------------------------------------

interface SubPath {
  points: number[];
  closed: boolean;
}

interface PathRecord {
  subpaths: SubPath[];
  current: SubPath;
  lastX: number;
  lastY: number;
  startX: number;
  startY: number;
}

function createPathRecord(): PathRecord {
  const current: SubPath = { points: [], closed: false };
  return { subpaths: [current], current, lastX: 0, lastY: 0, startX: 0, startY: 0 };
}

function copyPathRecord(path: PathRecord): PathRecord {
  const subpaths = path.subpaths.map((subpath) => ({
    points: subpath.points.slice(),
    closed: subpath.closed,
  }));
  const current = subpaths[subpaths.length - 1] ?? { points: [], closed: false };
  return {
    subpaths,
    current,
    lastX: path.lastX,
    lastY: path.lastY,
    startX: path.startX,
    startY: path.startY,
  };
}

function vertexCount(path: PathRecord): number {
  let total = 0;
  for (const subpath of path.subpaths) total += subpath.points.length / 2;
  return total;
}

function appendPoint(path: PathRecord, x: number, y: number): void {
  if (vertexCount(path) >= MAX_PATH_VERTICES) return;
  if (path.current.points.length === 0) path.current.points.push(path.lastX, path.lastY);
  path.current.points.push(x, y);
  path.lastX = x;
  path.lastY = y;
}

function pathMoveTo(path: PathRecord, x: number, y: number): void {
  const subpath: SubPath = { points: [x, y], closed: false };
  path.subpaths.push(subpath);
  path.current = subpath;
  path.lastX = x;
  path.lastY = y;
  path.startX = x;
  path.startY = y;
}

function pathLineTo(path: PathRecord, x: number, y: number): void {
  appendPoint(path, x, y);
}

function pathClose(path: PathRecord): void {
  if (path.current.points.length >= 4) path.current.closed = true;
  const subpath: SubPath = { points: [path.startX, path.startY], closed: false };
  path.subpaths.push(subpath);
  path.current = subpath;
  path.lastX = path.startX;
  path.lastY = path.startY;
}

function pathQuadraticTo(
  path: PathRecord,
  controlX: number,
  controlY: number,
  x: number,
  y: number,
): void {
  const x0 = path.lastX;
  const y0 = path.lastY;
  for (let step = 1; step <= 20; step++) {
    const t = step / 20;
    const inverse = 1 - t;
    const px = inverse * inverse * x0 + 2 * inverse * t * controlX + t * t * x;
    const py = inverse * inverse * y0 + 2 * inverse * t * controlY + t * t * y;
    appendPoint(path, px, py);
  }
}

function pathBezierTo(
  path: PathRecord,
  control1X: number,
  control1Y: number,
  control2X: number,
  control2Y: number,
  x: number,
  y: number,
): void {
  const x0 = path.lastX;
  const y0 = path.lastY;
  for (let step = 1; step <= 24; step++) {
    const t = step / 24;
    const inverse = 1 - t;
    const a = inverse * inverse * inverse;
    const b = 3 * inverse * inverse * t;
    const c = 3 * inverse * t * t;
    const d = t * t * t;
    appendPoint(
      path,
      a * x0 + b * control1X + c * control2X + d * x,
      a * y0 + b * control1Y + c * control2Y + d * y,
    );
  }
}

// eslint-disable-next-line max-params -- Canvas ellipse/arc parameters match the WebIDL geometry signature.
function pathArc(
  path: PathRecord,
  centerX: number,
  centerY: number,
  radiusX: number,
  radiusY: number,
  rotation: number,
  startAngle: number,
  endAngle: number,
  counterClockwise: boolean,
): void {
  if (radiusX < 0 || radiusY < 0) {
    throw domException("The radius must not be negative.", "IndexSizeError");
  }
  let sweep = endAngle - startAngle;
  if (counterClockwise) {
    while (sweep > 0) sweep -= Math.PI * 2;
  } else {
    while (sweep < 0) sweep += Math.PI * 2;
  }
  const steps = clamp(Math.ceil(Math.abs(sweep) / (Math.PI / 16)), 1, 512);
  const cos = Math.cos(rotation);
  const sin = Math.sin(rotation);
  for (let step = 0; step <= steps; step++) {
    const angle = startAngle + (sweep * step) / steps;
    const unitX = Math.cos(angle) * radiusX;
    const unitY = Math.sin(angle) * radiusY;
    const x = centerX + unitX * cos - unitY * sin;
    const y = centerY + unitX * sin + unitY * cos;
    appendPoint(path, x, y);
  }
}

function pathArcTo(
  path: PathRecord,
  x1: number,
  y1: number,
  x2: number,
  y2: number,
  radius: number,
): void {
  if (radius < 0) throw domException("The radius must not be negative.", "IndexSizeError");
  if (path.current.points.length === 0 && path.subpaths.length === 1) {
    pathMoveTo(path, x1, y1);
    return;
  }
  const x0 = path.lastX;
  const y0 = path.lastY;
  const v1x = x0 - x1;
  const v1y = y0 - y1;
  const v2x = x2 - x1;
  const v2y = y2 - y1;
  const length1 = Math.hypot(v1x, v1y);
  const length2 = Math.hypot(v2x, v2y);
  if (length1 === 0 || length2 === 0 || radius === 0) {
    pathLineTo(path, x1, y1);
    return;
  }
  const cross = v1x * v2y - v1y * v2x;
  const dot = v1x * v2x + v1y * v2y;
  const angle = Math.acos(clamp(dot / (length1 * length2), -1, 1));
  if (Math.abs(cross) < 1e-12 || angle < 1e-12) {
    pathLineTo(path, x1, y1);
    return;
  }
  const tangentDistance = radius / Math.tan(angle / 2);
  const distance = Math.min(tangentDistance, length1, length2);
  const startX = x1 + (v1x / length1) * distance;
  const startY = y1 + (v1y / length1) * distance;
  const endX = x1 + (v2x / length2) * distance;
  const endY = y1 + (v2y / length2) * distance;
  pathLineTo(path, startX, startY);
  pathQuadraticTo(path, x1, y1, endX, endY);
}

interface RoundRectRadius {
  x: number;
  y: number;
}

function readRadius(value: unknown): RoundRectRadius {
  if (typeof value === "object" && value !== null) {
    const x = Reflect.get(value, "x");
    const y = Reflect.get(value, "y");
    return {
      x: x === undefined ? 0 : toFiniteDouble(x, "roundRect"),
      y: y === undefined ? 0 : toFiniteDouble(y, "roundRect"),
    };
  }
  const number = toFiniteDouble(value, "roundRect");
  return { x: number, y: number };
}

function pathRoundRect(
  path: PathRecord,
  x: number,
  y: number,
  width: number,
  height: number,
  radii: unknown,
): void {
  let corners: RoundRectRadius[];
  if (radii === undefined) {
    corners = [
      { x: 0, y: 0 },
      { x: 0, y: 0 },
      { x: 0, y: 0 },
      { x: 0, y: 0 },
    ];
  } else if (typeof radii === "object" && radii !== null && Symbol.iterator in radii) {
    const values = Array.from(radii as Iterable<unknown>, readRadius);
    if (values.length === 0) {
      corners = [
        { x: 0, y: 0 },
        { x: 0, y: 0 },
        { x: 0, y: 0 },
        { x: 0, y: 0 },
      ];
    } else if (values.length <= 4) {
      const topLeft = values[0] ?? { x: 0, y: 0 };
      const topRight = values.length > 1 ? (values[1] ?? topLeft) : topLeft;
      const bottomRight = values.length > 2 ? (values[2] ?? topLeft) : topLeft;
      const bottomLeft = values.length > 3 ? (values[3] ?? topRight) : topRight;
      corners = [topLeft, topRight, bottomRight, bottomLeft];
    } else {
      corners = [
        values[0] ?? { x: 0, y: 0 },
        values[2] ?? { x: 0, y: 0 },
        values[4] ?? { x: 0, y: 0 },
        values[6] ?? { x: 0, y: 0 },
      ];
    }
  } else {
    const single = readRadius(radii);
    corners = [single, single, single, single];
  }
  const limit = Math.min(Math.abs(width), Math.abs(height)) / 2;
  const clamped = corners.map((corner) => ({
    x: clamp(corner.x, 0, limit),
    y: clamp(corner.y, 0, limit),
  }));
  const topLeft = clamped[0] ?? { x: 0, y: 0 };
  const topRight = clamped[1] ?? { x: 0, y: 0 };
  const bottomRight = clamped[2] ?? { x: 0, y: 0 };
  const bottomLeft = clamped[3] ?? { x: 0, y: 0 };
  const right = x + width;
  const bottom = y + height;
  pathMoveTo(path, x + topLeft.x, y);
  pathLineTo(path, right - topRight.x, y);
  pathQuadraticTo(path, right, y, right, y + topRight.y);
  pathLineTo(path, right, bottom - bottomRight.y);
  pathQuadraticTo(path, right, bottom, right - bottomRight.x, bottom);
  pathLineTo(path, x + bottomLeft.x, bottom);
  pathQuadraticTo(path, x, bottom, x, bottom - bottomLeft.y);
  pathLineTo(path, x, y + topLeft.y);
  pathQuadraticTo(path, x, y, x + topLeft.x, y);
  pathClose(path);
}

// --- Rasterizer -------------------------------------------------------------

interface DevicePolygon {
  points: number[];
  closed: boolean;
}

function addSpan(
  target: Uint8Array,
  width: number,
  y: number,
  start: number,
  end: number,
  amount: number,
  mergeMax: boolean,
): void {
  if (end <= start) return;
  const first = Math.max(0, Math.floor(start));
  const last = Math.min(width - 1, Math.floor(end));
  for (let x = first; x <= last; x++) {
    const left = Math.max(start, x);
    const right = Math.min(end, x + 1);
    const fraction = right - left;
    if (fraction <= 0) continue;
    const value = Math.round(fraction * amount);
    if (value <= 0) continue;
    const index = y * width + x;
    const existing = target[index] ?? 0;
    target[index] = mergeMax ? Math.max(existing, value) : Math.min(255, existing + value);
  }
}

interface CoverageBounds {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

function rasterizePolygons(
  polygons: readonly DevicePolygon[],
  width: number,
  height: number,
  rule: string,
  target: Uint8Array,
  mergeMax: boolean,
): CoverageBounds | null {
  const xs: number[] = [];
  let minX = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (const polygon of polygons) {
    const count = Math.floor(polygon.points.length / 2);
    if (count < 2) continue;
    for (let index = 0; index < count; index++) {
      const next = (index + 1) % count;
      const x0 = polygon.points[index * 2] ?? 0;
      const y0 = polygon.points[index * 2 + 1] ?? 0;
      const x1 = polygon.points[next * 2] ?? 0;
      const y1 = polygon.points[next * 2 + 1] ?? 0;
      if (y0 === y1) continue;
      xs.push(x0, y0, x1, y1);
      minX = Math.min(minX, x0, x1);
      maxX = Math.max(maxX, x0, x1);
      minY = Math.min(minY, y0, y1);
      maxY = Math.max(maxY, y0, y1);
    }
  }
  if (xs.length === 0 || !Number.isFinite(minY) || !Number.isFinite(maxY)) return null;
  const edgeCount = xs.length / 4;
  const amount = 255 / SUBSAMPLES;
  const xStart = Math.max(0, Math.floor(minX));
  const xEnd = Math.min(width - 1, Math.ceil(maxX));
  const yStart = Math.max(0, Math.floor(minY));
  const yEnd = Math.min(height - 1, Math.ceil(maxY));
  if (xStart > xEnd || yStart > yEnd) return null;
  const hits: Array<{ x: number; dir: number }> = [];
  for (let y = yStart; y <= yEnd; y++) {
    for (let sample = 0; sample < SUBSAMPLES; sample++) {
      const scanY = y + (sample + 0.5) / SUBSAMPLES;
      hits.length = 0;
      for (let edge = 0; edge < edgeCount; edge++) {
        const x0 = xs[edge * 4] ?? 0;
        const y0 = xs[edge * 4 + 1] ?? 0;
        const x1 = xs[edge * 4 + 2] ?? 0;
        const y1 = xs[edge * 4 + 3] ?? 0;
        if (y0 <= scanY ? scanY < y1 : y1 <= scanY && scanY < y0) {
          const t = (scanY - y0) / (y1 - y0);
          hits.push({ x: x0 + t * (x1 - x0), dir: y1 > y0 ? 1 : -1 });
        }
      }
      if (hits.length < 2) continue;
      hits.sort((left, right) => left.x - right.x);
      let winding = 0;
      for (let index = 0; index + 1 < hits.length; index++) {
        const hit = hits[index];
        if (hit === undefined) continue;
        winding += hit.dir;
        const inside = rule === "evenodd" ? (index + 1) % 2 === 1 : winding !== 0;
        if (!inside) continue;
        const next = hits[index + 1];
        if (next === undefined) continue;
        addSpan(target, width, y, hit.x, next.x, amount, mergeMax);
      }
    }
  }
  return { minX: xStart, minY: yStart, maxX: xEnd, maxY: yEnd };
}

function pathPolygons(path: PathRecord, matrix: Matrix2D): DevicePolygon[] {
  const polygons: DevicePolygon[] = [];
  for (const subpath of path.subpaths) {
    if (subpath.points.length < 4) continue;
    polygons.push({ points: transformPoints(subpath.points, matrix), closed: true });
  }
  return polygons;
}

function pointToSegmentDistance(
  px: number,
  py: number,
  x0: number,
  y0: number,
  x1: number,
  y1: number,
): number {
  const dx = x1 - x0;
  const dy = y1 - y0;
  const lengthSquared = dx * dx + dy * dy;
  if (lengthSquared === 0) return Math.hypot(px - x0, py - y0);
  const t = clamp(((px - x0) * dx + (py - y0) * dy) / lengthSquared, 0, 1);
  return Math.hypot(px - (x0 + t * dx), py - (y0 + t * dy));
}

interface Polyline {
  points: number[];
  closed: boolean;
}

function applyDash(
  points: number[],
  closed: boolean,
  pattern: readonly number[],
  offset: number,
): Polyline[] {
  if (pattern.length === 0) return [{ points, closed }];
  const total = pattern.reduce((sum, value) => sum + value, 0);
  if (total <= 0) return [];
  const skipZeroDashes = (
    start: number,
    startOn: boolean,
  ): { index: number; on: boolean; value: number } => {
    let index = start;
    let on = startOn;
    let value = pattern[index] ?? 0;
    for (let guard = 0; value <= 1e-9 && guard < pattern.length * 2; guard++) {
      index = (index + 1) % pattern.length;
      on = !on;
      value = pattern[index] ?? 0;
    }
    return { index, on, value };
  };
  let dashIndex = 0;
  let on = true;
  let phase = ((offset % total) + total) % total;
  let remaining = pattern[0] ?? 0;
  while (phase > 0) {
    const current = pattern[dashIndex] ?? 0;
    if (phase >= current) {
      phase -= current;
      dashIndex = (dashIndex + 1) % pattern.length;
      remaining = pattern[dashIndex] ?? 0;
      on = !on;
    } else {
      remaining = current - phase;
      phase = 0;
    }
  }
  const first = skipZeroDashes(dashIndex, on);
  dashIndex = first.index;
  on = first.on;
  remaining = first.value;
  if (remaining <= 1e-9) return [];
  const result: Polyline[] = [];
  let segment: number[] = [];
  const count = Math.floor(points.length / 2);
  const limit = closed ? count : count - 1;
  let emitted = 0;
  for (let index = 0; index < limit; index++) {
    const next = (index + 1) % count;
    const x0 = points[index * 2] ?? 0;
    const y0 = points[index * 2 + 1] ?? 0;
    const x1 = points[next * 2] ?? 0;
    const y1 = points[next * 2 + 1] ?? 0;
    let consumed = 0;
    const length = Math.hypot(x1 - x0, y1 - y0);
    while (consumed < length) {
      if (emitted >= MAX_DASH_SEGMENTS) return result;
      const step = Math.min(remaining, length - consumed);
      const t0 = consumed / length;
      const t1 = (consumed + step) / length;
      const ax = x0 + (x1 - x0) * t0;
      const ay = y0 + (y1 - y0) * t0;
      const bx = x0 + (x1 - x0) * t1;
      const by = y0 + (y1 - y0) * t1;
      if (on) {
        if (segment.length === 0) segment.push(ax, ay);
        segment.push(bx, by);
      }
      consumed += step;
      remaining -= step;
      if (remaining <= 1e-9) {
        if (on && segment.length >= 4) {
          result.push({ points: segment, closed: false });
          emitted++;
        }
        segment = [];
        const advanced = skipZeroDashes((dashIndex + 1) % pattern.length, !on);
        dashIndex = advanced.index;
        on = advanced.on;
        remaining = advanced.value;
        if (remaining <= 1e-9) return result;
      }
    }
  }
  if (on && segment.length >= 4) {
    result.push({ points: segment, closed: false });
  }
  return result;
}

function strokePolylines(
  path: PathRecord,
  dash: readonly number[],
  dashOffset: number,
): Polyline[] {
  const result: Polyline[] = [];
  for (const subpath of path.subpaths) {
    if (subpath.points.length < 4) continue;
    if (dash.length > 0) {
      for (const line of applyDash(subpath.points, subpath.closed, dash, dashOffset)) {
        result.push(line);
      }
      continue;
    }
    const points = subpath.points.slice();
    if (subpath.closed) points.push(points[0] ?? 0, points[1] ?? 0);
    result.push({ points, closed: false });
  }
  return result;
}

function circlePolygon(x: number, y: number, radius: number): number[] {
  const steps = 16;
  const points: number[] = [];
  for (let step = 0; step < steps; step++) {
    const angle = (step / steps) * Math.PI * 2;
    points.push(x + Math.cos(angle) * radius, y + Math.sin(angle) * radius);
  }
  return points;
}

function strokePolygons(
  polylines: readonly Polyline[],
  matrix: Matrix2D,
  lineWidth: number,
  lineCap: string,
  lineJoin: string,
  miterLimit: number,
): DevicePolygon[] {
  const scale = matrixScale(matrix);
  const halfWidth = (lineWidth * scale) / 2;
  if (!(halfWidth > 0)) return [];
  const polygons: DevicePolygon[] = [];
  for (const line of polylines) {
    const points = transformPoints(line.points, matrix);
    const count = Math.floor(points.length / 2);
    if (count < 2) continue;
    const offsets: Array<{ x: number; y: number; nx: number; ny: number }> = [];
    for (let index = 0; index < count; index++) {
      const x = points[index * 2] ?? 0;
      const y = points[index * 2 + 1] ?? 0;
      const previous = Math.max(0, index - 1);
      const next = Math.min(count - 1, index + 1);
      const dx = (points[next * 2] ?? 0) - (points[previous * 2] ?? 0);
      const dy = (points[next * 2 + 1] ?? 0) - (points[previous * 2 + 1] ?? 0);
      const length = Math.hypot(dx, dy) || 1;
      offsets.push({ x, y, nx: (-dy / length) * halfWidth, ny: (dx / length) * halfWidth });
    }
    for (let index = 0; index + 1 < count; index++) {
      const from = offsets[index];
      const to = offsets[index + 1];
      if (from === undefined || to === undefined) continue;
      polygons.push({
        points: [
          from.x + from.nx,
          from.y + from.ny,
          to.x + to.nx,
          to.y + to.ny,
          to.x - to.nx,
          to.y - to.ny,
          from.x - from.nx,
          from.y - from.ny,
        ],
        closed: true,
      });
      if (lineJoin === "round") {
        polygons.push({ points: circlePolygon(to.x, to.y, halfWidth), closed: true });
      } else if (lineJoin === "miter") {
        const length = Math.hypot(to.nx, to.ny);
        if (length > 0 && miterLimit > 0) {
          const miterX = to.x + (to.nx / length) * halfWidth * Math.min(miterLimit, 10);
          const miterY = to.y + (to.ny / length) * halfWidth * Math.min(miterLimit, 10);
          polygons.push({
            points: [to.x, to.y, to.x + to.nx, to.y + to.ny, miterX, miterY],
            closed: true,
          });
          polygons.push({
            points: [to.x, to.y, to.x - to.nx, to.y - to.ny, miterX, miterY],
            closed: true,
          });
        } else {
          polygons.push({
            points: [to.x, to.y, to.x + to.nx, to.y + to.ny, to.x - to.nx, to.y - to.ny],
            closed: true,
          });
        }
      } else {
        polygons.push({
          points: [to.x, to.y, to.x + to.nx, to.y + to.ny, to.x - to.nx, to.y - to.ny],
          closed: true,
        });
      }
    }
    if (lineCap !== "butt") {
      for (const index of [0, count - 1]) {
        const end = offsets[index];
        if (end === undefined) continue;
        if (lineCap === "round") {
          polygons.push({ points: circlePolygon(end.x, end.y, halfWidth), closed: true });
        } else {
          polygons.push({
            points: [
              end.x + end.nx,
              end.y + end.ny,
              end.x - end.nx,
              end.y - end.ny,
              end.x - end.nx + (end.nx === 0 ? halfWidth : 0),
              end.y - end.ny + (end.ny === 0 ? halfWidth : 0),
            ],
            closed: true,
          });
        }
      }
    }
  }
  return polygons;
}

function pointInPolygons(
  polygons: readonly DevicePolygon[],
  px: number,
  py: number,
  rule: string,
): boolean {
  let winding = 0;
  let crossings = 0;
  for (const polygon of polygons) {
    const count = Math.floor(polygon.points.length / 2);
    if (count < 3) continue;
    for (let index = 0; index < count; index++) {
      const next = (index + 1) % count;
      const x0 = polygon.points[index * 2] ?? 0;
      const y0 = polygon.points[index * 2 + 1] ?? 0;
      const x1 = polygon.points[next * 2] ?? 0;
      const y1 = polygon.points[next * 2 + 1] ?? 0;
      if (y0 === y1) continue;
      if (y0 <= py ? py < y1 : y1 <= py && py < y0) {
        const t = (py - y0) / (y1 - y0);
        const x = x0 + t * (x1 - x0);
        if (x > px) {
          winding += y1 > y0 ? 1 : -1;
          crossings++;
        }
      }
    }
  }
  return rule === "evenodd" ? crossings % 2 === 1 : winding !== 0;
}

// --- PNG --------------------------------------------------------------------

const CRC_TABLE = (() => {
  const table = new Uint32Array(256);
  for (let index = 0; index < 256; index++) {
    let value = index;
    for (let bit = 0; bit < 8; bit++) {
      value = (value & 1) === 1 ? 0xedb88320 ^ (value >>> 1) : value >>> 1;
    }
    table[index] = value >>> 0;
  }
  return table;
})();

function crc32(bytes: Uint8Array, start: number, end: number): number {
  let crc = 0xffffffff;
  for (let index = start; index < end; index++) {
    crc = (CRC_TABLE[(crc ^ (bytes[index] ?? 0)) & 0xff] ?? 0) ^ (crc >>> 8);
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function writeUint32(target: Uint8Array, offset: number, value: number): void {
  target[offset] = (value >>> 24) & 0xff;
  target[offset + 1] = (value >>> 16) & 0xff;
  target[offset + 2] = (value >>> 8) & 0xff;
  target[offset + 3] = value & 0xff;
}

function writeAscii4(target: Uint8Array, offset: number, tag: string): void {
  target[offset] = tag.charCodeAt(0);
  target[offset + 1] = tag.charCodeAt(1);
  target[offset + 2] = tag.charCodeAt(2);
  target[offset + 3] = tag.charCodeAt(3);
}

/** Single-buffer PNG encoder using stored deflate blocks (1x memory instead of 6x copies). */
function encodePng(width: number, height: number, pixels: Uint8ClampedArray): Uint8Array {
  const stride = width * 4;
  const rowSize = stride + 1;
  const rawLength = rowSize * height;
  const blockCount = Math.max(1, Math.ceil(rawLength / 65535));
  const idatDataLength = 2 + blockCount * 5 + rawLength + 4;
  // 8-byte PNG signature + 25-byte IHDR chunk + (12 + idatDataLength) IDAT + 12-byte IEND.
  const totalLength = 8 + 25 + 12 + idatDataLength + 12;
  const out = new Uint8Array(totalLength);
  let pos = 0;
  // PNG signature
  out.set([137, 80, 78, 71, 13, 10, 26, 10], pos);
  pos += 8;
  // IHDR chunk
  writeUint32(out, pos, 13);
  pos += 4;
  const ihdrStart = pos;
  writeAscii4(out, pos, "IHDR");
  pos += 4;
  writeUint32(out, pos, width);
  pos += 4;
  writeUint32(out, pos, height);
  pos += 4;
  out[pos++] = 8;
  out[pos++] = 6;
  out[pos++] = 0;
  out[pos++] = 0;
  out[pos++] = 0;
  writeUint32(out, pos, crc32(out, ihdrStart, pos));
  pos += 4;
  // IDAT chunk header
  writeUint32(out, pos, idatDataLength);
  pos += 4;
  const idatStart = pos;
  writeAscii4(out, pos, "IDAT");
  pos += 4;
  out[pos++] = 0x78;
  out[pos++] = 0x01;
  // Stream rows directly into stored deflate blocks while accumulating batched Adler-32.
  let a = 1;
  let b = 0;
  let adlerRun = 0;
  let remainingRaw = rawLength;
  let blockRemaining = 0;
  const flushAdler = (): void => {
    a %= 65521;
    b %= 65521;
    adlerRun = 0;
  };
  const openBlockIfNeeded = (): void => {
    if (blockRemaining > 0) return;
    const len = Math.min(65535, remainingRaw);
    out[pos++] = len >= remainingRaw ? 1 : 0;
    out[pos++] = len & 0xff;
    out[pos++] = (len >>> 8) & 0xff;
    out[pos++] = ~len & 0xff;
    out[pos++] = (~len >>> 8) & 0xff;
    blockRemaining = len;
  };
  if (rawLength === 0) {
    openBlockIfNeeded();
  }
  for (let y = 0; y < height; y++) {
    openBlockIfNeeded();
    // Filter byte 0
    out[pos++] = 0;
    blockRemaining -= 1;
    remainingRaw -= 1;
    b += a;
    if (++adlerRun >= 5552) flushAdler();
    let rowOffset = y * stride;
    let rowLeft = stride;
    while (rowLeft > 0) {
      openBlockIfNeeded();
      const chunk = Math.min(rowLeft, blockRemaining);
      out.set(pixels.subarray(rowOffset, rowOffset + chunk), pos);
      for (let i = 0; i < chunk; i++) {
        a += pixels[rowOffset + i] ?? 0;
        b += a;
        if (++adlerRun >= 5552) flushAdler();
      }
      pos += chunk;
      rowOffset += chunk;
      rowLeft -= chunk;
      blockRemaining -= chunk;
      remainingRaw -= chunk;
    }
  }
  flushAdler();
  writeUint32(out, pos, ((b << 16) | a) >>> 0);
  pos += 4;
  writeUint32(out, pos, crc32(out, idatStart, pos));
  pos += 4;
  // IEND chunk
  writeUint32(out, pos, 0);
  pos += 4;
  const iendStart = pos;
  writeAscii4(out, pos, "IEND");
  pos += 4;
  writeUint32(out, pos, crc32(out, iendStart, pos));
  return out;
}

function readUint32(bytes: Uint8Array, offset: number): number {
  return (
    (((bytes[offset] ?? 0) << 24) |
      ((bytes[offset + 1] ?? 0) << 16) |
      ((bytes[offset + 2] ?? 0) << 8) |
      (bytes[offset + 3] ?? 0)) >>>
    0
  );
}

interface PngInfo {
  width: number;
  height: number;
  pixels: Uint8ClampedArray | null;
}

/**
 * Reads the IHDR dimensions of a PNG and, for the stored-deflate streams this module's encoder
 * writes, its pixels. Other PNG streams keep the dimensions and stay transparent.
 */
function decodePng(bytes: Uint8Array): PngInfo | null {
  const signature = [137, 80, 78, 71, 13, 10, 26, 10];
  if (bytes.length < 8) return null;
  for (let index = 0; index < signature.length; index++) {
    if ((bytes[index] ?? 0) !== signature[index]) return null;
  }
  let offset = 8;
  let width = 0;
  let height = 0;
  let colorType = 6;
  const idat: number[] = [];
  while (offset + 8 <= bytes.length) {
    const length = readUint32(bytes, offset);
    const type = String.fromCharCode(
      bytes[offset + 4] ?? 0,
      bytes[offset + 5] ?? 0,
      bytes[offset + 6] ?? 0,
      bytes[offset + 7] ?? 0,
    );
    const dataStart = offset + 8;
    const dataEnd = dataStart + length;
    if (dataEnd > bytes.length) break;
    if (type === "IHDR" && length >= 13) {
      width = readUint32(bytes, dataStart);
      height = readUint32(bytes, dataStart + 4);
      colorType = bytes[dataStart + 9] ?? 6;
    } else if (type === "IDAT") {
      for (let index = dataStart; index < dataEnd; index++) idat.push(bytes[index] ?? 0);
    } else if (type === "IEND") {
      break;
    }
    offset = dataEnd + 4;
  }
  if (width === 0 || height === 0) return null;
  const pixels = decodeStoredPng(idat, width, height, colorType);
  return { width, height, pixels };
}

function decodeStoredPng(
  zlib: readonly number[],
  width: number,
  height: number,
  colorType: number,
): Uint8ClampedArray | null {
  if (zlib.length < 2) return null;
  const bytes = new Uint8Array(zlib);
  let offset = 2;
  const output: number[] = [];
  try {
    while (offset + 5 <= bytes.length) {
      const header = bytes[offset] ?? 0;
      if ((header & 6) !== 0) return null;
      const final = (header & 1) === 1;
      offset++;
      const length = (bytes[offset] ?? 0) | ((bytes[offset + 1] ?? 0) << 8);
      offset += 4;
      if (offset + length > bytes.length) return null;
      for (let index = 0; index < length; index++) output.push(bytes[offset + index] ?? 0);
      offset += length;
      if (final) break;
    }
  } catch {
    return null;
  }
  const channels = colorType === 6 ? 4 : colorType === 2 ? 3 : colorType === 4 ? 2 : 1;
  const stride = width * channels;
  if (output.length < (stride + 1) * height) return null;
  const raw = new Uint8Array(output);
  const pixels = allocatePixels(width, height);
  let previous = new Uint8Array(stride);
  let line = new Uint8Array(stride);
  let position = 0;
  for (let y = 0; y < height; y++) {
    const filter = raw[position++] ?? 0;
    for (let index = 0; index < stride; index++) {
      const value = raw[position + index] ?? 0;
      const left = index >= channels ? (line[index - channels] ?? 0) : 0;
      const up = y > 0 ? (previous[index] ?? 0) : 0;
      const upLeft = y > 0 && index >= channels ? (previous[index - channels] ?? 0) : 0;
      let reconstructed = value;
      switch (filter) {
        case 1:
          reconstructed = value + left;
          break;
        case 2:
          reconstructed = value + up;
          break;
        case 3:
          reconstructed = value + ((left + up) >> 1);
          break;
        case 4: {
          const p = left + up - upLeft;
          const pa = Math.abs(p - left);
          const pb = Math.abs(p - up);
          const pc = Math.abs(p - upLeft);
          reconstructed = value + (pa <= pb && pa <= pc ? left : pb <= pc ? up : upLeft);
          break;
        }
        default:
          break;
      }
      line[index] = reconstructed & 0xff;
    }
    position += stride;
    const finished = line;
    line = previous;
    previous = finished;
    for (let x = 0; x < width; x++) {
      const target = (y * width + x) * 4;
      if (channels === 4) {
        pixels[target] = finished[x * 4] ?? 0;
        pixels[target + 1] = finished[x * 4 + 1] ?? 0;
        pixels[target + 2] = finished[x * 4 + 2] ?? 0;
        pixels[target + 3] = finished[x * 4 + 3] ?? 0;
      } else if (channels === 3) {
        pixels[target] = finished[x * 3] ?? 0;
        pixels[target + 1] = finished[x * 3 + 1] ?? 0;
        pixels[target + 2] = finished[x * 3 + 2] ?? 0;
        pixels[target + 3] = 255;
      } else if (channels === 2) {
        const gray = finished[x * 2] ?? 0;
        pixels[target] = gray;
        pixels[target + 1] = gray;
        pixels[target + 2] = gray;
        pixels[target + 3] = finished[x * 2 + 1] ?? 255;
      } else {
        const gray = finished[x] ?? 0;
        pixels[target] = gray;
        pixels[target + 1] = gray;
        pixels[target + 2] = gray;
        pixels[target + 3] = 255;
      }
    }
  }
  return pixels;
}

// --- ImageData --------------------------------------------------------------

interface ImageDataRecord {
  width: number;
  height: number;
  data: ArrayBufferView;
  colorSpace: string;
  pixelFormat: string;
}

const imageDataStates = new WeakMap<object, ImageDataRecord>();

const Float16ArrayCtor = (globalThis as { Float16Array?: new (length: number) => ArrayBufferView })
  .Float16Array;

function isHalfFloatArray(value: unknown): boolean {
  return Float16ArrayCtor !== undefined && value instanceof Float16ArrayCtor;
}

function halfBitsToFloat(bits: number): number {
  const sign = (bits & 0x8000) === 0 ? 1 : -1;
  const exponent = (bits >> 10) & 0x1f;
  const fraction = bits & 0x3ff;
  if (exponent === 0) return sign * fraction * 2 ** -24;
  if (exponent === 0x1f) return fraction === 0 ? sign * Number.POSITIVE_INFINITY : Number.NaN;
  return sign * (1 + fraction / 1024) * 2 ** (exponent - 15);
}

function floatToHalfBits(value: number): number {
  if (!Number.isFinite(value)) return value > 0 ? 0x7c00 : value < 0 ? 0xfc00 : 0x7e00;
  const sign = value < 0 ? 0x8000 : 0;
  const magnitude = Math.abs(value);
  if (magnitude === 0) return sign;
  if (magnitude >= 65504) return sign | 0x7bff;
  if (magnitude < 2 ** -14) {
    const fraction = Math.round(magnitude / 2 ** -24);
    return sign | (fraction & 0x3ff);
  }
  const exponent = Math.floor(Math.log2(magnitude));
  const scaled = magnitude / 2 ** exponent - 1;
  return sign | ((exponent + 15) << 10) | Math.round(scaled * 1024);
}

function halfDataView(data: ArrayBufferView): DataView {
  return new DataView(data.buffer, data.byteOffset, data.byteLength);
}

// Float16Array is the WebIDL data type for "rgba-float16". Where the isolate predates it, keep the
// same IEEE-754 half bit patterns in a Uint16Array so the conversions below stay identical.
function allocateHalfData(length: number): ArrayBufferView {
  return Float16ArrayCtor !== undefined ? new Float16ArrayCtor(length) : new Uint16Array(length);
}

function readHalf(data: ArrayBufferView, index: number): number {
  return halfBitsToFloat(halfDataView(data).getUint16(index * 2, true));
}

function writeHalf(data: ArrayBufferView, index: number, value: number): void {
  halfDataView(data).setUint16(index * 2, floatToHalfBits(value), true);
}

function isSharedBuffer(buffer: ArrayBufferLike): boolean {
  return typeof SharedArrayBuffer === "function" && buffer instanceof SharedArrayBuffer;
}

function createImageDataRecord(
  width: number,
  height: number,
  data: ArrayBufferView,
  colorSpace: string,
  pixelFormat: string,
): ImageDataRecord {
  return { width, height, data, colorSpace, pixelFormat };
}

function createImageDataInstance(record: ImageDataRecord): object {
  const image = Object.create(ImageData.prototype) as object;
  imageDataStates.set(image, record);
  return image;
}

function recordOf<T>(store: WeakMap<object, T>, value: unknown): T {
  if (typeof value !== "object" || value === null) throw new TypeError("Illegal invocation");
  const record = store.get(value);
  if (record === undefined) throw new TypeError("Illegal invocation");
  return record;
}

/** Canvas operations always work on unorm8 bytes; float16 data is converted on the way in. */
function imageDataBytes(record: ImageDataRecord): Uint8ClampedArray {
  const data = record.data;
  if (data instanceof Uint8ClampedArray) return data;
  const length = record.width * record.height * 4;
  const bytes = new Uint8ClampedArray(length);
  for (let index = 0; index < length; index++) {
    bytes[index] = Math.round(clamp01(readHalf(data, index)) * 255);
  }
  return bytes;
}

interface ImageDataSettings {
  colorSpace: string;
  pixelFormat: string;
}

function readImageDataSettings(settings: unknown): ImageDataSettings {
  const colorSpace = enumValue(
    settings,
    "colorSpace",
    ["srgb", "display-p3"],
    "srgb",
    "ImageDataSettings",
  );
  const pixelFormat = enumValue(
    settings,
    "pixelFormat",
    ["rgba-unorm8", "rgba-float16"],
    "rgba-unorm8",
    "ImageDataSettings",
  );
  return { colorSpace, pixelFormat };
}

function imageDataFromArguments(a: unknown, b: unknown, c: unknown, d: unknown): ImageDataRecord {
  if (a instanceof Uint8ClampedArray || isHalfFloatArray(a)) {
    const data = a as ArrayBufferView;
    if (b === undefined) {
      throw new TypeError(
        "Failed to construct 'ImageData': 2 arguments required, but only 1 present.",
      );
    }
    if (isSharedBuffer(data.buffer)) {
      throw new TypeError("Failed to construct 'ImageData': the data buffer must not be shared.");
    }
    if (data.byteLength === 0) {
      throw domException(
        "Failed to construct 'ImageData': the input data is detached.",
        "InvalidStateError",
      );
    }
    const length = data.byteLength / (isHalfFloatArray(a) ? 2 : 1);
    if (length === 0 || length % 4 !== 0) {
      throw domException(
        "Failed to construct 'ImageData': the input data length is not a nonzero multiple of 4.",
        "InvalidStateError",
      );
    }
    const settings = readImageDataSettings(c === undefined ? d : d);
    const half = isHalfFloatArray(a);
    if (half !== (settings.pixelFormat === "rgba-float16")) {
      throw domException(
        "Failed to construct 'ImageData': the input data type does not match pixelFormat.",
        "InvalidStateError",
      );
    }
    const width = toUnsignedLongEnforceRange(b, "Failed to construct 'ImageData'", 0xffffffff);
    if (width === 0) {
      throw domException(
        "Failed to construct 'ImageData': the source width must be non-zero.",
        "IndexSizeError",
      );
    }
    let height: number;
    if (c === undefined) {
      height = length / 4 / width;
    } else {
      height = toUnsignedLongEnforceRange(c, "Failed to construct 'ImageData'", 0xffffffff);
    }
    if (!Number.isInteger(height) || height * width * 4 !== length) {
      throw domException(
        "Failed to construct 'ImageData': the input data length is not equal to (4 * width * height).",
        "IndexSizeError",
      );
    }
    return createImageDataRecord(width, height, data, settings.colorSpace, settings.pixelFormat);
  }
  const width = toUnsignedLongEnforceRange(a, "Failed to construct 'ImageData'", 0xffffffff);
  const height = toUnsignedLongEnforceRange(b, "Failed to construct 'ImageData'", 0xffffffff);
  if (width === 0 || height === 0) {
    throw domException(
      "Failed to construct 'ImageData': the source width and height must be non-zero.",
      "IndexSizeError",
    );
  }
  const settings = readImageDataSettings(c);
  const length = width * height * 4;
  if (length > 0x7fffffff) {
    throw domException(
      "Failed to construct 'ImageData': the requested size is too large.",
      "IndexSizeError",
    );
  }
  const data =
    settings.pixelFormat === "rgba-float16"
      ? allocateHalfData(length)
      : new Uint8ClampedArray(length);
  return createImageDataRecord(width, height, data, settings.colorSpace, settings.pixelFormat);
}

class ImageData {
  constructor(a?: unknown, b?: unknown, c?: unknown, d?: unknown) {
    imageDataStates.set(this, imageDataFromArguments(a, b, c, d));
  }

  get width(): number {
    return recordOf(imageDataStates, this).width;
  }
  get height(): number {
    return recordOf(imageDataStates, this).height;
  }
  get data(): ArrayBufferView {
    return recordOf(imageDataStates, this).data;
  }
  get colorSpace(): string {
    return recordOf(imageDataStates, this).colorSpace;
  }
  get pixelFormat(): string {
    return recordOf(imageDataStates, this).pixelFormat;
  }
}

// --- ImageBitmap ------------------------------------------------------------

interface BitmapRecord {
  width: number;
  height: number;
  pixels: Uint8ClampedArray | null;
}

const bitmapRecords = new WeakMap<object, BitmapRecord>();

function createBitmap(width: number, height: number, pixels: Uint8ClampedArray | null): object {
  const bitmap = Object.create(ImageBitmap.prototype) as object;
  bitmapRecords.set(bitmap, { width, height, pixels });
  return bitmap;
}

class ImageBitmap {
  constructor() {
    throw new TypeError("Illegal constructor");
  }

  get width(): number {
    return recordOf(bitmapRecords, this).width;
  }
  get height(): number {
    return recordOf(bitmapRecords, this).height;
  }

  close(): void {
    const record = recordOf(bitmapRecords, this);
    record.width = 0;
    record.height = 0;
    record.pixels = null;
  }
}

// --- CanvasGradient ---------------------------------------------------------

const gradientClassRecords = new WeakMap<object, GradientRecord>();

function createGradient(record: GradientRecord): object {
  const gradient = Object.create(CanvasGradient.prototype) as object;
  gradientClassRecords.set(gradient, record);
  gradientRecords.set(gradient, record);
  return gradient;
}

class CanvasGradient {
  constructor() {
    throw new TypeError("Illegal constructor");
  }

  addColorStop(offset: unknown, color: unknown): void {
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to execute 'addColorStop' on 'CanvasGradient': 2 arguments required, but only " +
          `${arguments.length} present.`,
      );
    }
    const value = toFiniteDouble(offset, "Failed to execute 'addColorStop' on 'CanvasGradient'");
    if (value < 0 || value > 1) {
      throw domException("The offset must be between 0 and 1.", "IndexSizeError");
    }
    const parsed = parseColor(String(color));
    if (parsed === null) {
      throw domException(`The color '${String(color)}' could not be parsed.`, "SyntaxError");
    }
    const record = recordOf(gradientClassRecords, this);
    const stop: GradientStop = { offset: value, color: parsed };
    let index = record.stops.length;
    while (index > 0) {
      const previous = record.stops[index - 1];
      if (previous === undefined || previous.offset <= value) break;
      index--;
    }
    record.stops.splice(index, 0, stop);
  }
}

// --- CanvasPattern ----------------------------------------------------------

const patternClassRecords = new WeakMap<object, PatternRecord>();

function createPattern(surface: Surface, repetition: string): object {
  const record: PatternRecord = {
    surface,
    repetition,
    transform: identityMatrix2D(),
  };
  const pattern = Object.create(CanvasPattern.prototype) as object;
  patternClassRecords.set(pattern, record);
  patternRecords.set(pattern, record);
  return pattern;
}

class CanvasPattern {
  constructor() {
    throw new TypeError("Illegal constructor");
  }

  setTransform(matrix?: unknown): void {
    recordOf(patternClassRecords, this).transform = resolveMatrix2D(matrix);
  }
}

// --- TextMetrics ------------------------------------------------------------

interface TextMetricsRecord {
  width: number;
  actualBoundingBoxLeft: number;
  actualBoundingBoxRight: number;
  actualBoundingBoxAscent: number;
  actualBoundingBoxDescent: number;
  fontBoundingBoxAscent: number;
  fontBoundingBoxDescent: number;
  emHeightAscent: number;
  emHeightDescent: number;
  hangingBaseline: number;
  alphabeticBaseline: number;
  ideographicBaseline: number;
}

const textMetricsRecords = new WeakMap<object, TextMetricsRecord>();

function createTextMetrics(record: TextMetricsRecord): object {
  const metrics = Object.create(TextMetrics.prototype) as object;
  textMetricsRecords.set(metrics, record);
  return metrics;
}

class TextMetrics {
  constructor() {
    throw new TypeError("Illegal constructor");
  }

  get width(): number {
    return recordOf(textMetricsRecords, this).width;
  }
  get actualBoundingBoxLeft(): number {
    return recordOf(textMetricsRecords, this).actualBoundingBoxLeft;
  }
  get actualBoundingBoxRight(): number {
    return recordOf(textMetricsRecords, this).actualBoundingBoxRight;
  }
  get actualBoundingBoxAscent(): number {
    return recordOf(textMetricsRecords, this).actualBoundingBoxAscent;
  }
  get actualBoundingBoxDescent(): number {
    return recordOf(textMetricsRecords, this).actualBoundingBoxDescent;
  }
  get fontBoundingBoxAscent(): number {
    return recordOf(textMetricsRecords, this).fontBoundingBoxAscent;
  }
  get fontBoundingBoxDescent(): number {
    return recordOf(textMetricsRecords, this).fontBoundingBoxDescent;
  }
  get emHeightAscent(): number {
    return recordOf(textMetricsRecords, this).emHeightAscent;
  }
  get emHeightDescent(): number {
    return recordOf(textMetricsRecords, this).emHeightDescent;
  }
  get hangingBaseline(): number {
    return recordOf(textMetricsRecords, this).hangingBaseline;
  }
  get alphabeticBaseline(): number {
    return recordOf(textMetricsRecords, this).alphabeticBaseline;
  }
  get ideographicBaseline(): number {
    return recordOf(textMetricsRecords, this).ideographicBaseline;
  }
}

// --- Path2D -----------------------------------------------------------------

const path2DRecords = new WeakMap<object, PathRecord>();

const SVG_TOKEN_PATTERN = /[a-zA-Z]|[+-]?(?:\d+\.?\d*|\.\d+)(?:[eE][+-]?\d+)?/g;

function parseSvgPath(record: PathRecord, text: string): void {
  const tokens = text.match(SVG_TOKEN_PATTERN);
  if (tokens === null) return;
  let index = 0;
  let command = "";
  let currentX = 0;
  let currentY = 0;
  let startX = 0;
  let startY = 0;
  let lastControlX = 0;
  let lastControlY = 0;
  let previousCommand = "";
  const number = (): number => {
    const token = tokens[index];
    if (token === undefined) throw domException("Invalid SVG path data.", "SyntaxError");
    index++;
    const value = Number(token);
    if (!Number.isFinite(value)) throw domException("Invalid SVG path data.", "SyntaxError");
    return value;
  };
  while (index < tokens.length) {
    const token = tokens[index] ?? "";
    if (/^[a-zA-Z]$/.test(token)) {
      command = token;
      index++;
    } else if (command === "") {
      throw domException("Invalid SVG path data.", "SyntaxError");
    }
    const relative = command === command.toLowerCase();
    const upper = command.toUpperCase();
    switch (upper) {
      case "M": {
        const x = number();
        const y = number();
        currentX = relative ? currentX + x : x;
        currentY = relative ? currentY + y : y;
        pathMoveTo(record, currentX, currentY);
        startX = currentX;
        startY = currentY;
        // Further coordinate pairs after a moveto are implicit linetos.
        command = relative ? "l" : "L";
        break;
      }
      case "L": {
        const x = number();
        const y = number();
        currentX = relative ? currentX + x : x;
        currentY = relative ? currentY + y : y;
        pathLineTo(record, currentX, currentY);
        break;
      }
      case "H": {
        const x = number();
        currentX = relative ? currentX + x : x;
        pathLineTo(record, currentX, currentY);
        break;
      }
      case "V": {
        const y = number();
        currentY = relative ? currentY + y : y;
        pathLineTo(record, currentX, currentY);
        break;
      }
      case "C": {
        const control1X = number();
        const control1Y = number();
        const control2X = number();
        const control2Y = number();
        const x = number();
        const y = number();
        const absoluteControl1X = relative ? currentX + control1X : control1X;
        const absoluteControl1Y = relative ? currentY + control1Y : control1Y;
        const absoluteControl2X = relative ? currentX + control2X : control2X;
        const absoluteControl2Y = relative ? currentY + control2Y : control2Y;
        const absoluteX = relative ? currentX + x : x;
        const absoluteY = relative ? currentY + y : y;
        pathBezierTo(
          record,
          absoluteControl1X,
          absoluteControl1Y,
          absoluteControl2X,
          absoluteControl2Y,
          absoluteX,
          absoluteY,
        );
        lastControlX = absoluteControl2X;
        lastControlY = absoluteControl2Y;
        currentX = absoluteX;
        currentY = absoluteY;
        break;
      }
      case "S": {
        const control2X = number();
        const control2Y = number();
        const x = number();
        const y = number();
        const absoluteControl2X = relative ? currentX + control2X : control2X;
        const absoluteControl2Y = relative ? currentY + control2Y : control2Y;
        const absoluteX = relative ? currentX + x : x;
        const absoluteY = relative ? currentY + y : y;
        const smooth = previousCommand === "C" || previousCommand === "S";
        const control1X = smooth ? 2 * currentX - lastControlX : currentX;
        const control1Y = smooth ? 2 * currentY - lastControlY : currentY;
        pathBezierTo(
          record,
          control1X,
          control1Y,
          absoluteControl2X,
          absoluteControl2Y,
          absoluteX,
          absoluteY,
        );
        lastControlX = absoluteControl2X;
        lastControlY = absoluteControl2Y;
        currentX = absoluteX;
        currentY = absoluteY;
        break;
      }
      case "Q": {
        const controlX = number();
        const controlY = number();
        const x = number();
        const y = number();
        const absoluteControlX = relative ? currentX + controlX : controlX;
        const absoluteControlY = relative ? currentY + controlY : controlY;
        const absoluteX = relative ? currentX + x : x;
        const absoluteY = relative ? currentY + y : y;
        pathQuadraticTo(record, absoluteControlX, absoluteControlY, absoluteX, absoluteY);
        lastControlX = absoluteControlX;
        lastControlY = absoluteControlY;
        currentX = absoluteX;
        currentY = absoluteY;
        break;
      }
      case "T": {
        const x = number();
        const y = number();
        const absoluteX = relative ? currentX + x : x;
        const absoluteY = relative ? currentY + y : y;
        const smooth = previousCommand === "Q" || previousCommand === "T";
        const controlX = smooth ? 2 * currentX - lastControlX : currentX;
        const controlY = smooth ? 2 * currentY - lastControlY : currentY;
        pathQuadraticTo(record, controlX, controlY, absoluteX, absoluteY);
        lastControlX = controlX;
        lastControlY = controlY;
        currentX = absoluteX;
        currentY = absoluteY;
        break;
      }
      case "A": {
        const radiusX = number();
        const radiusY = number();
        const rotation = number();
        const largeArc = number() !== 0;
        const sweep = number() !== 0;
        const x = number();
        const y = number();
        const absoluteX = relative ? currentX + x : x;
        const absoluteY = relative ? currentY + y : y;
        svgArcTo(record, radiusX, radiusY, rotation, largeArc, sweep, absoluteX, absoluteY);
        currentX = absoluteX;
        currentY = absoluteY;
        break;
      }
      case "Z": {
        pathClose(record);
        currentX = startX;
        currentY = startY;
        break;
      }
      default:
        throw domException("Invalid SVG path data.", "SyntaxError");
    }
    previousCommand = upper;
  }
}

// eslint-disable-next-line max-params -- SVG elliptical arc command parameters match the SVG path grammar.
function svgArcTo(
  record: PathRecord,
  radiusX: number,
  radiusY: number,
  rotation: number,
  largeArc: boolean,
  sweep: boolean,
  x: number,
  y: number,
): void {
  const x1 = record.lastX;
  const y1 = record.lastY;
  if (radiusX === 0 || radiusY === 0 || (x1 === x && y1 === y)) {
    pathLineTo(record, x, y);
    return;
  }
  const rx = Math.abs(radiusX);
  const ry = Math.abs(radiusY);
  const phi = (rotation * Math.PI) / 180;
  const cosPhi = Math.cos(phi);
  const sinPhi = Math.sin(phi);
  const dx = (x1 - x) / 2;
  const dy = (y1 - y) / 2;
  const x1Prime = cosPhi * dx + sinPhi * dy;
  const y1Prime = -sinPhi * dx + cosPhi * dy;
  const lambda = (x1Prime * x1Prime) / (rx * rx) + (y1Prime * y1Prime) / (ry * ry);
  const scale = lambda > 1 ? Math.sqrt(lambda) : 1;
  const scaledRx = rx * scale;
  const scaledRy = ry * scale;
  const sign = largeArc === sweep ? -1 : 1;
  const numerator =
    scaledRx * scaledRx * scaledRy * scaledRy -
    scaledRx * scaledRx * y1Prime * y1Prime -
    scaledRy * scaledRy * x1Prime * x1Prime;
  const denominator =
    scaledRx * scaledRx * y1Prime * y1Prime + scaledRy * scaledRy * x1Prime * x1Prime;
  const coefficient =
    denominator === 0 ? 0 : sign * Math.sqrt(Math.max(0, numerator / denominator));
  const centerXPrime = (coefficient * scaledRx * y1Prime) / scaledRy;
  const centerYPrime = (-coefficient * scaledRy * x1Prime) / scaledRx;
  const centerX = cosPhi * centerXPrime - sinPhi * centerYPrime + (x1 + x) / 2;
  const centerY = sinPhi * centerXPrime + cosPhi * centerYPrime + (y1 + y) / 2;
  const angle = (ux: number, uy: number, vx: number, vy: number): number => {
    const dot = ux * vx + uy * vy;
    const length = Math.hypot(ux, uy) * Math.hypot(vx, vy);
    const value = length === 0 ? 0 : clamp(dot / length, -1, 1);
    const sign = ux * vy - uy * vx < 0 ? -1 : 1;
    return sign * Math.acos(value);
  };
  const startAngle = angle(
    1,
    0,
    (x1Prime - centerXPrime) / scaledRx,
    (y1Prime - centerYPrime) / scaledRy,
  );
  let sweepAngle = angle(
    (x1Prime - centerXPrime) / scaledRx,
    (y1Prime - centerYPrime) / scaledRy,
    (-x1Prime - centerXPrime) / scaledRx,
    (-y1Prime - centerYPrime) / scaledRy,
  );
  if (!sweep && sweepAngle > 0) sweepAngle -= Math.PI * 2;
  if (sweep && sweepAngle < 0) sweepAngle += Math.PI * 2;
  const steps = clamp(Math.ceil(Math.abs(sweepAngle) / (Math.PI / 16)), 1, 512);
  for (let step = 0; step <= steps; step++) {
    const theta = startAngle + (sweepAngle * step) / steps;
    const unitX = Math.cos(theta) * scaledRx;
    const unitY = Math.sin(theta) * scaledRy;
    appendPoint(
      record,
      centerX + unitX * cosPhi - unitY * sinPhi,
      centerY + unitX * sinPhi + unitY * cosPhi,
    );
  }
}

class Path2D {
  constructor(init?: unknown) {
    const record = createPathRecord();
    path2DRecords.set(this, record);
    if (init === undefined) return;
    if (typeof init === "object" && init !== null) {
      if (init instanceof Path2D) {
        path2DRecords.set(this, copyPathRecord(recordOf(path2DRecords, init)));
        return;
      }
      throw new TypeError(
        "Failed to construct 'Path2D': the argument must be a Path2D or an SVG path string.",
      );
    }
    parseSvgPath(record, String(init));
  }

  addPath(path: unknown, transform?: unknown): void {
    if (!(path instanceof Path2D)) {
      throw new TypeError("Failed to execute 'addPath' on 'Path2D': the argument is not a Path2D.");
    }
    const source = recordOf(path2DRecords, path);
    const matrix = transform === undefined ? identityMatrix2D() : resolveMatrix2D(transform);
    const target = recordOf(path2DRecords, this);
    for (const subpath of source.subpaths) {
      const points = transformPoints(subpath.points, matrix);
      if (points.length < 2) continue;
      const copy: SubPath = { points, closed: subpath.closed };
      target.subpaths.push(copy);
      target.current = copy;
      target.lastX = points[points.length - 2] ?? 0;
      target.lastY = points[points.length - 1] ?? 0;
      target.startX = points[0] ?? 0;
      target.startY = points[1] ?? 0;
    }
  }

  closePath(): void {
    pathClose(recordOf(path2DRecords, this));
  }

  moveTo(x: unknown, y: unknown): void {
    pathMoveTo(
      recordOf(path2DRecords, this),
      toFiniteDouble(x, "Failed to execute 'moveTo' on 'Path2D'"),
      toFiniteDouble(y, "Failed to execute 'moveTo' on 'Path2D'"),
    );
  }

  lineTo(x: unknown, y: unknown): void {
    pathLineTo(
      recordOf(path2DRecords, this),
      toFiniteDouble(x, "Failed to execute 'lineTo' on 'Path2D'"),
      toFiniteDouble(y, "Failed to execute 'lineTo' on 'Path2D'"),
    );
  }

  quadraticCurveTo(controlX: unknown, controlY: unknown, x: unknown, y: unknown): void {
    pathQuadraticTo(
      recordOf(path2DRecords, this),
      toFiniteDouble(controlX, "Failed to execute 'quadraticCurveTo' on 'Path2D'"),
      toFiniteDouble(controlY, "Failed to execute 'quadraticCurveTo' on 'Path2D'"),
      toFiniteDouble(x, "Failed to execute 'quadraticCurveTo' on 'Path2D'"),
      toFiniteDouble(y, "Failed to execute 'quadraticCurveTo' on 'Path2D'"),
    );
  }

  bezierCurveTo(
    control1X: unknown,
    control1Y: unknown,
    control2X: unknown,
    control2Y: unknown,
    x: unknown,
    y: unknown,
  ): void {
    pathBezierTo(
      recordOf(path2DRecords, this),
      toFiniteDouble(control1X, "Failed to execute 'bezierCurveTo' on 'Path2D'"),
      toFiniteDouble(control1Y, "Failed to execute 'bezierCurveTo' on 'Path2D'"),
      toFiniteDouble(control2X, "Failed to execute 'bezierCurveTo' on 'Path2D'"),
      toFiniteDouble(control2Y, "Failed to execute 'bezierCurveTo' on 'Path2D'"),
      toFiniteDouble(x, "Failed to execute 'bezierCurveTo' on 'Path2D'"),
      toFiniteDouble(y, "Failed to execute 'bezierCurveTo' on 'Path2D'"),
    );
  }

  arcTo(x1: unknown, y1: unknown, x2: unknown, y2: unknown, radius: unknown): void {
    pathArcTo(
      recordOf(path2DRecords, this),
      toFiniteDouble(x1, "Failed to execute 'arcTo' on 'Path2D'"),
      toFiniteDouble(y1, "Failed to execute 'arcTo' on 'Path2D'"),
      toFiniteDouble(x2, "Failed to execute 'arcTo' on 'Path2D'"),
      toFiniteDouble(y2, "Failed to execute 'arcTo' on 'Path2D'"),
      toFiniteDouble(radius, "Failed to execute 'arcTo' on 'Path2D'"),
    );
  }

  rect(x: unknown, y: unknown, width: unknown, height: unknown): void {
    const record = recordOf(path2DRecords, this);
    const left = toFiniteDouble(x, "Failed to execute 'rect' on 'Path2D'");
    const top = toFiniteDouble(y, "Failed to execute 'rect' on 'Path2D'");
    const w = toFiniteDouble(width, "Failed to execute 'rect' on 'Path2D'");
    const h = toFiniteDouble(height, "Failed to execute 'rect' on 'Path2D'");
    pathMoveTo(record, left, top);
    pathLineTo(record, left + w, top);
    pathLineTo(record, left + w, top + h);
    pathLineTo(record, left, top + h);
    pathClose(record);
  }

  roundRect(x: unknown, y: unknown, width: unknown, height: unknown, radii?: unknown): void {
    pathRoundRect(
      recordOf(path2DRecords, this),
      toFiniteDouble(x, "Failed to execute 'roundRect' on 'Path2D'"),
      toFiniteDouble(y, "Failed to execute 'roundRect' on 'Path2D'"),
      toFiniteDouble(width, "Failed to execute 'roundRect' on 'Path2D'"),
      toFiniteDouble(height, "Failed to execute 'roundRect' on 'Path2D'"),
      radii,
    );
  }

  arc(
    centerX: unknown,
    centerY: unknown,
    radius: unknown,
    startAngle: unknown,
    endAngle: unknown,
    counterClockwise?: unknown,
  ): void {
    pathArc(
      recordOf(path2DRecords, this),
      toFiniteDouble(centerX, "Failed to execute 'arc' on 'Path2D'"),
      toFiniteDouble(centerY, "Failed to execute 'arc' on 'Path2D'"),
      toFiniteDouble(radius, "Failed to execute 'arc' on 'Path2D'"),
      toFiniteDouble(radius, "Failed to execute 'arc' on 'Path2D'"),
      0,
      toFiniteDouble(startAngle, "Failed to execute 'arc' on 'Path2D'"),
      toFiniteDouble(endAngle, "Failed to execute 'arc' on 'Path2D'"),
      Boolean(counterClockwise),
    );
  }

  // eslint-disable-next-line max-params -- Canvas ellipse keeps its WebIDL signature.
  ellipse(
    centerX: unknown,
    centerY: unknown,
    radiusX: unknown,
    radiusY: unknown,
    rotation: unknown,
    startAngle: unknown,
    endAngle: unknown,
    counterClockwise?: unknown,
  ): void {
    pathArc(
      recordOf(path2DRecords, this),
      toFiniteDouble(centerX, "Failed to execute 'ellipse' on 'Path2D'"),
      toFiniteDouble(centerY, "Failed to execute 'ellipse' on 'Path2D'"),
      toFiniteDouble(radiusX, "Failed to execute 'ellipse' on 'Path2D'"),
      toFiniteDouble(radiusY, "Failed to execute 'ellipse' on 'Path2D'"),
      toFiniteDouble(rotation, "Failed to execute 'ellipse' on 'Path2D'"),
      toFiniteDouble(startAngle, "Failed to execute 'ellipse' on 'Path2D'"),
      toFiniteDouble(endAngle, "Failed to execute 'ellipse' on 'Path2D'"),
      Boolean(counterClockwise),
    );
  }
}

// --- Canvas state -----------------------------------------------------------

interface CanvasRecord {
  instance: OffscreenCanvas;
  width: number;
  height: number;
  pixels: Uint8ClampedArray;
  mode: "none" | "2d" | "bitmaprenderer";
  context: OffscreenCanvasRenderingContext2D | null;
  bitmapContext: ImageBitmapRenderingContext | null;
  handlers: Map<string, unknown>;
}

interface Canvas2DAttributes {
  alpha: boolean;
  colorSpace: string;
  colorType: string;
  desynchronized: boolean;
  willReadFrequently: boolean;
}

interface ContextSnapshot {
  globalAlpha: number;
  composite: string;
  imageSmoothingEnabled: boolean;
  imageSmoothingQuality: string;
  strokeStyle: Paint;
  fillStyle: Paint;
  shadowOffsetX: number;
  shadowOffsetY: number;
  shadowBlur: number;
  shadowColor: Rgba;
  lineWidth: number;
  lineCap: string;
  lineJoin: string;
  miterLimit: number;
  lineDashOffset: number;
  lineDash: number[];
  font: string;
  fontSize: number;
  textAlign: string;
  textBaseline: string;
  direction: string;
  letterSpacing: number;
  wordSpacing: number;
  fontKerning: string;
  fontStretch: string;
  fontVariantCaps: string;
  textRendering: string;
  lang: string;
  filter: string;
  transform: Matrix2D;
  clip: Uint8Array | null;
  path: PathRecord;
}

interface ContextRecord extends ContextSnapshot {
  canvas: CanvasRecord;
  attributes: Canvas2DAttributes;
  stack: ContextSnapshot[];
  scratchCoverage?: Uint8Array;
}

const CONTEXT_TOKEN = Symbol("kitesurfOffscreen2D");
const BITMAP_RENDERER_TOKEN = Symbol("kitesurfImageBitmapRenderer");

const canvasRecords = new WeakMap<object, CanvasRecord>();
const contextRecords = new WeakMap<object, ContextRecord>();

const DEFAULT_FONT = "10px sans-serif";

function defaultContextSnapshot(): ContextSnapshot {
  return {
    globalAlpha: 1,
    composite: "source-over",
    imageSmoothingEnabled: true,
    imageSmoothingQuality: "low",
    strokeStyle: solidPaint(OPAQUE_BLACK),
    fillStyle: solidPaint(OPAQUE_BLACK),
    shadowOffsetX: 0,
    shadowOffsetY: 0,
    shadowBlur: 0,
    shadowColor: { ...TRANSPARENT_BLACK },
    lineWidth: 1,
    lineCap: "butt",
    lineJoin: "miter",
    miterLimit: 10,
    lineDashOffset: 0,
    lineDash: [],
    font: DEFAULT_FONT,
    fontSize: 10,
    textAlign: "start",
    textBaseline: "alphabetic",
    direction: "inherit",
    letterSpacing: 0,
    wordSpacing: 0,
    fontKerning: "auto",
    fontStretch: "normal",
    fontVariantCaps: "normal",
    textRendering: "auto",
    lang: "",
    filter: "none",
    transform: identityMatrix2D(),
    clip: null,
    path: createPathRecord(),
  };
}

function resetContextRecord(record: ContextRecord, clearPixels: boolean): void {
  const snapshot = defaultContextSnapshot();
  Object.assign(record, snapshot);
  record.stack = [];
  if (clearPixels) record.canvas.pixels.fill(0);
}

function normalizeCanvas2DAttributes(options: unknown): Canvas2DAttributes {
  const context = "Failed to execute 'getContext' on 'OffscreenCanvas'";
  if (options === undefined || options === null) {
    return {
      alpha: true,
      colorSpace: "srgb",
      colorType: "unorm8",
      desynchronized: false,
      willReadFrequently: false,
    };
  }
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError(`${context}: the value is not a CanvasRenderingContext2DSettings.`);
  }
  const alpha = Reflect.get(options, "alpha");
  return {
    alpha: alpha === undefined ? true : Boolean(alpha),
    colorSpace: enumValue(
      options,
      "colorSpace",
      ["srgb", "srgb-linear", "display-p3", "display-p3-linear"],
      "srgb",
      context,
    ),
    colorType: enumValue(options, "colorType", ["unorm8", "float16"], "unorm8", context),
    desynchronized: Boolean(Reflect.get(options, "desynchronized")),
    willReadFrequently: Boolean(Reflect.get(options, "willReadFrequently")),
  };
}

function toPaint(value: unknown): Paint | null {
  if (typeof value === "object" && value !== null) {
    if (gradientClassRecords.has(value)) return { kind: "gradient", instance: value };
    if (patternClassRecords.has(value)) return { kind: "pattern", instance: value };
  }
  const color = parseColor(String(value));
  return color === null ? null : solidPaint(color);
}

function paintValue(paint: Paint): unknown {
  if (paint.kind === "color") return serializeColor(paint.color);
  return paint.instance;
}

// --- Paint pipeline ---------------------------------------------------------

function shiftedCoverage(
  coverage: Uint8Array,
  width: number,
  height: number,
  dx: number,
  dy: number,
): Uint8Array {
  if (dx === 0 && dy === 0) return coverage;
  const shifted = new Uint8Array(coverage.length);
  for (let y = 0; y < height; y++) {
    const sourceY = y - dy;
    if (sourceY < 0 || sourceY >= height) continue;
    for (let x = 0; x < width; x++) {
      const sourceX = x - dx;
      if (sourceX < 0 || sourceX >= width) continue;
      shifted[y * width + x] = coverage[sourceY * width + sourceX] ?? 0;
    }
  }
  return shifted;
}

function blurMask(mask: Uint8Array, width: number, height: number, radius: number): Uint8Array {
  if (radius <= 0) return mask;
  const horizontal = new Uint8Array(mask.length);
  const window = radius * 2 + 1;
  for (let y = 0; y < height; y++) {
    const row = y * width;
    let sum = 0;
    for (let x = -radius; x <= radius; x++) {
      if (x >= 0 && x < width) sum += mask[row + x] ?? 0;
    }
    for (let x = 0; x < width; x++) {
      horizontal[row + x] = Math.round(sum / window);
      const leaving = x - radius;
      const entering = x + radius + 1;
      if (leaving >= 0 && leaving < width) sum -= mask[row + leaving] ?? 0;
      if (entering >= 0 && entering < width) sum += mask[row + entering] ?? 0;
    }
  }
  const vertical = new Uint8Array(mask.length);
  for (let x = 0; x < width; x++) {
    let sum = 0;
    for (let y = -radius; y <= radius; y++) {
      if (y >= 0 && y < height) sum += horizontal[y * width + x] ?? 0;
    }
    for (let y = 0; y < height; y++) {
      vertical[y * width + x] = Math.round(sum / window);
      const leaving = y - radius;
      const entering = y + radius + 1;
      if (leaving >= 0 && leaving < height) sum -= horizontal[leaving * width + x] ?? 0;
      if (entering >= 0 && entering < height) sum += horizontal[entering * width + x] ?? 0;
    }
  }
  return vertical;
}

interface CoverageMask {
  data: Uint8Array;
  bounds: CoverageBounds;
  scratch: boolean;
}

function clearScratchRegion(mask: CoverageMask, width: number): void {
  if (!mask.scratch) return;
  const { minX, minY, maxX, maxY } = mask.bounds;
  for (let y = minY; y <= maxY; y++) {
    const rowStart = y * width + minX;
    mask.data.fill(0, rowStart, y * width + maxX + 1);
  }
}

function paintCoverage(
  record: ContextRecord,
  coverage: Uint8Array,
  paint: Paint,
  bounds?: CoverageBounds,
): void {
  const canvas = record.canvas;
  const width = canvas.width;
  const height = canvas.height;
  if (width === 0 || height === 0) return;
  const pixels = canvas.pixels;
  const inverse = invertMatrix(record.transform) ?? identityMatrix2D();
  const sampler = makeSampler(paint, inverse);
  const clip = record.clip;
  const alpha = record.globalAlpha;
  const composite = record.composite;
  const minX = bounds ? Math.max(0, bounds.minX) : 0;
  const maxX = bounds ? Math.min(width - 1, bounds.maxX) : width - 1;
  const minY = bounds ? Math.max(0, bounds.minY) : 0;
  const maxY = bounds ? Math.min(height - 1, bounds.maxY) : height - 1;
  for (let y = minY; y <= maxY; y++) {
    const row = y * width;
    for (let x = minX; x <= maxX; x++) {
      const index = row + x;
      const value = coverage[index] ?? 0;
      if (value === 0) continue;
      const clipValue = clip === null ? 1 : (clip[index] ?? 0) / 255;
      if (clipValue === 0) continue;
      const factor = (value / 255) * clipValue * alpha;
      if (factor <= 0) continue;
      const color = sampler(x + 0.5, y + 0.5);
      if (color === null || color.a <= 0) continue;
      blendPixel(pixels, index * 4, color, factor, composite);
    }
  }
}

function clearCoverage(record: ContextRecord, mask: CoverageMask): void {
  const canvas = record.canvas;
  const width = canvas.width;
  if (width === 0 || canvas.height === 0) return;
  const pixels = canvas.pixels;
  const clip = record.clip;
  const { minX, minY, maxX, maxY } = mask.bounds;
  const coverage = mask.data;
  for (let y = minY; y <= maxY; y++) {
    const row = y * width;
    for (let x = minX; x <= maxX; x++) {
      const index = row + x;
      const value = coverage[index] ?? 0;
      if (value === 0) continue;
      const clipValue = clip === null ? 1 : (clip[index] ?? 0) / 255;
      const factor = (value / 255) * clipValue;
      if (factor <= 0) continue;
      const offset = index * 4;
      if (factor >= 1) {
        pixels[offset] = 0;
        pixels[offset + 1] = 0;
        pixels[offset + 2] = 0;
        pixels[offset + 3] = 0;
        continue;
      }
      const remaining = (pixels[offset + 3] ?? 0) * (1 - factor);
      if (remaining <= 0) {
        pixels[offset] = 0;
        pixels[offset + 1] = 0;
        pixels[offset + 2] = 0;
        pixels[offset + 3] = 0;
      } else {
        pixels[offset + 3] = Math.round(remaining);
      }
    }
  }
  clearScratchRegion(mask, width);
}

function hasVisibleShadow(record: ContextRecord): boolean {
  return (
    record.shadowColor.a > 0 &&
    (record.shadowBlur > 0 || record.shadowOffsetX !== 0 || record.shadowOffsetY !== 0)
  );
}

function paintWithShadow(record: ContextRecord, mask: CoverageMask, paint: Paint): void {
  const width = record.canvas.width;
  const height = record.canvas.height;
  if (hasVisibleShadow(record)) {
    const matrix = record.transform;
    const scale = matrixScale(matrix);
    const dx = Math.round(matrix.a * record.shadowOffsetX + matrix.c * record.shadowOffsetY);
    const dy = Math.round(matrix.b * record.shadowOffsetX + matrix.d * record.shadowOffsetY);
    const radius = Math.max(0, Math.round((record.shadowBlur * scale) / 2));
    let shadowMask = shiftedCoverage(mask.data, width, height, dx, dy);
    if (radius > 0) shadowMask = blurMask(shadowMask, width, height, radius);
    const shadowAlpha = record.globalAlpha;
    const composite = record.composite;
    record.globalAlpha = record.shadowColor.a;
    record.composite = "source-over";
    paintCoverage(record, shadowMask, solidPaint({ ...record.shadowColor, a: 1 }), {
      minX: Math.max(0, mask.bounds.minX + dx - radius),
      maxX: Math.min(width - 1, mask.bounds.maxX + dx + radius),
      minY: Math.max(0, mask.bounds.minY + dy - radius),
      maxY: Math.min(height - 1, mask.bounds.maxY + dy + radius),
    });
    record.globalAlpha = shadowAlpha;
    record.composite = composite;
  }
  paintCoverage(record, mask.data, paint, mask.bounds);
  clearScratchRegion(mask, width);
}

function acquireCoverage(record: ContextRecord, owned: boolean): Uint8Array {
  const size = record.canvas.width * record.canvas.height;
  if (owned) return new Uint8Array(size);
  let scratch = record.scratchCoverage;
  if (scratch === undefined || scratch.length !== size) {
    scratch = new Uint8Array(size);
    record.scratchCoverage = scratch;
  }
  return scratch;
}

function fillPathCoverage(
  record: ContextRecord,
  path: PathRecord,
  rule: string,
  owned = false,
): CoverageMask | null {
  const polygons = pathPolygons(path, record.transform);
  if (polygons.length === 0) return null;
  const coverage = acquireCoverage(record, owned);
  const bounds = rasterizePolygons(
    polygons,
    record.canvas.width,
    record.canvas.height,
    rule,
    coverage,
    false,
  );
  if (bounds === null) return null;
  return { data: coverage, bounds, scratch: !owned };
}

function strokePathCoverage(record: ContextRecord, path: PathRecord): CoverageMask | null {
  const polylines = strokePolylines(path, record.lineDash, record.lineDashOffset);
  if (polylines.length === 0) return null;
  const polygons = strokePolygons(
    polylines,
    record.transform,
    record.lineWidth,
    record.lineCap,
    record.lineJoin,
    record.miterLimit,
  );
  if (polygons.length === 0) return null;
  const coverage = acquireCoverage(record, false);
  const bounds = rasterizePolygons(
    polygons,
    record.canvas.width,
    record.canvas.height,
    "nonzero",
    coverage,
    true,
  );
  if (bounds === null) return null;
  return { data: coverage, bounds, scratch: true };
}

function rectPath(x: number, y: number, width: number, height: number): PathRecord {
  const path = createPathRecord();
  pathMoveTo(path, x, y);
  pathLineTo(path, x + width, y);
  pathLineTo(path, x + width, y + height);
  pathLineTo(path, x, y + height);
  pathClose(path);
  return path;
}

/** The axis-aligned, unclipped, opaque fast path shared by fillRect and clearRect. */
function deviceRect(
  record: ContextRecord,
  x: number,
  y: number,
  width: number,
  height: number,
): { x0: number; y0: number; x1: number; y1: number } | null {
  const matrix = record.transform;
  if (!isAxisAligned(matrix) || record.clip !== null) return null;
  if (matrix.a <= 0 || matrix.d <= 0) return null;
  const x0 = matrix.a * x + matrix.e;
  const x1 = matrix.a * (x + width) + matrix.e;
  const y0 = matrix.d * y + matrix.f;
  const y1 = matrix.d * (y + height) + matrix.f;
  if (
    !Number.isInteger(x0) ||
    !Number.isInteger(x1) ||
    !Number.isInteger(y0) ||
    !Number.isInteger(y1)
  ) {
    return null;
  }
  return { x0, y0, x1, y1 };
}

function fillDeviceRect(
  record: ContextRecord,
  rect: { x0: number; y0: number; x1: number; y1: number },
  color: Rgba,
): void {
  const canvas = record.canvas;
  const left = clamp(Math.min(rect.x0, rect.x1), 0, canvas.width);
  const right = clamp(Math.max(rect.x0, rect.x1), 0, canvas.width);
  const top = clamp(Math.min(rect.y0, rect.y1), 0, canvas.height);
  const bottom = clamp(Math.max(rect.y0, rect.y1), 0, canvas.height);
  if (left >= right || top >= bottom) return;
  const pixels = canvas.pixels;
  const r = Math.round(clamp(color.r, 0, 255));
  const g = Math.round(clamp(color.g, 0, 255));
  const b = Math.round(clamp(color.b, 0, 255));
  const a = Math.round(clamp01(color.a) * 255);
  for (let y = top; y < bottom; y++) {
    let offset = (y * canvas.width + left) * 4;
    for (let x = left; x < right; x++) {
      pixels[offset] = r;
      pixels[offset + 1] = g;
      pixels[offset + 2] = b;
      pixels[offset + 3] = a;
      offset += 4;
    }
  }
}

function clearDeviceRect(
  record: ContextRecord,
  rect: { x0: number; y0: number; x1: number; y1: number },
): void {
  const canvas = record.canvas;
  const left = clamp(Math.min(rect.x0, rect.x1), 0, canvas.width);
  const right = clamp(Math.max(rect.x0, rect.x1), 0, canvas.width);
  const top = clamp(Math.min(rect.y0, rect.y1), 0, canvas.height);
  const bottom = clamp(Math.max(rect.y0, rect.y1), 0, canvas.height);
  if (left >= right || top >= bottom) return;
  const pixels = canvas.pixels;
  for (let y = top; y < bottom; y++) {
    pixels.fill(0, (y * canvas.width + left) * 4, (y * canvas.width + right) * 4);
  }
}

// --- Text -------------------------------------------------------------------

const FONT_SIZE_PATTERN =
  /^([+-]?(?:\d+\.?\d*|\.\d+))(px|pt|pc|in|cm|mm|q|em|rem|ex|ch|vw|vh|vmin|vmax|%)$/i;

function fontSizeToPx(value: number, unit: string): number {
  switch (unit) {
    case "pt":
      return (value * 96) / 72;
    case "pc":
      return value * 16;
    case "in":
      return value * 96;
    case "cm":
      return (value * 96) / 2.54;
    case "mm":
      return (value * 96) / 25.4;
    case "q":
      return (value * 96) / 101.6;
    case "em":
    case "rem":
      return value * 16;
    case "ex":
    case "ch":
      return value * 8;
    case "vw":
    case "vh":
    case "vmin":
    case "vmax":
      return value * 8;
    case "%":
      return (value * 10) / 100;
    default:
      return value;
  }
}

interface ParsedFont {
  css: string;
  size: number;
}

function parseFont(value: string): ParsedFont | null {
  const text = value.trim().replace(/\s+/g, " ");
  if (text === "") return null;
  const tokens = text.split(" ");
  let sizeIndex = -1;
  let size = 0;
  for (let index = 0; index < tokens.length; index++) {
    const token = tokens[index] ?? "";
    const sizePart = token.split("/")[0] ?? "";
    const match = FONT_SIZE_PATTERN.exec(sizePart);
    if (match === null) continue;
    sizeIndex = index;
    size = fontSizeToPx(Number(match[1]), (match[2] ?? "px").toLowerCase());
    break;
  }
  if (sizeIndex === -1 || !(size > 0)) return null;
  const family = tokens.slice(sizeIndex + 1).join(" ");
  if (family === "") return null;
  return { css: tokens.join(" "), size };
}

const FILTER_LIST_PATTERN =
  /^(?:(?:blur|brightness|contrast|drop-shadow|grayscale|hue-rotate|invert|opacity|saturate|sepia)\((?:[^()]|\([^()]*\))*\)\s*)+$/i;

function parseFilter(value: string): string | null {
  const text = value.trim();
  if (text === "") return null;
  if (text.toLowerCase() === "none") return "none";
  return FILTER_LIST_PATTERN.test(text) ? text : null;
}

const CSS_LENGTH_PATTERN =
  /^([+-]?(?:\d+\.?\d*|\.\d+))(px|pt|pc|in|cm|mm|q|em|rem|ex|ch|vw|vh|vmin|vmax)$/i;

function parseSpacing(value: string): number | null {
  const text = value.trim();
  if (text.toLowerCase() === "normal") return 0;
  const match = CSS_LENGTH_PATTERN.exec(text);
  if (match === null) return null;
  return fontSizeToPx(Number(match[1]), (match[2] ?? "px").toLowerCase());
}

function textAdvance(record: ContextRecord, text: string): number {
  let width = 0;
  for (const character of text) {
    width += record.fontSize * 0.6 + record.letterSpacing;
    if (character === " ") width += record.wordSpacing;
  }
  return width;
}

function textPath(record: ContextRecord, text: string, x: number, y: number): PathRecord {
  const path = createPathRecord();
  const size = record.fontSize;
  let cursor = x;
  for (const character of text) {
    const advance = size * 0.6;
    pathMoveTo(path, cursor, y - size * 0.8);
    pathLineTo(path, cursor + advance, y - size * 0.8);
    pathLineTo(path, cursor + advance, y + size * 0.2);
    pathLineTo(path, cursor, y + size * 0.2);
    pathClose(path);
    cursor += advance + record.letterSpacing;
    if (character === " ") cursor += record.wordSpacing;
  }
  return path;
}

// --- OffscreenCanvasRenderingContext2D --------------------------------------

const COMPOSITE_OPERATIONS = [
  "source-over",
  "source-in",
  "source-out",
  "source-atop",
  "destination-over",
  "destination-in",
  "destination-out",
  "destination-atop",
  "lighter",
  "copy",
  "xor",
  "multiply",
  "screen",
  "overlay",
  "darken",
  "lighten",
  "color-dodge",
  "color-burn",
  "hard-light",
  "soft-light",
  "difference",
  "exclusion",
  "hue",
  "saturation",
  "color",
  "luminosity",
] as const;

class OffscreenCanvasRenderingContext2D {
  constructor(token?: symbol, canvas?: CanvasRecord, attributes?: Canvas2DAttributes) {
    if (token !== CONTEXT_TOKEN || canvas === undefined || attributes === undefined) {
      throw new TypeError("Illegal constructor");
    }
    const snapshot = defaultContextSnapshot();
    const record: ContextRecord = {
      ...snapshot,
      canvas,
      attributes,
      stack: [],
    };
    contextRecords.set(this, record);
  }

  get canvas(): OffscreenCanvas {
    return recordOf(contextRecords, this).canvas.instance;
  }

  get globalAlpha(): number {
    return recordOf(contextRecords, this).globalAlpha;
  }
  set globalAlpha(value: unknown) {
    const record = recordOf(contextRecords, this);
    const number = toUnrestrictedDouble(value);
    if (!Number.isFinite(number) || number < 0 || number > 1) return;
    record.globalAlpha = number;
  }

  get globalCompositeOperation(): string {
    return recordOf(contextRecords, this).composite;
  }
  set globalCompositeOperation(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    for (const operation of COMPOSITE_OPERATIONS) {
      if (operation === text) {
        record.composite = text;
        return;
      }
    }
  }

  get imageSmoothingEnabled(): boolean {
    return recordOf(contextRecords, this).imageSmoothingEnabled;
  }
  set imageSmoothingEnabled(value: unknown) {
    recordOf(contextRecords, this).imageSmoothingEnabled = Boolean(value);
  }

  get imageSmoothingQuality(): string {
    return recordOf(contextRecords, this).imageSmoothingQuality;
  }
  set imageSmoothingQuality(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    if (text === "low" || text === "medium" || text === "high") {
      record.imageSmoothingQuality = text;
    }
  }

  get strokeStyle(): unknown {
    return paintValue(recordOf(contextRecords, this).strokeStyle);
  }
  set strokeStyle(value: unknown) {
    const record = recordOf(contextRecords, this);
    const paint = toPaint(value);
    if (paint !== null) record.strokeStyle = paint;
  }

  get fillStyle(): unknown {
    return paintValue(recordOf(contextRecords, this).fillStyle);
  }
  set fillStyle(value: unknown) {
    const record = recordOf(contextRecords, this);
    const paint = toPaint(value);
    if (paint !== null) record.fillStyle = paint;
  }

  get shadowOffsetX(): number {
    return recordOf(contextRecords, this).shadowOffsetX;
  }
  set shadowOffsetX(value: unknown) {
    const record = recordOf(contextRecords, this);
    const number = toUnrestrictedDouble(value);
    if (Number.isFinite(number)) record.shadowOffsetX = number;
  }

  get shadowOffsetY(): number {
    return recordOf(contextRecords, this).shadowOffsetY;
  }
  set shadowOffsetY(value: unknown) {
    const record = recordOf(contextRecords, this);
    const number = toUnrestrictedDouble(value);
    if (Number.isFinite(number)) record.shadowOffsetY = number;
  }

  get shadowBlur(): number {
    return recordOf(contextRecords, this).shadowBlur;
  }
  set shadowBlur(value: unknown) {
    const record = recordOf(contextRecords, this);
    const number = toUnrestrictedDouble(value);
    if (Number.isFinite(number) && number >= 0) record.shadowBlur = number;
  }

  get shadowColor(): string {
    return serializeColor(recordOf(contextRecords, this).shadowColor);
  }
  set shadowColor(value: unknown) {
    const record = recordOf(contextRecords, this);
    const color = parseColor(String(value));
    if (color !== null) record.shadowColor = color;
  }

  get lineWidth(): number {
    return recordOf(contextRecords, this).lineWidth;
  }
  set lineWidth(value: unknown) {
    const record = recordOf(contextRecords, this);
    const number = toUnrestrictedDouble(value);
    if (Number.isFinite(number) && number > 0) record.lineWidth = number;
  }

  get lineCap(): string {
    return recordOf(contextRecords, this).lineCap;
  }
  set lineCap(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    if (text === "butt" || text === "round" || text === "square") record.lineCap = text;
  }

  get lineJoin(): string {
    return recordOf(contextRecords, this).lineJoin;
  }
  set lineJoin(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    if (text === "bevel" || text === "round" || text === "miter") record.lineJoin = text;
  }

  get miterLimit(): number {
    return recordOf(contextRecords, this).miterLimit;
  }
  set miterLimit(value: unknown) {
    const record = recordOf(contextRecords, this);
    const number = toUnrestrictedDouble(value);
    if (Number.isFinite(number) && number > 0) record.miterLimit = number;
  }

  get lineDashOffset(): number {
    return recordOf(contextRecords, this).lineDashOffset;
  }
  set lineDashOffset(value: unknown) {
    const record = recordOf(contextRecords, this);
    const number = toUnrestrictedDouble(value);
    if (Number.isFinite(number)) record.lineDashOffset = number;
  }

  get font(): string {
    return recordOf(contextRecords, this).font;
  }
  set font(value: unknown) {
    const record = recordOf(contextRecords, this);
    const parsed = parseFont(String(value));
    if (parsed === null) return;
    record.font = parsed.css;
    record.fontSize = parsed.size;
  }

  get textAlign(): string {
    return recordOf(contextRecords, this).textAlign;
  }
  set textAlign(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    if (
      text === "start" ||
      text === "end" ||
      text === "left" ||
      text === "right" ||
      text === "center"
    ) {
      record.textAlign = text;
    }
  }

  get textBaseline(): string {
    return recordOf(contextRecords, this).textBaseline;
  }
  set textBaseline(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    if (
      text === "top" ||
      text === "hanging" ||
      text === "middle" ||
      text === "alphabetic" ||
      text === "ideographic" ||
      text === "bottom"
    ) {
      record.textBaseline = text;
    }
  }

  get direction(): string {
    return recordOf(contextRecords, this).direction;
  }
  set direction(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    if (text === "ltr" || text === "rtl" || text === "inherit") record.direction = text;
  }

  get letterSpacing(): string {
    return `${recordOf(contextRecords, this).letterSpacing}px`;
  }
  set letterSpacing(value: unknown) {
    const record = recordOf(contextRecords, this);
    const parsed = parseSpacing(String(value));
    if (parsed === null || parsed < 0) return;
    record.letterSpacing = parsed;
  }

  get wordSpacing(): string {
    return `${recordOf(contextRecords, this).wordSpacing}px`;
  }
  set wordSpacing(value: unknown) {
    const record = recordOf(contextRecords, this);
    const parsed = parseSpacing(String(value));
    if (parsed === null || parsed < 0) return;
    record.wordSpacing = parsed;
  }

  get fontKerning(): string {
    return recordOf(contextRecords, this).fontKerning;
  }
  set fontKerning(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    if (text === "auto" || text === "normal" || text === "none") record.fontKerning = text;
  }

  get fontStretch(): string {
    return recordOf(contextRecords, this).fontStretch;
  }
  set fontStretch(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    const allowed = [
      "normal",
      "ultra-condensed",
      "extra-condensed",
      "condensed",
      "semi-condensed",
      "semi-expanded",
      "expanded",
      "extra-expanded",
      "ultra-expanded",
    ];
    if (allowed.includes(text)) record.fontStretch = text;
  }

  get fontVariantCaps(): string {
    return recordOf(contextRecords, this).fontVariantCaps;
  }
  set fontVariantCaps(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    const allowed = [
      "normal",
      "small-caps",
      "all-small-caps",
      "petite-caps",
      "all-petite-caps",
      "unicase",
      "titling-caps",
    ];
    if (allowed.includes(text)) record.fontVariantCaps = text;
  }

  get textRendering(): string {
    return recordOf(contextRecords, this).textRendering;
  }
  set textRendering(value: unknown) {
    const record = recordOf(contextRecords, this);
    const text = String(value);
    const allowed = ["auto", "optimizeSpeed", "optimizeLegibility", "geometricPrecision"];
    if (allowed.includes(text)) record.textRendering = text;
  }

  get lang(): string {
    return recordOf(contextRecords, this).lang;
  }
  set lang(value: unknown) {
    recordOf(contextRecords, this).lang = String(value);
  }

  get filter(): string {
    return recordOf(contextRecords, this).filter;
  }
  set filter(value: unknown) {
    const record = recordOf(contextRecords, this);
    const parsed = parseFilter(String(value));
    if (parsed !== null) record.filter = parsed;
  }

  getContextAttributes(): Canvas2DAttributes {
    const attributes = recordOf(contextRecords, this).attributes;
    return { ...attributes };
  }

  isContextLost(): boolean {
    return false;
  }

  save(): void {
    const record = recordOf(contextRecords, this);
    if (record.stack.length >= MAX_SAVE_DEPTH) return;
    record.stack.push({
      globalAlpha: record.globalAlpha,
      composite: record.composite,
      imageSmoothingEnabled: record.imageSmoothingEnabled,
      imageSmoothingQuality: record.imageSmoothingQuality,
      strokeStyle: record.strokeStyle,
      fillStyle: record.fillStyle,
      shadowOffsetX: record.shadowOffsetX,
      shadowOffsetY: record.shadowOffsetY,
      shadowBlur: record.shadowBlur,
      shadowColor: { ...record.shadowColor },
      lineWidth: record.lineWidth,
      lineCap: record.lineCap,
      lineJoin: record.lineJoin,
      miterLimit: record.miterLimit,
      lineDashOffset: record.lineDashOffset,
      lineDash: record.lineDash.slice(),
      font: record.font,
      fontSize: record.fontSize,
      textAlign: record.textAlign,
      textBaseline: record.textBaseline,
      direction: record.direction,
      letterSpacing: record.letterSpacing,
      wordSpacing: record.wordSpacing,
      fontKerning: record.fontKerning,
      fontStretch: record.fontStretch,
      fontVariantCaps: record.fontVariantCaps,
      textRendering: record.textRendering,
      lang: record.lang,
      filter: record.filter,
      transform: { ...record.transform },
      clip: record.clip,
      path: copyPathRecord(record.path),
    });
  }

  restore(): void {
    const record = recordOf(contextRecords, this);
    const snapshot = record.stack.pop();
    if (snapshot === undefined) return;
    Object.assign(record, snapshot);
  }

  reset(): void {
    resetContextRecord(recordOf(contextRecords, this), true);
  }

  translate(x: unknown, y: unknown): void {
    const record = recordOf(contextRecords, this);
    const tx = toFiniteDouble(
      x,
      "Failed to execute 'translate' on 'OffscreenCanvasRenderingContext2D'",
    );
    const ty = toFiniteDouble(
      y,
      "Failed to execute 'translate' on 'OffscreenCanvasRenderingContext2D'",
    );
    record.transform = multiplyMatrix(record.transform, {
      a: 1,
      b: 0,
      c: 0,
      d: 1,
      e: tx,
      f: ty,
    });
  }

  scale(x: unknown, y?: unknown): void {
    const record = recordOf(contextRecords, this);
    const sx = toFiniteDouble(
      x,
      "Failed to execute 'scale' on 'OffscreenCanvasRenderingContext2D'",
    );
    const sy =
      y === undefined
        ? sx
        : toFiniteDouble(y, "Failed to execute 'scale' on 'OffscreenCanvasRenderingContext2D'");
    record.transform = multiplyMatrix(record.transform, {
      a: sx,
      b: 0,
      c: 0,
      d: sy,
      e: 0,
      f: 0,
    });
  }

  rotate(angle: unknown): void {
    const record = recordOf(contextRecords, this);
    const radians = toFiniteDouble(
      angle,
      "Failed to execute 'rotate' on 'OffscreenCanvasRenderingContext2D'",
    );
    const cos = Math.cos(radians);
    const sin = Math.sin(radians);
    record.transform = multiplyMatrix(record.transform, {
      a: cos,
      b: sin,
      c: -sin,
      d: cos,
      e: 0,
      f: 0,
    });
  }

  transform(a: unknown, b: unknown, c: unknown, d: unknown, e: unknown, f: unknown): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 6) {
      throw new TypeError(
        "Failed to execute 'transform' on 'OffscreenCanvasRenderingContext2D': 6 arguments required.",
      );
    }
    record.transform = multiplyMatrix(record.transform, {
      a: toFiniteDouble(a, "Failed to execute 'transform'"),
      b: toFiniteDouble(b, "Failed to execute 'transform'"),
      c: toFiniteDouble(c, "Failed to execute 'transform'"),
      d: toFiniteDouble(d, "Failed to execute 'transform'"),
      e: toFiniteDouble(e, "Failed to execute 'transform'"),
      f: toFiniteDouble(f, "Failed to execute 'transform'"),
    });
  }

  setTransform(a?: unknown, b?: unknown, c?: unknown, d?: unknown, e?: unknown, f?: unknown): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length === 1) {
      record.transform = resolveMatrix2D(a);
      return;
    }
    if (arguments.length < 6) {
      throw new TypeError(
        "Failed to execute 'setTransform' on 'OffscreenCanvasRenderingContext2D': 6 arguments required.",
      );
    }
    record.transform = {
      a: toFiniteDouble(a, "Failed to execute 'setTransform'"),
      b: toFiniteDouble(b, "Failed to execute 'setTransform'"),
      c: toFiniteDouble(c, "Failed to execute 'setTransform'"),
      d: toFiniteDouble(d, "Failed to execute 'setTransform'"),
      e: toFiniteDouble(e, "Failed to execute 'setTransform'"),
      f: toFiniteDouble(f, "Failed to execute 'setTransform'"),
    };
  }

  resetTransform(): void {
    recordOf(contextRecords, this).transform = identityMatrix2D();
  }

  getTransform(): DOMMatrix {
    const matrix = recordOf(contextRecords, this).transform;
    const result = new DOMMatrix();
    result.a = matrix.a;
    result.b = matrix.b;
    result.c = matrix.c;
    result.d = matrix.d;
    result.e = matrix.e;
    result.f = matrix.f;
    return result;
  }

  createLinearGradient(x0: unknown, y0: unknown, x1: unknown, y1: unknown): CanvasGradient {
    if (arguments.length < 4) {
      throw new TypeError(
        "Failed to execute 'createLinearGradient' on 'OffscreenCanvasRenderingContext2D': 4 arguments required.",
      );
    }
    return createGradient({
      type: "linear",
      x0: toFiniteDouble(x0, "Failed to execute 'createLinearGradient'"),
      y0: toFiniteDouble(y0, "Failed to execute 'createLinearGradient'"),
      r0: 0,
      x1: toFiniteDouble(x1, "Failed to execute 'createLinearGradient'"),
      y1: toFiniteDouble(y1, "Failed to execute 'createLinearGradient'"),
      r1: 0,
      startAngle: 0,
      stops: [],
    }) as CanvasGradient;
  }

  createRadialGradient(
    x0: unknown,
    y0: unknown,
    r0: unknown,
    x1: unknown,
    y1: unknown,
    r1: unknown,
  ): CanvasGradient {
    if (arguments.length < 6) {
      throw new TypeError(
        "Failed to execute 'createRadialGradient' on 'OffscreenCanvasRenderingContext2D': 6 arguments required.",
      );
    }
    const startRadius = toFiniteDouble(r0, "Failed to execute 'createRadialGradient'");
    const endRadius = toFiniteDouble(r1, "Failed to execute 'createRadialGradient'");
    if (startRadius < 0 || endRadius < 0) {
      throw domException("The radius must not be negative.", "IndexSizeError");
    }
    return createGradient({
      type: "radial",
      x0: toFiniteDouble(x0, "Failed to execute 'createRadialGradient'"),
      y0: toFiniteDouble(y0, "Failed to execute 'createRadialGradient'"),
      r0: startRadius,
      x1: toFiniteDouble(x1, "Failed to execute 'createRadialGradient'"),
      y1: toFiniteDouble(y1, "Failed to execute 'createRadialGradient'"),
      r1: endRadius,
      startAngle: 0,
      stops: [],
    }) as CanvasGradient;
  }

  createConicGradient(startAngle: unknown, x: unknown, y: unknown): CanvasGradient {
    if (arguments.length < 3) {
      throw new TypeError(
        "Failed to execute 'createConicGradient' on 'OffscreenCanvasRenderingContext2D': 3 arguments required.",
      );
    }
    return createGradient({
      type: "conic",
      x0: toFiniteDouble(x, "Failed to execute 'createConicGradient'"),
      y0: toFiniteDouble(y, "Failed to execute 'createConicGradient'"),
      r0: 0,
      x1: 0,
      y1: 0,
      r1: 0,
      startAngle: toFiniteDouble(startAngle, "Failed to execute 'createConicGradient'"),
      stops: [],
    }) as CanvasGradient;
  }

  createPattern(image: unknown, repetition: unknown): CanvasPattern | null {
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to execute 'createPattern' on 'OffscreenCanvasRenderingContext2D': 2 arguments required.",
      );
    }
    const name = String(repetition);
    if (name !== "repeat" && name !== "repeat-x" && name !== "repeat-y" && name !== "no-repeat") {
      throw new TypeError(
        `Failed to execute 'createPattern' on 'OffscreenCanvasRenderingContext2D': '${name}' is not a valid repetition.`,
      );
    }
    if (typeof image !== "object" || image === null) return null;
    const bitmap = bitmapRecords.get(image);
    if (bitmap !== undefined) {
      if (bitmap.pixels === null) {
        throw domException("The ImageBitmap has been closed.", "InvalidStateError");
      }
      return createPattern(
        { width: bitmap.width, height: bitmap.height, pixels: bitmap.pixels },
        name,
      ) as CanvasPattern;
    }
    const canvas = canvasRecords.get(image);
    if (canvas !== undefined) {
      return createPattern(
        { width: canvas.width, height: canvas.height, pixels: canvas.pixels },
        name,
      ) as CanvasPattern;
    }
    throw new TypeError(
      "Failed to execute 'createPattern' on 'OffscreenCanvasRenderingContext2D': the image is not a CanvasImageSource.",
    );
  }

  clearRect(x: unknown, y: unknown, width: unknown, height: unknown): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 4) {
      throw new TypeError(
        "Failed to execute 'clearRect' on 'OffscreenCanvasRenderingContext2D': 4 arguments required.",
      );
    }
    const left = toFiniteDouble(x, "Failed to execute 'clearRect'");
    const top = toFiniteDouble(y, "Failed to execute 'clearRect'");
    const w = toFiniteDouble(width, "Failed to execute 'clearRect'");
    const h = toFiniteDouble(height, "Failed to execute 'clearRect'");
    if (w === 0 || h === 0) return;
    const rect = deviceRect(record, left, top, w, h);
    if (rect !== null) {
      clearDeviceRect(record, rect);
      return;
    }
    const coverage = fillPathCoverage(record, rectPath(left, top, w, h), "nonzero");
    if (coverage !== null) clearCoverage(record, coverage);
  }

  fillRect(x: unknown, y: unknown, width: unknown, height: unknown): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 4) {
      throw new TypeError(
        "Failed to execute 'fillRect' on 'OffscreenCanvasRenderingContext2D': 4 arguments required.",
      );
    }
    const left = toFiniteDouble(x, "Failed to execute 'fillRect'");
    const top = toFiniteDouble(y, "Failed to execute 'fillRect'");
    const w = toFiniteDouble(width, "Failed to execute 'fillRect'");
    const h = toFiniteDouble(height, "Failed to execute 'fillRect'");
    if (w === 0 || h === 0) return;
    const fill = record.fillStyle;
    if (
      fill.kind === "color" &&
      fill.color.a >= 1 &&
      record.globalAlpha === 1 &&
      !hasVisibleShadow(record) &&
      (record.composite === "source-over" || record.composite === "copy")
    ) {
      const rect = deviceRect(record, left, top, w, h);
      if (rect !== null) {
        fillDeviceRect(record, rect, fill.color);
        return;
      }
    }
    const coverage = fillPathCoverage(record, rectPath(left, top, w, h), "nonzero");
    if (coverage !== null) paintWithShadow(record, coverage, fill);
  }

  strokeRect(x: unknown, y: unknown, width: unknown, height: unknown): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 4) {
      throw new TypeError(
        "Failed to execute 'strokeRect' on 'OffscreenCanvasRenderingContext2D': 4 arguments required.",
      );
    }
    const left = toFiniteDouble(x, "Failed to execute 'strokeRect'");
    const top = toFiniteDouble(y, "Failed to execute 'strokeRect'");
    const w = toFiniteDouble(width, "Failed to execute 'strokeRect'");
    const h = toFiniteDouble(height, "Failed to execute 'strokeRect'");
    if (w === 0 && h === 0) return;
    const coverage = strokePathCoverage(record, rectPath(left, top, w, h));
    if (coverage !== null) paintWithShadow(record, coverage, record.strokeStyle);
  }

  beginPath(): void {
    const record = recordOf(contextRecords, this);
    record.path = createPathRecord();
  }

  closePath(): void {
    pathClose(recordOf(contextRecords, this).path);
  }

  moveTo(x: unknown, y: unknown): void {
    pathMoveTo(
      recordOf(contextRecords, this).path,
      toFiniteDouble(x, "Failed to execute 'moveTo'"),
      toFiniteDouble(y, "Failed to execute 'moveTo'"),
    );
  }

  lineTo(x: unknown, y: unknown): void {
    pathLineTo(
      recordOf(contextRecords, this).path,
      toFiniteDouble(x, "Failed to execute 'lineTo'"),
      toFiniteDouble(y, "Failed to execute 'lineTo'"),
    );
  }

  quadraticCurveTo(controlX: unknown, controlY: unknown, x: unknown, y: unknown): void {
    pathQuadraticTo(
      recordOf(contextRecords, this).path,
      toFiniteDouble(controlX, "Failed to execute 'quadraticCurveTo'"),
      toFiniteDouble(controlY, "Failed to execute 'quadraticCurveTo'"),
      toFiniteDouble(x, "Failed to execute 'quadraticCurveTo'"),
      toFiniteDouble(y, "Failed to execute 'quadraticCurveTo'"),
    );
  }

  bezierCurveTo(
    control1X: unknown,
    control1Y: unknown,
    control2X: unknown,
    control2Y: unknown,
    x: unknown,
    y: unknown,
  ): void {
    pathBezierTo(
      recordOf(contextRecords, this).path,
      toFiniteDouble(control1X, "Failed to execute 'bezierCurveTo'"),
      toFiniteDouble(control1Y, "Failed to execute 'bezierCurveTo'"),
      toFiniteDouble(control2X, "Failed to execute 'bezierCurveTo'"),
      toFiniteDouble(control2Y, "Failed to execute 'bezierCurveTo'"),
      toFiniteDouble(x, "Failed to execute 'bezierCurveTo'"),
      toFiniteDouble(y, "Failed to execute 'bezierCurveTo'"),
    );
  }

  arcTo(x1: unknown, y1: unknown, x2: unknown, y2: unknown, radius: unknown): void {
    pathArcTo(
      recordOf(contextRecords, this).path,
      toFiniteDouble(x1, "Failed to execute 'arcTo'"),
      toFiniteDouble(y1, "Failed to execute 'arcTo'"),
      toFiniteDouble(x2, "Failed to execute 'arcTo'"),
      toFiniteDouble(y2, "Failed to execute 'arcTo'"),
      toFiniteDouble(radius, "Failed to execute 'arcTo'"),
    );
  }

  rect(x: unknown, y: unknown, width: unknown, height: unknown): void {
    const record = recordOf(contextRecords, this);
    const left = toFiniteDouble(x, "Failed to execute 'rect'");
    const top = toFiniteDouble(y, "Failed to execute 'rect'");
    const w = toFiniteDouble(width, "Failed to execute 'rect'");
    const h = toFiniteDouble(height, "Failed to execute 'rect'");
    pathMoveTo(record.path, left, top);
    pathLineTo(record.path, left + w, top);
    pathLineTo(record.path, left + w, top + h);
    pathLineTo(record.path, left, top + h);
    pathClose(record.path);
  }

  roundRect(x: unknown, y: unknown, width: unknown, height: unknown, radii?: unknown): void {
    pathRoundRect(
      recordOf(contextRecords, this).path,
      toFiniteDouble(x, "Failed to execute 'roundRect'"),
      toFiniteDouble(y, "Failed to execute 'roundRect'"),
      toFiniteDouble(width, "Failed to execute 'roundRect'"),
      toFiniteDouble(height, "Failed to execute 'roundRect'"),
      radii,
    );
  }

  arc(
    centerX: unknown,
    centerY: unknown,
    radius: unknown,
    startAngle: unknown,
    endAngle: unknown,
    counterClockwise?: unknown,
  ): void {
    const value = toFiniteDouble(radius, "Failed to execute 'arc'");
    pathArc(
      recordOf(contextRecords, this).path,
      toFiniteDouble(centerX, "Failed to execute 'arc'"),
      toFiniteDouble(centerY, "Failed to execute 'arc'"),
      value,
      value,
      0,
      toFiniteDouble(startAngle, "Failed to execute 'arc'"),
      toFiniteDouble(endAngle, "Failed to execute 'arc'"),
      Boolean(counterClockwise),
    );
  }

  // eslint-disable-next-line max-params -- Canvas ellipse keeps its WebIDL signature.
  ellipse(
    centerX: unknown,
    centerY: unknown,
    radiusX: unknown,
    radiusY: unknown,
    rotation: unknown,
    startAngle: unknown,
    endAngle: unknown,
    counterClockwise?: unknown,
  ): void {
    pathArc(
      recordOf(contextRecords, this).path,
      toFiniteDouble(centerX, "Failed to execute 'ellipse'"),
      toFiniteDouble(centerY, "Failed to execute 'ellipse'"),
      toFiniteDouble(radiusX, "Failed to execute 'ellipse'"),
      toFiniteDouble(radiusY, "Failed to execute 'ellipse'"),
      toFiniteDouble(rotation, "Failed to execute 'ellipse'"),
      toFiniteDouble(startAngle, "Failed to execute 'ellipse'"),
      toFiniteDouble(endAngle, "Failed to execute 'ellipse'"),
      Boolean(counterClockwise),
    );
  }

  fill(pathOrRule?: unknown, rule?: unknown): void {
    const record = recordOf(contextRecords, this);
    let path = record.path;
    let fillRule = "nonzero";
    if (pathOrRule instanceof Path2D) {
      path = recordOf(path2DRecords, pathOrRule);
      if (rule !== undefined) fillRule = String(rule);
    } else if (pathOrRule !== undefined) {
      fillRule = String(pathOrRule);
    }
    if (fillRule !== "nonzero" && fillRule !== "evenodd") {
      throw new TypeError(
        `Failed to execute 'fill' on 'OffscreenCanvasRenderingContext2D': '${fillRule}' is not a valid fill rule.`,
      );
    }
    const coverage = fillPathCoverage(record, path, fillRule);
    if (coverage !== null) paintWithShadow(record, coverage, record.fillStyle);
  }

  stroke(path?: unknown): void {
    const record = recordOf(contextRecords, this);
    const target = path instanceof Path2D ? recordOf(path2DRecords, path) : record.path;
    const coverage = strokePathCoverage(record, target);
    if (coverage !== null) paintWithShadow(record, coverage, record.strokeStyle);
  }

  clip(pathOrRule?: unknown, rule?: unknown): void {
    const record = recordOf(contextRecords, this);
    let path = record.path;
    let fillRule = "nonzero";
    if (pathOrRule instanceof Path2D) {
      path = recordOf(path2DRecords, pathOrRule);
      if (rule !== undefined) fillRule = String(rule);
    } else if (pathOrRule !== undefined) {
      fillRule = String(pathOrRule);
    }
    if (fillRule !== "nonzero" && fillRule !== "evenodd") {
      throw new TypeError(
        `Failed to execute 'clip' on 'OffscreenCanvasRenderingContext2D': '${fillRule}' is not a valid fill rule.`,
      );
    }
    const mask = fillPathCoverage(record, path, fillRule, true);
    if (mask === null) {
      record.clip = new Uint8Array(record.canvas.width * record.canvas.height);
      return;
    }
    const coverage = mask.data;
    const existing = record.clip;
    if (existing === null) {
      record.clip = coverage;
      return;
    }
    const next = new Uint8Array(coverage.length);
    for (let index = 0; index < coverage.length; index++) {
      next[index] = Math.round(((existing[index] ?? 0) * (coverage[index] ?? 0)) / 255);
    }
    record.clip = next;
  }

  isPointInPath(a: unknown, b: unknown, c?: unknown, d?: unknown): boolean {
    const record = recordOf(contextRecords, this);
    let path = record.path;
    let x: number;
    let y: number;
    let rule = "nonzero";
    if (a instanceof Path2D) {
      path = recordOf(path2DRecords, a);
      x = toFiniteDouble(b, "Failed to execute 'isPointInPath'");
      y = toFiniteDouble(c, "Failed to execute 'isPointInPath'");
      if (d !== undefined) rule = String(d);
    } else {
      x = toFiniteDouble(a, "Failed to execute 'isPointInPath'");
      y = toFiniteDouble(b, "Failed to execute 'isPointInPath'");
      if (c !== undefined) rule = String(c);
    }
    if (rule !== "nonzero" && rule !== "evenodd") {
      throw new TypeError(
        `Failed to execute 'isPointInPath' on 'OffscreenCanvasRenderingContext2D': '${rule}' is not a valid fill rule.`,
      );
    }
    if (!Number.isFinite(x) || !Number.isFinite(y)) return false;
    const inverse = invertMatrix(record.transform);
    if (inverse === null) return false;
    const userX = inverse.a * x + inverse.c * y + inverse.e;
    const userY = inverse.b * x + inverse.d * y + inverse.f;
    const polygons: DevicePolygon[] = [];
    for (const subpath of path.subpaths) {
      if (subpath.points.length < 6) continue;
      polygons.push({ points: subpath.points, closed: true });
    }
    return pointInPolygons(polygons, userX, userY, rule);
  }

  isPointInStroke(a: unknown, b: unknown, c?: unknown): boolean {
    const record = recordOf(contextRecords, this);
    let path = record.path;
    let x: number;
    let y: number;
    if (a instanceof Path2D) {
      path = recordOf(path2DRecords, a);
      x = toFiniteDouble(b, "Failed to execute 'isPointInStroke'");
      y = toFiniteDouble(c, "Failed to execute 'isPointInStroke'");
    } else {
      x = toFiniteDouble(a, "Failed to execute 'isPointInStroke'");
      y = toFiniteDouble(b, "Failed to execute 'isPointInStroke'");
    }
    if (!Number.isFinite(x) || !Number.isFinite(y)) return false;
    const inverse = invertMatrix(record.transform);
    if (inverse === null) return false;
    const userX = inverse.a * x + inverse.c * y + inverse.e;
    const userY = inverse.b * x + inverse.d * y + inverse.f;
    const halfWidth = record.lineWidth / 2;
    for (const line of strokePolylines(path, record.lineDash, record.lineDashOffset)) {
      const count = Math.floor(line.points.length / 2);
      for (let index = 0; index + 1 < count; index++) {
        const x0 = line.points[index * 2] ?? 0;
        const y0 = line.points[index * 2 + 1] ?? 0;
        const x1 = line.points[(index + 1) * 2] ?? 0;
        const y1 = line.points[(index + 1) * 2 + 1] ?? 0;
        if (pointToSegmentDistance(userX, userY, x0, y0, x1, y1) <= halfWidth) return true;
      }
    }
    return false;
  }

  setLineDash(segments: unknown): void {
    const record = recordOf(contextRecords, this);
    if (segments === undefined || segments === null) {
      throw new TypeError(
        "Failed to execute 'setLineDash' on 'OffscreenCanvasRenderingContext2D': 1 argument required.",
      );
    }
    if (
      typeof segments !== "object" ||
      typeof Reflect.get(segments, Symbol.iterator) !== "function"
    ) {
      throw new TypeError(
        "Failed to execute 'setLineDash' on 'OffscreenCanvasRenderingContext2D': the value is not iterable.",
      );
    }
    const values: number[] = [];
    for (const entry of segments as Iterable<unknown>) {
      const number = toFiniteDouble(entry, "Failed to execute 'setLineDash'");
      values.push(Math.max(0, number));
    }
    if (values.length % 2 === 1) values.push(...values.slice());
    record.lineDash = values;
  }

  getLineDash(): number[] {
    return recordOf(contextRecords, this).lineDash.slice();
  }

  measureText(text: unknown): TextMetrics {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'measureText' on 'OffscreenCanvasRenderingContext2D': 1 argument required.",
      );
    }
    const content = String(text);
    const width = textAdvance(record, content);
    const size = record.fontSize;
    return createTextMetrics({
      width,
      actualBoundingBoxLeft: 0,
      actualBoundingBoxRight: width,
      actualBoundingBoxAscent: size * 0.8,
      actualBoundingBoxDescent: size * 0.2,
      fontBoundingBoxAscent: size * 0.8,
      fontBoundingBoxDescent: size * 0.2,
      emHeightAscent: size * 0.8,
      emHeightDescent: size * 0.2,
      hangingBaseline: size * 0.8,
      alphabeticBaseline: 0,
      ideographicBaseline: -size * 0.2,
    }) as TextMetrics;
  }

  fillText(text: unknown, x: unknown, y: unknown, maxWidth?: unknown): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 3) {
      throw new TypeError(
        "Failed to execute 'fillText' on 'OffscreenCanvasRenderingContext2D': 3 arguments required.",
      );
    }
    const content = String(text);
    const left = toFiniteDouble(x, "Failed to execute 'fillText'");
    const top = toFiniteDouble(y, "Failed to execute 'fillText'");
    if (maxWidth !== undefined) toFiniteDouble(maxWidth, "Failed to execute 'fillText'");
    if (content === "") return;
    const coverage = fillPathCoverage(record, textPath(record, content, left, top), "nonzero");
    if (coverage !== null) paintWithShadow(record, coverage, record.fillStyle);
  }

  strokeText(text: unknown, x: unknown, y: unknown, maxWidth?: unknown): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 3) {
      throw new TypeError(
        "Failed to execute 'strokeText' on 'OffscreenCanvasRenderingContext2D': 3 arguments required.",
      );
    }
    const content = String(text);
    const left = toFiniteDouble(x, "Failed to execute 'strokeText'");
    const top = toFiniteDouble(y, "Failed to execute 'strokeText'");
    if (maxWidth !== undefined) toFiniteDouble(maxWidth, "Failed to execute 'strokeText'");
    if (content === "") return;
    const coverage = strokePathCoverage(record, textPath(record, content, left, top));
    if (coverage !== null) paintWithShadow(record, coverage, record.strokeStyle);
  }

  // eslint-disable-next-line max-params -- Canvas drawImage keeps its 9-argument WebIDL overload.
  drawImage(
    image: unknown,
    a?: unknown,
    b?: unknown,
    c?: unknown,
    d?: unknown,
    e?: unknown,
    f?: unknown,
    g?: unknown,
    h?: unknown,
  ): void {
    const record = recordOf(contextRecords, this);
    const count = arguments.length;
    if (count !== 3 && count !== 5 && count !== 9) {
      throw new TypeError(
        "Failed to execute 'drawImage' on 'OffscreenCanvasRenderingContext2D': 3, 5 or 9 arguments required.",
      );
    }
    const surface = imageSourceSurface(image);
    if (surface === null) {
      if (image instanceof ImageBitmap || image instanceof OffscreenCanvas) {
        throw domException("The image source has no pixels.", "InvalidStateError");
      }
      throw new TypeError(
        "Failed to execute 'drawImage' on 'OffscreenCanvasRenderingContext2D': the image is not a CanvasImageSource.",
      );
    }
    let sx = 0;
    let sy = 0;
    let sw = surface.width;
    let sh = surface.height;
    let dx: number;
    let dy: number;
    let dw: number;
    let dh: number;
    if (count === 3) {
      dx = toFiniteDouble(a, "Failed to execute 'drawImage'");
      dy = toFiniteDouble(b, "Failed to execute 'drawImage'");
      dw = surface.width;
      dh = surface.height;
    } else if (count === 5) {
      dx = toFiniteDouble(a, "Failed to execute 'drawImage'");
      dy = toFiniteDouble(b, "Failed to execute 'drawImage'");
      dw = toFiniteDouble(c, "Failed to execute 'drawImage'");
      dh = toFiniteDouble(d, "Failed to execute 'drawImage'");
    } else {
      sx = toFiniteDouble(a, "Failed to execute 'drawImage'");
      sy = toFiniteDouble(b, "Failed to execute 'drawImage'");
      sw = toFiniteDouble(c, "Failed to execute 'drawImage'");
      sh = toFiniteDouble(d, "Failed to execute 'drawImage'");
      dx = toFiniteDouble(e, "Failed to execute 'drawImage'");
      dy = toFiniteDouble(f, "Failed to execute 'drawImage'");
      dw = toFiniteDouble(g, "Failed to execute 'drawImage'");
      dh = toFiniteDouble(h, "Failed to execute 'drawImage'");
    }
    if (sw < 0) {
      sx += sw;
      sw = -sw;
    }
    if (sh < 0) {
      sy += sh;
      sh = -sh;
    }
    if (sw === 0 || sh === 0 || dw === 0 || dh === 0) return;
    if (
      !Number.isFinite(dx) ||
      !Number.isFinite(dy) ||
      !Number.isFinite(dw) ||
      !Number.isFinite(dh)
    ) {
      return;
    }
    drawSurface(record, surface, sx, sy, sw, sh, dx, dy, dw, dh);
  }

  createImageData(a: unknown, b?: unknown): ImageData {
    if (a !== null && typeof a === "object" && imageDataStates.has(a)) {
      const source = recordOf(imageDataStates, a);
      const length = source.width * source.height * 4;
      const data =
        source.pixelFormat === "rgba-float16"
          ? allocateHalfData(length)
          : new Uint8ClampedArray(length);
      return createImageDataInstance(
        createImageDataRecord(
          source.width,
          source.height,
          data,
          source.colorSpace,
          source.pixelFormat,
        ),
      ) as ImageData;
    }
    const width = toLong(a);
    const height = toLong(b);
    if (width <= 0 || height <= 0) {
      throw domException(
        "Failed to execute 'createImageData': the width and height must be positive.",
        "IndexSizeError",
      );
    }
    if (width * height * 4 > 0x7fffffff) {
      throw domException(
        "Failed to execute 'createImageData': the requested size is too large.",
        "IndexSizeError",
      );
    }
    return createImageDataInstance(
      createImageDataRecord(
        width,
        height,
        new Uint8ClampedArray(width * height * 4),
        "srgb",
        "rgba-unorm8",
      ),
    ) as ImageData;
  }

  getImageData(
    x: unknown,
    y: unknown,
    width: unknown,
    height: unknown,
    settings?: unknown,
  ): ImageData {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 4) {
      throw new TypeError(
        "Failed to execute 'getImageData' on 'OffscreenCanvasRenderingContext2D': 4 arguments required.",
      );
    }
    let sx = toLong(x);
    let sy = toLong(y);
    let sw = toLong(width);
    let sh = toLong(height);
    if (sw === 0 || sh === 0) {
      throw domException(
        "Failed to execute 'getImageData': the source width and height must be non-zero.",
        "IndexSizeError",
      );
    }
    if (sw < 0) {
      sx += sw;
      sw = -sw;
    }
    if (sh < 0) {
      sy += sh;
      sh = -sh;
    }
    if (sw * sh > MAX_PIXELS) {
      throw domException(
        "Failed to execute 'getImageData': the requested size is too large.",
        "IndexSizeError",
      );
    }
    const parsed = readImageDataSettings(settings);
    const canvas = record.canvas;
    const bytes = new Uint8ClampedArray(sw * sh * 4);
    for (let row = 0; row < sh; row++) {
      const sourceY = sy + row;
      if (sourceY < 0 || sourceY >= canvas.height) continue;
      for (let column = 0; column < sw; column++) {
        const sourceX = sx + column;
        if (sourceX < 0 || sourceX >= canvas.width) continue;
        const sourceOffset = (sourceY * canvas.width + sourceX) * 4;
        const targetOffset = (row * sw + column) * 4;
        bytes[targetOffset] = canvas.pixels[sourceOffset] ?? 0;
        bytes[targetOffset + 1] = canvas.pixels[sourceOffset + 1] ?? 0;
        bytes[targetOffset + 2] = canvas.pixels[sourceOffset + 2] ?? 0;
        bytes[targetOffset + 3] = canvas.pixels[sourceOffset + 3] ?? 0;
      }
    }
    if (parsed.pixelFormat === "rgba-float16") {
      const half = allocateHalfData(bytes.length);
      for (let index = 0; index < bytes.length; index++) {
        writeHalf(half, index, (bytes[index] ?? 0) / 255);
      }
      return createImageDataInstance(
        createImageDataRecord(sw, sh, half, parsed.colorSpace, parsed.pixelFormat),
      ) as ImageData;
    }
    return createImageDataInstance(
      createImageDataRecord(sw, sh, bytes, parsed.colorSpace, parsed.pixelFormat),
    ) as ImageData;
  }

  putImageData(
    imagedata: unknown,
    dx: unknown,
    dy: unknown,
    dirtyX?: unknown,
    dirtyY?: unknown,
    dirtyWidth?: unknown,
    dirtyHeight?: unknown,
  ): void {
    const record = recordOf(contextRecords, this);
    if (arguments.length < 3) {
      throw new TypeError(
        "Failed to execute 'putImageData' on 'OffscreenCanvasRenderingContext2D': 3 arguments required.",
      );
    }
    const image = recordOf(imageDataStates, imagedata);
    const bytes = imageDataBytes(image);
    const destX = toLong(dx);
    const destY = toLong(dy);
    let left = 0;
    let top = 0;
    let width = image.width;
    let height = image.height;
    if (arguments.length > 3) {
      left = dirtyX === undefined ? 0 : toLong(dirtyX);
      top = dirtyY === undefined ? 0 : toLong(dirtyY);
      width = dirtyWidth === undefined ? image.width : toLong(dirtyWidth);
      height = dirtyHeight === undefined ? image.height : toLong(dirtyHeight);
    }
    if (width < 0) {
      left += width;
      width = -width;
    }
    if (height < 0) {
      top += height;
      height = -height;
    }
    const sourceLeft = Math.max(0, left);
    const sourceTop = Math.max(0, top);
    const sourceRight = Math.min(image.width, left + width);
    const sourceBottom = Math.min(image.height, top + height);
    if (sourceLeft >= sourceRight || sourceTop >= sourceBottom) return;
    const canvas = record.canvas;
    for (let row = sourceTop; row < sourceBottom; row++) {
      const targetY = destY + (row - top);
      if (targetY < 0 || targetY >= canvas.height) continue;
      for (let column = sourceLeft; column < sourceRight; column++) {
        const targetX = destX + (column - left);
        if (targetX < 0 || targetX >= canvas.width) continue;
        const sourceOffset = (row * image.width + column) * 4;
        const targetOffset = (targetY * canvas.width + targetX) * 4;
        canvas.pixels[targetOffset] = bytes[sourceOffset] ?? 0;
        canvas.pixels[targetOffset + 1] = bytes[sourceOffset + 1] ?? 0;
        canvas.pixels[targetOffset + 2] = bytes[sourceOffset + 2] ?? 0;
        canvas.pixels[targetOffset + 3] = bytes[sourceOffset + 3] ?? 0;
      }
    }
  }
}

// --- drawImage --------------------------------------------------------------

function imageSourceSurface(value: unknown): Surface | null {
  if (typeof value !== "object" || value === null) return null;
  const bitmap = bitmapRecords.get(value);
  if (bitmap !== undefined) {
    if (bitmap.pixels === null || bitmap.width === 0 || bitmap.height === 0) return null;
    return { width: bitmap.width, height: bitmap.height, pixels: bitmap.pixels };
  }
  const canvas = canvasRecords.get(value);
  if (canvas !== undefined) {
    if (canvas.width === 0 || canvas.height === 0) return null;
    return { width: canvas.width, height: canvas.height, pixels: canvas.pixels };
  }
  return null;
}

// eslint-disable-next-line max-params -- Blits a source rectangle into a destination rectangle.
function drawSurface(
  record: ContextRecord,
  source: Surface,
  sx: number,
  sy: number,
  sw: number,
  sh: number,
  dx: number,
  dy: number,
  dw: number,
  dh: number,
): void {
  const canvas = record.canvas;
  if (canvas.width === 0 || canvas.height === 0) return;
  const inverse = invertMatrix(record.transform);
  if (inverse === null) return;
  const corners = transformPoints(
    [dx, dy, dx + dw, dy, dx + dw, dy + dh, dx, dy + dh],
    record.transform,
  );
  let minX = Number.POSITIVE_INFINITY;
  let maxX = Number.NEGATIVE_INFINITY;
  let minY = Number.POSITIVE_INFINITY;
  let maxY = Number.NEGATIVE_INFINITY;
  for (let index = 0; index + 1 < corners.length; index += 2) {
    minX = Math.min(minX, corners[index] ?? 0);
    maxX = Math.max(maxX, corners[index] ?? 0);
    minY = Math.min(minY, corners[index + 1] ?? 0);
    maxY = Math.max(maxY, corners[index + 1] ?? 0);
  }
  if (!Number.isFinite(minX) || !Number.isFinite(maxX)) return;
  const left = Math.max(0, Math.floor(minX));
  const right = Math.min(canvas.width - 1, Math.ceil(maxX));
  const top = Math.max(0, Math.floor(minY));
  const bottom = Math.min(canvas.height - 1, Math.ceil(maxY));
  const pixels = canvas.pixels;
  const clip = record.clip;
  const alpha = record.globalAlpha;
  const composite = record.composite;
  for (let y = top; y <= bottom; y++) {
    for (let x = left; x <= right; x++) {
      const deviceX = x + 0.5;
      const deviceY = y + 0.5;
      const userX = inverse.a * deviceX + inverse.c * deviceY + inverse.e;
      const userY = inverse.b * deviceX + inverse.d * deviceY + inverse.f;
      const u = (userX - dx) / dw;
      const v = (userY - dy) / dh;
      if (u < 0 || u >= 1 || v < 0 || v >= 1) continue;
      const sourceX = Math.floor(sx + u * sw);
      const sourceY = Math.floor(sy + v * sh);
      if (sourceX < 0 || sourceX >= source.width || sourceY < 0 || sourceY >= source.height) {
        continue;
      }
      const offset = (sourceY * source.width + sourceX) * 4;
      const sourceAlpha = (source.pixels[offset + 3] ?? 0) / 255;
      if (sourceAlpha <= 0) continue;
      const index = y * canvas.width + x;
      const clipValue = clip === null ? 1 : (clip[index] ?? 0) / 255;
      if (clipValue === 0) continue;
      blendPixel(
        pixels,
        index * 4,
        {
          r: source.pixels[offset] ?? 0,
          g: source.pixels[offset + 1] ?? 0,
          b: source.pixels[offset + 2] ?? 0,
          a: sourceAlpha,
        },
        alpha * clipValue,
        composite,
      );
    }
  }
}

// --- OffscreenCanvas --------------------------------------------------------

function resetCanvasContext(canvas: CanvasRecord, clearPixels: boolean): void {
  const context = canvas.context;
  if (context === null) return;
  const record = contextRecords.get(context);
  if (record !== undefined) resetContextRecord(record, clearPixels);
}

function resizeCanvas(record: CanvasRecord, name: "width" | "height", value: unknown): void {
  const size = toUnsignedLongEnforceRange(
    value,
    `Failed to set '${name}' on 'OffscreenCanvas'`,
    Number.MAX_SAFE_INTEGER,
  );
  const nextWidth = name === "width" ? size : record.width;
  const nextHeight = name === "height" ? size : record.height;
  if (nextWidth * nextHeight > MAX_PIXELS) {
    throw new RangeError("The OffscreenCanvas surface exceeds the supported range.");
  }
  record[name] = size;
  record.pixels = allocatePixels(nextWidth, nextHeight);
  if (record.context !== null) {
    resetCanvasContext(record, false);
  } else if (record.bitmapContext !== null) {
    const renderer = bitmapRendererRecords.get(record.bitmapContext);
    if (renderer !== undefined) {
      renderer.pixels = null;
      renderer.width = 0;
      renderer.height = 0;
    }
  }
}

class OffscreenCanvas extends EventTarget {
  constructor(width?: unknown, height?: unknown) {
    super();
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to construct 'OffscreenCanvas': 2 arguments required, but only " +
          `${arguments.length} present.`,
      );
    }
    const w = toUnsignedLongEnforceRange(
      width,
      "Failed to construct 'OffscreenCanvas'",
      Number.MAX_SAFE_INTEGER,
    );
    const h = toUnsignedLongEnforceRange(
      height,
      "Failed to construct 'OffscreenCanvas'",
      Number.MAX_SAFE_INTEGER,
    );
    if (w * h > MAX_PIXELS) {
      throw new RangeError("The OffscreenCanvas surface exceeds the supported range.");
    }
    canvasRecords.set(this, {
      instance: this,
      width: w,
      height: h,
      pixels: allocatePixels(w, h),
      mode: "none",
      context: null,
      bitmapContext: null,
      handlers: new Map(),
    });
  }

  get width(): number {
    return recordOf(canvasRecords, this).width;
  }
  set width(value: unknown) {
    resizeCanvas(recordOf(canvasRecords, this), "width", value);
  }

  get height(): number {
    return recordOf(canvasRecords, this).height;
  }
  set height(value: unknown) {
    resizeCanvas(recordOf(canvasRecords, this), "height", value);
  }

  get oncontextlost(): ((event: Event) => unknown) | null {
    const handler = recordOf(canvasRecords, this).handlers.get("contextlost");
    return typeof handler === "function" ? (handler as (event: Event) => unknown) : null;
  }
  set oncontextlost(value: unknown) {
    setCanvasHandler(this, "contextlost", value);
  }

  get oncontextrestored(): ((event: Event) => unknown) | null {
    const handler = recordOf(canvasRecords, this).handlers.get("contextrestored");
    return typeof handler === "function" ? (handler as (event: Event) => unknown) : null;
  }
  set oncontextrestored(value: unknown) {
    setCanvasHandler(this, "contextrestored", value);
  }

  getContext(contextId: unknown, options?: unknown): unknown {
    const record = recordOf(canvasRecords, this);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'getContext' on 'OffscreenCanvas': 1 argument required, but only 0 present.",
      );
    }
    const id = String(contextId);
    if (
      id !== "2d" &&
      id !== "bitmaprenderer" &&
      id !== "webgl" &&
      id !== "webgl2" &&
      id !== "webgpu"
    ) {
      throw new TypeError(
        `Failed to execute 'getContext' on 'OffscreenCanvas': '${id}' is not a valid OffscreenRenderingContextId.`,
      );
    }
    if (id === "webgl" || id === "webgl2" || id === "webgpu") return null;
    if (record.mode !== "none") {
      return record.mode === id ? (id === "2d" ? record.context : record.bitmapContext) : null;
    }
    if (id === "2d") {
      const attributes = normalizeCanvas2DAttributes(options);
      const context = new OffscreenCanvasRenderingContext2D(CONTEXT_TOKEN, record, attributes);
      record.mode = "2d";
      record.context = context;
      return context;
    }
    const context = new ImageBitmapRenderingContext(BITMAP_RENDERER_TOKEN, record);
    record.mode = "bitmaprenderer";
    record.bitmapContext = context;
    return context;
  }

  transferToImageBitmap(): ImageBitmap {
    const record = recordOf(canvasRecords, this);
    if (record.mode === "none" || record.width === 0 || record.height === 0) {
      throw domException(
        "Cannot transfer to ImageBitmap from an empty or context-less OffscreenCanvas.",
        "InvalidStateError",
      );
    }
    const pixels = new Uint8ClampedArray(record.pixels);
    if (record.context !== null) {
      resetCanvasContext(record, true);
    } else {
      record.pixels.fill(0);
      if (record.bitmapContext !== null) {
        const renderer = bitmapRendererRecords.get(record.bitmapContext);
        if (renderer !== undefined) {
          renderer.pixels = null;
          renderer.width = 0;
          renderer.height = 0;
        }
      }
    }
    return createBitmap(record.width, record.height, pixels) as ImageBitmap;
  }

  async convertToBlob(options?: unknown): Promise<Blob> {
    const record = recordOf(canvasRecords, this);
    if (
      options !== undefined &&
      options !== null &&
      typeof options !== "object" &&
      typeof options !== "function"
    ) {
      throw new TypeError(
        "Failed to execute 'convertToBlob' on 'OffscreenCanvas': the value is not an ImageEncodeOptions.",
      );
    }
    if (record.width === 0 || record.height === 0) {
      throw domException("The canvas has zero width or height.", "IndexSizeError");
    }
    const bytes = encodePng(record.width, record.height, record.pixels);
    return new Blob([bytes], { type: PNG_TYPE });
  }
}

function setCanvasHandler(canvas: OffscreenCanvas, type: string, value: unknown): void {
  const record = recordOf(canvasRecords, canvas);
  const previous = record.handlers.get(type);
  if (typeof previous === "function") {
    canvas.removeEventListener(type, previous as EventListener);
  }
  if (typeof value !== "function") {
    record.handlers.delete(type);
    return;
  }
  record.handlers.set(type, value);
  canvas.addEventListener(type, value as EventListener);
}

// --- ImageBitmapRenderingContext --------------------------------------------

interface BitmapRendererRecord {
  canvas: CanvasRecord;
  pixels: Uint8ClampedArray | null;
  width: number;
  height: number;
}

const bitmapRendererRecords = new WeakMap<object, BitmapRendererRecord>();

class ImageBitmapRenderingContext {
  constructor(token?: symbol, canvas?: CanvasRecord) {
    if (token !== BITMAP_RENDERER_TOKEN || canvas === undefined) {
      throw new TypeError("Illegal constructor");
    }
    bitmapRendererRecords.set(this, { canvas, pixels: null, width: 0, height: 0 });
  }

  get canvas(): OffscreenCanvas {
    return recordOf(bitmapRendererRecords, this).canvas.instance;
  }

  transferFromImageBitmap(bitmap: unknown): void {
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'transferFromImageBitmap': 1 argument required, but only 0 present.",
      );
    }
    const record = recordOf(bitmapRendererRecords, this);
    if (bitmap === null) {
      record.pixels = null;
      record.width = 0;
      record.height = 0;
      record.canvas.pixels.fill(0);
      return;
    }
    if (typeof bitmap !== "object") {
      throw new TypeError(
        "Failed to execute 'transferFromImageBitmap': the value is not an ImageBitmap.",
      );
    }
    const source = bitmapRecords.get(bitmap);
    if (source === undefined) {
      throw new TypeError(
        "Failed to execute 'transferFromImageBitmap': the value is not an ImageBitmap.",
      );
    }
    if (source.pixels === null) {
      throw domException("The ImageBitmap has been closed.", "InvalidStateError");
    }
    const canvas = record.canvas;
    canvas.pixels.fill(0);
    const width = Math.min(canvas.width, source.width);
    const height = Math.min(canvas.height, source.height);
    for (let y = 0; y < height; y++) {
      const sourceOffset = y * source.width * 4;
      const targetOffset = y * canvas.width * 4;
      canvas.pixels.set(
        source.pixels.subarray(sourceOffset, sourceOffset + width * 4),
        targetOffset,
      );
    }
    record.pixels = source.pixels;
    record.width = source.width;
    record.height = source.height;
    source.pixels = null;
    source.width = 0;
    source.height = 0;
  }
}

// --- createImageBitmap ------------------------------------------------------

type SourceResolution = { ok: true; surface: Surface } | { ok: false; reason: "type" | "empty" };

async function resolveImageSource(value: unknown): Promise<SourceResolution> {
  if (typeof value !== "object" || value === null) return { ok: false, reason: "type" };
  const bitmap = bitmapRecords.get(value);
  if (bitmap !== undefined) {
    if (bitmap.pixels === null || bitmap.width === 0 || bitmap.height === 0) {
      return { ok: false, reason: "empty" };
    }
    return {
      ok: true,
      surface: { width: bitmap.width, height: bitmap.height, pixels: bitmap.pixels },
    };
  }
  const canvas = canvasRecords.get(value);
  if (canvas !== undefined) {
    if (canvas.width === 0 || canvas.height === 0) return { ok: false, reason: "empty" };
    return {
      ok: true,
      surface: { width: canvas.width, height: canvas.height, pixels: canvas.pixels },
    };
  }
  const imageData = imageDataStates.get(value);
  if (imageData !== undefined) {
    return {
      ok: true,
      surface: {
        width: imageData.width,
        height: imageData.height,
        pixels: imageDataBytes(imageData),
      },
    };
  }
  if (typeof Blob === "function" && value instanceof Blob) {
    try {
      const bytes = new Uint8Array(await value.arrayBuffer());
      const info = decodePng(bytes);
      if (info === null || info.width * info.height > MAX_PIXELS) {
        return { ok: false, reason: "type" };
      }
      return {
        ok: true,
        surface: {
          width: info.width,
          height: info.height,
          pixels: info.pixels ?? allocatePixels(info.width, info.height),
        },
      };
    } catch {
      return { ok: false, reason: "type" };
    }
  }
  return { ok: false, reason: "type" };
}

function readResizeOption(options: unknown, name: string): number {
  if (options === undefined || options === null) return 0;
  if (typeof options !== "object" && typeof options !== "function") return 0;
  const value = Reflect.get(options, name);
  if (value === undefined) return 0;
  return toUnsignedLongEnforceRange(value, "createImageBitmap", 0xffffffff);
}

async function createBitmapFromSource(
  source: unknown,
  sx: number | null,
  sy: number | null,
  sw: number | null,
  sh: number | null,
  options: unknown,
): Promise<ImageBitmap> {
  const resolved = await resolveImageSource(source);
  if (!resolved.ok) {
    if (resolved.reason === "empty") {
      throw domException("The image source has no pixels.", "InvalidStateError");
    }
    throw domException("The source image could not be decoded.", "InvalidStateError");
  }
  const surface = resolved.surface;
  let left = sx ?? 0;
  let top = sy ?? 0;
  let width = sw ?? surface.width;
  let height = sh ?? surface.height;
  if (width < 0) {
    left += width;
    width = -width;
  }
  if (height < 0) {
    top += height;
    height = -height;
  }
  if (width === 0 || height === 0) {
    throw new RangeError("The source rectangle has a zero width or height.");
  }
  const clippedLeft = Math.max(0, left);
  const clippedTop = Math.max(0, top);
  const clippedRight = Math.min(surface.width, left + width);
  const clippedBottom = Math.min(surface.height, top + height);
  if (clippedLeft >= clippedRight || clippedTop >= clippedBottom) {
    throw domException("The source rectangle is outside the image.", "InvalidStateError");
  }
  const cropWidth = clippedRight - clippedLeft;
  const cropHeight = clippedBottom - clippedTop;
  const resizeWidth = readResizeOption(options, "resizeWidth");
  const resizeHeight = readResizeOption(options, "resizeHeight");
  const targetWidth = resizeWidth > 0 ? resizeWidth : cropWidth;
  const targetHeight = resizeHeight > 0 ? resizeHeight : cropHeight;
  if (targetWidth * targetHeight > MAX_PIXELS) {
    throw new RangeError("The ImageBitmap surface exceeds the supported range.");
  }
  const pixels = allocatePixels(targetWidth, targetHeight);
  for (let y = 0; y < targetHeight; y++) {
    const sourceY =
      clippedTop + Math.min(cropHeight - 1, Math.floor((y * cropHeight) / targetHeight));
    for (let x = 0; x < targetWidth; x++) {
      const sourceX =
        clippedLeft + Math.min(cropWidth - 1, Math.floor((x * cropWidth) / targetWidth));
      const sourceOffset = (sourceY * surface.width + sourceX) * 4;
      const targetOffset = (y * targetWidth + x) * 4;
      pixels[targetOffset] = surface.pixels[sourceOffset] ?? 0;
      pixels[targetOffset + 1] = surface.pixels[sourceOffset + 1] ?? 0;
      pixels[targetOffset + 2] = surface.pixels[sourceOffset + 2] ?? 0;
      pixels[targetOffset + 3] = surface.pixels[sourceOffset + 3] ?? 0;
    }
  }
  return createBitmap(targetWidth, targetHeight, pixels) as ImageBitmap;
}

function createImageBitmap(
  source: unknown,
  a?: unknown,
  b?: unknown,
  c?: unknown,
  d?: unknown,
  e?: unknown,
): Promise<ImageBitmap> {
  const extra = arguments.length - 1;
  let sx: number | null = null;
  let sy: number | null = null;
  let sw: number | null = null;
  let sh: number | null = null;
  let options: unknown = undefined;
  if (extra === 1) {
    options = a;
  } else if (extra >= 4) {
    sx = toLong(a);
    sy = toLong(b);
    sw = toLong(c);
    sh = toLong(d);
    options = e;
  } else if (extra !== 0) {
    throw new TypeError("Failed to execute 'createImageBitmap': 1, 2 or 5 arguments required.");
  }
  return createBitmapFromSource(source, sx, sy, sw, sh, options);
}

// --- Installation -----------------------------------------------------------

function installInterface(target: object, name: string, value: unknown): void {
  Object.defineProperty(target, name, {
    value,
    writable: true,
    configurable: true,
    enumerable: false,
  });
}

/** Installs the worker canvas interfaces on a dedicated worker's global. */
export function installWorkerCanvas(target: object): void {
  installInterface(target, "ImageData", ImageData);
  installInterface(target, "ImageBitmap", ImageBitmap);
  installInterface(target, "CanvasGradient", CanvasGradient);
  installInterface(target, "CanvasPattern", CanvasPattern);
  installInterface(target, "TextMetrics", TextMetrics);
  installInterface(target, "Path2D", Path2D);
  installInterface(target, "OffscreenCanvas", OffscreenCanvas);
  installInterface(target, "OffscreenCanvasRenderingContext2D", OffscreenCanvasRenderingContext2D);
  installInterface(target, "ImageBitmapRenderingContext", ImageBitmapRenderingContext);
  installInterface(target, "createImageBitmap", createImageBitmap);
}

export {
  ImageData as ImageDataClass,
  ImageBitmap as ImageBitmapClass,
  CanvasGradient as CanvasGradientClass,
  CanvasPattern as CanvasPatternClass,
  TextMetrics as TextMetricsClass,
  Path2D as Path2DClass,
  OffscreenCanvas as OffscreenCanvasClass,
  OffscreenCanvasRenderingContext2D as OffscreenCanvasRenderingContext2DClass,
  ImageBitmapRenderingContext as ImageBitmapRenderingContextClass,
};
