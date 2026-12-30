// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Records observed DOM mutations, validates observer options, and batches callback delivery.

import type * as Idl from "../idl/types.generated.js";
import { ksGlobal, dom, nodeFor, registerDocumentResetHook } from "../state.js";
import { hostIdToDoc, moPendingObservers, linkLoadFired, parsedHandle } from "../registries.js";
import { getInternalState } from "../internal-state.js";
import { runAsOwnOperation } from "../custom-element-reactions.js";
import { KsEvent } from "../events/event.js";
import { isEventListenerAllowed } from "../events/dispatch.js";
import { ATTRIBUTE_NODE, DOCUMENT_FRAGMENT_NODE } from "../constants.js";
import type { NodeBase } from "../node-base.js";

const REL_LOADABLE = /(?:^|\s)(?:stylesheet|preload|modulepreload)(?:\s|$)/i;

// Observer delivery is the engine's microtask, not the page's: a queueMicrotask polyfill built on a
// MutationObserver would otherwise wait on this delivery, which waits on the polyfill.
export const queueEngineMicrotask: ((task: () => void) => void) | null =
  typeof queueMicrotask === "function" ? queueMicrotask.bind(globalThis) : null;

type MutationKind = "attributes" | "characterData" | "childList";

interface NormalizedObserverOptions {
  attributes: boolean;
  childList: boolean;
  characterData: boolean;
  subtree: boolean;
  attributeOldValue: boolean;
  characterDataOldValue: boolean;
  attributeFilter?: unknown[];
}

interface ObserverRegistration {
  observer: MutationObserverImpl;
  targetId: number;
  options: NormalizedObserverOptions;
}

type LinkishNode = {
  _id?: unknown;
  nodeType?: unknown;
  tagName?: unknown;
  localName?: unknown;
  href?: unknown;
  nonce?: unknown;
  isConnected?: unknown;
  textContent?: unknown;
  getAttribute?: (name: string) => unknown;
  hasAttribute?: (name: string) => boolean;
  getRootNode?: (options?: { composed?: boolean }) => unknown;
  dispatchEvent?: Idl.EventTarget["dispatchEvent"];
  querySelectorAll?: (sel: string) => ArrayLike<LinkishNode>;
};

// A <track> resource starts loading when the element joins the document; the media
// module owns the fetch and cue state, so this only forwards the element.
function notifyTrackInserts(insertedNode: LinkishNode, nested: LinkishNode[]): void {
  const hook = getInternalState().afterTrackInsert;
  if (typeof hook !== "function") return;
  const fire = (el: LinkishNode): void => {
    try {
      hook(el);
    } catch {}
  };
  try {
    if (String(insertedNode.tagName ?? "").toUpperCase() === "TRACK") fire(insertedNode);
    for (const el of nested) fire(el);
  } catch {}
}

function notifyLinkInserts(insertedNode: LinkishNode, nested: LinkishNode[]): void {
  const fire = (el: LinkishNode): void => {
    try {
      const rel = (typeof el.getAttribute === "function" && el.getAttribute("rel")) || "";
      if (!REL_LOADABLE.test(String(rel))) return;
      let id = NaN;
      let href = "";
      try {
        id = Number(el._id);
        href = String(el.href ?? "");
      } catch {}
      if (
        String(rel).toLowerCase().split(/\s+/).includes("stylesheet") &&
        !(typeof el.getAttribute === "function" && el.getAttribute("media")) &&
        /^(?:https?:|data:)/i.test(href)
      )
        return;
      if (Number.isFinite(id)) linkLoadFired.set(id, { href, load: 0 });
      queueMicrotask(() => {
        let live = false;
        let nowHref = "";
        try {
          live = el.isConnected === true;
          nowHref = String(el.href ?? "");
        } catch {}
        if (!live || nowHref !== href) {
          if (Number.isFinite(id) && linkLoadFired.get(id)?.href === href) {
            linkLoadFired.delete(id);
          }
          return;
        }
        try {
          if (typeof el.dispatchEvent === "function") {
            el.dispatchEvent(new KsEvent("load"));
          }
        } catch {}
      });
    } catch {}
  };
  try {
    if (String(insertedNode.tagName ?? "").toUpperCase() === "LINK") fire(insertedNode);
    for (const el of nested) fire(el);
  } catch {}
}

// Lets makeRecord construct records; pages can't.
const RECORD_TOKEN = Symbol("kitesurfMutationRecord");

