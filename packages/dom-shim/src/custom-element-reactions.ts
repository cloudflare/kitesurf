// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Custom element callbacks and the upgrades of parsed elements wait for the end of the operation
// that caused them, so they see the finished tree. Each element runs all of its own in one go.

import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { ELEMENT_NODE } from "./constants.js";
import { ksInternals } from "./internals.js";
import { hasParsedHandle, liveWrapper, type ParsedSource } from "./registries.js";
import { dom, inScriptlessDocument } from "./state.js";

type Reaction = () => void;

let depth = 0;
let parsed: number[][] = [];
let queued: object[] = [];
// Outlives the operation: a callback that touches an element with callbacks still waiting runs
// those first, inside its own operation.
const reactionsOf = new WeakMap<object, Reaction[]>();

export function withCustomElementReactions<T>(run: () => T): T {
  depth++;
  try {
    return run();
  } finally {
    endOperation();
  }
}

function endOperation(): void {
  depth--;
  if (depth === 0) runReactions();
}

// For a step that must be complete before the operation around it goes on. Page code, such as an
// inserted script, has to find what its own operations cause done when they return.
export function runAsOwnOperation(run: () => void): void {
  if (depth === 0) return run();
  const outer = { depth, parsed, queued };
  depth = 0;
  parsed = [];
  queued = [];
  try {
    run();
  } finally {
    ({ depth, parsed, queued } = outer);
  }
}

function attempt(run: Reaction): void {
  try {
    run();
  } catch {}
}

// The elements of parsed markup exist before the operation changes the tree, so their upgrades
// come first, also before the callbacks of what the markup replaced.
function runReactions(): void {
  if (parsed.length === 0 && queued.length === 0) return;
  const batches = parsed;
  const elements = queued;
  parsed = [];
  queued = [];
  for (const ids of batches) attempt(() => ksInternals.upgradeParsedCustomElements?.(ids));
  for (const element of elements) {
    const waiting = reactionsOf.get(element);
    for (let next = waiting?.shift(); next; next = waiting?.shift()) attempt(next);
  }
}

ksInternals.queueReactions = (element, reactions) => {
  withCustomElementReactions(() => {
    const waiting = reactionsOf.get(element);
    if (waiting) waiting.push(...reactions);
    else reactionsOf.set(element, [...reactions]);
    queued.push(element);
  });
};

// Makes methods and setters of an interface one operation each, whatever other methods they use.
// Method shorthand, because a DOM method has no prototype property and is no constructor.
export function deferReactions(proto: object, names: readonly string[]): void {
  for (const name of names) {
    const member = Object.getOwnPropertyDescriptor(proto, name);
    const kind = member?.set ? "set" : "value";
    const operation: unknown = member?.[kind];
    if (typeof operation !== "function") throw new TypeError(`dom-shim: no ${name} to defer`);
    const { deferred } = {
      deferred(this: unknown): unknown {
        // Without a definition nothing can wait. If a script defines one midway, define() upgrades
        // at once, and what changes the tree after it is an operation of its own.
        if (!ksInternals.upgradeParsedCustomElements) return operation.apply(this, arguments);
        depth++;
        try {
          return operation.apply(this, arguments);
        } finally {
          endOperation();
        }
      },
    };
    Object.defineProperties(deferred, {
      name: { value: operation.name },
      length: { value: operation.length },
    });
    Object.defineProperty(proto, name, { ...member, [kind]: deferred });
  }
}

// PageScript installs the hook with its first definition, so a page without custom elements
// records nothing; a document with no browsing context has no registry to upgrade from.
export function recordParsedChildren(parent: { _id: number }): void {
  if (depth === 0 || typeof ksInternals.upgradeParsedCustomElements !== "function") return;
  if (inScriptlessDocument(parent)) return;
  parsed.push(Array.from(dom.childIds(parent._id)));
}

let suppressedCloneUpgrades = 0;

export function enterSuppressedCloneUpgrades(): void {
  suppressedCloneUpgrades++;
}

export function leaveSuppressedCloneUpgrades(): void {
  suppressedCloneUpgrades--;
}

