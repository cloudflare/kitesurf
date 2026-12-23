// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Selection API compatibility: tri-state direction and type, bidi-aware word and
// character movement, composed-range validation, coalesced selectionchange, and
// the Document.open() lifecycle. SelectionImpl keeps its range in private
// fields, so this layer wraps its prototype and tracks state in a WeakMap.

import type * as Idl from "./idl/types.generated.js";
import { DOCUMENT_FRAGMENT_NODE, ELEMENT_NODE, TEXT_NODE } from "./constants.js";
import { dispatchTrustedEvent } from "./events/dispatch.js";
import { KsEvent } from "./events/event.js";
import type { NodeBase } from "./node-base.js";
import { nodeLength } from "./range.js";
import { registerDocumentResetHook } from "./state.js";

export type SelectionDirection = "none" | "forward" | "backward";
export type SelectionType = "None" | "Caret" | "Range";
export type ModifyAlter = "move" | "extend";
export type ModifyDirection = "forward" | "backward" | "left" | "right";
export type ModifyGranularity =
  | "character"
  | "word"
  | "line"
  | "lineboundary"
  | "sentence"
  | "sentenceboundary"
  | "paragraph"
  | "paragraphboundary"
  | "documentboundary";

export interface SelectionCompatTarget {
  readonly rangeCount: number;
  readonly isCollapsed: boolean;
  readonly type: string;
  readonly direction: string;
  readonly anchorNode: Idl.Node | null;
  readonly anchorOffset: number;
  readonly focusNode: Idl.Node | null;
  readonly focusOffset: number;
  getRangeAt(index: number): Idl.Range;
  addRange(range: Idl.Range): void;
  removeRange(range: Idl.Range): void;
  removeAllRanges(): void;
  empty(): void;
  collapse(node: Idl.Node | null, offset?: number): void;
  setPosition(node: Idl.Node | null, offset?: number): void;
  collapseToStart(): void;
  collapseToEnd(): void;
  extend(node: Idl.Node, offset?: number): void;
  setBaseAndExtent(
    anchorNode: Idl.Node,
    anchorOffset: number,
    focusNode: Idl.Node,
    focusOffset: number,
  ): void;
  selectAllChildren(node: Idl.Node): void;
  deleteFromDocument(): void;
  getComposedRanges(options?: Idl.GetComposedRangesOptions): Idl.StaticRange[];
  modify(alter?: string, direction?: string, granularity?: string): void;
}

export interface SelectionCompatDeps {
  /** Returns the owning document for dispatching `selectionchange` and `Document.open()`. */
  getDocument: () => object | null;
  /** Optional custom event dispatcher; defaults to a trusted `selectionchange` event. */
  dispatchSelectionChange?: (doc: object) => void;
  /** Optional timer scheduler for tests; defaults to `setTimeout` / `clearTimeout`. */
  scheduleTask?: (cb: () => void) => ReturnType<typeof setTimeout>;
  cancelTask?: (handle: ReturnType<typeof setTimeout>) => void;
  /** Optional shadow-root guard; defaults to `isShadowRootLike`. */
  isShadowRoot?: (value: unknown) => boolean;
}

export interface DocumentOpenSelectionOptions {
  /**
   * True clears every range. False, the default, keeps the same Selection object
   * and collapses a document-rooted range to `(doc, 0)`.
   */
  clearRanges?: boolean;
}

export interface SelectionCompatHandle {
  /** Resets all compat state (called automatically by `registerDocumentResetHook`). */
  reset(): void;
  /** Handles `Document.open()` while preserving Selection object identity. */
  onDocumentOpen(
    selection: SelectionCompatTarget,
    doc: Idl.Node,
    options?: DocumentOpenSelectionOptions,
  ): void;
}

type TimerHandle = ReturnType<typeof setTimeout>;
type ScheduleDeps = Pick<
  SelectionCompatDeps,
  "dispatchSelectionChange" | "scheduleTask" | "cancelTask"
>;

// The methods and the direction getter captured before this layer wraps them.
interface SelectionOriginals {
  addRange(this: SelectionCompatTarget, range: Idl.Range): void;
  removeAllRanges(this: SelectionCompatTarget): void;
  collapse(this: SelectionCompatTarget, node: Idl.Node | null, offset?: number): void;
  collapseToStart(this: SelectionCompatTarget): void;
  collapseToEnd(this: SelectionCompatTarget): void;
  extend(this: SelectionCompatTarget, node: Idl.Node, offset?: number): void;
  setBaseAndExtent(
    this: SelectionCompatTarget,
    anchorNode: Idl.Node,
    anchorOffset: number,
    focusNode: Idl.Node,
    focusOffset: number,
  ): void;
  selectAllChildren(this: SelectionCompatTarget, node: Idl.Node): void;
  deleteFromDocument(this: SelectionCompatTarget): void;
  getComposedRanges(
    this: SelectionCompatTarget,
    options?: Idl.GetComposedRangesOptions,
  ): Idl.StaticRange[];
  modify(
    this: SelectionCompatTarget,
    alter?: string,
    direction?: string,
    granularity?: string,
  ): void;
  direction(this: SelectionCompatTarget): string;
}

