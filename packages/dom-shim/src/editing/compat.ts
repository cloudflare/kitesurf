// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Editing-state helpers and text-control routing for the WPT editing engine.
// The runtime engine in implementation.js only edits ranges; this module owns
// designMode, the contenteditable attribute state machine, and the focused
// <input>/<textarea> path of execCommand.

import type { EditingEngine } from "./implementation.js";
import { asciiLowercase } from "../util/strings.js";

type AttrElement = {
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
};

type EditingDocument = { readonly activeElement?: unknown };

interface CompatTextControl {
  readonly tagName: string;
  value: string;
  selectionStart: number | null;
  selectionEnd: number | null;
  select(): void;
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
  if (getDocumentDesignMode(doc) === mode) return;
  designModes.set(doc, mode);
  designModeOnCount += mode === "on" ? 1 : -1;
}

const CONTENT_EDITABLE_VALUES = new Set(["true", "false", "plaintext-only"]);

// https://html.spec.whatwg.org/#dom-element-contenteditable
export function getElementContentEditable(el: AttrElement): string {
  const value = el.getAttribute("contenteditable");
  if (value === null) return "inherit";
  const mode = asciiLowercase(value);
  if (mode === "") return "true";
  return CONTENT_EDITABLE_VALUES.has(mode) ? mode : "inherit";
}

// The setter accepts the same four states. Per the HTML spec a value outside
// them throws a SyntaxError instead of writing a meaningless attribute.
export function setElementContentEditable(el: AttrElement, value: unknown): void {
  const mode = asciiLowercase(String(value));
  if (mode === "inherit") {
    el.removeAttribute("contenteditable");
    return;
  }
  if (mode === "" || CONTENT_EDITABLE_VALUES.has(mode)) {
    el.setAttribute("contenteditable", mode === "" ? "true" : mode);
    return;
  }
  throw new DOMException(
    `The value provided ('${String(value)}') is not one of 'true', 'false', ` +
      `'plaintext-only', or 'inherit'.`,
    "SyntaxError",
  );
}

// https://html.spec.whatwg.org/#dom-iscontenteditable: the nearest ancestor
// that sets the attribute decides; a shadow root is its own tree, so the walk
// never crosses into the light DOM, and designMode needs a document root.
export function isElementContentEditable(el: unknown): boolean {
  if (typeof el !== "object" || el === null) return false;
  const mode = nearestContentEditableMode(el);
  if (mode === "true" || mode === "plaintext-only") return true;
  if (mode === "false") return false;
  if (designModeOnCount === 0) return false;

  const getRootNode: unknown = Reflect.get(el, "getRootNode");
  if (typeof getRootNode !== "function") return false;
  let root: unknown;
  try {
    root = Reflect.apply(getRootNode, el, []);
  } catch {
    return false;
  }

  const doc: unknown = Reflect.get(el, "ownerDocument");
  return (
    root !== null &&
    typeof root === "object" &&
    root === doc &&
    getDocumentDesignMode(root) === "on"
  );
}

// The nearest element that sets the attribute decides the editing state.
function nearestContentEditableMode(node: unknown): string | null {
  while (node !== null && typeof node === "object") {
    const value: unknown = Reflect.get(node, "contentEditable");
    if (value === "true" || value === "false" || value === "plaintext-only") return value;
    const parent: unknown = Reflect.get(node, "parentElement");
    node = parent === null || typeof parent === "object" ? parent : null;
  }
  return null;
}

const TEXT_INPUT_TYPES = new Set("text search url tel email password".split(" "));

const RICH_TEXT_COMMANDS = new Set(
  `backcolor bold createlink defaultparagraphseparator enableabsolutepositioning enableinlineobjectresizing
   enableobjectresizing fontname fontsize forecolor formatblock hilitecolor indent insertimage insertorderedlist
   insertunorderedlist inserthorizontalrule inserthtml italic justifycenter justifyfull justifyleft justifyright
   outdent removeformat strikethrough stylewithcss subscript superscript underline unlink`.split(
    /\s+/,
  ),
);

const PLAIN_TEXT_COMMANDS = new Set(
  "delete forwarddelete insertlinebreak insertparagraph inserttext selectall".split(" "),
);

