// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The page's custom element registry: definitions, upgrades and the choice of callbacks. dom-shim
// runs them, because only it knows when the operation that caused them is done.

import { getInternals } from "./internal-state.js";

// In the order that define() reads them, which a page can observe.
// https://html.spec.whatwg.org/#dom-customelementregistry-define
const CALLBACK_NAMES = [
  "connectedCallback",
  "disconnectedCallback",
  "adoptedCallback",
  "attributeChangedCallback",
] as const;
type CallbackName = (typeof CALLBACK_NAMES)[number];

type ListOf<T> = Iterable<T> | ArrayLike<T>;

interface ElementClass {
  new (): object;
  readonly prototype: object;
  readonly observedAttributes?: ListOf<unknown>;
}

interface Definition {
  readonly tagName: string;
  readonly elementClass: ElementClass;
  readonly prototype: object;
  readonly callbacks: ReadonlyMap<CallbackName, Function>;
  readonly observedAttributes: ReadonlySet<string>;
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

export interface CustomElementHost {
  readonly tagNames: WeakMap<object, string>;
  readonly candidates: (rootId: number, includeRoot: boolean, tagName: string) => Iterable<number>;
  readonly elementFor: (nodeId: number) => object | null;
}

export interface CustomElementRegistry {
  define(tagName: string, elementClass: ElementClass): void;
  get(tagName: string): ElementClass | undefined;
  whenDefined(tagName: string): Promise<ElementClass>;
  upgrade(root: unknown): void;
  polyfillWrapFlushCallback(): void;
}

function readDefinition(tagName: string, elementClass: ElementClass): Definition {
  const { prototype } = elementClass;
  const callbacks = new Map<CallbackName, Function>();
  for (const name of CALLBACK_NAMES) {
    const callback: unknown = Reflect.get(prototype, name);
    if (typeof callback === "function") callbacks.set(name, callback);
  }
  const observed = callbacks.has("attributeChangedCallback") ? elementClass.observedAttributes : [];
  const observedAttributes = new Set(Array.from(observed || [], String));
  return { tagName, elementClass, prototype, callbacks, observedAttributes };
}

export function createCustomElementRegistry(host: CustomElementHost): CustomElementRegistry {
  const ksInternals = getInternals();
  const definitions = new Map<string, Definition>();
  const upgradingElements = new WeakSet<object>();
  const failedElements = new WeakSet<object>();
  // Elements whose last queued callback left them connected. An operation can take an element out
  // twice, with an ancestor and then by itself, but it leaves the document once.
  const connectedElements = new WeakSet<object>();
  const queuedAttributeChanges = new WeakMap<object, unknown[][]>();
  const whenDefinedResolvers = new Map<string, Array<(elementClass: ElementClass) => void>>();

  const definitionOf = (element: object): Definition | undefined =>
    definitions.get(String(Reflect.get(element, "localName") || ""));

  const isInstance = (element: object, definition: Definition): boolean =>
    definition.prototype.isPrototypeOf(element) && !failedElements.has(element);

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
      queue(element, reactions);
    } catch (error) {
      console.warn("[kitesurf] custom element upgrade failed for " + definition.tagName, error);
    }
  };

  const observesAttribute = (element: object, name: string): boolean => {
    const definition = definitionOf(element);
    return !!definition?.observedAttributes.has(name) && isInstance(element, definition);
  };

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
    tagName: string,
  ): PageElement[] => {
    const elements: PageElement[] = [];
    for (const id of host.candidates(rootId, includeRoot, tagName)) {
      const element = host.elementFor(id);
      if (element) elements.push(element as PageElement);
    }
    return elements;
  };

  const customElementCandidates = (
    root: object,
    includeRoot: boolean,
    tagName: string,
  ): PageElement[] => {
    const rootId: unknown = Reflect.get(root, "_id");
    if (typeof rootId !== "number" || rootId < 0 || !inPageTree(root as PageElement)) return [];
    return candidatesUnder(rootId, includeRoot, tagName);
  };

  const upgradeIfDefined = (element: PageElement): void => {
    const definition = definitionOf(element);
    if (definition) upgradeCustomElement(element, definition, element.isConnected === true);
  };

  const upgradeParsed = (nodeIds: readonly number[]): void => {
    for (const id of nodeIds) {
      for (const element of candidatesUnder(id, true, "")) upgradeIfDefined(element);
    }
  };

  const connect = (element: PageElement, upgradable: boolean): void => {
    const definition = definitionOf(element);
    if (!definition) return;
    if (!definition.prototype.isPrototypeOf(element)) {
      if (upgradable) queue(element, [() => upgradeIfDefined(element)]);
      return;
    }
    if (failedElements.has(element) || upgradingElements.has(element)) return;
    connectedElements.add(element);
    queue(element, callbackReaction(element, definition, "connectedCallback"));
  };

  const queueDisconnected = (elements: readonly object[]): void => {
    for (const element of elements) {
      const definition = definitionOf(element);
      if (!definition || !connectedElements.delete(element)) continue;
      queue(element, callbackReaction(element, definition, "disconnectedCallback"));
    }
  };

  const queueAdopted = (elements: readonly object[], from: unknown, to: unknown): void => {
    for (const element of elements) {
      const definition = definitionOf(element);
      if (!definition || !isInstance(element, definition)) continue;
      if (upgradingElements.has(element)) continue;
      queue(element, callbackReaction(element, definition, "adoptedCallback", [from, to]));
    }
  };

  ksInternals.upgradeCustomElement = (element, tagName) => {
    const definition = definitions.get(tagName);
    if (definition) upgradeCustomElement(element as PageElement, definition, false);
  };
  ksInternals.customElementObservesAttribute = observesAttribute;
  ksInternals.notifyCustomElementAttributeChanged = (element, ...change) => {
    const definition = definitionOf(element);
    if (!definition || !observesAttribute(element, change[0])) return;
    if (upgradingElements.has(element)) {
      const queued = queuedAttributeChanges.get(element) ?? [];
      queued.push(change);
      queuedAttributeChanges.set(element, queued);
      return;
    }
    queue(element, callbackReaction(element, definition, "attributeChangedCallback", change));
  };
  ksInternals.notifyConnected = (root) => {
    const rootElement = root as PageElement;
    if (definitions.size === 0 || rootElement.nodeType !== 1 || !rootElement.isConnected) return;
    const upgradable = inPageTree(rootElement);
    for (const element of candidatesUnder(rootElement._id, true, "")) connect(element, upgradable);
  };

  return {
    define(tagName, elementClass) {
      if (definitions.has(tagName)) return;
      const definition = readDefinition(tagName, elementClass);
      definitions.set(tagName, definition);
      ksInternals.upgradeParsedCustomElements = upgradeParsed;
      if (definition.callbacks.has("disconnectedCallback")) {
        ksInternals.queueDisconnected = queueDisconnected;
      }
      if (definition.callbacks.has("adoptedCallback")) ksInternals.queueAdopted = queueAdopted;
      try {
        host.tagNames.set(elementClass, String(tagName));
      } catch {}
      const pageDocument: object = Reflect.get(globalThis, "document");
      for (const element of customElementCandidates(pageDocument, false, String(tagName))) {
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
      for (const element of customElementCandidates(root, true, "")) upgradeIfDefined(element);
    },
    polyfillWrapFlushCallback() {},
  };
}
