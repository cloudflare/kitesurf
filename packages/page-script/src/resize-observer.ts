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
const POLL_INTERVAL_MS = 250;
const ANIMATING_RESOLVE_EVERY = 4;
const NEXT_FRAME_MS = 16;
const LOOP_ERROR_MESSAGE = "ResizeObserver loop completed with undelivered notifications.";
const ILLEGAL_INVOCATION = "Illegal invocation";
// A replaced element lays out even at display: inline, so it keeps a box.
const REPLACED_ELEMENT_TAGS = [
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
];
const BOX_OPTIONS: readonly ResizeObserverBoxOptions[] = [
  "content-box",
  "border-box",
  "device-pixel-content-box",
];

interface Size {
  inlineSize: number;
  blockSize: number;
}

interface Boxes {
  contentWidth: number;
  contentHeight: number;
  borderWidth: number;
  borderHeight: number;
  paddingLeft: number;
  paddingTop: number;
  vertical: boolean;
  dpr: number;
}

interface Observation {
  target: unknown;
  observedBox: ResizeObserverBoxOptions;
  lastReportedSize: Size | null;
}

interface ObserverState {
  instance: object;
  callback: (entries: object[], observer: object) => void;
  observations: Map<unknown, Observation>;
  activeTargets: Array<{ obs: Observation; boxes: Boxes; targetDepth: number }>;
  hasSkipped: boolean;
  createdWhileDisabled: boolean;
  createdOrder: number;
}

interface EntryData {
  target: unknown;
  contentRect: object;
  borderBoxSize: readonly object[];
  contentBoxSize: readonly object[];
  devicePixelContentBoxSize: readonly object[];
}

interface StyleLike {
  [property: string]: unknown;
}

const SIZE_TOKEN = Symbol("kitesurfResizeObserverSize");
const ENTRY_TOKEN = Symbol("kitesurfResizeObserverEntry");
let sizeData = new WeakMap<object, Size>();
let entryData = new WeakMap<object, EntryData>();
const observerStates = new WeakMap<object, ObserverState>();
const cachedStyles = new WeakMap<
  object,
  { boxes: Boxes; width: number; height: number; epoch: number; mutationSeq: number }
>();
const activeObservers: ObserverState[] = [];
let nextObserverOrder = 0;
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

function parsePixels(value: string): number {
  const pixels = parseFloat(value);
  return Number.isFinite(pixels) ? pixels : 0;
}

function isReplacedElement(target: unknown): boolean {
  const tagName = readProperty(target, "tagName");
  return typeof tagName === "string" && REPLACED_ELEMENT_TAGS.includes(tagName.toUpperCase());
}

function computedStyleOf(target: unknown): StyleLike | null {
  const win = installedWindow as { getComputedStyle?: (element: unknown) => unknown } | null;
  if (typeof win?.getComputedStyle !== "function") return null;
  try {
    const style = win.getComputedStyle(target);
    return style !== null && typeof style === "object" ? (style as StyleLike) : null;
  } catch {
    // getComputedStyle throws for targets that are not Elements.
    return null;
  }
}

// Production computed styles are the shim proxy, which answers camelCase property reads.
function styleValue(style: StyleLike | null, property: string): string {
  const value = style?.[property];
  return typeof value === "string" ? value : "";
}

