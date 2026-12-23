// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Pure focus-management helpers: tabindex parsing and defaults, inertness, focusability,
// shadow-tree activeElement retargeting, delegatesFocus resolution, and the IDL installer.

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

// The node surface focus rules read, kept structural so a detached node, a shadow root, or a
// test fake all qualify. Members present on every node wrapper are required; element-only
// members stay optional.
export interface FocusableNodeLike {
  readonly nodeType: number;
  readonly localName?: string;
  readonly namespaceURI?: string | null;
  readonly isConnected: boolean;
  readonly parentNode: FocusableNodeLike | null;
  readonly parentElement: FocusableNodeLike | null;
  readonly childNodes: ArrayLike<FocusableNodeLike | null>;
  readonly host?: FocusableNodeLike | null;
  readonly ownerDocument?: FocusableOwnerDocumentLike | null;
  readonly isContentEditable?: boolean;
  readonly shadowRoot?: FocusableShadowRootLike | null;
  readonly style?: object | null;
  hasAttribute?(name: string): boolean;
  getAttribute?(name: string): string | null;
  setAttribute?(name: string, value: string): void;
  getRootNode(options?: { composed?: boolean }): FocusableNodeLike;
}

export interface FocusableShadowRootLike extends FocusableNodeLike {
  readonly delegatesFocus: boolean;
}

// What focus rules read from an owner document. Loose on purpose: a parsed document answers
// defaultView with null, a detached document has no defaultView, and neither has tree methods.
export interface FocusableOwnerDocumentLike {
  readonly nodeType?: number;
  readonly defaultView?: Idl.Window | null;
}

export type FocusableDocumentLike = FocusableNodeLike &
  FocusableOwnerDocumentLike & {
    readonly body: FocusableNodeLike | null;
    readonly documentElement: FocusableNodeLike | null;
  };

export interface FocusContextHooks {
  readonly getActiveModalDialog?: (doc: FocusableOwnerDocumentLike) => FocusableNodeLike | null;
}

export interface FocusManagementInstallTargets {
  readonly HTMLElementProto: object;
  readonly SVGElementProto?: object;
  readonly DocumentProto?: object;
  readonly ShadowRootProto?: object;
  readonly getActiveElement: () => FocusableNodeLike | null;
}

// Every walk is bounded so a malformed tree (a cycle, a pathological depth) terminates.
const MAX_ANCESTOR_HOPS = 512;
const MAX_SHADOW_DEPTH = 64;
const MAX_DELEGATES_FOCUS_WALK = 4096;

