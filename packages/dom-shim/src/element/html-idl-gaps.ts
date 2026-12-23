// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Installs the HTML element IDL members the generated ledger still reports as gaps, and wraps
// HTMLElement so it shares the shim prototype while inheriting directly from Element.

import { MAX_NODE_ANCESTOR_HOPS } from "../constants.js";
import { nodeScrollInfoSafe } from "../layout/scroll.js";
import { customValidity, formBehindProxy } from "../registries.js";
import { makeDOMTokenList, makeHtmlCollection, pageUrl } from "../state.js";
import { parseUrlForNode } from "../text-encoding.js";
import type { DOMTokenListCls, HtmlCollectionCls } from "../collections.js";
import { elementAttributes, type Element } from "./element.js";
import { isDisabledInFormContext, resolveFormOwner } from "./forms/listed.js";
import { makeValidityState } from "./forms/validity.js";
import { defineHTMLClass } from "./html-element.js";
import { htmlTagOf } from "./html-tag.js";
import { asciiLowercaseFast, htmlParseInteger } from "./reflect.js";

// The interfaces whose gaps this module installs. The parent wiring passes its interface map.
export interface HtmlIdlGapClasses {
  NodeBase: { readonly prototype: object };
  Element: { readonly prototype: object };
  HTMLElement: { readonly prototype: object };
  HTMLDialogElement: { readonly prototype: object };
  HTMLSelectElement: { readonly prototype: object };
  HTMLObjectElement: { readonly prototype: object };
  HTMLLinkElement: { readonly prototype: object };
  HTMLScriptElement: { readonly prototype: object };
  HTMLStyleElement: { readonly prototype: object };
  HTMLDataListElement: { readonly prototype: object };
  HTMLMapElement: { readonly prototype: object };
  HTMLAnchorElement: { readonly prototype: object };
  HTMLAreaElement: { readonly prototype: object };
  HTMLBaseElement: { readonly prototype: object };
  HTMLFormElement: { readonly prototype: object };
  HTMLOutputElement: { readonly prototype: object };
  HTMLEmbedElement: { readonly prototype: object };
  HTMLIFrameElement: { readonly prototype: object };
  HTMLFrameElement: { readonly prototype: object };
  HTMLInputElement: { readonly prototype: object };
  HTMLImageElement: { readonly prototype: object };
  HTMLMarqueeElement: { readonly prototype: object };
}

export interface WrapHtmlElementOptions {
  readonly htmlInterfaces: readonly unknown[];
  readonly ctorTagNames: WeakMap<object, string>;
  readonly createElementNoUpgrade: () => ((tag: string) => object | null) | undefined;
}

// <selectedcontent> is an HTML element with no members of its own; the class exists so the
// interface inherits HTMLElement like every other HTML interface.
export const HTMLSelectedContentElement = defineHTMLClass("HTMLSelectedContentElement");

// A DOM collection walk stops here, so a hostile tree cannot exhaust the stack or the CPU.
const MAX_DESCENDANT_NODES = 100_000;

// Copy an accessor or method from a parent prototype so it becomes an own member of `targetProto`.
// WebIDL attributes are enumerable accessors; methods are writable data properties. readonlyOnly
// drops the setter of an attribute the target interface declares readonly.
function copyOwnDescriptor(
  targetProto: object,
  sourceProto: object,
  name: string,
  opts?: { readonlyOnly?: boolean },
): void {
  const source = Object.getOwnPropertyDescriptor(sourceProto, name);
  if (!source) return;
  const target: PropertyDescriptor = { enumerable: true, configurable: true };
  if (source.get || source.set) {
    target.get = source.get;
    if (!opts?.readonlyOnly) target.set = source.set;
  } else {
    target.value = source.value;
    target.writable = true;
  }
  Object.defineProperty(targetProto, name, target);
}

function defineReadonlyGetter(
  proto: object,
  name: string,
  getter: (this: Element) => unknown,
): void {
  Object.defineProperty(proto, name, {
    enumerable: true,
    configurable: true,
    get: getter,
  });
}

