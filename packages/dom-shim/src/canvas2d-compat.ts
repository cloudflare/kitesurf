// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Canvas 2D text spacing, font-state stack, and bitmap-export compat, installed
// as idempotent prototype wrappers. Nothing here imports the shim's state, so
// the helpers stay unit-testable against any context or canvas prototype.

import { asciiLowercase } from "./util/strings.js";

const DEFAULT_FONT_SIZE_PX = 10;
const DEFAULT_ROOT_FONT_SIZE_PX = 16;
const DEFAULT_IMAGE_QUALITY = 0.92;
// Above this many grapheme clusters a spaced draw would cost more than it gains,
// so the call delegates to the native single draw.
const MAX_SPACED_CLUSTERS = 512;
const MAX_STATE_STACK = 4096;
const BASE64_CHUNK = 0x8000;
const WORD_SPACE = " ";

const FONT_KERNINGS: ReadonlySet<string> = new Set(["auto", "normal", "none"]);
const FONT_STRETCH_VALUES: ReadonlySet<string> = new Set([
  "ultra-condensed",
  "extra-condensed",
  "condensed",
  "semi-condensed",
  "normal",
  "semi-expanded",
  "expanded",
  "extra-expanded",
  "ultra-expanded",
]);
const FONT_VARIANT_CAPS_VALUES: ReadonlySet<string> = new Set([
  "normal",
  "small-caps",
  "all-small-caps",
  "petite-caps",
  "all-petite-caps",
  "unicase",
  "titling-caps",
]);
const TEXT_RENDERINGS: ReadonlySet<string> = new Set([
  "auto",
  "optimizeSpeed",
  "optimizeLegibility",
  "geometricPrecision",
]);
const FONT_SIZE_KEYWORDS: ReadonlySet<string> = new Set([
  "xx-small",
  "x-small",
  "small",
  "medium",
  "large",
  "x-large",
  "xx-large",
  "xxx-large",
  "smaller",
  "larger",
]);
// Absolute keyword sizes against the CSS 16px medium.
const FONT_SIZE_KEYWORD_PX: ReadonlyMap<string, number> = new Map([
  ["xx-small", 9],
  ["x-small", 10],
  ["small", 13],
  ["medium", 16],
  ["large", 18],
  ["x-large", 24],
  ["xx-large", 32],
  ["xxx-large", 48],
]);
const FONT_STYLE_KEYWORDS: ReadonlySet<string> = new Set([
  "normal",
  "italic",
  "oblique",
  "small-caps",
  "bold",
  "bolder",
  "lighter",
]);
// Mirrors the canvas length units in canvas2d.ts; only the subset resolveSpacingPx
// can resolve to pixels contributes spacing.
const SPACING_LENGTH_UNITS: ReadonlySet<string> = new Set([
  "px",
  "pt",
  "pc",
  "in",
  "cm",
  "mm",
  "q",
  "em",
  "rem",
  "ex",
  "ch",
  "cap",
  "ic",
  "lh",
  "rlh",
  "vw",
  "vh",
  "vmin",
  "vmax",
  "vb",
  "vi",
  "svw",
  "svh",
  "svi",
  "svb",
  "svmin",
  "svmax",
  "lvw",
  "lvh",
  "lvi",
  "lvb",
  "lvmin",
  "lvmax",
  "dvw",
  "dvh",
  "dvi",
  "dvb",
  "dvmin",
  "dvmax",
  "cqw",
  "cqh",
  "cqi",
  "cqb",
  "cqmin",
  "cqmax",
]);

const CSS_LENGTH_PATTERN = /^([+-]?(?:\d+\.?\d*|\.\d+)(?:e[+-]?\d+)?)([a-z%]+)$/;
const CSS_NUMBER_PATTERN = /^[+-]?(?:\d+\.?\d*|\.\d+)$/;
const FONT_WEIGHT_PATTERN = /^[1-9]\d{0,3}$/;

const MINIMAL_PNG_BASE64 =
  "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkAAIAAAoAAv/lxKUAAAAASUVORK5CYII=";

export type SupportedCanvasMimeType = "image/png" | "image/jpeg" | "image/webp";

export interface CanvasExportHooks {
  readonly flushCanvas?: (canvas: object) => void;
  readonly ensureOriginClean?: (canvas: object) => void;
  readonly encodeImage?: (
    canvas: object,
    mimeType: SupportedCanvasMimeType,
    quality: number,
  ) => Uint8Array | null;
  readonly encodePng?: (canvas: object) => Uint8Array | null;
  readonly BlobCtor?: typeof Blob;
}

