// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// MediaQueryList, MediaQueryListEvent, the media query evaluator over the parsed
// form, and the matchMedia change tracking.

import type * as Idl from "./idl/types.generated.js";
import {
  conditionAnd,
  conditionNot,
  conditionOr,
  lookupTable,
  parseMediaQueryList,
  serializeParsedMediaQuery,
  type ComparisonOperator,
  type CssConditionResult,
  type MediaBound,
  isFeature,
  type MediaCondition,
  type MediaFeature,
  type ParsedMediaQuery,
} from "./cssom-rules.js";
import { CSSRuleList, StyleSheetList } from "./cssom-modern-rules.js";
import { dispatchTrustedOnKey } from "./events/dispatch.js";
import { KsEvent } from "./events/event.js";
import { KsEventTarget } from "./node-base.js";
import { CSSPageDescriptors, CSSStyleProperties } from "./style-declaration.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

// The token that lets the module build the interfaces WebIDL marks non-constructible.
const INTERNAL_CONSTRUCT = Symbol("kitesurfMediaQueryCssomInternalConstruct");

const MEDIA_QUERY_DPI_PER_DPPX = 96;
const MEDIA_QUERY_DPCM_PER_DPPX = 37.7953;
// Ratios compare as floating point (1024/768 vs 4/3), so equality needs a tolerance.
const MEDIA_QUERY_RATIO_EPSILON = 1e-9;
const MAX_MEDIA_QUERY_LENGTH = 8192;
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
  /^(-?\d+(?:\.\d+)?(?:e[+-]?\d+)?)\s*(px|em|rem|vw|vh|vmin|vmax|cm|mm|q|in|pt|pc|ch|ex|%)?$/i;

// Absolute and font-relative units, as pixels per unit. Each keeps the arithmetic
// order of its definition, so equality comparisons round the same way.
const CSS_PX_PER_UNIT: Readonly<Record<string, (value: number) => number>> = {
  px: (value) => value,
  em: (value) => value * 16,
  rem: (value) => value * 16,
  in: (value) => value * 96,
  cm: (value) => (value / 2.54) * 96,
  mm: (value) => (value / 25.4) * 96,
  q: (value) => (value / 101.6) * 96,
  pt: (value) => (value / 72) * 96,
  pc: (value) => value * 16,
  ch: (value) => value * 8,
  ex: (value) => value * 8,
};

// Viewport-relative units are a percentage of the named viewport extent.
const VIEWPORT_EXTENT: Readonly<Record<string, (snapshot: MediaSnapshot) => number>> = {
  vw: (snapshot) => snapshot.width,
  "%": (snapshot) => snapshot.width,
  vh: (snapshot) => snapshot.height,
  vmin: (snapshot) => Math.min(snapshot.width, snapshot.height),
  vmax: (snapshot) => Math.max(snapshot.width, snapshot.height),
};

function parseLength(valueText: string, snapshot: MediaSnapshot): number {
  const match = MEDIA_QUERY_LENGTH.exec(valueText);
  if (!match) return NaN;
  const numericValue = parseFloat(match[1]);
  const unitText = match[2];
  // A media query length needs a unit, so only zero may be written without one.
  if (unitText === undefined && numericValue !== 0) return NaN;
  const unit = (unitText ?? "px").toLowerCase();
  const absolute = lookupTable(CSS_PX_PER_UNIT, unit);
  if (absolute) return absolute(numericValue);
  const extent = lookupTable(VIEWPORT_EXTENT, unit);
  return extent ? (numericValue / 100) * extent(snapshot) : NaN;
}

const MEDIA_QUERY_RESOLUTION = /^(\d+(?:\.\d+)?)\s*(dpi|dppx|dpcm|x)$/i;

function parseResolution(valueText: string): number {
  const match = MEDIA_QUERY_RESOLUTION.exec(valueText);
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
  const match = /^(\d+(?:\.\d+)?)\s*(?:\/\s*(\d+(?:\.\d+)?))?$/.exec(valueText);
  if (!match) return NaN;
  const numerator = parseFloat(match[1]);
  const denominator = match[2] === undefined ? 1 : parseFloat(match[2]);
  if (!(denominator > 0) || numerator < 0) return NaN;
  return numerator / denominator;
}

// A bare number, as WebKit's pixel-ratio features take.
function parseNumber(valueText: string): number {
  return /^\d+(?:\.\d+)?$/.test(valueText) ? parseFloat(valueText) : NaN;
}

// A comparison operator and its test; `=` allows for floating-point ratio rounding.
const COMPARATORS: Readonly<Record<string, (left: number, right: number) => boolean>> = {
  "<": (left, right) => left < right,
  "<=": (left, right) => left <= right,
  ">": (left, right) => left > right,
  ">=": (left, right) => left >= right,
  "=": (left, right) => Math.abs(left - right) <= MEDIA_QUERY_RATIO_EPSILON,
};