// The caret's visual slot is only meaningful for the text it was measured in, so
// it is stored beside that text and dropped when either one changes.
interface SelectionCompatState {
  direction: SelectionDirection;
  crossShadowDirection: "forward" | "backward" | null;
  lastSnapshot: string | null;
  visualNode: NodeBase | null;
  visualOffset: number;
  visualIndex: number;
  generation: number;
}

const MAX_BIDI_RUN_LENGTH = 65_536;
const MAX_ANCESTOR_HOPS = 1024;

const WORD_WHITESPACE = 0;
const WORD_LETTER = 1;
const WORD_HANGUL = 2;
const WORD_CJK = 3;
const WORD_SYMBOL = 4;

const installedProtos = new WeakSet<object>();
const installedHandles = new WeakMap<object, SelectionCompatHandle>();
const selectionStates = new WeakMap<object, SelectionCompatState>();
const pendingSelectionChangeTimers = new Map<
  object,
  { handle: TimerHandle; cancel: (handle: TimerHandle) => void }
>();

let stateGeneration = 0;

function resetSelectionCompatState(): void {
  for (const entry of pendingSelectionChangeTimers.values()) entry.cancel(entry.handle);
  pendingSelectionChangeTimers.clear();
  stateGeneration += 1;
}

registerDocumentResetHook(resetSelectionCompatState);

function stateFor(selection: object): SelectionCompatState {
  const existing = selectionStates.get(selection);
  if (existing !== undefined && existing.generation === stateGeneration) return existing;
  const fresh: SelectionCompatState = {
    direction: "none",
    crossShadowDirection: null,
    lastSnapshot: null,
    visualNode: null,
    visualOffset: -1,
    visualIndex: -1,
    generation: stateGeneration,
  };
  selectionStates.set(selection, fresh);
  return fresh;
}

function clearVisualHint(state: SelectionCompatState): void {
  state.lastSnapshot = null;
  state.visualNode = null;
  state.visualOffset = -1;
  state.visualIndex = -1;
  state.crossShadowDirection = null;
}

function visualHintFor(
  state: SelectionCompatState,
  node: NodeBase,
  text: string,
  offset: number,
): number | undefined {
  if (state.visualNode !== node || state.visualOffset !== offset) return undefined;
  if (state.lastSnapshot !== text) return undefined;
  return state.visualIndex >= 0 ? state.visualIndex : undefined;
}

function storeVisualHint(
  state: SelectionCompatState,
  node: NodeBase,
  text: string,
  offset: number,
  visualIndex: number,
): void {
  if (visualIndex < 0) {
    clearVisualHint(state);
    return;
  }
  state.lastSnapshot = text;
  state.visualNode = node;
  state.visualOffset = offset;
  state.visualIndex = visualIndex;
}

function defaultDispatchSelectionChange(doc: object): void {
  dispatchTrustedEvent(doc, new KsEvent("selectionchange"));
}

function defaultScheduleTask(cb: () => void): TimerHandle {
  return setTimeout(cb, 0);
}

function defaultCancelTask(handle: TimerHandle): void {
  clearTimeout(handle);
}

function clampOffset(offset: number, length: number): number {
  if (!Number.isFinite(offset)) return 0;
  const whole = Math.trunc(offset);
  if (whole <= 0) return 0;
  return whole >= length ? length : whole;
}

function isHighSurrogate(code: number): boolean {
  return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
  return code >= 0xdc00 && code <= 0xdfff;
}

function nextCodeUnitIndex(text: string, index: number): number {
  if (isHighSurrogate(text.charCodeAt(index)) && isLowSurrogate(text.charCodeAt(index + 1))) {
    return index + 2;
  }
  return index + 1;
}

function previousCodeUnitIndex(text: string, index: number): number {
  if (index >= 2 && isLowSurrogate(text.charCodeAt(index - 1))) {
    if (isHighSurrogate(text.charCodeAt(index - 2))) return index - 2;
  }
  return index - 1;
}

function nextGraphemeOffset(text: string, offset: number): number {
  return offset >= text.length ? text.length : nextCodeUnitIndex(text, offset);
}

function prevGraphemeOffset(text: string, offset: number): number {
  return offset <= 0 ? 0 : previousCodeUnitIndex(text, offset);
}

