// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Builds one page generation's DOM shim and wires its document, Window, and PageScript hooks.

import type { DomHandle, KsNodeIdentity, KsStartupScan } from "../../core/pkg/kitesurf_core";
import type { BuildDocumentOpts } from "./state.js";

import { getInternalState } from "./internal-state.js";
import { createModelContext, acquireModelContext, ModelContext, Tool } from "./model-context.js";
import {
  ELEMENT_NODE,
  TEXT_NODE,
  COMMENT_NODE,
  DOCTYPE_NODE,
  DOCUMENT_FRAGMENT_NODE,
  HTML_NS,
} from "./constants.js";
import { dispatchTrustedEvent, setPointerDispatchHook } from "./events/dispatch.js";
import {
  CloseWatcher,
  notifyCloseWatcherUserActivation,
  processCloseWatcherCloseRequest,
  resetCloseWatcherManager,
} from "./close-watcher.js";
import { installCurrentScriptHook } from "./current-script.js";
import { initState } from "./state.js";
import { installFastpath } from "./fastpath.js";
import { fileInputFiles, fileInputLists } from "./file-input.js";

import {
  cdpMutations,
  cookieWrites,
  activeElement,
  setReadyState,
  setCookieString,
  fastpathMarkSpecial,
  ksGlobal,
  ksGlobalByKey,
  registerNamedDocumentResetHook,
} from "./state.js";
import { elementAttributes } from "./element/element.js";
import {
  installInitialNamedGlobals,
  installNamedPropertiesObject,
  namedPropertiesObject,
  installWindow,
} from "./window.js";
import {
  setDocumentImpl,
  setNodeFor,
  setNodePeek,
  setMakeNodeList,
  setMakeHtmlCollection,
  setMakeChildrenCollection,
  setMakeDOMTokenList,
  setMakeNamedNodeMap,
  setCloneSteps,
  setParseFragmentInContext,
  setDocumentId,
  setScopedQueries,
} from "./state.js";
import { MutationRecord, MutationObserverImpl } from "./mutations/observer.js";
import {
  registerTreeMutationHooks,
  KsEventTarget,
  NodeBase,
  CharacterDataNode,
  TextNode,
  CommentNode,
  DocumentTypeNode,
  GenericNode,
  applyNodeInfo,
} from "./node-base.js";
import {
  BRANDED_NODE,
  CHILD_NODE_METHODS,
  PARENT_NODE_METHODS,
  finalizeGeneratedInterfaces,
  finalizeInterface,
  idlInterfaceMeta,
  installAsOwn,
} from "./webidl.js";
import { CSS_TYPED_OM_WEBIDL } from "./css-typed-om.webidl.generated.js";
import {
  GLOBAL_EVENT_HANDLERS,
  WINDOW_EVENT_HANDLERS,
  ALL_EVENT_HANDLERS,
} from "./event-handler-names.js";
import {
  Element,
  HTMLElement,
  HTML_ELEMENT_INTERFACES,
  ValidityStateImpl,
  HTMLInputElement,
  HTMLSelectElement,
  HTMLButtonElement,
  HTMLOutputElement,
  HTMLFormElement,
  HTMLAnchorElement,
  HTMLAreaElement,
  HTMLImageElement,
  HTMLScriptElement,
  HTMLLinkElement,
  HTMLStyleElement,
  HTMLBaseElement,
  HTMLDialogElement,
  HTMLObjectElement,
  HTMLTemplateElement,
  HTMLDataListElement,
  HTMLMapElement,
  HTMLEmbedElement,
  HTMLIFrameElement,
  HTMLFrameElement,
  HTMLMarqueeElement,
  MEDIA_IDL_INTERFACES,
  installShadowRootIdlGaps,
  installTemplateIdlGaps,
  resolvedAssignedSlotFor,
  installSvgGeometryMethods,
  getTopModalDialog,
  setFocusContextHooks,
  computeAccessibleName,
  computeAccessibleRole,
  computeImplicitRole,
  installHtmlElementIdlGaps,
  wrapHtmlElementConstructor,
  resolveElementClass,
  declaredElementNamespace,
  runCloneSteps,
  runCloneStepsDeep,
  parseFragmentInContext,
  installIdlHandlersOn,
  InternalElementCtorToken,
  notifyImageResults,
  notifyStylesheetResults,
  onImageInserted,
  applyDeclarativeShadowRoots,
  setToggleEventConstructor,
  setFormDataEventConstructor,
  markSelectPresent,
  onSelectTreeMutation,
  onDetailsInserted,
  onNodeDisconnectedForPopover,
  onNodeDisconnectedForDialog,
  pruneDisconnectedPopovers,
  pruneDisconnectedDialogs,
  flushCanvasCtx,
  canvasPngBytes,
  ensureCanvasOriginClean,
  registerElementClickHook,
  DOMRect,
  DOMRectReadOnly,
  DOMRectList,
  SVG_ELEMENT_INTERFACES,
  SVG_TYPES,
} from "./element/index.js";
import { installTextEncodingShims } from "./text-encoding.js";
import { activateLabel, fireChangeOnFocusLoss } from "./element/element.js";
import {
  AbstractRangeImpl,
  RangeImpl,
  StaticRangeImpl,
  SelectionImpl,
  getSelection,
} from "./range.js";
import { DocumentImpl, DOMImplementationCls, DetachedDocument, XMLDocument } from "./document.js";
import { DOMParser, ParsedDocument, ParsedElement, ParsedFragment } from "./parser.js";
import { XMLSerializer } from "./xml-serializer.js";
import { NodeFilter, TreeWalker, NodeIterator } from "./traversal.js";
import { XPathEvaluator, XPathExpression, XPathResult } from "./xpath.js";
import { FormData } from "./form-data.js";
import "./record.js";
// UA <select> dropdown overlay — installs ksInternals.toggleSelectDropdown
// for page-script's click default action.
import "./select-dropdown.js";
import {
  AttrCls,
  NodeListCls,
  DocumentFragmentImpl,
  ShadowRootImpl,
  mintShadowRoot,
  HtmlCollectionCls,
  HTMLFormControlsCollectionCls,
  HTMLOptionsCollectionCls,
  RadioNodeListCls,
  DOMTokenListCls,
  CSSRuleInterface,
  CSSStyleSheetCtor,
  CSSOM_GLOBALS,
  NamedNodeMapCls,
  makeNodeList,
  makeHtmlCollection,
  makeChildrenCollection,
  makeDOMTokenList,
  makeNamedNodeMap,
  scopedQuerySelector,
  scopedQuerySelectorAll,
} from "./collections.js";
import {
  KsEvent,
  KsCustomEvent,
  KsSubmitEvent,
  KsHashChangeEvent,
  KsPopStateEvent,
  KsPageTransitionEvent,
  KsTransitionEvent,
  KsAnimationEvent,
  KsBeforeUnloadEvent,
  KsDeviceMotionEvent,
  KsDeviceMotionEventAcceleration,
  KsDeviceMotionEventRotationRate,
  KsDeviceOrientationEvent,
  KsDragEvent,
  KsMessageEvent,
  KsStorageEvent,
  KsToolActivatedEvent,
  KsToolCancelEvent,
  KsTextEvent,
  KsTouchEvent,
  KsErrorEvent,
  KsPromiseRejectionEvent,
  KsUIEvent,
  KsMouseEvent,
  KsPointerEvent,
  KsFocusEvent,
  KsWheelEvent,
  KsCompositionEvent,
  KsInputEvent,
  KsKeyboardEvent,
} from "./events/event.js";
import { CSS_TYPED_OM_GLOBALS } from "./css-typed-om.js";
import {
  CanvasGradientShim,
  CanvasPatternShim,
  CanvasRenderingContext2DImpl,
  Path2D,
  TextMetricsImpl,
  ImageDataImpl,
  makeImageBitmapFromPixels,
  registerOffscreenCanvasBacking,
  finalizeCanvasInterfaces,
} from "./canvas2d.js";
import {
  DOMPointReadOnly,
  DOMPoint,
  DOMQuad,
  DOMMatrixReadOnly,
  DOMMatrix,
  finalizeGeometryInterfaces,
} from "./geometry.js";
import {
  OffscreenCanvas,
  OffscreenCanvasRenderingContext2D,
  ImageBitmapRenderingContext,
  setOffscreenImageBitmapFactory,
  setOffscreenBackingRegistrar,
  finalizeOffscreenCanvasInterfaces,
} from "./offscreen-canvas.js";
import {
  ElementInternals,
  CustomStateSet,
  finalizeElementInternalsInterfaces,
  attachElementInternals,
  createElementInternals,
} from "./internals.js";
import {
  CustomElementRegistry,
  finalizeCustomElementRegistryInterface,
  createGlobalCustomElementRegistry,
  isValidCustomElementName,
  getNodeCustomElementRegistry,
  setNodeCustomElementRegistry,
} from "./custom-element-registry-idl.js";
import { NAVIGATION_INTERFACES, createNavigation } from "./navigation.js";
import {
  MEDIA_QUERY_CSSOM_INTERFACES,
  createMatchMedia,
  evaluateMediaQueryList,
} from "./media-query-cssom.js";
import { installModernEventIdlGaps } from "./events/web-events.js";
import {
  installPointerCaptureOnElement,
  installPointerInputCompat,
} from "./events/pointer-input-compat.js";
import { createLivePointerCaptureController } from "./events/pointer-capture-live.js";
import { installTouchDataTransferCompat } from "./events/touch-datatransfer-compat.js";
import {
  installDeviceEventHandlers,
  installModernLifecycleEvents,
  invokeButtonCommand,
} from "./events/modern-lifecycle-events.js";
import {
  VIEW_TRANSITIONS_INTERFACES,
  installViewTransitionsCompat,
} from "./view-transitions-compat.js";
import {
  CSS_ANIMATIONS_INTERFACES,
  collectAnimations,
  createCssAnimationTracker,
} from "./css-animations-compat.js";
import { linkModernCssRuleParents } from "./cssom-rules-compat.js";
import { installMediaPlaybackCompat } from "./media-playback-compat.js";
import { installAllCanvas2DCompat } from "./canvas2d-compat.js";
import { installFocusManagement } from "./focus-management.js";
import { installSelectionCompat } from "./selection-compat.js";
import { installWebIdlBindingPatches } from "./webidl-binding.js";
import {
  cssEscape,
  installCssNamespace,
  patchDOMQuadCompat,
  patchStyleSheetProperties,
} from "./cssom-compat.js";
import { installHtmlDomCompat, type HtmlDomElementLike } from "./html-dom-compat.js";
import { installCoreDomIdlGaps } from "./xml-dom-nodes.js";
import { installSanitizerApi, sanitizeTree } from "./sanitizer.js";
import { installMiscWebApiIdlGaps, createCaretPosition, queueReport } from "./misc-web-apis.js";
import {
  cache,
  liveWrapper,
  weakWrappers,
  inputState,
  optionSelected,
  selectionState,
  customValidity,
  fragmentIds,
  registerFormProxy,
} from "./registries.js";
import { installDetachedWrapperHooks } from "./detached-wrappers.js";
import {
  Observable,
  Subscriber,
  finalizeObservableInterfaces,
  installEventTargetWhen,
} from "./observable.js";

