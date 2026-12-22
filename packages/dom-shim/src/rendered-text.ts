// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The text of the page as it is rendered, for Selection.toString() and for carets. The DOM has
// white space and hidden text that nobody sees, and does not say where a line has to end.

import { dom, isDocumentNode, isElementNode, isTextNode, liveWindow, nodeFor } from "./state.js";
import { hasParsedHandle } from "./registries.js";
import type { NodeBase } from "./node-base.js";
import type { DetachedDocument } from "./document.js";
import type { Element } from "./element/element.js";
import { parseDeclarationText, splitDeclarations } from "./util/strings.js";

export type BoundaryNode = NodeBase | DetachedDocument;

// The page's layout numbers only the nodes of the page. A parsed document has ids of its own,
// which would name other nodes there.
export function layoutId(node: BoundaryNode): number | null {
  const id = "_id" in node && !hasParsedHandle(node) ? node._id : undefined;
  return typeof id === "number" && id >= 0 ? id : null;
}

export function nodeBeside(node: BoundaryNode, isForward: boolean): NodeBase | null {
  return isForward ? node.nextSibling : node.previousSibling;
}

export function edgeChild(node: BoundaryNode, isLast: boolean): NodeBase | null {
  return isLast ? node.lastChild : node.firstChild;
}

// The child at an index. Reading it from `childNodes` makes a list of all children first, and a
// page can have thousands side by side.
export function childAt(node: BoundaryNode, index: number): NodeBase | null {
  const id = layoutId(node);
  if (id === null || isDocumentNode(node)) return node.childNodes[index] ?? null;
  const found = dom.childIdAt(id, index);
  return found < 0 ? null : nodeFor(found);
}

const SEL_SKIP_TAGS = /^(SCRIPT|STYLE|HEAD|TEMPLATE|NOSCRIPT|TITLE|TEXTAREA|SELECT|OPTION)$/;

const SEL_BLOCK_TAGS = new Set([
  "ADDRESS",
  "ARTICLE",
  "ASIDE",
  "BLOCKQUOTE",
  "BODY",
  "DD",
  "DETAILS",
  "DIALOG",
  "DIV",
  "DL",
  "DT",
  "FIELDSET",
  "FIGCAPTION",
  "FIGURE",
  "FOOTER",
  "FORM",
  "H1",
  "H2",
  "H3",
  "H4",
  "H5",
  "H6",
  "HEADER",
  "HGROUP",
  "HR",
  "LI",
  "MAIN",
  "NAV",
  "OL",
  "P",
  "PRE",
  "SECTION",
  "TABLE",
  "TD",
  "TH",
  "TR",
  "UL",
]);

// Selection.toString() serializes rendered text: hidden boxes and unselectable
// subtrees are skipped, and block boundaries become newlines. Range.toString()
// stays a raw Text-node concatenation, per DOM.
export const SEL_WHITESPACE_COLLAPSE = 0;
export const SEL_WHITESPACE_PRESERVE = 1;
export const SEL_WHITESPACE_PRESERVE_BREAKS = 2;

// The selection walk asks several properties per element. Each
// getComputedStyle() call re-resolves the element's cascade, so one proxy is
// created per element per traversal and shared by every property read.
interface SelElementStyle {
  value(name: string): string;
}

let selStyleCache: Map<Element, SelElementStyle> | null = null;

export function selWithStyleCache<T>(fn: () => T): T {
  const previous = selStyleCache;
  selStyleCache = new Map();
  try {
    return fn();
  } finally {
    selStyleCache = previous;
  }
}

