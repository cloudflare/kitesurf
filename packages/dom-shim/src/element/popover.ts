// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the popover attribute: show/hide/toggle state, the auto/hint/manual stacks,
// beforetoggle/toggle events, invoker activation and light dismissal.

import { MAX_NODE_ANCESTOR_HOPS } from "../constants.js";
import { dispatchTrustedEvent } from "../events/dispatch.js";
import type { NodeBase } from "../node-base.js";
import { registerDocumentResetHook } from "../state.js";
import { isDialogModal, popoverHooks } from "./dialog.js";
import { attributeChangeSteps, Element } from "./element.js";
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

type PopoverType = "auto" | "manual" | "hint";

// hiding is set while the hide algorithm runs, so a beforetoggle listener cannot nest a second one.
type PopoverState = ToggleQueue &
  CloseWatcherSlot & {
    visibility: "hidden" | "showing";
    typeWhenShown: PopoverType;
    previouslyFocused: Element | null;
    hiding: boolean;
  };

type HidePopoverOptions = {
  focusPreviousElement?: boolean;
  fireEvents?: boolean;
  throwExceptions?: boolean;
  source?: Element | null;
};

type ShowPopoverOptions = {
  source?: Element | null;
  throwExceptions?: boolean;
};

const popoverStates = new WeakMap<object, PopoverState>();

// Open auto popovers, bottom first; the topmost one is last.
const autoPopoverStack: Element[] = [];

// At most one hint popover shows at a time.
let openHintPopover: Element | null = null;

const openManualPopovers = new Set<Element>();

// Reentrancy guards: show/hide during another show/hide throws InvalidStateError (§6.12).
let hidingPopoversDepth = 0;
let showingPopoversDepth = 0;

registerDocumentResetHook(() => {
  autoPopoverStack.length = 0;
  openHintPopover = null;
  openManualPopovers.clear();
  hidingPopoversDepth = 0;
  showingPopoversDepth = 0;
});

function stateOf(el: object): PopoverState {
  let state = popoverStates.get(el);
  if (state === undefined) {
    state = {
      visibility: "hidden",
      typeWhenShown: "auto",
      previouslyFocused: null,
      pendingToggleTask: null,
      pendingOldState: null,
      pendingSource: null,
      closeWatcher: null,
      hiding: false,
    };
    popoverStates.set(el, state);
  }
  return state;
}

// A missing attribute is not a popover; the empty and unknown values both mean auto/manual.
function popoverTypeOf(el: Element): PopoverType | null {
  const raw = el.getAttribute("popover")?.toLowerCase();
  if (raw === undefined) return null;
  if (raw === "" || raw === "auto") return "auto";
  if (raw === "hint") return "hint";
  return "manual";
}

/** True while the element is showing as a popover. */
export function isPopoverOpen(el: Element): boolean {
  return popoverStates.get(el)?.visibility === "showing";
}

function readProperty(obj: object, name: string): unknown {
  try {
    return Reflect.get(obj, name);
  } catch {
    // A page-defined getter can throw.
    return undefined;
  }
}

function popoverTargetOf(invoker: Element): Element | null {
  const target = readProperty(invoker, "popoverTargetElement");
  return target instanceof Element ? target : null;
}

function fail(throwExceptions: boolean, name: string, message: string): false {
  if (throwExceptions) throw new DOMException(message, name);
  return false;
}

function checkPopoverValidity(
  el: Element,
  expectedToBeShowing: boolean,
  throwExceptions: boolean,
): boolean {
  if (popoverTypeOf(el) === null) {
    return fail(
      throwExceptions,
      "NotSupportedError",
      "The element does not have a popover attribute.",
    );
  }
  if (expectedToBeShowing !== isPopoverOpen(el)) return false;
  if (expectedToBeShowing) return true;
  if (!el.isConnected) {
    return fail(throwExceptions, "InvalidStateError", "The element is not connected.");
  }
  if (isDialogModal(el)) {
    return fail(throwExceptions, "InvalidStateError", "The element is a modal dialog.");
  }
  return true;
}

