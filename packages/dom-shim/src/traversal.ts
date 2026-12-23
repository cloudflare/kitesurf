// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements TreeWalker and NodeIterator over shim nodes, including removal-point updates.

import type * as Idl from "./idl/types.generated.js";
import { callbackRealmOf } from "./events/dispatch.js";

// Weak references let pre-removal updates reach live iterators without retaining abandoned ones.
const nodeIterators: WeakRef<NodeIterator>[] = [];

const NodeFilter = Object.freeze({
  FILTER_ACCEPT: 1,
  FILTER_REJECT: 2,
  FILTER_SKIP: 3,
  SHOW_ALL: 0xffffffff,
  SHOW_ELEMENT: 0x1,
  SHOW_ATTRIBUTE: 0x2,
  SHOW_TEXT: 0x4,
  SHOW_CDATA_SECTION: 0x8,
  SHOW_ENTITY_REFERENCE: 0x10,
  SHOW_ENTITY: 0x20,
  SHOW_PROCESSING_INSTRUCTION: 0x40,
  SHOW_COMMENT: 0x80,
  SHOW_DOCUMENT: 0x100,
  SHOW_DOCUMENT_TYPE: 0x200,
  SHOW_DOCUMENT_FRAGMENT: 0x400,
  SHOW_NOTATION: 0x800,
});

