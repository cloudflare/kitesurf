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

const MAX_VISIBILITY_ANCESTOR_HOPS = 256;
const ANIMATING_POLL_RESOLVE_EVERY = 2;
const OCCLUSION_SAMPLE_INSET_MAX_PX = 1;

type Margin = { value: number; percent: boolean };

type EntryData = {
  time: number;
  target: any;
  rootBounds: Rect | null;
  boundingClientRect: Rect;
  intersectionRect: Rect;
  isIntersecting: boolean;
  isVisible: boolean;
  intersectionRatio: number;
};

type IntersectionGeometry = {
  target: Rect;
  rootBounds: Rect | null;
  intersectionRect: Rect;
  isIntersecting: boolean;
  intersectionRatio: number;
  isVisible?: boolean;
};

type TargetRecord = { entry: EntryData; lastNotifiedTime: number };
type ObserverRecord = TargetRecord | null | undefined;

type VisibilityElement = {
  _id?: number;
  parentElement?: VisibilityElement | null;
  parentNode?: { host?: VisibilityElement | null } | null;
};

type VisibilityPaint = {
  computedStyleValue?: (id: number, name: string) => string | undefined;
  elementsFromPoint?: (x: number, y: number) => ArrayLike<number>;
  parentId?: (id: number) => number;
  shadowHostId?: (id: number) => number;
};

type ObserverInstance = {
  _callback: (entries: any[], observer: any) => void;
  _targets: Map<any, ObserverRecord>;
  _pending: any[];
  _delivery: true | null;
  _delayTimer: unknown;
  _delayDueAt: number;
  _margins: Margin[];
  _scrollMargins: Margin[];
  _root: any;
  _rootId: number;
  _thresholds: readonly number[];
  _delay: number;
  _trackVisibility: boolean;
  _createdWhileDisabled: boolean;
  _check: (target: any, resolve: boolean) => void;
  _checkAll: (resolve: boolean) => void;
  takeRecords: () => any[];
};

const active = new Set<ObserverInstance>();
let timer: unknown = null;
let installedWindow: any = null;
let gate: string | null = null;
let scrollTask: true | null = null;
let setTask: ((callback: () => void, ms?: number) => unknown) | null = null;
let clearTask: ((id: unknown) => void) | null = null;
let forcedBackoffMs = 0;
let lastForcedAt = 0;
let animatingPollCount = 0;
let recheckVisualEffectMemo: Map<number, boolean> | null = null;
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

