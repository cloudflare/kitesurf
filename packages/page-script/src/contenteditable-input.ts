// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Applies contenteditable edits and dispatches the relevant input events.

import { ksEventCtors, ksGlobal, state } from "./state.ts";
import type { ShimCaretNode, ShimDocument, ShimElement } from "./types.ts";

type Dispatch = (target: unknown, event: unknown) => boolean;

export type EditInputType =
  | "insertText"
  | "insertParagraph"
  | "insertLineBreak"
  | "deleteContentBackward"
  | "deleteContentForward";

const COMMANDS: Record<EditInputType, string> = {
  insertText: "insertText",
  insertParagraph: "insertParagraph",
  insertLineBreak: "insertLineBreak",
  deleteContentBackward: "delete",
  deleteContentForward: "forwardDelete",
};

type EditSelection = NonNullable<ReturnType<NonNullable<ShimDocument["getSelection"]>>>;

type EditingEventCtor = new (type: string, init: Record<string, unknown>) => unknown;

// Structural views of the shim members this module reads; types.ts omits them.
type EditingDocument = ShimDocument & { readonly designMode?: string };
type EditingElement = ShimElement & { getRootNode?(): unknown };
type EditingCaretNode = ShimCaretNode & { readonly childNodes?: ArrayLike<unknown> | null };

// Chrome gives InputEvent and TextEvent the window as their view; the shim's window is not a
// DOM-typed Window, so these two constructors take a looser init here.
export function editingEvent(
  name: "InputEvent" | "TextEvent",
  type: string,
  init: Record<string, unknown>,
): unknown {
  const EventCtor = ksEventCtors[name] as EditingEventCtor | undefined;
  if (typeof EventCtor !== "function") throw new TypeError(`${name} is not installed yet`);
  return new EventCtor(type, { bubbles: true, composed: true, view: state.window, ...init });
}

export function editingHostOf(el: ShimElement | null): ShimElement | null {
  if (!el || el.isContentEditable !== true) return null;
  let host = el;
  const root = rootOf(host);
  while (host.parentElement && host.parentElement.isContentEditable === true) {
    // A shadow root is its own tree; its light-DOM ancestors do not edit it.
    if (root !== null && rootOf(host.parentElement) !== root) break;
    host = host.parentElement;
  }
  const doc = state.document;
  if (host === doc?.documentElement && designModeOn(doc)) {
    return doc?.body ?? host;
  }
  return host;
}

function designModeOn(doc: EditingDocument | null): boolean {
  if (!doc) return false;
  const value = doc.designMode;
  return typeof value === "string" && value.toLowerCase() === "on";
}

function rootOf(el: EditingElement): unknown {
  return el.getRootNode?.() ?? null;
}

function isPlaintextOnlyHost(host: ShimElement): boolean {
  const value = host.getAttribute?.("contenteditable");
  return typeof value === "string" && value.toLowerCase() === "plaintext-only";
}

const PREFORMATTED_WHITE_SPACE: ReadonlySet<string> = new Set(["pre", "pre-wrap", "pre-line"]);

// Under preformatted white-space a newline is a line break, so Enter inserts
// the character instead of asking the engine for an element.
function preservesNewlines(host: ShimElement): boolean {
  const whiteSpace = state.window?.getComputedStyle?.(host)?.getPropertyValue("white-space");
  return typeof whiteSpace === "string" && PREFORMATTED_WHITE_SPACE.has(whiteSpace.trim());
}

function firstCaretPosition(host: ShimCaretNode): [ShimCaretNode, number] {
  let node = host;
  while (node.firstChild && node.firstChild.nodeType === 1 && node.firstChild.nodeName !== "BR") {
    node = node.firstChild;
  }
  if (node.firstChild && node.firstChild.nodeType === 3) return [node.firstChild, 0];
  return [node, 0];
}

// Element containers count children, text containers count UTF-16 code units;
// both are clamped so a stale offset cannot throw the StaticRange constructor.
function clampOffset(node: EditingCaretNode, offset: number): number {
  let max = Infinity;
  if (node.nodeType === 3) {
    max = typeof node.data === "string" ? node.data.length : 0;
  } else if (node.nodeType === 1) {
    max = node.childNodes?.length ?? 0;
  }
  return Math.min(Math.max(offset, 0), max);
}

