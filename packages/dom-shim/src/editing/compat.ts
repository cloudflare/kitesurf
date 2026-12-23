// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Editing-state helpers and text-control routing for the WPT editing engine.
// The runtime engine in implementation.js only edits ranges; this module owns
// designMode, the contenteditable attribute state machine, and the focused
// <input>/<textarea> path of execCommand.

import type { EditingEngine } from "./implementation.js";

export type ContentEditableState = "true" | "false" | "plaintext-only" | "inherit";

// The attribute surface of an Element, kept structural so tests can pass a fake.
export interface ElementAttrLike {
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
}

// The node surface the editable-state walk reads. Everything is optional
// because a detached or exotic node may lack it; the walk narrows as it goes.
export interface EditableNodeLike {
  readonly contentEditable?: string;
  readonly parentElement?: EditableNodeLike | null;
  readonly ownerDocument?: object | null;
  readonly isConnected?: boolean;
  getRootNode?(): unknown;
}

// Only the members the wrapper reads from a Document.
export interface EditingDocumentLike {
  readonly activeElement?: unknown;
}

// A focused text control as the wrapper sees it. tagName is checked at runtime,
// and the value/selection members are the ones the selection APIs define.
export interface CompatTextControl {
  readonly tagName: string;
  readonly type?: string;
  value: string;
  selectionStart: number | null;
  selectionEnd: number | null;
  readonly disabled?: boolean;
  readonly readOnly?: boolean;
  readonly isConnected?: boolean;
  select(): void;
  setSelectionRange?(start: number, end: number, direction?: string): void;
}

const designModes = new WeakMap<object, "on" | "off">();
// Fast-path counter: when no document has designMode === "on", isElementContentEditable
// skips the getRootNode() + ownerDocument walk completely (the 99.9% editing hot path).
let designModeOnCount = 0;

export function getDocumentDesignMode(doc: object): "on" | "off" {
  return designModes.get(doc) ?? "off";
}

// https://html.spec.whatwg.org/#dom-document-designmode: only "on" and "off",
// ASCII case-insensitive, change the state. Other values are ignored.
export function setDocumentDesignMode(doc: object, value: unknown): void {
  const mode = asciiLowercase(String(value));
  if (mode !== "on" && mode !== "off") return;
  const prev = designModes.get(doc) ?? "off";
  if (prev === mode) return;
  designModes.set(doc, mode);
  if (mode === "on") designModeOnCount++;
  else if (designModeOnCount > 0) designModeOnCount--;
}

// https://html.spec.whatwg.org/#dom-element-contenteditable
export function getElementContentEditable(el: ElementAttrLike): ContentEditableState {
  const value = el.getAttribute("contenteditable");
  if (value === null) return "inherit";
  const mode = asciiLowercase(value);
  if (mode === "" || mode === "true") return "true";
  if (mode === "false") return "false";
  if (mode === "plaintext-only") return "plaintext-only";
  return "inherit";
}

// The setter accepts the same four states. Per the HTML spec a value outside
// them throws a SyntaxError instead of writing a meaningless attribute.
export function setElementContentEditable(el: ElementAttrLike, value: unknown): void {
  const mode = asciiLowercase(String(value));
  if (mode === "inherit") {
    el.removeAttribute("contenteditable");
    return;
  }
  if (mode === "" || mode === "true") {
    el.setAttribute("contenteditable", "true");
    return;
  }
  if (mode === "false") {
    el.setAttribute("contenteditable", "false");
    return;
  }
  if (mode === "plaintext-only") {
    el.setAttribute("contenteditable", "plaintext-only");
    return;
  }
  throw new DOMException(
    `The value provided ('${String(value)}') is not one of 'true', 'false', ` +
      `'plaintext-only', or 'inherit'.`,
    "SyntaxError",
  );
}

// https://html.spec.whatwg.org/#dom-iscontenteditable: the nearest ancestor
// that sets the attribute decides. A shadow root is its own tree, so the walk
// never crosses into the light DOM, and designMode only applies to a node whose
// root is the document itself.
export function isElementContentEditable(el: EditableNodeLike): boolean {
  let node: unknown = el;
  while (node !== null && typeof node === "object") {
    const mode = contentEditableOf(node);
    if (mode === "true" || mode === "plaintext-only") return true;
    if (mode === "false") return false;
    node = parentElementOf(node);
  }
  if (designModeOnCount === 0) return false;
  const root = rootOf(el);
  const doc: unknown = Reflect.get(el, "ownerDocument");
  if (root === null || typeof root !== "object" || root !== doc) return false;
  return getDocumentDesignMode(root) === "on";
}