export interface Canvas2DCompatTargets {
  readonly Context2DPrototype?: object;
  readonly OffscreenContext2DPrototype?: object;
  readonly HTMLCanvasElementPrototype?: object;
  readonly exportHooks?: CanvasExportHooks;
}

interface TextStyleSnapshot {
  letterSpacing: string;
  wordSpacing: string;
  fontKerning: string;
  fontStretch: string;
  fontVariantCaps: string;
  textRendering: string;
}

interface ContextCompatState {
  current: TextStyleSnapshot;
  stack: TextStyleSnapshot[];
  // Re-entry guard while emitting per-cluster draws.
  inSpacedDraw: boolean;
}

type TextStyleField =
  | "letterSpacing"
  | "wordSpacing"
  | "fontKerning"
  | "fontStretch"
  | "fontVariantCaps"
  | "textRendering";
type EnumTextStyleField = Exclude<TextStyleField, "letterSpacing" | "wordSpacing">;
type Method = (this: object, ...args: unknown[]) => unknown;

const TEXT_STYLE_FIELDS: readonly TextStyleField[] = [
  "letterSpacing",
  "wordSpacing",
  "fontKerning",
  "fontStretch",
  "fontVariantCaps",
  "textRendering",
];

const ENUM_FIELD_VALUES: Readonly<Record<EnumTextStyleField, ReadonlySet<string>>> = {
  fontKerning: FONT_KERNINGS,
  fontStretch: FONT_STRETCH_VALUES,
  fontVariantCaps: FONT_VARIANT_CAPS_VALUES,
  textRendering: TEXT_RENDERINGS,
};

interface FieldAccessors {
  readonly get: ((this: object) => unknown) | null;
  readonly set: ((this: object, value: unknown) => void) | null;
}

interface ContextOriginals {
  readonly fields: Readonly<Record<TextStyleField, FieldAccessors>>;
  readonly fontGet: ((this: object) => unknown) | null;
  readonly fontSet: ((this: object, value: unknown) => void) | null;
  readonly save: Method | null;
  readonly restore: Method | null;
  readonly reset: Method | null;
  readonly translate: Method | null;
  readonly scale: Method | null;
  readonly fillText: Method | null;
  readonly strokeText: Method | null;
}

interface FontShorthandModifiers {
  readonly fontVariantCaps: string;
  readonly fontStretch: string;
}

interface EncodedCanvasBitmap {
  readonly mimeType: SupportedCanvasMimeType;
  readonly bytes: Uint8Array;
}

interface SpacedDrawPlan {
  readonly ctx: object;
  readonly clusters: readonly string[];
  readonly advances: readonly number[];
  readonly x: number;
  readonly y: number;
  readonly maxWidth: number | null;
  readonly draw: Method;
}

// WebIDL DOMString conversion, which throws on a Symbol instead of stringifying it.
function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

function isAsciiWhitespaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

function trimAsciiWhitespace(value: string): string {
  let start = 0;
  let end = value.length;
  while (start < end && isAsciiWhitespaceCode(value.charCodeAt(start))) start++;
  while (end > start && isAsciiWhitespaceCode(value.charCodeAt(end - 1))) end--;
  return start === 0 && end === value.length ? value : value.slice(start, end);
}

function isSupportedMime(value: string): value is SupportedCanvasMimeType {
  return value === "image/png" || value === "image/jpeg" || value === "image/webp";
}

function defaultTextStyle(): TextStyleSnapshot {
  return {
    letterSpacing: "0px",
    wordSpacing: "0px",
    fontKerning: "auto",
    fontStretch: "normal",
    fontVariantCaps: "normal",
    textRendering: "auto",
  };
}

function isEnumTextStyleField(field: TextStyleField): field is EnumTextStyleField {
  return field !== "letterSpacing" && field !== "wordSpacing";
}

// Canonicalizes a spacing length the way canvas2d.ts does: ASCII-lowercase unit,
// a bare zero as 0px, and no percentage.
function normalizeSpacingLength(text: string): string | null {
  const s = asciiLowercase(text.trim());
  const match = CSS_LENGTH_PATTERN.exec(s);
  if (!match) return CSS_NUMBER_PATTERN.test(s) && Number(s) === 0 ? "0px" : null;
  const unit = match[2];
  if (unit === "%" || !SPACING_LENGTH_UNITS.has(unit)) return null;
  const value = Number(match[1]);
  return Number.isFinite(value) ? value + unit : null;
}