// A visual step that lands inside a surrogate pair moves to the pair's far edge.
function snapSurrogateBoundary(text: string, offset: number, forward: boolean): number {
  if (offset <= 0 || offset >= text.length) return offset;
  if (!isLowSurrogate(text.charCodeAt(offset))) return offset;
  if (!isHighSurrogate(text.charCodeAt(offset - 1))) return offset;
  return forward ? offset + 1 : offset - 1;
}

function wordClassAt(text: string, index: number): number {
  const code = text.charCodeAt(index);
  if (code <= 0x7f) {
    if (code === 0x20 || (code >= 0x09 && code <= 0x0d)) return WORD_WHITESPACE;
    if (code === 0x5f) return WORD_LETTER;
    if (code >= 0x30 && code <= 0x39) return WORD_LETTER;
    if (code >= 0x41 && code <= 0x5a) return WORD_LETTER;
    if (code >= 0x61 && code <= 0x7a) return WORD_LETTER;
    return WORD_SYMBOL;
  }
  if (code >= 0x1100 && code <= 0x11ff) return WORD_HANGUL;
  if (code >= 0x3130 && code <= 0x318f) return WORD_HANGUL;
  if (code >= 0xac00 && code <= 0xd7af) return WORD_HANGUL;
  if (code >= 0x3040 && code <= 0x30ff) return WORD_CJK;
  if (code >= 0x4e00 && code <= 0x9fff) return WORD_CJK;
  if (code >= 0x00c0 && code <= 0x024f) return WORD_LETTER;
  if (code >= 0x0370 && code <= 0x04ff) return WORD_LETTER;
  if (code >= 0x2000 && code <= 0x206f) return WORD_SYMBOL;
  const ch = text.charAt(index);
  if (/\s/.test(ch)) return WORD_WHITESPACE;
  return /[\p{L}\p{N}]/u.test(ch) ? WORD_LETTER : WORD_SYMBOL;
}

type BidiClass = "L" | "R" | "N";

interface BidiRun {
  readonly start: number;
  readonly end: number;
  readonly rtl: boolean;
}

interface VisualMap {
  readonly chars: number[];
  readonly rtl: boolean[];
}

function bidiClassAt(text: string, index: number): BidiClass {
  const code = text.charCodeAt(index);
  if (
    (code >= 0x0590 && code <= 0x08ff) ||
    (code >= 0xfb1d && code <= 0xfdff) ||
    (code >= 0xfe70 && code <= 0xfefc)
  ) {
    return "R";
  }
  if (
    (code >= 0x0041 && code <= 0x005a) ||
    (code >= 0x0061 && code <= 0x007a) ||
    (code >= 0x00c0 && code <= 0x02b8) ||
    (code >= 0x0300 && code <= 0x058f)
  ) {
    return "L";
  }
  return "N";
}

function resolveParagraphRtl(text: string, baseDir: "ltr" | "rtl" | "auto"): boolean {
  if (baseDir === "rtl") return true;
  if (baseDir === "ltr") return false;
  for (let i = 0; i < text.length; i = nextCodeUnitIndex(text, i)) {
    const cls = bidiClassAt(text, i);
    if (cls === "R") return true;
    if (cls === "L") return false;
  }
  return false;
}

// UAX #9 N1/N2 in one pass: a neutral takes a direction shared by its
// neighbours, otherwise the paragraph's direction.
function bidiRuns(text: string, paraRtl: boolean): BidiRun[] {
  const length = text.length;
  const strong: Array<boolean | null> = new Array(length).fill(null);
  for (let i = 0; i < length; i++) {
    const cls = bidiClassAt(text, i);
    if (cls === "R") strong[i] = true;
    else if (cls === "L") strong[i] = false;
  }
  const upcoming: Array<boolean | null> = new Array(length).fill(null);
  let nextStrong: boolean | null = null;
  for (let i = length - 1; i >= 0; i--) {
    upcoming[i] = nextStrong;
    const own = strong[i];
    if (own !== null) nextStrong = own;
  }
  const runs: BidiRun[] = [];
  let previousStrong: boolean | null = null;
  for (let i = 0; i < length; i++) {
    const own = strong[i];
    let rtl = paraRtl;
    if (own !== null) {
      rtl = own;
      previousStrong = own;
    } else if (previousStrong !== null && previousStrong === upcoming[i]) {
      rtl = previousStrong;
    }
    const last = runs[runs.length - 1];
    if (last !== undefined && last.rtl === rtl)
      runs[runs.length - 1] = { start: last.start, end: i + 1, rtl };
    else runs.push({ start: i, end: i + 1, rtl });
  }
  return runs;
}

