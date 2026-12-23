// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Text stepping for Selection.modify: code point and word boundaries, plus a
// simple bidi visual order for left/right movement.

export type ModifyDirection = "forward" | "backward" | "left" | "right";
export type BaseDir = "ltr" | "rtl" | "auto";

const MAX_BIDI_RUN_LENGTH = 65_536;

let wordSegmenter: Intl.Segmenter | null = null;

// These step by UTF-16 code point, not by grapheme cluster: a combining mark or
// a multi-code-point emoji sequence is several steps. The names say so.
function nextCodePoint(text: string, offset: number): number {
  if (offset >= text.length) return text.length;

  const high = text.charCodeAt(offset);
  const low = text.charCodeAt(offset + 1);
  const isPair = high >= 0xd800 && high <= 0xdbff && low >= 0xdc00 && low <= 0xdfff;

  return isPair ? offset + 2 : offset + 1;
}

function prevCodePoint(text: string, offset: number): number {
  if (offset <= 0) return 0;

  const low = text.charCodeAt(offset - 1);
  const high = text.charCodeAt(offset - 2);
  const isPair = offset >= 2 && low >= 0xdc00 && low <= 0xdfff && high >= 0xd800 && high <= 0xdbff;

  return isPair ? offset - 2 : offset - 1;
}

// A visual step that lands inside a surrogate pair moves to the pair's far edge.
function snapSurrogate(text: string, offset: number, forward: boolean): number {
  if (offset <= 0 || offset >= text.length) return offset;

  const low = text.charCodeAt(offset);
  const high = text.charCodeAt(offset - 1);
  const isPair = low >= 0xdc00 && low <= 0xdfff && high >= 0xd800 && high <= 0xdbff;

  return isPair ? (forward ? offset + 1 : offset - 1) : offset;
}

function bidiClassAt(text: string, index: number): boolean | null {
  const c = text.charCodeAt(index);
  const rtl =
    (c >= 0x0590 && c <= 0x08ff) || (c >= 0xfb1d && c <= 0xfdff) || (c >= 0xfe70 && c <= 0xfefc);
  if (rtl) return true;

  const ltr =
    (c >= 0x0041 && c <= 0x005a) ||
    (c >= 0x0061 && c <= 0x007a) ||
    (c >= 0x00c0 && c <= 0x02b8) ||
    (c >= 0x0300 && c <= 0x058f);

  return ltr ? false : null;
}

export function paragraphRtl(text: string, baseDir: BaseDir): boolean {
  if (baseDir === "rtl") return true;
  if (baseDir === "ltr") return false;

  for (let i = 0; i < text.length; i = nextCodePoint(text, i)) {
    const dir = bidiClassAt(text, i);
    if (dir !== null) return dir;
  }

  return false;
}

// UAX #9 N1/N2: a neutral takes a direction shared by its neighbours,
// otherwise the paragraph direction.
function resolveDirections(text: string, paraRtl: boolean): Array<boolean | null> {
  const dir: Array<boolean | null> = [];
  for (let i = 0; i < text.length; i++) {
    dir.push(bidiClassAt(text, i));
  }

  let previous: boolean | null = null;
  for (let i = 0; i < dir.length; i++) {
    if (dir[i] !== null) {
      previous = dir[i] ?? null;
      continue;
    }

    let end = i;
    while (end < dir.length && dir[end] === null) {
      end++;
    }

    // end is the first strong character to the right (or the end of the text),
    // so this is a direct read. Every neutral character is visited once while
    // finding end and once while filling, and all-neutral text is one run: the
    // whole pass stays linear.
    const next: boolean | null = end < dir.length ? (dir[end] ?? null) : null;
    const fill = previous !== null && previous === next ? previous : paraRtl;

    for (let k = i; k < end; k++) {
      dir[k] = fill;
    }

    i = end - 1;
  }

  return dir;
}

interface VisualOrder {
  readonly chars: number[];
  readonly rtl: boolean[];
}

// Visual order of the text's code units: LTR runs in logical order, RTL runs
// reversed, and the runs reversed when the paragraph is RTL.
function visualOrder(text: string, paraRtl: boolean): VisualOrder {
  const dir = resolveDirections(text, paraRtl);

  const runs: Array<[number, number]> = [];
  for (let i = 0; i < text.length;) {
    let j = i + 1;
    while (j < text.length && dir[j] === dir[i]) {
      j++;
    }
    runs.push([i, j]);
    i = j;
  }
  if (paraRtl) runs.reverse();

  const chars: number[] = [];
  const rtl: boolean[] = [];
  for (const [from, to] of runs) {
    if (dir[from] === true) {
      for (let c = to - 1; c >= from; c--) {
        chars.push(c);
        rtl.push(true);
      }
    } else {
      for (let c = from; c < to; c++) {
        chars.push(c);
        rtl.push(false);
      }
    }
  }

  return { chars, rtl };
}

function leftEdge(order: VisualOrder, slot: number): number {
  const char = order.chars[slot] ?? 0;
  return order.rtl[slot] ? char + 1 : char;
}