function normalizeTextStyleValue(field: TextStyleField, value: unknown): string | null {
  const text = toDomString(value);
  if (!isEnumTextStyleField(field)) return normalizeSpacingLength(text);
  return ENUM_FIELD_VALUES[field].has(text) ? text : null;
}

function spacingUnitToPx(
  unit: string,
  value: number,
  fontSizePx: number,
  rootFontSizePx: number,
): number {
  switch (unit) {
    case "px":
      return value;
    case "pt":
      return value * (96 / 72);
    case "pc":
      return value * 16;
    case "in":
      return value * 96;
    case "cm":
      return value * (96 / 2.54);
    case "mm":
      return value * (96 / 25.4);
    case "q":
      return value * (96 / 101.6);
    case "em":
      return value * fontSizePx;
    case "rem":
      return value * rootFontSizePx;
    case "ex":
      return value * fontSizePx * 0.5;
    case "ch":
      return value * fontSizePx * 0.5;
    case "ic":
      return value * fontSizePx;
    default:
      // Viewport, container, and line-height units need layout context the shim
      // does not have here, so they contribute no spacing.
      return 0;
  }
}

export function resolveSpacingPx(
  cssLength: string,
  fontSizePx: number,
  rootFontSizePx = DEFAULT_ROOT_FONT_SIZE_PX,
): number {
  const s = asciiLowercase(String(cssLength).trim());
  const match = CSS_LENGTH_PATTERN.exec(s);
  if (!match) return 0;
  const value = Number(match[1]);
  if (!Number.isFinite(value) || value === 0) return 0;
  const px = spacingUnitToPx(match[2], value, fontSizePx, rootFontSizePx);
  return Number.isFinite(px) ? px : 0;
}

function isFontSizeToken(token: string): boolean {
  const slash = token.indexOf("/");
  const size = asciiLowercase(slash < 0 ? token : token.slice(0, slash));
  return FONT_SIZE_KEYWORDS.has(size) || CSS_LENGTH_PATTERN.test(size);
}

function isFontPrefixToken(token: string): boolean {
  const lower = asciiLowercase(token);
  if (FONT_STYLE_KEYWORDS.has(lower) || FONT_STRETCH_VALUES.has(lower)) return true;
  return FONT_WEIGHT_PATTERN.test(lower) && Number(lower) <= 1000;
}

// Splits on CSS whitespace, keeping quoted family names and escapes intact.
// Returns null for an unterminated quote, which is never a valid font.
function splitFontTokens(font: string): string[] | null {
  const tokens: string[] = [];
  const length = font.length;
  let i = 0;
  while (i < length) {
    while (i < length && isAsciiWhitespaceCode(font.charCodeAt(i))) i++;
    if (i >= length) break;
    let token = "";
    let quote = 0;
    while (i < length) {
      const code = font.charCodeAt(i);
      if (code === 92) {
        token += font[i];
        i++;
        if (i < length) {
          token += font[i];
          i++;
        }
        continue;
      }
      if (quote !== 0) {
        token += font[i];
        if (code === quote) quote = 0;
        i++;
        continue;
      }
      if (isAsciiWhitespaceCode(code)) break;
      if (code === 34 || code === 39) quote = code;
      token += font[i];
      i++;
    }
    if (quote !== 0) return null;
    tokens.push(token);
  }
  return tokens;
}

function fontSizeTokenIndex(tokens: readonly string[]): number {
  for (let i = 0; i < tokens.length; i++) {
    if (isFontSizeToken(tokens[i])) return i;
  }
  return -1;
}

// The structural checks of canvas2d.ts's parseFontShorthand: prefix keywords, a
// size token, and a family after it. Used only to decide whether ctx.font was
// accepted when the serialized value did not change.
function isFontShorthand(text: string): boolean {
  if (text.length === 0) return false;
  if (text.indexOf(";") >= 0 || text.indexOf("{") >= 0 || text.indexOf("}") >= 0) return false;
  const tokens = splitFontTokens(text);
  if (tokens === null) return false;
  const sizeIndex = fontSizeTokenIndex(tokens);
  if (sizeIndex < 0 || sizeIndex >= tokens.length - 1) return false;
  for (let i = 0; i < sizeIndex; i++) {
    if (!isFontPrefixToken(tokens[i])) return false;
  }
  return true;
}

