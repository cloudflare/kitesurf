// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements node wrappers, tree mutations, cloning, and text operations over the wasm DOM.

import type { DomHandle, KsNodeInfo } from "../../core/pkg/kitesurf_core";
import type * as Idl from "./idl/types.generated.js";
import {
  ksGlobal,
  dom,
  liveDocument,
  liveWindow,
  pageUrl,
  nodeFor,
  mintedNode,
  elementFor,
  isElementNode,
  isShadowRootNode,
  makeNodeList,
  runAdoptionStep,
  runCloneSteps,
  runCloneStepsDeep,
  nextSyntheticId,
  shadowRootModes,
  fastpathEvictNode,
  fastpathMarkSpecial,
  createElementInternal,
  createElementNSInternal,
  createTextNodeInternal,
  createDocumentFragmentInternal,
  hostDocument,
  inScriptlessDocument,
  windowObj,
  windowProxy,
  WINDOW_KEY,
  AttrCls,
  DOCUMENT_ID,
  activeElement,
  setActiveElement,
  registerDocumentResetHook,
} from "./state.js";
import { recordOp, recordCdpMutation } from "./record.js";
import {
  nodeIndexOf,
  childArray,
  hasLiveRanges,
  rangeAfterInsert,
  rangeBeforeRemove,
  rangeBeforeReplaceData,
  rangeAfterSplitText,
} from "./range.js";
import { hasNodeIterators, runIteratorPreRemove } from "./traversal.js";
import { markBrandWrapped } from "./webidl.js";
import { ksSpan } from "./otel.js";
import {
  carryIsValue,
  deferReactions,
  queueAdopted,
  queueDisconnected,
  queueDisconnectedChildren,
  queueParsedAdoption,
  queueParsedRemoval,
  upgradeCopied,
  withCustomElementReactions,
} from "./custom-element-reactions.js";
import {
  cache,
  hasLiveWrapper,
  forgetNodeIds,
  adoptedWrappers,
  liveAdoptedWrapper,
  weakAdoptedWrappers,
  elemNs,
  attrNs,
  noteWasmNameHoldsPrefix,
  xmlOwned,
  elementOwnerIsHtml,
  hostIdToDoc,
  nodeOwnerDoc,
  formBehindProxy,
  formPageProxy,
  inputState,
  optionSelected,
  parsedInputState,
  parsedOptionSelected,
  customShapes,
  tablesByNodeId,
  liveWrapper,
  weakWrappers,
  type NodeOwnerDocument,
  syntheticParent,
  fragmentIds,
  templateContentFragment,
  templateOfContent,
  stampedPiIds,
  commentData,
  attributesCache,
  childrenCache,
  nodeListCache,
  pinnedChildren,
  pinnedNodeLists,
  nodeListSources,
  parsedHandle,
  parsedHandleExactNames,
  parsedHandleXml,
  parsedSource,
  registerParsedSource,
  unregisterParsedSource,
  weakSetContains,
  type ParsedSource,
} from "./registries.js";
import { getInternalState } from "./internal-state.js";
import type { DocumentFragmentImpl, NodeListCls } from "./collections.js";
import type { DetachedDocument } from "./document.js";
import type { ParsedElement, ParsedFragment } from "./parser.js";
import type { Element } from "./element/element.js";
import {
  ELEMENT_NODE,
  ATTRIBUTE_NODE,
  TEXT_NODE,
  CDATA_SECTION_NODE,
  ENTITY_REFERENCE_NODE,
  ENTITY_NODE,
  PROCESSING_INSTRUCTION_NODE,
  COMMENT_NODE,
  DOCUMENT_NODE,
  DOCTYPE_NODE,
  DOCUMENT_FRAGMENT_NODE,
  NOTATION_NODE,
  DOCUMENT_POSITION_DISCONNECTED,
  DOCUMENT_POSITION_PRECEDING,
  DOCUMENT_POSITION_FOLLOWING,
  DOCUMENT_POSITION_CONTAINS,
  DOCUMENT_POSITION_CONTAINED_BY,
  DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC,
  HTML_NS,
  notSupported,
} from "./constants.js";
import { XML_NS, XMLNS_NS } from "./util/validation.js";
import { HAS_NAMES, HAS_RESOURCES } from "./mutations/attached.js";
import { bumpMutationSeq, noteParsedChange } from "./mutations/seq.js";
import {
  adoptScript,
  isCreatedScript,
  mutationObserverCount,
  recordChildListMutation,
  recordCharacterDataMutation,
  suppressChildListMutations,
  notifyIframeRemoves,
  notifySubtreeInserts,
  hasChildListObserver,
  hasSubtreeObserver,
  registerTransientObservers,
  moveObservers,
  releaseObservers,
  releaseScript,
  deliverChildListMatched,
  hasAnyChildListObserver,
  hasDirectChildListObserver,
  hasSubtreeChildListObserver,
  hasTransientObservers,
  matchChildListObservers,
} from "./mutations/observer.js";
import { addListener, noteAdoptedListeners, removeListener } from "./events/dispatch.js";
import { dispatchOnKey } from "./events/dispatch.js";
import { maybeScheduleSlotchange } from "./events/slotchange.js";
import { ksInternals } from "./internals.js";
import { afterInsertNode, afterRemoveNode, hasDemotedRoots } from "./detached-wrappers.js";
import {
  captureNamedGlobals,
  forgetCapturedNamedGlobals,
  installConnectedNamedGlobals,
  syncNamedGlobals,
} from "./window.js";

const INSERT_FLAG_WAS_MOVED = 4;
const INSERT_FLAG_IN_DETACHED_PARENT = 8;
const REPLACE_NO_PARENT = -2;
const REPLACE_FLAG_OLD_HAS_NAMES = 16;
const REPLACE_FLAG_OLD_IN_DETACHED_PARENT = 32;

function notifyConnectedCallbacks(child: NodeBase): void {
  const hook = ksInternals.notifyConnected;
  if (typeof hook === "function") {
    try {
      hook(child);
    } catch {}
  }
}

// The HAS_NAMES and HAS_RESOURCES bits of a node. Most nodes that frameworks insert or remove have
// neither, and then the steps for those would only search in vain.
function contentOf(node: NodeBase, ifConnected: boolean): number {
  return node.nodeType === ELEMENT_NODE ? dom.subtreeContent(node._id, ifConnected) : 0;
}

function notifyInsertedWithContent(node: NodeBase, wasMoved: boolean, content: number): void {
  if (content & HAS_NAMES) {
    // A node that had a parent may have left the document with this insertion. A fresh one had no
    // name to lose.
    if (wasMoved) syncNamedGlobals(node._id);
    else installConnectedNamedGlobals(node._id);
  }
  notifyConnectedCallbacks(node);
  if (content & HAS_RESOURCES) notifySubtreeInserts(node);
}

function notifyInserted(node: NodeBase, wasMoved: boolean): void {
  notifyInsertedWithContent(node, wasMoved, contentOf(node, !wasMoved));
}

// An inserted script runs at once and can move its siblings. Their callbacks for this insertion
// have to be in the queue by then, ahead of those for the script's moves.
function notifyFragmentInserted(nodes: readonly NodeBase[], content: number): void {
  for (const node of nodes) notifyConnectedCallbacks(node);
  if (content === 0) return;
  for (const node of nodes) {
    installConnectedNamedGlobals(node._id);
    notifySubtreeInserts(node);
  }
}

// Only mutation records and CDP name the siblings around a change. Reading them costs wasm calls,
// and wrappers for nodes that no script may ever see.
function reportsSiblings(): boolean {
  return hasAnyChildListObserver() || !!ksInternals.cdpDomActive;
}

function tryFastInsert(parent: NodeBase, child: NodeBase, refChild: NodeBase | null): boolean {
  const parentId = parent._id;
  const childId = child._id;
  const refId = refChild == null ? -1 : refChild._id;
  if (
    parentId < 0 ||
    typeof childId !== "number" ||
    childId < 0 ||
    (refChild != null && (refId < 0 || nodeHandle(refChild) !== dom)) ||
    hostIdToDoc.size > 0 ||
    templateOfContent.size > 0 ||
    hasLiveRanges() ||
    ksInternals.queueDisconnected ||
    ksInternals.cdpDomActive ||
    parent.nodeType !== ELEMENT_NODE ||
    nodeHandle(parent) !== dom ||
    nodeHandle(child) !== dom
  ) {
    return false;
  }
  const childNT = child.nodeType;
  if (childNT !== ELEMENT_NODE && childNT !== TEXT_NODE && childNT !== COMMENT_NODE) {
    return false;
  }
  settleTemplateContent(parent);
  if (hasAnyChildListObserver()) {
    if (hasTransientObservers() || refChild === child) return false;
    const parentMatched = matchChildListObservers(parentId);
    const prevSibling =
      parentMatched !== null
        ? refChild !== null
          ? wrapperFrom(dom.adjacentSiblingId(refId, false), false)
          : wrapperFrom(dom.lastChildId(parentId), false)
        : null;
    const opId = dom.parentId(childId);
    let oldMatched: ReturnType<typeof matchChildListObservers> = null;
    let oldPrev: NodeBase | null = null;
    let oldNext: NodeBase | null = null;
    let oldParent: NodeBase | null = null;
    if (opId >= 0) {
      if (opId === DOCUMENT_ID || (opId === parentId && prevSibling === child)) return false;
      oldMatched = opId === parentId ? parentMatched : matchChildListObservers(opId);
      if (oldMatched !== null) {
        oldPrev = wrapperFrom(dom.adjacentSiblingId(childId, false), false);
        oldNext = wrapperFrom(dom.adjacentSiblingId(childId, true), true);
      }
      oldParent = opId === parentId ? parent : (liveWrapper(opId) ?? nodeFor(opId));
    }
    const packed = dom.insertChildNode(
      parentId,
      childId,
      refId,
      childNT === ELEMENT_NODE,
      hasDemotedRoots(),
    );
    if (packed < 0) return false;
    const flags = packed & 15;
    afterInsertNode(childId, (flags & INSERT_FLAG_IN_DETACHED_PARENT) !== 0);
    maybeScheduleSlotchange(parentId);
    bumpMutationSeq(undefined, true);
    if (opId >= 0 && oldParent && oldMatched !== null) {
      deliverChildListMatched(oldMatched, oldParent, [], [child], oldPrev, oldNext);
    }
    if (parentMatched !== null) {
      deliverChildListMatched(parentMatched, parent, [child], [], prevSibling, refChild);
    }
    notifyInsertedWithContent(child, opId >= 0, flags & 3);
    const rootChanged = ksInternals.documentRootChildrenChanged;
    if (rootChanged) {
      if (opId >= 0 && oldParent && opId !== parentId) rootChanged(oldParent, child);
      rootChanged(parent);
    }
    return true;
  }
  const packed = dom.insertChildNode(
    parentId,
    childId,
    refId,
    childNT === ELEMENT_NODE,
    hasDemotedRoots(),
  );
  if (packed < 0) return false;
  const flags = packed & 15;
  afterInsertNode(childId, (flags & INSERT_FLAG_IN_DETACHED_PARENT) !== 0);
  bumpMutationSeq(undefined, true);
  const wasMoved = (flags & INSERT_FLAG_WAS_MOVED) !== 0;
  notifyInsertedWithContent(child, wasMoved, flags & 3);
  const rootChanged = ksInternals.documentRootChildrenChanged;
  if (rootChanged) {
    if (wasMoved) {
      const oldParentId = (packed - flags) / 16 - 1;
      if (oldParentId >= 0 && oldParentId !== parentId) {
        const oldParent = liveWrapper(oldParentId);
        if (oldParent) rootChanged(oldParent, child);
      }
    }
    rootChanged(parent);
  }
  return true;
}

function tryFastReplace(parent: NodeBase | null, newChild: NodeBase, oldChild: NodeBase): boolean {
  const newId = newChild._id;
  const oldId = oldChild._id;
  const parentId = parent === null ? -1 : parent._id;
  if (
    (parent !== null &&
      (parentId < 0 || parent.nodeType !== ELEMENT_NODE || nodeHandle(parent) !== dom)) ||
    typeof newId !== "number" ||
    newId < 0 ||
    typeof oldId !== "number" ||
    oldId < 0 ||
    hostIdToDoc.size > 0 ||
    templateOfContent.size > 0 ||
    hasLiveRanges() ||
    hasNodeIterators() ||
    ksInternals.queueDisconnected ||
    ksInternals.cdpDomActive ||
    nodeHandle(newChild) !== dom ||
    nodeHandle(oldChild) !== dom
  ) {
    return false;
  }
  const newNT = newChild.nodeType;
  const oldNT = oldChild.nodeType;
  if (
    (newNT !== ELEMENT_NODE && newNT !== TEXT_NODE && newNT !== COMMENT_NODE) ||
    (oldNT !== ELEMENT_NODE && oldNT !== TEXT_NODE && oldNT !== COMMENT_NODE)
  ) {
    return false;
  }
  if (parent !== null) settleTemplateContent(parent);
  if (hasAnyChildListObserver()) {
    if (parent === null || hasTransientObservers() || newId === oldId) return false;
    const parentMatched = matchChildListObservers(parentId);
    let swapPrev: NodeBase | null = null;
    let swapNext: NodeBase | null = null;
    if (parentMatched !== null) {
      swapPrev = wrapperFrom(dom.adjacentSiblingId(oldId, false), false);
      swapNext = wrapperFrom(dom.adjacentSiblingId(oldId, true), true);
      if (swapNext === newChild) {
        swapNext = wrapperFrom(dom.adjacentSiblingId(newId, true), true);
      }
    }
    const opId = dom.parentId(newId);
    let oldMatched: ReturnType<typeof matchChildListObservers> = null;
    let oldPrev: NodeBase | null = null;
    let oldNext: NodeBase | null = null;
    let oldParent: NodeBase | null = null;
    if (opId >= 0) {
      if (opId === DOCUMENT_ID || (opId === parentId && swapPrev === newChild)) return false;
      oldMatched = opId === parentId ? parentMatched : matchChildListObservers(opId);
      if (oldMatched !== null) {
        oldPrev = wrapperFrom(dom.adjacentSiblingId(newId, false), false);
        oldNext = wrapperFrom(dom.adjacentSiblingId(newId, true), true);
      }
      oldParent = opId === parentId ? parent : (liveWrapper(opId) ?? nodeFor(opId));
    }
    const packed = dom.replaceChildInParent(
      parentId,
      newId,
      oldId,
      newNT === ELEMENT_NODE,
      oldNT === ELEMENT_NODE,
      hasDemotedRoots(),
    );
    if (packed < 0) return false;
    const flags = packed & 63;
    afterInsertNode(newId, (flags & INSERT_FLAG_IN_DETACHED_PARENT) !== 0);
    afterRemoveNode(oldId, (flags & REPLACE_FLAG_OLD_IN_DETACHED_PARENT) !== 0);
    bumpMutationSeq(undefined, true);
    if (opId >= 0 && oldParent && oldMatched !== null) {
      deliverChildListMatched(oldMatched, oldParent, [], [newChild], oldPrev, oldNext);
    }
    if (parentMatched !== null) {
      deliverChildListMatched(parentMatched, parent, [newChild], [oldChild], swapPrev, swapNext);
    }
    if (flags & HAS_NAMES) syncNamedGlobals(newId);
    if (flags & REPLACE_FLAG_OLD_HAS_NAMES) syncNamedGlobals(oldId);
    notifyConnectedCallbacks(newChild);
    if (flags & HAS_RESOURCES) notifySubtreeInserts(newChild);
    const rootChanged = ksInternals.documentRootChildrenChanged;
    if (rootChanged) {
      if (opId >= 0 && oldParent && opId !== parentId) rootChanged(oldParent, newChild);
      rootChanged(parent, oldChild);
    }
    return true;
  }
  const packed = dom.replaceChildInParent(
    parentId,
    newId,
    oldId,
    newNT === ELEMENT_NODE,
    oldNT === ELEMENT_NODE,
    hasDemotedRoots(),
  );
  if (packed === REPLACE_NO_PARENT) return true;
  if (packed < 0) return false;
  const flags = packed & 63;
  const isSelfReplace = newId === oldId;
  const wasMoved = (flags & INSERT_FLAG_WAS_MOVED) !== 0;
  afterInsertNode(newId, (flags & INSERT_FLAG_IN_DETACHED_PARENT) !== 0);
  if (!isSelfReplace) {
    afterRemoveNode(oldId, (flags & REPLACE_FLAG_OLD_IN_DETACHED_PARENT) !== 0);
  }
  bumpMutationSeq(undefined, true);
  if (flags & HAS_NAMES) {
    if (wasMoved) syncNamedGlobals(newId);
    else installConnectedNamedGlobals(newId);
  }
  if (flags & REPLACE_FLAG_OLD_HAS_NAMES) syncNamedGlobals(oldId);
  notifyConnectedCallbacks(newChild);
  if (!isSelfReplace && flags & HAS_RESOURCES) notifySubtreeInserts(newChild);
  const rootChanged = ksInternals.documentRootChildrenChanged;
  if (rootChanged) {
    if (wasMoved) {
      const oldParentId = (packed - flags) / 64 - 1;
      if (oldParentId >= 0 && oldParentId !== parentId) {
        const oldParent = liveWrapper(oldParentId);
        if (oldParent) rootChanged(oldParent, newChild);
      }
    }
    if (parent !== null) rootChanged(parent, isSelfReplace ? undefined : oldChild);
  }
  return true;
}

