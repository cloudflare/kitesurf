// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Stores input dirty-state and runs form-control clone and attribute-change steps.

import { dom, elementDocument } from "../../state.js";
import { inputState, selectionState, type InputControlState } from "../../registries.js";
import { markDamageNode, bumpMutationSeq } from "../../mutations/seq.js";
import { computeStep, sanitizeValue } from "../../input-types.js";
import { markRuntimeCreatedScript, copyScriptStartedFlag } from "../../mutations/observer.js";
import { asciiLowercaseFast } from "../reflect.js";
import { resolveFormOwner } from "./listed.js";
import { isHtmlTag } from "../html-tag.js";
import { copyTemplateContent, isTemplateElement, type NodeBase } from "../../node-base.js";
import type { Element } from "../element.js";
import type { HTMLInputElement } from "./input.js";

type ShadowCloneHook = (
  source: NodeBase,
  target: NodeBase,
  cloneChild: (child: NodeBase) => NodeBase | null,
) => boolean;

let shadowCloneHook: ShadowCloneHook | null = null;

export function setShadowCloneHook(hook: ShadowCloneHook): void {
  shadowCloneHook = hook;
}

function runCloneStepsDeep(src: NodeBase | null, clone: NodeBase | null): void {
  if (!src || !clone) return;
  // A settled <template> moved its children into templateContentFragment, so wasm deepCloneNode
  // cloned an empty element; copy its content fragment into the clone's content per HTML §4.12.3.
  if (isTemplateElement(src._id)) {
    copyTemplateContent(src._id, clone._id, (child) => child.cloneNode(true), true);
    return;
  }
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
  if (shadowCloneHook) {
    shadowCloneHook(src, clone, (child) => {
      const cloned = child.cloneNode(true);
      return cloned instanceof Object && "_id" in cloned ? (cloned as NodeBase) : null;
    });
  }
  const tag = src.nodeName || src._info?.nodeName;
  if (tag === "SCRIPT") {
    try {
      markRuntimeCreatedScript(clone._id);
    } catch {}
    try {
      copyScriptStartedFlag(src, clone);
    } catch {}
  }
  if (tag === "INPUT") {
    const srcState = inputState.get(src._id);
    if (srcState) {
      const cloneState = inputStateOf(clone);
      cloneState.valueDirty = !!srcState.valueDirty;
      cloneState.value = srcState.value || "";
      cloneState.checkedDirty = !!srcState.checkedDirty;
      cloneState.checked = !!srcState.checked;
      cloneState.indeterminate = !!srcState.indeterminate;
      cloneState.userEdited = !!srcState.userEdited;
      if (cloneState.checkedDirty) {
        try {
          dom.setCheckboxChecked(clone._id, cloneState.checked);
        } catch {}
      }
    }
  } else if (tag === "TEXTAREA") {
    const srcState = inputState.get(src._id);
    if (srcState) {
      const cloneState = inputStateOf(clone);
      cloneState.valueDirty = !!srcState.valueDirty;
      cloneState.value = srcState.value || "";
    }
  }
}

function inputStateOf(input: Pick<Element, "_id">): InputControlState {
  const id = input._id;
  let s = inputState.get(id);
  if (!s) {
    s = {
      valueDirty: false,
      value: "",
      userEdited: false,
      checkedDirty: false,
      checked: false,
    };
    inputState.set(id, s);
  }
  return s;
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
  try {
    // This updates the editor buffer without rewriting the value content attribute.
    if (dom.setInputText(el._id, str)) {
      markDamageNode(el._id);
      bumpMutationSeq();
    }
  } catch {}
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
      bumpMutationSeq();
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
    try {
      dom.setCheckboxChecked(cand._id, false);
      markDamageNode(cand._id);
    } catch {}
  }
  bumpMutationSeq();
}

export {
  SELECTION_TYPES,
  inputStateOf,
  inputTypeOf,
  inputValueMode,
  ksApplyStep,
  ksAttrNeedsResanitize,
  ksHandleInputTypeChange,
  ksPushInputText,
  ksResanitizeInputValue,
  ksSanitizeInputValue,
  ksStepArg,
  runCloneSteps,
  runCloneStepsDeep,
  uncheckSiblingRadios,
};
