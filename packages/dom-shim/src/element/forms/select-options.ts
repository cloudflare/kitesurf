// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Resolves option lists and selectedness for select controls.

import { dom, isElementNode, registerDocumentResetHook } from "../../state.js";
import { MAX_NODE_ANCESTOR_HOPS, TEXT_NODE } from "../../constants.js";
import { SelectednessWeakMap, optionSelected, selectednessWrites } from "../../registries.js";
import { getInternalState } from "../../internal-state.js";
import { bumpMutationSeq } from "../../mutations/seq.js";
import { NodeBase, dropUnwrappedSubtrees } from "../../node-base.js";
import { declaredElementNamespace, htmlInterfaceTag, isHtmlTag } from "../html-tag.js";
import type { Element } from "../element.js";
import type { HTMLOptionElement, HTMLSelectElement } from "./select.js";

// Bounds every descendant and ancestor walk here so a pathological tree cannot exhaust the
// stack or the CPU. HTML's own limits are the tree, so exceeding this is already broken markup.
const MAX_DESCENDANT_NODES = 100_000;

// The tags the option list algorithm stops at that have no typed interface in HtmlTagMap.
function isHtmlNamed(node: NodeBase | null | undefined, name: string): boolean {
  if (!node || !isElementNode(node)) return false;
  return htmlInterfaceTag(node.localName, declaredElementNamespace(node._id, node._info)) === name;
}

function parentNodeOf(node: NodeBase): NodeBase | null {
  const parent = node.parentNode;
  return parent instanceof NodeBase ? parent : null;
}

// An option is disabled when its own disabled attribute is present, or when the nearest ancestor
// among optgroup, select, hr, datalist and option is an optgroup with a disabled attribute.
// https://html.spec.whatwg.org/#concept-option-disabled
function isOptionEffectivelyDisabled(option: HTMLOptionElement | null | undefined): boolean {
  if (!option) return true;
  if (option.hasAttribute("disabled")) return true;
  let p = parentNodeOf(option);
  let hops = 0;
  while (p && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (!isElementNode(p)) return false;
    if (isHtmlTag(p, "optgroup")) return p.disabled;
    if (
      isHtmlTag(p, "select") ||
      isHtmlTag(p, "option") ||
      isHtmlNamed(p, "hr") ||
      isHtmlNamed(p, "datalist")
    ) {
      return false;
    }
    p = parentNodeOf(p);
  }
  return false;
}

// The list of options: descendants in tree order, not descending into a nested select, hr,
// option, datalist, selectedcontent, or an optgroup inside another optgroup.
// https://html.spec.whatwg.org/#concept-select-option-list
function pushOptionWalkChildren(
  stack: { node: Element; insideOptgroup: boolean }[],
  parent: Element,
  insideOptgroup: boolean,
): void {
  const kids = parent.children;
  if (!kids) return;
  for (let i = kids.length - 1; i >= 0; i--) {
    const child = kids[i];
    if (child) stack.push({ node: child, insideOptgroup });
  }
}

function selectOptions(select: Element): HTMLOptionElement[] {
  const out: HTMLOptionElement[] = [];
  const stack: { node: Element; insideOptgroup: boolean }[] = [];
  pushOptionWalkChildren(stack, select, false);
  let visited = 0;
  while (stack.length > 0) {
    if (++visited > MAX_DESCENDANT_NODES) break;
    const entry = stack.pop();
    if (!entry) break;
    const node = entry.node;
    if (isHtmlTag(node, "option")) {
      out.push(node);
      continue;
    }
    if (isHtmlTag(node, "optgroup")) {
      if (!entry.insideOptgroup) pushOptionWalkChildren(stack, node, true);
      continue;
    }
    if (
      isHtmlTag(node, "select") ||
      isHtmlNamed(node, "hr") ||
      isHtmlNamed(node, "datalist") ||
      isHtmlNamed(node, "selectedcontent")
    ) {
      continue;
    }
    pushOptionWalkChildren(stack, node, entry.insideOptgroup);
  }
  return out;
}

// The select element's display size: the size attribute when it parses above zero, otherwise 4
// for a multiple select and 1 for a single one.
// https://html.spec.whatwg.org/#concept-select-size
function selectDisplaySize(select: HTMLSelectElement): number {
  const size = select.size;
  if (size > 0) return size;
  return select.multiple ? 4 : 1;
}

const selectClearedWith = new SelectednessWeakMap<object, readonly object[]>();

function explicitlySelected(option: HTMLOptionElement): boolean {
  const state = optionSelected.get(option._id);
  if (state) return state.selected;
  return option.getAttributeNS(null, "selected") !== null;
}

function setOptionSelectedness(
  option: HTMLOptionElement,
  selected: boolean,
  dirty?: boolean,
): void {
  const state = optionSelected.get(option._id);
  optionSelected.set(option._id, { selected, dirty: dirty ?? state?.dirty ?? false });
}

