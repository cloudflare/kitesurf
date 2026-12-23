// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pure focus-management helpers: tabindex parsing and defaults, inertness, focusability,
// shadow-tree activeElement retargeting, delegatesFocus resolution, and the IDL installer.
// Hub files call these so the focus rules live in one place; nothing here reads module state.

import {
  DOCUMENT_FRAGMENT_NODE,
  DOCUMENT_NODE,
  ELEMENT_NODE,
  HTML_NS,
  SVG_NS,
} from "./constants.js";
import type * as Idl from "./idl/types.generated.js";

const adoptedInMutableDocument = new WeakSet<object>();

export function markAdoptedIntoMutableDocument(node: object): void {
  adoptedInMutableDocument.add(node);
}

export function unmarkAdoptedIntoMutableDocument(node: object): void {
  adoptedInMutableDocument.delete(node);
}

export function isAdoptedIntoMutableDocument(node: object): boolean {
  return adoptedInMutableDocument.has(node);
}

// The node surface focus rules read, kept structural so a detached node, a shadow root, or a
// test fake all qualify. Everything except nodeType is optional: a partial node simply fails
// the checks that need the missing member.
export interface FocusableNodeLike {
  readonly nodeType: number;
  readonly _id?: number;
  readonly localName?: string;
  readonly tagName?: string;
  readonly namespaceURI?: string | null;
  readonly isConnected?: boolean;
  readonly parentNode?: FocusableNodeLike | null;
  readonly parentElement?: FocusableNodeLike | null;
  readonly firstElementChild?: FocusableNodeLike | null;
  readonly nextElementSibling?: FocusableNodeLike | null;
  readonly childNodes?: ArrayLike<FocusableNodeLike | null> | null;
  readonly host?: FocusableNodeLike | null;
  readonly body?: FocusableNodeLike | null;
  readonly documentElement?: FocusableNodeLike | null;
  readonly ownerDocument?: FocusableDocumentLike | null;
  readonly isContentEditable?: boolean;
  readonly shadowRoot?: FocusableShadowRootLike | null;
  readonly style?: object | null;
  hasAttribute?(name: string): boolean;
  getAttribute?(name: string): string | null;
  setAttribute?(name: string, value: string): void;
  getRootNode?(options?: { composed?: boolean }): FocusableNodeLike;
  dispatchEvent?(event: Idl.Event): boolean;
}

export interface FocusableShadowRootLike extends FocusableNodeLike {
  readonly host?: FocusableNodeLike | null;
  readonly delegatesFocus?: boolean;
  readonly mode?: "open" | "closed";
}

export interface FocusableDocumentLike extends FocusableNodeLike {
  readonly defaultView?: Idl.Window | null;
  readonly body?: FocusableNodeLike | null;
  readonly documentElement?: FocusableNodeLike | null;
}

export interface FocusContextHooks {
  /** Returns the shadow root of a host even when mode === "closed". */
  readonly getShadowRoot?: (host: FocusableNodeLike) => FocusableShadowRootLike | null;
  /** Returns the topmost open modal <dialog>, if any, for inertness outside modal dialogs. */
  readonly getActiveModalDialog?: (doc: FocusableDocumentLike) => FocusableNodeLike | null;
  /** Optional computed-style check for display:none / visibility:hidden without forcing layout. */
  readonly isHiddenByStyle?: (el: FocusableNodeLike) => boolean;
}

export type FocusResolution =
  | { readonly kind: "noop" }
  | { readonly kind: "focus"; readonly target: FocusableNodeLike };

export interface FocusManagementInstallTargets {
  readonly HTMLElementProto: object;
  readonly SVGElementProto?: object;
  readonly DocumentProto?: object;
  readonly ShadowRootProto?: object;
  readonly getActiveElement: () => FocusableNodeLike | null;
  readonly hooks?: FocusContextHooks;
}

// Every walk is bounded so a malformed tree (a cycle, a pathological depth) terminates.
const MAX_ANCESTOR_HOPS = 512;
const MAX_SHADOW_DEPTH = 64;
const MAX_DELEGATES_FOCUS_WALK = 4096;

const DEFAULT_ZERO_TABINDEX_TAGS: ReadonlySet<string> = new Set([
  "a",
  "area",
  "button",
  "input",
  "select",
  "textarea",
  "iframe",
  "frame",
  "object",
]);

