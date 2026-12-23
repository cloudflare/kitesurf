// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the popover attribute: show/hide/toggle state, the auto/hint/manual stacks,
// beforetoggle/toggle events, invoker activation and light dismissal.
// https://html.spec.whatwg.org/multipage/popover.html

import { CloseWatcher } from "../close-watcher.js";
import { MAX_NODE_ANCESTOR_HOPS } from "../constants.js";
import { dispatchTrustedEvent } from "../events/dispatch.js";
import type { NodeBase } from "../node-base.js";
import { documentImpl, dom, registerDocumentResetHook } from "../state.js";
import {
  createToggleEvent,
  isDialogModal,
  setHideAllPopoversHook,
  setHidePopoverElementHook,
  setPopoverOpenQuery,
} from "./dialog.js";
import { attributeChangeSteps, Element } from "./element.js";
import { HTMLElement } from "./html-element.js";

type PopoverVisibility = "hidden" | "showing";
type PopoverType = "auto" | "manual" | "hint";
type ToggleState = "open" | "closed";
type PopoverAction = "toggle" | "show" | "hide";

interface PopoverState {
  visibility: PopoverVisibility;
  typeWhenShown: PopoverType;
  invoker: Element | null;
  previouslyFocused: Element | null;
  pendingToggleTask: ReturnType<typeof setTimeout> | null;
  pendingOldState: ToggleState | null;
  pendingSource: Element | null;
  closeWatcher: CloseWatcher | null;
  // Set while the hide algorithm runs, so a beforetoggle listener cannot nest a second one.
  hiding: boolean;
}

const popoverStates = new WeakMap<object, PopoverState>();
// Open auto popovers, bottom first; the topmost one is last. Bounded by the open popovers.
const autoPopoverStack: Element[] = [];
// At most one hint popover shows at a time.
let openHintPopover: Element | null = null;
const openManualPopovers = new Set<Element>();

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
      invoker: null,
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
// https://html.spec.whatwg.org/#attr-popover
function popoverTypeOf(el: Element): PopoverType | null {
  const raw = el.getAttribute("popover");
  if (raw === null) return null;
  const value = raw.toLowerCase();
  if (value === "" || value === "auto") return "auto";
  if (value === "hint") return "hint";
  return "manual";
}

/** True while the element is showing as a popover. */
export function isPopoverOpen(el: Element): boolean {
  return popoverStates.get(el)?.visibility === "showing";
}

function currentActiveElement(): Element | null {
  const doc = documentImpl;
  return doc === null ? null : doc.activeElement;
}

function popoverTargetOf(invoker: Element): Element | null {
  let target: unknown;
  try {
    target = Reflect.get(invoker, "popoverTargetElement");
  } catch {
    return null;
  }
  return target instanceof Element ? target : null;
}

function popoverActionOf(invoker: Element): PopoverAction {
  let action: unknown;
  try {
    action = Reflect.get(invoker, "popoverTargetAction");
  } catch {
    return "toggle";
  }
  return action === "show" || action === "hide" ? action : "toggle";
}

// The wasm handle gains these when the selector engine and UA stylesheet learn the state.
function setPopoverOpenHook(el: Element, open: boolean): void {
  const handle: unknown = dom;
  if (handle === null || handle === undefined) return;
  const hook: unknown = Reflect.get(handle, "setPopoverOpen");
  if (typeof hook !== "function") return;
  try {
    Reflect.apply(hook, handle, [el._id, open]);
  } catch {}
}

// https://html.spec.whatwg.org/multipage/popover.html#check-popover-validity
function checkPopoverValidity(
  el: Element,
  expectedToBeShowing: boolean,
  throwExceptions: boolean,
): boolean {
  if (popoverTypeOf(el) === null) {
    if (throwExceptions) {
      throw new DOMException("The element does not have a popover attribute.", "NotSupportedError");
    }
    return false;
  }
  if (expectedToBeShowing !== isPopoverOpen(el)) return false;
  if (expectedToBeShowing) return true;
  if (!el.isConnected) {
    if (throwExceptions) {
      throw new DOMException("The element is not connected.", "InvalidStateError");
    }
    return false;
  }
  if (isDialogModal(el)) {
    if (throwExceptions) {
      throw new DOMException("The element is a modal dialog.", "InvalidStateError");
    }
    return false;
  }
  return true;
}