// Wraps the range editing engine so commands aimed at a focused text control
// edit its value, and so a plaintext-only host refuses rich-text formatting.
export function createCompatEditingEngine(
  doc: EditingDocument,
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
      }

      if (
        RICH_TEXT_COMMANDS.has(cmd) &&
        (control !== null || selectionIsPlaintextOnly(getSelection))
      ) {
        return false;
      }
      return base.execCommand(command, showUi, value);
    },

    queryCommandEnabled(command) {
      const cmd = asciiLowercase(command);
      const control = activeTextControl(doc);
      if (control && PLAIN_TEXT_COMMANDS.has(cmd)) {
        return cmd === "insertlinebreak" || cmd === "insertparagraph"
          ? control.tagName === "TEXTAREA"
          : true;
      }
      if (
        RICH_TEXT_COMMANDS.has(cmd) &&
        (control !== null || selectionIsPlaintextOnly(getSelection))
      ) {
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

// The nearest element that sets the attribute is the active editing host.
function selectionIsPlaintextOnly(getSelection: () => unknown): boolean {
  const selection: unknown = getSelection();
  if (selection === null || typeof selection !== "object") return false;

  let node: unknown = Reflect.get(selection, "anchorNode");
  const rangeCount: unknown = Reflect.get(selection, "rangeCount");
  if (typeof rangeCount === "number" && rangeCount > 0) {
    try {
      const range: unknown = Reflect.apply(Reflect.get(selection, "getRangeAt"), selection, [0]);
      const start: unknown =
        range !== null && typeof range === "object" ? Reflect.get(range, "startContainer") : null;
      if (start !== null && start !== undefined) node = start;
    } catch {
      // A selection without a usable range falls back to its anchor.
    }
  }
  return nearestContentEditableMode(node) === "plaintext-only";
}

function isTextControl(value: unknown): value is CompatTextControl {
  if (value === null || typeof value !== "object") return false;

  const tagName: unknown = Reflect.get(value, "tagName");
  if (tagName !== "INPUT" && tagName !== "TEXTAREA") return false;
  if (tagName === "INPUT") {
    const type: unknown = Reflect.get(value, "type");
    if (!TEXT_INPUT_TYPES.has(typeof type === "string" ? asciiLowercase(type) : "text")) {
      return false;
    }
  }

  if (
    Reflect.get(value, "disabled") === true ||
    Reflect.get(value, "readOnly") === true ||
    Reflect.get(value, "isConnected") === false
  ) {
    return false;
  }

  return (
    typeof Reflect.get(value, "value") === "string" &&
    typeof Reflect.get(value, "select") === "function"
  );
}

function activeTextControl(doc: EditingDocument): CompatTextControl | null {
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
    return control.tagName === "TEXTAREA" ? insertIntoControl(control, "\n") : false;
  }
  if (cmd === "delete") return deleteInControl(control, false);
  if (cmd === "forwarddelete") return deleteInControl(control, true);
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
  return replaceControlRange(control, start, end, text);
}

function deleteInControl(control: CompatTextControl, forward: boolean): true {
  const { start, end } = selectionRangeOf(control);
  if (start !== end) return replaceControlRange(control, start, end, "");

  const value = control.value;
  const edge = forward ? end : start;
  if (forward ? edge >= value.length : edge === 0) return true;

  const high = value.charCodeAt(forward ? edge : edge - 2);
  const low = value.charCodeAt(forward ? edge + 1 : edge - 1);
  const isPair = high >= 0xd800 && high <= 0xdbff && low >= 0xdc00 && low <= 0xdfff;
  const cut = forward ? edge + (isPair ? 2 : 1) : edge - (isPair ? 2 : 1);
  return replaceControlRange(control, forward ? edge : cut, forward ? cut : edge, "");
}

function replaceControlRange(
  control: CompatTextControl,
  start: number,
  end: number,
  text: string,
): true {
  const value = control.value;
  control.value = value.slice(0, start) + text + value.slice(end);

  const caret = clamp(start + text.length, 0, control.value.length);
  const setRange: unknown = Reflect.get(control, "setSelectionRange");
  if (typeof setRange === "function") {
    Reflect.apply(setRange, control, [caret, caret]);
  } else {
    control.selectionStart = caret;
    control.selectionEnd = caret;
  }
  return true;
}

function clamp(value: number, min: number, max: number): number {
  if (!Number.isFinite(value)) return min;
  return Math.min(Math.max(value, min), max);
}
