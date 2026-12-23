// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements <dialog>: show/showModal/close/requestClose, modal tracking, the beforetoggle and
// toggle events, the close watcher that answers Escape, and closedby="any" light dismissal.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#the-dialog-element

import { CloseWatcher } from "../close-watcher.js";
import { MAX_NODE_ANCESTOR_HOPS } from "../constants.js";
import { dispatchTrustedEvent } from "../events/dispatch.js";
import { KsEvent } from "../events/event.js";
import type { NodeBase } from "../node-base.js";
import { documentImpl, dom, ksGlobal, registerDocumentResetHook } from "../state.js";
import { attributeChangeSteps, focusElementDirect, type Element } from "./element.js";
import { HTMLDialogElement } from "./html-classes.js";
import { HTMLElement } from "./html-element.js";

// events/web-events.ts imports form-data.ts, which reads HTMLElement.prototype at module
// scope, so an element module cannot import ToggleEvent: the barrel is still evaluating when
// the cycle would run. The hub hands the constructor over once both modules are loaded, the
// same seam submission.ts uses for FormDataEvent.
type ToggleEventInit = {
  bubbles?: boolean;
  cancelable?: boolean;
  oldState?: string;
  newState?: string;
  source?: Element | null;
};
type ToggleEventCtor = new (type: string, init?: ToggleEventInit) => KsEvent;

let toggleEventCtor: ToggleEventCtor | null = null;

/** Registers the ToggleEvent constructor the dialog, popover and details modules dispatch. */
export function setToggleEventConstructor(ctor: ToggleEventCtor | null): void {
  toggleEventCtor = ctor;
}

function installedToggleEventConstructor(): ToggleEventCtor | null {
  if (toggleEventCtor) return toggleEventCtor;
  const installed: unknown = Reflect.get(ksGlobal, "ToggleEvent");
  if (typeof installed !== "function") return null;
  toggleEventCtor = installed as ToggleEventCtor;
  return toggleEventCtor;
}

export interface ToggleEventFields {
  oldState: string;
  newState: string;
  source: Element | null;
  cancelable: boolean;
}

/**
 * Builds the ToggleEvent the dialog, popover and details algorithms dispatch. Before the seam
 * is wired, it keeps the shape a listener reads on a plain KsEvent.
 */
export function createToggleEvent(type: string, fields: ToggleEventFields): KsEvent {
  const ctor = installedToggleEventConstructor();
  const init: ToggleEventInit = {
    bubbles: false,
    cancelable: fields.cancelable,
    oldState: fields.oldState,
    newState: fields.newState,
    source: fields.source,
  };
  if (ctor) return new ctor(type, init);
  const event = new KsEvent(type, { bubbles: false, cancelable: fields.cancelable });
  Object.defineProperties(event, {
    oldState: { value: fields.oldState, enumerable: true, configurable: true },
    newState: { value: fields.newState, enumerable: true, configurable: true },
    source: { value: fields.source, enumerable: true, configurable: true },
  });
  return event;
}

// The HTMLDialogElement wrapper, including the members html-idl-gaps.ts installs.
type DialogElement = InstanceType<typeof HTMLDialogElement>;
type ToggleState = "open" | "closed";
type ClosedBy = "any" | "closerequest" | "none";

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

interface DialogState {
  pendingToggleTask: ReturnType<typeof setTimeout> | null;
  pendingOldState: ToggleState | null;
  pendingSource: Element | null;
  closeWatcher: CloseWatcher | null;
  previouslyFocused: Element | null;
}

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

function tagNameOf(el: Element): string {
  return String(el.localName || "").toLowerCase();
}

// A control in the first legend of a disabled fieldset stays focusable.
// https://html.spec.whatwg.org/#concept-fieldset-disabled
function insideFirstLegend(el: Element, fieldset: Element): boolean {
  const kids = fieldset.children;
  let firstLegend: Element | null = null;
  for (let i = 0; i < kids.length; i++) {
    const child = kids[i];
    if (child && tagNameOf(child) === "legend") {
      firstLegend = child;
      break;
    }
  }
  if (!firstLegend) return false;
  let parent = el.parentElement;
  let hops = 0;
  while (parent && parent !== fieldset && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (parent === firstLegend) return true;
    parent = parent.parentElement;
  }
  return false;
}

