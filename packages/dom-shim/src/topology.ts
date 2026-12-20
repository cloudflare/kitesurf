// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Zero-copy linear-memory reader over DomHandle's paged DOM topology table.

import { dom, opts, registerDocumentResetHook } from "./state.js";
import {
  flushPendingAttrWrite,
  flushPendingSubtreeAttrWrites,
  flushPendingTreeWrites,
  hasPendingParentClear,
  hasPendingSubtreeIdWrites,
  hasPendingTreeWrites,
  lookupPendingParent,
} from "./write-batch.js";

const NativeUint32Array = Uint32Array;
const nativeReflectApply = Reflect.apply;
const nativeTypedArrayByteLength = Object.getOwnPropertyDescriptor(
  Object.getPrototypeOf(Uint32Array.prototype),
  "byteLength",
)?.get;

function viewByteLength(v: Uint32Array): number {
  return nativeTypedArrayByteLength
    ? (nativeReflectApply(nativeTypedArrayByteLength, v, []) as number)
    : v.byteLength;
}

function isValidUint32Array(v: unknown): v is Uint32Array {
  return v instanceof NativeUint32Array;
}

/** Returned by integer topology readers when callers must fall back to wasm. */
export const TOPO_FALLBACK = -2;

const TOPO_NONE = 0xffffffff;
const TOPO_UNMINTED = 0xfffffffe;
const TOPO_STRIDE = 8;
const TOPO_PAGE_SHIFT = 8;
const TOPO_PAGE_MASK = (1 << TOPO_PAGE_SHIFT) - 1;

const OFF_PARENT = 0;
const OFF_CHILD_COUNT = 1;
const OFF_FIRST_CHILD = 2;
const OFF_LAST_CHILD = 3;
const OFF_PREV_SIBLING = 4;
const OFF_NEXT_SIBLING = 5;
const OFF_FLAGS = 6;
const OFF_CHILD_ELEM_COUNT = 7;

const FLAG_NODE_TYPE_MASK = 0x0f;
const FLAG_HAS_ID = 1 << 4;
const FLAG_HAS_ATTRS = 1 << 5;
const FLAG_HAS_SHADOW = 1 << 6;
const FLAG_IS_RESOURCE = 1 << 7;
const FLAG_IS_TEMPLATE = 1 << 8;
const FLAG_CHILDREN_UNMINTED = 1 << 9;

const ELEMENT_TYPE = 1;
const HDR_EPOCH = 0;
const HDR_SHADOW_COUNT = 1;

// Wait for repeated dirty reads before rebuilding; back off if rebuilds get few fast-path hits.
const MIN_DIRTY_REBUILD_THRESHOLD = 16;
const MAX_DIRTY_REBUILD_THRESHOLD = 1024;

let topoHdr: Uint32Array | null = null;
let topoDir: Uint32Array | null = null;
let topoView: Uint32Array | null = null;
let topoHeaderFn: (() => Uint32Array) | null = null;
let topoDirFn: (() => Uint32Array) | null = null;
let topoViewFn: (() => Uint32Array | undefined) | null = null;
let topoEpoch = 0;
let topoDirtyMisses = 0;
let topoDirtyThreshold = MIN_DIRTY_REBUILD_THRESHOLD;
let topoHitsSinceRebuild = MIN_DIRTY_REBUILD_THRESHOLD;
let topoChecked = false;
let topoAvailable = false;

export function resetTopologyCache(): void {
  topoHdr = null;
  topoDir = null;
  topoView = null;
  topoHeaderFn = null;
  topoDirFn = null;
  topoViewFn = null;
  topoEpoch = 0;
  topoDirtyMisses = 0;
  topoDirtyThreshold = MIN_DIRTY_REBUILD_THRESHOLD;
  topoHitsSinceRebuild = MIN_DIRTY_REBUILD_THRESHOLD;
  topoChecked = false;
  topoAvailable = false;
}

registerDocumentResetHook(resetTopologyCache);

