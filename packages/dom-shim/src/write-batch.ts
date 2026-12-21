// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Batches DOM mutations into a binary buffer and flushes before Wasm reads observe stale state.

import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { ksGlobal } from "./state.js";

interface BinaryBatchHost {
  applyBinaryOps: (data: Uint8Array) => number;
  reserveNodeIds: (count: number) => number;
  takeRemovedIds?: () => string[];
}

const BIN_OP_CREATE_ELEMENT = 1;
const BIN_OP_CREATE_TEXT = 2;
const BIN_OP_CREATE_COMMENT = 3;
const BIN_OP_SET_ATTR = 4;
const BIN_OP_REMOVE_ATTR = 5;
const BIN_OP_SET_NODE_TEXT = 6;
const BIN_OP_SET_TEXT_CONTENT = 7;
const BIN_OP_APPEND_CHILD = 8;
const BIN_OP_INSERT_BEFORE = 9;
const BIN_OP_REMOVE_NODE = 10;
const BIN_OP_REPLACE_CHILD = 11;
const BIN_OP_SET_CHECKBOX_CHECKED = 12;
const BIN_OP_MARK_WRAPPED_BATCH = 13;

const BATCH_FLAG_REMOVED_ID = 2;
const BATCH_FLAG_BORROW_BUSY = 4;
const BATCH_FLAG_DECODE_ERROR = 8;

const INITIAL_BUF_CAP = 64 * 1024;
const FLUSH_THRESHOLD = 56 * 1024;
const INITIAL_RESERVE_CHUNK = 256;
const MAX_RESERVE_CHUNK = 1024;
const MAX_PENDING_WRAPPED = 4096;

// Capture intrinsics at module load so page scripts cannot hijack encoding or flushing.
const NativeUint8Array = Uint8Array;
const u8Buffer = Object.getOwnPropertyDescriptor(
  Object.getPrototypeOf(Uint8Array.prototype),
  "buffer",
)!.get!;
const u8Set = Uint8Array.prototype.set;
const setAdd = Set.prototype.add;
const setHas = Set.prototype.has;
const setClear = Set.prototype.clear;
const mapGet = Map.prototype.get;
const mapSet = Map.prototype.set;
const mapHas = Map.prototype.has;
const mapClear = Map.prototype.clear;
const reflectApply = Reflect.apply;
const reflectSet = Reflect.set;
const fnBind = Function.prototype.bind;
const fnCall = Function.prototype.call;
const callStrCharCodeAt = reflectApply(fnBind, fnCall, [String.prototype.charCodeAt]) as (
  s: string,
  i: number,
) => number;
const callStrSlice = reflectApply(fnBind, fnCall, [String.prototype.slice]) as (
  s: string,
  start: number,
) => string;
const callStrToLowerCase = reflectApply(fnBind, fnCall, [String.prototype.toLowerCase]) as (
  s: string,
) => string;
const getProto = Object.getPrototypeOf;
const getOwnNames = Object.getOwnPropertyNames;
const getOwnDesc = Object.getOwnPropertyDescriptor;
const textEncoder = new ksGlobal.TextEncoder();
const encodeInto = ksGlobal.TextEncoder.prototype.encodeInto;

// Light-DOM topology reads unaffected by attribute, text-data, or checkbox-state writes.
const TREE_ONLY_READS = new Set<string>([
  "parentId",
  "childCount",
  "childIdAt",
  "childIds",
  "adjacentSiblingId",
  "adjacentElementSiblingId",
]);

// Per-node attribute reads unaffected by writes to other nodes or tree topology.
const ATTR_NODE_READS = new Set<string>(["attributeList", "idAttribute"]);

const SKIP_WRAP_METHODS = new Set<string>([
  "constructor",
  "applyBinaryOps",
  "reserveNodeIds",
  "takeRemovedIds",
  "__destroy_into_raw",
]);

let activeDom: DomHandle | null = null;
let rawApplyBinaryOps: ((data: Uint8Array) => number) | null = null;
let rawReserveNodeIds: ((count: number) => number) | null = null;
let rawTakeRemovedIds: (() => string[]) | null = null;
let batchEnabled = false;
let flushing = false;
let encoding = false;

let buf = new NativeUint8Array(INITIAL_BUF_CAP);
let bufPos = 0;