function finiteOrNull(value: number): number | null {
  return Number.isNaN(value) ? null : value;
}

// A measured media feature: what the environment reports for it, and how a
// requested value of that feature is written.
interface NumericFeature {
  readonly actual: (snapshot: MediaSnapshot) => number | null;
  readonly parse: (text: string, snapshot: MediaSnapshot) => number;
  readonly epsilon?: number;
}

function viewportRatio(snapshot: MediaSnapshot): number | null {
  return snapshot.height > 0 ? snapshot.width / snapshot.height : null;
}

const RATIO_FEATURE: NumericFeature = {
  actual: viewportRatio,
  parse: parseRatio,
  epsilon: MEDIA_QUERY_RATIO_EPSILON,
};

const COLOR_FEATURE: NumericFeature = {
  actual: (snapshot) => snapshot.colorBits,
  parse: (text) => parseInt(text, 10),
};

const NUMERIC_FEATURES: Readonly<Record<string, NumericFeature>> = {
  width: { actual: (snapshot) => snapshot.width, parse: parseLength },
  height: { actual: (snapshot) => snapshot.height, parse: parseLength },
  "device-width": { actual: (snapshot) => snapshot.width, parse: parseLength },
  "device-height": { actual: (snapshot) => snapshot.height, parse: parseLength },
  "aspect-ratio": RATIO_FEATURE,
  "device-aspect-ratio": RATIO_FEATURE,
  resolution: { actual: (snapshot) => snapshot.dpr, parse: (text) => parseResolution(text) },
  color: COLOR_FEATURE,
  monochrome: { actual: () => 0, parse: (text) => parseInt(text, 10) },
  "device-pixel-ratio": { actual: (snapshot) => snapshot.dpr, parse: (text) => parseNumber(text) },
};

// WebKit's prefixed pixel-ratio features compare the device pixel ratio; the min and
// max variants carry their prefix inside the name.
const PIXEL_RATIO_ALIASES: Readonly<Record<string, string>> = {
  "-webkit-device-pixel-ratio": "device-pixel-ratio",
  "-webkit-min-device-pixel-ratio": "min-device-pixel-ratio",
  "-webkit-max-device-pixel-ratio": "max-device-pixel-ratio",
};

function canonicalFeatureName(name: string): string {
  return lookupTable(PIXEL_RATIO_ALIASES, name) ?? name;
}

// A keyword media feature: the values it accepts and what the environment reports.
interface KeywordFeature {
  readonly values: readonly string[];
  readonly actual: (snapshot: MediaSnapshot) => string;
}

// Keyword features, with the values each accepts and what the environment reports. A
// feature whose value never changes ignores the snapshot in `actual`.
const KEYWORD_FEATURES: Readonly<Record<string, KeywordFeature>> = {
  "prefers-color-scheme": {
    values: ["light", "dark"],
    actual: (snapshot) => snapshot.colorScheme,
  },
  "prefers-reduced-motion": {
    values: ["no-preference", "reduce"],
    actual: (snapshot) => snapshot.reducedMotion,
  },
  "prefers-contrast": {
    values: ["no-preference", "more", "less"],
    actual: (snapshot) => snapshot.contrast,
  },
  hover: { values: ["none", "hover"], actual: (snapshot) => snapshot.hover },
  "any-hover": { values: ["none", "hover"], actual: (snapshot) => snapshot.hover },
  pointer: { values: ["none", "coarse", "fine"], actual: (snapshot) => snapshot.pointer },
  "any-pointer": { values: ["none", "coarse", "fine"], actual: (snapshot) => snapshot.pointer },
  "display-mode": {
    values: ["browser", "fullscreen", "standalone", "minimal-ui", "picture-in-picture"],
    actual: (snapshot) => snapshot.displayMode,
  },
  "forced-colors": {
    values: ["none", "active"],
    actual: (snapshot) => snapshot.forcedColors,
  },
  update: { values: ["none", "slow", "fast"], actual: () => "fast" },
  scripting: { values: ["none", "initial-only", "enabled"], actual: () => "enabled" },
  "overflow-block": {
    values: ["none", "scroll", "optional-paged", "paged"],
    actual: () => "scroll",
  },
  "overflow-inline": { values: ["none", "scroll"], actual: () => "scroll" },
  "color-gamut": { values: ["srgb", "p3", "rec2020"], actual: () => "srgb" },
  "inverted-colors": { values: ["none", "inverted"], actual: () => "none" },
  "prefers-reduced-transparency": {
    values: ["no-preference", "reduce"],
    actual: () => "no-preference",
  },
};