function buildVisualMap(text: string, paraRtl: boolean): VisualMap {
  const runs = bidiRuns(text, paraRtl);
  const ordered = paraRtl ? runs.slice().reverse() : runs;
  const chars: number[] = [];
  const rtl: boolean[] = [];
  for (const run of ordered) {
    if (run.rtl) {
      for (let c = run.end - 1; c >= run.start; c--) {
        chars.push(c);
        rtl.push(true);
      }
    } else {
      for (let c = run.start; c < run.end; c++) {
        chars.push(c);
        rtl.push(false);
      }
    }
  }
  return { chars, rtl };
}

function leftBoundary(map: VisualMap, slot: number): number {
  const char = map.chars[slot];
  return map.rtl[slot] ? char + 1 : char;
}

function rightBoundary(map: VisualMap, slot: number): number {
  const char = map.chars[slot];
  return map.rtl[slot] ? char : char + 1;
}

function caretMatches(map: VisualMap, slot: number, offset: number): boolean {
  const length = map.chars.length;
  if (slot > 0 && rightBoundary(map, slot - 1) === offset) return true;
  return slot < length && leftBoundary(map, slot) === offset;
}

// A bidi seam gives one logical offset two visual slots; the caller's hint picks
// the one the caret reached, otherwise the slot on the side it is moving toward.
function caretVisualIndex(
  map: VisualMap,
  offset: number,
  movingRight: boolean,
  hint: number | undefined,
): number {
  const length = map.chars.length;
  if (hint !== undefined && hint >= 0 && hint <= length && caretMatches(map, hint, offset)) {
    return hint;
  }
  if (movingRight) {
    for (let slot = 0; slot < length; slot++) {
      if (leftBoundary(map, slot) === offset) return slot;
    }
    for (let slot = 0; slot < length; slot++) {
      if (rightBoundary(map, slot) === offset) return slot + 1;
    }
    return -1;
  }
  for (let slot = 1; slot <= length; slot++) {
    if (rightBoundary(map, slot - 1) === offset) return slot;
  }
  for (let slot = 0; slot < length; slot++) {
    if (leftBoundary(map, slot) === offset) return slot;
  }
  return -1;
}

function isIterableLike(value: unknown): value is Iterable<unknown> {
  if (value === null || typeof value !== "object") return false;
  return typeof Reflect.get(value, Symbol.iterator) === "function";
}

function isShadowRootLike(value: unknown): boolean {
  if (value === null || typeof value !== "object") return false;
  if (Reflect.get(value, "nodeType") !== DOCUMENT_FRAGMENT_NODE) return false;
  return Reflect.get(value, "host") !== null && Reflect.get(value, "host") !== undefined;
}

function isNodeBaseLike(value: unknown): value is NodeBase {
  if (value === null || typeof value !== "object") return false;
  return "_id" in value && typeof Reflect.get(value, "nodeType") === "number";
}

function textDataOf(node: Idl.Node): string | null {
  if (node.nodeType !== TEXT_NODE) return null;
  const data = Reflect.get(node, "data");
  return typeof data === "string" ? data : null;
}

function isDirElement(value: object): value is { getAttribute(name: string): string | null } {
  return typeof Reflect.get(value, "getAttribute") === "function";
}

function resolveBaseDir(node: Idl.Node | null): "ltr" | "rtl" | "auto" {
  let current = node;
  for (let hops = 0; current !== null && hops < MAX_ANCESTOR_HOPS; hops++) {
    if (current.nodeType === ELEMENT_NODE && isDirElement(current)) {
      const raw = current.getAttribute("dir");
      const dir = typeof raw === "string" ? raw.toLowerCase() : "";
      if (dir === "ltr" || dir === "rtl" || dir === "auto") return dir;
    }
    current = current.parentNode;
  }
  return "ltr";
}

function isModifyAlter(value: string): value is ModifyAlter {
  return value === "move" || value === "extend";
}

function isModifyDirection(value: string): value is ModifyDirection {
  return value === "forward" || value === "backward" || value === "left" || value === "right";
}

function isModifyGranularity(value: string): value is ModifyGranularity {
  return (
    value === "character" ||
    value === "word" ||
    value === "line" ||
    value === "lineboundary" ||
    value === "sentence" ||
    value === "sentenceboundary" ||
    value === "paragraph" ||
    value === "paragraphboundary" ||
    value === "documentboundary"
  );
}

function applyOffset(
  selection: SelectionCompatTarget,
  original: SelectionOriginals,
  alter: ModifyAlter,
  node: Idl.Node,
  offset: number,
): void {
  if (alter === "move") {
    original.collapse.call(selection, node, offset);
    return;
  }
  const anchor = selection.anchorNode;
  if (anchor === null) return;
  original.setBaseAndExtent.call(selection, anchor, selection.anchorOffset, node, offset);
}