let pendingTreeDirty = false;
let pendingChildInsertDirty = false;
let pendingIdAttrDirty = false;
// Contiguous half-open [start, end) ranges of IDs created in the current unflushed batch.
const pendingCreatedRanges: number[] = [];
let pendingCreatedRangesLen = 0;
let pendingOpSeq = 0;
const pendingAttrDirty = new Set<number>();
const pendingTextDirty = new Set<number>();
const pendingParentMap = new Map<number, number>();
const pendingParentSeq = new Map<number, number>();
const pendingClearSeq = new Map<number, number>();
const pendingWrappedIds: number[] = [];
let pendingWrappedLen = 0;

let nextReservedId = 0;
let reservedEnd = 0;
let reserveChunk = INITIAL_RESERVE_CHUNK;

let onRemovedIdFlush: ((removedIds: string[]) => void) | null = null;

export function setOnRemovedIdFlush(fn: ((removedIds: string[]) => void) | null): void {
  onRemovedIdFlush = fn;
}

export function isWriteBatchEnabled(): boolean {
  return batchEnabled;
}

function clearPendingTrackers(): void {
  bufPos = 0;
  pendingTreeDirty = false;
  pendingChildInsertDirty = false;
  pendingIdAttrDirty = false;
  pendingCreatedRangesLen = 0;
  if (pendingCreatedRanges.length > 64) pendingCreatedRanges.length = 0;
  pendingOpSeq = 0;
  reflectApply(setClear, pendingAttrDirty, []);
  reflectApply(setClear, pendingTextDirty, []);
  reflectApply(mapClear, pendingParentMap, []);
  reflectApply(mapClear, pendingParentSeq, []);
  reflectApply(mapClear, pendingClearSeq, []);
}

function recordPendingCreatedId(id: number): void {
  if (pendingCreatedRangesLen > 0 && pendingCreatedRanges[pendingCreatedRangesLen - 1] === id) {
    pendingCreatedRanges[pendingCreatedRangesLen - 1] = id + 1;
    return;
  }
  pendingCreatedRanges[pendingCreatedRangesLen] = id;
  pendingCreatedRanges[pendingCreatedRangesLen + 1] = id + 1;
  pendingCreatedRangesLen += 2;
}

function isPendingCreatedId(nodeId: number): boolean {
  for (let i = 0; i < pendingCreatedRangesLen; i += 2) {
    if (nodeId >= pendingCreatedRanges[i] && nodeId < pendingCreatedRanges[i + 1]) {
      return true;
    }
  }
  return false;
}

function bufSliceView(start: number, len: number): Uint8Array {
  const ab = reflectApply(u8Buffer, buf, []) as ArrayBuffer;
  return new NativeUint8Array(ab, start, len);
}

function resetBatchState(): void {
  clearPendingTrackers();
  pendingWrappedLen = 0;
  pendingWrappedIds.length = 0;
  encoding = false;
  nextReservedId = 0;
  reservedEnd = 0;
  reserveChunk = INITIAL_RESERVE_CHUNK;
}

function ensureCap(extra: number): void {
  const needed = bufPos + extra;
  if (needed <= buf.length) return;
  let nextCap = buf.length;
  while (nextCap < needed) nextCap *= 2;
  const nextBuf = new NativeUint8Array(nextCap);
  if (bufPos > 0) {
    reflectApply(u8Set, nextBuf, [bufSliceView(0, bufPos), 0]);
  }
  buf = nextBuf;
}

function maybeAutoFlush(): void {
  if (bufPos >= FLUSH_THRESHOLD) flushWriteBuffer();
}

function writeU8(v: number): void {
  buf[bufPos++] = v & 0xff;
}

function writeU32(v: number): void {
  const u = v >>> 0;
  buf[bufPos] = u & 0xff;
  buf[bufPos + 1] = (u >>> 8) & 0xff;
  buf[bufPos + 2] = (u >>> 16) & 0xff;
  buf[bufPos + 3] = (u >>> 24) & 0xff;
  bufPos += 4;
}

function writeU32At(pos: number, v: number): void {
  const u = v >>> 0;
  buf[pos] = u & 0xff;
  buf[pos + 1] = (u >>> 8) & 0xff;
  buf[pos + 2] = (u >>> 16) & 0xff;
  buf[pos + 3] = (u >>> 24) & 0xff;
}

function writeStr(s: string): void {
  const len = s.length;
  ensureCap(4 + len * 3);
  const lenPos = bufPos;
  bufPos += 4;
  const start = bufPos;
  let i = 0;
  for (; i < len; i++) {
    const c = callStrCharCodeAt(s, i);
    if (c > 0x7f) break;
    buf[bufPos++] = c;
  }
  if (i < len) {
    const tail = callStrSlice(s, i);
    const dst = bufSliceView(bufPos, buf.length - bufPos);
    const res = reflectApply(encodeInto, textEncoder, [tail, dst]) as { written?: number };
    bufPos += res.written ?? 0;
  }
  writeU32At(lenPos, bufPos - start);
}