// addedNodes and removedNodes are arrays (idl/type-gaps.json).
export class MutationRecord implements Idl.MutationRecord {
  readonly #type: MutationKind;
  readonly #target: Idl.Node;
  readonly #addedNodes: NodeBase[];
  readonly #removedNodes: NodeBase[];
  readonly #previousSibling: NodeBase | null;
  readonly #nextSibling: NodeBase | null;
  readonly #attributeName: string | null;
  readonly #attributeNamespace: string | null;
  readonly #oldValue: string | null;
  // eslint-disable-next-line max-params -- Positional fields avoid per-record extras objects.
  constructor(
    token: symbol,
    type: MutationKind,
    target: Idl.Node,
    addedNodes: NodeBase[],
    removedNodes: NodeBase[],
    previousSibling: NodeBase | null,
    nextSibling: NodeBase | null,
    attributeName: string | null,
    attributeNamespace: string | null,
    oldValue: string | null,
  ) {
    if (token !== RECORD_TOKEN) throw new TypeError("Illegal constructor");
    this.#type = type;
    this.#target = target;
    this.#addedNodes = addedNodes;
    this.#removedNodes = removedNodes;
    this.#previousSibling = previousSibling;
    this.#nextSibling = nextSibling;
    this.#attributeName = attributeName;
    this.#attributeNamespace = attributeNamespace;
    this.#oldValue = oldValue;
  }
  get type() {
    return this.#type;
  }
  get target() {
    return this.#target;
  }
  get addedNodes(): NodeBase[] {
    return this.#addedNodes;
  }
  get removedNodes(): NodeBase[] {
    return this.#removedNodes;
  }
  get previousSibling() {
    return this.#previousSibling;
  }
  get nextSibling() {
    return this.#nextSibling;
  }
  get attributeName() {
    return this.#attributeName;
  }
  get attributeNamespace() {
    return this.#attributeNamespace;
  }
  get oldValue() {
    return this.#oldValue;
  }
}

// eslint-disable-next-line max-params -- Positional fields avoid per-record extras objects.
function makeRecord(
  type: MutationKind,
  target: Idl.Node,
  addedNodes: NodeBase[],
  removedNodes: NodeBase[],
  previousSibling: NodeBase | null,
  nextSibling: NodeBase | null,
  attributeName: string | null,
  attributeNamespace: string | null,
  oldValue: string | null,
): MutationRecord {
  return new MutationRecord(
    RECORD_TOKEN,
    type,
    target,
    addedNodes,
    removedNodes,
    previousSibling,
    nextSibling,
    attributeName,
    attributeNamespace,
    oldValue,
  );
}

function makeChildListRecord(
  target: Idl.Node,
  addedNodes: NodeBase[],
  removedNodes: NodeBase[],
  previousSibling: NodeBase | null,
  nextSibling: NodeBase | null,
): MutationRecord {
  return new MutationRecord(
    RECORD_TOKEN,
    "childList",
    target,
    addedNodes,
    removedNodes,
    previousSibling,
    nextSibling,
    null,
    null,
    null,
  );
}

let moDeliveryScheduled = false;

function scheduleMoDelivery() {
  if (moDeliveryScheduled) return;
  moDeliveryScheduled = true;
  const fire = () => {
    moDeliveryScheduled = false;
    // Clear before callbacks so callback mutations schedule a later delivery.
    const observers = Array.from(moPendingObservers);
    moPendingObservers.clear();
    for (const obs of observers) {
      // Transient registrations survive until this batch's removal records are collected.
      const records = takeQueuedRecords(obs);
      clearTransientObservers(obs);
      if (records.length === 0) continue;
      try {
        invokeObserverCallback(obs, records);
      } catch (e) {
        try {
          (ksGlobal.console || console).error("MO callback threw:", e);
        } catch {}
      }
    }
  };
  if (queueEngineMicrotask) {
    queueEngineMicrotask(fire);
  } else {
    setTimeout(fire, 0);
  }
}

const mutationObservers: ObserverRegistration[] = [];

let childListRegCount = 0;
let attrRegCount = 0;
let charDataRegCount = 0;
let subtreeRegCount = 0;
let attrOldValueCount = 0;
const directChildListByTarget = new Map<number, ObserverRegistration[]>();
let subtreeChildListRegs: ObserverRegistration[] = [];

function indexRegistration(entry: ObserverRegistration): void {
  if (entry.targetId < 0) return;
  const opts = entry.options;
  if (opts.subtree) subtreeRegCount++;
  if (opts.attributes) {
    attrRegCount++;
    if (opts.attributeOldValue) attrOldValueCount++;
  }
  if (opts.characterData) charDataRegCount++;
  if (!opts.childList) return;
  childListRegCount++;
  if (opts.subtree) {
    subtreeChildListRegs.push(entry);
    return;
  }
  let list = directChildListByTarget.get(entry.targetId);
  if (!list) {
    list = [];
    directChildListByTarget.set(entry.targetId, list);
  }
  list.push(entry);
}

