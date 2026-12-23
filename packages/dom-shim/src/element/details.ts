// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements <details> open-state toggle events, the mutually exclusive name groups, and the
// <summary> activation that toggles its details.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#the-details-element

import { ELEMENT_NODE, MAX_NODE_ANCESTOR_HOPS } from "../constants.js";
import { dispatchTrustedEvent } from "../events/dispatch.js";
import type { NodeBase } from "../node-base.js";
import { createToggleEvent } from "./dialog.js";
import { attributeChangeSteps, Element } from "./element.js";
import { HTMLDetailsElement } from "./html-classes.js";
import { HTMLElement } from "./html-element.js";
import { htmlTagOf } from "./html-tag.js";

type ToggleState = "open" | "closed";

interface DetailsState {
  pendingTask: ReturnType<typeof setTimeout> | null;
  pendingOldState: ToggleState | null;
  // The open state the last observed change left behind.
  wasOpen: boolean;
  // False until the first observation knows which state the element started in.
  initialized: boolean;
}

const detailsStates = new WeakMap<object, DetailsState>();

// HTML §3.2.5.2.6 interactive content, the subset that keeps a click inside a <summary> from
// toggling its <details>.
const INTERACTIVE_TAGS: ReadonlySet<string> = new Set([
  "button",
  "details",
  "embed",
  "iframe",
  "label",
  "select",
  "textarea",
]);

function stateOf(el: Element): DetailsState {
  let state = detailsStates.get(el);
  if (state === undefined) {
    state = { pendingTask: null, pendingOldState: null, wasOpen: false, initialized: false };
    detailsStates.set(el, state);
  }
  return state;
}

function detailsElementOf(value: unknown): Element | null {
  if (htmlTagOf(value) !== "details") return null;
  return value instanceof Element ? value : null;
}

function isInteractiveContent(el: Element): boolean {
  const tag = htmlTagOf(el) ?? String(el.localName || "").toLowerCase();
  if (INTERACTIVE_TAGS.has(tag)) return true;
  if (tag === "a" || tag === "area") return el.hasAttribute("href");
  if (tag === "input") return (el.getAttribute("type") ?? "").toLowerCase() !== "hidden";
  if (tag === "img") return el.hasAttribute("usemap");
  if (tag === "audio" || tag === "video") return el.hasAttribute("controls");
  return false;
}

function firstSummaryChild(details: Element): Element | null {
  const kids = details.childNodes;
  for (let i = 0; i < kids.length; i++) {
    const child = kids[i];
    if (!child || child.nodeType !== ELEMENT_NODE) continue;
    if (htmlTagOf(child) !== "summary") continue;
    return child instanceof Element ? child : null;
  }
  return null;
}

// The coalescing rule: the first transition's old state survives, and the new state is read
// from the element when the task runs. details.open = true; details.open = false therefore
// fires one event with oldState "closed" and newState "closed".
// https://html.spec.whatwg.org/multipage/interactive-elements.html#queue-a-toggle-event
function queueDetailsToggleEvent(details: Element, oldState: ToggleState): void {
  const state = stateOf(details);
  if (state.pendingTask !== null) clearTimeout(state.pendingTask);
  else state.pendingOldState = oldState;
  state.pendingTask = setTimeout(() => {
    state.pendingTask = null;
    const savedOldState = state.pendingOldState ?? "closed";
    state.pendingOldState = null;
    try {
      dispatchTrustedEvent(
        details,
        createToggleEvent("toggle", {
          cancelable: false,
          oldState: savedOldState,
          newState: details.hasAttribute("open") ? "open" : "closed",
          source: null,
        }),
      );
    } catch {}
  }, 0);
}

// Every other open <details> with the same name in the same tree root. The scope is the root
// node, so a shadow root and the document never mix.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#the-details-name-group
function otherOpenNamedDetails(details: Element, name: string): Element[] {
  if (name === "") return [];
  const root = details.getRootNode();
  const query: unknown = Reflect.get(root, "querySelectorAll");
  if (typeof query !== "function") return [];
  let candidates: unknown;
  try {
    candidates = Reflect.apply(query, root, ["details[name]"]);
  } catch {
    return [];
  }
  const holder = Object(candidates);
  const length: unknown = Reflect.get(holder, "length");
  if (typeof length !== "number") return [];
  const open: Element[] = [];
  for (let i = 0; i < length; i++) {
    const other: unknown = Reflect.get(holder, i);
    if (!(other instanceof Element) || other === details) continue;
    if (other.getAttribute("name") !== name) continue;
    if (other.hasAttribute("open")) open.push(other);
  }
  return open;
}

/** Records the open state an inserted <details> starts in and applies the name group. */
export function onDetailsInserted(node: NodeBase): void {
  const details = detailsElementOf(node);
  if (details === null) return;
  const state = stateOf(details);
  state.wasOpen = details.hasAttribute("open");
  state.initialized = true;
  if (!state.wasOpen) return;
  // An element joining a group that already has an open member starts closed.
  const name = details.getAttribute("name") ?? "";
  if (otherOpenNamedDetails(details, name).length > 0) details.removeAttribute("open");
}

/**
 * Toggles the details of the first summary child the click landed in. A click on interactive
 * content inside the summary keeps its own activation and does not toggle.
 */
export function activateSummaryIfNeeded(el: Element): void {
  let summary: Element | null = null;
  let current: Element | null = el;
  let hops = 0;
  while (current !== null && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (htmlTagOf(current) === "summary") {
      summary = current;
      break;
    }
    if (isInteractiveContent(current)) return;
    current = current.parentElement;
  }
  if (summary === null) return;
  const details = detailsElementOf(summary.parentElement);
  if (details === null) return;
  if (firstSummaryChild(details) !== summary) return;
  if (details.hasAttribute("open")) details.removeAttribute("open");
  else details.setAttribute("open", "");
}

// A write that changes the open attribute queues the coalesced toggle event and joins the
// name group; a write that leaves it unchanged does nothing.
// https://html.spec.whatwg.org/multipage/interactive-elements.html#the-details-element-2
HTMLDetailsElement.prototype[attributeChangeSteps] = function (
  this: InstanceType<typeof HTMLDetailsElement>,
  localName: string,
  value: string | null,
): void {
  HTMLElement.prototype[attributeChangeSteps].call(this, localName, value);
  if (localName === "open") {
    const isNowOpen = value !== null;
    const state = stateOf(this);
    if (!state.initialized) {
      // Without an insertion record, the first write seen is taken as the change it is for a
      // freshly created element.
      state.wasOpen = !isNowOpen;
      state.initialized = true;
    }
    if (state.wasOpen === isNowOpen) return;
    state.wasOpen = isNowOpen;
    if (isNowOpen) {
      const name = this.getAttribute("name") ?? "";
      for (const other of otherOpenNamedDetails(this, name)) other.removeAttribute("open");
    }
    queueDetailsToggleEvent(this, isNowOpen ? "closed" : "open");
    return;
  }
  if (localName === "name") {
    const name = value ?? "";
    if (name === "" || !this.hasAttribute("open")) return;
    // HTML §4.11.1: joining an exclusivity group with an already-open member closes THIS element.
    if (otherOpenNamedDetails(this, name).length > 0) this.removeAttribute("open");
  }
};
