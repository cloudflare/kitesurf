// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements ElementInternals, through which a custom element acts as a form control and reaches
// its own shadow root, and installs attachInternals.

import { HTMLElement } from "./element/index.js";
import { labelsForControl } from "./element/forms/labelable.js";
import { isFormAssociated, resolveFormOwner } from "./element/forms/listed.js";
import { setFormAssociatedValue } from "./element/forms/submission.js";
import {
  checkControlValidity,
  internalsValidationMessage,
  makeValidityState,
  setInternalsValidity,
  willValidate,
} from "./element/forms/validity.js";
import { toFormAssociatedValue } from "./form-data.js";
import type * as Idl from "./idl/types.generated.js";
import { ksInternals } from "./internals.js";
import { dom, shadowRootFor } from "./state.js";

const ElementInternalsToken = Symbol("kitesurfElementInternals");

const notSupported = (message: string): DOMException =>
  new DOMException(message, "NotSupportedError");

// The ARIA members are not implemented: a value that a page writes stays on the object, and the
// accessibility tree does not read it.
export class ElementInternalsImpl implements Idl.ElementInternals {
  readonly #target: HTMLElement;
  readonly #states = new Set<string>();
  constructor(target?: HTMLElement, token?: symbol) {
    if (target === undefined || token !== ElementInternalsToken) {
      throw new TypeError("Illegal constructor");
    }
    this.#target = target;
  }
  #control(): HTMLElement {
    if (isFormAssociated(this.#target)) return this.#target;
    throw notSupported("ElementInternals: the element's class is not form-associated");
  }
  get shadowRoot(): ReturnType<typeof shadowRootFor> | null {
    const rootId = dom.shadowRootId(this.#target._id);
    return rootId < 0 ? null : shadowRootFor(rootId);
  }
  get states(): Set<string> {
    return this.#states;
  }
  get form(): ReturnType<typeof resolveFormOwner> {
    return resolveFormOwner(this.#control());
  }
  get labels(): ReturnType<typeof labelsForControl> {
    return labelsForControl(this.#control());
  }
  // The second argument is for restoring a form after a navigation, which the engine does not do.
  // Pages may still pass it.
  setFormValue(value: unknown, _state?: unknown): void {
    setFormAssociatedValue(this.#control(), toFormAssociatedValue(value));
  }
  // The third argument places the message on the screen, and the engine shows none.
  // It is not checked either.
  setValidity(flags?: Idl.ValidityStateFlags, message?: string, _anchor?: Idl.HTMLElement): void {
    setInternalsValidity(this.#control(), flags ?? {}, String(message ?? ""));
  }
  get willValidate(): boolean {
    return willValidate(this.#control());
  }
  get validity(): ReturnType<typeof makeValidityState> {
    return makeValidityState(this.#control());
  }
  get validationMessage(): string {
    return internalsValidationMessage(this.#control());
  }
  checkValidity(): boolean {
    return checkControlValidity(this.#control());
  }
  reportValidity(): boolean {
    return checkControlValidity(this.#control());
  }
}

const attached = new WeakSet<object>();

// https://html.spec.whatwg.org/#dom-attachinternals
HTMLElement.prototype.attachInternals = function (this: HTMLElement): ElementInternalsImpl {
  if (!ksInternals.isAutonomousElement?.(this)) {
    throw notSupported("attachInternals: the element is not a custom element");
  }
  if (ksInternals.customElementDisables?.(this, "internals")) {
    throw notSupported("attachInternals: the element's class disables it");
  }
  if (attached.has(this)) {
    throw notSupported("attachInternals: the element already has its internals");
  }
  attached.add(this);
  return new ElementInternalsImpl(this, ElementInternalsToken);
};
