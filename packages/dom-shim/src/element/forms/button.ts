// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements HTMLButtonElement reflection, form ownership, validity, and activation behavior.

import type * as Idl from "../../idl/types.generated.js";
import { ELEMENT_NODE, HTML_NS, MAX_SHADOW_ROOT_HOPS } from "../../constants.js";
import { asciiLowercase } from "../../util/strings.js";
import { dispatchTrustedEvent } from "../../events/dispatch.js";
import { KsCommandEvent } from "../../events/event.js";
import { closeDialogFromCommand, openDialogFromCommand, requestCloseDialog } from "../dialog.js";
import {
  defineAttribute,
  defineReflectedEnumWithDefaults,
  defineReflectedString,
  defineReflectedBoolean,
} from "../reflect.js";
import { activateFormButton, resolveFormOwner } from "./listed.js";
import { installValidityMixin, type ValidityMember } from "./validity.js";
import { labelsForControl } from "./labelable.js";
import { elementWithIdInTree } from "../html-tag.js";
import { activationBehavior, Element } from "../element.js";
import {
  clearExplicitElement,
  getExplicitElement,
  setExplicitElement,
} from "../explicit-elements.js";
import { HTMLElement } from "../html-element.js";
import { HTMLInputElement } from "./input.js";
import { HTMLSelectElement } from "./select.js";
import type { HTMLFormElement } from "./form.js";

const BUTTON_TYPES = new Set(["submit", "reset", "button"]);

// installValidityMixin and the loops below the class install these.
interface HTMLButtonElement extends Pick<
  Idl.HTMLButtonElement,
  | ValidityMember
  | "formAction"
  | "formEnctype"
  | "formMethod"
  | "formNoValidate"
  | "formTarget"
  | "popoverTargetElement"
  | "popoverTargetAction"
> {}

class HTMLButtonElement extends HTMLElement implements Idl.HTMLButtonElement {
  override get type() {
    const raw = (this.getAttribute("type") || "").toLowerCase();
    if (BUTTON_TYPES.has(raw)) return raw;
    // The Auto state is a submit button only without command or commandfor and outside <select>.
    // https://html.spec.whatwg.org/#dom-button-type
    if (this.hasAttribute("command") || this.hasAttribute("commandfor")) {
      return "button";
    }
    const parent = this.parentNode;
    if (parent instanceof HTMLSelectElement) return "button";
    return "submit";
  }
  override set type(v) {
    this.setAttribute("type", String(v));
  }
  get command() {
    return normalizeCommandValue(this.getAttribute("command"));
  }
  set command(v) {
    this.setAttribute("command", String(v));
  }
  get commandForElement(): Idl.Element | null {
    const explicit = getExplicitElement(this, "commandfor");
    if (explicit !== undefined) {
      if (this.getAttribute("commandfor") !== "") {
        // A non-empty attribute means a page write replaced the stored reference.
        clearExplicitElement(this, "commandfor");
      } else {
        const explicitRoot = rootNodeOf(explicit);
        const ownRoot = rootNodeOf(this);
        return explicitRoot !== null &&
          ownRoot !== null &&
          isShadowIncludingAncestorOf(explicitRoot, ownRoot)
          ? explicit
          : null;
      }
    }
    const ref = this.getAttribute("commandfor");
    if (ref === null || ref === "") return null;
    const found = elementWithIdInTree(this, ref);
    return found !== null && found.nodeType === ELEMENT_NODE ? found : null;
  }
  set commandForElement(value: Idl.Element | null) {
    if (value === null || value === undefined) {
      clearExplicitElement(this, "commandfor");
      this.removeAttribute("commandfor");
      return;
    }
    const target = elementReferenceOf(value);
    if (target === null) {
      throw new TypeError(
        "Failed to set the 'commandForElement' property on 'HTMLButtonElement': " +
          "Failed to convert value to 'Element'.",
      );
    }
    // The attribute is written first so an attribute-mutation hook cannot drop the reference.
    this.setAttribute("commandfor", "");
    setExplicitElement(this, "commandfor", target);
  }
  override get value() {
    return this.getAttribute("value") || "";
  }
  override set value(v) {
    this.setAttribute("value", String(v));
  }
  get name() {
    return this.getAttribute("name") || "";
  }
  set name(v) {
    this.setAttribute("name", String(v));
  }
  override get disabled() {
    return this.hasAttribute("disabled");
  }
  override set disabled(v) {
    if (v) this.setAttribute("disabled", "");
    else this.removeAttribute("disabled");
  }
  override get autofocus() {
    return this.hasAttribute("autofocus");
  }
  override set autofocus(v) {
    if (v) this.setAttribute("autofocus", "");
    else this.removeAttribute("autofocus");
  }
  override get form(): HTMLFormElement | null {
    return resolveFormOwner(this);
  }
  get labels() {
    return labelsForControl(this);
  }
  override [activationBehavior](): void {
    const type = this.type;
    if (type === "submit" || type === "reset") activateFormButton(this, type);
  }
}
installValidityMixin(HTMLButtonElement);

