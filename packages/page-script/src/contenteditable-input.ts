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

function designModeOn(doc: ShimDocument | null): boolean {
  if (!doc) return false;
  const value: unknown = Reflect.get(doc, "designMode");
  return typeof value === "string" && value.toLowerCase() === "on";
}

function rootOf(el: ShimElement): unknown {
  const getRootNode: unknown = Reflect.get(el, "getRootNode");
  if (typeof getRootNode !== "function") return null;
  try {
    return Reflect.apply(getRootNode, el, []);
  } catch {
    return null;
  }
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

function childCountOf(node: ShimCaretNode): number {
  const childNodes: unknown = Reflect.get(node, "childNodes");
  if (childNodes === null || typeof childNodes !== "object") return 0;
  const length: unknown = Reflect.get(childNodes, "length");
  return typeof length === "number" ? length : 0;
}

// Element containers count children, text containers count UTF-16 code units;
// both are clamped so a stale offset cannot throw the StaticRange constructor.
function clampOffset(node: ShimCaretNode, offset: number): number {
  if (node.nodeType === 3) {
    const length = typeof node.data === "string" ? node.data.length : 0;
    return Math.min(Math.max(offset, 0), length);
  }
  if (node.nodeType === 1) {
    return Math.min(Math.max(offset, 0), childCountOf(node));
  }
  return Math.max(offset, 0);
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
      const pair =
        start > 1 &&
        isLowSurrogate(data.charCodeAt(start - 1)) &&
        isHighSurrogate(data.charCodeAt(start - 2));
      start -= pair ? 2 : 1;
    }
    if (inputType === "deleteContentForward" && end < data.length) {
      const pair =
        end + 1 < data.length &&
        isHighSurrogate(data.charCodeAt(end)) &&
        isLowSurrogate(data.charCodeAt(end + 1));
      end += pair ? 2 : 1;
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

function isHighSurrogate(code: number): boolean {
  return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
  return code >= 0xdc00 && code <= 0xdfff;
}

// Select-all inside <html contenteditable> anchors in the body, so the host
// contains it and the caret must survive. Only a selection that is really
// outside the host is moved to its first position.
function selectionWithinHost(sel: EditSelection, host: ShimElement): boolean {
  if (sel.rangeCount === 0) return false;
  if (sel.anchorNode && host.contains?.(sel.anchorNode)) return true;
  try {
    const r = sel.getRangeAt(0);
    return host.contains?.(r.startContainer) === true && host.contains?.(r.endContainer) === true;
  } catch {
    return false;
  }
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
  if (!selectionWithinHost(sel, host)) {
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