function syncObserverIndexes(): void {
  childListRegCount = 0;
  attrRegCount = 0;
  charDataRegCount = 0;
  subtreeRegCount = 0;
  attrOldValueCount = 0;
  directChildListByTarget.clear();
  subtreeChildListRegs = [];
  for (let i = 0; i < mutationObservers.length; i++) {
    indexRegistration(mutationObservers[i]);
  }
}

registerDocumentResetHook(syncObserverIndexes);

// A node of a parsed document has no page id, and its id there can be another node's here. No
// change of such a document is recorded; adoption gives the node an id, and its observers with it.
const NO_PAGE_NODE = -1;
const parsedTargets = new WeakMap<object, ObserverRegistration[]>();

// The registrations of a parsed document's node, or undefined for every other target.
// A parsed document counts as one of its nodes.
function parsedRegistrations(target: object): ObserverRegistration[] | undefined {
  const handle = parsedHandle(target);
  if (handle === undefined || handle === dom) return undefined;
  let registrations = parsedTargets.get(target);
  if (!registrations) parsedTargets.set(target, (registrations = []));
  return registrations;
}

// For a page node that moves into a parsed document. From there on its id must not match one of the
// page.
export function releaseObservers(node: object, nodeId: number): void {
  const own = mutationObservers.filter((entry) => entry.targetId === nodeId);
  if (own.length === 0) return;
  for (const entry of own) entry.targetId = NO_PAGE_NODE;
  parsedTargets.set(node, own);
  syncObserverIndexes();
}

export function moveObservers(adopted: object, nodeId: number): void {
  if (mutationObservers.length === 0) return;
  for (const entry of parsedTargets.get(adopted) ?? []) entry.targetId = nodeId;
  parsedTargets.delete(adopted);
  syncObserverIndexes();
}
const transientSourcesByTarget = new Map<number, Set<ObserverRegistration>>();
const transientTargetsBySource = new Map<ObserverRegistration, Set<number>>();

function forEachMatchingTransientSource(
  targetId: number,
  visit: (source: ObserverRegistration) => void,
): void {
  if (transientSourcesByTarget.size === 0) return;
  let cur = targetId;
  for (;;) {
    const sources = transientSourcesByTarget.get(cur);
    if (sources) for (const source of sources) visit(source);
    let parent;
    try {
      parent = dom.parentId(cur);
    } catch {
      return;
    }
    if (parent < 0 || parent === cur) return;
    cur = parent;
  }
}

function clearTransientSource(source: ObserverRegistration): void {
  const targetIds = transientTargetsBySource.get(source);
  if (!targetIds) return;
  for (const targetId of targetIds) {
    const sources = transientSourcesByTarget.get(targetId);
    sources?.delete(source);
    if (sources?.size === 0) transientSourcesByTarget.delete(targetId);
  }
  transientTargetsBySource.delete(source);
}

function clearTransientObservers(observer: MutationObserverImpl): void {
  for (const entry of mutationObservers) {
    if (entry.observer === observer) clearTransientSource(entry);
  }
}

export function mutationObserverCount(): number {
  return mutationObservers.length;
}

// Whether a record of an attribute change can need the value before it. A style keeps no text, so
// reading it for the other observers would serialize all declarations for every write.
export function wantsOldAttributeValues(): boolean {
  return attrOldValueCount > 0;
}

function observerMatchesTarget(entry: ObserverRegistration, targetId: number): boolean {
  return targetMatchesRegistration(targetId, entry.targetId, entry.options.subtree);
}

function targetMatchesRegistration(
  targetId: number,
  registeredTargetId: number,
  subtree: boolean,
): boolean {
  if (registeredTargetId === targetId) return true;
  if (!subtree || registeredTargetId === NO_PAGE_NODE) return false;
  try {
    return dom.isInclusiveAncestor(registeredTargetId, targetId);
  } catch {
    return false;
  }
}

export function hasAnyChildListObserver(): boolean {
  return childListRegCount > 0 || transientSourcesByTarget.size > 0;
}

export function hasAnyAttributeObserver(): boolean {
  return attrRegCount > 0 || transientSourcesByTarget.size > 0;
}

export function hasAnyCharacterDataObserver(): boolean {
  return charDataRegCount > 0 || transientSourcesByTarget.size > 0;
}

export function hasAnySubtreeObserver(): boolean {
  return subtreeRegCount > 0 || transientSourcesByTarget.size > 0;
}

export function hasSubtreeChildListObserver(): boolean {
  return subtreeChildListRegs.length > 0 || transientSourcesByTarget.size > 0;
}

export function hasDirectChildListObserver(targetId: number): boolean {
  return directChildListByTarget.has(targetId);
}

export function hasTransientObservers(): boolean {
  return transientSourcesByTarget.size > 0;
}

