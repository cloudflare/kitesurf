// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Resolves form owners and collects the controls listed by a form.

import type * as Idl from "../../idl/types.generated.js";
import { DOCUMENT_POSITION_FOLLOWING, DOCUMENT_POSITION_PRECEDING } from "../../constants.js";
import { ksInternals } from "../../internals.js";
import { formBehindProxy } from "../../registries.js";
import { htmlTagOf, isElementWrapper, isHtmlTag } from "../html-tag.js";
import type { Element } from "../element.js";
import type { HTMLElement } from "../html-element.js";
import type { HTMLFormElement } from "./form.js";
import type { HTMLButtonElement } from "./button.js";
import type { HTMLFieldSetElement, HTMLLegendElement } from "./fieldset.js";
import type { HTMLInputElement } from "./input.js";

interface IdLookupTree {
  getElementById(id: string): Element | null;
}

// A document, detached document or shadow root keeps an ID map over its own tree.
function isIdLookupTree(root: object): root is IdLookupTree {
  return typeof Reflect.get(root, "getElementById") === "function";
}

type TreeParent = Element["parentNode"];

// The parent that a node keeps when the tree of `leavingId` leaves the one around it.
// Without that id, the parent it has.
function keptParent(node: Element | NonNullable<TreeParent>, leavingId?: number): TreeParent {
  if (leavingId !== undefined && Reflect.get(node, "_id") === leavingId) return null;
  return node.parentNode;
}

// https://html.spec.whatwg.org/#reset-the-form-owner
function resolveFormOwner(control: Element, leavingId?: number): HTMLFormElement | null {
  const ref = control.getAttribute("form");
  if (ref !== null) {
    // A present form attribute decides the owner outright: an empty or unmatched
    // value never falls back to an ancestor form.
    if (ref === "" || leavingId !== undefined || !control.isConnected) return null;
    // The ID names an element in the control's own tree, so a control in a shadow
    // root or a detached tree never resolves a form in the document.
    const root = control.getRootNode();
    if (!isIdLookupTree(root)) return null;
    const owner = root.getElementById(ref);
    return isHtmlTag(owner, "form") ? owner : null;
  }
  let n = keptParent(control, leavingId);
  while (n) {
    if (isHtmlTag(n, "form")) return n;
    n = keptParent(n, leavingId);
  }
  return null;
}

// A custom element whose class takes part in forms. It counts as a control wherever the built-in
// ones do, but its own members say nothing about its state.
function isFormAssociated(el: unknown): el is HTMLElement {
  const hook = ksInternals.isFormAssociated;
  return hook !== undefined && isElementWrapper(el) && hook(el);
}

// https://html.spec.whatwg.org/#category-listed
const LISTED_TAGS = new Set([
  "button",
  "fieldset",
  "input",
  "object",
  "output",
  "select",
  "textarea",
]);
function isFormListed(el: unknown): el is HTMLElement {
  const tag = htmlTagOf(el);
  return (tag !== null && LISTED_TAGS.has(tag)) || isFormAssociated(el);
}

function isInsideExemptLegend(control: Element, disabledFieldset: HTMLFieldSetElement): boolean {
  let firstLegend: HTMLLegendElement | null = null;
  const kids = disabledFieldset.children;
  if (kids) {
    for (let i = 0; i < kids.length; i++) {
      const child = kids[i];
      if (isHtmlTag(child, "legend")) {
        firstLegend = child;
        break;
      }
    }
  }
  if (!firstLegend) return false;
  let p = control.parentNode;
  while (p && p !== disabledFieldset) {
    if (p === firstLegend) return true;
    p = p.parentNode;
  }
  return false;
}
function isDisabledInFormContext(input: object, leavingId?: number): boolean {
  // Shared callers pass DOM wrappers through a structural AgentControl contract.
  const control = input as Element;
  if (isFormAssociated(control) ? control.hasAttribute("disabled") : control.disabled) return true;
  let p = keptParent(control, leavingId);
  while (p) {
    if (isHtmlTag(p, "fieldset") && p.disabled) {
      if (!isInsideExemptLegend(control, p)) return true;
    }
    p = keptParent(p, leavingId);
  }
  return false;
}

ksInternals.formStateOf = (element, leavingId) => ({
  form: resolveFormOwner(element as Element, leavingId),
  disabled: isDisabledInFormContext(element, leavingId),
});

// A submit or reset button's activation behavior.
// https://html.spec.whatwg.org/#the-button-element
function activateFormButton(
  control: HTMLButtonElement | HTMLInputElement,
  kind: "submit" | "reset",
): void {
  if (control.disabled) return;
  const form = control.form;
  if (!form) return;
  if (kind === "submit") {
    // HTML §4.10.21.3 step 1: a disconnected form does not submit.
    if (!form.isConnected) return;
    try {
      form.__ksRequestSubmit(control);
    } catch {
      /* spec'd throw paths */
    }
  } else {
    try {
      // Read off the form behind the proxy: a control named "reset" must not shadow it.
      formBehindProxy(form).reset.call(form);
    } catch {
      /* unlikely */
    }
  }
}

function formListedDescendants(root: Element): HTMLElement[] {
  const out: HTMLElement[] = [];
  const walk = (node: Idl.Element) => {
    const kids = node.children;
    if (!kids) return;
    for (let i = 0; i < kids.length; i++) {
      const child = kids[i];
      if (!child) continue;
      if (isFormListed(child)) out.push(child);
      walk(child);
    }
  };
  walk(root);
  return out;
}

// Tree order, for merging a form's descendants with the controls outside it.
// Both come from one tree.
function compareTreeOrder(a: Element, b: Element): number {
  const position = a.compareDocumentPosition(b);
  if (position & DOCUMENT_POSITION_FOLLOWING) return -1;
  if (position & DOCUMENT_POSITION_PRECEDING) return 1;
  return 0;
}

export {
  activateFormButton,
  compareTreeOrder,
  formListedDescendants,
  isDisabledInFormContext,
  isFormAssociated,
  isFormListed,
  resolveFormOwner,
};