function targetRanges(sel: EditSelection, inputType: EditInputType): unknown[] {
  const StaticRange = ksGlobal.StaticRange as
    | (new (init: Record<string, unknown>) => unknown)
    | undefined;
  if (typeof StaticRange !== "function" || sel.rangeCount === 0) return [];
  const r = sel.getRangeAt(0);
  let start = clampOffset(r.startContainer, r.startOffset);
  let end = clampOffset(r.endContainer, r.endOffset);
  if (r.collapsed && r.startContainer.nodeType === 3) {
    const data = typeof r.startContainer.data === "string" ? r.startContainer.data : "";
    if (inputType === "deleteContentBackward" && start > 0) {
      start -= start > 1 && isSurrogatePair(data, start - 2) ? 2 : 1;
    }
    if (inputType === "deleteContentForward" && end < data.length) {
      end += end + 1 < data.length && isSurrogatePair(data, end) ? 2 : 1;
    }
  }
  try {
    return [
      new StaticRange({
        startContainer: r.startContainer,
        startOffset: start,
        endContainer: r.endContainer,
        endOffset: end,
      }),
    ];
  } catch {
    return [];
  }
}

function isSurrogatePair(data: string, highIndex: number): boolean {
  const high = data.charCodeAt(highIndex);
  const low = data.charCodeAt(highIndex + 1);
  return high >= 0xd800 && high <= 0xdbff && low >= 0xdc00 && low <= 0xdfff;
}

export function editContentEditable(
  host: ShimElement,
  inputType: EditInputType,
  data: string | null,
  dispatch: Dispatch,
): boolean {
  const doc = state.document;
  const sel = doc?.getSelection?.();
  if (!doc || !sel || typeof ksEventCtors.InputEvent !== "function") return true;
  // Select-all inside <html contenteditable> anchors in the body, so the host contains it and
  // the caret must survive. Only a selection really outside the host moves to its first position.
  let withinHost = sel.rangeCount > 0;
  if (withinHost && !(sel.anchorNode && host.contains?.(sel.anchorNode))) {
    const r = sel.getRangeAt(0);
    withinHost =
      host.contains?.(r.startContainer) === true && host.contains?.(r.endContainer) === true;
  }
  if (!withinHost) {
    const [node, offset] = firstCaretPosition(host);
    sel.collapse(node, offset);
  }
  // Enter in a plaintext-only host inserts a line break, not a paragraph.
  const plaintextEnter = inputType === "insertParagraph" && isPlaintextOnlyHost(host);
  const effectiveInputType: EditInputType = plaintextEnter ? "insertLineBreak" : inputType;
  const before = editingEvent("InputEvent", "beforeinput", {
    cancelable: true,
    inputType: effectiveInputType,
    data,
    targetRanges: targetRanges(sel, effectiveInputType),
  });
  if (!dispatch(host, before)) return false;
  const enteredText =
    effectiveInputType === "insertText" ||
    effectiveInputType === "insertParagraph" ||
    plaintextEnter;
  if (enteredText && typeof ksEventCtors.TextEvent === "function") {
    const textInput = editingEvent("TextEvent", "textInput", {
      cancelable: true,
      data: effectiveInputType === "insertText" ? data : "\n",
    });
    if (!dispatch(host, textInput)) return false;
  }
  if (!sel.anchorNode || !host.contains?.(sel.anchorNode)) return true;
  const command =
    plaintextEnter && preservesNewlines(host) ? "insertText" : COMMANDS[effectiveInputType];
  const commandData = command === "insertText" && plaintextEnter ? "\n" : (data ?? "");
  if (!doc.execCommand?.(command, false, commandData)) return true;
  dispatch(
    host,
    editingEvent("InputEvent", "input", {
      cancelable: false,
      inputType: effectiveInputType,
      data,
    }),
  );
  return true;
}