function ksState() {
  return getInternalState();
}

export { armKsOtel, ksSpan } from "./otel.js";
import {
  KsAnimation,
  KsAnimationEffect,
  KsAnimationPlaybackEvent,
  KsAnimationTimeline,
  KsDocumentTimeline,
  KsKeyframeEffect,
  setAnimationsCollectorHook,
} from "./animations.js";

// nodePeek bypasses fastpath revalidation, so capture its intrinsics before page scripts run.
const peekMapGet = Map.prototype.get;
const peekHasOwn = Object.prototype.hasOwnProperty;
const peekApply = Reflect.apply;
const peekGopd = Object.getOwnPropertyDescriptor;

// Members a form's named controls never override, though HTML lets them: the engine walks trees
// and reads attributes through these, so a control named parentNode would loop every ancestor
// walk. Pages do not rely on clobbering them. The form's own members (id, action, submit,
// elements, ...) stay overridable.
const ELEMENT_TREE_MEMBERS = [
  "namespaceURI",
  "prefix",
  "localName",
  "tagName",
  "attributes",
  "shadowRoot",
  "assignedSlot",
  "hasAttributes",
  "getAttributeNames",
  "getAttribute",
  "getAttributeNS",
  "setAttribute",
  "setAttributeNS",
  "removeAttribute",
  "removeAttributeNS",
  "toggleAttribute",
  "hasAttribute",
  "hasAttributeNS",
  "getAttributeNode",
  "getAttributeNodeNS",
  "setAttributeNode",
  "setAttributeNodeNS",
  "removeAttributeNode",
  "attachShadow",
  "closest",
  "matches",
  "webkitMatchesSelector",
  "getElementsByTagName",
  "getElementsByTagNameNS",
  "getElementsByClassName",
  "insertAdjacentElement",
  "insertAdjacentText",
  "insertAdjacentHTML",
  "children",
  "firstElementChild",
  "lastElementChild",
  "childElementCount",
  "previousElementSibling",
  "nextElementSibling",
  "prepend",
  "append",
  "replaceChildren",
  "moveBefore",
  "querySelector",
  "querySelectorAll",
  "before",
  "after",
  "replaceWith",
  "remove",
];
let formOwnMembers: Set<string> | null = null;
const isFormOwnMember = (name: string): boolean => {
  if (!formOwnMembers) {
    formOwnMembers = new Set([
      ...Object.getOwnPropertyNames(KsEventTarget.prototype),
      ...Object.getOwnPropertyNames(NodeBase.prototype),
      ...ELEMENT_TREE_MEMBERS,
    ]);
  }
  return formOwnMembers.has(name);
};
// A canonical array index stays the indexed getter's, ahead of a control named "0".
const isArrayIndex = (name: string): boolean =>
  /^(?:0|[1-9]\d*)$/.test(name) && Number(name) < 4294967295;