// Hidden and inert ancestors, a disabled fieldset, and a negative tabindex take a control
// out of sequential focus navigation.
function isFocusableTarget(el: Element): boolean {
  if (el.hasAttribute("hidden")) return false;
  const tabindex = el.getAttribute("tabindex");
  if (tabindex !== null && parseInt(tabindex, 10) < 0) return false;
  let parent = el.parentElement;
  let hops = 0;
  while (parent && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (parent.hasAttribute("hidden") || parent.hasAttribute("inert")) return false;
    if (tagNameOf(parent) === "fieldset" && Reflect.get(parent, "disabled") === true) {
      if (!insideFirstLegend(el, parent)) return false;
    }
    parent = parent.parentElement;
  }
  return true;
}

function focusInsideDialog(dialog: DialogElement): void {
  let target: Element | null = null;
  try {
    const focusables = Array.from(dialog.querySelectorAll(FOCUSABLE_SELECTOR)).filter(
      isFocusableTarget,
    );
    target = focusables.find((el) => el.hasAttribute("autofocus")) ?? focusables[0] ?? null;
  } catch {}
  try {
    if (target) target.focus();
    else focusElementDirect(dialog);
  } catch {}
}

function currentActiveElement(): Element | null {
  const doc = documentImpl;
  return doc === null ? null : doc.activeElement;
}

function invalidState(message: string): DOMException {
  return new DOMException(message, "InvalidStateError");
}

// A missing or invalid closedby attribute leaves a modal dialog answering Escape and a
// modeless one ignoring it; only an explicit "any" adds light dismissal.
// https://html.spec.whatwg.org/#attr-dialog-closedby
function closedByOf(dialog: DialogElement): ClosedBy {
  const raw = dialog.getAttribute("closedby");
  if (raw !== null) {
    const value = raw.toLowerCase();
    if (value === "any" || value === "closerequest" || value === "none") return value;
  }
  return modalDialogs.get(dialog) === true ? "closerequest" : "none";
}

// The wasm handle gains these when the selector engine and UA stylesheet learn the state.
function setDialogModalHook(dialog: DialogElement, modal: boolean): void {
  const handle: unknown = dom;
  if (handle === null || handle === undefined) return;
  const hook: unknown = Reflect.get(handle, "setDialogModal");
  if (typeof hook !== "function") return;
  try {
    Reflect.apply(hook, handle, [dialog._id, modal]);
  } catch {}
}

// popover.ts registers its open-state query and hide hooks at load: the element module
// graph must stay a DAG, so dialog.ts cannot import popover.ts directly.
let popoverOpenQuery: (el: Element) => boolean = () => false;
let hideAllPopoversHook: () => void = () => {};
let hidePopoverElementHook: (el: Element) => void = () => {};

/** Registers the popover open-state query used by the showModal() preconditions. */
export function setPopoverOpenQuery(query: (el: Element) => boolean): void {
  popoverOpenQuery = query;
}

/** Registers the hook that hides open auto popovers when a modal dialog opens. */
export function setHideAllPopoversHook(hook: () => void): void {
  hideAllPopoversHook = hook;
}

/** Registers the hook that hides a dialog's own open popover when non-modal show() opens it. */
export function setHidePopoverElementHook(hook: (el: Element) => void): void {
  hidePopoverElementHook = hook;
}

/** True while the dialog was opened with showModal() and not closed since. */
export function isDialogModal(el: unknown): boolean {
  return el !== null && typeof el === "object" && modalDialogs.get(el) === true;
}

/** Returns the topmost currently connected open modal dialog, or null if none. */
export function getTopModalDialog(): Element | null {
  for (let i = openModalDialogs.length - 1; i >= 0; i--) {
    const dialog = openModalDialogs[i];
    if (dialog && dialog.isConnected && modalDialogs.get(dialog) === true) {
      return dialog;
    }
  }
  return null;
}

