// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Stores input dirty-state and runs form-control clone and attribute-change steps.

import { dom, elementDocument } from "../../state.js";
import {
  inputState,
  optionSelected,
  parsedInputState,
  parsedOptionSelected,
  selectionState,
  type InputControlState,
} from "../../registries.js";
import { markDamageNode, bumpMutationSeq } from "../../mutations/seq.js";
import { computeStep, sanitizeValue } from "../../input-types.js";
import { markRuntimeCreatedScript, copyScriptStartedFlag } from "../../mutations/observer.js";
import { asciiLowercaseFast } from "../reflect.js";
import { resolveFormOwner } from "./listed.js";
import { ownerSelectOf, resyncSelectLabel } from "./select-options.js";
import { isHtmlTag } from "../html-tag.js";
import { KEYED_BY_OBJECT, type NodeBase } from "../../node-base.js";
import type { Element } from "../element.js";
import type { HTMLInputElement } from "./input.js";

function runCloneStepsDeep(src: NodeBase | null, clone: NodeBase | null): void {
  if (!src || !clone) return;
  const srcKids = src.childNodes;
  const cloneKids = clone.childNodes;
  if (!srcKids || !cloneKids) return;
  const n = Math.min(srcKids.length, cloneKids.length);
  for (let i = 0; i < n; i++) {
    const s = srcKids[i];
    const c = cloneKids[i];
    if (!s || !c) continue;
    runCloneSteps(s, c);
    runCloneStepsDeep(s, c);
  }
}

function runCloneSteps(src: NodeBase | null, clone: NodeBase | null): void {
  if (!src || !clone) return;
  const tag = src.nodeName || src._info?.nodeName;
  if (tag === "SCRIPT") {
    try {
      markRuntimeCreatedScript(clone._id);
    } catch {}
    try {
      copyScriptStartedFlag(src, clone);
    } catch {}
  }
  if (tag === "INPUT" || tag === "TEXTAREA") copyControlState(src, clone);
}

type ControlNode = Pick<NodeBase, "_id" | typeof KEYED_BY_OBJECT>;

function storedInputState(input: ControlNode): InputControlState | undefined {
  return input[KEYED_BY_OBJECT] ? parsedInputState.get(input) : inputState.get(input._id);
}

function inputStateOf(input: ControlNode): InputControlState {
  let s = storedInputState(input);
  if (!s) {
    s = {
      valueDirty: false,
      value: "",
      userEdited: false,
      checkedDirty: false,
      checked: false,
    };
    if (input[KEYED_BY_OBJECT]) parsedInputState.set(input, s);
    else inputState.set(input._id, s);
  }
  return s;
}

function showControlState(element: Element, state: InputControlState): void {
  if (state.valueDirty) ksPushInputText(element, state.value);
  if (state.checkedDirty) ksPushChecked(element, state.checked);
}

// A copy has what was typed or checked in the original.
// https://html.spec.whatwg.org/#the-input-element:concept-node-clone-ext
function copyControlState(source: object, copy: object): void {
  const state = storedInputState(source as ControlNode);
  if (!state) return;
  const element = copy as Element;
  const copied = inputStateOf(element);
  // The text that the original began with is in an attribute that the copy has.
  // A script can change that one later.
  Object.assign(copied, state, { defaultValueAttr: undefined });
  showControlState(element, copied);
}

// A control keeps what a script has set on it when it moves out of a parsed document. The page's
// tree learns of it only here.
function adoptControlState(node: NodeBase): void {
  if (node[KEYED_BY_OBJECT]) return;
  const element = node as Element;
  const state = parsedInputState.get(node);
  if (state) {
    inputState.set(node._id, state);
    showControlState(element, state);
  }
  const selected = parsedOptionSelected.get(node);
  if (selected) {
    optionSelected.set(node._id, selected);
    resyncSelectLabel(ownerSelectOf(element));
  }
}