function measureFromCssom(
  target: unknown,
): Pick<Boxes, "contentWidth" | "contentHeight" | "borderWidth" | "borderHeight"> {
  const zero = { contentWidth: 0, contentHeight: 0, borderWidth: 0, borderHeight: 0 };
  if (target === null || typeof target !== "object") return zero;
  const getRect = Reflect.get(target, "getBoundingClientRect");
  if (typeof getRect !== "function") return zero;
  try {
    const rect: { width: number; height: number } = Reflect.apply(getRect, target, []);
    const borderWidth = Number(rect.width) || 0;
    const borderHeight = Number(rect.height) || 0;
    const style = computedStyleOf(target);
    const clientWidth = readProperty(target, "clientWidth");
    if (style === null || typeof clientWidth !== "number" || clientWidth <= 0) {
      return { contentWidth: borderWidth, contentHeight: borderHeight, borderWidth, borderHeight };
    }
    const padding = (side: string): number => parsePixels(styleValue(style, `padding${side}`));
    return {
      contentWidth: Math.max(0, clientWidth - padding("Left") - padding("Right")),
      contentHeight: Math.max(
        0,
        (Number(readProperty(target, "clientHeight")) || 0) - padding("Top") - padding("Bottom"),
      ),
      borderWidth,
      borderHeight,
    };
  } catch {
    // getBoundingClientRect or getComputedStyle can throw for detached targets.
    return zero;
  }
}

function layoutCommitted(): boolean {
  return (
    state.dom?.layoutClean() === true &&
    state.paintCacheViewportW === state.paintViewportW &&
    state.paintCacheViewportH === state.paintViewportH
  );
}

interface MeasuredLayout {
  contentWidth: number;
  contentHeight: number;
  borderWidth: number;
  borderHeight: number;
  measured: boolean;
  resolved: boolean;
}

function measureLayoutBoxes(target: unknown, forceResolve: boolean): MeasuredLayout {
  const layout: MeasuredLayout = {
    contentWidth: 0,
    contentHeight: 0,
    borderWidth: 0,
    borderHeight: 0,
    measured: false,
    resolved: false,
  };
  const nodeId = readProperty(target, "_id");
  if (typeof nodeId !== "number") return layout;
  layout.resolved = forceResolve || !layoutCommitted();
  try {
    const dom = layout.resolved ? ensurePaintDom() : state.dom;
    const boxes = dom?.resizeObserverBoxes(nodeId, layout.resolved);
    if (boxes !== undefined && boxes.length >= 4) {
      layout.contentWidth = boxes[0];
      layout.contentHeight = boxes[1];
      layout.borderWidth = boxes[2];
      layout.borderHeight = boxes[3];
      layout.measured = true;
    }
  } catch (error) {
    // A panicked resolve has already recovered; the CSSOM read below measures what it left.
    if (!resolveWarned) console.warn("[kitesurf] ResizeObserver: layout failed", error);
    resolveWarned = true;
    invalidatePaintDom();
  }
  return layout;
}

function cachedBoxes(target: unknown, layout: MeasuredLayout, dpr: number): Boxes | undefined {
  if (layout.resolved || !layout.measured) return undefined;
  if (target === null || typeof target !== "object") return undefined;
  const cached = cachedStyles.get(target);
  if (cached === undefined) return undefined;
  const epoch = state.dom?.layoutEpoch() ?? -1;
  const mutationSeq = getInternalState().mutationSeq | 0;
  if (cached.epoch !== epoch || cached.mutationSeq !== mutationSeq) return undefined;
  if (cached.width !== layout.borderWidth || cached.height !== layout.borderHeight) {
    return undefined;
  }
  return { ...cached.boxes, dpr };
}

function readStyleBoxes(target: unknown, layout: MeasuredLayout): Omit<Boxes, "dpr"> {
  let { contentWidth, contentHeight, borderWidth, borderHeight } = layout;
  const style = computedStyleOf(target);
  const inlineNonReplaced = styleValue(style, "display") === "inline" && !isReplacedElement(target);
  if (inlineNonReplaced) contentWidth = contentHeight = borderWidth = borderHeight = 0;
  const hasBox =
    contentWidth !== 0 || contentHeight !== 0 || borderWidth !== 0 || borderHeight !== 0;
  const paddingLeft = hasBox ? parsePixels(styleValue(style, "paddingLeft")) : 0;
  const paddingTop = hasBox ? parsePixels(styleValue(style, "paddingTop")) : 0;
  const writingMode = styleValue(style, "writingMode").toLowerCase();
  const vertical =
    writingMode === "vertical-rl" ||
    writingMode === "vertical-lr" ||
    writingMode === "sideways-rl" ||
    writingMode === "sideways-lr";
  return {
    contentWidth,
    contentHeight,
    borderWidth,
    borderHeight,
    paddingLeft,
    paddingTop,
    vertical,
  };
}

