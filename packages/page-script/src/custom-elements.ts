// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the CustomElementRegistry interface, custom element lifecycle lookup, and upgrades.

import { isDomNode } from "./dom-shim.js";
import { ksInternals } from "./internals.ts";
import { ksGlobalByKey, state } from "./state.ts";
import type { ShimDocument } from "./types.ts";

const FORBIDDEN_CUSTOM_ELEMENT_NAMES = new Set([
  "annotation-xml",
  "color-profile",
  "font-face",
  "font-face-src",
  "font-face-uri",
  "font-face-format",
  "font-face-name",
  "missing-glyph",
]);

const IS_CTOR_PROBE = Symbol("kitesurf.isConstructorProbe");
const DISABLED_FEATURES_SYM = Symbol.for("kitesurf.customElementDisabledFeatures");

interface LifecycleCallbacks {
  connectedCallback?: Function;
  disconnectedCallback?: Function;
  connectedMoveCallback?: Function;
  adoptedCallback?: Function;
  attributeChangedCallback?: Function;
  formAssociatedCallback?: Function;
  formResetCallback?: Function;
  formDisabledCallback?: Function;
  formStateRestoreCallback?: Function;
}

interface ConstructionEntry {
  target: object;
  alreadyConstructed: boolean;
}

interface CustomElementDefinition {
  name: string;
  localName: string;
  constructor: Function;
  prototype: object;
  callbacks: LifecycleCallbacks;
  observedAttributes: Set<string>;
  disabledFeatures: Set<string>;
  formAssociated: boolean;
  constructionStack: ConstructionEntry[];
}

interface PendingWhenDefined {
  promise: Promise<Function>;
  resolve: (ctor: Function) => void;
}

// Module-level maps so HTMLElement constructor re-wrapping still sees active definitions.
const ctorTagNames = new WeakMap<object, string>();
const ctorDefinitions = new WeakMap<object, CustomElementDefinition>();

export function getCustomElementTagName(ctor: object): string | undefined {
  return ctorTagNames.get(ctor);
}

// HTML §4.13.2 (HTMLConstructor): return the pending upgrade target or throw if already used.
export function consumeCustomElementUpgrade(newTarget: Function): object | undefined {
  const def = ctorDefinitions.get(newTarget);
  if (!def || def.constructionStack.length === 0) return undefined;
  const top = def.constructionStack[def.constructionStack.length - 1];
  if (top.alreadyConstructed) {
    throw new TypeError(
      "Failed to construct 'HTMLElement': The result must not have already been constructed.",
    );
  }
  top.alreadyConstructed = true;
  const proto: unknown = Reflect.get(newTarget, "prototype");
  Object.setPrototypeOf(top.target, isObjectLike(proto) ? proto : def.prototype);
  return top.target;
}

// HTML §4.13.3: ASCII lowercase start, contains '-', excludes uppercase, whitespace, '/', '>'.
export function isValidCustomElementName(name: string): boolean {
  if (name.length < 2 || FORBIDDEN_CUSTOM_ELEMENT_NAMES.has(name)) return false;
  const first = name.charCodeAt(0);
  if (first < 0x61 || first > 0x7a) return false;
  let hasHyphen = false;
  for (let i = 1; i < name.length; i++) {
    const c = name.charCodeAt(i);
    if (c === 0x2d) {
      hasHyphen = true;
    } else if (
      (c >= 0x41 && c <= 0x5a) ||
      c === 0x00 ||
      c === 0x09 ||
      c === 0x0a ||
      c === 0x0c ||
      c === 0x0d ||
      c === 0x20 ||
      c === 0x2f ||
      c === 0x3e
    ) {
      return false;
    }
  }
  return hasHyphen;
}

function isObjectLike(value: unknown): value is object {
  return (typeof value === "object" && value !== null) || typeof value === "function";
}

function toDomString(value: unknown): string {
  if (typeof value === "symbol") {
    throw new TypeError("Cannot convert a Symbol value to a string");
  }
  return String(value);
}