// Both insertion methods take the children of a fragment through here, as one change.
// https://dom.spec.whatwg.org/#concept-node-insert
function insertFragment(
  parent: NodeBase,
  fragment: NodeBase,
  before: NodeBase | null,
  op: string,
): void {
  const kids = Array.from(fragment.childNodes);
  if (kids.length === 0) return;
  // Validate every fragment child before moving any. A failure must leave both trees as they were,
  // and not half of the children in each.
  for (const k of kids) {
    assertNotDocumentChild(k, op);
    assertDoctypeOnlyInDocument(parent, k, op);
    assertNotTextIntoDocument(parent, k, op);
  }
  adoptForInsertion(parent, fragment);
  // While the children are together, one call answers for all. A parsed document's fragment keeps
  // an id of its own handle, which says nothing here.
  const isPageFragment = nodeHandle(fragment) === dom;
  const content = isPageFragment
    ? dom.subtreeContent(fragment._id, false)
    : HAS_NAMES | HAS_RESOURCES;
  let previous: NodeBase | null = null;
  if (reportsSiblings()) previous = before ? before.previousSibling : parent.lastChild;
  const referenceId = before && before._id >= 0 ? safeReferenceId(parent._id, before._id) : -1;
  const moved = kids.filter((k) => typeof k._id === "number" && k._id >= 0);
  const checkDetached = hasDemotedRoots();
  for (const k of moved) {
    const packed = dom.insertChildNode(parent._id, k._id, referenceId, false, checkDetached);
    if (packed >= 0) {
      afterInsertNode(k._id, (packed & INSERT_FLAG_IN_DETACHED_PARENT) !== 0);
    } else if (referenceId < 0) {
      dom.appendChildNode(parent._id, k._id);
    } else {
      dom.insertBeforeNode(parent._id, k._id, referenceId);
    }
  }
  bumpMutationSeq(undefined, true);
  if (ksInternals.cdpDomActive) recordInsertedNodes(parent, moved, previous);
  recordFragmentEmptied(fragment, kids);
  recordChildListMutation(parent, kids, [], previous, before);
  notifyFragmentInserted(kids, content);
  ksInternals.documentRootChildrenChanged?.(parent);
}

function recordInsertedNodes(
  parent: NodeBase,
  nodes: readonly NodeBase[],
  previous: NodeBase | null,
): void {
  let previousNodeId = previous ? previous._id : 0;
  for (const { _id: nodeId } of nodes) {
    const kind = "childNodeInserted";
    recordCdpMutation({ kind, parentNodeId: parent._id, previousNodeId, nodeId });
    previousNodeId = nodeId;
  }
}

function ksState() {
  return getInternalState();
}

// A wrapper adoptIntoDom can move: a live wrapper or a DOMParser one,
// seen through the fields it rewrites.
// _id is whatever the page left there; parentNode and ownerDocument are
// written as plain assignments, which throw on a live wrapper's getters.
export type AdoptableNode = {
  _id?: unknown;
  parentNode?: unknown;
  ownerDocument?: unknown;
};

// Record doc as n's node document; nodeOwnerDoc has no entry for nodes of the live document.
export function stampOwnerDocument(n: object, doc: NodeOwnerDocument | null): void {
  if (!doc || doc === liveWindow().document) nodeOwnerDoc.delete(n);
  else nodeOwnerDoc.set(n, doc);
}

// The handle whose nodes the wrapper's id counts. Only a parsed document's wrappers record one;
// equal ids of two handles are unrelated nodes.
export function nodeHandle(node: object): DomHandle {
  return parsedHandle(node) ?? dom;
}

function sameNode(a: object, b: object): boolean {
  if (a === b) return true;
  const id = treeId(a);
  return typeof id === "number" && id === treeId(b) && nodeHandle(a) === nodeHandle(b);
}

// The adopt steps: node and its descendants take doc as their node document, after a parsed
// document's node has moved into the page's handle. Callers remove node from its parent.
export function adoptSubtree(doc: NodeOwnerDocument, node: NodeBase): void {
  const isLive = doc === liveWindow().document;
  if (nodeHandle(node) === dom) {
    queueAdopted(node, node.ownerDocument, doc);
  } else {
    adoptIntoDom(pageSource(), node, doc);
    if (nodeHandle(node) !== dom) {
      throw new DOMException("This node cannot move between documents", "NotSupportedError");
    }
    if (isLive) return;
  }
  // contentType covers every document class: a `new Document()` and a DOMParser
  // XML result are XML, while createHTMLDocument and a parsed HTML document are
  // not. ParsedDocument has no _isHtml field, so it must not be read here.
  const toXml = !isLive && doc.contentType !== "text/html";
  const stamp = (n: NodeBase | null) => {
    if (!n || typeof n !== "object") return;
    stampOwnerDocument(n, doc);
    // An adopted doctype has no parent.
    if (n.nodeType === DOCTYPE_NODE) syntheticParent.delete(n);
    // tagName casing follows xmlOwned, so an XML node must never take the fast path.
    const id = n._id;
    const elementProps = n as NodeBase & {
      attributes?: ArrayLike<Idl.Attr | null> | null;
    };
    if (n.nodeType === ELEMENT_NODE && typeof id === "number" && id >= 0) {
      if (toXml) {
        xmlOwned.add(id);
        fastpathMarkSpecial(id);
      } else {
        xmlOwned.delete(id);
      }
      // An attached Attr follows its owner element's document; the stamp also
      // covers a detached Attr whose ownerDocument falls back to nodeOwnerDoc.
      let attrs;
      try {
        attrs = elementProps.attributes;
      } catch {
        attrs = null;
      }
      if (attrs) {
        for (let i = 0; i < attrs.length; i++) {
          const attribute = attrs[i];
          if (!attribute) continue;
          stampOwnerDocument(attribute, doc);
        }
      }
    }
    // Attr nodes have no _id and no children; reading n.childNodes would coerce undefined to 0.
    if (n.nodeType === ATTRIBUTE_NODE) return;
    let kids;
    try {
      kids = n.childNodes;
    } catch {
      kids = null;
    }
    if (kids) for (let i = 0; i < kids.length; i++) stamp(kids[i]);
  };
  stamp(node);
}

// The insertion's record on the fragment it took the children from. Observers know nodes by page
// id, so a parsed document's fragment has none and must not reach them.
function recordFragmentEmptied(fragment: NodeBase, kids: NodeBase[]): void {
  if (nodeHandle(fragment) === dom) recordChildListMutation(fragment, [], kids, null, null);
}

// The document a child inserted under parent joins.
function insertionDocument(parent: NodeBase): NodeOwnerDocument | null {
  if (parent.nodeType === DOCUMENT_NODE) return parent as NodeOwnerDocument;
  const hosted = hostIdToDoc.get(parent._id);
  if (hosted) return hosted;
  if (isShadowRootNode(parent)) {
    const host = (parent as Partial<{ host: NodeBase | null }>).host;
    if (host) return host.ownerDocument;
  }
  return parent.ownerDocument;
}

// Insertion adopts each inserted node (a fragment's children) into parent's node document. Every
// insertion method calls this before it reads an id of the node, which adoption can change.
function adoptForInsertion(parent: NodeBase, node: NodeBase): void {
  const doc = insertionDocument(parent) ?? liveDocument();
  const nodes: NodeBase[] =
    node.nodeType === DOCUMENT_FRAGMENT_NODE ? Array.from(node.childNodes) : [node];
  for (const n of nodes) {
    const inPageHandle = nodeHandle(n) === dom;
    if (inPageHandle) queueDisconnected(n);
    if (!inPageHandle || n.ownerDocument !== doc) adoptSubtree(doc, n);
  }
}

// Whether the tree has `child` under the page node `parent`. An adopted node's parser wrapper
// names another wrapper of its parent, so the ids decide where both are page nodes.
function isChildOf(child: NodeBase, parent: NodeBase): boolean {
  try {
    const hasIds = nodeHandle(child) === dom && child._id >= 0 && parent._id >= 0;
    if (hasIds && dom.parentId(child._id) === parent._id) return true;
    return child.parentNode === parent;
  } catch {
    return false;
  }
}

// An Attr that leaves its element keeps the element's document.
export function releaseAttr(attr: InstanceType<typeof AttrCls>): void {
  const el = attr._ownerElement;
  if (!el) return;
  attr._ownerElement = null;
  stampOwnerDocument(attr, el.ownerDocument);
}

// The wrapper of the node `id`, or of the nearest sibling after or before it that can have one, as
// the child list leaves out the others. Scripts walk long lists by siblings while they change.
function wrapperFrom(id: number, forward: boolean): NodeBase | null {
  for (let at = id; at >= 0; at = dom.adjacentSiblingId(at, forward)) {
    const child = cache.get(at) || nodeFor(at);
    if (child) return child;
  }
  return null;
}

// The live child list of a NodeBase. Elements build it here, not through `childNodes`, so a
// page that patches that getter cannot change firstChild or sibling reads (as in browsers).
function ownChildNodes(node: NodeBase): NodeListCls<NodeBase> {
  const cached = nodeListCache.get(node)?.deref();
  if (cached) return cached;
  const list = makeNodeList(node._id, node);
  nodeListCache.set(node, new WeakRef(list));
  return list;
}

// Documents keep their own list because it repositions the synthetic doctype.
function ownChildArray(parent: NodeBase | DetachedDocument): ArrayLike<NodeBase> {
  if (!(parent instanceof NodeBase) || parent.nodeType === DOCUMENT_NODE) {
    return childArray(parent);
  }
  const list = ownChildNodes(parent);
  return nodeListSources.get(list)?.items() ?? list;
}

// Direct-mapped parentId cache keyed by childSeq; keeps 0 B per node without per-bump clears.
const PARENT_CACHE_SIZE = 256;
const PARENT_CACHE_MASK = PARENT_CACHE_SIZE - 1;
const parentCacheId = new Int32Array(PARENT_CACHE_SIZE).fill(-1);
const parentCacheParent = new Int32Array(PARENT_CACHE_SIZE);
const parentCacheSeqs = new Int32Array(PARENT_CACHE_SIZE);

registerDocumentResetHook((): void => {
  parentCacheId.fill(-1);
});

function readCachedParentId(id: number, curSeq: number): number {
  const slot = id & PARENT_CACHE_MASK;
  return parentCacheId[slot] === id && parentCacheSeqs[slot] === curSeq
    ? parentCacheParent[slot]
    : -2;
}

function cacheParentId(id: number, parentId: number, curSeq: number): void {
  const slot = id & PARENT_CACHE_MASK;
  parentCacheId[slot] = id;
  parentCacheParent[slot] = parentId;
  parentCacheSeqs[slot] = curSeq;
}

function edgeChild(node: NodeBase, edge: "first" | "last"): NodeBase | null {
  if (node instanceof NodeBase && node._id >= 0 && node.nodeType !== DOCUMENT_NODE) {
    const child =
      edge === "first"
        ? wrapperFrom(dom.childIdAt(node._id, 0), true)
        : wrapperFrom(dom.lastChildId(node._id), false);
    // Template children may live under its parsed contents node, not the template id.
    if (child && child._id >= 0 && node._info?.localName !== "template") {
      cacheParentId(child._id, node._id, ksState().childSeq | 0);
    }
    return child;
  }
  const kids = ownChildArray(node);
  if (kids.length === 0) return null;
  return edge === "first" ? kids[0] : kids[kids.length - 1];
}

function adjacentSibling(node: NodeBase, side: "next" | "previous"): NodeBase | null {
  const forward = side === "next";
  if (node._id >= 0 && !isShadowRootNode(node)) {
    const curSeq = ksState().childSeq | 0;
    let p = readCachedParentId(node._id, curSeq);
    if (p === -2) {
      try {
        p = dom.parentId(node._id);
      } catch {
        return null;
      }
      cacheParentId(node._id, p, curSeq);
    }
    if (p < 0) return null;
    if (p !== DOCUMENT_ID && (hostIdToDoc.size === 0 || !hostIdToDoc.has(p))) {
      const sib = wrapperFrom(dom.adjacentSiblingId(node._id, forward), forward);
      if (sib && sib._id >= 0) cacheParentId(sib._id, p, curSeq);
      return sib;
    }
  }
  const parent = node.parentNode;
  if (!parent) return null;
  const kids = ownChildArray(parent);
  const index = indexById(kids, node._id);
  if (index < 0) return null;
  return kids[index + (forward ? 1 : -1)] ?? null;
}

// _id and _dom as the tree checks read them off any node argument: a
// DetachedDocument has neither, a live wrapper has no _dom, and a DOMParser
// node has both.
function treeId(n: object): unknown {
  return Reflect.get(n, "_id");
}
function isNodeId(id: unknown): id is number {
  return typeof id === "number" && id >= 0;
}

// The parent side of the tree checks: a node wrapper, or a DetachedDocument.
type TreeParent = NodeBase | DetachedDocument;
// A node argument the tree checks read. The IDL says Node; page code may
// pass any object, and the checks read nodeType, _id and the private
// parsed handle themselves.
type TreeArg = TreeParent | ParsedElement;

// The qualified name of an element whose name the core's elementName split into its namespace,
// prefix and local name.
function qualifiedName([, prefix, local]: string[]): string {
  return prefix ? prefix + ":" + local : local;
}

// A live wrapper reads a name outside the HTML namespace, or with a prefix, from elemNs, so a
// copied element that has one gets an entry there, as createElementNS gives it.
function recordElementName(id: number, name: string[]): void {
  const [ns, prefix] = name;
  if (ns === HTML_NS && !prefix) return;
  elemNs.set(id, { qname: qualifiedName(name), ns: ns || null, viaNS: true });
  fastpathMarkSpecial(id);
}

// One element, text or comment node of `sourceDom` created in `destDom`, without children; null
// for any other node type.
function copyOneNodeAcross(
  sourceDom: DomHandle,
  sourceId: number,
  destDom: DomHandle,
): number | null {
  let info: KsNodeInfo | null;
  try {
    info = sourceDom.nodeInfo(sourceId);
  } catch {
    info = null;
  }
  if (!info) return null;
  try {
    if (info.nodeType === ELEMENT_NODE) {
      const isForeign = !!info.namespaceURI && info.namespaceURI !== HTML_NS;
      const exact = isForeign ? sourceDom.elementName(sourceId) : undefined;
      const name = (info.nodeName || "DIV").toLowerCase();
      const newId = exact
        ? destDom.createElementNS(exact[0], qualifiedName(exact))
        : destDom.createElement(name);
      carryIsValue(sourceDom, sourceId, destDom, newId);
      if (exact && destDom === dom) recordElementName(newId, exact);
      if (!exact && name !== info.localName.toLowerCase()) noteWasmNameHoldsPrefix();
      for (const a of parsedAttrs(sourceDom, sourceId)) {
        try {
          destDom.setAttribute(newId, a.name, a.value);
        } catch {}
      }
      return newId;
    }
    if (info.nodeType === TEXT_NODE) {
      let text = "";
      try {
        text = sourceDom.textContent(sourceId) || "";
      } catch {}
      return destDom.createTextNode(text);
    }
    if (info.nodeType === COMMENT_NODE) return destDom.createComment(info.nodeValue || "");
  } catch {}
  return null;
}

// The ids of the nodes a copy was made from and of their copies, the root's first.
// A node type that cannot be copied is left out with its subtree.
type CopiedNodes = Array<[sourceId: number, copyId: number]>;

// Copies an XML element's subtree with each name's namespace and prefix.
// Null for a node that is not an element.
function importXmlSubtree(
  sourceDom: DomHandle,
  sourceId: number,
  destDom: DomHandle,
): CopiedNodes | null {
  const ids = destDom.importSubtree(sourceDom, sourceId);
  if (ids.length === 0) return null;
  for (const id of destDom === dom ? ids : []) {
    const name = dom.elementName(id);
    if (name) recordElementName(id, name);
  }
  // The core lists only the elements it copied. Both trees have the same order, so they pair up
  // unless a node was left out; then only the root's pair is certain.
  const sourceIds = sourceDom.descendantsOf(sourceId);
  const copyIds = destDom.descendantsOf(ids[0]);
  const copied: CopiedNodes = [[sourceId, ids[0]]];
  if (sourceIds.length === copyIds.length) {
    for (let i = 0; i < sourceIds.length; i++) copied.push([sourceIds[i], copyIds[i]]);
  }
  return copied;
}

