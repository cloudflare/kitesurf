// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Selection.modify(): where a caret goes by a character, a word, a line or a paragraph. It moves
// over the text that is rendered, and only layout knows which lines that text has.

import {
  documentImpl as document,
  dom,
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
  childAt,
  edgeChild,
  layoutId,
  nodeBeside,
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
// As the offset of a caret, the end of any node.
const END = 0xffffffff;

// An offset in a text, or 0 before and 1 after any other node. A caret beside one of those has its
// index in the parent, which is only counted for the caret that a step ends at.
type Place = [node: BoundaryNode, offset: number];

// Characters that follow each other both in a node and in the rendered text.
interface Piece {
  at: number;
  node: BoundaryNode;
  offset: number;
  length: number;
}

// The text up to a <br>, a kept newline or the end of a block. It can wrap into several lines on
// the screen. `empty` is where a caret goes if there is no text. The lines of a page count from the
// one with the caret, so those above it are at negative places.
interface Line {
  from: number;
  to: number;
  text: string;
  pieces: Piece[];
  empty: Place;
}

// The end of a line. A <br> and a kept newline end one even if there is nothing on it, and are at a
// place, while the edge of a block is not. After a newline the text goes on at `next`.
interface Break {
  kind: "break";
  place: Place | null;
  next: Place | null;
}

const EDGE: Break = { kind: "break", place: null, next: null };

type Token =
  | Break
  | { kind: "text"; node: NodeBase; from: number; to: number; mode: number }
  | { kind: "object"; node: BoundaryNode }
  | { kind: "hidden" }
  | { kind: "focus" };

// Puts together what is between two breaks. White space that collapses is not in the text, so no
// move stops there.
class LineReader {
  text = "";
  readonly pieces: Piece[] = [];
  focus = 0;
  #first: Place | null = null;
  // A space is only rendered if the line goes on after it. A focus behind it moves by one then.
  #space: Place | null = null;
  #isAfterSpace = false;
  #isFocusAfterSpace = false;

  #add(node: BoundaryNode, offset: number, run: string): void {
    const last = this.pieces.at(-1);
    if (last?.node === node && last.offset + last.length === offset) {
      last.length += run.length;
    } else {
      this.pieces.push({ at: this.text.length, node, offset, length: run.length });
    }
    this.text += run;
  }

  #flushSpace(): void {
    if (!this.#space) return;
    if (this.#isFocusAfterSpace) this.focus++;
    this.#isFocusAfterSpace = false;
    this.#add(this.#space[0], this.#space[1], " ");
    this.#space = null;
    this.#isAfterSpace = true;
  }

  #push(node: BoundaryNode, offset: number, run: string): void {
    this.#first ??= [node, offset];
    this.#flushSpace();
    this.#add(node, offset, run);
    this.#isAfterSpace = false;
  }

  read(token: Token): void {
    if (token.kind === "focus") {
      this.focus = this.text.length;
      this.#isFocusAfterSpace = this.#space !== null;
    } else if (token.kind === "object") {
      this.#push(token.node, 0, OBJECT);
    } else if (token.kind === "hidden") {
      this.#flushSpace();
    } else if (token.kind === "text") {
      const { node, from, to, mode } = token;
      const data = nodeText(node).slice(from, to);
      for (const { 0: run, index } of data.matchAll(/[ \t\n\f\r]+|[^ \t\n\f\r]+/g)) {
        if (mode === SEL_WHITESPACE_PRESERVE || !/^[ \t\n\f\r]/.test(run)) {
          this.#push(node, from + index, run);
        } else if (this.#first && !this.#isAfterSpace) {
          this.#space ??= [node, from + index];
        }
      }
    }
  }

  // The line, or null if there is none, as between the edges of two blocks.
  finish(start: Break, end: Break): Line | null {
    const first = this.#first ?? end.place;
    if (!first) return null;
    const { text, pieces } = this;
    const empty = start.next ?? first;
    if (text === "" && isTextNode(empty[0])) {
      pieces.push({ at: 0, node: empty[0], offset: empty[1], length: 0 });
    }
    return { from: 0, to: text.length, text, pieces, empty };
  }
}

// The next kept line break of a text from `from` on, or the last one before `to`.
function keptBreak(data: string, from: number, to: number, isForward: boolean): number[] | null {
  if (isForward) {
    const breaks = /\r\n?|\n/g;
    breaks.lastIndex = from;
    const found = breaks.exec(data);
    return found && found.index < to ? [found.index, breaks.lastIndex] : null;
  }
  for (let at = to - 1; at >= from; at--) {
    const isNewline = data.charAt(at) === "\n";
    const isPair = isNewline && at > from && data.charAt(at - 1) === "\r";
    if (isNewline || data.charAt(at) === "\r") return [isPair ? at - 1 : at, at + 1];
  }
  return null;
}

