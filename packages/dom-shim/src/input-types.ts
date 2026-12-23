// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Parses, sanitizes, serializes, and steps numeric and date/time input values.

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
  const y = +m[1],
    mo = +m[2],
    d = +m[3];
  if (m[1].length < 4 || !isValidYMD(y, mo, d)) return null;
  return utcMs(y, mo - 1, d);
}

export function parseMonth(value: string): number | null {
  const m = RX_MONTH.exec(value);
  if (!m) return null;
  const y = +m[1],
    mo = +m[2];
  if (m[1].length < 4 || y < 1 || mo < 1 || mo > 12) return null;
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
  const y = +m[1],
    w = +m[2];
  if (m[1].length < 4 || y < 1) return null;
  if (w < 1 || w > weeksInISOYear(y)) return null;
  return isoWeekMondayUTC(y, w);
}

export function parseTime(value: string): number | null {
  const m = RX_TIME.exec(value);
  if (!m) return null;
  const h = +m[1],
    mi = +m[2],
    s = m[3] ? +m[3] : 0;
  const ms = m[4] ? +m[4].padEnd(3, "0") : 0;
  if (h > 23 || mi > 59 || s > 59) return null;
  return h * MS_PER_HOUR + mi * MS_PER_MINUTE + s * MS_PER_SECOND + ms;
}