// The coalescing rule: the first transition's old state survives, the source is the latest,
// and the new state is read from the element when the task runs.
// https://html.spec.whatwg.org/multipage/popover.html#queue-a-toggle-event
function queuePopoverToggleEvent(el: Element, oldState: ToggleState, source: Element | null): void {
  const state = stateOf(el);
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
        el,
        createToggleEvent("toggle", {
          cancelable: false,
          oldState: savedOldState,
          newState: isPopoverOpen(el) ? "open" : "closed",
          source: savedSource,
        }),
      );
    } catch {}
  }, 0);
}

function parentOrShadowHost(el: Element): Element | null {
  const parent = el.parentElement;
  if (parent !== null) return parent;
  const root = el.getRootNode();
  const host: unknown = Reflect.get(root, "host");
  return host instanceof Element ? host : null;
}

// Visits el and its ancestor chain, crossing shadow boundaries. The visited set and the hop
// cap keep a circular popovertarget graph from looping.
function walkAncestorsInclusive(start: Element, visit: (el: Element) => void): void {
  const seen = new Set<Element>();
  let current: Element | null = start;
  let hops = 0;
  while (current !== null && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (seen.has(current)) return;
    seen.add(current);
    visit(current);
    current = parentOrShadowHost(current);
  }
}

// The open auto popover closest to the top of the stack among the ancestors of the new
// popover and of its invoker. null means no open auto popover encloses either.
// https://html.spec.whatwg.org/multipage/popover.html#find-the-topmost-popover-ancestor
function topmostPopoverAncestor(el: Element, invoker: Element | null): Element | null {
  let best: Element | null = null;
  let bestIndex = -1;
  const visit = (candidate: Element): void => {
    const index = autoPopoverStack.indexOf(candidate);
    if (index > bestIndex) {
      bestIndex = index;
      best = candidate;
    }
  };
  walkAncestorsInclusive(el, visit);
  if (invoker !== null) walkAncestorsInclusive(invoker, visit);
  return best;
}

function hideAutoPopoversAbove(ancestor: Element | null, fireEvents: boolean): void {
  let guard = 0;
  while (autoPopoverStack.length > 0 && guard++ < MAX_NODE_ANCESTOR_HOPS) {
    const top = autoPopoverStack[autoPopoverStack.length - 1];
    if (!top || top === ancestor) return;
    hidePopoverInternal(top, false, fireEvents, false, null);
  }
}

function destroyCloseWatcher(el: Element, state: PopoverState): void {
  const watcher = state.closeWatcher;
  if (watcher === null) return;
  state.closeWatcher = null;
  watcher.destroy();
}

function attachCloseWatcher(el: Element, state: PopoverState): void {
  destroyCloseWatcher(el, state);
  const watcher = new CloseWatcher();
  watcher.addEventListener("close", () => hidePopoverInternal(el, true, true, false, null));
  state.closeWatcher = watcher;
}

function focusAutofocusDescendant(el: Element): void {
  try {
    const target = el.querySelector("[autofocus]");
    if (target !== null) target.focus();
  } catch {}
}

function restorePreviousFocus(el: Element, state: PopoverState): void {
  const previous = state.previouslyFocused;
  if (previous === null || !previous.isConnected) return;
  const active = currentActiveElement();
  if (active === null || active === el || !el.contains(active)) return;
  try {
    previous.focus();
  } catch {}
}

// Document-level reentrancy guards: calling showPopover() while another popover is being shown
// or hidden throws InvalidStateError per WHATWG HTML §6.12.
let hidingPopoversDepth = 0;
let showingPopoversDepth = 0;