// The content attribute is the source of truth: setting the IDL attribute stores the target and
// writes an empty attribute, and any later attribute mutation replaces it.
// https://html.spec.whatwg.org/multipage/common-dom-interfaces.html
// #reflecting-content-attributes-in-idl-attributes:element
function popoverTargetFromAttribute(el: Idl.Element): Idl.Element | null {
  const explicit = getExplicitElement(el, "popovertarget");
  if (explicit) {
    // Element's attribute steps clear the reference, so a non-empty attribute here came
    // through a path they do not cover, such as an Attr node write.
    if (el.getAttribute("popovertarget") === "") return explicit;
    clearExplicitElement(el, "popovertarget");
  }
  let raw: string | null;
  try {
    raw = el.getAttribute("popovertarget");
  } catch {
    return null;
  }
  if (raw == null || raw === "") return null;
  const found = elementWithIdInTree(el, raw);
  return found && found.nodeType === ELEMENT_NODE ? found : null;
}

for (const cls of [HTMLInputElement, HTMLButtonElement]) {
  defineAttribute(cls.prototype, "popoverTargetElement", {
    get() {
      return popoverTargetFromAttribute(this);
    },
    // The value is not checked to be an Element, only to have nodeType 1.
    set(v) {
      if (v == null || v.nodeType !== ELEMENT_NODE) {
        clearExplicitElement(this, "popovertarget");
        this.removeAttribute("popovertarget");
        return;
      }
      if (v instanceof Element) {
        // Write the attribute first: Element's attribute steps clear the explicit reference.
        this.setAttribute("popovertarget", "");
        setExplicitElement(this, "popovertarget", v);
        return;
      }
      // A wrapper that is not an Element still resolves through its ID.
      let id = "";
      try {
        id = v.getAttribute("id") || "";
      } catch {}
      this.setAttribute("popovertarget", id);
    },
  });
  defineReflectedEnumWithDefaults(
    cls.prototype,
    "popoverTargetAction",
    "popovertargetaction",
    ["toggle", "show", "hide"],
    "toggle",
    "toggle",
  );
  // A missing or empty formaction gives the document's URL.
  defineAttribute(cls.prototype, "formAction", {
    get() {
      const v = this.getAttribute("formaction");
      if (v == null || v === "") {
        const doc = this.ownerDocument;
        if (doc && typeof doc.URL === "string" && doc.URL) return doc.URL;
        return "";
      }
      try {
        return new URL(v, this.baseURI || undefined).toString();
      } catch {
        return v;
      }
    },
    set(value) {
      this.setAttribute("formaction", String(value));
    },
  });
  // Missing and invalid values have different defaults for form submission overrides.
  // https://html.spec.whatwg.org/#attr-fs-formenctype
  defineReflectedEnumWithDefaults(
    cls.prototype,
    "formEnctype",
    "formenctype",
    ["application/x-www-form-urlencoded", "multipart/form-data", "text/plain"],
    "",
    "application/x-www-form-urlencoded",
  );
  defineReflectedEnumWithDefaults(
    cls.prototype,
    "formMethod",
    "formmethod",
    ["get", "post", "dialog"],
    "",
    "get",
  );
  defineReflectedString(cls.prototype, "formTarget", "formtarget");
  defineReflectedBoolean(cls.prototype, "formNoValidate", "formnovalidate");
}

const BUILTIN_DIALOG_COMMANDS: ReadonlySet<string> = new Set([
  "show-modal",
  "close",
  "request-close",
]);
const BUILTIN_POPOVER_COMMANDS: ReadonlySet<string> = new Set([
  "toggle-popover",
  "show-popover",
  "hide-popover",
]);
const ALL_BUILTIN_COMMANDS: ReadonlySet<string> = new Set([
  ...BUILTIN_DIALOG_COMMANDS,
  ...BUILTIN_POPOVER_COMMANDS,
]);
const POPOVER_ATTRIBUTE_VALUES: ReadonlySet<string> = new Set(["", "auto", "manual", "hint"]);
const POPOVER_COMMAND_ACTIONS: Readonly<Record<string, "show" | "hide" | "toggle">> = {
  "show-popover": "show",
  "hide-popover": "hide",
  "toggle-popover": "toggle",
};

// The command attribute is a valid custom command only with the two-dash prefix, and a valid
// built-in command only in its ASCII-lowercase form.
// https://html.spec.whatwg.org/multipage/form-elements.html#dom-button-command
function normalizeCommandValue(raw: string | null): string {
  if (raw === null) return "";
  if (raw.startsWith("--")) return raw;
  const lower = asciiLowercase(raw);
  return ALL_BUILTIN_COMMANDS.has(lower) ? lower : "";
}