function parentOrShadowHost(el: Element): Element | null {
  const parent = el.parentElement;
  if (parent !== null) return parent;
  const host: unknown = Reflect.get(el.getRootNode(), "host");
  return host instanceof Element ? host : null;
}

// Visits each start's ancestor chain across shadow boundaries. The visited set and hop cap keep
// a circular popovertarget graph from looping.
function topmostAncestor(
  starts: Element[],
  extra?: (el: Element, consider: (c: Element) => void) => void,
): Element | null {
  const best: { el: Element | null; index: number } = { el: null, index: -1 };
  const consider = (candidate: Element): void => {
    const index = autoPopoverStack.indexOf(candidate);
    if (index > best.index) {
      best.index = index;
      best.el = candidate;
    }
  };
  for (const start of starts) {
    const seen = new Set<Element>();
    let current: Element | null = start;
    for (let hops = 0; current !== null && hops < MAX_NODE_ANCESTOR_HOPS; hops++) {
      if (seen.has(current)) break;
      seen.add(current);
      consider(current);
      extra?.(current, consider);
      current = parentOrShadowHost(current);
    }
  }
  return best.el;
}

function topmostPopoverAncestor(el: Element, invoker: Element | null): Element | null {
  return topmostAncestor(invoker === null ? [el] : [el, invoker]);
}

function hideAutoPopoversAbove(ancestor: Element | null, fireEvents: boolean): void {
  for (let guard = 0; autoPopoverStack.length > 0 && guard < MAX_NODE_ANCESTOR_HOPS; guard++) {
    const top = autoPopoverStack[autoPopoverStack.length - 1];
    if (!top || top === ancestor) return;
    hidePopoverInternal(top, { fireEvents });
  }
}

function focusAutofocusDescendant(el: Element): void {
  try {
    el.querySelector("[autofocus]")?.focus();
  } catch {
    // Page code can replace querySelector or focus().
  }
}

function showPopoverInternal(el: Element, options: ShowPopoverOptions = {}): boolean {
  const { source = null, throwExceptions = false } = options;
  if (hidingPopoversDepth > 0 || showingPopoversDepth > 0) {
    return fail(
      throwExceptions,
      "InvalidStateError",
      "Cannot show a popover while showing or hiding another popover.",
    );
  }
  if (!checkPopoverValidity(el, false, throwExceptions)) return false;
  const type = popoverTypeOf(el) ?? "auto";
  const before = createToggleEvent("beforetoggle", "closed", "open", source, true);
  showingPopoversDepth++;
  try {
    dispatchTrustedEvent(el, before);
  } finally {
    showingPopoversDepth--;
  }
  if (before.defaultPrevented) return false;
  // A beforetoggle listener can disconnect the element, drop its popover attribute, or show it.
  if (!checkPopoverValidity(el, false, false)) return false;
  const ancestor = topmostPopoverAncestor(el, source);
  if (type !== "manual" && openHintPopover !== null) hidePopoverInternal(openHintPopover);
  if (type === "auto" || (type === "hint" && ancestor !== null)) {
    hideAutoPopoversAbove(ancestor, true);
  }
  if (type !== "manual") {
    // A closing beforetoggle listener can change the element's type; the spec throws rather than
    // show a different type.
    if (popoverTypeOf(el) !== type) {
      return fail(
        throwExceptions,
        "InvalidStateError",
        "The element's popover attribute changed while it was being shown.",
      );
    }
    if (!checkPopoverValidity(el, false, false)) return false;
  }
  if (type === "auto") autoPopoverStack.push(el);
  else if (type === "hint") openHintPopover = el;
  else openManualPopovers.add(el);
  const state = stateOf(el);
  state.visibility = "showing";
  state.typeWhenShown = type;
  state.previouslyFocused = currentActiveElement();
  if (type !== "manual") {
    attachCloseWatcher(state, () => hidePopoverInternal(el, { focusPreviousElement: true }));
  }
  focusAutofocusDescendant(el);
  queueToggleEvent(el, state, "closed", source, () => isPopoverOpen(el));
  return true;
}

