// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the page ResizeObserver interfaces and the spec delivery loop: depth-limited
// broadcast passes, the loop-error notification, and a poll that re-measures only when the
// layout could have moved.

import { pushException } from "./exception-buffer.ts";
import { getInternalState } from "./internal-state.js";
import { ensurePaintDom, invalidatePaintDom } from "./paint.ts";
import { ksEventCtors, ksGlobal, ksGlobalByKey, state } from "./state.ts";

export type ResizeObserverBoxOptions = "content-box" | "border-box" | "device-pixel-content-box";

const MAX_NODE_DEPTH = 4096;
const MAX_DELIVERY_ITERATIONS = 64;
const MAX_ZOOM_ANCESTOR_HOPS = 64;
const RESIZE_OBSERVER_POLL_INTERVAL_MS = 250;
// A poll on a clean layout reads the committed boxes, since a resolve re-cascades every running
// animation. Every 4th poll on an animating page resolves anyway, so a size only an animation
// moves lands within about 1 s.
const RESIZE_OBSERVER_ANIMATING_RESOLVE_EVERY = 4;
const RESIZE_OBSERVER_NEXT_FRAME_MS = 16;
const LOOP_ERROR_MESSAGE = "ResizeObserver loop completed with undelivered notifications.";
const ILLEGAL_INVOCATION = "Illegal invocation";

// A replaced element lays out even at display: inline, so it keeps a box.
const REPLACED_ELEMENT_TAGS = new Set([
  "IMG",
  "INPUT",
  "TEXTAREA",
  "SELECT",
  "BUTTON",
  "CANVAS",
  "VIDEO",
  "AUDIO",
  "IFRAME",
  "OBJECT",
  "EMBED",
  "SVG",
  "PROGRESS",
  "METER",
  "HR",
]);

interface Size {
  inlineSize: number;
  blockSize: number;
}

interface MeasuredBoxes {
  contentWidth: number;
  contentHeight: number;
  borderWidth: number;
  borderHeight: number;
  paddingLeft: number;
  paddingTop: number;
  vertical: boolean;
  dpr: number;
  zoom: number;
}

interface Observation {
  target: unknown;
  observedBox: ResizeObserverBoxOptions;
  lastReportedSize: Size | null;
}

interface ActiveObservation {
  obs: Observation;
  boxes: MeasuredBoxes;
  targetDepth: number;
}

interface ObserverState {
  instance: object;
  callback: (entries: object[], observer: object) => void;
  observations: Map<unknown, Observation>;
  activeTargets: ActiveObservation[];
  hasSkipped: boolean;
  createdWhileDisabled: boolean;
}

interface EntryData {
  target: unknown;
  contentRect: object;
  borderBoxSize: readonly object[];
  contentBoxSize: readonly object[];
  devicePixelContentBoxSize: readonly object[];
}

// getComputedStyle's result: direct property reads when the shim proxies it, otherwise the
// getPropertyValue accessor.
interface StyleLike {
  [property: string]: unknown;
  getPropertyValue?: (name: string) => string;
}

interface ErrorEventInitLike {
  message: string;
  error: unknown;
  filename?: string;
  lineno?: number;
  colno?: number;
  cancelable?: boolean;
  bubbles?: boolean;
}

const SIZE_TOKEN = Symbol("kitesurfResizeObserverSize");
const ENTRY_TOKEN = Symbol("kitesurfResizeObserverEntry");

let sizeData = new WeakMap<object, Size>();
let entryData = new WeakMap<object, EntryData>();
const observerStates = new WeakMap<object, ObserverState>();

const activeObservers = new Set<ObserverState>();
const stats = { free: 0, forced: 0, skipped: 0 };

let installedWindow: unknown = null;
let setTask: ((callback: () => void, ms?: number) => unknown) | null = null;
let clearTask: ((id: unknown) => void) | null = null;
let pollTimer: unknown = null;
let polledEpoch = -1;
let pollCount = 0;
let hasPendingInitial = false;
let hasScheduledNextFrame = false;
let immediateScheduled = false;
let delivering = false;
let resolveWarned = false;

function readProperty(target: unknown, key: string): unknown {
  if (target === null || (typeof target !== "object" && typeof target !== "function")) {
    return undefined;
  }
  return Reflect.get(target, key);
}

function isElement(value: unknown): value is object {
  return value !== null && typeof value === "object" && Reflect.get(value, "nodeType") === 1;
}