function rootNodeOf(node: object): object | null {
  const getRootNode: unknown = Reflect.get(node, "getRootNode");
  if (typeof getRootNode !== "function") return null;
  try {
    const root: unknown = Reflect.apply(getRootNode, node, []);
    return root !== null && typeof root === "object" ? root : null;
  } catch {
    return null;
  }
}

// The shadow-including tree order test that decides whether an explicitly set invokee is
// reachable from the invoker's tree. A shadow root hides its light-DOM descendants' targets.
// https://dom.spec.whatwg.org/#concept-shadow-including-inclusive-ancestor
function isShadowIncludingAncestorOf(candidateRoot: object, nodeRoot: object): boolean {
  let current: object | null = nodeRoot;
  for (let hops = 0; current !== null && hops < MAX_SHADOW_ROOT_HOPS; hops++) {
    if (current === candidateRoot) return true;
    const host: unknown = Reflect.get(current, "host");
    if (host === null || typeof host !== "object") return false;
    current = rootNodeOf(host);
  }
  return false;
}

function isElementLike(value: unknown): value is Element {
  return (
    value !== null && typeof value === "object" && Reflect.get(value, "nodeType") === ELEMENT_NODE
  );
}

function elementReferenceOf(value: unknown): Element | null {
  return isElementLike(value) ? value : null;
}

function resolveCommandTarget(button: Element): Element | null {
  let candidate: unknown;
  try {
    candidate = Reflect.get(button, "commandForElement");
  } catch {
    return null;
  }
  return elementReferenceOf(candidate);
}

function isPopoverCommandTarget(target: Element): boolean {
  const value = target.getAttribute("popover");
  return value !== null && POPOVER_ATTRIBUTE_VALUES.has(asciiLowercase(value));
}

function commandAppliesTo(command: string, target: Element): boolean {
  if (command.startsWith("--")) return true;
  if (BUILTIN_DIALOG_COMMANDS.has(command)) return target.localName === "dialog";
  if (BUILTIN_POPOVER_COMMANDS.has(command)) return isPopoverCommandTarget(target);
  return false;
}

// A form-associated button only invokes commands with an explicit type=button; the implicit
// submit type and an invalid type both keep the command inactive.
// https://html.spec.whatwg.org/multipage/form-elements.html#attr-button-type
function isCommandInactiveFormButton(button: Element, rawType: string): boolean {
  if (rawType === "submit" || rawType === "reset") return true;
  let form: unknown;
  try {
    form = Reflect.get(button, "form");
  } catch {
    return true;
  }
  return form !== null && form !== undefined && rawType !== "button";
}

function commandReturnValue(button: Element): string | undefined {
  return button.hasAttribute("value") ? (button.getAttribute("value") ?? "") : undefined;
}

function runPopoverCommand(
  target: Element,
  source: Element | null,
  action: "show" | "hide" | "toggle",
): void {
  if (!(target instanceof HTMLElement)) return;
  const options: Idl.TogglePopoverOptions = source instanceof HTMLElement ? { source } : {};
  try {
    if (action === "show") target.showPopover(options);
    else if (action === "hide") target.hidePopover();
    else target.togglePopover(options);
  } catch {
    // A command's default action reports no exception to the click that ran it.
  }
}

function runCommandDefaultAction(command: string, target: Element, button: Element): void {
  if (command === "show-modal") {
    openDialogFromCommand(target, true, button);
    return;
  }
  if (command === "close" || command === "request-close") {
    const value = commandReturnValue(button);
    if (command === "close") closeDialogFromCommand(target, value, button);
    else requestCloseDialog(target, value, button);
    return;
  }
  const action = POPOVER_COMMAND_ACTIONS[command];
  if (action !== undefined) runPopoverCommand(target, button, action);
}

/**
 * Runs a button's command invocation: snapshots the command, dispatches a trusted CommandEvent,
 * then applies the built-in default action. https://html.spec.whatwg.org/#attr-button-commandfor
 */
export function invokeButtonCommand(button: Element): boolean {
  if (button.localName !== "button" || button.namespaceURI !== HTML_NS) return false;
  if (Reflect.get(button, "disabled") === true) return false;
  const rawType = asciiLowercase(button.getAttribute("type") ?? "");
  if (isCommandInactiveFormButton(button, rawType)) return false;
  const target = resolveCommandTarget(button);
  if (target === null) return false;
  // The command is snapshotted before dispatch: a listener that rewrites the attribute does not
  // change the invocation in flight.
  const command = normalizeCommandValue(button.getAttribute("command"));
  if (command === "") return false;
  if (!commandAppliesTo(command, target)) return false;
  const event = new KsCommandEvent("command", {
    bubbles: false,
    cancelable: true,
    composed: true,
    source: button,
    command,
  });
  dispatchTrustedEvent(target, event);
  if (event.defaultPrevented) return true;
  runCommandDefaultAction(command, target, button);
  return true;
}

export { HTMLButtonElement };