// The text-like input types that expose selectionStart/selectionEnd.
const TEXT_INPUT_TYPES: ReadonlySet<string> = new Set([
  "text",
  "search",
  "url",
  "tel",
  "email",
  "password",
]);

const RICH_TEXT_COMMANDS: ReadonlySet<string> = new Set([
  "backcolor",
  "bold",
  "createlink",
  "defaultparagraphseparator",
  "enableabsolutepositioning",
  "enableinlineobjectresizing",
  "enableobjectresizing",
  "fontname",
  "fontsize",
  "forecolor",
  "formatblock",
  "hilitecolor",
  "indent",
  "insertimage",
  "insertorderedlist",
  "insertunorderedlist",
  "inserthorizontalrule",
  "inserthtml",
  "italic",
  "justifycenter",
  "justifyfull",
  "justifyleft",
  "justifyright",
  "outdent",
  "removeformat",
  "strikethrough",
  "stylewithcss",
  "subscript",
  "superscript",
  "underline",
  "unlink",
]);

const PLAIN_TEXT_COMMANDS: ReadonlySet<string> = new Set([
  "delete",
  "forwarddelete",
  "insertlinebreak",
  "insertparagraph",
  "inserttext",
  "selectall",
]);

// Wraps the range editing engine so commands aimed at a focused text control
// edit its value, and so a plaintext-only host refuses rich-text formatting.
export function createCompatEditingEngine(
  doc: EditingDocumentLike,
  getSelection: () => unknown,
  base: EditingEngine,
): EditingEngine {
  return {
    execCommand(command, showUi, value) {
      const cmd = asciiLowercase(command);
      const control = activeTextControl(doc);
      if (control) {
        const handled = applyTextControlCommand(control, cmd, value);
        if (handled !== undefined) return handled;
        if (RICH_TEXT_COMMANDS.has(cmd)) return false;
      } else if (RICH_TEXT_COMMANDS.has(cmd) && selectionIsPlaintextOnly(getSelection)) {
        return false;
      }
      return base.execCommand(command, showUi, value);
    },
    queryCommandEnabled(command) {
      const cmd = asciiLowercase(command);
      const control = activeTextControl(doc);
      if (control) {
        if (PLAIN_TEXT_COMMANDS.has(cmd)) {
          if (cmd === "insertlinebreak" || cmd === "insertparagraph") {
            return control.tagName === "TEXTAREA";
          }
          return true;
        }
        if (RICH_TEXT_COMMANDS.has(cmd)) return false;
      } else if (RICH_TEXT_COMMANDS.has(cmd) && selectionIsPlaintextOnly(getSelection)) {
        return false;
      }
      return base.queryCommandEnabled(command);
    },
    queryCommandIndeterm: (command) => base.queryCommandIndeterm(command),
    queryCommandState: (command) => base.queryCommandState(command),
    queryCommandSupported: (command) => base.queryCommandSupported(command),
    queryCommandValue: (command) => base.queryCommandValue(command),
  };
}

function asciiLowercase(value: string): string {
  let out = "";
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    out += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 0x20) : value[i];
  }
  return out;
}

function contentEditableOf(node: unknown): string | undefined {
  if (node === null || typeof node !== "object") return undefined;
  const value: unknown = Reflect.get(node, "contentEditable");
  return typeof value === "string" ? value : undefined;
}

function parentElementOf(node: unknown): unknown {
  if (node === null || typeof node !== "object") return null;
  const parent: unknown = Reflect.get(node, "parentElement");
  return parent === null || typeof parent === "object" ? parent : null;
}

function rootOf(node: unknown): unknown {
  if (node === null || typeof node !== "object") return null;
  const getRootNode: unknown = Reflect.get(node, "getRootNode");
  if (typeof getRootNode !== "function") return null;
  try {
    return Reflect.apply(getRootNode, node, []);
  } catch {
    return null;
  }
}

// The nearest element that sets the attribute is the active editing host.
function selectionIsPlaintextOnly(getSelection: () => unknown): boolean {
  const selection: unknown = getSelection();
  if (selection === null || typeof selection !== "object") return false;
  let node: unknown = Reflect.get(selection, "anchorNode");
  const rangeCount: unknown = Reflect.get(selection, "rangeCount");
  const getRangeAt: unknown = Reflect.get(selection, "getRangeAt");
  if (typeof rangeCount === "number" && rangeCount > 0 && typeof getRangeAt === "function") {
    try {
      const range: unknown = Reflect.apply(getRangeAt, selection, [0]);
      if (range !== null && typeof range === "object") {
        const start: unknown = Reflect.get(range, "startContainer");
        if (start !== null && start !== undefined) node = start;
      }
    } catch {
      // A selection without a usable range falls back to its anchor.
    }
  }
  while (node !== null && typeof node === "object") {
    const mode = contentEditableOf(node);
    if (mode === "true" || mode === "false" || mode === "plaintext-only") {
      return mode === "plaintext-only";
    }
    node = parentElementOf(node);
  }
  return false;
}