function isDialogElement(value: unknown): value is DialogElement {
  return (
    typeof value === "object" &&
    value !== null &&
    Reflect.get(value, "nodeType") === 1 &&
    Reflect.get(value, "localName") === "dialog"
  );
}

function destroyCloseWatcher(dialog: DialogElement): void {
  const state = stateOf(dialog);
  const watcher = state.closeWatcher;
  if (watcher === null) return;
  state.closeWatcher = null;
  watcher.destroy();
}

function attachCloseWatcher(dialog: DialogElement): void {
  destroyCloseWatcher(dialog);
  const watcher = new CloseWatcher();
  watcher.addEventListener("close", () => requestCloseOnDialog(dialog, undefined, null));
  stateOf(dialog).closeWatcher = watcher;
}

// Clears the modal flag, the light-dismiss registry and the close watcher. Direct open
// attribute removal runs this through attributeChangeSteps and fires no events.
function clearDialogState(dialog: DialogElement): void {
  modalDialogs.delete(dialog);
  const index = openModalDialogs.indexOf(dialog);
  if (index >= 0) openModalDialogs.splice(index, 1);
  destroyCloseWatcher(dialog);
  setDialogModalHook(dialog, false);
}

// The coalescing rule is the same as the popover one: rapid show()+close() fires a single
// queued ToggleEvent carrying the first transition's old state.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#queue-a-toggle-event
function queueDialogToggleEvent(
  dialog: DialogElement,
  oldState: ToggleState,
  source: Element | null,
): void {
  const state = stateOf(dialog);
  if (state.pendingToggleTask !== null) clearTimeout(state.pendingToggleTask);
  else state.pendingOldState = oldState;
  state.pendingSource = source;
  state.pendingToggleTask = setTimeout(() => {
    state.pendingToggleTask = null;
    const savedOldState = state.pendingOldState ?? "closed";
    const savedSource = state.pendingSource;
    state.pendingOldState = null;
    state.pendingSource = null;
    try {
      dispatchTrustedEvent(
        dialog,
        createToggleEvent("toggle", {
          cancelable: false,
          oldState: savedOldState,
          newState: dialog.open ? "open" : "closed",
          source: savedSource,
        }),
      );
    } catch {}
  }, 0);
}

// close() queues its event as a task, so listeners run after close() returns.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#dom-dialog-close
function queueCloseEvent(dialog: DialogElement): void {
  setTimeout(() => {
    try {
      dispatchTrustedEvent(dialog, new KsEvent("close", { bubbles: false, cancelable: false }));
    } catch {}
  }, 0);
}

function showDialog(
  dialog: DialogElement,
  isModal: boolean,
  source: Element | null,
  throwExceptions: boolean,
): void {
  if (dialog.open) {
    if (modalDialogs.get(dialog) === true) {
      if (isModal) return;
      if (throwExceptions) throw invalidState("The dialog is already open as a modal dialog.");
      return;
    }
    if (!isModal) return;
    if (throwExceptions) throw invalidState("The dialog is already open.");
    return;
  }
  if (isModal && !dialog.isConnected) {
    if (throwExceptions) throw invalidState("The dialog is not connected.");
    return;
  }
  if (isModal && popoverOpenQuery(dialog)) {
    if (throwExceptions) throw invalidState("The dialog is showing as a popover.");
    return;
  }
  const before = createToggleEvent("beforetoggle", {
    cancelable: true,
    oldState: "closed",
    newState: "open",
    source,
  });
  dispatchTrustedEvent(dialog, before);
  if (before.defaultPrevented) return;
  // A beforetoggle listener can open, disconnect, or (for showModal) turn the dialog into a
  // popover. A non-modal dialog.show() hides the element's own popover if beforetoggle showed it.
  if (dialog.open || (isModal && (!dialog.isConnected || popoverOpenQuery(dialog)))) return;
  if (isModal) hideAllPopoversHook();
  else if (popoverOpenQuery(dialog)) hidePopoverElementHook(dialog);
  modalDialogs.set(dialog, isModal);
  if (isModal) openModalDialogs.push(dialog);
  const state = stateOf(dialog);
  state.previouslyFocused = currentActiveElement();
  dialog.setAttribute("open", "");
  setDialogModalHook(dialog, isModal);
  if (isModal || closedByOf(dialog) !== "none") attachCloseWatcher(dialog);
  focusInsideDialog(dialog);
  queueDialogToggleEvent(dialog, "closed", source);
}