function defineMethod(proto: object, name: string, fn: Function): void {
  Object.defineProperty(proto, name, {
    enumerable: true,
    configurable: true,
    writable: true,
    value: fn,
  });
}

// https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes
function defineStringAttr(proto: object, prop: string, attr: string): void {
  Object.defineProperty(proto, prop, {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      return elementAttributes.get.call(this, attr) ?? "";
    },
    set(this: Element, value: unknown) {
      elementAttributes.set.call(this, attr, String(value));
    },
  });
}

function defineBooleanAttr(proto: object, prop: string, attr: string): void {
  Object.defineProperty(proto, prop, {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      return elementAttributes.has.call(this, attr);
    },
    set(this: Element, value: unknown) {
      if (value) elementAttributes.set.call(this, attr, "");
      else elementAttributes.remove.call(this, attr);
    },
  });
}

// Mirrors defineReflectedUnsignedLong in reflect.ts: negative and invalid reads fall back to the
// default, and a setter value above the long range stores the default instead.
function defineUnsignedLongAttr(proto: object, prop: string, attr: string, def: number): void {
  Object.defineProperty(proto, prop, {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      const raw = elementAttributes.get.call(this, attr);
      if (raw == null) return def;
      const n = htmlParseInteger(raw);
      return n == null || n < 0 ? def : n;
    },
    set(this: Element, value: unknown) {
      const u = Number(value) >>> 0;
      const n = u > 2147483647 ? def : u;
      elementAttributes.set.call(this, attr, String(n));
    },
  });
}

// Missing and invalid values read as the empty string; the setter keeps what the page wrote.
// https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes
function defineEnumAttr(
  proto: object,
  prop: string,
  attr: string,
  keywords: readonly string[],
): void {
  const lookup = new Set(keywords.map(asciiLowercaseFast));
  Object.defineProperty(proto, prop, {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      const raw = elementAttributes.get.call(this, attr);
      if (raw == null) return "";
      const lc = asciiLowercaseFast(String(raw));
      return lookup.has(lc) ? lc : "";
    },
    set(this: Element, value: unknown) {
      elementAttributes.set.call(this, attr, String(value));
    },
  });
}

// `blocking` is [SameObject] and [PutForwards=value]: one cached DOMTokenList per element, and an
// assignment forwards to its value.
// https://html.spec.whatwg.org/#dom-blocking
const BLOCKING_SUPPORTED: ReadonlySet<string> = new Set(["render"]);
const blockingCache = new WeakMap<object, DOMTokenListCls>();

function defineBlockingTokenList(proto: object): void {
  Object.defineProperty(proto, "blocking", {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      let list = blockingCache.get(this);
      if (!list) {
        list = makeDOMTokenList(
          () => (this.hasAttribute("blocking") ? (this.getAttribute("blocking") ?? "") : null),
          (next: string) => this.setAttribute("blocking", next),
          BLOCKING_SUPPORTED,
        );
        blockingCache.set(this, list);
      }
      return list;
    },
    set(this: Element, value: unknown) {
      this.setAttribute("blocking", String(value));
    },
  });
}

// The pointer-capture handlers HTMLElement declares but the shim's shared handler list omits.
// Semantics match event-handlers.ts: the stored function is returned, a function installs a
// bubbling listener, and any other value clears the handler.
interface HandlerSlot {
  readonly fn: Function;
  readonly wrapper: (this: unknown, event: unknown) => unknown;
}

const pointerHandlerSlots = new WeakMap<object, Map<string, HandlerSlot>>();

function eventHandlerReceiver(value: unknown): object {
  if (value === null || (typeof value !== "object" && typeof value !== "function")) {
    throw new TypeError("Illegal invocation");
  }
  return value;
}

function callListenerMethod(
  target: object,
  name: "addEventListener" | "removeEventListener",
  type: string,
  listener: (this: unknown, event: unknown) => unknown,
): void {
  const method: unknown = Reflect.get(target, name);
  if (typeof method === "function") Reflect.apply(method, target, [type, listener, false]);
}

