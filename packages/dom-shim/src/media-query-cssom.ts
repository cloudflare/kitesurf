// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// MediaQueryList, MediaQueryListEvent, and the CSSOM list and declaration interfaces.

import type * as Idl from "./idl/types.generated.js";
import { normalizeMediaQueryList } from "./cssom-rules.js";
import { dispatchTrustedOnKey } from "./events/dispatch.js";
import { KsEvent } from "./events/event.js";
import { KsEventTarget } from "./node-base.js";
import { CSSStyleDeclarationCls } from "./style-declaration.js";
import { asciiLowercase } from "./util/strings.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

// The token that lets the module build the interfaces WebIDL marks non-constructible.
const INTERNAL_CONSTRUCT = Symbol("kitesurfMediaQueryCssomInternalConstruct");

const MEDIA_QUERY_EM_REFERENCE_PX = 16;
const MEDIA_QUERY_PERCENT_SCALE = 100;
const MEDIA_QUERY_PX_PER_INCH = 96;
const MEDIA_QUERY_DPI_PER_DPPX = 96;
const MEDIA_QUERY_DPCM_PER_DPPX = 37.7953;
const MEDIA_QUERY_CM_PER_INCH = 2.54;
const MEDIA_QUERY_MM_PER_INCH = 25.4;
const MEDIA_QUERY_Q_PER_INCH = 101.6;
const MEDIA_QUERY_PT_PER_INCH = 72;
const MEDIA_QUERY_PX_PER_PC = 16;
const MEDIA_QUERY_PX_PER_CH = 8;
const MEDIA_QUERY_PX_PER_EX = 8;
// Ratios compare as floating point (1024/768 vs 4/3), so equality needs a tolerance.
const MEDIA_QUERY_RATIO_EPSILON = 1e-9;
const MAX_MEDIA_QUERY_LENGTH = 8192;
const MAX_MEDIA_QUERY_DEPTH = 32;
const MAX_TRACKED_MEDIA_QUERIES = 1024;

interface MediaEnvironment {
  getWidth(): number;
  getHeight(): number;
  getDpr?(): number;
  getColorScheme?(): "light" | "dark" | "no-preference";
  getMediaType?(): "screen" | "print" | "all";
  getReducedMotion?(): "reduce" | "no-preference";
  getContrast?(): "more" | "less" | "no-preference";
  getHover?(): "hover" | "none";
  getPointer?(): "fine" | "coarse" | "none";
  getDisplayMode?(): string;
  getForcedColors?(): "active" | "none";
  getColorBits?(): number;
}

interface MediaQueryListEventInit extends Idl.EventInit {
  media?: string;
  matches?: boolean;
}

// One read of the environment, so a single evaluation cannot see it change mid-query.
interface MediaSnapshot {
  width: number;
  height: number;
  dpr: number;
  colorScheme: string;
  mediaType: string;
  reducedMotion: string;
  contrast: string;
  hover: string;
  pointer: string;
  displayMode: string;
  forcedColors: string;
  colorBits: number;
}

function snapshotMedia(env: MediaEnvironment): MediaSnapshot {
  return {
    width: env.getWidth(),
    height: env.getHeight(),
    dpr: env.getDpr?.() ?? 1,
    colorScheme: env.getColorScheme?.() ?? "light",
    mediaType: env.getMediaType?.() ?? "screen",
    reducedMotion: env.getReducedMotion?.() ?? "no-preference",
    contrast: env.getContrast?.() ?? "no-preference",
    hover: env.getHover?.() ?? "hover",
    pointer: env.getPointer?.() ?? "fine",
    displayMode: env.getDisplayMode?.() ?? "browser",
    forcedColors: env.getForcedColors?.() ?? "none",
    colorBits: env.getColorBits?.() ?? 8,
  };
}

const MEDIA_QUERY_LENGTH =
  /^(-?\d+(?:\.\d+)?)\s*(px|em|rem|vw|vh|vmin|vmax|cm|mm|q|in|pt|pc|ch|ex|%)?$/i;

