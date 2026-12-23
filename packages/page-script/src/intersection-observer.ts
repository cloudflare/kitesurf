// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements page IntersectionObserver callbacks from layout geometry and task scheduling.

import { ensurePaintDom, invalidatePaintDom } from "./paint.ts";
import { getInternalState } from "./internal-state.js";
import { ksEventCtors, ksGlobal, ksGlobalByKey, state } from "./state.ts";
import { pushException } from "./exception-buffer.ts";
import type { DomRect as Rect } from "./types.ts";

const MIN_VISIBILITY_DELAY_MS = 100;

const POLL_INTERVAL_MS = 100;
const FRAME_MS = 16;

const MAX_FORCED_BACKOFF_MS = 250;

// V2 visibility bounds: a fixed ancestor walk and a fixed candidate set keep every check
// O(depth + k) and independent of the document size.
const MAX_VISIBILITY_ANCESTOR_HOPS = 256;
const MAX_INK_OUTSET_CANDIDATES = 128;
// A Gaussian blur's visible ink reaches about three standard deviations past the element's box.
const BLUR_OUTSET_FACTOR = 3;
const TRANSFORM_EPSILON = 1e-4;
const ANIMATING_POLL_RESOLVE_EVERY = 2;
const OCCLUSION_SAMPLE_INSET_MAX_PX = 1;

type Margin = { value: number; percent: boolean };

// Structural views of the DOM-shim values this module reads. Keeping them narrow lets the
// observer run against the shim and against test doubles without an `any` escape hatch.
interface ObserverTargetLike {
  nodeType: number;
  _id?: number;
  localName?: string;
  getAttribute?: (name: string) => string | null;
  ownerDocument?: {
    defaultView?: unknown;
    body?: ObserverTargetLike | null;
    documentElement?: ObserverTargetLike | null;
  } | null;
  parentElement?: ObserverTargetLike | null;
  parentNode?: (ObserverTargetLike & { host?: ObserverTargetLike | null }) | null;
  children?: ArrayLike<ObserverTargetLike>;
  isConnected?: boolean;
  contains?: (other: unknown) => boolean;
  getBoundingClientRect?: () => Partial<Rect> | null;
  style?: Record<string, unknown>;
}

interface ComputedStyleLike {
  getPropertyValue?: (prop: string) => string;
  [prop: string]: unknown;
}

interface ObserverWindowLike {
  innerWidth?: number;
  innerHeight?: number;
  scrollX?: number;
  scrollY?: number;
  addEventListener?: (type: string, listener: () => void) => void;
  dispatchEvent?: (event: unknown) => boolean;
  getComputedStyle?: (element: ObserverTargetLike) => ComputedStyleLike | null;
}

interface DomGeometryHandle {
  intersectionGeometry?: (
    targetId: number,
    rootId: number,
    rootMargin: Float32Array,
    scrollMargin: Float32Array,
    scrollX: number,
    scrollY: number,
    resolve: boolean,
  ) => string;
  layoutClean?: () => boolean;
  isAnimating?: () => boolean;
  elementsFromPoint?: (x: number, y: number) => ArrayLike<number>;
  computedStyleValue?: (id: number, name: string) => string | undefined;
  parentId?: (id: number) => number;
  shadowHostId?: (id: number) => number;
}

interface EntryData {
  time: number;
  target: ObserverTargetLike;
  rootBounds: Rect | null;
  boundingClientRect: Rect;
  intersectionRect: Rect;
  isIntersecting: boolean;
  isVisible: boolean;
  intersectionRatio: number;
}

interface IntersectionGeometry {
  target: Rect;
  rootBounds: Rect | null;
  intersectionRect: Rect;
  isIntersecting: boolean;
  intersectionRatio: number;
  isVisible?: boolean;
}

interface ObserverEntry {
  readonly time: number;
  readonly target: ObserverTargetLike;
  readonly rootBounds: Rect | null;
  readonly boundingClientRect: Rect;
  readonly intersectionRect: Rect;
  readonly isIntersecting: boolean;
  readonly isVisible: boolean;
  readonly intersectionRatio: number;
}

// `entry` is the latest observed state; `lastNotifiedTime` is when the last queued entry was
// produced. Separating them keeps the v2 delay window measured from the last notification.
interface TargetRecord {
  readonly entry: EntryData;
  readonly lastNotifiedTime: number;
}

type ObserverRecord = TargetRecord | null | undefined;

interface IntersectionObserverInitLike {
  root?: unknown;
  rootMargin?: unknown;
  scrollMargin?: unknown;
  threshold?: unknown;
  delay?: unknown;
  trackVisibility?: unknown;
}

interface IntersectionObserverEntryInitLike {
  time: number;
  rootBounds: Rect | null;
  boundingClientRect: Rect;
  intersectionRect: Rect;
  isIntersecting: boolean;
  isVisible: boolean;
  intersectionRatio: number;
  target: ObserverTargetLike;
}

interface ObserverInstance {
  _callback: (entries: ObserverEntry[], observer: ObserverInstance) => void;
  _targets: Map<ObserverTargetLike, ObserverRecord>;
  _pending: ObserverEntry[];
  _delivery: true | null;
  _delayTimer: unknown;
  _delayDueAt: number;
  _margins: Margin[];
  _scrollMargins: Margin[];
  _root: ObserverTargetLike | null;
  _rootId: number;
  _thresholds: readonly number[];
  _delay: number;
  _trackVisibility: boolean;
  _createdWhileDisabled: boolean;
  _check: (target: ObserverTargetLike, resolve: boolean) => void;
  _checkAll: (resolve: boolean) => void;
  takeRecords: () => ObserverEntry[];
}

interface Outset {
  top: number;
  right: number;
  bottom: number;
  left: number;
}

const active = new Set<ObserverInstance>();
let timer: unknown = null;
let installedWindow: ObserverWindowLike | null = null;
let gate: string | null = null;
let scrollTask: true | null = null;
let setTask: ((callback: () => void, ms?: number) => unknown) | null = null;
let clearTask: ((id: unknown) => void) | null = null;
let forcedBackoffMs = 0;
let lastForcedAt = 0;
let animatingPollCount = 0;
const stats = { free: 0, forced: 0, skipped: 0 };

export function intersectionObserverStats(): { free: number; forced: number; skipped: number } {
  return { ...stats };
}

function zeroRect(): Rect {
  return {
    x: 0,
    y: 0,
    top: 0,
    right: 0,
    bottom: 0,
    left: 0,
    width: 0,
    height: 0,
  };
}

function rect(value: ObserverTargetLike | null): Rect | null {
  try {
    const result = value?.getBoundingClientRect?.();
    if (!result) return null;
    const out: Rect = {
      x: Number(result.x),
      y: Number(result.y),
      top: Number(result.top),
      right: Number(result.right),
      bottom: Number(result.bottom),
      left: Number(result.left),
      width: Number(result.width),
      height: Number(result.height),
    };
    return Object.values(out).every(Number.isFinite) ? out : null;
  } catch {
    return null;
  }
}

function viewport(win: ObserverWindowLike | null): Rect {
  const width = Math.max(0, Number(win?.innerWidth) || 0);
  const height = Math.max(0, Number(win?.innerHeight) || 0);
  return {
    x: 0,
    y: 0,
    top: 0,
    left: 0,
    right: width,
    bottom: height,
    width,
    height,
  };
}