function emptyBoxes(dpr: number): Boxes {
  return {
    contentWidth: 0,
    contentHeight: 0,
    borderWidth: 0,
    borderHeight: 0,
    paddingLeft: 0,
    paddingTop: 0,
    vertical: false,
    dpr,
  };
}

function measureBoxes(target: unknown, forceResolve: boolean): Boxes {
  const dpr =
    Number(readProperty(installedWindow, "devicePixelRatio") ?? ksGlobalByKey.devicePixelRatio) ||
    1;
  if (readProperty(target, "isConnected") !== true) return emptyBoxes(dpr);
  const layout = measureLayoutBoxes(target, forceResolve);
  if (!layout.measured) {
    const cssom = measureFromCssom(target);
    layout.contentWidth = cssom.contentWidth;
    layout.contentHeight = cssom.contentHeight;
    layout.borderWidth = cssom.borderWidth;
    layout.borderHeight = cssom.borderHeight;
  }
  const cached = cachedBoxes(target, layout, dpr);
  if (cached !== undefined) return cached;
  const styleBoxes = readStyleBoxes(target, layout);
  const boxes: Boxes = { ...styleBoxes, dpr };
  if (target !== null && typeof target === "object") {
    cachedStyles.set(target, {
      boxes,
      width: boxes.borderWidth,
      height: boxes.borderHeight,
      epoch: state.dom?.layoutEpoch() ?? -1,
      mutationSeq: getInternalState().mutationSeq | 0,
    });
  }
  return boxes;
}
function logicalSize(boxes: Boxes, width: number, height: number): Size {
  return boxes.vertical
    ? { inlineSize: height, blockSize: width }
    : { inlineSize: width, blockSize: height };
}

function selectedSizeFor(boxes: Boxes, box: ResizeObserverBoxOptions): Size {
  if (box === "border-box") return logicalSize(boxes, boxes.borderWidth, boxes.borderHeight);
  if (box === "device-pixel-content-box") {
    const scale = boxes.dpr;
    return logicalSize(
      boxes,
      Math.round(boxes.contentWidth * scale),
      Math.round(boxes.contentHeight * scale),
    );
  }
  return logicalSize(boxes, boxes.contentWidth, boxes.contentHeight);
}

function createSize(inlineSize: number, blockSize: number): object {
  const size: object = Reflect.construct(ResizeObserverSize, [SIZE_TOKEN]);
  sizeData.set(size, { inlineSize, blockSize });
  return size;
}

function createEntry(target: unknown, boxes: Boxes): object {
  const entry: object = Reflect.construct(ResizeObserverEntry, [ENTRY_TOKEN]);
  const borderSize = logicalSize(boxes, boxes.borderWidth, boxes.borderHeight);
  const contentSize = logicalSize(boxes, boxes.contentWidth, boxes.contentHeight);
  const deviceSize = selectedSizeFor(boxes, "device-pixel-content-box");
  const { paddingLeft, paddingTop, contentWidth, contentHeight } = boxes;
  const Ctor = ksGlobalByKey.DOMRectReadOnly;
  let contentRect: object;
  if (typeof Ctor === "function") {
    try {
      contentRect = Reflect.construct(Ctor, [paddingLeft, paddingTop, contentWidth, contentHeight]);
    } catch {
      // A page-supplied DOMRectReadOnly constructor may throw.
    }
  }
  contentRect ??= Object.freeze({
    x: paddingLeft,
    y: paddingTop,
    width: contentWidth,
    height: contentHeight,
    top: paddingTop,
    left: paddingLeft,
    right: paddingLeft + contentWidth,
    bottom: paddingTop + contentHeight,
  });
  entryData.set(entry, {
    target,
    contentRect,
    borderBoxSize: Object.freeze([createSize(borderSize.inlineSize, borderSize.blockSize)]),
    contentBoxSize: Object.freeze([createSize(contentSize.inlineSize, contentSize.blockSize)]),
    devicePixelContentBoxSize: Object.freeze([
      createSize(deviceSize.inlineSize, deviceSize.blockSize),
    ]),
  });
  return entry;
}

