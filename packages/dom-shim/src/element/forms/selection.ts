// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements text-control selection APIs and their range-change notifications.

import { DOCUMENT_FRAGMENT_NODE } from "../../constants.js";
import { documentImpl as document, dom, registerDocumentResetHook } from "../../state.js";
import { dispatchTrustedEvent } from "../../events/dispatch.js";
import { selectionState } from "../../registries.js";
import { markDamageNode, bumpMutationSeq } from "../../mutations/seq.js";
import { KsEvent } from "../../events/event.js";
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
  // A shrink can invert the range; the selection is always start <= end.
  if (s.start > s.end) s.start = s.end;
  return s;
}

function ksToUint32(v: unknown): number {
  return Number(v) >>> 0;
}

const pendingSelectEvent = new Set<number>();
function ksSetSelectionRange(
  control: TextControl,
  start: number,
  end: number,
  direction: string | undefined,
) {
  const len = String(control.value).length;
  const b = Math.min(end, len);
  const a = Math.min(start, b);
  const dir = direction === "forward" || direction === "backward" ? direction : "none";
  const s = selectionStateOf(control);
  const changed = s.start !== a || s.end !== b || s.direction !== dir;
  s.start = a;
  s.end = b;
  s.direction = dir;
  if (!changed) return;
  ksPushSelectionToWasm(control);
  ksFireControlSelectionchange(control);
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
// A navigation resets the document; notifications queued for the old page must not fire.
registerDocumentResetHook(() => {
  pendingSelectEvent.clear();
  pendingSelectionchange.clear();
});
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

function ksCollapseSelectionTo(control: TextControl, offset: number) {
  const position = Math.min(Math.max(offset, 0), String(control.value).length);
  const s = selectionStateOf(control);
  const changed = s.start !== position || s.end !== position || s.direction !== "none";
  s.start = position;
  s.end = position;
  s.direction = "none";
  ksPushSelectionToWasm(control);
  if (changed) ksFireControlSelectionchange(control);
}

function ksCollapseSelectionToEnd(control: TextControl): void {
  ksCollapseSelectionTo(control, String(control.value).length);
}

function ksPushSelectionToWasm(control: TextControl) {
  try {
    const s = selectionStateOf(control);
    if (dom.setInputSelection(control._id, s.start | 0, s.end | 0)) {
      markDamageNode(control._id);
      bumpMutationSeq();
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
  __ksCollapseSelectionTo?: (offset: number) => void;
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
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to execute 'setSelectionRange': 2 arguments required, but only " +
          arguments.length +
          " present.",
      );
    }
    if (!supportsSelection(this)) {
      throw new DOMException(
        "setSelectionRange: not supported on this element",
        "InvalidStateError",
      );
    }
    ksSetSelectionRange(this, ksToUint32(start), ksToUint32(end), direction);
  };
  Cls.prototype.__ksCollapseSelectionTo = function (this: TextControl, offset: number) {
    if (supportsSelection(this)) ksCollapseSelectionTo(this, offset);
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
    selectMode?: string,
  ) {
    // WebIDL overloads are (replacement) and (replacement, start, end[, selectMode]); two
    // arguments match neither, so the arity check runs before any element state is inspected.
    if (arguments.length === 0) {
      throw new TypeError(
        "Failed to execute 'setRangeText': 1 argument required, but only 0 present.",
      );
    }
    if (arguments.length === 2) {
      throw new TypeError(
        "Failed to execute 'setRangeText': Valid arities are: [1, 3, 4], but 2 arguments provided.",
      );
    }
    if (!supportsSelection(this)) {
      throw new DOMException("setRangeText: not supported on this element", "InvalidStateError");
    }
    if (
      selectMode !== undefined &&
      selectMode !== "select" &&
      selectMode !== "start" &&
      selectMode !== "end" &&
      selectMode !== "preserve"
    ) {
      throw new TypeError(
        "Failed to execute 'setRangeText': The provided value '" +
          selectMode +
          "' is not a valid enum value of type SelectionMode.",
      );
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
    // WebIDL DOMString: null becomes "null" and undefined becomes "undefined".
    const repl = String(replacement);
    const newValue = value.slice(0, a) + repl + value.slice(b);
    // Coalesce the value and range updates into one selectionchange after the final range is set.
    suppressControlSelectionchange++;
    try {
      this.value = newValue;
    } finally {
      suppressControlSelectionchange--;
    }
    const mode = selectMode ?? "preserve";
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
      // The final set has no direction argument, so the direction becomes "none".
      ksSetSelectionRange(this, ns, ne, undefined);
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