function syncDirectionAfterStep(
  selection: SelectionCompatTarget,
  state: SelectionCompatState,
  original: SelectionOriginals,
  alter: ModifyAlter,
): void {
  if (alter === "move" || selection.isCollapsed) {
    state.direction = "none";
    return;
  }
  state.direction = original.direction.call(selection) === "backward" ? "backward" : "forward";
}

function collapseToLogicalEdge(
  selection: SelectionCompatTarget,
  original: SelectionOriginals,
  direction: ModifyDirection,
  paraRtl: boolean,
): void {
  const toEnd =
    direction === "forward" ||
    (direction === "right" && !paraRtl) ||
    (direction === "left" && paraRtl);
  if (toEnd) original.collapseToEnd.call(selection);
  else original.collapseToStart.call(selection);
}

/** Pure helper: computes W3C Selection.direction ("none" | "forward" | "backward"). */
export function computeSelectionDirection(
  rangeCount: number,
  isCollapsed: boolean,
  trackedDirection: SelectionDirection,
): SelectionDirection {
  if (rangeCount === 0) return "none";
  if (isCollapsed) return "none";
  return trackedDirection;
}

/** Pure helper: computes W3C Selection.type ("None" | "Caret" | "Range"). */
export function computeSelectionType(rangeCount: number, isCollapsed: boolean): SelectionType {
  if (rangeCount === 0) return "None";
  return isCollapsed ? "Caret" : "Range";
}

/**
 * Pure helper: computes the next word boundary index in `text` from `offset`,
 * across whitespace, symbol runs and script transitions such as Hangul/Latin.
 */
export function resolveWordBoundary(text: string, offset: number, forward: boolean): number {
  const length = text.length;
  let index = clampOffset(offset, length);
  if (forward) {
    while (index < length && wordClassAt(text, index) === WORD_WHITESPACE) {
      index = nextCodeUnitIndex(text, index);
    }
    if (index >= length) return length;
    const kind = wordClassAt(text, index);
    while (index < length && wordClassAt(text, index) === kind) {
      index = nextCodeUnitIndex(text, index);
    }
    return index;
  }
  while (index > 0) {
    const previous = previousCodeUnitIndex(text, index);
    if (wordClassAt(text, previous) !== WORD_WHITESPACE) break;
    index = previous;
  }
  if (index <= 0) return 0;
  const kind = wordClassAt(text, previousCodeUnitIndex(text, index));
  while (index > 0) {
    const previous = previousCodeUnitIndex(text, index);
    if (wordClassAt(text, previous) !== kind) break;
    index = previous;
  }
  return index;
}

/**
 * Pure helper: computes one visual or logical character step in `text`,
 * supporting surrogate pairs, `dir="ltr"|"rtl"|"auto"` and mixed bidi runs.
 */
export function resolveBidiCharacterStep(
  text: string,
  offset: number,
  direction: ModifyDirection,
  baseDir: "ltr" | "rtl" | "auto",
): number {
  return resolveBidiCharacterStepWithVisual(text, offset, direction, baseDir).offset;
}

/**
 * Pure helper: as `resolveBidiCharacterStep`, also reporting the caret's visual
 * slot so the next step keeps its bidi-seam affinity. -1 means no reusable slot.
 */
export function resolveBidiCharacterStepWithVisual(
  text: string,
  offset: number,
  direction: ModifyDirection,
  baseDir: "ltr" | "rtl" | "auto",
  hintVisualIndex?: number,
): { offset: number; visualIndex: number } {
  const length = text.length;
  const start = clampOffset(offset, length);
  const movingRight = direction === "right";
  const forward = direction === "forward" || movingRight;
  const logicalStep = forward ? nextGraphemeOffset(text, start) : prevGraphemeOffset(text, start);
  if (direction === "forward" || direction === "backward") {
    return { offset: logicalStep, visualIndex: -1 };
  }
  if (length === 0 || length > MAX_BIDI_RUN_LENGTH) {
    return { offset: logicalStep, visualIndex: -1 };
  }
  const map = buildVisualMap(text, resolveParagraphRtl(text, baseDir));
  const caret = caretVisualIndex(map, start, movingRight, hintVisualIndex);
  if (caret < 0) return { offset: start, visualIndex: -1 };
  const next = movingRight ? Math.min(caret + 1, length) : Math.max(caret - 1, 0);
  if (next === caret) return { offset: start, visualIndex: caret };
  const boundary = movingRight ? rightBoundary(map, next - 1) : leftBoundary(map, next);
  const stepped = snapSurrogateBoundary(text, boundary, movingRight);
  const visualIndex = caretMatches(map, next, stepped) ? next : -1;
  return { offset: stepped, visualIndex };
}