// A deep copy of `sourceId`'s subtree in `destDom`. The list doubles as the work queue, so a
// deeply nested parsed document cannot overflow the call stack.
export function copyNodeAcross(
  sourceDom: DomHandle,
  sourceId: number,
  destDom: DomHandle,
): CopiedNodes | null {
  if (weakSetContains(parsedHandleExactNames, sourceDom)) {
    const imported = importXmlSubtree(sourceDom, sourceId, destDom);
    if (imported !== null) return imported;
  }
  const rootId = copyOneNodeAcross(sourceDom, sourceId, destDom);
  if (rootId === null) return null;
  const copied: CopiedNodes = [[sourceId, rootId]];
  for (let next = 0; next < copied.length; next++) {
    const [fromId, toId] = copied[next];
    // Once a script has read a template's content, the page has that in a fragment of its own and
    // nothing under the template. A parsed document has it in a node that the core makes.
    const content = sourceDom === dom ? templateContentFragment.get(fromId) : undefined;
    const contentsId = (destDom === dom ? undefined : destDom.templateContents(toId)) ?? toId;
    if (content) copied.push([content._id, contentsId]);
    for (const childId of sourceDom.childIds(fromId)) {
      const copyId = copyOneNodeAcross(sourceDom, childId, destDom);
      if (copyId === null) continue;
      destDom.appendChildNode(content ? toId : contentsId, copyId);
      copied.push([childId, copyId]);
    }
  }
  return copied;
}

// The XML document of a frame can come from the HTML parser, so the page has no exact names for its
// nodes and only their parser wrappers know them. Every other parsed node can be a page node.
function becomesLive(sourceDom: DomHandle): boolean {
  return (
    !weakSetContains(parsedHandleXml, sourceDom) ||
    weakSetContains(parsedHandleExactNames, sourceDom)
  );
}

let pageSourceMemo: ParsedSource | null = null;

// The page as the source of the parser wrappers that adoption moved into it. The sweep decides how
// long those live, and the page's handle is never freed through here.
export function pageSource(): ParsedSource {
  if (pageSourceMemo?.handle !== dom) pageSourceMemo = { handle: dom, wrappers: adoptedWrappers };
  return pageSourceMemo;
}

function parserWrapper(
  source: ParsedSource,
  id: number,
): ParsedElement | ParsedFragment | undefined {
  return source.handle === dom ? liveAdoptedWrapper(id) : source.wrappers.get(id);
}

// Points a wrapper at the copy of its node in `dest`. The source must forget the wrapper, or the
// adopted tree could not be freed before the parsed document.
export function rebindWrapper(
  wrapper: AdoptableNode,
  source: ParsedSource,
  sourceId: number,
  dest: ParsedSource,
  newId: number,
  destOwnerDoc?: NodeOwnerDocument | null,
): void {
  // Scripts have a proxy for a form, and some of its members work on the form behind that.
  // Both have to know where the node is.
  const behind = formBehindProxy(wrapper);
  for (const node of [wrapper, behind]) registerParsedSource(node, dest);
  source.wrappers.delete(sourceId);
  if (source.handle === dom) {
    if (cache.get(sourceId) === wrapper) cache.delete(sourceId);
    weakAdoptedWrappers.delete(sourceId);
    fastpathEvictNode(sourceId);
  }
  wrapper._id = newId;
  for (const lists of [
    nodeListCache,
    childrenCache,
    attributesCache,
    pinnedNodeLists,
    pinnedChildren,
  ]) {
    lists.delete(wrapper);
    lists.delete(behind);
  }
  if (source.custom?.delete(wrapper) && dest.handle !== dom) {
    (dest.custom ??= new Set()).add(wrapper);
  }
  if (dest.handle === dom) moveObservers(wrapper, newId);
  if (dest.handle === dom && becomesLive(source.handle)) {
    becomeLiveWrapper(wrapper, newId);
    if (destOwnerDoc !== undefined) stampOwnerDocument(wrapper, destOwnerDoc);
    return;
  }
  // SAFETY: only parser.ts registers handles, so this is a ParsedElement or a ParsedFragment, and
  // readers of this map use only what the two share.
  dest.wrappers.set(newId, wrapper as ParsedElement);
  if (destOwnerDoc !== undefined) wrapper.ownerDocument = destOwnerDoc;
}

export function adoptIntoDom(
  dest: ParsedSource,
  wrapper: AdoptableNode | null | undefined,
  destOwnerDoc?: NodeOwnerDocument | null,
): void {
  if (!wrapper) return;
  // Only a wrapper this shim created and registered has a handle to move.
  const source = parsedSource(wrapper);
  if (!source || source.handle === dest.handle) return;
  // wasm-bindgen converts a node id argument to a number; do it here.
  const sourceId = Number(wrapper._id);
  const copied = copyNodeAcross(source.handle, sourceId, dest.handle);
  if (copied === null) return;
  queueParsedRemoval(source, sourceId);
  if (destOwnerDoc) queueParsedAdoption(source, sourceId, wrapper.ownerDocument, destOwnerDoc);
  // Adoption moves the node out of its old tree. Leaving it there made
  // `while (src.firstChild) dest.appendChild(src.firstChild)` loop forever.
  try {
    source.handle.removeNode(sourceId);
  } catch {}
  noteParsedChange();
  const adopted: NodeBase[] = [];
  for (const [fromId, toId] of copied) {
    const moved = fromId === sourceId ? wrapper : parserWrapper(source, fromId);
    if (!moved) continue;
    rebindWrapper(moved, source, fromId, dest, toId, destOwnerDoc);
    if (parsedHandle(moved) === undefined) adopted.push(moved as NodeBase);
  }
  // A select reads its options, so this waits until every one of them is a page node.
  // Wrappers that adoption leaves to the parser keep their own state.
  for (const node of adopted) {
    adoptScript(node, node._id);
    runAdoptionStep(node);
  }
  const [, newId] = copied[0];
  if (parsedHandle(wrapper) === dom && wrapper instanceof NodeBase) cache.set(newId, wrapper);
}

// Takes the wrapper of a page node out of the page, with what the page's tables have for the node.
// What they have without a wrapper gets one here, as only that can take it along.
export function releaseWrapper(id: number): NodeBase | null {
  for (const table of tablesByNodeId) table.delete(id);
  const [input, option] = [inputState.get(id), optionSelected.get(id)];
  const isStored = input !== undefined || option !== undefined || isCreatedScript(id);
  const wrapper = liveWrapper(id) ?? (isStored ? nodeFor(id) : null);
  if (!wrapper) return null;
  if (input) parsedInputState.set(wrapper, input);
  if (option) parsedOptionSelected.set(wrapper, option);
  releaseScript(wrapper, id);
  releaseObservers(wrapper, id);
  const templateId = templateOfContent.get(id);
  if (templateId !== undefined) templateContentFragment.delete(templateId);
  templateOfContent.delete(id);
  if (activeElement === wrapper) setActiveElement(null);
  for (const node of [wrapper, formBehindProxy(wrapper)]) {
    for (const table of [
      nodeOwnerDoc,
      nodeListCache,
      childrenCache,
      pinnedNodeLists,
      pinnedChildren,
    ]) {
      table.delete(node);
    }
  }
  cache.delete(id);
  weakWrappers.delete(id);
  return wrapper;
}

// What a parser wrapper keeps as its own properties; the live classes have getters for them.
// Any other property is the page's and stays.
const PARSER_FIELDS = [
  "nodeType",
  "nodeName",
  "tagName",
  "localName",
  "namespaceURI",
  "prefix",
  "ownerDocument",
  "parentNode",
];

// Turns a parser-owned wrapper into the live wrapper of its copy at `id`, so the adopted node
// keeps its identity and gets the live node's full surface.
function becomeLiveWrapper(wrapper: object, id: number): void {
  cache.delete(id);
  if (Reflect.get(wrapper, "nodeType") === DOCUMENT_FRAGMENT_NODE) fragmentIds.add(id);
  const live = nodeFor(id);
  if (!live) return;
  const behind = formBehindProxy(wrapper);
  for (const node of [wrapper, behind]) unregisterParsedSource(node);
  for (const key of PARSER_FIELDS) Reflect.deleteProperty(wrapper, key);
  const shape = customShapes.get(behind);
  Object.setPrototypeOf(wrapper, shape?.page ?? Object.getPrototypeOf(live));
  customShapes.delete(behind);
  Object.assign(wrapper, live);
  noteAdoptedListeners(wrapper, id);
  cache.set(id, wrapper as NodeBase);
}

// The clone of a node inside a tree: cloneNode answers a DetachedDocument
// only for a document and null only for a synthetic node with no clone,
// neither of which a fragment, a document's children or a Range clones.
export function cloneWrapper(node: NodeBase, deep: boolean): NodeBase {
  const clone = node.cloneNode(deep);
  if (!clone || !NodeBase.prototype.isPrototypeOf(clone)) {
    throw new TypeError("cloneNode: this node has no wrapper clone");
  }
  return clone as NodeBase;
}

interface ParsedAttr {
  name: string;
  value: string;
  localName: string;
  namespaceURI: string | null;
}

export function parsedAttrs(handle: DomHandle, id: number): ParsedAttr[] {
  let info;
  try {
    info = handle.nodeInfo(id);
  } catch {
    return [];
  }
  if (!info || !Array.isArray(info.attributes)) return [];
  const out: ParsedAttr[] = [];
  for (let i = 0; i < info.attributes.length - 1; i += 2) {
    const name = info.attributes[i];
    const value = info.attributes[i + 1];
    if (typeof name === "string" && typeof value === "string") {
      const named = info.attributeNamespaces?.find((entry) => entry.qualifiedName === name);
      const { localName = name, namespaceURI = null } = named ?? {};
      out.push({ name, value, localName, namespaceURI });
    }
  }
  return out;
}

const CLONE_HAS_CHILDREN = 1;
const CLONE_HAS_COMMENT = 2;
const CLONE_HAS_SCRIPT = 4;
const CLONE_HAS_CONTROL = 8;
const CLONE_HAS_TEMPLATE = 16;
const CLONE_ALL_FLAGS =
  CLONE_HAS_CHILDREN |
  CLONE_HAS_COMMENT |
  CLONE_HAS_SCRIPT |
  CLONE_HAS_CONTROL |
  CLONE_HAS_TEMPLATE;

// Shared by NodeBase.cloneNode(true), DocumentFragmentImpl.cloneNode(true), and same-handle
// DocumentImpl.importNode(node, true) to clone an entire subtree in one core call.
export function cloneSubtreeNode(source: NodeBase, importToHtml = false): NodeBase | null {
  let id: number;
  let flags: number;
  if (typeof dom.cloneSubtree === "function") {
    const packed = dom.cloneSubtree(source._id);
    id = Math.floor(packed / 256);
    flags = packed & 255;
  } else {
    id = dom.deepCloneNode(source._id);
    flags = CLONE_ALL_FLAGS;
  }
  if (id === 0) return null;
  const isFragment = source.nodeType === DOCUMENT_FRAGMENT_NODE;
  if (isFragment) fragmentIds.add(id);
  const hasChildren = (flags & CLONE_HAS_CHILDREN) !== 0;
  const copyComments = (flags & CLONE_HAS_COMMENT) !== 0 && commentData.size > 0;
  const copyNs = importToHtml
    ? elemNs.size > 0
    : elemNs.size > 0 || xmlOwned.size > 0 || elementOwnerIsHtml.size > 0;
  const copyAttrNs = attrNs.size > 0;
  let mask = 0;
  if (copyComments) mask |= COPY_COMMENT_DATA;
  if (copyNs) mask |= COPY_ELEM_NS | (importToHtml ? COPY_IMPORT_TO_HTML : 0);
  if (copyAttrNs) mask |= COPY_ATTR_NS;
  if (mask !== 0) copySubtreeRegistries(source._id, id, mask, hasChildren);
  const nt = source._info && source._info.nodeType;
  let copy: NodeBase | null;
  if (isFragment) {
    // Reuse the fragment's frozen element identity to skip a nodeIdentity round-trip.
    copy = nt === ELEMENT_NODE ? mintedNode(id, DOCUMENT_FRAGMENT_NODE, source._info) : nodeFor(id);
  } else if (nt === ELEMENT_NODE) {
    copy = mintedNode(id, ELEMENT_NODE, source._info);
  } else {
    copy = nodeFor(id);
  }
  if ((flags & CLONE_HAS_TEMPLATE) !== 0 && templateContentFragment.size > 0) {
    copyTemplateContentsToClone(source._id, id, hasChildren);
  }
  const needCloneSteps =
    (flags & CLONE_HAS_SCRIPT) !== 0 || ((flags & CLONE_HAS_CONTROL) !== 0 && inputState.size > 0);
  if (copy && needCloneSteps) {
    if (!isFragment) runCloneSteps(source, copy);
    if (hasChildren) runCloneStepsDeep(source, copy);
  }
  return copy;
}

const COPY_COMMENT_DATA = 1;
const COPY_ELEM_NS = 2;
const COPY_ATTR_NS = 4;
const COPY_IMPORT_TO_HTML = 8;

function copyNodeRegistries(sourceId: number, cloneId: number, mask: number): void {
  if ((mask & COPY_COMMENT_DATA) !== 0) {
    // Core deep_clone_node already copies comment text; only JS-side entries need carrying.
    const text = commentData.get(sourceId);
    if (text !== undefined) {
      commentData.set(cloneId, text);
      try {
        dom.setCommentData(cloneId, text);
      } catch {}
    }
  }
  if ((mask & COPY_ELEM_NS) !== 0) {
    const entry = elemNs.get(sourceId);
    if (entry) {
      elemNs.set(cloneId, { qname: entry.qname, ns: entry.ns, viaNS: entry.viaNS });
      if (entry.viaNS !== false || (mask & COPY_IMPORT_TO_HTML) !== 0) {
        fastpathMarkSpecial(cloneId);
      }
    }
    if ((mask & COPY_IMPORT_TO_HTML) === 0) {
      // XML tagName casing lives in xmlOwned and collection mode in elementOwnerIsHtml.
      if (xmlOwned.has(sourceId)) {
        xmlOwned.add(cloneId);
        fastpathMarkSpecial(cloneId);
      }
      const ownerIsHtml = elementOwnerIsHtml.get(sourceId);
      if (ownerIsHtml !== undefined) elementOwnerIsHtml.set(cloneId, ownerIsHtml);
    }
  }
  if ((mask & COPY_ATTR_NS) !== 0) {
    const srcAttrs = attrNs.get(sourceId);
    if (srcAttrs) {
      const copyMap = new Map<
        string,
        {
          ns: string | null;
          prefix: string | null;
          localName: string;
          qname: string;
          parsed?: boolean;
        }
      >();
      for (const [name, info] of srcAttrs) copyMap.set(name, { ...info });
      attrNs.set(cloneId, copyMap);
    }
  }
}

function copySubtreeRegistries(
  sourceId: number,
  cloneId: number,
  mask: number,
  hasChildren: boolean,
): void {
  if (typeof sourceId !== "number" || typeof cloneId !== "number") return;
  copyNodeRegistries(sourceId, cloneId, mask);
  if (!hasChildren) return;
  let srcChildren: ArrayLike<number> = [];
  let cloneChildren: ArrayLike<number> = [];
  try {
    srcChildren = dom.childIds(sourceId);
  } catch {}
  try {
    cloneChildren = dom.childIds(cloneId);
  } catch {}
  const n = Math.min(srcChildren?.length || 0, cloneChildren?.length || 0);
  for (let i = 0; i < n; i++) {
    copySubtreeRegistries(srcChildren[i], cloneChildren[i], mask, true);
  }
}

function copyCommentDataToClone(sourceId: number, cloneId: number): void {
  if (commentData.size > 0) copySubtreeRegistries(sourceId, cloneId, COPY_COMMENT_DATA, true);
}

function copyElemNsToClone(sourceId: number, cloneId: number): void {
  if (elemNs.size > 0 || xmlOwned.size > 0 || elementOwnerIsHtml.size > 0) {
    copySubtreeRegistries(sourceId, cloneId, COPY_ELEM_NS, true);
  }
}

function unwrappedSubtreeIds(nodeId: number): number[] | null {
  if (hasLiveWrapper(nodeId)) return null;
  try {
    const descendants = Array.from(dom.descendantsOf(nodeId));
    if (descendants.some(hasLiveWrapper)) return null;
    descendants.push(nodeId);
    return descendants;
  } catch {
    return null;
  }
}

export function subtreeHasCachedWrapper(nodeId: number): boolean {
  return unwrappedSubtreeIds(nodeId) === null;
}

// One subtree, for a caller that has to know which children the drop freed.
export function dropUnwrappedSubtree(nodeId: number): boolean {
  if (nodeId < 0) return false;
  const droppedIds = unwrappedSubtreeIds(nodeId);
  if (!droppedIds) return false;
  // The drop frees the nodes, so the names their ids installed are read first.
  const names = captureNamedGlobals(nodeId, droppedIds);
  if (!dom.dropNode(nodeId)) return false;
  forgetNodeIds(droppedIds);
  forgetCapturedNamedGlobals(names);
  return true;
}

/** Drops only subtrees with no cached or adopted wrapper; other nodes remain detached. */
export function dropUnwrappedSubtrees(nodeIds: Iterable<number>): number {
  let dropped = 0;
  for (const nodeId of nodeIds) if (dropUnwrappedSubtree(nodeId)) dropped++;
  return dropped;
}

function dropUnseenChildren(parent: NodeBase): void {
  const dropped = Array.from(dom.childIds(parent._id)).filter(dropUnwrappedSubtree);
  if (dropped.length === 0) return;
  maybeScheduleSlotchange(parent._id);
  bumpMutationSeq(undefined, true);
  for (const nodeId of dropped) {
    recordCdpMutation({ kind: "childNodeRemoved", parentNodeId: parent._id, nodeId });
  }
}