function isReplacedElement(target: unknown): boolean {
  const tagName = readProperty(target, "tagName");
  return typeof tagName === "string" && REPLACED_ELEMENT_TAGS.has(tagName.toUpperCase());
}

function isCssomTarget(
  target: unknown,
): target is { getBoundingClientRect(): { width: number; height: number } } {
  return (
    target !== null &&
    typeof target === "object" &&
    typeof Reflect.get(target, "getBoundingClientRect") === "function"
  );
}

function parsePixels(value: string): number {
  const pixels = parseFloat(value);
  return Number.isFinite(pixels) ? pixels : 0;
}

function parseZoom(value: string): number {
  if (!value || value === "normal") return 1;
  const zoom = parseFloat(value);
  return Number.isFinite(zoom) && zoom > 0 ? zoom : 1;
}

function computedStyleOf(target: unknown): StyleLike | null {
  const win = installedWindow as { getComputedStyle?: (element: unknown) => unknown } | null;
  if (typeof win?.getComputedStyle === "function") {
    try {
      const style = win.getComputedStyle(target);
      if (style !== null && typeof style === "object") return style as StyleLike;
    } catch {}
  }
  if (typeof ksGlobal.getComputedStyle === "function") {
    try {
      const style = ksGlobal.getComputedStyle(target as object);
      if (style !== null && typeof style === "object") return style as StyleLike;
    } catch {}
  }
  return null;
}

// Direct property reads cover the shim's proxied style object; the accessor covers a real
// CSSStyleDeclaration, whose camelCase members are typed strings on the prototype.
function styleValue(style: StyleLike | null, camelCase: string, cssName: string): string {
  if (style === null) return "";
  const direct = style[camelCase];
  if (typeof direct === "string") return direct;
  const dashed = style[cssName];
  if (typeof dashed === "string") return dashed;
  try {
    return style.getPropertyValue?.(cssName) ?? "";
  } catch {
    return "";
  }
}

// CSS zoom multiplies down the tree, so an ancestor's zoom scales a descendant's device pixels.
// Reading every ancestor's computed style would cost a style resolution per hop, so the walk
// only runs when the target reports a zoom or an inline zoom exists above it.
function hasInlineZoom(target: unknown): boolean {
  let current = target;
  let hops = 0;
  while (current !== null && typeof current === "object" && hops < MAX_ZOOM_ANCESTOR_HOPS) {
    const style = readProperty(current, "style");
    if (style !== null && typeof style === "object") {
      const zoom = readProperty(style, "zoom");
      if (zoom !== undefined && zoom !== "") return true;
    }
    current = readProperty(current, "parentElement");
    hops++;
  }
  return false;
}

function effectiveZoom(
  target: unknown,
  style: StyleLike | null,
  zoomCache?: Map<object, number>,
): number {
  const own = parseZoom(styleValue(style, "zoom", "zoom"));
  if (own === 1 && !hasInlineZoom(target)) return 1;
  let zoom = own;
  let current = readProperty(target, "parentElement");
  let hops = 0;
  while (current !== null && typeof current === "object" && hops < MAX_ZOOM_ANCESTOR_HOPS) {
    let ancestorZoom = zoomCache?.get(current);
    if (ancestorZoom === undefined) {
      ancestorZoom = parseZoom(styleValue(computedStyleOf(current), "zoom", "zoom"));
      zoomCache?.set(current, ancestorZoom);
    }
    zoom *= ancestorZoom;
    current = readProperty(current, "parentElement");
    hops++;
  }
  return zoom;
}

// The CSSOM path: the border box is the bounding rect and the content box is the padding box
// minus its computed padding. It only runs for a target the layout cannot answer for.
function measureBoxesFromCssom(
  target: unknown,
): Pick<MeasuredBoxes, "contentWidth" | "contentHeight" | "borderWidth" | "borderHeight"> {
  let borderWidth = 0;
  let borderHeight = 0;
  let contentWidth = 0;
  let contentHeight = 0;
  if (isCssomTarget(target)) {
    try {
      const rect = target.getBoundingClientRect();
      borderWidth = Number(rect.width) || 0;
      borderHeight = Number(rect.height) || 0;
      contentWidth = borderWidth;
      contentHeight = borderHeight;
      const style = computedStyleOf(target);
      const clientWidth = readProperty(target, "clientWidth");
      if (style !== null && typeof clientWidth === "number" && clientWidth > 0) {
        contentWidth = Math.max(
          0,
          clientWidth -
            parsePixels(styleValue(style, "paddingLeft", "padding-left")) -
            parsePixels(styleValue(style, "paddingRight", "padding-right")),
        );
        contentHeight = Math.max(
          0,
          (Number(readProperty(target, "clientHeight")) || 0) -
            parsePixels(styleValue(style, "paddingTop", "padding-top")) -
            parsePixels(styleValue(style, "paddingBottom", "padding-bottom")),
        );
      }
    } catch {}
  }
  return { contentWidth, contentHeight, borderWidth, borderHeight };
}

