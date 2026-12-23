// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements <details> open-state toggle events, the mutually exclusive name groups, and the
// <summary> activation that toggles its details.

import { MAX_NODE_ANCESTOR_HOPS } from "../constants.js";
import { isFirstSummaryOfDetails } from "../focus-management.js";
import type { NodeBase } from "../node-base.js";
import { attributeChangeSteps, Element } from "./element.js";
import { HTMLDetailsElement } from "./html-classes.js";
import { HTMLElement } from "./html-element.js";
import { htmlTagOf } from "./html-tag.js";
import { queueToggleEvent, type ToggleQueue } from "./top-layer.js";

interface DetailsState extends ToggleQueue {
  // The open state the last observed change left behind.
  wasOpen: boolean;
  // False until the first observation knows which state the element started in.
  initialized: boolean;
}

const detailsStates = new WeakMap<object, DetailsState>();

// HTML §3.2.5.2.6 interactive content, the subset that keeps a click inside a <summary> from
// toggling its <details>.
const INTERACTIVE_TAGS = new Set([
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
    state = {
      pendingToggleTask: null,
      pendingOldState: null,
      pendingSource: null,
      wasOpen: false,
      initialized: false,
    };
    detailsStates.set(el, state);
  }
  return state;
}

function detailsElementOf(value: unknown): Element | null {
  return htmlTagOf(value) === "details" && value instanceof Element ? value : null;
}

function isInteractiveContent(el: Element): boolean {
  const tag = htmlTagOf(el) ?? String(el.localName || "").toLowerCase();
  if (INTERACTIVE_TAGS.has(tag)) return true;
  if (tag === "a" || tag === "area") return el.hasAttribute("href");
  if (tag === "input") return (el.getAttribute("type") ?? "").toLowerCase() !== "hidden";
  if (tag === "img") return el.hasAttribute("usemap");
  return (tag === "audio" || tag === "video") && el.hasAttribute("controls");
}

// Every other open <details> with the same name in the same tree root. The scope is the root
// node, so a shadow root and the document never mix.
function otherOpenNamedDetails(details: Element, name: string): Element[] {
  if (name === "") return [];
  const root = details.getRootNode();
  const query: unknown = Reflect.get(root, "querySelectorAll");
  if (typeof query !== "function") return [];
  let candidates: unknown;
  try {
    candidates = Reflect.apply(query, root, ["details[name]"]);
  } catch {
    // Page code can replace querySelectorAll.
    return [];
  }
  const holder = Object(candidates);
  const length = Number(Reflect.get(holder, "length")) || 0;
  const open: Element[] = [];
  for (let i = 0; i < length; i++) {
    const other: unknown = Reflect.get(holder, i);
    if (
      other instanceof Element &&
      other !== details &&
      other.getAttribute("name") === name &&
      other.hasAttribute("open")
    ) {
      open.push(other);
    }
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
  if (otherOpenNamedDetails(details, details.getAttribute("name") ?? "").length > 0) {
    details.removeAttribute("open");
  }
}

/**
 * Toggles the details of the first summary child the click landed in. A click on interactive
 * content inside the summary keeps its own activation and does not toggle.
 */
export function activateSummaryIfNeeded(el: Element): void {
  let current: Element | null = el;
  for (
    let hops = 0;
    current !== null && hops < MAX_NODE_ANCESTOR_HOPS;
    current = current.parentElement, hops++
  ) {
    if (htmlTagOf(current) === "summary") {
      const details = detailsElementOf(current.parentElement);
      if (details !== null && isFirstSummaryOfDetails(current)) {
        if (details.hasAttribute("open")) details.removeAttribute("open");
        else details.setAttribute("open", "");
      }
      return;
    }
    if (isInteractiveContent(current)) return;
  }
}

// A write that changes the open attribute queues the coalesced toggle event and joins the
// name group; a write that leaves it unchanged does nothing.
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
      for (const other of otherOpenNamedDetails(this, this.getAttribute("name") ?? "")) {
        other.removeAttribute("open");
      }
    }
    queueToggleEvent(this, state, isNowOpen ? "closed" : "open", null, () =>
      this.hasAttribute("open"),
    );
    return;
  }
  const name = value ?? "";
  if (localName !== "name" || name === "" || !this.hasAttribute("open")) return;
  // HTML §4.11.1: joining an exclusivity group with an already-open member closes THIS element.
  if (otherOpenNamedDetails(this, name).length > 0) this.removeAttribute("open");
};