// Entry rects are DOMRectReadOnly when the page has one, matching the WebIDL attribute types.
function toDomRectReadOnly(rectData: Rect | null): Rect | null {
  if (rectData === null) return null;
  const Ctor = Reflect.get(ksGlobal, "DOMRectReadOnly");
  if (typeof Ctor === "function") {
    try {
      const constructed: Rect = Reflect.construct(Ctor, [
        rectData.x,
        rectData.y,
        rectData.width,
        rectData.height,
      ]);
      return constructed;
    } catch {}
  }
  return Object.freeze({
    x: rectData.x,
    y: rectData.y,
    top: rectData.top,
    right: rectData.right,
    bottom: rectData.bottom,
    left: rectData.left,
    width: rectData.width,
    height: rectData.height,
  });
}

function syntaxError(message: string): Error {
  const DOMExceptionConstructor = ksGlobal.DOMException;
  if (typeof DOMExceptionConstructor === "function") {
    return new DOMExceptionConstructor(message, "SyntaxError");
  }
  const error = new Error(message);
  error.name = "SyntaxError";
  return error;
}

function parseMargins(input: unknown): Margin[] {
  const MAX_ROOT_MARGIN_COMPONENTS = 4;
  const CSS_PIXELS_PER_INCH = 96;
  const CSS_CENTIMETERS_PER_INCH = 2.54;
  const CSS_MILLIMETERS_PER_INCH = 25.4;
  const CSS_QUARTER_MILLIMETERS_PER_INCH = 101.6;
  const CSS_POINTS_PER_INCH = 72;
  const CSS_PIXELS_PER_PICA = 16;
  let text: string;
  try {
    text = String(input ?? "0px").trim();
  } catch {
    throw syntaxError("invalid root margin");
  }
  const parts = text ? text.split(/\s+/) : ["0px"];
  if (parts.length > MAX_ROOT_MARGIN_COMPONENTS) {
    throw syntaxError("invalid root margin");
  }
  const values = parts.map((part) => {
    const match = /^([+-]?(?:\d+\.?\d*|\.\d+))(px|cm|mm|q|in|pt|pc|%)$/i.exec(part);
    if (!match) throw syntaxError("invalid root margin");
    if (match[2] === "%") {
      return { value: Number(match[1]), percent: true };
    }
    const pixels = {
      px: 1,
      cm: CSS_PIXELS_PER_INCH / CSS_CENTIMETERS_PER_INCH,
      mm: CSS_PIXELS_PER_INCH / CSS_MILLIMETERS_PER_INCH,
      q: CSS_PIXELS_PER_INCH / CSS_QUARTER_MILLIMETERS_PER_INCH,
      in: CSS_PIXELS_PER_INCH,
      pt: CSS_PIXELS_PER_INCH / CSS_POINTS_PER_INCH,
      pc: CSS_PIXELS_PER_PICA,
    }[match[2].toLowerCase() as "px" | "cm" | "mm" | "q" | "in" | "pt" | "pc"];
    return { value: Math.floor(Number(match[1]) * pixels), percent: false };
  });
  if (values.length === 1) return [values[0], values[0], values[0], values[0]];
  if (values.length === 2) return [values[0], values[1], values[0], values[1]];
  if (values.length === 3) return [values[0], values[1], values[2], values[1]];
  return values;
}

function serializeMargins(values: Margin[]): string {
  return values.map(({ value, percent }) => `${value}${percent ? "%" : "px"}`).join(" ");
}

function parseThresholds(value: unknown): number[] {
  let values: unknown[];
  if (Array.isArray(value)) {
    values = [...value];
  } else if (value === undefined) {
    values = [0];
  } else {
    values = [value];
  }
  if (values.length === 0) values.push(0);
  const thresholds = values.map((item) => {
    const number = Number(item);
    if (Number.isNaN(number)) throw new TypeError("threshold is not a number");
    if (number < 0 || number > 1) {
      throw new RangeError("threshold must be between 0 and 1");
    }
    return number;
  });
  return [...new Set(thresholds)].sort((left, right) => left - right);
}

function defineAttribute(
  prototype: object,
  name: string,
  slot: string,
  map: (value: unknown) => unknown = (value) => value,
): void {
  const getter = function (this: unknown): unknown {
    if (
      this === null ||
      typeof this !== "object" ||
      !Object.prototype.hasOwnProperty.call(this, slot)
    ) {
      throw new TypeError(`Illegal invocation of ${name}`);
    }
    return map(Reflect.get(this, slot));
  };
  try {
    Object.defineProperty(getter, "name", { configurable: true, value: `get ${name}` });
  } catch {}
  Object.defineProperty(prototype, name, {
    configurable: true,
    enumerable: true,
    get: getter,
  });
}

function entryFrom(data: EntryData): ObserverEntry {
  const entry = Object.create(IntersectionObserverEntry.prototype) as ObserverEntry;
  Object.defineProperties(entry, {
    _time: { value: data.time },
    _target: { value: data.target },
    _rootBounds: { value: toDomRectReadOnly(data.rootBounds) },
    _boundingClientRect: { value: toDomRectReadOnly(data.boundingClientRect) },
    _intersectionRect: { value: toDomRectReadOnly(data.intersectionRect) },
    _isIntersecting: { value: data.isIntersecting },
    _isVisible: { value: data.isVisible },
    _intersectionRatio: { value: data.intersectionRatio },
  });
  return entry;
}

export function IntersectionObserverEntry(
  this: unknown,
  init?: IntersectionObserverEntryInitLike,
): void {
  if (!(this instanceof IntersectionObserverEntry)) {
    throw new TypeError("Illegal constructor");
  }
  if (!init || typeof init !== "object") {
    throw new TypeError("IntersectionObserverEntry init is required");
  }
  const required: Array<keyof IntersectionObserverEntryInitLike> = [
    "time",
    "rootBounds",
    "boundingClientRect",
    "intersectionRect",
    "isIntersecting",
    "isVisible",
    "intersectionRatio",
    "target",
  ];
  if (required.some((name) => !(name in init))) {
    throw new TypeError("IntersectionObserverEntry init is missing a required member");
  }
  Object.defineProperties(this as object, {
    _time: { value: Number(init.time) },
    _target: { value: init.target },
    _rootBounds: { value: toDomRectReadOnly(init.rootBounds) },
    _boundingClientRect: { value: toDomRectReadOnly(init.boundingClientRect) },
    _intersectionRect: { value: toDomRectReadOnly(init.intersectionRect) },
    _isIntersecting: { value: Boolean(init.isIntersecting) },
    _isVisible: { value: Boolean(init.isVisible) },
    _intersectionRatio: { value: Number(init.intersectionRatio) },
  });
}

defineAttribute(IntersectionObserverEntry.prototype, "time", "_time");
defineAttribute(IntersectionObserverEntry.prototype, "rootBounds", "_rootBounds");
defineAttribute(IntersectionObserverEntry.prototype, "boundingClientRect", "_boundingClientRect");
defineAttribute(IntersectionObserverEntry.prototype, "intersectionRect", "_intersectionRect");
defineAttribute(IntersectionObserverEntry.prototype, "isIntersecting", "_isIntersecting");
defineAttribute(IntersectionObserverEntry.prototype, "isVisible", "_isVisible");
defineAttribute(IntersectionObserverEntry.prototype, "intersectionRatio", "_intersectionRatio");
defineAttribute(IntersectionObserverEntry.prototype, "target", "_target");
Object.defineProperty(IntersectionObserverEntry.prototype, Symbol.toStringTag, {
  configurable: true,
  value: "IntersectionObserverEntry",
});