// The body of the hide algorithm, after validity; cleanup calls it even when the attribute is gone.
function hideShowingPopover(
  el: Element,
  focusPreviousElement: boolean,
  fireEvents: boolean,
  source: Element | null,
): void {
  const state = stateOf(el);
  if (state.hiding) return;
  state.hiding = true;
  try {
    // Hiding an auto popover also hides every popover nested above it.
    if (state.typeWhenShown === "auto") hideAutoPopoversAbove(el, fireEvents);
    if (fireEvents) {
      const before = createToggleEvent("beforetoggle", "open", "closed", source, false);
      // The element is still showing as a popover during this event, and it cannot be canceled.
      hidingPopoversDepth++;
      try {
        dispatchTrustedEvent(el, before);
      } finally {
        hidingPopoversDepth--;
      }
      if (!isPopoverOpen(el)) return;
    }
    state.visibility = "hidden";
    const stackIndex = autoPopoverStack.indexOf(el);
    if (stackIndex >= 0) autoPopoverStack.splice(stackIndex, 1);
    if (openHintPopover === el) openHintPopover = null;
    openManualPopovers.delete(el);
    destroyCloseWatcher(state);
    if (fireEvents) queueToggleEvent(el, state, "open", source, () => isPopoverOpen(el));
    const previous = state.previouslyFocused;
    const active = currentActiveElement();
    if (
      focusPreviousElement &&
      previous !== null &&
      active !== null &&
      active !== el &&
      el.contains(active)
    ) {
      restoreFocus(previous);
    }
  } finally {
    state.hiding = false;
  }
}

function hidePopoverInternal(el: Element, options: HidePopoverOptions = {}): boolean {
  const {
    focusPreviousElement = false,
    fireEvents = true,
    throwExceptions = false,
    source = null,
  } = options;
  if (!checkPopoverValidity(el, true, throwExceptions)) return false;
  hideShowingPopover(el, focusPreviousElement, fireEvents, source);
  return true;
}

function typeError(operation: string, message: string): TypeError {
  return new TypeError(`Failed to execute '${operation}' on 'HTMLElement': ${message}`);
}

// WebIDL dictionary conversion: a primitive is not a dictionary and throws.
function readOptions(options: unknown, operation: string, typeName: string): object | null {
  if (options == null) return null;
  if (typeof options === "object" || typeof options === "function") return options;
  throw typeError(operation, `The provided value is not of type '${typeName}'.`);
}

function readSource(options: object | null, operation: string): Element | null {
  if (options === null) return null;
  const raw: unknown = Reflect.get(options, "source");
  if (raw === undefined) return null;
  if (raw instanceof HTMLElement) return raw;
  throw typeError(
    operation,
    "Failed to read the 'source' property from 'ShowPopoverOptions': The provided value is not of type 'HTMLElement'.",
  );
}

const showPopoverMethod = function (this: HTMLElement, options?: unknown): void {
  const dict = readOptions(options, "showPopover", "ShowPopoverOptions");
  showPopoverInternal(this, {
    source: readSource(dict, "showPopover"),
    throwExceptions: true,
  });
};

const hidePopoverMethod = function (this: HTMLElement): void {
  hidePopoverInternal(this, { focusPreviousElement: true, throwExceptions: true });
};