// What an element does to a caret in it.
interface Inside {
  state: SelTextState;
  isEditable: boolean;
}

function isBlock(node: BoundaryNode): boolean {
  return isElementNode(node) && selIsBlockDisplay(selDisplayOf(node));
}

function isObject(el: Element, outer: Inside): boolean {
  const isIsland = outer.isEditable && el.getAttribute("contenteditable") === "false";
  if (isIsland || selIsAtomic(el) || /^(BUTTON|svg)$/.test(el.tagName)) return true;
  return !selStateIn(el, outer.state).selectable;
}

function insideOf(node: BoundaryNode, outer: Inside): Inside | null {
  if (!isElementNode(node) || node.tagName === "BR") return null;
  if (selIsSkipped(node) || isObject(node, outer)) return null;
  const editable = node.getAttribute("contenteditable");
  const isEditable = outer.isEditable || editable === "" || editable === "true";
  return { state: selStateIn(node, outer.state), isEditable };
}

interface Side {
  tokens: Iterator<Token>;
  last: Break;
  isDone: boolean;
}

// The rendered text around a caret, with a newline between its lines. A line is only read when a
// step asks for it, so a step costs the same on a long page as on a short one.
class RenderedText {
  // The place of the caret, or null if it is in nothing that is rendered.
  readonly focus: number | null = null;
  readonly #root: BoundaryNode;
  readonly #insides = new Map<BoundaryNode, Inside | null>();
  readonly #lines: Line[] = [];
  readonly #sides: Side[] = [];

  constructor(root: BoundaryNode, focus: Caret) {
    const outer = { state: SEL_INITIAL_STATE, isEditable: false };
    this.#root = root;
    this.#insides.set(root, isElementNode(root) ? insideOf(root, outer) : outer);
    const place = this.#placeOf(focus);
    if (!place) return;
    const [before, after] = [false, true].map((isForward) => {
      const side = { tokens: this.#tokensFrom(place, isForward), last: EDGE, isDone: false };
      this.#sides.push(side);
      return this.#readSide(side);
    });
    const [back, ahead] = this.#sides;
    const tokens = [...before.reverse(), { kind: "focus" } as const, ...after];
    const reader = new LineReader();
    for (const token of tokens) reader.read(token);
    const line = reader.finish(back.last, ahead.last);
    if (line) this.#lines.push(line);
    this.focus = line ? reader.focus : this.#placeBetweenLines(back.last);
  }

  // Where a caret is that is on no line. After the last newline of a text it is still on the line
  // before that, and otherwise it is on the next one.
  #placeBetweenLines(start: Break): number | null {
    const next = start.next ? undefined : this.#readLine(true);
    return next ? next.from : (this.#readLine(false)?.to ?? null);
  }

  #inside(node: BoundaryNode | null): Inside | null {
    const path: BoundaryNode[] = [];
    let cur = node;
    while (cur && !this.#insides.has(cur)) {
      path.push(cur);
      cur = cur.parentNode;
    }
    let inside = (cur && this.#insides.get(cur)) ?? null;
    for (const el of path.reverse()) {
      inside = inside && insideOf(el, inside);
      this.#insides.set(el, inside);
    }
    return inside;
  }

  #placeOf([node, offset]: Caret): Place | null {
    if (this.#inside(node)) {
      const child = offset < END ? childAt(node, offset) : null;
      if (child) return [child, 0];
      const last = edgeChild(node, true);
      return last && isTextNode(last) ? [last, nodeText(last).length] : [last ?? node, 1];
    }
    if (!this.#inside(node.parentNode)) return null;
    if (isTextNode(node)) return [node, offset];
    return edgeChild(node, false) ? null : [node, 0];
  }

  // What a caret passes on its way from a place to an end of the page.
  *#tokensFrom(start: Place, isForward: boolean): Generator<Token> {
    let node = start[0];
    let isPassed = start[1] > 0 === isForward;
    if (isTextNode(node)) {
      const ends = isForward ? [start[1], nodeText(node).length] : [0, start[1]];
      yield* this.#tokensOfText(node, ends[0], ends[1], isForward);
      isPassed = true;
    }
    for (;;) {
      if (!isPassed) {
        yield* this.#tokensAt(node, isForward);
        const child: NodeBase | null = this.#inside(node) && edgeChild(node, !isForward);
        if (child) {
          node = child;
          continue;
        }
      }
      if (node === this.#root) return;
      const beside = nodeBeside(node, isForward);
      const next: BoundaryNode | null = beside ?? node.parentNode;
      if (!next) return;
      isPassed = beside === null;
      if (isPassed && isBlock(next)) yield EDGE;
      node = next;
    }
  }

  // What a node is to a caret that comes to it, without its children.
  *#tokensAt(node: BoundaryNode, isForward: boolean): Generator<Token> {
    if (isTextNode(node)) {
      yield* this.#tokensOfText(node, 0, nodeText(node).length, isForward);
      return;
    }
    if (!isElementNode(node) || selIsSkipped(node)) return;
    if (node.tagName === "BR") {
      yield { kind: "break", place: [node, 0], next: null };
      return;
    }
    if (isBlock(node)) yield EDGE;
    const outer = this.#inside(node) ? null : this.#inside(node.parentNode);
    if (!outer) return;
    if (selStateIn(node, outer.state).visible) yield { kind: "object", node };
    if (isBlock(node)) yield EDGE;
  }