// Boolean forms that no table above can derive.
const BOOLEAN_FEATURES: Readonly<Record<string, (snapshot: MediaSnapshot) => boolean>> = {
  orientation: () => true,
};

function compareFeature(name: string, actual: number, requested: number, epsilon: number): boolean {
  if (name.startsWith("min-")) return actual >= requested - epsilon;
  if (name.startsWith("max-")) return actual <= requested + epsilon;
  return Math.abs(actual - requested) <= epsilon;
}

// A media feature written without a value, such as `(width)` or `(hover)`. A numeric
// feature is true when its value is not zero; a keyword feature is true unless its
// value is `none` or `no-preference`.
function evalBooleanFeature(name: string, snapshot: MediaSnapshot): boolean | null {
  const numeric = lookupTable(NUMERIC_FEATURES, canonicalFeatureName(name));
  if (numeric) {
    const value = numeric.actual(snapshot);
    return value === null ? null : value !== 0;
  }
  const keyword = lookupTable(KEYWORD_FEATURES, name);
  if (keyword) {
    const value = keyword.actual(snapshot);
    return value !== "none" && value !== "no-preference";
  }
  const boolean = lookupTable(BOOLEAN_FEATURES, name);
  return boolean ? boolean(snapshot) : null;
}

// The measured and requested values of one comparison, or null when the feature has
// no number for either side.
function rangeValues(
  name: string,
  text: string,
  snapshot: MediaSnapshot,
): { actual: number; bound: number } | null {
  const feature = lookupTable(NUMERIC_FEATURES, canonicalFeatureName(name));
  if (feature === undefined) return null;
  const actual = feature.actual(snapshot);
  const bound = finiteOrNull(feature.parse(text, snapshot));
  return actual === null || bound === null ? null : { actual, bound };
}

// `name <operator> value`, with the value written first in the query if the parser
// had to flip it.
function evalSingleRange(
  name: string,
  operator: ComparisonOperator,
  value: string,
  snapshot: MediaSnapshot,
): boolean | null {
  const compare = lookupTable(COMPARATORS, operator);
  const values = rangeValues(name, value, snapshot);
  if (compare === undefined || values === null) return null;
  return compare(values.actual, values.bound);
}

// `lower <operator> name <operator> upper`, both operators pointing the same way.
function evalDoubleRange(
  name: string,
  lower: MediaBound,
  upper: MediaBound,
  snapshot: MediaSnapshot,
): boolean | null {
  const lowerCompare = lookupTable(COMPARATORS, lower.operator);
  const upperCompare = lookupTable(COMPARATORS, upper.operator);
  const lowerValues = rangeValues(name, lower.value, snapshot);
  const upperValues = rangeValues(name, upper.value, snapshot);
  if (lowerCompare === undefined || upperCompare === undefined) return null;
  if (lowerValues === null || upperValues === null) return null;
  return (
    lowerCompare(lowerValues.bound, lowerValues.actual) &&
    upperCompare(upperValues.actual, upperValues.bound)
  );
}

// `null` means the feature is unknown or its value is invalid, which Media Queries 4
// propagates as "unknown" instead of "false".
function evalNamedFeature(name: string, value: string, snapshot: MediaSnapshot): boolean | null {
  const canonical = canonicalFeatureName(name);
  const rangePrefix = canonical.startsWith("min-") || canonical.startsWith("max-") ? 4 : 0;
  const numeric = lookupTable(NUMERIC_FEATURES, canonical.slice(rangePrefix));
  if (numeric) {
    const actual = numeric.actual(snapshot);
    const requested = numeric.parse(value, snapshot);
    if (actual === null || Number.isNaN(requested)) return null;
    return compareFeature(canonical, actual, requested, numeric.epsilon ?? 0);
  }
  if (canonical === "orientation") {
    if (value === "portrait") return snapshot.height >= snapshot.width;
    if (value === "landscape") return snapshot.height < snapshot.width;
    return null;
  }
  const keyword = lookupTable(KEYWORD_FEATURES, canonical);
  if (keyword === undefined) return null;
  // A value the feature does not accept is invalid, which propagates as "unknown".
  return keyword.values.includes(value) ? value === keyword.actual(snapshot) : null;
}

function evalFeature(feature: MediaFeature, snapshot: MediaSnapshot): CssConditionResult {
  if (feature.kind === "named") {
    const result =
      feature.value === null
        ? evalBooleanFeature(feature.name, snapshot)
        : evalNamedFeature(feature.name, feature.value, snapshot);
    return result ?? "unknown";
  }
  if (feature.kind === "single") {
    return evalSingleRange(feature.name, feature.operator, feature.value, snapshot) ?? "unknown";
  }
  if (feature.kind === "double") {
    return evalDoubleRange(feature.name, feature.lower, feature.upper, snapshot) ?? "unknown";
  }
  return "unknown";
}