function showPopoverInternal(
  el: Element,
  source: Element | null,
  throwExceptions: boolean,
): boolean {
  if (hidingPopoversDepth > 0 || showingPopoversDepth > 0) {
    if (throwExceptions) {
      throw new DOMException(
        "Cannot show a popover while showing or hiding another popover.",
        "InvalidStateError",
      );
    }
    return false;
  }
  if (!checkPopoverValidity(el, false, throwExceptions)) return false;
  const type = popoverTypeOf(el) ?? "auto";
  const before = createToggleEvent("beforetoggle", {
    cancelable: true,
    oldState: "closed",
    newState: "open",
    source,
  });
  showingPopoversDepth++;
  try {
    dispatchTrustedEvent(el, before);
  } finally {
    showingPopoversDepth--;
  }
  if (before.defaultPrevented) return false;
  // A beforetoggle listener can disconnect the element, drop its popover attribute, or show
  // it reentrantly.
  if (!checkPopoverValidity(el, false, false)) return false;
  const ancestor = topmostPopoverAncestor(el, source);
  if (type === "auto") {
    if (openHintPopover !== null) {
      hidePopoverInternal(openHintPopover, false, true, false, null);
    }
    hideAutoPopoversAbove(ancestor, true);
  } else if (type === "hint") {
    if (openHintPopover !== null) {
      hidePopoverInternal(openHintPopover, false, true, false, null);
    }
    if (ancestor !== null) hideAutoPopoversAbove(ancestor, true);
  }
  if (type !== "manual") {
    // A closing beforetoggle listener can change the element's type; the spec makes that an
    // InvalidStateError rather than a silently different popover.
    const currentType = popoverTypeOf(el);
    if (currentType !== type) {
      if (throwExceptions) {
        throw new DOMException(
          "The element's popover attribute changed while it was being shown.",
          "InvalidStateError",
        );
      }
      return false;
    }
    if (!checkPopoverValidity(el, false, false)) return false;
  }
  if (type === "auto") autoPopoverStack.push(el);
  else if (type === "hint") openHintPopover = el;
  else openManualPopovers.add(el);
  const state = stateOf(el);
  state.visibility = "showing";
  state.typeWhenShown = type;
  state.invoker = source;
  state.previouslyFocused = currentActiveElement();
  setPopoverOpenHook(el, true);
  if (type !== "manual") attachCloseWatcher(el, state);
  focusAutofocusDescendant(el);
  queuePopoverToggleEvent(el, "closed", source);
  return true;
}

// The body of the hide algorithm, after validity. Attribute-change and disconnect cleanup
// call it even when the popover attribute is already gone.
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
      const before = createToggleEvent("beforetoggle", {
        cancelable: false,
        oldState: "open",
        newState: "closed",
        source,
      });
      // The element is still :popover-open during this event, and it cannot be canceled.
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
    destroyCloseWatcher(el, state);
    state.invoker = null;
    setPopoverOpenHook(el, false);
    if (fireEvents) queuePopoverToggleEvent(el, "open", source);
    if (focusPreviousElement) restorePreviousFocus(el, state);
  } finally {
    state.hiding = false;
  }
}

function hidePopoverInternal(
  el: Element,
  focusPreviousElement: boolean,
  fireEvents: boolean,
  throwExceptions: boolean,
  source: Element | null,
): boolean {
  if (!checkPopoverValidity(el, true, throwExceptions)) return false;
  hideShowingPopover(el, focusPreviousElement, fireEvents, source);
  return true;
}

// WebIDL dictionary conversion: a primitive is not a dictionary and throws.
function sourceFromOptions(options: unknown, operation: string): Element | null {
  if (options === undefined || options === null) return null;
  if (typeof options !== "object" && typeof options !== "function") {
    throw new TypeError(
      `Failed to execute '${operation}' on 'HTMLElement': The provided value is not of type ` +
        "'ShowPopoverOptions'.",
    );
  }
  const raw: unknown = Reflect.get(options, "source");
  if (raw === undefined || raw === null) return null;
  if (raw instanceof HTMLElement) return raw;
  throw new TypeError(
    `Failed to execute '${operation}' on 'HTMLElement': Failed to read the 'source' property ` +
      "from 'ShowPopoverOptions': The provided value is not of type 'HTMLElement'.",
  );
}

const showPopoverMethod = function (this: HTMLElement, options?: unknown): void {
  showPopoverInternal(this, sourceFromOptions(options, "showPopover"), true);
};

const hidePopoverMethod = function (this: HTMLElement): void {
  hidePopoverInternal(this, true, true, true, null);
};

const togglePopoverMethod = function (this: HTMLElement, options?: unknown): boolean {
  let force: boolean | undefined;
  let source: Element | null = null;
  if (typeof options === "boolean") {
    force = options;
  } else if (options !== undefined && options !== null) {
    if (typeof options !== "object" && typeof options !== "function") {
      throw new TypeError(
        "Failed to execute 'togglePopover' on 'HTMLElement': The provided value is not of type " +
          "'TogglePopoverOptions'.",
      );
    }
    const rawForce: unknown = Reflect.get(options, "force");
    force = rawForce === undefined ? undefined : Boolean(rawForce);
    source = sourceFromOptions(options, "togglePopover");
  }
  if (popoverTypeOf(this) === null) {
    throw new DOMException("The element does not have a popover attribute.", "NotSupportedError");
  }
  if (force === true) {
    if (isPopoverOpen(this)) return true;
    showPopoverInternal(this, source, true);
    return isPopoverOpen(this);
  }
  if (force === false) {
    if (!isPopoverOpen(this)) return false;
    hidePopoverInternal(this, true, true, true, source);
    return isPopoverOpen(this);
  }
  if (isPopoverOpen(this)) hidePopoverInternal(this, true, true, true, source);
  else showPopoverInternal(this, source, true);
  return isPopoverOpen(this);
};

