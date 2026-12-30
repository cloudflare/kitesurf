// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Computes constraint validity and installs the shared validity API on form controls.

import type * as Idl from "../../idl/types.generated.js";
import {
  MS_PER_DAY,
  MS_PER_MINUTE,
  MS_PER_SECOND,
  MS_PER_WEEK,
  STEP_ALIGNMENT_EPSILON,
} from "../../constants.js";
import { customValidity } from "../../registries.js";
import { getInternalState } from "../../internal-state.js";
import { registerDocumentResetHook } from "../../state.js";
import { parseByType } from "../../input-types.js";
import { KsEvent } from "../../events/event.js";
import { inputTypeOf, inputStateOf } from "./input-state.js";
import type { HTMLInputElement } from "./input.js";
import { isDisabledInFormContext, isFormAssociated, resolveFormOwner } from "./listed.js";
import { isHtmlTag } from "../html-tag.js";
import { HTMLDataListElement } from "../html-classes.js";
import type { Element } from "../element.js";
import { defineAttribute } from "../reflect.js";

const EMAIL_RE =
  /^[a-zA-Z0-9.!#$%&'*+/=?^_`{|}~-]+@[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?(?:\.[a-zA-Z0-9](?:[a-zA-Z0-9-]{0,61}[a-zA-Z0-9])?)*$/;

const FLAG_NAMES = [
  "valueMissing",
  "typeMismatch",
  "patternMismatch",
  "tooLong",
  "tooShort",
  "rangeUnderflow",
  "rangeOverflow",
  "stepMismatch",
  "badInput",
  "customError",
] as const;
type ValidityFlag = (typeof FLAG_NAMES)[number];
type ValidityFlags = Record<ValidityFlag | "valid", boolean>;

// The validity a form-associated custom element gives itself through its ElementInternals.
// Nothing else about such an element is checked.
const internalsValidity = new WeakMap<
  object,
  { readonly flags: readonly ValidityFlag[]; readonly message: string }
>();

function setInternalsValidity(
  control: Element,
  given: Idl.ValidityStateFlags,
  message: string,
): void {
  const flags = FLAG_NAMES.filter((name) => given[name]);
  if (flags.length > 0 && message === "") {
    throw new TypeError("ElementInternals.setValidity: a flag needs a message");
  }
  internalsValidity.set(control, { flags, message: flags.length > 0 ? message : "" });
}

function internalsValidationMessage(control: Element): string {
  return internalsValidity.get(control)?.message ?? "";
}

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

function inputStep(type: string, stepRaw: string | null) {
  if (stepRaw == null || stepRaw === "") {
    if (type === "date") return MS_PER_DAY;
    if (type === "week") return MS_PER_WEEK;
    if (type === "time" || type === "datetime-local") return MS_PER_MINUTE;
    return 1;
  }
  const step = +stepRaw;
  if (!Number.isFinite(step) || step <= 0) return null;
  if (type === "date") return step * MS_PER_DAY;
  if (type === "week") return step * MS_PER_WEEK;
  if (type === "time" || type === "datetime-local") return step * MS_PER_SECOND;
  return step;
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
  if (minN != null && num < minN) flags.rangeUnderflow = true;
  if (maxN != null && num > maxN) flags.rangeOverflow = true;
  if (stepRaw === "any") return;
  const step = inputStep(type, stepRaw);
  if (step == null || step <= 0) return;
  const base = minN != null ? minN : type === "week" ? -3 * MS_PER_DAY : 0;
  const diff = (num - base) / step;
  if (Math.abs(diff - Math.round(diff)) > STEP_ALIGNMENT_EPSILON) flags.stepMismatch = true;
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

// A required radio makes its whole group missing until one member is checked.
// https://html.spec.whatwg.org/#radio-button-group
function radioGroupValueMissing(control: HTMLInputElement): boolean {
  const name = control.getAttribute("name");
  if (!name) return control.required && !control.checked;
  // A checked radio satisfies its whole group, so the common case needs no group lookup at all.
  if (control.checked) return false;
  const summary = radioGroupSummary(control, name);
  return summary.anyRequired && !summary.anyChecked;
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
  for (const name of internalsValidity.get(control)?.flags ?? []) flags[name] = true;

  if (isHtmlTag(control, "input")) {
    const type = inputTypeOf(control);
    const value = control.value;
    const required = control.required;
    if (type !== "submit" && type !== "reset" && type !== "button" && type !== "image") {
      if (type === "checkbox") {
        if (required && !control.checked) flags.valueMissing = true;
      } else if (type === "radio") {
        if (radioGroupValueMissing(control)) flags.valueMissing = true;
      } else if (required && !value) {
        flags.valueMissing = true;
      }
    }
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
    if (required && !value) flags.valueMissing = true;
    const userEdited = inputStateOf(control).userEdited;
    if (userEdited) {
      const ml = control.maxLength;
      if (ml >= 0 && value.length > ml) flags.tooLong = true;
      const mn = control.minLength;
      if (mn >= 0 && value && value.length < mn) flags.tooShort = true;
    }
  } else if (isHtmlTag(control, "select")) {
    const required = control.required;
    if (required) {
      if (control.value === "") flags.valueMissing = true;
    }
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
    if (
      type === "hidden" ||
      type === "reset" ||
      type === "submit" ||
      type === "button" ||
      type === "image"
    )
      return false;
    if (control.disabled || control.readOnly) return false;
  } else if (isHtmlTag(control, "textarea")) {
    if (control.disabled || control.readOnly) return false;
  } else if (isHtmlTag(control, "select")) {
    if (control.disabled) return false;
  } else if (isHtmlTag(control, "button")) {
    if (control.disabled) return false;
    if (control.type !== "submit") return false;
  } else if (isHtmlTag(control, "fieldset")) {
    return false;
  } else if (isHtmlTag(control, "output")) {
    return false;
  } else if (isFormAssociated(control)) {
    if (isDisabledInFormContext(control) || control.hasAttribute("readonly")) return false;
  } else {
    return false;
  }
  let p = control.parentNode;
  while (p) {
    if (isHtmlTag(p, "fieldset") && p.disabled) return false;
    if (p instanceof HTMLDataListElement) return false;
    p = p.parentNode;
  }
  return true;
}

function checkControlValidity(control: Element): boolean {
  if (!willValidate(control)) return true;
  const { valid } = computeValidity(control);
  if (!valid) control.dispatchEvent(new KsEvent("invalid", { bubbles: false, cancelable: true }));
  return valid;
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
    return checkControlValidity(this);
  };
  Cls.prototype.reportValidity = function () {
    return this.checkValidity();
  };
}

export {
  type ValidityMember,
  ValidityStateImpl,
  checkControlValidity,
  computeValidity,
  installValidityMixin,
  internalsValidationMessage,
  isValidEmail,
  isValidUrl,
  makeValidityState,
  setInternalsValidity,
  willValidate,
};