function layoutCommitted(): boolean {
  return (
    state.dom?.layoutClean() === true &&
    state.paintCacheViewportW === state.paintViewportW &&
    state.paintCacheViewportH === state.paintViewportH
  );
}

interface CachedTargetStyle {
  readonly inlineNonReplaced: boolean;
  readonly paddingLeft: number;
  readonly paddingTop: number;
  readonly vertical: boolean;
  readonly zoom: number;
  readonly width: number;
  readonly height: number;
  readonly epoch: number;
  readonly mutationSeq: number;
}
const cachedTargetStyles = new WeakMap<object, CachedTargetStyle>();

function measureBoxes(
  target: unknown,
  forceResolve: boolean,
  zoomCache?: Map<object, number>,
): MeasuredBoxes {
  const dpr =
    Number(readProperty(installedWindow, "devicePixelRatio") ?? ksGlobalByKey.devicePixelRatio) ||
    1;
  if (readProperty(target, "isConnected") !== true) {
    return {
      contentWidth: 0,
      contentHeight: 0,
      borderWidth: 0,
      borderHeight: 0,
      paddingLeft: 0,
      paddingTop: 0,
      vertical: false,
      dpr,
      zoom: 1,
    };
  }

  let contentWidth = 0;
  let contentHeight = 0;
  let borderWidth = 0;
  let borderHeight = 0;
  let measured = false;
  let resolvedLayout = forceResolve;
  const nodeId = readProperty(target, "_id");
  if (typeof nodeId === "number") {
    const resolve = forceResolve || !layoutCommitted();
    resolvedLayout = resolve;
    try {
      const dom = resolve ? ensurePaintDom() : state.dom;
      const boxes = dom?.resizeObserverBoxes(nodeId, resolve);
      if (boxes !== undefined && boxes.length >= 4) {
        contentWidth = boxes[0];
        contentHeight = boxes[1];
        borderWidth = boxes[2];
        borderHeight = boxes[3];
        measured = true;
      }
    } catch (error) {
      // A panicked resolve has already recovered; the CSSOM read below measures what it left.
      // Warn once so a broken measurement is not silent.
      if (!resolveWarned) console.warn("[kitesurf] ResizeObserver: layout failed", error);
      resolveWarned = true;
      invalidatePaintDom();
    }
  }
  if (!measured) {
    const cssom = measureBoxesFromCssom(target);
    contentWidth = cssom.contentWidth;
    contentHeight = cssom.contentHeight;
    borderWidth = cssom.borderWidth;
    borderHeight = cssom.borderHeight;
  }

  // On clean non-forced polls whose layout epoch, mutation count, and border box have not
  // changed, avoid getComputedStyle(), which would trigger an extra style/layout resolve on pages
  // with unrelated infinite animations.
  const currentEpoch = state.dom?.layoutEpoch() ?? -1;
  const currentMutationSeq = getInternalState().mutationSeq | 0;
  const cachedStyle =
    !resolvedLayout && measured && target !== null && typeof target === "object"
      ? cachedTargetStyles.get(target)
      : undefined;
  if (
    cachedStyle !== undefined &&
    cachedStyle.epoch === currentEpoch &&
    cachedStyle.mutationSeq === currentMutationSeq &&
    cachedStyle.width === borderWidth &&
    cachedStyle.height === borderHeight
  ) {
    if (cachedStyle.inlineNonReplaced) {
      contentWidth = 0;
      contentHeight = 0;
      borderWidth = 0;
      borderHeight = 0;
    }
    return {
      contentWidth,
      contentHeight,
      borderWidth,
      borderHeight,
      paddingLeft: cachedStyle.paddingLeft,
      paddingTop: cachedStyle.paddingTop,
      vertical: cachedStyle.vertical,
      dpr,
      zoom: cachedStyle.zoom,
    };
  }

  const style = computedStyleOf(target);
  const inlineNonReplaced =
    styleValue(style, "display", "display") === "inline" && !isReplacedElement(target);
  if (inlineNonReplaced) {
    contentWidth = 0;
    contentHeight = 0;
    borderWidth = 0;
    borderHeight = 0;
  }
  let paddingLeft = 0;
  let paddingTop = 0;
  if (contentWidth !== 0 || contentHeight !== 0 || borderWidth !== 0 || borderHeight !== 0) {
    paddingLeft = parsePixels(styleValue(style, "paddingLeft", "padding-left"));
    paddingTop = parsePixels(styleValue(style, "paddingTop", "padding-top"));
  }
  const writingMode = styleValue(style, "writingMode", "writing-mode").toLowerCase();
  const vertical =
    writingMode === "vertical-rl" ||
    writingMode === "vertical-lr" ||
    writingMode === "sideways-rl" ||
    writingMode === "sideways-lr";
  const zoom = effectiveZoom(target, style, zoomCache);
  if (target !== null && typeof target === "object") {
    cachedTargetStyles.set(target, {
      inlineNonReplaced,
      paddingLeft,
      paddingTop,
      vertical,
      zoom,
      width: borderWidth,
      height: borderHeight,
      epoch: state.dom?.layoutEpoch() ?? -1,
      mutationSeq: getInternalState().mutationSeq | 0,
    });
  }
  return {
    contentWidth,
    contentHeight,
    borderWidth,
    borderHeight,
    paddingLeft,
    paddingTop,
    vertical,
    dpr,
    zoom,
  };
}