function parseLength(valueText: string, snapshot: MediaSnapshot): number {
  const match = MEDIA_QUERY_LENGTH.exec(valueText.trim());
  if (!match) return NaN;
  const numericValue = parseFloat(match[1]);
  const unit = (match[2] || "px").toLowerCase();
  switch (unit) {
    case "px":
      return numericValue;
    case "em":
    case "rem":
      return numericValue * MEDIA_QUERY_EM_REFERENCE_PX;
    case "vw":
    case "%":
      return (numericValue / MEDIA_QUERY_PERCENT_SCALE) * snapshot.width;
    case "vh":
      return (numericValue / MEDIA_QUERY_PERCENT_SCALE) * snapshot.height;
    case "vmin":
      return (numericValue / MEDIA_QUERY_PERCENT_SCALE) * Math.min(snapshot.width, snapshot.height);
    case "vmax":
      return (numericValue / MEDIA_QUERY_PERCENT_SCALE) * Math.max(snapshot.width, snapshot.height);
    case "in":
      return numericValue * MEDIA_QUERY_PX_PER_INCH;
    case "cm":
      return (numericValue / MEDIA_QUERY_CM_PER_INCH) * MEDIA_QUERY_PX_PER_INCH;
    case "mm":
      return (numericValue / MEDIA_QUERY_MM_PER_INCH) * MEDIA_QUERY_PX_PER_INCH;
    case "q":
      return (numericValue / MEDIA_QUERY_Q_PER_INCH) * MEDIA_QUERY_PX_PER_INCH;
    case "pt":
      return (numericValue / MEDIA_QUERY_PT_PER_INCH) * MEDIA_QUERY_PX_PER_INCH;
    case "pc":
      return numericValue * MEDIA_QUERY_PX_PER_PC;
    case "ch":
      return numericValue * MEDIA_QUERY_PX_PER_CH;
    case "ex":
      return numericValue * MEDIA_QUERY_PX_PER_EX;
    default:
      return NaN;
  }
}

const MEDIA_QUERY_RESOLUTION = /^(\d+(?:\.\d+)?)\s*(dpi|dppx|dpcm|x)$/i;

function parseResolution(valueText: string): number {
  const match = MEDIA_QUERY_RESOLUTION.exec(valueText.trim());
  if (!match) return NaN;
  const numericValue = parseFloat(match[1]);
  const unit = match[2].toLowerCase();
  if (unit === "dppx" || unit === "x") return numericValue;
  if (unit === "dpi") return numericValue / MEDIA_QUERY_DPI_PER_DPPX;
  return numericValue / MEDIA_QUERY_DPCM_PER_DPPX;
}

// `<number>` (a width-only ratio) or `<integer>/<integer>`; a zero or negative
// denominator makes the value invalid rather than infinite.
function parseRatio(valueText: string): number {
  const match = /^(\d+(?:\.\d+)?)\s*(?:\/\s*(\d+(?:\.\d+)?))?$/.exec(valueText.trim());
  if (!match) return NaN;
  const numerator = parseFloat(match[1]);
  const denominator = match[2] === undefined ? 1 : parseFloat(match[2]);
  if (!(denominator > 0) || numerator < 0) return NaN;
  return numerator / denominator;
}

type ComparisonOperator = "<" | "<=" | ">" | ">=" | "=";

function comparisonOf(text: string): ComparisonOperator | null {
  switch (text) {
    case "<":
    case "<=":
    case ">":
    case ">=":
    case "=":
      return text;
    default:
      return null;
  }
}

function compareNumbers(left: number, operator: ComparisonOperator, right: number): boolean {
  switch (operator) {
    case "<":
      return left < right;
    case "<=":
      return left <= right;
    case ">":
      return left > right;
    case ">=":
      return left >= right;
    case "=":
      return Math.abs(left - right) <= MEDIA_QUERY_RATIO_EPSILON;
  }
}

function finiteOrNull(value: number): number | null {
  return Number.isNaN(value) ? null : value;
}

function isAspectRatioFeature(name: string): boolean {
  return name === "aspect-ratio" || name === "device-aspect-ratio";
}

// The measured value a range comparison reads, or null when the feature has no number.
function rangeFeatureValue(name: string, snapshot: MediaSnapshot): number | null {
  if (name === "width" || name === "device-width") return snapshot.width;
  if (name === "height" || name === "device-height") return snapshot.height;
  if (name === "resolution") return snapshot.dpr;
  if (name === "color") return snapshot.colorBits;
  if (name === "monochrome") return 0;
  if (isAspectRatioFeature(name)) {
    return snapshot.height > 0 ? snapshot.width / snapshot.height : null;
  }
  return null;
}

function rangeBoundValue(name: string, text: string, snapshot: MediaSnapshot): number | null {
  if (name === "resolution") return finiteOrNull(parseResolution(text));
  if (name === "color") return finiteOrNull(parseInt(text, 10));
  if (isAspectRatioFeature(name)) return finiteOrNull(parseRatio(text));
  return finiteOrNull(parseLength(text, snapshot));
}

