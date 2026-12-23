// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Computes constraint validity and installs the shared validity API on form controls.

import type * as Idl from "../../idl/types.generated.js";
import { MAX_NODE_ANCESTOR_HOPS } from "../../constants.js";
import { customValidity } from "../../registries.js";
import { fileInputFiles } from "../../file-input.js";
import { getInternalState } from "../../internal-state.js";
import { registerDocumentResetHook } from "../../state.js";
import { isStepMismatchExact, parseByType } from "../../input-types.js";
import { KsEvent } from "../../events/event.js";
import { inputTypeOf, inputStateOf } from "./input-state.js";
import type { HTMLInputElement } from "./input.js";
import { isDisabledInFormContext, resolveFormOwner } from "./listed.js";
import { selectOptions, selectedOptionsOf } from "./select-options.js";
import type { HTMLOptionElement, HTMLSelectElement } from "./select.js";
import { isHtmlTag } from "../html-tag.js";
import { HTMLDataListElement } from "../html-classes.js";
import type { Element } from "../element.js";
import { defineAttribute } from "../reflect.js";

const EMAIL_RE =
  /^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$/;

type ValidityFlags = Record<
  | "valueMissing"
  | "typeMismatch"
  | "patternMismatch"
  | "tooLong"
  | "tooShort"
  | "rangeUnderflow"
  | "rangeOverflow"
  | "stepMismatch"
  | "badInput"
  | "customError"
  | "valid",
  boolean
>;

function isValidEmail(s: string): boolean {
  if (!s) return false;
  return EMAIL_RE.test(s);
}

function isValidUrl(s: string): boolean {
  if (!s) return false;
  try {
    new URL(s);
    return true;
  } catch {
    return false;
  }
}

function stripAsciiWhitespace(value: string) {
  return value.replace(/\r\n|\r|\n/g, "").replace(/^[\t\n\f\r ]+|[\t\n\f\r ]+$/g, "");
}

function applyTypeMismatch(
  control: HTMLInputElement,
  flags: ValidityFlags,
  type: string,
  value: string,
) {
  if (!value) return;
  if (type === "email") {
    if (control.multiple) {
      const parts = value.split(",").map(stripAsciiWhitespace);
      if (parts.some((part) => !isValidEmail(part))) flags.typeMismatch = true;
    } else if (!isValidEmail(stripAsciiWhitespace(value))) {
      flags.typeMismatch = true;
    }
  } else if (type === "url" && !isValidUrl(stripAsciiWhitespace(value))) {
    flags.typeMismatch = true;
  }
}

function applyPatternMismatch(
  control: HTMLInputElement,
  flags: ValidityFlags,
  type: string,
  value: string,
  pattern: string,
) {
  let validPattern = false;
  try {
    new RegExp(pattern, "v");
    validPattern = true;
  } catch {}
  if (!validPattern) return;
  try {
    const re = new RegExp(`^(?:${pattern})$`, "v");
    const mismatch =
      type === "email" && control.multiple
        ? value
            .split(",")
            .map(stripAsciiWhitespace)
            .some((part) => !re.test(part))
        : !re.test(value);
    if (mismatch) flags.patternMismatch = true;
  } catch {}
}

// Input types where the readonly attribute applies, so an immutable control is not missing.
// https://html.spec.whatwg.org/#the-readonly-attribute
const READONLY_APPLICABLE_TYPES = new Set([
  "text",
  "search",
  "url",
  "tel",
  "email",
  "password",
  "date",
  "month",
  "week",
  "time",
  "datetime-local",
  "number",
]);

// User-entered text that does not parse is not representable in `value`, so badInput lives
// beside the control state, keyed by the wrapper so a recycled node id cannot inherit it.
const userBadInput = new WeakSet<object>();

function ksSetInputBadInput(control: object, flag: boolean): void {
  if (flag) userBadInput.add(control);
  else userBadInput.delete(control);
}

function isInputBadInput(control: object): boolean {
  return userBadInput.has(control);
}

function isInputMutable(control: HTMLInputElement, type: string): boolean {
  if (isDisabledInFormContext(control)) return false;
  if (READONLY_APPLICABLE_TYPES.has(type) && control.readOnly) return false;
  return true;
}