export function hasChildListObserver(targetId: number): boolean {
  if (!hasAnyChildListObserver()) return false;
  if (
    mutationObservers.some(
      (entry) => entry.options.childList && observerMatchesTarget(entry, targetId),
    )
  )
    return true;
  let matched = false;
  forEachMatchingTransientSource(targetId, (source) => {
    if (source.options.childList) matched = true;
  });
  return matched;
}

export function hasSubtreeObserver(targetId: number): boolean {
  if (!hasAnySubtreeObserver()) return false;
  if (
    mutationObservers.some(
      (entry) => entry.options.subtree && observerMatchesTarget(entry, targetId),
    )
  )
    return true;
  let matched = false;
  forEachMatchingTransientSource(targetId, () => {
    matched = true;
  });
  return matched;
}

export function registerTransientObservers(rootId: number): void {
  const sources = new Set<ObserverRegistration>();
  for (const entry of mutationObservers) {
    if (
      entry.options.subtree &&
      entry.targetId !== rootId &&
      observerMatchesTarget(entry, rootId)
    ) {
      sources.add(entry);
    }
  }
  forEachMatchingTransientSource(rootId, (source) => sources.add(source));
  for (const source of sources) {
    let targetSources = transientSourcesByTarget.get(rootId);
    if (!targetSources) {
      targetSources = new Set();
      transientSourcesByTarget.set(rootId, targetSources);
    }
    if (targetSources.has(source)) continue;
    targetSources.add(source);
    moPendingObservers.add(source.observer);
    let sourceTargets = transientTargetsBySource.get(source);
    if (!sourceTargets) {
      sourceTargets = new Set();
      transientTargetsBySource.set(source, sourceTargets);
    }
    sourceTargets.add(rootId);
  }
  if (moPendingObservers.size > 0) scheduleMoDelivery();
}

function wantsMutation(
  options: NormalizedObserverOptions,
  kind: MutationKind,
  attributeName: unknown,
): boolean {
  if (!options[kind]) return false;
  const filter = kind === "attributes" ? options.attributeFilter : undefined;
  return !filter || filter.includes(attributeName);
}

// An observer can match several ancestor registrations; queue one record, keeping the old
// value if any matching registration requests it, including a removed subtree's transient ones.
// https://dom.spec.whatwg.org/#queue-a-mutation-record
// eslint-disable-next-line max-params -- Positional fields avoid per-record extras objects.
function queueMutationRecord(
  kind: MutationKind,
  target: NodeBase,
  addedNodes: NodeBase[],
  removedNodes: NodeBase[],
  previousSibling: NodeBase | null,
  nextSibling: NodeBase | null,
  attributeName: string | null,
  attributeNamespace: string | null,
  oldValue: string | null,
): void {
  if (mutationObservers.length === 0) return;
  if (!target || typeof target._id !== "number") return;
  const targetId = target._id;
  // A created document's children live under its host element, so the tree reports the host as
  // the mutation target; the record must name the document the page passed to observe().
  const recordTarget: Idl.Node =
    hostIdToDoc.size > 0 ? (hostIdToDoc.get(targetId) ?? target) : target;
  if (mutationObservers.length === 1 && transientSourcesByTarget.size === 0) {
    const entry = mutationObservers[0];
    if (!wantsMutation(entry.options, kind, attributeName)) return;
    if (!observerMatchesTarget(entry, targetId)) return;
    const wantsOldValue =
      (kind === "attributes" && entry.options.attributeOldValue) ||
      (kind === "characterData" && entry.options.characterDataOldValue);
    const rec = makeRecord(
      kind,
      recordTarget,
      addedNodes,
      removedNodes,
      previousSibling,
      nextSibling,
      attributeName,
      attributeNamespace,
      wantsOldValue ? oldValue : null,
    );
    queueObserverRecord(entry.observer, rec);
    moPendingObservers.add(entry.observer);
    scheduleMoDelivery();
    return;
  }
  const interested = new Map<MutationObserverImpl, boolean>();
  const consider = ({ observer, options }: ObserverRegistration): void => {
    const wantsOldValue =
      (kind === "attributes" && options.attributeOldValue) ||
      (kind === "characterData" && options.characterDataOldValue);
    interested.set(observer, interested.get(observer) === true || wantsOldValue);
  };
  const wants = ({ options }: ObserverRegistration): boolean =>
    wantsMutation(options, kind, attributeName);
  // The options come first: they rule out most observers, and the place in the tree takes a wasm
  // call for each one that is left.
  for (const entry of mutationObservers) {
    if (wants(entry) && observerMatchesTarget(entry, targetId)) consider(entry);
  }
  forEachMatchingTransientSource(targetId, (source) => {
    if (wants(source)) consider(source);
  });
  for (const [observer, wantsOldValue] of interested) {
    const rec = makeRecord(
      kind,
      recordTarget,
      addedNodes,
      removedNodes,
      previousSibling,
      nextSibling,
      attributeName,
      attributeNamespace,
      wantsOldValue ? oldValue : null,
    );
    queueObserverRecord(observer, rec);
    moPendingObservers.add(observer);
  }
  if (moPendingObservers.size > 0) scheduleMoDelivery();
}