export function tryClearChildren(parent: NodeBase, forbidIframes: boolean): boolean {
  const parentId = parent._id;
  if (
    parentId < 0 ||
    parent.nodeType !== ELEMENT_NODE ||
    hostIdToDoc.has(parentId) ||
    mutationObserverCount() > 0 ||
    ksInternals.cdpDomActive ||
    hasLiveRanges() ||
    hasNodeIterators() ||
    ksInternals.queueDisconnected ||
    nodeHandle(parent) !== dom
  ) {
    return false;
  }
  settleTemplateContent(parent);
  const out = dom.clearChildren(parentId, true, forbidIframes, hasDemotedRoots());
  if (out.length === 0) return false;
  const flags = out[0];
  const hasNames = (flags & HAS_NAMES) !== 0;
  const inDetachedParent = (flags & INSERT_FLAG_IN_DETACHED_PARENT) !== 0;
  for (let i = 1; i < out.length; i++) {
    const cid = out[i];
    if (!hasLiveWrapper(cid)) {
      dropUnwrappedSubtree(cid);
      continue;
    }
    if (inDetachedParent) afterRemoveNode(cid, true);
    if (hasNames) syncNamedGlobals(cid);
  }
  return true;
}

function collectTextContent(rootId: number): string {
  let out = "";
  const stack = [rootId];
  while (stack.length) {
    const id = stack.pop();
    if (id == null || id < 0) continue;
    if (stampedPiIds.has(id)) continue;
    let info;
    try {
      info = dom.nodeInfo(id);
    } catch {
      continue;
    }
    if (!info) continue;
    if (info.nodeType === TEXT_NODE) {
      out += info.nodeValue || "";
      continue;
    }
    if (info.nodeType !== ELEMENT_NODE && info.nodeType !== DOCUMENT_FRAGMENT_NODE) continue;
    const kids = Array.from(dom.childIds(id));
    for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
  }
  return out;
}
function toUint32(v: number): number {
  return v >>> 0;
}

function isNodeLike(v: unknown): v is NodeBase {
  if (v == null) return false;
  if (typeof v !== "object" && typeof v !== "function") return false;
  // A node-like object is treated as a node wrapper from here on.
  if (typeof Reflect.get(v, "_id") === "number") return true;
  if (typeof Reflect.get(v, "nodeType") === "number") return true;
  return false;
}

// DOM §4.2.5 "convert nodes into a node": one node goes straight through, and
// several become one fragment so a batch insertion sees the whole set at once.
// https://dom.spec.whatwg.org/#converting-nodes-into-a-node
function convertNodesIntoNode(nodes: Array<NodeBase | string>): NodeBase {
  const converted = nodes.map((node) =>
    isNodeLike(node) ? node : createTextNodeInternal(String(node)),
  );
  if (converted.length === 1) return converted[0];
  const fragment = createDocumentFragmentInternal();
  for (const node of converted) fragment.appendChild(node);
  return fragment;
}

function assertNotDocumentChild(child: TreeArg | null | undefined, op: string): void {
  if (!child) return;
  let nt;
  try {
    nt = child.nodeType;
  } catch {
    return;
  }
  if (nt === DOCUMENT_NODE) {
    throw new DOMException(op + ": cannot insert a Document node", "HierarchyRequestError");
  }
}

// An Attr is a Node but only lives in an element's attributes map; inserting it
// anywhere else is a hierarchy error, not an unsupported shape.
function assertNotAttrChild(child: TreeArg | null | undefined, op: string): void {
  if (!child) return;
  let nt;
  try {
    nt = child.nodeType;
  } catch {
    return;
  }
  if (nt === ATTRIBUTE_NODE) {
    throw new DOMException(op + ": cannot insert an Attr node", "HierarchyRequestError");
  }
}

function assertOneElementChild(
  parent: TreeParent,
  newChild: TreeArg | null | undefined,
  op: string,
  replaced?: NodeBase,
): void {
  if (!newChild) return;
  let pType;
  try {
    pType = parent.nodeType;
  } catch {
    return;
  }
  const parentId = treeId(parent);
  const isHostStandIn = typeof parentId === "number" && hostIdToDoc.has(parentId);
  const parentIsDoc = pType === DOCUMENT_NODE || isHostStandIn;
  if (!parentIsDoc) return;
  let cType;
  try {
    cType = newChild.nodeType;
  } catch {
    return;
  }
  if (cType !== ELEMENT_NODE) return;
  const doc = isHostStandIn && typeof parentId === "number" ? hostIdToDoc.get(parentId) : parent;
  let existing = 0;
  // Reading through undefined threw into the catch below, which returns.
  if (!doc) return;
  try {
    const kids = doc.childNodes;
    for (let i = 0; i < kids.length; i++) {
      const k = kids[i];
      if (k && k.nodeType === ELEMENT_NODE && k !== newChild && k !== replaced) existing++;
    }
  } catch {
    return;
  }
  if (existing >= 1) {
    throw new DOMException(
      op + ": Document can only have one Element child",
      "HierarchyRequestError",
    );
  }
}

function isHierarchyRequestError(error: unknown) {
  // Fragment validation rethrows only wrapper errors named HierarchyRequestError.
  return !!error && (error as { name?: unknown }).name === "HierarchyRequestError";
}

function fragmentDocumentChildCounts(fragment: NodeBase, op: string) {
  let elements = 0;
  let doctypes = 0;
  try {
    for (const child of fragment.childNodes) {
      const nodeType = child && child.nodeType;
      if (nodeType === TEXT_NODE || nodeType === CDATA_SECTION_NODE) {
        throw new DOMException(
          op + ": Document cannot have a Text node child",
          "HierarchyRequestError",
        );
      }
      if (nodeType === ELEMENT_NODE) elements++;
      else if (nodeType === DOCTYPE_NODE) doctypes++;
    }
  } catch (error) {
    if (isHierarchyRequestError(error)) throw error;
  }
  return { elements, doctypes };
}

function assertDocumentInsertAllowed(
  doc: TreeParent,
  nodes: readonly unknown[],
  op: string,
  _atFront: boolean,
  ignoreExisting?: boolean,
): void {
  let existingElements = 0;
  let existingDoctypes = 0;
  if (!ignoreExisting) {
    for (const c of doc.childNodes) {
      const nt = c && c.nodeType;
      if (nt === ELEMENT_NODE) existingElements++;
      else if (nt === DOCTYPE_NODE) existingDoctypes++;
    }
  }
  let incomingElements = 0;
  let incomingDoctypes = 0;
  for (const n of nodes) {
    if (!isNodeLike(n)) {
      throw new DOMException(
        op + ": Document cannot have a Text node child",
        "HierarchyRequestError",
      );
    }
    const nt = n.nodeType;
    if (nt === TEXT_NODE || nt === CDATA_SECTION_NODE) {
      throw new DOMException(
        op + ": Document cannot have a Text node child",
        "HierarchyRequestError",
      );
    }
    if (nt === DOCUMENT_FRAGMENT_NODE) {
      const counts = fragmentDocumentChildCounts(n, op);
      incomingElements += counts.elements;
      incomingDoctypes += counts.doctypes;
      continue;
    }
    if (nt === ELEMENT_NODE) incomingElements++;
    else if (nt === DOCTYPE_NODE) incomingDoctypes++;
  }
  if (existingElements + incomingElements > 1) {
    throw new DOMException(
      op + ": Document can only have one Element child",
      "HierarchyRequestError",
    );
  }
  if (existingDoctypes + incomingDoctypes > 1) {
    throw new DOMException(
      op + ": Document can only have one DocumentType child",
      "HierarchyRequestError",
    );
  }
  if (!ignoreExisting) {
    if (!_atFront && incomingDoctypes > 0 && existingElements > 0) {
      throw new DOMException(
        op + ": Document doctype must precede element",
        "HierarchyRequestError",
      );
    }
    if (_atFront && incomingElements > 0 && existingDoctypes > 0) {
      throw new DOMException(
        op + ": Document doctype must precede element",
        "HierarchyRequestError",
      );
    }
  }
}

function assertDoctypeOnlyInDocument(
  parent: TreeParent,
  child: TreeArg | null | undefined,
  op: string,
): void {
  if (!child) return;
  let nt;
  try {
    nt = child.nodeType;
  } catch {
    return;
  }
  if (nt !== DOCTYPE_NODE) return;
  let pType;
  try {
    pType = parent.nodeType;
  } catch {
    return;
  }
  const parentId = treeId(parent);
  const isHostStandIn = typeof parentId === "number" && hostIdToDoc.has(parentId);
  if (pType !== DOCUMENT_NODE && !isHostStandIn) {
    throw new DOMException(
      op + ": doctype must be inserted into a document",
      "HierarchyRequestError",
    );
  }
}

function assertNotTextIntoDocument(
  parent: TreeParent,
  child: TreeArg | null | undefined,
  op: string,
): void {
  if (!child) return;
  let pType;
  try {
    pType = parent.nodeType;
  } catch {
    return;
  }
  const parentId = treeId(parent);
  const isHostStandIn = typeof parentId === "number" && hostIdToDoc.has(parentId);
  const parentIsDoc = pType === DOCUMENT_NODE || isHostStandIn;
  if (!parentIsDoc) return;
  let cType;
  try {
    cType = child.nodeType;
  } catch {
    return;
  }
  if (cType === TEXT_NODE) {
    throw new DOMException(
      op + ": cannot insert a Text node directly under a document",
      "HierarchyRequestError",
    );
  }
}

function assertNotAncestor(parent: TreeParent, node: TreeArg | null | undefined, op: string): void {
  if (!node) return;
  // One call rules it out for page nodes, however deep they are. A template's content or a shadow
  // root hides a step up from what it holds, so with one of those the walk has to look.
  const [parentId, id] = [treeId(parent), treeId(node)];
  const isPagePair = nodeHandle(parent) === dom && nodeHandle(node) === dom;
  if (isPagePair && templateOfContent.size === 0 && isNodeId(parentId) && isNodeId(id)) {
    if (shadowRootModes.size === 0) {
      if (!dom.isInclusiveAncestor(id, parentId)) return;
    } else {
      let curId = parentId;
      for (;;) {
        if (dom.isInclusiveAncestor(id, curId)) {
          throw new DOMException(
            op + ": new child is an inclusive ancestor of parent",
            "HierarchyRequestError",
          );
        }
        const rootId = dom.shadowHostId(curId) >= 0 ? curId : dom.containingShadowRootId(curId);
        const hostId = rootId < 0 ? -1 : dom.shadowHostId(rootId);
        if (hostId < 0) return;
        curId = hostId;
      }
    }
  }
  let cur: TreeParent | null = parent;
  while (cur) {
    if (sameNode(cur, node)) {
      throw new DOMException(
        op + ": new child is an inclusive ancestor of parent",
        "HierarchyRequestError",
      );
    }
    cur = cur.parentNode ?? contentHost(cur);
  }
}

// A template's content has no parent, yet inserting the template or one of its ancestors there
// would put the template inside itself; the host-including ancestor walk steps to the template.
// A shadow root steps to its host the same way, for open and closed roots alike.
function contentHost(node: TreeParent): TreeParent | null {
  const id = treeId(node);
  if (typeof id !== "number") return null;
  const handle = nodeHandle(node);
  const hostId = handle.shadowHostId(id);
  if (hostId >= 0) return handle === dom ? nodeFor(hostId) : null;
  if (handle !== dom) return null;
  const template = templateOfContent.get(id);
  return template === undefined ? null : nodeFor(template);
}

// The fragment's children take the place of `oldChild`, under one mutation record.
// https://dom.spec.whatwg.org/#concept-node-replace
function replaceChildWithFragment(parent: NodeBase, fragment: NodeBase, oldChild: NodeBase): void {
  const added = Array.from(fragment.childNodes);
  const previous = oldChild.previousSibling;
  const next = oldChild.nextSibling;
  // insertBefore makes this check too, but by then the old child is gone.
  // A replacement that fails must leave the tree as it was.
  for (const child of added) assertNotTextIntoDocument(parent, child, "replaceChild");
  suppressChildListMutations(parent, () => {
    parent.removeChild(oldChild);
    parent.insertBefore(fragment, next);
  });
  recordChildListMutation(parent, added, [oldChild], previous, next);
}

const LEAF_PARENT_TYPES = new Set<number>([
  TEXT_NODE,
  CDATA_SECTION_NODE,
  PROCESSING_INSTRUCTION_NODE,
  COMMENT_NODE,
  DOCTYPE_NODE,
]);

function safeReferenceId(parentId: number, referenceId: number): number {
  if (referenceId < 0) return -1;
  try {
    return dom.parentId(referenceId) === parentId ? referenceId : -1;
  } catch {
    return -1;
  }
}

function assertCanHaveChildren(
  self: {
    nodeType?: number;
    nodeName?: string;
    _info?: { nodeType?: number; nodeName?: string } | null;
  },
  op: string,
): void {
  let t;
  try {
    t = self.nodeType;
  } catch {
    t = undefined;
  }
  if (typeof t !== "number") t = self._info && self._info.nodeType;
  if (typeof t === "number" && LEAF_PARENT_TYPES.has(t)) {
    const name = self.nodeName || (self._info && self._info.nodeName) || "leaf";
    throw new DOMException(
      op + ": " + name + " nodes cannot have children",
      "HierarchyRequestError",
    );
  }
}
function isTemplateElement(id: unknown): boolean {
  if (typeof id !== "number" || id < 0) return false;
  let info;
  const cached = liveWrapper(id);
  if (cached) info = cached._info;
  else {
    try {
      info = dom.nodeInfo(id);
    } catch {
      return false;
    }
  }
  if (!info || info.nodeType !== ELEMENT_NODE) return false;
  const tag = info.nodeName;
  if (tag !== "TEMPLATE" && tag !== "template") return false;
  const ns = elemNs.get(id);
  if (ns && ns.ns && ns.ns !== HTML_NS) return false;
  return true;
}

const TEMPLATE_CONTENT_FRAGMENT_TAG = "#document-fragment";

function attachEmptyTemplateContent(templateId: number): DocumentFragmentImpl {
  const existing = templateContentFragment.get(templateId);
  if (existing) return existing;
  // The backing tag lets Rust keep template contents inert, unlike other detached elements.
  const fragId = dom.createElement(TEMPLATE_CONTENT_FRAGMENT_TAG);
  fragmentIds.add(fragId);
  dom.setTemplateContents(templateId, fragId);
  const frag = nodeFor(fragId) as DocumentFragmentImpl;
  templateContentFragment.set(templateId, frag);
  templateOfContent.set(fragId, templateId);
  return frag;
}

function ensureTemplateContent(templateId: number): DocumentFragmentImpl {
  const existing = templateContentFragment.get(templateId);
  if (existing) return existing;
  const frag = attachEmptyTemplateContent(templateId);
  const fragId = frag._id;
  let kids: number[];
  try {
    kids = Array.from(dom.childIds(templateId));
  } catch {
    kids = [];
  }
  for (const kidId of kids) {
    try {
      dom.removeNode(kidId);
    } catch {}
    try {
      dom.appendChildNode(fragId, kidId);
    } catch {}
  }
  if (kids.length > 0) {
    bumpMutationSeq();
  }
  return frag;
}

// HTML §4.12.3: deep-cloning a template clones its current template contents, even after
// .content moved them out of wave-dom into templateContentFragment.
function copyTemplateContentsToClone(
  sourceId: number,
  cloneId: number,
  hasChildren: boolean,
): void {
  const srcFrag = templateContentFragment.get(sourceId);
  if (srcFrag) {
    const dstFrag = attachEmptyTemplateContent(cloneId);
    const kids = Array.from(srcFrag.childNodes);
    for (let i = 0; i < kids.length; i++) {
      const child = kids[i];
      if (child) dstFrag.appendChild(cloneWrapper(child, true));
    }
  }
  if (!hasChildren) return;
  const srcChildren = dom.childIds(sourceId);
  const cloneChildren = dom.childIds(cloneId);
  const n = Math.min(srcChildren.length, cloneChildren.length);
  for (let i = 0; i < n; i++) {
    copyTemplateContentsToClone(srcChildren[i], cloneChildren[i], true);
  }
}

// The parser leaves a template's content under the element until the first .content read moves
// it out; do that first, so a node inserted into the element stays the element's own child.
function settleTemplateContent(parent: NodeBase): void {
  const info = parent._info;
  if (!info || info.nodeType !== ELEMENT_NODE) return;
  if (info.nodeName !== "TEMPLATE" && info.nodeName !== "template") return;
  if (templateContentFragment.has(parent._id) || !isTemplateElement(parent._id)) return;
  ensureTemplateContent(parent._id);
}
// On the prototypes of parsed nodes, whose ids another page node can have, so they are their own
// keys. A node that moves into the page gets another prototype, and its id counts again.
export const KEYED_BY_OBJECT: unique symbol = Symbol("keyedByObject");

