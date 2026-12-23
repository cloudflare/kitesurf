// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements form ownership, associated-control collections, and submit/reset behavior.

import type * as Idl from "../../idl/types.generated.js";
import { HTML_NS } from "../../constants.js";
import {
  makeHtmlCollection,
  HTMLFormControlsCollectionCls,
  makeNodeList,
  ksGlobal,
  windowObj,
  dom,
  formsAllowed,
  topNavigationAllowed,
} from "../../state.js";
import { parseUrlForNode, urlencodedSerialize } from "../../text-encoding.js";
import { dispatchTrustedEvent } from "../../events/dispatch.js";
import { elemNs, formBehindProxy, optionSelected } from "../../registries.js";
import {
  getInternalState,
  type IframePost,
  sendUpstreamEvent as ksSendUpstreamEvent,
} from "../../internal-state.js";
import { fileInputFiles, fileInputLists } from "../../file-input.js";
import { KsSubmitEvent, KsEvent } from "../../events/event.js";
import {
  defineReflectedString,
  defineReflectedEnumWithDefaults,
  defineReflectedBoolean,
} from "../reflect.js";
import {
  inputTypeOf,
  inputStateOf,
  ksPushInputText,
  ksSanitizeInputValue,
  uncheckSiblingRadios,
} from "./input-state.js";
import {
  compareTreeOrder,
  formListedDescendants,
  isFormListed,
  resolveFormOwner,
} from "./listed.js";
import { selectOptions, resyncSelectLabel } from "./select-options.js";
import {
  namedTargetIframe,
  formEncoding,
  collectFormEntries,
  encodeFormBody,
  formStringEntries,
  submitButtonOf,
} from "./submission.js";
import { type Element, elementAttributes, reflectedTokenList } from "../element.js";
import { HTMLElement } from "../html-element.js";
import { HTMLInputElement } from "./input.js";
import { HTMLTextAreaElement } from "./textarea.js";
import { HTMLSelectElement } from "./select.js";
import type {
  HTMLFormControlsCollectionCls as HTMLFormControlsCollection,
  NodeListCls,
} from "../../collections.js";

const elementsCollections = new WeakMap<object, HTMLFormControlsCollection>();
const formsFiringSubmit = new WeakSet<object>();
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
const formRelListCache = new WeakMap<object, ReturnType<typeof reflectedTokenList>>();

// A control the constraint validation API can check: it exposes willValidate and validity.
type ValidatableControl = Idl.Element & {
  readonly willValidate: boolean;
  readonly validity: { readonly valid: boolean };
};

function isValidatableControl(element: Idl.Element): element is ValidatableControl {
  const validity: unknown = Reflect.get(element, "validity");
  return (
    typeof Reflect.get(element, "willValidate") === "boolean" &&
    validity !== null &&
    typeof validity === "object" &&
    typeof Reflect.get(validity, "valid") === "boolean"
  );
}

interface DialogLike {
  readonly open: boolean;
  close(returnValue?: string): void;
}

// The nearest ancestor <dialog> a method=dialog submission closes.
function dialogBehind(element: Element): DialogLike | null {
  const dialog = element.closest("dialog");
  if (!dialog) return null;
  const open: unknown = Reflect.get(dialog, "open");
  const close: unknown = Reflect.get(dialog, "close");
  if (typeof open !== "boolean" || typeof close !== "function") return null;
  return dialog as Element & DialogLike;
}

function resetInput(input: HTMLInputElement) {
  const type = inputTypeOf(input);
  if (type === "checkbox" || type === "radio") {
    const state = inputStateOf(input);
    state.checkedDirty = false;
    state.checked = false;
    try {
      dom.setCheckboxChecked(input._id, input.hasAttribute("checked"));
    } catch {}
    // Resetting can check a radio, which unchecks the group member it displaces.
    if (type === "radio" && input.hasAttribute("checked")) {
      const name = input.getAttribute("name");
      if (name) uncheckSiblingRadios(input, name);
    }
    return;
  }
  if (type === "submit" || type === "reset" || type === "button" || type === "image") return;
  if (type === "file") {
    fileInputFiles.delete(input._id);
    fileInputLists.delete(input._id);
  }
  const state = inputStateOf(input);
  state.valueDirty = false;
  state.value = "";
  state.userEdited = false;
  // The reset value is the current content attribute, never a cached default.
  ksPushInputText(input, ksSanitizeInputValue(input, input.getAttribute("value") ?? ""));
}