function reportCallbackError(win: ObserverWindowLike | null, thrown: unknown): void {
  pushException(thrown, {
    scriptId: "intersection-observer",
    url: "/__ks_intersection_observer.js",
    text: "Uncaught",
  });
  try {
    const message =
      thrown && typeof thrown === "object" && "message" in thrown
        ? `Uncaught ${"name" in thrown ? String(thrown.name) : "Error"}: ${String(thrown.message)}`
        : `Uncaught ${String(thrown)}`;
    const ErrorEventConstructor = ksEventCtors.ErrorEvent || ksGlobal.ErrorEvent;
    if (typeof ErrorEventConstructor === "function") {
      win?.dispatchEvent?.(
        new ErrorEventConstructor("error", {
          message,
          error: thrown,
          cancelable: true,
          bubbles: false,
        }),
      );
    }
  } catch {}
  try {
    console.error("[kitesurf] IntersectionObserver callback threw:", thrown);
  } catch {}
}

function assertObserver(value: unknown): asserts value is ObserverInstance {
  if (!value || !Object.prototype.hasOwnProperty.call(value, "_targets")) {
    throw new TypeError("Illegal invocation");
  }
}

function gateValue(win: ObserverWindowLike | null): string {
  const internal = getInternalState();
  return [
    internal.mutationSeq | 0,
    Number(win?.scrollX) || 0,
    Number(win?.scrollY) || 0,
    Number(win?.innerWidth) || 0,
    Number(win?.innerHeight) || 0,
  ].join("/");
}

function queueTask(callback: () => void): void {
  if (setTask) {
    setTask(callback, 0);
  } else {
    callback();
  }
}

function observerAllowed(observer: ObserverInstance): boolean {
  return !state.scriptExecutionDisabled || observer._createdWhileDisabled;
}

function hasExemptActiveObservers(): boolean {
  for (const observer of active) {
    if (observer._createdWhileDisabled) return true;
  }
  return false;
}

function poll(resetGate = true): void {
  const schedule = setTask;
  if (timer !== null || active.size === 0 || !schedule) return;
  const tick = () => {
    timer = null;
    if (active.size === 0) return;
    if (!state.scriptExecutionDisabled || hasExemptActiveObservers()) {
      recheckIntersectionObservers("poll");
    }
    timer = schedule(tick, POLL_INTERVAL_MS);
  };
  if (resetGate) gate = gateValue(installedWindow);
  timer = schedule(tick, POLL_INTERVAL_MS);
}

function stopPolling(): void {
  if (active.size === 0 && timer !== null) {
    try {
      clearTask?.(timer);
    } catch {}
    timer = null;
  }
}

function layoutCommitted(): boolean {
  return (
    state.dom?.layoutClean() === true &&
    state.paintCacheViewportW === state.paintViewportW &&
    state.paintCacheViewportH === state.paintViewportH
  );
}

function rootBounds(observer: ObserverInstance, win: ObserverWindowLike | null): Rect | null {
  return observer._root && observer._root.nodeType === 1 ? rect(observer._root) : viewport(win);
}

// ---- V2 visibility --------------------------------------------------------

const SHADOW_TOKEN_RE = /[a-z-]+\([^)]*\)|[^\s]+/gi;
const LENGTH_TOKEN_RE = /^[+-]?(?:\d+\.?\d*|\.\d+)(?:px)?$/i;
const CSS_FUNCTION_RE = /[a-z0-9]+\([^)]*\)/g;

function splitCssList(value: string): string[] {
  const parts: string[] = [];
  let depth = 0;
  let start = 0;
  for (let index = 0; index < value.length; index++) {
    const char = value[index];
    if (char === "(") {
      depth++;
    } else if (char === ")") {
      depth = Math.max(0, depth - 1);
    } else if (char === "," && depth === 0) {
      parts.push(value.slice(start, index).trim());
      start = index + 1;
    }
  }
  parts.push(value.slice(start).trim());
  return parts.filter((part) => part !== "");
}

function shadowLengths(shadow: string): number[] {
  const tokens = shadow.match(SHADOW_TOKEN_RE) ?? [];
  const lengths: number[] = [];
  for (const token of tokens) {
    if (!LENGTH_TOKEN_RE.test(token)) continue;
    const number = parseFloat(token);
    if (Number.isFinite(number)) lengths.push(number);
  }
  return lengths;
}

function shadowColorIsTransparent(shadow: string): boolean {
  const lower = shadow.toLowerCase();
  if (/\btransparent\b/.test(lower)) return true;
  const rgba = /rgba\(\s*[^)]*?,\s*([0-9.]+)\s*\)/.exec(lower);
  if (rgba) {
    const alpha = parseFloat(rgba[1]);
    if (Number.isFinite(alpha) && alpha <= 0) return true;
  }
  const hex = /#([0-9a-f]{4}|[0-9a-f]{8})\b/.exec(lower);
  if (hex) {
    const digits = hex[1];
    if (digits.slice(-1) === "0" || digits.slice(-2) === "00") return true;
  }
  return false;
}

// A box-shadow's ink can reach past the border box; only non-inset shadows paint outside it.
export function parseBoxShadowOutset(boxShadow: string): Outset {
  const outset: Outset = { top: 0, right: 0, bottom: 0, left: 0 };
  const value = boxShadow.trim();
  if (value === "" || value.toLowerCase() === "none") return outset;
  for (const shadow of splitCssList(value)) {
    if (/\binset\b/i.test(shadow)) continue;
    if (shadowColorIsTransparent(shadow)) continue;
    const lengths = shadowLengths(shadow);
    if (lengths.length < 2) continue;
    const offsetX = lengths[0];
    const offsetY = lengths[1];
    const blur = Math.max(0, lengths[2] ?? 0);
    const spread = lengths[3] ?? 0;
    const blurOutset = blur * BLUR_OUTSET_FACTOR;
    outset.left = Math.max(outset.left, Math.max(0, -offsetX + spread + blurOutset));
    outset.right = Math.max(outset.right, Math.max(0, offsetX + spread + blurOutset));
    outset.top = Math.max(outset.top, Math.max(0, -offsetY + spread + blurOutset));
    outset.bottom = Math.max(outset.bottom, Math.max(0, offsetY + spread + blurOutset));
  }
  return outset;
}

export function parseTextShadowOutset(textShadow: string): Outset {
  const outset: Outset = { top: 0, right: 0, bottom: 0, left: 0 };
  const value = textShadow.trim();
  if (value === "" || value.toLowerCase() === "none") return outset;
  for (const shadow of splitCssList(value)) {
    if (shadowColorIsTransparent(shadow)) continue;
    const lengths = shadowLengths(shadow);
    if (lengths.length < 2) continue;
    const offsetX = lengths[0];
    const offsetY = lengths[1];
    const blur = Math.max(0, lengths[2] ?? 0);
    const blurOutset = blur * BLUR_OUTSET_FACTOR;
    outset.left = Math.max(outset.left, Math.max(0, -offsetX + blurOutset));
    outset.right = Math.max(outset.right, Math.max(0, offsetX + blurOutset));
    outset.top = Math.max(outset.top, Math.max(0, -offsetY + blurOutset));
    outset.bottom = Math.max(outset.bottom, Math.max(0, offsetY + blurOutset));
  }
  return outset;
}