function isObjectLike(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

// A frame window whose frame element left the tree, or whose document lost its
// browsing context, can no longer run the filter's callback.
function isDetachedRealm(realm: object | undefined): boolean {
  if (realm === undefined) return false;
  try {
    const frameElement: unknown = Reflect.get(realm, "frameElement");
    if (isObjectLike(frameElement) && Reflect.get(frameElement, "isConnected") === false) {
      return true;
    }
    const doc: unknown = Reflect.get(realm, "document");
    return isObjectLike(doc) && Reflect.get(doc, "defaultView") === null;
  } catch {
    return false;
  }
}

// The filter's own realm owns the TypeError it can raise, so a cross-realm filter
// must throw that realm's TypeError, not the caller's.
function filterRealmTypeError(realm: object | undefined, message: string): Error {
  if (realm !== undefined) {
    try {
      const ctor: unknown = Reflect.get(realm, "TypeError");
      if (typeof ctor === "function") {
        const created: unknown = Reflect.construct(ctor, [message]);
        if (isObjectLike(created)) return created as Error;
      }
    } catch {}
  }
  return new TypeError(message);
}

// Reading a revoked Proxy throws in the realm that performs the read, so the
// message is the only portable marker.
function isRevokedProxyError(thrown: unknown): boolean {
  if (!isObjectLike(thrown)) return false;
  try {
    const message: unknown = Reflect.get(thrown, "message");
    return typeof message === "string" && message.includes("revoked");
  } catch {
    return false;
  }
}

function thrownMessage(thrown: unknown, fallback: string): string {
  if (isObjectLike(thrown)) {
    try {
      const message: unknown = Reflect.get(thrown, "message");
      if (typeof message === "string") return message;
    } catch {}
  }
  return fallback;
}

function invokeFilterCallback<T>(run: () => T, realm: object | undefined): T {
  try {
    return run();
  } catch (error) {
    if (realm !== undefined && isRevokedProxyError(error)) {
      throw filterRealmTypeError(realm, thrownMessage(error, "NodeFilter is not callable"));
    }
    throw error;
  }
}

function traversalFilterThrow(node: Idl.Node | null, whatToShow: number, filter: unknown): number {
  if (!node) return NodeFilter.FILTER_REJECT;
  const nt = node.nodeType;
  if (nt == null) return NodeFilter.FILTER_REJECT;
  const bit = 1 << (nt - 1);
  if ((whatToShow & bit) === 0) return NodeFilter.FILTER_SKIP;
  if (filter == null) return NodeFilter.FILTER_ACCEPT;
  const realm = callbackRealmOf(filter);
  if (isDetachedRealm(realm)) {
    throw filterRealmTypeError(realm, "Cannot invoke NodeFilter from a detached browsing context");
  }
  let result: unknown;
  if (typeof filter === "function") {
    result = invokeFilterCallback(() => Reflect.apply(filter, undefined, [node]), realm);
  } else if (typeof filter === "object") {
    const accept: unknown = invokeFilterCallback(() => Reflect.get(filter, "acceptNode"), realm);
    if (typeof accept !== "function") {
      throw filterRealmTypeError(
        realm,
        "TreeWalker/NodeIterator filter.acceptNode is not callable",
      );
    }
    result = invokeFilterCallback(() => Reflect.apply(accept, filter, [node]), realm);
  } else {
    throw filterRealmTypeError(realm, "TreeWalker/NodeIterator filter is not callable");
  }
  return Number(result) | 0;
}

type StoredFilter = Idl.NodeFilter | null;

class TreeWalker implements Idl.TreeWalker {
  readonly #root: Idl.Node;
  readonly #whatToShow: number;
  readonly #filter: StoredFilter;
  #current: Idl.Node;
  #active = false;
  constructor(root: Idl.Node, whatToShow: number, filter: StoredFilter) {
    this.#root = root;
    this.#whatToShow = whatToShow >>> 0 || 0;
    this.#filter = filter ?? null;
    this.#current = root;
  }
  get root() {
    return this.#root;
  }
  get whatToShow() {
    return this.#whatToShow;
  }
  get filter() {
    return this.#filter;
  }
  #accept(node: Idl.Node): number {
    if (this.#active) {
      throw new DOMException("TreeWalker: filter must not be reentrant", "InvalidStateError");
    }
    this.#active = true;
    try {
      return traversalFilterThrow(node, this.#whatToShow, this.#filter);
    } finally {
      this.#active = false;
    }
  }
  get currentNode() {
    return this.#current;
  }
  set currentNode(node: Idl.Node) {
    if (node == null || typeof node.nodeType !== "number") {
      throw new TypeError("currentNode must be a Node");
    }
    this.#current = node;
  }

  parentNode() {
    let node: Idl.Node | null = this.#current;
    while (node !== null && node !== this.#root) {
      node = node.parentNode;
      if (node === null || node === undefined) return null;
      if (this.#accept(node) === NodeFilter.FILTER_ACCEPT) {
        this.#current = node;
        return node;
      }
    }
    return null;
  }

  firstChild() {
    return this.#traverseChildren("first");
  }
  lastChild() {
    return this.#traverseChildren("last");
  }
  previousSibling() {
    return this.#traverseSiblings("prev");
  }
  nextSibling() {
    return this.#traverseSiblings("next");
  }

  #traverseChildren(dir: "first" | "last"): Idl.Node | null {
    const startCurrent = this.#current;
    let node = dir === "first" ? startCurrent.firstChild : startCurrent.lastChild;
    while (node !== null && node !== undefined) {
      const result = this.#accept(node);
      if (result === NodeFilter.FILTER_ACCEPT) {
        this.#current = node;
        return node;
      }
      if (result === NodeFilter.FILTER_SKIP) {
        const child = dir === "first" ? node.firstChild : node.lastChild;
        if (child !== null && child !== undefined) {
          node = child;
          continue;
        }
      }
      while (node !== null && node !== undefined) {
        const sib: Idl.Node | null = dir === "first" ? node.nextSibling : node.previousSibling;
        if (sib !== null && sib !== undefined) {
          node = sib;
          break;
        }
        const parent: Idl.Node | null = node.parentNode;
        if (parent === null || parent === this.#root || parent === startCurrent) {
          return null;
        }
        node = parent;
      }
    }
    return null;
  }

  #traverseSiblings(dir: "next" | "prev"): Idl.Node | null {
    let node: Idl.Node | null = this.#current;
    if (node === this.#root) return null;
    while (true) {
      let sibling: Idl.Node | null = dir === "next" ? node.nextSibling : node.previousSibling;
      while (sibling !== null && sibling !== undefined) {
        node = sibling;
        const result = this.#accept(node);
        if (result === NodeFilter.FILTER_ACCEPT) {
          this.#current = node;
          return node;
        }
        sibling = dir === "next" ? node.firstChild : node.lastChild;
        if (result === NodeFilter.FILTER_REJECT || sibling === null || sibling === undefined) {
          sibling = dir === "next" ? node.nextSibling : node.previousSibling;
        }
      }
      node = node.parentNode;
      if (node === null || node === this.#root) return null;
      if (this.#accept(node) === NodeFilter.FILTER_ACCEPT) return null;
    }
  }

  nextNode() {
    let node: Idl.Node = this.#current;
    let result: number = NodeFilter.FILTER_ACCEPT;
    while (true) {
      while (result !== NodeFilter.FILTER_REJECT && node.firstChild) {
        node = node.firstChild;
        result = this.#accept(node);
        if (result === NodeFilter.FILTER_ACCEPT) {
          this.#current = node;
          return node;
        }
      }
      let temporary: Idl.Node | null = node;
      let sibling: Idl.Node | null = null;
      while (temporary !== null) {
        if (temporary === this.#root) return null;
        sibling = temporary.nextSibling;
        if (sibling !== null && sibling !== undefined) break;
        temporary = temporary.parentNode;
      }
      if (sibling === null || sibling === undefined) return null;
      node = sibling;
      result = this.#accept(node);
      if (result === NodeFilter.FILTER_ACCEPT) {
        this.#current = node;
        return node;
      }
    }
  }

  previousNode() {
    let node: Idl.Node = this.#current;
    while (node !== this.#root) {
      let sibling: Idl.Node | null = node.previousSibling;
      while (sibling !== null && sibling !== undefined) {
        node = sibling;
        let result = this.#accept(node);
        while (result !== NodeFilter.FILTER_REJECT && node.lastChild) {
          node = node.lastChild;
          result = this.#accept(node);
        }
        if (result === NodeFilter.FILTER_ACCEPT) {
          this.#current = node;
          return node;
        }
        sibling = node.previousSibling;
      }
      if (node === this.#root || node.parentNode === null) return null;
      node = node.parentNode;
      if (node === this.#root) return null;
      if (this.#accept(node) === NodeFilter.FILTER_ACCEPT) {
        this.#current = node;
        return node;
      }
    }
    return null;
  }
}

let preRemoveIterator!: (iterator: NodeIterator, removedNode: Idl.Node) => void;
class NodeIterator implements Idl.NodeIterator {
  readonly #root: Idl.Node;
  readonly #whatToShow: number;
  readonly #filter: StoredFilter;
  #reference: Idl.Node;
  #pointerBefore = true;
  // A traversal in progress holds its candidate here so a filter that removes
  // nodes can retarget the position it is about to commit.
  #inFlightNode: Idl.Node | null = null;
  #inFlightBefore = false;
  #active = false;
  static {
    preRemoveIterator = (iterator, removedNode) => iterator.#preRemove(removedNode);
  }
  constructor(root: Idl.Node, whatToShow: number, filter: StoredFilter) {
    this.#root = root;
    this.#whatToShow = whatToShow >>> 0 || 0;
    this.#filter = filter ?? null;
    this.#reference = root;
    try {
      nodeIterators.push(new WeakRef(this));
    } catch {}
  }
  get root() {
    return this.#root;
  }
  get whatToShow() {
    return this.#whatToShow;
  }
  get filter() {
    return this.#filter;
  }
  get referenceNode() {
    return this.#reference;
  }
  get pointerBeforeReferenceNode() {
    return this.#pointerBefore;
  }

  detach() {}

  #accept(node: Idl.Node): number {
    if (this.#active) {
      throw new DOMException("NodeIterator: filter must not be reentrant", "InvalidStateError");
    }
    this.#active = true;
    try {
      return traversalFilterThrow(node, this.#whatToShow, this.#filter);
    } finally {
      this.#active = false;
    }
  }

  nextNode() {
    this.#inFlightNode = this.#reference;
    this.#inFlightBefore = this.#pointerBefore;
    try {
      while (this.#advanceForward()) {
        const candidate = this.#inFlightNode;
        if (candidate === null) return null;
        // `referenceNode` keeps reporting the last accepted node while the
        // filter runs, so a filter that removes the candidate only retargets
        // the position this call is about to commit.
        const filterResult = this.#accept(candidate);
        if (filterResult === NodeFilter.FILTER_ACCEPT) {
          this.#reference = this.#inFlightNode ?? candidate;
          this.#pointerBefore = this.#inFlightBefore;
          return candidate;
        }
      }
      return null;
    } finally {
      this.#inFlightNode = null;
    }
  }

  previousNode() {
    this.#inFlightNode = this.#reference;
    this.#inFlightBefore = this.#pointerBefore;
    try {
      while (this.#advanceBackward()) {
        const candidate = this.#inFlightNode;
        if (candidate === null) return null;
        const filterResult = this.#accept(candidate);
        if (filterResult === NodeFilter.FILTER_ACCEPT) {
          this.#reference = this.#inFlightNode ?? candidate;
          this.#pointerBefore = this.#inFlightBefore;
          return candidate;
        }
      }
      return null;
    } finally {
      this.#inFlightNode = null;
    }
  }

  #advanceForward(): boolean {
    if (this.#inFlightBefore) {
      this.#inFlightBefore = false;
      return true;
    }
    const current = this.#inFlightNode;
    if (current === null) return false;
    const next = nextInSubtree(current, this.#root);
    if (next === null) return false;
    this.#inFlightNode = next;
    return true;
  }

  #advanceBackward(): boolean {
    if (!this.#inFlightBefore) {
      this.#inFlightBefore = true;
      return true;
    }
    const current = this.#inFlightNode;
    if (current === null) return false;
    const prev = prevInSubtree(current, this.#root);
    if (prev === null) return false;
    this.#inFlightNode = prev;
    return true;
  }

  // https://dom.spec.whatwg.org/#nodeiterator-pre-removing-steps: where a
  // position inside the removed subtree moves to, or null when it does not move.
  #retargetPair(
    removedNode: Idl.Node,
    ref: Idl.Node,
    before: boolean,
  ): { node: Idl.Node; before: boolean } | null {
    if (removedNode === this.#root) return null;
    if (!isInclusiveAncestor(removedNode, ref)) return null;
    if (isInclusiveAncestor(removedNode, this.#root)) return null;
    if (!before) {
      const previous = previousNodeFlat(removedNode);
      return previous ? { node: previous, before: false } : null;
    }
    // Only a following node inside root counts; ascending past root would move
    // the reference out of the iterator's subtree.
    const next = nextNodeAfterDescendants(removedNode, this.#root);
    if (next) return { node: next, before: true };
    const previous = previousNodeFlat(removedNode);
    return previous ? { node: previous, before: false } : null;
  }

  // Reposition before detach while the removed subtree's old neighbors are still available.
  #preRemove(removedNode: Idl.Node): void {
    const updatedReference = this.#retargetPair(removedNode, this.#reference, this.#pointerBefore);
    if (updatedReference) {
      this.#reference = updatedReference.node;
      this.#pointerBefore = updatedReference.before;
    }
    const inFlight = this.#inFlightNode;
    if (inFlight !== null) {
      const updatedInFlight = this.#retargetPair(removedNode, inFlight, this.#inFlightBefore);
      if (updatedInFlight) {
        this.#inFlightNode = updatedInFlight.node;
        this.#inFlightBefore = updatedInFlight.before;
      }
    }
  }
}

function nextInSubtree(node: Idl.Node, root: Idl.Node): Idl.Node | null {
  if (node.firstChild) return node.firstChild;
  let n: Idl.Node | null = node;
  while (n) {
    if (n === root) return null;
    if (n.nextSibling) return n.nextSibling;
    n = n.parentNode;
  }
  return null;
}
function prevInSubtree(node: Idl.Node, root: Idl.Node): Idl.Node | null {
  if (node === root) return null;
  if (node.previousSibling) {
    let n = node.previousSibling;
    while (n.lastChild) n = n.lastChild;
    return n;
  }
  return node.parentNode || null;
}

function isInclusiveAncestor(node: Idl.Node, candidate: Idl.Node | null): boolean {
  let n: Idl.Node | null = candidate;
  while (n) {
    if (n === node) return true;
    n = n.parentNode;
  }
  return false;
}
function previousNodeFlat(node: Idl.Node | null): Idl.Node | null {
  if (!node) return null;
  if (node.previousSibling) {
    let n = node.previousSibling;
    while (n.lastChild) n = n.lastChild;
    return n;
  }
  return node.parentNode || null;
}
function nextNodeAfterDescendants(node: Idl.Node, root?: Idl.Node): Idl.Node | null {
  let n: Idl.Node | null = node;
  while (n) {
    if (n === root) return null;
    if (n.nextSibling) return n.nextSibling;
    n = n.parentNode;
  }
  return null;
}
function runIteratorPreRemove(removedNode: Idl.Node | null): void {
  if (!removedNode) return;
  // Sweep + filter the registry, dropping dead WeakRefs as we go.
  const live: WeakRef<NodeIterator>[] = [];
  for (const ref of nodeIterators) {
    const iter = ref.deref();
    if (!iter) continue;
    live.push(ref);
    preRemoveIterator(iter, removedNode);
  }
  nodeIterators.length = 0;
  for (const ref of live) nodeIterators.push(ref);
}

export {
  NodeFilter,
  TreeWalker,
  NodeIterator,
  traversalFilterThrow,
  runIteratorPreRemove,
  nextInSubtree,
  prevInSubtree,
  isInclusiveAncestor,
  previousNodeFlat,
  nextNodeAfterDescendants,
};