// Logical axes follow the writing mode; the content rect keeps physical ones.
function contentBoxSizeOf(boxes: MeasuredBoxes): Size {
  return boxes.vertical
    ? { inlineSize: boxes.contentHeight, blockSize: boxes.contentWidth }
    : { inlineSize: boxes.contentWidth, blockSize: boxes.contentHeight };
}

function borderBoxSizeOf(boxes: MeasuredBoxes): Size {
  return boxes.vertical
    ? { inlineSize: boxes.borderHeight, blockSize: boxes.borderWidth }
    : { inlineSize: boxes.borderWidth, blockSize: boxes.borderHeight };
}

function devicePixelContentBoxSizeOf(boxes: MeasuredBoxes): Size {
  const scale = boxes.dpr * boxes.zoom;
  const inlineSize = (boxes.vertical ? boxes.contentHeight : boxes.contentWidth) * scale;
  const blockSize = (boxes.vertical ? boxes.contentWidth : boxes.contentHeight) * scale;
  return { inlineSize: Math.round(inlineSize), blockSize: Math.round(blockSize) };
}

function selectedSizeFor(boxes: MeasuredBoxes, box: ResizeObserverBoxOptions): Size {
  if (box === "border-box") return borderBoxSizeOf(boxes);
  if (box === "device-pixel-content-box") return devicePixelContentBoxSizeOf(boxes);
  return contentBoxSizeOf(boxes);
}

function createContentRect(
  paddingLeft: number,
  paddingTop: number,
  width: number,
  height: number,
): object {
  const rectConstructor = ksGlobalByKey.DOMRectReadOnly;
  if (typeof rectConstructor === "function") {
    try {
      const rect: object = Reflect.construct(rectConstructor, [
        paddingLeft,
        paddingTop,
        width,
        height,
      ]);
      return rect;
    } catch {}
  }
  return Object.freeze({
    x: paddingLeft,
    y: paddingTop,
    width,
    height,
    top: paddingTop,
    left: paddingLeft,
    right: paddingLeft + width,
    bottom: paddingTop + height,
  });
}

function createSize(inlineSize: number, blockSize: number): object {
  const size: object = Reflect.construct(ResizeObserverSize, [SIZE_TOKEN]);
  sizeData.set(size, { inlineSize, blockSize });
  return size;
}

function createEntry(target: unknown, boxes: MeasuredBoxes): object {
  const borderSize = borderBoxSizeOf(boxes);
  const contentSize = contentBoxSizeOf(boxes);
  const devicePixelSize = devicePixelContentBoxSizeOf(boxes);
  const entry: object = Reflect.construct(ResizeObserverEntry, [ENTRY_TOKEN]);
  entryData.set(entry, {
    target,
    contentRect: createContentRect(
      boxes.paddingLeft,
      boxes.paddingTop,
      boxes.contentWidth,
      boxes.contentHeight,
    ),
    borderBoxSize: Object.freeze([createSize(borderSize.inlineSize, borderSize.blockSize)]),
    contentBoxSize: Object.freeze([createSize(contentSize.inlineSize, contentSize.blockSize)]),
    devicePixelContentBoxSize: Object.freeze([
      createSize(devicePixelSize.inlineSize, devicePixelSize.blockSize),
    ]),
  });
  return entry;
}