function resetTextArea(textarea: HTMLTextAreaElement) {
  const state = inputStateOf(textarea);
  state.valueDirty = false;
  state.value = "";
  state.userEdited = false;
  ksPushInputText(textarea, textarea.textContent ?? "");
}

function resetSelect(select: HTMLSelectElement) {
  const options = selectOptions(select);
  for (const option of options) {
    optionSelected.set(option._id, {
      selected: option.defaultSelected,
      dirty: false,
    });
  }
  if (!select.multiple) {
    let anySelected = false;
    for (const option of options) {
      if (optionSelected.get(option._id)?.selected) {
        anySelected = true;
        break;
      }
    }
    if (!anySelected) {
      for (const option of options) {
        if (option.disabled) continue;
        optionSelected.set(option._id, { selected: true, dirty: false });
        break;
      }
    }
  }
  resyncSelectLabel(select);
}

interface QuerySelectorTree {
  querySelectorAll(selector: string): ArrayLike<Element>;
}

// A document, detached document or shadow root queries only its own tree.
function isQuerySelectorTree(root: object): root is QuerySelectorTree {
  return typeof Reflect.get(root, "querySelectorAll") === "function";
}

// A control belongs to the form when the engine's ownership walk lands on it. Compute it here:
// a control's form getter is page-patchable, and not every listed interface exposes one.
function isOwnedBy(control: Element, form: HTMLFormElement): boolean {
  const owner = resolveFormOwner(control);
  return owner !== null && formBehindProxy(owner) === form;
}

// Controls outside the form associate through its ID, so they come from the form's own tree:
// a shadow root's externals are not the document's.
function externalFormControls(
  form: HTMLFormElement,
  formId: string,
  seen: Set<Element>,
): Element[] {
  const root = form.getRootNode();
  if (!isQuerySelectorTree(root)) return [];
  try {
    const matches = Array.from(root.querySelectorAll("[form]"));
    // Compare the attribute value, never a selector built from the ID.
    return matches.filter(
      (e) =>
        !seen.has(e) && e.getAttribute("form") === formId && isFormListed(e) && isOwnedBy(e, form),
    );
  } catch {
    return [];
  }
}

// Every listed control the form owns, in tree order: its descendants plus the controls that
// associate through its ID. Includes <input type=image>, which form.elements leaves out.
function ownedListedControls(form: HTMLFormElement, seen: Set<Element>): Element[] {
  const out: Element[] = [];
  for (const control of formListedDescendants(form)) {
    if (!isOwnedBy(control, form)) continue;
    out.push(control);
    seen.add(control);
  }
  const formId = elementAttributes.get.call(form, "id");
  let addedExternal = false;
  if (formId && form.isConnected) {
    for (const e of externalFormControls(form, formId, seen)) {
      out.push(e);
      seen.add(e);
      addedExternal = true;
    }
  }
  if (addedExternal) out.sort(compareTreeOrder);
  return out;
}

interface HTMLFormElement extends Pick<Idl.HTMLFormElement, "rel"> {}