function evalMediaType(mediaType: string, snapshot: MediaSnapshot): boolean {
  if (mediaType === "all") return true;
  return mediaType === snapshot.mediaType;
}

function evaluateCondition(condition: MediaCondition, snapshot: MediaSnapshot): CssConditionResult {
  if (isFeature(condition)) return evalFeature(condition, snapshot);
  if (condition.kind === "not") return conditionNot(evaluateCondition(condition.operand, snapshot));
  let result: CssConditionResult = condition.kind === "and";
  for (const operand of condition.operands) {
    const value = evaluateCondition(operand, snapshot);
    result = condition.kind === "and" ? conditionAnd(result, value) : conditionOr(result, value);
  }
  return result;
}

// Invalid syntax is false; an unknown feature is "unknown", which never negates to true.
function evaluateQuery(query: ParsedMediaQuery | null, snapshot: MediaSnapshot): boolean {
  if (query === null) return false;
  if (query.mediaType === null) {
    return query.condition !== null && evaluateCondition(query.condition, snapshot) === true;
  }
  let matches: CssConditionResult = evalMediaType(query.mediaType, snapshot);
  if (query.condition !== null) {
    matches = conditionAnd(matches, evaluateCondition(query.condition, snapshot));
  }
  return (query.modifier === "not" ? conditionNot(matches) : matches) === true;
}

function evaluateParsedQueryList(
  queries: ReadonlyArray<ParsedMediaQuery | null>,
  env: MediaEnvironment,
): boolean {
  // An empty query list matches everything, as CSSOM-View's matchMedia does.
  if (queries.length === 0) return true;
  const snapshot = snapshotMedia(env);
  for (const query of queries) {
    if (evaluateQuery(query, snapshot)) return true;
  }
  return false;
}

/** Evaluates a media query list against the environment, as CSSOM-View's matchMedia does. */
function evaluateMediaQueryList(queryList: string, env: MediaEnvironment): boolean {
  if (queryList.length > MAX_MEDIA_QUERY_LENGTH) return false;
  return evaluateParsedQueryList(parseMediaQueryList(queryList), env);
}

class MediaQueryListEvent extends KsEvent implements Idl.MediaQueryListEvent {
  readonly #media: string;
  readonly #matches: boolean;

  constructor(type: string, eventInitDict?: Idl.MediaQueryListEventInit | null) {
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
  readonly #queries: ReadonlyArray<ParsedMediaQuery | null> | null;
  readonly #media: string;
  readonly #env: MediaEnvironment;
  #handler: Idl.EventHandler = null;
  #handlerWrapper: ((event: Idl.Event) => void) | null = null;

  constructor(token: symbol, query: string, env: MediaEnvironment) {
    super();
    if (token !== INTERNAL_CONSTRUCT) throw new TypeError("Illegal constructor");
    // Over the cap the query is not parsed at all: it serializes as `not all` and never
    // matches, so a page cannot make matchMedia do unbounded work.
    this.#queries = query.length > MAX_MEDIA_QUERY_LENGTH ? null : parseMediaQueryList(query);
    this.#media =
      this.#queries === null ? "not all" : this.#queries.map(serializeParsedMediaQuery).join(", ");
    this.#env = env;
  }

  get media(): string {
    return this.#media;
  }

  get matches(): boolean {
    return this.#queries !== null && evaluateParsedQueryList(this.#queries, this.#env);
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
    this.#handler = typeof value === "function" ? value : null;
    if (this.#handler === null) {
      this.#handlerWrapper = null;
      if (wrapper) this.removeEventListener("change", wrapper);
      return;
    }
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
  let tracked: TrackedMediaQuery[] = [];

  // Dead WeakRefs are dropped, so a page that calls matchMedia in a loop cannot retain
  // its abandoned lists.
  const prune = (): void => {
    tracked = tracked.filter((entry) => entry.ref.deref() !== undefined);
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

for (const [name, ctor, parent] of [
  ["MediaQueryListEvent", MediaQueryListEvent, KsEvent],
  ["MediaQueryList", MediaQueryList, KsEventTarget],
] as const) {
  finalizeInterface(ctor, idlInterfaceMeta(name, { parent, brandOps: true, brandAttrs: true }));
}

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
  evaluateMediaQueryList,
  createMatchMedia,
  MEDIA_QUERY_CSSOM_INTERFACES,
};
export type { MediaEnvironment, MatchMediaController };
