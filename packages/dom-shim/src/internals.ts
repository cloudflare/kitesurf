// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// dom-shim's handle on the internals record from internal-state.js: the hooks it shares with
// page-script, kept off globalThis so page JS never sees them as globals. The type,
// KitesurfInternals, lives beside the record in page-script/src/internal-state.ts.

// ElementInternals and CustomStateSet live here too. Core node and element modules import this
// file, so it must not import them back: the host DOM arrives through
// ElementInternalsHostDeps, and the ARIA member list comes from the pinned WebIDL model.

import { WEBIDL_MODEL } from "./idl/model.generated.js";
import { getInternals } from "./internal-state.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

export const ksInternals = getInternals();

// Bounds the shadow-including ancestor walk; a cyclic mock cannot spin here.
const MAX_SHADOW_HOPS = 64;

const INTERNALS_TOKEN = Symbol("ks-element-internals");
const CUSTOM_STATE_SET_TOKEN = Symbol("ks-custom-state-set");

function isObject(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

/** The DOM hooks ElementInternals needs from the host. */
export interface ElementInternalsHostDeps {
  isElement(value: unknown): value is object;
  getRootNode(node: object): object | null;
  getShadowHost(root: object): object | null;
  getShadowRoot(host: object): object | null;
  getForm(host: object): object | null;
  getLabels(host: object): unknown;
  getEmptyNodeList(): unknown;
  isBarredFromValidation(host: object): boolean;
  setFormValue(host: object, value: unknown, state?: unknown): void;
  dispatchInvalidEvent(host: object): void;
  isShadowIncludingDescendant(ancestor: object, candidate: object): boolean;
  validityStateProto?: object;
}

function defaultGetRootNode(node: object): object | null {
  const getRootNode: unknown = Reflect.get(node, "getRootNode");
  if (typeof getRootNode !== "function") return node;
  const root: unknown = Reflect.apply(getRootNode, node, []);
  return isObject(root) ? root : node;
}

function defaultGetShadowHost(root: object): object | null {
  const host: unknown = Reflect.get(root, "host");
  return isObject(host) ? host : null;
}

function defaultIsShadowIncludingDescendant(ancestor: object, candidate: object): boolean {
  let node: object | null = candidate;
  for (let hops = 0; node !== null && hops < MAX_SHADOW_HOPS; hops++) {
    if (node === ancestor) return true;
    const parent: unknown = Reflect.get(node, "parentNode");
    if (isObject(parent)) {
      node = parent;
      continue;
    }
    const root = defaultGetRootNode(node);
    node = root === null ? null : defaultGetShadowHost(root);
  }
  return false;
}

const EMPTY_NODE_LIST: readonly never[] = Object.freeze([]);

const DEFAULT_DEPS: ElementInternalsHostDeps = {
  isElement(value: unknown): value is object {
    return isObject(value) && typeof Reflect.get(value, "nodeType") === "number";
  },
  getRootNode: defaultGetRootNode,
  getShadowHost: defaultGetShadowHost,
  getShadowRoot(): object | null {
    return null;
  },
  getForm(): object | null {
    return null;
  },
  getLabels(): unknown {
    return EMPTY_NODE_LIST;
  },
  getEmptyNodeList(): unknown {
    return EMPTY_NODE_LIST;
  },
  isBarredFromValidation(): boolean {
    return false;
  },
  setFormValue(): void {},
  dispatchInvalidEvent(): void {},
  isShadowIncludingDescendant: defaultIsShadowIncludingDescendant,
};

function resolveDeps(deps?: Partial<ElementInternalsHostDeps>): ElementInternalsHostDeps {
  return deps === undefined ? DEFAULT_DEPS : { ...DEFAULT_DEPS, ...deps };
}

/**
 * A custom element's states, minted by ElementInternals#states. Backed by a native Set,
 * not a subclass, so its prototype's parent stays Object.prototype.
 */
export class CustomStateSet {
  #states = new Set<string>();

  constructor(token?: symbol) {
    if (token !== CUSTOM_STATE_SET_TOKEN) throw new TypeError("Illegal constructor");
  }

  get size(): number {
    return this.#states.size;
  }

  has(value: unknown): boolean {
    return this.#states.has(String(value));
  }

  add(value: unknown): this {
    this.#states.add(String(value));
    return this;
  }

  delete(value: unknown): boolean {
    return this.#states.delete(String(value));
  }

  clear(): void {
    this.#states.clear();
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

  forEach(
    callback: (value: string, key: string, set: CustomStateSet) => void,
    thisArg?: unknown,
  ): void {
    if (typeof callback !== "function") {
      throw new TypeError(
        "Failed to execute 'forEach' on 'CustomStateSet': The callback provided is not a function.",
      );
    }
    for (const value of this.#states) {
      Reflect.apply(callback, thisArg, [value, value, this]);
    }
  }
}

export interface CustomStateSet {
  [Symbol.iterator](): IterableIterator<string>;
}

const SINGLE_ELEMENT_ARIA_ATTRIBUTE = "ariaActiveDescendantElement";
const ELEMENT_LIST_ARIA_ATTRIBUTES = [
  "ariaControlsElements",
  "ariaDescribedByElements",
  "ariaDetailsElements",
  "ariaErrorMessageElements",
  "ariaFlowToElements",
  "ariaLabelledByElements",
  "ariaOwnsElements",
] as const;

const REFLECTED_ELEMENT_ATTRIBUTES: ReadonlySet<string> = new Set<string>([
  SINGLE_ELEMENT_ARIA_ATTRIBUTE,
  ...ELEMENT_LIST_ARIA_ATTRIBUTES,
]);

// Derived from the pinned IDL so the reflected string set cannot drift from the model.
const STRING_ARIA_ATTRIBUTES: readonly string[] = Object.keys(
  WEBIDL_MODEL.ElementInternals.attributes ?? {},
).filter(
  (name) => (name === "role" || name.startsWith("aria")) && !REFLECTED_ELEMENT_ATTRIBUTES.has(name),
);

const VALIDITY_FLAG_NAMES = [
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

type ValidityFlagName = (typeof VALIDITY_FLAG_NAMES)[number];
type ValidityFlags = Record<ValidityFlagName, boolean>;

/** The ValidityState members ElementInternals#validity exposes. */
export interface InternalsValidityState {
  readonly valueMissing: boolean;
  readonly typeMismatch: boolean;
  readonly patternMismatch: boolean;
  readonly tooLong: boolean;
  readonly tooShort: boolean;
  readonly rangeUnderflow: boolean;
  readonly rangeOverflow: boolean;
  readonly stepMismatch: boolean;
  readonly badInput: boolean;
  readonly customError: boolean;
  readonly valid: boolean;
}

/** The dictionary ElementInternals#setValidity accepts. */
export interface ValidityStateFlagsInput {
  readonly valueMissing?: unknown;
  readonly typeMismatch?: unknown;
  readonly patternMismatch?: unknown;
  readonly tooLong?: unknown;
  readonly tooShort?: unknown;
  readonly rangeUnderflow?: unknown;
  readonly rangeOverflow?: unknown;
  readonly stepMismatch?: unknown;
  readonly badInput?: unknown;
  readonly customError?: unknown;
}

function emptyValidityFlags(): ValidityFlags {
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
  };
}

function hasValidityFlag(flags: Readonly<ValidityFlags>): boolean {
  for (const name of VALIDITY_FLAG_NAMES) {
    if (flags[name]) return true;
  }
  return false;
}

function createValidityState(
  readFlags: () => Readonly<ValidityFlags>,
  proto: object,
): InternalsValidityState {
  const state: InternalsValidityState = Object.create(proto);
  for (const name of VALIDITY_FLAG_NAMES) {
    Object.defineProperty(state, name, {
      get: () => readFlags()[name],
      enumerable: true,
      configurable: true,
    });
  }
  Object.defineProperty(state, "valid", {
    get: () => !hasValidityFlag(readFlags()),
    enumerable: true,
    configurable: true,
  });
  return state;
}

function isFormAssociated(host: object): boolean {
  const ctor: unknown = Reflect.get(host, "constructor");
  if (!isObject(ctor)) return false;
  return Reflect.get(ctor, "formAssociated") === true;
}

// A reference is in scope for a host's ElementInternals when it sits in the same tree, a
// shadow-including ancestor tree, or the host's own shadow tree.
// https://dom.spec.whatwg.org/#concept-shadow-including-inclusive-ancestor
function isInInternalsScope(
  host: object,
  referenced: object,
  deps: ElementInternalsHostDeps,
): boolean {
  const hostRoot = deps.getRootNode(host);
  const referencedRoot = deps.getRootNode(referenced);
  if (hostRoot === null || referencedRoot === null) return false;
  if (referencedRoot === hostRoot) return true;
  if (referencedRoot === deps.getShadowRoot(host)) return true;
  let root: object | null = hostRoot;
  for (let hops = 0; root !== null && hops < MAX_SHADOW_HOPS; hops++) {
    if (root === referencedRoot) return true;
    const shadowHost = deps.getShadowHost(root);
    root = shadowHost === null ? null : deps.getRootNode(shadowHost);
  }
  return false;
}

function toElementSequence(value: unknown, deps: ElementInternalsHostDeps): object[] {
  if (!isObject(value)) {
    throw new TypeError(
      "Failed to set the element list property on 'ElementInternals': value must be a sequence.",
    );
  }
  const iterator: unknown = Reflect.get(value, Symbol.iterator);
  if (typeof iterator !== "function") {
    throw new TypeError(
      "Failed to set the element list property on 'ElementInternals': value must be a sequence.",
    );
  }
  const iterated: unknown = Reflect.apply(iterator, value, []);
  if (!isObject(iterated)) {
    throw new TypeError(
      "Failed to set the element list property on 'ElementInternals': iterator is not an object.",
    );
  }
  const elements: object[] = [];
  for (;;) {
    const next: unknown = Reflect.get(iterated, "next");
    if (typeof next !== "function") {
      throw new TypeError(
        "Failed to set the element list property on 'ElementInternals': iterator has no next().",
      );
    }
    const step: unknown = Reflect.apply(next, iterated, []);
    if (!isObject(step)) {
      throw new TypeError(
        "Failed to set the element list property on 'ElementInternals': iterator result is not an object.",
      );
    }
    if (Reflect.get(step, "done")) return elements;
    const item: unknown = Reflect.get(step, "value");
    if (!deps.isElement(item)) {
      throw new TypeError(
        "Failed to set the element list property on 'ElementInternals': items must be Elements.",
      );
    }
    elements.push(item);
  }
}

function sameElements(a: ReadonlyArray<object>, b: ReadonlyArray<object>): boolean {
  if (a.length !== b.length) return false;
  for (let index = 0; index < a.length; index++) {
    if (a[index] !== b[index]) return false;
  }
  return true;
}

interface ElementListCacheEntry {
  readonly source: ReadonlyArray<object>;
  readonly resolved: ReadonlyArray<object>;
  readonly value: ReadonlyArray<object>;
}

const attachments = new WeakMap<object, ElementInternals>();

/**
 * A custom element's internals: form participation, validity, and ARIA reflection.
 * ARIA state is held per instance and never written to the host's content attributes.
 */
export class ElementInternals {
  #host: object;
  #deps: ElementInternalsHostDeps;
  #states: CustomStateSet;
  #ariaStrings: Map<string, string> | null = null;
  #activeDescendant: object | null = null;
  #elementLists = new Map<string, ReadonlyArray<object>>();
  #elementListCache = new Map<string, ElementListCacheEntry>();
  #flags: ValidityFlags = emptyValidityFlags();
  #validationMessage = "";
  #anchor: object | null = null;
  #validity: InternalsValidityState;

  static {
    for (const name of STRING_ARIA_ATTRIBUTES) {
      Object.defineProperty(ElementInternals.prototype, name, {
        get(this: ElementInternals): string | null {
          return this.#getAriaString(name);
        },
        set(this: ElementInternals, value: unknown): void {
          this.#setAriaString(name, value);
        },
        enumerable: true,
        configurable: true,
      });
    }
    for (const name of ELEMENT_LIST_ARIA_ATTRIBUTES) {
      Object.defineProperty(ElementInternals.prototype, name, {
        get(this: ElementInternals): ReadonlyArray<object> | null {
          return this.#getAriaElementList(name);
        },
        set(this: ElementInternals, value: unknown): void {
          this.#setAriaElementList(name, value);
        },
        enumerable: true,
        configurable: true,
      });
    }
  }

  constructor(token: symbol, host: object, deps: ElementInternalsHostDeps) {
    if (token !== INTERNALS_TOKEN) throw new TypeError("Illegal constructor");
    this.#host = host;
    this.#deps = deps;
    this.#states = new CustomStateSet(CUSTOM_STATE_SET_TOKEN);
    this.#validity = createValidityState(
      () => this.#flags,
      deps.validityStateProto ?? Object.prototype,
    );
  }

  get shadowRoot(): object | null {
    return this.#deps.getShadowRoot(this.#host);
  }

  get form(): object | null {
    return isFormAssociated(this.#host) ? this.#deps.getForm(this.#host) : null;
  }

  get willValidate(): boolean {
    return isFormAssociated(this.#host) && !this.#deps.isBarredFromValidation(this.#host);
  }

  get validity(): InternalsValidityState {
    return this.#validity;
  }

  get validationMessage(): string {
    if (!this.willValidate) return "";
    return hasValidityFlag(this.#flags) ? this.#validationMessage : "";
  }

  get labels(): unknown {
    return isFormAssociated(this.#host)
      ? this.#deps.getLabels(this.#host)
      : this.#deps.getEmptyNodeList();
  }

  get states(): CustomStateSet {
    return this.#states;
  }

  get ariaActiveDescendantElement(): object | null {
    const element = this.#activeDescendant;
    if (element === null) return null;
    return isInInternalsScope(this.#host, element, this.#deps) ? element : null;
  }

  set ariaActiveDescendantElement(value: unknown) {
    if (value === null || value === undefined) {
      this.#activeDescendant = null;
      return;
    }
    if (!this.#deps.isElement(value)) {
      throw new TypeError(
        "Failed to set the 'ariaActiveDescendantElement' property on 'ElementInternals': value must be an Element or null.",
      );
    }
    this.#activeDescendant = value;
  }

  setFormValue(value: unknown, state: unknown = undefined): void {
    // A plain element's internals are inert rather than an error.
    if (!isFormAssociated(this.#host)) return;
    this.#deps.setFormValue(this.#host, value, state);
  }

  setValidity(
    flags?: ValidityStateFlagsInput | null,
    message?: unknown,
    anchor?: object | null,
  ): void {
    if (flags !== undefined && flags !== null && typeof flags !== "object") {
      throw new TypeError(
        "Failed to execute 'setValidity' on 'ElementInternals': The provided value is not of type 'ValidityStateFlags'.",
      );
    }
    const next = emptyValidityFlags();
    if (flags !== undefined && flags !== null) {
      for (const name of VALIDITY_FLAG_NAMES) {
        next[name] = Boolean(Reflect.get(flags, name));
      }
    }
    if (!hasValidityFlag(next)) {
      this.#flags = next;
      this.#validationMessage = "";
      this.#anchor = null;
      return;
    }
    if (message === undefined || String(message) === "") {
      throw new TypeError(
        "Failed to execute 'setValidity' on 'ElementInternals': The second argument should not be empty if one or more flags in the first argument are true.",
      );
    }
    if (anchor !== undefined && anchor !== null) {
      if (!this.#deps.isElement(anchor)) {
        throw new TypeError(
          "Failed to execute 'setValidity' on 'ElementInternals': The third argument provided is not an HTMLElement.",
        );
      }
      if (!this.#deps.isShadowIncludingDescendant(this.#host, anchor)) {
        throw new DOMException(
          "Failed to execute 'setValidity' on 'ElementInternals': The third argument provided is not a descendant of the target element.",
          "NotFoundError",
        );
      }
    }
    this.#flags = next;
    this.#validationMessage = String(message);
    this.#anchor = anchor ?? null;
  }

  checkValidity(): boolean {
    if (!this.willValidate || !hasValidityFlag(this.#flags)) return true;
    this.#deps.dispatchInvalidEvent(this.#host);
    return false;
  }

  reportValidity(): boolean {
    return this.checkValidity();
  }

  #getAriaString(name: string): string | null {
    const strings = this.#ariaStrings;
    if (strings === null) return null;
    const value = strings.get(name);
    return value === undefined ? null : value;
  }

  #setAriaString(name: string, value: unknown): void {
    if (value === null || value === undefined) {
      if (this.#ariaStrings !== null) this.#ariaStrings.delete(name);
      return;
    }
    if (this.#ariaStrings === null) this.#ariaStrings = new Map();
    this.#ariaStrings.set(name, String(value));
  }

  #getAriaElementList(name: string): ReadonlyArray<object> | null {
    const source = this.#elementLists.get(name);
    if (source === undefined) return null;
    const resolved: object[] = [];
    for (const element of source) {
      if (isInInternalsScope(this.#host, element, this.#deps)) resolved.push(element);
    }
    const cached = this.#elementListCache.get(name);
    if (
      cached !== undefined &&
      cached.source === source &&
      sameElements(cached.resolved, resolved)
    ) {
      return cached.value;
    }
    const value = Object.freeze(resolved);
    this.#elementListCache.set(name, { source, resolved, value });
    return value;
  }

  #setAriaElementList(name: string, value: unknown): void {
    if (value === null || value === undefined) {
      this.#elementLists.delete(name);
      this.#elementListCache.delete(name);
      return;
    }
    this.#elementLists.set(name, toElementSequence(value, this.#deps));
  }
}

export interface ElementInternals {
  role: string | null;
  ariaAtomic: string | null;
  ariaAutoComplete: string | null;
  ariaBrailleLabel: string | null;
  ariaBrailleRoleDescription: string | null;
  ariaBusy: string | null;
  ariaChecked: string | null;
  ariaColCount: string | null;
  ariaColIndex: string | null;
  ariaColIndexText: string | null;
  ariaColSpan: string | null;
  ariaCurrent: string | null;
  ariaDescription: string | null;
  ariaDisabled: string | null;
  ariaExpanded: string | null;
  ariaHasPopup: string | null;
  ariaHidden: string | null;
  ariaInvalid: string | null;
  ariaKeyShortcuts: string | null;
  ariaLabel: string | null;
  ariaLevel: string | null;
  ariaLive: string | null;
  ariaModal: string | null;
  ariaMultiLine: string | null;
  ariaMultiSelectable: string | null;
  ariaOrientation: string | null;
  ariaPlaceholder: string | null;
  ariaPosInSet: string | null;
  ariaPressed: string | null;
  ariaReadOnly: string | null;
  ariaRelevant: string | null;
  ariaRequired: string | null;
  ariaRoleDescription: string | null;
  ariaRowCount: string | null;
  ariaRowIndex: string | null;
  ariaRowIndexText: string | null;
  ariaRowSpan: string | null;
  ariaSelected: string | null;
  ariaSetSize: string | null;
  ariaSort: string | null;
  ariaValueMax: string | null;
  ariaValueMin: string | null;
  ariaValueNow: string | null;
  ariaValueText: string | null;
  ariaControlsElements: ReadonlyArray<object> | null;
  ariaDescribedByElements: ReadonlyArray<object> | null;
  ariaDetailsElements: ReadonlyArray<object> | null;
  ariaErrorMessageElements: ReadonlyArray<object> | null;
  ariaFlowToElements: ReadonlyArray<object> | null;
  ariaLabelledByElements: ReadonlyArray<object> | null;
  ariaOwnsElements: ReadonlyArray<object> | null;
}

/** Applies the pinned WebIDL names, descriptors, and receiver checks to both interfaces. */
export function finalizeElementInternalsInterfaces(): void {
  finalizeInterface(
    CustomStateSet,
    idlInterfaceMeta("CustomStateSet", {
      brandOps: true,
      brandAttrs: true,
      methodLengths: {
        has: 1,
        add: 1,
        delete: 1,
        clear: 0,
        entries: 0,
        keys: 0,
        values: 0,
        forEach: 1,
      },
    }),
  );
  Object.defineProperty(CustomStateSet.prototype, Symbol.iterator, {
    value: CustomStateSet.prototype.values,
    writable: true,
    enumerable: false,
    configurable: true,
  });
  finalizeInterface(
    ElementInternals,
    idlInterfaceMeta("ElementInternals", { brandOps: true, brandAttrs: true }),
  );
}

export function createElementInternals(
  host: object,
  deps?: Partial<ElementInternalsHostDeps>,
): ElementInternals {
  return new ElementInternals(INTERNALS_TOKEN, host, resolveDeps(deps));
}

export function attachElementInternals(
  host: object,
  deps?: Partial<ElementInternalsHostDeps>,
): ElementInternals {
  if (attachments.has(host)) {
    throw new DOMException(
      "Failed to execute 'attachInternals' on 'HTMLElement': ElementInternals is already attached to this element.",
      "NotSupportedError",
    );
  }
  const internals = createElementInternals(host, deps);
  attachments.set(host, internals);
  return internals;
}