  *#tokensOfText(node: NodeBase, from: number, to: number, isForward: boolean): Generator<Token> {
    const state = this.#inside(node.parentNode)?.state;
    if (!state) return;
    const data = nodeText(node);
    if (!state.visible) {
      if (/[^ \t\n\f\r]/.test(data.slice(from, to))) yield { kind: "hidden" };
      return;
    }
    const { mode } = state;
    let [start, end] = [from, to];
    while (mode !== SEL_WHITESPACE_COLLAPSE) {
      const found = keptBreak(data, start, end, isForward);
      if (!found) break;
      const [first, last] = found;
      const text = isForward ? { from: start, to: first } : { from: last, to: end };
      yield { kind: "text", node, ...text, mode };
      yield { kind: "break", place: [node, first], next: [node, last] };
      if (isForward) start = last;
      else end = first;
    }
    yield { kind: "text", node, from: start, to: end, mode };
  }

  // The tokens up to the next break, which is the last one of the side afterwards.
  #readSide(side: Side): Token[] {
    const tokens: Token[] = [];
    for (;;) {
      const { value, done } = side.tokens.next();
      side.isDone = done === true;
      side.last = !done && value.kind === "break" ? value : EDGE;
      if (done || value.kind === "break") return tokens;
      tokens.push(value);
    }
  }

  // The next line that nobody has asked for yet, on one side of the others.
  #readLine(isForward: boolean): Line | undefined {
    const side = this.#sides[isForward ? 1 : 0];
    while (!side.isDone) {
      const near = side.last;
      const tokens = this.#readSide(side);
      const reader = new LineReader();
      for (const token of isForward ? tokens : tokens.reverse()) reader.read(token);
      const line = isForward ? reader.finish(near, side.last) : reader.finish(side.last, near);
      if (!line) continue;
      const beside = this.#lines.at(isForward ? -1 : 0);
      if (beside) line.from = isForward ? beside.to + 1 : beside.from - 1 - line.text.length;
      line.to = line.from + line.text.length;
      if (isForward) this.#lines.push(line);
      else this.#lines.unshift(line);
      return line;
    }
    return undefined;
  }

  // Whether a caret can be in a text. One that layout finds can be in a button, or in a tree that
  // this text is not from.
  holds(node: BoundaryNode): boolean {
    return this.#inside(node.parentNode) !== null;
  }

  lineAt(at: number): Line {
    return this.#lines.find((line) => at <= line.to) ?? this.#lines[this.#lines.length - 1];
  }

  lineBeside(line: Line, isForward: boolean): Line | undefined {
    const beside = this.#lines[this.#lines.indexOf(line) + (isForward ? 1 : -1)];
    return beside ?? this.#readLine(isForward);
  }

  #placeIn(line: Line, at: number): Place {
    let index = line.pieces.length - 1;
    while (index > 0 && line.pieces[index].at > at - line.from) index--;
    const piece = line.pieces[index];
    return [piece.node, piece.offset + at - line.from - piece.at];
  }

  // The place before the character at `at`, in the node that has it.
  // At the end of a line it stays behind the last one.
  #before(at: number): Place {
    const line = this.lineAt(at);
    if (line.from === line.to) return line.empty;
    return at < line.to ? this.#placeIn(line, at) : this.#after(at);
  }

  // The place after the character in front of `at`, in the node that has it. A page tells the two
  // apart, and so does the style of what is typed there.
  #after(at: number): Place {
    const line = this.lineAt(at);
    if (at <= line.from) return this.#before(at);
    const [node, offset] = this.#placeIn(line, at - 1);
    return [node, offset + 1];
  }

  caret(at: number, isForward: boolean): Caret {
    const [node, offset] = isForward ? this.#after(at) : this.#before(at);
    const parent = node.parentNode;
    const id = layoutId(node);
    if (isTextNode(node) || !parent || id === null) return [node, offset];
    return [parent, dom.childIndex(id) + offset];
  }

  textCaret(at: number): Caret | null {
    const places = [this.#after(at), this.#before(at)];
    return places.find(([node]) => isTextNode(node)) ?? null;
  }

  // The place of a text offset on a line, or null if nothing of the text is there.
  // In white space that collapsed it is where the next character is.
  placeOn(line: Line, node: NodeBase, offset: number): number | null {
    const pieces = line.pieces.filter((piece) => piece.node === node);
    const piece = pieces.find((piece) => offset <= piece.offset + piece.length) ?? pieces.at(-1);
    if (!piece) return null;
    const within = Math.min(Math.max(offset - piece.offset, 0), piece.length);
    return line.from + piece.at + within;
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
  const within = at - line.from;
  const near = isForward
    ? line.text.slice(within, within + LETTER_REACH)
    : line.text.slice(Math.max(within - LETTER_REACH, 0), within);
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

const IN_WORD = new RegExp(`[^\\s${OBJECT}]`);

function byWord(text: RenderedText, start: number, isForward: boolean): number {
  let at = start;
  let line = text.lineAt(at);
  for (;;) {
    const within = at - line.from;
    const found = isForward
      ? WORD_AFTER.exec(line.text.slice(within, within + WORD_REACH))
      : WORD_BEFORE.exec(line.text.slice(Math.max(within - WORD_REACH, 0), within));
    const passed = found?.[0] ?? "";
    at += isForward ? passed.length : -passed.length;
    if (IN_WORD.test(passed)) return at;
    if (at !== (isForward ? line.to : line.from)) continue;
    const next = text.lineBeside(line, isForward);
    if (!next) return at;
    line = next;
    at = isForward ? line.from : line.to;
  }
}

// A sentence ends at ., ! or ? with any closing punctuation, before white space or the end of the
// line. One does not go on in the next block.
function bySentence(text: RenderedText, at: number, isForward: boolean): number {
  let line = text.lineAt(at);
  if (at === (isForward ? line.to : line.from)) line = text.lineBeside(line, isForward) ?? line;
  const sentences = line.text.matchAll(/[.!?]["')\]\u201d]*(?:\s+|$)/g);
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
    if (text.holds(from[0])) return { at, goal, caret: from };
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
  return found ? { at: edge, goal: found[1], caret: found[0] } : { at: edge, goal };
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
    text.placeOn(line, node, start),
    text.placeOn(line, node, end),
  ]);
  const inLine = ends.filter((end) => end !== null);
  if (inLine.length === 0) return isForward ? line.to : line.from;
  if (!isForward) return Math.min(...inLine);
  let end = Math.max(...inLine);
  // The space at which a line wraps is not on it any more, and a caret behind that space is on the
  // next line.
  while (end < line.to && line.text.charAt(end - line.from - 1) === " ") end--;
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
    default:
      return { at: bySentence(text, at, isForward), goal: none };
  }
}

function isWithin(node: BoundaryNode, outer: BoundaryNode): boolean {
  let cur: BoundaryNode | null = node;
  while (cur && cur !== outer) cur = cur.parentNode;
  return cur !== null;
}

// The first or the last caret in a part of the page, or null if there is no line, as in an empty
// paragraph. It is read from that end, because the caret that goes there can be far away.
function edgeOf(root: BoundaryNode, area: BoundaryNode, isLast: boolean): Caret | null {
  const text = new RenderedText(root, [area, isLast ? END : 0]);
  const caret = text.focus === null ? null : text.caret(text.focus, isLast);
  return caret && isWithin(caret[0], area) ? caret : null;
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
  const text = root && new RenderedText(root, focus);
  if (!text || text.focus === null) return null;
  const isForward = goesForward(focus, direction, granularity);
  const host = editingHostOf(focus[0]);
  if (granularity === "documentboundary") {
    return { caret: edgeOf(root, host ?? root, isForward) ?? focus, goal: Number.NaN };
  }
  const move = moveBy(text, text.focus, granularity, isForward, goal);
  const caret = move.caret ?? text.caret(move.at, isForward);
  if (!host || isWithin(caret[0], host)) return { caret, goal: move.goal };
  // The step left the element that is edited, so it ends where that does. A caret that is on no
  // line can also be outside without a step, and then it stays where it is.
  const isStep = move.caret !== undefined || move.at !== text.focus;
  const end = isStep ? edgeOf(root, host, isForward) : null;
  return { caret: end ?? focus, goal: move.goal };
}