function isTextControl(value: unknown): value is CompatTextControl {
  if (value === null || typeof value !== "object") return false;
  const tagName: unknown = Reflect.get(value, "tagName");
  if (tagName !== "INPUT" && tagName !== "TEXTAREA") return false;
  if (tagName === "INPUT") {
    const type: unknown = Reflect.get(value, "type");
    const normalized = typeof type === "string" ? asciiLowercase(type) : "text";
    if (!TEXT_INPUT_TYPES.has(normalized)) return false;
  }
  if (Reflect.get(value, "disabled") === true) return false;
  if (Reflect.get(value, "readOnly") === true) return false;
  if (Reflect.get(value, "isConnected") === false) return false;
  return (
    typeof Reflect.get(value, "value") === "string" &&
    typeof Reflect.get(value, "select") === "function"
  );
}

function activeTextControl(doc: EditingDocumentLike): CompatTextControl | null {
  const active: unknown = Reflect.get(doc, "activeElement");
  return isTextControl(active) ? active : null;
}

// Returns undefined for a command this module does not route, so the caller can
// fall through to the range engine.
function applyTextControlCommand(
  control: CompatTextControl,
  cmd: string,
  value: string,
): boolean | undefined {
  if (cmd === "selectall") {
    control.select();
    return true;
  }
  if (cmd === "inserttext") return insertIntoControl(control, value);
  if (cmd === "insertlinebreak" || cmd === "insertparagraph") {
    // A single-line control has no place for a line break.
    if (control.tagName !== "TEXTAREA") return false;
    return insertIntoControl(control, "\n");
  }
  if (cmd === "delete") return deleteBackwardInControl(control);
  if (cmd === "forwarddelete") return deleteForwardInControl(control);
  return undefined;
}

function selectionRangeOf(control: CompatTextControl): { start: number; end: number } {
  const length = control.value.length;
  const start = clamp(control.selectionStart ?? length, 0, length);
  const end = clamp(control.selectionEnd ?? length, start, length);
  return { start, end };
}

function insertIntoControl(control: CompatTextControl, text: string): true {
  const { start, end } = selectionRangeOf(control);
  replaceControlRange(control, start, end, text);
  return true;
}

function deleteBackwardInControl(control: CompatTextControl): true {
  const { start, end } = selectionRangeOf(control);
  if (start !== end) {
    replaceControlRange(control, start, end, "");
    return true;
  }
  if (start === 0) return true;
  const value = control.value;
  let from = start - 1;
  if (
    from > 0 &&
    isLowSurrogate(value.charCodeAt(from)) &&
    isHighSurrogate(value.charCodeAt(from - 1))
  ) {
    from -= 1;
  }
  replaceControlRange(control, from, start, "");
  return true;
}

function deleteForwardInControl(control: CompatTextControl): true {
  const { start, end } = selectionRangeOf(control);
  if (start !== end) {
    replaceControlRange(control, start, end, "");
    return true;
  }
  const value = control.value;
  if (end >= value.length) return true;
  let to = end + 1;
  if (
    to < value.length &&
    isHighSurrogate(value.charCodeAt(end)) &&
    isLowSurrogate(value.charCodeAt(to))
  ) {
    to += 1;
  }
  replaceControlRange(control, end, to, "");
  return true;
}

function replaceControlRange(
  control: CompatTextControl,
  start: number,
  end: number,
  text: string,
): void {
  const value = control.value;
  control.value = value.slice(0, start) + text + value.slice(end);
  setControlCaret(control, start + text.length);
}

function setControlCaret(control: CompatTextControl, position: number): void {
  const caret = clamp(position, 0, control.value.length);
  if (typeof control.setSelectionRange === "function") {
    control.setSelectionRange(caret, caret);
    return;
  }
  control.selectionStart = caret;
  control.selectionEnd = caret;
}

function clamp(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  return Math.min(Math.max(value, min), max);
}

function isHighSurrogate(code: number): boolean {
  return code >= 0xd800 && code <= 0xdbff;
}

function isLowSurrogate(code: number): boolean {
  return code >= 0xdc00 && code <= 0xdfff;
}