function applyNumericValidity(control: Element, flags: ValidityFlags, type: string, value: string) {
  const num = parseByType(type, value);
  if (num == null) {
    flags.badInput = true;
    return;
  }
  const minRaw = control.getAttribute("min");
  const maxRaw = control.getAttribute("max");
  const stepRaw = control.getAttribute("step");
  const minN = minRaw != null ? parseByType(type, minRaw) : null;
  const maxN = maxRaw != null ? parseByType(type, maxRaw) : null;
  // A time range may wrap midnight: min="14:00" max="12:00" accepts 12:00..14:00 only.
  if (type === "time" && minN != null && maxN != null && minN > maxN) {
    if (num > maxN && num < minN) {
      flags.rangeUnderflow = true;
      flags.rangeOverflow = true;
    }
  } else {
    if (minN != null && num < minN) flags.rangeUnderflow = true;
    if (maxN != null && num > maxN) flags.rangeOverflow = true;
  }
  if (isStepMismatchExact(type, value, minRaw, control.getAttribute("value"), stepRaw)) {
    flags.stepMismatch = true;
  }
}

interface QueryableRoot {
  querySelectorAll(selectors: string): Iterable<unknown>;
}

function isQueryableRoot(root: unknown): root is QueryableRoot {
  return (
    root !== null &&
    (typeof root === "object" || typeof root === "function") &&
    typeof Reflect.get(root, "querySelectorAll") === "function"
  );
}

// Radios group by non-empty name, form owner, and (for unowned radios) tree
// root. The control is always a member, including when it is its own root.
// https://html.spec.whatwg.org/multipage/input.html#radio-button-group
function radioButtonGroup(control: HTMLInputElement, name: string): HTMLInputElement[] {
  const owner = resolveFormOwner(control);
  const controlRoot = control.getRootNode();
  const group: HTMLInputElement[] = [control];

  let scope: QueryableRoot | null = null;
  try {
    const root = control.getRootNode();
    if (isQueryableRoot(root)) scope = root;
  } catch {}
  if (!scope) return group;

  let candidates: Iterable<unknown>;
  try {
    candidates = scope.querySelectorAll("input[type=radio]");
  } catch {
    return group;
  }

  for (const candidate of candidates) {
    if (candidate === control) continue;
    if (!isHtmlTag(candidate, "input")) continue;
    if (inputTypeOf(candidate) !== "radio") continue;
    if (candidate.getAttribute("name") !== name) continue;
    if (candidate.getRootNode() !== controlRoot) continue;
    if (resolveFormOwner(candidate) !== owner) continue;
    group.push(candidate);
  }
  return group;
}

interface RadioGroupSummary {
  anyRequired: boolean;
  anyChecked: boolean;
}

// Reading one radio's validity needs the whole group, and querySelectorAll over the group is the
// expensive part: a form of n radios would run n scans. The summary is built once per mutation
// sequence, which any required, name, checkedness or tree change advances.
let radioSummarySeq = -1;
let radioSummaries = new Map<string, RadioGroupSummary>();

// A new document reuses node ids and restarts the mutation counter, so a summary
// keyed on the old document's ids must not answer for the new one. state.ts owns
// the reset and imports the element layer, so the clear is registered instead of
// called (see registerDocumentResetHook).
registerDocumentResetHook(() => {
  radioSummarySeq = -1;
  radioSummaries = new Map();
});

// The group a radio belongs to: its form owner (or tree root) plus its name. A node id is unique
// within a document, and the cache is dropped when the mutation sequence moves on.
function radioGroupKey(control: HTMLInputElement, name: string): string {
  let ownerKey = -1;
  let rootKey = -1;
  try {
    const root: unknown = control.getRootNode();
    if (root !== null && typeof root === "object") {
      const rootId: unknown = Reflect.get(root, "_id");
      if (typeof rootId === "number") rootKey = rootId;
    }
    const owner = resolveFormOwner(control);
    ownerKey = owner ? owner._id : rootKey;
  } catch {}
  return ownerKey + "\u0000" + rootKey + "\u0000" + name;
}

function radioGroupSummary(control: HTMLInputElement, name: string): RadioGroupSummary {
  const seq = getInternalState().mutationSeq | 0;
  if (seq !== radioSummarySeq) {
    radioSummarySeq = seq;
    radioSummaries = new Map();
  }
  const key = radioGroupKey(control, name);
  const cached = radioSummaries.get(key);
  if (cached) return cached;
  const summary: RadioGroupSummary = { anyRequired: false, anyChecked: false };
  for (const radio of radioButtonGroup(control, name)) {
    if (radio.required) summary.anyRequired = true;
    if (radio.checked) summary.anyChecked = true;
    if (summary.anyRequired && summary.anyChecked) break;
  }
  radioSummaries.set(key, summary);
  return summary;
}

// A required radio makes its whole group missing until one member is checked. A radio with no
// name is not in a group, so it never suffers from being missing.
// https://html.spec.whatwg.org/#radio-button-group
function radioGroupValueMissing(control: HTMLInputElement): boolean {
  const name = control.getAttribute("name");
  if (!name) return false;
  // A checked radio satisfies its whole group, so the common case needs no group lookup at all.
  if (control.checked) return false;
  const summary = radioGroupSummary(control, name);
  return summary.anyRequired && !summary.anyChecked;
}