function dataFor<T>(map: WeakMap<object, T>, receiver: object): T {
  const data = map.get(receiver);
  if (data === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return data;
}

function getterDescriptor(
  name: string,
  readValue: (receiver: object) => unknown,
): PropertyDescriptor {
  const getter = function (this: unknown): unknown {
    if (this === null || typeof this !== "object") throw new TypeError(ILLEGAL_INVOCATION);
    return readValue(this);
  };
  Object.defineProperty(getter, "name", { configurable: true, value: `get ${name}` });
  return { configurable: true, enumerable: true, get: getter };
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
    createdOrder: nextObserverOrder++,
  });
}

function defineClass(constructor: Function, name: string, length: number): void {
  Object.defineProperty(constructor.prototype, Symbol.toStringTag, {
    configurable: true,
    value: name,
  });
  Object.defineProperty(constructor, "name", { configurable: true, value: name });
  Object.defineProperty(constructor, "length", { configurable: true, value: length });
  Object.defineProperty(constructor, "prototype", { writable: false });
}

defineClass(ResizeObserverSize, "ResizeObserverSize", 0);
defineClass(ResizeObserverEntry, "ResizeObserverEntry", 0);
defineClass(ResizeObserver, "ResizeObserver", 1);
Object.defineProperties(ResizeObserverSize.prototype, {
  inlineSize: getterDescriptor("inlineSize", (receiver) => dataFor(sizeData, receiver).inlineSize),
  blockSize: getterDescriptor("blockSize", (receiver) => dataFor(sizeData, receiver).blockSize),
});
Object.defineProperties(ResizeObserverEntry.prototype, {
  target: getterDescriptor("target", (receiver) => dataFor(entryData, receiver).target),
  contentRect: getterDescriptor("contentRect", (receiver) => {
    return dataFor(entryData, receiver).contentRect;
  }),
  borderBoxSize: getterDescriptor("borderBoxSize", (receiver) => {
    return dataFor(entryData, receiver).borderBoxSize;
  }),
  contentBoxSize: getterDescriptor("contentBoxSize", (receiver) => {
    return dataFor(entryData, receiver).contentBoxSize;
  }),
  devicePixelContentBoxSize: getterDescriptor("devicePixelContentBoxSize", (receiver) => {
    return dataFor(entryData, receiver).devicePixelContentBoxSize;
  }),
});

function observerStateFor(receiver: unknown): ObserverState {
  const found =
    receiver !== null && typeof receiver === "object" ? observerStates.get(receiver) : undefined;
  if (found === undefined) throw new TypeError(ILLEGAL_INVOCATION);
  return found;
}

function observerAllowed(observer: ObserverState): boolean {
  return !state.scriptExecutionDisabled || observer.createdWhileDisabled;
}

function observerPassAllowed(): boolean {
  return (
    !state.scriptExecutionDisabled ||
    activeObservers.some((observer) => observer.createdWhileDisabled)
  );
}

function addActiveObserver(observer: ObserverState): void {
  if (activeObservers.includes(observer)) return;
  let index = activeObservers.length;
  while (index > 0 && activeObservers[index - 1].createdOrder > observer.createdOrder) index--;
  activeObservers.splice(index, 0, observer);
}

function removeActiveObserver(observer: ObserverState): void {
  const index = activeObservers.indexOf(observer);
  if (index >= 0) activeObservers.splice(index, 1);
}

