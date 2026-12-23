// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { dispatchTrustedEvent } from "../events/dispatch.js";
import { KsEvent } from "../events/event.js";
import { isFocusable, parseTabIndexAttribute } from "../focus-management.js";
import type { NodeBase } from "../node-base.js";
import { registerDocumentResetHook } from "../state.js";
import { attributeChangeSteps, focusElementDirect, type Element } from "./element.js";
import { HTMLDialogElement } from "./html-classes.js";
import { HTMLElement } from "./html-element.js";
import {
  attachCloseWatcher,
  clearMatching,
  createToggleEvent,
  currentActiveElement,
  destroyCloseWatcher,
  queueToggleEvent,
  restoreFocus,
  type CloseWatcherSlot,
  type ToggleQueue,
} from "./top-layer.js";

export { setToggleEventConstructor } from "./top-layer.js";

type DialogElement = InstanceType<typeof HTMLDialogElement>;

type ClosedBy = "any" | "closerequest" | "none";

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

type DialogState = ToggleQueue & CloseWatcherSlot & { previouslyFocused: Element | null };

const returnValues = new WeakMap<object, string>();
const modalDialogs = new WeakMap<object, boolean>();
const dialogStates = new WeakMap<object, DialogState>();

// requestClose() runs its cancel listener synchronously; a requestClose() called from that
// listener must not start a second cancel dispatch.
const runningRequestClose = new WeakSet<object>();

// Open modal dialogs, oldest first: light dismissal only ever looks at the topmost one.
const openModalDialogs: DialogElement[] = [];

registerDocumentResetHook(() => {
  openModalDialogs.length = 0;
});

function stateOf(dialog: object): DialogState {
  let state = dialogStates.get(dialog);
  if (state === undefined) {
    state = {
      pendingToggleTask: null,
      pendingOldState: null,
      pendingSource: null,
      closeWatcher: null,
      previouslyFocused: null,
    };
    dialogStates.set(dialog, state);
  }
  return state;
}

function focusInsideDialog(dialog: DialogElement): void {
  let target: Element | null = null;
  try {
    // A negative tabindex keeps a control out of the dialog's focus pick, even though the
    // element is still a focusable area.
    const focusables = Array.from(dialog.querySelectorAll(FOCUSABLE_SELECTOR)).filter((el) => {
      const tabIndex = parseTabIndexAttribute(el.getAttribute("tabindex"));
      return isFocusable(el) && (tabIndex === null || tabIndex >= 0);
    });
    target = focusables.find((el) => el.hasAttribute("autofocus")) ?? focusables[0] ?? null;
  } catch {
    // Page code can replace querySelectorAll or an attribute getter.
  }
  try {
    if (target) target.focus();
    else focusElementDirect(dialog);
  } catch {
    // Page code can replace focus().
  }
}

function invalidState(message: string): DOMException {
  return new DOMException(message, "InvalidStateError");
}

// A missing or invalid closedby leaves a modal dialog answering Escape and a modeless one
// ignoring it; only "any" adds light dismissal.
function closedByOf(dialog: DialogElement): ClosedBy {
  const value = (dialog.getAttribute("closedby") ?? "").toLowerCase();
  if (value === "any" || value === "closerequest" || value === "none") return value;
  return modalDialogs.get(dialog) === true ? "closerequest" : "none";
}

// popover.ts registers its open-state query and hide hooks at load: the element module
// graph must stay a DAG, so dialog.ts cannot import popover.ts directly.
export const popoverHooks: {
  openQuery: (el: Element) => boolean;
  hideAll: () => void;
  hideElement: (el: Element) => void;
} = { openQuery: () => false, hideAll: () => {}, hideElement: () => {} };

/** True while the dialog was opened with showModal() and not closed since. */
export function isDialogModal(el: unknown): boolean {
  return el !== null && typeof el === "object" && modalDialogs.get(el) === true;
}

/** Returns the topmost currently connected open modal dialog, or null if none. */
export function getTopModalDialog(): Element | null {
  for (let i = openModalDialogs.length - 1; i >= 0; i--) {
    const dialog = openModalDialogs[i];
    if (dialog?.isConnected && modalDialogs.get(dialog) === true) return dialog;
  }
  return null;
}

// Clears the modal flag, the light-dismiss registry and the close watcher. Direct open
// attribute removal runs this through attributeChangeSteps and fires no events.
function clearDialogState(dialog: DialogElement): void {
  modalDialogs.delete(dialog);
  const index = openModalDialogs.indexOf(dialog);
  if (index >= 0) openModalDialogs.splice(index, 1);
  destroyCloseWatcher(stateOf(dialog));
}

