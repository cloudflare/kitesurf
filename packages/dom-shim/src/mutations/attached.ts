// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Provides bounded wasm-tree checks for document attachment and current child counts.

import { dom } from "../state.js";

// Bounded so a corrupt parent chain cannot loop, but high enough for the deep
// trees pages and WPT build (the previous 64-hop cap reported them detached).
const MAX_DOCUMENT_ATTACHMENT_ANCESTOR_HOPS = 4096;
let cachedDocId: number = -1;

export function getDocId(): number {
  if (cachedDocId >= 0) return cachedDocId;
  try {
    cachedDocId = dom.documentNodeId();
  } catch {
    cachedDocId = -1;
  }
  return cachedDocId;
}

// Whether nodeId is reachable from the document root through parentId.
// The walk stops at a fixed bound so a corrupt parent chain can't
// loop forever.
export function isAttachedToDocument(nodeId: number): boolean {
  if (typeof nodeId !== "number" || nodeId < 0) return false;
  const docId = getDocId();
  if (docId < 0) return false;
  if (nodeId === docId) return true;
  let cur = nodeId;
  for (let hops = 0; hops < MAX_DOCUMENT_ATTACHMENT_ANCESTOR_HOPS; hops++) {
    let parent: number;
    try {
      parent = dom.parentId(cur);
    } catch {
      return false;
    }
    if (parent < 0) return false;
    if (parent === docId) return true;
    cur = parent;
  }
  return false;
}

// isConnected is shadow-including: a node in a shadow tree is connected when its
// host is. The walk crosses shadowHostId once the parent chain ends at a root.
export function isShadowIncludingConnected(nodeId: number): boolean {
  if (typeof nodeId !== "number" || nodeId < 0) return false;
  const docId = getDocId();
  if (docId < 0) return false;
  if (nodeId === docId) return true;
  let cur = nodeId;
  for (let hops = 0; hops < MAX_DOCUMENT_ATTACHMENT_ANCESTOR_HOPS; hops++) {
    let next = -1;
    try {
      const parent = dom.parentId(cur);
      if (parent >= 0 && parent !== cur) {
        next = parent;
      } else {
        const host = dom.shadowHostId(cur);
        if (host >= 0 && host !== cur) next = host;
      }
    } catch {
      return false;
    }
    if (next < 0) return false;
    if (next === docId) return true;
    cur = next;
  }
  return false;
}

export function safeChildNodeCount(parentId: number): number {
  if (typeof parentId !== "number" || parentId < 0) return 0;
  try {
    return dom.childCount(parentId);
  } catch {
    return 0;
  }
}

// The child's previous sibling id, read from wasm after the mutation.
// 0 is CDP's "no previous sibling" value, also used when the child
// isn't found.
export function previousSiblingNodeId(parentId: number, childId: number): number {
  if (typeof parentId !== "number" || parentId < 0) return 0;
  if (typeof childId !== "number" || childId < 0) return 0;
  try {
    const ids = dom.childIds(parentId);
    if (!ids) return 0;
    for (let i = 0; i < ids.length; i++) {
      if (ids[i] === childId) {
        return i === 0 ? 0 : ids[i - 1];
      }
    }
    return 0;
  } catch {
    return 0;
  }
}