export function parseFontSizePx(font: string): number {
  const tokens = splitFontTokens(String(font));
  if (tokens === null) return DEFAULT_FONT_SIZE_PX;
  const index = fontSizeTokenIndex(tokens);
  if (index < 0) return DEFAULT_FONT_SIZE_PX;
  const token = tokens[index];
  const slash = token.indexOf("/");
  const size = asciiLowercase(slash < 0 ? token : token.slice(0, slash));
  const keyword = FONT_SIZE_KEYWORD_PX.get(size);
  if (keyword !== undefined) return keyword;
  const match = CSS_LENGTH_PATTERN.exec(size);
  if (!match) return DEFAULT_FONT_SIZE_PX;
  const value = Number(match[1]);
  if (!Number.isFinite(value)) return DEFAULT_FONT_SIZE_PX;
  // The shim serializes font sizes as px; other absolute units are resolved too.
  const px = spacingUnitToPx(match[2], value, DEFAULT_FONT_SIZE_PX, DEFAULT_ROOT_FONT_SIZE_PX);
  return Number.isFinite(px) && px > 0 ? px : DEFAULT_FONT_SIZE_PX;
}

export function parseFontShorthandModifiers(font: string): FontShorthandModifiers {
  const tokens = splitFontTokens(String(font)) ?? [];
  const sizeIndex = fontSizeTokenIndex(tokens);
  const limit = sizeIndex < 0 ? tokens.length : sizeIndex;
  let fontVariantCaps = "normal";
  let fontStretch = "normal";
  for (let i = 0; i < limit; i++) {
    const token = asciiLowercase(tokens[i]);
    if (token === "small-caps") fontVariantCaps = "small-caps";
    else if (FONT_STRETCH_VALUES.has(token)) fontStretch = token;
  }
  return { fontVariantCaps, fontStretch };
}

let cachedSegmenter: Intl.Segmenter | null | undefined;

function graphemeSegmenter(): Intl.Segmenter | null {
  if (cachedSegmenter !== undefined) return cachedSegmenter;
  cachedSegmenter = null;
  if (typeof Intl.Segmenter === "function") {
    try {
      cachedSegmenter = new Intl.Segmenter("en", { granularity: "grapheme" });
    } catch {
      cachedSegmenter = null;
    }
  }
  return cachedSegmenter;
}

export function segmentGraphemeClusters(text: string): string[] {
  const segmenter = graphemeSegmenter();
  if (segmenter === null) return Array.from(text);
  const clusters: string[] = [];
  for (const part of segmenter.segment(text)) clusters.push(part.segment);
  return clusters;
}

const installedContextProtos = new WeakSet<object>();
const installedCanvasProtos = new WeakSet<object>();
const contextStates = new WeakMap<object, ContextCompatState>();

function namedMethod(method: Method, name: string, length: number): Method {
  Object.defineProperty(method, "name", { value: name, configurable: true });
  Object.defineProperty(method, "length", { value: length, configurable: true });
  return method;
}

function replaceMethod(proto: object, name: string, length: number, method: Method): void {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  if (!descriptor || !descriptor.configurable || typeof descriptor.value !== "function") return;
  Object.defineProperty(proto, name, {
    ...descriptor,
    value: namedMethod(method, name, length),
  });
}

function accessorsOf(proto: object, name: string): FieldAccessors {
  const descriptor = Object.getOwnPropertyDescriptor(proto, name);
  const getter = descriptor?.get;
  const setter = descriptor?.set;
  return {
    get: typeof getter === "function" ? getter : null,
    set: typeof setter === "function" ? setter : null,
  };
}

function methodOf(proto: object, name: string): Method | null {
  const value: unknown = Reflect.get(proto, name);
  if (typeof value !== "function") return null;
  // A method read through Reflect.get has no typed signature, so the call is
  // re-applied with the receiver the wrapper was invoked with.
  return function (this: object, ...args: unknown[]): unknown {
    return Reflect.apply(value, this, args);
  };
}