function eventTargetKey(target: KsEventTarget): number | string | KsEventTarget {
  if ((target as unknown) === windowObj || (target as unknown) === windowProxy) {
    return WINDOW_KEY;
  }
  const id = target._id;
  return typeof id === "number" && !target[KEYED_BY_OBJECT] ? id : target;
}
class KsEventTarget implements Idl.EventTarget {
  declare _id?: number;
  declare readonly [KEYED_BY_OBJECT]?: true;
  addEventListener(
    type: string,
    listener: Idl.EventListener | null,
    options?: Idl.AddEventListenerOptions | boolean,
  ): void {
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to execute 'addEventListener' on 'EventTarget': 2 arguments required, but only " +
          arguments.length +
          " present.",
      );
    }
    addListener(eventTargetKey(this), type, listener, options);
  }
  removeEventListener(
    type: string,
    listener: Idl.EventListener | null,
    options?: Idl.EventListenerOptions | boolean,
  ): void {
    if (arguments.length < 2) {
      throw new TypeError(
        "Failed to execute 'removeEventListener' on 'EventTarget': 2 arguments required, but only " +
          arguments.length +
          " present.",
      );
    }
    removeListener(eventTargetKey(this), type, listener, options);
  }
  dispatchEvent(event: Idl.Event): boolean {
    return dispatchOnKey(() => eventTargetKey(this), event);
  }
}

let eventTargetReceiverFallback = false;

// Like Chrome's EventTarget bindings, a null or undefined receiver means the current window.
export function installEventTargetReceiverFallback(): void {
  if (eventTargetReceiverFallback) return;
  eventTargetReceiverFallback = true;
  const proto = KsEventTarget.prototype;
  for (const name of ["addEventListener", "removeEventListener", "dispatchEvent"] as const) {
    const desc = Object.getOwnPropertyDescriptor(proto, name);
    if (!desc || typeof desc.value !== "function") continue;
    const original = desc.value;
    const wrapped = function (this: unknown) {
      const receiver = this == null ? (windowProxy ?? windowObj ?? this) : this;
      // eslint-disable-next-line prefer-rest-params
      return Reflect.apply(original, receiver, arguments);
    };
    Object.defineProperty(wrapped, "name", { value: name, configurable: true });
    Object.defineProperty(wrapped, "length", { value: original.length, configurable: true });
    markBrandWrapped(wrapped);
    Object.defineProperty(proto, name, { ...desc, value: wrapped });
  }
}

function parentChildArray(node: NodeBase): ArrayLike<NodeBase> | null {
  const parent = node.parentNode;
  return parent ? childArray(parent) : null;
}
function indexById(kids: ArrayLike<NodeBase>, id: number): number {
  for (let i = 0; i < kids.length; i++) {
    const c = kids[i];
    if (c && c._id === id) return i;
  }
  return -1;
}

// What a wrapper knows about its node: nodeInfo's snapshot, or the literal
// a synthetic node (doctype, processing instruction) builds by hand.
export type WrapperInfo = Pick<KsNodeInfo, "nodeType" | "nodeName" | "localName" | "nodeValue"> &
  Partial<KsNodeInfo>;

class NodeBase extends KsEventTarget implements Idl.Node {
  // Installed on the prototype below the class.
  declare baseURI: string;
  _id: number;
  declare _info: WrapperInfo;
  // Typed for NodeBase receivers, which always carry _info. `?.` because a
  // ParsedElement receiver borrows these getters without one, and reads
  // undefined, outside what TypeScript sees as `this`.
  get data(): string {
    return this._info?.nodeValue;
  }
  set data(_v: unknown) {}
  _attrFlat?(): string[];
  _serializeForAppend?(): string;
  get innerHTML(): string | undefined {
    return undefined;
  }
  set innerHTML(_v: unknown) {}
  declare isSameNode: (other: Idl.Node | null) => boolean;
  declare isEqualNode: (other: Idl.Node | null) => boolean;
  declare getRootNode: (options?: Idl.GetRootNodeOptions) => NodeBase | DetachedDocument;
  declare compareDocumentPosition: (other: Idl.Node) => number;
  declare lookupNamespaceURI: (prefix: string | null) => string | null;
  declare lookupPrefix: (ns: string | null) => string | null;
  declare isDefaultNamespace: (ns: string | null) => boolean;
  constructor(nodeId: number, info?: WrapperInfo) {
    super();
    this._id = nodeId;
    if (info !== undefined) this._info = info;
  }
  static [Symbol.hasInstance](v: unknown): boolean {
    if (v == null) return false;
    if (typeof v !== "object" && typeof v !== "function") return false;
    if (NodeBase.prototype.isPrototypeOf(v)) return true;
    return typeof Reflect.get(v, "nodeType") === "number";
  }
  // A document's clone is a DetachedDocument (DocumentImpl.cloneNode).
  cloneNode(deep?: boolean): NodeBase | DetachedDocument | null {
    if (this._id < 0) return null;
    if (this.nodeType === PROCESSING_INSTRUCTION_NODE) {
      // createProcessingInstruction stamps target, a string, on the wrapper.
      const stamped: unknown = Reflect.get(this, "target");
      const tgt = stamped ? String(stamped) : this.nodeName || "";
      return liveDocument().createProcessingInstruction(tgt, this.data ?? "");
    }
    let cloneNode;
    if (deep === true) {
      return cloneSubtreeNode(this, false);
    } else {
      const nt = this._info && this._info.nodeType;
      if (nt === TEXT_NODE) {
        return createTextNodeInternal(this.data ?? this._info.nodeValue ?? "");
      }
      if (nt === COMMENT_NODE) {
        return liveDocument().createComment(this.data ?? "");
      }
      if (nt === PROCESSING_INSTRUCTION_NODE) {
        // createProcessingInstruction stamps target, a string, on the wrapper.
        const stamped: unknown = Reflect.get(this, "target");
        const tgt = stamped ? String(stamped) : this.nodeName || "";
        return liveDocument().createProcessingInstruction(tgt, this.data ?? "");
      }
      if (nt === ELEMENT_NODE) {
        const nsEntry = elemNs.get(this._id);
        const isXmlOwned = xmlOwned.has(this._id);
        let clone: Element;
        if (nsEntry && nsEntry.viaNS !== false) {
          clone = createElementNSInternal(nsEntry.ns, nsEntry.qname);
        } else if (nsEntry && (nsEntry.ns !== HTML_NS || isXmlOwned)) {
          // An XML document's createElement stores the original case in
          // elemNs while wasm has already lowercased the name, so rebuild
          // from qname instead of this._info.localName.
          const id = dom.createElementNS(nsEntry.ns ?? "", nsEntry.qname);
          elemNs.set(id, { qname: nsEntry.qname, ns: nsEntry.ns, viaNS: false });
          clone = mintedNode(id, ELEMENT_NODE);
        } else {
          const tag = this._info.localName || this._info.nodeName || "div";
          clone = createElementInternal(tag);
        }
        if (isXmlOwned) {
          xmlOwned.add(clone._id);
          fastpathMarkSpecial(clone._id);
        }
        const ownerIsHtml = elementOwnerIsHtml.get(this._id);
        if (ownerIsHtml !== undefined) elementOwnerIsHtml.set(clone._id, ownerIsHtml);
        const attrs = this._attrFlat ? this._attrFlat() : [];
        for (let i = 0; i < attrs.length - 1; i += 2) {
          try {
            clone.setAttribute(attrs[i], attrs[i + 1]);
          } catch {}
        }
        upgradeCopied(this, clone);
        cloneNode = clone;
      } else {
        const id = dom.deepCloneNode(this._id);
        if (id === 0) return null;
        cloneNode = nodeFor(id);
      }
    }
    // Both steps return at once for a null clone.
    if (cloneNode) {
      try {
        runCloneSteps(this, cloneNode);
      } catch {}
    }
    return cloneNode;
  }
  get nodeType() {
    if (this._info) return this._info.nodeType;
    const own = Object.getOwnPropertyDescriptor(this, "nodeType");
    return own && "value" in own ? own.value : 0;
  }
  get nodeName() {
    if (this._info) return this._info.nodeName;
    const own = Object.getOwnPropertyDescriptor(this, "nodeName");
    return own && "value" in own ? own.value : "";
  }
  get nodeValue(): string | null {
    return null;
  }
  set nodeValue(_v: string | null) {}
  get textContent(): string | null {
    if (this._id < 0) return this._info.nodeValue || "";
    if (stampedPiIds.size === 0) return dom.textContent(this._id);
    return collectTextContent(this._id);
  }
  set textContent(value: string | null) {
    if (this._id < 0) {
      const text = String(value ?? "");
      if (this._info) this._info.nodeValue = text;
      return;
    }
    if (tryClearChildren(this, false)) {
      const text = String(value ?? "");
      if (text.length > 0) {
        const addedId = dom.createTextNode(text);
        dom.appendChildNode(this._id, addedId);
      }
      maybeScheduleSlotchange(this._id);
      bumpMutationSeq("text");
      ksInternals.documentChildrenReplaced?.(this);
      return;
    }
    settleTemplateContent(this);
    queueDisconnectedChildren(this);
    const text = String(value ?? "");
    const existing: NodeBase[] = [];
    const removedIds: number[] = [];
    // Children a drop did not free: only these still exist in wasm to lose a name.
    const keptIds: number[] = [];
    const rawIds = Array.from(dom.childIds(this._id));
    const observed = hasChildListObserver(this._id);
    const transientlyObserved = hasSubtreeObserver(this._id);
    for (const cid of rawIds) {
      removedIds.push(cid);
      // Preserve wrapped removed nodes when an observer needs them in the childList record.
      if (!observed && dropUnwrappedSubtree(cid)) continue;
      keptIds.push(cid);
      if (transientlyObserved) registerTransientObservers(cid);
      const c = observed || hasNodeIterators() ? nodeFor(cid) : null;
      if (c) {
        existing.push(c);
        runIteratorPreRemove(c);
      }
      dom.removeNode(cid);
    }
    if (observed) {
      for (const c of Array.from(this.childNodes)) {
        if (typeof c._id === "number" && c._id < 0) existing.push(c);
      }
    }
    let added: NodeBase[] = [];
    let addedId = -1;
    if (text.length > 0) {
      addedId = dom.createTextNode(text);
      dom.appendChildNode(this._id, addedId);
      if (observed) {
        const t = nodeFor(addedId);
        if (t) added = [t];
      }
    }
    bumpMutationSeq("text");
    // A dropped child's names went with the drop; only the kept children are left to read.
    for (const cid of keptIds) syncNamedGlobals(cid);
    if (ksInternals.cdpDomActive) {
      for (const cid of removedIds) {
        recordCdpMutation({
          kind: "childNodeRemoved",
          parentNodeId: this._id,
          nodeId: cid,
        });
      }
      if (addedId >= 0) {
        recordCdpMutation({
          kind: "childNodeInserted",
          parentNodeId: this._id,
          previousNodeId: 0,
          nodeId: addedId,
        });
      }
    }
    if (observed && (existing.length > 0 || added.length > 0)) {
      recordChildListMutation(this, added, existing, null, null);
    }
    ksInternals.documentChildrenReplaced?.(this);
  }
  get childNodes(): NodeListCls<NodeBase> {
    return ownChildNodes(this);
  }
  get firstChild(): NodeBase | null {
    if (this == null) return null;
    return edgeChild(this, "first");
  }
  get lastChild(): NodeBase | null {
    return edgeChild(this, "last");
  }
  hasChildNodes() {
    return edgeChild(this, "first") !== null;
  }
  contains(other: Idl.Node | null): boolean {
    if (other == null) return false;
    if (other === this) return true;
    const sp = syntheticParent.get(other);
    if (sp === (this as object)) return true;
    const otherId: unknown = Reflect.get(Object(other), "_id");
    if (typeof otherId !== "number" || nodeHandle(other) !== dom) return false;
    let cur = otherId;
    for (;;) {
      if (cur === this._id) return true;
      let p;
      try {
        p = dom.parentId(cur);
      } catch {
        return false;
      }
      if (p < 0 || p === cur) return false;
      cur = p;
    }
  }
  normalize() {
    const visit = (parent: NodeBase | null) => {
      if (!parent) return;
      const children: (NodeBase | null)[] = Array.from(parent.childNodes);
      for (let i = 0; i < children.length; i++) {
        const c = children[i];
        if (!c) continue;
        const t = c.nodeType;
        if (t === TEXT_NODE) {
          if (c.data.length === 0) {
            try {
              parent.removeChild(c);
            } catch {}
            children[i] = null;
            continue;
          }
          let merged = c.data;
          let j = i + 1;
          while (j < children.length) {
            const nx = children[j];
            if (!nx) break;
            const nt = nx.nodeType;
            if (nt !== TEXT_NODE) break;
            merged += nx.data;
            try {
              parent.removeChild(nx);
            } catch {}
            children[j] = null;
            j++;
          }
          if (merged !== c.data) c.data = merged;
          i = j - 1;
        } else if (t === ELEMENT_NODE) {
          visit(c);
        }
      }
    };
    visit(this);
  }