export function parseBlurOutset(filter: string): number {
  const value = filter.trim();
  if (value === "" || value.toLowerCase() === "none") return 0;
  let maxRadius = 0;
  const re = /blur\(\s*([+-]?(?:\d+\.?\d*|\.\d+))px\s*\)/gi;
  let match: RegExpExecArray | null;
  while ((match = re.exec(value)) !== null) {
    const radius = parseFloat(match[1]);
    if (Number.isFinite(radius) && radius > maxRadius) maxRadius = radius;
  }
  return maxRadius * BLUR_OUTSET_FACTOR;
}

function isTranslationFunction(name: string, args: string): boolean {
  switch (name) {
    case "translate":
    case "translatex":
    case "translatey":
      return true;
    case "translate3d": {
      const parts = args.split(",").map((part) => part.trim());
      if (parts.length !== 3) return false;
      const z = parseFloat(parts[2]);
      return !Number.isFinite(z) || z === 0;
    }
    case "translatez": {
      const z = parseFloat(args);
      return !Number.isFinite(z) || z === 0;
    }
    default:
      return false;
  }
}

// True when a transform changes the painted shape (scale, rotate, skew, perspective). Pure 2D
// translation leaves visibility unchanged, so it is not "effective".
export function isEffectiveVisualTransform(transform: string): boolean {
  const value = transform.trim().toLowerCase();
  if (value === "" || value === "none") return false;
  const matrix = /^matrix\(([^)]*)\)$/.exec(value);
  if (matrix) {
    const parts = matrix[1].split(",").map((part) => Number(part.trim()));
    if (parts.length !== 6 || parts.some((part) => !Number.isFinite(part))) return true;
    const [a, b, c, d] = parts;
    return (
      Math.abs(a - 1) > TRANSFORM_EPSILON ||
      Math.abs(b) > TRANSFORM_EPSILON ||
      Math.abs(c) > TRANSFORM_EPSILON ||
      Math.abs(d - 1) > TRANSFORM_EPSILON
    );
  }
  const matrix3d = /^matrix3d\(([^)]*)\)$/.exec(value);
  if (matrix3d) {
    const parts = matrix3d[1].split(",").map((part) => Number(part.trim()));
    if (parts.length !== 16 || parts.some((part) => !Number.isFinite(part))) return true;
    const identity = [1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1];
    for (let index = 0; index < 16; index++) {
      // m13 and m14 are the translation column; everything else must stay identity.
      if (index === 12 || index === 13) continue;
      if (Math.abs(parts[index] - identity[index]) > TRANSFORM_EPSILON) return true;
    }
    return false;
  }
  const functions = value.match(CSS_FUNCTION_RE);
  if (functions === null) return false;
  return functions.some((entry) => {
    const open = entry.indexOf("(");
    return !isTranslationFunction(entry.slice(0, open), entry.slice(open + 1, -1));
  });
}

function readStyleProperty(
  paint: DomGeometryHandle | null,
  win: ObserverWindowLike | null,
  element: ObserverTargetLike,
  property: string,
): string {
  const nodeId = element._id;
  if (paint && typeof nodeId === "number" && typeof paint.computedStyleValue === "function") {
    try {
      const value = paint.computedStyleValue(nodeId, property);
      if (value !== undefined && value !== null) return String(value);
    } catch {}
  }
  try {
    const style = win?.getComputedStyle?.(element);
    const value = style?.getPropertyValue?.(property);
    if (value !== undefined && value !== null) return String(value);
  } catch {}
  return "";
}

let recheckVisualEffectMemo: Map<number, boolean> | null = null;

function elementHasOwnBlockingVisualEffect(
  paint: DomGeometryHandle | null,
  win: ObserverWindowLike | null,
  current: ObserverTargetLike,
): boolean {
  const opacityText = readStyleProperty(paint, win, current, "opacity").trim();
  if (opacityText !== "") {
    const opacity = parseFloat(opacityText);
    if (Number.isFinite(opacity) && opacity < 1 - TRANSFORM_EPSILON) return true;
  }
  const visibility = readStyleProperty(paint, win, current, "visibility").trim().toLowerCase();
  if (visibility === "hidden" || visibility === "collapse") return true;
  const filter = readStyleProperty(paint, win, current, "filter").trim().toLowerCase();
  if (filter !== "" && filter !== "none") return true;
  const mixBlendMode = readStyleProperty(paint, win, current, "mix-blend-mode")
    .trim()
    .toLowerCase();
  if (mixBlendMode !== "" && mixBlendMode !== "normal") return true;
  const backdropFilter = readStyleProperty(paint, win, current, "backdrop-filter")
    .trim()
    .toLowerCase();
  if (backdropFilter !== "" && backdropFilter !== "none") return true;
  const transform = readStyleProperty(paint, win, current, "transform").trim();
  if (transform !== "" && transform.toLowerCase() !== "none") {
    if (isEffectiveVisualTransform(transform)) return true;
  }
  return false;
}

function hasVisualEffectBlockingVisibility(
  paint: DomGeometryHandle | null,
  win: ObserverWindowLike | null,
  target: ObserverTargetLike,
): boolean {
  const memo = recheckVisualEffectMemo;
  const visitedIds: number[] = [];
  let current: ObserverTargetLike | null = target;
  for (let hops = 0; current !== null && hops < MAX_VISIBILITY_ANCESTOR_HOPS; hops++) {
    const id = current._id;
    if (memo !== null && typeof id === "number") {
      const cached = memo.get(id);
      if (cached !== undefined) {
        for (const seenId of visitedIds) memo.set(seenId, cached);
        return cached;
      }
      visitedIds.push(id);
    }
    if (elementHasOwnBlockingVisualEffect(paint, win, current)) {
      if (memo !== null) {
        for (const seenId of visitedIds) memo.set(seenId, true);
      }
      return true;
    }
    current = current.parentElement ?? current.parentNode?.host ?? null;
  }
  if (memo !== null) {
    for (const seenId of visitedIds) memo.set(seenId, false);
  }
  return false;
}

function isOccluderTransparent(paint: DomGeometryHandle, nodeId: number): boolean {
  const opacityText = paint.computedStyleValue?.(nodeId, "opacity");
  if (opacityText !== undefined && opacityText !== null && opacityText !== "") {
    const opacity = parseFloat(String(opacityText));
    if (Number.isFinite(opacity) && opacity <= TRANSFORM_EPSILON) return true;
  }
  const visibility = String(paint.computedStyleValue?.(nodeId, "visibility") ?? "")
    .trim()
    .toLowerCase();
  if (visibility === "hidden" || visibility === "collapse") return true;
  const display = String(paint.computedStyleValue?.(nodeId, "display") ?? "")
    .trim()
    .toLowerCase();
  return display === "none";
}

function isDescendantNodeId(
  paint: DomGeometryHandle,
  candidateId: number,
  ancestorId: number,
): boolean {
  let current = candidateId;
  for (let hops = 0; hops < MAX_VISIBILITY_ANCESTOR_HOPS; hops++) {
    const parent = paint.parentId?.(current) ?? -1;
    if (parent < 0) {
      const host = paint.shadowHostId?.(current) ?? -1;
      if (host < 0) return false;
      current = host;
      continue;
    }
    if (parent === ancestorId) return true;
    current = parent;
  }
  return false;
}