function captureOriginals(proto: object): ContextOriginals {
  const font = accessorsOf(proto, "font");
  return {
    fields: {
      letterSpacing: accessorsOf(proto, "letterSpacing"),
      wordSpacing: accessorsOf(proto, "wordSpacing"),
      fontKerning: accessorsOf(proto, "fontKerning"),
      fontStretch: accessorsOf(proto, "fontStretch"),
      fontVariantCaps: accessorsOf(proto, "fontVariantCaps"),
      textRendering: accessorsOf(proto, "textRendering"),
    },
    fontGet: font.get,
    fontSet: font.set,
    save: methodOf(proto, "save"),
    restore: methodOf(proto, "restore"),
    reset: methodOf(proto, "reset"),
    translate: methodOf(proto, "translate"),
    scale: methodOf(proto, "scale"),
    fillText: methodOf(proto, "fillText"),
    strokeText: methodOf(proto, "strokeText"),
  };
}

function readFieldValue(
  target: object,
  field: TextStyleField,
  originals: ContextOriginals,
): string | undefined {
  const accessor = originals.fields[field].get;
  if (!accessor) return undefined;
  const value = accessor.call(target);
  return typeof value === "string" ? value : undefined;
}

function writeFieldValue(
  target: object,
  field: TextStyleField,
  value: string,
  originals: ContextOriginals,
): void {
  const accessor = originals.fields[field].set;
  if (accessor) accessor.call(target, value);
}

function readFont(target: object, originals: ContextOriginals): string {
  if (originals.fontGet) {
    const value = originals.fontGet.call(target);
    if (typeof value === "string") return value;
  }
  const value: unknown = Reflect.get(target, "font");
  return typeof value === "string" ? value : "";
}

function ensureState(target: object, originals: ContextOriginals): ContextCompatState {
  const existing = contextStates.get(target);
  if (existing) return existing;
  const current = defaultTextStyle();
  for (const field of TEXT_STYLE_FIELDS) {
    const value = readFieldValue(target, field, originals);
    if (value !== undefined) current[field] = value;
  }
  const state: ContextCompatState = { current, stack: [], inSpacedDraw: false };
  contextStates.set(target, state);
  return state;
}

function installFieldAccessors(proto: object, originals: ContextOriginals): void {
  for (const field of TEXT_STYLE_FIELDS) {
    const existing = Object.getOwnPropertyDescriptor(proto, field);
    if (!existing || !existing.configurable) continue;
    const getter: Method = function (this: object): string {
      const value = readFieldValue(this, field, originals);
      if (value !== undefined) return value;
      return ensureState(this, originals).current[field];
    };
    const setter: Method = function (this: object, value: unknown): void {
      const normalized = normalizeTextStyleValue(field, value);
      if (normalized === null) return;
      ensureState(this, originals).current[field] = normalized;
      writeFieldValue(this, field, normalized, originals);
    };
    namedMethod(getter, `get ${field}`, 0);
    namedMethod(setter, `set ${field}`, 1);
    Object.defineProperty(proto, field, {
      get: getter,
      set: setter,
      enumerable: existing.enumerable,
      configurable: true,
    });
  }
}

function installFontAccessor(proto: object, originals: ContextOriginals): void {
  const descriptor = Object.getOwnPropertyDescriptor(proto, "font");
  if (!descriptor || !descriptor.configurable) return;
  const setter: Method = function (this: object, value: unknown): void {
    const text = toDomString(value);
    const state = ensureState(this, originals);
    originals.fontSet?.call(this, text);
    if (!isFontShorthand(text)) return;
    const serialized = readFont(this, originals);
    const modifiers = parseFontShorthandModifiers(serialized.length > 0 ? serialized : text);
    state.current.fontVariantCaps = modifiers.fontVariantCaps;
    state.current.fontStretch = modifiers.fontStretch;
    writeFieldValue(this, "fontVariantCaps", modifiers.fontVariantCaps, originals);
    writeFieldValue(this, "fontStretch", modifiers.fontStretch, originals);
  };
  namedMethod(setter, "set font", 1);
  Object.defineProperty(proto, "font", {
    get: descriptor.get,
    set: setter,
    enumerable: descriptor.enumerable,
    configurable: true,
  });
}