// Check [[Construct]] without firing user Proxy get traps on `value`.
function isConstructor(value: unknown): value is Function {
  if (typeof value !== "function") return false;
  try {
    const probe = new Proxy(value, {
      get() {
        throw IS_CTOR_PROBE;
      },
    });
    Reflect.construct(String, [], probe);
    return true;
  } catch (err) {
    return err === IS_CTOR_PROBE;
  }
}

function toDomStringSequence(value: unknown, label: string): string[] {
  if (!isObjectLike(value)) {
    throw new TypeError(`Failed to convert '${label}' to sequence<DOMString>: not iterable.`);
  }
  const iterMethod: unknown = Reflect.get(value, Symbol.iterator);
  if (typeof iterMethod !== "function") {
    throw new TypeError(`Failed to convert '${label}' to sequence<DOMString>: not iterable.`);
  }
  const iterator: unknown = Reflect.apply(iterMethod, value, []);
  if (!isObjectLike(iterator)) {
    throw new TypeError(`Failed to convert '${label}' to sequence<DOMString>: invalid iterator.`);
  }
  const nextMethod: unknown = Reflect.get(iterator, "next");
  if (typeof nextMethod !== "function") {
    throw new TypeError(`Failed to convert '${label}' to sequence<DOMString>: missing next().`);
  }
  const out: string[] = [];
  for (;;) {
    const step: unknown = Reflect.apply(nextMethod, iterator, []);
    if (!isObjectLike(step)) {
      throw new TypeError(`Failed to convert '${label}' to sequence<DOMString>: invalid step.`);
    }
    if (Reflect.get(step, "done")) break;
    out.push(toDomString(Reflect.get(step, "value")));
  }
  return out;
}

function readCallback(prototype: object, name: string): Function | undefined {
  const value: unknown = Reflect.get(prototype, name);
  if (value === undefined) return undefined;
  if (typeof value !== "function") {
    throw new TypeError(
      `Failed to execute 'define' on 'CustomElementRegistry': '${name}' is not a function.`,
    );
  }
  return value;
}

function hasMoveBeforeSupport(): boolean {
  const elemCtor = ksGlobalByKey.Element;
  if (typeof elemCtor !== "function") return false;
  const proto: unknown = Reflect.get(elemCtor, "prototype");
  return isObjectLike(proto) && "moveBefore" in proto;
}