const INPUT_TYPES = new Set([
  "hidden",
  "text",
  "search",
  "tel",
  "url",
  "email",
  "password",
  "date",
  "month",
  "week",
  "time",
  "datetime-local",
  "number",
  "range",
  "color",
  "checkbox",
  "radio",
  "file",
  "submit",
  "image",
  "reset",
  "button",
]);
// Input types whose text entry supports a selection range. Email is not one:
// it supports select() but not selectionStart/End/setSelectionRange.
const SELECTION_TYPES = new Set(["text", "search", "url", "tel", "password"]);
function inputTypeOf(input: Pick<Element, "getAttribute">): string {
  const raw = asciiLowercaseFast(input.getAttribute("type") || "");
  return INPUT_TYPES.has(raw) ? raw : "text";
}
function ksPushInputText(el: Element, str: string): void {
  if (el[KEYED_BY_OBJECT]) return;
  try {
    // This updates the editor buffer without rewriting the value content attribute. Selectors can
    // see the value, but no attribute or child list of the page changes with each letter.
    if (dom.setInputText(el._id, str)) {
      markDamageNode(el._id);
      bumpMutationSeq("style");
    }
  } catch {}
}
function ksPushChecked(el: Element, checked: boolean): void {
  if (el[KEYED_BY_OBJECT]) return;
  try {
    dom.setCheckboxChecked(el._id, checked);
  } catch {}
  markDamageNode(el._id);
}
function ksStepArg(v: unknown): number {
  const n = Number(v);
  if (!Number.isFinite(n)) return 0;
  return n | 0;
}
function ksApplyStep(input: HTMLInputElement, n: number): void {
  const t = inputTypeOf(input);
  const step = input.getAttribute("step");
  const min = input.getAttribute("min");
  const max = input.getAttribute("max");
  const stepResult = computeStep(t, input.value, min, max, step, n, input.getAttribute("value"));
  if (stepResult.error) {
    throw new DOMException(
      "stepUp/stepDown: not supported on input[type=" + t + "] with step=" + (step || "default"),
      "InvalidStateError",
    );
  }
  if (stepResult.noop || stepResult.value === undefined) return;
  input.value = stepResult.value;
}
const RESANITIZE_ATTRS = new Set(["type", "multiple", "min", "max", "step", "value"]);
function ksAttrNeedsResanitize(el: Element, attrName: string): boolean {
  return RESANITIZE_ATTRS.has(attrName) && el.localName === "input";
}
function ksResanitizeInputValue(el: Element): void {
  const s = inputState.get(el._id);
  if (s && s.valueDirty && inputValueMode(inputTypeOf(el)) === "value") {
    s.value = ksSanitizeInputValue(el, s.value);
  }
  // The range-input path is string-valued; Element.value also covers meter values.
  if (inputTypeOf(el) === "range") ksPushInputText(el, el.value as string);
}
function ksCollapseSelectionStart(el: Element): void {
  const s = selectionState.get(el._id);
  if (!s) return;
  s.start = 0;
  s.end = 0;
  s.direction = "none";
  try {
    if (dom.setInputSelection(el._id, 0, 0)) {
      markDamageNode(el._id);
      bumpMutationSeq("paint");
    }
  } catch {}
}

function ksHandleInputTypeChange(el: Element, oldType: string): void {
  const s = inputStateOf(el);
  const oldMode = inputValueMode(oldType);
  const newMode = inputValueMode(inputTypeOf(el));
  if (oldMode !== newMode) {
    if (oldMode === "value" && (newMode === "default" || newMode === "default/on")) {
      if (s.valueDirty && s.value !== "") el.setAttribute("value", s.value);
    } else if ((oldMode === "default" || oldMode === "default/on") && newMode === "value") {
      s.value = el.getAttribute("value") ?? "";
      s.valueDirty = false;
    } else if (oldMode === "filename" && newMode !== "filename") {
      s.value = "";
      s.valueDirty = false;
    }
  }
  ksResanitizeInputValue(el);
  // Keep the wasm editor text in sync with the resanitized value when a dirty control changes type.
  if (s.valueDirty && newMode === "value") {
    ksPushInputText(el, s.value);
  }
  // A control that becomes selectable starts with its cursor at the beginning.
  // https://html.spec.whatwg.org/#the-input-element:attr-input-type-15
  if (!SELECTION_TYPES.has(oldType) && SELECTION_TYPES.has(inputTypeOf(el))) {
    ksCollapseSelectionStart(el);
  }
}
function ksSanitizeInputValue(
  input: Pick<Element, "getAttribute" | "hasAttribute">,
  raw: string,
): string {
  const t = inputTypeOf(input);
  return sanitizeValue(t, raw, {
    multiple: input.hasAttribute("multiple"),
    minAttr: input.getAttribute("min"),
    maxAttr: input.getAttribute("max"),
    stepAttr: input.getAttribute("step"),
  });
}
type InputValueMode = "default/on" | "filename" | "default" | "value";
function inputValueMode(type: string): InputValueMode {
  if (type === "checkbox" || type === "radio") return "default/on";
  if (type === "file") return "filename";
  if (
    type === "hidden" ||
    type === "submit" ||
    type === "reset" ||
    type === "image" ||
    type === "button"
  )
    return "default";
  return "value";
}

function uncheckSiblingRadios(input: Element, name: string): void {
  const myForm = resolveFormOwner(input);
  const doc = elementDocument(input);
  let scope: { querySelectorAll(selectors: string): Iterable<unknown> } = doc;
  try {
    const root = typeof input.getRootNode === "function" ? input.getRootNode() : null;
    // Element and fragment roots query their subtree; a Text root has none.
    if (root && "querySelectorAll" in root && typeof root.querySelectorAll === "function")
      scope = root;
  } catch {}
  let candidates: Iterable<unknown>;
  try {
    candidates = scope.querySelectorAll(`input[type=radio][name=${JSON.stringify(name)}]`);
  } catch {
    return;
  }
  for (const cand of candidates) {
    if (cand === input) continue;
    if (!isHtmlTag(cand, "input")) continue;
    if (resolveFormOwner(cand) !== myForm) continue;
    if (!cand.checked) continue;
    const s = inputStateOf(cand);
    s.checkedDirty = true;
    s.checked = false;
    ksPushChecked(cand, false);
  }
  bumpMutationSeq();
}

export {
  SELECTION_TYPES,
  adoptControlState,
  copyControlState,
  inputStateOf,
  inputTypeOf,
  inputValueMode,
  ksApplyStep,
  ksAttrNeedsResanitize,
  ksHandleInputTypeChange,
  ksPushChecked,
  ksPushInputText,
  ksResanitizeInputValue,
  ksSanitizeInputValue,
  ksStepArg,
  runCloneSteps,
  runCloneStepsDeep,
  storedInputState,
  uncheckSiblingRadios,
};