// Media Queries 4 range syntax: `(width >= 600px)` and `(400px <= width <= 1000px)`.
function evalRangeFeature(inner: string, snapshot: MediaSnapshot): boolean | null {
  const spaced = inner.replace(/<=|>=|[<>=]/g, (operator) => ` ${operator} `);
  const tokens = spaced
    .trim()
    .split(/\s+/)
    .filter((token) => token.length > 0);
  if (tokens.length === 3) {
    const [nameText, operatorText, valueText] = tokens;
    const operator = comparisonOf(operatorText);
    const name = nameText.toLowerCase();
    const actual = rangeFeatureValue(name, snapshot);
    const bound = rangeBoundValue(name, valueText, snapshot);
    if (operator === null || actual === null || bound === null) return null;
    return compareNumbers(actual, operator, bound);
  }
  if (tokens.length === 5) {
    const [lowerText, lowerOperatorText, nameText, upperOperatorText, upperText] = tokens;
    const lowerOperator = comparisonOf(lowerOperatorText);
    const upperOperator = comparisonOf(upperOperatorText);
    const name = nameText.toLowerCase();
    const actual = rangeFeatureValue(name, snapshot);
    const lower = rangeBoundValue(name, lowerText, snapshot);
    const upper = rangeBoundValue(name, upperText, snapshot);
    if (lowerOperator === null || upperOperator === null) return null;
    if (actual === null || lower === null || upper === null) return null;
    return (
      compareNumbers(lower, lowerOperator, actual) && compareNumbers(actual, upperOperator, upper)
    );
  }
  return null;
}

// `null` means the feature is unknown or its value is invalid, which Media Queries 4
// propagates as "unknown" instead of "false".
function evalSizeFeature(
  name: string,
  value: string,
  actual: number,
  snapshot: MediaSnapshot,
): boolean | null {
  const requested = parseLength(value, snapshot);
  if (Number.isNaN(requested)) return null;
  return compareFeature(name, actual, requested, 0);
}

function compareFeature(name: string, actual: number, requested: number, epsilon: number): boolean {
  if (name.startsWith("min-")) return actual >= requested - epsilon;
  if (name.startsWith("max-")) return actual <= requested + epsilon;
  return Math.abs(actual - requested) <= epsilon;
}

// A media feature written without a value, such as `(width)` or `(hover)`.
function evalBooleanFeature(name: string, snapshot: MediaSnapshot): boolean | null {
  switch (name) {
    case "width":
    case "device-width":
      return snapshot.width > 0;
    case "height":
    case "device-height":
      return snapshot.height > 0;
    case "aspect-ratio":
    case "device-aspect-ratio":
      return snapshot.width > 0 && snapshot.height > 0;
    case "color":
      return snapshot.colorBits > 0;
    case "monochrome":
      return false;
    case "orientation":
      return true;
    case "hover":
    case "any-hover":
      return snapshot.hover === "hover";
    case "pointer":
    case "any-pointer":
      return snapshot.pointer !== "none";
    case "prefers-reduced-motion":
      return snapshot.reducedMotion === "reduce";
    case "prefers-contrast":
      return snapshot.contrast !== "no-preference";
    case "forced-colors":
      return snapshot.forcedColors === "active";
    case "resolution":
      return snapshot.dpr > 0;
    default:
      return null;
  }
}

function evalNamedFeature(name: string, value: string, snapshot: MediaSnapshot): boolean | null {
  if (/^(min-|max-)?(device-)?width$/.test(name)) {
    return evalSizeFeature(name, value, snapshot.width, snapshot);
  }
  if (/^(min-|max-)?(device-)?height$/.test(name)) {
    return evalSizeFeature(name, value, snapshot.height, snapshot);
  }
  if (/^(min-|max-)?(device-)?aspect-ratio$/.test(name)) {
    if (!(snapshot.height > 0)) return null;
    const actual = snapshot.width / snapshot.height;
    const requested = parseRatio(value);
    if (Number.isNaN(requested)) return null;
    return compareFeature(name, actual, requested, MEDIA_QUERY_RATIO_EPSILON);
  }
  if (name === "orientation") {
    if (value === "portrait") return snapshot.height >= snapshot.width;
    if (value === "landscape") return snapshot.height < snapshot.width;
    return null;
  }
  if (name === "prefers-color-scheme") return value === snapshot.colorScheme;
  if (name === "prefers-reduced-motion") return value === snapshot.reducedMotion;
  if (name === "prefers-contrast") return value === snapshot.contrast;
  if (name === "hover" || name === "any-hover") return value === snapshot.hover;
  if (name === "pointer" || name === "any-pointer") return value === snapshot.pointer;
  if (/^(min-|max-)?resolution$/.test(name)) {
    const requested = parseResolution(value);
    if (Number.isNaN(requested)) return null;
    return compareFeature(name, snapshot.dpr, requested, 0);
  }
  if (name === "display-mode") return value === snapshot.displayMode;
  if (name === "forced-colors") return value === snapshot.forcedColors;
  if (/^(min-|max-)?color$/.test(name)) {
    const requested = parseInt(value, 10);
    if (Number.isNaN(requested)) return null;
    return compareFeature(name, snapshot.colorBits, requested, 0);
  }
  if (/^(min-|max-)?monochrome$/.test(name)) {
    const requested = parseInt(value, 10);
    if (Number.isNaN(requested)) return null;
    return compareFeature(name, 0, requested, 0);
  }
  if (name === "update") return value === "fast";
  if (name === "scripting") return value === "enabled";
  if (name === "overflow-block") return value === "scroll";
  if (name === "overflow-inline") return value === "scroll";
  if (name === "color-gamut") return value === "srgb";
  if (name === "inverted-colors") return value === "none";
  if (name === "prefers-reduced-transparency") return value === "no-preference";
  return null;
}

