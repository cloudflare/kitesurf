// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements Range, StaticRange, and Selection and updates boundary points after DOM mutations.

import type * as Idl from "./idl/types.generated.js";
import {
  documentImpl as document,
  liveDocument,
  liveWindow,
  dom,
  createDocumentFragmentInternal,
  parseFragmentInContext,
  isCharacterDataNode,
  isDocumentNode,
  isShadowRootNode,
  isTextNode,
  isElementNode,
  nodeFor,
  activeElement,
  registerDocumentResetHook,
} from "./state.js";
import { KsEvent } from "./events/event.js";
import { dispatchTrustedEvent } from "./events/dispatch.js";
import { bumpMutationSeq } from "./mutations/seq.js";
import { getInternalState } from "./internal-state.js";
import { markRuntimeCreatedScript } from "./mutations/observer.js";
import { recordParsedChildren, withCustomElementReactions } from "./custom-element-reactions.js";
import {
  hasParsedHandle,
  nodeListGetters,
  nodeOwnerDoc,
  selectionState,
  visibleInputValue,
} from "./registries.js";
import { makeDomRect, makeDomRectList } from "./element/rect.js";
import { cloneWrapper, type NodeBase } from "./node-base.js";
import {
  ATTRIBUTE_NODE,
  CDATA_SECTION_NODE,
  COMMENT_NODE,
  DOCUMENT_NODE,
  DOCUMENT_FRAGMENT_NODE,
  DOCTYPE_NODE,
  ELEMENT_NODE,
  HTML_NS,
  PROCESSING_INSTRUCTION_NODE,
  TEXT_NODE,
} from "./constants.js";
import type { DetachedDocument } from "./document.js";
import type { ParsedDocument } from "./parser.js";
import type { DocumentFragmentImpl, NodeListCls, ShadowRootImpl } from "./collections.js";
import type { Element } from "./element/element.js";
import { parseDeclarationText, splitDeclarations } from "./util/strings.js";
import { paragraphRtl, stepText, type ModifyDirection } from "./selection-modify.js";
type LiveRangeEntry = RangeBounds<BoundaryNode | null> & {
  composedSel?: boolean;
  // A selection range whose endpoint was removed from a shadow tree no longer
  // represents a selection, even if the host is reinserted before the next read.
  invalidated?: boolean;
};

// The Selection's legacy range entry, so removal can invalidate it without
// touching ordinary Range objects, which follow their own rescoping rules.
let selectionRangeEntry: LiveRangeEntry | null = null;

const MAX_COMPOSED_ANCESTOR_HOPS = 4096;
const MAX_SELECTION_ANCESTOR_HOPS = 1024;

// Weak references let mutation hooks adjust live endpoints without retaining unused ranges.
const liveRangeRefs = new Set<WeakRef<LiveRangeEntry>>();
const rangeFinalizer =
  typeof FinalizationRegistry !== "undefined"
    ? new FinalizationRegistry((ref: WeakRef<LiveRangeEntry>) => {
        liveRangeRefs.delete(ref);
      })
    : null;
const liveRanges = {
  get size() {
    return liveRangeRefs.size;
  },
  add(range: LiveRangeEntry): void {
    const ref = new WeakRef(range);
    liveRangeRefs.add(ref);
    if (rangeFinalizer) rangeFinalizer.register(range, ref);
  },
  *[Symbol.iterator](): IterableIterator<LiveRangeEntry> {
    for (const ref of liveRangeRefs) {
      const range = ref.deref();
      if (!range) {
        liveRangeRefs.delete(ref);
        continue;
      }
      yield range;
    }
  },
};

function nodeLength(node: BoundaryNode | null | undefined): number {
  if (!node) return 0;
  const t = node.nodeType;
  if (isCharacterDataNode(node)) {
    const d = node.data;
    return typeof d === "string" ? d.length : 0;
  }
  // An Attr is not a CharacterData node and has no children, so its length is
  // 0, never the length of its value. https://dom.spec.whatwg.org/#concept-node-length
  if (t === ATTRIBUTE_NODE) return 0;
  if (t === DOCTYPE_NODE) return 0;
  const kids = node.childNodes;
  return kids ? kids.length : 0;
}

function nodeIndexOf(node: BoundaryNode | null | undefined): number {
  const parent = node?.parentNode;
  return parent ? Array.prototype.indexOf.call(childArray(parent), node) : -1;
}

function childArray(node: NodeBase | DetachedDocument): ArrayLike<NodeBase> {
  const kids = node.childNodes as NodeListCls<NodeBase>;
  const get = nodeListGetters.get(kids);
  return get ? get() : kids;
}

function rootOf(node: BoundaryNode | null | undefined): BoundaryNode | null | undefined {
  let cur = node;
  while (cur) {
    // An Attr answers undefined rather than null for parentNode, so normalize it.
    const parent = cur.parentNode ?? null;
    if (!parent) return cur;
    cur = parent;
  }
  return cur;
}

// A slottable renders inside its slot's tree, so a light-DOM node can sit in a
// shadow root nested deeper than its own tree root.
function flatTreeRootOf(node: BoundaryNode | null | undefined): BoundaryNode | null | undefined {
  let cur: BoundaryNode | null | undefined = node;
  let hops = 0;
  while (cur && hops++ < MAX_COMPOSED_ANCESTOR_HOPS) {
    const id = "_id" in cur ? cur._id : undefined;
    if (typeof id !== "number" || id < 0) break;
    let slot: NodeBase | null = null;
    try {
      const slotId = dom.assignedSlotOf(id);
      if (slotId >= 0) slot = nodeFor(slotId);
    } catch {}
    if (!slot) break;
    cur = slot;
  }
  return rootOf(cur);
}

function isInclusiveDescendant(
  ancestor: BoundaryNode | null | undefined,
  node: BoundaryNode | null | undefined,
): boolean {
  // A DetachedDocument has no _id.
  const ancestorId = ancestor && "_id" in ancestor ? ancestor._id : undefined;
  const nodeId = node && "_id" in node ? node._id : undefined;
  if (
    ancestor !== node &&
    typeof ancestorId === "number" &&
    typeof nodeId === "number" &&
    ancestorId >= 0 &&
    nodeId >= 0
  ) {
    try {
      return dom.isInclusiveAncestor(ancestorId, nodeId) === true;
    } catch {}
  }
  let cur = node;
  while (cur) {
    if (cur === ancestor) return true;
    cur = cur.parentNode ?? null;
  }
  return false;
}

function compareBoundary(aN: BoundaryNode, aO: number, bN: BoundaryNode, bO: number): number {
  if (aN === bN) {
    if (aO < bO) return -1;
    if (aO > bO) return 1;
    return 0;
  }
  if (rootOf(aN) !== rootOf(bN)) return NaN;
  if (isInclusiveDescendant(bN, aN) && aN !== bN) {
    let cur = aN;
    while (cur.parentNode && cur.parentNode !== bN) cur = cur.parentNode;
    const idx = nodeIndexOf(cur);
    return idx < bO ? -1 : 1;
  }
  if (isInclusiveDescendant(aN, bN) && aN !== bN) {
    let cur = bN;
    while (cur.parentNode && cur.parentNode !== aN) cur = cur.parentNode;
    const idx = nodeIndexOf(cur);
    return idx < aO ? 1 : -1;
  }
  const aAncestors: BoundaryNode[] = [];
  let cur: BoundaryNode | null = aN;
  while (cur) {
    aAncestors.push(cur);
    cur = cur.parentNode;
  }
  let bCur: BoundaryNode | null = bN;
  while (bCur) {
    const i = aAncestors.indexOf(bCur);
    if (i >= 0) {
      const aChild = i === 0 ? null : aAncestors[i - 1];
      let bChild = bN;
      while (bChild.parentNode && bChild.parentNode !== bCur) bChild = bChild.parentNode;
      const aIdx = aChild ? nodeIndexOf(aChild) : -1;
      const bIdx = nodeIndexOf(bChild);
      if (aIdx === bIdx) return 0;
      return aIdx < bIdx ? -1 : 1;
    }
    bCur = bCur.parentNode;
  }
  return NaN;
}

function rangeAssertNotDoctype(node: BoundaryNode | null | undefined, opName: string): void {
  if (node && node.nodeType === DOCTYPE_NODE) {
    throw new DOMException(
      opName + ": doctype is not a valid boundary point node",
      "InvalidNodeTypeError",
    );
  }
}

function rangeAssertOffsetInBounds(node: BoundaryNode, offset: number, opName: string): void {
  const u = offset >>> 0;
  const len = nodeLength(node);
  if (u > len) {
    throw new DOMException(
      opName + ": offset " + u + " exceeds node length " + len,
      "IndexSizeError",
    );
  }
}

function nodeIsContainedBy(node: BoundaryNode, range: object): boolean {
  const parent = node.parentNode;
  if (!parent) return false;
  const idx = nodeIndexOf(node);
  const startVsBefore = compareBoundary(
    rangeBounds(range).startContainer,
    rangeBounds(range).startOffset,
    parent,
    idx,
  );
  const endVsAfter = compareBoundary(
    rangeBounds(range).endContainer,
    rangeBounds(range).endOffset,
    parent,
    idx + 1,
  );
  return startVsBefore <= 0 && endVsAfter >= 0;
}
function nodeIsPartiallyContained(node: BoundaryNode, range: object) {
  const startInSubtree = isInclusiveDescendant(node, rangeBounds(range).startContainer);
  const endInSubtree = isInclusiveDescendant(node, rangeBounds(range).endContainer);
  return startInSubtree !== endInSubtree;
}
function isInclusiveAncestorOf(
  ancestor: BoundaryNode | null | undefined,
  other: BoundaryNode | null | undefined,
): boolean {
  return isInclusiveDescendant(ancestor, other);
}

function makeDOMException(name: string, msg: string): Error {
  try {
    return new DOMException(msg, name);
  } catch {
    return Object.assign(new Error(msg), { name });
  }
}

function rangePartiallyContainedNonTextNodes(range: object) {
  function isText(t: number) {
    return t === TEXT_NODE || t === CDATA_SECTION_NODE;
  }
  function walk(node: BoundaryNode): boolean {
    if (
      node !== rangeBounds(range).startContainer &&
      node !== rangeBounds(range).endContainer &&
      nodeIsPartiallyContained(node, range) &&
      !isText(node.nodeType)
    ) {
      return true;
    }
    const kids = childArray(node);
    if (kids) {
      for (let i = 0; i < kids.length; i++) {
        const kid = kids[i];
        if (kid !== undefined && walk(kid)) return true;
      }
    }
    return false;
  }
  let common: BoundaryNode | null = rangeBounds(range).startContainer;
  while (common && !isInclusiveDescendant(common, rangeBounds(range).endContainer)) {
    common = common.parentNode;
  }
  if (!common) return false;
  return walk(common);
}

function rangeCommonAncestor(range: object) {
  let n: BoundaryNode | null = rangeBounds(range).startContainer;
  while (n && !isInclusiveDescendant(n, rangeBounds(range).endContainer)) {
    n = n.parentNode;
  }
  return n;
}

function makeTransientRange(
  sN: BoundaryNode,
  sO: number,
  eN: BoundaryNode,
  eO: number,
): AbstractRangeImpl {
  return new AbstractRangeImpl(ABSTRACT_RANGE_TOKEN, sN, sO, eN, eO);
}

// The pre-insertion checks insertNode can make before it touches the tree.
// insertBefore owns the rest of the hierarchy rules; these are the ones that
// must throw without first detaching the node from its current parent.
function rangeAssertInsertable(parent: BoundaryNode, node: BoundaryNode): void {
  const nodeType = node.nodeType;
  if (nodeType === ATTRIBUTE_NODE || nodeType === DOCUMENT_NODE) {
    throw makeDOMException(
      "HierarchyRequestError",
      nodeType === ATTRIBUTE_NODE
        ? "insertNode: cannot insert an Attr node"
        : "insertNode: cannot insert a Document node",
    );
  }
  if (isInclusiveDescendant(node, parent)) {
    throw makeDOMException(
      "HierarchyRequestError",
      "insertNode: cannot insert a node into itself or its own descendant",
    );
  }
  const parentType = parent.nodeType;
  if (parentType === DOCUMENT_NODE && (nodeType === TEXT_NODE || nodeType === CDATA_SECTION_NODE)) {
    throw makeDOMException(
      "HierarchyRequestError",
      "insertNode: a Document cannot have a Text node child",
    );
  }
  if (nodeType === DOCTYPE_NODE && parentType !== DOCUMENT_NODE) {
    throw makeDOMException(
      "HierarchyRequestError",
      "insertNode: a DocumentType can only be inserted into a Document",
    );
  }
}

