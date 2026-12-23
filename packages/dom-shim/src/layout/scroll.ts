// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Handles document and element scroll offsets, wheel chaining, and trusted scroll events.

import type { KsScrollInfo } from "../../../core/pkg/kitesurf_core";
import type { NodeBase } from "../node-base.js";
import {
  ksGlobal,
  dom,
  WINDOW_KEY,
  opts,
  nodeFor,
  getComputedStyleValueForAuthId,
} from "../state.js";
import type { AuthScrollInfoSnapshot } from "../state.js";
import {
  elementScrollendSeq,
  bumpScrollendSeq,
  scrollendSeq,
  localScrollX,
  localScrollY,
  setLocalScroll,
} from "../registries.js";
import { bumpMutationSeq, markDamageNode } from "../mutations/seq.js";
import { KsEvent } from "../events/event.js";
import { dispatchTrustedEvent, dispatchTrustedOnKey } from "../events/dispatch.js";
import { MAX_SCROLL_CHAIN_HOPS } from "../constants.js";
import { ksInternals } from "../internals.js";

const WHEEL_SCROLL_REMAINDER_EPSILON_CSS_PX = 0.5;

function getScrollOffsetCb() {
  return opts && typeof opts.getScrollOffset === "function" ? opts.getScrollOffset : null;
}
function setScrollOffsetCb() {
  return opts && typeof opts.setScrollOffset === "function" ? opts.setScrollOffset : null;
}
function setWheelScrollOffsetCb() {
  return opts && typeof opts.setWheelScrollOffset === "function"
    ? opts.setWheelScrollOffset
    : setScrollOffsetCb();
}
function getScrollInfoByAuthIdCb() {
  return opts && typeof opts.getScrollInfoByAuthId === "function"
    ? opts.getScrollInfoByAuthId
    : null;
}
function scrollOffset(): { x: number; y: number } {
  const offsetCb = getScrollOffsetCb();
  if (offsetCb) {
    try {
      const v = offsetCb();
      if (v) {
        return {
          x: Number(v.x) || 0,
          y: Number(v.y) || 0,
        };
      }
    } catch {}
  }
  return { x: localScrollX, y: localScrollY };
}

function nodeScrollInfoSafe(nodeId: number): AuthScrollInfoSnapshot | null {
  const scrollInfoCb = getScrollInfoByAuthIdCb();
  let layoutInfo: AuthScrollInfoSnapshot | null = null;
  if (scrollInfoCb) {
    try {
      layoutInfo = scrollInfoCb(nodeId);
    } catch {}
  }
  if (layoutInfo && typeof layoutInfo === "object") {
    let scrollTop = layoutInfo.scrollTop;
    let scrollLeft = layoutInfo.scrollLeft;
    // The callback returns the same snapshot as dom.nodeScrollInfo, so ask wasm only
    // when it omits the offsets.
    if (typeof scrollTop !== "number" || typeof scrollLeft !== "number") {
      let wasmInfo: KsScrollInfo | null = null;
      try {
        wasmInfo = dom.nodeScrollInfo(nodeId);
      } catch {}
      scrollTop = wasmInfo?.scrollTop ?? layoutInfo.scrollTop ?? 0;
      scrollLeft = wasmInfo?.scrollLeft ?? layoutInfo.scrollLeft ?? 0;
    }
    return {
      scrollTop,
      scrollLeft,
      scrollWidth: layoutInfo.scrollWidth ?? 0,
      scrollHeight: layoutInfo.scrollHeight ?? 0,
      clientWidth: layoutInfo.clientWidth ?? 0,
      clientHeight: layoutInfo.clientHeight ?? 0,
      clientTop: layoutInfo.clientTop ?? 0,
      clientLeft: layoutInfo.clientLeft ?? 0,
      contentWidth: layoutInfo.contentWidth ?? layoutInfo.clientWidth ?? 0,
      contentHeight: layoutInfo.contentHeight ?? layoutInfo.clientHeight ?? 0,
      hasBox: layoutInfo.hasBox ?? false,
      overflowsX: !!layoutInfo.overflowsX,
      overflowsY: !!layoutInfo.overflowsY,
      userScrollableX: !!layoutInfo.userScrollableX,
      userScrollableY: !!layoutInfo.userScrollableY,
      stopScrollChainX: !!layoutInfo.stopScrollChainX,
      stopScrollChainY: !!layoutInfo.stopScrollChainY,
    };
  }
  try {
    const info = dom.nodeScrollInfo(nodeId);
    if (info && typeof info === "object") return info;
  } catch {}
  return null;
}