const ZERO_TABINDEX_TAGS = new Set([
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

const DISABLED_CONTROL_TAGS = new Set([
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
  return (el.localName ?? "").toLowerCase();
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

function firstChildByTag(parent: FocusableNodeLike, tag: string): FocusableNodeLike | null {
  return (
    Array.from(parent.childNodes).find(
      (child) =>
        child?.nodeType === ELEMENT_NODE &&
        localNameOf(child) === tag &&
        namespaceOf(child) === HTML_NS,
    ) ?? null
  );
}

export function parseTabIndexAttribute(raw: string | null | undefined): number | null {
  if (raw == null) return null;
  const match = /^[\t\n\f\r ]*([+-]?\d+)/.exec(raw);
  if (match === null) return null;
  const value = Number(match[1]);
  if (!Number.isSafeInteger(value) || value < -2147483648 || value > 2147483647) return null;
  return value === 0 ? 0 : value;
}

export function isFirstSummaryOfDetails(el: FocusableNodeLike): boolean {
  if (localNameOf(el) !== "summary" || namespaceOf(el) !== HTML_NS) return false;
  const parent = el.parentElement;
  if (parent === null || localNameOf(parent) !== "details" || namespaceOf(parent) !== HTML_NS) {
    return false;
  }
  return firstChildByTag(parent, "summary") === el;
}

export function defaultTabIndex(el: FocusableNodeLike): 0 | -1 {
  const ns = namespaceOf(el);
  const tag = localNameOf(el);
  if (ns === SVG_NS) return tag === "a" ? 0 : -1;
  if (ns !== HTML_NS) return -1;
  if (ZERO_TABINDEX_TAGS.has(tag)) return 0;
  if (tag === "summary") return isFirstSummaryOfDetails(el) ? 0 : -1;
  if ((tag === "audio" || tag === "video") && hasAttr(el, "controls")) return 0;
  return -1;
}

export function getTabIndex(el: FocusableNodeLike): number {
  const parsed = parseTabIndexAttribute(attr(el, "tabindex"));
  return parsed !== null ? parsed : defaultTabIndex(el);
}

/** Writes the tabindex content attribute, coercing the value as a WebIDL long. */
export function setTabIndex(el: FocusableNodeLike, value: unknown): void {
  el.setAttribute?.("tabindex", String(Number(value) | 0));
}

/** Whether the element is inert, by its own/ancestor inert attribute or a modal dialog. */
export function isInert(el: FocusableNodeLike, hooks?: FocusContextHooks): boolean {
  const doc = el.ownerDocument ?? null;
  const modal =
    hooks?.getActiveModalDialog !== undefined && doc !== null
      ? hooks.getActiveModalDialog(doc)
      : null;
  let insideModal = false;
  for (
    let cur: FocusableNodeLike | null = el, hops = 0;
    cur !== null && hops < MAX_ANCESTOR_HOPS;
    cur = flatParent(cur), hops++
  ) {
    if (cur.nodeType === ELEMENT_NODE && hasAttr(cur, "inert")) return true;
    if (cur === modal) insideModal = true;
  }
  return modal !== null && !insideModal;
}

// CSS visibility inherits, so the nearest explicit value decides.
function visibilityHidden(style: object): boolean {
  const visibility = Reflect.get(style, "visibility");
  return visibility === "hidden" || visibility === "collapse";
}

function visibilityVisible(style: object): boolean {
  return Reflect.get(style, "visibility") === "visible";
}

// One upward pass for hidden ancestors and a disabled fieldset on the path.
function isHiddenOrDisabledAncestry(el: FocusableNodeLike): boolean {
  const isDisabledControl =
    namespaceOf(el) === HTML_NS && DISABLED_CONTROL_TAGS.has(localNameOf(el));
  if (isDisabledControl && hasAttr(el, "disabled")) return true;
  let cur: FocusableNodeLike | null = el;
  let childOnPath: FocusableNodeLike = el;
  let visibilityDecided = false;
  for (let hops = 0; cur !== null && hops < MAX_ANCESTOR_HOPS; hops++) {
    if (cur.nodeType === ELEMENT_NODE) {
      const style = cur.style ?? null;
      if (hasAttr(cur, "hidden")) return true;
      if (style !== null && Reflect.get(style, "display") === "none") return true;
      if (style !== null && !visibilityDecided) {
        if (visibilityHidden(style)) return true;
        visibilityDecided = visibilityVisible(style);
      }
    }
    if (
      isDisabledControl &&
      cur !== el &&
      localNameOf(cur) === "fieldset" &&
      namespaceOf(cur) === HTML_NS &&
      hasAttr(cur, "disabled")
    ) {
      // Descendants of the first legend are the one exempt branch of a disabled fieldset.
      const legend = firstChildByTag(cur, "legend");
      if (childOnPath !== legend) return true;
    }
    childOnPath = cur;
    cur = flatParent(cur);
  }
  return false;
}

function isScrollOverflow(value: unknown): boolean {
  return value === "scroll" || value === "auto";
}

function isScrollContainer(el: FocusableNodeLike): boolean {
  const style = el.style ?? null;
  if (
    style !== null &&
    ["overflow", "overflowX", "overflowY"].some((prop) =>
      isScrollOverflow(Reflect.get(style, prop)),
    )
  ) {
    return true;
  }
  const view: unknown = el.ownerDocument?.defaultView ?? null;
  const getCS: unknown = view === null ? null : Reflect.get(Object(view), "getComputedStyle");
  if (typeof getCS !== "function") return false;
  try {
    const cs: unknown = Reflect.apply(getCS, view, [el]);
    if (cs === null || typeof cs !== "object") return false;
    const overflow = Reflect.get(cs, "overflow");
    return (
      isScrollOverflow(Reflect.get(cs, "overflowX") ?? overflow) ||
      isScrollOverflow(Reflect.get(cs, "overflowY") ?? overflow)
    );
  } catch {
    // Page getComputedStyle can throw; a style failure must not make the element focusable.
    return false;
  }
}

function isNativelyFocusable(el: FocusableNodeLike, ns: string, tag: string): boolean {
  if (ns === SVG_NS) return tag === "a" && (hasAttr(el, "href") || hasAttr(el, "xlink:href"));
  if (ns !== HTML_NS) return false;
  // The editing host itself takes focus; descendants inherit isContentEditable but not focus.
  if (el.isContentEditable === true && el.parentElement?.isContentEditable !== true) return true;
  if (tag === "a" || tag === "area") return hasAttr(el, "href");
  if (["button", "input", "select", "textarea", "iframe", "frame"].includes(tag)) return true;
  if (tag === "summary") return isFirstSummaryOfDetails(el);
  if (tag === "audio" || tag === "video") return hasAttr(el, "controls");
  return isScrollContainer(el);
}

/** Whether Element.focus() may move focus to the element (HTML §6.6.3 focusable area). */
export function isFocusable(el: FocusableNodeLike, hooks?: FocusContextHooks): boolean {
  if (el.nodeType !== ELEMENT_NODE) return false;
  if (el.isConnected === false && !adoptedInMutableDocument.has(el)) {
    const root = rootOfNode(el);
    const view = (root as { defaultView?: unknown }).defaultView;
    if (root.nodeType !== DOCUMENT_NODE || view == null) return false;
  }
  if (isInert(el, hooks) || isHiddenOrDisabledAncestry(el)) return false;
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
  return node.getRootNode();
}

/** Retargets an active element to the document or shadow root that owns it. */
export function retargetActiveElement(
  root: FocusableNodeLike,
  currentActive: FocusableNodeLike | null,
): FocusableNodeLike | null {
  const docRoot = root.nodeType === DOCUMENT_NODE ? (root as FocusableDocumentLike) : null;
  const fallback = docRoot ? (docRoot.body ?? docRoot.documentElement ?? null) : null;
  if (currentActive === null || currentActive.isConnected === false) return fallback;
  let cur: FocusableNodeLike | null = currentActive;
  for (let hops = 0; cur !== null && hops < MAX_SHADOW_DEPTH; hops++) {
    const curRoot = rootOfNode(cur);
    if (curRoot === root) return cur;
    if (curRoot.nodeType !== DOCUMENT_FRAGMENT_NODE || !curRoot.host) return fallback;
    cur = curRoot.host;
  }
  return fallback;
}

function pushElementChildren(stack: FocusableNodeLike[], parent: FocusableNodeLike): void {
  const children = parent.childNodes;
  for (let i = children.length - 1; i >= 0; i--) {
    const child = children[i];
    if (child?.nodeType === ELEMENT_NODE) stack.push(child);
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
  for (let visited = 0; stack.length > 0; visited++) {
    if (visited >= MAX_DELEGATES_FOCUS_WALK) return null;
    const node = stack.pop();
    if (node === undefined) continue;
    if (node.shadowRoot?.delegatesFocus === true) {
      // Inner shadow first, then this host's light children; the host itself delegates.
      pushElementChildren(stack, node);
      pushElementChildren(stack, node.shadowRoot);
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
): { readonly kind: "noop" } | { readonly kind: "focus"; readonly target: FocusableNodeLike } {
  if (isInert(target, hooks)) return { kind: "noop" };
  const shadow = target.shadowRoot ?? null;
  if (shadow?.delegatesFocus === true) {
    // A shadow descendant already has focus: the host's focus() call keeps it.
    if (retargetActiveElement(shadow, currentActive) !== null) return { kind: "noop" };
    const delegated = findFirstFocusableInShadowTree(shadow, hooks);
    return delegated !== null ? { kind: "focus", target: delegated } : { kind: "noop" };
  }
  if (isFocusable(target, hooks)) return { kind: "focus", target };
  // HTML §4.10.4: focusing a non-focusable <label> forwards focus to its associated control.
  if (namespaceOf(target) === HTML_NS && localNameOf(target) === "label") {
    const control = Reflect.get(target, "control") as FocusableNodeLike | null | undefined;
    if (control && control !== target && isFocusable(control, hooks)) {
      return { kind: "focus", target: control };
    }
  }
  return { kind: "noop" };
}

/** The FocusEventInit focus/blur events need, including the window as view. */
export function createFocusEventInit(
  relatedTarget: Idl.EventTarget | null,
  ownerDocument: FocusableOwnerDocumentLike | null | undefined,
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
export function documentHasFocus(doc: FocusableOwnerDocumentLike): boolean {
  return doc.defaultView != null;
}

function isNodeType(value: unknown, nodeType: number): value is FocusableNodeLike {
  return value !== null && typeof value === "object" && Reflect.get(value, "nodeType") === nodeType;
}

function requireElement(value: unknown): FocusableNodeLike {
  if (!isNodeType(value, ELEMENT_NODE)) throw new TypeError("Illegal invocation");
  return value;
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
      if (nodeType === DOCUMENT_FRAGMENT_NODE && (this.host === undefined || this.host === null)) {
        throw new TypeError("Illegal invocation");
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