function showDialog(
  dialog: DialogElement,
  isModal: boolean,
  source: Element | null,
  throwExceptions: boolean,
): void {
  if (dialog.open) {
    const isOpenModal = modalDialogs.get(dialog) === true;
    if (isOpenModal === isModal) return;
    if (throwExceptions) {
      throw invalidState(
        isOpenModal
          ? "The dialog is already open as a modal dialog."
          : "The dialog is already open.",
      );
    }
    return;
  }
  if (isModal && (!dialog.isConnected || popoverHooks.openQuery(dialog))) {
    if (throwExceptions) {
      throw invalidState(
        dialog.isConnected ? "The dialog is showing as a popover." : "The dialog is not connected.",
      );
    }
    return;
  }
  const before = createToggleEvent("beforetoggle", "closed", "open", source, true);
  dispatchTrustedEvent(dialog, before);
  if (before.defaultPrevented) return;
  // A beforetoggle listener can open, disconnect, or (for showModal) turn the dialog into a
  // popover. A non-modal dialog.show() hides the element's own popover if beforetoggle showed it.
  if (dialog.open || (isModal && (!dialog.isConnected || popoverHooks.openQuery(dialog)))) return;
  if (isModal) popoverHooks.hideAll();
  else if (popoverHooks.openQuery(dialog)) popoverHooks.hideElement(dialog);
  modalDialogs.set(dialog, isModal);
  if (isModal) openModalDialogs.push(dialog);
  const state = stateOf(dialog);
  state.previouslyFocused = currentActiveElement();
  dialog.setAttribute("open", "");
  if (isModal || closedByOf(dialog) !== "none") {
    attachCloseWatcher(state, () => requestCloseOnDialog(dialog, undefined, null));
  }
  focusInsideDialog(dialog);
  queueToggleEvent(dialog, state, "closed", source, () => dialog.open);
}

function closeDialog(
  dialog: DialogElement,
  returnValue: string | undefined,
  source: Element | null,
): void {
  if (!dialog.open) return;
  const before = createToggleEvent("beforetoggle", "open", "closed", source, false);
  dispatchTrustedEvent(dialog, before);
  if (!dialog.open) return;
  if (returnValue !== undefined) dialog.returnValue = returnValue;
  dialog.removeAttribute("open");
  clearDialogState(dialog);
  const state = stateOf(dialog);
  restoreFocus(state.previouslyFocused);
  queueToggleEvent(dialog, state, "open", source, () => dialog.open);
  // close() queues its event as a task, so listeners run after close() returns.
  setTimeout(() => {
    try {
      dispatchTrustedEvent(dialog, new KsEvent("close", { bubbles: false, cancelable: false }));
    } catch {
      // The wrapper may no longer be the canonical trusted-event target for its node id.
    }
  }, 0);
}

function requestCloseOnDialog(
  dialog: DialogElement,
  returnValue: string | undefined,
  source: Element | null,
): void {
  if (!dialog.open || runningRequestClose.has(dialog)) return;
  runningRequestClose.add(dialog);
  let canceled = false;
  try {
    const cancel = new KsEvent("cancel", { bubbles: false, cancelable: true });
    dispatchTrustedEvent(dialog, cancel);
    canceled = cancel.defaultPrevented;
  } finally {
    runningRequestClose.delete(dialog);
  }
  if (!canceled && dialog.open) closeDialog(dialog, returnValue, source);
}

/** Runs the show-modal or show command on a dialog target. */
export function openDialogFromCommand(
  dialog: Element,
  modal: boolean,
  source: Element | null,
): void {
  if (dialog instanceof HTMLDialogElement) showDialog(dialog, modal, source, false);
}

/** Runs the close command on a dialog target. */
export function closeDialogFromCommand(
  dialog: Element,
  returnValue: string | undefined,
  source: Element | null,
): void {
  if (dialog instanceof HTMLDialogElement) closeDialog(dialog, returnValue, source);
}

/** Runs the request-close command, Escape, or a close watcher's close on a dialog target. */
export function requestCloseDialog(
  dialog: Element,
  returnValue: string | undefined,
  source: Element | null,
): void {
  if (dialog instanceof HTMLDialogElement) requestCloseOnDialog(dialog, returnValue, source);
}

// closedby="any" makes a click outside a modal dialog (or on its backdrop) a close request.
export function onDialogLightDismissClick(target: Element): void {
  const dialog = openModalDialogs[openModalDialogs.length - 1];
  if (!dialog || closedByOf(dialog) !== "any") return;
  if (target !== dialog && dialog.contains(target)) return;
  requestCloseOnDialog(dialog, undefined, null);
}

/** Drops the modal state and close watcher of dialogs a removal took out of the document. */
export function onNodeDisconnectedForDialog(node: NodeBase): void {
  clearMatching(
    openModalDialogs,
    (dialog) => node === dialog || node.contains(dialog),
    clearDialogState,
  );
}

export function pruneDisconnectedDialogs(): void {
  clearMatching(openModalDialogs, (dialog) => !dialog.isConnected, clearDialogState);
}

Object.defineProperties(HTMLDialogElement.prototype, {
  returnValue: {
    configurable: true,
    enumerable: true,
    get(this: DialogElement): string {
      return returnValues.get(this) ?? "";
    },
    set(this: DialogElement, value: unknown): void {
      returnValues.set(this, String(value));
    },
  },
  show: {
    configurable: true,
    writable: true,
    value(this: DialogElement): void {
      showDialog(this, false, null, true);
    },
  },
  showModal: {
    configurable: true,
    writable: true,
    value(this: DialogElement): void {
      showDialog(this, true, null, true);
    },
  },
  close: {
    configurable: true,
    writable: true,
    value(this: DialogElement, returnValue?: string): void {
      closeDialog(this, returnValue, null);
    },
  },
  requestClose: {
    configurable: true,
    writable: true,
    value(this: DialogElement, returnValue?: string): void {
      requestCloseOnDialog(this, returnValue, null);
    },
  },
});

// Direct open-attribute writes fire no events but must not leave a stale modal flag or close
// watcher behind. The lookup is live so the popover HTMLElement step still runs for
// <dialog popover>.
HTMLDialogElement.prototype[attributeChangeSteps] = function (
  this: DialogElement,
  localName: string,
  value: string | null,
): void {
  HTMLElement.prototype[attributeChangeSteps].call(this, localName, value);
  if (localName === "open" && value === null) clearDialogState(this);
};