export function recordAttributeMutation(
  elementId: number,
  attributeName: string,
  attributeNamespace: string | null,
  oldValue: string | null,
): void {
  if (!hasAnyAttributeObserver()) return;
  const target = nodeFor ? nodeFor(elementId) : null;
  if (!target) return;
  queueMutationRecord(
    "attributes",
    target,
    [],
    [],
    null,
    null,
    attributeName,
    attributeNamespace,
    oldValue,
  );
}

const suppressedChildListTargets = new WeakMap<object, number>();

export function suppressChildListMutations<T>(parent: object, fn: () => T): T {
  suppressedChildListTargets.set(parent, (suppressedChildListTargets.get(parent) ?? 0) + 1);
  try {
    return fn();
  } finally {
    const remaining = (suppressedChildListTargets.get(parent) ?? 1) - 1;
    if (remaining === 0) suppressedChildListTargets.delete(parent);
    else suppressedChildListTargets.set(parent, remaining);
  }
}

export type MatchedChildListObservers = MutationObserverImpl | MutationObserverImpl[] | null;

export function matchChildListObservers(targetId: number): MatchedChildListObservers {
  if (childListRegCount === 0) return null;
  if (subtreeChildListRegs.length === 1 && directChildListByTarget.size === 0) {
    const reg = subtreeChildListRegs[0];
    return targetMatchesRegistration(targetId, reg.targetId, true) ? reg.observer : null;
  }
  if (subtreeChildListRegs.length === 0) {
    const direct = directChildListByTarget.get(targetId);
    if (!direct) return null;
    if (direct.length === 1) return direct[0].observer;
    const out: MutationObserverImpl[] = [];
    for (let i = 0; i < direct.length; i++) {
      const obs = direct[i].observer;
      if (!out.includes(obs)) out.push(obs);
    }
    return out.length === 1 ? out[0] : out;
  }
  let single: MutationObserverImpl | null = null;
  let many: MutationObserverImpl[] | null = null;
  for (let i = 0; i < mutationObservers.length; i++) {
    const entry = mutationObservers[i];
    if (!entry.options.childList || entry.targetId < 0) continue;
    if (!observerMatchesTarget(entry, targetId)) continue;
    const obs = entry.observer;
    if (many !== null) {
      if (!many.includes(obs)) many.push(obs);
    } else if (single === null) {
      single = obs;
    } else if (single !== obs) {
      many = [single, obs];
    }
  }
  return many ?? single;
}

export function deliverChildListMatched(
  matched: MatchedChildListObservers,
  target: NodeBase,
  addedNodes: NodeBase[],
  removedNodes: NodeBase[],
  previousSibling: NodeBase | null,
  nextSibling: NodeBase | null,
): void {
  if (matched === null || suppressedChildListTargets.has(target)) return;
  const recordTarget: Idl.Node =
    hostIdToDoc.size > 0 ? (hostIdToDoc.get(target._id) ?? target) : target;
  if (!Array.isArray(matched)) {
    queueObserverRecord(
      matched,
      makeChildListRecord(recordTarget, addedNodes, removedNodes, previousSibling, nextSibling),
    );
    moPendingObservers.add(matched);
    scheduleMoDelivery();
    return;
  }
  for (let i = 0; i < matched.length; i++) {
    const obs = matched[i];
    queueObserverRecord(
      obs,
      makeChildListRecord(recordTarget, addedNodes, removedNodes, previousSibling, nextSibling),
    );
    moPendingObservers.add(obs);
  }
  if (moPendingObservers.size > 0) scheduleMoDelivery();
}

export function recordChildListMutation(
  parent: NodeBase,
  addedNodes: NodeBase[],
  removedNodes: NodeBase[],
  previousSibling: NodeBase | null,
  nextSibling: NodeBase | null,
): void {
  if (mutationObservers.length === 0) return;
  if (!parent || typeof parent._id !== "number") return;
  if (suppressedChildListTargets.has(parent)) return;
  if (transientSourcesByTarget.size === 0) {
    deliverChildListMatched(
      matchChildListObservers(parent._id),
      parent,
      addedNodes,
      removedNodes,
      previousSibling || null,
      nextSibling || null,
    );
    return;
  }
  queueMutationRecord(
    "childList",
    parent,
    addedNodes,
    removedNodes,
    previousSibling || null,
    nextSibling || null,
    null,
    null,
    null,
  );
}