// The inside of one `(...)` media feature, without its parentheses.
function evalFeatureValue(inner: string, snapshot: MediaSnapshot): boolean | null {
  const colon = inner.indexOf(":");
  if (colon === -1) {
    if (/[<>=]/.test(inner)) return evalRangeFeature(inner, snapshot);
    return evalBooleanFeature(asciiLowercase(inner.trim()), snapshot);
  }
  const name = asciiLowercase(inner.slice(0, colon).trim());
  const value = asciiLowercase(inner.slice(colon + 1).trim());
  return evalNamedFeature(name, value, snapshot);
}

function evalMediaType(mediaType: string, snapshot: MediaSnapshot): boolean {
  if (mediaType === "all") return true;
  return mediaType === snapshot.mediaType;
}

// Split at a separator that sits outside every parenthesis, in one linear pass.
function splitTopLevel(text: string, separator: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let index = 0; index < text.length; index++) {
    const character = text[index];
    if (character === "(") depth++;
    else if (character === ")") depth--;
    else if (depth === 0 && text.startsWith(separator, index)) {
      parts.push(text.slice(start, index));
      index += separator.length - 1;
      start = index + 1;
    }
  }
  parts.push(text.slice(start));
  return parts;
}

type MediaTri = boolean | "unknown";

interface MediaParseState {
  readonly text: string;
  readonly snapshot: MediaSnapshot;
  index: number;
  depth: number;
}

function mediaNot(value: MediaTri): MediaTri {
  return value === "unknown" ? "unknown" : !value;
}

function mediaAnd(left: MediaTri, right: MediaTri): MediaTri {
  if (left === false || right === false) return false;
  if (left === "unknown" || right === "unknown") return "unknown";
  return true;
}

function mediaOr(left: MediaTri, right: MediaTri): MediaTri {
  if (left === true || right === true) return true;
  if (left === "unknown" || right === "unknown") return "unknown";
  return false;
}

function isMediaIdentCode(code: number): boolean {
  return (
    (code >= 0x30 && code <= 0x39) ||
    (code >= 0x41 && code <= 0x5a) ||
    (code >= 0x61 && code <= 0x7a) ||
    code === 0x2d ||
    code === 0x5f ||
    code >= 0x80
  );
}

function isMediaWhitespaceCode(code: number): boolean {
  return code === 0x20 || code === 0x09 || code === 0x0a || code === 0x0d || code === 0x0c;
}

function skipMediaWhitespace(state: MediaParseState): void {
  while (state.index < state.text.length) {
    if (!isMediaWhitespaceCode(state.text.charCodeAt(state.index))) return;
    state.index++;
  }
}

// A keyword ident, or null. A word directly followed by `(` is a function token.
function readMediaWord(state: MediaParseState): string | null {
  const start = state.index;
  let index = start;
  while (index < state.text.length && isMediaIdentCode(state.text.charCodeAt(index))) index++;
  if (index === start || state.text[index] === "(") return null;
  state.index = index;
  return asciiLowercase(state.text.slice(start, index));
}

function skipQuotedText(text: string, start: number): number {
  const quote = text[start];
  let index = start + 1;
  while (index < text.length) {
    if (text[index] === "\\") {
      index += 2;
      continue;
    }
    if (text[index] === quote) return index + 1;
    index++;
  }
  return text.length;
}

// The index of the `)` closing the `(` at `open`, or -1.
function mediaParenEnd(text: string, open: number): number {
  let depth = 0;
  let index = open;
  while (index < text.length) {
    const ch = text[index];
    if (ch === '"' || ch === "'") {
      index = skipQuotedText(text, index);
      continue;
    }
    if (ch === "\\") {
      index += 2;
      continue;
    }
    if (ch === "(") depth++;
    else if (ch === ")") {
      depth--;
      if (depth === 0) return index;
    }
    index++;
  }
  return -1;
}

// A function token such as `foo(bar)` is `<general-enclosed>`, never a feature.
function skipMediaFunction(state: MediaParseState): boolean {
  const start = state.index;
  let index = start;
  while (index < state.text.length && isMediaIdentCode(state.text.charCodeAt(index))) index++;
  if (index === start || state.text[index] !== "(") return false;
  const end = mediaParenEnd(state.text, index);
  if (end < 0) return false;
  state.index = end + 1;
  return true;
}

function parseMediaInParens(state: MediaParseState): MediaTri | null {
  skipMediaWhitespace(state);
  const text = state.text;
  const start = state.index;
  if (text[start] === "(") {
    const end = mediaParenEnd(text, start);
    if (end < 0) return null;
    state.index = end + 1;
    if (state.depth >= MAX_MEDIA_QUERY_DEPTH) return null;
    const inner = text.slice(start + 1, end);
    const condition = parseMediaConditionText(inner, state.snapshot, state.depth + 1);
    if (condition !== null) return condition;
    return evalFeatureValue(inner.trim(), state.snapshot) ?? "unknown";
  }
  return skipMediaFunction(state) ? "unknown" : null;
}