function rightEdge(order: VisualOrder, slot: number): number {
  const char = order.chars[slot] ?? 0;
  return order.rtl[slot] ? char : char + 1;
}

function caretMatches(order: VisualOrder, slot: number, offset: number): boolean {
  if (slot > 0 && rightEdge(order, slot - 1) === offset) return true;
  return slot < order.chars.length && leftEdge(order, slot) === offset;
}

function firstSlotWithEdge(
  order: VisualOrder,
  offset: number,
  edgeOf: (order: VisualOrder, slot: number) => number,
): number {
  for (let slot = 0; slot < order.chars.length; slot++) {
    if (edgeOf(order, slot) === offset) return slot;
  }
  return -1;
}

function findCaret(order: VisualOrder, offset: number, movingRight: boolean, hint: number): number {
  if (hint >= 0 && hint <= order.chars.length && caretMatches(order, hint, offset)) {
    return hint;
  }

  const left = firstSlotWithEdge(order, offset, leftEdge);
  const right = firstSlotWithEdge(order, offset, rightEdge);

  if (movingRight) {
    if (left >= 0) return left;
    return right >= 0 ? right + 1 : -1;
  }

  if (right >= 0) return right + 1;
  return left;
}

type WordKind = "whitespace" | "word" | "symbol";

interface WordSegment {
  readonly start: number;
  readonly end: number;
  readonly kind: WordKind;
}

function wordKind(part: { segment: string; isWordLike?: boolean }): WordKind {
  if (part.isWordLike) return "word";
  return /\s/.test(part.segment) ? "whitespace" : "symbol";
}

function wordSegments(text: string): WordSegment[] {
  wordSegmenter ??= new Intl.Segmenter("en", { granularity: "word" });
  return [...wordSegmenter.segment(text)].map((part) => ({
    start: part.index,
    end: part.index + part.segment.length,
    kind: wordKind(part),
  }));
}

// Word movement skips whitespace, then takes one word-like segment or one run
// of symbol segments.
function wordBoundary(text: string, offset: number, forward: boolean): number {
  const pos = Math.min(Math.max(offset, 0), text.length);
  const segments = wordSegments(text);
  const step = forward ? 1 : -1;

  let index = -1;
  if (forward) {
    index = segments.findIndex((segment) => segment.end > pos);
  } else {
    for (let k = segments.length - 1; k >= 0; k--) {
      const segment = segments[k];
      if (segment !== undefined && segment.start < pos) {
        index = k;
        break;
      }
    }
  }
  if (index < 0) {
    return forward ? text.length : 0;
  }

  const current = segments[index];
  if (current === undefined) {
    return forward ? text.length : 0;
  }
  if (current.kind === "whitespace") {
    while (segments[index]?.kind === "whitespace") {
      index += step;
    }
    if (index < 0 || index >= segments.length) {
      return forward ? text.length : 0;
    }
  }
  const next = segments[index];
  if (next === undefined) {
    return forward ? text.length : 0;
  }
  if (next.kind === "word") {
    return forward ? next.end : next.start;
  }

  while (segments[index + step]?.kind === "symbol") {
    index += step;
  }
  const edge = segments[index];
  if (edge === undefined) {
    return forward ? text.length : 0;
  }
  return forward ? edge.end : edge.start;
}

export function stepText(
  text: string,
  offset: number,
  direction: ModifyDirection,
  granularity: "character" | "word",
  baseDir: BaseDir,
  hint = -1,
): { offset: number; visualIndex: number } {
  const start = Math.min(Math.max(offset, 0), text.length);

  if (granularity === "character" && (direction === "forward" || direction === "backward")) {
    const step = direction === "forward" ? nextCodePoint(text, start) : prevCodePoint(text, start);
    return { offset: step, visualIndex: -1 };
  }

  const rtl = direction === "left" || direction === "right" ? paragraphRtl(text, baseDir) : false;
  if (granularity === "word") {
    const forward =
      direction === "forward" || (direction === "right" && !rtl) || (direction === "left" && rtl);
    return { offset: wordBoundary(text, start, forward), visualIndex: -1 };
  }

  const length = text.length;
  if (length === 0 || length > MAX_BIDI_RUN_LENGTH) {
    const step = direction === "right" ? nextCodePoint(text, start) : prevCodePoint(text, start);
    return { offset: step, visualIndex: -1 };
  }

  const order = visualOrder(text, rtl);
  const movingRight = direction === "right";
  const slot = findCaret(order, start, movingRight, hint);
  if (slot < 0) {
    return { offset: start, visualIndex: -1 };
  }

  const next = movingRight ? Math.min(slot + 1, length) : Math.max(slot - 1, 0);
  if (next === slot) {
    return { offset: start, visualIndex: slot };
  }

  const boundary = movingRight ? rightEdge(order, next - 1) : leftEdge(order, next);
  const stepped = snapSurrogate(text, boundary, movingRight);
  return {
    offset: stepped,
    visualIndex: caretMatches(order, next, stepped) ? next : -1,
  };
}
