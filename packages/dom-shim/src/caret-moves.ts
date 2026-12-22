// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Selection.modify(): where a caret goes by a character, a word, a line or a paragraph. It moves
// over the text that is rendered, and only layout knows which lines that text has.

import {
  documentImpl as document,
  getCaretBeside,
  getCaretLine,
  isElementNode,
  isTextNode,
  nodeFor,
} from "./state.js";
import type { NodeBase } from "./node-base.js";
import type { Element } from "./element/element.js";
import {
  type BoundaryNode,
  SEL_INITIAL_STATE,
  SEL_WHITESPACE_COLLAPSE,
  SEL_WHITESPACE_PRESERVE,
  type SelTextState,
  layoutId,
  nodeText,
  selDisplayOf,
  selIsAtomic,
  selIsBlockDisplay,
  selIsSkipped,
  selStateIn,
  selStyleValue,
} from "./rendered-text.js";

export type Caret = [node: BoundaryNode, offset: number];

const MAX_ANCESTOR_HOPS = 1024;
// Lines of text that a caret cannot enter are passed one at a time.
// A whole page of them must not take forever.
const MAX_LINE_HOPS = 100;
// Stands for an image, a field or whatever else a caret passes in one step.
// No page text needs it, as it exists for this.
const OBJECT = "\uFFFC";

// Characters that follow each other both in a node and in the rendered text.
// The node of an object is its parent, where a caret can be before and after it.
interface Piece {
  at: number;
  node: BoundaryNode;
  offset: number;
  length: number;
}

// The text up to a <br>, a kept newline or the end of a block. It can wrap into several lines on
// the screen. `empty` is where a caret goes if there is no text.
interface Line {
  from: number;
  to: number;
  empty: Caret;
}

interface Mark {
  at: number;
}

// The rendered text of a page, with a newline between its lines, and which node each character
// is from. White space that collapses is not in it, so no move stops there.
class RenderedText {
  text = "";
  readonly lines: Line[] = [];
  readonly #pieces: Piece[] = [];
  readonly #byNode = new Map<BoundaryNode, Piece[]>();
  readonly #starts = new Map<BoundaryNode, Mark>();
  readonly #ends = new Map<BoundaryNode, Mark>();
  #open: Line | null = null;
  #afterNewline: Caret | null = null;
  // A space is only rendered if the line goes on after it. The places after it move by one then,
  // so they wait apart from those before it.
  #space: Caret | null = null;
  #isAfterSpace = false;
  #waiting: Mark[] = [];
  #waitingAfterSpace: Mark[] = [];

  constructor(root: BoundaryNode) {
    if (isElementNode(root)) {
      const parent = root.parentNode;
      if (parent) this.#visitElement(root, parent, 0, SEL_INITIAL_STATE, false);
    } else {
      this.#visitChildren(root, SEL_INITIAL_STATE, false);
    }
    this.#endLine();
    this.#settle(this.#waiting);
  }

  #mark(marks: Map<BoundaryNode, Mark>, node: BoundaryNode): void {
    const mark = { at: -1 };
    marks.set(node, mark);
    (this.#space ? this.#waitingAfterSpace : this.#waiting).push(mark);
  }