function rangeCloneOrExtract(
  range: AbstractRangeImpl,
  mode: "clone" | "extract",
): DocumentFragmentImpl {
  const frag = liveDocument().createDocumentFragment();
  if (range.collapsed) return frag;

  const origStartN = rangeBounds(range).startContainer;
  const origStartO = rangeBounds(range).startOffset;
  const origEndN = rangeBounds(range).endContainer;
  const origEndO = rangeBounds(range).endOffset;
  const isCharData = isCharacterDataNode;

  // Only a Selection can pair boundary points from two trees. Such a range has
  // no content in either tree, so clone/extract report an empty fragment rather
  // than failing on a missing common ancestor.
  if (rootOf(origStartN) !== rootOf(origEndN)) return frag;

  if (origStartN === origEndN && isCharacterDataNode(origStartN)) {
    const clone = cloneWrapper(origStartN, false);
    try {
      clone.data = origStartN.substringData(origStartO, origEndO - origStartO);
    } catch {
      const d = origStartN.data || "";
      clone.data = d.slice(origStartO, origEndO);
    }
    frag.appendChild(clone);
    if (mode === "extract") {
      if (typeof origStartN.replaceData === "function") {
        origStartN.replaceData(origStartO, origEndO - origStartO, "");
      } else {
        const d = origStartN.data || "";
        origStartN.data = d.slice(0, origStartO) + d.slice(origEndO);
      }
      rangeBounds(range).endContainer = origStartN;
      rangeBounds(range).endOffset = origStartO;
    }
    return frag;
  }

  const commonAncestor = rangeCommonAncestor(range);
  // Both boundary points share a root, so this only fails on a corrupt range.
  if (!commonAncestor) throw new TypeError("Range has no common ancestor");

  let firstPartiallyContainedChild: NodeBase | null = null;
  if (!isInclusiveAncestorOf(origStartN, origEndN)) {
    const kids = childArray(commonAncestor);
    for (let i = 0; i < kids.length; i++) {
      const kid = kids[i];
      if (kid !== undefined && nodeIsPartiallyContained(kid, range)) {
        firstPartiallyContainedChild = kid;
        break;
      }
    }
  }
  let lastPartiallyContainedChild: NodeBase | null = null;
  if (!isInclusiveAncestorOf(origEndN, origStartN)) {
    const kids = childArray(commonAncestor);
    for (let i = kids.length - 1; i >= 0; i--) {
      const kid = kids[i];
      if (kid !== undefined && nodeIsPartiallyContained(kid, range)) {
        lastPartiallyContainedChild = kid;
        break;
      }
    }
  }

  const containedChildren: NodeBase[] = [];
  {
    const kids = childArray(commonAncestor);
    for (let i = 0; i < kids.length; i++) {
      const kid = kids[i];
      if (kid !== undefined && nodeIsContainedBy(kid, range)) containedChildren.push(kid);
    }
  }
  for (const c of containedChildren) {
    if (c.nodeType === DOCTYPE_NODE) {
      throw makeDOMException(
        "HierarchyRequestError",
        "Range." +
          (mode === "clone" ? "cloneContents" : "extractContents") +
          ": cannot include a DocumentType",
      );
    }
  }

  let newNode = origStartN;
  let newOffset = origStartO;
  if (!isInclusiveAncestorOf(origStartN, origEndN)) {
    let reference = origStartN;
    while (reference.parentNode && !isInclusiveAncestorOf(reference.parentNode, origEndN)) {
      reference = reference.parentNode;
    }
    if (reference.parentNode) {
      newNode = reference.parentNode;
      newOffset = nodeIndexOf(reference) + 1;
    }
  }

  // A character-data first partially contained child is origStartN.
  if (isCharData(firstPartiallyContainedChild) && isCharacterDataNode(origStartN)) {
    const clone = cloneWrapper(origStartN, false);
    const len = nodeLength(origStartN);
    try {
      clone.data = origStartN.substringData(origStartO, len - origStartO);
    } catch {
      const d = origStartN.data || "";
      clone.data = d.slice(origStartO, len);
    }
    frag.appendChild(clone);
    if (mode === "extract") {
      if (typeof origStartN.replaceData === "function") {
        origStartN.replaceData(origStartO, len - origStartO, "");
      } else {
        const d = origStartN.data || "";
        origStartN.data = d.slice(0, origStartO);
      }
    }
  } else if (firstPartiallyContainedChild) {
    const clone = cloneWrapper(firstPartiallyContainedChild, false);
    frag.appendChild(clone);
    const subrange = makeTransientRange(
      origStartN,
      origStartO,
      firstPartiallyContainedChild,
      nodeLength(firstPartiallyContainedChild),
    );
    const subFrag = rangeCloneOrExtract(subrange, mode);
    clone.appendChild(subFrag);
  }

  for (const c of containedChildren) {
    if (mode === "clone") {
      frag.appendChild(cloneWrapper(c, true));
    } else {
      frag.appendChild(c);
    }
  }

  // A character-data last partially contained child is origEndN.
  if (isCharData(lastPartiallyContainedChild) && isCharacterDataNode(origEndN)) {
    const clone = cloneWrapper(origEndN, false);
    try {
      clone.data = origEndN.substringData(0, origEndO);
    } catch {
      const d = origEndN.data || "";
      clone.data = d.slice(0, origEndO);
    }
    frag.appendChild(clone);
    if (mode === "extract") {
      if (typeof origEndN.replaceData === "function") {
        origEndN.replaceData(0, origEndO, "");
      } else {
        const d = origEndN.data || "";
        origEndN.data = d.slice(origEndO);
      }
    }
  } else if (lastPartiallyContainedChild) {
    const clone = cloneWrapper(lastPartiallyContainedChild, false);
    frag.appendChild(clone);
    const subrange = makeTransientRange(lastPartiallyContainedChild, 0, origEndN, origEndO);
    const subFrag = rangeCloneOrExtract(subrange, mode);
    clone.appendChild(subFrag);
  }

  if (mode === "extract") {
    rangeBounds(range).startContainer = newNode;
    rangeBounds(range).startOffset = newOffset;
    rangeBounds(range).endContainer = newNode;
    rangeBounds(range).endOffset = newOffset;
  }
  return frag;
}

function rangeExtractOrDelete(range: AbstractRangeImpl): void {
  if (range.collapsed) return;
  // A cross-tree range (see rangeCloneOrExtract) has nothing to delete, and no
  // common ancestor to delete it from.
  if (rootOf(rangeBounds(range).startContainer) !== rootOf(rangeBounds(range).endContainer)) {
    return;
  }
  rangeCloneOrExtract(range, "extract");
}

// A DetachedDocument (createDocument, DOMParser-free XML documents) can hold
// a boundary point too.
type BoundaryNode = NodeBase | DetachedDocument;
interface RangeBounds<N = BoundaryNode> {
  startContainer: N;
  startOffset: number;
  endContainer: N;
  endOffset: number;
}
let boundsOf!: (range: object) => RangeBounds | undefined;
function rangeBounds(range: object): RangeBounds {
  const bounds = boundsOf(range);
  if (!bounds) throw new TypeError("Illegal invocation");
  return bounds;
}

const ABSTRACT_RANGE_TOKEN = Symbol("kitesurfAbstractRange");

class AbstractRangeImpl implements Idl.AbstractRange {
  readonly #bounds: RangeBounds;
  static {
    boundsOf = (range) => (#bounds in range ? range.#bounds : undefined);
  }
  constructor(
    token: symbol,
    startContainer: BoundaryNode,
    startOffset: number,
    endContainer: BoundaryNode,
    endOffset: number,
  ) {
    if (token !== ABSTRACT_RANGE_TOKEN) throw new TypeError("Illegal constructor");
    this.#bounds = { startContainer, startOffset, endContainer, endOffset };
  }
  get startContainer(): BoundaryNode {
    return this.#bounds.startContainer;
  }
  get startOffset() {
    return this.#bounds.startOffset;
  }
  get endContainer(): BoundaryNode {
    return this.#bounds.endContainer;
  }
  get endOffset() {
    return this.#bounds.endOffset;
  }
  get collapsed() {
    const b = this.#bounds;
    return b.startContainer === b.endContainer && b.startOffset === b.endOffset;
  }
}

class RangeImpl extends AbstractRangeImpl implements Idl.Range {
  static START_TO_START = 0;
  static START_TO_END = 1;
  static END_TO_END = 2;
  static END_TO_START = 3;

  // createRange passes its document. A DOMParser ParsedDocument is not a
  // BoundaryNode: the Range code reads it only through the node members it
  // shares (nodeType, childNodes, parentNode), as it always has.
  constructor(ownerDoc?: BoundaryNode | ParsedDocument | null) {
    const def = (ownerDoc != null ? ownerDoc : liveDocument()) as BoundaryNode;
    super(ABSTRACT_RANGE_TOKEN, def, 0, def, 0);
    liveRanges.add(rangeBounds(this));
  }

  get commonAncestorContainer() {
    let cur: BoundaryNode | null = rangeBounds(this).startContainer;
    while (cur && !isInclusiveDescendant(cur, rangeBounds(this).endContainer)) {
      cur = cur.parentNode;
    }
    return cur || rangeBounds(this).startContainer;
  }

  _setStartInternal(node: BoundaryNode, offset: number): void {
    rangeAssertNotDoctype(node, "setStart");
    rangeAssertOffsetInBounds(node, offset, "setStart");
    // Ranges cannot span roots; setting an endpoint in another root collapses the other endpoint.
    const sameRoot = rootOf(node) === rootOf(rangeBounds(this).endContainer);
    const order = sameRoot
      ? compareBoundary(node, offset, rangeBounds(this).endContainer, rangeBounds(this).endOffset)
      : NaN;
    rangeBounds(this).startContainer = node;
    rangeBounds(this).startOffset = offset >>> 0;
    if (!sameRoot || order > 0) {
      rangeBounds(this).endContainer = node;
      rangeBounds(this).endOffset = offset >>> 0;
    }
    selNotifyRangeMutated(this, "start");
  }
  _setEndInternal(node: BoundaryNode, offset: number): void {
    rangeAssertNotDoctype(node, "setEnd");
    rangeAssertOffsetInBounds(node, offset, "setEnd");
    const sameRoot = rootOf(node) === rootOf(rangeBounds(this).startContainer);
    const order = sameRoot
      ? compareBoundary(
          rangeBounds(this).startContainer,
          rangeBounds(this).startOffset,
          node,
          offset,
        )
      : NaN;
    rangeBounds(this).endContainer = node;
    rangeBounds(this).endOffset = offset >>> 0;
    if (!sameRoot || order > 0) {
      rangeBounds(this).startContainer = node;
      rangeBounds(this).startOffset = offset >>> 0;
    }
    selNotifyRangeMutated(this, "end");
  }

