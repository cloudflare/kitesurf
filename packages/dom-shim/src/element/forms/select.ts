// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements select, option, and optgroup interfaces and their collection behavior.

import type * as Idl from "../../idl/types.generated.js";
import {
  makeHtmlCollection,
  HTMLOptionsCollectionCls,
  OPTIONS_OWNER_SYM,
  elementDocument,
  isElementNode,
} from "../../state.js";
import { HTML_NS, SVG_NS, TEXT_NODE } from "../../constants.js";
import { optionSelected, optionsCache } from "../../registries.js";
import { NodeBase } from "../../node-base.js";
import { defineReflectedUnsignedLong } from "../reflect.js";
import { isDisabledInFormContext, resolveFormOwner } from "./listed.js";
import {
  MAX_DESCENDANT_NODES,
  selectOptions,
  resyncSelectLabel,
  selectedOptionsOf,
  selectClearedWith,
  ownerSelectOf,
  cachedSingleSelectChoice,
  explicitlySelected,
  isOptionEffectivelyDisabled,
  markSelectPresent,
  resetSelectSelectedness,
  setOptionSelectedness,
  deselectOtherOptions,
} from "./select-options.js";
import { installValidityMixin, type ValidityMember } from "./validity.js";
import { labelsForControl } from "./labelable.js";
import { attributeChangeSteps } from "../element.js";
import { HTMLElement } from "../html-element.js";
import type { HtmlCollectionCls } from "../../collections.js";
import type { HTMLOptionsCollectionCls as HTMLOptionsCollection } from "../../collections.js";
import type { HTMLFormElement } from "./form.js";

interface HTMLSelectElement extends Pick<Idl.HTMLSelectElement, ValidityMember> {}
class HTMLSelectElement extends HTMLElement implements Idl.HTMLSelectElement {
  constructor(nodeId: number, info: import("../../node-base.js").WrapperInfo) {
    super(nodeId, info);
    markSelectPresent();
  }
  override get type() {
    return this.hasAttribute("multiple") ? "select-multiple" : "select-one";
  }
  get multiple() {
    return this.hasAttribute("multiple");
  }
  set multiple(v) {
    if (v) this.setAttribute("multiple", "");
    else this.removeAttribute("multiple");
  }
  get size() {
    const v = this.getAttribute("size");
    if (v == null) return this.multiple ? 4 : 0;
    const n = parseInt(v, 10);
    return Number.isNaN(n) || n < 0 ? 0 : n;
  }
  set size(v) {
    this.setAttribute("size", String(v));
  }
  get name() {
    return this.getAttribute("name") || "";
  }
  set name(v) {
    this.setAttribute("name", String(v));
  }
  override get disabled() {
    return this.hasAttribute("disabled");
  }
  override set disabled(v) {
    if (v) this.setAttribute("disabled", "");
    else this.removeAttribute("disabled");
  }
  get required() {
    return this.hasAttribute("required");
  }
  set required(v) {
    if (v) this.setAttribute("required", "");
    else this.removeAttribute("required");
  }
  get autocomplete() {
    return this.getAttribute("autocomplete") || "";
  }
  set autocomplete(v) {
    this.setAttribute("autocomplete", String(v));
  }
  get options() {
    const cached = optionsCache.get(this);
    if (cached) return cached;
    const coll = makeHtmlCollection<HTMLOptionsCollection>(
      () => selectOptions(this),
      HTMLOptionsCollectionCls,
      OPTIONS_OWNER_SYM ? { [OPTIONS_OWNER_SYM]: this } : undefined,
    );
    optionsCache.set(this, coll);
    return coll;
  }
  get length() {
    return this.options.length;
  }
  set length(n) {
    const target = Math.max(0, Math.min(100_000, Math.floor(Number(n) || 0)));
    const opts = selectOptions(this);
    for (let i = opts.length - 1; i >= target; i--) {
      const o = opts[i];
      if (o && o.parentNode) o.parentNode.removeChild(o);
    }
    if (opts.length < target) {
      const doc = elementDocument(this);
      for (let i = opts.length; i < target; i++) {
        this.appendChild(doc.createElement("option"));
      }
    }
    resyncSelectLabel(this);
  }
  item(index: number): HTMLOptionElement | null {
    const opts = selectOptions(this);
    const i = Number(index) >>> 0;
    return i < opts.length ? (opts[i] ?? null) : null;
  }
  namedItem(name: string) {
    if (!name) return null;
    const opts = selectOptions(this);
    for (const o of opts) {
      if (o.id === name || o.getAttribute("name") === name) return o;
    }
    return null;
  }
  get selectedIndex() {
    const opts = selectOptions(this);
    const first = selectedOptionsOf(this, opts)[0];
    return first ? opts.indexOf(first) : -1;
  }
  set selectedIndex(n) {
    const idx = Number(n) | 0;
    selectOptionAt(this, (_, i) => i === idx);
  }
  get selectedOptions() {
    const cached = selectedOptionsCache.get(this);
    if (cached) return cached;
    const coll = makeHtmlCollection(() => selectedOptionsOf(this));
    selectedOptionsCache.set(this, coll);
    return coll;
  }
  override get value() {
    const first = selectedOptionsOf(this)[0];
    return first ? first.value : "";
  }
  override set value(v) {
    const str = String(v);
    selectOptionAt(this, (o) => o.value === str);
  }
  add(
    item: Idl.HTMLOptionElement | Idl.HTMLOptGroupElement,
    before?: Idl.HTMLElement | number | null,
  ) {
    if (!(item instanceof HTMLOptionElement) && !(item instanceof HTMLOptGroupElement)) {
      throw new TypeError("HTMLSelectElement.add: argument must be an Option or OptGroup");
    }
    let reference: NodeBase | null = null;
    if (typeof before === "number") {
      const opts = selectOptions(this);
      const index = before | 0;
      if (index >= 0 && index < opts.length) reference = opts[index] ?? null;
    } else if (before != null) {
      if (!(before instanceof NodeBase)) {
        throw new TypeError("HTMLSelectElement.add: before must be an element or an index");
      }
      if (!this.contains(before)) {
        throw new DOMException(
          "HTMLSelectElement.add: the reference node is not a descendant of the select",
          "NotFoundError",
        );
      }
      reference = before;
    }
    if (reference === item) return;
    // An option inside an optgroup inserts into the optgroup, not into the select itself.
    // https://html.spec.whatwg.org/#dom-htmloptionscollection-add
    const parent = reference ? reference.parentNode : this;
    if (parent instanceof NodeBase) parent.insertBefore(item, reference);
    else this.appendChild(item);
    resyncSelectLabel(this);
  }
  override remove(): void;
  override remove(index: number): void;
  override remove(index?: number): void {
    if (index === undefined) {
      if (this.parentNode) this.parentNode.removeChild(this);
      return;
    }
    const opts = selectOptions(this);
    const i = Number(index) | 0;
    if (i >= 0 && i < opts.length) {
      const o = opts[i];
      if (!o) return;
      if (o.parentNode) o.parentNode.removeChild(o);
      resyncSelectLabel(this);
    }
  }
  override get form(): HTMLFormElement | null {
    return resolveFormOwner(this);
  }
  get labels() {
    return labelsForControl(this);
  }
  showPicker(): void {
    if (isDisabledInFormContext(this)) {
      throw new DOMException(
        "Failed to execute 'showPicker' on 'HTMLSelectElement': select element is disabled.",
        "InvalidStateError",
      );
    }
  }
  override [attributeChangeSteps](localName: string, value: string | null): void {
    super[attributeChangeSteps](localName, value);
    if (localName === "size") {
      resetSelectSelectedness(this);
      return;
    }
    if (localName !== "multiple" || value !== null) return;
    // Removing multiple keeps the first selected option in tree order, then re-runs the
    // selectedness setting algorithm. https://html.spec.whatwg.org/#the-select-element
    const selected = selectOptions(this).filter(explicitlySelected);
    for (const o of selected.slice(1)) setOptionSelectedness(o, false);
    resetSelectSelectedness(this);
  }
}