function defineEventHandler(proto: object, propName: string, eventType: string): void {
  Object.defineProperty(proto, propName, {
    enumerable: true,
    configurable: true,
    get(this: unknown) {
      const target = eventHandlerReceiver(this);
      const entry = pointerHandlerSlots.get(target)?.get(eventType);
      return entry ? entry.fn : null;
    },
    set(this: unknown, value: unknown) {
      const target = eventHandlerReceiver(this);
      let slots = pointerHandlerSlots.get(target);
      if (!slots) {
        slots = new Map();
        pointerHandlerSlots.set(target, slots);
      }
      const previous = slots.get(eventType);
      if (previous) {
        callListenerMethod(target, "removeEventListener", eventType, previous.wrapper);
        slots.delete(eventType);
      }
      if (typeof value !== "function") return;
      const wrapper = function (this: unknown, event: unknown): unknown {
        const current = pointerHandlerSlots.get(target)?.get(eventType);
        const fn = current?.fn;
        if (typeof fn !== "function") return undefined;
        return Reflect.apply(fn, target, [event]);
      };
      slots.set(eventType, { fn: value, wrapper });
      callListenerMethod(target, "addEventListener", eventType, wrapper);
    },
  });
}

// The nearest ancestor the page can scroll, or null while detached.
// https://drafts.csswg.org/cssom-view/#dom-htmlelement-scrollparent
function defineScrollParent(proto: object): void {
  defineReadonlyGetter(proto, "scrollParent", function (this: Element) {
    if (!this.isConnected) return null;
    let cur: Element | null = this.parentElement;
    for (let hops = 0; cur && hops < MAX_NODE_ANCESTOR_HOPS; hops++) {
      const info = nodeScrollInfoSafe(cur._id);
      if (info && (info.userScrollableX || info.userScrollableY)) return cur;
      cur = cur.parentElement;
    }
    return null;
  });
}

// Tree-order descendant elements whose HTML tag is `tag`, walked with an explicit stack so a deep
// tree cannot overflow the call stack.
function collectDescendantsByTag(root: Element, tag: string): Element[] {
  const out: Element[] = [];
  const stack: Element[] = [];
  const rootChildren = root.children;
  for (let i = rootChildren.length - 1; i >= 0; i--) stack.push(rootChildren[i]);
  let visited = 0;
  while (stack.length > 0 && visited < MAX_DESCENDANT_NODES) {
    const el = stack.pop();
    if (!el) continue;
    visited += 1;
    if (htmlTagOf(el) === tag) out.push(el);
    const children = el.children;
    for (let i = children.length - 1; i >= 0 && stack.length < MAX_DESCENDANT_NODES; i--) {
      stack.push(children[i]);
    }
  }
  return out;
}

// One cached live collection per element; the WeakMap key is the wrapper, so a detached element's
// collection is collected with it.
const optionsCache = new WeakMap<object, HtmlCollectionCls>();
const areasCache = new WeakMap<object, HtmlCollectionCls>();

function defineDescendantCollection(
  proto: object,
  prop: string,
  tag: string,
  cache: WeakMap<object, HtmlCollectionCls>,
): void {
  defineReadonlyGetter(proto, prop, function (this: Element) {
    let collection = cache.get(this);
    if (!collection) {
      collection = makeHtmlCollection(() => collectDescendantsByTag(this, tag));
      cache.set(this, collection);
    }
    return collection;
  });
}

// https://html.spec.whatwg.org/#attr-link-disabled
function defineLinkMembers(proto: object, elementProto: object): void {
  defineBlockingTokenList(proto);
  copyOwnDescriptor(proto, elementProto, "disabled");
  copyOwnDescriptor(proto, elementProto, "href");
  copyOwnDescriptor(proto, elementProto, "relList");
  copyOwnDescriptor(proto, elementProto, "sheet", { readonlyOnly: true });
  copyOwnDescriptor(proto, elementProto, "sizes");
}

// <base href> resolves against the document's fallback base URL, not its own baseURI.
// https://html.spec.whatwg.org/#dom-base-href
function defineBaseHref(proto: object): void {
  Object.defineProperty(proto, "href", {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      const raw = elementAttributes.get.call(this, "href");
      const docUrl = this.ownerDocument?.URL || pageUrl || "";
      if (raw == null) return docUrl;
      try {
        return parseUrlForNode(this, raw, docUrl || undefined).toString();
      } catch {
        return raw;
      }
    },
    set(this: Element, value: unknown) {
      elementAttributes.set.call(this, "href", String(value));
    },
  });
}