  setStart(node: BoundaryNode, offset: number) {
    this._setStartInternal(node, offset >>> 0);
  }
  setEnd(node: BoundaryNode, offset: number) {
    this._setEndInternal(node, offset >>> 0);
  }
  setStartBefore(node: BoundaryNode) {
    const parent = node && node.parentNode;
    if (!parent) {
      throw new DOMException("setStartBefore: node has no parent", "InvalidNodeTypeError");
    }
    this._setStartInternal(parent, nodeIndexOf(node));
  }
  setStartAfter(node: BoundaryNode) {
    const parent = node && node.parentNode;
    if (!parent) {
      throw new DOMException("setStartAfter: node has no parent", "InvalidNodeTypeError");
    }
    this._setStartInternal(parent, nodeIndexOf(node) + 1);
  }
  setEndBefore(node: BoundaryNode) {
    const parent = node && node.parentNode;
    if (!parent) {
      throw new DOMException("setEndBefore: node has no parent", "InvalidNodeTypeError");
    }
    this._setEndInternal(parent, nodeIndexOf(node));
  }
  setEndAfter(node: BoundaryNode) {
    const parent = node && node.parentNode;
    if (!parent) {
      throw new DOMException("setEndAfter: node has no parent", "InvalidNodeTypeError");
    }
    this._setEndInternal(parent, nodeIndexOf(node) + 1);
  }
  collapse(toStart?: boolean) {
    if (toStart) {
      rangeBounds(this).endContainer = rangeBounds(this).startContainer;
      rangeBounds(this).endOffset = rangeBounds(this).startOffset;
    } else {
      rangeBounds(this).startContainer = rangeBounds(this).endContainer;
      rangeBounds(this).startOffset = rangeBounds(this).endOffset;
    }
    selNotifyRangeMutated(this);
  }
  selectNode(node: BoundaryNode) {
    const parent = node && node.parentNode;
    if (!parent) {
      throw new DOMException("selectNode: node has no parent", "InvalidNodeTypeError");
    }
    rangeAssertNotDoctype(parent, "selectNode");
    const idx = nodeIndexOf(node);
    rangeBounds(this).startContainer = parent;
    rangeBounds(this).startOffset = idx;
    rangeBounds(this).endContainer = parent;
    rangeBounds(this).endOffset = idx + 1;
    selNotifyRangeMutated(this);
  }
  selectNodeContents(node: BoundaryNode) {
    rangeAssertNotDoctype(node, "selectNodeContents");
    rangeBounds(this).startContainer = node;
    rangeBounds(this).startOffset = 0;
    rangeBounds(this).endContainer = node;
    rangeBounds(this).endOffset = nodeLength(node);
    selNotifyRangeMutated(this);
  }
  cloneRange() {
    const clone = new RangeImpl();
    rangeBounds(clone).startContainer = rangeBounds(this).startContainer;
    rangeBounds(clone).startOffset = rangeBounds(this).startOffset;
    rangeBounds(clone).endContainer = rangeBounds(this).endContainer;
    rangeBounds(clone).endOffset = rangeBounds(this).endOffset;
    return clone;
  }
  createContextualFragment(markup: Idl.TrustedHTML | string): Idl.DocumentFragment {
    const node = rangeBounds(this).startContainer;
    const doc = isDocumentNode(node) ? node : node.ownerDocument;
    // Only a document has no owner document, and that took the first arm.
    if (!doc) throw new TypeError("createContextualFragment: start container has no document");
    let element = isElementNode(node)
      ? node
      : node.nodeType === TEXT_NODE || node.nodeType === COMMENT_NODE
        ? node.parentElement
        : null;
    if (!element || (element.localName === "html" && element.namespaceURI === HTML_NS)) {
      element = null;
    }
    const ns = element ? element.namespaceURI : HTML_NS;
    const localName = element ? element.localName : "body";
    const html = String(markup);
    if (hasParsedHandle(doc)) {
      // A DOMParser document owns the private parsed handle; a DetachedDocument
      // takes the live route below and keeps its own backing.
      const detached = doc as DetachedDocument;
      const context = detached.createElementNS(ns, localName);
      context.innerHTML = html;
      const fragment = detached.createDocumentFragment();
      while (context.firstChild) fragment.appendChild(context.firstChild);
      return fragment;
    }
    return withCustomElementReactions(() => {
      const fragment = createDocumentFragmentInternal();
      if (doc !== document) nodeOwnerDoc.set(fragment, doc);
      parseFragmentInContext(fragment, ns, localName, html, doc !== document);
      for (const id of dom.querySelectorAllInSubtree(fragment._id, "script")) {
        markRuntimeCreatedScript(id);
      }
      recordParsedChildren(fragment);
      return fragment;
    });
  }
  detach() {}
  getClientRects() {
    const rect = this._approxRangeRect();
    return makeDomRectList(rect ? [rect] : []);
  }
  getBoundingClientRect() {
    const rect = this._approxRangeRect();
    return rect || makeDomRect(0, 0, 0, 0);
  }
  _approxRangeRect(): Idl.DOMRect | null {
    let node: BoundaryNode | null = rangeBounds(this).startContainer;
    if (node && node.nodeType === TEXT_NODE) {
      node = node.parentNode;
    }
    if (
      !node ||
      !("getBoundingClientRect" in node) ||
      typeof node.getBoundingClientRect !== "function"
    ) {
      return null;
    }
    try {
      return node.getBoundingClientRect();
    } catch {
      return null;
    }
  }

  compareBoundaryPoints(how: number, other: Idl.Range) {
    how = (how >>> 0) & 0xffff;
    if (!other || !(other instanceof RangeImpl)) {
      throw new TypeError("compareBoundaryPoints: source range is not a Range");
    }
    if (how !== 0 && how !== 1 && how !== 2 && how !== 3) {
      throw new DOMException("compareBoundaryPoints: invalid how " + how, "NotSupportedError");
    }
    if (rootOf(rangeBounds(this).startContainer) !== rootOf(rangeBounds(other).startContainer)) {
      throw new DOMException(
        "compareBoundaryPoints: ranges in different documents",
        "WrongDocumentError",
      );
    }
    let aN: BoundaryNode, aO: number, bN: BoundaryNode, bO: number;
    switch (how) {
      case 0:
        aN = rangeBounds(this).startContainer;
        aO = rangeBounds(this).startOffset;
        bN = rangeBounds(other).startContainer;
        bO = rangeBounds(other).startOffset;
        break;
      case 1:
        aN = rangeBounds(this).endContainer;
        aO = rangeBounds(this).endOffset;
        bN = rangeBounds(other).startContainer;
        bO = rangeBounds(other).startOffset;
        break;
      case 2:
        aN = rangeBounds(this).endContainer;
        aO = rangeBounds(this).endOffset;
        bN = rangeBounds(other).endContainer;
        bO = rangeBounds(other).endOffset;
        break;
      case 3:
        aN = rangeBounds(this).startContainer;
        aO = rangeBounds(this).startOffset;
        bN = rangeBounds(other).endContainer;
        bO = rangeBounds(other).endOffset;
        break;
    }
    return compareBoundary(aN, aO, bN, bO);
  }

  comparePoint(node: BoundaryNode, offset: number) {
    if (!node || typeof node !== "object" || typeof node.nodeType !== "number") {
      throw new TypeError("comparePoint: argument must be a Node");
    }
    if (rootOf(node) !== rootOf(rangeBounds(this).startContainer)) {
      throw new DOMException("comparePoint: node is in a different tree", "WrongDocumentError");
    }
    rangeAssertNotDoctype(node, "comparePoint");
    rangeAssertOffsetInBounds(node, offset, "comparePoint");
    if (
      compareBoundary(
        node,
        offset,
        rangeBounds(this).startContainer,
        rangeBounds(this).startOffset,
      ) < 0
    )
      return -1;
    if (
      compareBoundary(node, offset, rangeBounds(this).endContainer, rangeBounds(this).endOffset) > 0
    )
      return 1;
    return 0;
  }
  isPointInRange(node: BoundaryNode, offset: number) {
    if (!node || typeof node !== "object" || typeof node.nodeType !== "number") {
      throw new TypeError("isPointInRange: argument must be a Node");
    }
    if (rootOf(node) !== rootOf(rangeBounds(this).startContainer)) return false;
    rangeAssertNotDoctype(node, "isPointInRange");
    const u = offset >>> 0;
    if (u > nodeLength(node)) {
      throw new DOMException(
        "isPointInRange: offset " + u + " exceeds node length",
        "IndexSizeError",
      );
    }
    const a = compareBoundary(
      node,
      u,
      rangeBounds(this).startContainer,
      rangeBounds(this).startOffset,
    );
    const b = compareBoundary(node, u, rangeBounds(this).endContainer, rangeBounds(this).endOffset);
    return a >= 0 && b <= 0;
  }
  intersectsNode(node: BoundaryNode) {
    if (
      node === undefined ||
      node === null ||
      typeof node !== "object" ||
      typeof node.nodeType !== "number"
    ) {
      throw new TypeError("intersectsNode: argument must be a Node");
    }
    if (rootOf(node) !== rootOf(rangeBounds(this).startContainer)) return false;
    const parent = node.parentNode;
    if (!parent) {
      return true;
    }
    const offsetBefore = nodeIndexOf(node);
    const aStart = compareBoundary(
      parent,
      offsetBefore,
      rangeBounds(this).endContainer,
      rangeBounds(this).endOffset,
    );
    const bEnd = compareBoundary(
      parent,
      offsetBefore + 1,
      rangeBounds(this).startContainer,
      rangeBounds(this).startOffset,
    );
    return aStart < 0 && bEnd > 0;
  }

  override toString() {
    const sN = rangeBounds(this).startContainer;
    const sO = rangeBounds(this).startOffset;
    const eN = rangeBounds(this).endContainer;
    const eO = rangeBounds(this).endOffset;
    // A cross-tree range serializes no content; its common ancestor is unset.
    if (rootOf(sN) !== rootOf(eN)) return "";
    if (sN === eN && isTextNode(sN)) {
      const d = sN.data || "";
      return d.slice(sO, eO);
    }
    let out = "";
    const isText = isTextNode;
    if (isText(sN)) out += (sN.data || "").slice(sO);
    const ca = this.commonAncestorContainer;
    function* dfs(root: BoundaryNode): Generator<BoundaryNode> {
      yield root;
      const kids = childArray(root);
      if (kids) {
        for (let i = 0; i < kids.length; i++) {
          const kid = kids[i];
          if (kid !== undefined) yield* dfs(kid);
        }
      }
    }
    // An Attr has no children, so both anchors stay null and nothing is collected.
    const startKids = childArray(sN);
    const startAnchor: BoundaryNode | null = isText(sN)
      ? sN
      : startKids && sO < startKids.length
        ? (startKids[sO] ?? null)
        : null;
    const endKids = childArray(eN);
    const endAnchor: BoundaryNode | null = isText(eN)
      ? eN
      : endKids && eO < endKids.length
        ? (endKids[eO] ?? null)
        : null;
    let collecting = false;
    for (const n of dfs(ca)) {
      if (n === startAnchor) collecting = true;
      if (n === sN && isText(sN)) {
        continue;
      }
      if (n === eN && isText(eN)) {
        out += (eN.data || "").slice(0, eO);
        collecting = false;
        break;
      }
      if (n === endAnchor) break;
      if (collecting && isText(n)) {
        out += n.data || "";
      }
    }
    return out;
  }

  deleteContents() {
    rangeExtractOrDelete(this);
  }
  cloneContents() {
    return rangeCloneOrExtract(this, "clone");
  }
  extractContents() {
    return rangeCloneOrExtract(this, "extract");
  }
  insertNode(node: NodeBase) {
    if (!node || typeof node !== "object" || typeof node.nodeType !== "number") {
      throw new TypeError("insertNode: argument is not a Node");
    }
    const sN = rangeBounds(this).startContainer;
    const sO = rangeBounds(this).startOffset;
    const startType = sN.nodeType;
    // DOM §5.5 insertNode step 1: the start container must be able to take children.
    if (
      startType === ATTRIBUTE_NODE ||
      startType === PROCESSING_INSTRUCTION_NODE ||
      startType === COMMENT_NODE ||
      startType === DOCTYPE_NODE
    ) {
      throw makeDOMException(
        "HierarchyRequestError",
        "insertNode: start container cannot have children",
      );
    }
    if (node === sN) {
      throw makeDOMException(
        "HierarchyRequestError",
        "insertNode: cannot insert the start container",
      );
    }
    let parent: BoundaryNode;
    let referenceChild: NodeBase | null;
    if (isTextNode(sN)) {
      const textParent = sN.parentNode;
      if (!textParent) {
        throw makeDOMException(
          "HierarchyRequestError",
          "insertNode: start container is a parentless Text",
        );
      }
      parent = textParent;
      referenceChild = sN;
    } else {
      parent = sN;
      const kids = childArray(sN);
      referenceChild = kids && sO < kids.length ? (kids[sO] ?? null) : null;
    }
    // Validate before splitting the Text or detaching the node, so a rejected
    // insert leaves both trees as they were.
    rangeAssertInsertable(parent, node);
    if (isTextNode(sN)) {
      // A DOMParser text node (nodeType 3, no splitText) can be the boundary
      // too; it inserts before the next sibling instead.
      referenceChild = typeof sN.splitText === "function" ? sN.splitText(sO) : sN.nextSibling;
    }
    if (referenceChild === node) {
      referenceChild = node.nextSibling;
    }
    if (node.parentNode) {
      try {
        node.parentNode.removeChild(node);
      } catch {}
    }
    parent.insertBefore(node, referenceChild);
    if (this.collapsed) {
      const idx = nodeIndexOf(node);
      rangeBounds(this).endContainer = parent;
      rangeBounds(this).endOffset = idx + 1;
    }
  }
  surroundContents(newParent: NodeBase) {
    if (
      !newParent ||
      typeof newParent !== "object" ||
      typeof Reflect.get(newParent, "nodeType") !== "number"
    ) {
      throw new TypeError("surroundContents: argument is not a Node");
    }
    const range = this;
    const partial = rangePartiallyContainedNonTextNodes(range);
    if (partial) {
      throw makeDOMException(
        "InvalidStateError",
        "surroundContents: range partially selects a non-Text node",
      );
    }
    const nt = newParent.nodeType;
    // DOM §5.5 surroundContents step 2 names Document, DocumentType and
    // DocumentFragment; an Attr is not a valid parent either, and the shim has
    // always reported these as a hierarchy failure.
    if (
      nt === ATTRIBUTE_NODE ||
      nt === DOCUMENT_NODE ||
      nt === DOCTYPE_NODE ||
      nt === DOCUMENT_FRAGMENT_NODE
    ) {
      throw makeDOMException(
        "HierarchyRequestError",
        "surroundContents: newParent must not be an Attr/Document/DocumentType/DocumentFragment",
      );
    }
    const contents = this.extractContents();
    while (newParent.firstChild) newParent.removeChild(newParent.firstChild);
    this.insertNode(newParent);
    newParent.appendChild(contents);
    this.selectNode(newParent);
  }

