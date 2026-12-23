// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements fieldset and legend wrappers, form ownership, and listed-control lookup.

import type * as Idl from "../../idl/types.generated.js";
import { makeHtmlCollection } from "../../state.js";
import type { HtmlCollectionCls } from "../../collections.js";
import { resolveFormOwner, formListedDescendants } from "./listed.js";
import { installValidityMixin, type ValidityMember } from "./validity.js";
import { HTMLElement } from "../html-element.js";
import type { HTMLFormElement } from "./form.js";

// HTML §4.10.16: elements is the same live HTMLCollection on every read.
const elementsCollections = new WeakMap<object, HtmlCollectionCls>();

interface HTMLFieldSetElement extends Pick<Idl.HTMLFieldSetElement, ValidityMember> {}
class HTMLFieldSetElement extends HTMLElement implements Idl.HTMLFieldSetElement {
  override get type() {
    return "fieldset";
  }
  override get disabled() {
    return this.hasAttribute("disabled");
  }
  override set disabled(v) {
    if (v) this.setAttribute("disabled", "");
    else this.removeAttribute("disabled");
  }
  get name() {
    return this.getAttribute("name") || "";
  }
  set name(v) {
    this.setAttribute("name", String(v));
  }
  override get form(): HTMLFormElement | null {
    return resolveFormOwner(this);
  }
  get elements() {
    const cached = elementsCollections.get(this);
    if (cached) return cached;
    // Every listed descendant, including controls in a <legend> and in nested fieldsets.
    const coll = makeHtmlCollection(() => formListedDescendants(this));
    elementsCollections.set(this, coll);
    return coll;
  }
}
interface HTMLLegendElement extends Pick<Idl.HTMLLegendElement, "align"> {}
class HTMLLegendElement extends HTMLElement implements Idl.HTMLLegendElement {
  override get form() {
    const parent = this.parentNode;
    if (parent && parent instanceof HTMLFieldSetElement) {
      return parent.form;
    }
    return null;
  }
}
installValidityMixin(HTMLFieldSetElement);

export { HTMLFieldSetElement, HTMLLegendElement };