function notifyIframeInserts(insertedNode: LinkishNode, nested: LinkishNode[]): void {
  const hook = getInternalState().afterIframeInsert;
  if (typeof hook !== "function") return;
  try {
    const tag = String(insertedNode.tagName ?? "").toUpperCase();
    if (tag === "IFRAME") {
      try {
        hook(insertedNode);
      } catch {}
    }
    for (const el of nested) {
      try {
        hook(el);
      } catch {}
    }
  } catch {}
}

interface RemovedNode {
  readonly nodeType?: number;
  readonly tagName?: string;
  readonly querySelectorAll?: (
    selectors: string,
  ) => Iterable<unknown> & { readonly length: number };
}

function notifyIframeRemove(hook: (element: unknown) => void, element: unknown) {
  try {
    hook(element);
  } catch {}
}

export function notifyIframeRemoves(removedNode: RemovedNode | null | undefined): void {
  if (!removedNode) return;
  const hook = getInternalState().afterIframeRemove;
  if (typeof hook !== "function") return;
  try {
    const tag = (removedNode.tagName || "").toUpperCase();
    if (tag === "IFRAME") {
      notifyIframeRemove(hook, removedNode);
    }
    if (typeof removedNode.querySelectorAll === "function") {
      let nested;
      try {
        nested = removedNode.querySelectorAll("iframe");
      } catch {
        nested = null;
      }
      if (nested && nested.length) {
        for (const el of nested) notifyIframeRemove(hook, el);
      }
    }
  } catch {}
}

const runtimeCreatedScriptIds = new Set<number>();
const executedScriptIds = new Set<number>();

export function markRuntimeCreatedScript(id: number): void {
  if (typeof id === "number" && id >= 0) runtimeCreatedScriptIds.add(id);
}

// A script from createElement starts with force async set, so its async IDL reads true until
// the page sets async. Parser-created scripts never have it.
// https://html.spec.whatwg.org/#script-force-async
const forceAsyncScriptIds = new Set<number>();

export function markForceAsyncScript(id: number): void {
  if (typeof id === "number" && id >= 0) forceAsyncScriptIds.add(id);
}

export function scriptForceAsync(id: number): boolean {
  return forceAsyncScriptIds.has(id);
}

export function clearScriptForceAsync(id: number): void {
  forceAsyncScriptIds.delete(id);
}

// A document.write'd script is parser-inserted: it must run in write order
// and before DOMContentLoaded. An appended script has no such ordering, so
// written scripts carry their own mark.
const writtenScriptIds = new Set<number>();

export function markWrittenScript(id: number): void {
  if (id < 0) return;
  runtimeCreatedScriptIds.add(id);
  writtenScriptIds.add(id);
}

// A script that the page made runs when it first gets into the page, also by way of a parsed
// document. One that the parser made there never runs.
const releasedScripts = new WeakMap<object, { hasRun: boolean; isAsync: boolean }>();

export function isCreatedScript(id: number): boolean {
  return runtimeCreatedScriptIds.has(id);
}

export function releaseScript(node: object, id: number): void {
  const isAsync = forceAsyncScriptIds.delete(id);
  const hasRun = executedScriptIds.delete(id);
  writtenScriptIds.delete(id);
  if (runtimeCreatedScriptIds.delete(id)) releasedScripts.set(node, { hasRun, isAsync });
}

export function adoptScript(node: object, id: number): void {
  const released = releasedScripts.get(node);
  if (!released) return;
  releasedScripts.delete(node);
  runtimeCreatedScriptIds.add(id);
  if (released.hasRun) executedScriptIds.add(id);
  if (released.isAsync) forceAsyncScriptIds.add(id);
}

export function copyScriptStartedFlag(src: LinkishNode, clone: LinkishNode): void {
  let srcId: unknown, cloneId: unknown;
  try {
    srcId = src._id;
    cloneId = clone._id;
  } catch {
    return;
  }
  if (typeof srcId !== "number" || typeof cloneId !== "number" || cloneId < 0) return;
  let started = executedScriptIds.has(srcId);
  if (!started && !runtimeCreatedScriptIds.has(srcId)) {
    let inFragment = false;
    try {
      const root = src.getRootNode?.() as { nodeType?: unknown } | null | undefined;
      inFragment = root?.nodeType === DOCUMENT_FRAGMENT_NODE;
    } catch {}
    let type = "";
    try {
      type = String(src.getAttribute?.("type") || "")
        .trim()
        .toLowerCase();
    } catch {}
    started =
      !inFragment &&
      (type === "" ||
        type === "text/javascript" ||
        type === "application/javascript" ||
        type === "module" ||
        type === "importmap");
  }
  if (started) executedScriptIds.add(cloneId);
}