function parseMediaCondition(state: MediaParseState, allowOr: boolean): MediaTri | null {
  skipMediaWhitespace(state);
  const start = state.index;
  const leading = readMediaWord(state);
  if (leading === "not") {
    const operand = parseMediaInParens(state);
    return operand === null ? null : mediaNot(operand);
  }
  state.index = start;
  let result = parseMediaInParens(state);
  if (result === null) return null;
  let combinator: "and" | "or" | null = null;
  while (true) {
    skipMediaWhitespace(state);
    if (state.index >= state.text.length) break;
    const word = readMediaWord(state);
    if (word !== "and" && word !== "or") return null;
    if (word === "or" && !allowOr) return null;
    if (combinator !== null && combinator !== word) return null;
    combinator = word;
    const operand = parseMediaInParens(state);
    if (operand === null) return null;
    result = word === "and" ? mediaAnd(result, operand) : mediaOr(result, operand);
  }
  return result;
}

function parseMediaConditionText(
  text: string,
  snapshot: MediaSnapshot,
  depth: number,
): MediaTri | null {
  const state: MediaParseState = { text, snapshot, index: 0, depth };
  const result = parseMediaCondition(state, true);
  if (result === null) return null;
  skipMediaWhitespace(state);
  return state.index === text.length ? result : null;
}

// `<media-type> [and <media-condition-without-or>]?`, with the `not`/`only` modifier.
function evalTypedQuery(state: MediaParseState, typeMatches: boolean, negated: boolean): boolean {
  skipMediaWhitespace(state);
  let matches: MediaTri = typeMatches;
  if (state.index < state.text.length) {
    const operator = readMediaWord(state);
    if (operator !== "and") return false;
    const condition = parseMediaCondition(state, false);
    if (condition === null) return false;
    skipMediaWhitespace(state);
    if (state.index !== state.text.length) return false;
    matches = mediaAnd(matches, condition);
  }
  return (negated ? mediaNot(matches) : matches) === true;
}

// True when the next token after the cursor is `(`, so `not (...)` is a condition.
function mediaConditionFollows(state: MediaParseState): boolean {
  let index = state.index;
  while (index < state.text.length) {
    if (!isMediaWhitespaceCode(state.text.charCodeAt(index))) break;
    index++;
  }
  return state.text[index] === "(";
}

// One `<media-query>`: a bare condition, or a media type with an optional condition.
// Invalid syntax is false; an unknown feature is "unknown", which never negates to true.
function evalQuery(source: string, snapshot: MediaSnapshot): boolean {
  const text = source.trim();
  if (text === "") return true;
  if (text[0] === "(") return parseMediaConditionText(text, snapshot, 0) === true;
  const state: MediaParseState = { text, snapshot, index: 0, depth: 0 };
  skipMediaWhitespace(state);
  const lead = readMediaWord(state);
  if (lead === null || (lead === "not" && mediaConditionFollows(state))) {
    return parseMediaConditionText(text, snapshot, 0) === true;
  }
  const modifier = lead === "not" || lead === "only";
  if (modifier) skipMediaWhitespace(state);
  const mediaType = modifier ? readMediaWord(state) : lead;
  if (mediaType === null) return false;
  return evalTypedQuery(state, evalMediaType(mediaType, snapshot), lead === "not");
}

function evalQueryList(queryList: string, snapshot: MediaSnapshot): boolean {
  for (const query of splitTopLevel(queryList, ",")) {
    if (evalQuery(query, snapshot)) return true;
  }
  return false;
}

/** Evaluates a media query list against the environment, as CSSOM-View's matchMedia does. */
function evaluateMediaQueryList(queryList: string, env: MediaEnvironment): boolean {
  if (queryList.length > MAX_MEDIA_QUERY_LENGTH) return false;
  return evalQueryList(queryList, snapshotMedia(env));
}

class MediaQueryListEvent extends KsEvent implements Idl.MediaQueryListEvent {
  readonly #media: string;
  readonly #matches: boolean;

  constructor(type: string, eventInitDict?: MediaQueryListEventInit | null) {
    super(type, eventInitDict);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to construct 'MediaQueryListEvent': 1 argument required, but only 0 present.",
      );
    }
    if (
      eventInitDict !== undefined &&
      eventInitDict !== null &&
      typeof eventInitDict !== "object" &&
      typeof eventInitDict !== "function"
    ) {
      throw new TypeError(
        "Failed to construct 'MediaQueryListEvent': The provided value is not of type 'MediaQueryListEventInit'.",
      );
    }
    const media = eventInitDict?.media;
    if (typeof media === "symbol") {
      throw new TypeError(
        "Failed to construct 'MediaQueryListEvent': The provided value cannot be converted to a string.",
      );
    }
    this.#media = media === undefined ? "" : String(media);
    this.#matches = Boolean(eventInitDict?.matches);
  }

  get media(): string {
    return this.#media;
  }

  get matches(): boolean {
    return this.#matches;
  }
}

