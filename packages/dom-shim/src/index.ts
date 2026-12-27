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
  DOCUMENT_NODE,
  DOCTYPE_NODE,
  DOCUMENT_FRAGMENT_NODE,
  HTML_NS,
  SVG_NS,
} from "./constants.js";
import { dispatchTrustedEvent } from "./events/dispatch.js";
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
  setMakeTreeCollection,
  setMakeDOMTokenList,
  setMakeNamedNodeMap,
  setAdoptionStep,
  setNamedAccess,
  setCloneSteps,
  setParseFragmentInContext,
  setDocumentId,
  setScopedQueries,
} from "./state.js";
import { MutationRecord, MutationObserverImpl } from "./mutations/observer.js";
import {
  KsEventTarget,
  NodeBase,
  CharacterDataNode,
  TextNode,
  CommentNode,
  DocumentTypeNode,
  GenericNode,
  applyNodeInfo,
  SHARED_TEXT_INFO,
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
  SVG_INTERFACES,
  ValidityStateImpl,
  resolveElementClass,
  adoptControlState,
  runCloneSteps,
  runCloneStepsDeep,
  parseFragmentInContext,
  installIdlHandlersOn,
  InternalElementCtorToken,
  notifyImageResults,
  notifyStylesheetResults,
  applyDeclarativeShadowRoots,
  DOMRect,
  DOMRectReadOnly,
  DOMRectList,
} from "./element/index.js";
import { activateLabel, fireChangeOnFocusLoss } from "./element/element.js";
import {
  AbstractRangeImpl,
  RangeImpl,
  StaticRangeImpl,
  SelectionImpl,
  getSelection,
} from "./range.js";
import { DocumentImpl, DOMImplementationCls, DetachedDocument, XMLDocument } from "./document.js";
import { CaretPosition } from "./caret-position.js";
import { DOMParser, ParsedDocument, ParsedElement, ParsedFragment } from "./parser.js";
import { XMLSerializer } from "./xml-serializer.js";
import { NodeFilter, TreeWalker, NodeIterator } from "./traversal.js";
import { XPathEvaluator, XPathExpression, XPathResult } from "./xpath.js";
import { ElementInternalsImpl } from "./element-internals.js";
import { FormData } from "./form-data.js";
import "./record.js";
// UA <select> dropdown overlay — installs ksInternals.toggleSelectDropdown
// for page-script's click default action.
import "./select-dropdown.js";
import { revealInitialListboxSelections } from "./element/forms/select.js";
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
  makeTreeCollection,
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
} from "./canvas2d.js";
import {
  cache,
  liveWrapper,
  weakWrappers,
  inputState,
  optionSelected,
  selectionState,
  customValidity,
  elemNs,
  fragmentIds,
  hasParsedHandle,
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
} from "./animations.js";

// nodePeek bypasses fastpath revalidation, so capture its intrinsics before page scripts run.
const peekMapGet = Map.prototype.get;
const peekHasOwn = Object.prototype.hasOwnProperty;
const peekApply = Reflect.apply;
const peekGopd = Object.getOwnPropertyDescriptor;

// SVG elements that keep the HTML interface of their name when they come from markup. Following
// links and running scripts relies on the members of that.
const SHARED_SVG_TAGS = new Set(["a", "script", "style", "title"]);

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
// A sanitizer reads these of a form in two ways, and drops the form if a control has the name of
// one. In a parsed document the control comes first, as walks go by parents and siblings only.
const CHECKED_MEMBERS = new Set([
  "attributes",
  "childNodes",
  "getAttributeNode",
  "hasChildNodes",
  "insertBefore",
  "nodeName",
  "removeAttribute",
  "removeAttributeNode",
  "removeChild",
  "setAttribute",
  "textContent",
]);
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

const NODE_IDENTITY_MISSING = -1;
const NODE_IDENTITY_BUSY = -2;
const NODE_IDENTITY_TEXT = -3;
const NODE_IDENTITY_SHADOW_ROOT = -4;
const NODE_IDENTITY_DOCUMENT = -5;

const SHARED_SHADOW_ROOT_INFO: KsNodeIdentity = Object.freeze({
  nodeType: DOCUMENT_FRAGMENT_NODE,
  nodeName: "#document-fragment",
  localName: "",
  nodeValue: "",
});
const SHARED_DOCUMENT_INFO: KsNodeIdentity = Object.freeze({
  nodeType: DOCUMENT_NODE,
  nodeName: "#document",
  localName: "",
  nodeValue: "",
});