function notifyScriptInserts(insertedNode: LinkishNode, nested: LinkishNode[]): void {
  const hook = getInternalState().afterScriptInsert;
  if (typeof hook !== "function") return;
  const consider = (el: LinkishNode) => {
    let id;
    try {
      id = el._id;
    } catch {
      return;
    }
    if (typeof id !== "number" || id < 0) return;
    if (!runtimeCreatedScriptIds.has(id)) return;
    if (executedScriptIds.has(id)) return;
    let rooted = false;
    try {
      rooted =
        typeof el.getRootNode === "function" &&
        el.getRootNode({ composed: true }) === ksGlobal.document;
    } catch {}
    if (!rooted) return;
    let connected = false;
    try {
      connected = el.isConnected === true;
    } catch {}
    if (!connected) return;
    let type = "";
    try {
      type = String(el.getAttribute?.("type") || "")
        .trim()
        .toLowerCase();
    } catch {}
    const isJs =
      type === "" ||
      type === "text/javascript" ||
      type === "application/javascript" ||
      type === "module";
    if (!isJs) return;
    let src = "";
    try {
      src = String(el.getAttribute?.("src") || "");
    } catch {}
    let source = "";
    try {
      source = String(el.textContent || "");
    } catch {}
    if (!src && source === "") return;
    // A browser that runs modules skips a classic script marked nomodule: no fetch, no events.
    // It counts as started, so dropping the attribute later does not run it. An empty script
    // has not started, so it is checked first.
    try {
      if (type !== "module" && el.hasAttribute?.("nomodule")) {
        executedScriptIds.add(id);
        return;
      }
    } catch {}
    let integrity = "";
    try {
      integrity = String(el.getAttribute?.("integrity") || "").trim();
    } catch {}
    let nonce = "";
    try {
      const idl = el.nonce;
      nonce = String(typeof idl === "string" ? idl : el.getAttribute?.("nonce") || "");
    } catch {}
    let crossOrigin: string | null = null;
    try {
      crossOrigin = el.hasAttribute?.("crossorigin")
        ? String(el.getAttribute?.("crossorigin") || "")
        : null;
    } catch {}
    executedScriptIds.add(id);
    const written = writtenScriptIds.has(id);
    try {
      runAsOwnOperation(() => {
        hook({ id, src, type, source, integrity, nonce, crossOrigin, written });
      });
    } catch {}
  };
  try {
    const tag = String(insertedNode.tagName ?? "").toUpperCase();
    if (tag === "SCRIPT") consider(insertedNode);
    for (const el of nested) consider(el);
  } catch {}
}

export function notifySubtreeInserts(insertedNode: LinkishNode): void {
  // Snapshot resource descendants before insertion hooks can mutate the subtree.
  const iframes: LinkishNode[] = [];
  const scripts: LinkishNode[] = [];
  const links: LinkishNode[] = [];
  const tracks: LinkishNode[] = [];
  if (
    insertedNode.nodeType === 1 &&
    typeof insertedNode._id === "number" &&
    insertedNode._id >= 0
  ) {
    const resources = dom.insertedResourceDescendants(insertedNode._id);
    for (let i = 0; i < resources.length; i += 2) {
      const el = nodeFor(resources[i]);
      if (!el) continue;
      const kind = resources[i + 1];
      if (kind === 0) iframes.push(el);
      else if (kind === 1) scripts.push(el);
      else if (kind === 2) links.push(el);
      else if (kind === 3) tracks.push(el);
    }
  }
  notifyIframeInserts(insertedNode, iframes);
  notifyScriptInserts(insertedNode, scripts);
  notifyLinkInserts(insertedNode, links);
  notifyTrackInserts(insertedNode, tracks);
}

export function recordCharacterDataMutation(node: NodeBase, oldValue: string): void {
  if (!hasAnyCharacterDataObserver()) return;
  if (!node) return;
  queueMutationRecord("characterData", node, [], [], null, null, null, null, oldValue);
}

function isObservable(value: unknown): value is { readonly _id: number } {
  return (
    typeof value === "object" && value !== null && "_id" in value && typeof value._id === "number"
  );
}

type ObservableTarget = { readonly _id: number };

// A created or imported document has no node id; its host element owns the tree.
function observableTarget(target: Idl.Node): ObservableTarget | null {
  if (isObservable(target)) return target;
  const host: unknown = Reflect.get(target, "_host");
  return isObservable(host) ? host : null;
}

// Attr is a Node; browsers accept it as an observe target and deliver no records for it.
function isAttrNode(value: unknown): boolean {
  return (
    typeof value === "object" && value !== null && Reflect.get(value, "nodeType") === ATTRIBUTE_NODE
  );
}

type MutationCallback = (records: MutationRecord[], observer: MutationObserverImpl) => void;