HTMLElement.prototype.showPopover = showPopoverMethod;
HTMLElement.prototype.hidePopover = hidePopoverMethod;
HTMLElement.prototype.togglePopover = togglePopoverMethod;

/** Runs an invoker's popovertarget action (popovertarget / popovertargetaction). */
export function invokePopoverTarget(invoker: Element): void {
  const target = popoverTargetOf(invoker);
  if (target === null) return;
  const action = popoverActionOf(invoker);
  if (action === "show") {
    showPopoverInternal(target, invoker, false);
    return;
  }
  if (action === "hide") {
    hidePopoverInternal(target, false, true, false, invoker);
    return;
  }
  if (isPopoverOpen(target)) hidePopoverInternal(target, false, true, false, invoker);
  else showPopoverInternal(target, invoker, false);
}

// The click counts as inside the popover it invokes, so clicking an invoker after its popover
// opened neither hides it nor the stack below it.
// https://html.spec.whatwg.org/multipage/popover.html#light-dismiss
function popoverAncestorOfClick(target: Element): Element | null {
  let best: Element | null = null;
  let bestIndex = -1;
  const consider = (candidate: Element): void => {
    const index = autoPopoverStack.indexOf(candidate);
    if (index > bestIndex) {
      bestIndex = index;
      best = candidate;
    }
  };
  const seen = new Set<Element>();
  let current: Element | null = target;
  let hops = 0;
  while (current !== null && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (seen.has(current)) return best;
    seen.add(current);
    consider(current);
    const invoked = popoverTargetOf(current);
    if (invoked !== null) consider(invoked);
    try {
      const commandTarget: unknown = Reflect.get(current, "commandForElement");
      if (commandTarget instanceof Element) consider(commandTarget);
    } catch {}
    current = parentOrShadowHost(current);
  }
  return best;
}

// A click outside every open auto popover light-dismisses the stack; a click inside one
// closes only what was opened above it. A hint popover closes when the click misses it.
// https://html.spec.whatwg.org/multipage/popover.html#light-dismiss
export function popoverLightDismissOnClick(target: Element): void {
  if (openHintPopover !== null && !openHintPopover.contains(target)) {
    hidePopoverInternal(openHintPopover, false, true, false, null);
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

/** Hides the open popovers a removal took out of the document, without events. */
export function onNodeDisconnectedForPopover(node: NodeBase): void {
  if (autoPopoverStack.length === 0 && openHintPopover === null && openManualPopovers.size === 0) {
    return;
  }
  const removed: Element[] = [];
  for (const popover of autoPopoverStack) {
    if (node === popover || node.contains(popover)) removed.push(popover);
  }
  if (openHintPopover !== null && (node === openHintPopover || node.contains(openHintPopover))) {
    removed.push(openHintPopover);
  }
  for (const popover of openManualPopovers) {
    if (node === popover || node.contains(popover)) removed.push(popover);
  }
  for (const popover of removed) hideShowingPopover(popover, false, false, null);
}

export function pruneDisconnectedPopovers(): void {
  if (autoPopoverStack.length === 0 && openHintPopover === null && openManualPopovers.size === 0) {
    return;
  }
  const removed: Element[] = [];
  for (const popover of autoPopoverStack) {
    if (!popover.isConnected) removed.push(popover);
  }
  if (openHintPopover !== null && !openHintPopover.isConnected) {
    removed.push(openHintPopover);
  }
  for (const popover of openManualPopovers) {
    if (!popover.isConnected) removed.push(popover);
  }
  for (const popover of removed) hideShowingPopover(popover, false, false, null);
}

setPopoverOpenQuery(isPopoverOpen);
setHideAllPopoversHook(() => {
  if (openHintPopover !== null) {
    hidePopoverInternal(openHintPopover, false, true, false, null);
  }
  hideAutoPopoversAbove(null, true);
});
setHidePopoverElementHook((el) => {
  hidePopoverInternal(el, false, true, false, null);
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