// The selectedIndex and value setters: clear every option's selectedness, then select the first
// match. Only the option the setter selects becomes dirty, so later attribute changes still
// apply to the others. https://html.spec.whatwg.org/#dom-select-selectedindex
function selectOptionAt(
  select: HTMLSelectElement,
  matches: (option: HTMLOptionElement, index: number) => boolean,
): void {
  const opts = selectOptions(select);
  let matched: HTMLOptionElement | null = null;
  for (const [i, o] of opts.entries()) {
    setOptionSelectedness(o, false);
    if (!matched && matches(o, i)) matched = o;
  }
  if (matched) setOptionSelectedness(matched, true, true);
  if (matched) selectClearedWith.delete(select);
  else selectClearedWith.set(select, opts);
  resyncSelectLabel(select);
}

// A select's selectedOptions is [SameObject] and live; one collection per select.
const selectedOptionsCache = new WeakMap<object, HtmlCollectionCls>();

// Whether each option's selected content attribute was present at its last change, so the steps
// can tell an addition from a removal. A missing entry means the attribute was absent.
const selectedAttributeHistory = new WeakMap<object, string | null>();

// Get HTML-aware text content: text nodes in tree order, skipping HTML and SVG script subtrees.
// https://html.spec.whatwg.org/#get-html-aware-text-content
function pushTextWalkChildren(stack: NodeBase[], node: NodeBase): void {
  const kids = node.childNodes;
  for (let i = kids.length - 1; i >= 0; i--) {
    const child = kids[i];
    if (child) stack.push(child);
  }
}

function collectOptionText(root: NodeBase): string {
  let out = "";
  const stack: NodeBase[] = [];
  pushTextWalkChildren(stack, root);
  let visited = 0;
  while (stack.length > 0) {
    if (++visited > MAX_DESCENDANT_NODES) break;
    const node = stack.pop();
    if (!node) break;
    if (node.nodeType === TEXT_NODE) {
      out += node.data || "";
      continue;
    }
    if (!isElementNode(node)) continue;
    const local = String(node.localName || "").toLowerCase();
    const ns = node.namespaceURI;
    if (local === "script" && (ns === HTML_NS || ns === SVG_NS)) continue;
    // Without alt text, an img contributes nothing and hides its descendants.
    if (local === "img" && ns === HTML_NS) continue;
    pushTextWalkChildren(stack, node);
  }
  return out;
}

