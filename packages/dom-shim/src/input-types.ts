// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses, sanitizes, serializes, and steps numeric and date/time input values.

import { dom } from "./state.js";
import {
  MS_PER_DAY,
  MS_PER_HOUR,
  MS_PER_MINUTE,
  MS_PER_SECOND,
  MS_PER_WEEK,
  STEP_ALIGNMENT_EPSILON,
} from "./constants.js";

export type SteppableType =
  | "number"
  | "range"
  | "date"
  | "month"
  | "week"
  | "time"
  | "datetime-local";

const MONTH_VALUE_EPOCH_YEAR = 1970;

export function stepDefault(type: string): number {
  switch (type) {
    case "date":
      return MS_PER_DAY;
    case "month":
      return 1;
    case "week":
      return MS_PER_WEEK;
    case "time":
      return MS_PER_MINUTE;
    case "datetime-local":
      return MS_PER_MINUTE;
    case "number":
    case "range":
    default:
      return 1;
  }
}

export function stepScale(type: string): number {
  switch (type) {
    case "date":
      return MS_PER_DAY;
    case "week":
      return MS_PER_WEEK;
    case "time":
      return MS_PER_SECOND;
    case "datetime-local":
      return MS_PER_SECOND;
    case "month":
    case "number":
    case "range":
    default:
      return 1;
  }
}

export function stepBaseDefault(type: string): number {
  if (type === "week") return -3 * MS_PER_DAY;
  return 0;
}

export function isSteppable(type: string): type is SteppableType {
  return (
    type === "number" ||
    type === "range" ||
    type === "date" ||
    type === "month" ||
    type === "week" ||
    type === "time" ||
    type === "datetime-local"
  );
}

export function acceptsValueAsDate(type: string): boolean {
  return type === "date" || type === "month" || type === "week" || type === "time";
}