function selCreateElementStyle(el: Element): SelElementStyle {
  let inline: { getPropertyValue(name: string): string } | null = null;
  try {
    const style = el.style;
    if (style && typeof style.getPropertyValue === "function") inline = style;
  } catch {}
  // Properties the style backend drops still need their inline declaration.
  let declarations: Map<string, string> | null = null;
  const inlineDeclarations = (): Map<string, string> => {
    if (declarations) return declarations;
    declarations = new Map();
    try {
      const raw = el.getAttribute("style");
      if (raw) {
        // A quoted string or comment may contain ";", so split the raw text
        // with the CSS-aware helpers instead of String.split(";").
        for (const text of splitDeclarations(raw)) {
          const parsed = parseDeclarationText(text);
          if (!parsed) continue;
          const name = parsed.name.toLowerCase();
          // First declaration wins, matching the previous scan.
          if (declarations.has(name)) continue;
          declarations.set(
            name,
            parsed.value
              .replace(/!important\s*$/i, "")
              .trim()
              .toLowerCase(),
          );
        }
      }
    } catch {}
    return declarations;
  };
  let computed: { getPropertyValue(name: string): string } | null | undefined;
  const computedStyle = () => {
    if (computed !== undefined) return computed;
    computed = null;
    try {
      computed = liveWindow().getComputedStyle(el);
    } catch {}
    return computed;
  };
  return {
    value(name: string): string {
      if (inline) {
        try {
          const value = inline.getPropertyValue(name);
          if (value) return value.trim().toLowerCase();
        } catch {}
      }
      const declaration = inlineDeclarations().get(name);
      if (declaration !== undefined) return declaration;
      const style = computedStyle();
      if (style) {
        try {
          const value = style.getPropertyValue(name);
          if (value) return value.trim().toLowerCase();
        } catch {}
      }
      return "";
    },
  };
}

function selStyleOf(el: Element): SelElementStyle {
  const cache = selStyleCache;
  if (!cache) return selCreateElementStyle(el);
  let style = cache.get(el);
  if (!style) {
    style = selCreateElementStyle(el);
    cache.set(el, style);
  }
  return style;
}

export function selStyleValue(el: Element, name: string): string {
  return selStyleOf(el).value(name);
}

export function selDisplayOf(el: Element): string {
  const computed = selStyleValue(el, "display");
  if (computed) return computed;
  const rawTag = el.tagName;
  if (typeof rawTag === "string") {
    // ParsedElement.tagName keeps the HTML tree's lowercase name.
    const tag = rawTag.toUpperCase();
    if (SEL_SKIP_TAGS.test(tag)) return "none";
    if (SEL_BLOCK_TAGS.has(tag)) return "block";
  }
  return "inline";
}

export function selIsBlockDisplay(display: string): boolean {
  if (display === "" || display === "none" || display === "contents") return false;
  if (
    display === "inline" ||
    display === "inline-block" ||
    display === "inline-flex" ||
    display === "inline-grid" ||
    display === "inline-table"
  ) {
    return false;
  }
  return true;
}

export function selUserSelectOf(el: Element): string {
  const value = selStyleValue(el, "user-select");
  return value === "auto" ? "" : value;
}

function selWhitespaceMode(el: Element, inherited: number): number {
  const value = selStyleValue(el, "white-space");
  if (!value) return inherited;
  if (value === "pre" || value === "pre-wrap" || value === "break-spaces") {
    return SEL_WHITESPACE_PRESERVE;
  }
  if (value === "pre-line") return SEL_WHITESPACE_PRESERVE_BREAKS;
  return SEL_WHITESPACE_COLLAPSE;
}

// What an element does to the text in it. A text that is not visible still takes its place, and so
// does one that cannot be selected, so the spaces around it do not collapse into one.
export interface SelTextState {
  selectable: boolean;
  visible: boolean;
  mode: number;
  transform: string;
}

export const SEL_INITIAL_STATE: SelTextState = {
  selectable: true,
  visible: true,
  mode: SEL_WHITESPACE_COLLAPSE,
  transform: "none",
};

export function selStateIn(el: Element, outer: SelTextState): SelTextState {
  const userSelect = selUserSelectOf(el);
  const isOpted = userSelect === "text" || userSelect === "all" || userSelect === "contain";
  return {
    selectable: userSelect === "none" ? false : isOpted || outer.selectable,
    visible: (selStyleValue(el, "visibility") || "visible") === "visible",
    mode: selWhitespaceMode(el, outer.mode),
    transform: selStyleValue(el, "text-transform") || outer.transform,
  };
}

export function selIsSkipped(el: Element): boolean {
  return selDisplayOf(el) === "none" || selStyleValue(el, "content-visibility") === "hidden";
}