function clearPollTimer(): void {
  if (pollTimer === null) return;
  try {
    clearTask?.(pollTimer);
  } catch {
    // Page timer implementations may throw while clearing a stale id.
  }
  pollTimer = null;
}

function stopPollIfIdle(): void {
  if (activeObservers.length === 0) clearPollTimer();
}

function ensurePoll(): void {
  if (pollTimer !== null || setTask === null) return;
  const tick = (): void => {
    pollTimer = null;
    if (activeObservers.length === 0) return;
    if (observerPassAllowed()) recheckResizeObservers("poll");
    pollTimer = setTask === null ? null : setTask(tick, POLL_INTERVAL_MS);
  };
  pollTimer = setTask(tick, POLL_INTERVAL_MS);
}

// One coalesced task per turn of observe() calls, so three synchronous observes deliver one
// callback. A single task hop keeps ResizeObserver ahead of IntersectionObserver, which needs two.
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
    } catch {
      // Page requestAnimationFrame implementations may throw.
    }
  }
  if (setTask !== null) setTask(finish, NEXT_FRAME_MS);
  else queueMicrotask(finish);
}

function dispatchErrorEvent(win: unknown, init: object): void {
  const ErrorEventConstructor = ksEventCtors.ErrorEvent || ksGlobal.ErrorEvent;
  if (typeof ErrorEventConstructor !== "function") return;
  try {
    const event: object = Reflect.construct(ErrorEventConstructor, ["error", init]);
    const dispatch = readProperty(win, "dispatchEvent");
    if (typeof dispatch === "function") Reflect.apply(dispatch, win, [event]);
  } catch {
    // Page ErrorEvent construction or dispatch may throw.
  }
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
    const next =
      parent ?? (Reflect.get(current, "nodeType") === 11 ? Reflect.get(current, "host") : null);
    if (next === null || next === undefined) break;
    current = next;
    depth++;
  }
  const isDocumentRoot =
    root !== null && typeof root === "object" && Reflect.get(root, "nodeType") === 9;
  return isDocumentRoot ? depth : 0;
}

