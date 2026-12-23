// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements textarea values, selection, validity, and form-association behavior.

import type * as Idl from "../../idl/types.generated.js";
import { CDATA_SECTION_NODE, TEXT_NODE } from "../../constants.js";
import {
  defineReflectedLimitedPositiveUnsignedLongFallback,
  defineReflectedNonNegativeLong,
  defineReflectedString,
} from "../reflect.js";
import { inputStateOf, ksPushInputText } from "./input-state.js";
import { resolveFormOwner } from "./listed.js";
import {
  ksCollapseSelectionToEnd,
  installSelectionMixin,
  type SelectionMember,
} from "./selection.js";
import { installValidityMixin, type ValidityMember } from "./validity.js";
import { labelsForControl } from "./labelable.js";
import { editedSinceFocus } from "../element.js";
import { HTMLElement } from "../html-element.js";
import type { NodeBase } from "../../node-base.js";
import type { HTMLFormElement } from "./form.js";

// The textarea's child text content: the data of its direct Text children only, so element
// descendants do not leak into the raw value.
// https://dom.spec.whatwg.org/#concept-child-text-content
function childTextContent(element: NodeBase): string {
  let out = "";
  const kids = element.childNodes;
  for (let i = 0; i < kids.length; i++) {
    const child = kids[i];
    if (!child || (child.nodeType !== TEXT_NODE && child.nodeType !== CDATA_SECTION_NODE)) continue;
    out += child.data || "";
  }
  return out;
}

// The API value normalizes CRLF and CR to LF. https://html.spec.whatwg.org/#textarea-line-breaks
function normalizeLf(text: string): string {
  return text.indexOf("\r") === -1 ? text : text.replace(/\r\n?/g, "\n");
}

interface HTMLTextAreaElement extends Pick<
  Idl.HTMLTextAreaElement,
  ValidityMember | SelectionMember | "dirName"
> {}

class HTMLTextAreaElement extends HTMLElement implements Idl.HTMLTextAreaElement {
  declare cols: number;
  declare rows: number;
  declare maxLength: number;
  declare minLength: number;
  get type() {
    return "textarea";
  }
  get value() {
    const s = inputStateOf(this);
    return normalizeLf(s.valueDirty ? s.value : childTextContent(this));
  }
  set value(v) {
    const s = inputStateOf(this);
    // [LegacyNullToEmptyString]: null clears the value instead of writing "null".
    const str = v === null ? "" : String(v);
    const beforeValue = this.value;
    s.valueDirty = true;
    s.value = str;
    const changed = this.value !== beforeValue;
    ksPushInputText(this, str);
    if (changed) ksCollapseSelectionToEnd(this);
  }
  get defaultValue() {
    return childTextContent(this);
  }
  set defaultValue(v) {
    this.textContent = String(v);
  }
  get name() {
    return this.getAttribute("name") || "";
  }
  set name(v) {
    this.setAttribute("name", String(v));
  }
  get placeholder() {
    return this.getAttribute("placeholder") || "";
  }
  set placeholder(v) {
    this.setAttribute("placeholder", String(v));
  }
  get autocomplete() {
    return this.getAttribute("autocomplete") || "";
  }
  set autocomplete(v) {
    this.setAttribute("autocomplete", String(v));
  }
  get wrap() {
    return this.getAttribute("wrap") || "";
  }
  set wrap(v) {
    this.setAttribute("wrap", String(v));
  }
  get required() {
    return this.hasAttribute("required");
  }
  set required(v) {
    if (v) this.setAttribute("required", "");
    else this.removeAttribute("required");
  }
  get disabled() {
    return this.hasAttribute("disabled");
  }
  set disabled(v) {
    if (v) this.setAttribute("disabled", "");
    else this.removeAttribute("disabled");
  }
  get readOnly() {
    return this.hasAttribute("readonly");
  }
  set readOnly(v) {
    if (v) this.setAttribute("readonly", "");
    else this.removeAttribute("readonly");
  }
  get autofocus() {
    return this.hasAttribute("autofocus");
  }
  set autofocus(v) {
    if (v) this.setAttribute("autofocus", "");
    else this.removeAttribute("autofocus");
  }
  get textLength() {
    return this.value.length;
  }
  get form(): HTMLFormElement | null {
    return resolveFormOwner(this);
  }
  get labels() {
    return labelsForControl(this);
  }
  select() {}
  setSelectionRange(_start: number, _end: number, _dir?: string) {}
  ksMarkUserEdited(): void {
    inputStateOf(this).userEdited = true;
    editedSinceFocus.add(this);
  }
  // PageScript calls this alias so user edits are visible to focus-loss change detection.
  __ksMarkUserEdited(): void {
    this.ksMarkUserEdited();
  }
}
installValidityMixin(HTMLTextAreaElement);
installSelectionMixin(HTMLTextAreaElement);

defineReflectedLimitedPositiveUnsignedLongFallback(
  HTMLTextAreaElement.prototype,
  "cols",
  "cols",
  20,
);
defineReflectedLimitedPositiveUnsignedLongFallback(
  HTMLTextAreaElement.prototype,
  "rows",
  "rows",
  2,
);
defineReflectedNonNegativeLong(HTMLTextAreaElement.prototype, "maxLength", "maxlength", -1);
defineReflectedNonNegativeLong(HTMLTextAreaElement.prototype, "minLength", "minlength", -1);

defineReflectedString(HTMLTextAreaElement.prototype, "dirName", "dirname");

export { HTMLTextAreaElement };