function drainPendingWrappedIntoBuf(): void {
  if (pendingWrappedLen === 0) return;
  const count = pendingWrappedLen;
  ensureCap(5 + count * 4);
  writeU8(BIN_OP_MARK_WRAPPED_BATCH);
  writeU32(count);
  for (let i = 0; i < count; i++) {
    writeU32(pendingWrappedIds[i]);
  }
  pendingWrappedLen = 0;
  if (pendingWrappedIds.length > MAX_PENDING_WRAPPED) pendingWrappedIds.length = 0;
}

function allocReservedNodeId(): number {
  if (nextReservedId >= reservedEnd) {
    const count = reserveChunk;
    const start = reflectApply(rawReserveNodeIds!, activeDom!, [count]) as number;
    nextReservedId = start;
    reservedEnd = start + count;
    if (reserveChunk < MAX_RESERVE_CHUNK) reserveChunk <<= 1;
  }
  return nextReservedId++;
}

export function flushWriteBuffer(): void {
  if (encoding) {
    throw new Error("Reentrant DOM write batch flush during encoding");
  }
  if (bufPos === 0 || flushing || !batchEnabled || !activeDom || !rawApplyBinaryOps) return;
  if (pendingWrappedLen > 0) {
    const savedPos = bufPos;
    encoding = true;
    try {
      drainPendingWrappedIntoBuf();
    } catch (err) {
      bufPos = savedPos;
      throw err;
    } finally {
      encoding = false;
    }
  }
  flushing = true;
  const len = bufPos;
  let flags = 0;
  try {
    const view = bufSliceView(0, len);
    flags = reflectApply(rawApplyBinaryOps, activeDom, [view]) as number;
  } catch (err) {
    clearPendingTrackers();
    if (buf.length > 256 * 1024) buf = new NativeUint8Array(INITIAL_BUF_CAP);
    flushing = false;
    throw err;
  }
  if ((flags & BATCH_FLAG_BORROW_BUSY) !== 0) {
    flushing = false;
    throw new Error("DomHandle busy while flushing DOM write batch");
  }
  clearPendingTrackers();
  if (buf.length > 256 * 1024) buf = new NativeUint8Array(INITIAL_BUF_CAP);
  flushing = false;
  if ((flags & BATCH_FLAG_REMOVED_ID) !== 0 && onRemovedIdFlush && rawTakeRemovedIds && activeDom) {
    const removedIds = reflectApply(rawTakeRemovedIds, activeDom, []) as string[];
    if (removedIds.length > 0) onRemovedIdFlush(removedIds);
  }
  if ((flags & BATCH_FLAG_DECODE_ERROR) !== 0) {
    throw new Error("DOM write batch decode failed");
  }
}

export function enqueueMarkWrapped(nodeId: number): void {
  if (!batchEnabled || nodeId < 0) return;
  pendingWrappedIds[pendingWrappedLen++] = nodeId;
  if (pendingWrappedLen >= MAX_PENDING_WRAPPED && !encoding && !flushing) {
    const savedPos = bufPos;
    encoding = true;
    try {
      drainPendingWrappedIntoBuf();
    } catch (err) {
      bufPos = savedPos;
      throw err;
    } finally {
      encoding = false;
    }
    flushWriteBuffer();
  }
}

export function enqueueCreateElement(tag: string): number {
  maybeAutoFlush();
  const id = allocReservedNodeId();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(5);
    writeU8(BIN_OP_CREATE_ELEMENT);
    writeU32(id);
    writeStr(tag);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  recordPendingCreatedId(id);
  return id;
}

export function enqueueCreateText(text: string): number {
  maybeAutoFlush();
  const id = allocReservedNodeId();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(5);
    writeU8(BIN_OP_CREATE_TEXT);
    writeU32(id);
    writeStr(text);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  recordPendingCreatedId(id);
  return id;
}

export function enqueueCreateComment(text: string): number {
  maybeAutoFlush();
  const id = allocReservedNodeId();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(5);
    writeU8(BIN_OP_CREATE_COMMENT);
    writeU32(id);
    writeStr(text);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  recordPendingCreatedId(id);
  return id;
}

export function enqueueSetAttribute(nodeId: number, name: string, value: string): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(5);
    writeU8(BIN_OP_SET_ATTR);
    writeU32(nodeId);
    writeStr(name);
    writeStr(value);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  reflectApply(setAdd, pendingAttrDirty, [nodeId]);
  if (name.length === 2 && (name === "id" || callStrToLowerCase(name) === "id")) {
    pendingIdAttrDirty = true;
  }
}