function dispatchElementScrollEvent(el: NodeBase): void {
  try {
    const ev = new KsEvent("scroll", {
      bubbles: false,
      cancelable: false,
    });
    dispatchTrustedEvent(el, ev);
  } catch {}
}

function dispatchElementScrollendEvent(el: NodeBase): void {
  try {
    const ev = new KsEvent("scrollend", {
      bubbles: false,
      cancelable: false,
    });
    dispatchTrustedEvent(el, ev);
  } catch {}
}

function fireElementScroll(el: NodeBase): void {
  const id: number = el._id;
  if (id == null) return;
  dispatchElementScrollEvent(el);
  const cur = (elementScrollendSeq.get(id) ?? 0) + 1;
  elementScrollendSeq.set(id, cur);
  const fire = () => {
    if (elementScrollendSeq.get(id) !== cur) return;
    dispatchElementScrollendEvent(el);
  };
  const rAF = ksGlobal.requestAnimationFrame;
  if (typeof rAF === "function") rAF(fire);
  else Promise.resolve().then(() => setTimeout(fire, 0));
}

// Short enough that the scroll-behavior tests settle well within their timeout, long enough that
// an observer sees at least two animation frames of motion rather than one instant jump.
const SMOOTH_SCROLL_DURATION_MS = 120;
const SMOOTH_SCROLL_FALLBACK_FRAME_MS = 16;

export type SmoothScrollTarget = number | "viewport";

interface ActiveSmoothScroll {
  startX: number;
  startY: number;
  targetX: number;
  targetY: number;
  startMs: number;
  durationMs: number;
  generation: number;
  step: () => void;
}

// At most one in-flight animation per scroll container; entries are removed on finish or cancel.
const activeSmoothScrolls = new Map<SmoothScrollTarget, ActiveSmoothScroll>();
let smoothScrollGeneration = 0;

function smoothScrollNow(): number {
  try {
    const perf: unknown = Reflect.get(ksGlobal, "performance");
    if (perf && typeof perf === "object") {
      const now: unknown = Reflect.get(perf, "now");
      if (typeof now === "function") {
        const value: unknown = Reflect.apply(now, perf, []);
        if (typeof value === "number" && Number.isFinite(value)) return value;
      }
    }
  } catch {}
  return Date.now();
}

function scheduleSmoothFrame(callback: (time: number) => void): void {
  const rAF = ksGlobal.requestAnimationFrame;
  if (typeof rAF === "function") {
    try {
      rAF(callback);
      return;
    } catch {}
  }
  setTimeout(() => callback(smoothScrollNow()), SMOOTH_SCROLL_FALLBACK_FRAME_MS);
}

export function cancelSmoothScroll(key: SmoothScrollTarget): void {
  smoothScrollGeneration++;
  activeSmoothScrolls.delete(key);
}

function startSmoothScroll(
  key: SmoothScrollTarget,
  startX: number,
  startY: number,
  targetX: number,
  targetY: number,
  apply: (x: number, y: number) => void,
  onComplete: () => void,
): void {
  const generation = ++smoothScrollGeneration;
  const entry: ActiveSmoothScroll = {
    startX,
    startY,
    targetX,
    targetY,
    // The first frame's timestamp seeds the clock, so a fake rAF clock works without the
    // wall clock agreeing with it.
    startMs: Number.NaN,
    durationMs: SMOOTH_SCROLL_DURATION_MS,
    generation,
    step: () => {},
  };
  activeSmoothScrolls.set(key, entry);
  const isCurrent = (): boolean =>
    activeSmoothScrolls.get(key) === entry && entry.generation === generation;
  const frame = (time: number): void => {
    if (!isCurrent()) return;
    const now = Number.isFinite(time) ? time : smoothScrollNow();
    if (!Number.isFinite(entry.startMs)) entry.startMs = now;
    const elapsed = Math.max(0, now - entry.startMs);
    const progress = entry.durationMs > 0 ? elapsed / entry.durationMs : 1;
    const t = progress >= 1 ? 1 : progress;
    if (t >= 1) {
      activeSmoothScrolls.delete(key);
      apply(targetX, targetY);
      onComplete();
      return;
    }
    const eased = t * t * (3 - 2 * t);
    apply(startX + (targetX - startX) * eased, startY + (targetY - startY) * eased);
    scheduleSmoothFrame(frame);
  };
  entry.step = () => scheduleSmoothFrame(frame);
  scheduleSmoothFrame(frame);
}

