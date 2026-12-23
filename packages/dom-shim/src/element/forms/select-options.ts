// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Resolves option lists and selectedness for select controls.

import { dom, isElementNode } from "../../state.js";
import {
  SelectednessWeakMap,
  optionSelected,
  parsedOptionSelected,
  type Selectedness,
} from "../../registries.js";
import { bumpMutationSeq, collectionSeq, noteParsedChange } from "../../mutations/seq.js";
import { KEYED_BY_OBJECT } from "../../node-base.js";
import { isHtmlTag } from "../html-tag.js";
import type { Element } from "../element.js";
import type { HTMLOptionElement, HTMLSelectElement } from "./select.js";

function isOptionEffectivelyDisabled(option: HTMLOptionElement | null | undefined): boolean {
  if (!option) return true;
  if (option.disabled) return true;
  let p = option.parentNode;
  while (p) {
    // Any element named optgroup or select counts, in any namespace.
    if (isElementNode(p) && p.localName === "optgroup" && p.disabled) return true;
    if (isElementNode(p) && p.localName === "select") break;
    p = p.parentNode;
  }
  return false;
}
function selectOptions(select: Element): HTMLOptionElement[] {
  const out: HTMLOptionElement[] = [];
  const walk = (node: Element) => {
    const kids = node.children;
    if (!kids) return;
    for (let i = 0; i < kids.length; i++) {
      const child = kids[i];
      if (isHtmlTag(child, "option")) {
        out.push(child);
      } else if (isHtmlTag(child, "optgroup")) {
        walk(child);
      }
    }
  };
  walk(select);
  return out;
}
function selectOptionAt(select: Element, index: number): HTMLOptionElement | null {
  if (index < 0) return null;
  let seen = 0;
  let found: HTMLOptionElement | null = null;
  const walk = (node: Element): boolean => {
    for (let child = node.firstElementChild; child; child = child.nextElementSibling) {
      if (isHtmlTag(child, "option")) {
        if (seen === index) {
          found = child;
          return true;
        }
        seen++;
      } else if (isHtmlTag(child, "optgroup")) {
        if (walk(child)) return true;
      }
    }
    return false;
  };
  walk(select);
  return found;
}
function selectOptionIndex(select: Element, target: HTMLOptionElement): number {
  let seen = 0;
  let found = -1;
  const walk = (node: Element): boolean => {
    for (let child = node.firstElementChild; child; child = child.nextElementSibling) {
      if (isHtmlTag(child, "option")) {
        if (child === target) {
          found = seen;
          return true;
        }
        seen++;
      } else if (isHtmlTag(child, "optgroup")) {
        if (walk(child)) return true;
      }
    }
    return false;
  };
  walk(select);
  return found;
}
const selectClearedWith = new SelectednessWeakMap<object, readonly object[]>();
function storeSelectedness(option: HTMLOptionElement, state: Selectedness): void {
  if (option[KEYED_BY_OBJECT]) parsedOptionSelected.set(option, state);
  else optionSelected.set(option._id, state);
}
function clearOptionSelectedness(option: HTMLOptionElement): void {
  const state = option[KEYED_BY_OBJECT]
    ? parsedOptionSelected.get(option)
    : optionSelected.get(option._id);
  storeSelectedness(option, { selected: false, dirty: state?.dirty ?? false });
}
function explicitlySelected(option: HTMLOptionElement): boolean {
  const isParsed = option[KEYED_BY_OBJECT];
  const state = isParsed ? parsedOptionSelected.get(option) : optionSelected.get(option._id);
  return state ? state.selected : option.hasAttribute("selected");
}
function ownerSelectOf(option: Element): HTMLSelectElement | null {
  let p = option.parentNode;
  if (isHtmlTag(p, "optgroup")) p = p.parentNode;
  return isHtmlTag(p, "select") ? p : null;
}
function singleSelectChoice(
  select: HTMLSelectElement,
  opts: HTMLOptionElement[] = selectOptions(select),
): HTMLOptionElement | null {
  let last: HTMLOptionElement | null = null;
  for (const o of opts) if (explicitlySelected(o)) last = o;
  if (last || select.size > 1) return last;
  // Preserve an explicit empty selection until the option list changes.
  const cleared = selectClearedWith.get(select);
  if (cleared) {
    if (cleared.length === opts.length && cleared.every((o, i) => o === opts[i])) return null;
    selectClearedWith.delete(select);
  }
  for (const o of opts) if (!isOptionEffectivelyDisabled(o)) return o;
  return null;
}
const singleChoiceCache = new WeakMap<object, { seq: number; choice: { _id?: number } | null }>();
function cachedSingleSelectChoice(select: HTMLSelectElement): { _id?: number } | null {
  const seq = collectionSeq("select");
  const hit = singleChoiceCache.get(select);
  if (hit && hit.seq === seq) return hit.choice;
  const choice = singleSelectChoice(select);
  singleChoiceCache.set(select, { seq, choice });
  return choice;
}
function selectedOptionsOf(
  select: HTMLSelectElement,
  opts: HTMLOptionElement[] = selectOptions(select),
): HTMLOptionElement[] {
  if (select.multiple) return opts.filter(explicitlySelected);
  const chosen = singleSelectChoice(select, opts);
  return chosen ? [chosen] : [];
}

function resyncSelectLabel(select: Element | null, chosen?: HTMLOptionElement | null): void {
  if (!isHtmlTag(select, "select")) return;
  if (select[KEYED_BY_OBJECT]) {
    noteParsedChange(false);
    return;
  }
  // A select without a selection shows no label, even when it has options.
  const selected = chosen !== undefined ? chosen : (selectedOptionsOf(select)[0] ?? null);
  const text = selected?.textContent ?? null;
  try {
    dom.setSelectLabel(select._id, text);
    bumpMutationSeq("style");
  } catch {}
}

export {
  cachedSingleSelectChoice,
  clearOptionSelectedness,
  explicitlySelected,
  isOptionEffectivelyDisabled,
  ownerSelectOf,
  resyncSelectLabel,
  selectClearedWith,
  selectOptionAt,
  selectOptionIndex,
  selectOptions,
  selectedOptionsOf,
  storeSelectedness,
};