  get parentNode(): NodeBase | DetachedDocument | null {
    const id = this._id;
    if (typeof id !== "number" || id < 0) return null;
    const curSeq = ksState().childSeq | 0;
    let p = readCachedParentId(id, curSeq);
    if (p === -2) {
      try {
        p = dom.parentId(id);
      } catch {
        return null;
      }
      cacheParentId(id, p, curSeq);
    }
    if (p < 0) return null;
    const hostDoc = hostIdToDoc.get(p);
    if (hostDoc) return hostDoc;
    return liveWrapper(p) ?? nodeFor(p);
  }
  get parentElement(): Element | null {
    const p = this.parentNode;
    return isElementNode(p) ? p : null;
  }
  get nextSibling(): NodeBase | null {
    if (this == null) return null;
    return adjacentSibling(this, "next");
  }
  get previousSibling(): NodeBase | null {
    return adjacentSibling(this, "previous");
  }
  // A child with nodeType ELEMENT_NODE is an Element wrapper.
  get nextElementSibling(): Element | null {
    if (this._id >= 0) {
      const sid = dom.adjacentElementSiblingId(this._id, true);
      return sid >= 0 ? elementFor(sid) : null;
    }
    const kids = parentChildArray(this);
    if (!kids) return null;
    let i = indexById(kids, this._id);
    if (i < 0) return null;
    for (i = i + 1; i < kids.length; i++) {
      const kid = kids[i];
      if (isElementNode(kid)) return kid;
    }
    return null;
  }
  get previousElementSibling(): Element | null {
    if (this._id >= 0) {
      const sid = dom.adjacentElementSiblingId(this._id, false);
      return sid >= 0 ? elementFor(sid) : null;
    }
    const kids = parentChildArray(this);
    if (!kids) return null;
    let i = indexById(kids, this._id);
    if (i < 0) return null;
    for (i = i - 1; i >= 0; i--) {
      const kid = kids[i];
      if (isElementNode(kid)) return kid;
    }
    return null;
  }
  get ownerDocument(): NodeOwnerDocument | null {
    // An Attr's document is its element's, so adopting or inserting the element moves both.
    const self: unknown = this;
    if (AttrCls !== undefined && self instanceof AttrCls && self._ownerElement) {
      return self._ownerElement.ownerDocument;
    }
    // A form read from behind its proxy finds the owner its page-facing proxy holds.
    const owner = nodeOwnerDoc.get(this) ?? nodeOwnerDoc.get(formPageProxy(this));
    return owner ?? hostDocument(this) ?? liveWindow().document;
  }
  appendChild<T extends NodeBase>(child: T): T {
    maybeScheduleSlotchange(this._id);
    if (!child) throw notSupported("appendChild: null/undefined child");
    if (tryFastInsert(this, child, null)) return child;
    settleTemplateContent(this);
    assertCanHaveChildren(this, "appendChild");
    assertNotDocumentChild(child, "appendChild");
    assertNotAttrChild(child, "appendChild");
    assertDoctypeOnlyInDocument(this, child, "appendChild");
    assertNotTextIntoDocument(this, child, "appendChild");
    assertOneElementChild(this, child, "appendChild");
    assertNotAncestor(this, child, "appendChild");
    let childNT;
    try {
      childNT = child.nodeType;
    } catch {
      childNT = null;
    }
    if (childNT === DOCUMENT_FRAGMENT_NODE && typeof child._id === "number" && child._id >= 0) {
      insertFragment(this, child, null, "appendChild");
      return child;
    }
    if (typeof child._id === "number" && child._id >= 0) {
      adoptForInsertion(this, child);
      const isReported = reportsSiblings();
      const prevSiblingForAdd = isReported ? this.lastChild : null;
      let oldParent: NodeBase | null = null;
      let oldPrevSibling: NodeBase | null = null;
      let oldNextSibling: NodeBase | null = null;
      try {
        const opId = dom.parentId(child._id);
        if (opId >= 0) oldParent = opId === this._id ? this : nodeFor(opId);
        if (oldParent && isReported) {
          oldPrevSibling = child.previousSibling;
          oldNextSibling = child.nextSibling;
        }
      } catch {}
      const intraParent = oldParent === this;
      // Only live ranges read these indexes, and to find one the siblings are counted from the
      // first child on.
      const oldIndex = oldParent && hasLiveRanges() ? nodeIndexOf(child) : -1;
      if (oldParent && oldIndex >= 0) {
        rangeBeforeRemove(oldParent, oldIndex, child);
      }
      dom.appendChildNode(this._id, child._id);
      bumpMutationSeq(undefined, true);
      if (
        ksInternals.cdpDomActive &&
        oldParent &&
        !intraParent &&
        typeof oldParent._id === "number" &&
        oldParent._id >= 0
      ) {
        recordCdpMutation({
          kind: "childNodeRemoved",
          parentNodeId: oldParent._id,
          nodeId: child._id,
        });
      }
      if (ksInternals.cdpDomActive) {
        recordCdpMutation({
          kind: "childNodeInserted",
          parentNodeId: this._id,
          previousNodeId: prevSiblingForAdd ? prevSiblingForAdd._id : 0,
          nodeId: child._id,
        });
      }
      // Queue removal before addition, even when an intra-parent move targets the same observer.
      if (hasAnyChildListObserver()) {
        if (oldParent) {
          recordChildListMutation(oldParent, [], [child], oldPrevSibling, oldNextSibling);
        }
        recordChildListMutation(this, [child], [], prevSiblingForAdd, null);
      }
      notifyInserted(child, oldParent !== null);
      if (oldParent && !intraParent) ksInternals.documentRootChildrenChanged?.(oldParent, child);
      ksInternals.documentRootChildrenChanged?.(this);
      return child;
    }
    if (typeof child._serializeForAppend === "function") {
      const html = child._serializeForAppend();
      recordOp({ kind: "appendChildHtml", parent: this._id, html });
      return child;
    }
    throw notSupported("appendChild: unsupported child node");
  }
  insertBefore(newChild: NodeBase, refChild: NodeBase | null) {
    maybeScheduleSlotchange(this._id);
    settleTemplateContent(this);
    if (arguments.length < 2) {
      throw new TypeError(
        "insertBefore: 2 arguments required, but only " + arguments.length + " present",
      );
    }
    if (refChild != null && (typeof refChild !== "object" || typeof refChild._id !== "number")) {
      throw new TypeError("insertBefore: second argument is not a Node");
    }
    if (!newChild) {
      throw new TypeError("insertBefore: first argument is not a Node");
    }
    if (tryFastInsert(this, newChild, refChild)) return newChild;
    assertCanHaveChildren(this, "insertBefore");
    assertNotAncestor(this, newChild, "insertBefore");
    if (refChild && refChild._id >= 0 && !isChildOf(refChild, this)) {
      throw new DOMException(
        "insertBefore: reference child is not a child of parent",
        "NotFoundError",
      );
    }
    assertNotDocumentChild(newChild, "insertBefore");
    assertNotAttrChild(newChild, "insertBefore");
    assertDoctypeOnlyInDocument(this, newChild, "insertBefore");
    assertNotTextIntoDocument(this, newChild, "insertBefore");
    assertOneElementChild(this, newChild, "insertBefore");
    let newChildNT;
    try {
      newChildNT = newChild.nodeType;
    } catch {
      newChildNT = null;
    }
    if (
      newChildNT === DOCUMENT_FRAGMENT_NODE &&
      typeof newChild._id === "number" &&
      newChild._id >= 0
    ) {
      insertFragment(this, newChild, refChild ?? null, "insertBefore");
      return newChild;
    }
    if (typeof newChild._id !== "number" || newChild._id < 0) {
      if (typeof newChild._serializeForAppend === "function") {
        if (refChild == null) {
          const html = newChild._serializeForAppend();
          recordOp({ kind: "appendChildHtml", parent: this._id, html });
          return newChild;
        }
        throw notSupported("insertBefore: SyntheticElement requires null ref");
      }
      throw notSupported("insertBefore: unsupported new child");
    }
    adoptForInsertion(this, newChild);
    const newId = newChild._id;
    if (refChild === newChild) {
      const next = newChild.nextSibling;
      if (next) refChild = next;
      else refChild = null;
    }
    const refId =
      refChild && typeof refChild._id === "number" && refChild._id >= 0 ? refChild._id : 0;
    const isReported = reportsSiblings();
    let prevSiblingForAdd: NodeBase | null = null;
    if (isReported) prevSiblingForAdd = refChild ? refChild.previousSibling : this.lastChild;
    const nextSiblingForAdd = refChild || null;
    let oldParent: NodeBase | null = null;
    let oldPrevSibling: NodeBase | null = null;
    let oldNextSibling: NodeBase | null = null;
    try {
      const opId = dom.parentId(newId);
      if (opId >= 0) oldParent = opId === this._id ? this : nodeFor(opId);
      if (oldParent && isReported) {
        oldPrevSibling = newChild.previousSibling;
        oldNextSibling = newChild.nextSibling;
      }
    } catch {}
    const intraParent = oldParent === this;
    // Only live ranges read these indexes, and to find one the siblings are counted from the
    // first child on. An append moves no range: no offset is past the last child.
    const tracksRanges = hasLiveRanges();
    const insertBeforeOldIndex = oldParent && tracksRanges ? nodeIndexOf(newChild) : -1;
    const refIndex = refChild && tracksRanges ? nodeIndexOf(refChild) : -1;
    if (oldParent && insertBeforeOldIndex >= 0) {
      rangeBeforeRemove(oldParent, insertBeforeOldIndex, newChild);
    }
    dom.insertBeforeNode(this._id, newId, refId);
    bumpMutationSeq(undefined, true);
    if (refIndex >= 0) {
      let landedIdx = refIndex;
      if (intraParent && insertBeforeOldIndex >= 0 && insertBeforeOldIndex < refIndex) {
        landedIdx = refIndex - 1;
      }
      rangeAfterInsert(this, landedIdx, 1);
    }
    if (
      ksInternals.cdpDomActive &&
      oldParent &&
      !intraParent &&
      typeof oldParent._id === "number" &&
      oldParent._id >= 0
    ) {
      recordCdpMutation({
        kind: "childNodeRemoved",
        parentNodeId: oldParent._id,
        nodeId: newId,
      });
    }
    if (ksInternals.cdpDomActive) {
      recordCdpMutation({
        kind: "childNodeInserted",
        parentNodeId: this._id,
        previousNodeId: prevSiblingForAdd ? prevSiblingForAdd._id : 0,
        nodeId: newId,
      });
    }
    if (hasAnyChildListObserver()) {
      if (oldParent) {
        recordChildListMutation(oldParent, [], [newChild], oldPrevSibling, oldNextSibling);
      }
      recordChildListMutation(this, [newChild], [], prevSiblingForAdd, nextSiblingForAdd);
    }
    notifyInserted(newChild, oldParent !== null);
    if (oldParent && oldParent !== this) {
      ksInternals.documentRootChildrenChanged?.(oldParent, newChild);
    }
    ksInternals.documentRootChildrenChanged?.(this);
    return newChild;
  }
  removeChild<T extends NodeBase>(child: T): T {
    maybeScheduleSlotchange(this._id);
    if (child == null || (typeof child !== "object" && typeof child !== "function")) {
      throw new TypeError("removeChild: argument must be a Node");
    }
    if (typeof child.nodeType !== "number" && typeof child._id !== "number") {
      throw new TypeError("removeChild: argument must be a Node");
    }
    if (typeof child._id !== "number" || child._id < 0) {
      throw new DOMException("removeChild: child is not a child of parent", "NotFoundError");
    }
    const parentId = this._id;
    const childId = child._id;
    const childNT = child.nodeType;
    if (
      parentId >= 0 &&
      !hasNodeIterators() &&
      !ksInternals.queueDisconnected &&
      !hasLiveRanges() &&
      nodeHandle(this) === dom &&
      nodeHandle(child) === dom
    ) {
      if (
        !hasAnyChildListObserver() ||
        (!hasSubtreeChildListObserver() && !hasDirectChildListObserver(parentId))
      ) {
        const result = dom.removeChildNode(
          parentId,
          childId,
          childNT === ELEMENT_NODE,
          hasDemotedRoots(),
        );
        if (result >= 0) {
          afterRemoveNode(childId, (result & INSERT_FLAG_IN_DETACHED_PARENT) !== 0);
          bumpMutationSeq(undefined, true);
          if (ksInternals.cdpDomActive) {
            recordCdpMutation({
              kind: "childNodeRemoved",
              parentNodeId: parentId,
              nodeId: childId,
            });
          }
          if (result & HAS_NAMES) syncNamedGlobals(childId);
          ksInternals.documentRootChildrenChanged?.(this, child);
          return child;
        }
      } else if (
        this.nodeType === ELEMENT_NODE &&
        hostIdToDoc.size === 0 &&
        !ksInternals.cdpDomActive &&
        !hasTransientObservers()
      ) {
        const matched = matchChildListObservers(parentId);
        let removedPrev: NodeBase | null = null;
        let removedNext: NodeBase | null = null;
        if (matched !== null) {
          removedPrev = wrapperFrom(dom.adjacentSiblingId(childId, false), false);
          removedNext = wrapperFrom(dom.adjacentSiblingId(childId, true), true);
        }
        const result = dom.removeChildNode(
          parentId,
          childId,
          childNT === ELEMENT_NODE,
          hasDemotedRoots(),
        );
        if (result >= 0) {
          afterRemoveNode(childId, (result & INSERT_FLAG_IN_DETACHED_PARENT) !== 0);
          bumpMutationSeq(undefined, true);
          if (matched !== null) {
            deliverChildListMatched(matched, this, [], [child], removedPrev, removedNext);
          }
          if (result & HAS_NAMES) syncNamedGlobals(childId);
          ksInternals.documentRootChildrenChanged?.(this, child);
          return child;
        }
      }
    }
    if (!isChildOf(child, this)) {
      throw new DOMException("removeChild: child is not a child of parent", "NotFoundError");
    }
    // Adjust iterators and ranges before detaching, while the old tree position is still available.
    runIteratorPreRemove(child);
    queueDisconnected(child);
    const isObserved = hasAnyChildListObserver();
    const removedPrev = isObserved ? child.previousSibling : null;
    const removedNext = isObserved ? child.nextSibling : null;
    const removedNodeId = child._id;
    const removedIndex = hasLiveRanges() ? nodeIndexOf(child) : -1;
    if (removedIndex >= 0) rangeBeforeRemove(this, removedIndex, child);
    const content = contentOf(child, false);
    if (content & HAS_RESOURCES) notifyIframeRemoves(child);
    dom.removeNode(child._id);
    bumpMutationSeq(undefined, true);
    if (ksInternals.cdpDomActive) {
      recordCdpMutation({
        kind: "childNodeRemoved",
        parentNodeId: this._id,
        nodeId: removedNodeId,
      });
    }
    if (isObserved) {
      recordChildListMutation(this, [], [child], removedPrev, removedNext);
    }
    if (content & HAS_NAMES) syncNamedGlobals(removedNodeId);
    ksInternals.documentRootChildrenChanged?.(this, child);
    return child;
  }
  replaceChild<T extends NodeBase>(newChild: NodeBase, oldChild: T): T {
    maybeScheduleSlotchange(this._id);
    settleTemplateContent(this);
    assertCanHaveChildren(this, "replaceChild");
    if (!newChild) {
      throw new TypeError("replaceChild: first argument is not a Node");
    }
    if (!oldChild) {
      throw new TypeError("replaceChild: second argument is not a Node");
    }
    if (tryFastReplace(this, newChild, oldChild)) return oldChild;
    assertNotAncestor(this, newChild, "replaceChild");
    if (!isChildOf(oldChild, this)) {
      throw new DOMException("replaceChild: old child is not a child of parent", "NotFoundError");
    }
    assertNotDocumentChild(newChild, "replaceChild");
    assertNotAttrChild(newChild, "replaceChild");
    assertDoctypeOnlyInDocument(this, newChild, "replaceChild");
    assertNotTextIntoDocument(this, newChild, "replaceChild");
    assertOneElementChild(this, newChild, "replaceChild", oldChild);
    if (typeof newChild._id !== "number" || newChild._id < 0) {
      throw notSupported("replaceChild: invalid new child");
    }
    if (typeof oldChild._id !== "number" || oldChild._id < 0) {
      throw notSupported("replaceChild: invalid old child");
    }
    if (newChild.nodeType === DOCUMENT_FRAGMENT_NODE) {
      replaceChildWithFragment(this, newChild, oldChild);
      return oldChild;
    }
    queueDisconnected(oldChild);
    adoptForInsertion(this, newChild);
    const isReported = reportsSiblings();
    const swapPrev = isReported ? oldChild.previousSibling : null;
    let swapNext = isReported ? oldChild.nextSibling : null;
    if (swapNext === newChild) {
      swapNext = newChild.nextSibling;
    }
    let movedFromParent: NodeBase | null = null;
    let movedFromPrev: NodeBase | null = null;
    let movedFromNext: NodeBase | null = null;
    try {
      const npid = dom.parentId(newChild._id);
      if (npid >= 0) movedFromParent = npid === this._id ? this : nodeFor(npid);
      if (movedFromParent && isReported) {
        movedFromPrev = newChild.previousSibling;
        movedFromNext = newChild.nextSibling;
      }
    } catch {}
    const replaceIntraParent = movedFromParent === this;
    const isSelfReplace = newChild === oldChild;
    const cdpPrevId = swapPrev ? swapPrev._id : 0;
    const tracksRanges = hasLiveRanges();
    const oldChildIdx = tracksRanges ? nodeIndexOf(oldChild) : -1;
    const newChildOldIdx = movedFromParent && tracksRanges ? nodeIndexOf(newChild) : -1;
    if (movedFromParent && newChildOldIdx >= 0 && !isSelfReplace) {
      rangeBeforeRemove(movedFromParent, newChildOldIdx, newChild);
    }
    if (oldChildIdx >= 0) {
      rangeBeforeRemove(this, oldChildIdx, oldChild);
    }
    if (!isSelfReplace) {
      runIteratorPreRemove(oldChild);
      notifyIframeRemoves(oldChild);
    }
    dom.replaceChildNode(newChild._id, oldChild._id);
    if (oldChildIdx >= 0) {
      let landedIdx = oldChildIdx;
      if (replaceIntraParent && newChildOldIdx >= 0 && newChildOldIdx < oldChildIdx) {
        landedIdx -= 1;
      }
      rangeAfterInsert(this, landedIdx, 1);
    }
    bumpMutationSeq(undefined, true);
    if (
      ksInternals.cdpDomActive &&
      movedFromParent &&
      !replaceIntraParent &&
      typeof movedFromParent._id === "number" &&
      movedFromParent._id >= 0
    ) {
      recordCdpMutation({
        kind: "childNodeRemoved",
        parentNodeId: movedFromParent._id,
        nodeId: newChild._id,
      });
    }
    if (ksInternals.cdpDomActive && !isSelfReplace) {
      recordCdpMutation({
        kind: "childNodeRemoved",
        parentNodeId: this._id,
        nodeId: oldChild._id,
      });
    }
    if (ksInternals.cdpDomActive) {
      recordCdpMutation({
        kind: "childNodeInserted",
        parentNodeId: this._id,
        previousNodeId: cdpPrevId,
        nodeId: newChild._id,
      });
    }
    if (hasAnyChildListObserver()) {
      if (movedFromParent) {
        recordChildListMutation(movedFromParent, [], [newChild], movedFromPrev, movedFromNext);
      }
      const swapRemoved = isSelfReplace ? [] : [oldChild];
      recordChildListMutation(this, [newChild], swapRemoved, swapPrev, swapNext);
    }
    // The inserted node takes its names; the replaced one loses them unless it is the same node,
    // which sync sees as still connected.
    syncNamedGlobals(newChild._id);
    syncNamedGlobals(oldChild._id);
    notifyConnectedCallbacks(newChild);
    if (!isSelfReplace) notifySubtreeInserts(newChild);
    if (movedFromParent && !replaceIntraParent) {
      ksInternals.documentRootChildrenChanged?.(movedFromParent, newChild);
    }
    ksInternals.documentRootChildrenChanged?.(this, isSelfReplace ? undefined : oldChild);
    return oldChild;
  }
  before(...nodes: Array<NodeBase | string>): void {
    const parent = this.parentNode;
    if (!parent) return;
    const argSet = new Set(nodes.filter(isNodeLike));
    let viablePrev = this.previousSibling;
    while (viablePrev && argSet.has(viablePrev)) {
      viablePrev = viablePrev.previousSibling;
    }
    // The conversion moves the argument nodes out of `parent`, so the anchor is
    // read from the surviving sibling afterwards.
    const node = convertNodesIntoNode(nodes);
    let anchor = viablePrev ? viablePrev.nextSibling : parent.firstChild;
    while (anchor && argSet.has(anchor)) {
      anchor = anchor.nextSibling;
    }
    if (node === anchor) anchor = anchor.nextSibling;
    if (anchor) parent.insertBefore(node, anchor);
    else parent.appendChild(node);
  }
  after(...nodes: Array<NodeBase | string>): void {
    const parent = this.parentNode;
    if (!parent) return;
    const argSet = new Set(nodes.filter(isNodeLike));
    let viableNext = this.nextSibling;
    while (viableNext && argSet.has(viableNext)) {
      viableNext = viableNext.nextSibling;
    }
    const node = convertNodesIntoNode(nodes);
    let anchor = viableNext;
    if (node === anchor) anchor = anchor.nextSibling;
    if (anchor) parent.insertBefore(node, anchor);
    else parent.appendChild(node);
  }
  replaceWith(...nodes: Array<NodeBase | string>): void {
    if (nodes.length === 1) {
      const arg = nodes[0];
      if (
        isNodeLike(arg) &&
        shadowRootModes.size === 0 &&
        !hasAnyChildListObserver() &&
        tryFastReplace(null, arg, this)
      ) {
        return;
      }
      const parent = this.parentNode;
      if (!parent) return;
      const node = isNodeLike(arg) ? arg : createTextNodeInternal(String(arg));
      parent.replaceChild(node, this);
      return;
    }
    const parent = this.parentNode;
    if (!parent) return;
    const argSet = new Set(nodes.filter(isNodeLike));
    let viableNext = this.nextSibling;
    while (viableNext && argSet.has(viableNext)) {
      viableNext = viableNext.nextSibling;
    }
    const node = convertNodesIntoNode(nodes);
    if (this.parentNode === parent) parent.replaceChild(node, this);
    else if (viableNext) parent.insertBefore(node, viableNext);
    else parent.appendChild(node);
  }
  remove(): void {
    const parent = this.parentNode;
    if (parent) parent.removeChild(this);
  }
  append(...nodes: Array<NodeBase | string>): void {
    this.appendChild(convertNodesIntoNode(nodes));
  }
  prepend(...nodes: Array<NodeBase | string>): void {
    const node = convertNodesIntoNode(nodes);
    const first = this.firstChild;
    if (first) this.insertBefore(node, first);
    else this.appendChild(node);
  }
  replaceChildren(...nodes: Array<NodeBase | string>): void {
    settleTemplateContent(this);
    const converted = nodes.map((n) => (isNodeLike(n) ? n : createTextNodeInternal(String(n))));
    // Each node counts once, at the last place it is given. A set finds an earlier one at once,
    // where an array would be searched for every node.
    const last = new Set<NodeBase>();
    for (const node of converted) {
      const children =
        node.nodeType === DOCUMENT_FRAGMENT_NODE ? Array.from(node.childNodes) : [node];
      for (const child of children) {
        last.delete(child);
        last.add(child);
      }
    }
    const prospective = Array.from(last);
    assertCanHaveChildren(this, "replaceChildren");
    const isDocument = this.nodeType === DOCUMENT_NODE || hostIdToDoc.has(this._id);
    if (isDocument) {
      assertDocumentInsertAllowed(this, prospective, "replaceChildren", false, true);
      let sawElement = false;
      for (const node of prospective) {
        if (node.nodeType === ELEMENT_NODE) sawElement = true;
        if (node.nodeType === DOCTYPE_NODE && sawElement) {
          throw new DOMException(
            "replaceChildren: Document doctype must precede element",
            "HierarchyRequestError",
          );
        }
      }
    }
    for (const node of converted) {
      assertNotAncestor(this, node, "replaceChildren");
      assertNotDocumentChild(node, "replaceChildren");
      if (!isDocument) assertDoctypeOnlyInDocument(this, node, "replaceChildren");
    }
    if (!isDocument && tryClearChildren(this, ksState().afterIframeRemove !== null)) {
      maybeScheduleSlotchange(this._id);
      bumpMutationSeq(undefined, true);
      for (const c of converted) this.appendChild(c);
      ksInternals.documentChildrenReplaced?.(this);
      return;
    }
    const isObserved = hasAnyChildListObserver();
    // Without a record to name them or a range to move, children that no script has seen can go at
    // once, and need no wrapper for that.
    if (!isDocument && !isObserved && !hasLiveRanges()) dropUnseenChildren(this);
    const existing = Array.from(this.childNodes);
    suppressChildListMutations(this, () => {
      for (const c of existing) this.removeChild(c);
      for (const c of converted) this.appendChild(c);
    });
    const added = isObserved ? Array.from(this.childNodes) : [];
    if (added.length > 0 || existing.length > 0) {
      recordChildListMutation(this, added, existing, null, null);
    }
    ksInternals.documentChildrenReplaced?.(this);
  }