// <form> accepts its own rel keywords, and Element's relList answers undefined for it.
// https://html.spec.whatwg.org/#dom-form-relList
const FORM_REL_SUPPORTED: ReadonlySet<string> = new Set([
  "external",
  "help",
  "license",
  "next",
  "nofollow",
  "noopener",
  "noreferrer",
  "opener",
  "prev",
  "search",
]);
const formRelListCache = new WeakMap<object, DOMTokenListCls>();

function defineFormRelList(proto: object): void {
  Object.defineProperty(proto, "relList", {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      const form = formBehindProxy(this);
      let list = formRelListCache.get(form);
      if (!list) {
        list = makeDOMTokenList(
          () =>
            elementAttributes.has.call(form, "rel")
              ? (elementAttributes.get.call(form, "rel") ?? "")
              : null,
          (next: string) => elementAttributes.set.call(form, "rel", next),
          FORM_REL_SUPPORTED,
        );
        formRelListCache.set(form, list);
      }
      return list;
    },
    set(this: Element, value: unknown) {
      elementAttributes.set.call(formBehindProxy(this), "rel", String(value));
    },
  });
}

// <object> is not a form control, so it never validates; its members exist for IDL conformance.
// https://html.spec.whatwg.org/#the-object-element
function defineObjectValidity(proto: object): void {
  defineReadonlyGetter(proto, "validity", function (this: Element) {
    return makeValidityState(this);
  });
  defineReadonlyGetter(proto, "validationMessage", function () {
    return "";
  });
  defineReadonlyGetter(proto, "willValidate", function () {
    return false;
  });
  defineMethod(proto, "checkValidity", function checkValidity() {
    return true;
  });
  defineMethod(proto, "reportValidity", function reportValidity() {
    return true;
  });
  defineMethod(
    proto,
    "setCustomValidity",
    function setCustomValidity(this: Element, error: unknown) {
      const message = String(error == null ? "" : error)
        .replace(/\r\n/g, "\n")
        .replace(/\r/g, "\n");
      customValidity.set(this._id, message);
    },
  );
}

// https://html.spec.whatwg.org/#dom-select-showpicker
function defineSelectShowPicker(proto: object): void {
  defineMethod(proto, "showPicker", function showPicker(this: Element) {
    if (isDisabledInFormContext(this)) {
      throw new DOMException(
        "Failed to execute 'showPicker' on 'HTMLSelectElement': select element is disabled.",
        "InvalidStateError",
      );
    }
  });
}

function defineImageCoordinate(proto: object, prop: string, side: "left" | "top"): void {
  const offsetKey = side === "left" ? "offsetLeft" : "offsetTop";
  defineReadonlyGetter(proto, prop, function (this: Element) {
    if (!this.isConnected) return 0;
    try {
      // CSSOM View §7: HTMLImageElement.x/y report layout box position, ignoring CSS transforms.
      let total = 0;
      let cur: unknown = this;
      let steps = 0;
      while (cur && typeof cur === "object" && steps < 512) {
        const val = Reflect.get(cur, offsetKey);
        if (typeof val === "number" && Number.isFinite(val)) total += val;
        cur = Reflect.get(cur, "offsetParent");
        steps++;
      }
      return Math.round(total);
    } catch {
      return 0;
    }
  });
}

function defineAnchorText(proto: object): void {
  Object.defineProperty(proto, "text", {
    enumerable: true,
    configurable: true,
    get(this: Element) {
      return this.textContent ?? "";
    },
    set(this: Element, value: unknown) {
      this.textContent = String(value);
    },
  });
}

// A frame keeps its child document in an internal slot page-script fills in on load.
function defineFrameContent(proto: object): void {
  defineReadonlyGetter(proto, "contentDocument", function (this: Element) {
    const doc: unknown = Reflect.get(this, "__ks_frameContentDocument");
    return doc == null ? null : doc;
  });
  defineReadonlyGetter(proto, "contentWindow", function (this: Element) {
    const win: unknown = Reflect.get(this, "__ks_frameContentWindow");
    return win == null ? null : win;
  });
}