function checkAvailable(): boolean {
  if (!topoChecked) {
    topoChecked = true;
    const hdrFn = opts?.topologyHeader;
    const dirFn = opts?.topologyDir;
    const viewFn = opts?.topologyView;
    topoAvailable =
      typeof hdrFn === "function" && typeof dirFn === "function" && typeof viewFn === "function";
    if (topoAvailable) {
      topoHeaderFn = hdrFn!;
      topoDirFn = dirFn!;
      topoViewFn = viewFn!;
    }
  }
  return topoAvailable;
}

function ensureHeader(): Uint32Array | null {
  if (!checkAvailable() || topoHeaderFn === null) return null;
  if (topoHdr === null || viewByteLength(topoHdr) === 0) {
    // A detached header means memory grew, so cached dir/table views are detached too.
    topoDir = null;
    topoView = null;
    topoEpoch = 0;
    try {
      const hdr = topoHeaderFn();
      if (!isValidUint32Array(hdr) || viewByteLength(hdr) === 0) {
        topoHdr = null;
        return null;
      }
      topoHdr = hdr;
    } catch {
      topoHdr = null;
      return null;
    }
  }
  return topoHdr;
}

function refreshTopo(): Uint32Array | null {
  if (!checkAvailable() || topoViewFn === null || topoDirFn === null || topoHeaderFn === null) {
    return null;
  }
  try {
    // Request topologyView first: a lazy rebuild may trigger memory.grow and detach topoHdr.
    const view = topoViewFn();
    const dir = topoDirFn();
    if (topoHdr === null || viewByteLength(topoHdr) === 0) {
      const hdr = topoHeaderFn();
      topoHdr = isValidUint32Array(hdr) ? hdr : null;
    }
    if (!isValidUint32Array(view) || !isValidUint32Array(dir) || topoHdr === null) {
      topoDir = null;
      topoView = null;
      topoEpoch = 0;
      return null;
    }
    const epoch = viewByteLength(topoHdr) > HDR_EPOCH * 4 ? topoHdr[HDR_EPOCH] : 0;
    if (epoch === 0 || viewByteLength(dir) === 0 || viewByteLength(view) === 0) {
      topoDir = null;
      topoView = null;
      topoEpoch = 0;
      return null;
    }
    topoDir = dir;
    topoView = view;
    topoEpoch = epoch;
    topoDirtyMisses = 0;
    return view;
  } catch {
    topoHdr = null;
    topoDir = null;
    topoView = null;
    topoEpoch = 0;
    topoDirtyMisses = 0;
    return null;
  }
}

function noteFastPathHit(): void {
  if (topoHitsSinceRebuild < MIN_DIRTY_REBUILD_THRESHOLD) {
    if (++topoHitsSinceRebuild >= MIN_DIRTY_REBUILD_THRESHOLD) {
      topoDirtyThreshold = MIN_DIRTY_REBUILD_THRESHOLD;
    }
  }
}

function getTopo(): Uint32Array | null {
  flushPendingTreeWrites();
  if (
    topoHdr !== null &&
    topoHdr.byteLength !== 0 &&
    topoDir !== null &&
    topoDir.byteLength !== 0 &&
    topoView !== null &&
    topoView.byteLength !== 0 &&
    topoHdr[HDR_EPOCH] === topoEpoch
  ) {
    noteFastPathHit();
    return topoView;
  }
  const hdr = ensureHeader();
  if (hdr === null || hdr.length <= HDR_EPOCH) return null;
  if (hdr[HDR_EPOCH] === 0) {
    if (topoDirtyMisses === 0 && topoHitsSinceRebuild < MIN_DIRTY_REBUILD_THRESHOLD) {
      topoDirtyThreshold = Math.min(topoDirtyThreshold * 2, MAX_DIRTY_REBUILD_THRESHOLD);
    }
    topoDirtyMisses++;
    if (topoDirtyMisses < topoDirtyThreshold) return null;
    topoHitsSinceRebuild = 0;
  }
  return refreshTopo();
}