function defineRegistryMethod(proto: object, name: string, length: number, fn: Function): void {
  Object.defineProperty(fn, "name", {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(fn, "length", {
    value: length,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(proto, name, {
    value: fn,
    writable: true,
    enumerable: true,
    configurable: true,
  });
}

function parseDefineOptions(options: unknown): string | undefined {
  if (options === undefined || options === null) return undefined;
  if (!isObjectLike(options)) {
    throw new TypeError(
      "Failed to execute 'define' on 'CustomElementRegistry': parameter 3 is not an object.",
    );
  }
  const ext: unknown = Reflect.get(options, "extends");
  return ext === undefined ? undefined : toDomString(ext);
}

function readLifecycleDefinition(
  constructor: Function,
  name: string,
  localName: string,
): CustomElementDefinition {
  const prototype: unknown = Reflect.get(constructor, "prototype");
  if (!isObjectLike(prototype)) {
    throw new TypeError(
      "Failed to execute 'define' on 'CustomElementRegistry': constructor prototype is not an object.",
    );
  }
  const callbacks: LifecycleCallbacks = {};
  const baseNames = hasMoveBeforeSupport()
    ? ([
        "connectedCallback",
        "disconnectedCallback",
        "connectedMoveCallback",
        "adoptedCallback",
        "attributeChangedCallback",
      ] as const)
    : ([
        "connectedCallback",
        "disconnectedCallback",
        "adoptedCallback",
        "attributeChangedCallback",
      ] as const);
  for (const cbName of baseNames) {
    const fn = readCallback(prototype, cbName);
    if (fn !== undefined) callbacks[cbName] = fn;
  }

  const observedAttributes = new Set<string>();
  if (callbacks.attributeChangedCallback !== undefined) {
    const rawObserved: unknown = Reflect.get(constructor, "observedAttributes");
    if (rawObserved !== undefined) {
      for (const attr of toDomStringSequence(rawObserved, "observedAttributes")) {
        observedAttributes.add(attr);
      }
    }
  }

  const disabledFeatures = new Set<string>();
  const rawDisabled: unknown = Reflect.get(constructor, "disabledFeatures");
  if (rawDisabled !== undefined) {
    for (const feature of toDomStringSequence(rawDisabled, "disabledFeatures")) {
      disabledFeatures.add(feature);
    }
  }

  const formAssociated = Boolean(Reflect.get(constructor, "formAssociated"));
  if (formAssociated) {
    const formNames = [
      "formAssociatedCallback",
      "formResetCallback",
      "formDisabledCallback",
      "formStateRestoreCallback",
    ] as const;
    for (const cbName of formNames) {
      const fn = readCallback(prototype, cbName);
      if (fn !== undefined) callbacks[cbName] = fn;
    }
  }

  return {
    name,
    localName,
    constructor,
    prototype,
    callbacks,
    observedAttributes,
    disabledFeatures,
    formAssociated,
    constructionStack: [],
  };
}

export function installCustomElements(doc: ShimDocument | null): void {
  if (typeof ksGlobalByKey.customElements === "object" && ksGlobalByKey.customElements !== null) {
    return;
  }

  const registry = new Map<string, CustomElementDefinition>();
  const ctorToName = new WeakMap<Function, string>();
  const upgradingElements = new WeakSet<object>();
  const failedElements = new WeakSet<object>();
  const queuedAttributeChanges = new WeakMap<object, unknown[][]>();
  const whenDefinedMap = new Map<string, PendingWhenDefined>();
  let elementDefinitionIsRunning = false;

  const activeDocument = (): ShimDocument | null => state.document ?? doc;

  const reportCallbackError = (callback: string, tagName: string, error: unknown): void => {
    ksInternals.reportException?.(error);
    console.error("[kitesurf] " + callback + " for " + tagName + " threw:", error);
  };

  const isInstanceOfDef = (def: CustomElementDefinition, element: unknown): boolean =>
    isObjectLike(element) && Object.prototype.isPrototypeOf.call(def.prototype, element);

  const runInitialAttributeCallbacks = (
    element: object,
    def: CustomElementDefinition,
    initialAttributes: ReadonlyArray<{ name: string; value: string; namespace: string | null }>,
  ): void => {
    const attributeChanged = def.callbacks.attributeChangedCallback;
    if (!attributeChanged || def.observedAttributes.size === 0) return;
    for (const attr of initialAttributes) {
      if (!def.observedAttributes.has(attr.name)) continue;
      try {
        attributeChanged.call(element, attr.name, null, attr.value, attr.namespace);
      } catch (error) {
        reportCallbackError("attributeChangedCallback", def.name, error);
      }
    }
    for (const args of queuedAttributeChanges.get(element) ?? []) {
      try {
        attributeChanged.apply(element, args);
      } catch (error) {
        reportCallbackError("attributeChangedCallback", def.name, error);
      }
    }
  };

  const upgradeCustomElement = (
    element: any,
    def: CustomElementDefinition,
    options: { fireConnectedCallback?: boolean } = {},
  ): void => {
    const tagName = def.name;
    try {
      if (isInstanceOfDef(def, element)) return;
      if (failedElements.has(element) || upgradingElements.has(element)) return;
      const initialAttributes = (Array.from(element.attributes || []) as any[]).map((attr) => ({
        name: String(attr.localName || attr.name || ""),
        value: String(attr.value),
        namespace: attr.namespaceURI ?? null,
      }));
      let constructed = true;
      upgradingElements.add(element);
      def.constructionStack.push({ target: element, alreadyConstructed: false });
      try {
        const constructResult: unknown = Reflect.construct(def.constructor, []);
        if (!Object.is(constructResult, element)) {
          throw new TypeError(
            "Failed to upgrade custom element: constructor returned a different object.",
          );
        }
      } catch (error) {
        constructed = false;
        reportCallbackError("custom-element constructor", tagName, error);
      } finally {
        def.constructionStack.pop();
        upgradingElements.delete(element);
      }
      if (!constructed) {
        failedElements.add(element);
        queuedAttributeChanges.delete(element);
        return;
      }
      runInitialAttributeCallbacks(element, def, initialAttributes);
      queuedAttributeChanges.delete(element);
      const connectedCb =
        def.callbacks.connectedCallback ??
        (typeof element.connectedCallback === "function" ? element.connectedCallback : undefined);
      if (options.fireConnectedCallback && typeof connectedCb === "function") {
        try {
          connectedCb.call(element);
        } catch (error) {
          reportCallbackError("connectedCallback", tagName, error);
        }
      }
    } catch (error) {
      console.warn("[kitesurf] custom element upgrade failed for " + tagName, error);
    }
  };

  const inPageTree = (node: any): boolean => {
    const currentDoc = activeDocument();
    return (
      node === currentDoc ||
      (node?.ownerDocument === currentDoc && !ksInternals.inScriptlessDocument?.(node))
    );
  };

  const candidatesUnder = (rootId: number, includeRoot: boolean, tagName: string): any[] => {
    const elements: any[] = [];
    for (const id of state.dom?.customElementCandidates(rootId, includeRoot, tagName) ?? []) {
      const element = state.resolveNodeId(id);
      if (element) elements.push(element);
    }
    return elements;
  };

  const customElementCandidates = (root: any, includeRoot: boolean, tagName: string): any[] => {
    const rootId = root?._id;
    if (typeof rootId !== "number" || rootId < 0 || !inPageTree(root)) return [];
    return candidatesUnder(rootId, includeRoot, tagName);
  };

  const upgradeIfDefined = (element: any): void => {
    const tagName = String(element.localName || "");
    const def = registry.get(tagName);
    if (!def || def.localName !== def.name) return;
    upgradeCustomElement(element, def, { fireConnectedCallback: element.isConnected === true });
  };

  const upgradeParsed = (nodeIds: readonly number[]): void => {
    for (const id of nodeIds) {
      for (const element of candidatesUnder(id, true, "")) upgradeIfDefined(element);
    }
  };

  ksInternals.upgradeCustomElement = (element: object, tagName: string): void => {
    const def = registry.get(tagName);
    if (!def || def.localName !== def.name) return;
    upgradeCustomElement(element, def, { fireConnectedCallback: false });
  };

  ksInternals.notifyCustomElementAttributeChanged = (
    element: any,
    name: string,
    oldValue: string | null,
    newValue: string | null,
    namespace: string | null,
  ): void => {
    const tagName = String(element?.localName || "");
    const def = registry.get(tagName);
    const attributeChanged = def?.callbacks.attributeChangedCallback;
    if (
      !def ||
      !def.observedAttributes.has(name) ||
      !isInstanceOfDef(def, element) ||
      !attributeChanged ||
      failedElements.has(element)
    ) {
      return;
    }
    if (upgradingElements.has(element)) {
      const queued = queuedAttributeChanges.get(element) ?? [];
      queued.push([name, oldValue, newValue, namespace]);
      queuedAttributeChanges.set(element, queued);
      return;
    }
    try {
      attributeChanged.call(element, name, oldValue, newValue, namespace);
    } catch (error) {
      reportCallbackError("attributeChangedCallback", tagName, error);
    }
  };

  ksInternals.customElementObservesAttribute = (element: any, name: string): boolean => {
    const def = registry.get(String(element?.localName || ""));
    return Boolean(
      def &&
        def.observedAttributes.has(name) &&
        isInstanceOfDef(def, element) &&
        !failedElements.has(element),
    );
  };

  ksInternals.notifyConnected = (rootElement: any): void => {
    try {
      if (registry.size === 0) return;
      if (!rootElement || rootElement.nodeType !== 1 || !rootElement.isConnected) return;
      const upgradable = inPageTree(rootElement);
      for (const element of candidatesUnder(rootElement._id, true, "")) {
        const tagName = String(element.localName || "");
        const def = registry.get(tagName);
        if (!def || def.localName !== def.name) continue;
        if (!isInstanceOfDef(def, element)) {
          if (upgradable) upgradeIfDefined(element);
          continue;
        }
        const custom = !failedElements.has(element) && !upgradingElements.has(element);
        const connectedCb =
          def.callbacks.connectedCallback ??
          (typeof element.connectedCallback === "function" ? element.connectedCallback : undefined);
        if (custom && typeof connectedCb === "function") {
          try {
            connectedCb.call(element);
          } catch (error) {
            reportCallbackError("connectedCallback", tagName, error);
          }
        }
      }
    } catch {}
  };

  class CustomElementRegistry {}
  Object.defineProperty(CustomElementRegistry, "name", {
    value: "CustomElementRegistry",
    writable: false,
    enumerable: false,
    configurable: true,
  });
  Object.defineProperty(CustomElementRegistry.prototype, Symbol.toStringTag, {
    value: "CustomElementRegistry",
    writable: false,
    enumerable: false,
    configurable: true,
  });

  const requireRegistryReceiver = (receiver: unknown): void => {
    if (!isObjectLike(receiver) || !CustomElementRegistry.prototype.isPrototypeOf(receiver)) {
      throw new TypeError("Illegal invocation");
    }
  };

  const defineMethod = function (
    this: unknown,
    rawName: unknown,
    constructor: unknown,
    options?: unknown,
  ): void {
    requireRegistryReceiver(this);
    if (arguments.length < 2) {
      throw new TypeError(
        `Failed to execute 'define' on 'CustomElementRegistry': 2 arguments required, but only ${arguments.length} present.`,
      );
    }
    const name = toDomString(rawName);
    if (!isConstructor(constructor)) {
      throw new TypeError(
        "Failed to execute 'define' on 'CustomElementRegistry': parameter 2 is not a constructor.",
      );
    }
    const extendsName = parseDefineOptions(options);
    if (!isValidCustomElementName(name)) {
      throw new DOMException(
        `Failed to execute 'define' on 'CustomElementRegistry': "${name}" is not a valid custom element name`,
        "SyntaxError",
      );
    }
    if (registry.has(name)) {
      throw new DOMException(
        `Failed to execute 'define' on 'CustomElementRegistry': the name "${name}" has already been used with this registry`,
        "NotSupportedError",
      );
    }
    if (ctorToName.has(constructor)) {
      throw new DOMException(
        "Failed to execute 'define' on 'CustomElementRegistry': this constructor has already been used with this registry",
        "NotSupportedError",
      );
    }
    let localName = name;
    if (extendsName !== undefined) {
      if (isValidCustomElementName(extendsName)) {
        throw new DOMException(
          `Failed to execute 'define' on 'CustomElementRegistry': "${extendsName}" is a custom element name`,
          "NotSupportedError",
        );
      }
      localName = extendsName;
    }
    if (elementDefinitionIsRunning) {
      throw new DOMException(
        "Failed to execute 'define' on 'CustomElementRegistry': element definition is already running",
        "NotSupportedError",
      );
    }
    let def: CustomElementDefinition;
    elementDefinitionIsRunning = true;
    try {
      def = readLifecycleDefinition(constructor, name, localName);
    } finally {
      elementDefinitionIsRunning = false;
    }
    registry.set(name, def);
    ctorToName.set(constructor, name);
    ctorTagNames.set(constructor, name);
    ctorDefinitions.set(constructor, def);
    ksInternals.upgradeParsedCustomElements = upgradeParsed;

    const currentDoc = activeDocument();
    if (currentDoc && localName === name) {
      for (const element of customElementCandidates(currentDoc, false, name)) {
        upgradeCustomElement(element, def, {
          fireConnectedCallback: element.isConnected === true,
        });
      }
    }
    const pending = whenDefinedMap.get(name);
    if (pending) {
      whenDefinedMap.delete(name);
      pending.resolve(constructor);
    }
  };

  const getMethod = function (this: unknown, rawName: unknown): Function | undefined {
    requireRegistryReceiver(this);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'get' on 'CustomElementRegistry': 1 argument required, but only 0 present.",
      );
    }
    return registry.get(toDomString(rawName))?.constructor;
  };

  const getNameMethod = function (this: unknown, constructor: unknown): string | null {
    requireRegistryReceiver(this);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'getName' on 'CustomElementRegistry': 1 argument required, but only 0 present.",
      );
    }
    if (typeof constructor !== "function") {
      throw new TypeError(
        "Failed to execute 'getName' on 'CustomElementRegistry': parameter 1 is not a function.",
      );
    }
    return ctorToName.get(constructor) ?? null;
  };

  const whenDefinedMethod = function (this: unknown, rawName: unknown): Promise<Function> {
    if (!isObjectLike(this) || !CustomElementRegistry.prototype.isPrototypeOf(this)) {
      return Promise.reject(new TypeError("Illegal invocation"));
    }
    if (arguments.length < 1) {
      return Promise.reject(
        new TypeError(
          "Failed to execute 'whenDefined' on 'CustomElementRegistry': 1 argument required, but only 0 present.",
        ),
      );
    }
    let name: string;
    try {
      name = toDomString(rawName);
    } catch (error) {
      return Promise.reject(error);
    }
    if (!isValidCustomElementName(name)) {
      return Promise.reject(
        new DOMException(
          `Failed to execute 'whenDefined' on 'CustomElementRegistry': "${name}" is not a valid custom element name`,
          "SyntaxError",
        ),
      );
    }
    const existing = registry.get(name);
    if (existing) return Promise.resolve(existing.constructor);
    const pending = whenDefinedMap.get(name);
    if (pending) return pending.promise;
    let resolve!: (ctor: Function) => void;
    const promise = new Promise<Function>((res) => {
      resolve = res;
    });
    whenDefinedMap.set(name, { promise, resolve });
    return promise;
  };

  const upgradeMethod = function (this: unknown, root: unknown): void {
    requireRegistryReceiver(this);
    if (arguments.length < 1) {
      throw new TypeError(
        "Failed to execute 'upgrade' on 'CustomElementRegistry': 1 argument required, but only 0 present.",
      );
    }
    if (!isDomNode(root)) {
      throw new TypeError(
        "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
      );
    }
    for (const element of customElementCandidates(root, true, "")) {
      upgradeIfDefined(element);
    }
  };

  defineRegistryMethod(CustomElementRegistry.prototype, "define", 2, defineMethod);
  defineRegistryMethod(CustomElementRegistry.prototype, "get", 1, getMethod);
  defineRegistryMethod(CustomElementRegistry.prototype, "getName", 1, getNameMethod);
  defineRegistryMethod(CustomElementRegistry.prototype, "whenDefined", 1, whenDefinedMethod);
  defineRegistryMethod(CustomElementRegistry.prototype, "upgrade", 1, upgradeMethod);

  Object.defineProperty(globalThis, "CustomElementRegistry", {
    value: CustomElementRegistry,
    writable: true,
    configurable: true,
    enumerable: false,
  });

  const instance = Object.create(CustomElementRegistry.prototype);
  Object.defineProperty(instance, DISABLED_FEATURES_SYM, {
    value: (localName: string, isAttr: string, feature: string): boolean => {
      const def = (isAttr ? registry.get(isAttr) : undefined) ?? registry.get(localName);
      return Boolean(def?.disabledFeatures.has(feature));
    },
    writable: false,
    enumerable: false,
    configurable: true,
  });

  // Trigger dom-shim's customElements setter so customized built-in definitions hook define().
  ksGlobalByKey.customElements = instance;
}