const RX_DATE = /^(\d{4,})-(\d{2})-(\d{2})$/;
const RX_MONTH = /^(\d{4,})-(\d{2})$/;
const RX_WEEK = /^(\d{4,})-W(\d{2})$/;
const RX_TIME = /^(\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?$/;
const RX_DATETIME_LOCAL =
  /^(\d{4,})-(\d{2})-(\d{2})[T ](\d{2}):(\d{2})(?::(\d{2})(?:\.(\d{1,3}))?)?$/;
const RX_NUMBER = /^-?(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?$/;

function utcMs(y: number, mo0: number, d: number, h = 0, mi = 0, s = 0, ms = 0): number {
  const dt = new Date(0);
  dt.setUTCFullYear(y, mo0, d);
  dt.setUTCHours(h, mi, s, ms);
  return dt.getTime();
}
function daysInMonth(year: number, month1: number): number {
  return new Date(utcMs(year, month1, 0)).getUTCDate();
}

function isValidYMD(y: number, m: number, d: number): boolean {
  if (y < 1) return false;
  if (m < 1 || m > 12) return false;
  if (d < 1 || d > daysInMonth(y, m)) return false;
  return true;
}

export function parseDate(value: string): number | null {
  const m = RX_DATE.exec(value);
  if (!m) return null;
  const y = +(m[1] ?? 0),
    mo = +(m[2] ?? 0),
    d = +(m[3] ?? 0);
  if ((m[1] ?? "").length < 4 || !isValidYMD(y, mo, d)) return null;
  return utcMs(y, mo - 1, d);
}

export function parseMonth(value: string): number | null {
  const m = RX_MONTH.exec(value);
  if (!m) return null;
  const y = +(m[1] ?? 0),
    mo = +(m[2] ?? 0);
  if ((m[1] ?? "").length < 4 || y < 1 || mo < 1 || mo > 12) return null;
  return (y - MONTH_VALUE_EPOCH_YEAR) * 12 + (mo - 1);
}

function weeksInISOYear(year: number): number {
  const jan1 = new Date(utcMs(year, 0, 1)).getUTCDay();
  const isLeap = (year % 4 === 0 && year % 100 !== 0) || year % 400 === 0;
  if (jan1 === 4 || (isLeap && jan1 === 3)) return 53;
  return 52;
}

function isoWeekMondayUTC(year: number, week: number): number {
  const jan4 = utcMs(year, 0, 4);
  const jan4Day = new Date(jan4).getUTCDay();
  const isoDay = jan4Day === 0 ? 7 : jan4Day;
  const week1Monday = jan4 - (isoDay - 1) * MS_PER_DAY;
  return week1Monday + (week - 1) * MS_PER_WEEK;
}

export function parseWeek(value: string): number | null {
  const m = RX_WEEK.exec(value);
  if (!m) return null;
  const y = +(m[1] ?? 0),
    w = +(m[2] ?? 0);
  if ((m[1] ?? "").length < 4 || y < 1) return null;
  if (w < 1 || w > weeksInISOYear(y)) return null;
  return isoWeekMondayUTC(y, w);
}

export function parseTime(value: string): number | null {
  const m = RX_TIME.exec(value);
  if (!m) return null;
  const h = +(m[1] ?? 0),
    mi = +(m[2] ?? 0),
    s = m[3] ? +(m[3] ?? 0) : 0;
  const ms = m[4] ? +(m[4] ?? 0).padEnd(3, "0") : 0;
  if (h > 23 || mi > 59 || s > 59) return null;
  return h * MS_PER_HOUR + mi * MS_PER_MINUTE + s * MS_PER_SECOND + ms;
}

export function parseDateTimeLocal(value: string): number | null {
  const m = RX_DATETIME_LOCAL.exec(value);
  if (!m) return null;
  const y = +(m[1] ?? 0),
    mo = +(m[2] ?? 0),
    d = +(m[3] ?? 0),
    h = +(m[4] ?? 0),
    mi = +(m[5] ?? 0);
  const s = m[6] ? +(m[6] ?? 0) : 0;
  const ms = m[7] ? +(m[7] ?? 0).padEnd(3, "0") : 0;
  if ((m[1] ?? "").length < 4 || !isValidYMD(y, mo, d)) return null;
  if (h > 23 || mi > 59 || s > 59) return null;
  return utcMs(y, mo - 1, d, h, mi, s, ms);
}

export function parseNumber(value: string): number | null {
  if (!RX_NUMBER.test(value)) return null;
  const n = +value;
  return Number.isFinite(n) ? n : null;
}

export function parseByType(type: string, value: string): number | null {
  if (value === "") return null;
  switch (type) {
    case "date":
      return parseDate(value);
    case "month":
      return parseMonth(value);
    case "week":
      return parseWeek(value);
    case "time":
      return parseTime(value);
    case "datetime-local":
      return parseDateTimeLocal(value);
    case "number":
    case "range":
      return parseNumber(value);
    default:
      return null;
  }
}

function pad(n: number, w: number): string {
  const s = String(Math.abs(Math.trunc(n)));
  return (n < 0 ? "-" : "") + (s.length >= w ? s : "0".repeat(w - s.length) + s);
}

// HTML §2.4.5.5 wants the shortest possible string, so trailing fractional zeros go:
// .100 becomes .1, .010 becomes .01, and .000 is omitted entirely.
function formatFraction(frac: number): string {
  return pad(frac, 3).replace(/0+$/, "");
}

function ymdFromMs(ms: number): [number, number, number] {
  const d = new Date(ms);
  return [d.getUTCFullYear(), d.getUTCMonth() + 1, d.getUTCDate()];
}

export function serializeDate(ms: number): string {
  const [y, m, d] = ymdFromMs(Math.floor(ms / MS_PER_DAY) * MS_PER_DAY);
  return `${pad(y, 4)}-${pad(m, 2)}-${pad(d, 2)}`;
}

export function serializeMonth(nMonths: number): string {
  const total = Math.floor(nMonths);
  const y = MONTH_VALUE_EPOCH_YEAR + Math.floor(total / 12);
  const m = (((total % 12) + 12) % 12) + 1;
  return `${pad(y, 4)}-${pad(m, 2)}`;
}

export function serializeWeek(ms: number): string {
  const d = new Date(ms);
  const day = d.getUTCDay() || 7;
  const thursday = new Date(d);
  thursday.setUTCDate(d.getUTCDate() + (4 - day));
  const y = thursday.getUTCFullYear();
  const yStart = utcMs(y, 0, 4);
  const yStartDay = new Date(yStart).getUTCDay() || 7;
  const week1Monday = yStart - (yStartDay - 1) * MS_PER_DAY;
  const w = Math.round((thursday.getTime() - week1Monday) / MS_PER_WEEK) + 1;
  return `${pad(y, 4)}-W${pad(w, 2)}`;
}

export function serializeTime(ms: number): string {
  if (!Number.isFinite(ms)) return "";
  const norm = ((ms % MS_PER_DAY) + MS_PER_DAY) % MS_PER_DAY;
  const h = Math.floor(norm / MS_PER_HOUR);
  const mi = Math.floor((norm % MS_PER_HOUR) / MS_PER_MINUTE);
  const s = Math.floor((norm % MS_PER_MINUTE) / MS_PER_SECOND);
  const frac = norm % MS_PER_SECOND;
  let out = `${pad(h, 2)}:${pad(mi, 2)}`;
  if (s || frac) out += `:${pad(s, 2)}`;
  if (frac) out += `.${formatFraction(frac)}`;
  return out;
}

export function serializeDateTimeLocal(ms: number): string {
  const d = new Date(ms);
  const y = d.getUTCFullYear();
  const mo = d.getUTCMonth() + 1;
  const day = d.getUTCDate();
  const h = d.getUTCHours();
  const mi = d.getUTCMinutes();
  const s = d.getUTCSeconds();
  const frac = d.getUTCMilliseconds();
  let out = `${pad(y, 4)}-${pad(mo, 2)}-${pad(day, 2)}T${pad(h, 2)}:${pad(mi, 2)}`;
  if (s || frac) out += `:${pad(s, 2)}`;
  // The normalized form is the shortest string, so the fraction drops trailing zeros (".5").
  if (frac) out += `.${pad(frac, 3).replace(/0+$/, "")}`;
  return out;
}

export function serializeNumber(n: number): string {
  return String(n);
}

export function serializeByType(type: string, n: number): string {
  switch (type) {
    case "date":
      return serializeDate(n);
    case "month":
      return serializeMonth(n);
    case "week":
      return serializeWeek(n);
    case "time":
      return serializeTime(n);
    case "datetime-local":
      return serializeDateTimeLocal(n);
    case "number":
    case "range":
      return serializeNumber(n);
    default:
      return String(n);
  }
}

export function valueAsDateFromString(type: string, value: string): Date | null {
  if (!acceptsValueAsDate(type)) return null;
  const n = parseByType(type, value);
  if (n == null) return null;
  if (type === "month") return new Date(utcMs(MONTH_VALUE_EPOCH_YEAR, n, 1));
  return new Date(n);
}

export function valueAsDateToString(type: string, d: Date | null): string | null {
  if (!acceptsValueAsDate(type)) return null;
  if (d === null) return "";
  if (!(d instanceof Date) || isNaN(d.getTime())) return "";
  const out =
    type === "month"
      ? serializeMonth((d.getUTCFullYear() - MONTH_VALUE_EPOCH_YEAR) * 12 + d.getUTCMonth())
      : serializeByType(type, d.getTime());
  return parseByType(type, out) == null ? "" : out;
}

export function resolvedStep(type: string, stepAttr: string | null): number | null {
  if (stepAttr !== null && stepAttr.toLowerCase() === "any") return null;
  if (stepAttr == null || stepAttr === "") return stepDefault(type);
  const n = +stepAttr;
  if (!Number.isFinite(n) || n <= 0) return stepDefault(type);
  return n * stepScale(type);
}

// A non-empty content attribute parsed as this type's number, or null.
export function attrNumber(type: string, attr: string | null | undefined): number | null {
  if (attr == null || attr === "") return null;
  return parseByType(type, attr);
}

export function resolvedStepBase(
  type: string,
  minAttr: string | null,
  valueAttr?: string | null,
): number {
  return attrNumber(type, minAttr) ?? attrNumber(type, valueAttr) ?? stepBaseDefault(type);
}

// https://html.spec.whatwg.org/#the-step-attribute: the value is a step mismatch unless it is a
// whole number of steps from the step base. The tolerance absorbs binary rounding, so 0.3 with
// step 0.1 is aligned and 0.35 is not.
export function isStepMismatch(
  type: string,
  valueStr: string,
  minAttr: string | null,
  valueAttr: string | null,
  stepAttr: string | null,
): boolean {
  if (!isSteppable(type)) return false;
  const num = parseByType(type, valueStr);
  if (num === null) return false;
  const step = resolvedStep(type, stepAttr);
  if (step === null) return false;
  const diff = (num - resolvedStepBase(type, minAttr, valueAttr)) / step;
  return Math.abs(diff - Math.round(diff)) > STEP_ALIGNMENT_EPSILON;
}

export function rangeDefaults(type: string): { min: number; max: number } | null {
  if (type !== "range") return null;
  return { min: 0, max: 100 };
}

export interface StepResult {
  value?: string;
  error?: "InvalidStateError";
  noop?: boolean;
}

function stripNewlines(s: string): string {
  return s.indexOf("\n") === -1 && s.indexOf("\r") === -1 ? s : s.replace(/[\n\r]+/g, "");
}
function stripHtmlWhitespace(s: string): string {
  return s.replace(/^[ \t\n\f\r]+|[ \t\n\f\r]+$/g, "");
}

const COLOR_BLACK = "#000000";
const RX_SIMPLE_COLOR = /^#[0-9a-f]{6}$/;
const SRGB_DECODE_THRESHOLD = 0.04045;
const SRGB_ENCODE_THRESHOLD = 0.0031308;

function clamp01(value: number): number {
  return value < 0 ? 0 : value > 1 ? 1 : value;
}

function srgbToLinear(channel: number): number {
  return channel <= SRGB_DECODE_THRESHOLD ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
}

function linearToSrgb(channel: number): number {
  return channel <= SRGB_ENCODE_THRESHOLD ? channel * 12.92 : 1.055 * channel ** (1 / 2.4) - 0.055;
}

function byteHex(value: number): string {
  return Math.round(clamp01(value) * 255)
    .toString(16)
    .padStart(2, "0");
}

function hexFromSrgb(r: number, g: number, b: number): string {
  return `#${byteHex(r)}${byteHex(g)}${byteHex(b)}`;
}

// Three linear-light sRGB channels encoded as an opaque hex value.
function hexFromLinearSrgb(channels: readonly number[]): string {
  const [r = 0, g = 0, b = 0] = channels.map((channel) => linearToSrgb(clamp01(channel)));
  return hexFromSrgb(r, g, b);
}

// CSS Color 4 §"Converting display-p3 to sRGB": clamp in linear space, then encode.
function displayP3ToLinearSrgb(r: number, g: number, b: number): number[] {
  const [lr = 0, lg = 0, lb = 0] = [r, g, b].map(srgbToLinear);
  return [
    1.22494017628056 * lr - 0.22494017628056 * lg,
    -0.042056954709688177 * lr + 1.0420569547096883 * lg,
    -0.019637554590334366 * lr - 0.078636045550631806 * lg + 1.0982736001409665 * lb,
  ];
}

// CSS Color 4 §"Lab to XYZ" against the D50 white point, then §"Converting XYZ D50 to linear
// sRGB" (Bradford adaptation to D65 and the XYZ D65 matrix) composed into one matrix.
const XYZ_D50_TO_LINEAR_SRGB: readonly (readonly [number, number, number])[] = [
  [3.1341359569958707, -1.6173863321612538, -0.4906619460083532],
  [-0.978795502912089, 1.916254567259524, 0.03344273116131949],
  [0.07195537988411677, -0.2289768264158322, 1.405386058324125],
];
const LAB_D50_WHITE: readonly [number, number, number] = [0.3457 / 0.3585, 1, (1 - 0.3457 - 0.3585) / 0.3585];
const LAB_EPSILON = 216 / 24389;
const LAB_KAPPA = 24389 / 27;

function labChannel(f: number): number {
  return f ** 3 > LAB_EPSILON ? f ** 3 : (116 * f - 16) / LAB_KAPPA;
}

function labToLinearSrgb(lightness: number, a: number, b: number): number[] {
  const f1 = (lightness + 16) / 116;
  const xyz: [number, number, number] = [
    LAB_D50_WHITE[0] * labChannel(a / 500 + f1),
    LAB_D50_WHITE[1] * labChannel(f1),
    LAB_D50_WHITE[2] * labChannel(f1 - b / 200),
  ];
  return XYZ_D50_TO_LINEAR_SRGB.map((row) => row[0] * xyz[0] + row[1] * xyz[1] + row[2] * xyz[2]);
}

// CSS Color 4 §"OKLCH to OKLab" then §"OKLab to linear sRGB".
function oklchToLinearSrgb(lightness: number, chroma: number, hue: number): number[] {
  const radians = (hue * Math.PI) / 180;
  const a = chroma * Math.cos(radians);
  const b = chroma * Math.sin(radians);
  const l = (lightness + 0.3963377774 * a + 0.2158037573 * b) ** 3;
  const m = (lightness - 0.1055613458 * a - 0.0638541728 * b) ** 3;
  const s = (lightness - 0.0894841775 * a - 1.291485548 * b) ** 3;
  return [
    4.0767416621 * l - 3.3077115913 * m + 0.2309699292 * s,
    -1.2684380046 * l + 2.6097574011 * m - 0.3413193965 * s,
    -0.0041960863 * l - 0.7034186147 * m + 1.707614701 * s,
  ];
}

// The engine returns legacy colours as #rrggbb or rgba(), and modern ones as CSS text in the
// colour's own space. Only the spaces that convert with the arithmetic above are handled.
function modernColorToHex(css: string): string | null {
  const open = css.indexOf("(");
  if (open < 0 || !css.endsWith(")")) return null;
  const name = css.slice(0, open);
  // A slash introduces the alpha channel, which an opaque simple color ignores.
  const [channelText = ""] = css.slice(open + 1, -1).split("/");
  const tokens = channelText.trim().split(/\s+/);
  const space = name === "color" ? (tokens.shift() ?? "") : name;
  const channels = tokens.map(Number);
  if (channels.length !== 3 || channels.some((value) => !Number.isFinite(value))) return null;
  const [first = 0, second = 0, third = 0] = channels;
  switch (space) {
    case "srgb":
      return hexFromSrgb(first, second, third);
    case "display-p3":
      return hexFromLinearSrgb(displayP3ToLinearSrgb(first, second, third));
    case "lab":
      return hexFromLinearSrgb(labToLinearSrgb(first, second, third));
    case "oklch":
      return hexFromLinearSrgb(oklchToLinearSrgb(first, second, third));
    default:
      return null;
  }
}

function hexFromRgba(css: string): string | null {
  const channels = css.slice("rgba(".length, -1).split(",").map(Number);
  if (channels.length !== 4 || channels.some((value) => !Number.isFinite(value))) return null;
  return hexFromSrgb((channels[0] ?? 0) / 255, (channels[1] ?? 0) / 255, (channels[2] ?? 0) / 255);
}

// https://html.spec.whatwg.org/#the-input-element:attr-input-type-color
export function sanitizeColor(raw: string): string {
  // A plain #rrggbb value is already the serialized form.
  const lower = raw.toLowerCase();
  if (RX_SIMPLE_COLOR.test(lower)) return lower;
  // The engine trims surrounding whitespace, which a valid simple color never has.
  if (raw !== raw.trim()) return COLOR_BLACK;
  let css = "";
  try {
    css = dom.canvasSerializeColor(raw);
  } catch {}
  if (css.startsWith("#")) return css;
  if (css.startsWith("rgba(")) return hexFromRgba(css) ?? COLOR_BLACK;
  return modernColorToHex(css) ?? COLOR_BLACK;
}

export interface SanitizeOpts {
  multiple?: boolean;
  minAttr?: string | null;
  maxAttr?: string | null;
  stepAttr?: string | null;
}

export function sanitizeValue(type: string, value: string, opts?: SanitizeOpts): string {
  switch (type) {
    case "text":
    case "search":
    case "tel":
    case "password":
      return stripNewlines(value);
    case "url":
      return stripHtmlWhitespace(stripNewlines(value));
    case "email":
      if (opts?.multiple) {
        return stripNewlines(value).split(",").map(stripHtmlWhitespace).join(",");
      }
      return stripHtmlWhitespace(stripNewlines(value));
    case "number":
      return parseNumber(value) == null ? "" : value;
    case "date":
    case "month":
    case "week":
    case "time":
      return parseByType(type, value) == null ? "" : value;
    case "datetime-local": {
      // A valid value becomes the normalized string: a "T" separator and the shortest time.
      // Past the Date range (275760-09-13T00:00) parsing gives NaN, which empties the value.
      const ms = parseDateTimeLocal(value);
      return ms == null || !Number.isFinite(ms) ? "" : serializeDateTimeLocal(ms);
    }
    case "range": {
      let min = attrNumber(type, opts?.minAttr) ?? 0;
      let max = attrNumber(type, opts?.maxAttr) ?? 100;
      let n = parseNumber(value);
      if (n == null) n = max < min ? min : min + (max - min) / 2;
      if (n > max) n = max;
      if (n < min) n = min;
      const step = resolvedStep(type, opts?.stepAttr ?? null);
      if (step != null && max >= min) {
        const base = resolvedStepBase(type, opts?.minAttr ?? null);
        const off = (n - base) / step;
        if (Math.abs(off - Math.round(off)) > STEP_ALIGNMENT_EPSILON) {
          const low = base + Math.floor(off) * step;
          const high = base + Math.ceil(off) * step;
          let cand = n - low < high - n ? low : high;
          if (cand > max) cand = low;
          if (cand < min) cand = high;
          if (cand >= min && cand <= max) {
            n = Number(cand.toPrecision(15));
          }
        }
      }
      return serializeNumber(n);
    }
    case "color":
      return sanitizeColor(value);
    default:
      return value;
  }
}

export function computeStep(
  type: string,
  currentValue: string,
  minAttr: string | null,
  maxAttr: string | null,
  stepAttr: string | null,
  n: number,
  valueAttr?: string | null,
): StepResult {
  if (!isSteppable(type)) return { error: "InvalidStateError" };
  const step = resolvedStep(type, stepAttr);
  if (step == null) return { error: "InvalidStateError" };
  const base = resolvedStepBase(type, minAttr, valueAttr);
  const defaults = rangeDefaults(type);
  let min = attrNumber(type, minAttr);
  let max = attrNumber(type, maxAttr);
  if (min == null && defaults) min = defaults.min;
  if (max == null && defaults) max = defaults.max;

  let current = parseByType(type, currentValue);
  if (current == null) {
    current = 0;
    if (min != null && current < min) current = min;
    if (max != null && current > max) current = max;
  }

  const offset = (current - base) / step;
  let next;
  if (Math.abs(offset - Math.round(offset)) > STEP_ALIGNMENT_EPSILON) {
    next =
      base +
      (n >= 0
        ? Math.ceil(offset - STEP_ALIGNMENT_EPSILON)
        : Math.floor(offset + STEP_ALIGNMENT_EPSILON)) *
        step;
  } else {
    next = current + n * step;
  }

  if (max != null && next > max) {
    const overshoot = Math.ceil((next - max) / step);
    next = next - overshoot * step;
  }
  if (min != null && next < min) {
    const undershoot = Math.ceil((min - next) / step);
    next = next + undershoot * step;
  }

  if (type !== "number" && type !== "range") {
    next = Math.round(next);
  }
  if ((min != null && next < min) || (max != null && next > max)) {
    return { noop: true };
  }
  if (n > 0 && next < current) return { noop: true };
  if (n < 0 && next > current) return { noop: true };
  return { value: serializeByType(type, next) };
}