/** Returns the cached view only when already clean in wasm, without flushing tree writes. */
function getTopoIfCleanNoFlush(): Uint32Array | null {
  if (
    topoHdr !== null &&
    topoHdr.byteLength !== 0 &&
    topoDir !== null &&
    topoDir.byteLength !== 0 &&
    topoView !== null &&
    topoView.byteLength !== 0 &&
    topoHdr[HDR_EPOCH] === topoEpoch
  ) {
    noteFastPathHit();
    return topoView;
  }
  const hdr = ensureHeader();
  if (hdr === null || hdr.length <= HDR_EPOCH || hdr[HDR_EPOCH] === 0) return null;
  return refreshTopo();
}

/** Returns the cached view only when already clean in wasm (never triggers a rebuild). */
function getTopoIfClean(): Uint32Array | null {
  flushPendingTreeWrites();
  return getTopoIfCleanNoFlush();
}

/** Whether the document has had any shadow roots attached, or null on fallback. */
export function topoHasShadowRoots(): boolean | null {
  const hdr = ensureHeader();
  if (hdr === null || hdr.length <= HDR_SHADOW_COUNT) return null;
  return hdr[HDR_SHADOW_COUNT] !== 0;
}

function liveBase(dir: Uint32Array, topo: Uint32Array, id: number): number {
  const pageIdx = id >>> TOPO_PAGE_SHIFT;
  if (pageIdx >= dir.length) return -1;
  const pageBase = dir[pageIdx];
  if (pageBase === TOPO_NONE) return -1;
  const base = pageBase + ((id & TOPO_PAGE_MASK) << 3);
  if (base + TOPO_STRIDE > topo.length) return -1;
  if ((topo[base + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) === 0) return -1;
  return base;
}

function decodeLink(v: number): number {
  if (v === TOPO_NONE) return -1;
  if (v === TOPO_UNMINTED) return TOPO_FALLBACK;
  return v;
}

export function topoParentId(id: number): number {
  if (id < 0) return -1;
  const pending = lookupPendingParent(id);
  if (pending !== undefined) return pending;
  const pendingTree = hasPendingTreeWrites();
  const topo = pendingTree ? getTopoIfCleanNoFlush() : getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  const parent = decodeLink(topo[base + OFF_PARENT]);
  if (pendingTree && parent >= 0 && hasPendingParentClear(parent)) return -1;
  return parent;
}

/** Reads `parentId` from linear memory, falling back to `dom.parentId` if unavailable. */
export function readParentId(id: number): number {
  const p = topoParentId(id);
  if (p !== TOPO_FALLBACK) return p;
  return dom.parentId(id);
}

export function topoChildCount(id: number): number {
  if (id < 0) return 0;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  return topo[base + OFF_CHILD_COUNT];
}

/** Reads `childCount` from linear memory, falling back to `dom.childCount` if unavailable. */
export function readChildCount(id: number): number {
  const count = topoChildCount(id);
  if (count !== TOPO_FALLBACK) return count;
  return dom.childCount(id);
}

export function topoChildElementCount(id: number): number {
  if (id < 0) return 0;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  return topo[base + OFF_CHILD_ELEM_COUNT];
}

export function topoFirstChild(id: number): number {
  if (id < 0) return -1;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  return decodeLink(topo[base + OFF_FIRST_CHILD]);
}

export function topoLastChild(id: number): number {
  if (id < 0) return -1;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  return decodeLink(topo[base + OFF_LAST_CHILD]);
}

export function topoPrevSibling(id: number): number {
  if (id < 0) return -1;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  return decodeLink(topo[base + OFF_PREV_SIBLING]);
}

export function topoNextSibling(id: number): number {
  if (id < 0) return -1;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  return decodeLink(topo[base + OFF_NEXT_SIBLING]);
}

export function topoFirstElementChild(id: number): number {
  if (id < 0) return -1;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  if (topo[base + OFF_CHILD_ELEM_COUNT] === 0) return -1;
  let cur = topo[base + OFF_FIRST_CHILD];
  let rem = topo[base + OFF_CHILD_COUNT];
  while (cur !== TOPO_NONE && rem > 0) {
    if (cur === TOPO_UNMINTED) return TOPO_FALLBACK;
    rem--;
    const cBase = liveBase(dir, topo, cur);
    if (cBase < 0) return TOPO_FALLBACK;
    if ((topo[cBase + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) === ELEMENT_TYPE) return cur;
    cur = topo[cBase + OFF_NEXT_SIBLING];
  }
  return -1;
}

export function topoLastElementChild(id: number): number {
  if (id < 0) return -1;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  if (topo[base + OFF_CHILD_ELEM_COUNT] === 0) return -1;
  let cur = topo[base + OFF_LAST_CHILD];
  let rem = topo[base + OFF_CHILD_COUNT];
  while (cur !== TOPO_NONE && rem > 0) {
    if (cur === TOPO_UNMINTED) return TOPO_FALLBACK;
    rem--;
    const cBase = liveBase(dir, topo, cur);
    if (cBase < 0) return TOPO_FALLBACK;
    if ((topo[cBase + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) === ELEMENT_TYPE) return cur;
    cur = topo[cBase + OFF_PREV_SIBLING];
  }
  return -1;
}

export function topoAdjacentElementSibling(id: number, forward: boolean): number {
  if (id < 0) return -1;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return TOPO_FALLBACK;
  const base = liveBase(dir, topo, id);
  if (base < 0) return TOPO_FALLBACK;
  if (topo[base + OFF_PARENT] === TOPO_UNMINTED) return TOPO_FALLBACK;
  const stepOff = forward ? OFF_NEXT_SIBLING : OFF_PREV_SIBLING;
  let cur = topo[base + stepOff];
  let rem = topo.length / TOPO_STRIDE;
  while (cur !== TOPO_NONE && rem > 0) {
    if (cur === TOPO_UNMINTED) return TOPO_FALLBACK;
    rem--;
    const cBase = liveBase(dir, topo, cur);
    if (cBase < 0) return TOPO_FALLBACK;
    if ((topo[cBase + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) === ELEMENT_TYPE) return cur;
    cur = topo[cBase + stepOff];
  }
  return -1;
}

export function topoChildIds(id: number): number[] | null {
  if (id < 0) return null;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const base = liveBase(dir, topo, id);
  if (base < 0) return null;
  if ((topo[base + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED) !== 0) return null;
  const count = topo[base + OFF_CHILD_COUNT];
  if (count === 0) return [];
  const out = new Array<number>(count);
  let cur = topo[base + OFF_FIRST_CHILD];
  let i = 0;
  while (cur !== TOPO_NONE && i < count) {
    if (cur === TOPO_UNMINTED) return null;
    const cBase = liveBase(dir, topo, cur);
    if (cBase < 0) return null;
    out[i++] = cur;
    cur = topo[cBase + OFF_NEXT_SIBLING];
  }
  if (i !== count) return null;
  return out;
}

export function topoElementChildIds(id: number): number[] | null {
  if (id < 0) return null;
  const topo = getTopo();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const base = liveBase(dir, topo, id);
  if (base < 0) return null;
  const elemCount = topo[base + OFF_CHILD_ELEM_COUNT];
  if (elemCount === 0) return [];
  if ((topo[base + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED) !== 0) return null;
  const out = new Array<number>(elemCount);
  let cur = topo[base + OFF_FIRST_CHILD];
  let rem = topo[base + OFF_CHILD_COUNT];
  let i = 0;
  while (cur !== TOPO_NONE && rem > 0) {
    if (cur === TOPO_UNMINTED) return null;
    rem--;
    const cBase = liveBase(dir, topo, cur);
    if (cBase < 0) return null;
    if ((topo[cBase + OFF_FLAGS] & FLAG_NODE_TYPE_MASK) === ELEMENT_TYPE) {
      out[i++] = cur;
    }
    cur = topo[cBase + OFF_NEXT_SIBLING];
  }
  if (i !== elemCount) return null;
  return out;
}

export function topoHasId(id: number): boolean | null {
  if (id < 0) return null;
  flushPendingAttrWrite(id);
  const topo = getTopoIfCleanNoFlush();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const base = liveBase(dir, topo, id);
  if (base < 0) return null;
  return (topo[base + OFF_FLAGS] & FLAG_HAS_ID) !== 0;
}

export function topoHasAttrs(id: number): boolean | null {
  if (id < 0) return null;
  flushPendingAttrWrite(id);
  const topo = getTopoIfCleanNoFlush();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const base = liveBase(dir, topo, id);
  if (base < 0) return null;
  return (topo[base + OFF_FLAGS] & FLAG_HAS_ATTRS) !== 0;
}

export function topoIsInclusiveAncestor(
  ancestorId: number,
  nodeId: number,
  maxHops = 4096,
): boolean | null {
  if (ancestorId < 0 || nodeId < 0) return false;
  if (ancestorId === nodeId) return true;
  if (hasPendingTreeWrites()) {
    let topo: Uint32Array | null = null;
    let dir: Uint32Array | null = null;
    let checkedTopo = false;
    let cur = nodeId;
    for (let hops = 0; hops < maxHops; hops++) {
      if (cur === ancestorId) return true;
      const pending = lookupPendingParent(cur);
      if (pending !== undefined) {
        if (pending < 0 || pending === cur) return false;
        cur = pending;
        continue;
      }
      if (!checkedTopo) {
        checkedTopo = true;
        topo = getTopoIfCleanNoFlush();
        dir = topoDir;
      }
      if (topo === null || dir === null) return null;
      const base = liveBase(dir, topo, cur);
      if (base < 0) return null;
      const parent = topo[base + OFF_PARENT];
      if (parent === TOPO_UNMINTED) return null;
      if (parent === TOPO_NONE || parent === cur || hasPendingParentClear(parent)) return false;
      cur = parent;
    }
    return false;
  }
  const topo = getTopoIfCleanNoFlush();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const ancBase = liveBase(dir, topo, ancestorId);
  if (ancBase < 0) return null;
  let cur = nodeId;
  for (let hops = 0; hops < maxHops; hops++) {
    if (cur === ancestorId) return true;
    const base = liveBase(dir, topo, cur);
    if (base < 0) return null;
    const parent = topo[base + OFF_PARENT];
    if (parent === TOPO_UNMINTED) return null;
    if (parent === TOPO_NONE || parent === cur) return false;
    cur = parent;
  }
  return false;
}

function pushChildrenReverse(
  dir: Uint32Array,
  topo: Uint32Array,
  parentBase: number,
  stack: number[],
): boolean {
  if ((topo[parentBase + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED) !== 0) return false;
  let child = topo[parentBase + OFF_LAST_CHILD];
  while (child !== TOPO_NONE) {
    if (child === TOPO_UNMINTED) return false;
    const cBase = liveBase(dir, topo, child);
    if (cBase < 0) return false;
    stack.push(child);
    child = topo[cBase + OFF_PREV_SIBLING];
  }
  return true;
}

function pushChildrenForward(
  dir: Uint32Array,
  topo: Uint32Array,
  parentBase: number,
  stack: number[],
): boolean {
  if ((topo[parentBase + OFF_FLAGS] & FLAG_CHILDREN_UNMINTED) !== 0) return false;
  let child = topo[parentBase + OFF_FIRST_CHILD];
  while (child !== TOPO_NONE) {
    if (child === TOPO_UNMINTED) return false;
    const cBase = liveBase(dir, topo, child);
    if (cBase < 0) return false;
    stack.push(child);
    child = topo[cBase + OFF_NEXT_SIBLING];
  }
  return true;
}

/** Whether any strict descendant of `rootId` has an unprefixed `id`, or null on fallback. */
export function topoSubtreeHasAnyId(rootId: number): boolean | null {
  if (rootId < 0 || hasPendingSubtreeIdWrites()) return null;
  const topo = getTopoIfCleanNoFlush();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const rootBase = liveBase(dir, topo, rootId);
  if (rootBase < 0) return null;
  if (topo[rootBase + OFF_CHILD_ELEM_COUNT] === 0) return false;
  const stack: number[] = [];
  if (!pushChildrenForward(dir, topo, rootBase, stack)) return null;
  while (stack.length > 0) {
    const id = stack.pop();
    if (id === undefined) break;
    const base = liveBase(dir, topo, id);
    if (base < 0) return null;
    if ((topo[base + OFF_FLAGS] & FLAG_HAS_ID) !== 0) return true;
    if (topo[base + OFF_CHILD_ELEM_COUNT] > 0 && !pushChildrenForward(dir, topo, base, stack)) {
      return null;
    }
  }
  return false;
}

/** Strict descendants of `rootId` with a non-empty unprefixed `id`, in preorder. */
export function topoSubtreeIdNodes(rootId: number): number[] | null {
  if (rootId < 0) return null;
  flushPendingSubtreeAttrWrites();
  const topo = getTopoIfClean();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const rootBase = liveBase(dir, topo, rootId);
  if (rootBase < 0) return null;
  if (topo[rootBase + OFF_CHILD_COUNT] === 0) return [];
  const out: number[] = [];
  const stack: number[] = [];
  if (!pushChildrenReverse(dir, topo, rootBase, stack)) return null;
  while (stack.length > 0) {
    const id = stack.pop();
    if (id === undefined) break;
    const base = liveBase(dir, topo, id);
    if (base < 0) return null;
    if ((topo[base + OFF_FLAGS] & FLAG_HAS_ID) !== 0) out.push(id);
    if (topo[base + OFF_CHILD_COUNT] > 0 && !pushChildrenReverse(dir, topo, base, stack)) {
      return null;
    }
  }
  return out;
}

/** Strict descendants of `rootId` in preorder, matching `dom.descendantsOf`. */
export function topoDescendantsOf(rootId: number): number[] | null {
  if (rootId < 0) return null;
  const topo = getTopoIfClean();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const rootBase = liveBase(dir, topo, rootId);
  if (rootBase < 0) return null;
  if (topo[rootBase + OFF_CHILD_COUNT] === 0) return [];
  const out: number[] = [];
  const stack: number[] = [];
  if (!pushChildrenReverse(dir, topo, rootBase, stack)) return null;
  while (stack.length > 0) {
    const id = stack.pop();
    if (id === undefined) break;
    const base = liveBase(dir, topo, id);
    if (base < 0) return null;
    out.push(id);
    if (topo[base + OFF_CHILD_COUNT] > 0 && !pushChildrenReverse(dir, topo, base, stack)) {
      return null;
    }
  }
  return out;
}

/** Whether `rootId`'s subtree may hold resource descendants or shadow roots to scan in wasm. */
export function topoSubtreeNeedsResourceScan(rootId: number): boolean | null {
  if (rootId < 0) return null;
  const topo = getTopoIfClean();
  const dir = topoDir;
  if (topo === null || dir === null) return null;
  const rootBase = liveBase(dir, topo, rootId);
  if (rootBase < 0) return null;
  const rootFlags = topo[rootBase + OFF_FLAGS];
  if ((rootFlags & FLAG_HAS_SHADOW) !== 0) return true;
  if ((rootFlags & FLAG_IS_TEMPLATE) !== 0) return false;
  if (topo[rootBase + OFF_CHILD_COUNT] === 0) return false;
  const stack: number[] = [];
  if (!pushChildrenForward(dir, topo, rootBase, stack)) return null;
  while (stack.length > 0) {
    const id = stack.pop();
    if (id === undefined) break;
    const base = liveBase(dir, topo, id);
    if (base < 0) return null;
    const flags = topo[base + OFF_FLAGS];
    if ((flags & (FLAG_IS_RESOURCE | FLAG_HAS_SHADOW)) !== 0) return true;
    if ((flags & FLAG_IS_TEMPLATE) !== 0) continue;
    if (topo[base + OFF_CHILD_COUNT] > 0 && !pushChildrenForward(dir, topo, base, stack)) {
      return null;
    }
  }
  return false;
}