function installSaveRestoreReset(proto: object, originals: ContextOriginals): void {
  const origSave = originals.save;
  if (origSave) {
    replaceMethod(proto, "save", 0, function (this: object): void {
      const state = ensureState(this, originals);
      if (state.stack.length >= MAX_STATE_STACK) state.stack.shift();
      state.stack.push({ ...state.current });
      origSave.call(this);
    });
  }
  const origRestore = originals.restore;
  if (origRestore) {
    replaceMethod(proto, "restore", 0, function (this: object): void {
      const state = ensureState(this, originals);
      origRestore.call(this);
      // An empty-stack restore changes nothing.
      const saved = state.stack.pop();
      if (!saved) return;
      state.current = { ...saved };
      for (const field of TEXT_STYLE_FIELDS) {
        if (readFieldValue(this, field, originals) === saved[field]) continue;
        writeFieldValue(this, field, saved[field], originals);
      }
    });
  }
  const origReset = originals.reset;
  if (origReset) {
    replaceMethod(proto, "reset", 0, function (this: object): void {
      const state = ensureState(this, originals);
      origReset.call(this);
      state.stack.length = 0;
      state.current = defaultTextStyle();
      for (const field of TEXT_STYLE_FIELDS) {
        if (readFieldValue(this, field, originals) === state.current[field]) continue;
        writeFieldValue(this, field, state.current[field], originals);
      }
    });
  }
}

// Reflect.get narrows a method to `Function`, so the receiver and argument go
// through Reflect.apply rather than a typed call.
function measureCluster(ctx: object, measure: Function, cluster: string): number {
  let metrics: unknown;
  try {
    metrics = Reflect.apply(measure, ctx, [cluster]);
  } catch {
    return 0;
  }
  if (typeof metrics !== "object" || metrics === null) return 0;
  const width = Number(Reflect.get(metrics, "width"));
  return Number.isFinite(width) ? width : 0;
}

function setSpacing(
  ctx: object,
  field: "letterSpacing" | "wordSpacing",
  value: string,
  state: ContextCompatState,
  originals: ContextOriginals,
): void {
  state.current[field] = value;
  writeFieldValue(ctx, field, value, originals);
}

function measureClusterAdvances(
  ctx: object,
  clusters: readonly string[],
  lsPx: number,
  wsPx: number,
  state: ContextCompatState,
  originals: ContextOriginals,
): number[] | null {
  const measure: unknown = Reflect.get(ctx, "measureText");
  if (typeof measure !== "function") return null;
  const widths = new Map<string, number>();
  const advances: number[] = [];
  const savedLetterSpacing = state.current.letterSpacing;
  const savedWordSpacing = state.current.wordSpacing;
  state.inSpacedDraw = true;
  try {
    setSpacing(ctx, "letterSpacing", "0px", state, originals);
    setSpacing(ctx, "wordSpacing", "0px", state, originals);
    for (const cluster of clusters) {
      let width = widths.get(cluster);
      if (width === undefined) {
        width = measureCluster(ctx, measure, cluster);
        widths.set(cluster, width);
      }
      advances.push(width + lsPx + (cluster === WORD_SPACE ? wsPx : 0));
    }
  } finally {
    setSpacing(ctx, "letterSpacing", savedLetterSpacing, state, originals);
    setSpacing(ctx, "wordSpacing", savedWordSpacing, state, originals);
    state.inSpacedDraw = false;
  }
  return advances;
}

function textAlignOffset(align: unknown, direction: unknown, totalWidth: number): number {
  const value = typeof align === "string" ? align : "start";
  const rtl = direction === "rtl";
  if (value === "center") return -totalWidth / 2;
  if (value === "right") return -totalWidth;
  if (value === "start") return rtl ? -totalWidth : 0;
  if (value === "end") return rtl ? 0 : -totalWidth;
  return 0;
}

function callMethod(ctx: object, method: Method | null, args: unknown[]): void {
  if (method) Reflect.apply(method, ctx, args);
}

function drawClusters(
  plan: SpacedDrawPlan,
  state: ContextCompatState,
  originals: ContextOriginals,
): void {
  const { ctx, clusters, advances, x, y, maxWidth, draw } = plan;
  let totalWidth = 0;
  for (const advance of advances) totalWidth += advance;
  const scaleX =
    maxWidth !== null && totalWidth > maxWidth && totalWidth > 0 ? maxWidth / totalWidth : 1;
  const offsetX = textAlignOffset(
    Reflect.get(ctx, "textAlign"),
    Reflect.get(ctx, "direction"),
    totalWidth,
  );
  state.inSpacedDraw = true;
  try {
    callMethod(ctx, originals.save, []);
    callMethod(ctx, originals.translate, [x, y]);
    if (scaleX !== 1 && originals.scale) callMethod(ctx, originals.scale, [scaleX, 1]);
    Reflect.set(ctx, "textAlign", "left");
    let cursorX = offsetX;
    const drawArgs: [string, number, number] = ["", 0, 0];
    for (let i = 0; i < clusters.length; i++) {
      drawArgs[0] = clusters[i];
      drawArgs[1] = cursorX;
      Reflect.apply(draw, ctx, drawArgs);
      cursorX += advances[i];
    }
  } finally {
    callMethod(ctx, originals.restore, []);
    state.inSpacedDraw = false;
  }
}