const DISABLED_CONTROL_TAGS: ReadonlySet<string> = new Set([
  "button",
  "input",
  "select",
  "textarea",
  "fieldset",
  "optgroup",
  "option",
]);

function namespaceOf(el: FocusableNodeLike): string {
  return el.namespaceURI ?? HTML_NS;
}

function localNameOf(el: FocusableNodeLike): string {
  return (el.localName ?? el.tagName ?? "").toLowerCase();
}

function hasAttr(el: FocusableNodeLike, name: string): boolean {
  return el.hasAttribute?.(name) === true;
}

function attr(el: FocusableNodeLike, name: string): string | null {
  return el.getAttribute?.(name) ?? null;
}

// The flat-tree parent: an element parent, or the host of the shadow root a node sits in.
function flatParent(node: FocusableNodeLike): FocusableNodeLike | null {
  return node.parentElement ?? node.parentNode?.host ?? null;
}

function isAsciiWhitespace(code: number): boolean {
  return code === 0x09 || code === 0x0a || code === 0x0c || code === 0x0d || code === 0x20;
}

/** Parses a tabindex attribute with the HTML "rules for parsing integers"; null on error. */
export function parseTabIndexAttribute(raw: string | null | undefined): number | null {
  if (raw == null) return null;
  let index = 0;
  while (index < raw.length && isAsciiWhitespace(raw.charCodeAt(index))) index++;
  let sign = 1;
  const signCode = index < raw.length ? raw.charCodeAt(index) : -1;
  if (signCode === 0x2b) index++;
  else if (signCode === 0x2d) {
    sign = -1;
    index++;
  }
  const digitsStart = index;
  let value = 0;
  while (index < raw.length) {
    const code = raw.charCodeAt(index);
    if (code < 0x30 || code > 0x39) break;
    // Cap before the multiply so a long digit run cannot overflow to Infinity.
    if (value <= 2147483648) value = value * 10 + (code - 0x30);
    index++;
  }
  if (index === digitsStart) return null;
  if (sign === 1 ? value > 2147483647 : value > 2147483648) return null;
  const signed = sign === -1 ? -value : value;
  return signed === 0 ? 0 : signed;
}

// The first HTML <legend> element child of a <fieldset>, or null when it has none.
function firstLegendOf(fieldset: FocusableNodeLike): FocusableNodeLike | null {
  const children = fieldset.childNodes;
  if (!children) return null;
  for (let index = 0; index < children.length; index++) {
    const child = children[index];
    if (!child || child.nodeType !== ELEMENT_NODE) continue;
    if (localNameOf(child) === "legend" && namespaceOf(child) === HTML_NS) return child;
  }
  return null;
}

function isFirstSummaryOfDetails(el: FocusableNodeLike): boolean {
  if (localNameOf(el) !== "summary" || namespaceOf(el) !== HTML_NS) return false;
  const parent = el.parentElement ?? null;
  if (parent === null || localNameOf(parent) !== "details" || namespaceOf(parent) !== HTML_NS) {
    return false;
  }
  const children = parent.childNodes;
  if (!children) return false;
  for (let index = 0; index < children.length; index++) {
    const child = children[index];
    if (!child || child.nodeType !== ELEMENT_NODE) continue;
    if (localNameOf(child) === "summary" && namespaceOf(child) === HTML_NS) return child === el;
  }
  return false;
}

/** The tabindex an element has when the attribute is absent or invalid (HTML §6.6.3). */
export function defaultTabIndex(el: FocusableNodeLike): 0 | -1 {
  const ns = namespaceOf(el);
  const tag = localNameOf(el);
  if (ns === SVG_NS) return tag === "a" ? 0 : -1;
  if (ns !== HTML_NS) return -1;
  if (DEFAULT_ZERO_TABINDEX_TAGS.has(tag)) return 0;
  if (tag === "summary") return isFirstSummaryOfDetails(el) ? 0 : -1;
  if ((tag === "audio" || tag === "video") && hasAttr(el, "controls")) return 0;
  return -1;
}

/** Reflects the tabindex content attribute, falling back to the element's default. */
export function getTabIndex(el: FocusableNodeLike): number {
  const parsed = parseTabIndexAttribute(attr(el, "tabindex"));
  return parsed !== null ? parsed : defaultTabIndex(el);
}

/** Writes the tabindex content attribute, coercing the value as a WebIDL long. */
export function setTabIndex(el: FocusableNodeLike, value: unknown): void {
  const n = Number(value) | 0;
  el.setAttribute?.("tabindex", String(n));
}

