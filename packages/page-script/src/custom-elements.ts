// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The page's custom element registry: definitions, upgrades and the choice of callbacks. dom-shim
// runs them, because only it knows when the operation that caused them is done.

import { getInternals, type FormState } from "./internal-state.js";

// In the order that define() reads them, which a page can observe.
// https://html.spec.whatwg.org/#dom-customelementregistry-define
const CALLBACK_NAMES = [
  "connectedCallback",
  "disconnectedCallback",
  "adoptedCallback",
  "attributeChangedCallback",
] as const;
const FORM_CALLBACK_NAMES = [
  "formAssociatedCallback",
  "formResetCallback",
  "formDisabledCallback",
  "formStateRestoreCallback",
] as const;
type CallbackName = (typeof CALLBACK_NAMES)[number] | (typeof FORM_CALLBACK_NAMES)[number];

const NO_FORM_STATE: FormState = { form: null, disabled: false };

type ListOf<T> = Iterable<T> | ArrayLike<T>;

interface ElementClass {
  new (): object;
  readonly prototype: object;
  readonly observedAttributes?: ListOf<unknown>;
  readonly disabledFeatures?: ListOf<unknown>;
  readonly formAssociated?: unknown;
}

// An element with a name of its own has the same tagName and localName. A customized built-in
// element has the localName that its class extends, and its tagName in the `is` attribute.
interface Definition {
  readonly tagName: string;
  readonly localName: string;
  readonly elementClass: ElementClass;
  readonly prototype: object;
  readonly callbacks: ReadonlyMap<CallbackName, Function>;
  readonly observedAttributes: ReadonlySet<string>;
  readonly disabledFeatures: ReadonlySet<string>;
  readonly formAssociated: boolean;
}

interface PageAttribute {
  readonly localName?: string;
  readonly name?: string;
  readonly value: string;
  readonly namespaceURI?: string | null;
}

interface PageElement {
  readonly _id: number;
  readonly nodeType: number;
  readonly isConnected: boolean;
  readonly attributes?: ListOf<PageAttribute>;
}

// What the constructor of a defined class creates.
// `is` is absent for an element with a name of its own.
export interface ElementNames {
  readonly localName: string;
  readonly is?: string;
}

export interface CustomElementHost {
  readonly names: WeakMap<object, ElementNames>;
  readonly candidates: (
    rootId: number,
    includeRoot: boolean,
    localName: string,
    is: string,
  ) => Iterable<number>;
  readonly elementFor: (nodeId: number) => object | null;
}

export interface CustomElementRegistry {
  define(tagName: string, elementClass: ElementClass, options?: { extends?: unknown }): void;
  get(tagName: string): ElementClass | undefined;
  whenDefined(tagName: string): Promise<ElementClass>;
  upgrade(root: unknown): void;
  polyfillWrapFlushCallback(): void;
}

function readDefinition(
  tagName: string,
  localName: string,
  elementClass: ElementClass,
): Definition {
  const { prototype } = elementClass;
  const callbacks = new Map<CallbackName, Function>();
  const readCallbacks = (names: readonly CallbackName[]): void => {
    for (const name of names) {
      const callback: unknown = Reflect.get(prototype, name);
      if (typeof callback === "function") callbacks.set(name, callback);
    }
  };
  readCallbacks(CALLBACK_NAMES);
  const observed = callbacks.has("attributeChangedCallback") ? elementClass.observedAttributes : [];
  const observedAttributes = new Set(Array.from(observed || [], String));
  const disabledFeatures = new Set(Array.from(elementClass.disabledFeatures || [], String));
  const wantsForm = Boolean(elementClass.formAssociated);
  if (wantsForm) readCallbacks(FORM_CALLBACK_NAMES);
  const formAssociated = wantsForm && localName === tagName;
  return {
    tagName,
    localName,
    elementClass,
    prototype,
    callbacks,
    observedAttributes,
    disabledFeatures,
    formAssociated,
  };
}