function drawTextWithSpacing(
  ctx: object,
  args: unknown[],
  draw: Method,
  state: ContextCompatState,
  originals: ContextOriginals,
): void {
  const px = Number(args[1]);
  const py = Number(args[2]);
  if (!Number.isFinite(px) || !Number.isFinite(py)) return;
  const rawMaxWidth = args.length > 3 ? args[3] : undefined;
  let maxWidth: number | null = null;
  if (rawMaxWidth !== undefined) {
    const width = Number(rawMaxWidth);
    if (!Number.isFinite(width) || width <= 0) return;
    maxWidth = width;
  }
  if (state.inSpacedDraw) {
    Reflect.apply(draw, ctx, args);
    return;
  }
  // Fast path: default "0px" spacing skips font lookup, spacing parsing, and grapheme splitting.
  if (
    Number.parseFloat(state.current.letterSpacing) === 0 &&
    Number.parseFloat(state.current.wordSpacing) === 0
  ) {
    Reflect.apply(draw, ctx, args);
    return;
  }
  const fontSize = parseFontSizePx(readFont(ctx, originals));
  const lsPx = resolveSpacingPx(state.current.letterSpacing, fontSize);
  const wsPx = resolveSpacingPx(state.current.wordSpacing, fontSize);
  // Zero spacing takes the direct path with no measure, save, or cluster work.
  if (lsPx === 0 && wsPx === 0) {
    Reflect.apply(draw, ctx, args);
    return;
  }
  const text = String(args[0]);
  if (text.length === 0) return;
  const clusters = segmentGraphemeClusters(text);
  if (clusters.length > MAX_SPACED_CLUSTERS) {
    Reflect.apply(draw, ctx, args);
    return;
  }
  if (!originals.save || !originals.restore || !originals.translate) {
    Reflect.apply(draw, ctx, args);
    return;
  }
  const advances = measureClusterAdvances(ctx, clusters, lsPx, wsPx, state, originals);
  if (advances === null) return;
  drawClusters({ ctx, clusters, advances, x: px, y: py, maxWidth, draw }, state, originals);
}

function installTextDraw(
  proto: object,
  name: "fillText" | "strokeText",
  originals: ContextOriginals,
): void {
  const draw = name === "fillText" ? originals.fillText : originals.strokeText;
  if (!draw) return;
  replaceMethod(proto, name, 3, function (this: object, ...args: unknown[]): void {
    if (args.length < 3) {
      throw new TypeError(
        `Failed to execute '${name}' on 'CanvasRenderingContext2D': 3 arguments required, but only ${args.length} present.`,
      );
    }
    const state = ensureState(this, originals);
    drawTextWithSpacing(this, args, draw, state, originals);
  });
}

export function installCanvas2DCompat(contextProto: object): void {
  if (installedContextProtos.has(contextProto)) return;
  installedContextProtos.add(contextProto);
  const originals = captureOriginals(contextProto);
  installFieldAccessors(contextProto, originals);
  installFontAccessor(contextProto, originals);
  installSaveRestoreReset(contextProto, originals);
  installTextDraw(contextProto, "fillText", originals);
  installTextDraw(contextProto, "strokeText", originals);
}

export function normalizeCanvasMimeType(type: unknown): SupportedCanvasMimeType {
  if (type === undefined || type === null) return "image/png";
  // ASCII-lowercase only: a Unicode dotted I must not fold onto "i".
  const mime = asciiLowercase(trimAsciiWhitespace(toDomString(type)));
  return isSupportedMime(mime) ? mime : "image/png";
}

export function normalizeCanvasQuality(quality: unknown): number {
  if (typeof quality !== "number") return DEFAULT_IMAGE_QUALITY;
  if (!Number.isFinite(quality) || quality < 0 || quality > 1) return DEFAULT_IMAGE_QUALITY;
  return quality;
}

function canvasDimension(canvas: object, name: "width" | "height"): number {
  const value = Number(Reflect.get(canvas, name));
  return Number.isFinite(value) ? value : 0;
}

let minimalPngBytes: Uint8Array | null = null;

