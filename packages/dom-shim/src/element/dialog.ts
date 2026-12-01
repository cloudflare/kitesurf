// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the <dialog> methods. The shim has no top layer, so show() and
// showModal() only track the modal state and toggle the open attribute.

import { KsEvent } from "../events/event.js";
import { HTMLDialogElement } from "./html-classes.js";

interface DialogLike {
  open: boolean;
  returnValue: string;
  getAttribute(name: string): string | null;
  setAttribute(name: string, value: string): void;
  removeAttribute(name: string): void;
  dispatchEvent(event: KsEvent): boolean;
  querySelectorAll(selector: string): ArrayLike<FocusTarget>;
  focus?: () => void;
}

interface FocusTarget {
  hasAttribute?(name: string): boolean;
  getAttribute?(name: string): string | null;
  focus?: () => void;
  localName?: string;
  disabled?: boolean;
  parentElement?: FocusTarget | null;
  children?: ArrayLike<FocusTarget>;
}

// The first focusable area in tree order, else the dialog itself. A negative tabindex
// removes an element from sequential focus navigation.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#dialog-focusing-steps
const FOCUSABLE_SELECTOR = [
  "button:not([disabled])",
  "input:not([disabled]):not([type=hidden])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "a[href]",
  "area[href]",
  "iframe",
  "summary",
  '[contenteditable]:not([contenteditable="false"])',
  '[tabindex]:not([tabindex^="-"])',
].join(",");

function tagNameOf(el: FocusTarget): string {
  return String(el.localName ?? "").toLowerCase();
}

// A control in the first legend of a disabled fieldset stays focusable.
// https://html.spec.whatwg.org/#concept-fieldset-disabled
function insideFirstLegend(el: FocusTarget, fieldset: FocusTarget): boolean {
  const kids = fieldset.children;
  if (!kids) return false;
  let firstLegend: FocusTarget | null = null;
  for (let i = 0; i < kids.length; i++) {
    const child = kids[i];
    if (child && tagNameOf(child) === "legend") {
      firstLegend = child;
      break;
    }
  }
  if (!firstLegend) return false;
  let parent = el.parentElement ?? null;
  let hops = 0;
  while (parent && parent !== fieldset && hops++ < 64) {
    if (parent === firstLegend) return true;
    parent = parent.parentElement ?? null;
  }
  return false;
}

// Hidden and inert ancestors, a disabled fieldset, and a negative tabindex take a control
// out of sequential focus navigation.
function isFocusableTarget(el: FocusTarget): boolean {
  if (el.hasAttribute?.("hidden")) return false;
  const tabindex = el.getAttribute?.("tabindex");
  if (typeof tabindex === "string" && parseInt(tabindex, 10) < 0) return false;
  let parent = el.parentElement ?? null;
  let hops = 0;
  while (parent && hops++ < 64) {
    if (parent.hasAttribute?.("hidden") || parent.hasAttribute?.("inert")) return false;
    if (tagNameOf(parent) === "fieldset" && parent.disabled === true) {
      if (!insideFirstLegend(el, parent)) return false;
    }
    parent = parent.parentElement ?? null;
  }
  return true;
}

function focusInsideDialog(dialog: DialogLike): void {
  let target: FocusTarget | null = null;
  try {
    const focusables = Array.from(dialog.querySelectorAll(FOCUSABLE_SELECTOR)).filter(
      isFocusableTarget,
    );
    const autofocus = focusables.find((el) => el.hasAttribute?.("autofocus") === true);
    target = autofocus ?? focusables[0] ?? null;
  } catch {}
  const focus = (target ?? dialog).focus;
  if (typeof focus === "function") {
    try {
      focus.call(target ?? dialog);
    } catch {}
  }
}

const returnValues = new WeakMap<object, string>();
const modalDialogs = new WeakMap<object, boolean>();

// show()/showModal() are idempotent per modal state; mixed calls throw.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#dom-dialog-show
const dialogShow = function (this: DialogLike): void {
  if (this.open) {
    if (modalDialogs.get(this) === true) {
      throw new DOMException("The dialog is already open.", "InvalidStateError");
    }
    return;
  }
  modalDialogs.set(this, false);
  this.setAttribute("open", "");
  focusInsideDialog(this);
};

const dialogShowModal = function (this: DialogLike): void {
  if (this.open) {
    if (modalDialogs.get(this) === true) return;
    throw new DOMException("The dialog is already open.", "InvalidStateError");
  }
  modalDialogs.set(this, true);
  this.setAttribute("open", "");
  focusInsideDialog(this);
};

const dialogClose = function (this: DialogLike, returnValue?: string): void {
  if (!this.open) return;
  if (returnValue !== undefined) this.returnValue = returnValue;
  this.removeAttribute("open");
  modalDialogs.delete(this);
  // close() queues the close event as a task, so listeners run after close().
  // https://html.spec.whatwg.org/multipage/interactive-elements.html#dom-dialog-close
  const dialog = this;
  setTimeout(() => {
    dialog.dispatchEvent(new KsEvent("close", { bubbles: false, cancelable: false }));
  }, 0);
};

const dialogRequestClose = function (this: DialogLike, returnValue?: string): void {
  if (!this.open) return;
  const cancel = new KsEvent("cancel", { bubbles: false, cancelable: true });
  if (!this.dispatchEvent(cancel)) return;
  dialogClose.call(this, returnValue);
};

Object.defineProperties(HTMLDialogElement.prototype, {
  // closedBy returns the computed closed-by state, not the raw attribute: a modal dialog with a
  // missing or invalid closedby is closable by a close request.
  // https://html.spec.whatwg.org/multipage/interactive-elements.html#dom-dialog-closedby
  closedBy: {
    configurable: true,
    enumerable: true,
    get(this: DialogLike): string {
      const value = this.getAttribute("closedby");
      const keyword = value === null ? "" : value.toLowerCase();
      if (keyword === "any" || keyword === "closerequest" || keyword === "none") return keyword;
      return modalDialogs.get(this) === true ? "closerequest" : "none";
    },
    set(this: DialogLike, value: unknown): void {
      this.setAttribute("closedby", String(value));
    },
  },
  returnValue: {
    configurable: true,
    enumerable: true,
    get(this: DialogLike): string {
      return returnValues.get(this) ?? "";
    },
    set(this: DialogLike, value: unknown): void {
      returnValues.set(this, String(value));
    },
  },
  show: { configurable: true, writable: true, value: dialogShow },
  showModal: { configurable: true, writable: true, value: dialogShowModal },
  close: { configurable: true, writable: true, value: dialogClose },
  requestClose: { configurable: true, writable: true, value: dialogRequestClose },
});