function occlusionSamplePoints(rectData: Rect): Array<[number, number]> {
  const insetX = Math.min(OCCLUSION_SAMPLE_INSET_MAX_PX, rectData.width / 4);
  const insetY = Math.min(OCCLUSION_SAMPLE_INSET_MAX_PX, rectData.height / 4);
  return [
    [rectData.left + rectData.width / 2, rectData.top + rectData.height / 2],
    [rectData.left + insetX, rectData.top + insetY],
    [rectData.right - insetX, rectData.top + insetY],
    [rectData.left + insetX, rectData.bottom - insetY],
    [rectData.right - insetX, rectData.bottom - insetY],
  ];
}

function isOccludedByElementsFromPoint(
  paint: DomGeometryHandle,
  targetId: number,
  intersectionRect: Rect,
): boolean {
  if (intersectionRect.width <= 0 || intersectionRect.height <= 0) return false;
  if (typeof paint.elementsFromPoint !== "function") return false;
  for (const [x, y] of occlusionSamplePoints(intersectionRect)) {
    let stack: ArrayLike<number>;
    try {
      stack = paint.elementsFromPoint(x, y);
    } catch {
      continue;
    }
    if (!stack || typeof stack.length !== "number") continue;
    for (let index = 0; index < stack.length; index++) {
      const id = Number(stack[index]);
      if (!Number.isFinite(id)) continue;
      // Reaching the target (or one of its descendants) means this point is not covered.
      if (id === targetId || isDescendantNodeId(paint, id, targetId)) break;
      if (!isOccluderTransparent(paint, id)) return true;
    }
  }
  return false;
}

function isAncestorOrSelf(candidate: ObserverTargetLike, target: ObserverTargetLike): boolean {
  let current: ObserverTargetLike | null = target;
  for (let hops = 0; current !== null && hops <= MAX_VISIBILITY_ANCESTOR_HOPS; hops++) {
    if (current === candidate) return true;
    current = current.parentElement ?? current.parentNode?.host ?? null;
  }
  return false;
}

function indexOfNode(list: ArrayLike<ObserverTargetLike>, node: ObserverTargetLike | null): number {
  if (node === null) return -1;
  for (let index = 0; index < list.length; index++) {
    if (list[index] === node) return index;
  }
  return -1;
}

function extractDropShadowArgs(value: string): string[] {
  const results: string[] = [];
  const lower = value.toLowerCase();
  const needle = "drop-shadow(";
  let pos = 0;
  while (pos < lower.length) {
    const idx = lower.indexOf(needle, pos);
    if (idx < 0) break;
    const start = idx + needle.length;
    let depth = 1;
    let i = start;
    while (i < value.length && depth > 0) {
      const ch = value[i];
      if (ch === "(") depth++;
      else if (ch === ")") depth--;
      i++;
    }
    if (depth === 0) {
      results.push(value.slice(start, i - 1));
    }
    pos = i;
  }
  return results;
}