let buttonCommandHookRegistered = false;
let currentCommandEventCtor: typeof import("./events/web-events.js").KsCommandEvent | undefined;

const buildDocumentBody = function buildDocument(dom: DomHandle, opts: BuildDocumentOpts) {
  initState(dom, opts.pageUrl, opts.initialCookieString, opts);
  resetCloseWatcherManager();
  installDetachedWrapperHooks(dom);
  installCurrentScriptHook();
  const getCurrentUrl =
    typeof opts.getCurrentUrl === "function" ? opts.getCurrentUrl : () => opts.pageUrl;
  ksState().lastMutationAt = Date.now();

  function makeNamedAccessProxy(node: Element, localName: string) {
    const isForm = localName === "form";
    // HTMLFormElement is [LegacyOverrideBuiltIns]: a listed control's id or name reads ahead of
    // the form's own members, so form.id can be an <input name="id">. Indices, tree members and
    // names starting with "_" stay ours. The fast path reads id from the tree, so it skips forms.
    // https://html.spec.whatwg.org/#the-form-element
    let namesSeq = -1;
    let names = new Set<string>();
    let resolving = false;
    const supportedNames = (t: Element, receiver: unknown): Set<string> => {
      const seq = ksState().mutationSeq | 0;
      if (seq === namesSeq) return names;
      const next = new Set<string>();
      const list: unknown = Reflect.get(t, "elements", receiver);
      const len = Number(Reflect.get(Object(list), "length")) || 0;
      for (let i = 0; i < len; i++) {
        const el: unknown = Reflect.get(Object(list), i);
        if (!(el instanceof Element)) continue;
        const id = elementAttributes.get.call(el, "id");
        if (id) next.add(id);
        const name = elementAttributes.get.call(el, "name");
        if (name) next.add(name);
      }
      names = next;
      namesSeq = seq;
      return names;
    };
    // The control or RadioNodeList a supported name reads, else undefined.
    const namedOverride = (t: Element, prop: string, receiver: unknown): unknown => {
      if (resolving || prop === "" || prop[0] === "_") return undefined;
      if (isArrayIndex(prop) || isFormOwnMember(prop)) return undefined;
      resolving = true;
      try {
        if (!supportedNames(t, receiver).has(prop)) return undefined;
        const m: unknown = Reflect.get(t, "namedItem", receiver);
        if (typeof m !== "function") return undefined;
        const named: unknown = m.call(receiver, prop);
        return named ?? undefined;
      } catch {
        return undefined;
      } finally {
        resolving = false;
      }
    };
    if (isForm) fastpathMarkSpecial(node._id);
    const proxy = new Proxy(node, {
      get(t, prop, receiver) {
        if (isForm && typeof prop === "string") {
          const named = namedOverride(t, prop, receiver);
          if (named !== undefined) return named;
        }
        if (typeof prop === "symbol" || prop in t) {
          return Reflect.get(t, prop, receiver);
        }
        if (typeof prop !== "string" || prop === "" || prop.startsWith("__")) {
          return undefined;
        }
        try {
          if (/^\d+$/.test(prop)) {
            const list: unknown = isForm
              ? Reflect.get(t, "elements", receiver)
              : Reflect.get(t, "options", receiver);
            // elements and options are collection objects.
            return list ? (Reflect.get(Object(list), prop) as unknown) : undefined;
          }
          if (isForm) {
            const m: unknown = Reflect.get(t, "namedItem", receiver);
            if (typeof m === "function") {
              const named: unknown = m.call(receiver, prop);
              return named ?? undefined;
            }
          }
        } catch {}
        return undefined;
      },
    });
    if (isForm) registerFormProxy(proxy, node);
    return proxy;
  }

  function evictCachedNode(nodeId: number): void {
    cache.delete(nodeId);
    weakWrappers.delete(nodeId);
    inputState.delete(nodeId);
    optionSelected.delete(nodeId);
    selectionState.delete(nodeId);
    customValidity.delete(nodeId);
    fileInputFiles.delete(nodeId);
    fileInputLists.delete(nodeId);
  }

  // Every nodeIdentity reply decodes fresh name strings, and each wrapper keeps its reply, so
  // a big page held one "#text" or "LI" copy per wrapper. Names repeat; share one copy each.
  // Real tag names are short; a length cap keeps the table under 4096 x 64 characters.
  const MAX_INTERNED_NAMES = 4096;
  const MAX_INTERNED_NAME_LENGTH = 64;
  const internedNames = new Map<string, string>();
  const internName = (name: string): string => {
    if (name.length > MAX_INTERNED_NAME_LENGTH) return name;
    const shared = internedNames.get(name);
    if (shared !== undefined) return shared;
    if (internedNames.size < MAX_INTERNED_NAMES) internedNames.set(name, name);
    return name;
  };
  // Element wrappers of one name share one frozen identity record: a large spec page had 45,163
  // element wrappers and 43 distinct records. Only character data records are ever written.
  const sharedIdentities = new Map<string, KsNodeIdentity>();
  const sharedElementIdentity = (info: KsNodeIdentity): KsNodeIdentity => {
    const { nodeName, localName } = info;
    const ns = info.namespaceURI ?? "";
    if (
      nodeName.length > MAX_INTERNED_NAME_LENGTH ||
      localName.length > MAX_INTERNED_NAME_LENGTH ||
      ns.length > MAX_INTERNED_NAME_LENGTH
    ) {
      return info;
    }
    // Length prefixes keep the key unambiguous whatever characters the names hold.
    const key = `${localName.length}:${localName}${nodeName.length}:${nodeName}${ns}`;
    const shared = sharedIdentities.get(key);
    if (shared !== undefined) return shared;
    if (sharedIdentities.size >= MAX_INTERNED_NAMES) return info;
    Object.freeze(info);
    sharedIdentities.set(key, info);
    return info;
  };

  function nodeFor(nodeId: number): NodeBase | null {
    if (nodeId == null || nodeId < 0) return null;
    const cached = liveWrapper(nodeId);
    if (cached) {
      const curSeq = ksState().mutationSeq | 0;
      if (cached._typeCheckSeq === curSeq) {
        return cached;
      }
      if (nodeId === DOCUMENT_ID) return cached;
      try {
        if (dom.parentId(nodeId) >= 0) return cached;
      } catch {}
    }
    let info;
    try {
      info = dom.nodeIdentity(nodeId);
    } catch {
      evictCachedNode(nodeId);
      return null;
    }
    if (!info) {
      evictCachedNode(nodeId);
      return null;
    }
    info.nodeName = internName(info.nodeName);
    info.localName = internName(info.localName);
    if (info.nodeType === ELEMENT_NODE) info = sharedElementIdentity(info);
    if (cached) {
      const cachedType = cached._info && cached._info.nodeType;
      const tagStable =
        info.nodeType !== ELEMENT_NODE ||
        !cached._info ||
        cached._info.localName === info.localName;
      if (cachedType === info.nodeType && tagStable) {
        applyNodeInfo(cached, info);
        cached._typeCheckSeq = ksState().mutationSeq | 0;
        cached._attrFlatCache = null;
        return cached;
      }
      evictCachedNode(nodeId);
    }
    let node;
    if (info.nodeType === ELEMENT_NODE) {
      if (fragmentIds.has(nodeId)) {
        node = new DocumentFragmentImpl(nodeId, info);
      } else {
        // An HTML-parsed <svg> subtree has no namespace entry, so the identity's namespace is
        // the only record that it is not HTML. `declaredElementNamespace` owns that rule.
        const elemNsValue = declaredElementNamespace(nodeId, info);
        const Cls = resolveElementClass(info.localName, elemNsValue);
        node = new Cls(nodeId, info, InternalElementCtorToken);
        if (elemNsValue === HTML_NS && (info.localName === "form" || info.localName === "select")) {
          node = makeNamedAccessProxy(node, info.localName);
        }
      }
    } else if (info.nodeType === TEXT_NODE) {
      node = new TextNode(nodeId, info);
    } else if (info.nodeType === COMMENT_NODE) {
      node = new CommentNode(nodeId, info);
    } else if (info.nodeType === DOCTYPE_NODE) {
      node = new DocumentTypeNode(nodeId, info);
    } else if (info.nodeType === DOCUMENT_FRAGMENT_NODE) {
      node = mintShadowRoot(nodeId, info);
    } else {
      node = new GenericNode(nodeId, info);
    }
    node._typeCheckSeq = ksState().mutationSeq | 0;
    cache.set(nodeId, node);
    return node;
  }
  setNodeFor(nodeFor);
  // nodeFor's first branch only. The stamp is read as an own data property so a
  // page-defined _typeCheckSeq accessor (or Object.prototype.value) never runs.
  setNodePeek((nodeId) => {
    // Map.prototype.get on the wrapper cache.
    const cached: NodeBase | undefined = peekApply(peekMapGet, cache, [nodeId]);
    if (!cached) return null;
    const stamp = peekGopd(cached, "_typeCheckSeq");
    if (!stamp || !peekApply(peekHasOwn, stamp, ["value"])) return null;
    return stamp.value === (ksState().mutationSeq | 0) ? cached : null;
  });

  const DOCUMENT_ID = dom.documentNodeId();

  for (const cls of [CharacterDataNode, DocumentTypeNode]) {
    installAsOwn(cls, NodeBase.prototype, CHILD_NODE_METHODS);
  }
  for (const cls of [DocumentImpl, DocumentFragmentImpl]) {
    installAsOwn(cls, NodeBase.prototype, PARENT_NODE_METHODS);
  }
  installAsOwn(HTMLElement, Element.prototype, ["click", "focus", "blur"]);
  setMakeNodeList(makeNodeList);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeChildrenCollection(makeChildrenCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNamedNodeMap(makeNamedNodeMap);
  setCloneSteps(runCloneSteps, runCloneStepsDeep);
  setParseFragmentInContext(parseFragmentInContext);
  setDocumentId(DOCUMENT_ID);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);

  // Define modelContext and finalize DocumentImpl before `new DocumentImpl()` promotes its
  // prototype to a fast prototype map (redefining ~100 descriptors afterward hits O(N^2)).
  {
    const mcDescriptor = Object.getOwnPropertyDescriptor(
      {
        get modelContext() {
          return acquireModelContext(this);
        },
      },
      "modelContext",
    ) as PropertyDescriptor;
    mcDescriptor.configurable = true;
    mcDescriptor.enumerable = true;
    Object.defineProperty(DetachedDocument.prototype, "modelContext", mcDescriptor);
    Object.defineProperty(DocumentImpl.prototype, "modelContext", mcDescriptor);
    Object.defineProperty(ParsedDocument.prototype, "modelContext", mcDescriptor);
  }
  finalizeInterface(DocumentImpl, idlInterfaceMeta("Document", BRANDED_NODE));
  installIdlHandlersOn(DocumentImpl.prototype);

  const document = new DocumentImpl();
  document._doctypeMarker = opts.doctypeMarker ?? null;
  cache.set(DOCUMENT_ID, document);
  setDocumentImpl(document);

  const { window, Window } = installWindow(document, createNavigation);
  installNamedPropertiesObject();
  const startupScan: KsStartupScan = dom.startupScan();
  installInitialNamedGlobals(startupScan.namedIds);

  createModelContext({
    getWindow: () => window,
    getDocument: () => document,
    getOrigin: () => {
      try {
        return new URL(getCurrentUrl()).origin;
      } catch {
        return "";
      }
    },
  });

  setOffscreenImageBitmapFactory(makeImageBitmapFromPixels);
  setOffscreenBackingRegistrar(registerOffscreenCanvasBacking);
  installShadowRootIdlGaps(ShadowRootImpl.prototype);
  installTemplateIdlGaps(HTMLTemplateElement.prototype);
  installHtmlElementIdlGaps({
    NodeBase,
    Element,
    HTMLElement,
    HTMLDialogElement,
    HTMLSelectElement,
    HTMLObjectElement,
    HTMLLinkElement,
    HTMLScriptElement,
    HTMLStyleElement,
    HTMLDataListElement,
    HTMLMapElement,
    HTMLAnchorElement,
    HTMLAreaElement,
    HTMLBaseElement,
    HTMLFormElement,
    HTMLOutputElement,
    HTMLEmbedElement,
    HTMLIFrameElement,
    HTMLFrameElement,
    HTMLInputElement,
    HTMLImageElement,
    HTMLMarqueeElement,
  });
  const coreDomInterfaces = installCoreDomIdlGaps({
    Node: NodeBase,
    CharacterData: CharacterDataNode,
    Text: TextNode,
    DocumentType: DocumentTypeNode,
    DocumentFragment: DocumentFragmentImpl,
    Element,
    Document: DetachedDocument,
    DocumentImpl,
    ShadowRoot: ShadowRootImpl,
    createCaretPosition: (offsetNode, offset) => {
      if (!(offsetNode instanceof NodeBase)) {
        throw new TypeError("CaretPosition offsetNode must be a Node");
      }
      return createCaretPosition(offsetNode, offset);
    },
    createDocumentTimeline: () => new KsDocumentTimeline(),
  });
  const sanitizerApi = installSanitizerApi({
    Element,
    Document: DetachedDocument,
    DocumentImpl,
    ShadowRoot: ShadowRootImpl,
    CharacterData: CharacterDataNode,
    hooks: {
      parseFragment: (contextNode, html, scriptingOff) => {
        const frag = document.createDocumentFragment();
        const ctxEl =
          contextNode instanceof Element
            ? contextNode
            : contextNode instanceof ShadowRootImpl && contextNode.host instanceof Element
              ? contextNode.host
              : null;
        const ns = ctxEl ? (ctxEl.namespaceURI ?? HTML_NS) : HTML_NS;
        const localName = ctxEl ? ctxEl.localName || "div" : "div";
        parseFragmentInContext(frag, ns, localName, html, scriptingOff);
        return frag;
      },
      parseDocument: (html) => new DOMParser().parseFromString(html, "text/html"),
      applyDeclarativeShadowRoots: (root) => {
        if (root instanceof DocumentFragmentImpl || root instanceof Element) {
          applyDeclarativeShadowRoots(root);
        }
      },
    },
  });
  const modernEvents = installModernEventIdlGaps({
    Event: KsEvent,
    MouseEvent: KsMouseEvent,
    DeviceMotionEvent: KsDeviceMotionEvent,
    DeviceOrientationEvent: KsDeviceOrientationEvent,
  });
  const pointerCompat = installPointerInputCompat({
    PointerEvent: KsPointerEvent,
    InputEvent: KsInputEvent,
    isSecureContext: true,
    registerResetHook: (reset) => registerNamedDocumentResetHook("pointerInputCompat", reset),
  });
  const livePointerCapture = createLivePointerCaptureController({
    dispatchTrusted: dispatchTrustedEvent,
    PointerEvent: pointerCompat.PointerEvent,
    registerResetHook: (reset) => registerNamedDocumentResetHook("livePointerCapture", reset),
  });
  setPointerDispatchHook(livePointerCapture.hook);
  installPointerCaptureOnElement(Element.prototype, livePointerCapture.manager);
  const viewTransitionsCompat = installViewTransitionsCompat({
    DocumentPrototype: DocumentImpl.prototype,
    DetachedDocumentPrototype: DetachedDocument.prototype,
    ElementPrototype: Element.prototype,
    CSSRuleConstructor: CSSRuleInterface,
    getDocumentElement: () => document.documentElement,
    isDocumentHidden: () => document.hidden,
    createDOMException: (message, name) => new DOMException(message, name),
  });
  const cssAnimationTracker = createCssAnimationTracker();
  registerNamedDocumentResetHook("cssAnimationTracker", () => cssAnimationTracker.clear());
  setAnimationsCollectorHook((root, subtree, webAnimations) =>
    collectAnimations(root, subtree, cssAnimationTracker, webAnimations),
  );
  linkModernCssRuleParents({
    CSSRule: CSSRuleInterface,
    CSSGroupingRule: CSSOM_GLOBALS.CSSGroupingRule,
  });
  const modernLifecycleCompat = installModernLifecycleEvents({
    ButtonPrototype: HTMLButtonElement.prototype,
    PageTransitionEvent: KsPageTransitionEvent,
    BeforeUnloadEvent: KsBeforeUnloadEvent,
    DeviceMotionEvent: KsDeviceMotionEvent,
    DeviceOrientationEvent: KsDeviceOrientationEvent,
    commandHooks: { CommandEvent: modernEvents.CommandEvent },
  });
  currentCommandEventCtor = modernEvents.CommandEvent;
  if (!buttonCommandHookRegistered) {
    buttonCommandHookRegistered = true;
    registerElementClickHook((el) => {
      invokeButtonCommand(el, { CommandEvent: currentCommandEventCtor });
    });
  }
  const mediaPlaybackCompat = installMediaPlaybackCompat();
  const HTMLCanvasElementCtor = HTML_ELEMENT_INTERFACES.HTMLCanvasElement;
  installAllCanvas2DCompat({
    Context2DPrototype: CanvasRenderingContext2DImpl.prototype,
    OffscreenContext2DPrototype: OffscreenCanvasRenderingContext2D.prototype,
    HTMLCanvasElementPrototype: HTMLCanvasElementCtor.prototype,
    exportHooks: {
      flushCanvas: (canvas) => {
        if (canvas instanceof HTMLCanvasElementCtor) flushCanvasCtx(canvas);
      },
      ensureOriginClean: (canvas) => {
        if (canvas instanceof HTMLCanvasElementCtor) ensureCanvasOriginClean(canvas);
      },
      encodePng: (canvas) =>
        canvas instanceof HTMLCanvasElementCtor ? canvasPngBytes(canvas) : null,
      BlobCtor: ksGlobal.Blob,
    },
  });
  const focusHooks = { getActiveModalDialog: () => getTopModalDialog() };
  setFocusContextHooks(focusHooks);
  installFocusManagement({
    HTMLElementProto: HTMLElement.prototype,
    SVGElementProto: SVG_ELEMENT_INTERFACES.SVGElement.prototype,
    DocumentProto: DocumentImpl.prototype,
    ShadowRootProto: ShadowRootImpl.prototype,
    getActiveElement: () => activeElement,
    hooks: focusHooks,
  });
  Object.defineProperty(NodeBase.prototype, "assignedSlot", {
    configurable: true,
    enumerable: true,
    get(this: NodeBase) {
      return resolvedAssignedSlotFor(this._id);
    },
  });
  installSelectionCompat(SelectionImpl.prototype, {
    getDocument: () => document,
  });
  patchStyleSheetProperties({
    styleElementPrototype: HTMLStyleElement.prototype,
    styleSheetPrototype: CSSOM_GLOBALS.StyleSheet.prototype,
  });
  patchDOMQuadCompat(DOMQuad.prototype);
  installSvgGeometryMethods({
    SVGGraphicsElement: SVG_ELEMENT_INTERFACES.SVGGraphicsElement,
    SVGGeometryElement: SVG_ELEMENT_INTERFACES.SVGGeometryElement,
    SVGPathElement: SVG_ELEMENT_INTERFACES.SVGPathElement,
    SVGSVGElement: SVG_ELEMENT_INTERFACES.SVGSVGElement,
  });
  installHtmlDomCompat({
    DocumentPrototype: DocumentImpl.prototype,
    DetachedDocumentPrototype: DetachedDocument.prototype,
    ElementPrototype: Element.prototype,
    HTMLElementPrototype: HTMLElement.prototype,
    SVGElementPrototype: SVG_ELEMENT_INTERFACES.SVGElement.prototype,
    makeHtmlCollection: (getItems) =>
      makeHtmlCollection(() => getItems().filter((el): el is Element => el instanceof Element)),
    isHtmlElement: (value): value is HtmlDomElementLike =>
      value instanceof Element && value.namespaceURI === HTML_NS,
  });
  setFormDataEventConstructor(modernEvents.FormDataEvent);
  setToggleEventConstructor(modernEvents.ToggleEvent);
  const onChildElementInserted = (child: NodeBase) => {
    if (!(child instanceof Element)) return;
    const tag = child.localName;
    if (tag === "details") onDetailsInserted(child);
    else if (tag === "img") onImageInserted(child);
  };
  registerTreeMutationHooks({
    onInsert: (parent, child) => {
      onChildElementInserted(child);
      onSelectTreeMutation(parent, child);
    },
    onInsertBatch: (parent, children) => {
      for (const child of children) onChildElementInserted(child);
      onSelectTreeMutation(parent, children);
    },
    onRemove: (parent, child) => {
      onNodeDisconnectedForPopover(child);
      onNodeDisconnectedForDialog(child);
      livePointerCapture.manager.onNodeDisconnected(child);
      onSelectTreeMutation(parent);
    },
    onAdopt: (node) => {
      if (node instanceof Element && node.localName === "img") {
        onImageInserted(node);
      }
    },
    onChildrenReplaced: (_parent, htmlText) => {
      pruneDisconnectedPopovers();
      pruneDisconnectedDialogs();
      if (/select/i.test(htmlText)) markSelectPresent();
    },
  });
  installEventTargetWhen(KsEventTarget.prototype);
  installEventTargetWhen(Window.prototype);
  finalizeInterface(KsEventTarget, idlInterfaceMeta("EventTarget", { brandOps: true }));
  finalizeObservableInterfaces();
  finalizeInterface(NodeBase, idlInterfaceMeta("Node", BRANDED_NODE));
  // shadow.ts adds attachShadow/shadowRoot/getHTML/setHTMLUnsafe to Element.prototype after
  // html-element.ts runs; finalizeInterface skips members it already wrapped.
  finalizeInterface(Element, idlInterfaceMeta("Element", BRANDED_NODE));
  finalizeInterface(HTMLElement, idlInterfaceMeta("HTMLElement", BRANDED_NODE));
  finalizeInterface(
    KsAnimationTimeline,
    idlInterfaceMeta("AnimationTimeline", { brandAttrs: true }),
  );
  finalizeInterface(
    KsDocumentTimeline,
    idlInterfaceMeta("DocumentTimeline", { parent: KsAnimationTimeline }),
  );
  finalizeInterface(KsAnimationEffect, idlInterfaceMeta("AnimationEffect", { brandOps: true }));
  finalizeInterface(
    KsKeyframeEffect,
    idlInterfaceMeta("KeyframeEffect", { parent: KsAnimationEffect, brandOps: true }),
  );
  finalizeInterface(
    KsAnimation,
    idlInterfaceMeta("Animation", { parent: KsEventTarget, brandOps: true }),
  );
  finalizeInterface(
    ModelContext,
    idlInterfaceMeta("ModelContext", {
      parent: KsEventTarget,
      methodLengths: { getTools: 0, executeTool: 1, waitForToolsUntil: 1 },
      brandOps: true,
      brandAttrs: true,
      promiseOps: ["getTools", "executeTool"],
    }),
  );
  finalizeInterface(Tool, idlInterfaceMeta("Tool", { brandAttrs: true }));
  finalizeInterface(
    CharacterDataNode,
    idlInterfaceMeta("CharacterData", {
      ...BRANDED_NODE,
      strictInstance: true,
    }),
  );
  finalizeInterface(TextNode, idlInterfaceMeta("Text", { ...BRANDED_NODE, strictInstance: true }));
  finalizeInterface(
    CommentNode,
    idlInterfaceMeta("Comment", { ...BRANDED_NODE, strictInstance: true }),
  );
  finalizeInterface(
    DocumentTypeNode,
    idlInterfaceMeta("DocumentType", {
      ...BRANDED_NODE,
      strictInstance: true,
    }),
  );
  finalizeInterface(DocumentFragmentImpl, idlInterfaceMeta("DocumentFragment", BRANDED_NODE));
  finalizeInterface(ShadowRootImpl, idlInterfaceMeta("ShadowRoot", BRANDED_NODE));
  finalizeInterface(AttrCls, idlInterfaceMeta("Attr", { ...BRANDED_NODE, parent: NodeBase }));
  // Handler accessors already carry BRAND_WRAPPED, so install after finalizeInterface.
  finalizeInterface(DetachedDocument, idlInterfaceMeta("Document", BRANDED_NODE));
  installIdlHandlersOn(DetachedDocument.prototype);
  finalizeInterface(XMLDocument, idlInterfaceMeta("XMLDocument"));
  finalizeInterface(
    DOMImplementationCls,
    idlInterfaceMeta("DOMImplementation", { brandOps: true }),
  );
  finalizeInterface(NodeListCls, idlInterfaceMeta("NodeList"));
  finalizeInterface(RadioNodeListCls, idlInterfaceMeta("RadioNodeList"));
  finalizeInterface(HtmlCollectionCls, idlInterfaceMeta("HTMLCollection"));
  finalizeInterface(HTMLFormControlsCollectionCls, idlInterfaceMeta("HTMLFormControlsCollection"));
  finalizeInterface(HTMLOptionsCollectionCls, idlInterfaceMeta("HTMLOptionsCollection"));
  finalizeInterface(
    DOMTokenListCls,
    idlInterfaceMeta("DOMTokenList", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(NamedNodeMapCls, idlInterfaceMeta("NamedNodeMap"));
  finalizeInterface(AbstractRangeImpl, idlInterfaceMeta("AbstractRange", { brandAttrs: true }));
  finalizeInterface(RangeImpl, idlInterfaceMeta("Range", { brandOps: true, brandAttrs: true }));
  finalizeInterface(
    SelectionImpl,
    idlInterfaceMeta("Selection", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(StaticRangeImpl, idlInterfaceMeta("StaticRange", { brandAttrs: true }));
  finalizeInterface(
    TreeWalker,
    idlInterfaceMeta("TreeWalker", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(
    NodeIterator,
    idlInterfaceMeta("NodeIterator", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(
    XPathResult,
    idlInterfaceMeta("XPathResult", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(XPathExpression, idlInterfaceMeta("XPathExpression", { brandOps: true }));
  finalizeInterface(FormData, idlInterfaceMeta("FormData", { brandOps: true }));
  finalizeInterface(XPathEvaluator, idlInterfaceMeta("XPathEvaluator", { brandOps: true }));
  finalizeInterface(MutationObserverImpl, idlInterfaceMeta("MutationObserver", { brandOps: true }));
  finalizeInterface(MutationRecord, idlInterfaceMeta("MutationRecord", { brandAttrs: true }));
  finalizeInterface(DOMParser, idlInterfaceMeta("DOMParser", { brandOps: true }));
  finalizeInterface(XMLSerializer, idlInterfaceMeta("XMLSerializer", { brandOps: true }));
  finalizeInterface(ValidityStateImpl, idlInterfaceMeta("ValidityState", { brandAttrs: true }));
  finalizeInterface(
    DOMRectReadOnly,
    idlInterfaceMeta("DOMRectReadOnly", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(DOMRect, idlInterfaceMeta("DOMRect", { brandOps: true, brandAttrs: true }));
  finalizeInterface(
    DOMRectList,
    idlInterfaceMeta("DOMRectList", { brandOps: true, brandAttrs: true }),
  );
  // The CSSOM interfaces in the pinned IDL. Their members already throw on a
  // foreign receiver; this pins arity, enumerability and accessor names.
  for (const name of [
    "CSSRule",
    "CSSGroupingRule",
    "CSSStyleRule",
    "CSSImportRule",
    "CSSPageRule",
    "CSSMarginRule",
    "CSSNamespaceRule",
    "CSSKeyframeRule",
    "CSSKeyframesRule",
    "MediaList",
    "CSSStyleDeclaration",
    "StyleSheet",
    "CSSStyleSheet",
  ] as const) {
    finalizeInterface(
      CSSOM_GLOBALS[name],
      idlInterfaceMeta(name, { brandOps: true, brandAttrs: true }),
    );
  }
  finalizeInterface(CanvasGradientShim, idlInterfaceMeta("CanvasGradient", { brandOps: true }));
  finalizeInterface(CanvasPatternShim, idlInterfaceMeta("CanvasPattern", { brandOps: true }));
  // The forwarders already check the receiver (canvas2d.ts); this pins
  // name, arity and enumerability.
  finalizeInterface(
    CanvasRenderingContext2DImpl,
    idlInterfaceMeta("CanvasRenderingContext2D", {
      brandOps: true,
      brandAttrs: true,
    }),
  );
  finalizeGeometryInterfaces();
  finalizeCanvasInterfaces();
  finalizeOffscreenCanvasInterfaces();
  finalizeElementInternalsInterfaces();
  finalizeCustomElementRegistryInterface();
  const miscApis = installMiscWebApiIdlGaps({
    AbstractRange: AbstractRangeImpl,
    Range: RangeImpl,
    StaticRange: StaticRangeImpl,
  });
  const touchDataTransferCompat = installTouchDataTransferCompat({
    TouchEvent: KsTouchEvent,
    Touch: miscApis.Touch,
    DragEvent: KsDragEvent,
  });
  finalizeInterface(
    touchDataTransferCompat.DataTransfer,
    idlInterfaceMeta("DataTransfer", { brandOps: true }),
  );
  finalizeInterface(
    touchDataTransferCompat.DataTransferItem,
    idlInterfaceMeta("DataTransferItem", { brandOps: true }),
  );
  finalizeInterface(
    touchDataTransferCompat.DataTransferItemList,
    idlInterfaceMeta("DataTransferItemList", { brandOps: true }),
  );

  const bag = {
    document,
    window,
    eventHandlerNames: {
      global: GLOBAL_EVENT_HANDLERS,
      window: WINDOW_EVENT_HANDLERS,
      all: ALL_EVENT_HANDLERS,
    },
    Window,
    Event: KsEvent,
    CustomEvent: KsCustomEvent,
    SubmitEvent: KsSubmitEvent,
    FormData,
    UIEvent: KsUIEvent,
    FocusEvent: KsFocusEvent,
    WheelEvent: KsWheelEvent,
    CompositionEvent: KsCompositionEvent,
    InputEvent: pointerCompat.InputEvent,
    MouseEvent: KsMouseEvent,
    PointerEvent: pointerCompat.PointerEvent,
    KeyboardEvent: KsKeyboardEvent,
    HashChangeEvent: KsHashChangeEvent,
    PopStateEvent: KsPopStateEvent,
    PageTransitionEvent: modernLifecycleCompat.PageTransitionEvent,
    TransitionEvent: KsTransitionEvent,
    AnimationEvent: KsAnimationEvent,
    Animation: KsAnimation,
    ...CSS_ANIMATIONS_INTERFACES,
    AnimationEffect: KsAnimationEffect,
    KeyframeEffect: KsKeyframeEffect,
    AnimationTimeline: KsAnimationTimeline,
    DocumentTimeline: KsDocumentTimeline,
    AnimationPlaybackEvent: KsAnimationPlaybackEvent,
    ErrorEvent: KsErrorEvent,
    PromiseRejectionEvent: KsPromiseRejectionEvent,
    BeforeUnloadEvent: modernLifecycleCompat.BeforeUnloadEvent,
    DeviceMotionEvent: modernLifecycleCompat.DeviceMotionEvent,
    DeviceMotionEventAcceleration: KsDeviceMotionEventAcceleration,
    DeviceMotionEventRotationRate: KsDeviceMotionEventRotationRate,
    DeviceOrientationEvent: modernLifecycleCompat.DeviceOrientationEvent,
    DragEvent: touchDataTransferCompat.DragEvent,
    DataTransfer: touchDataTransferCompat.DataTransfer,
    DataTransferItem: touchDataTransferCompat.DataTransferItem,
    DataTransferItemList: touchDataTransferCompat.DataTransferItemList,
    ClipboardEvent: touchDataTransferCompat.ClipboardEvent,
    MessageEvent: KsMessageEvent,
    StorageEvent: KsStorageEvent,
    ToolActivatedEvent: KsToolActivatedEvent,
    ToolCancelEvent: KsToolCancelEvent,
    TextEvent: KsTextEvent,
    TouchEvent: touchDataTransferCompat.TouchEvent,
    ...modernEvents,
    Element,
    HTMLElement,
    ...HTML_ELEMENT_INTERFACES,
    htmlElementInterfaces: HTML_ELEMENT_INTERFACES,
    ...SVG_ELEMENT_INTERFACES,
    svgElementInterfaces: SVG_ELEMENT_INTERFACES,
    svgTypes: SVG_TYPES,
    ...MEDIA_IDL_INTERFACES,
    VTTCue: mediaPlaybackCompat.VTTCue,
    ...NAVIGATION_INTERFACES,
    ...MEDIA_QUERY_CSSOM_INTERFACES,
    ...VIEW_TRANSITIONS_INTERFACES,
    Node: NodeBase,
    EventTarget: KsEventTarget,
    CloseWatcher,
    Observable,
    Subscriber,
    Text: TextNode,
    Comment: CommentNode,
    CharacterData: CharacterDataNode,
    ProcessingInstruction: coreDomInterfaces.ProcessingInstruction,
    CDATASection: coreDomInterfaces.CDATASection,
    DOMStringList: coreDomInterfaces.DOMStringList,
    HTMLAllCollection: coreDomInterfaces.HTMLAllCollection,
    Document: DetachedDocument,
    XMLDocument,
    DocumentType: DocumentTypeNode,
    DOMImplementation: DOMImplementationCls,
    HTMLCollection: HtmlCollectionCls,
    HTMLFormControlsCollection: HTMLFormControlsCollectionCls,
    HTMLOptionsCollection: HTMLOptionsCollectionCls,
    RadioNodeList: RadioNodeListCls,
    NodeList: NodeListCls,
    DocumentFragment: DocumentFragmentImpl,
    ShadowRoot: ShadowRootImpl,
    DOMTokenList: DOMTokenListCls,
    NamedNodeMap: NamedNodeMapCls,
    ModelContext,
    Tool,
    MutationObserver: MutationObserverImpl,
    MutationRecord,
    DOMParser,
    XMLSerializer,
    Sanitizer: sanitizerApi.Sanitizer,
    sanitizeTree,
    installTextEncodingShims,
    CSSStyleSheet: CSSStyleSheetCtor,
    CSSRule: CSSRuleInterface,
    ...(CSSOM_GLOBALS as Omit<typeof CSSOM_GLOBALS, "CSSStyleSheet" | "CSSRule">),
    ...CSS_TYPED_OM_GLOBALS,
    Path2D,
    CanvasRenderingContext2D: CanvasRenderingContext2DImpl,
    CanvasGradient: CanvasGradientShim,
    CanvasPattern: CanvasPatternShim,
    TextMetrics: TextMetricsImpl,
    ImageData: ImageDataImpl,
    OffscreenCanvas,
    OffscreenCanvasRenderingContext2D,
    ImageBitmapRenderingContext,
    DOMPointReadOnly,
    DOMPoint,
    DOMQuad,
    DOMMatrixReadOnly,
    DOMMatrix,
    WebKitCSSMatrix: DOMMatrix,
    ElementInternals,
    CustomStateSet,
    attachElementInternals,
    createElementInternals,
    CustomElementRegistry,
    createGlobalCustomElementRegistry,
    isValidCustomElementName,
    getNodeCustomElementRegistry,
    setNodeCustomElementRegistry,
    wrapHtmlElementConstructor,
    createMatchMedia,
    evaluateMediaQueryList,
    ...miscApis,
    queueReport,
    DOMRect,
    DOMRectReadOnly,
    DOMRectList,
    AbstractRange: AbstractRangeImpl,
    Range: RangeImpl,
    StaticRange: StaticRangeImpl,
    Selection: SelectionImpl,
    getSelection: getSelection,
    Attr: AttrCls,
    ValidityState: ValidityStateImpl,
    NodeFilter,
    TreeWalker,
    NodeIterator,
    XPathResult,
    XPathExpression,
    XPathEvaluator,
    setReadyState: (s: unknown) => {
      if (s === "loading" || s === "interactive" || s === "complete") {
        setReadyState(s);
      }
    },
    drainCookieWrites: () => {
      if (cookieWrites.length === 0) return [];
      const out = cookieWrites.slice();
      cookieWrites.length = 0;
      return out;
    },
    setCookieString: (s: string) => {
      setCookieString(s);
    },
    nodeFor: (id: number) => nodeFor(id),
    notifyImageResults: (nodeIds: Iterable<unknown> | null | undefined, ok: boolean) =>
      notifyImageResults(nodeIds, ok),
    notifyStylesheetResults: (url: string, ok: boolean) => notifyStylesheetResults(url, ok),
    getActiveElement: () => activeElement,
    drainCdpMutations: () => {
      if (cdpMutations.length === 0) return [];
      const out = cdpMutations.slice();
      cdpMutations.length = 0;
      return out;
    },
    __ks_dispatchTrustedEvent: dispatchTrustedEvent,
    getEffectivePointerCaptureTarget: (pointerId: number) =>
      livePointerCapture.manager.getPendingCaptureTarget(pointerId) ??
      livePointerCapture.manager.getActiveCaptureTarget(pointerId),
    __ks_notifyUserActivation: notifyCloseWatcherUserActivation,
    __ks_processCloseRequest: processCloseWatcherCloseRequest,
    __ks_activateLabel: activateLabel,
    __ks_commitTextChange: (target: unknown) => {
      if (target instanceof Element) fireChangeOnFocusLoss(target);
    },
    applyDeclarativeShadowRoots: () =>
      applyDeclarativeShadowRoots(document, undefined, startupScan.shadowTemplates),
    startupScan,
    // Its accessors print as native through their shared source (window.ts), so
    // markEngineFunctions skips it.
    namedPropertiesObject: namedPropertiesObject(),
    installCssNamespace,
    cssEscape,
    registerProperty: viewTransitionsCompat.registerProperty,
    installDeviceEventHandlers,
    cssAnimationTracker,
    computeAccessibleName,
    computeAccessibleRole,
    computeImplicitRole,
  };

  finalizeGeneratedInterfaces(bag, CSS_TYPED_OM_WEBIDL);

  for (const name of Object.keys(
    HTML_ELEMENT_INTERFACES,
  ) as (keyof typeof HTML_ELEMENT_INTERFACES)[]) {
    finalizeInterface(HTML_ELEMENT_INTERFACES[name], idlInterfaceMeta(name, BRANDED_NODE));
  }

  installWebIdlBindingPatches(ksGlobalByKey, {
    interfaces: bag,
    namedPropertiesObject: Object.getPrototypeOf(ksGlobal),
    patchDOMException: true,
    patchAllowResizable: true,
  });

  installFastpath(document);
  // DocumentImpl inherits a hasInstance that accepts any node, so page guards
  // like `span instanceof document.constructor` misfired. Point the constructor
  // at the Document interface; an own property fails webidl.ts's brand check.
  // https://html.spec.whatwg.org/multipage/dom.html#the-document-object
  Object.defineProperty(DocumentImpl.prototype, "constructor", {
    value: DetachedDocument,
    writable: true,
    enumerable: false,
    configurable: true,
  });

  return bag;
};

/** True for real DOM node instances from this shim, never plain duck-typed objects. */
export function isDomNode(value: unknown): boolean {
  if (value === null || typeof value !== "object") return false;
  return (
    NodeBase.prototype.isPrototypeOf(value) ||
    AttrCls.prototype.isPrototypeOf(value) ||
    DetachedDocument.prototype.isPrototypeOf(value) ||
    ParsedElement.prototype.isPrototypeOf(value) ||
    ParsedFragment.prototype.isPrototypeOf(value) ||
    ParsedDocument.prototype.isPrototypeOf(value)
  );
}

/** Builds the per-navigation DOM globals and PageScript hooks over the supplied wasm DOM. */
export const buildDocument: (
  dom: DomHandle,
  opts: BuildDocumentOpts,
) => ReturnType<typeof buildDocumentBody> = buildDocumentBody;

export {
  listModelContextTools,
  stopModelContextToolWatch,
  callModelContextTool,
  cancelModelContextTool,
  setModelContextTaskScheduler,
} from "./model-context.js";
export { setControlValueAsUser } from "./user-control.js";
export { decodeHtmlBytes } from "./html-encoding.js";
export { xmlDocumentFromHandle } from "./parser.js";
export { parseUrlForNode } from "./text-encoding.js";
export {
  detachedWrapperStats,
  setWrapperSweepScheduler,
  sweepDetachedWrappers,
} from "./detached-wrappers.js";
export { setAnimationTaskScheduler } from "./animations.js";
export { resetInlineHandlerHydration, setInlineHandlerGate } from "./element/event-handlers.js";
export {
  ACTIVATION_EVENT_TYPES,
  activationListenerNodeIds,
  setEventListenerGate,
} from "./events/dispatch.js";