// Strip and collapse ASCII whitespace only: NBSP and the other Unicode spaces survive.
function stripAndCollapseAsciiWhitespace(text: string): string {
  return text.replace(/[\t\n\f\r ]+/g, " ").replace(/^ | $/g, "");
}

class HTMLOptionElement extends HTMLElement implements Idl.HTMLOptionElement {
  override get value() {
    const attr = this.getAttributeNS(null, "value");
    return attr !== null ? attr : this.text;
  }
  override set value(v) {
    // HTML reflection sets the null-namespace attribute; setAttribute would change a
    // namespaced attribute that shares the qualified name.
    this.setAttributeNS(null, "value", String(v));
  }
  get text() {
    return stripAndCollapseAsciiWhitespace(collectOptionText(this));
  }
  set text(v) {
    this.textContent = String(v);
  }
  get label() {
    const attr = this.getAttributeNS(null, "label");
    return attr !== null ? attr : this.text;
  }
  set label(v) {
    this.setAttributeNS(null, "label", String(v));
  }
  get defaultSelected() {
    return this.hasAttribute("selected");
  }
  set defaultSelected(v) {
    if (v) this.setAttribute("selected", "");
    else this.removeAttribute("selected");
  }
  get selected() {
    const select = ownerSelectOf(this);
    if (select && !select.multiple) {
      const choice = cachedSingleSelectChoice(select);
      return choice !== null && choice._id === this._id;
    }
    return explicitlySelected(this);
  }
  set selected(v) {
    const bool = !!v;
    const owner = ownerSelectOf(this);
    if (owner) selectClearedWith.delete(owner);
    setOptionSelectedness(this, bool, true);
    if (owner && bool && !owner.multiple) {
      // Sibling dirtiness is preserved: only the option this setter touched becomes dirty.
      deselectOtherOptions(owner, this);
    }
    if (owner) resyncSelectLabel(owner);
  }
  __ksSetSelectednessUndirty(bool: unknown): void {
    optionSelected.set(this._id, {
      selected: !!bool,
      dirty: false,
    });
  }
  override get disabled() {
    return isOptionEffectivelyDisabled(this);
  }
  override set disabled(v) {
    if (v) this.setAttribute("disabled", "");
    else this.removeAttribute("disabled");
  }
  get index() {
    const select = ownerSelectOf(this);
    if (!select) return 0;
    const i = selectOptions(select).indexOf(this);
    return i >= 0 ? i : 0;
  }
  override get form(): HTMLFormElement | null {
    return resolveFormOwner(this);
  }
  override [attributeChangeSteps](localName: string, value: string | null): void {
    super[attributeChangeSteps](localName, value);
    if (localName !== "selected" && localName !== "disabled") return;
    let becameSelected = false;
    if (localName === "selected") {
      const previous = selectedAttributeHistory.get(this) ?? null;
      selectedAttributeHistory.set(this, value);
      // A value change on an already present boolean attribute has no effect.
      // https://html.spec.whatwg.org/#the-option-element:html-element-attribute-change-steps
      const state = optionSelected.get(this._id);
      const dirty = state?.dirty ?? false;
      if (value !== null && previous === null && !dirty) {
        // Dirtiness freezes the selected content attribute's effect on selectedness.
        if (!(state?.selected ?? false)) {
          setOptionSelectedness(this, true);
          becameSelected = true;
        }
      } else if (value === null && !dirty) {
        if (state?.selected ?? previous !== null) setOptionSelectedness(this, false);
      }
    }
    const owner = ownerSelectOf(this);
    if (!owner) return;
    // Whenever an option's selectedness becomes true, a single select clears the others.
    // https://html.spec.whatwg.org/#the-select-element:the-option-element-6
    if (becameSelected && !owner.multiple) deselectOtherOptions(owner, this);
    resetSelectSelectedness(owner);
  }
}

class HTMLOptGroupElement extends HTMLElement implements Idl.HTMLOptGroupElement {
  get label() {
    return this.getAttribute("label") || "";
  }
  set label(v) {
    this.setAttribute("label", String(v));
  }
  override get disabled() {
    return this.hasAttribute("disabled");
  }
  override set disabled(v) {
    if (v) this.setAttribute("disabled", "");
    else this.removeAttribute("disabled");
  }
  override [attributeChangeSteps](localName: string, value: string | null): void {
    super[attributeChangeSteps](localName, value);
    if (localName !== "disabled" || value !== null) return;
    const select = ownerSelectOf(this);
    if (select) resetSelectSelectedness(select);
  }
}

installValidityMixin(HTMLSelectElement);

defineReflectedUnsignedLong(HTMLSelectElement.prototype, "size", "size", 0);

export { HTMLOptGroupElement, HTMLOptionElement, HTMLSelectElement };