/** Installs the HTML element IDL members the ledger reports missing or inherited. Idempotent. */
export function installHtmlElementIdlGaps(classes: HtmlIdlGapClasses): void {
  const elementProto = classes.Element.prototype;
  const htmlProto = classes.HTMLElement.prototype;

  // Members the shim keeps on Element.prototype although HTMLElement declares them. The last three
  // are methods on Element.prototype; sharing that prototype cannot make them own on HTMLElement.
  for (const name of [
    "attributeStyleMap",
    "dataset",
    "offsetHeight",
    "offsetLeft",
    "offsetParent",
    "offsetTop",
    "offsetWidth",
  ]) {
    copyOwnDescriptor(htmlProto, elementProto, name, { readonlyOnly: true });
  }
  for (const name of ["innerText", "style", "blur", "click", "focus"]) {
    copyOwnDescriptor(htmlProto, elementProto, name);
  }
  defineEventHandler(htmlProto, "ongotpointercapture", "gotpointercapture");
  defineEventHandler(htmlProto, "onlostpointercapture", "lostpointercapture");
  defineEventHandler(htmlProto, "onpointerrawupdate", "pointerrawupdate");
  defineScrollParent(htmlProto);

  defineEnumAttr(classes.HTMLDialogElement.prototype, "closedBy", "closedby", [
    "any",
    "closerequest",
    "none",
  ]);
  defineSelectShowPicker(classes.HTMLSelectElement.prototype);

  const objectProto = classes.HTMLObjectElement.prototype;
  defineObjectValidity(objectProto);
  defineReadonlyGetter(objectProto, "form", function (this: Element) {
    return resolveFormOwner(this);
  });
  defineReadonlyGetter(objectProto, "contentDocument", function () {
    return null;
  });
  defineReadonlyGetter(objectProto, "contentWindow", function () {
    return null;
  });

  defineLinkMembers(classes.HTMLLinkElement.prototype, elementProto);

  defineBlockingTokenList(classes.HTMLScriptElement.prototype);
  copyOwnDescriptor(classes.HTMLScriptElement.prototype, elementProto, "innerText");
  copyOwnDescriptor(classes.HTMLScriptElement.prototype, classes.NodeBase.prototype, "textContent");

  defineBlockingTokenList(classes.HTMLStyleElement.prototype);
  copyOwnDescriptor(classes.HTMLStyleElement.prototype, elementProto, "disabled");
  copyOwnDescriptor(classes.HTMLStyleElement.prototype, elementProto, "sheet", {
    readonlyOnly: true,
  });

  defineDescendantCollection(
    classes.HTMLDataListElement.prototype,
    "options",
    "option",
    optionsCache,
  );
  defineDescendantCollection(classes.HTMLMapElement.prototype, "areas", "area", areasCache);

  const anchorProto = classes.HTMLAnchorElement.prototype;
  copyOwnDescriptor(anchorProto, elementProto, "href");
  copyOwnDescriptor(anchorProto, elementProto, "relList");
  defineAnchorText(anchorProto);
  defineMethod(anchorProto, "toString", function toString(this: Element) {
    return this.href;
  });

  const areaProto = classes.HTMLAreaElement.prototype;
  copyOwnDescriptor(areaProto, elementProto, "href");
  copyOwnDescriptor(areaProto, elementProto, "relList");
  defineMethod(areaProto, "toString", function toString(this: Element) {
    return this.href;
  });

  defineBaseHref(classes.HTMLBaseElement.prototype);
  defineFormRelList(classes.HTMLFormElement.prototype);
  copyOwnDescriptor(classes.HTMLOutputElement.prototype, elementProto, "htmlFor");

  defineUnsignedLongAttr(classes.HTMLEmbedElement.prototype, "hspace", "hspace", 0);
  defineUnsignedLongAttr(classes.HTMLEmbedElement.prototype, "vspace", "vspace", 0);

  defineStringAttr(classes.HTMLIFrameElement.prototype, "allow", "allow");
  copyOwnDescriptor(classes.HTMLIFrameElement.prototype, elementProto, "sandbox");

  defineFrameContent(classes.HTMLFrameElement.prototype);

  defineUnsignedLongAttr(classes.HTMLInputElement.prototype, "hspace", "hspace", 0);
  defineUnsignedLongAttr(classes.HTMLInputElement.prototype, "vspace", "vspace", 0);

  defineBooleanAttr(classes.HTMLImageElement.prototype, "controls", "controls");
  defineImageCoordinate(classes.HTMLImageElement.prototype, "x", "left");
  defineImageCoordinate(classes.HTMLImageElement.prototype, "y", "top");

  defineMethod(classes.HTMLMarqueeElement.prototype, "start", function start() {});
  defineMethod(classes.HTMLMarqueeElement.prototype, "stop", function stop() {});
}