class MediaQueryList extends KsEventTarget implements Idl.MediaQueryList {
  readonly #query: string;
  readonly #env: MediaEnvironment;
  #handler: Idl.EventHandler = null;
  #handlerWrapper: ((event: Idl.Event) => void) | null = null;

  constructor(token: symbol, query: string, env: MediaEnvironment) {
    super();
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    this.#query = query;
    this.#env = env;
  }

  get media(): string {
    return normalizeMediaQueryList(this.#query).join(", ");
  }

  get matches(): boolean {
    return evaluateMediaQueryList(this.#query, this.#env);
  }

  get onchange(): Idl.EventHandler {
    return this.#handler;
  }

  set onchange(value: Idl.EventHandler) {
    this.#setHandler(value);
  }

  addListener(callback: Idl.EventListener | null): void {
    if (callback === null || callback === undefined) return;
    if (typeof callback !== "function" && typeof callback !== "object") {
      throw new TypeError(
        "Failed to execute 'addListener' on 'MediaQueryList': callback is not an EventListener.",
      );
    }
    this.addEventListener("change", callback);
  }

  removeListener(callback: Idl.EventListener | null): void {
    if (callback === null || callback === undefined) return;
    this.removeEventListener("change", callback);
  }

  // The handler is a real listener added when first set, so it keeps its registration
  // order against addEventListener calls and replacing it never moves it.
  #setHandler(value: Idl.EventHandler): void {
    const wrapper = this.#handlerWrapper;
    if (typeof value !== "function") {
      this.#handler = null;
      if (!wrapper) return;
      this.#handlerWrapper = null;
      this.removeEventListener("change", wrapper);
      return;
    }
    this.#handler = value;
    if (wrapper) return;
    const added = (event: Idl.Event) => {
      this.#invokeHandler(event);
    };
    this.#handlerWrapper = added;
    this.addEventListener("change", added);
  }

  #invokeHandler(event: Idl.Event): void {
    const handler = this.#handler;
    if (typeof handler !== "function") return;
    const result: unknown = Reflect.apply(handler, this, [event]);
    if (result === false) event.preventDefault();
  }
}

interface MatchMediaController {
  matchMedia(query: string): MediaQueryList;
  notifyEnvironmentChange(): void;
}

interface TrackedMediaQuery {
  readonly ref: WeakRef<MediaQueryList>;
  matches: boolean;
}

/** Builds the `matchMedia` entry point and the live-list re-evaluation it needs. */
function createMatchMedia(env: MediaEnvironment): MatchMediaController {
  const tracked: TrackedMediaQuery[] = [];

  // Dead WeakRefs are dropped in place, so a page that calls matchMedia in a loop
  // cannot retain its abandoned lists.
  const prune = (): void => {
    let write = 0;
    for (let read = 0; read < tracked.length; read++) {
      const entry = tracked[read];
      if (entry.ref.deref() === undefined) continue;
      tracked[write] = entry;
      write++;
    }
    tracked.length = write;
  };

  return {
    matchMedia(query: string): MediaQueryList {
      const list = new MediaQueryList(INTERNAL_CONSTRUCT, String(query), env);
      if (tracked.length >= MAX_TRACKED_MEDIA_QUERIES) prune();
      tracked.push({ ref: new WeakRef(list), matches: list.matches });
      return list;
    },
    notifyEnvironmentChange(): void {
      prune();
      for (const entry of [...tracked]) {
        const list = entry.ref.deref();
        if (!list) continue;
        const nextMatches = list.matches;
        if (nextMatches === entry.matches) continue;
        entry.matches = nextMatches;
        dispatchTrustedOnKey(
          list,
          new MediaQueryListEvent("change", { media: list.media, matches: nextMatches }),
        );
      }
    },
  };
}

interface IndexedListSource {
  readonly length: () => number;
  readonly item: (index: number) => unknown;
}

// Canonical array indices only: "01" and "-1" are ordinary property names.
function arrayIndex(prop: PropertyKey): number | null {
  if (typeof prop !== "string") return null;
  const parsed = Number(prop);
  if (!Number.isInteger(parsed) || parsed < 0 || String(parsed) !== prop) return null;
  return parsed;
}