function closeDialog(
  dialog: DialogElement,
  returnValue: string | undefined,
  source: Element | null,
): void {
  if (!dialog.open) return;
  const before = createToggleEvent("beforetoggle", {
    cancelable: false,
    oldState: "open",
    newState: "closed",
    source,
  });
  dispatchTrustedEvent(dialog, before);
  if (!dialog.open) return;
  if (returnValue !== undefined) dialog.returnValue = returnValue;
  dialog.removeAttribute("open");
  clearDialogState(dialog);
  const focused = stateOf(dialog).previouslyFocused;
  if (focused !== null && focused.isConnected) {
    try {
      focused.focus();
    } catch {}
  }
  queueDialogToggleEvent(dialog, "open", source);
  queueCloseEvent(dialog);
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
  if (!isDialogElement(dialog)) return;
  showDialog(dialog, modal, source, false);
}

/** Runs the close command on a dialog target. */
export function closeDialogFromCommand(
  dialog: Element,
  returnValue: string | undefined,
  source: Element | null,
): void {
  if (!isDialogElement(dialog)) return;
  closeDialog(dialog, returnValue, source);
}

/** Runs the request-close command, Escape, or a close watcher's close on a dialog target. */
export function requestCloseDialog(
  dialog: Element,
  returnValue: string | undefined,
  source: Element | null,
): void {
  if (!isDialogElement(dialog)) return;
  requestCloseOnDialog(dialog, returnValue, source);
}

// closedby="any" makes a click outside a modal dialog (or on its backdrop) a close request.
// https://html.spec.whatwg.org/#dialog-light-dismiss
export function onDialogLightDismissClick(target: Element): void {
  const dialog = openModalDialogs[openModalDialogs.length - 1];
  if (!dialog) return;
  if (closedByOf(dialog) !== "any") return;
  if (target !== dialog && dialog.contains(target)) return;
  requestCloseOnDialog(dialog, undefined, null);
}

/** Drops the modal state and close watcher of dialogs a removal took out of the document. */
export function onNodeDisconnectedForDialog(node: NodeBase): void {
  if (openModalDialogs.length === 0) return;
  const removed: DialogElement[] = [];
  for (const dialog of openModalDialogs) {
    if (node === dialog || node.contains(dialog)) removed.push(dialog);
  }
  for (const dialog of removed) clearDialogState(dialog);
}

export function pruneDisconnectedDialogs(): void {
  if (openModalDialogs.length === 0) return;
  const removed: DialogElement[] = [];
  for (const dialog of openModalDialogs) {
    if (!dialog.isConnected) removed.push(dialog);
  }
  for (const dialog of removed) clearDialogState(dialog);
}

const dialogShow = function (this: DialogElement): void {
  showDialog(this, false, null, true);
};

const dialogShowModal = function (this: DialogElement): void {
  showDialog(this, true, null, true);
};

const dialogClose = function (this: DialogElement, returnValue?: string): void {
  closeDialog(this, returnValue, null);
};

const dialogRequestClose = function (this: DialogElement, returnValue?: string): void {
  requestCloseOnDialog(this, returnValue, null);
};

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
  show: { configurable: true, writable: true, value: dialogShow },
  showModal: { configurable: true, writable: true, value: dialogShowModal },
  close: { configurable: true, writable: true, value: dialogClose },
  requestClose: { configurable: true, writable: true, value: dialogRequestClose },
});

// Setting or removing the open attribute directly fires no events, but it must not leave a
// stale modal flag or close watcher behind. The lookup is live so the popover module's
// HTMLElement step still runs for a <dialog popover>.
HTMLDialogElement.prototype[attributeChangeSteps] = function (
  this: DialogElement,
  localName: string,
  value: string | null,
): void {
  HTMLElement.prototype[attributeChangeSteps].call(this, localName, value);
  if (localName === "open" && value === null) clearDialogState(this);
};