/**
 * Pure helper: validates `GetComposedRangesOptions` per W3C Selection API,
 * returning the validated array of ShadowRoot objects or throwing TypeError.
 */
export function validateComposedRangeOptions(
  options: unknown,
  isShadowRoot: (value: unknown) => boolean,
): object[] {
  if (options === undefined || options === null) return [];
  if (typeof options !== "object") {
    throw new TypeError(
      "Failed to execute 'getComposedRanges' on 'Selection': parameter is not an object.",
    );
  }
  const shadowRoots = Reflect.get(options, "shadowRoots");
  if (shadowRoots === undefined || shadowRoots === null) return [];
  if (!isIterableLike(shadowRoots)) {
    throw new TypeError(
      "Failed to execute 'getComposedRanges' on 'Selection': shadowRoots is not iterable.",
    );
  }
  const roots: object[] = [];
  for (const root of shadowRoots) {
    if (root === null || typeof root !== "object" || !isShadowRoot(root)) {
      throw new TypeError(
        "Failed to execute 'getComposedRanges' on 'Selection': " +
          "parameter is not of type 'ShadowRoot'.",
      );
    }
    roots.push(root);
  }
  return roots;
}

/**
 * Pure helper: coalesces `selectionchange` notifications per document within a single task.
 */
export function scheduleCoalescedSelectionChange(doc: object, deps?: ScheduleDeps): void {
  if (pendingSelectionChangeTimers.has(doc)) return;
  const dispatch = deps?.dispatchSelectionChange ?? defaultDispatchSelectionChange;
  const schedule = deps?.scheduleTask ?? defaultScheduleTask;
  const cancel = deps?.cancelTask ?? defaultCancelTask;
  let fired = false;
  const handle = schedule(() => {
    fired = true;
    pendingSelectionChangeTimers.delete(doc);
    try {
      dispatch(doc);
    } catch {}
  });
  if (!fired) pendingSelectionChangeTimers.set(doc, { handle, cancel });
}

/** Handles `Document.open()` selection clearing/collapsing while keeping Selection identity. */
export function handleDocumentOpenForSelection(
  selection: SelectionCompatTarget,
  doc: Idl.Node,
  options?: DocumentOpenSelectionOptions,
  deps?: ScheduleDeps,
): void {
  const state = stateFor(selection);
  const hadLiveRange = selection.rangeCount > 0;
  if (options?.clearRanges === true) {
    selection.removeAllRanges();
    // An empty selection has nothing to clear, so nothing else reports the reset.
    if (!hadLiveRange) scheduleCoalescedSelectionChange(doc, deps);
  } else if (hadLiveRange) {
    const range = selection.getRangeAt(0);
    const startRooted = range.startContainer.getRootNode() === doc;
    const endRooted = range.endContainer.getRootNode() === doc;
    if (startRooted && endRooted) selection.collapse(doc, 0);
    else selection.removeAllRanges();
  }
  state.direction = "none";
  clearVisualHint(state);
}

function originalSelectionMethods(proto: object): SelectionOriginals {
  const directionDescriptor = Object.getOwnPropertyDescriptor(proto, "direction");
  return {
    addRange: Reflect.get(proto, "addRange"),
    removeAllRanges: Reflect.get(proto, "removeAllRanges"),
    collapse: Reflect.get(proto, "collapse"),
    collapseToStart: Reflect.get(proto, "collapseToStart"),
    collapseToEnd: Reflect.get(proto, "collapseToEnd"),
    extend: Reflect.get(proto, "extend"),
    setBaseAndExtent: Reflect.get(proto, "setBaseAndExtent"),
    selectAllChildren: Reflect.get(proto, "selectAllChildren"),
    deleteFromDocument: Reflect.get(proto, "deleteFromDocument"),
    getComposedRanges: Reflect.get(proto, "getComposedRanges"),
    modify: Reflect.get(proto, "modify"),
    direction: directionDescriptor?.get ?? (() => "forward"),
  };
}

function defineSelectionMethod(proto: object, name: string, value: Function): void {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    writable: true,
    value,
  });
}

function originalDirectionOf(
  selection: SelectionCompatTarget,
  original: SelectionOriginals,
): SelectionDirection {
  return original.direction.call(selection) === "backward" ? "backward" : "forward";
}