export function enqueueRemoveAttribute(nodeId: number, name: string): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(5);
    writeU8(BIN_OP_REMOVE_ATTR);
    writeU32(nodeId);
    writeStr(name);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  reflectApply(setAdd, pendingAttrDirty, [nodeId]);
}

export function enqueueSetNodeText(nodeId: number, text: string): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(5);
    writeU8(BIN_OP_SET_NODE_TEXT);
    writeU32(nodeId);
    writeStr(text);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  reflectApply(setAdd, pendingTextDirty, [nodeId]);
}

export function enqueueSetTextContent(nodeId: number, text: string): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    // Emit newly wrapped IDs first so Rust sees live JS wrappers before dropping children.
    drainPendingWrappedIntoBuf();
    ensureCap(5);
    writeU8(BIN_OP_SET_TEXT_CONTENT);
    writeU32(nodeId);
    writeStr(text);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  reflectApply(mapSet, pendingClearSeq, [nodeId, ++pendingOpSeq]);
}

export function enqueueAppendChild(parentId: number, childId: number): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(9);
    writeU8(BIN_OP_APPEND_CHILD);
    writeU32(parentId);
    writeU32(childId);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  pendingChildInsertDirty = true;
  const seq = ++pendingOpSeq;
  reflectApply(mapSet, pendingParentMap, [childId, parentId]);
  reflectApply(mapSet, pendingParentSeq, [childId, seq]);
}

export function enqueueInsertBefore(parentId: number, childId: number, refId: number): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(13);
    writeU8(BIN_OP_INSERT_BEFORE);
    writeU32(parentId);
    writeU32(childId);
    writeU32(refId);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  pendingChildInsertDirty = true;
  const seq = ++pendingOpSeq;
  reflectApply(mapSet, pendingParentMap, [childId, parentId]);
  reflectApply(mapSet, pendingParentSeq, [childId, seq]);
}

export function enqueueRemoveNode(nodeId: number): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(5);
    writeU8(BIN_OP_REMOVE_NODE);
    writeU32(nodeId);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  const seq = ++pendingOpSeq;
  reflectApply(mapSet, pendingParentMap, [nodeId, -1]);
  reflectApply(mapSet, pendingParentSeq, [nodeId, seq]);
}

export function enqueueReplaceChild(
  parentId: number,
  newChildId: number,
  oldChildId: number,
): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(9);
    writeU8(BIN_OP_REPLACE_CHILD);
    writeU32(newChildId);
    writeU32(oldChildId);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
  pendingTreeDirty = true;
  pendingChildInsertDirty = true;
  const seq = ++pendingOpSeq;
  reflectApply(mapSet, pendingParentMap, [oldChildId, -1]);
  reflectApply(mapSet, pendingParentSeq, [oldChildId, seq]);
  reflectApply(mapSet, pendingParentMap, [newChildId, parentId]);
  reflectApply(mapSet, pendingParentSeq, [newChildId, seq]);
}

export function enqueueSetCheckboxChecked(nodeId: number, checked: boolean): void {
  maybeAutoFlush();
  const savedPos = bufPos;
  encoding = true;
  try {
    ensureCap(6);
    writeU8(BIN_OP_SET_CHECKBOX_CHECKED);
    writeU32(nodeId);
    writeU8(checked ? 1 : 0);
  } catch (err) {
    bufPos = savedPos;
    throw err;
  } finally {
    encoding = false;
  }
}

export function hasPendingTreeWrites(): boolean {
  return bufPos > 0 && pendingTreeDirty;
}

export function hasPendingSubtreeIdWrites(): boolean {
  return bufPos > 0 && (pendingChildInsertDirty || pendingIdAttrDirty);
}

/** Pending parent ID for `nodeId` from buffered writes, or undefined if unchanged in this batch. */
export function lookupPendingParent(nodeId: number): number | undefined {
  if (bufPos === 0 || !pendingTreeDirty) return undefined;
  const p = reflectApply(mapGet, pendingParentMap, [nodeId]) as number | undefined;
  if (p !== undefined) {
    if (p >= 0 && pendingClearSeq.size > 0) {
      const clearAt = reflectApply(mapGet, pendingClearSeq, [p]) as number | undefined;
      const setAt = (reflectApply(mapGet, pendingParentSeq, [nodeId]) as number | undefined) ?? 0;
      if (clearAt !== undefined && clearAt > setAt) return -1;
    }
    return p;
  }
  if (isPendingCreatedId(nodeId)) return -1;
  return undefined;
}