// The state of the text in a node, or null if an ancestor keeps it from being rendered at all.
// The walk below passes the state down, and only starts with this.
function selTextStateAt(node: BoundaryNode | null): SelTextState | null {
  const ancestors: Element[] = [];
  let cur = node;
  while (cur && isElementNode(cur)) {
    ancestors.unshift(cur);
    cur = cur.parentNode;
  }
  let state = SEL_INITIAL_STATE;
  for (const el of ancestors) {
    if (selIsSkipped(el)) return null;
    state = selStateIn(el, state);
  }
  return state;
}

const SEL_ATOMIC_TAGS =
  /^(AUDIO|CANVAS|EMBED|IFRAME|IMG|INPUT|METER|OBJECT|PROGRESS|SELECT|TEXTAREA|VIDEO)$/;

// Whether an element is one thing on its line. What a field shows is its value, which is no text of
// the page.
export function selIsAtomic(el: Element): boolean {
  return SEL_ATOMIC_TAGS.test(el.tagName);
}

export function nodeText(node: NodeBase | null): string {
  return node && typeof node.data === "string" ? node.data : "";
}

// The text node or the field or image beside a node on its line. A line ends at a <br> and at the
// edge of a block, and text that is not rendered is no part of it.
function selTextBeside(node: NodeBase, forward: boolean): NodeBase | null {
  let cur = node;
  for (;;) {
    let next = nodeBeside(cur, forward);
    if (!next) {
      const parent: BoundaryNode | null = cur.parentNode;
      if (!isElementNode(parent) || selIsBlockDisplay(selDisplayOf(parent))) return null;
      cur = parent;
      continue;
    }
    while (isElementNode(next)) {
      const display = selDisplayOf(next);
      if (next.tagName === "BR" || selIsBlockDisplay(display)) return null;
      if (display !== "none" && selIsAtomic(next)) return next;
      const child = edgeChild(next, !forward);
      if (display === "none" || !child) break;
      next = child;
    }
    if (isTextNode(next)) return next;
    cur = next;
  }
}

// Whether the line goes on beside a space at the edge of a range, so that the space is rendered.
// One that follows another space collapses into it, and one at either end of a line is dropped.
function selLineGoesOn(from: NodeBase, offset: number, forward: boolean): boolean {
  let node: NodeBase | null = from;
  let text = forward ? nodeText(from).slice(offset) : nodeText(from).slice(0, offset);
  while (node) {
    if (isElementNode(node)) return true;
    const mode = selTextStateAt(node.parentNode)?.mode;
    if (forward && mode === SEL_WHITESPACE_COLLAPSE) text = text.replace(/^[ \t\n\f\r]+/, "");
    if (forward && mode === SEL_WHITESPACE_PRESERVE_BREAKS) text = text.replace(/^[ \t]+/, "");
    if (text) {
      const beside = text.charAt(forward ? 0 : text.length - 1);
      const isKept = mode === SEL_WHITESPACE_PRESERVE && beside !== "\n";
      return isKept || !/[ \t\n\f\r]/.test(beside);
    }
    node = selTextBeside(node, forward);
    text = nodeText(node);
  }
  return false;
}