function parseFilterEffect(filter: string): { outset: Outset; hasUrl: boolean } {
  const outset: Outset = { top: 0, right: 0, bottom: 0, left: 0 };
  const value = filter.trim();
  if (value === "" || value.toLowerCase() === "none") return { outset, hasUrl: false };
  const blur = parseBlurOutset(value);
  outset.top = blur;
  outset.right = blur;
  outset.bottom = blur;
  outset.left = blur;
  for (const args of extractDropShadowArgs(value)) {
    if (shadowColorIsTransparent(args)) continue;
    const lengths = shadowLengths(args);
    if (lengths.length < 2) continue;
    const offsetX = lengths[0];
    const offsetY = lengths[1];
    const spread = Math.max(0, lengths[2] ?? 0) * BLUR_OUTSET_FACTOR;
    outset.left = Math.max(outset.left, Math.max(0, -offsetX + spread));
    outset.right = Math.max(outset.right, Math.max(0, offsetX + spread));
    outset.top = Math.max(outset.top, Math.max(0, -offsetY + spread));
    outset.bottom = Math.max(outset.bottom, Math.max(0, offsetY + spread));
  }
  const hasUrl = /\burl\s*\(/i.test(value);
  return { outset, hasUrl };
}

function appendSvgDescendants(
  out: Array<{ element: ObserverTargetLike; later: boolean }>,
  root: ObserverTargetLike,
  later: boolean,
  depth: number,
): void {
  if (depth > 4 || !root.children) return;
  for (let i = 0; i < root.children.length && out.length < MAX_INK_OUTSET_CANDIDATES; i++) {
    const sub = root.children[i];
    if (!sub) continue;
    out.push({ element: sub, later });
    appendSvgDescendants(out, sub, later, depth + 1);
  }
}

function appendCandidates(
  out: Array<{ element: ObserverTargetLike; later: boolean }>,
  children: ArrayLike<ObserverTargetLike>,
  referenceIndex: number,
): void {
  for (let index = 0; index < children.length && out.length < MAX_INK_OUTSET_CANDIDATES; index++) {
    const child = children[index];
    if (!child) continue;
    const later = referenceIndex < 0 ? true : index > referenceIndex;
    out.push({ element: child, later });
    // SVG filter occluders may sit inside `<svg><g><rect>` or `<svg><svg><rect>`;
    // include bounded descendants up to depth 4.
    if (child.localName?.toLowerCase() === "svg") {
      appendSvgDescendants(out, child, later, 1);
    }
  }
}

// Candidates come only from the target's sibling set and its parent's sibling set, so the scan
// is bounded no matter how large the document is.
function collectInkCandidates(
  target: ObserverTargetLike,
): Array<{ element: ObserverTargetLike; later: boolean }> {
  const candidates: Array<{ element: ObserverTargetLike; later: boolean }> = [];
  const parent = target.parentElement ?? null;
  if (parent?.children) {
    appendCandidates(candidates, parent.children, indexOfNode(parent.children, target));
  }
  const grandparent = parent?.parentElement ?? null;
  if (grandparent?.children && candidates.length < MAX_INK_OUTSET_CANDIDATES) {
    appendCandidates(candidates, grandparent.children, indexOfNode(grandparent.children, parent));
  }
  return candidates;
}

function zIndexOf(paint: DomGeometryHandle, element: ObserverTargetLike): number | null {
  const nodeId = element._id;
  if (typeof nodeId !== "number") return null;
  const raw = String(paint.computedStyleValue?.(nodeId, "z-index") ?? "")
    .trim()
    .toLowerCase();
  if (raw === "" || raw === "auto") return null;
  const value = Number(raw);
  return Number.isFinite(value) ? value : null;
}

function inkOutset(
  paint: DomGeometryHandle,
  element: ObserverTargetLike,
): { outset: Outset | null; hasUrlFilter: boolean } {
  const nodeId = element._id;
  if (typeof nodeId !== "number" || typeof paint.computedStyleValue !== "function") {
    return { outset: null, hasUrlFilter: false };
  }
  const cssFilter = String(paint.computedStyleValue(nodeId, "filter") ?? "");
  const inlineFilter = String(element.style?.filter ?? "");
  const attrFilter = String(element.getAttribute?.("filter") ?? "");
  const effectiveFilter =
    cssFilter && cssFilter !== "none" ? cssFilter : inlineFilter || attrFilter;
  const filterEffect = parseFilterEffect(effectiveFilter);
  const box = parseBoxShadowOutset(String(paint.computedStyleValue(nodeId, "box-shadow") ?? ""));
  const text = parseTextShadowOutset(String(paint.computedStyleValue(nodeId, "text-shadow") ?? ""));
  const outset: Outset = {
    top: Math.max(filterEffect.outset.top, box.top, text.top),
    right: Math.max(filterEffect.outset.right, box.right, text.right),
    bottom: Math.max(filterEffect.outset.bottom, box.bottom, text.bottom),
    left: Math.max(filterEffect.outset.left, box.left, text.left),
  };
  const nonZero = outset.top > 0 || outset.right > 0 || outset.bottom > 0 || outset.left > 0;
  return { outset: nonZero ? outset : null, hasUrlFilter: filterEffect.hasUrl };
}

function rectsOverlap(left: Rect, right: Rect): boolean {
  return (
    Math.min(left.right, right.right) > Math.max(left.left, right.left) &&
    Math.min(left.bottom, right.bottom) > Math.max(left.top, right.top)
  );
}

function svgEffectiveRect(element: ObserverTargetLike): Rect | null {
  const direct = rect(element);
  if (direct !== null && (direct.width > 0 || direct.height > 0)) return direct;
  let cur: ObserverTargetLike | null = element.parentElement ?? null;
  let ancestorBox: Rect | null = null;
  for (let hops = 0; cur !== null && hops < 6; hops++) {
    if (cur.localName?.toLowerCase() === "svg") {
      const box = rect(cur);
      if (box !== null && (box.width > 0 || box.height > 0)) {
        ancestorBox = box;
        break;
      }
    }
    cur = cur.parentElement ?? null;
  }
  if (ancestorBox === null) return direct;
  const attrNum = (name: string, fallback: number): number => {
    const raw = element.getAttribute?.(name);
    if (raw === null || raw === undefined || raw === "") return fallback;
    const n = parseFloat(raw);
    return Number.isFinite(n) ? n : fallback;
  };
  const x = ancestorBox.left + attrNum("x", 0);
  const y = ancestorBox.top + attrNum("y", 0);
  const width = Math.max(0, attrNum("width", ancestorBox.width));
  const height = Math.max(0, attrNum("height", ancestorBox.height));
  return { x, y, top: y, left: x, right: x + width, bottom: y + height, width, height };
}

interface GapDecorationSheetScan {
  readonly rawTexts: string[];
  readonly matchingRules: string[];
}

const GAP_DECORATION_INLINE_RE = /\b(?:row|column)?-?rule\s*:/i;
const GAP_DECORATION_SHEET_RE = /\b(?:row|column)-rule\s*:/i;

function scanGapDecorationSheets(ownerDocument: unknown): GapDecorationSheetScan {
  const rawTexts: string[] = [];
  const matchingRules: string[] = [];
  const doc = ownerDocument as
    | {
        styleSheets?: ArrayLike<{
          ownerNode?: { textContent?: string | null } | null;
          cssRules?: ArrayLike<{ cssText?: string }>;
        }>;
      }
    | null
    | undefined;
  const sheets = doc?.styleSheets;
  if (!sheets) return { rawTexts, matchingRules };
  for (let i = 0; i < sheets.length && i < 16; i++) {
    const rawText = sheets[i]?.ownerNode?.textContent;
    if (typeof rawText === "string" && GAP_DECORATION_SHEET_RE.test(rawText)) {
      rawTexts.push(rawText);
    }
    let rules: ArrayLike<{ cssText?: string }> | undefined;
    try {
      rules = sheets[i]?.cssRules;
    } catch {
      continue;
    }
    if (!rules) continue;
    for (let j = 0; j < rules.length && j < 64; j++) {
      const css = String(rules[j]?.cssText ?? "");
      if (GAP_DECORATION_SHEET_RE.test(css)) matchingRules.push(css);
    }
  }
  return { rawTexts, matchingRules };
}

function hasGapDecorationRule(element: ObserverTargetLike, scan: GapDecorationSheetScan): boolean {
  const inline = String(element.getAttribute?.("style") ?? "");
  if (GAP_DECORATION_INLINE_RE.test(inline)) return true;
  if (scan.rawTexts.length === 0 && scan.matchingRules.length === 0) return false;
  const id = element.getAttribute?.("id");
  for (const rawText of scan.rawTexts) {
    if (!id || rawText.includes(`#${id}`)) return true;
  }
  if (id) {
    const idToken = `#${id}`;
    for (const css of scan.matchingRules) {
      if (css.includes(idToken)) return true;
    }
  }
  return false;
}

function hasInkOutsetOccluder(
  paint: DomGeometryHandle,
  target: ObserverTargetLike,
  intersectionRect: Rect,
): boolean {
  const candidates = collectInkCandidates(target);
  if (candidates.length === 0) return false;
  const gapScan = scanGapDecorationSheets(target.ownerDocument);
  const targetZ = zIndexOf(paint, target);
  for (const { element, later } of candidates) {
    if (element === target) continue;
    if (isAncestorOrSelf(element, target)) continue;
    if (target.contains?.(element) === true) continue;
    const candidateZ = zIndexOf(paint, element);
    const targetHigher = targetZ !== null && (candidateZ === null || targetZ > candidateZ);
    const candidateHigher = candidateZ !== null && (targetZ === null || candidateZ > targetZ);
    if (!candidateHigher && !(later && !targetHigher)) continue;
    const nodeId = element._id;
    if (typeof nodeId !== "number") continue;
    if (isOccluderTransparent(paint, nodeId)) continue;
    const box = svgEffectiveRect(element);
    if (box === null) continue;
    const pointerEvents = String(paint.computedStyleValue?.(nodeId, "pointer-events") ?? "")
      .trim()
      .toLowerCase();
    if (pointerEvents === "none" && rectsOverlap(box, intersectionRect)) return true;
    if (hasGapDecorationRule(element, gapScan)) return true;
    const { outset, hasUrlFilter } = inkOutset(paint, element);
    if (hasUrlFilter) return true;
    if (outset === null) continue;
    const ink: Rect = {
      x: box.left - outset.left,
      y: box.top - outset.top,
      top: box.top - outset.top,
      left: box.left - outset.left,
      right: box.right + outset.right,
      bottom: box.bottom + outset.bottom,
      width: box.right + outset.right - (box.left - outset.left),
      height: box.bottom + outset.bottom - (box.top - outset.top),
    };
    if (rectsOverlap(ink, intersectionRect)) return true;
  }
  return false;
}

// O(1) for v1 observers and for a non-intersecting target; the bounded walk runs only for a
// visible v2 observation.
function computeVisibility(
  paint: DomGeometryHandle | null,
  win: ObserverWindowLike | null,
  target: ObserverTargetLike,
  targetId: number,
  intersectionRect: Rect,
): boolean {
  if (hasVisualEffectBlockingVisibility(paint, win, target)) return false;
  if (paint === null) return true;
  if (isOccludedByElementsFromPoint(paint, targetId, intersectionRect)) return false;
  if (hasInkOutsetOccluder(paint, target, intersectionRect)) return false;
  return true;
}

function entryFor(
  observer: ObserverInstance,
  target: ObserverTargetLike,
  win: ObserverWindowLike | null,
  resolve: boolean,
): EntryData | null {
  const fallback = (): EntryData | null =>
    resolve
      ? {
          time: Number(ksGlobal.performance?.now?.()) || Date.now(),
          target,
          rootBounds: rootBounds(observer, win),
          boundingClientRect: zeroRect(),
          intersectionRect: zeroRect(),
          isIntersecting: false,
          isVisible: false,
          intersectionRatio: 0,
        }
      : null;
  const nodeId = target._id;
  if (typeof nodeId !== "number") return fallback();

  const pairs = (margins: Margin[]) =>
    new Float32Array(margins.flatMap(({ value, percent }) => [value, percent ? 1 : 0]));
  const paint: DomGeometryHandle | null = resolve ? ensurePaintDom() : state.dom;
  if (!paint || typeof paint.intersectionGeometry !== "function") return fallback();
  try {
    const geometry = JSON.parse(
      paint.intersectionGeometry(
        nodeId,
        observer._rootId,
        pairs(observer._margins),
        pairs(observer._scrollMargins),
        state.scrollX,
        state.scrollY,
        resolve,
      ),
    ) as IntersectionGeometry;
    if (!geometry?.target || !geometry.intersectionRect) return fallback();
    const intersectionRatio = Number(geometry.intersectionRatio) || 0;
    const isIntersecting =
      Boolean(geometry.isIntersecting) && intersectionRatio >= (observer._thresholds[0] ?? 0);
    const isVisible =
      observer._trackVisibility && isIntersecting
        ? computeVisibility(paint, win, target, nodeId, geometry.intersectionRect)
        : false;
    return {
      time: Number(ksGlobal.performance?.now?.()) || Date.now(),
      target,
      rootBounds: geometry.rootBounds,
      boundingClientRect: geometry.target,
      intersectionRect: geometry.intersectionRect,
      isIntersecting,
      isVisible,
      intersectionRatio,
    };
  } catch {
    invalidatePaintDom();
    return fallback();
  }
}

function crossed(
  previous: ObserverRecord,
  current: EntryData,
  thresholds: readonly number[],
  trackVisibility: boolean,
): boolean {
  if (previous == null) return true;
  if (previous.entry.isIntersecting !== current.isIntersecting) return true;
  if (trackVisibility && previous.entry.isVisible !== current.isVisible) return true;
  const previousRatio = previous.entry.intersectionRatio;
  return thresholds.some(
    (threshold) =>
      (previousRatio < threshold && current.intersectionRatio >= threshold) ||
      (previousRatio >= threshold && current.intersectionRatio < threshold),
  );
}

function clearDelayTimer(observer: ObserverInstance): void {
  if (observer._delayTimer === null) return;
  try {
    clearTask?.(observer._delayTimer);
  } catch {}
  observer._delayTimer = null;
  observer._delayDueAt = Infinity;
}

// A mutation inside the delay window still owes a notification at the trailing edge, so arm one
// timer for the remaining window instead of dropping the update.
function scheduleDelayWake(observer: ObserverInstance, ms: number): void {
  const dueAt = (Number(ksGlobal.performance?.now?.()) || Date.now()) + ms;
  if (observer._delayTimer !== null && observer._delayDueAt <= dueAt) return;
  clearDelayTimer(observer);
  observer._delayDueAt = dueAt;
  const schedule = setTask;
  if (!schedule) return;
  observer._delayTimer = schedule(() => {
    observer._delayTimer = null;
    observer._delayDueAt = Infinity;
    if (!active.has(observer) || !observerAllowed(observer)) return;
    gate = null;
    observer._checkAll(true);
  }, ms);
}

export function runIntersectionObservers(resolve: boolean): void {
  if (active.size === 0) return;
  const previousMemo = recheckVisualEffectMemo;
  recheckVisualEffectMemo = new Map<number, boolean>();
  try {
    for (const observer of active) {
      if (!observerAllowed(observer)) continue;
      observer._checkAll(resolve);
    }
  } finally {
    recheckVisualEffectMemo = previousMemo;
  }
}

export function recheckIntersectionObservers(kind: "frame" | "poll" | "layout"): void {
  if (active.size === 0) return;
  if (kind === "frame" && timer !== null) {
    clearTask?.(timer);
    timer = null;
    poll(false);
  }
  const next = gateValue(installedWindow);
  const animating = state.dom?.isAnimating?.() === true;
  let mustForce = false;
  let forcePoll = false;
  if (next === gate) {
    if (!animating) return;
    if (kind === "layout") return;
    if (kind === "poll") {
      animatingPollCount++;
      if (animatingPollCount % ANIMATING_POLL_RESOLVE_EVERY !== 0) {
        stats.skipped++;
        return;
      }
      // A poll's cadence is its own gate: resolve every second one so an animation advances.
      forcePoll = true;
    }
    // An unchanged gate with a running animation still needs fresh geometry, but only on the
    // forced path so the idle-page fast path stays zero-work.
    mustForce = true;
  }
  if (forcePoll) {
    gate = next;
    stats.forced++;
    runIntersectionObservers(true);
    return;
  }
  if (!mustForce && layoutCommitted()) {
    gate = next;
    forcedBackoffMs = 0;
    stats.free++;
    runIntersectionObservers(false);
    return;
  }
  if (kind === "layout") return;
  const now = Date.now();
  if (now - lastForcedAt < forcedBackoffMs) {
    stats.skipped++;
    return;
  }
  forcedBackoffMs =
    now - lastForcedAt < MAX_FORCED_BACKOFF_MS * 2
      ? Math.min(MAX_FORCED_BACKOFF_MS, Math.max(FRAME_MS, forcedBackoffMs * 2))
      : 0;
  lastForcedAt = now;
  gate = next;
  stats.forced++;
  runIntersectionObservers(true);
}

export function resetIntersectionObserverForTests(): void {
  for (const observer of active) clearDelayTimer(observer);
  active.clear();
  if (timer !== null) {
    try {
      clearTask?.(timer);
    } catch {}
    timer = null;
  }
  gate = null;
  scrollTask = null;
  forcedBackoffMs = 0;
  lastForcedAt = 0;
  animatingPollCount = 0;
  stats.free = 0;
  stats.forced = 0;
  stats.skipped = 0;
}

export function installIntersectionObserver(
  win: unknown,
  schedule: (callback: () => void, ms?: number) => unknown,
  cancel: (id: unknown) => void,
  defineEnumerableProto: (prototype: object, methods: Record<string, Function>) => void,
): void {
  setTask = schedule;
  clearTask = cancel;
  const pageWindow = (win ?? null) as ObserverWindowLike | null;
  if (installedWindow !== pageWindow) {
    installedWindow = pageWindow;
    try {
      pageWindow?.addEventListener?.("scroll", () => {
        if (scrollTask !== null) return;
        scrollTask = true;
        queueTask(() => {
          scrollTask = null;
          gate = null;
          recheckIntersectionObservers("frame");
        });
      });
    } catch {}
  }
  if (typeof globalThis.IntersectionObserver === "function") return;

  const IntersectionObserverImpl = function (
    this: ObserverInstance,
    callback: unknown,
    options?: unknown,
  ): void {
    if (typeof callback !== "function") {
      throw new TypeError("IntersectionObserver callback must be a function");
    }
    if (!(this instanceof IntersectionObserverImpl)) {
      throw new TypeError("Illegal constructor");
    }
    if (
      options !== undefined &&
      options !== null &&
      typeof options !== "object" &&
      typeof options !== "function"
    ) {
      throw new TypeError("IntersectionObserver options must be an object");
    }
    const init = (options ?? {}) as IntersectionObserverInitLike;
    const rootValue = init.root;
    let root: ObserverTargetLike | null = null;
    let rootId = -1;
    if (rootValue !== null && rootValue !== undefined) {
      const candidate = rootValue as ObserverTargetLike;
      if (candidate.nodeType === 1 && typeof candidate._id === "number") {
        root = candidate;
        rootId = candidate._id;
      } else if (candidate.nodeType === 9) {
        root = candidate;
      } else {
        throw new TypeError("root must be an Element or Document");
      }
    }
    const margins = parseMargins(init.rootMargin);
    const scrollMargins = parseMargins(init.scrollMargin);
    const thresholdValues = Object.freeze(parseThresholds(init.threshold));
    const trackVisibility = Boolean(init.trackVisibility);
    let delay = Math.max(0, Math.trunc(Number(init.delay) || 0));
    if (!Number.isFinite(delay)) delay = 0;
    if (trackVisibility && delay < MIN_VISIBILITY_DELAY_MS) delay = MIN_VISIBILITY_DELAY_MS;
    const callbackFn = callback as (entries: ObserverEntry[], observer: ObserverInstance) => void;
    Object.defineProperties(this, {
      _callback: { configurable: true, value: callbackFn },
      _targets: { configurable: true, value: new Map() },
      _pending: { configurable: true, value: [], writable: true },
      _delivery: { configurable: true, value: null, writable: true },
      _delayTimer: { configurable: true, value: null, writable: true },
      _delayDueAt: { configurable: true, value: Infinity, writable: true },
      _margins: { configurable: true, value: margins },
      _scrollMargins: { configurable: true, value: scrollMargins },
      _root: { configurable: true, value: root },
      _rootId: { configurable: true, value: rootId },
      _thresholds: { configurable: true, value: thresholdValues },
      _delay: { configurable: true, value: delay },
      _trackVisibility: { configurable: true, value: trackVisibility },
      _createdWhileDisabled: {
        configurable: true,
        value: state.scriptExecutionDisabled,
      },
    });
  };

  defineAttribute(IntersectionObserverImpl.prototype, "root", "_root");
  defineAttribute(IntersectionObserverImpl.prototype, "rootMargin", "_margins", (value) =>
    serializeMargins(value as Margin[]),
  );
  defineAttribute(IntersectionObserverImpl.prototype, "scrollMargin", "_scrollMargins", (value) =>
    serializeMargins(value as Margin[]),
  );
  defineAttribute(IntersectionObserverImpl.prototype, "thresholds", "_thresholds");
  defineAttribute(IntersectionObserverImpl.prototype, "delay", "_delay");
  defineAttribute(IntersectionObserverImpl.prototype, "trackVisibility", "_trackVisibility");
  Object.defineProperty(IntersectionObserverImpl.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "IntersectionObserver",
  });

  defineEnumerableProto(IntersectionObserverImpl.prototype, {
    observe(this: ObserverInstance, target: ObserverTargetLike): void {
      assertObserver(this);
      if (!target || target.nodeType !== 1) {
        throw new TypeError("target must be an Element");
      }
      if (this._targets.has(target)) return;
      this._targets.set(target, undefined);
      active.add(this);
      gate = null;
      poll();
      queueTask(() => {
        if (this._targets.has(target)) this._check(target, true);
      });
    },
    unobserve(this: ObserverInstance, target: ObserverTargetLike): void {
      assertObserver(this);
      if (arguments.length === 0 || !target || target.nodeType !== 1) {
        throw new TypeError("target must be an Element");
      }
      this._targets.delete(target);
      this._pending = this._pending.filter((entry) => entry.target !== target);
      if (this._targets.size === 0) {
        clearDelayTimer(this);
        active.delete(this);
        stopPolling();
      }
    },
    disconnect(this: ObserverInstance): void {
      assertObserver(this);
      this._targets.clear();
      this._pending.length = 0;
      clearDelayTimer(this);
      active.delete(this);
      stopPolling();
    },
    takeRecords(this: ObserverInstance): ObserverEntry[] {
      assertObserver(this);
      const records = this._pending;
      this._pending = [];
      return records;
    },
  });

  Object.defineProperties(IntersectionObserverImpl.prototype, {
    _check: {
      configurable: true,
      value: function (this: ObserverInstance, target: ObserverTargetLike, resolve: boolean): void {
        if (!this._targets.has(target)) return;
        const previous = this._targets.get(target);
        if (this._root == null && target.ownerDocument?.defaultView == null) {
          this._targets.set(target, null);
          return;
        }
        const current = entryFor(this, target, pageWindow, resolve);
        if (current === null) return;
        let notify: boolean;
        if (previous == null) {
          // The first observation is never delayed.
          notify = true;
        } else if (this._delay > 0) {
          const elapsed = current.time - previous.lastNotifiedTime;
          if (elapsed <= this._delay) {
            scheduleDelayWake(this, Math.max(1, Math.ceil(this._delay - elapsed) + 1));
            return;
          }
          notify = crossed(previous, current, this._thresholds, this._trackVisibility);
        } else {
          notify = crossed(previous, current, this._thresholds, this._trackVisibility);
        }
        this._targets.set(target, {
          entry: current,
          lastNotifiedTime: notify ? current.time : (previous?.lastNotifiedTime ?? current.time),
        });
        if (!notify) return;
        this._pending.push(entryFrom(current));
        if (this._delivery !== null) return;
        this._delivery = true;
        queueTask(() => {
          this._delivery = null;
          if (!observerAllowed(this)) return;
          const records = this.takeRecords();
          if (records.length === 0) return;
          try {
            this._callback.call(this, records, this);
          } catch (error) {
            reportCallbackError(pageWindow, error);
          }
        });
      },
    },
    _checkAll: {
      configurable: true,
      value: function (this: ObserverInstance, resolve: boolean): void {
        for (const [target, previous] of this._targets) {
          if (previous !== undefined) this._check(target, resolve);
        }
      },
    },
  });

  Object.defineProperty(IntersectionObserverImpl, "length", { value: 1 });
  Object.defineProperty(IntersectionObserverImpl, "name", {
    configurable: true,
    value: "IntersectionObserver",
  });
  Object.defineProperty(IntersectionObserverImpl, "prototype", { writable: false });
  Object.defineProperty(IntersectionObserverEntry, "prototype", { writable: false });
  const publish = (name: string, value: unknown): void => {
    const descriptor = {
      configurable: true,
      enumerable: false,
      writable: true,
      value,
    };
    if (win && win !== globalThis) {
      try {
        Object.defineProperty(win as object, name, descriptor);
      } catch {}
    }
    try {
      Object.defineProperty(globalThis, name, descriptor);
    } catch {
      ksGlobalByKey[name] = value;
    }
  };
  publish("IntersectionObserverEntry", IntersectionObserverEntry);
  publish("IntersectionObserver", IntersectionObserverImpl);
}