// Applies one word or character step inside the focus Text node. Returns false
// when the step leaves the node, so the caller falls back to Selection.modify.
function applyTextStep(
  selection: SelectionCompatTarget,
  state: SelectionCompatState,
  alter: ModifyAlter,
  direction: ModifyDirection,
  granularity: ModifyGranularity,
  original: SelectionOriginals,
): boolean {
  const focus = selection.focusNode;
  if (focus === null || !isNodeBaseLike(focus)) return false;
  if (granularity !== "character" && granularity !== "word") return false;
  const text = textDataOf(focus);
  if (text === null) return false;
  const offset = selection.focusOffset;
  const baseDir = resolveBaseDir(focus);
  const forward =
    direction === "forward" ||
    (direction === "right" && !resolveParagraphRtl(text, baseDir)) ||
    (direction === "left" && resolveParagraphRtl(text, baseDir));
  if (granularity === "character" && (direction === "left" || direction === "right")) {
    const hint = visualHintFor(state, focus, text, offset);
    const step = resolveBidiCharacterStepWithVisual(text, offset, direction, baseDir, hint);
    if (step.offset === offset || step.offset < 0 || step.offset > nodeLength(focus)) return false;
    applyOffset(selection, original, alter, focus, step.offset);
    syncDirectionAfterStep(selection, state, original, alter);
    storeVisualHint(state, focus, text, step.offset, step.visualIndex);
    return true;
  }
  const next =
    granularity === "character"
      ? forward
        ? nextGraphemeOffset(text, offset)
        : prevGraphemeOffset(text, offset)
      : resolveWordBoundary(text, offset, forward);
  if (next === offset || next < 0 || next > nodeLength(focus)) return false;
  applyOffset(selection, original, alter, focus, next);
  syncDirectionAfterStep(selection, state, original, alter);
  clearVisualHint(state);
  return true;
}