const SEL_LETTER_START = /(?<![\p{L}\p{N}\p{M}'\u2019])\p{L}/gu;

function selTransform(run: string, transform: string, before: string): string {
  if (transform.includes("uppercase")) return run.toUpperCase();
  if (transform.includes("lowercase")) return run.toLowerCase();
  if (!transform.includes("capitalize")) return run;
  // The word can have started in the text before this.
  const last = before.slice(-1);
  const letters = (last + run).replace(SEL_LETTER_START, (letter) => letter.toUpperCase());
  return letters.slice(last.length);
}

function hasCellBefore(cell: Element): boolean {
  let cur = nodeBeside(cell, false);
  while (cur && !(isElementNode(cur) && selDisplayOf(cur) === "table-cell")) {
    cur = nodeBeside(cur, false);
  }
  return cur !== null;
}

// The two ends of a selection, and the node around both.
export interface SelectedRange {
  startContainer: BoundaryNode;
  startOffset: number;
  endContainer: BoundaryNode;
  endOffset: number;
  commonAncestor: BoundaryNode | null;
}

// The nodes from a child of `outer` down to `node`.
function pathBelow(outer: BoundaryNode, node: BoundaryNode): BoundaryNode[] {
  const path: BoundaryNode[] = [];
  for (let cur: BoundaryNode | null = node; cur && cur !== outer; cur = cur.parentNode) {
    path.unshift(cur);
  }
  return path;
}

// Whether nothing in an element is text of the page.
function selIsLeaf(node: BoundaryNode): boolean {
  return isElementNode(node) && (selIsSkipped(node) || selIsAtomic(node));
}

export function selRenderedRangeText(range: SelectedRange): string {
  const { startContainer: sN, startOffset: sO, endContainer: eN, endOffset: eO } = range;
  // A collapsed selection renders no text; skip the subtree walk and its style queries.
  if (sN === eN && sO === eO) return "";
  const ca = range.commonAncestor;
  if (!ca) return "";

  let out = "";
  let pendingSpace = false;
  let atLineStart = true;
  let pendingBreaks = 0;
  let afterBr = false;
  let afterRow = false;
  let firstSpace: [NodeBase, number] | null = null;
  let lastText: [NodeBase, number] | null = null;

  const flushBreaks = () => {
    if (pendingBreaks > 0) {
      out += "\n".repeat(pendingBreaks);
      atLineStart = true;
    }
    pendingBreaks = 0;
  };
  // Before the first character only the text in front of the range tells whether a line starts,
  // and with it whether the space is rendered.
  const startsLine = () => {
    if (out || pendingBreaks > 0) return atLineStart || pendingBreaks > 0;
    return !firstSpace || !selLineGoesOn(firstSpace[0], firstSpace[1], false);
  };
  const holdSpace = (node: NodeBase, offset: number) => {
    if (!pendingSpace) firstSpace = [node, offset];
    pendingSpace = true;
  };
  const flushSpace = () => {
    if (pendingSpace && !startsLine()) out += " ";
    pendingSpace = false;
  };
  const push = (text: string) => {
    flushBreaks();
    flushSpace();
    out += text;
    atLineStart = false;
    afterBr = false;
    afterRow = false;
  };
  const newline = () => {
    pendingSpace = false;
    flushBreaks();
    out += "\n";
    atLineStart = true;
    afterBr = false;
  };
  // Adjacent blocks share one boundary, but a selection emits no newline
  // before its first character (selection/addRange.htm,
  // stringifier.tentative.html). Collapsed whitespace before the block is
  // rendered as its leading boundary (selection/script-and-style-elements.html).
  const blockBreak = (count: number) => {
    const hadSpace = pendingSpace;
    pendingSpace = false;
    if (out.length === 0 && !hadSpace) return;
    // A <br> at the end of a block already ended its last line, so the block adds only what
    // separates it from the next one.
    pendingBreaks = Math.max(pendingBreaks, afterBr ? count - 1 : count);
  };
  // Unlike other blocks, a table row is on lines of its own even at the ends of a selection.
  // Its cells are on one line.
  const rowBreak = () => {
    pendingSpace = false;
    pendingBreaks = Math.max(pendingBreaks, 1);
  };
  const cellBreak = () => {
    pendingSpace = false;
    flushBreaks();
    out += "\t";
    atLineStart = true;
  };
  const isSpace = (ch: string) => ch === " " || ch === "\t" || ch === "\n" || ch === "\f";
  const emitSpaces = (node: NodeBase, offset: number, run: string, mode: number) => {
    if (mode === SEL_WHITESPACE_COLLAPSE) {
      holdSpace(node, offset);
      return;
    }
    for (let i = 0; i < run.length; i++) {
      const ch = run.charAt(i);
      if (ch === "\r" && run.charAt(i + 1) === "\n") continue;
      if (ch === "\n" || ch === "\r") newline();
      else if (mode === SEL_WHITESPACE_PRESERVE) push(ch);
      else holdSpace(node, offset + i);
    }
  };
  const emitText = (node: NodeBase, from: number, to: number, state: SelTextState) => {
    const data = nodeText(node).slice(from, to);
    lastText = [node, from + data.length];
    if (!state.selectable || !state.visible) {
      // A deferred space belongs before the excluded text, not after it.
      if (!state.selectable || /[^ \t\n\f\r]/.test(data)) flushSpace();
      return;
    }
    for (const match of data.matchAll(/[ \t\n\f\r]+|[^ \t\n\f\r]+/g)) {
      const run = match[0];
      if (isSpace(run.charAt(0)) || run.charAt(0) === "\r") {
        emitSpaces(node, from + match.index, run, state.mode);
      } else {
        flushBreaks();
        flushSpace();
        const before = out || nodeText(node).slice(0, from + match.index);
        push(selTransform(run, state.transform, before));
      }
    }
  };

  const finish = () => {
    if (afterRow) flushBreaks();
    const ends = pendingSpace && pendingBreaks === 0 ? lastText : null;
    if (ends && selLineGoesOn(ends[0], ends[1], true)) flushSpace();
    return out;
  };

  const rootState = selTextStateAt(isTextNode(ca) ? ca.parentNode : ca);
  if (!rootState) return "";
  if (isTextNode(ca)) {
    emitText(ca, sO, eO, rootState);
    return finish();
  }

  const states = new Map<BoundaryNode, SelTextState>([[ca, rootState]]);
  const stateIn = (parent: BoundaryNode | null) => (parent && states.get(parent)) ?? rootState;

  const enterBlock = (el: Element, display: string) => {
    if (selIsBlockDisplay(display)) blockBreak(el.tagName === "PRE" ? 2 : 1);
  };
  // Start the line that an element asks for, and tell whether there can be text in it.
  const enter = (el: Element): boolean => {
    if (selIsSkipped(el)) return false;
    const state = stateIn(el.parentNode);
    const inner = selStateIn(el, state);
    states.set(el, inner);
    if (selIsAtomic(el)) {
      if (!inner.visible) return false;
      flushSpace();
      atLineStart = false;
      return false;
    }
    if (state.selectable && el.tagName === "BR") {
      newline();
      afterBr = true;
    }
    const display = selDisplayOf(el);
    if (display === "table-row") rowBreak();
    else if (display !== "table-cell") enterBlock(el, display);
    else if (hasCellBefore(el)) cellBreak();
    return true;
  };
  // A paragraph has a blank line after it but not before it, and other blocks have none, even if
  // they have margins as a heading does.
  const leave = (el: BoundaryNode) => {
    if (!isElementNode(el)) return;
    const display = selDisplayOf(el);
    if (display === "table-row") {
      rowBreak();
      afterRow = true;
    } else if (display !== "table-cell" && selIsBlockDisplay(display)) {
      blockBreak(el.tagName === "P" || el.tagName === "PRE" ? 2 : 1);
    }
  };

  const [pathToStart, pathToEnd] = [pathBelow(ca, sN), pathBelow(ca, eN)];
  const startLeaf = pathToStart.find(selIsLeaf);
  const endLeaf = pathToEnd.find(selIsLeaf);
  const startChild = isTextNode(sN) ? sN : childAt(sN, sO);
  if ((startLeaf && startLeaf === endLeaf) || (sN === ca && !startChild)) return "";
  for (const el of pathToStart) {
    if (el === startLeaf) break;
    if (isElementNode(el)) states.set(el, selStateIn(el, stateIn(el.parentNode)));
  }
  const stopBefore = endLeaf ?? (isTextNode(eN) ? null : childAt(eN, eO));
  const stopAfter = eN === ca ? null : eN;

  let node: BoundaryNode = startLeaf ?? startChild ?? sN;
  let isPassed = startLeaf !== undefined || !startChild;
  for (;;) {
    if (!isPassed) {
      if (node === stopBefore) break;
      const child = isElementNode(node) && enter(node) ? edgeChild(node, false) : null;
      if (child) {
        node = child;
        continue;
      }
      if (isTextNode(node)) {
        const to = node === eN ? eO : nodeText(node).length;
        emitText(node, node === sN ? sO : 0, to, stateIn(node.parentNode));
      } else if (!selIsLeaf(node)) {
        leave(node);
      }
    }
    if (node === stopAfter) break;
    const next = nodeBeside(node, true);
    isPassed = next === null;
    if (next) {
      node = next;
      continue;
    }
    const parent: BoundaryNode | null = node.parentNode;
    if (!parent || parent === ca) break;
    leave(parent);
    node = parent;
  }
  return finish();
}