  get [Symbol.toStringTag](): string {
    return "Range";
  }
}

function selAssertNode(v: Idl.Node, opName: string): asserts v is BoundaryNode {
  // Duck-typed like the Range guards: anything with a numeric nodeType.
  if (!v || typeof v !== "object" || typeof Reflect.get(v, "nodeType") !== "number") {
    throw new TypeError(
      "Failed to execute '" + opName + "' on 'Selection': parameter is not of type 'Node'.",
    );
  }
}

let notifyRangeMutated!: (
  selection: SelectionImpl,
  range: Idl.Range,
  changedEndpoint?: string,
) => void;
function selNotifyRangeMutated(range: Idl.Range, changedEndpoint?: string) {
  if (selectionImpl) notifyRangeMutated(selectionImpl, range, changedEndpoint);
}

function composedSteps(node: BoundaryNode): { root: BoundaryNode; steps: number[] } {
  const steps: number[] = [];
  let cur: BoundaryNode = node;
  let hops = 0;
  while (cur && hops++ < MAX_COMPOSED_ANCESTOR_HOPS) {
    const p = cur.parentNode;
    if (p) {
      steps.push(nodeIndexOf(cur));
      cur = p;
      continue;
    }
    if (isHostedShadowRoot(cur)) {
      steps.push(-1);
      cur = cur.host;
      continue;
    }
    break;
  }
  steps.reverse();
  return { root: cur, steps };
}

function compareComposed(
  aN: BoundaryNode | null,
  aO: number,
  bN: BoundaryNode | null,
  bO: number,
): number {
  if (aN === bN) return aO < bO ? -1 : aO > bO ? 1 : 0;
  if (!aN || !bN) return NaN;
  const A = composedSteps(aN);
  const B = composedSteps(bN);
  if (A.root !== B.root) return NaN;
  const n = Math.min(A.steps.length, B.steps.length);
  for (let i = 0; i < n; i++) {
    const aStep = A.steps[i] ?? 0;
    const bStep = B.steps[i] ?? 0;
    if (aStep !== bStep) return aStep < bStep ? -1 : 1;
  }
  if (A.steps.length === B.steps.length) return 0;
  if (A.steps.length < B.steps.length) {
    const bStep = B.steps[n];
    return bStep !== undefined && aO <= bStep ? -1 : 1;
  }
  const aStep = A.steps[n];
  return aStep !== undefined && bO <= aStep ? 1 : -1;
}

// A shadow root whose host is still there.
function isHostedShadowRoot(
  v: BoundaryNode | null | undefined,
): v is ShadowRootImpl & { host: Element } {
  return isShadowRootNode(v) && !!v.host;
}

function composedRootOf(node: BoundaryNode | null): BoundaryNode | null {
  let cur = node;
  while (cur && cur.parentNode) cur = cur.parentNode;
  return cur;
}

function isShadowIncludingInclusiveAncestor(
  anc: BoundaryNode | null,
  of: BoundaryNode | null,
): boolean {
  let cur: BoundaryNode | null = of;
  let hops = 0;
  while (cur && hops++ < MAX_COMPOSED_ANCESTOR_HOPS) {
    if (cur === anc) return true;
    const p = cur.parentNode;
    if (!p && isHostedShadowRoot(cur)) {
      cur = cur.host;
      continue;
    }
    cur = p;
  }
  return false;
}

function selComposedRootIsDocument(node: BoundaryNode | null): boolean {
  let cur: BoundaryNode | null = node;
  let hops = 0;
  while (cur && hops++ < MAX_SELECTION_ANCESTOR_HOPS) {
    if (cur === document) return true;
    const p = cur.parentNode;
    if (!p && isHostedShadowRoot(cur)) {
      cur = cur.host;
      continue;
    }
    cur = p;
  }
  return false;
}

// An element with a shadow root, open or closed: read from wasm so a closed
// root reports the same as an open one.
function hasAttachedShadowRoot(el: BoundaryNode): boolean {
  const id = "_id" in el ? el._id : undefined;
  if (typeof id !== "number" || id < 0) return false;
  try {
    return dom.shadowRootId(id) >= 0;
  } catch {
    return false;
  }
}

// The slot a light-DOM node renders in, if any. The wasm lookup also covers
// closed shadow roots, which the node cannot reach through its own properties.
function assignedSlotOfNode(node: BoundaryNode): BoundaryNode | null {
  const id = "_id" in node ? node._id : undefined;
  if (typeof id !== "number" || id < 0) return null;
  try {
    const slotId = dom.assignedSlotOf(id);
    return slotId >= 0 ? nodeFor(slotId) : null;
  } catch {
    return null;
  }
}

// A <slot> whose assigned nodes replace its fallback children.
function isSlotWithAssignedNodes(node: BoundaryNode): boolean {
  if (!isElementNode(node)) return false;
  if (node.localName !== "slot" && node.tagName !== "SLOT") return false;
  const id = node._id;
  if (typeof id !== "number" || id < 0) return false;
  try {
    return dom.assignedNodesOf(id).length > 0;
  } catch {
    return false;
  }
}

// Selection API works on DOM nodes, but a node only renders when its flattened
// tree path reaches the document: a light child of a shadow host needs an
// assigned slot, and a slot's fallback children are hidden by assigned nodes.
function isInFlattenedTree(node: BoundaryNode): boolean {
  let cur: BoundaryNode | null = node;
  let hops = 0;
  while (cur && hops++ < MAX_COMPOSED_ANCESTOR_HOPS) {
    const parent: BoundaryNode | null = cur.parentNode ?? null;
    if (!parent) {
      if (isHostedShadowRoot(cur)) {
        cur = cur.host;
        continue;
      }
      return cur === document;
    }
    if (parent.nodeType === ELEMENT_NODE && hasAttachedShadowRoot(parent)) {
      const assignedSlot = assignedSlotOfNode(cur);
      if (!assignedSlot) return false;
      cur = assignedSlot;
      continue;
    }
    if (isSlotWithAssignedNodes(parent)) return false;
    cur = parent;
  }
  return false;
}

function selRescope(
  node: BoundaryNode | null,
  offset: number,
  roots: ShadowRootImpl[],
  bias: number,
): [BoundaryNode, number] | null {
  let cur = node;
  let off = offset;
  let hops = 0;
  while (cur && hops++ < MAX_COMPOSED_ANCESTOR_HOPS) {
    const root = composedRootOf(cur);
    if (!isHostedShadowRoot(root)) break;
    let opted = false;
    for (const candidateRoot of roots) {
      if (isShadowIncludingInclusiveAncestor(root, candidateRoot)) {
        opted = true;
        break;
      }
    }
    if (opted) break;
    const host = root.host;
    const parent = host && host.parentNode;
    if (!parent) break;
    off = nodeIndexOf(host) + bias;
    cur = parent;
  }
  return cur ? [cur, off] : null;
}

const SEL_SKIP_TAGS = /^(SCRIPT|STYLE|HEAD|TEMPLATE|NOSCRIPT|TITLE|TEXTAREA|SELECT|OPTION)$/;

// A subtree that Selection.modify must not walk into: uneditable islands,
// boxes with no rendered text, and unselectable content.
function selElementSkippedForModify(el: Element): boolean {
  if (el.getAttribute("contenteditable") === "false") return true;
  if (selDisplayOf(el) === "none") return true;
  if (selStyleValue(el, "content-visibility") === "hidden") return true;
  return selUserSelectOf(el) === "none";
}

const SEL_BLOCK_TAGS = new Set([
  "ADDRESS",
  "ARTICLE",
  "ASIDE",
  "BLOCKQUOTE",
  "BODY",
  "DD",
  "DETAILS",
  "DIALOG",
  "DIV",
  "DL",
  "DT",
  "FIELDSET",
  "FIGCAPTION",
  "FIGURE",
  "FOOTER",
  "FORM",
  "H1",
  "H2",
  "H3",
  "H4",
  "H5",
  "H6",
  "HEADER",
  "HGROUP",
  "HR",
  "LI",
  "MAIN",
  "NAV",
  "OL",
  "P",
  "PRE",
  "SECTION",
  "TABLE",
  "TD",
  "TH",
  "TR",
  "UL",
]);

// Selection.toString() serializes rendered text: hidden boxes and unselectable
// subtrees are skipped, and block boundaries become newlines. Range.toString()
// stays a raw Text-node concatenation, per DOM.
const SEL_WHITESPACE_COLLAPSE = 0;
const SEL_WHITESPACE_PRESERVE = 1;
const SEL_WHITESPACE_PRESERVE_BREAKS = 2;

// The selection walk asks several properties per element. Each
// getComputedStyle() call re-resolves the element's cascade, so one proxy is
// created per element per traversal and shared by every property read.
interface SelElementStyle {
  value(name: string): string;
}

let selStyleCache: Map<Element, SelElementStyle> | null = null;

function selWithStyleCache<T>(fn: () => T): T {
  const previous = selStyleCache;
  selStyleCache = new Map();
  try {
    return fn();
  } finally {
    selStyleCache = previous;
  }
}

function selCreateElementStyle(el: Element): SelElementStyle {
  let inline: { getPropertyValue(name: string): string } | null = null;
  try {
    const style = el.style;
    if (style && typeof style.getPropertyValue === "function") inline = style;
  } catch {}
  // Properties the style backend drops still need their inline declaration.
  let declarations: Map<string, string> | null = null;
  const inlineDeclarations = (): Map<string, string> => {
    if (declarations) return declarations;
    declarations = new Map();
    try {
      const raw = el.getAttribute("style");
      if (raw) {
        // A quoted string or comment may contain ";", so split the raw text
        // with the CSS-aware helpers instead of String.split(";").
        for (const text of splitDeclarations(raw)) {
          const parsed = parseDeclarationText(text);
          if (!parsed) continue;
          const name = parsed.name.toLowerCase();
          // First declaration wins, matching the previous scan.
          if (declarations.has(name)) continue;
          declarations.set(
            name,
            parsed.value
              .replace(/!important\s*$/i, "")
              .trim()
              .toLowerCase(),
          );
        }
      }
    } catch {}
    return declarations;
  };
  let computed: { getPropertyValue(name: string): string } | null | undefined;
  const computedStyle = () => {
    if (computed !== undefined) return computed;
    computed = null;
    try {
      computed = liveWindow().getComputedStyle(el);
    } catch {}
    return computed;
  };
  return {
    value(name: string): string {
      if (inline) {
        try {
          const value = inline.getPropertyValue(name);
          if (value) return value.trim().toLowerCase();
        } catch {}
      }
      const declaration = inlineDeclarations().get(name);
      if (declaration !== undefined) return declaration;
      const style = computedStyle();
      if (style) {
        try {
          const value = style.getPropertyValue(name);
          if (value) return value.trim().toLowerCase();
        } catch {}
      }
      return "";
    },
  };
}

function selStyleOf(el: Element): SelElementStyle {
  const cache = selStyleCache;
  if (!cache) return selCreateElementStyle(el);
  let style = cache.get(el);
  if (!style) {
    style = selCreateElementStyle(el);
    cache.set(el, style);
  }
  return style;
}

function selStyleValue(el: Element, name: string): string {
  return selStyleOf(el).value(name);
}

function selDisplayOf(el: Element): string {
  const computed = selStyleValue(el, "display");
  if (computed) return computed;
  const rawTag = el.tagName;
  if (typeof rawTag === "string") {
    // ParsedElement.tagName keeps the HTML tree's lowercase name.
    const tag = rawTag.toUpperCase();
    if (SEL_SKIP_TAGS.test(tag)) return "none";
    if (SEL_BLOCK_TAGS.has(tag)) return "block";
  }
  return "inline";
}

function selIsBlockDisplay(display: string): boolean {
  if (display === "" || display === "none" || display === "contents") return false;
  if (
    display === "inline" ||
    display === "inline-block" ||
    display === "inline-flex" ||
    display === "inline-grid" ||
    display === "inline-table"
  ) {
    return false;
  }
  return true;
}

function selUserSelectOf(el: Element): string {
  const value = selStyleValue(el, "user-select");
  return value === "auto" ? "" : value;
}

function selWhitespaceMode(el: Element, inherited: number): number {
  const value = selStyleValue(el, "white-space");
  if (!value) return inherited;
  if (value === "pre" || value === "pre-wrap" || value === "break-spaces") {
    return SEL_WHITESPACE_PRESERVE;
  }
  if (value === "pre-line") return SEL_WHITESPACE_PRESERVE_BREAKS;
  return SEL_WHITESPACE_COLLAPSE;
}

// Inherited text state at a node: whether its text is selectable, the
// effective white-space mode, and whether an ancestor hides it from rendering.
function selTextStateAt(node: BoundaryNode | null) {
  let selectable = true;
  let mode = SEL_WHITESPACE_COLLAPSE;
  const ancestors: Element[] = [];
  let cur = node;
  while (cur && isElementNode(cur)) {
    ancestors.unshift(cur);
    cur = cur.parentNode;
  }
  for (const el of ancestors) {
    if (selDisplayOf(el) === "none" || selStyleValue(el, "content-visibility") === "hidden") {
      return { selectable, mode, hidden: true };
    }
    const userSelect = selUserSelectOf(el);
    if (userSelect === "none") selectable = false;
    else if (userSelect === "text" || userSelect === "all" || userSelect === "contain") {
      selectable = true;
    }
    mode = selWhitespaceMode(el, mode);
  }
  return { selectable, mode, hidden: false };
}

function selRenderedRangeText(range: AbstractRangeImpl): string {
  const sN = rangeBounds(range).startContainer;
  const sO = rangeBounds(range).startOffset;
  const eN = rangeBounds(range).endContainer;
  const eO = rangeBounds(range).endOffset;
  // A collapsed selection renders no text; skip the subtree walk and its style queries.
  if (sN === eN && sO === eO) return "";
  const ca = rangeCommonAncestor(range);
  if (!ca) return "";

  let out = "";
  let pendingSpace = false;
  let atLineStart = true;
  let pendingBreaks = 0;

  const flushBreaks = () => {
    if (pendingBreaks > 0) {
      out += "\n".repeat(pendingBreaks);
      atLineStart = true;
    }
    pendingBreaks = 0;
  };
  const flushSpace = () => {
    if (pendingSpace && !atLineStart) out += " ";
    pendingSpace = false;
  };
  const pushChar = (ch: string) => {
    flushBreaks();
    flushSpace();
    out += ch;
    atLineStart = false;
  };
  const newline = () => {
    pendingSpace = false;
    flushBreaks();
    out += "\n";
    atLineStart = true;
  };
  // Adjacent blocks share one boundary, but a selection emits no newline
  // before its first character (selection/addRange.htm,
  // stringifier.tentative.html). Collapsed whitespace before the block is
  // rendered as its leading boundary (selection/script-and-style-elements.html).
  const blockBreak = (count: number) => {
    const hadSpace = pendingSpace;
    pendingSpace = false;
    if (out.length === 0 && !hadSpace) return;
    pendingBreaks = Math.max(pendingBreaks, count);
  };
  const emitText = (data: string, mode: number, selectable: boolean) => {
    if (!selectable) {
      // A deferred space belongs before the excluded subtree, not after it.
      flushSpace();
      return;
    }
    for (let i = 0; i < data.length; i++) {
      let ch = data.charAt(i);
      if (ch === "\r") {
        if (data.charAt(i + 1) === "\n") i += 1;
        ch = "\n";
      }
      if (mode === SEL_WHITESPACE_COLLAPSE) {
        if (ch === " " || ch === "\t" || ch === "\n" || ch === "\f") pendingSpace = true;
        else pushChar(ch);
      } else if (mode === SEL_WHITESPACE_PRESERVE_BREAKS) {
        if (ch === "\n") newline();
        else if (ch === " " || ch === "\t") pendingSpace = true;
        else pushChar(ch);
      } else if (ch === "\n") {
        newline();
      } else {
        pushChar(ch);
      }
    }
  };

  if (isTextNode(ca)) {
    const state = selTextStateAt(ca.parentNode);
    if (state.hidden) return "";
    const data = typeof ca.data === "string" ? ca.data : "";
    emitText(data.slice(sO, eO), state.mode, state.selectable);
    return out;
  }

  const rootState = isElementNode(ca)
    ? selTextStateAt(ca)
    : { selectable: true, mode: SEL_WHITESPACE_COLLAPSE, hidden: false };
  if (rootState.hidden) return "";

  const startAnchor = isTextNode(sN) ? sN : sO < nodeLength(sN) ? sN.childNodes[sO] : null;
  const endAnchor = isTextNode(eN) ? eN : eO < nodeLength(eN) ? eN.childNodes[eO] : null;
  let collecting = false;
  let done = false;

  const walk = (node: NodeBase, selectable: boolean, mode: number): void => {
    if (done) return;
    if (node === startAnchor) collecting = true;
    if (node === endAnchor && node !== eN) {
      done = true;
      return;
    }
    if (isTextNode(node)) {
      const isStart = node === sN;
      const isEnd = node === eN;
      if (isStart) collecting = true;
      if (isEnd) done = true;
      if (collecting) {
        const data = typeof node.data === "string" ? node.data : "";
        emitText(data.slice(isStart ? sO : 0, isEnd ? eO : data.length), mode, selectable);
      }
      return;
    }
    if (!isElementNode(node)) {
      const kids = node.childNodes;
      for (let i = 0; kids && i < kids.length && !done; i++) {
        const kid = kids[i];
        if (kid !== undefined) walk(kid, selectable, mode);
      }
      return;
    }
    const el = node;
    const display = selDisplayOf(el);
    if (display === "none" || selStyleValue(el, "content-visibility") === "hidden") return;
    const userSelect = selUserSelectOf(el);
    const childSelectable =
      userSelect === "none"
        ? false
        : userSelect === "text" || userSelect === "all" || userSelect === "contain"
          ? true
          : selectable;
    const childMode = selWhitespaceMode(el, mode);
    const block = selIsBlockDisplay(display);
    const blockCount = el.tagName === "P" || el.tagName === "PRE" ? 2 : 1;
    if (collecting && block) blockBreak(blockCount);
    const kids = el.childNodes;
    for (let i = 0; kids && i < kids.length && !done; i++) {
      const kid = kids[i];
      if (kid !== undefined) walk(kid, childSelectable, childMode);
    }
    if (collecting && block) blockBreak(blockCount);
    if (node === sN) collecting = true;
    if (node === eN) done = true;
  };

  const kids = childArray(ca);
  for (let i = 0; kids && i < kids.length && !done; i++) {
    const kid = kids[i];
    if (kid !== undefined) walk(kid, rootState.selectable, rootState.mode);
  }
  return out;
}

// Selection.modify walks a DOM-derived text stream because this shim has no line boxes.
// One text node or <br> of the run, at its offset in the run's text.
interface TextRunEntry {
  node: NodeBase;
  start: number;
  len: number;
  text: boolean;
}
type TextRun = NonNullable<ReturnType<typeof selBuildTextRun>>;
function selBuildTextRun() {
  const body = document && (document.body || document.documentElement);
  if (!body) return null;
  const entries: TextRunEntry[] = [];
  const starts = new Map<BoundaryNode, number>();
  const extents = new Map<BoundaryNode, number[]>();
  const breaks = new Set<number>([0]);
  const paraBreaks = new Set<number>([0]);
  const blockExtents = new Map<BoundaryNode, [number, number]>();
  let text = "";
  const visit = (node: NodeBase | null | undefined) => {
    if (!node) return;
    const t = node.nodeType;
    if (t === TEXT_NODE) {
      const data = typeof node.data === "string" ? node.data : "";
      starts.set(node, text.length);
      entries.push({ node, start: text.length, len: data.length, text: true });
      text += data;
      return;
    }
    if (t !== ELEMENT_NODE) return;
    if (!isElementNode(node)) return;
    const tag = node.tagName;
    if (typeof tag === "string" && SEL_SKIP_TAGS.test(tag)) return;
    if (selElementSkippedForModify(node)) return;
    starts.set(node, text.length);
    if (tag === "BR") {
      breaks.add(text.length);
      entries.push({ node, start: text.length, len: 1, text: false });
      text += "\n";
      breaks.add(text.length);
      return;
    }
    const block = typeof tag === "string" && SEL_BLOCK_TAGS.has(tag);
    if (block) {
      breaks.add(text.length);
      paraBreaks.add(text.length);
    }
    const from = text.length;
    const kids = node.childNodes;
    for (let i = 0; kids && i < kids.length; i++) visit(kids[i]);
    if (block) {
      breaks.add(text.length);
      paraBreaks.add(text.length);
      blockExtents.set(node, [from, text.length]);
    }
    extents.set(node, [from, text.length]);
  };
  visit(body);
  breaks.add(text.length);
  paraBreaks.add(text.length);
  return { entries, starts, text, breaks, paraBreaks, blockExtents, extents };
}

function selEditingHostOf(node: BoundaryNode | null) {
  let cur = node && node.nodeType === ELEMENT_NODE ? node : node && node.parentNode;
  let hops = 0;
  let host: Element | null = null;
  while (cur && hops++ < MAX_SELECTION_ANCESTOR_HOPS) {
    if (isElementNode(cur) && typeof cur.getAttribute === "function") {
      const ce = cur.getAttribute("contenteditable");
      if (ce === "" || ce === "true") host = cur;
      else if (ce === "false") break;
    }
    cur = cur.parentNode;
  }
  return host;
}

function selRunBoundary(
  run: TextRun,
  p: number,
  forward: boolean,
  breaks: Set<number>,
  strict = false,
) {
  let best = forward ? run.text.length : 0;
  for (const b of breaks) {
    if (forward) {
      if (b > p && b < best) best = b;
    } else if (strict ? b < p : b <= p) {
      if (b > best) best = b;
    }
  }
  return best;
}

function selRunLineBoundary(run: TextRun, p: number, forward: boolean) {
  return selRunBoundary(run, p, forward, run.breaks);
}

// Sentence boundaries end at ., !, or ? plus any closing punctuation, when
// followed by whitespace or the end of the run.
function selRunSentenceBoundary(run: TextRun, p: number, forward: boolean) {
  const s = run.text;
  const closes = (i: number) => {
    const ch = s.charAt(i);
    return ch === '"' || ch === "'" || ch === ")" || ch === "]" || ch === "\u201d";
  };
  if (forward) {
    for (let i = p; i < s.length; i++) {
      const ch = s.charAt(i);
      if (ch !== "." && ch !== "!" && ch !== "?") continue;
      let j = i + 1;
      while (j < s.length && closes(j)) j++;
      if (j >= s.length || /\s/.test(s.charAt(j))) return j;
    }
    return s.length;
  }
  for (let i = p - 1; i >= 0; i--) {
    const ch = s.charAt(i);
    if (ch !== "." && ch !== "!" && ch !== "?") continue;
    let j = i + 1;
    while (j < s.length && closes(j)) j++;
    if (j < s.length && /\s/.test(s.charAt(j))) {
      while (j < s.length && /\s/.test(s.charAt(j))) j++;
      // Already at the start of this sentence: keep scanning for the previous
      // one instead of returning the position the caret is already at.
      if (j !== p) return j;
    }
  }
  return 0;
}

function selDirectionAt(node: BoundaryNode | null): "ltr" | "rtl" | "auto" {
  let cur = node;
  let hops = 0;
  while (cur && hops++ < MAX_SELECTION_ANCESTOR_HOPS) {
    if (isElementNode(cur) && typeof cur.getAttribute === "function") {
      const d = cur.getAttribute("dir");
      if (d === "rtl" || d === "ltr" || d === "auto") return d;
    }
    cur = cur.parentNode;
  }
  return "ltr";
}

function selRunPositionOf(run: TextRun, node: BoundaryNode | null, offset: number) {
  if (!node) return -1;
  if (node.nodeType === TEXT_NODE) {
    const s = run.starts.get(node);
    return s === undefined ? -1 : s + Math.min(offset, nodeLength(node));
  }
  const kids = childArray(node);
  if (kids && offset < kids.length) {
    const kid = kids[offset];
    const s = kid === undefined ? undefined : run.starts.get(kid);
    if (s !== undefined) return s;
  }
  const self = run.starts.get(node);
  if (self === undefined) return -1;
  let end = self;
  for (const e of run.entries) {
    if (e.start >= self) end = Math.max(end, e.start + e.len);
    if (kids && kids.length && e.node === kids[kids.length - 1]) break;
  }
  return end;
}

function selRunResolve(run: TextRun, p: number, forward: boolean): [NodeBase, number] | null {
  let before: TextRunEntry | null = null;
  let after: TextRunEntry | null = null;
  for (const e of run.entries) {
    if (!e.text) continue;
    if (e.start < p && p <= e.start + e.len) before = e;
    if (e.start === p && !after) after = e;
  }
  if (!forward && before && after) return [after.node, 0];
  if (before) return [before.node, p - before.start];
  if (after) return [after.node, 0];
  for (let i = run.entries.length - 1; i >= 0; i--) {
    const e = run.entries[i];
    if (e !== undefined && e.text) return [e.node, e.len];
  }
  return null;
}

function selRunWordBoundary(run: TextRun, p: number, forward: boolean) {
  const s = run.text;
  // 0 whitespace, 1 word character, 2 punctuation/symbol.
  const cls = (i: number) => {
    const ch = s.charAt(i);
    if (/\s/.test(ch)) return 0;
    return /[\p{L}\p{N}_]/u.test(ch) ? 1 : 2;
  };
  if (forward) {
    let i = p;
    while (i < s.length && cls(i) === 0) i++;
    if (i >= s.length) return s.length;
    const kind = cls(i);
    while (i < s.length && cls(i) === kind) i++;
    return i;
  }
  let i = p;
  while (i > 0 && cls(i - 1) === 0) i--;
  if (i <= 0) return 0;
  const kind = cls(i - 1);
  while (i > 0 && cls(i - 1) === kind) i--;
  return i;
}

// Paragraph movement uses the innermost block box containing the caret: one
// step lands at the end of the previous block or the start of the next.
function selRunParagraphMove(run: TextRun, p: number, forward: boolean) {
  let blockStart = p;
  let blockEnd = p;
  let bestSpan = Infinity;
  for (const extent of run.blockExtents.values()) {
    if (p < extent[0] || p > extent[1]) continue;
    const span = extent[1] - extent[0];
    if (span < bestSpan) {
      bestSpan = span;
      blockStart = extent[0];
      blockEnd = extent[1];
    }
  }
  if (forward) return selRunBoundary(run, blockEnd, true, run.paraBreaks, true);
  return selRunBoundary(run, blockStart, false, run.paraBreaks, true);
}

function selAssertArgs(n: number, got: number, opName: string) {
  if (got < n) {
    throw new TypeError(
      "Failed to execute '" +
        opName +
        "' on 'Selection': " +
        n +
        " argument" +
        (n === 1 ? "" : "s") +
        " required, but only " +
        got +
        " present.",
    );
  }
}

// Input types that expose no text selection. A missing or invalid type
// reflects to text, which does, so the complement of this set is selectable.
const NON_SELECTABLE_INPUT_TYPES: ReadonlySet<string> = new Set([
  "hidden",
  "date",
  "month",
  "week",
  "time",
  "datetime-local",
  "number",
  "range",
  "color",
  "checkbox",
  "radio",
  "file",
  "submit",
  "image",
  "reset",
  "button",
]);

function selInputSupportsSelection(control: Element): boolean {
  const raw = control.getAttribute("type");
  return !NON_SELECTABLE_INPUT_TYPES.has(String(raw ?? "").toLowerCase());
}

// A focused text control keeps its selection outside the document tree, so
// there is no live Range to serialize. Read the control's visible value instead.
function selTextControlSelectionText(): string {
  const control = activeElement;
  if (!control) return "";
  const tag = control.localName;
  if (tag !== "textarea" && tag !== "input") return "";
  if (tag === "input" && !selInputSupportsSelection(control)) return "";
  if (Reflect.get(control, "ownerDocument") !== document) return "";
  const value = visibleInputValue(control);
  const state = selectionState.get(control._id);
  if (!state || state.start === state.end) return "";
  return value.slice(state.start, state.end);
}

type ModifyAlter = "move" | "extend";

type ModifyGranularity =
  | "character"
  | "word"
  | "line"
  | "lineboundary"
  | "sentence"
  | "sentenceboundary"
  | "paragraph"
  | "paragraphboundary"
  | "documentboundary";

const DIRECTIONS = new Set("forward backward left right".split(" "));

const GRANULARITIES = new Set(
  "character word line lineboundary sentence sentenceboundary paragraph paragraphboundary documentboundary".split(
    " ",
  ),
);

function isModifyAlter(value: string): value is ModifyAlter {
  return value === "move" || value === "extend";
}

function isModifyDirection(value: string): value is ModifyDirection {
  return DIRECTIONS.has(value);
}

function isModifyGranularity(value: string): value is ModifyGranularity {
  return GRANULARITIES.has(value);
}

let selectionImpl: SelectionImpl | null = null;

const pendingSelectionChange = new Map<object, ReturnType<typeof setTimeout>>();

function scheduleSelectionChange(doc: object): void {
  if (pendingSelectionChange.has(doc)) return;

  const handle = setTimeout(() => {
    pendingSelectionChange.delete(doc);
    try {
      dispatchTrustedEvent(doc, new KsEvent("selectionchange"));
    } catch {}
  }, 0);

  pendingSelectionChange.set(doc, handle);
}

export function resetSelectionCompatState(): void {
  for (const handle of pendingSelectionChange.values()) clearTimeout(handle);
  pendingSelectionChange.clear();

  if (selectionImpl !== null) selectionCompatResetters.get(selectionImpl)?.();
}

registerDocumentResetHook(resetSelectionCompatState);

export function handleDocumentOpenForSelection(
  selection: SelectionImpl,
  doc: Idl.Node,
  clearRanges = false,
): void {
  const hadLiveRange = selection.rangeCount > 0;
  if (clearRanges) {
    selection.removeAllRanges();
    // An empty selection has nothing to clear, so nothing else reports the reset.
    if (!hadLiveRange) {
      scheduleSelectionChange(doc);
    }
  } else if (hadLiveRange) {
    const range = selection.getRangeAt(0);
    const rooted =
      range.startContainer.getRootNode() === doc && range.endContainer.getRootNode() === doc;
    if (rooted) {
      selection.collapse(doc, 0);
    } else {
      selection.removeAllRanges();
    }
  }

  selectionCompatResetters.get(selection)?.();
}

// A selection's compat state is reset from module code, so the resetter is registered per
// instance instead of exposing a method on Selection.prototype.
const selectionCompatResetters = new WeakMap<object, () => void>();

class SelectionImpl implements Idl.Selection {
  #range: RangeImpl | null = null;
  #backward = false;
  #direction: "none" | "forward" | "backward" = "none";