function writeElementScrollOffset(nodeId: number, x: number, y: number): boolean {
  try {
    const offset = dom.setNodeScrollOffset(nodeId, x, y);
    if (!offset) return false;
  } catch {
    return false;
  }
  markDamageNode(nodeId);
  bumpMutationSeq("paint");
  return true;
}

// Performs a programmatic element scroll, either immediately or through the smooth controller.
export function performElementScroll(
  el: NodeBase,
  targetLeft: number | null,
  targetTop: number | null,
  behavior: "instant" | "smooth",
): void {
  const id = el._id;
  if (typeof id !== "number" || id < 0) return;
  const info = nodeScrollInfoSafe(id);
  if (!info || info.hasBox === false) return;
  const currentX = info.scrollLeft;
  const currentY = info.scrollTop;
  const maxX = Math.max(0, Number.isFinite(info.scrollWidth) ? info.scrollWidth : 0);
  const maxY = Math.max(0, Number.isFinite(info.scrollHeight) ? info.scrollHeight : 0);
  const clampedX = targetLeft == null ? currentX : Math.max(0, Math.min(targetLeft, maxX));
  const clampedY = targetTop == null ? currentY : Math.max(0, Math.min(targetTop, maxY));

  if (behavior === "instant") {
    cancelSmoothScroll(id);
    if (clampedX === currentX && clampedY === currentY) return;
    if (!writeElementScrollOffset(id, clampedX, clampedY)) return;
    fireElementScroll(el);
    return;
  }

  // A zero-delta smooth request must not cancel an animation already in flight.
  if (clampedX === currentX && clampedY === currentY) return;

  cancelSmoothScroll(id);
  let lastX = currentX;
  let lastY = currentY;
  startSmoothScroll(
    id,
    currentX,
    currentY,
    clampedX,
    clampedY,
    (x, y) => {
      if (x === lastX && y === lastY) return;
      lastX = x;
      lastY = y;
      if (writeElementScrollOffset(id, x, y)) dispatchElementScrollEvent(el);
    },
    () => dispatchElementScrollendEvent(el),
  );
}

function finiteScrollMetric(value: number): number {
  return Number.isFinite(value) ? value : 0;
}

// The CSSOM View scroll area never double-counts the client box.
export function computeElementScrollDimensions(info: AuthScrollInfoSnapshot): {
  scrollWidth: number;
  scrollHeight: number;
} {
  if (!info.hasBox) return { scrollWidth: 0, scrollHeight: 0 };
  return {
    scrollWidth: Math.max(
      0,
      finiteScrollMetric(info.clientWidth),
      finiteScrollMetric(info.scrollWidth),
      finiteScrollMetric(info.contentWidth),
    ),
    scrollHeight: Math.max(
      0,
      finiteScrollMetric(info.clientHeight),
      finiteScrollMetric(info.scrollHeight),
      finiteScrollMetric(info.contentHeight),
    ),
  };
}

const MAX_ZOOM_ANCESTOR_HOPS = 256;

export interface ElementLike {
  readonly _id?: number;
  readonly parentElement?: ElementLike | null;
  readonly isConnected?: boolean;
}

function parseCssZoom(value: string | null): number {
  if (value == null) return 1;
  const text = value.trim().toLowerCase();
  if (text === "" || text === "normal") return 1;
  const percentage = text.endsWith("%");
  const numeric = Number(percentage ? text.slice(0, -1) : text);
  if (!Number.isFinite(numeric) || numeric <= 0) return 1;
  return percentage ? numeric / 100 : numeric;
}