class HTMLFormElement extends HTMLElement implements Idl.HTMLFormElement {
  get elements() {
    // Keyed and compared by the form behind the proxy, so page and engine share one list.
    const form = formBehindProxy(this);
    const cached = elementsCollections.get(form);
    if (cached) return cached;
    const coll = makeHtmlCollection<HTMLFormControlsCollection>(() => {
      const out: Element[] = [];
      for (const control of ownedListedControls(form, new Set<Element>())) {
        // HTML §4.10.3: an image button is not in form.elements.
        if (control instanceof HTMLInputElement && inputTypeOf(control) === "image") continue;
        out.push(control);
      }
      return out;
    }, HTMLFormControlsCollectionCls);
    elementsCollections.set(form, coll);
    return coll;
  }
  get length() {
    return formBehindProxy(this).elements.length;
  }
  override get relList(): Idl.DOMTokenList {
    return reflectedTokenList(formBehindProxy(this), formRelListCache, "rel", FORM_REL_SUPPORTED);
  }
  override set relList(value: string) {
    elementAttributes.set.call(formBehindProxy(this), "rel", String(value));
  }
  namedItem(name: string): Element | NodeListCls | null {
    if (!name) return null;
    const els = formBehindProxy(this).elements;
    const matches: Element[] = [];
    for (let i = 0; i < els.length; i++) {
      const e = els[i];
      if (!e) continue;
      if (e.id === name || e.getAttribute("name") === name) {
        matches.push(e);
      }
    }
    if (matches.length === 0) return null;
    if (matches.length === 1) return matches[0] ?? null;
    return makeNodeList(() => matches);
  }
  item(index: number): Element | null {
    const els = formBehindProxy(this).elements;
    const i = Number(index) | 0;
    return els[i] ?? null;
  }
  get action() {
    const raw = elementAttributes.get.call(this, "action");
    if (raw == null || raw === "") {
      try {
        const doc = ksGlobal.document;
        return String(doc?.URL || "");
      } catch {
        return "";
      }
    }
    try {
      return new URL(raw, formBehindProxy(this).baseURI || undefined).toString();
    } catch {
      return raw;
    }
  }
  set action(v) {
    elementAttributes.set.call(this, "action", String(v));
  }
  get method() {
    const raw = (elementAttributes.get.call(this, "method") || "").toLowerCase();
    if (raw === "post" || raw === "dialog") return raw;
    return "get";
  }
  set method(v) {
    elementAttributes.set.call(this, "method", String(v));
  }
  get enctype() {
    const raw = (elementAttributes.get.call(this, "enctype") || "").toLowerCase();
    if (raw === "multipart/form-data") return raw;
    if (raw === "text/plain") return raw;
    return "application/x-www-form-urlencoded";
  }
  set enctype(v) {
    elementAttributes.set.call(this, "enctype", String(v));
  }
  get encoding() {
    return formBehindProxy(this).enctype;
  }
  set encoding(v) {
    formBehindProxy(this).enctype = v;
  }
  get name() {
    return elementAttributes.get.call(this, "name") || "";
  }
  set name(v) {
    elementAttributes.set.call(this, "name", String(v));
  }
  get target() {
    return elementAttributes.get.call(this, "target") || "";
  }
  set target(v) {
    elementAttributes.set.call(this, "target", String(v));
  }
  get acceptCharset() {
    return elementAttributes.get.call(this, "accept-charset") || "";
  }
  set acceptCharset(v) {
    elementAttributes.set.call(this, "accept-charset", String(v));
  }
  get autocomplete() {
    const raw = (elementAttributes.get.call(this, "autocomplete") || "").toLowerCase();
    return raw === "off" ? "off" : "on";
  }
  set autocomplete(v) {
    elementAttributes.set.call(this, "autocomplete", String(v));
  }
  get noValidate() {
    return elementAttributes.has.call(this, "novalidate");
  }
  set noValidate(v) {
    if (v) elementAttributes.set.call(this, "novalidate", "");
    else elementAttributes.remove.call(this, "novalidate");
  }
  submit() {
    // HTML §4.10.21.3: submit() submits without firing submit or running validation.
    if (!formBehindProxy(this).isConnected) return;
    this.__ksPerformSubmission(null);
  }
  requestSubmit(submitter?: Idl.HTMLElement | null) {
    if (submitter !== null && submitter !== undefined) {
      const button = submitButtonOf(submitter);
      if (!button) {
        throw new TypeError(
          "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not a submit button.",
        );
      }
      const owner = button.form;
      if (!owner || formBehindProxy(owner) !== formBehindProxy(this)) {
        throw new DOMException(
          "Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not owned by this form element.",
          "NotFoundError",
        );
      }
    }
    this.__ksRequestSubmit(submitter ?? null);
  }
  __ksFiringSubmit(fire: () => void): void {
    formsFiringSubmit.add(formBehindProxy(this));
    try {
      fire();
    } finally {
      formsFiringSubmit.delete(formBehindProxy(this));
    }
  }
  __ksRequestSubmit(submitter?: Idl.HTMLElement | null): string | null {
    const form = formBehindProxy(this);
    if (!form.isConnected) return null;
    // HTML §4.10.21.3 step 6.1: a requestSubmit() re-entering the submission is a no-op.
    if (formsFiringSubmit.has(form)) return null;
    const button = submitter ?? null;
    const skipValidation =
      form.noValidate || (button !== null && button.hasAttribute("formnovalidate"));
    if (!skipValidation && !this.reportValidity()) return null;
    const ev = new KsSubmitEvent("submit", {
      bubbles: true,
      cancelable: true,
      submitter: button,
    });
    this.__ksFiringSubmit(() => form.dispatchEvent.call(this, ev));
    if (ev.defaultPrevented) return null;
    return this.__ksPerformSubmission(button);
  }
  __ksPerformSubmission(submitter: Idl.HTMLElement | null): string | null {
    // The sandboxed forms flag aborts submission after the submit event has fired.
    if (!formsAllowed) return null;
    let targetFrame: Element | null = null;
    let targetsTop = false;
    try {
      const targetAttr =
        submitter && submitter.hasAttribute && submitter.hasAttribute("formtarget")
          ? submitter.getAttribute("formtarget") || ""
          : elementAttributes.get.call(this, "target") || "";
      const keyword = targetAttr.toLowerCase();
      if (targetAttr && keyword !== "_self" && keyword !== "_top" && keyword !== "_parent") {
        if (keyword === "_blank") return null;
        targetFrame = namedTargetIframe(this, targetAttr);
        if (!targetFrame) return null;
      }
      targetsTop = keyword === "_top" || keyword === "_parent";
    } catch (error) {
      try {
        console.warn("[kitesurf-form] target resolution failed", {
          error: error instanceof Error ? error.message : String(error),
        });
      } catch {}
    }
    if (targetsTop && !topNavigationAllowed) return null;
    try {
      const submitterHas = (attr: string) =>
        !!(submitter && submitter.hasAttribute && submitter.hasAttribute("form" + attr));
      const submitterAttr = (attr: string) =>
        submitter && submitter.getAttribute ? submitter.getAttribute("form" + attr) : null;
      const resolveMethod = (raw: string | null) => {
        const m = (raw || "").toLowerCase();
        return m === "get" || m === "post" || m === "dialog" ? m : "get";
      };
      const resolveEnctype = (raw: string | null) => {
        const e = (raw || "").toLowerCase();
        return e === "multipart/form-data" || e === "text/plain"
          ? e
          : "application/x-www-form-urlencoded";
      };
      const method = submitterHas("method")
        ? resolveMethod(submitterAttr("method"))
        : resolveMethod(elementAttributes.get.call(this, "method"));
      if (method === "dialog") {
        // HTML §4.10.21.3: a dialog submission closes the nearest open <dialog>.
        const dialog = dialogBehind(this);
        if (dialog && dialog.open) {
          const value = submitter !== null ? submitter.getAttribute("value") : null;
          if (value === null) dialog.close();
          else dialog.close(value);
        }
        return null;
      }
      const base = (windowObj && windowObj.location && windowObj.location.href) || undefined;
      const actionAttr = submitterHas("action")
        ? submitterAttr("action")
        : elementAttributes.get.call(this, "action");
      const url = parseUrlForNode(
        this,
        actionAttr && actionAttr.length ? actionAttr : base || "about:blank",
        base,
      );
      const encoding = formEncoding(this);
      const entries = collectFormEntries(this, submitter, encoding);
      // A formdata listener re-entered submission; HTML aborts this one.
      if (entries === null) return null;
      let navReq;
      let post: IframePost | undefined;
      if (method === "post") {
        const enctype = submitterHas("enctype")
          ? resolveEnctype(submitterAttr("enctype"))
          : resolveEnctype(elementAttributes.get.call(this, "enctype"));
        post = encodeFormBody(enctype, entries, encoding);
        navReq = { url: url.toString(), postData: post.body, postContentType: post.contentType };
      } else {
        url.search = urlencodedSerialize(formStringEntries(entries), encoding);
        navReq = { url: url.toString() };
      }
      if (targetFrame) {
        getInternalState().navigateIframe?.(targetFrame, navReq.url, post);
        return null;
      }
      const cs = getInternalState();
      if (cs.dispatchingUserEvent) {
        // Defer navigation until the trusted user event finishes, preserving default-action order.
        cs.pendingSubmitNav = navReq;
      } else if (typeof ksSendUpstreamEvent === "function") {
        ksSendUpstreamEvent({ event: "kitesurf.formSubmitNavigate", params: navReq });
      }
      return method === "post" ? null : navReq.url;
    } catch {
      return null;
    }
  }
  reset() {
    let info: { nodeName?: unknown } | null = null;
    try {
      info = dom.nodeInfo(this._id);
    } catch {}
    const namespace = elemNs.get(this._id);
    if (
      !info ||
      String(info.nodeName || "").toUpperCase() !== "FORM" ||
      (namespace && namespace.ns !== HTML_NS)
    ) {
      throw new TypeError("Illegal invocation");
    }
    const ev = new KsEvent("reset", { bubbles: true, cancelable: true });
    dispatchTrustedEvent(this, ev);
    if (ev.defaultPrevented) return;
    const els = formBehindProxy(this).elements;
    for (let i = 0; i < els.length; i++) {
      const e = els[i];
      if (e instanceof HTMLInputElement) {
        resetInput(e);
      } else if (e instanceof HTMLTextAreaElement) {
        resetTextArea(e);
      } else if (e instanceof HTMLSelectElement) {
        resetSelect(e);
      }
    }
  }
  checkValidity() {
    return staticallyValidate(formBehindProxy(this));
  }
  reportValidity() {
    return staticallyValidate(formBehindProxy(this));
  }
}