  // The caret's visual slot is only meaningful for the text it was measured in.
  #visualHint: { node: NodeBase; text: string; offset: number; index: number } | null = null;
  #composed: LiveRangeEntry;

  static {
    notifyRangeMutated = (selection, range, changedEndpoint) => {
      if (selection.#range !== range) return;
      selection.#syncComposedFromRange(changedEndpoint);
      selection.#changed();
      selection.#pushToWasm();
    };
  }

  constructor() {
    if (!selConstructing) throw new TypeError("Illegal constructor");
    this.#composed = {
      startContainer: null,
      startOffset: 0,
      endContainer: null,
      endOffset: 0,
      composedSel: true,
    };
    liveRanges.add(this.#composed);
    selectionCompatResetters.set(this, () => this.#resetCompatState());
  }

  #live() {
    const range = this.#range;
    if (!range) return null;
    const composedRange = this.#composed;
    const hasComposedRange = this.#hasComposed();
    const composedOutside =
      hasComposedRange &&
      (!selComposedRootIsDocument(composedRange.startContainer) ||
        !selComposedRootIsDocument(composedRange.endContainer));
    if (composedOutside) {
      this.#range = null;
      this.#backward = false;
      this.#clearComposed();
      selectionRangeEntry = null;
      this.#pushToWasm();
      return null;
    }
    // A selection whose legacy endpoint left the document tree is not a
    // selection range any more, even when the composed pair survived the
    // mutation. Keep the composed pair so getComposedRanges() can still
    // report where the host used to be.
    const bounds = rangeBounds(range);
    const legacyInvalidated =
      selectionRangeEntry !== null &&
      selectionRangeEntry === bounds &&
      selectionRangeEntry.invalidated === true;
    const legacyOutside =
      legacyInvalidated ||
      !selComposedRootIsDocument(bounds.startContainer) ||
      !selComposedRootIsDocument(bounds.endContainer);
    if (legacyOutside) {
      this.#range = null;
      this.#backward = false;
      selectionRangeEntry = null;
      this.#collapseComposedIfInverted();
      this.#pushToWasm();
      return null;
    }
    return range;
  }

  #collapseComposedIfInverted() {
    const c = this.#composed;
    if (c.startContainer === null || c.endContainer === null) return;
    if (compareComposed(c.startContainer, c.startOffset, c.endContainer, c.endOffset) > 0) {
      c.endContainer = c.startContainer;
      c.endOffset = c.startOffset;
    }
  }