// A node is a composed descendant of `ancestor` when walking flat-tree parents reaches it.
function isComposedDescendantOrSelf(node: FocusableNodeLike, ancestor: FocusableNodeLike): boolean {
  let cur: FocusableNodeLike | null = node;
  for (let hops = 0; cur !== null && hops < MAX_ANCESTOR_HOPS; hops++) {
    if (cur === ancestor) return true;
    cur = flatParent(cur);
  }
  return false;
}

/** Whether the element is inert, by its own/ancestor inert attribute or a modal dialog. */
export function isInert(el: FocusableNodeLike, hooks?: FocusContextHooks): boolean {
  let cur: FocusableNodeLike | null = el;
  for (let hops = 0; cur !== null && hops < MAX_ANCESTOR_HOPS; hops++) {
    if (cur.nodeType === ELEMENT_NODE && hasAttr(cur, "inert")) return true;
    cur = flatParent(cur);
  }
  const doc = el.ownerDocument ?? null;
  if (hooks?.getActiveModalDialog !== undefined && doc !== null) {
    const modal = hooks.getActiveModalDialog(doc);
    if (modal !== null && !isComposedDescendantOrSelf(el, modal)) return true;
  }
  return false;
}

function isHiddenElement(
  el: FocusableNodeLike,
  isSelf: boolean,
  hooks?: FocusContextHooks,
): boolean {
  if (hasAttr(el, "hidden")) return true;
  const style = el.style ?? null;
  if (style !== null && Reflect.get(style, "display") === "none") return true;
  if (isSelf && style !== null && Reflect.get(style, "visibility") === "hidden") return true;
  return hooks?.isHiddenByStyle?.(el) === true;
}

// One upward pass for the hidden/display:none ancestors and a disabled fieldset on the path.
function isHiddenOrDisabledAncestry(el: FocusableNodeLike, hooks?: FocusContextHooks): boolean {
  const isDisabledControl =
    namespaceOf(el) === HTML_NS && DISABLED_CONTROL_TAGS.has(localNameOf(el));
  if (isDisabledControl && hasAttr(el, "disabled")) return true;
  let cur: FocusableNodeLike | null = el;
  let childOnPath: FocusableNodeLike | null = null;
  for (let hops = 0; cur !== null && hops < MAX_ANCESTOR_HOPS; hops++) {
    if (cur.nodeType === ELEMENT_NODE && isHiddenElement(cur, cur === el, hooks)) return true;
    if (isDisabledControl && cur !== el && isDisabledFieldsetOnPath(cur, childOnPath)) return true;
    childOnPath = cur;
    cur = flatParent(cur);
  }
  return false;
}

function isDisabledFieldsetOnPath(
  ancestor: FocusableNodeLike,
  childOnPath: FocusableNodeLike | null,
): boolean {
  if (localNameOf(ancestor) !== "fieldset" || namespaceOf(ancestor) !== HTML_NS) return false;
  if (!hasAttr(ancestor, "disabled")) return false;
  if (childOnPath === null) return true;
  // Descendants of the first legend are the one exempt branch of a disabled fieldset.
  return childOnPath !== firstLegendOf(ancestor);
}

function isScrollOverflow(value: unknown): boolean {
  return value === "scroll" || value === "auto";
}

function isScrollContainer(el: FocusableNodeLike): boolean {
  const style = el.style ?? null;
  if (
    style !== null &&
    (isScrollOverflow(Reflect.get(style, "overflow")) ||
      isScrollOverflow(Reflect.get(style, "overflowX")) ||
      isScrollOverflow(Reflect.get(style, "overflowY")))
  ) {
    return true;
  }
  const doc = el.ownerDocument as
    | {
        defaultView?: {
          getComputedStyle?: (node: unknown) => {
            overflow?: string;
            overflowX?: string;
            overflowY?: string;
          } | null;
        } | null;
      }
    | null
    | undefined;
  const getCS = doc?.defaultView?.getComputedStyle;
  if (typeof getCS !== "function") return false;
  try {
    const cs = getCS(el);
    if (!cs) return false;
    return (
      isScrollOverflow(cs.overflowX ?? cs.overflow) || isScrollOverflow(cs.overflowY ?? cs.overflow)
    );
  } catch {
    return false;
  }
}