interface KnownTagEntry {
  readonly info: KsNodeIdentity;
  readonly cls: ReturnType<typeof resolveElementClass>;
  readonly isNamedAccess: boolean;
}

let cachedTagTableSource = "";
let cachedTagEntries: Array<KnownTagEntry | undefined> = [];

function loadKnownTagEntries(table: string): Array<KnownTagEntry | undefined> {
  if (table === cachedTagTableSource && cachedTagEntries.length > 0) return cachedTagEntries;
  const sep = table.indexOf("|");
  const htmlPart = sep < 0 ? table : table.slice(0, sep);
  const svgPart = sep < 0 ? "" : table.slice(sep + 1);
  const entries: Array<KnownTagEntry | undefined> = [undefined];
  if (htmlPart.length > 0) {
    for (const localName of htmlPart.split(",")) {
      const info: KsNodeIdentity = Object.freeze({
        nodeType: ELEMENT_NODE,
        nodeName: localName.toUpperCase(),
        localName,
        nodeValue: "",
      });
      entries.push({
        info,
        cls: resolveElementClass(localName, HTML_NS),
        isNamedAccess: localName === "form" || localName === "select",
      });
    }
  }
  if (svgPart.length > 0) {
    for (const localName of svgPart.split(",")) {
      const info: KsNodeIdentity = Object.freeze({
        nodeType: ELEMENT_NODE,
        nodeName: localName,
        localName,
        nodeValue: "",
        namespaceURI: SVG_NS,
      });
      const markupNs = SHARED_SVG_TAGS.has(localName) ? HTML_NS : SVG_NS;
      entries.push({
        info,
        cls: resolveElementClass(localName, markupNs),
        isNamedAccess: false,
      });
    }
  }
  cachedTagTableSource = table;
  cachedTagEntries = entries;
  return entries;
}

let protoPatched = false;