// HTML §4.10.20.3: snapshot the invalid controls first, then fire invalid on each in tree order,
// so a listener that moves controls cannot skip or repeat one.
function staticallyValidate(form: HTMLFormElement): boolean {
  const invalid: Element[] = [];
  for (const control of ownedListedControls(form, new Set<Element>())) {
    if (!isValidatableControl(control)) continue;
    if (!control.willValidate) continue;
    if (!control.validity.valid) invalid.push(control);
  }
  for (const control of invalid) {
    try {
      control.dispatchEvent(new KsEvent("invalid", { bubbles: false, cancelable: true }));
    } catch {}
  }
  return invalid.length === 0;
}

defineReflectedString(HTMLFormElement.prototype, "rel", "rel");
defineReflectedString(HTMLFormElement.prototype, "acceptCharset", "accept-charset");

defineReflectedEnumWithDefaults(
  HTMLFormElement.prototype,
  "enctype",
  "enctype",
  ["application/x-www-form-urlencoded", "multipart/form-data", "text/plain"],
  "application/x-www-form-urlencoded",
  "application/x-www-form-urlencoded",
);
defineReflectedEnumWithDefaults(
  HTMLFormElement.prototype,
  "method",
  "method",
  ["get", "post", "dialog"],
  "get",
  "get",
);
defineReflectedEnumWithDefaults(
  HTMLFormElement.prototype,
  "autocomplete",
  "autocomplete",
  ["on", "off"],
  "on",
  "on",
);
defineReflectedBoolean(HTMLFormElement.prototype, "noValidate", "novalidate");

export { HTMLFormElement };