let queueObserverRecord!: (observer: MutationObserverImpl, record: MutationRecord) => void;
let takeQueuedRecords!: (observer: MutationObserverImpl) => MutationRecord[];
let invokeObserverCallback!: (observer: MutationObserverImpl, records: MutationRecord[]) => void;

export class MutationObserverImpl implements Idl.MutationObserver {
  readonly #callback: MutationCallback;
  readonly #createdWhileDisabled: boolean;
  #records: MutationRecord[] = [];
  static {
    queueObserverRecord = (observer, record) => {
      observer.#records.push(record);
    };
    takeQueuedRecords = (observer) => {
      const records = observer.#records;
      observer.#records = [];
      return records;
    };
    invokeObserverCallback = (observer, records) => {
      if (!observer.#createdWhileDisabled && !isEventListenerAllowed()) return;
      observer.#callback.call(observer, records, observer);
    };
  }
  constructor(callback: MutationCallback) {
    if (typeof callback !== "function") {
      throw new TypeError("MutationObserver: callback is not a function");
    }
    this.#callback = callback;
    this.#createdWhileDisabled = !isEventListenerAllowed();
  }
  /**
   * Empty or contradictory options throw `TypeError`.
   * Old-value and filter options infer the matching observation flag.
   */
  observe(target: Idl.Node, options?: Idl.MutationObserverInit) {
    const parsed = parsedRegistrations(target);
    const observed = observableTarget(target);
    const targetId = parsed ? NO_PAGE_NODE : observed?._id;
    const attrTarget = !parsed && !observed && isAttrNode(target);
    if (targetId === undefined && !attrTarget) {
      throw new TypeError("MutationObserver.observe: invalid target");
    }
    const opts = options || {};
    // Option defaults and checks: https://dom.spec.whatwg.org/#dom-mutationobserver-observe
    const attributesExplicit = "attributes" in opts;
    const characterDataExplicit = "characterData" in opts;
    const hasAttrOldValue = "attributeOldValue" in opts;
    const hasAttrFilter = "attributeFilter" in opts;
    const hasCharOldValue = "characterDataOldValue" in opts;

    let attributes = !!opts.attributes;
    if (!attributesExplicit && (hasAttrOldValue || hasAttrFilter)) {
      attributes = true;
    }
    let characterData = !!opts.characterData;
    if (!characterDataExplicit && hasCharOldValue) {
      characterData = true;
    }
    const childList = !!opts.childList;
    const subtree = !!opts.subtree;

    if (attributesExplicit && opts.attributes === false) {
      if (hasAttrOldValue && opts.attributeOldValue === true) {
        throw new TypeError("MutationObserver.observe: attributeOldValue requires attributes:true");
      }
      if (hasAttrFilter) {
        throw new TypeError("MutationObserver.observe: attributeFilter requires attributes:true");
      }
    }
    if (
      characterDataExplicit &&
      opts.characterData === false &&
      hasCharOldValue &&
      opts.characterDataOldValue === true
    ) {
      throw new TypeError(
        "MutationObserver.observe: characterDataOldValue requires characterData:true",
      );
    }
    if (!attributes && !childList && !characterData) {
      throw new TypeError(
        "MutationObserver.observe: at least one of attributes/childList/characterData must be true",
      );
    }
    if (!observed && !parsed) return; // Attr target: options validated, no records are delivered.
    if (targetId === undefined) throw new TypeError("MutationObserver.observe: invalid target");

    const normalized: NormalizedObserverOptions = {
      attributes,
      childList,
      characterData,
      subtree,
      attributeOldValue: !!opts.attributeOldValue,
      characterDataOldValue: !!opts.characterDataOldValue,
      attributeFilter: Array.isArray(opts.attributeFilter)
        ? opts.attributeFilter.slice()
        : undefined,
    };
    // An existing registration for this target only gets new options.
    for (let i = 0; i < mutationObservers.length; i++) {
      const e = mutationObservers[i];
      const isSameTarget = parsed ? parsed.includes(e) : e.targetId === targetId;
      if (e.observer === this && isSameTarget) {
        clearTransientSource(e);
        e.options = normalized;
        syncObserverIndexes();
        return;
      }
    }
    const registration = { observer: this, targetId, options: normalized };
    mutationObservers.push(registration);
    parsed?.push(registration);
    indexRegistration(registration);
  }
  disconnect() {
    clearTransientObservers(this);
    for (let i = mutationObservers.length - 1; i >= 0; i--) {
      if (mutationObservers[i].observer === this) {
        mutationObservers.splice(i, 1);
      }
    }
    this.#records = [];
    moPendingObservers.delete(this);
    syncObserverIndexes();
  }
  takeRecords() {
    return takeQueuedRecords(this);
  }
}