  // A caret placed in an editing host makes that host the active element.
  #focusEditingHost(node: BoundaryNode | null) {
    const host = selEditingHostOf(node);
    if (!host) return;
    try {
      host.focus();
    } catch {}
  }

  #clearVisualHint(): void {
    this.#visualHint = null;
  }

  #resetCompatState(): void {
    this.#direction = "none";
    this.#clearVisualHint();
  }

  get rangeCount() {
    return this.#live() ? 1 : 0;
  }
  get isCollapsed() {
    const range = this.#live();
    return range ? range.collapsed : true;
  }
  get type() {
    const range = this.#live();
    if (!range) return "None";
    return range.collapsed ? "Caret" : "Range";
  }
  get direction() {
    if (!this.#live() || this.isCollapsed) {
      this.#direction = "none";
      return "none";
    }

    if (this.#direction === "none") {
      this.#direction = this.#backward ? "backward" : "forward";
    }
    return this.#direction;
  }
  get anchorNode() {
    const range = this.#live();
    if (!range) return null;
    const b = rangeBounds(range);
    return this.#backward ? b.endContainer : b.startContainer;
  }
  get anchorOffset() {
    const range = this.#live();
    if (!range) return 0;
    return this.#backward ? rangeBounds(range).endOffset : rangeBounds(range).startOffset;
  }
  get focusNode() {
    const range = this.#live();
    if (!range) return null;
    const b = rangeBounds(range);
    return this.#backward ? b.startContainer : b.endContainer;
  }
  get focusOffset() {
    const range = this.#live();
    if (!range) return 0;
    return this.#backward ? rangeBounds(range).startOffset : rangeBounds(range).endOffset;
  }

  #changed() {
    if (document !== null) scheduleSelectionChange(document);
  }

  #apply(
    range: RangeImpl | null,
    backward: boolean,
    composed?: [BoundaryNode, number, BoundaryNode, number],
  ) {
    this.#range = range;
    selectionRangeEntry = range ? rangeBounds(range) : null;
    this.#backward = backward;
    if (composed) {
      this.#composed.startContainer = composed[0];
      this.#composed.startOffset = composed[1];
      this.#composed.endContainer = composed[2];
      this.#composed.endOffset = composed[3];
    } else if (range) {
      this.#composed.startContainer = rangeBounds(range).startContainer;
      this.#composed.startOffset = rangeBounds(range).startOffset;
      this.#composed.endContainer = rangeBounds(range).endContainer;
      this.#composed.endOffset = rangeBounds(range).endOffset;
    } else {
      this.#clearComposed();
    }
    this.#changed();
    this.#pushToWasm();
  }

  #clearComposed() {
    const c = this.#composed;
    c.startContainer = null;
    c.startOffset = 0;
    c.endContainer = null;
    c.endOffset = 0;
  }

  #hasComposed() {
    return this.#composed.startContainer !== null;
  }

  #applyAnchorFocus(
    anchorNode: BoundaryNode,
    anchorOffset: number,
    focusNode: BoundaryNode,
    focusOffset: number,
  ) {
    const comparison = compareComposed(anchorNode, anchorOffset, focusNode, focusOffset);
    const backward = comparison > 0;
    const startNode = backward ? focusNode : anchorNode;
    const startOffset = backward ? focusOffset : anchorOffset;
    const endNode = backward ? anchorNode : focusNode;
    const endOffset = backward ? anchorOffset : focusOffset;
    const range = new RangeImpl(document);
    range._setStartInternal(startNode, startOffset);
    range._setEndInternal(endNode, endOffset);
    this.#apply(range, backward, [startNode, startOffset, endNode, endOffset]);
  }

  #syncComposedFromRange(changedEndpoint?: string) {
    const range = this.#range;
    const composedRange = this.#composed;
    if (!range) return;
    if (!this.#hasComposed() || !changedEndpoint) {
      composedRange.startContainer = rangeBounds(range).startContainer;
      composedRange.startOffset = rangeBounds(range).startOffset;
      composedRange.endContainer = rangeBounds(range).endContainer;
      composedRange.endOffset = rangeBounds(range).endOffset;
      return;
    }
    if (changedEndpoint === "start") {
      composedRange.startContainer = rangeBounds(range).startContainer;
      composedRange.startOffset = rangeBounds(range).startOffset;
    } else {
      composedRange.endContainer = rangeBounds(range).endContainer;
      composedRange.endOffset = rangeBounds(range).endOffset;
    }
    const comparison = compareComposed(
      composedRange.startContainer,
      composedRange.startOffset,
      composedRange.endContainer,
      composedRange.endOffset,
    );
    if (comparison > 0) {
      if (changedEndpoint === "start") {
        composedRange.endContainer = composedRange.startContainer;
        composedRange.endOffset = composedRange.startOffset;
      } else {
        composedRange.startContainer = composedRange.endContainer;
        composedRange.startOffset = composedRange.endOffset;
      }
    }
  }

  getComposedRanges(options?: Idl.GetComposedRangesOptions) {
    const roots: ShadowRootImpl[] = [];
    if (options !== undefined && options !== null) {
      if (typeof options !== "object") {
        throw new TypeError(
          "Failed to execute 'getComposedRanges' on 'Selection': parameter is not an object.",
        );
      }
      const sr = options.shadowRoots;
      if (sr !== undefined && sr !== null) {
        if (typeof sr !== "object" || typeof Reflect.get(sr, Symbol.iterator) !== "function") {
          throw new TypeError(
            "Failed to execute 'getComposedRanges' on 'Selection': shadowRoots is not iterable.",
          );
        }
        for (const root of sr as Iterable<BoundaryNode | null>) {
          if (!isHostedShadowRoot(root)) {
            throw new TypeError(
              "Failed to execute 'getComposedRanges' on 'Selection': " +
                "parameter is not of type 'ShadowRoot'.",
            );
          }
          roots.push(root);
        }
      }
    }
    if (!this.#hasComposed()) return [];
    const composedRange = this.#composed;
    // The composed pair outlives the legacy range after a shadow host is
    // removed; it is only invalid once an endpoint leaves the document.
    if (
      !selComposedRootIsDocument(composedRange.startContainer) ||
      !selComposedRootIsDocument(composedRange.endContainer)
    ) {
      return [];
    }
    const startPoint = selRescope(
      composedRange.startContainer,
      composedRange.startOffset,
      roots,
      0,
    );
    const endPoint = selRescope(composedRange.endContainer, composedRange.endOffset, roots, 1);
    if (!startPoint || !endPoint) return [];
    return [
      new StaticRangeImpl({
        startContainer: startPoint[0],
        startOffset: startPoint[1],
        endContainer: endPoint[0],
        endOffset: endPoint[1],
      }),
    ];
  }

  #pushToWasm() {
    try {
      if (!dom) return;
      try {
        getInternalState().layoutDirtySinceRecord = true;
      } catch {}
      // Paint composed endpoints; a single-tree Range cannot represent a cross-shadow selection.
      const composedRange = this.#hasComposed() ? this.#composed : null;
      const range = this.#range;
      let startNode: BoundaryNode | null = null,
        startOffset = 0,
        endNode: BoundaryNode | null = null,
        endOffset = 0;
      if (composedRange) {
        startNode = composedRange.startContainer;
        startOffset = composedRange.startOffset;
        endNode = composedRange.endContainer;
        endOffset = composedRange.endOffset;
      } else if (range && !range.collapsed) {
        startNode = rangeBounds(range).startContainer;
        startOffset = rangeBounds(range).startOffset;
        endNode = rangeBounds(range).endContainer;
        endOffset = rangeBounds(range).endOffset;
      }
      const startNodeId = startNode && "_id" in startNode ? startNode._id : undefined;
      const endNodeId = endNode && "_id" in endNode ? endNode._id : undefined;
      if (
        typeof startNodeId === "number" &&
        typeof endNodeId === "number" &&
        !(startNode === endNode && startOffset === endOffset)
      ) {
        dom.setDomSelection(startNodeId, startOffset, endNodeId, endOffset);
      } else {
        dom.clearDomSelection();
      }
      bumpMutationSeq("paint");
    } catch {}
  }

  addRange(range: Idl.Range) {
    const beforeCount = this.rangeCount;
    selAssertArgs(1, arguments.length, "addRange");
    if (!(range instanceof RangeImpl)) {
      throw new TypeError(
        "Failed to execute 'addRange' on 'Selection': parameter is not of type 'Range'.",
      );
    }

    if (selComposedRootIsDocument(rangeBounds(range).startContainer) && !this.#live()) {
      this.#apply(range, false);
    }
    if (beforeCount === 0 && this.rangeCount === 1) {
      this.#direction = this.isCollapsed ? "none" : "forward";
    }

    this.#clearVisualHint();
  }

  removeAllRanges() {
    this.#direction = "none";
    this.#clearVisualHint();
    // An already empty selection must not schedule a spurious selectionchange.
    if (this.rangeCount === 0) return;

    this.#apply(null, false);
  }

  empty() {
    this.removeAllRanges();
  }
  removeRange(range: Idl.Range) {
    selAssertArgs(1, arguments.length, "removeRange");
    if (!(range instanceof RangeImpl)) {
      throw new TypeError(
        "Failed to execute 'removeRange' on 'Selection': parameter is not of type 'Range'.",
      );
    }
    if (this.#live() !== range) {
      throw new DOMException(
        "removeRange: the given Range is not in the selection",
        "NotFoundError",
      );
    }
    this.#apply(null, false);
  }
  getRangeAt(index: number) {
    selAssertArgs(1, arguments.length, "getRangeAt");
    const range = this.#live();
    if (!range || index >>> 0 !== 0) {
      throw new DOMException("Selection.getRangeAt: index out of range", "IndexSizeError");
    }
    // A selection that begins in the document tree and ends in a nested
    // shadow tree has no document-tree range; its legacy range is the shadow
    // endpoint. A range in a direct shadow root of a document host stays valid,
    // including a slottable whose slot lives in a direct shadow root.
    const bounds = rangeBounds(range);
    const legacyRoot = flatTreeRootOf(bounds.startContainer);
    const nestedLegacyShadow =
      isHostedShadowRoot(legacyRoot) && rootOf(legacyRoot.host) !== document;
    if (range.collapsed && isTextNode(bounds.startContainer) && nestedLegacyShadow) {
      const c = this.#composed;
      if (
        this.#hasComposed() &&
        c.startContainer !== null &&
        c.endContainer !== null &&
        rootOf(c.startContainer) === document &&
        rootOf(c.endContainer) !== document
      ) {
        throw new DOMException("Selection.getRangeAt: index out of range", "IndexSizeError");
      }
    }
    return range;
  }

  collapse(node: Idl.Node | null, offset?: number) {
    selAssertArgs(1, arguments.length, "collapse");
    if (node === null) {
      this.removeAllRanges();
      return;
    }
    selAssertNode(node, "collapse");
    const o = (offset ?? 0) >>> 0;
    if (node.nodeType === DOCTYPE_NODE) {
      throw new DOMException(
        "collapse: doctype is not a valid boundary point node",
        "InvalidNodeTypeError",
      );
    }
    if (o > nodeLength(node)) {
      throw new DOMException("collapse: offset out of bounds", "IndexSizeError");
    }
    if (selComposedRootIsDocument(node)) {
      const range = new RangeImpl(document);
      range._setStartInternal(node, o);
      range._setEndInternal(node, o);
      this.#apply(range, false, [node, o, node, o]);
      this.#focusEditingHost(node);
    }

    if (this.isCollapsed) {
      this.#direction = "none";
    } else {
      this.#direction = this.#backward ? "backward" : "forward";
    }
    this.#clearVisualHint();
  }

  setPosition(node: Idl.Node | null, offset?: number) {
    this.collapse(node, offset);
  }

  collapseToStart() {
    const live = this.#live();
    if (!live) {
      throw new DOMException("collapseToStart: there is no selection", "InvalidStateError");
    }

    const { startContainer: node, startOffset: offset } = rangeBounds(live);
    const range = new RangeImpl(document);
    range._setStartInternal(node, offset);
    range._setEndInternal(node, offset);
    this.#apply(range, false);

    this.#direction = "none";
    this.#clearVisualHint();
  }

  collapseToEnd() {
    const live = this.#live();
    if (!live) {
      throw new DOMException("collapseToEnd: there is no selection", "InvalidStateError");
    }

    const { endContainer: node, endOffset: offset } = rangeBounds(live);
    const range = new RangeImpl(document);
    range._setStartInternal(node, offset);
    range._setEndInternal(node, offset);
    this.#apply(range, false);

    this.#direction = "none";
    this.#clearVisualHint();
  }

  extend(node: Idl.Node, offset?: number) {
    selAssertArgs(1, arguments.length, "extend");
    selAssertNode(node, "extend");
    const o = (offset ?? 0) >>> 0;

    if (selComposedRootIsDocument(node)) {
      this.#extendRaw(node, o);
    }

    if (this.isCollapsed) {
      this.#direction = "none";
    } else {
      this.#direction = this.#backward ? "backward" : "forward";
    }
    this.#clearVisualHint();
  }

  #extendRaw(node: BoundaryNode, o: number): void {
    if (!this.#live()) {
      throw new DOMException("extend: there is no selection", "InvalidStateError");
    }
    if (node.nodeType === DOCTYPE_NODE) {
      throw new DOMException(
        "extend: doctype is not a valid boundary point node",
        "InvalidNodeTypeError",
      );
    }
    if (o > nodeLength(node)) {
      throw new DOMException("extend: offset out of bounds", "IndexSizeError");
    }

    const composedRange = this.#composed;
    const isBackward = this.#backward;
    const anchorNode = this.#hasComposed()
      ? isBackward
        ? composedRange.endContainer
        : composedRange.startContainer
      : this.anchorNode;
    const anchorOffset = this.#hasComposed()
      ? isBackward
        ? composedRange.endOffset
        : composedRange.startOffset
      : this.anchorOffset;
    if (composedRootOf(anchorNode) !== composedRootOf(node)) {
      this.#applyAnchorFocus(node, o, node, o);
      return;
    }

    // #live() above found a range, so there is an anchor.
    if (!anchorNode) return;
    this.#applyAnchorFocus(anchorNode, anchorOffset, node, o);
  }

  setBaseAndExtent(
    anchorNode: Idl.Node,
    anchorOffset: number,
    focusNode: Idl.Node,
    focusOffset: number,
  ) {
    selAssertArgs(4, arguments.length, "setBaseAndExtent");
    selAssertNode(anchorNode, "setBaseAndExtent");
    selAssertNode(focusNode, "setBaseAndExtent");
    const normalizedAnchorOffset = anchorOffset >>> 0;
    const normalizedFocusOffset = focusOffset >>> 0;
    if (
      normalizedAnchorOffset > nodeLength(anchorNode) ||
      normalizedFocusOffset > nodeLength(focusNode)
    ) {
      throw new DOMException("setBaseAndExtent: offset out of bounds", "IndexSizeError");
    }
    if (selComposedRootIsDocument(anchorNode) && selComposedRootIsDocument(focusNode)) {
      this.#applyAnchorFocus(anchorNode, normalizedAnchorOffset, focusNode, normalizedFocusOffset);
      this.#focusEditingHost(focusNode);
    }

    this.#clearVisualHint();
    if (this.isCollapsed) {
      this.#direction = "none";
    } else {
      this.#direction = this.#backward ? "backward" : "forward";
    }
  }

  selectAllChildren(node: Idl.Node) {
    selAssertArgs(1, arguments.length, "selectAllChildren");
    selAssertNode(node, "selectAllChildren");
    if (node.nodeType === DOCTYPE_NODE) {
      throw new DOMException(
        "selectAllChildren: doctype is not a valid boundary point node",
        "InvalidNodeTypeError",
      );
    }
    if (selComposedRootIsDocument(node)) {
      const kids = node.childNodes;
      const childCount = kids ? kids.length : 0;
      const range = new RangeImpl(document);
      range._setStartInternal(node, 0);
      range._setEndInternal(node, childCount);
      this.#apply(range, false, [node, 0, node, childCount]);
    }

    this.#direction = this.isCollapsed ? "none" : "forward";
    this.#clearVisualHint();
  }

  containsNode(node: Idl.Node, allowPartialContainment?: boolean) {
    selAssertArgs(1, arguments.length, "containsNode");
    selAssertNode(node, "containsNode");
    const range = this.#live();
    if (!range) return false;
    if (!selComposedRootIsDocument(node)) return false;
    // A node outside the flattened tree is not selected, even when the range
    // covers it in DOM-tree order.
    if (!isInFlattenedTree(node)) return false;
    const len = nodeLength(node);
    if (allowPartialContainment) {
      const beforeRangeEnd = compareBoundary(
        node,
        0,
        rangeBounds(range).endContainer,
        rangeBounds(range).endOffset,
      );
      const afterRangeStart = compareBoundary(
        node,
        len,
        rangeBounds(range).startContainer,
        rangeBounds(range).startOffset,
      );
      return beforeRangeEnd < 0 && afterRangeStart > 0;
    }
    const startsBeforeNode = compareBoundary(
      rangeBounds(range).startContainer,
      rangeBounds(range).startOffset,
      node,
      0,
    );
    const endsAfterNode = compareBoundary(
      node,
      len,
      rangeBounds(range).endContainer,
      rangeBounds(range).endOffset,
    );
    return startsBeforeNode <= 0 && endsAfterNode <= 0;
  }

  #applyTextStep(
    alter: ModifyAlter,
    direction: ModifyDirection,
    granularity: ModifyGranularity,
  ): boolean {
    const focus = this.focusNode;
    if (!isTextNode(focus) || focus.nodeType !== TEXT_NODE) return false;
    if (granularity !== "character" && granularity !== "word") return false;

    const text = typeof focus.data === "string" ? focus.data : "";
    const offset = this.focusOffset;
    const hint = this.#visualHint;
    const visualHint =
      hint !== null && hint.node === focus && hint.text === text && hint.offset === offset
        ? hint.index
        : -1;

    const step = stepText(text, offset, direction, granularity, selDirectionAt(focus), visualHint);
    if (step.offset === offset || step.offset < 0 || step.offset > nodeLength(focus)) return false;

    if (alter === "move") {
      this.collapse(focus, step.offset);
    } else {
      const anchor = this.anchorNode;
      if (anchor !== null) {
        this.setBaseAndExtent(anchor, this.anchorOffset, focus, step.offset);
      }
    }

    if (alter === "move" || this.isCollapsed) {
      this.#direction = "none";
    } else {
      this.#direction = this.#backward ? "backward" : "forward";
    }
    if (step.visualIndex < 0) {
      this.#clearVisualHint();
    } else {
      this.#visualHint = { node: focus, text, offset: step.offset, index: step.visualIndex };
    }
    return true;
  }

  #modifyRaw(alt: ModifyAlter, dir: ModifyDirection, gran: ModifyGranularity): void {
    if (!this.#live()) return;

    const rtl = (dir === "left" || dir === "right") && selDirectionAt(this.focusNode) === "rtl";
    const forward = dir === "forward" || (dir === "right" && !rtl) || (dir === "left" && rtl);
    const run = selWithStyleCache(selBuildTextRun);
    if (!run) return;

    const fN = this.focusNode,
      fO = this.focusOffset;
    let p = selRunPositionOf(run, fN, fO);
    if (p < 0) return;

    if (gran === "documentboundary") {
      p = forward ? run.text.length : 0;
    } else if (gran === "lineboundary") {
      p = selRunLineBoundary(run, p, forward);
    } else if (gran === "line") {
      p = selRunBoundary(run, p, forward, run.breaks, true);
    } else if (gran === "paragraphboundary") {
      p = selRunBoundary(run, p, forward, run.paraBreaks, true);
    } else if (gran === "paragraph") {
      p = selRunParagraphMove(run, p, forward);
    } else if (gran === "sentenceboundary" || gran === "sentence") {
      p = selRunSentenceBoundary(run, p, forward);
    } else if (gran === "character") {
      p = forward ? Math.min(p + 1, run.text.length) : Math.max(p - 1, 0);
    } else {
      p = selRunWordBoundary(run, p, forward);
    }

    const host = selEditingHostOf(fN);
    const extent = host && run.extents.get(host);
    if (extent) {
      const lo = extent[0] ?? p;
      const hi = extent[1] ?? p;
      p = Math.min(Math.max(p, lo), hi);
    }

    // Paragraph movement lands at the previous block's end, so resolve at the
    // boundary toward the preceding text.
    const point = selRunResolve(run, p, forward || gran === "paragraph");
    if (!point) return;

    if (alt === "move") {
      this.#applyAnchorFocus(point[0], point[1], point[0], point[1]);
    } else {
      // #live() above found a range, so there is an anchor.
      const anchor = this.anchorNode;
      if (anchor) this.#applyAnchorFocus(anchor, this.anchorOffset, point[0], point[1]);
    }
  }

  modify(alter?: string, direction?: string, granularity?: string) {
    if (
      typeof alter === "symbol" ||
      typeof direction === "symbol" ||
      typeof granularity === "symbol"
    ) {
      throw new TypeError("Cannot convert a Symbol value to a string");
    }
    const alt = String(alter == null ? "" : alter).toLowerCase();
    const dir = String(direction == null ? "" : direction).toLowerCase();
    const gran = String(granularity == null ? "" : granularity).toLowerCase();
    if (!isModifyAlter(alt) || !isModifyDirection(dir) || !isModifyGranularity(gran)) return;
    if (this.rangeCount === 0) return;

    if (alt === "move" && gran === "character" && !this.isCollapsed) {
      const focus = this.focusNode;
      const data: unknown = focus === null ? null : Reflect.get(focus, "data");
      const rtl = paragraphRtl(typeof data === "string" ? data : "", selDirectionAt(focus));
      const toEnd = dir === "forward" || (dir === "right" && !rtl) || (dir === "left" && rtl);
      if (toEnd) {
        this.collapseToEnd();
      } else {
        this.collapseToStart();
      }
      this.#direction = "none";
      this.#clearVisualHint();
      return;
    }

    if (this.#applyTextStep(alt, dir, gran)) return;
    this.#modifyRaw(alt, dir, gran);

    if (alt === "move" || this.isCollapsed) {
      this.#direction = "none";
    } else {
      this.#direction = this.#backward ? "backward" : "forward";
    }
    this.#clearVisualHint();
  }

  deleteFromDocument() {
    // Deleting an empty or collapsed selection moves no boundary and removes no
    // content, so it must not report a change.
    if (this.rangeCount === 0 || this.isCollapsed) return;

    const range = this.#live();
    if (range) {
      range.deleteContents();
      this.#syncComposedFromRange();
      this.#changed();
      this.#pushToWasm();
    }

    this.#direction = "none";
    this.#clearVisualHint();
  }

  toString() {
    const live = this.#live();
    if (!live) return selTextControlSelectionText();
    try {
      return selWithStyleCache(() => selRenderedRangeText(live));
    } catch {
      return "";
    }
  }
}
let selConstructing = false;
function getSelection(): SelectionImpl {
  if (!selectionImpl) {
    selConstructing = true;
    try {
      selectionImpl = new SelectionImpl();
    } finally {
      selConstructing = false;
    }
  }
  return selectionImpl;
}