// https://html.spec.whatwg.org/#the-select-element:the-placeholder-label-option
function placeholderOptionOf(
  control: HTMLSelectElement,
  options: readonly HTMLOptionElement[],
): HTMLOptionElement | null {
  if (control.multiple) return null;
  const sizeAttr = control.size;
  if ((sizeAttr > 0 ? sizeAttr : 1) !== 1) return null;
  const first = options[0];
  // Only a direct child of the select is a placeholder label option, never one in an optgroup.
  if (first === undefined || first.parentNode !== control || first.value !== "") return null;
  return first;
}

function isSelectValueMissing(control: HTMLSelectElement): boolean {
  const options = selectOptions(control);
  const selected = selectedOptionsOf(control, options);
  if (selected.length === 0) return true;
  return selected.length === 1 && selected[0] === placeholderOptionOf(control, options);
}

function computeValidity(control: Element): ValidityFlags {
  const flags: ValidityFlags = {
    valueMissing: false,
    typeMismatch: false,
    patternMismatch: false,
    tooLong: false,
    tooShort: false,
    rangeUnderflow: false,
    rangeOverflow: false,
    stepMismatch: false,
    badInput: false,
    customError: false,
    valid: true,
  };
  const custom = customValidity.get(control._id);
  if (custom) flags.customError = true;

  if (isHtmlTag(control, "input")) {
    const type = inputTypeOf(control);
    const value = control.value;
    const required = control.required;
    if (type === "checkbox") {
      if (required && !control.checked) flags.valueMissing = true;
    } else if (type === "radio") {
      if (radioGroupValueMissing(control)) flags.valueMissing = true;
    } else if (type === "file") {
      const files = fileInputFiles.get(control._id);
      if (required && (!files || files.length === 0)) flags.valueMissing = true;
    } else if (READONLY_APPLICABLE_TYPES.has(type)) {
      // A disabled or readonly control never suffers from being empty.
      if (required && !value && isInputMutable(control, type)) flags.valueMissing = true;
    }
    // Every other type (hidden, range, color, submit, reset, button, image) ignores required.
    applyTypeMismatch(control, flags, type, value);
    const pattern = control.getAttribute("pattern");
    if (value && pattern) applyPatternMismatch(control, flags, type, value, pattern);
    const userEdited = inputStateOf(control).userEdited;
    if (userEdited) {
      const ml = control.maxLength;
      if (ml >= 0 && value.length > ml) flags.tooLong = true;
      const mn = control.minLength;
      if (mn >= 0 && value && value.length < mn) flags.tooShort = true;
    }
    if (isInputBadInput(control)) flags.badInput = true;
    const numericLike =
      type === "number" ||
      type === "range" ||
      type === "date" ||
      type === "month" ||
      type === "week" ||
      type === "time" ||
      type === "datetime-local";
    if (numericLike && value) applyNumericValidity(control, flags, type, value);
  } else if (isHtmlTag(control, "textarea")) {
    const value = control.value;
    const required = control.required;
    if (required && !value && !isDisabledInFormContext(control) && !control.readOnly) {
      flags.valueMissing = true;
    }
    const userEdited = inputStateOf(control).userEdited;
    if (userEdited) {
      const ml = control.maxLength;
      if (ml >= 0 && value.length > ml) flags.tooLong = true;
      const mn = control.minLength;
      if (mn >= 0 && value && value.length < mn) flags.tooShort = true;
    }
  } else if (isHtmlTag(control, "select")) {
    if (control.required && isSelectValueMissing(control)) flags.valueMissing = true;
  }

  flags.valid = !(
    flags.valueMissing ||
    flags.typeMismatch ||
    flags.patternMismatch ||
    flags.tooLong ||
    flags.tooShort ||
    flags.rangeUnderflow ||
    flags.rangeOverflow ||
    flags.stepMismatch ||
    flags.badInput ||
    flags.customError
  );
  return flags;
}

