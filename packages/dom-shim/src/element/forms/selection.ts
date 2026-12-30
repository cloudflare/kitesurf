// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements text-control selection APIs and their range-change notifications.

import type * as Idl from "../../idl/types.generated.js";
import { DOCUMENT_FRAGMENT_NODE } from "../../constants.js";
import { documentImpl as document, dom } from "../../state.js";
import { dispatchTrustedEvent } from "../../events/dispatch.js";
import { selectionState } from "../../registries.js";
import { markDamageNode, bumpMutationSeq } from "../../mutations/seq.js";
import { KsEvent } from "../../events/event.js";
import { KEYED_BY_OBJECT } from "../../node-base.js";
import { inputTypeOf, SELECTION_TYPES } from "./input-state.js";
import { isHtmlTag } from "../html-tag.js";
import { defineAttribute } from "../reflect.js";
import type { HTMLInputElement } from "./input.js";
import type { HTMLTextAreaElement } from "./textarea.js";

type TextControl = HTMLInputElement | HTMLTextAreaElement;
type SelectionState = NonNullable<ReturnType<typeof selectionState.get>>;

function supportsSelection(control: unknown): boolean {
  if (isHtmlTag(control, "textarea")) return true;
  if (isHtmlTag(control, "input")) {
    return SELECTION_TYPES.has(inputTypeOf(control));
  }
  return false;
}

// select() also applies to input[type=email], which has no selection range API.
function supportsSelect(control: unknown): boolean {
  if (isHtmlTag(control, "textarea")) return true;
  if (isHtmlTag(control, "input")) {
    const type = inputTypeOf(control);
    return SELECTION_TYPES.has(type) || type === "email";
  }
  return false;
}

function selectionStateOf(control: TextControl): SelectionState {
  const id = control._id;
  let s = selectionState.get(id);
  if (!s) {
    s = { start: 0, end: 0, direction: "none" };
    selectionState.set(id, s);
  }
  const len = String(control.value).length;
  if (s.start > len) s.start = len;
  if (s.end > len) s.end = len;
  return s;
}

function ksToUint32(v: unknown): number {
  return Number(v) >>> 0;
}

const pendingSelectEvent = new Set();
// Returns whether the selection is another one now.
// The events are left to the caller.
function ksStoreSelection(
  control: TextControl,
  start: number,
  end: number,
  direction: string | undefined,
): boolean {
  const len = String(control.value).length;
  const b = Math.min(end, len);
  const a = Math.min(start, b);
  const dir = direction === "forward" || direction === "backward" ? direction : "none";
  const s = selectionStateOf(control);
  const changed = s.start !== a || s.end !== b || s.direction !== dir;
  s.start = a;
  s.end = b;
  s.direction = dir;
  if (changed) ksPushSelectionToWasm(control);
  return changed;
}

function ksSetSelectionRange(
  control: TextControl,
  start: number,
  end: number,
  direction: string | undefined,
) {
  if (!ksStoreSelection(control, start, end, direction)) return;
  ksFireControlSelectionchange(control);
  ksFireSelect(control);
}

function ksFireSelect(control: TextControl) {
  const id = control._id;
  if (pendingSelectEvent.has(id)) return;
  pendingSelectEvent.add(id);
  setTimeout(() => {
    pendingSelectEvent.delete(id);
    try {
      dispatchTrustedEvent(
        control,
        new KsEvent("select", {
          bubbles: true,
          cancelable: false,
        }),
      );
    } catch {}
  }, 0);
}

const pendingSelectionchange = new Set<number>();
let suppressControlSelectionchange = 0;
function ksFireControlSelectionchange(control: TextControl) {
  if (suppressControlSelectionchange > 0) return;
  const id = control._id;
  if (pendingSelectionchange.has(id)) return;
  pendingSelectionchange.add(id);
  setTimeout(() => {
    pendingSelectionchange.delete(id);
    let target: TextControl | typeof document = control;
    try {
      const root = control.getRootNode ? control.getRootNode() : null;
      if (root && root.nodeType === DOCUMENT_FRAGMENT_NODE && Reflect.get(root, "host")) {
        target = document;
      }
    } catch {}
    try {
      dispatchTrustedEvent(
        target,
        new KsEvent("selectionchange", {
          bubbles: true,
          cancelable: false,
        }),
      );
    } catch {}
  }, 0);
}

// A page has no selection API on an email address or a number. Setting such a value moves its
// caret too, but fires nothing, as the page cannot read where the caret went.
function ksCollapseSelectionTo(control: TextControl, offset: number, direction = "none") {
  const position = Math.min(Math.max(offset, 0), String(control.value).length);
  // A shorter value moves the caret too, so compare before the offsets are cut to its length.
  const before = selectionState.get(control._id);
  const changed = (before?.start ?? 0) !== position || (before?.end ?? 0) !== position;
  const s = selectionStateOf(control);
  s.start = position;
  s.end = position;
  s.direction = direction;
  ksPushSelectionToWasm(control);
  if (changed && supportsSelection(control)) ksFireControlSelectionchange(control);
}

function ksCollapseSelectionToEnd(control: TextControl): void {
  if (control[KEYED_BY_OBJECT]) return;
  ksCollapseSelectionTo(control, String(control.value).length);
}

// The end that stays when the user extends the selection, and the one where the caret is.
// Both are the same offset if nothing is selected.
function ksSelectionEnds(control: TextControl): [number, number] {
  const { start, end, direction } = selectionStateOf(control);
  return direction === "backward" ? [end, start] : [start, end];
}