function fallbackPngBytes(): Uint8Array {
  if (minimalPngBytes) return minimalPngBytes;
  const binary = atob(MINIMAL_PNG_BASE64);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  minimalPngBytes = bytes;
  return bytes;
}

function encodeCanvasBitmap(
  canvas: object,
  requestedType: unknown,
  rawQuality: unknown,
  hooks: CanvasExportHooks,
): EncodedCanvasBitmap | null {
  // A flush failure leaves the queued ops pending; the shim already tolerates it.
  try {
    hooks.flushCanvas?.(canvas);
  } catch {}
  hooks.ensureOriginClean?.(canvas);
  // https://html.spec.whatwg.org/#dom-canvas-todataurl
  if (canvasDimension(canvas, "width") === 0 || canvasDimension(canvas, "height") === 0) {
    return null;
  }
  const targetMime = normalizeCanvasMimeType(requestedType);
  const quality = normalizeCanvasQuality(rawQuality);
  if (targetMime !== "image/png") {
    const encoded = hooks.encodeImage?.(canvas, targetMime, quality);
    if (encoded && encoded.length > 0) return { mimeType: targetMime, bytes: encoded };
  }
  const png = hooks.encodeImage?.(canvas, "image/png", 1);
  if (png && png.length > 0) return { mimeType: "image/png", bytes: png };
  const fallback = hooks.encodePng?.(canvas);
  if (fallback && fallback.length > 0) return { mimeType: "image/png", bytes: fallback };
  return { mimeType: "image/png", bytes: fallbackPngBytes() };
}

function encodeBase64(bytes: Uint8Array): string {
  let binary = "";
  for (let i = 0; i < bytes.length; i += BASE64_CHUNK) {
    binary += Reflect.apply(String.fromCharCode, null, bytes.subarray(i, i + BASE64_CHUNK));
  }
  return btoa(binary);
}

const objectIsPrototypeOf = Object.prototype.isPrototypeOf;

function assertCanvasReceiver(canvasProto: object, receiver: unknown): void {
  if (
    typeof receiver !== "object" ||
    receiver === null ||
    !Reflect.apply(objectIsPrototypeOf, canvasProto, [receiver])
  ) {
    throw new TypeError("Illegal invocation");
  }
}

function resolveBlobCtor(hooks: CanvasExportHooks): typeof Blob | null {
  if (hooks.BlobCtor) return hooks.BlobCtor;
  return typeof Blob === "function" ? Blob : null;
}

export function installCanvasExportCompat(
  canvasProto: object,
  hooks: CanvasExportHooks = {},
): void {
  if (installedCanvasProtos.has(canvasProto)) return;
  installedCanvasProtos.add(canvasProto);
  replaceMethod(canvasProto, "toDataURL", 0, function (this: object, ...args: unknown[]): string {
    assertCanvasReceiver(canvasProto, this);
    const result = encodeCanvasBitmap(this, args[0], args[1], hooks);
    if (result === null) return "data:,";
    return `data:${result.mimeType};base64,${encodeBase64(result.bytes)}`;
  });
  replaceMethod(canvasProto, "toBlob", 1, function (this: object, ...args: unknown[]): void {
    assertCanvasReceiver(canvasProto, this);
    const callback = args[0];
    if (args.length < 1 || typeof callback !== "function") {
      throw new TypeError(
        "Failed to execute 'toBlob' on 'HTMLCanvasElement': parameter 1 is not of type 'BlobCallback'.",
      );
    }
    // Encode synchronously so a SecurityError throws at call time and the
    // snapshot predates any later draw, then deliver on a macrotask.
    const result = encodeCanvasBitmap(this, args[1], args[2], hooks);
    const BlobCtor = resolveBlobCtor(hooks);
    setTimeout(() => {
      try {
        const blob =
          result !== null && BlobCtor !== null
            ? new BlobCtor([result.bytes], { type: result.mimeType })
            : null;
        Reflect.apply(callback, undefined, [blob]);
      } catch {}
    }, 0);
  });
}

export function installAllCanvas2DCompat(targets: Canvas2DCompatTargets = {}): void {
  if (targets.Context2DPrototype) installCanvas2DCompat(targets.Context2DPrototype);
  if (targets.OffscreenContext2DPrototype) {
    installCanvas2DCompat(targets.OffscreenContext2DPrototype);
  }
  if (targets.HTMLCanvasElementPrototype) {
    installCanvasExportCompat(targets.HTMLCanvasElementPrototype, targets.exportHooks);
  }
}