function readComputedZoom(el: ElementLike): string | null {
  const id = el._id;
  if (typeof id === "number") {
    try {
      const value = getComputedStyleValueForAuthId?.(id, "zoom");
      if (typeof value === "string" && value !== "") return value;
    } catch {}
  }
  try {
    const getStyle = ksGlobal.getComputedStyle;
    if (typeof getStyle === "function") {
      const style = getStyle(el as object);
      const getter = style && style.getPropertyValue;
      if (typeof getter === "function") {
        const value = getter.call(style, "zoom");
        if (typeof value === "string" && value !== "") return value;
      }
    }
  } catch {}
  try {
    const style: unknown = Reflect.get(el, "style");
    if (style && typeof style === "object") {
      const getter: unknown = Reflect.get(style, "getPropertyValue");
      if (typeof getter === "function") {
        const value: unknown = Reflect.apply(getter, style, ["zoom"]);
        if (typeof value === "string" && value !== "") return value;
      }
    }
  } catch {}
  return null;
}

// currentCSSZoom multiplies the element's own zoom by every ancestor's, and is 1 while detached.
export function computeEffectiveCssZoom(el: ElementLike | null): number {
  if (!el) return 1;
  if (el.isConnected === false) return 1;
  let zoom = 1;
  let current: ElementLike | null = el;
  let hops = 0;
  while (current && hops < MAX_ZOOM_ANCESTOR_HOPS) {
    hops++;
    zoom *= parseCssZoom(readComputedZoom(current));
    if (!Number.isFinite(zoom) || zoom <= 0) return 1;
    current = current.parentElement ?? null;
  }
  return Number.isFinite(zoom) && zoom > 0 ? zoom : 1;
}

function wheelTarget(before: number, delta: number, maximum: number, cell: number): number {
  let movement = Math.max(-before, Math.min(delta, maximum - before));
  if (cell > 0) movement = Math.trunc(movement / cell) * cell;
  return before + movement;
}

interface WheelScrollState {
  remainingX: number;
  remainingY: number;
  handled: boolean;
}

function wheelRemainderIsSmall(state: WheelScrollState) {
  return (
    Math.abs(state.remainingX) < WHEEL_SCROLL_REMAINDER_EPSILON_CSS_PX &&
    Math.abs(state.remainingY) < WHEEL_SCROLL_REMAINDER_EPSILON_CSS_PX
  );
}

function stopWheelScrollChain(info: AuthScrollInfoSnapshot, state: WheelScrollState) {
  if (info.userScrollableX && info.stopScrollChainX && state.remainingX !== 0) {
    state.remainingX = 0;
    state.handled = true;
  }
  if (info.userScrollableY && info.stopScrollChainY && state.remainingY !== 0) {
    state.remainingY = 0;
    state.handled = true;
  }
}

function scrollNodeByWheel(
  nodeId: number,
  info: AuthScrollInfoSnapshot,
  state: WheelScrollState,
  cellX: number,
  cellY: number,
) {
  const canX = info.userScrollableX && info.scrollWidth > 0;
  const canY = info.userScrollableY && info.scrollHeight > 0;
  if (!((canX && state.remainingX !== 0) || (canY && state.remainingY !== 0))) return false;

  const beforeX = info.scrollLeft;
  const beforeY = info.scrollTop;
  const targetX = canX ? wheelTarget(beforeX, state.remainingX, info.scrollWidth, cellX) : beforeX;
  const targetY = canY ? wheelTarget(beforeY, state.remainingY, info.scrollHeight, cellY) : beforeY;
  if (targetX === beforeX && targetY === beforeY) {
    stopWheelScrollChain(info, state);
    return false;
  }

  // A user wheel gesture on the scroller interrupts any programmatic smooth scroll.
  cancelSmoothScroll(nodeId);

  let offset: { x: number; y: number } | null = null;
  try {
    offset = dom.setNodeScrollOffset(nodeId, targetX, targetY);
  } catch {}
  if (!offset) {
    stopWheelScrollChain(info, state);
    return false;
  }
  const movedX = canX && state.remainingX !== 0 ? offset.x - beforeX : 0;
  const movedY = canY && state.remainingY !== 0 ? offset.y - beforeY : 0;
  if (movedX === 0 && movedY === 0) {
    stopWheelScrollChain(info, state);
    return false;
  }

  state.handled = true;
  markDamageNode(nodeId);
  bumpMutationSeq("paint");
  try {
    const element = nodeFor(nodeId);
    if (element) fireElementScroll(element);
  } catch {}
  state.remainingX -= movedX;
  state.remainingY -= movedY;
  if (wheelRemainderIsSmall(state)) return true;
  stopWheelScrollChain(info, state);
  return false;
}