  insertAdjacentElement(position: string, element: Element): Idl.Element | null {
    if (!element || typeof element._id !== "number") {
      throw notSupported("insertAdjacentElement: unsupported element");
    }
    let elNT;
    try {
      elNT = element.nodeType;
    } catch {
      elNT = null;
    }
    if (elNT !== ELEMENT_NODE) {
      throw new TypeError(
        "insertAdjacentElement: second argument must be an Element (got nodeType " + elNT + ")",
      );
    }
    const pos = typeof position === "string" ? position.toLowerCase() : "";
    const valid =
      pos === "beforebegin" || pos === "afterbegin" || pos === "beforeend" || pos === "afterend";
    if (!valid) {
      throw new DOMException(
        "insertAdjacentElement: '" + position + "' is not a valid insertAdjacent position",
        "SyntaxError",
      );
    }
    if (pos === "beforebegin") {
      const parent = this.parentNode;
      if (!parent) return null;
      parent.insertBefore(element, this);
      return element;
    }
    if (pos === "afterbegin") {
      const first = this.firstChild;
      if (first) this.insertBefore(element, first);
      else this.appendChild(element);
      return element;
    }
    if (pos === "beforeend") {
      this.appendChild(element);
      return element;
    }
    const parent = this.parentNode;
    if (!parent) return null;
    parent.insertBefore(element, this.nextSibling);
    return element;
  }
  insertAdjacentText(position: string, data: string): void {
    const pos = typeof position === "string" ? position.toLowerCase() : "";
    const valid =
      pos === "beforebegin" || pos === "afterbegin" || pos === "beforeend" || pos === "afterend";
    if (!valid) {
      throw new DOMException(
        "insertAdjacentText: '" + position + "' is not a valid insertAdjacent position",
        "SyntaxError",
      );
    }
    const text = createTextNodeInternal(String(data ?? ""));
    if (pos === "beforebegin") {
      const parent = this.parentNode;
      if (!parent) return;
      parent.insertBefore(text, this);
    } else if (pos === "afterbegin") {
      const first = this.firstChild;
      if (first) this.insertBefore(text, first);
      else this.appendChild(text);
    } else if (pos === "beforeend") {
      this.appendChild(text);
    } else {
      const parent = this.parentNode;
      if (!parent) return;
      parent.insertBefore(text, this.nextSibling);
    }
  }
  insertAdjacentHTML(position: string, html: string | Idl.TrustedHTML): void {
    const htmlText = String(html == null ? "" : html);
    withCustomElementReactions(() =>
      ksSpan("dom.insertAdjacentHTML", { html_bytes: htmlText.length }, () =>
        this.__insertAdjacentHTML(position, htmlText),
      ),
    );
  }
  __insertAdjacentHTML(position: string, html: string): void {
    const pos = typeof position === "string" ? position.toLowerCase() : "";
    if (pos === "afterbegin" || pos === "beforeend") {
      const tmp = createElementInternal("div");
      // The scratch element is the page's own, but the markup is this node's: in a document
      // with no browsing context it keeps its noscript content as markup.
      if (inScriptlessDocument(this)) tmp.__setInnerHTML(String(html == null ? "" : html), true);
      else tmp.innerHTML = String(html == null ? "" : html);
      const newNodes = Array.from(tmp.childNodes);
      if (pos === "afterbegin") {
        const ref = this.firstChild;
        for (const n of newNodes) {
          if (ref) this.insertBefore(n, ref);
          else this.appendChild(n);
        }
      } else {
        for (const n of newNodes) this.appendChild(n);
      }
      return;
    }
    if (pos === "beforebegin" || pos === "afterend") {
      const parent = this.parentNode;
      if (
        !parent ||
        (parent.nodeType !== ELEMENT_NODE && parent.nodeType !== DOCUMENT_FRAGMENT_NODE)
      ) {
        throw new (ksGlobal.DOMException || Error)(
          "insertAdjacentHTML: cannot insert at '" + position + "' without an element parent",
          "NoModificationAllowedError",
        );
      }
      const tmp = createElementInternal("div");
      // The scratch element is the page's own, but the markup is this node's: in a document
      // with no browsing context it keeps its noscript content as markup.
      if (inScriptlessDocument(this)) tmp.__setInnerHTML(String(html == null ? "" : html), true);
      else tmp.innerHTML = String(html == null ? "" : html);
      const newNodes = Array.from(tmp.childNodes);
      if (pos === "beforebegin") {
        for (const n of newNodes) parent.insertBefore(n, this);
      } else {
        const ref = this.nextSibling;
        for (const n of newNodes) {
          if (ref) parent.insertBefore(n, ref);
          else parent.appendChild(n);
        }
      }
      return;
    }
    throw new (ksGlobal.DOMException || Error)(
      "'" + position + "' is not a valid insertAdjacent position",
      "SyntaxError",
    );
  }

  get isConnected() {
    // Most nodes a script asks about are in the page, which one call can tell. The walk also knows
    // the documents that scripts create.
    const isPageNode = this._id >= 0 && nodeHandle(this) === dom;
    if (isPageNode && dom.isInclusiveAncestor(DOCUMENT_ID, this._id)) return true;
    let n: TreeParent | null = this;
    const seen = new Set<TreeParent>();
    for (;;) {
      if (!n) return false;
      if (n.nodeType === DOCUMENT_NODE) return true;
      if (seen.has(n)) return false;
      seen.add(n);
      n = n.parentNode || (isShadowRootNode(n) && n.host ? n.host : null);
    }
  }
}
const NODE_CONSTANTS = {
  ELEMENT_NODE,
  ATTRIBUTE_NODE,
  TEXT_NODE,
  CDATA_SECTION_NODE,
  ENTITY_REFERENCE_NODE,
  ENTITY_NODE,
  PROCESSING_INSTRUCTION_NODE,
  COMMENT_NODE,
  DOCUMENT_NODE,
  DOCUMENT_TYPE_NODE: DOCTYPE_NODE,
  DOCUMENT_FRAGMENT_NODE,
  NOTATION_NODE,
  DOCUMENT_POSITION_DISCONNECTED,
  DOCUMENT_POSITION_PRECEDING,
  DOCUMENT_POSITION_FOLLOWING,
  DOCUMENT_POSITION_CONTAINS,
  DOCUMENT_POSITION_CONTAINED_BY,
  DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC,
};
Object.assign(NodeBase, NODE_CONSTANTS);
Object.assign(NodeBase.prototype, NODE_CONSTANTS);
deferReactions(NodeBase.prototype, [
  "appendChild",
  "insertBefore",
  "removeChild",
  "replaceChild",
  "before",
  "after",
  "replaceWith",
  "append",
  "prepend",
  "replaceChildren",
  "textContent",
]);

NodeBase.prototype.isSameNode = function (other) {
  return !!other && sameNode(this, Object(other));
};
NodeBase.prototype.isEqualNode = function (other) {
  return isEqualNode(this, other);
};
NodeBase.prototype.getRootNode = function (options) {
  let n: NodeBase | DetachedDocument = this;
  let p;
  while ((p = n.parentNode)) n = p;

  if (options && options.composed) {
    while (isShadowRootNode(n) && n.host) {
      let hop: NodeBase | DetachedDocument = n.host;
      let hp;
      while ((hp = hop.parentNode)) hop = hp;
      n = hop;
    }
  }
  return n;
};
NodeBase.prototype.compareDocumentPosition = function (other) {
  return compareDocumentPosition(this, other);
};
Object.defineProperty(NodeBase.prototype, "assignedSlot", {
  configurable: true,
  enumerable: true,
  get() {
    let slotId = -1;
    try {
      slotId = dom.assignedSlotOf(this._id);
    } catch {}
    if (slotId < 0) return null;
    const rootId = dom.containingShadowRootId(slotId);
    if (rootId >= 0 && shadowRootModes.get(rootId) === "closed") return null;
    return nodeFor(slotId);
  },
});
type NamespaceLookupNode = (NodeBase | DetachedDocument) & {
  attributes?: ArrayLike<Idl.Attr | null> | null;
  prefix?: string | null;
  namespaceURI?: string | null;
  documentElement?: NodeBase | null;
  ownerElement?: NodeBase | null;
};

type NamespaceAttributeResult<T> = { found: true; value: T } | { found: false };

function findNamespaceAttribute<T>(
  node: NamespaceLookupNode,
  matches: (attribute: Idl.Attr) => boolean,
  value: (attribute: Idl.Attr) => T,
): NamespaceAttributeResult<T> {
  try {
    const attrs = node.attributes;
    if (attrs) {
      for (let i = 0; i < attrs.length; i++) {
        const attribute = attrs[i];
        if (attribute && matches(attribute)) return { found: true, value: value(attribute) };
      }
    }
  } catch {}
  return { found: false };
}

function locateNamespace(elem: NamespaceLookupNode, prefix: string | null): string | null {
  let n: NamespaceLookupNode | null = elem;
  while (n && n.nodeType === ELEMENT_NODE) {
    const elPrefix = n.prefix === undefined ? null : n.prefix;
    const elNs = n.namespaceURI || null;
    if (elNs && elPrefix === prefix) return elNs;
    const declaration = findNamespaceAttribute(
      n,
      (attribute) => {
        if ((attribute.namespaceURI || null) !== XMLNS_NS) return false;
        const attributePrefix = attribute.prefix === undefined ? null : attribute.prefix;
        const localName = attribute.localName || attribute.name;
        return prefix === null
          ? attributePrefix === null && localName === "xmlns"
          : attributePrefix === "xmlns" && localName === prefix;
      },
      (attribute) => attribute.value || null,
    );
    if (declaration.found) return declaration.value;
    n = n.parentNode;
  }
  return null;
}
NodeBase.prototype.lookupNamespaceURI = function (
  this: NamespaceLookupNode,
  prefix: string | null,
): string | null {
  const p = prefix === "" ? null : prefix;
  let n;
  if (this.nodeType === ELEMENT_NODE) {
    n = this;
  } else if (this.nodeType === DOCUMENT_NODE) {
    n = this.documentElement || null;
  } else if (this.nodeType === ATTRIBUTE_NODE) {
    n = this.ownerElement ?? null;
  } else {
    n = this.parentNode;
  }
  while (n && n.nodeType !== ELEMENT_NODE) n = n.parentNode;
  if (!n) return null;
  if (p === "xml") return XML_NS;
  if (p === "xmlns") return XMLNS_NS;
  return locateNamespace(n, p);
};
NodeBase.prototype.lookupPrefix = function (
  this: NamespaceLookupNode,
  namespace: string | null,
): string | null {
  if (!namespace) return null;
  let n: NamespaceLookupNode | null;
  if (this.nodeType === ELEMENT_NODE) {
    n = this;
  } else if (this.nodeType === DOCUMENT_NODE) {
    n = this.documentElement || null;
  } else if (this.nodeType === ATTRIBUTE_NODE) {
    n = this.ownerElement ?? null;
  } else {
    n = this.parentNode;
  }
  while (n && !isElementNode(n)) n = n.parentNode;
  while (isElementNode(n)) {
    const elPrefix = n.prefix === undefined ? null : n.prefix;
    const elNs = n.namespaceURI || null;
    if (elNs === namespace && elPrefix) return elPrefix;
    const declaration = findNamespaceAttribute(
      n,
      (attribute) =>
        (attribute.namespaceURI || null) === XMLNS_NS &&
        attribute.prefix === "xmlns" &&
        (attribute.value || null) === namespace,
      (attribute) => attribute.localName || attribute.name,
    );
    if (declaration.found) return declaration.value;
    n = n.parentNode;
  }
  return null;
};
NodeBase.prototype.isDefaultNamespace = function (namespace: string | null): boolean {
  const ns = namespace === "" ? null : namespace;
  const def = this.lookupNamespaceURI(null);
  return def === ns;
};
// The document's base URL: the first connected <base href> resolved against `fallback`.
// The base epoch moves whenever that can change, so the lookup reruns only then; a borrowed
// document reports -1 and always reruns.
let baseURIState: { dom: DomHandle; epoch: number; fallback: string; value: string } | null = null;
// vbscript: is never a usable base either; the engine's Rust side skips the same three.
const UNUSABLE_BASE_SCHEMES = new Set(["data:", "javascript:", "vbscript:"]);
export function documentBaseURI(fallback: string): string {
  const epoch = dom ? dom.baseEpoch() : -1;
  const cached = baseURIState;
  if (
    cached &&
    epoch >= 0 &&
    cached.dom === dom &&
    cached.epoch === epoch &&
    cached.fallback === fallback
  ) {
    return cached.value;
  }
  const value = resolveBaseURI(fallback);
  baseURIState = dom && epoch >= 0 ? { dom, epoch, fallback, value } : null;
  return value;
}
// A malformed href, or one Chrome ignores (data:, javascript:), falls back as the engine does.
export function usableBaseURL(href: string, fallback: string): string | null {
  try {
    const base = new URL(href, fallback);
    return UNUSABLE_BASE_SCHEMES.has(base.protocol) ? null : base.toString();
  } catch {
    return null;
  }
}
function resolveBaseURI(fallback: string): string {
  try {
    const baseId = dom ? dom.querySelector("base[href]") : -1;
    if (baseId && baseId > 0) {
      // DomHandle has no getAttribute, so read through the Element wrapper.
      const node = elementFor(baseId);
      const href =
        node && typeof node.getAttribute === "function" ? node.getAttribute("href") : null;
      if (href != null && href !== "") return usableBaseURL(String(href), fallback) ?? fallback;
    }
  } catch {}
  return fallback;
}
Object.defineProperty(NodeBase.prototype, "baseURI", {
  configurable: true,
  enumerable: true,
  get: function (this: NodeBase): string {
    // Only a document that a script created has a base of its own. Without one there is no need to
    // look for the node's document.
    const doc = hostIdToDoc.size > 0 ? this.ownerDocument : null;
    if (doc && doc !== liveDocument()) return doc.baseURI;
    return documentBaseURI(pageUrl || "about:blank");
  },
});