export function hasPendingParentClear(parentId: number): boolean {
  return (
    bufPos > 0 &&
    pendingClearSeq.size > 0 &&
    (reflectApply(mapHas, pendingClearSeq, [parentId]) as boolean)
  );
}

export function flushPendingTreeWrites(): void {
  if (bufPos > 0 && pendingTreeDirty) flushWriteBuffer();
}

export function flushPendingAttrWrite(nodeId: number): void {
  if (
    bufPos > 0 &&
    (isPendingCreatedId(nodeId) || reflectApply(setHas, pendingAttrDirty, [nodeId]))
  ) {
    flushWriteBuffer();
  }
}

export function flushPendingSubtreeAttrWrites(): void {
  if (bufPos > 0 && (pendingTreeDirty || pendingAttrDirty.size > 0)) {
    flushWriteBuffer();
  }
}

/** Installs auto-flush wrappers on the live DomHandle so reads never observe stale writes. */
export function installWriteBatch(handle: DomHandle): void {
  resetBatchState();
  activeDom = null;
  rawApplyBinaryOps = null;
  rawReserveNodeIds = null;
  rawTakeRemovedIds = null;
  batchEnabled = false;

  const proto: unknown = getProto(handle);
  if (!proto || typeof proto !== "object") return;
  const host = proto as Partial<BinaryBatchHost>;
  if (typeof host.applyBinaryOps !== "function" || typeof host.reserveNodeIds !== "function") {
    return;
  }

  activeDom = handle;
  rawApplyBinaryOps = host.applyBinaryOps;
  rawReserveNodeIds = host.reserveNodeIds;
  rawTakeRemovedIds = typeof host.takeRemovedIds === "function" ? host.takeRemovedIds : null;
  batchEnabled = true;

  for (const name of getOwnNames(proto)) {
    if (SKIP_WRAP_METHODS.has(name)) continue;
    const protoDesc = getOwnDesc(proto, name);
    if (!protoDesc || typeof protoDesc.value !== "function") continue;
    // Preserve own wrappers installed earlier (such as detached-wrappers hooks).
    const ownDesc = getOwnDesc(handle, name);
    const orig: Function =
      ownDesc && typeof ownDesc.value === "function" ? ownDesc.value : protoDesc.value;
    const callOrig = reflectApply(fnBind, fnCall, [orig]) as (...a: unknown[]) => unknown;

    let wrapped: Function;
    if (name === "free") {
      wrapped = function (this: unknown) {
        resetBatchState();
        activeDom = null;
        batchEnabled = false;
        return callOrig(this);
      };
    } else if (ATTR_NODE_READS.has(name)) {
      wrapped = function (this: unknown, nodeId: number) {
        if (
          bufPos > 0 &&
          (isPendingCreatedId(nodeId) || reflectApply(setHas, pendingAttrDirty, [nodeId]))
        ) {
          flushWriteBuffer();
        }
        return callOrig(this, nodeId);
      };
    } else if (TREE_ONLY_READS.has(name)) {
      wrapped = function (this: unknown, a: unknown, b: unknown) {
        if (bufPos > 0 && pendingTreeDirty) flushWriteBuffer();
        switch (arguments.length) {
          case 0:
            return callOrig(this);
          case 1:
            return callOrig(this, a);
          case 2:
            return callOrig(this, a, b);
          default:
            return reflectApply(orig, this, arguments);
        }
      };
    } else if (name === "nodeIdentity") {
      wrapped = function (this: unknown, nodeId: number) {
        if (bufPos > 0 && (pendingTreeDirty || reflectApply(setHas, pendingTextDirty, [nodeId]))) {
          flushWriteBuffer();
        }
        return callOrig(this, nodeId);
      };
    } else if (name === "nodeInfo") {
      wrapped = function (this: unknown, nodeId: number) {
        if (
          bufPos > 0 &&
          (pendingTreeDirty ||
            reflectApply(setHas, pendingTextDirty, [nodeId]) ||
            reflectApply(setHas, pendingAttrDirty, [nodeId]))
        ) {
          flushWriteBuffer();
        }
        return callOrig(this, nodeId);
      };
    } else {
      wrapped = function (this: unknown, a: unknown, b: unknown, c: unknown) {
        if (bufPos > 0) flushWriteBuffer();
        switch (arguments.length) {
          case 0:
            return callOrig(this);
          case 1:
            return callOrig(this, a);
          case 2:
            return callOrig(this, a, b);
          case 3:
            return callOrig(this, a, b, c);
          default:
            return reflectApply(orig, this, arguments);
        }
      };
    }
    reflectSet(handle, name, wrapped);
  }
}