function scrollByWheel(hitNodeId: number, dx: number, dy: number): boolean {
  const state: WheelScrollState = { remainingX: dx, remainingY: dy, handled: false };
  const cellX = Math.max(0, Number(ksInternals.ttyCellWidth) || 0);
  const cellY = Math.max(0, Number(ksInternals.ttyCellHeight) || 0);
  const htmlId = dom.querySelector("html");
  let cur = hitNodeId;
  let safety = 0;
  while (cur != null && cur >= 0 && cur !== htmlId && safety < MAX_SCROLL_CHAIN_HOPS) {
    try {
      cur = dom.nextWheelScrollable(cur, htmlId, MAX_SCROLL_CHAIN_HOPS);
    } catch {
      break;
    }
    if (cur < 0 || cur === htmlId) break;
    safety++;
    const info = nodeScrollInfoSafe(cur);
    if (info && scrollNodeByWheel(cur, info, state, cellX, cellY)) return state.handled;
    try {
      cur = dom.parentId(cur);
    } catch {
      break;
    }
  }
  if (
    Math.abs(state.remainingX) >= WHEEL_SCROLL_REMAINDER_EPSILON_CSS_PX ||
    Math.abs(state.remainingY) >= WHEEL_SCROLL_REMAINDER_EPSILON_CSS_PX
  ) {
    const offs = scrollOffset();
    setScrollOffset(
      offs.x + state.remainingX,
      offs.y + state.remainingY,
      true,
      setWheelScrollOffsetCb(),
    );
    state.handled = true;
  }
  return state.handled;
}
ksInternals.scrollByWheel = scrollByWheel;

type ViewportScrollSetter = ((x: number, y: number) => { x: number; y: number } | null) | null;

function writeViewportOffset(
  x: unknown,
  y: unknown,
  fireEvent: boolean,
  setter: ViewportScrollSetter,
): { x: number; y: number } {
  const before = scrollOffset();
  let after = { x: Math.max(0, Number(x) || 0), y: Math.max(0, Number(y) || 0) };
  if (setter) {
    try {
      const v = setter(after.x, after.y);
      if (v) {
        after = {
          x: Number(v.x) || 0,
          y: Number(v.y) || 0,
        };
      }
    } catch {}
  } else {
    setLocalScroll(after.x, after.y);
  }
  if (fireEvent && (before.x !== after.x || before.y !== after.y)) {
    try {
      let docKey: number | string = WINDOW_KEY;
      try {
        docKey = dom.documentNodeId();
      } catch {}
      const ev = new KsEvent("scroll", {
        bubbles: true,
        cancelable: false,
      });
      dispatchTrustedOnKey(docKey, ev);
    } catch {}

    const mySeq = bumpScrollendSeq();
    const scheduleScrollend = () => {
      if (mySeq !== scrollendSeq) return;
      try {
        let docKey: number | string = WINDOW_KEY;
        try {
          docKey = dom.documentNodeId();
        } catch {}
        const ev = new KsEvent("scrollend", {
          bubbles: true,
          cancelable: false,
        });
        dispatchTrustedOnKey(docKey, ev);
      } catch {}
    };
    const rAF = ksGlobal.requestAnimationFrame;
    if (typeof rAF === "function") {
      rAF(scheduleScrollend);
    } else {
      Promise.resolve().then(() => setTimeout(scheduleScrollend, 0));
    }
  }
  return after;
}

function setScrollOffset(
  x: unknown,
  y: unknown,
  fireEvent = true,
  setter: ViewportScrollSetter = setScrollOffsetCb(),
  behavior: "instant" | "smooth" = "instant",
): { x: number; y: number } {
  if (behavior === "smooth") {
    const targetX = Math.max(0, Number(x) || 0);
    const targetY = Math.max(0, Number(y) || 0);
    const before = scrollOffset();
    if (targetX === before.x && targetY === before.y) return before;
    cancelSmoothScroll("viewport");
    startSmoothScroll(
      "viewport",
      before.x,
      before.y,
      targetX,
      targetY,
      (stepX, stepY) => {
        writeViewportOffset(stepX, stepY, fireEvent, setter);
      },
      () => {},
    );
    return { x: targetX, y: targetY };
  }
  cancelSmoothScroll("viewport");
  return writeViewportOffset(x, y, fireEvent, setter);
}

export { scrollOffset, setScrollOffset, scrollByWheel, fireElementScroll, nodeScrollInfoSafe };