// The members isEqualNode compares, by node type, read off any Node or parser wrapper.
interface EqualityNode {
  readonly nodeType: number;
  readonly childNodes: EqualityNodes;
  readonly name?: string;
  readonly publicId?: string;
  readonly systemId?: string;
  readonly namespaceURI?: string | null;
  readonly prefix?: string | null;
  readonly localName?: string | null;
  readonly attributes?: ArrayLike<{
    readonly namespaceURI: string | null;
    readonly localName: string;
    readonly value: string;
  }>;
  readonly value?: string;
  readonly target?: string;
  readonly data?: string;
  readonly doctype?: EqualityNode | null;
}
type EqualityNodes = ArrayLike<EqualityNode | null>;
function equalChildren(a: EqualityNodes, b: EqualityNodes): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (!isEqualNode(a[i], b[i])) return false;
  }
  return true;
}
// A parsed document has its doctype beside its child list and other documents have it there, so
// it is compared by itself.
function equalDocuments(a: EqualityNode, b: EqualityNode): boolean {
  const [aType, bType] = [a.doctype ?? null, b.doctype ?? null];
  if (aType !== bType && !isEqualNode(aType, bType)) return false;
  const isContent = (node: EqualityNode | null) => node?.nodeType !== DOCTYPE_NODE;
  return equalChildren(
    Array.from(a.childNodes).filter(isContent),
    Array.from(b.childNodes).filter(isContent),
  );
}
function isEqualNode(
  a: EqualityNode | null | undefined,
  b: EqualityNode | null | undefined,
): boolean {
  if (!a || !b) return false;
  if (a === b) return true;
  if (a.nodeType !== b.nodeType) return false;
  switch (a.nodeType) {
    case DOCTYPE_NODE: {
      if ((a.name || "") !== (b.name || "")) return false;
      if ((a.publicId || "") !== (b.publicId || "")) return false;
      if ((a.systemId || "") !== (b.systemId || "")) return false;
      return true;
    }
    case ELEMENT_NODE: {
      if (a.namespaceURI !== b.namespaceURI) return false;
      if (a.prefix !== b.prefix) return false;
      if (a.localName !== b.localName) return false;
      const aa = a.attributes;
      const bb = b.attributes;
      // Every element has attributes; reading through undefined threw this.
      if (!aa || !bb) throw new TypeError("isEqualNode: element has no attributes");
      if (aa.length !== bb.length) return false;
      const aMap = new Map<string, string>();
      for (let i = 0; i < aa.length; i++) {
        const at = aa[i];
        const k = (at.namespaceURI || "") + "|" + at.localName;
        aMap.set(k, at.value);
      }
      for (let i = 0; i < bb.length; i++) {
        const at = bb[i];
        const k = (at.namespaceURI || "") + "|" + at.localName;
        if (!aMap.has(k) || aMap.get(k) !== at.value) return false;
      }
      break;
    }
    case ATTRIBUTE_NODE: {
      if (a.namespaceURI !== b.namespaceURI) return false;
      if (a.localName !== b.localName) return false;
      if (a.value !== b.value) return false;
      return true;
    }
    case PROCESSING_INSTRUCTION_NODE: {
      if ((a.target || "") !== (b.target || "")) return false;
      if ((a.data || "") !== (b.data || "")) return false;
      return true;
    }
    case TEXT_NODE:
    case CDATA_SECTION_NODE:
    case COMMENT_NODE: {
      if ((a.data || "") !== (b.data || "")) return false;
      return true;
    }
    case DOCUMENT_NODE:
      return equalDocuments(a, b);
  }
  return equalChildren(a.childNodes, b.childNodes);
}

const disconnectedRootOrder = new WeakMap<object, number>();
let nextDisconnectedRootOrder = 1;

function rootOrder(root: object): number {
  let order = disconnectedRootOrder.get(root);
  if (order === undefined) {
    order = nextDisconnectedRootOrder++;
    disconnectedRootOrder.set(root, order);
  }
  return order;
}

function compareDocumentPosition(self: Idl.Node, other: Idl.Node): number {
  if (!other) {
    throw new TypeError("compareDocumentPosition: argument required");
  }
  if (self === other) return 0;
  function chain(start: Idl.Node): Idl.Node[] {
    const c: Idl.Node[] = [];
    for (let n: Idl.Node | null = start; n; n = n.parentNode) c.unshift(n);
    return c;
  }
  const a = chain(self);
  const b = chain(other);
  if (!sameNode(a[0], b[0])) {
    const flag = DOCUMENT_POSITION_DISCONNECTED | DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC;
    return (
      flag |
      (rootOrder(a[0]) < rootOrder(b[0])
        ? DOCUMENT_POSITION_FOLLOWING
        : DOCUMENT_POSITION_PRECEDING)
    );
  }
  let i = 0;
  while (i < a.length && i < b.length && sameNode(a[i], b[i])) i++;
  if (i === a.length) {
    return DOCUMENT_POSITION_FOLLOWING | DOCUMENT_POSITION_CONTAINED_BY;
  }
  if (i === b.length) {
    return DOCUMENT_POSITION_PRECEDING | DOCUMENT_POSITION_CONTAINS;
  }
  const parent = a[i - 1];
  const kids = parent.childNodes;
  const aChild = a[i];
  const bChild = b[i];
  for (let k = 0; k < kids.length; k++) {
    const kid = kids[k];
    if (!kid) continue;
    if (sameNode(kid, aChild)) return DOCUMENT_POSITION_FOLLOWING;
    if (sameNode(kid, bChild)) return DOCUMENT_POSITION_PRECEDING;
  }
  return DOCUMENT_POSITION_DISCONNECTED;
}
class CharacterDataNode extends NodeBase implements Idl.CharacterData {
  // length is uniform across subclasses: just .data.length.
  get length() {
    return this.data.length;
  }

  substringData(offset: number, count: number) {
    if (arguments.length < 2) {
      throw new TypeError(
        "substringData: 2 arguments required, but only " + arguments.length + " present",
      );
    }
    const data = this.data;
    const len = data.length;
    offset = toUint32(offset);
    count = toUint32(count);
    if (offset > len) {
      throw new DOMException(
        "substringData: offset " + offset + " is greater than length " + len,
        "IndexSizeError",
      );
    }
    const end = offset + count > len ? len : offset + count;
    return data.slice(offset, end);
  }

  appendData(data: string) {
    if (arguments.length < 1) {
      throw new TypeError("appendData: 1 argument required, but 0 present");
    }
    this.replaceData(this.length, 0, data);
  }

  insertData(offset: number, data: string) {
    if (arguments.length < 2) {
      throw new TypeError(
        "insertData: 2 arguments required, but only " + arguments.length + " present",
      );
    }
    this.replaceData(offset, 0, data);
  }

  deleteData(offset: number, count: number) {
    if (arguments.length < 2) {
      throw new TypeError(
        "deleteData: 2 arguments required, but only " + arguments.length + " present",
      );
    }
    this.replaceData(offset, count, "");
  }

  replaceData(offset: number, count: number, data: string) {
    if (arguments.length < 3) {
      throw new TypeError(
        "replaceData: 3 arguments required, but only " + arguments.length + " present",
      );
    }
    const cur = this.data;
    const len = cur.length;
    offset = toUint32(offset);
    count = toUint32(count);
    if (offset > len) {
      throw new DOMException(
        "replaceData: offset " + offset + " is greater than length " + len,
        "IndexSizeError",
      );
    }
    if (offset + count > len) count = len - offset;
    const insertion = String(data);
    // Range offsets must use the original text, so adjust them before the data write.
    rangeBeforeReplaceData(this, offset, count, insertion.length);
    const next = cur.slice(0, offset) + insertion + cur.slice(offset + count);
    suppressRangeUpdate = true;
    try {
      writeCharacterData(this, next);
    } finally {
      suppressRangeUpdate = false;
    }
  }
}

let suppressRangeUpdate = false;

function writeCharacterData(node: CharacterDataNode, value: unknown): void {
  if (!node) return;
  const next = value === null ? "" : String(value);
  if (!suppressRangeUpdate && hasLiveRanges()) {
    const oldLen =
      typeof node.data === "string"
        ? node.data.length
        : typeof (node._info && node._info.nodeValue) === "string"
          ? node._info.nodeValue.length
          : 0;
    rangeBeforeReplaceData(node, 0, oldLen, next.length);
  }
  const observed = mutationObserverCount() > 0;
  let oldValue = "";
  if (observed) {
    if (node.nodeType === COMMENT_NODE) {
      oldValue = commentData.get(node._id) ?? (node._info && node._info.nodeValue) ?? "";
    } else if (typeof node.data === "string") {
      oldValue = node.data;
    } else {
      oldValue = (node._info && node._info.nodeValue) || "";
    }
  }
  if (node instanceof TextNode) node._textData = next;
  else if (node._info) node._info.nodeValue = next;
  if (node._id < 0) {
    if (observed) recordCharacterDataMutation(node, oldValue);
    return;
  }
  if (node.nodeType === COMMENT_NODE) {
    commentData.set(node._id, next);
    try {
      dom.setCommentData(node._id, next);
    } catch {}
    if (observed) recordCharacterDataMutation(node, oldValue);
    return;
  }
  try {
    dom.setNodeText(node._id, next);
    bumpMutationSeq("data");
    if (node instanceof TextNode) node._textDataSeq = ksState().mutationSeq | 0;
    if (ksInternals.cdpDomActive) {
      recordCdpMutation({
        kind: "characterDataModified",
        nodeId: node._id,
        characterData: next,
      });
    }
    if (observed) recordCharacterDataMutation(node, oldValue);
    return;
  } catch {}
  recordOp({ kind: "setNodeText", node: node._id, text: next });
  if (observed) recordCharacterDataMutation(node, oldValue);
}

const SHARED_TEXT_INFO: WrapperInfo = Object.freeze({
  nodeType: TEXT_NODE,
  nodeName: "#text",
  localName: "",
  nodeValue: "",
});

class TextNode extends CharacterDataNode implements Idl.Text {
  // NodeBase.prototype installs the Slottable mixin's assignedSlot.
  declare readonly assignedSlot: Idl.HTMLSlotElement | null;
  _textDataSeq: number;
  _textData: string;
  constructor(arg?: unknown, info?: unknown, textData?: string) {
    if (
      typeof arg === "number" &&
      info !== null &&
      typeof info === "object" &&
      typeof Reflect.get(info, "nodeType") === "number"
    ) {
      // A numeric nodeType is the whole check: nodeFor passes a nodeInfo
      // snapshot, and page code can reach this branch with anything.
      super(arg);
      this._textData = textData !== undefined ? textData : (info as WrapperInfo).nodeValue || "";
      this._textDataSeq = ksState().mutationSeq | 0;
      return;
    }
    const data = arg === undefined ? "" : String(arg);
    const id = dom.createTextNode(data);
    super(id);
    this._textData = data;
    this._textDataSeq = ksState().mutationSeq | 0;
    cache.set(id, this);
  }
  _refreshTextInfo(): void {
    const curSeq = ksState().mutationSeq | 0;
    if (this._textDataSeq === curSeq) return;
    const cached = this._textData;
    for (let i = 0; i < cached.length; i++) {
      const c = cached.charCodeAt(i);
      if (c >= 0xd800 && c <= 0xdfff) {
        this._textDataSeq = curSeq;
        return;
      }
    }
    try {
      const fresh = dom.nodeInfo(this._id);
      if (fresh) this._textData = fresh.nodeValue || "";
    } catch {}
    this._textDataSeq = curSeq;
  }
  get data() {
    this._refreshTextInfo();
    return this._textData;
  }
  set data(v) {
    writeCharacterData(this, v);
  }
  get textContent() {
    this._refreshTextInfo();
    return this._textData;
  }
  set textContent(v) {
    writeCharacterData(this, v);
  }
  get nodeValue() {
    this._refreshTextInfo();
    return this._textData;
  }
  set nodeValue(v) {
    writeCharacterData(this, v);
  }

  splitText(offset: number): TextNode {
    const cur = this.data;
    const len = cur.length;
    offset = toUint32(offset);
    if (offset > len) {
      throw new DOMException(
        "splitText: offset " + offset + " is greater than length " + len,
        "IndexSizeError",
      );
    }
    const tail = cur.slice(offset);
    suppressRangeUpdate = true;
    try {
      writeCharacterData(this, cur.slice(0, offset));
    } finally {
      suppressRangeUpdate = false;
    }
    const next = createTextNodeInternal(tail);
    const parent = this.parentNode;
    if (parent) {
      const sib = this.nextSibling;
      if (sib) parent.insertBefore(next, sib);
      else parent.appendChild(next);
    }
    rangeAfterSplitText(this, offset, next);
    return next;
  }

  get wholeText() {
    const isTextish = (n: NodeBase | null): n is NodeBase => {
      if (!n) return false;
      const t = n.nodeType;
      return t === TEXT_NODE || t === CDATA_SECTION_NODE;
    };
    let first: NodeBase = this;
    while (isTextish(first.previousSibling)) first = first.previousSibling;
    let out = "";
    let cur: NodeBase | null = first;
    while (isTextish(cur)) {
      out += cur.data;
      cur = cur.nextSibling;
    }
    return out;
  }
}

Object.defineProperty(TextNode.prototype, "_info", {
  configurable: true,
  get: (): WrapperInfo => SHARED_TEXT_INFO,
});

class CommentNode extends CharacterDataNode implements Idl.Comment {
  constructor(arg?: unknown, info?: unknown) {
    if (
      typeof arg === "number" &&
      info !== null &&
      typeof info === "object" &&
      typeof Reflect.get(info, "nodeType") === "number"
    ) {
      // A numeric nodeType is the whole check: nodeFor passes a nodeInfo
      // snapshot, and page code can reach this branch with anything.
      super(arg, info as WrapperInfo);
      return;
    }
    const data = arg === undefined ? "" : String(arg);
    const id = dom.createComment(data);
    commentData.set(id, data);
    const cachedInfo: WrapperInfo = {
      nodeType: COMMENT_NODE,
      nodeName: "#comment",
      localName: "",
      nodeValue: data,
    };
    super(id, cachedInfo);
    cache.set(id, this);
  }
  get data() {
    const v = commentData.get(this._id);
    if (v != null) return v;
    return this._info.nodeValue || "";
  }
  set data(v) {
    writeCharacterData(this, v);
  }
  get textContent() {
    return this.data;
  }
  set textContent(v) {
    writeCharacterData(this, v);
  }
  get nodeValue() {
    return this.data;
  }
  set nodeValue(v) {
    writeCharacterData(this, v);
  }
}

class DocumentTypeNode extends NodeBase implements Idl.DocumentType {
  // Backed by _info (populated from wasm or constructor params).
  // `declare` keeps them type-only — the runtime values live on
  // `_info` and are read via the getters defined below.
  declare publicId: string;
  declare systemId: string;
  get name() {
    return this._info.nodeName;
  }
  get textContent() {
    return null;
  }
  set textContent(_v: string | null) {}
  get parentNode(): NodeBase | DetachedDocument | null {
    const sp = syntheticParent.get(this);
    if (sp) return sp;
    return super.parentNode;
  }
  get ownerDocument() {
    const sp = syntheticParent.get(this);
    if (sp) return sp;
    const owner = nodeOwnerDoc.get(this);
    if (owner) return owner;
    return super.ownerDocument;
  }
  cloneNode(_deep?: boolean): DocumentTypeNode {
    const synth: DocumentTypeNode = Object.create(DocumentTypeNode.prototype);
    Object.defineProperty(synth, "_info", {
      value: {
        nodeType: DOCTYPE_NODE,
        nodeName: this._info.nodeName,
        localName: "",
        nodeValue: "",
      },
      enumerable: false,
    });
    Object.defineProperty(synth, "_id", {
      value: nextSyntheticId(),
      enumerable: false,
    });
    Object.defineProperty(synth, "name", {
      value: this.name || "",
    });
    Object.defineProperty(synth, "publicId", {
      value: this.publicId || "",
    });
    Object.defineProperty(synth, "systemId", {
      value: this.systemId || "",
    });
    return synth;
  }
}

class GenericNode extends NodeBase {}

export {
  KsEventTarget,
  NodeBase,
  CharacterDataNode,
  TextNode,
  CommentNode,
  DocumentTypeNode,
  GenericNode,
  SHARED_TEXT_INFO,
  toUint32,
  isNodeLike,
  assertNotDocumentChild,
  assertOneElementChild,
  assertDocumentInsertAllowed,
  assertDoctypeOnlyInDocument,
  assertNotTextIntoDocument,
  assertNotAncestor,
  assertCanHaveChildren,
  isTemplateElement,
  ensureTemplateContent,
  locateNamespace,
  isEqualNode,
  compareDocumentPosition,
  copyCommentDataToClone,
  copyElemNsToClone,
  collectTextContent,
};