function deselectOtherOptions(select: HTMLSelectElement, keep: HTMLOptionElement): void {
  for (const o of selectOptions(select)) {
    if (o === keep) continue;
    setOptionSelectedness(o, false);
  }
}

// The nearest ancestor select, or null when a datalist, hr, option or selectedcontent ancestor
// intervenes, or when a second optgroup ancestor sits between the element and the select.
// https://html.spec.whatwg.org/#select-concept-nearest-ancestor-select
function ownerSelectOf(element: Element): HTMLSelectElement | null {
  let p = parentNodeOf(element);
  let hops = 0;
  let seenOptgroup = false;
  while (p && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (!isElementNode(p)) return null;
    if (isHtmlTag(p, "select")) return p;
    if (
      isHtmlTag(p, "option") ||
      isHtmlNamed(p, "datalist") ||
      isHtmlNamed(p, "hr") ||
      isHtmlNamed(p, "selectedcontent")
    ) {
      return null;
    }
    if (isHtmlTag(p, "optgroup")) {
      if (seenOptgroup) return null;
      seenOptgroup = true;
    }
    p = parentNodeOf(p);
  }
  return null;
}

// Fast-path guard so pages with zero <select> elements pay one boolean check on every DOM
// insert/remove instead of walking up to 4096 ancestors. Checked once per document for initial
// parser-created <select>s, and latched true whenever HTMLSelectElement is constructed or
// innerHTML sees a select tag.
let initialSelectChecked = false;
let anySelectPresent = false;
registerDocumentResetHook(() => {
  initialSelectChecked = false;
  anySelectPresent = false;
});

function markSelectPresent(): void {
  anySelectPresent = true;
}

function mayHaveSelectInDocument(node: NodeBase): boolean {
  if (anySelectPresent) return true;
  if (isHtmlTag(node, "select") || isHtmlTag(node, "optgroup") || isHtmlTag(node, "option")) {
    anySelectPresent = true;
    return true;
  }
  if (!initialSelectChecked) {
    initialSelectChecked = true;
    try {
      if (dom.querySelectorAll("select").length > 0) {
        anySelectPresent = true;
        return true;
      }
    } catch {
      return true;
    }
  }
  return false;
}

// The nearest ancestor select of a mutated node, or null when the mutation cannot change a
// select's option list. The hub passes the mutated parent; an option node itself is tolerated so
// the hook still finds its owner if a caller passes the inserted or removed child.
function selectOwnerOfNode(node: NodeBase): HTMLSelectElement | null {
  if (!isElementNode(node)) return null;
  if (!mayHaveSelectInDocument(node)) return null;
  let p: NodeBase | null = node;
  let hops = 0;
  let first = true;
  while (p && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (isHtmlTag(p, "select")) return p;
    if (isHtmlTag(p, "option")) return first ? ownerSelectOf(p) : null;
    if (isHtmlNamed(p, "datalist") || isHtmlNamed(p, "hr") || isHtmlNamed(p, "selectedcontent")) {
      return null;
    }
    p = parentNodeOf(p);
    first = false;
  }
  return null;
}

function hasOptgroupAncestorBeforeSelect(option: Element, select: HTMLSelectElement): boolean {
  let p = parentNodeOf(option);
  let hops = 0;
  while (p && hops++ < MAX_NODE_ANCESTOR_HOPS) {
    if (p === select) return false;
    if (isHtmlTag(p, "optgroup")) return true;
    p = parentNodeOf(p);
  }
  return false;
}

function singleSelectChoice(
  select: HTMLSelectElement,
  opts: HTMLOptionElement[] = selectOptions(select),
): HTMLOptionElement | null {
  let last: HTMLOptionElement | null = null;
  for (const o of opts) if (explicitlySelected(o)) last = o;
  if (last) return last;
  // A display size above 1 allows no option to be selected at all.
  if (selectDisplaySize(select) > 1) return null;
  // Preserve an explicit empty selection until the option list or its selectedness changes.
  const cleared = selectClearedWith.get(select);
  if (cleared) {
    if (cleared.length === opts.length && cleared.every((o, i) => o === opts[i])) return null;
    selectClearedWith.delete(select);
  }
  for (const o of opts) if (!isOptionEffectivelyDisabled(o)) return o;
  return null;
}

// Selectedness writes do not advance mutationSeq, so cache invalidation also tracks them.
const singleChoiceCache = new WeakMap<
  object,
  { seq: number; writes: number; choice: { _id?: number } | null }