export function parseDateTimeLocal(value: string): number | null {
  const m = RX_DATETIME_LOCAL.exec(value);
  if (!m) return null;
  const y = +m[1],
    mo = +m[2],
    d = +m[3],
    h = +m[4],
    mi = +m[5];
  const s = m[6] ? +m[6] : 0;
  const ms = m[7] ? +m[7].padEnd(3, "0") : 0;
  if (m[1].length < 4 || !isValidYMD(y, mo, d)) return null;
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

export function resolvedStepBase(
  type: string,
  minAttr: string | null,
  valueAttr?: string | null,
): number {
  if (minAttr != null && minAttr !== "") {
    const m = parseByType(type, minAttr);
    if (m != null) return m;
  }
  if (valueAttr != null && valueAttr !== "") {
    const v = parseByType(type, valueAttr);
    if (v != null) return v;
  }
  return stepBaseDefault(type);
}

// Step alignment is exact decimal arithmetic: (num - base) / step loses precision on
// step="3e-15" value="17", so both sides compare as scaled BigInt mantissas.
interface ExactDecimal {
  readonly mantissa: bigint;
  readonly exp: number; // value = mantissa * 10^exp
}

const RX_EXACT_DECIMAL = /^([+-]?)(?:(\d+)(?:\.(\d*))?|\.(\d+))(?:[eE]([+-]?\d+))?$/;
// A hostile step="1e-9999999", or a literal with a million digits, must not build a huge BigInt.
const MAX_EXACT_EXPONENT = 400;
const MAX_EXACT_DIGITS = 400;
const EXACT_ZERO: ExactDecimal = { mantissa: 0n, exp: 0 };
const EXACT_ONE: ExactDecimal = { mantissa: 1n, exp: 0 };

function parseExactDecimal(raw: string): ExactDecimal | null {
  const m = RX_EXACT_DECIMAL.exec(raw);
  if (m === null) return null;
  // HTML's floating-point parsing rules reject a leading plus sign.
  if (m[1] === "+") return null;
  const intPart = m[2] ?? "0";
  const fracPart = m[3] ?? m[4] ?? "";
  if (intPart.length + fracPart.length > MAX_EXACT_DIGITS) return null;
  let exp = -fracPart.length;
  if (m[5] !== undefined) {
    const written = Number(m[5]);
    if (!Number.isFinite(written) || Math.abs(written) > MAX_EXACT_EXPONENT) return null;
    exp += written;
  }
  let mantissa = BigInt(intPart + fracPart);
  if (m[1] === "-") mantissa = -mantissa;
  if (mantissa === 0n) return EXACT_ZERO;
  while (mantissa % 10n === 0n) {
    mantissa /= 10n;
    exp++;
  }
  return { mantissa, exp };
}

interface NumericCandidate {
  readonly num: number;
  readonly exact: ExactDecimal;
}

function numericCandidate(raw: string | null): NumericCandidate | null {
  if (raw === null || raw === "") return null;
  const num = parseNumber(raw);
  if (num === null) return null;
  const exact = parseExactDecimal(raw);
  if (exact === null) return null;
  return { num, exact };
}

function positiveCandidate(raw: string | null): NumericCandidate | null {
  const candidate = numericCandidate(raw);
  return candidate !== null && candidate.num > 0 ? candidate : null;
}

function floatStepMismatch(num: number, base: number, step: number): boolean {
  const diff = (num - base) / step;
  return Math.abs(diff - Math.round(diff)) > STEP_ALIGNMENT_EPSILON;
}

// Null means the exponents are too far apart to scale safely; the caller falls back to floats.
function isAlignedExact(
  value: ExactDecimal,
  base: ExactDecimal,
  step: ExactDecimal,
): boolean | null {
  const minExp = Math.min(value.exp, base.exp, step.exp);
  const maxExp = Math.max(value.exp, base.exp, step.exp);
  if (maxExp - minExp > MAX_EXACT_EXPONENT) return null;
  const scaledStep = step.mantissa * 10n ** BigInt(step.exp - minExp);
  if (scaledStep === 0n) return null;
  const scaledValue = value.mantissa * 10n ** BigInt(value.exp - minExp);
  const scaledBase = base.mantissa * 10n ** BigInt(base.exp - minExp);
  return (scaledValue - scaledBase) % scaledStep === 0n;
}

function exactScaledStep(type: string, stepAttr: string | null): ExactDecimal {
  const explicit = positiveCandidate(stepAttr);
  if (explicit === null) return { mantissa: BigInt(stepDefault(type)), exp: 0 };
  return { mantissa: explicit.exact.mantissa * BigInt(stepScale(type)), exp: explicit.exact.exp };
}

function isSteppedTypeMismatch(
  type: SteppableType,
  valueStr: string,
  minAttr: string | null,
  valueAttr: string | null,
  stepAttr: string | null,
): boolean {
  const num = parseByType(type, valueStr);
  if (num === null) return false;
  const step = resolvedStep(type, stepAttr);
  if (step === null) return false;
  const base = resolvedStepBase(type, minAttr, valueAttr);
  const aligned = isAlignedExact(
    { mantissa: BigInt(Math.trunc(num)), exp: 0 },
    { mantissa: BigInt(Math.trunc(base)), exp: 0 },
    exactScaledStep(type, stepAttr),
  );
  if (aligned === null) return floatStepMismatch(num, base, step);
  return !aligned;
}

function isNumericSteppedMismatch(
  valueStr: string,
  minAttr: string | null,
  valueAttr: string | null,
  stepAttr: string | null,
): boolean {
  const value = numericCandidate(valueStr);
  if (value === null) return false;
  const base = numericCandidate(minAttr) ??
    numericCandidate(valueAttr) ?? { num: 0, exact: EXACT_ZERO };
  const step = positiveCandidate(stepAttr) ?? { num: 1, exact: EXACT_ONE };
  const aligned = isAlignedExact(value.exact, base.exact, step.exact);
  if (aligned === null) return floatStepMismatch(value.num, base.num, step.num);
  return !aligned;
}

// https://html.spec.whatwg.org/#the-step-attribute
export function isStepMismatchExact(
  type: string,
  valueStr: string,
  minAttr: string | null,
  valueAttr: string | null,
  stepAttr: string | null,
): boolean {
  if (stepAttr !== null && stepAttr.toLowerCase() === "any") return false;
  if (type === "number" || type === "range") {
    return isNumericSteppedMismatch(valueStr, minAttr, valueAttr, stepAttr);
  }
  if (!isSteppable(type)) return false;
  return isSteppedTypeMismatch(type, valueStr, minAttr, valueAttr, stepAttr);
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

// CSS Color 4 named colors as sRGB bytes. https://www.w3.org/TR/css-color-4/#named-colors
const NAMED_COLORS: Record<string, readonly [number, number, number]> = {
  aliceblue: [0xf0, 0xf8, 0xff],
  antiquewhite: [0xfa, 0xeb, 0xd7],
  aqua: [0x00, 0xff, 0xff],
  aquamarine: [0x7f, 0xff, 0xd4],
  azure: [0xf0, 0xff, 0xff],
  beige: [0xf5, 0xf5, 0xdc],
  bisque: [0xff, 0xe4, 0xc4],
  black: [0x00, 0x00, 0x00],
  blanchedalmond: [0xff, 0xeb, 0xcd],
  blue: [0x00, 0x00, 0xff],
  blueviolet: [0x8a, 0x2b, 0xe2],
  brown: [0xa5, 0x2a, 0x2a],
  burlywood: [0xde, 0xb8, 0x87],
  cadetblue: [0x5f, 0x9e, 0xa0],
  chartreuse: [0x7f, 0xff, 0x00],
  chocolate: [0xd2, 0x69, 0x1e],
  coral: [0xff, 0x7f, 0x50],
  cornflowerblue: [0x64, 0x95, 0xed],
  cornsilk: [0xff, 0xf8, 0xdc],
  crimson: [0xdc, 0x14, 0x3c],
  cyan: [0x00, 0xff, 0xff],
  darkblue: [0x00, 0x00, 0x8b],
  darkcyan: [0x00, 0x8b, 0x8b],
  darkgoldenrod: [0xb8, 0x86, 0x0b],
  darkgray: [0xa9, 0xa9, 0xa9],
  darkgreen: [0x00, 0x64, 0x00],
  darkgrey: [0xa9, 0xa9, 0xa9],
  darkkhaki: [0xbd, 0xb7, 0x6b],
  darkmagenta: [0x8b, 0x00, 0x8b],
  darkolivegreen: [0x55, 0x6b, 0x2f],
  darkorange: [0xff, 0x8c, 0x00],
  darkorchid: [0x99, 0x32, 0xcc],
  darkred: [0x8b, 0x00, 0x00],
  darksalmon: [0xe9, 0x96, 0x7a],
  darkseagreen: [0x8f, 0xbc, 0x8f],
  darkslateblue: [0x48, 0x3d, 0x8b],
  darkslategray: [0x2f, 0x4f, 0x4f],
  darkslategrey: [0x2f, 0x4f, 0x4f],
  darkturquoise: [0x00, 0xce, 0xd1],
  darkviolet: [0x94, 0x00, 0xd3],
  deeppink: [0xff, 0x14, 0x93],
  deepskyblue: [0x00, 0xbf, 0xff],
  dimgray: [0x69, 0x69, 0x69],
  dimgrey: [0x69, 0x69, 0x69],
  dodgerblue: [0x1e, 0x90, 0xff],
  firebrick: [0xb2, 0x22, 0x22],
  floralwhite: [0xff, 0xfa, 0xf0],
  forestgreen: [0x22, 0x8b, 0x22],
  fuchsia: [0xff, 0x00, 0xff],
  gainsboro: [0xdc, 0xdc, 0xdc],
  ghostwhite: [0xf8, 0xf8, 0xff],
  gold: [0xff, 0xd7, 0x00],
  goldenrod: [0xda, 0xa5, 0x20],
  gray: [0x80, 0x80, 0x80],
  green: [0x00, 0x80, 0x00],
  greenyellow: [0xad, 0xff, 0x2f],
  grey: [0x80, 0x80, 0x80],
  honeydew: [0xf0, 0xff, 0xf0],
  hotpink: [0xff, 0x69, 0xb4],
  indianred: [0xcd, 0x5c, 0x5c],
  indigo: [0x4b, 0x00, 0x82],
  ivory: [0xff, 0xff, 0xf0],
  khaki: [0xf0, 0xe6, 0x8c],
  lavender: [0xe6, 0xe6, 0xfa],
  lavenderblush: [0xff, 0xf0, 0xf5],
  lawngreen: [0x7c, 0xfc, 0x00],
  lemonchiffon: [0xff, 0xfa, 0xcd],
  lightblue: [0xad, 0xd8, 0xe6],
  lightcoral: [0xf0, 0x80, 0x80],
  lightcyan: [0xe0, 0xff, 0xff],
  lightgoldenrodyellow: [0xfa, 0xfa, 0xd2],
  lightgray: [0xd3, 0xd3, 0xd3],
  lightgreen: [0x90, 0xee, 0x90],
  lightgrey: [0xd3, 0xd3, 0xd3],
  lightpink: [0xff, 0xb6, 0xc1],
  lightsalmon: [0xff, 0xa0, 0x7a],
  lightseagreen: [0x20, 0xb2, 0xaa],
  lightskyblue: [0x87, 0xce, 0xfa],
  lightslategray: [0x77, 0x88, 0x99],
  lightslategrey: [0x77, 0x88, 0x99],
  lightsteelblue: [0xb0, 0xc4, 0xde],
  lightyellow: [0xff, 0xff, 0xe0],
  lime: [0x00, 0xff, 0x00],
  limegreen: [0x32, 0xcd, 0x32],
  linen: [0xfa, 0xf0, 0xe6],
  magenta: [0xff, 0x00, 0xff],
  maroon: [0x80, 0x00, 0x00],
  mediumaquamarine: [0x66, 0xcd, 0xaa],
  mediumblue: [0x00, 0x00, 0xcd],
  mediumorchid: [0xba, 0x55, 0xd3],
  mediumpurple: [0x93, 0x70, 0xdb],
  mediumseagreen: [0x3c, 0xb3, 0x71],
  mediumslateblue: [0x7b, 0x68, 0xee],
  mediumspringgreen: [0x00, 0xfa, 0x9a],
  mediumturquoise: [0x48, 0xd1, 0xcc],
  mediumvioletred: [0xc7, 0x15, 0x85],
  midnightblue: [0x19, 0x19, 0x70],
  mintcream: [0xf5, 0xff, 0xfa],
  mistyrose: [0xff, 0xe4, 0xe1],
  moccasin: [0xff, 0xe4, 0xb5],
  navajowhite: [0xff, 0xde, 0xad],
  navy: [0x00, 0x00, 0x80],
  oldlace: [0xfd, 0xf5, 0xe6],
  olive: [0x80, 0x80, 0x00],
  olivedrab: [0x6b, 0x8e, 0x23],
  orange: [0xff, 0xa5, 0x00],
  orangered: [0xff, 0x45, 0x00],
  orchid: [0xda, 0x70, 0xd6],
  palegoldenrod: [0xee, 0xe8, 0xaa],
  palegreen: [0x98, 0xfb, 0x98],
  paleturquoise: [0xaf, 0xee, 0xee],
  palevioletred: [0xdb, 0x70, 0x93],
  papayawhip: [0xff, 0xef, 0xd5],
  peachpuff: [0xff, 0xda, 0xb9],
  peru: [0xcd, 0x85, 0x3f],
  pink: [0xff, 0xc0, 0xcb],
  plum: [0xdd, 0xa0, 0xdd],
  powderblue: [0xb0, 0xe0, 0xe6],
  purple: [0x80, 0x00, 0x80],
  rebeccapurple: [0x66, 0x33, 0x99],
  red: [0xff, 0x00, 0x00],
  rosybrown: [0xbc, 0x8f, 0x8f],
  royalblue: [0x41, 0x69, 0xe1],
  saddlebrown: [0x8b, 0x45, 0x13],
  salmon: [0xfa, 0x80, 0x72],
  sandybrown: [0xf4, 0xa4, 0x60],
  seagreen: [0x2e, 0x8b, 0x57],
  seashell: [0xff, 0xf5, 0xee],
  sienna: [0xa0, 0x52, 0x2d],
  silver: [0xc0, 0xc0, 0xc0],
  skyblue: [0x87, 0xce, 0xeb],
  slateblue: [0x6a, 0x5a, 0xcd],
  slategray: [0x70, 0x80, 0x90],
  slategrey: [0x70, 0x80, 0x90],
  snow: [0xff, 0xfa, 0xfa],
  springgreen: [0x00, 0xff, 0x7f],
  steelblue: [0x46, 0x82, 0xb4],
  tan: [0xd2, 0xb4, 0x8c],
  teal: [0x00, 0x80, 0x80],
  thistle: [0xd8, 0xbf, 0xd8],
  tomato: [0xff, 0x63, 0x47],
  turquoise: [0x40, 0xe0, 0xd0],
  violet: [0xee, 0x82, 0xee],
  wheat: [0xf5, 0xde, 0xb3],
  white: [0xff, 0xff, 0xff],
  whitesmoke: [0xf5, 0xf5, 0xf5],
  yellow: [0xff, 0xff, 0x00],
  yellowgreen: [0x9a, 0xcd, 0x32],
};

// System colors have no fixed value; these are the light-scheme sRGB a browser reports.
const SYSTEM_COLORS: Record<string, readonly [number, number, number]> = {
  accentcolor: [0, 117, 255],
  accentcolortext: [255, 255, 255],
  activeborder: [180, 180, 180],
  activetext: [0, 0, 0],
  buttonborder: [118, 118, 118],
  buttonface: [239, 239, 239],
  buttontext: [0, 0, 0],
  canvas: [255, 255, 255],
  canvastext: [0, 0, 0],
  field: [255, 255, 255],
  fieldtext: [0, 0, 0],
  graytext: [109, 109, 109],
  highlight: [0, 117, 255],
  highlighttext: [255, 255, 255],
  linktext: [0, 0, 238],
  mark: [255, 255, 0],
  marktext: [0, 0, 0],
  selecteditem: [0, 117, 255],
  selecteditemtext: [255, 255, 255],
  visitedtext: [85, 26, 139],
};

interface Rgba {
  readonly r: number;
  readonly g: number;
  readonly b: number;
  readonly a: number;
  // display-p3 channels as written, so a display-p3 target round-trips without gamut loss.
  readonly p3?: readonly [number, number, number];
}

// The color input's value is one token, so a long string can only be junk.
const MAX_COLOR_LENGTH = 256;
const RX_COLOR_UNSAFE = /[\u0000-\u0008\u000a-\u001f;]/;
const RX_COLOR_FUNCTION = /^(rgba?|hsla?|color)\(([^()]*)\)$/;
const RX_HEX_DIGITS = /^[0-9a-f]+$/;
const RX_DECIMAL = /^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?$/;
const RX_HUE = /^([+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?)(deg|grad|rad|turn)?$/;
const SRGB_DECODE_THRESHOLD = 0.04045;
const SRGB_ENCODE_THRESHOLD = 0.0031308;

function clamp01(value: number): number {
  return value < 0 ? 0 : value > 1 ? 1 : value;
}

function clampByte(value: number): number {
  return value < 0 ? 0 : value > 255 ? 255 : value;
}

function parseDecimal(token: string): number | null {
  if (!RX_DECIMAL.test(token)) return null;
  const n = Number(token);
  return Number.isFinite(n) ? n : null;
}

function parseRgbChannel(token: string): number | null {
  if (!token.endsWith("%")) return parseDecimal(token);
  const percent = parseDecimal(token.slice(0, -1));
  return percent === null ? null : (percent * 255) / 100;
}

// color() components and alpha are 0..1 ratios; hsl() saturation and lightness are percentages.
function parseUnitRatio(token: string): number | null {
  if (!token.endsWith("%")) return parseDecimal(token);
  const percent = parseDecimal(token.slice(0, -1));
  return percent === null ? null : percent / 100;
}

function parsePercentage(token: string): number | null {
  const ratio = parseUnitRatio(token);
  if (ratio === null) return null;
  return token.endsWith("%") ? ratio : ratio / 100;
}

function parseHueDegrees(token: string): number | null {
  const m = RX_HUE.exec(token);
  if (m === null) return null;
  const value = Number(m[1]);
  switch ((m[2] ?? "deg").toLowerCase()) {
    case "deg":
      return value;
    case "grad":
      return value * 0.9;
    case "rad":
      return (value * 180) / Math.PI;
    case "turn":
      return value * 360;
    default:
      return null;
  }
}

function channelsOf(
  tokens: readonly string[],
  parse: (token: string) => number | null,
): [number, number, number] | null {
  if (tokens.length !== 3) return null;
  const first = parse(tokens[0]);
  const second = parse(tokens[1]);
  const third = parse(tokens[2]);
  if (first === null || second === null || third === null) return null;
  return [first, second, third];
}

interface ColorArgs {
  readonly channels: readonly string[];
  readonly alpha: string | null;
}

function splitColorArgs(body: string): ColorArgs | null {
  const slashParts = body.split("/");
  if (slashParts.length > 2) return null;
  const head = slashParts[0] ?? "";
  const slashAlpha = slashParts.length === 2 ? (slashParts[1] ?? "").trim() : null;
  if (slashAlpha === "") return null;
  if (head.includes(",")) {
    // Legacy comma syntax never mixes with a slash alpha.
    if (slashAlpha !== null) return null;
    const parts = head.split(",").map((part) => part.trim());
    if (parts.length !== 3 && parts.length !== 4) return null;
    if (parts.some((part) => part === "")) return null;
    return { channels: parts.slice(0, 3), alpha: parts.length === 4 ? parts[3] : null };
  }
  const channels = head
    .trim()
    .split(/\s+/)
    .filter((token) => token !== "");
  return { channels, alpha: slashAlpha };
}

function alphaOf(token: string | null): number | null {
  if (token === null) return 1;
  const value = parseUnitRatio(token);
  return value === null ? null : clamp01(value);
}

// CSS Color 4 §"HSL to RGB": h in degrees, s and l in 0..1.
function hslToSrgb(hue: number, saturation: number, lightness: number): [number, number, number] {
  const h = ((hue % 360) + 360) % 360;
  const a = saturation * Math.min(lightness, 1 - lightness);
  const channel = (n: number): number => {
    const k = (n + h / 30) % 12;
    return lightness - a * Math.max(-1, Math.min(k - 3, 9 - k, 1));
  };
  return [channel(0), channel(8), channel(4)];
}

function srgbToLinear(channel: number): number {
  return channel <= SRGB_DECODE_THRESHOLD ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4;
}

function linearToSrgb(channel: number): number {
  return channel <= SRGB_ENCODE_THRESHOLD ? channel * 12.92 : 1.055 * channel ** (1 / 2.4) - 0.055;
}

// CSS Color 4 §"Converting display-p3 to sRGB": clamp in linear space, then encode.
// color(display-p3 .5 0 0) is linear (0.2140, 0, 0), which encodes to sRGB 0.5490 = #8c0000.
function displayP3ToSrgb(r: number, g: number, b: number): [number, number, number] {
  const lr = srgbToLinear(r);
  const lg = srgbToLinear(g);
  const lb = srgbToLinear(b);
  const sr = 1.22494017628056 * lr - 0.22494017628056 * lg;
  const sg = -0.042056954709688177 * lr + 1.0420569547096883 * lg;
  const sb = -0.019637554590334366 * lr - 0.078636045550631806 * lg + 1.0982736001409665 * lb;
  return [
    clamp01(linearToSrgb(clamp01(sr))) * 255,
    clamp01(linearToSrgb(clamp01(sg))) * 255,
    clamp01(linearToSrgb(clamp01(sb))) * 255,
  ];
}

function srgbToDisplayP3(r: number, g: number, b: number): [number, number, number] {
  const lr = srgbToLinear(clamp01(r));
  const lg = srgbToLinear(clamp01(g));
  const lb = srgbToLinear(clamp01(b));
  const pr = 0.8224619687143625 * lr + 0.17753803128563783 * lg;
  const pg = 0.033194198850961691 * lr + 0.96680580114903825 * lg;
  const pb = 0.01708263072112003 * lr + 0.072397440663963447 * lg + 0.9105199286149166 * lb;
  return [
    clamp01(linearToSrgb(clamp01(pr))),
    clamp01(linearToSrgb(clamp01(pg))),
    clamp01(linearToSrgb(clamp01(pb))),
  ];
}

function parseHexColor(digits: string): Rgba | null {
  if (!RX_HEX_DIGITS.test(digits)) return null;
  const pair = (at: number): number => parseInt(digits.slice(at, at + 2), 16);
  const nibble = (at: number): number => {
    const hex = digits.charAt(at);
    return parseInt(hex + hex, 16);
  };
  switch (digits.length) {
    case 3:
    case 4:
      return {
        r: nibble(0),
        g: nibble(1),
        b: nibble(2),
        a: digits.length === 4 ? nibble(3) / 255 : 1,
      };
    case 6:
    case 8:
      return {
        r: pair(0),
        g: pair(2),
        b: pair(4),
        a: digits.length === 8 ? pair(6) / 255 : 1,
      };
    default:
      return null;
  }
}

function parseRgbFunction(args: ColorArgs): Rgba | null {
  const channels = channelsOf(args.channels, parseRgbChannel);
  const alpha = alphaOf(args.alpha);
  if (channels === null || alpha === null) return null;
  return {
    r: clampByte(channels[0]),
    g: clampByte(channels[1]),
    b: clampByte(channels[2]),
    a: alpha,
  };
}

function parseHslFunction(args: ColorArgs): Rgba | null {
  if (args.channels.length !== 3) return null;
  const hue = parseHueDegrees(args.channels[0]);
  const saturation = parsePercentage(args.channels[1]);
  const lightness = parsePercentage(args.channels[2]);
  const alpha = alphaOf(args.alpha);
  if (hue === null || saturation === null || lightness === null || alpha === null) return null;
  const [r, g, b] = hslToSrgb(hue, clamp01(saturation), clamp01(lightness));
  return { r: r * 255, g: g * 255, b: b * 255, a: alpha };
}

function parseColorFunction(args: ColorArgs): Rgba | null {
  const space = (args.channels[0] ?? "").toLowerCase();
  const components = channelsOf(args.channels.slice(1), parseUnitRatio);
  const alpha = alphaOf(args.alpha);
  if (components === null || alpha === null) return null;
  if (space === "srgb") {
    return {
      r: clampByte(components[0] * 255),
      g: clampByte(components[1] * 255),
      b: clampByte(components[2] * 255),
      a: alpha,
    };
  }
  if (space === "display-p3") {
    const [r, g, b] = displayP3ToSrgb(components[0], components[1], components[2]);
    const p3: [number, number, number] = [
      clamp01(components[0]),
      clamp01(components[1]),
      clamp01(components[2]),
    ];
    return { r, g, b, a: alpha, p3 };
  }
  return null;
}

function namedRgba(
  table: Record<string, readonly [number, number, number]>,
  key: string,
): Rgba | null {
  if (!Object.hasOwn(table, key)) return null;
  const rgb = table[key];
  return rgb === undefined ? null : { r: rgb[0], g: rgb[1], b: rgb[2], a: 1 };
}

function parseCssColor(raw: string): Rgba | null {
  if (raw.length > MAX_COLOR_LENGTH) return null;
  const text = stripHtmlWhitespace(raw);
  if (text === "" || RX_COLOR_UNSAFE.test(text)) return null;
  const lower = text.toLowerCase();
  if (lower === "transparent") return { r: 0, g: 0, b: 0, a: 0 };
  const named = namedRgba(NAMED_COLORS, lower);
  if (named !== null) return named;
  const system = namedRgba(SYSTEM_COLORS, lower);
  if (system !== null) return system;
  if (lower.startsWith("#")) return parseHexColor(lower.slice(1));
  const call = RX_COLOR_FUNCTION.exec(lower);
  if (call === null) return null;
  const args = splitColorArgs(call[2] ?? "");
  if (args === null) return null;
  switch (call[1]) {
    case "rgb":
    case "rgba":
      return parseRgbFunction(args);
    case "hsl":
    case "hsla":
      return parseHslFunction(args);
    case "color":
      return parseColorFunction(args);
    default:
      return null;
  }
}

function isDisplayP3(colorSpace: string | null): boolean {
  return colorSpace !== null && colorSpace.toLowerCase() === "display-p3";
}

function formatUnit(value: number): string {
  return String(Number(clamp01(value).toFixed(6)));
}

function formatByte(value: number): string {
  return Math.round(clampByte(value)).toString(16).padStart(2, "0");
}

// HTML §4.10.5.1.14: an invalid value becomes black in the attribute's own representation.
function colorFallback(alpha: boolean, colorSpace: string | null): string {
  if (isDisplayP3(colorSpace)) return "color(display-p3 0 0 0)";
  return alpha ? "rgba(0, 0, 0, 1)" : "#000000";
}

function formatColor(color: Rgba, alpha: boolean, colorSpace: string | null): string {
  if (isDisplayP3(colorSpace)) {
    const channels = color.p3 ?? srgbToDisplayP3(color.r / 255, color.g / 255, color.b / 255);
    const body = `${formatUnit(channels[0])} ${formatUnit(channels[1])} ${formatUnit(channels[2])}`;
    if (!alpha || color.a >= 1) return `color(display-p3 ${body})`;
    return `color(display-p3 ${body} / ${formatUnit(color.a)})`;
  }
  const r = Math.round(clampByte(color.r));
  const g = Math.round(clampByte(color.g));
  const b = Math.round(clampByte(color.b));
  if (!alpha) return `#${formatByte(r)}${formatByte(g)}${formatByte(b)}`;
  if (color.a >= 1) return `rgb(${r}, ${g}, ${b})`;
  return `rgba(${r}, ${g}, ${b}, ${formatUnit(color.a)})`;
}

// https://html.spec.whatwg.org/#the-input-element:attr-input-type-color
export function sanitizeColor(raw: string, alpha: boolean, colorSpace: string | null): string {
  const parsed = parseCssColor(raw);
  // Without the alpha attribute only an opaque color is a valid simple color.
  if (parsed === null || (!alpha && parsed.a !== 1)) return colorFallback(alpha, colorSpace);
  return formatColor(parsed, alpha, colorSpace);
}

export interface SanitizeOpts {
  multiple?: boolean;
  minAttr?: string | null;
  maxAttr?: string | null;
  stepAttr?: string | null;
  alpha?: boolean;
  colorSpace?: string | null;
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
      let min = 0,
        max = 100;
      if (opts?.minAttr != null && opts.minAttr !== "") {
        const m = parseNumber(opts.minAttr);
        if (m != null) min = m;
      }
      if (opts?.maxAttr != null && opts.maxAttr !== "") {
        const m = parseNumber(opts.maxAttr);
        if (m != null) max = m;
      }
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
      return sanitizeColor(value, opts?.alpha === true, opts?.colorSpace ?? null);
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
  let min: number | null = null;
  let max: number | null = null;
  if (minAttr != null && minAttr !== "") min = parseByType(type, minAttr);
  if (maxAttr != null && maxAttr !== "") max = parseByType(type, maxAttr);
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