/** Installs Selection API compatibility enhancements idempotently onto `SelectionProto`. */
export function installSelectionCompat(
  selectionProto: object,
  deps: Partial<SelectionCompatDeps> = {},
): SelectionCompatHandle {
  const installed = installedHandles.get(selectionProto);
  if (installedProtos.has(selectionProto) && installed !== undefined) return installed;
  const resolved: Required<SelectionCompatDeps> = {
    getDocument: deps.getDocument ?? (() => null),
    dispatchSelectionChange: deps.dispatchSelectionChange ?? defaultDispatchSelectionChange,
    scheduleTask: deps.scheduleTask ?? defaultScheduleTask,
    cancelTask: deps.cancelTask ?? defaultCancelTask,
    isShadowRoot: deps.isShadowRoot ?? isShadowRootLike,
  };
  const original = originalSelectionMethods(selectionProto);
  const handle: SelectionCompatHandle = {
    reset(): void {
      resetSelectionCompatState();
    },
    onDocumentOpen(
      selection: SelectionCompatTarget,
      doc: Idl.Node,
      options?: DocumentOpenSelectionOptions,
    ): void {
      handleDocumentOpenForSelection(selection, doc, options, resolved);
    },
  };

  Object.defineProperty(selectionProto, "type", {
    configurable: true,
    enumerable: true,
    get(this: SelectionCompatTarget): string {
      return computeSelectionType(this.rangeCount, this.isCollapsed);
    },
  });
  Object.defineProperty(selectionProto, "direction", {
    configurable: true,
    enumerable: true,
    get(this: SelectionCompatTarget): string {
      const state = stateFor(this);
      if (state.crossShadowDirection !== null) {
        return state.crossShadowDirection;
      }
      const tracked =
        state.direction !== "none" ? state.direction : originalDirectionOf(this, original);
      const direction = computeSelectionDirection(this.rangeCount, this.isCollapsed, tracked);
      state.direction = direction;
      return direction;
    },
  });

  defineSelectionMethod(
    selectionProto,
    "addRange",
    function addRange(this: SelectionCompatTarget, range: Idl.Range): void {
      const beforeCount = this.rangeCount;
      original.addRange.call(this, range);
      const state = stateFor(this);
      if (beforeCount === 0 && this.rangeCount === 1) {
        state.direction = this.isCollapsed ? "none" : "forward";
      }
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "removeAllRanges",
    function removeAllRanges(this: SelectionCompatTarget): void {
      const state = stateFor(this);
      state.direction = "none";
      clearVisualHint(state);
      // An already empty selection must not schedule a spurious selectionchange.
      if (this.rangeCount === 0) return;
      original.removeAllRanges.call(this);
    },
  );
  defineSelectionMethod(selectionProto, "empty", function empty(this: SelectionCompatTarget): void {
    this.removeAllRanges();
  });
  defineSelectionMethod(
    selectionProto,
    "collapse",
    function collapse(this: SelectionCompatTarget, node: Idl.Node | null, offset?: number): void {
      original.collapse.call(this, node, offset);
      const state = stateFor(this);
      if (this.isCollapsed) state.direction = "none";
      else state.direction = originalDirectionOf(this, original);
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "setPosition",
    function setPosition(
      this: SelectionCompatTarget,
      node: Idl.Node | null,
      offset?: number,
    ): void {
      original.collapse.call(this, node, offset);
      const state = stateFor(this);
      if (this.isCollapsed) state.direction = "none";
      else state.direction = originalDirectionOf(this, original);
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "collapseToStart",
    function collapseToStart(this: SelectionCompatTarget): void {
      original.collapseToStart.call(this);
      const state = stateFor(this);
      state.direction = "none";
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "collapseToEnd",
    function collapseToEnd(this: SelectionCompatTarget): void {
      original.collapseToEnd.call(this);
      const state = stateFor(this);
      state.direction = "none";
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "extend",
    function extend(this: SelectionCompatTarget, node: Idl.Node, offset?: number): void {
      original.extend.call(this, node, offset);
      const state = stateFor(this);
      if (this.rangeCount === 0 || this.isCollapsed) state.direction = "none";
      else state.direction = originalDirectionOf(this, original);
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "setBaseAndExtent",
    function setBaseAndExtent(
      this: SelectionCompatTarget,
      anchorNode: Idl.Node,
      anchorOffset: number,
      focusNode: Idl.Node,
      focusOffset: number,
    ): void {
      original.setBaseAndExtent.call(this, anchorNode, anchorOffset, focusNode, focusOffset);
      const state = stateFor(this);
      clearVisualHint(state);
      const nativeDir = original.direction.call(this);
      const crossShadow =
        typeof anchorNode.getRootNode === "function" &&
        typeof focusNode.getRootNode === "function" &&
        anchorNode.getRootNode() !== focusNode.getRootNode();
      if (crossShadow && (nativeDir === "forward" || nativeDir === "backward")) {
        state.crossShadowDirection = nativeDir;
        state.direction = nativeDir;
      } else if (this.rangeCount === 0 || this.isCollapsed) {
        state.direction = "none";
      } else {
        state.direction = originalDirectionOf(this, original);
      }
    },
  );
  defineSelectionMethod(
    selectionProto,
    "selectAllChildren",
    function selectAllChildren(this: SelectionCompatTarget, node: Idl.Node): void {
      original.selectAllChildren.call(this, node);
      const state = stateFor(this);
      state.direction = this.isCollapsed ? "none" : "forward";
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "deleteFromDocument",
    function deleteFromDocument(this: SelectionCompatTarget): void {
      // Deleting an empty or collapsed selection moves no boundary and removes no
      // content, so it must not report a change.
      if (this.rangeCount === 0 || this.isCollapsed) return;
      original.deleteFromDocument.call(this);
      const state = stateFor(this);
      state.direction = "none";
      clearVisualHint(state);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "getComposedRanges",
    function getComposedRanges(
      this: SelectionCompatTarget,
      options?: Idl.GetComposedRangesOptions,
    ): Idl.StaticRange[] {
      validateComposedRangeOptions(options, resolved.isShadowRoot);
      return original.getComposedRanges.call(this, options);
    },
  );
  defineSelectionMethod(
    selectionProto,
    "modify",
    function modify(
      this: SelectionCompatTarget,
      alter?: string,
      direction?: string,
      granularity?: string,
    ): void {
      if (
        typeof alter === "symbol" ||
        typeof direction === "symbol" ||
        typeof granularity === "symbol"
      ) {
        throw new TypeError("Cannot convert a Symbol value to a string");
      }
      const alt = String(alter == null ? "" : alter).toLowerCase();
      const dir = String(direction == null ? "" : direction).toLowerCase();
      const gran = String(granularity == null ? "" : granularity).toLowerCase();
      if (!isModifyAlter(alt) || !isModifyDirection(dir) || !isModifyGranularity(gran)) return;
      if (this.rangeCount === 0) return;
      const state = stateFor(this);
      if (alt === "move" && gran === "character" && !this.isCollapsed) {
        const focus = this.focusNode;
        const text = focus === null ? "" : (textDataOf(focus) ?? "");
        collapseToLogicalEdge(
          this,
          original,
          dir,
          resolveParagraphRtl(text, resolveBaseDir(focus)),
        );
        state.direction = "none";
        clearVisualHint(state);
        return;
      }
      if (applyTextStep(this, state, alt, dir, gran, original)) return;
      original.modify.call(this, alter, direction, granularity);
      state.direction =
        alt === "move" || this.isCollapsed ? "none" : originalDirectionOf(this, original);
      clearVisualHint(state);
    },
  );

  installedProtos.add(selectionProto);
  installedHandles.set(selectionProto, handle);
  return handle;
}