type PatchedHtmlElement = Function & {
  readonly prototype: object;
  _upgradeTarget: object | null;
};

// The function object page code sees as HTMLElement. The call signature keeps it a plain
// function, so calling it without `new` can throw the TypeError WebIDL requires.
interface PatchedFunction {
  (this: unknown, ...args: unknown[]): object;
  prototype: object;
  _upgradeTarget: object | null;
}

// The page-facing HTMLElement. It shares the shim prototype instead of subclassing it, so every
// shim member is an own member of HTMLElement.prototype and the interface inherits Element.
// https://html.spec.whatwg.org/#htmlconstructor
export function wrapHtmlElementConstructor(
  Base: Function & { readonly prototype: object },
  ElementCtor: Function & { readonly prototype: object },
  options: WrapHtmlElementOptions,
): PatchedHtmlElement {
  const upgradeTargets: Array<{ readonly target: object; consumed: boolean }> = [];
  const shimClasses = new WeakSet<object>(
    options.htmlInterfaces.filter((cls): cls is object => typeof cls === "function"),
  );

  const Patched: PatchedFunction = Object.assign(
    function (this: unknown, ...args: unknown[]): object {
      const target = new.target;
      if (target === undefined) {
        throw new TypeError(
          "Failed to construct 'HTMLElement': Please use the 'new' operator, " +
            "this DOM object constructor cannot be called as a function.",
        );
      }
      // A shim class's constructor calls super() here after the interface objects are reparented.
      if (shimClasses.has(target)) return Reflect.construct(ElementCtor, args, target);
      const frame = upgradeTargets[upgradeTargets.length - 1];
      if (frame && !frame.consumed) {
        frame.consumed = true;
        Object.setPrototypeOf(frame.target, target.prototype);
        return frame.target;
      }
      const tag = options.ctorTagNames.get(target);
      const mint = options.createElementNoUpgrade();
      if (tag && typeof mint === "function") {
        const element = mint(tag);
        if (element) {
          Object.setPrototypeOf(element, target.prototype);
          return element;
        }
      }
      return Reflect.construct(
        ElementCtor,
        [-1, { nodeType: 1, nodeName: "DIV", localName: "div" }],
        target,
      );
    },
    { _upgradeTarget: null },
  );

  Object.defineProperty(Patched, "prototype", {
    value: Base.prototype,
    writable: false,
    enumerable: false,
    configurable: false,
  });
  Object.defineProperty(Patched, "_upgradeTarget", {
    get(): object | null {
      return upgradeTargets[upgradeTargets.length - 1]?.target ?? null;
    },
    set(value: object | null): void {
      if (value == null) upgradeTargets.pop();
      else upgradeTargets.push({ target: value, consumed: false });
    },
    configurable: true,
  });
  Object.defineProperty(Patched, "name", {
    value: "HTMLElement",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(Base.prototype, "constructor", {
    value: Patched,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  Object.setPrototypeOf(Patched, ElementCtor);

  // Interface objects still inherit from the shim HTMLElement; point them at the page-facing one.
  for (const cls of options.htmlInterfaces) {
    if (typeof cls !== "function") continue;
    if (Object.getPrototypeOf(cls) === Base) Object.setPrototypeOf(cls, Patched);
  }

  return Patched;
}