// The live indexed surface of CSSRuleList and StyleSheetList, read from the backing getter
// on every access so mutations are visible without copying.
function makeIndexedListProxy<T extends object>(target: T, source: IndexedListSource): T {
  return new Proxy(target, {
    get(listTarget, prop, receiver) {
      const index = arrayIndex(prop);
      if (index !== null) return index < source.length() ? source.item(index) : undefined;
      return Reflect.get(listTarget, prop, receiver);
    },
    has(listTarget, prop) {
      const index = arrayIndex(prop);
      if (index !== null) return index < source.length();
      return Reflect.has(listTarget, prop);
    },
    ownKeys(listTarget) {
      const keys: Array<string | symbol> = [];
      const count = source.length();
      for (let index = 0; index < count; index++) keys.push(String(index));
      for (const key of Reflect.ownKeys(listTarget)) keys.push(key);
      return keys;
    },
    getOwnPropertyDescriptor(listTarget, prop) {
      const index = arrayIndex(prop);
      if (index === null) return Reflect.getOwnPropertyDescriptor(listTarget, prop);
      if (index >= source.length()) return undefined;
      return {
        value: source.item(index),
        writable: false,
        enumerable: true,
        configurable: true,
      };
    },
    set(listTarget, prop, value, receiver) {
      if (arrayIndex(prop) !== null || prop === "length") return false;
      return Reflect.set(listTarget, prop, value, receiver);
    },
    defineProperty(listTarget, prop, descriptor) {
      if (arrayIndex(prop) !== null || prop === "length") return false;
      return Reflect.defineProperty(listTarget, prop, descriptor);
    },
    deleteProperty(listTarget, prop) {
      if (arrayIndex(prop) !== null || prop === "length") return false;
      return Reflect.deleteProperty(listTarget, prop);
    },
  });
}

interface RuleListState {
  readonly getRules: () => readonly Idl.CSSRule[];
}

const ruleListStates = new WeakMap<object, RuleListState>();