function entryDataFor(receiver: object): EntryData {
  const data = entryData.get(receiver);
  if (data === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return data;
}

function sizeDataFor(receiver: object): Size {
  const data = sizeData.get(receiver);
  if (data === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return data;
}

function defineGetter(
  prototype: object,
  name: string,
  readValue: (receiver: object) => unknown,
): void {
  const getter = function (this: unknown): unknown {
    if (this === null || typeof this !== "object") throw new TypeError(ILLEGAL_INVOCATION);
    return readValue(this);
  };
  try {
    Object.defineProperty(getter, "name", { configurable: true, value: `get ${name}` });
  } catch {}
  Object.defineProperty(prototype, name, { configurable: true, enumerable: true, get: getter });
}

function ResizeObserverSize(this: object, token?: unknown): void {
  if (token !== SIZE_TOKEN) throw new TypeError("Illegal constructor");
}

function ResizeObserverEntry(this: object, token?: unknown): void {
  if (token !== ENTRY_TOKEN) throw new TypeError("Illegal constructor");
}

function ResizeObserver(this: object, callback: unknown): void {
  if (!new.target) {
    throw new TypeError("Failed to construct 'ResizeObserver': Please use the 'new' operator");
  }
  if (arguments.length < 1 || typeof callback !== "function") {
    throw new TypeError(
      "Failed to construct 'ResizeObserver': parameter 1 is not of type 'Function'.",
    );
  }
  observerStates.set(this, {
    instance: this,
    callback: callback as (entries: object[], observer: object) => void,
    observations: new Map(),
    activeTargets: [],
    hasSkipped: false,
    createdWhileDisabled: state.scriptExecutionDisabled,
  });
}

function defineClassSurface(
  constructor: object,
  prototype: object,
  name: string,
  length: number,
): void {
  Object.defineProperty(prototype, Symbol.toStringTag, { configurable: true, value: name });
  Object.defineProperty(constructor, "name", { configurable: true, value: name });
  Object.defineProperty(constructor, "length", { configurable: true, value: length });
  Object.defineProperty(constructor, "prototype", { writable: false });
}

defineClassSurface(ResizeObserverSize, ResizeObserverSize.prototype, "ResizeObserverSize", 0);
defineClassSurface(ResizeObserverEntry, ResizeObserverEntry.prototype, "ResizeObserverEntry", 0);
defineClassSurface(ResizeObserver, ResizeObserver.prototype, "ResizeObserver", 1);

defineGetter(
  ResizeObserverSize.prototype,
  "inlineSize",
  (receiver) => sizeDataFor(receiver).inlineSize,
);
defineGetter(
  ResizeObserverSize.prototype,
  "blockSize",
  (receiver) => sizeDataFor(receiver).blockSize,
);
defineGetter(ResizeObserverEntry.prototype, "target", (receiver) => entryDataFor(receiver).target);
defineGetter(
  ResizeObserverEntry.prototype,
  "contentRect",
  (receiver) => entryDataFor(receiver).contentRect,
);
defineGetter(
  ResizeObserverEntry.prototype,
  "borderBoxSize",
  (receiver) => entryDataFor(receiver).borderBoxSize,
);
defineGetter(
  ResizeObserverEntry.prototype,
  "contentBoxSize",
  (receiver) => entryDataFor(receiver).contentBoxSize,
);
defineGetter(
  ResizeObserverEntry.prototype,
  "devicePixelContentBoxSize",
  (receiver) => entryDataFor(receiver).devicePixelContentBoxSize,
);

function observerStateFor(receiver: unknown): ObserverState {
  const found =
    receiver !== null && typeof receiver === "object" ? observerStates.get(receiver) : undefined;
  if (found === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return found;
}

function observerAllowed(observer: ObserverState): boolean {
  return !state.scriptExecutionDisabled || observer.createdWhileDisabled;
}

function hasExemptActiveObservers(): boolean {
  for (const observer of activeObservers) {
    if (observer.createdWhileDisabled) return true;
  }
  return false;
}

function observerPassAllowed(): boolean {
  return !state.scriptExecutionDisabled || hasExemptActiveObservers();
}

function stopPollIfIdle(): void {
  if (activeObservers.size > 0 || pollTimer === null) return;
  try {
    clearTask?.(pollTimer);
  } catch {}
  pollTimer = null;
}

function ensurePoll(): void {
  if (pollTimer !== null || setTask === null) return;
  const tick = (): void => {
    pollTimer = null;
    if (activeObservers.size === 0) return;
    if (observerPassAllowed()) recheckResizeObservers("poll");
    pollTimer = setTask === null ? null : setTask(tick, RESIZE_OBSERVER_POLL_INTERVAL_MS);
  };
  pollTimer = setTask(tick, RESIZE_OBSERVER_POLL_INTERVAL_MS);
}

// One coalesced task per turn of observe() calls, so three synchronous observes deliver one
// callback. A single task hop keeps ResizeObserver ahead of IntersectionObserver, which needs
// two.
function scheduleImmediateDelivery(): void {
  if (immediateScheduled) return;
  immediateScheduled = true;
  const run = (): void => {
    immediateScheduled = false;
    recheckResizeObservers("frame");
  };
  if (setTask !== null) setTask(run, 0);
  else queueMicrotask(run);
}

function scheduleNextFrameDelivery(): void {
  hasScheduledNextFrame = true;
  const finish = (): void => {
    hasScheduledNextFrame = false;
    scheduleImmediateDelivery();
  };
  const win = installedWindow as {
    requestAnimationFrame?: (callback: () => void) => unknown;
  } | null;
  if (typeof win?.requestAnimationFrame === "function") {
    try {
      win.requestAnimationFrame(finish);
      return;
    } catch {}
  }
  if (setTask !== null) setTask(finish, RESIZE_OBSERVER_NEXT_FRAME_MS);
  else queueMicrotask(finish);
}

function dispatchErrorEvent(win: unknown, init: ErrorEventInitLike): void {
  const ErrorEventConstructor = ksEventCtors.ErrorEvent || ksGlobal.ErrorEvent;
  if (typeof ErrorEventConstructor !== "function") return;
  try {
    const event: object = Reflect.construct(ErrorEventConstructor, ["error", init]);
    const dispatch = readProperty(win, "dispatchEvent");
    if (typeof dispatch === "function") Reflect.apply(dispatch, win, [event]);
  } catch {}
}

// A throwing callback is reported, never swallowed: the exception reaches the CDP buffer and
// the page's error event, and the remaining observers still run.
function reportCallbackError(win: unknown, thrown: unknown): void {
  pushException(thrown, {
    scriptId: "resize-observer",
    url: "/__ks_resize_observer.js",
    text: "Uncaught",
  });
  const message =
    thrown !== null && typeof thrown === "object" && "message" in thrown
      ? `Uncaught ${"name" in thrown ? String(thrown.name) : "Error"}: ${String(thrown.message)}`
      : `Uncaught ${String(thrown)}`;
  dispatchErrorEvent(win, { message, error: thrown, cancelable: true, bubbles: false });
}

export function calculateDepthForNode(node: unknown): number {
  let depth = 0;
  let current: unknown = node;
  let root: unknown = node;
  while (current !== null && typeof current === "object" && depth < MAX_NODE_DEPTH) {
    root = current;
    const parent = Reflect.get(current, "parentNode");
    if (parent !== null && parent !== undefined) {
      current = parent;
      depth++;
      continue;
    }
    if (Reflect.get(current, "nodeType") === 11) {
      const host = Reflect.get(current, "host");
      if (host !== null && host !== undefined) {
        current = host;
        depth++;
        continue;
      }
    }
    break;
  }
  const isDocumentRoot =
    root !== null && typeof root === "object" && Reflect.get(root, "nodeType") === 9;
  return isDocumentRoot ? depth : 0;
}

function gatherActiveObservationsAtDepth(depthLimit: number, forceResolve: boolean): number {
  const measured = new Map<unknown, MeasuredBoxes>();
  const zoomCache = new Map<object, number>();
  let measuredEpoch = -1;
  let epochCaptured = false;
  for (const observer of activeObservers) {
    if (!observerAllowed(observer)) continue;
    observer.activeTargets.length = 0;
    observer.hasSkipped = false;
    for (const obs of observer.observations.values()) {
      let boxes = measured.get(obs.target);
      if (boxes === undefined) {
        boxes = measureBoxes(obs.target, forceResolve, zoomCache);
        forceResolve = false;
        measured.set(obs.target, boxes);
        if (!epochCaptured) {
          const dom = state.dom;
          measuredEpoch = dom?.layoutClean() === true ? dom.layoutEpoch() : -1;
          epochCaptured = true;
        }
      }
      const selected = selectedSizeFor(boxes, obs.observedBox);
      const last = obs.lastReportedSize;
      if (
        last !== null &&
        selected.inlineSize === last.inlineSize &&
        selected.blockSize === last.blockSize
      ) {
        continue;
      }
      // Deeper targets can still be delivered this loop; anything at or above the depth limit
      // waits for the next frame, which is what keeps a callback from re-notifying itself.
      const targetDepth = calculateDepthForNode(obs.target);
      if (targetDepth > depthLimit) observer.activeTargets.push({ obs, boxes, targetDepth });
      else observer.hasSkipped = true;
    }
  }
  return measuredEpoch;
}

function hasActiveObservations(): boolean {
  for (const observer of activeObservers) {
    if (observerAllowed(observer) && observer.activeTargets.length > 0) return true;
  }
  return false;
}

function hasSkippedObservations(): boolean {
  for (const observer of activeObservers) {
    if (observer.hasSkipped) return true;
  }
  return false;
}

function broadcastActiveObservations(): number {
  let shallowestTargetDepth = Infinity;
  for (const observer of [...activeObservers]) {
    if (observer.activeTargets.length === 0) continue;
    const active = observer.activeTargets.slice();
    observer.activeTargets.length = 0;
    const entries: object[] = [];
    for (const { obs, boxes, targetDepth } of active) {
      obs.lastReportedSize = selectedSizeFor(boxes, obs.observedBox);
      entries.push(createEntry(obs.target, boxes));
      if (targetDepth < shallowestTargetDepth) shallowestTargetDepth = targetDepth;
    }
    try {
      observer.callback.call(observer.instance, entries, observer.instance);
    } catch (error) {
      reportCallbackError(installedWindow, error);
    }
  }
  return shallowestTargetDepth;
}

// Returns the layout epoch the measurements read, or -1 if unknown.
function deliverResizeObservations(forceResolve: boolean): number {
  // window.onerror can mutate layout, so the error handler must not re-enter the loop.
  if (delivering) return -1;
  delivering = true;
  try {
    let depth = -1;
    let iterations = 0;
    let measuredEpoch = gatherActiveObservationsAtDepth(depth, forceResolve);
    while (hasActiveObservations() && iterations < MAX_DELIVERY_ITERATIONS) {
      depth = broadcastActiveObservations();
      measuredEpoch = gatherActiveObservationsAtDepth(depth, true);
      iterations++;
    }
    if (hasSkippedObservations()) {
      for (const observer of activeObservers) observer.hasSkipped = false;
      dispatchErrorEvent(installedWindow, {
        message: LOOP_ERROR_MESSAGE,
        filename: "",
        lineno: 0,
        colno: 0,
        error: null,
        cancelable: true,
        bubbles: false,
      });
      scheduleNextFrameDelivery();
    }
    return measuredEpoch;
  } finally {
    delivering = false;
  }
}

export function resizeObserverStats(): { free: number; forced: number; skipped: number } {
  return { ...stats };
}

export function recheckResizeObservers(kind: "frame" | "poll" | "layout"): void {
  if (activeObservers.size === 0) {
    stopPollIfIdle();
    return;
  }
  if (!observerPassAllowed()) return;
  const dom = state.dom;
  const animating = dom?.isAnimating() === true;
  // A box only resizes through a resolve, and a running CSS animation only advances when
  // someone resolves, so skip only an idle page that nothing relaid out since.
  if (
    !hasPendingInitial &&
    !hasScheduledNextFrame &&
    layoutCommitted() &&
    !animating &&
    dom?.layoutEpoch() === polledEpoch
  ) {
    stats.skipped++;
    return;
  }
  if (kind === "layout" && !layoutCommitted()) return;
  polledEpoch = -1;
  hasPendingInitial = false;
  pollCount++;
  const forceResolve =
    kind === "poll"
      ? animating && pollCount % RESIZE_OBSERVER_ANIMATING_RESOLVE_EVERY === 0
      : !layoutCommitted();
  if (forceResolve) stats.forced++;
  else stats.free++;
  const measuredEpoch = deliverResizeObservations(forceResolve);
  // A callback that relaid out may have moved boxes measured before it ran, so only an epoch
  // nothing advanced past lets the next poll skip.
  const settled =
    !hasPendingInitial &&
    !hasScheduledNextFrame &&
    measuredEpoch !== -1 &&
    dom?.layoutClean() === true &&
    dom.layoutEpoch() === measuredEpoch;
  polledEpoch = settled ? measuredEpoch : -1;
}

export function resetResizeObserverForTests(): void {
  activeObservers.clear();
  if (pollTimer !== null) {
    try {
      clearTask?.(pollTimer);
    } catch {}
    pollTimer = null;
  }
  polledEpoch = -1;
  pollCount = 0;
  hasPendingInitial = false;
  hasScheduledNextFrame = false;
  immediateScheduled = false;
  delivering = false;
  resolveWarned = false;
  stats.free = 0;
  stats.forced = 0;
  stats.skipped = 0;
  sizeData = new WeakMap();
  entryData = new WeakMap();
}

export function installResizeObserver(
  win: unknown,
  schedule: (callback: () => void, ms?: number) => unknown,
  cancel: (id: unknown) => void,
  defineEnumerableProto: (prototype: object, methods: Record<string, Function>) => void,
): void {
  setTask = schedule;
  clearTask = cancel;
  installedWindow = win;

  defineEnumerableProto(ResizeObserver.prototype, {
    observe(this: object, target: unknown): void {
      const observer = observerStateFor(this);
      if (arguments.length < 1 || !isElement(target)) {
        throw new TypeError(
          "Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.",
        );
      }
      let box: ResizeObserverBoxOptions = "content-box";
      const options: unknown = arguments[1];
      if (options !== undefined && options !== null) {
        if (typeof options !== "object" && typeof options !== "function") {
          throw new TypeError(
            "Failed to execute 'observe' on 'ResizeObserver': parameter 2 is not an object.",
          );
        }
        const rawBox: unknown = Reflect.get(options, "box");
        if (rawBox !== undefined) {
          // String(symbol) throws the TypeError the enum conversion owes the caller.
          const boxName = String(rawBox);
          if (
            boxName !== "content-box" &&
            boxName !== "border-box" &&
            boxName !== "device-pixel-content-box"
          ) {
            throw new TypeError(
              `Failed to execute 'observe' on 'ResizeObserver': The provided value '${boxName}' ` +
                "is not a valid enum value of type ResizeObserverBoxOptions.",
            );
          }
          box = boxName;
        }
      }
      const existing = observer.observations.get(target);
      if (existing === undefined) {
        observer.observations.set(target, { target, observedBox: box, lastReportedSize: null });
      } else if (existing.observedBox !== box || existing.lastReportedSize !== null) {
        // A new box or an already-reported observation re-inserts at the end, so it reports
        // again in registration order.
        observer.observations.delete(target);
        observer.observations.set(target, { target, observedBox: box, lastReportedSize: null });
      }
      activeObservers.add(observer);
      hasPendingInitial = true;
      polledEpoch = -1;
      ensurePoll();
      scheduleImmediateDelivery();
    },
    unobserve(this: object, target: unknown): void {
      const observer = observerStateFor(this);
      if (arguments.length < 1 || !isElement(target)) {
        throw new TypeError(
          "Failed to execute 'unobserve' on 'ResizeObserver': parameter 1 is not of type " +
            "'Element'.",
        );
      }
      observer.observations.delete(target);
      observer.activeTargets = observer.activeTargets.filter(
        (active) => active.obs.target !== target,
      );
      if (observer.observations.size === 0) {
        activeObservers.delete(observer);
        stopPollIfIdle();
      }
    },
    disconnect(this: object): void {
      const observer = observerStateFor(this);
      observer.observations.clear();
      observer.activeTargets.length = 0;
      observer.hasSkipped = false;
      activeObservers.delete(observer);
      stopPollIfIdle();
    },
  });

  const publish = (name: string, value: unknown): void => {
    const descriptor = { configurable: true, enumerable: false, writable: true, value };
    if (typeof win === "object" && win !== null && win !== globalThis) {
      try {
        Object.defineProperty(win, name, descriptor);
      } catch {}
    }
    try {
      Object.defineProperty(globalThis, name, descriptor);
    } catch {
      ksGlobalByKey[name] = value;
    }
  };
  publish("ResizeObserver", ResizeObserver);
  publish("ResizeObserverEntry", ResizeObserverEntry);
  publish("ResizeObserverSize", ResizeObserverSize);
}