>();
function cachedSingleSelectChoice(select: HTMLSelectElement): { _id?: number } | null {
  const seq = getInternalState().mutationSeq | 0;
  const hit = singleChoiceCache.get(select);
  if (hit && hit.seq === seq && hit.writes === selectednessWrites) return hit.choice;
  const choice = singleSelectChoice(select);
  singleChoiceCache.set(select, { seq, writes: selectednessWrites, choice });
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

// The placeholder label option: the first option in the list, with an empty value, and no
// optgroup ancestor between it and the select. A multiple select has none.
// https://html.spec.whatwg.org/#placeholder-label-option
function placeholderLabelOptionOf(select: HTMLSelectElement): HTMLOptionElement | null {
  if (select.multiple || selectDisplaySize(select) !== 1) return null;
  const first = selectOptions(select)[0];
  if (!first) return null;
  if (first.value !== "") return null;
  if (hasOptgroupAncestorBeforeSelect(first, select)) return null;
  return first;
}

// https://html.spec.whatwg.org/#the-select-element:constraint-validation
function isSelectValueMissing(select: HTMLSelectElement): boolean {
  if (!select.required) return false;
  const selected = selectedOptionsOf(select);
  if (selected.length === 0) return true;
  const placeholder = placeholderLabelOptionOf(select);
  return placeholder !== null && selected.length === 1 && selected[0] === placeholder;
}

// The selectedness setting algorithm: keep only the last option in tree order whose selectedness
// is true, and select the first enabled option when a display size of 1 would otherwise leave the
// select with none. Dirtiness is never touched.
// https://html.spec.whatwg.org/#selectedness-setting-algorithm
function resetSelectSelectedness(
  select: HTMLSelectElement,
  precomputedOpts?: HTMLOptionElement[],
): void {
  selectClearedWith.delete(select);
  const opts = precomputedOpts ?? selectOptions(select);
  if (!select.multiple) {
    let last: HTMLOptionElement | null = null;
    for (const o of opts) {
      if (!explicitlySelected(o)) continue;
      if (last) setOptionSelectedness(last, false);
      last = o;
    }
    if (!last && selectDisplaySize(select) === 1) {
      for (const o of opts) {
        if (isOptionEffectivelyDisabled(o)) continue;
        setOptionSelectedness(o, true);
        break;
      }
    }
  }
  resyncSelectLabel(select, opts);
}

// The option list a select had at the last tree mutation. An option that appears here for the
// first time was inserted, and an inserted option whose selectedness is true clears the others in
// a single select. https://html.spec.whatwg.org/#the-select-element:the-option-element-6
const selectOptionSnapshot = new WeakMap<object, readonly number[]>();

function onSelectTreeMutation(node: NodeBase, inserted?: NodeBase | readonly NodeBase[]): void {
  const select = selectOwnerOfNode(node);
  if (!select) return;
  const opts = selectOptions(select);
  const previous = selectOptionSnapshot.get(select);
  selectOptionSnapshot.set(
    select,
    opts.map((o) => o._id),
  );
  if (
    previous === undefined &&
    inserted !== undefined &&
    !select.multiple &&
    selectDisplaySize(select) === 1
  ) {
    // A parser-populated single select had already implicitly selected its first enabled option
    // before any JS mutation ran; preserve that selection when an unselected option is prepended.
    const insertedList = Array.isArray(inserted) ? inserted : [inserted];
    const preexisting = opts.filter((o) => !insertedList.some((c) => o === c || c.contains(o)));
    const anyExplicit = opts.some((o) => explicitlySelected(o));
    if (!anyExplicit && preexisting.length > 0 && preexisting.length < opts.length) {
      for (const o of preexisting) {
        if (!isOptionEffectivelyDisabled(o)) {
          setOptionSelectedness(o, true);
          break;
        }
      }
    }
  }
  if (previous !== undefined && !select.multiple) {
    const known = new Set<number>(previous);
    for (const o of opts) {
      if (known.has(o._id) || !explicitlySelected(o)) continue;
      deselectOtherOptions(select, o);
    }
  }
  resetSelectSelectedness(select, opts);
}

function resyncSelectLabel(select: Element | null, precomputedOpts?: HTMLOptionElement[]): void {
  if (!isHtmlTag(select, "select")) return;
  const opts = precomputedOpts ?? selectOptions(select);
  let chosen: HTMLOptionElement | null = null;
  chosen = selectedOptionsOf(select, opts)[0] ?? null;
  if (!chosen && opts.length > 0) chosen = opts[0];
  const text = chosen ? chosen.textContent || "" : null;
  let removedLabelId = -1;
  if (!text) {
    const ids = Array.from<number>(dom.childIds(select._id));
    const lastId = ids.at(-1);
    if (lastId !== undefined) {
      try {
        if (dom.nodeInfo(lastId)?.nodeType === TEXT_NODE) removedLabelId = lastId;
      } catch {}
    }
  }
  try {
    dom.setSelectLabel(select._id, text);
    if (removedLabelId >= 0) dropUnwrappedSubtrees([removedLabelId]);
    bumpMutationSeq();
  } catch {}
}

export {
  MAX_DESCENDANT_NODES,
  cachedSingleSelectChoice,
  deselectOtherOptions,
  explicitlySelected,
  isOptionEffectivelyDisabled,
  isSelectValueMissing,
  markSelectPresent,
  onSelectTreeMutation,
  ownerSelectOf,
  placeholderLabelOptionOf,
  resetSelectSelectedness,
  resyncSelectLabel,
  selectClearedWith,
  selectDisplaySize,
  selectOptions,
  selectedOptionsOf,
  setOptionSelectedness,
};