function hearsFormState({ callbacks, formAssociated }: Definition): boolean {
  if (!formAssociated) return false;
  return callbacks.has("formAssociatedCallback") || callbacks.has("formDisabledCallback");
}

export function createCustomElementRegistry(host: CustomElementHost): CustomElementRegistry {
  const ksInternals = getInternals();
  const definitions = new Map<string, Definition>();
  // The definitions of customized built-in elements, by the prototype that an upgrade gives them.
  // Their names say nothing about them.
  const customizedBuiltins = new Map<object, Definition>();
  const upgradingElements = new WeakSet<object>();
  const failedElements = new WeakSet<object>();
  // Elements whose last queued callback left them connected. An operation can take an element out
  // twice, with an ancestor and then by itself, but it leaves the document once.
  const connectedElements = new WeakSet<object>();
  const queuedAttributeChanges = new WeakMap<object, unknown[][]>();
  const whenDefinedResolvers = new Map<string, Array<(elementClass: ElementClass) => void>>();
  // Elements that a script moved into a parsed document, where they have another prototype.
  // Their class stays the same, and so do its callbacks.
  const movedElements = new WeakMap<object, Definition>();
  // What an element's form callbacks last heard, so that they hear of a change once.
  // Elements with nothing to hear are not in it.
  const formStates = new WeakMap<object, FormState>();
  let followsFormStates = false;

  const definitionByName = (element: object): Definition | undefined => {
    const localName = String(Reflect.get(element, "localName") || "");
    const definition = definitions.get(localName);
    return definition?.localName === localName ? definition : undefined;
  };

  // The definition that upgrades an element: by its name, or by its `is` attribute.
  // Reading the attribute is the slow part, so an upgraded element is told by its prototype.
  const definitionOf = (element: object): Definition | undefined => {
    const named = definitionByName(element);
    if (named || customizedBuiltins.size === 0) return named;
    const is = ksInternals.isValueOf?.(element);
    const customized = is ? definitions.get(is) : undefined;
    return customized?.localName === Reflect.get(element, "localName") ? customized : undefined;
  };

  const expectedDefinitionOf = (element: object): Definition | undefined =>
    definitionByName(element) ??
    customizedBuiltins.get(Object.getPrototypeOf(element)) ??
    movedElements.get(element);

  const upgradedDefinitionOf = (element: object): Definition | undefined => {
    const definition = expectedDefinitionOf(element);
    if (!definition || failedElements.has(element)) return undefined;
    const isUpgraded = definition.prototype.isPrototypeOf(element) || movedElements.has(element);
    return isUpgraded ? definition : undefined;
  };

  const reportCallbackError = (callback: string, tagName: string, error: unknown): void => {
    ksInternals.reportException?.(error);
    console.error("[kitesurf] " + callback + " for " + tagName + " threw:", error);
  };

  const callbackReaction = (
    element: object,
    { tagName, callbacks }: Definition,
    name: CallbackName,
    args: readonly unknown[] = [],
  ): Array<() => void> => {
    const callback = callbacks.get(name);
    if (!callback) return [];
    const react = (): void => {
      try {
        Reflect.apply(callback, element, args);
      } catch (error) {
        reportCallbackError(name, tagName, error);
      }
    };
    return [react];
  };

  const queue = (element: object, reactions: Array<() => void>): void => {
    if (reactions.length > 0) ksInternals.queueReactions?.(element, reactions);
  };

  // The state is read when the step is queued, not when the callbacks run: a move takes the element
  // out of its form before it is anywhere else, and the element hears of both.
  const formStateReaction = (
    element: object,
    definition: Definition,
    leavingId?: number,
  ): Array<() => void> => {
    if (!hearsFormState(definition)) return [];
    const last = formStates.get(element) ?? NO_FORM_STATE;
    const state = ksInternals.formStateOf?.(element, leavingId) ?? last;
    const { form, disabled } = state;
    formStates.set(element, state);
    const reactions: Array<() => void> = [];
    if (form !== last.form) {
      reactions.push(...callbackReaction(element, definition, "formAssociatedCallback", [form]));
    }
    if (disabled !== last.disabled) {
      reactions.push(...callbackReaction(element, definition, "formDisabledCallback", [disabled]));
    }
    return reactions;
  };

  const constructWithoutUpgradeTarget = (element: object, elementClass: ElementClass): boolean => {
    Object.setPrototypeOf(element, elementClass.prototype);
    for (const constructor of [elementClass, elementClass.prototype.constructor]) {
      try {
        Reflect.apply(constructor, element, []);
        return true;
      } catch {}
    }
    return false;
  };

  const construct = (element: object, { tagName, elementClass }: Definition): boolean => {
    const htmlElement: unknown = Reflect.get(globalThis, "HTMLElement");
    if (typeof htmlElement !== "function" || !("_upgradeTarget" in htmlElement)) {
      return constructWithoutUpgradeTarget(element, elementClass);
    }
    htmlElement._upgradeTarget = element;
    try {
      new elementClass();
      return true;
    } catch (error) {
      reportCallbackError("custom-element constructor", tagName, error);
      return false;
    } finally {
      htmlElement._upgradeTarget = null;
    }
  };

  const upgradeCustomElement = (
    element: PageElement,
    definition: Definition,
    isConnected: boolean,
  ): void => {
    try {
      if (definition.prototype.isPrototypeOf(element)) return;
      if (failedElements.has(element) || upgradingElements.has(element)) return;
      const initialAttributes = Array.from(element.attributes || [], (attr): unknown[] => [
        String(attr.localName || attr.name || ""),
        null,
        String(attr.value),
        attr.namespaceURI ?? null,
      ]);
      upgradingElements.add(element);
      const constructed = construct(element, definition);
      upgradingElements.delete(element);
      const laterChanges = queuedAttributeChanges.get(element) ?? [];
      queuedAttributeChanges.delete(element);
      if (!constructed) {
        failedElements.add(element);
        return;
      }
      const changes = initialAttributes
        .filter(([name]) => definition.observedAttributes.has(String(name)))
        .concat(laterChanges);
      const reactions = changes.flatMap((args) =>
        callbackReaction(element, definition, "attributeChangedCallback", args),
      );
      if (isConnected) {
        connectedElements.add(element);
        reactions.push(...callbackReaction(element, definition, "connectedCallback"));
      }
      reactions.push(...formStateReaction(element, definition));
      // A form keeps its list of controls until something changes, and an upgrade adds a control
      // without a change to the tree.
      if (definition.formAssociated) ksInternals.noteStyleChange?.();
      queue(element, reactions);
    } catch (error) {
      console.warn("[kitesurf] custom element upgrade failed for " + definition.tagName, error);
    }
  };

  const isFormAssociated = (element: object): boolean =>
    upgradedDefinitionOf(element)?.formAssociated === true;

  const observesAttribute = (element: object, name: string): boolean =>
    upgradedDefinitionOf(element)?.observedAttributes.has(name) === true;

  // Other documents have no registry and a DOMParser one's ids are its handle's. Markup parsed
  // into a created document reads this ownerDocument, so the scriptless check walks ancestors.
  const inPageTree = (node: PageElement): boolean => {
    const pageDocument: unknown = Reflect.get(globalThis, "document");
    if (node === pageDocument) return true;
    if (Reflect.get(node, "ownerDocument") !== pageDocument) return false;
    return !ksInternals.inScriptlessDocument?.(node);
  };

  const candidatesUnder = (
    rootId: number,
    includeRoot: boolean,
    localName = "",
    is = customizedBuiltins.size > 0 ? "*" : "",
  ): PageElement[] => {
    const elements: PageElement[] = [];
    for (const id of host.candidates(rootId, includeRoot, localName, is)) {
      const element = host.elementFor(id);
      if (element) elements.push(element as PageElement);
    }
    return elements;
  };

  const customElementCandidates = (
    root: object,
    includeRoot: boolean,
    localName?: string,
    is?: string,
  ): PageElement[] => {
    const rootId: unknown = Reflect.get(root, "_id");
    if (typeof rootId !== "number" || rootId < 0 || !inPageTree(root as PageElement)) return [];
    return candidatesUnder(rootId, includeRoot, localName, is);
  };

  const upgradeIfDefined = (element: PageElement): void => {
    const definition = definitionOf(element);
    if (definition) upgradeCustomElement(element, definition, element.isConnected === true);
  };

  const upgradeParsed = (nodeIds: readonly number[]): void => {
    for (const id of nodeIds) {
      for (const element of candidatesUnder(id, true)) upgradeIfDefined(element);
    }
  };

  const queueConnection = (element: object, definition: Definition): void => {
    connectedElements.add(element);
    queue(element, callbackReaction(element, definition, "connectedCallback"));
    queue(element, formStateReaction(element, definition));
  };

  const connect = (element: PageElement, upgradable: boolean): void => {
    const definition = definitionOf(element);
    if (!definition) return;
    if (!definition.prototype.isPrototypeOf(element)) {
      if (upgradable) queue(element, [() => upgradeIfDefined(element)]);
      return;
    }
    if (failedElements.has(element) || upgradingElements.has(element)) return;
    queueConnection(element, definition);
  };

  const queueDisconnected = (elements: readonly object[], leavingId: number): void => {
    for (const element of elements) {
      const definition = expectedDefinitionOf(element);
      if (!definition || !connectedElements.delete(element)) continue;
      queue(element, callbackReaction(element, definition, "disconnectedCallback"));
      queue(element, formStateReaction(element, definition, leavingId));
    }
  };

  // `form` and `disabled` change the state of the element that has them, and `disabled` on a
  // fieldset that of the elements inside it.
  const changesFormState = (element: object, name: string): boolean => {
    if (!followsFormStates || (name !== "disabled" && name !== "form")) return false;
    if (isFormAssociated(element)) return true;
    return name === "disabled" && Reflect.get(element, "localName") === "fieldset";
  };

  const queueFormStates = (root: PageElement): void => {
    for (const element of candidatesUnder(root._id, true)) {
      const definition = upgradedDefinitionOf(element);
      if (!definition || upgradingElements.has(element)) continue;
      queue(element, formStateReaction(element, definition));
    }
  };

  const queueAdopted = (elements: readonly object[], from: unknown, to: unknown): void => {
    for (const element of elements) {
      const definition = upgradedDefinitionOf(element);
      if (!definition || upgradingElements.has(element)) continue;
      queue(element, callbackReaction(element, definition, "adoptedCallback", [from, to]));
    }
  };

  ksInternals.upgradeCustomElement = (element, tagName, mayHaveIs) => {
    if (!mayHaveIs && !definitions.has(tagName)) return;
    const definition = definitionOf(element);
    if (definition) upgradeCustomElement(element as PageElement, definition, false);
  };
  const queueAttributeChange = (
    element: object,
    definition: Definition,
    change: unknown[],
  ): void => {
    if (upgradingElements.has(element)) {
      const queued = queuedAttributeChanges.get(element) ?? [];
      queued.push(change);
      queuedAttributeChanges.set(element, queued);
      return;
    }
    queue(element, callbackReaction(element, definition, "attributeChangedCallback", change));
  };
  ksInternals.customElementObservesAttribute = (element, name) =>
    observesAttribute(element, name) || changesFormState(element, name);
  ksInternals.notifyCustomElementAttributeChanged = (element, ...change) => {
    const [name] = change;
    const definition = upgradedDefinitionOf(element);
    if (definition?.observedAttributes.has(name)) {
      queueAttributeChange(element, definition, change);
    }
    if (changesFormState(element, name)) queueFormStates(element as PageElement);
  };
  ksInternals.releaseUpgraded = (element) => {
    const definition = upgradedDefinitionOf(element);
    if (definition) movedElements.set(element, definition);
    return definition !== undefined;
  };
  ksInternals.queueConnected = (elements) => {
    for (const element of elements) {
      const definition = upgradedDefinitionOf(element);
      if (definition) queueConnection(element, definition);
    }
  };
  ksInternals.isAutonomousElement = (element) => {
    const definition = upgradedDefinitionOf(element);
    return !!definition && definition.localName === definition.tagName;
  };
  ksInternals.customElementDisables = (element, feature) =>
    definitionOf(element)?.disabledFeatures.has(feature) ?? false;
  ksInternals.queueFormReset = (element) => {
    const definition = upgradedDefinitionOf(element);
    if (definition) queue(element, callbackReaction(element, definition, "formResetCallback"));
  };
  ksInternals.notifyConnected = (root) => {
    const rootElement = root as PageElement;
    if (definitions.size === 0 || rootElement.nodeType !== 1 || !rootElement.isConnected) return;
    const upgradable = inPageTree(rootElement);
    for (const element of candidatesUnder(rootElement._id, true)) connect(element, upgradable);
  };

  return {
    define(tagName, elementClass, options = {}) {
      if (definitions.has(tagName)) return;
      const extended = options?.extends;
      const is = extended === undefined ? undefined : String(tagName);
      const localName = String(extended ?? tagName);
      if (is !== undefined && localName.includes("-")) {
        throw new DOMException(`define: no built-in element ${localName}`, "NotSupportedError");
      }
      const definition = readDefinition(tagName, localName, elementClass);
      definitions.set(tagName, definition);
      if (is !== undefined) {
        customizedBuiltins.set(definition.prototype, definition);
        ksInternals.isCustomizedBuiltin = (candidate) =>
          host.names.get(candidate)?.is !== undefined;
      }
      ksInternals.upgradeParsedCustomElements = upgradeParsed;
      if (hearsFormState(definition)) followsFormStates = true;
      if (definition.callbacks.has("disconnectedCallback") || hearsFormState(definition)) {
        ksInternals.queueDisconnected = queueDisconnected;
      }
      if (definition.callbacks.has("adoptedCallback")) ksInternals.queueAdopted = queueAdopted;
      if (definition.formAssociated) ksInternals.isFormAssociated = isFormAssociated;
      try {
        host.names.set(elementClass, { localName, is });
      } catch {}
      const pageDocument: object = Reflect.get(globalThis, "document");
      for (const element of customElementCandidates(pageDocument, false, localName, is ?? "")) {
        upgradeCustomElement(element, definition, element.isConnected === true);
      }
      const resolvers = whenDefinedResolvers.get(tagName);
      if (resolvers) {
        resolvers.forEach((resolve) => resolve(elementClass));
        whenDefinedResolvers.delete(tagName);
      }
    },
    get(tagName) {
      return definitions.get(tagName)?.elementClass;
    },
    whenDefined(tagName) {
      const definition = definitions.get(tagName);
      if (definition) return Promise.resolve(definition.elementClass);
      return new Promise((resolve) => {
        const resolvers = whenDefinedResolvers.get(tagName) || [];
        resolvers.push(resolve);
        whenDefinedResolvers.set(tagName, resolvers);
      });
    },
    upgrade(root) {
      if (!root || typeof root !== "object" || typeof Reflect.get(root, "nodeType") !== "number") {
        throw new TypeError("customElements.upgrade: parameter 1 is not of type 'Node'.");
      }
      for (const element of customElementCandidates(root, true)) upgradeIfDefined(element);
    },
    polyfillWrapFlushCallback() {},
  };
}