function isNativelyFocusable(el: FocusableNodeLike, ns: string, tag: string): boolean {
  if (ns === SVG_NS) return tag === "a" && (hasAttr(el, "href") || hasAttr(el, "xlink:href"));
  if (ns !== HTML_NS) return false;
  // The editing host itself takes focus; descendants inherit isContentEditable but not focus.
  if (el.isContentEditable === true && el.parentElement?.isContentEditable !== true) return true;
  switch (tag) {
    case "a":
    case "area":
      return hasAttr(el, "href");
    case "button":
    case "input":
    case "select":
    case "textarea":
    case "iframe":
    case "frame":
      return true;
    case "summary":
      return isFirstSummaryOfDetails(el);
    case "audio":
    case "video":
      return hasAttr(el, "controls");
    default:
      return isScrollContainer(el);
  }
}

/** Whether Element.focus() may move focus to the element (HTML §6.6.3 focusable area). */
export function isFocusable(el: FocusableNodeLike, hooks?: FocusContextHooks): boolean {
  if (el.nodeType !== ELEMENT_NODE) return false;
  if (el.isConnected === false && !isAdoptedIntoMutableDocument(el)) {
    const root = rootOfNode(el);
    const activeDoc =
      root.nodeType === DOCUMENT_NODE &&
      (root as { defaultView?: unknown }).defaultView !== null &&
      (root as { defaultView?: unknown }).defaultView !== undefined;
    if (!activeDoc) return false;
  }
  if (isInert(el, hooks)) return false;
  if (isHiddenOrDisabledAncestry(el, hooks)) return false;
  const ns = namespaceOf(el);
  const tag = localNameOf(el);
  // <input type="hidden"> is never rendered, so even an explicit tabindex cannot focus it.
  if (ns === HTML_NS && tag === "input" && (attr(el, "type") ?? "").toLowerCase() === "hidden") {
    return false;
  }
  if (parseTabIndexAttribute(attr(el, "tabindex")) !== null) return true;
  return isNativelyFocusable(el, ns, tag);
}

function rootOfNode(node: FocusableNodeLike): FocusableNodeLike {
  const root = node.getRootNode?.();
  if (root !== undefined) return root;
  let cur = node;
  for (let hops = 0; hops < MAX_ANCESTOR_HOPS; hops++) {
    const parent = cur.parentNode ?? null;
    if (parent === null) return cur;
    cur = parent;
  }
  return cur;
}

/** Retargets an active element to the document or shadow root that owns it. */
export function retargetActiveElement(
  root: FocusableDocumentLike | FocusableShadowRootLike,
  currentActive: FocusableNodeLike | null,
): FocusableNodeLike | null {
  const isDocumentRoot = root.nodeType === DOCUMENT_NODE;
  const fallback = (): FocusableNodeLike | null =>
    isDocumentRoot ? (root.body ?? root.documentElement ?? null) : null;
  if (currentActive === null || currentActive.isConnected === false) return fallback();
  let cur: FocusableNodeLike | null = currentActive;
  for (let hops = 0; cur !== null && hops < MAX_SHADOW_DEPTH; hops++) {
    const curRoot = rootOfNode(cur);
    if (curRoot === root) return cur;
    if (curRoot.nodeType === DOCUMENT_FRAGMENT_NODE && curRoot.host) {
      cur = curRoot.host;
      continue;
    }
    return fallback();
  }
  return fallback();
}

function pushElementChildren(stack: FocusableNodeLike[], parent: FocusableNodeLike): void {
  const children = parent.childNodes;
  if (!children) return;
  for (let index = children.length - 1; index >= 0; index--) {
    const child = children[index];
    if (child && child.nodeType === ELEMENT_NODE) stack.push(child);
  }
}

/**
 * The first focusable descendant inside a shadow tree in tree order. Slotted light-DOM nodes are
 * not children here, so they are skipped; a nested delegatesFocus host is searched, not focused.
 */
export function findFirstFocusableInShadowTree(
  shadowRoot: FocusableShadowRootLike,
  hooks?: FocusContextHooks,
): FocusableNodeLike | null {
  const stack: FocusableNodeLike[] = [];
  pushElementChildren(stack, shadowRoot);
  let visited = 0;
  while (stack.length > 0) {
    if (visited >= MAX_DELEGATES_FOCUS_WALK) return null;
    visited++;
    const node = stack.pop();
    if (node === undefined) return null;
    const innerShadow = hooks?.getShadowRoot?.(node) ?? node.shadowRoot ?? null;
    if (innerShadow?.delegatesFocus === true) {
      // Inner shadow first, then this host's light children; the host itself delegates.
      pushElementChildren(stack, node);
      pushElementChildren(stack, innerShadow);
      continue;
    }
    if (isFocusable(node, hooks)) return node;
    pushElementChildren(stack, node);
  }
  return null;
}

