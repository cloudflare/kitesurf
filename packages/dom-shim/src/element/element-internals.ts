// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// ElementInternals and CustomStateSet. A custom element's internals reflect ARIA onto the
// element; form association is not implemented, so form is null. shadowRoot reads the host's
// root by id, so a closed root is visible to internals as the spec says.

import type * as Idl from "../idl/types.generated.js";
import type { Element } from "./element.js";
import { ARIA_REFLECTION_NAMES } from "./aria.js";
import { dom, makeNodeList, shadowRootFor } from "../state.js";

const internalsElements = new WeakMap<object, Element>();
const internalsByElement = new WeakMap<object, ElementInternalsImpl>();

// https://html.spec.whatwg.org/#customstateset
class CustomStateSet implements Idl.CustomStateSet {
  readonly #states = new Set<string>();

  add(state: string): void {
    const value = String(state);
    if (!value.startsWith("--")) {
      throw new DOMException(
        `The provided value '${value}' is not a valid custom element state.`,
        "SyntaxError",
      );
    }
    this.#states.add(value);
  }

  delete(state: string): boolean {
    return this.#states.delete(String(state));
  }

  has(state: string): boolean {
    return this.#states.has(String(state));
  }

  clear(): void {
    this.#states.clear();
  }

  get size(): number {
    return this.#states.size;
  }

  forEach(
    callback: (value: string, key: string, set: CustomStateSet) => void,
    thisArg?: unknown,
  ): void {
    for (const state of this.#states) callback.call(thisArg, state, state, this);
  }

  entries(): IterableIterator<[string, string]> {
    return this.#states.entries();
  }

  keys(): IterableIterator<string> {
    return this.#states.keys();
  }

  values(): IterableIterator<string> {
    return this.#states.values();
  }

  [Symbol.iterator](): IterableIterator<string> {
    return this.#states.values();
  }
}

type ValidityFlags = {
  valueMissing: boolean;
  typeMismatch: boolean;
  patternMismatch: boolean;
  tooLong: boolean;
  tooShort: boolean;
  rangeUnderflow: boolean;
  rangeOverflow: boolean;
  stepMismatch: boolean;
  badInput: boolean;
  customError: boolean;
  valid: boolean;
};

function emptyValidity(): ValidityFlags {
  return {
    valueMissing: false,
    typeMismatch: false,
    patternMismatch: false,
    tooLong: false,
    tooShort: false,
    rangeUnderflow: false,
    rangeOverflow: false,
    stepMismatch: false,
    badInput: false,
    customError: false,
    valid: true,
  };
}

const FLAG_NAMES = [
  "valueMissing",
  "typeMismatch",
  "patternMismatch",
  "tooLong",
  "tooShort",
  "rangeUnderflow",
  "rangeOverflow",
  "stepMismatch",
  "badInput",
  "customError",
] as const;

class ElementInternalsImpl {
  readonly #validity = emptyValidity();
  readonly #states = new CustomStateSet();
  #validationMessage = "";

  constructor(token: symbol, element: Element) {
    if (token !== ElementInternalsToken) throw new TypeError("Illegal constructor");
    internalsElements.set(this, element);
  }

  get shadowRoot(): Idl.ShadowRoot | null {
    const element = internalsElements.get(this);
    if (!element) return null;
    const rootId = dom.shadowRootId(element._id);
    if (rootId < 0) return null;
    return shadowRootFor(rootId);
  }

  // No form-associated custom elements: an internals object is never a form control.
  get form(): null {
    return null;
  }

  get willValidate(): boolean {
    return false;
  }

  get validity(): ValidityFlags {
    return this.#validity;
  }

  get validationMessage(): string {
    return this.#validity.valid ? "" : this.#validationMessage;
  }

  get labels(): Idl.NodeList {
    return makeNodeList(() => []);
  }

  get states(): CustomStateSet {
    return this.#states;
  }

  setFormValue(_value?: unknown, _state?: unknown): void {
    /* No form submission for custom elements. */
  }

  setValidity(flags?: Record<string, unknown> | null, message?: unknown): void {
    const next = emptyValidity();
    let invalid = false;
    if (flags && typeof flags === "object") {
      for (const name of FLAG_NAMES) {
        if (Reflect.get(flags, name) === true) {
          next[name] = true;
          invalid = true;
        }
      }
    }
    next.valid = !invalid;
    Object.assign(this.#validity, next);
    this.#validationMessage = invalid ? String(message ?? "") : "";
  }

  checkValidity(): boolean {
    return true;
  }

  reportValidity(): boolean {
    return true;
  }
}

const ElementInternalsToken = Symbol("kitesurfElementInternals");

// ARIA on internals reflects onto the element's attributes through Element's own accessors.
for (const name of ARIA_REFLECTION_NAMES) {
  Object.defineProperty(ElementInternalsImpl.prototype, name, {
    configurable: true,
    enumerable: true,
    get(this: ElementInternalsImpl) {
      const element = internalsElements.get(this);
      return element ? Reflect.get(element, name) : null;
    },
    set(this: ElementInternalsImpl, value: unknown) {
      const element = internalsElements.get(this);
      if (element) Reflect.set(element, name, value);
    },
  });
}

// Limit: the spec throws NotSupportedError for an element that is not a custom element. The
// custom element registry lives in page-script, so this shim cannot check that here.
function makeElementInternals(element: Element): ElementInternalsImpl {
  if (internalsByElement.has(element)) {
    throw new DOMException(
      "Element has already been attached to an internals object.",
      "NotSupportedError",
    );
  }
  const internals = new ElementInternalsImpl(ElementInternalsToken, element);
  internalsByElement.set(element, internals);
  return internals;
}

export { CustomStateSet, ElementInternalsImpl, makeElementInternals };
