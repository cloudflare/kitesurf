// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Provides wasm-tree checks for document attachment and current child counts.

import { dom } from "../state.js";

// The bits of DomHandle.subtreeContent, which can report too much. What acts on a bit still has to
// look for the nodes itself.
export const HAS_NAMES = 1;
export const HAS_RESOURCES = 2;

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
// The wasm parent links form a tree, so the walk ends at the root.
export function isAttachedToDocument(nodeId: number): boolean {
  if (typeof nodeId !== "number" || nodeId < 0) return false;
  const docId = getDocId();
  if (docId < 0) return false;
  if (nodeId === docId) return true;
  let cur = nodeId;
  for (;;) {
    let parent: number;
    try {
      parent = dom.parentId(cur);
    } catch {
      return false;
    }
    if (parent < 0 || parent === cur) return false;
    if (parent === docId) return true;
    cur = parent;
  }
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
