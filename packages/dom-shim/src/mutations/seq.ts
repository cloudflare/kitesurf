// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Tracks DOM and paint mutation sequences and runs post-mutation hooks.

import { getInternalState } from "../internal-state.js";
import { ksInternals, nativeDateNow } from "../internals.js";
import {
  bumpSelectSeq,
  liveAdoptedWrapper,
  liveWrapper,
  postMutationHooks,
  selectSeq,
} from "../registries.js";
import type { CollectionSeqKind } from "../state.js";

/** Mutation categories let post-mutation hooks skip unrelated caches and work. */
export type MutationHint =
  | "text"
  | "data"
  | "paint"
  | "style"
  | { attribute: string; node?: number };

// Registered by element/inline-style.ts so attribute writes drop cached reads without a cycle.
let inlineStyleInvalidator: ((nodeId: number) => void) | null = null;

export function registerInlineStyleInvalidator(fn: (nodeId: number) => void): void {
  inlineStyleInvalidator = fn;
}

// Registered by element/element.ts so attribute writes drop cached flat lists without a cycle.
let attrFlatInvalidator: ((nodeId: number) => void) | null = null;

export function registerAttrFlatInvalidator(fn: (nodeId: number) => void): void {
  attrFlatInvalidator = fn;
}

let classSeq = 0;
let idSeq = 0;
let nameSeq = 0;
let formSeq = 0;
let labelSeq = 0;

function bumpAttributeSeq(attr: string): void {
  if (attr === "class") {
    classSeq = (classSeq + 1) | 0;
    return;
  }
  if (attr === "id") {
    idSeq = (idSeq + 1) | 0;
    return;
  }
  if (attr === "name") {
    nameSeq = (nameSeq + 1) | 0;
    return;
  }
  if (attr === "for") {
    labelSeq = (labelSeq + 1) | 0;
    return;
  }
  if (attr === "form" || attr === "type") {
    formSeq = (formSeq + 1) | 0;
    return;
  }
  if (attr === "selected" || attr === "disabled" || attr === "multiple" || attr === "size") {
    bumpSelectSeq();
    return;
  }
  if (attr.charCodeAt(0) === 0) {
    // Collision-encoded setAttributeNS keys are rare; refresh every attribute-sensitive list.
    classSeq = (classSeq + 1) | 0;
    idSeq = (idSeq + 1) | 0;
    nameSeq = (nameSeq + 1) | 0;
    formSeq = (formSeq + 1) | 0;
    labelSeq = (labelSeq + 1) | 0;
    bumpSelectSeq();
  }
}

export function collectionSeq(kind: CollectionSeqKind): number {
  const cs = getInternalState();
  switch (kind) {
    case "tree":
      return cs.childSeq | 0;
    case "class":
      return (cs.childSeq + classSeq) | 0;
    case "name":
      return (cs.childSeq + idSeq + nameSeq) | 0;
    case "form":
      return (cs.childSeq + idSeq + nameSeq + formSeq) | 0;
    case "label":
      return (cs.childSeq + idSeq + formSeq + labelSeq) | 0;
    case "select":
      return (cs.childSeq + selectSeq) | 0;
    default:
      return cs.mutationSeq | 0;
  }
}

export function exposedNamesSeq(kind: CollectionSeqKind): number {
  const cs = getInternalState();
  switch (kind) {
    case "tree":
    case "name":
      return (cs.childSeq + idSeq + nameSeq) | 0;
    case "class":
      return (cs.childSeq + classSeq + idSeq + nameSeq) | 0;
    case "form":
      return (cs.childSeq + idSeq + nameSeq + formSeq) | 0;
    case "label":
      return (cs.childSeq + idSeq + nameSeq + formSeq + labelSeq) | 0;
    case "select":
      return (cs.childSeq + selectSeq + idSeq + nameSeq) | 0;
    default:
      return cs.mutationSeq | 0;
  }
}

/** Advances mutation sequences, invalidates caches, and runs post-mutation hooks. */
export function bumpMutationSeq(hint?: MutationHint, attrsUnchanged = false): void {
  const cs = getInternalState();
  const v = (cs.mutationSeq | 0) + 1;
  cs.mutationSeq = v;
  if (hint === "paint") cs.paintNeutralSeq = (cs.paintNeutralSeq | 0) + 1;
  else cs.treeSeq = (cs.treeSeq | 0) + 1;
  if (typeof hint === "object") {
    bumpAttributeSeq(hint.attribute);
    if (typeof hint.node === "number") {
      attrFlatInvalidator?.(hint.node);
      if (!liveWrapper(hint.node) && liveAdoptedWrapper(hint.node)) {
        cs.attrSeq = (cs.attrSeq | 0) + 1;
      }
    } else if (!attrsUnchanged) {
      cs.attrSeq = (cs.attrSeq | 0) + 1;
    }
  } else if (
    hint !== "text" &&
    hint !== "data" &&
    hint !== "paint" &&
    hint !== "style" &&
    !attrsUnchanged
  ) {
    cs.attrSeq = (cs.attrSeq | 0) + 1;
  }
  if (typeof hint !== "object" && hint !== "data" && hint !== "paint" && hint !== "style") {
    cs.childSeq = (cs.childSeq | 0) + 1;
  }
  cs.lastMutationAt = nativeDateNow();
  if (typeof hint === "object") {
    if (hint.attribute === "style") {
      inlineStyleInvalidator?.(typeof hint.node === "number" ? hint.node : -1);
    }
  } else if (
    hint !== "text" &&
    hint !== "data" &&
    hint !== "paint" &&
    hint !== "style" &&
    !attrsUnchanged
  ) {
    inlineStyleInvalidator?.(-1);
  }
  for (const h of postMutationHooks) {
    try {
      h(hint);
    } catch {}
  }
}

// For a change of a parsed node. Its live lists come from the page's classes, which refresh them by
// the page's sequences. Nothing that the page shows is different.
export function noteParsedChange(isTreeChange = true, attribute?: string): void {
  const cs = getInternalState();
  cs.mutationSeq = (cs.mutationSeq | 0) + 1;
  if (isTreeChange) cs.childSeq = (cs.childSeq | 0) + 1;
  else if (attribute !== undefined) bumpAttributeSeq(attribute);
  cs.paintNeutralSeq = (cs.paintNeutralSeq | 0) + 1;
}

ksInternals.noteStyleChange = () => bumpMutationSeq("style");
ksInternals.noteFormChange = () => {
  formSeq = (formSeq + 1) | 0;
  bumpMutationSeq("style");
};

export function markDamageNode(nodeId: number): void {
  if (!Number.isFinite(nodeId) || nodeId < 0) return;
  const cs = getInternalState();
  cs.damageNodes.add(nodeId | 0);
}