function gatherActiveObservationsAtDepth(depthLimit: number, forceResolve: boolean): number {
  const measured = new Map<unknown, Boxes>();
  let measuredEpoch: number | null = null;
  for (const observer of activeObservers) {
    if (!observerAllowed(observer)) continue;
    observer.activeTargets.length = 0;
    observer.hasSkipped = false;
    for (const obs of observer.observations.values()) {
      let boxes = measured.get(obs.target);
      if (boxes === undefined) {
        boxes = measureBoxes(obs.target, forceResolve);
        forceResolve = false;
        measured.set(obs.target, boxes);
        if (measuredEpoch === null) {
          const dom = state.dom;
          measuredEpoch = dom?.layoutClean() === true ? dom.layoutEpoch() : -1;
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
  return measuredEpoch ?? -1;
}

function hasActiveObservations(): boolean {
  return activeObservers.some(
    (observer) => observerAllowed(observer) && observer.activeTargets.length > 0,
  );
}

function hasSkippedObservations(): boolean {
  return activeObservers.some((observer) => observer.hasSkipped);
}

function broadcastActiveObservations(): number {
  let shallowestTargetDepth = Infinity;
  for (const observer of [...activeObservers]) {
    if (observer.activeTargets.length === 0) continue;
    const entries: object[] = [];
    for (const { obs, boxes, targetDepth } of observer.activeTargets.splice(0)) {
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

function reportLoopError(): void {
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

// Returns the layout epoch the measurements read, or -1 if unknown.
function deliverResizeObservations(forceResolve: boolean): number {
  // window.onerror can mutate layout, so the error handler must not re-enter the loop.
  if (delivering) return -1;
  delivering = true;
  try {
    let depth = -1;
    let measuredEpoch = gatherActiveObservationsAtDepth(depth, forceResolve);
    // Gathering only keeps targets deeper than the last broadcast depth, so the depth limit
    // strictly increases every round and the loop ends without an iteration cap.
    while (hasActiveObservations()) {
      depth = broadcastActiveObservations();
      measuredEpoch = gatherActiveObservationsAtDepth(depth, true);
    }
    if (hasSkippedObservations()) reportLoopError();
    return measuredEpoch;
  } finally {
    delivering = false;
  }
}

export function recheckResizeObservers(kind: "frame" | "poll" | "layout"): void {
  if (activeObservers.length === 0) {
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
    return;
  }
  if (kind === "layout" && !layoutCommitted()) return;
  polledEpoch = -1;
  hasPendingInitial = false;
  pollCount++;
  const forceResolve =
    kind === "poll" ? animating && pollCount % ANIMATING_RESOLVE_EVERY === 0 : !layoutCommitted();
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
  activeObservers.length = 0;
  nextObserverOrder = 0;
  clearPollTimer();
  polledEpoch = -1;
  pollCount = 0;
  hasPendingInitial = false;
  hasScheduledNextFrame = false;
  immediateScheduled = false;
  delivering = false;
  resolveWarned = false;
  sizeData = new WeakMap();
  entryData = new WeakMap();
}

function invalidElementError(method: string): TypeError {
  return new TypeError(
    `Failed to execute '${method}' on 'ResizeObserver': parameter 1 is not of type 'Element'.`,
  );
}

function parseBoxOption(rawBox: unknown): ResizeObserverBoxOptions {
  // String(symbol) throws the TypeError the enum conversion owes the caller.
  const boxName = String(rawBox);
  for (const option of BOX_OPTIONS) {
    if (option === boxName) return option;
  }
  throw new TypeError(
    `Failed to execute 'observe' on 'ResizeObserver': The provided value '${boxName}' ` +
      "is not a valid enum value of type ResizeObserverBoxOptions.",
  );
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
      if (arguments.length < 1 || !isElement(target)) throw invalidElementError("observe");
      let box: ResizeObserverBoxOptions = "content-box";
      const options: unknown = arguments[1];
      if (options !== undefined && options !== null) {
        if (typeof options !== "object" && typeof options !== "function") {
          throw new TypeError(
            "Failed to execute 'observe' on 'ResizeObserver': parameter 2 is not an object.",
          );
        }
        const rawBox: unknown = Reflect.get(options, "box");
        if (rawBox !== undefined) box = parseBoxOption(rawBox);
      }
      const existing = observer.observations.get(target);
      if (existing !== undefined && existing.observedBox === box) return;
      if (existing !== undefined) {
        // A new box re-inserts at the end, so it reports again in registration order.
        observer.observations.delete(target);
      }
      observer.observations.set(target, { target, observedBox: box, lastReportedSize: null });
      addActiveObserver(observer);
      hasPendingInitial = true;
      polledEpoch = -1;
      ensurePoll();
      scheduleImmediateDelivery();
    },
    unobserve(this: object, target: unknown): void {
      const observer = observerStateFor(this);
      if (arguments.length < 1 || !isElement(target)) throw invalidElementError("unobserve");
      observer.observations.delete(target);
      observer.activeTargets = observer.activeTargets.filter(
        (active) => active.obs.target !== target,
      );
      if (observer.observations.size === 0) {
        removeActiveObserver(observer);
        stopPollIfIdle();
      }
    },
    disconnect(this: object): void {
      const observer = observerStateFor(this);
      observer.observations.clear();
      observer.activeTargets.length = 0;
      observer.hasSkipped = false;
      removeActiveObserver(observer);
      stopPollIfIdle();
    },
  });

  const publish = (name: string, value: unknown): void => {
    const descriptor = { configurable: true, enumerable: false, writable: true, value };
    if (typeof win === "object" && win !== null && win !== globalThis) {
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
  publish("ResizeObserver", ResizeObserver);
  publish("ResizeObserverEntry", ResizeObserverEntry);
  publish("ResizeObserverSize", ResizeObserverSize);
}