function willValidate(control: Element): boolean {
  if (isHtmlTag(control, "input")) {
    const type = inputTypeOf(control);
    // Only these types are barred outright; submit and image are validation candidates.
    if (type === "hidden" || type === "reset" || type === "button") return false;
    if (control.readOnly) return false;
  } else if (isHtmlTag(control, "textarea")) {
    if (control.readOnly) return false;
  } else if (isHtmlTag(control, "select")) {
    // select has no readonly attribute.
  } else if (isHtmlTag(control, "button")) {
    if (control.type !== "submit") return false;
  } else if (isHtmlTag(control, "fieldset")) {
    return false;
  } else if (isHtmlTag(control, "output")) {
    return false;
  } else {
    return false;
  }
  // Covers the control's own disabled attribute and a disabled fieldset ancestor, with the
  // first-legend exemption.
  if (isDisabledInFormContext(control)) return false;
  let ancestor = control.parentNode;
  for (let hops = 0; ancestor && hops < MAX_NODE_ANCESTOR_HOPS; hops++) {
    if (ancestor instanceof HTMLDataListElement) return false;
    ancestor = ancestor.parentNode;
  }
  return true;
}

const ValidityStateToken = Symbol("kitesurfValidityState");
class ValidityStateImpl implements Idl.ValidityState {
  readonly #control: Element;
  constructor(control: Element, token?: symbol) {
    if (token !== ValidityStateToken) throw new TypeError("Illegal constructor");
    this.#control = control;
  }
  get valueMissing() {
    return computeValidity(this.#control).valueMissing;
  }
  get typeMismatch() {
    return computeValidity(this.#control).typeMismatch;
  }
  get patternMismatch() {
    return computeValidity(this.#control).patternMismatch;
  }
  get tooLong() {
    return computeValidity(this.#control).tooLong;
  }
  get tooShort() {
    return computeValidity(this.#control).tooShort;
  }
  get rangeUnderflow() {
    return computeValidity(this.#control).rangeUnderflow;
  }
  get rangeOverflow() {
    return computeValidity(this.#control).rangeOverflow;
  }
  get stepMismatch() {
    return computeValidity(this.#control).stepMismatch;
  }
  get badInput() {
    return computeValidity(this.#control).badInput;
  }
  get customError() {
    return computeValidity(this.#control).customError;
  }
  get valid() {
    return computeValidity(this.#control).valid;
  }
}
const validityStates = new WeakMap<object, ValidityStateImpl>();
function makeValidityState(control: Element): ValidityStateImpl {
  let state = validityStates.get(control);
  if (!state) {
    state = new ValidityStateImpl(control, ValidityStateToken);
    validityStates.set(control, state);
  }
  return state;
}

type ValidityMember =
  | "validity"
  | "validationMessage"
  | "willValidate"
  | "setCustomValidity"
  | "checkValidity"
  | "reportValidity";
// Every control the mixin goes on declares these members.
type ValidityHost = Element & Pick<Idl.HTMLInputElement, ValidityMember>;
function installValidityMixin(Cls: { prototype: ValidityHost }): void {
  defineAttribute(Cls.prototype, "validity", {
    get() {
      return makeValidityState(this);
    },
  });
  defineAttribute(Cls.prototype, "validationMessage", {
    get() {
      if (!willValidate(this)) return "";
      const flags = computeValidity(this);
      if (flags.valid) return "";
      const custom = customValidity.get(this._id);
      if (custom && flags.customError) return custom;
      if (flags.valueMissing) return "Please fill out this field.";
      if (flags.typeMismatch) return "Please enter a valid value.";
      if (flags.patternMismatch) return "Please match the requested format.";
      if (flags.tooLong) return "Please shorten this text.";
      if (flags.tooShort) return "Please lengthen this text.";
      if (flags.rangeUnderflow) return "Value is below the minimum.";
      if (flags.rangeOverflow) return "Value is above the maximum.";
      if (flags.stepMismatch) return "Please enter a valid value.";
      if (flags.badInput) return "Please enter a valid value.";
      return "";
    },
  });
  defineAttribute(Cls.prototype, "willValidate", {
    get() {
      return willValidate(this);
    },
  });
  Cls.prototype.setCustomValidity = function (msg: unknown) {
    const s = String(msg == null ? "" : msg)
      .replace(/\r\n/g, "\n")
      .replace(/\r/g, "\n");
    customValidity.set(this._id, s);
  };
  Cls.prototype.checkValidity = function () {
    if (!willValidate(this)) return true;
    const valid = computeValidity(this).valid;
    if (!valid) {
      const ev = new KsEvent("invalid", { bubbles: false, cancelable: true });
      this.dispatchEvent(ev);
    }
    return valid;
  };
  Cls.prototype.reportValidity = function () {
    return this.checkValidity();
  };
}

export {
  type ValidityMember,
  READONLY_APPLICABLE_TYPES,
  ValidityStateImpl,
  computeValidity,
  installValidityMixin,
  isInputBadInput,
  isSelectValueMissing,
  isValidEmail,
  isValidUrl,
  ksSetInputBadInput,
  makeValidityState,
  willValidate,
};