// StaticRange requires all four init members; DocumentType and Attr boundaries throw.
type StaticRangeShimInit = Omit<Idl.StaticRangeInit, "startContainer" | "endContainer"> & {
  startContainer: BoundaryNode;
  endContainer: BoundaryNode;
};

class StaticRangeImpl extends AbstractRangeImpl implements Idl.StaticRange {
  constructor(init: StaticRangeShimInit) {
    if (init == null || typeof init !== "object") {
      throw new TypeError("StaticRange: argument must be a dictionary");
    }
    const { startContainer, startOffset, endContainer, endOffset } = init;
    if (
      startContainer === undefined ||
      endContainer === undefined ||
      startOffset === undefined ||
      endOffset === undefined
    ) {
      throw new TypeError("Failed to construct 'StaticRange': required member missing");
    }
    if (!startContainer || !endContainer) {
      throw new TypeError("StaticRange: startContainer and endContainer are required");
    }
    rangeAssertNotDoctype(startContainer, "StaticRange");
    rangeAssertNotDoctype(endContainer, "StaticRange");
    if (startContainer && startContainer.nodeType === ATTRIBUTE_NODE) {
      throw new DOMException(
        "Failed to construct 'StaticRange': Attr nodes are not allowed as boundary container.",
        "InvalidNodeTypeError",
      );
    }
    if (endContainer && endContainer.nodeType === ATTRIBUTE_NODE) {
      throw new DOMException(
        "Failed to construct 'StaticRange': Attr nodes are not allowed as boundary container.",
        "InvalidNodeTypeError",
      );
    }
    super(ABSTRACT_RANGE_TOKEN, startContainer, startOffset >>> 0, endContainer, endOffset >>> 0);
  }
}