  #settle(marks: Mark[]): void {
    for (const mark of marks.splice(0)) mark.at = this.text.length;
  }

  #startLine(place: Caret): void {
    if (this.#open) return;
    if (this.lines.length > 0) this.text += "\n";
    const from = this.text.length;
    this.#open = { from, to: from, empty: this.#afterNewline ?? place };
    this.#afterNewline = null;
    this.lines.push(this.#open);
  }

  #endLine(): void {
    const line = this.#open;
    this.#open = null;
    this.#afterNewline = null;
    this.#space = null;
    this.#isAfterSpace = false;
    for (const mark of this.#waitingAfterSpace.splice(0)) this.#waiting.push(mark);
    if (!line) return;
    this.#settle(this.#waiting);
    line.to = this.text.length;
    const [node, offset] = line.empty;
    if (line.to === line.from && isTextNode(node)) {
      this.#piecesOf(node).push({ at: line.from, node, offset, length: 0 });
    }
  }

  #piecesOf(node: BoundaryNode): Piece[] {
    let pieces = this.#byNode.get(node);
    if (!pieces) {
      pieces = [];
      this.#byNode.set(node, pieces);
    }
    return pieces;
  }

  #addText(node: BoundaryNode, offset: number, run: string): void {
    const last = this.#pieces.at(-1);
    const at = this.text.length;
    const isNext = last?.node === node && last.offset + last.length === offset;
    if (last && isNext && last.at + last.length === at) {
      last.length += run.length;
    } else {
      const piece = { at, node, offset, length: run.length };
      this.#pieces.push(piece);
      this.#piecesOf(node).push(piece);
    }
    this.text += run;
  }

  #flushSpace(): void {
    if (!this.#space) return;
    this.#settle(this.#waiting);
    this.#addText(this.#space[0], this.#space[1], " ");
    this.#waiting = this.#waitingAfterSpace;
    this.#waitingAfterSpace = [];
    this.#space = null;
    this.#isAfterSpace = true;
  }

  #push(node: BoundaryNode, offset: number, run: string): void {
    this.#startLine([node, offset]);
    this.#flushSpace();
    this.#settle(this.#waiting);
    this.#addText(node, offset, run);
    this.#isAfterSpace = false;
  }

  #visitText(node: NodeBase, state: SelTextState): void {
    const data = nodeText(node);
    if (!state.visible) {
      if (/[^ \t\n\f\r]/.test(data)) this.#flushSpace();
      return;
    }
    const keepsBreaks = state.mode !== SEL_WHITESPACE_COLLAPSE;
    const pattern = keepsBreaks
      ? /\r\n?|\n|[ \t\f]+|[^ \t\n\f\r]+/g
      : /[ \t\n\f\r]+|[^ \t\n\f\r]+/g;
    for (const { 0: run, index } of data.matchAll(pattern)) {
      if (keepsBreaks && /^[\r\n]/.test(run)) {
        this.#startLine([node, index]);
        this.#endLine();
        this.#afterNewline = [node, index + run.length];
      } else if (state.mode === SEL_WHITESPACE_PRESERVE || !/^[ \t\n\f\r]/.test(run)) {
        this.#push(node, index, run);
      } else if (this.#open && !this.#isAfterSpace) {
        this.#space ??= [node, index];
      }
    }
  }

  #visitChildren(node: BoundaryNode, state: SelTextState, isEditable: boolean): void {
    const kids = node.childNodes;
    for (let i = 0; kids && i < kids.length; i++) {
      const child = kids[i];
      if (isElementNode(child)) {
        this.#visitElement(child, node, i, state, isEditable);
        continue;
      }
      this.#mark(this.#starts, child);
      if (isTextNode(child)) this.#visitText(child, state);
    }
    this.#mark(this.#ends, node);
  }

  #visitElement(
    el: Element,
    parent: BoundaryNode,
    index: number,
    outer: SelTextState,
    isEditable: boolean,
  ): void {
    this.#mark(this.#starts, el);
    if (selIsSkipped(el)) return;
    if (el.tagName === "BR") {
      this.#startLine([parent, index]);
      this.#endLine();
      return;
    }
    const state = selStateIn(el, outer);
    const editable = el.getAttribute("contenteditable");
    const isIsland = isEditable && editable === "false";
    const isBlock = selIsBlockDisplay(selDisplayOf(el));
    if (isBlock) this.#endLine();
    if (isIsland || !state.selectable || selIsAtomic(el) || /^(BUTTON|svg)$/.test(el.tagName)) {
      if (state.visible) this.#push(parent, index, OBJECT);
    } else {
      this.#visitChildren(el, state, isEditable || editable === "" || editable === "true");
    }
    if (isBlock) this.#endLine();
  }

  // The place of a caret in the text, or -1 if it is in something that no caret can enter.
  // In white space that collapsed it is where the next character is.
  locate(node: BoundaryNode, offset: number): number {
    if (isTextNode(node)) {
      const pieces = this.#byNode.get(node) ?? [];
      for (const piece of pieces) {
        const inside = offset - piece.offset;
        if (inside <= piece.length) return piece.at + Math.max(inside, 0);
      }
      const last = pieces.at(-1);
      if (last) return last.at + last.length;
      return this.#starts.get(node)?.at ?? -1;
    }
    const child = node.childNodes[offset];
    if (child && isTextNode(child)) return this.locate(child, 0);
    const mark = child ? this.#starts.get(child) : this.#ends.get(node);
    return (mark ?? this.#starts.get(node))?.at ?? -1;
  }

  lineAt(at: number): Line {
    return this.lines.find((line) => at <= line.to) ?? this.lines[this.lines.length - 1];
  }

  lineBeside(line: Line, isForward: boolean): Line | undefined {
    return this.lines[this.lines.indexOf(line) + (isForward ? 1 : -1)];
  }

  #pieceAt(at: number): Piece {
    let [low, high] = [0, this.#pieces.length - 1];
    while (low < high) {
      const middle = (low + high + 1) >> 1;
      if (this.#pieces[middle].at <= at) low = middle;
      else high = middle - 1;
    }
    return this.#pieces[low];
  }

  // The caret before the character at `at`, in the node that has it.
  // At the end of a line it stays behind the last one.
  before(at: number): Caret {
    const line = this.lineAt(at);
    if (at >= line.to) return at > line.from ? this.after(at) : line.empty;
    const piece = this.#pieceAt(at);
    return [piece.node, piece.offset + at - piece.at];
  }

  // The caret after the character in front of `at`, in the node that has it. A page tells the two
  // apart, and so does the style of what is typed there.
  after(at: number): Caret {
    if (at <= this.lineAt(at).from) return this.before(at);
    const piece = this.#pieceAt(at - 1);
    return [piece.node, piece.offset + at - piece.at];
  }

  textCaret(at: number): Caret | null {
    const carets = [this.after(at), this.before(at)];
    return carets.find(([node]) => isTextNode(node)) ?? null;
  }
}

const letterSegmenter = () => new Intl.Segmenter(undefined, { granularity: "grapheme" });
const LETTER_REACH = 64;

function byCharacter(text: RenderedText, at: number, isForward: boolean): number {
  const line = text.lineAt(at);
  if (at === (isForward ? line.to : line.from)) {
    const next = text.lineBeside(line, isForward);
    return next ? (isForward ? next.from : next.to) : at;
  }
  const near = isForward
    ? text.text.slice(at, Math.min(at + LETTER_REACH, line.to))
    : text.text.slice(Math.max(at - LETTER_REACH, line.from), at);
  const letters = Array.from(letterSegmenter().segment(near), ({ segment }) => segment.length);
  return isForward ? at + letters[0] : at - letters[letters.length - 1];
}

const LETTER = "[\\p{L}\\p{N}\\p{M}_]";
const WORD = `${LETTER}+(?:['\u2019.]${LETTER}+)*`;
const GAP = `[\\s${OBJECT}]`;
const SIGNS = `[^\\s${OBJECT}\\p{L}\\p{N}\\p{M}_]+`;
const WORD_AFTER = new RegExp(`^${GAP}*(?:${WORD}|${SIGNS})?`, "u");
const WORD_BEFORE = new RegExp(`(?:${WORD}|${SIGNS})?${GAP}*$`, "u");
const WORD_REACH = 2000;

function byWord(text: RenderedText, at: number, isForward: boolean): number {
  if (isForward) {
    const found = WORD_AFTER.exec(text.text.slice(at, at + WORD_REACH));
    return at + (found?.[0].length ?? 0);
  }
  const found = WORD_BEFORE.exec(text.text.slice(Math.max(at - WORD_REACH, 0), at));
  return at - (found?.[0].length ?? 0);
}

// A sentence ends at ., ! or ? with any closing punctuation, before white space or the end of the
// line. One does not go on in the next block.
function bySentence(text: RenderedText, at: number, isForward: boolean): number {
  let line = text.lineAt(at);
  if (at === (isForward ? line.to : line.from)) line = text.lineBeside(line, isForward) ?? line;
  const sentences = text.text.slice(line.from, line.to).matchAll(/[.!?]["')\]\u201d]*(?:\s+|$)/g);
  let start = line.from;
  for (const { 0: end, index } of sentences) {
    const last = line.from + index + end.trimEnd().length;
    if (isForward && last > at) return last;
    const next = line.from + index + end.length;
    if (next < Math.min(at, line.to)) start = next;
  }
  return isForward ? line.to : start;
}

interface Move {
  at: number;
  goal: number;
  caret?: Caret;
}

function onLineBeside(caret: Caret, lines: number, goal: number): [Caret, number] | null {
  const id = layoutId(caret[0]);
  const found = id === null ? null : getCaretBeside?.(id, caret[1], lines, goal);
  const node = found && nodeFor(found[0]);
  return found && node ? [[node, found[1]], found[2]] : null;
}

function byLine(text: RenderedText, at: number, isForward: boolean, goal: number): Move {
  let from = text.textCaret(at);
  for (let hops = 0; from && hops < MAX_LINE_HOPS; hops++) {
    const found = onLineBeside(from, isForward ? 1 : -1, goal);
    if (!found) break;
    [from, goal] = found;
    const next = text.locate(from[0], from[1]);
    if (next >= 0) return { at: next, goal, caret: from };
  }
  // Without a layout the lines of the text have to do. On the last one a caret goes to its end.
  // The first one is the same the other way round.
  const line = text.lineAt(at);
  const next = text.lineBeside(line, isForward);
  const column = at - line.from;
  if (next) return { at: Math.min(next.from + column, next.to), goal };
  return { at: isForward ? line.to : line.from, goal };
}

function byParagraph(text: RenderedText, at: number, isForward: boolean, goal: number): Move {
  const line = text.lineAt(at);
  const next = text.lineBeside(line, isForward);
  if (!next) return { at: isForward ? line.to : line.from, goal };
  const from = text.textCaret(at);
  const place = from && Number.isNaN(goal) ? onLineBeside(from, 0, goal)?.[1] : goal;
  const edge = isForward ? next.from : next.to;
  const to = text.textCaret(edge);
  const found = to && place !== undefined ? onLineBeside(to, 0, place) : null;
  if (!found) return { at: edge, goal };
  const [caret] = found;
  return { at: text.locate(caret[0], caret[1]), goal: found[1], caret };
}

type LinePart = [node: NodeBase, start: number, end: number, isRtl: boolean];

function partsOfLine(caret: Caret | null): LinePart[] {
  const id = caret && layoutId(caret[0]);
  const numbers = (caret && id !== null && getCaretLine?.(id, caret[1])) || [];
  const parts: LinePart[] = [];
  for (let i = 0; i < numbers.length; i += 4) {
    const node = nodeFor(numbers[i]);
    if (node) parts.push([node, numbers[i + 1], numbers[i + 2], numbers[i + 3] === 1]);
  }
  return parts;
}

function toLineEnd(text: RenderedText, at: number, isForward: boolean): number {
  const line = text.lineAt(at);
  const parts = partsOfLine(text.textCaret(at));
  const ends = parts.flatMap(([node, start, end]) => [
    text.locate(node, start),
    text.locate(node, end),
  ]);
  const inLine = ends.filter((end) => end >= line.from && end <= line.to);
  if (inLine.length === 0) return isForward ? line.to : line.from;
  if (!isForward) return Math.min(...inLine);
  let end = Math.max(...inLine);
  // The space at which a line wraps is not on it any more, and a caret behind that space is on the
  // next line.
  while (end < line.to && end > line.from && text.text.charAt(end - 1) === " ") end--;
  return end;
}

function editingHostOf(node: BoundaryNode): Element | null {
  let cur: BoundaryNode | null = node;
  let host: Element | null = null;
  for (let hops = 0; cur && hops < MAX_ANCESTOR_HOPS; hops++) {
    if (isElementNode(cur)) {
      const editable = cur.getAttribute("contenteditable");
      if (editable === "" || editable === "true") host = cur;
      else if (editable === "false") break;
    }
    cur = cur.parentNode;
  }
  return host;
}

function isRtlParagraph(node: BoundaryNode): boolean {
  let cur: BoundaryNode | null = node;
  while (cur && !(isElementNode(cur) && selIsBlockDisplay(selDisplayOf(cur)))) {
    cur = cur.parentNode;
  }
  return cur !== null && isElementNode(cur) && selStyleValue(cur, "direction") === "rtl";
}

// Left and right follow the direction of the text at the caret for steps inside a line, and that
// of the paragraph for its ends.
function goesForward(focus: Caret, direction: string, granularity: string): boolean {
  if (direction === "forward" || direction === "backward") return direction === "forward";
  const isStep = granularity === "character" || granularity === "word";
  const [node, offset] = focus;
  const parts = isStep && isTextNode(node) ? partsOfLine(focus) : [];
  const own = parts.find((part) => part[0] === node && part[1] <= offset && offset <= part[2]);
  const isRtl = own ? own[3] : isRtlParagraph(node);
  return (direction === "right") !== isRtl;
}

function rootOfText(node: BoundaryNode): BoundaryNode | null {
  let root = node;
  while (root.parentNode) root = root.parentNode;
  if (root !== document) return root;
  return document && (document.body || document.documentElement);
}

function moveBy(
  text: RenderedText,
  at: number,
  granularity: string,
  isForward: boolean,
  goal: number,
): Move {
  const line = text.lineAt(at);
  const none = Number.NaN;
  switch (granularity) {
    case "character":
      return { at: byCharacter(text, at, isForward), goal: none };
    case "word":
      return { at: byWord(text, at, isForward), goal: none };
    case "line":
      return byLine(text, at, isForward, goal);
    case "paragraph":
      return byParagraph(text, at, isForward, goal);
    case "lineboundary":
      return { at: toLineEnd(text, at, isForward), goal: none };
    case "paragraphboundary":
      return { at: isForward ? line.to : line.from, goal: none };
    case "documentboundary":
      return { at: isForward ? text.text.length : 0, goal: none };
    default:
      return { at: bySentence(text, at, isForward), goal: none };
  }
}

// Where `focus` goes, and the place along the line that further steps by line keep to. That is NaN
// if there is none, and the result is null if the caret is in no rendered text.
export function moveCaret(
  focus: Caret,
  direction: string,
  granularity: string,
  goal: number,
): { caret: Caret; goal: number } | null {
  const root = rootOfText(focus[0]);
  if (!root) return null;
  const text = new RenderedText(root);
  const at = text.lines.length > 0 ? text.locate(focus[0], focus[1]) : -1;
  if (at < 0) return null;
  const isForward = goesForward(focus, direction, granularity);
  const move = moveBy(text, at, granularity, isForward, goal);
  const host = editingHostOf(focus[0]);
  let to = move.at;
  if (host) {
    const [first, last] = [text.locate(host, 0), text.locate(host, host.childNodes.length)];
    if (first >= 0 && last >= first) to = Math.min(Math.max(to, first), last);
  }
  if (to === move.at && move.caret) return { caret: move.caret, goal: move.goal };
  return { caret: isForward ? text.after(to) : text.before(to), goal: move.goal };
}
