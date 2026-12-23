// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Markup setters, cloning, and range extraction are [CEReactions]: elements upgrade when the
// outermost operation returns so constructors see attributes and tree structure in place.

import { ksInternals } from "./internals.js";
import { dom, inScriptlessDocument, inTemplateContent } from "./state.js";

type ReactionBatch =
  | { kind: "tree"; ids: number[] }
  | { kind: "single"; node: object; tagName: string };

let depth = 0;
let batches: ReactionBatch[] = [];
let syncUpgradeSuppressDepth = 0;

export function withoutSyncCustomElementUpgrade<T>(run: () => T): T {
  syncUpgradeSuppressDepth++;
  try {
    return run();
  } finally {
    syncUpgradeSuppressDepth--;
  }
}

export function isSyncCustomElementUpgradeSuppressed(): boolean {
  return syncUpgradeSuppressDepth > 0;
}

function runBatch(batch: ReactionBatch): void {
  try {
    if (batch.kind === "tree") {
      ksInternals.upgradeParsedCustomElements?.(batch.ids);
    } else {
      ksInternals.upgradeCustomElement?.(batch.node, batch.tagName);
    }
  } catch {}
}

export function withCustomElementReactions<T>(run: () => T): T {
  depth++;
  try {
    return run();
  } finally {
    depth--;
    if (depth === 0 && batches.length > 0) {
      const pending = batches;
      batches = [];
      for (const batch of pending) runBatch(batch);
    }
  }
}

// PageScript installs the hook with its first definition, so a page without custom elements
// records nothing; a document with no browsing context has no registry to upgrade from.
export function recordParsedChildren(parent: { _id: number }): void {
  if (depth === 0 || typeof ksInternals.upgradeParsedCustomElements !== "function") return;
  if (inScriptlessDocument(parent) || inTemplateContent(parent)) return;
  batches.push({ kind: "tree", ids: Array.from(dom.childIds(parent._id)) });
}

export function recordClonedSubtree(root: { _id: number }): void {
  if (depth === 0 || typeof ksInternals.upgradeParsedCustomElements !== "function") return;
  batches.push({ kind: "tree", ids: [root._id] });
}

export function recordClonedElement(element: object, tagName: string): void {
  if (depth === 0 || typeof ksInternals.upgradeCustomElement !== "function") return;
  batches.push({ kind: "single", node: element, tagName });
}