function hasLiveRanges(): boolean {
  return liveRanges.size > 0;
}

function rangeAfterInsert(parent: BoundaryNode, refIndex: number, count: number): void {
  if (liveRanges.size === 0) return;
  for (const range of liveRanges) {
    if (range.startContainer === parent && range.startOffset > refIndex) {
      range.startOffset += count;
    }
    if (range.endContainer === parent && range.endOffset > refIndex) {
      range.endOffset += count;
    }
  }
}

/**
 * Remaps live Range endpoints before `Node.normalize()` removes `absorbed`,
 * whose text moved onto `primary` at `offsetDelta` (DOM §4.4 steps 2.4–2.5).
 */
function rangeBeforeNormalizeAbsorb(
  parent: BoundaryNode,
  primary: BoundaryNode,
  absorbed: BoundaryNode,
  absorbedIndex: number,
  offsetDelta: number,
): void {
  if (liveRanges.size === 0) return;
  for (const range of liveRanges) {
    if (range.startContainer === absorbed) {
      range.startContainer = primary;
      range.startOffset += offsetDelta;
    } else if (range.startContainer === parent && range.startOffset === absorbedIndex) {
      range.startContainer = primary;
      range.startOffset = offsetDelta;
    }
    if (range.endContainer === absorbed) {
      range.endContainer = primary;
      range.endOffset += offsetDelta;
    } else if (range.endContainer === parent && range.endOffset === absorbedIndex) {
      range.endContainer = primary;
      range.endOffset = offsetDelta;
    }
  }
}

// `child` is null when the removed node has no wrapper: no live endpoint can sit under it, so
// only the offset shift of the parent's own endpoints applies.
function rangeBeforeRemove(parent: BoundaryNode, index: number, child: BoundaryNode | null): void {
  if (liveRanges.size === 0) return;
  for (const range of liveRanges) {
    // Composed selection endpoints follow shadow hosts; ordinary Range endpoints remain tree-local.
    const contains = range.composedSel ? isShadowIncludingInclusiveAncestor : isInclusiveDescendant;
    const startRemoved = contains(child, range.startContainer);
    const endRemoved = contains(child, range.endContainer);
    // A selection that lives in a shadow tree goes away with its host; a
    // document-tree selection is collapsed to the host's former position.
    if (
      !range.composedSel &&
      range === selectionRangeEntry &&
      (isShadowIncludingInclusiveAncestor(child, range.startContainer) ||
        isShadowIncludingInclusiveAncestor(child, range.endContainer)) &&
      (rootOf(range.startContainer) !== document || rootOf(range.endContainer) !== document)
    ) {
      range.invalidated = true;
    }
    if (startRemoved) {
      range.startContainer = parent;
      range.startOffset = index;
    } else if (range.startContainer === parent && range.startOffset > index) {
      range.startOffset -= 1;
    }
    if (endRemoved) {
      range.endContainer = parent;
      range.endOffset = index;
    } else if (range.endContainer === parent && range.endOffset > index) {
      range.endOffset -= 1;
    }
    if (range.composedSel && range.startContainer !== null && range.endContainer !== null) {
      // Rescoping can leave an endpoint outside the document or invert the pair.
      const startIn = selComposedRootIsDocument(range.startContainer);
      const endIn = selComposedRootIsDocument(range.endContainer);
      if (!startIn && endIn) {
        range.startContainer = range.endContainer;
        range.startOffset = range.endOffset;
      } else if (startIn && !endIn) {
        range.endContainer = range.startContainer;
        range.endOffset = range.startOffset;
      } else if (
        startIn &&
        endIn &&
        compareComposed(
          range.startContainer,
          range.startOffset,
          range.endContainer,
          range.endOffset,
        ) > 0
      ) {
        range.endContainer = range.startContainer;
        range.endOffset = range.startOffset;
      }
    }
  }
}

function rangeBeforeReplaceData(
  node: BoundaryNode,
  offset: number,
  count: number,
  insertedLength: number,
): void {
  if (liveRanges.size === 0) return;
  const delta = insertedLength - count;
  const cutEnd = offset + count;
  for (const range of liveRanges) {
    if (range.startContainer === node) {
      if (range.startOffset > offset && range.startOffset <= cutEnd) {
        range.startOffset = offset;
      } else if (range.startOffset > cutEnd) {
        range.startOffset += delta;
      }
    }
    if (range.endContainer === node) {
      if (range.endOffset > offset && range.endOffset <= cutEnd) {
        range.endOffset = offset;
      } else if (range.endOffset > cutEnd) {
        range.endOffset += delta;
      }
    }
  }
}

function rangeAfterSplitText(node: BoundaryNode, offset: number, newNode: BoundaryNode): void {
  if (liveRanges.size === 0) return;
  const parent = node.parentNode || null;
  const newIdx = parent ? nodeIndexOf(newNode) : -1;
  for (const range of liveRanges) {
    if (parent) {
      if (range.startContainer === node && range.startOffset > offset) {
        range.startContainer = newNode;
        range.startOffset -= offset;
      } else if (range.startContainer === parent && range.startOffset === newIdx) {
        range.startOffset += 1;
      }
      if (range.endContainer === node && range.endOffset > offset) {
        range.endContainer = newNode;
        range.endOffset -= offset;
      } else if (range.endContainer === parent && range.endOffset === newIdx) {
        range.endOffset += 1;
      }
    } else {
      if (range.startContainer === node && range.startOffset > offset) {
        range.startOffset = offset;
      }
      if (range.endContainer === node && range.endOffset > offset) {
        range.endOffset = offset;
      }
    }
  }
}

export {
  AbstractRangeImpl,
  RangeImpl,
  StaticRangeImpl,
  SelectionImpl,
  getSelection,
  nodeIndexOf,
  childArray,
  hasLiveRanges,
  rangeAfterInsert,
  rangeBeforeNormalizeAbsorb,
  rangeBeforeRemove,
  rangeBeforeReplaceData,
  rangeAfterSplitText,
  nodeLength,
  rootOf,
  isInclusiveDescendant,
  compareBoundary,
  makeDOMException,
};