// A created element is constructed at once, so its constructor has run when the page gets it. An
// error of the page's own code must not reach the caller.
export function upgradeCreated(element: object, tagName: string, mayHaveIs = false): void {
  if (suppressedCloneUpgrades > 0) return;
  const upgrade = ksInternals.upgradeCustomElement;
  if (upgrade) attempt(() => runAsOwnOperation(() => upgrade(element, tagName, mayHaveIs)));
}

// Whether a script created an element with an `is` value, so that only then a copy asks for one.
// Markup has it as an attribute, which copies have anyway.
let hasIsValues = false;

export function setIsValue(id: number, is: string): void {
  hasIsValues = true;
  dom.setIsValue(id, is);
}

// A node that moves into another document is a copy to the core, made from its name and attributes.
// The value is in neither.
export function carryIsValue(from: DomHandle, fromId: number, to: DomHandle, toId: number): void {
  const is = hasIsValues ? from.isValue(fromId) : undefined;
  if (is !== undefined) to.setIsValue(toId, is);
}

interface CopiedElement {
  readonly _id: number;
  readonly localName: string;
}

// A copy gets its `is` after its creation, like its attributes. Only that can make a built-in
// element custom, so other pages skip the upgrade.
export function upgradeCopied(source: { readonly _id: number }, copy: CopiedElement): void {
  if (hasIsValues && !hasParsedHandle(source)) {
    const is = dom.isValue(source._id);
    if (is !== undefined) dom.setIsValue(copy._id, is);
  }
  if (ksInternals.isCustomizedBuiltin) upgradeCreated(copy, copy.localName, true);
}

interface TreeNode {
  readonly _id: number;
  readonly nodeType: number;
  readonly isConnected: boolean;
}

// An element without a wrapper never ran a constructor, so it has no callbacks. Making a wrapper
// here would keep it for nothing.
function wrappedCandidates(rootId: number): object[] {
  const elements: object[] = [];
  const is = ksInternals.isCustomizedBuiltin ? "*" : "";
  for (const id of dom.customElementCandidates(rootId, true, "", is)) {
    const element = liveWrapper(id);
    if (element) elements.push(element);
  }
  return elements;
}

// These run before the tree changes, while it still tells whether a node is connected. A page can
// replace isConnected and localName, and an error from there must not stop the change.
export function queueDisconnected(node: TreeNode): void {
  const hook = ksInternals.queueDisconnected;
  if (!hook || node.nodeType !== ELEMENT_NODE) return;
  attempt(() => {
    if (node.isConnected) hook(wrappedCandidates(node._id), node._id);
  });
}

export function queueDisconnectedChildren(parent: TreeNode): void {
  const hook = ksInternals.queueDisconnected;
  if (!hook) return;
  attempt(() => {
    if (!parent.isConnected) return;
    for (const id of dom.childIds(parent._id)) hook(wrappedCandidates(id), id);
  });
}

export function queueAdopted(node: TreeNode, from: object | null, to: object): void {
  const hook = ksInternals.queueAdopted;
  if (!hook || from === to || !(node._id >= 0)) return;
  attempt(() => hook(wrappedCandidates(node._id), from, to));
}

// The page's custom elements in a parsed document, from a node down. The walks above only know the
// nodes of the page.
function customUnder({ handle, custom }: ParsedSource, rootId: number): object[] {
  const isUnder = (element: object): boolean =>
    handle.isInclusiveAncestor(rootId, Number(Reflect.get(element, "_id")));
  return Array.from(custom ?? []).filter(isUnder);
}

export function queueParsedRemoval(source: ParsedSource, rootId: number): void {
  if (!source.custom) return;
  attempt(() => ksInternals.queueDisconnected?.(customUnder(source, rootId), rootId));
}

export function queueParsedAdoption(
  source: ParsedSource,
  rootId: number,
  from: unknown,
  to: object,
): void {
  if (!source.custom) return;
  attempt(() => ksInternals.queueAdopted?.(customUnder(source, rootId), from, to));
}

export function queueParsedInsertion(source: ParsedSource, rootId: number): void {
  if (!source.custom) return;
  attempt(() => ksInternals.queueConnected?.(customUnder(source, rootId)));
}
