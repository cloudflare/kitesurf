// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Moves detached-tree wrappers to weak storage and reclaims wasm nodes after collection.

import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { dropUnwrappedSubtree } from "./node-base.js";
import {
  adoptedWrappers,
  cache,
  forgetNodeIds,
  hasLiveWrapper,
  hostIdToDoc,
  postMutationHooks,
  weakAdoptedWrappers,
  weakWrappers,
} from "./registries.js";
import { DOCUMENT_ID, dom, registerDocumentResetHook } from "./state.js";
import { captureNamedGlobals, forgetCapturedNamedGlobals } from "./window.js";

// All demoted wrappers of one detached tree share one WeakRef and live or die together.
type GroupMembers = Array<object | undefined>;
type GroupEntry = { members: GroupMembers; ref: WeakRef<GroupMembers> };

class GroupRef implements WeakRef<object> {
  readonly [Symbol.toStringTag] = "WeakRef" as const;
  readonly #ref: WeakRef<GroupMembers>;
  readonly #index: number;
  constructor(ref: WeakRef<GroupMembers>, index: number) {
    this.#ref = ref;
    this.#index = index;
  }
  deref(): object | undefined {
    const members = this.#ref.deref();
    return members ? members[this.#index] : undefined;
  }
  clear(): void {
    const members = this.#ref.deref();
    if (members) members[this.#index] = undefined;
  }
}

type Scheduler = (callback: () => void, ms: number) => unknown;
type WrapperStore = { held: Map<number, object>; weak: Map<number, WeakRef<object>> };

const SWEEP_DELAY_MS = 1000;
const SWEEP_CHUNK = 2048;
const SWEEP_BUDGET_MS = 2;
const DEMOTED_ROOTS_CLEAR_THRESHOLD = 50_000;
const RECLAIM_BATCH = 256;
const RECLAIM_MAX_IDS = 16_384;
const RECLAIM_BUDGET_MS = 2;
const RECLAIM_FLAG_PENDING = 1 << 28;
const RECLAIM_FLAG_GONE = 1 << 29;
const RECLAIM_FLAG_HAS_NAMES = 1 << 30;
const RECLAIM_FLAG_OVERFLOW = 0x8000_0000;
const RECLAIM_COUNT_MASK = 0x0fff_ffff;

// One node can have a different wrapper in each store. Both join its tree's group, so a script that
// holds one of them also keeps the other, with whatever state it has.
const stores: WrapperStore[] = [
  { held: cache, weak: weakWrappers },
  { held: adoptedWrappers, weak: weakAdoptedWrappers },
];
const groupOf = new WeakMap<object, GroupMembers>();
const liveGroups = new Map<number, WeakRef<GroupMembers>>();
const demotedRoots = new Set<number>();
const pendingReclaim: number[] = [];
// Roots skipped for a pending image retry on the next sweep.
const retryReclaim = new Set<number>();
// Roots with a living wrapper retry only after another group is collected.
const heldReclaim = new Set<number>();
let reclaimScheduled = false;
const registry =
  typeof FinalizationRegistry === "function" && typeof WeakRef === "function"
    ? new FinalizationRegistry<number>(reclaim)
    : null;
let schedule: Scheduler | null = null;
let sweepArmed = false;
let sweepQueue: Uint32Array | null = null;
let sweepCursor = 0;
let sweepUsesAdopted = false;
// Holds groups of an in-flight chunked sweep strongly until every chunk finishes.
let sweepGroups: Map<number, GroupEntry> | null = null;
const stats = { sweeps: 0, demoted: 0, revived: 0, groupsCollected: 0, reclaimed: 0, failures: 0 };

export function detachedWrapperStats(): { strong: number; weak: number } & typeof stats {
  return { strong: cache.size, weak: weakWrappers.size, ...stats };
}

/** Sets the scheduler used to queue the delayed detached-wrapper sweep. */
export function setWrapperSweepScheduler(scheduler: Scheduler): void {
  schedule = scheduler;
}

function cancelScheduledSweep(): void {
  sweepQueue = null;
  sweepCursor = 0;
  sweepUsesAdopted = false;
  sweepGroups = null;
  sweepArmed = false;
}

registerDocumentResetHook(() => {
  demotedRoots.clear();
  liveGroups.clear();
  pendingReclaim.length = 0;
  retryReclaim.clear();
  heldReclaim.clear();
  reclaimScheduled = false;
  cancelScheduledSweep();
});

postMutationHooks.push((hint) => {
  // Attribute writes, character data, style changes and what only asks for a repaint cannot
  // detach a node, so none of them needs a wrapper sweep.
  if (typeof hint === "object" || hint === "data" || hint === "style" || hint === "paint") return;
  if (!registry || !schedule || sweepArmed) return;
  sweepArmed = true;
  try {
    schedule(() => {
      sweepScheduled();
    }, SWEEP_DELAY_MS);
  } catch {
    sweepArmed = false;
  }
});

function nowMs(): number {
  return typeof performance === "object" && typeof performance.now === "function"
    ? performance.now()
    : Date.now();
}

function hasPendingImages(): boolean {
  return typeof dom.pendingImagesCount === "function" ? dom.pendingImagesCount() > 0 : true;
}

function isImageWrapper(w: object | undefined): boolean {
  if (!w) return true;
  const info = (w as { _info?: { localName?: unknown } })._info;
  if (info !== undefined) return info.localName === "img";
  return (w as { localName?: unknown }).localName === "img";
}

function rootsOfChunk(ids: Uint32Array): ArrayLike<number> {
  return dom.detachedRoots(ids);
}

function rootsOf(ids: number[]): ArrayLike<number> {
  return dom.detachedRoots(Uint32Array.from(ids));
}

function collectSweepCandidates(): { ids: Uint32Array; includeAdopted: boolean } {
  const includeAdopted = adoptedWrappers.size > 0;
  const ids = new Uint32Array(cache.size + (includeAdopted ? adoptedWrappers.size : 0));
  let n = 0;
  cache.forEach((_w, id) => {
    if (id >= 0 && id !== DOCUMENT_ID) ids[n++] = id;
  });
  if (includeAdopted) {
    adoptedWrappers.forEach((_w, id) => {
      if (id >= 0 && id !== DOCUMENT_ID) ids[n++] = id;
    });
  }
  return { ids: n === ids.length ? ids : ids.subarray(0, n), includeAdopted };
}

function demoteChunk(
  ids: Uint32Array,
  len: number,
  includeAdopted: boolean,
  groups: Map<number, GroupEntry>,
  checkImages: boolean,
): number {
  const slice = len === ids.length ? ids : ids.subarray(0, len);
  const roots = rootsOfChunk(slice);
  let loading: Set<number> | null = null;
  if (checkImages) {
    loading = new Set<number>();
    for (let i = 0; i < len; i++) {
      if (roots[i] >= 0 && imageLoading(slice[i], cache.get(slice[i]))) loading.add(roots[i]);
    }
  }
  const hasHosts = hostIdToDoc.size > 0;
  let lastRoot = -1;
  let lastEntry: GroupEntry | null = null;
  const demoteFrom = (store: WrapperStore, id: number, root: number): number => {
    const w = store.held.get(id);
    if (!w) return 0;
    let entry: GroupEntry;
    if (root === lastRoot && lastEntry !== null) {
      entry = lastEntry;
    } else {
      const existing = groups.get(root);
      if (existing !== undefined) {
        entry = existing;
      } else {
        const prevRef = liveGroups.get(root);
        const prevMembers = prevRef?.deref();
        if (prevRef && prevMembers) {
          entry = { members: prevMembers, ref: prevRef };
          groups.set(root, entry);
        } else {
          const members: GroupMembers = [];
          const ref = new WeakRef(members);
          entry = { members, ref };
          groups.set(root, entry);
          registry!.register(members, root);
          liveGroups.set(root, ref);
          demotedRoots.add(root);
        }
      }
      lastRoot = root;
      lastEntry = entry;
    }
    const idx = entry.members.length;
    entry.members.push(w);
    groupOf.set(w, entry.members);
    store.held.delete(id);
    store.weak.set(id, new GroupRef(entry.ref, idx));
    return 1;
  };
  let moved = 0;
  for (let i = 0; i < len; i++) {
    const root = roots[i];
    if (
      root < 0 ||
      (loading !== null && loading.has(root)) ||
      (hasHosts && hostIdToDoc.has(root))
    ) {
      continue;
    }
    const id = slice[i];
    moved += demoteFrom(stores[0], id, root);
    if (includeAdopted) moved += demoteFrom(stores[1], id, root);
  }
  stats.demoted += moved;
  return moved;
}

function requeueSkippedReclaims(): void {
  if (retryReclaim.size > 0) {
    for (const root of retryReclaim) pendingReclaim.push(root);
    retryReclaim.clear();
  }
  if (pendingReclaim.length > 0 && !reclaimScheduled) {
    reclaimScheduled = true;
    queueMicrotask(flushReclaim);
  }
}

export function sweepDetachedWrappers(): number {
  if (!registry) return 0;
  requeueSkippedReclaims();
  cancelScheduledSweep();
  const { ids, includeAdopted } = collectSweepCandidates();
  if (ids.length === 0) return 0;
  stats.sweeps++;
  try {
    return demoteChunk(ids, ids.length, includeAdopted, new Map(), hasPendingImages());
  } catch {
    stats.failures++;
    return 0;
  }
}

function sweepScheduled(): void {
  if (!registry) {
    cancelScheduledSweep();
    return;
  }
  if (sweepQueue === null) {
    requeueSkippedReclaims();
    if (hasPendingImages()) {
      sweepDetachedWrappers();
      return;
    }
    const { ids, includeAdopted } = collectSweepCandidates();
    if (ids.length === 0) {
      cancelScheduledSweep();
      return;
    }
    sweepQueue = ids;
    sweepCursor = 0;
    sweepUsesAdopted = includeAdopted;
    sweepGroups = new Map();
    stats.sweeps++;
  }
  const start = nowMs();
  const chunk = new Uint32Array(Math.min(SWEEP_CHUNK, sweepQueue.length - sweepCursor));
  while (sweepQueue !== null && sweepCursor < sweepQueue.length) {
    if (hasPendingImages()) {
      sweepDetachedWrappers();
      return;
    }
    let chunkLen = 0;
    while (sweepCursor < sweepQueue.length && chunkLen < chunk.length) {
      const id = sweepQueue[sweepCursor++];
      if (cache.has(id) || (sweepUsesAdopted && adoptedWrappers.has(id))) chunk[chunkLen++] = id;
    }
    if (chunkLen > 0) {
      try {
        demoteChunk(chunk, chunkLen, sweepUsesAdopted, sweepGroups!, false);
      } catch {
        stats.failures++;
        cancelScheduledSweep();
        return;
      }
    }
    if (sweepCursor < sweepQueue.length && nowMs() - start >= SWEEP_BUDGET_MS) {
      try {
        schedule!(sweepScheduled, 0);
      } catch {
        cancelScheduledSweep();
      }
      return;
    }
  }
  cancelScheduledSweep();
}

function imageLoading(id: number, w?: object): boolean {
  if (w && !isImageWrapper(w)) return false;
  try {
    return dom.imageIsPending(id);
  } catch {
    return false;
  }
}

function reclaim(root: number): void {
  const liveRef = liveGroups.get(root);
  if (liveRef !== undefined) {
    if (liveRef.deref() !== undefined) return;
    liveGroups.delete(root);
  }
  stats.groupsCollected++;
  retryReclaim.delete(root);
  heldReclaim.delete(root);
  if (heldReclaim.size > 0) {
    for (const held of heldReclaim) pendingReclaim.push(held);
    heldReclaim.clear();
  }
  pendingReclaim.push(root);
  if (!reclaimScheduled) {
    reclaimScheduled = true;
    queueMicrotask(flushReclaim);
  }
}

function takeReclaimBatch(): number[] {
  const batch: number[] = [];
  let read = 0;
  while (read < pendingReclaim.length && batch.length < RECLAIM_BATCH) {
    const root = pendingReclaim[read++];
    const liveRef = liveGroups.get(root);
    if (liveRef !== undefined) {
      if (liveRef.deref() !== undefined) continue;
      liveGroups.delete(root);
    }
    batch.push(root);
  }
  if (read > 0) pendingReclaim.splice(0, read);
  return batch;
}

function subtreeHasLiveWrapper(
  packed: number[] | Uint32Array,
  start: number,
  end: number,
): boolean {
  for (let i = start; i < end; i++) {
    if (hasLiveWrapper(packed[i])) return true;
  }
  return false;
}

function parseReclaimEntries(
  packed: number[] | Uint32Array,
  toDrop: number[],
  subtrees: Map<number, { ids: Iterable<number>; names: string[] | null }>,
  overflowRoots: number[],
): void {
  let pos = 1;
  while (pos + 1 < packed.length) {
    const root = packed[pos++];
    const meta = packed[pos++];
    if ((meta & RECLAIM_FLAG_GONE) !== 0) {
      demotedRoots.delete(root);
      retryReclaim.delete(root);
      heldReclaim.delete(root);
      continue;
    }
    if ((meta & RECLAIM_FLAG_PENDING) !== 0) {
      retryReclaim.add(root);
      heldReclaim.delete(root);
      continue;
    }
    if ((meta & RECLAIM_FLAG_OVERFLOW) !== 0) {
      overflowRoots.push(root);
      continue;
    }
    const count = meta & RECLAIM_COUNT_MASK;
    const end = pos + count;
    if (subtreeHasLiveWrapper(packed, pos, end)) {
      heldReclaim.add(root);
      retryReclaim.delete(root);
    } else {
      const ids =
        packed instanceof Uint32Array ? packed.subarray(pos, end) : packed.slice(pos, end);
      const names = (meta & RECLAIM_FLAG_HAS_NAMES) !== 0 ? captureNamedGlobals(root, ids) : null;
      toDrop.push(root);
      subtrees.set(root, { ids, names });
    }
    pos = end;
  }
}

function finishDroppedRoots(
  toDrop: number[],
  subtrees: Map<number, { ids: Iterable<number>; names: string[] | null }>,
): void {
  if (toDrop.length === 0) return;
  const droppedRoots = dom.dropDetachedRoots(Uint32Array.from(toDrop));
  const allDropped = droppedRoots.length === toDrop.length;
  const droppedSet = allDropped ? null : new Set<number>(droppedRoots);
  for (const root of droppedRoots) {
    demotedRoots.delete(root);
    retryReclaim.delete(root);
    heldReclaim.delete(root);
    const entry = subtrees.get(root);
    if (entry) {
      forgetNodeIds(entry.ids);
      if (entry.names && entry.names.length > 0) forgetCapturedNamedGlobals(entry.names);
    }
    stats.reclaimed++;
  }
  if (droppedSet === null) return;
  for (const root of toDrop) {
    if (droppedSet.has(root)) continue;
    retryReclaim.add(root);
    heldReclaim.delete(root);
  }
}

function finishOverflowRoots(overflowRoots: number[]): void {
  for (const root of overflowRoots) {
    if (dropUnwrappedSubtree(root)) {
      demotedRoots.delete(root);
      retryReclaim.delete(root);
      heldReclaim.delete(root);
      stats.reclaimed++;
    } else {
      heldReclaim.add(root);
      retryReclaim.delete(root);
    }
  }
}

function flushReclaim(): void {
  reclaimScheduled = false;
  const start = nowMs();
  while (pendingReclaim.length > 0) {
    try {
      const batch = takeReclaimBatch();
      if (batch.length === 0) continue;
      const packed = dom.reclaimCandidates(Uint32Array.from(batch), RECLAIM_MAX_IDS);
      const processed = packed[0] ?? 0;
      if (processed < batch.length) {
        pendingReclaim.splice(0, 0, ...batch.slice(processed));
      }
      if (processed === 0) break;
      const toDrop: number[] = [];
      const subtrees = new Map<number, { ids: Iterable<number>; names: string[] | null }>();
      const overflowRoots: number[] = [];
      parseReclaimEntries(packed, toDrop, subtrees, overflowRoots);
      finishDroppedRoots(toDrop, subtrees);
      finishOverflowRoots(overflowRoots);
    } catch {
      stats.failures++;
    }
    if (pendingReclaim.length > 0 && nowMs() - start >= RECLAIM_BUDGET_MS) {
      reclaimScheduled = true;
      if (schedule) schedule(flushReclaim, 0);
      else queueMicrotask(flushReclaim);
      return;
    }
  }
}

function revive(nodeId: number): void {
  demotedRoots.delete(nodeId);
  liveGroups.delete(nodeId);
  retryReclaim.delete(nodeId);
  heldReclaim.delete(nodeId);
  const strongIds = [nodeId];
  try {
    for (const id of dom.descendantsOf(nodeId)) strongIds.push(id);
  } catch {
    stats.failures++;
  }
  for (const id of strongIds) {
    for (const { held, weak } of stores) {
      const ref = weak.get(id);
      if (!ref) continue;
      weak.delete(id);
      const w = ref.deref();
      if (w === undefined) continue;
      held.set(id, w);
      stats.revived++;
      if (ref instanceof GroupRef) ref.clear();
      groupOf.delete(w);
    }
  }
}

function mayHoldWeak(nodeId: number): boolean {
  if (weakWrappers.size === 0 && weakAdoptedWrappers.size === 0) return false;
  if (weakWrappers.has(nodeId) || weakAdoptedWrappers.has(nodeId)) return true;
  if (demotedRoots.size === 0) return false;
  if (demotedRoots.has(nodeId)) return true;
  try {
    return demotedRoots.has(rootsOf([nodeId])[0]);
  } catch {
    return true;
  }
}

export function hasDemotedRoots(): boolean {
  return (weakWrappers.size > 0 || weakAdoptedWrappers.size > 0) && demotedRoots.size > 0;
}

export function afterInsertNode(nodeId: number, inDetachedParent: boolean): void {
  if (weakWrappers.size === 0 && weakAdoptedWrappers.size === 0) return;
  if (
    inDetachedParent ||
    weakWrappers.has(nodeId) ||
    weakAdoptedWrappers.has(nodeId) ||
    demotedRoots.has(nodeId)
  ) {
    revive(nodeId);
  }
}

export function afterRemoveNode(nodeId: number, inDetachedParent: boolean): void {
  if (weakWrappers.size === 0 && weakAdoptedWrappers.size === 0) return;
  if (
    inDetachedParent ||
    weakWrappers.has(nodeId) ||
    weakAdoptedWrappers.has(nodeId) ||
    demotedRoots.has(nodeId)
  ) {
    if (demotedRoots.size > DEMOTED_ROOTS_CLEAR_THRESHOLD) demotedRoots.clear();
    demotedRoots.add(nodeId);
  }
}

type HookedMethod = "appendChildNode" | "insertBeforeNode" | "replaceChildNode" | "removeNode";
/** Hook the DomHandle's insertion and removal primitives. */
export function installDetachedWrapperHooks(handle: DomHandle): void {
  if (!registry) return;
  const proto: DomHandle = Object.getPrototypeOf(handle);
  const install = (name: HookedMethod, make: (orig: Function) => Function) => {
    const orig: Function = proto[name];
    if (typeof orig !== "function") return;
    // An own property on this handle shadows the prototype method. A
    // failed write throws, as the assignment it replaces did.
    const installed = Reflect.set(handle, name, make(orig));
    if (!installed) throw new TypeError(`Cannot assign to DomHandle.${name}`);
  };
  install(
    "appendChildNode",
    (orig) =>
      function (this: unknown, a: number, b: number): unknown {
        const weak = typeof b === "number" && mayHoldWeak(b);
        const out: unknown = orig.call(this, a, b);
        if (weak) revive(b);
        return out;
      },
  );
  install(
    "insertBeforeNode",
    (orig) =>
      function (this: unknown, a: number, b: number, c: number): unknown {
        const weak = typeof b === "number" && mayHoldWeak(b);
        const out: unknown = orig.call(this, a, b, c);
        if (weak) revive(b);
        return out;
      },
  );
  install(
    "replaceChildNode",
    (orig) =>
      function (this: unknown, a: number, b: number): unknown {
        const weak = typeof a === "number" && mayHoldWeak(a);
        const out: unknown = orig.call(this, a, b);
        if (weak) revive(a);
        return out;
      },
  );
  install(
    "removeNode",
    (orig) =>
      function (this: unknown, a: number): unknown {
        const weak = typeof a === "number" && mayHoldWeak(a);
        const out: unknown = orig.call(this, a);
        if (weak) {
          if (demotedRoots.size > DEMOTED_ROOTS_CLEAR_THRESHOLD) demotedRoots.clear();
          demotedRoots.add(a);
        }
        return out;
      },
  );
}