function installPrototypeSurface(): void {
  if (protoPatched) return;
  for (const cls of [CharacterDataNode, DocumentTypeNode]) {
    installAsOwn(cls, NodeBase.prototype, CHILD_NODE_METHODS);
  }
  for (const cls of [DocumentImpl, DocumentFragmentImpl]) {
    installAsOwn(cls, NodeBase.prototype, PARENT_NODE_METHODS);
  }
  installAsOwn(HTMLElement, Element.prototype, ["click", "focus", "blur"]);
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

  installEventTargetWhen(KsEventTarget.prototype);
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
    ElementInternalsImpl,
    idlInterfaceMeta("ElementInternals", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(
    DOMRectReadOnly,
    idlInterfaceMeta("DOMRectReadOnly", { brandOps: true, brandAttrs: true }),
  );
  finalizeInterface(DOMRect, idlInterfaceMeta("DOMRect", { brandOps: true, brandAttrs: true }));
  finalizeInterface(
    CaretPosition,
    idlInterfaceMeta("CaretPosition", { brandOps: true, brandAttrs: true }),
  );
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

  for (const name of Object.keys(
    HTML_ELEMENT_INTERFACES,
  ) as (keyof typeof HTML_ELEMENT_INTERFACES)[]) {
    finalizeInterface(HTML_ELEMENT_INTERFACES[name], idlInterfaceMeta(name, BRANDED_NODE));
  }
  for (const [name, svgClass] of Object.entries(SVG_INTERFACES)) {
    const isElement = Element.prototype.isPrototypeOf(svgClass.prototype);
    if (isElement) finalizeInterface(svgClass, { name, ...BRANDED_NODE });
  }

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

  protoPatched = true;
}

const buildDocumentBody = function buildDocument(dom: DomHandle, opts: BuildDocumentOpts) {
  initState(dom, opts.pageUrl, opts.initialCookieString, opts);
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
      const isParsed = hasParsedHandle(t);
      const list: unknown = Reflect.get(t, "elements", receiver);
      const len = Number(Reflect.get(Object(list), "length")) || 0;
      for (let i = 0; i < len; i++) {
        const el: unknown = Reflect.get(Object(list), i);
        if (!(el instanceof Element)) continue;
        for (const key of ["id", "name"]) {
          const name = isParsed ? el.getAttribute(key) : elementAttributes.get.call(el, key);
          if (name) next.add(name);
        }
      }
      names = next;
      namesSeq = seq;
      return names;
    };
    // The control or RadioNodeList a supported name reads, else undefined.
    const namedOverride = (t: Element, prop: string, receiver: unknown): unknown => {
      if (resolving || prop === "" || prop[0] === "_") return undefined;
      if (isArrayIndex(prop)) return undefined;
      if (isFormOwnMember(prop) && !(CHECKED_MEMBERS.has(prop) && hasParsedHandle(t))) {
        return undefined;
      }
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
    if (isForm && !hasParsedHandle(node)) fastpathMarkSpecial(node._id);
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

  const readIdentity = (nodeId: number): KsNodeIdentity | null => {
    let info;
    try {
      info = dom.nodeIdentity(nodeId);
    } catch {
      return null;
    }
    if (!info) return null;
    info.nodeName = internName(info.nodeName);
    info.localName = internName(info.localName);
    return info.nodeType === ELEMENT_NODE ? sharedElementIdentity(info) : info;
  };

  const knownTags =
    typeof dom.nodeIdentityCode === "function" && typeof dom.identityTagTable === "function"
      ? loadKnownTagEntries(dom.identityTagTable())
      : null;

  const wrapByIdentityCode = (nodeId: number): NodeBase | null | undefined => {
    if (!knownTags) return undefined;
    let code: number;
    try {
      code = dom.nodeIdentityCode(nodeId);
    } catch {
      return null;
    }
    if (code === NODE_IDENTITY_MISSING || code === NODE_IDENTITY_BUSY) return null;
    if (code > 0) {
      const entry = knownTags[code];
      if (!entry) return undefined;
      if (fragmentIds.size > 0 && fragmentIds.has(nodeId)) {
        return new DocumentFragmentImpl(nodeId, entry.info);
      }
      const elemNsEntry = elemNs.size > 0 ? elemNs.get(nodeId) : undefined;
      if (elemNsEntry) {
        const Cls = resolveElementClass(entry.info.localName, elemNsEntry.ns);
        const el = new Cls(nodeId, entry.info, InternalElementCtorToken);
        return elemNsEntry.ns === HTML_NS && entry.isNamedAccess
          ? makeNamedAccessProxy(el, entry.info.localName)
          : el;
      }
      const el = new entry.cls(nodeId, entry.info, InternalElementCtorToken);
      return entry.isNamedAccess ? makeNamedAccessProxy(el, entry.info.localName) : el;
    }
    if (code === NODE_IDENTITY_TEXT) {
      let text: string;
      try {
        text = dom.textContent(nodeId);
      } catch {
        return null;
      }
      return new TextNode(nodeId, SHARED_TEXT_INFO, text);
    }
    if (code === NODE_IDENTITY_SHADOW_ROOT) {
      return mintShadowRoot(nodeId, SHARED_SHADOW_ROOT_INFO);
    }
    if (code === NODE_IDENTITY_DOCUMENT) {
      return new GenericNode(nodeId, SHARED_DOCUMENT_INFO);
    }
    return undefined;
  };

  function nodeFor(nodeId: number, identity?: KsNodeIdentity): NodeBase | null {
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
    if (!cached && identity === undefined && knownTags) {
      const fast = wrapByIdentityCode(nodeId);
      if (fast === null) return null;
      if (fast !== undefined) {
        fast._typeCheckSeq = ksState().mutationSeq | 0;
        cache.set(nodeId, fast);
        return fast;
      }
    }
    const info = identity ?? readIdentity(nodeId);
    if (!info) {
      evictCachedNode(nodeId);
      return null;
    }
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
      if (fragmentIds.size > 0 && fragmentIds.has(nodeId)) {
        node = new DocumentFragmentImpl(nodeId, info);
      } else {
        const elemNsEntry = elemNs.size > 0 ? elemNs.get(nodeId) : undefined;
        const isSvgMarkup = info.namespaceURI === SVG_NS && !SHARED_SVG_TAGS.has(info.localName);
        const markupNs = isSvgMarkup ? SVG_NS : HTML_NS;
        const elemNsValue = elemNsEntry ? elemNsEntry.ns : markupNs;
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
  setNamedAccess(makeNamedAccessProxy);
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

  installPrototypeSurface();
  setMakeNodeList(makeNodeList);
  setMakeHtmlCollection(makeHtmlCollection);
  setMakeChildrenCollection(makeChildrenCollection);
  setMakeTreeCollection(makeTreeCollection);
  setMakeDOMTokenList(makeDOMTokenList);
  setMakeNamedNodeMap(makeNamedNodeMap);
  setCloneSteps(runCloneSteps, runCloneStepsDeep);
  setAdoptionStep(adoptControlState);
  setParseFragmentInContext(parseFragmentInContext);
  setDocumentId(DOCUMENT_ID);
  setScopedQueries(scopedQuerySelector, scopedQuerySelectorAll);

  const document = new DocumentImpl();
  cache.set(DOCUMENT_ID, document);
  setDocumentImpl(document);

  const { window, Window } = installWindow(document);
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

  installEventTargetWhen(Window.prototype);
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
    InputEvent: KsInputEvent,
    MouseEvent: KsMouseEvent,
    PointerEvent: KsPointerEvent,
    KeyboardEvent: KsKeyboardEvent,
    HashChangeEvent: KsHashChangeEvent,
    PopStateEvent: KsPopStateEvent,
    PageTransitionEvent: KsPageTransitionEvent,
    TransitionEvent: KsTransitionEvent,
    AnimationEvent: KsAnimationEvent,
    Animation: KsAnimation,
    AnimationEffect: KsAnimationEffect,
    KeyframeEffect: KsKeyframeEffect,
    AnimationTimeline: KsAnimationTimeline,
    DocumentTimeline: KsDocumentTimeline,
    AnimationPlaybackEvent: KsAnimationPlaybackEvent,
    ErrorEvent: KsErrorEvent,
    PromiseRejectionEvent: KsPromiseRejectionEvent,
    BeforeUnloadEvent: KsBeforeUnloadEvent,
    DeviceMotionEvent: KsDeviceMotionEvent,
    DeviceMotionEventAcceleration: KsDeviceMotionEventAcceleration,
    DeviceMotionEventRotationRate: KsDeviceMotionEventRotationRate,
    DeviceOrientationEvent: KsDeviceOrientationEvent,
    DragEvent: KsDragEvent,
    MessageEvent: KsMessageEvent,
    StorageEvent: KsStorageEvent,
    ToolActivatedEvent: KsToolActivatedEvent,
    ToolCancelEvent: KsToolCancelEvent,
    TextEvent: KsTextEvent,
    TouchEvent: KsTouchEvent,
    Element,
    HTMLElement,
    ...HTML_ELEMENT_INTERFACES,
    htmlElementInterfaces: HTML_ELEMENT_INTERFACES,
    svgInterfaces: SVG_INTERFACES,
    Node: NodeBase,
    EventTarget: KsEventTarget,
    Observable,
    Subscriber,
    Text: TextNode,
    Comment: CommentNode,
    CharacterData: CharacterDataNode,
    ProcessingInstruction: TextNode,
    CDATASection: TextNode,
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
    CSSStyleSheet: CSSStyleSheetCtor,
    CSSRule: CSSRuleInterface,
    ...(CSSOM_GLOBALS as Omit<typeof CSSOM_GLOBALS, "CSSStyleSheet" | "CSSRule">),
    ...CSS_TYPED_OM_GLOBALS,
    Path2D,
    CanvasRenderingContext2D: CanvasRenderingContext2DImpl,
    CanvasGradient: CanvasGradientShim,
    CanvasPattern: CanvasPatternShim,
    DOMRect,
    DOMRectReadOnly,
    DOMRectList,
    SVGRect: DOMRect,
    CaretPosition,
    AbstractRange: AbstractRangeImpl,
    Range: RangeImpl,
    StaticRange: StaticRangeImpl,
    Selection: SelectionImpl,
    getSelection: getSelection,
    Attr: AttrCls,
    ValidityState: ValidityStateImpl,
    ElementInternals: ElementInternalsImpl,
    NodeFilter,
    TreeWalker,
    NodeIterator,
    XPathResult,
    XPathExpression,
    XPathEvaluator,
    setReadyState: (s: unknown) => {
      if (s === "loading" || s === "interactive" || s === "complete") {
        setReadyState(s);
        if (s === "interactive" && startupScan.sizedSelects) {
          revealInitialListboxSelections(startupScan.sizedSelects);
        }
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
  };

  finalizeGeneratedInterfaces(bag, CSS_TYPED_OM_WEBIDL);

  installFastpath(document);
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
export { parseFrameDocument, wrapXmlDocument } from "./parser.js";
export { pageNodeId } from "./registries.js";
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