function ruleListStateOf(self: object): RuleListState {
  const state = ruleListStates.get(self);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

// A fixed array, or a getter for a list that changes (a sheet's live cssRules).
type ListSource<T extends object> = readonly T[] | (() => readonly T[]);

function listReaderOf<T extends object>(source: ListSource<T>): () => readonly T[] {
  return typeof source === "function" ? source : () => source;
}

// Both list interfaces are constructible here for the shim's own wiring; the
// global objects still reject `new CSSRuleList()` with no argument, which is
// what the IDL requires of a page.
class CSSRuleList implements Idl.CSSRuleList {
  readonly [index: number]: Idl.CSSRule | null;

  constructor(source: ListSource<Idl.CSSRule> | symbol, getRules?: () => readonly Idl.CSSRule[]) {
    if (arguments.length === 0) throw new TypeError("Illegal constructor");
    let read: () => readonly Idl.CSSRule[];
    if (typeof source === "symbol") {
      if (source !== INTERNAL_CONSTRUCT || typeof getRules !== "function") {
        throw new TypeError("Illegal constructor");
      }
      read = getRules;
    } else {
      read = listReaderOf(source);
    }
    const state: RuleListState = { getRules: read };
    ruleListStates.set(this, state);
    const proxy = makeIndexedListProxy(this, {
      length: () => read().length,
      item: (index: number) => read()[index],
    });
    ruleListStates.set(proxy, state);
    return proxy;
  }

  get length(): number {
    return ruleListStateOf(this).getRules().length;
  }

  item(index: number): Idl.CSSRule | null {
    const rules = ruleListStateOf(this).getRules();
    const position = Number(index) >>> 0;
    return position < rules.length ? rules[position] : null;
  }

  *[Symbol.iterator](): IterableIterator<Idl.CSSRule> {
    const rules = ruleListStateOf(this).getRules();
    for (let index = 0; index < rules.length; index++) yield rules[index];
  }
}

/** Builds a CSSRuleList over a live rule getter. */
function createCSSRuleList(getRules: () => readonly Idl.CSSRule[]): CSSRuleList {
  return new CSSRuleList(INTERNAL_CONSTRUCT, getRules);
}

interface SheetListState {
  readonly getSheets: () => readonly Idl.CSSStyleSheet[];
}

const sheetListStates = new WeakMap<object, SheetListState>();

function sheetListStateOf(self: object): SheetListState {
  const state = sheetListStates.get(self);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

class StyleSheetList implements Idl.StyleSheetList {
  readonly [index: number]: Idl.CSSStyleSheet | null;

  constructor(
    source: ListSource<Idl.CSSStyleSheet> | symbol,
    getSheets?: () => readonly Idl.CSSStyleSheet[],
  ) {
    if (arguments.length === 0) throw new TypeError("Illegal constructor");
    let read: () => readonly Idl.CSSStyleSheet[];
    if (typeof source === "symbol") {
      if (source !== INTERNAL_CONSTRUCT || typeof getSheets !== "function") {
        throw new TypeError("Illegal constructor");
      }
      read = getSheets;
    } else {
      read = listReaderOf(source);
    }
    const state: SheetListState = { getSheets: read };
    sheetListStates.set(this, state);
    const proxy = makeIndexedListProxy(this, {
      length: () => read().length,
      item: (index: number) => read()[index],
    });
    sheetListStates.set(proxy, state);
    return proxy;
  }

  get length(): number {
    return sheetListStateOf(this).getSheets().length;
  }

  item(index: number): Idl.CSSStyleSheet | null {
    const sheets = sheetListStateOf(this).getSheets();
    const position = Number(index) >>> 0;
    return position < sheets.length ? sheets[position] : null;
  }

  *[Symbol.iterator](): IterableIterator<Idl.CSSStyleSheet> {
    const sheets = sheetListStateOf(this).getSheets();
    for (let index = 0; index < sheets.length; index++) yield sheets[index];
  }
}

/** Builds a StyleSheetList over a live stylesheet getter. */
function createStyleSheetList(getSheets: () => readonly Idl.CSSStyleSheet[]): StyleSheetList {
  return new StyleSheetList(INTERNAL_CONSTRUCT, getSheets);
}

// The declaration interfaces install their attributes on the prototype; the instances come
// from makeStyleDeclaration, whose proxy target already carries CSSStyleDeclarationCls's
// prototype, so the CSS property names keep routing to the handler.
function defineDelegatingAccessor(proto: object, jsName: string, cssName: string): void {
  Object.defineProperty(proto, jsName, {
    configurable: true,
    enumerable: true,
    get(this: CSSStyleDeclarationCls): string {
      return this.getPropertyValue(cssName);
    },
    set(this: CSSStyleDeclarationCls, value: string): void {
      this.setProperty(cssName, String(value));
    },
  });
}

class CSSStyleProperties extends CSSStyleDeclarationCls implements Idl.CSSStyleProperties {
  declare cssFloat: string;

  constructor() {
    // CSSStyleDeclarationCls's constructor throws Illegal constructor, so neither can be newed.
    super();
  }
}

defineDelegatingAccessor(CSSStyleProperties.prototype, "cssFloat", "float");

class CSSPageDescriptors extends CSSStyleDeclarationCls implements Idl.CSSPageDescriptors {
  declare margin: string;
  declare marginTop: string;
  declare marginRight: string;
  declare marginBottom: string;
  declare marginLeft: string;
  declare "margin-top": string;
  declare "margin-right": string;
  declare "margin-bottom": string;
  declare "margin-left": string;
  declare size: string;
  declare pageOrientation: string;
  declare "page-orientation": string;
  declare marks: string;
  declare bleed: string;

  constructor() {
    // CSSStyleDeclarationCls's constructor throws Illegal constructor, so neither can be newed.
    super();
  }
}

const PAGE_DESCRIPTOR_MAP: ReadonlyArray<readonly [string, string]> = [
  ["margin", "margin"],
  ["marginTop", "margin-top"],
  ["marginRight", "margin-right"],
  ["marginBottom", "margin-bottom"],
  ["marginLeft", "margin-left"],
  ["margin-top", "margin-top"],
  ["margin-right", "margin-right"],
  ["margin-bottom", "margin-bottom"],
  ["margin-left", "margin-left"],
  ["size", "size"],
  ["pageOrientation", "page-orientation"],
  ["page-orientation", "page-orientation"],
  ["marks", "marks"],
  ["bleed", "bleed"],
];

for (const [jsName, cssName] of PAGE_DESCRIPTOR_MAP) {
  defineDelegatingAccessor(CSSPageDescriptors.prototype, jsName, cssName);
}

finalizeInterface(
  MediaQueryListEvent,
  idlInterfaceMeta("MediaQueryListEvent", { parent: KsEvent, brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  MediaQueryList,
  idlInterfaceMeta("MediaQueryList", { parent: KsEventTarget, brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  CSSRuleList,
  idlInterfaceMeta("CSSRuleList", { brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  StyleSheetList,
  idlInterfaceMeta("StyleSheetList", { brandOps: true, brandAttrs: true }),
);
finalizeInterface(
  CSSStyleProperties,
  idlInterfaceMeta("CSSStyleProperties", {
    parent: CSSStyleDeclarationCls,
    brandOps: true,
    brandAttrs: true,
  }),
);
finalizeInterface(
  CSSPageDescriptors,
  idlInterfaceMeta("CSSPageDescriptors", {
    parent: CSSStyleDeclarationCls,
    brandOps: true,
    brandAttrs: true,
  }),
);

const MEDIA_QUERY_CSSOM_INTERFACES = {
  MediaQueryList,
  MediaQueryListEvent,
  CSSRuleList,
  StyleSheetList,
  CSSStyleProperties,
  CSSPageDescriptors,
} as const;

export {
  MediaQueryList,
  MediaQueryListEvent,
  CSSRuleList,
  StyleSheetList,
  CSSStyleProperties,
  CSSPageDescriptors,
  evaluateMediaQueryList,
  createMatchMedia,
  createCSSRuleList,
  createStyleSheetList,
  MEDIA_QUERY_CSSOM_INTERFACES,
};
export type { MediaEnvironment, MediaQueryListEventInit, MatchMediaController };