const togglePopoverMethod = function (this: HTMLElement, options?: unknown): boolean {
  let force: boolean | undefined;
  let source: Element | null = null;
  if (
    options !== null &&
    options !== undefined &&
    typeof options !== "object" &&
    typeof options !== "function"
  ) {
    force = Boolean(options);
  } else {
    const dict = readOptions(options, "togglePopover", "TogglePopoverOptions");
    if (dict !== null) {
      const rawForce: unknown = Reflect.get(dict, "force");
      force = rawForce === undefined ? undefined : Boolean(rawForce);
      source = readSource(dict, "togglePopover");
    }
  }
  if (popoverTypeOf(this) === null) {
    throw new DOMException("The element does not have a popover attribute.", "NotSupportedError");
  }
  const open = isPopoverOpen(this);
  if ((force === true && open) || (force === false && !open)) return open;
  if (force === true || !open) showPopoverInternal(this, { source, throwExceptions: true });
  else hidePopoverInternal(this, { focusPreviousElement: true, throwExceptions: true, source });
  return isPopoverOpen(this);
};

HTMLElement.prototype.showPopover = showPopoverMethod;
HTMLElement.prototype.hidePopover = hidePopoverMethod;
HTMLElement.prototype.togglePopover = togglePopoverMethod;

/** Runs an invoker's popovertarget action (popovertarget / popovertargetaction). */
export function invokePopoverTarget(invoker: Element): void {
  const target = popoverTargetOf(invoker);
  if (target === null) return;
  const action = readProperty(invoker, "popoverTargetAction");
  const open = isPopoverOpen(target);
  if (action === "hide" || (action === "toggle" && open)) {
    hidePopoverInternal(target, { source: invoker });
  } else if (action === "show" || !open) {
    showPopoverInternal(target, { source: invoker });
  }
}

// The click counts as inside the popover it invokes, so clicking an invoker after its popover
// opened neither hides it nor the stack below it.
function popoverAncestorOfClick(target: Element): Element | null {
  return topmostAncestor([target], (current, consider) => {
    const invoked = popoverTargetOf(current);
    if (invoked !== null) consider(invoked);
    const commandTarget = readProperty(current, "commandForElement");
    if (commandTarget instanceof Element) consider(commandTarget);
  });
}

// A click outside every open auto popover light-dismisses the stack; a click inside one
// closes only what was opened above it. A hint popover closes when the click misses it.
export function popoverLightDismissOnClick(target: Element): void {
  if (openHintPopover !== null && !openHintPopover.contains(target)) {
    hidePopoverInternal(openHintPopover);
  }
  hideAutoPopoversAbove(popoverAncestorOfClick(target), true);
}

/** Hides a popover whose popover attribute changed or was removed while showing. */
export function onPopoverAttributeChanged(el: Element): void {
  const state = popoverStates.get(el);
  if (state === undefined || state.visibility !== "showing") return;
  // A value that still maps to the shown type (manual to "invalid", say) keeps it open.
  if (popoverTypeOf(el) === state.typeWhenShown) return;
  hideShowingPopover(el, false, true, null);
}

function hideMatchingPopovers(matches: (el: Element) => boolean): void {
  const open: Element[] = [...autoPopoverStack, ...openManualPopovers];
  if (openHintPopover !== null) open.push(openHintPopover);
  clearMatching(open, matches, (el) => hideShowingPopover(el, false, false, null));
}

/** Hides the open popovers a removal took out of the document, without events. */
export function onNodeDisconnectedForPopover(node: NodeBase): void {
  hideMatchingPopovers((el) => node === el || node.contains(el));
}

export function pruneDisconnectedPopovers(): void {
  hideMatchingPopovers((el) => !el.isConnected);
}

Object.assign(popoverHooks, {
  openQuery: isPopoverOpen,
  hideAll: () => {
    if (openHintPopover !== null) hidePopoverInternal(openHintPopover);
    hideAutoPopoversAbove(null, true);
  },
  hideElement: (el: Element) => hidePopoverInternal(el),
});

// Changing or removing the popover attribute while showing hides the element. The lookup is
// live so a later HTMLElement step (installed after this module) still runs.
const baseAttributeChangeSteps = Element.prototype[attributeChangeSteps];
HTMLElement.prototype[attributeChangeSteps] = function (
  this: HTMLElement,
  localName: string,
  value: string | null,
): void {
  baseAttributeChangeSteps.call(this, localName, value);
  if (localName === "popover") onPopoverAttributeChanged(this);
};