/** Resolves Element.focus() to a focus target, or a no-op for unfocusable/inert elements. */
export function resolveFocusTarget(
  target: FocusableNodeLike,
  currentActive: FocusableNodeLike | null,
  hooks?: FocusContextHooks,
): FocusResolution {
  if (isInert(target, hooks)) return { kind: "noop" };
  const shadow = hooks?.getShadowRoot?.(target) ?? target.shadowRoot ?? null;
  if (shadow?.delegatesFocus === true) {
    // A shadow descendant already has focus: the host's focus() call keeps it.
    if (retargetActiveElement(shadow, currentActive) !== null) return { kind: "noop" };
    const delegated = findFirstFocusableInShadowTree(shadow, hooks);
    return delegated !== null ? { kind: "focus", target: delegated } : { kind: "noop" };
  }
  if (isFocusable(target, hooks)) return { kind: "focus", target };
  // HTML §4.10.4: focusing a non-focusable `<label>` forwards focus to its associated control.
  if (namespaceOf(target) === HTML_NS && localNameOf(target) === "label") {
    const control = Reflect.get(target, "control") as FocusableNodeLike | null | undefined;
    if (control && control !== target && isFocusable(control, hooks)) {
      return { kind: "focus", target: control };
    }
  }
  return { kind: "noop" };
}

/** The FocusEventInit focus/blur events need, including the window as `view`. */
export function createFocusEventInit(
  relatedTarget: Idl.EventTarget | null,
  ownerDocument: FocusableDocumentLike | null | undefined,
  bubbles: boolean,
): Idl.FocusEventInit {
  return {
    bubbles,
    cancelable: false,
    composed: true,
    view: ownerDocument?.defaultView ?? null,
    relatedTarget,
  };
}

/** document.hasFocus(): false for a document with no browsing context. */
export function documentHasFocus(doc: FocusableDocumentLike): boolean {
  return doc.defaultView != null;
}

function isNodeType(value: unknown, nodeType: number): value is FocusableNodeLike {
  return value !== null && typeof value === "object" && Reflect.get(value, "nodeType") === nodeType;
}

function requireElement(value: unknown): FocusableNodeLike {
  if (!isNodeType(value, ELEMENT_NODE)) throw new TypeError("Illegal invocation");
  return value;
}

function isShadowRootLike(node: FocusableNodeLike): node is FocusableShadowRootLike {
  return node.host !== undefined && node.host !== null;
}

function installTabIndexAccessors(proto: object): void {
  Object.defineProperty(proto, "tabIndex", {
    configurable: true,
    enumerable: true,
    get(this: unknown) {
      return getTabIndex(requireElement(this));
    },
    set(this: unknown, value: unknown) {
      setTabIndex(requireElement(this), value);
    },
  });
}

function installActiveElementGetter(
  proto: object,
  nodeType: number,
  getActiveElement: () => FocusableNodeLike | null,
): void {
  Object.defineProperty(proto, "activeElement", {
    configurable: true,
    enumerable: true,
    get(this: unknown) {
      if (!isNodeType(this, nodeType)) throw new TypeError("Illegal invocation");
      if (nodeType === DOCUMENT_FRAGMENT_NODE) {
        if (!isShadowRootLike(this)) throw new TypeError("Illegal invocation");
        return retargetActiveElement(this, getActiveElement());
      }
      return retargetActiveElement(this, getActiveElement());
    },
  });
}

/** Installs tabIndex and activeElement IDL accessors on the provided prototypes. Idempotent. */
export function installFocusManagement(targets: FocusManagementInstallTargets): void {
  installTabIndexAccessors(targets.HTMLElementProto);
  if (targets.SVGElementProto !== undefined) installTabIndexAccessors(targets.SVGElementProto);
  if (targets.ShadowRootProto !== undefined) {
    installActiveElementGetter(
      targets.ShadowRootProto,
      DOCUMENT_FRAGMENT_NODE,
      targets.getActiveElement,
    );
  }
  if (targets.DocumentProto !== undefined) {
    installActiveElementGetter(targets.DocumentProto, DOCUMENT_NODE, targets.getActiveElement);
  }
}