function rect(value: any): Rect | null {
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

function viewport(win: any): Rect {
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
  map: (value: any) => unknown = (value) => value,
): void {
  const getter = function (this: any): unknown {
    if (!this || !Object.prototype.hasOwnProperty.call(this, slot)) {
      throw new TypeError(`Illegal invocation of ${name}`);
    }
    return map(this[slot]);
  };
  try {
    Object.defineProperty(getter, "name", { configurable: true, value: `get ${name}` });
  } catch {
    // The getter name property may not be configurable.
  }
  Object.defineProperty(prototype, name, {
    configurable: true,
    enumerable: true,
    get: getter,
  });
}

function toDomRectReadOnly(rectData: Rect | null): Rect | null {
  if (rectData === null) return null;
  const Ctor = Reflect.get(ksGlobal, "DOMRectReadOnly");
  if (typeof Ctor === "function") {
    try {
      return Reflect.construct(Ctor, [rectData.x, rectData.y, rectData.width, rectData.height]);
    } catch {
      // A page-supplied DOMRectReadOnly constructor may throw.
    }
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

function entryFrom(data: EntryData): EntryData {
  const entry = Object.create(IntersectionObserverEntry.prototype);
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

export function IntersectionObserverEntry(this: any, init?: any): void {
  if (!(this instanceof IntersectionObserverEntry)) {
    throw new TypeError("Illegal constructor");
  }
  if (!init || typeof init !== "object") {
    throw new TypeError("IntersectionObserverEntry init is required");
  }
  const required = [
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
  Object.defineProperties(this, {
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
function reportCallbackError(win: any, thrown: unknown): void {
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
  } catch {
    // Page ErrorEvent construction or dispatch may throw.
  }
  try {
    console.error("[kitesurf] IntersectionObserver callback threw:", thrown);
  } catch {
    // A page console implementation may throw.
  }
}

function assertObserver(value: unknown): asserts value is ObserverInstance {
  if (!value || !Object.prototype.hasOwnProperty.call(value, "_targets")) {
    throw new TypeError("Illegal invocation");
  }
}

function gateValue(win: any): string {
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
    } catch {
      // Page timer implementations may throw while clearing a stale id.
    }
    timer = null;
  }
}

function rootBounds(observer: ObserverInstance, win: any): Rect | null {
  return observer._root && observer._root.nodeType === 1 ? rect(observer._root) : viewport(win);
}

function entryFor(
  observer: ObserverInstance,
  target: any,
  win: any,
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
  const nodeId = target?._id;
  if (typeof nodeId !== "number") return fallback();

  const pairs = (margins: Margin[]) =>
    new Float32Array(margins.flatMap(({ value, percent }) => [value, percent ? 1 : 0]));
  const paint = resolve ? ensurePaintDom() : state.dom;
  if (!paint || typeof paint.intersectionGeometry !== "function") return fallback();
  try {
    const geometry: IntersectionGeometry = JSON.parse(
      paint.intersectionGeometry(
        nodeId,
        observer._rootId,
        pairs(observer._margins),
        pairs(observer._scrollMargins),
        state.scrollX,
        state.scrollY,
        resolve,
      ),
    );
    if (!geometry?.target || !geometry.intersectionRect) return fallback();
    const intersectionRatio = Number(geometry.intersectionRatio) || 0;
    const isIntersecting =
      Boolean(geometry.isIntersecting) && intersectionRatio >= (observer._thresholds[0] ?? 0);
    return {
      time: Number(ksGlobal.performance?.now?.()) || Date.now(),
      target,
      rootBounds: geometry.rootBounds,
      boundingClientRect: geometry.target,
      intersectionRect: geometry.intersectionRect,
      isIntersecting,
      isVisible:
        observer._trackVisibility && isIntersecting
          ? computeVisibility(paint, target, nodeId, geometry.intersectionRect)
          : false,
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

function readStyle(
  paint: VisibilityPaint | null,
  element: VisibilityElement,
  property: string,
): string {
  const id = element._id;
  if (paint === null || typeof id !== "number") return "";
  if (typeof paint.computedStyleValue !== "function") return "";
  try {
    const value = paint.computedStyleValue(id, property);
    return value === undefined || value === null ? "" : String(value);
  } catch {
    // A page paint computed-style read may throw.
    return "";
  }
}

// Computed transforms serialize as matrix() or matrix3d(); matrix3d() is emitted only for
// non-affine transforms, so it is always an effective transform here.
function hasEffectiveTransform(transform: string): boolean {
  const value = transform.trim().toLowerCase();
  if (value === "" || value === "none") return false;
  const matrix = /^matrix\(([^)]*)\)$/.exec(value);
  if (!matrix) return true;
  const parts = matrix[1].split(",").map((part) => Number(part.trim()));
  if (parts.length !== 6 || parts.some((part) => !Number.isFinite(part))) return true;
  return (
    Math.abs(parts[0] - 1) > 1e-4 ||
    Math.abs(parts[1]) > 1e-4 ||
    Math.abs(parts[2]) > 1e-4 ||
    Math.abs(parts[3] - 1) > 1e-4
  );
}

function blockingVisualEffect(paint: VisibilityPaint | null, element: VisibilityElement): boolean {
  const read = (property: string): string =>
    readStyle(paint, element, property).trim().toLowerCase();
  const opacity = parseFloat(read("opacity"));
  if (Number.isFinite(opacity) && opacity < 1 - 1e-4) return true;
  const visibility = read("visibility");
  if (visibility === "hidden" || visibility === "collapse") return true;
  for (const property of ["filter", "backdrop-filter"]) {
    const value = read(property);
    if (value !== "" && value !== "none") return true;
  }
  const blend = read("mix-blend-mode");
  if (blend !== "" && blend !== "normal") return true;
  return hasEffectiveTransform(read("transform"));
}

function visualEffectBlocksVisibility(
  paint: VisibilityPaint | null,
  target: VisibilityElement,
): boolean {
  const memo = recheckVisualEffectMemo;
  const visitedIds: number[] = [];
  const remember = (value: boolean): boolean => {
    if (memo !== null) for (const id of visitedIds) memo.set(id, value);
    return value;
  };
  let current: VisibilityElement | null = target;
  for (let hops = 0; current !== null && hops < MAX_VISIBILITY_ANCESTOR_HOPS; hops++) {
    const id = current._id;
    if (memo !== null && typeof id === "number") {
      const cached = memo.get(id);
      if (cached !== undefined) return remember(cached);
      visitedIds.push(id);
    }
    if (blockingVisualEffect(paint, current)) return remember(true);
    current = current.parentElement ?? current.parentNode?.host ?? null;
  }
  return remember(false);
}

function paintStyle(paint: VisibilityPaint, nodeId: number, name: string): string {
  return String(paint.computedStyleValue?.(nodeId, name) ?? "");
}

function occluderTransparent(paint: VisibilityPaint, nodeId: number): boolean {
  const opacity = parseFloat(paintStyle(paint, nodeId, "opacity"));
  if (Number.isFinite(opacity) && opacity <= 1e-4) return true;
  const visibility = paintStyle(paint, nodeId, "visibility").trim().toLowerCase();
  if (visibility === "hidden" || visibility === "collapse") return true;
  return paintStyle(paint, nodeId, "display").trim().toLowerCase() === "none";
}

function isDescendantNodeId(
  paint: VisibilityPaint,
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

function occludedByStack(
  paint: VisibilityPaint,
  targetId: number,
  intersectionRect: Rect,
): boolean | null {
  if (intersectionRect.width <= 0 || intersectionRect.height <= 0) return false;
  if (typeof paint.elementsFromPoint !== "function") return null;
  const insetX = Math.min(OCCLUSION_SAMPLE_INSET_MAX_PX, intersectionRect.width / 4);
  const insetY = Math.min(OCCLUSION_SAMPLE_INSET_MAX_PX, intersectionRect.height / 4);
  const points = [
    [
      intersectionRect.left + intersectionRect.width / 2,
      intersectionRect.top + intersectionRect.height / 2,
    ],
    [intersectionRect.left + insetX, intersectionRect.top + insetY],
    [intersectionRect.right - insetX, intersectionRect.top + insetY],
    [intersectionRect.left + insetX, intersectionRect.bottom - insetY],
    [intersectionRect.right - insetX, intersectionRect.bottom - insetY],
  ];
  for (const [x, y] of points) {
    let stack: ArrayLike<number>;
    try {
      stack = paint.elementsFromPoint(x, y);
    } catch {
      // Occlusion cannot be checked when the hit-test read fails.
      return null;
    }
    if (!stack || typeof stack.length !== "number") return null;
    for (let index = 0; index < stack.length; index++) {
      const id = Number(stack[index]);
      if (!Number.isFinite(id)) continue;
      if (id === targetId || isDescendantNodeId(paint, id, targetId)) break;
      if (!occluderTransparent(paint, id)) return true;
    }
  }
  return false;
}
// Shadows and filters from other elements are not considered: only the target's ancestor
// effects and the hit-test stack can decide visibility.
function computeVisibility(
  paint: VisibilityPaint | null,
  target: VisibilityElement,
  targetId: number,
  intersectionRect: Rect,
): boolean {
  if (paint === null) return false;
  if (visualEffectBlocksVisibility(paint, target)) return false;
  return occludedByStack(paint, targetId, intersectionRect) === false;
}
function clearDelayTimer(observer: ObserverInstance): void {
  if (observer._delayTimer === null) return;
  try {
    clearTask?.(observer._delayTimer);
  } catch {
    // Page timer implementations may throw while clearing a stale id.
  }
  observer._delayTimer = null;
  observer._delayDueAt = Infinity;
}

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
  if (next === gate) {
    if (!animating || kind === "layout") return;
    if (kind === "poll") {
      animatingPollCount++;
      if (animatingPollCount % ANIMATING_POLL_RESOLVE_EVERY !== 0) {
        stats.skipped++;
        return;
      }
      gate = next;
      stats.forced++;
      runIntersectionObservers(true);
      return;
    }
  } else if (
    state.dom?.layoutClean() === true &&
    state.paintCacheViewportW === state.paintViewportW &&
    state.paintCacheViewportH === state.paintViewportH
  ) {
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
  win: any,
  schedule: (callback: () => void, ms?: number) => unknown,
  cancel: (id: unknown) => void,
  defineEnumerableProto: (prototype: object, methods: Record<string, Function>) => void,
): void {
  setTask = schedule;
  clearTask = cancel;
  if (installedWindow !== win) {
    installedWindow = win;
    try {
      win?.addEventListener?.("scroll", () => {
        if (scrollTask !== null) return;
        scrollTask = true;
        queueTask(() => {
          scrollTask = null;
          gate = null;
          recheckIntersectionObservers("frame");
        });
      });
    } catch {
      // The window may reject adding the scroll listener.
    }
  }
  if (typeof globalThis.IntersectionObserver === "function") return;

  const IntersectionObserverImpl = function (
    this: ObserverInstance,
    callback: unknown,
    options?: any,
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
    const init = options == null ? {} : Object(options);
    const rootValue = init.root;
    let root = null;
    let rootId = -1;
    if (rootValue !== null && rootValue !== undefined) {
      if (rootValue.nodeType === 1 && typeof rootValue._id === "number") {
        root = rootValue;
        rootId = rootValue._id;
      } else if (rootValue.nodeType === 9) {
        root = rootValue;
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
    Object.defineProperties(this, {
      _callback: { configurable: true, value: callback },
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
  } as any;

  defineAttribute(IntersectionObserverImpl.prototype, "root", "_root");
  defineAttribute(IntersectionObserverImpl.prototype, "rootMargin", "_margins", serializeMargins);
  defineAttribute(
    IntersectionObserverImpl.prototype,
    "scrollMargin",
    "_scrollMargins",
    serializeMargins,
  );
  defineAttribute(IntersectionObserverImpl.prototype, "thresholds", "_thresholds");
  defineAttribute(IntersectionObserverImpl.prototype, "delay", "_delay");
  defineAttribute(IntersectionObserverImpl.prototype, "trackVisibility", "_trackVisibility");
  Object.defineProperty(IntersectionObserverImpl.prototype, Symbol.toStringTag, {
    configurable: true,
    value: "IntersectionObserver",
  });

  defineEnumerableProto(IntersectionObserverImpl.prototype, {
    observe(this: ObserverInstance, target: any): void {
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
    unobserve(this: ObserverInstance, target: any): void {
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
    takeRecords(this: ObserverInstance): any[] {
      assertObserver(this);
      const records = this._pending;
      this._pending = [];
      return records;
    },
  });

  Object.defineProperties(IntersectionObserverImpl.prototype, {
    _check: {
      configurable: true,
      value: function (this: ObserverInstance, target: any, resolve: boolean): void {
        if (!this._targets.has(target)) return;
        const previous = this._targets.get(target);
        if (this._root == null && target.ownerDocument?.defaultView == null) {
          this._targets.set(target, null);
          return;
        }
        const current = entryFor(this, target, win, resolve);
        if (current === null) return;
        let notify = true;
        if (previous != null) {
          if (this._delay > 0) {
            const elapsed = current.time - previous.lastNotifiedTime;
            if (elapsed < this._delay) {
              scheduleDelayWake(this, Math.ceil(this._delay - elapsed));
              return;
            }
          }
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
            reportCallbackError(win, error);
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
        Object.defineProperty(win, name, descriptor);
      } catch {
        // The window may reject redefining a global property.
      }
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