function ksPushSelectionToWasm(control: TextControl) {
  try {
    const [anchor, caret] = ksSelectionEnds(control);
    if (dom.setInputSelection(control._id, anchor, caret)) {
      markDamageNode(control._id);
      bumpMutationSeq("paint");
    }
  } catch {}
}

type SelectionMember =
  | "selectionStart"
  | "selectionEnd"
  | "selectionDirection"
  | "setSelectionRange"
  | "select"
  | "setRangeText";
type SelectionPrototype = TextControl & {
  __ksSelectionEnds?: () => [number, number];
  __ksSelect?: (anchor: number, caret: number) => void;
};
function installSelectionMixin(Cls: { prototype: SelectionPrototype }): void {
  defineAttribute(Cls.prototype, "selectionStart", {
    get() {
      if (!supportsSelection(this)) return null;
      return selectionStateOf(this).start;
    },
    set(v) {
      if (!supportsSelection(this)) {
        throw new DOMException(
          "selectionStart: not supported on this element",
          "InvalidStateError",
        );
      }
      const n = ksToUint32(v);
      const s = selectionStateOf(this);
      ksSetSelectionRange(this, n, Math.max(n, s.end), s.direction);
    },
  });
  defineAttribute(Cls.prototype, "selectionEnd", {
    get() {
      if (!supportsSelection(this)) return null;
      return selectionStateOf(this).end;
    },
    set(v) {
      if (!supportsSelection(this)) {
        throw new DOMException("selectionEnd: not supported on this element", "InvalidStateError");
      }
      const s = selectionStateOf(this);
      ksSetSelectionRange(this, s.start, ksToUint32(v), s.direction);
    },
  });
  defineAttribute(Cls.prototype, "selectionDirection", {
    get() {
      if (!supportsSelection(this)) return null;
      return selectionStateOf(this).direction;
    },
    set(v) {
      if (!supportsSelection(this)) {
        throw new DOMException(
          "selectionDirection: not supported on this element",
          "InvalidStateError",
        );
      }
      const s = selectionStateOf(this);
      ksSetSelectionRange(this, s.start, s.end, String(v));
    },
  });
  Cls.prototype.setSelectionRange = function (
    this: TextControl,
    start: number,
    end: number,
    direction?: string,
  ) {
    if (!supportsSelection(this)) {
      throw new DOMException(
        "setSelectionRange: not supported on this element",
        "InvalidStateError",
      );
    }
    ksSetSelectionRange(this, ksToUint32(start), ksToUint32(end), direction);
  };
  // PageScript selects text for the user with these two, in every control that has text. A caret
  // has a direction then too, and `select` comes before `selectionchange`.
  Cls.prototype.__ksSelectionEnds = function (this: TextControl) {
    return ksSelectionEnds(this);
  };
  Cls.prototype.__ksSelect = function (this: TextControl, anchor: number, caret: number) {
    if (anchor === caret) return ksCollapseSelectionTo(this, caret, "forward");
    const [start, end] = [Math.min(anchor, caret), Math.max(anchor, caret)];
    const direction = caret < anchor ? "backward" : "forward";
    if (!ksStoreSelection(this, start, end, direction)) return;
    ksFireSelect(this);
    ksFireControlSelectionchange(this);
  };
  Cls.prototype.select = function (this: TextControl) {
    if (!supportsSelect(this)) return;
    ksSetSelectionRange(this, 0, String(this.value).length, "none");
  };
  Cls.prototype.setRangeText = function (
    this: TextControl,
    replacement: string,
    start?: number,
    end?: number,
    selectMode?: Idl.SelectionMode,
  ) {
    if (arguments.length === 0) {
      throw new TypeError("setRangeText: 1 argument required");
    }
    if (!supportsSelection(this)) {
      throw new DOMException("setRangeText: not supported on this element", "InvalidStateError");
    }
    const value = this.value || "";
    const len = value.length;
    const s = selectionStateOf(this);
    const oldStart = s.start,
      oldEnd = s.end;
    let a, b;
    if (arguments.length < 2) {
      a = oldStart;
      b = oldEnd;
    } else {
      a = ksToUint32(start);
      b = ksToUint32(end);
      if (a > b) {
        throw new DOMException("setRangeText: start > end", "IndexSizeError");
      }
      a = Math.min(len, a);
      b = Math.min(len, b);
    }
    const repl = replacement == null ? "" : String(replacement);
    const newValue = value.slice(0, a) + repl + value.slice(b);
    // Coalesce the value and range updates into one selectionchange after the final range is set.
    suppressControlSelectionchange++;
    try {
      this.value = newValue;
    } finally {
      suppressControlSelectionchange--;
    }
    const mode = selectMode || "preserve";
    let ns, ne;
    if (mode === "select") {
      ns = a;
      ne = a + repl.length;
    } else if (mode === "start") {
      ns = ne = a;
    } else if (mode === "end") {
      ns = ne = a + repl.length;
    } else {
      const delta = repl.length - (b - a);
      ns = oldStart > b ? oldStart + delta : oldStart > a ? a : oldStart;
      ne = oldEnd > b ? oldEnd + delta : oldEnd > a ? a + repl.length : oldEnd;
    }
    const finalChanged = ns !== oldStart || ne !== oldEnd;
    suppressControlSelectionchange++;
    try {
      ksSetSelectionRange(this, ns, ne, s.direction);
    } finally {
      suppressControlSelectionchange--;
    }
    if (finalChanged) ksFireControlSelectionchange(this);
  };
}

export {
  type SelectionMember,
  installSelectionMixin,
  ksCollapseSelectionToEnd,
  selectionStateOf,
  supportsSelection,
};
