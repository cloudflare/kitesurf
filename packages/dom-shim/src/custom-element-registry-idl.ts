// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the WebIDL CustomElementRegistry: the definition table, the node-to-registry
// association scoped registries need, and the shadow-including upgrade/initialize walks. The
// global registry plugs into the host's upgrade pipeline through CustomElementRegistryHooks, so a
// scoped `new CustomElementRegistry()` works without one.

import {
  isConstructorNoSideEffects,
  isValidBuiltinExtendsName,
} from "./custom-element-reactions.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

export interface ElementDefinitionOptions {
  extends?: string;
}

export interface CustomElementConstructor {
  new (...args: unknown[]): object;
  readonly prototype: object;
  readonly observedAttributes?: Iterable<string>;
  readonly disabledFeatures?: Iterable<string>;
  readonly formAssociated?: boolean;
}

export interface CustomElementRecord {
  readonly name: string;
  readonly constructor: CustomElementConstructor;
  readonly extendsTag: string | null;
  readonly observedAttributes: ReadonlySet<string>;
  readonly disabledFeatures: ReadonlySet<string>;
  readonly formAssociated: boolean;
  readonly callbacks?: Readonly<Record<string, Function | undefined>>;
}

export interface CustomElementRegistryHooks {
  onDefine?: (record: CustomElementRecord) => void;
  upgradeSubtree?: (root: object, registry: CustomElementRegistry) => void;
  upgradeElement?: (element: object, record: CustomElementRecord) => void;
  getShadowRoot?: (host: object) => object | null;
  isNodeEligible?: (node: object) => boolean;
  onInitialize?: (root: object, registry: CustomElementRegistry) => void;
}

// HTML §4.13.4 step 14.3 exact order: connectedMoveCallback is read 3rd, before adoptedCallback.
const LIFECYCLE_CALLBACKS = [
  "connectedCallback",
  "disconnectedCallback",
  "connectedMoveCallback",
  "adoptedCallback",
  "attributeChangedCallback",
] as const;

const FORM_ASSOCIATED_CALLBACKS = [
  "formAssociatedCallback",
  "formDisabledCallback",
  "formResetCallback",
  "formStateRestoreCallback",
] as const;

type LifecycleCallbackName = (typeof LIFECYCLE_CALLBACKS)[number];
type FormAssociatedCallbackName = (typeof FORM_ASSOCIATED_CALLBACKS)[number];
type AllCallbackName = LifecycleCallbackName | FormAssociatedCallbackName;
type LifecycleCallbacks = Readonly<Record<AllCallbackName, Function | undefined>>;

interface StoredRecord extends CustomElementRecord {
  readonly callbacks: LifecycleCallbacks;
}

interface Deferred {
  readonly promise: Promise<CustomElementConstructor>;
  readonly resolve: (constructor: CustomElementConstructor) => void;
}

interface RegistryState {
  readonly byName: Map<string, StoredRecord>;
  // O(1) reverse lookup for getName and duplicate-constructor detection. A WeakMap does not keep a
  // discarded constructor alive past byName.
  readonly byCtor: WeakMap<object, string>;
  readonly whenDefined: Map<string, Deferred>;
  readonly upgraded: WeakSet<object>;
  readonly hooks: CustomElementRegistryHooks | undefined;
  defining: boolean;
}

const states = new WeakMap<CustomElementRegistry, RegistryState>();

// Every node starts with no registry of its own. null means "explicitly no registry" (a scoped tree
// that initialize() has not adopted yet); undefined means the walk has never assigned one.
const nodeRegistries = new WeakMap<object, CustomElementRegistry | null>();

const ELEMENT_NODE = 1;
const DOCUMENT_NODE = 9;
const DOCUMENT_FRAGMENT_NODE = 11;

// A synthetic node graph can contain a cycle, and a page can hand upgrade() an arbitrarily large
// subtree; the walk visits at most this many nodes.
const MAX_TREE_WALK_NODES = 100_000;

const EMPTY_NAMES: ReadonlySet<string> = new Set();

const FORBIDDEN_CUSTOM_ELEMENT_NAMES: ReadonlySet<string> = new Set([
  "annotation-xml",
  "color-profile",
  "font-face",
  "font-face-src",
  "font-face-uri",
  "font-face-format",
  "font-face-name",
  "missing-glyph",
]);

// https://html.spec.whatwg.org/multipage/custom-elements.html#valid-custom-element-name
const PCEN_CHAR =
  "\\-\\.0-9_a-z\\u00B7\\u00C0-\\u00D6\\u00D8-\\u00F6\\u00F8-\\u037D\\u037F-\\u1FFF" +
  "\\u200C-\\u200D\\u203F-\\u2040\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF" +
  "\\uF900-\\uFDCF\\uFDF0-\\uFFFD\\u{10000}-\\u{EFFFF}";
const VALID_CUSTOM_ELEMENT_NAME = new RegExp(`^[a-z][${PCEN_CHAR}]*$`, "u");

/** True for a name that may be registered with define(), per HTML's valid custom element name. */
export function isValidCustomElementName(name: string): boolean {
  return (
    name.length >= 2 &&
    VALID_CUSTOM_ELEMENT_NAME.test(name) &&
    name.includes("-") &&
    !FORBIDDEN_CUSTOM_ELEMENT_NAMES.has(name)
  );
}

export class CustomElementRegistry {
  // The optional hooks are a host seam, not part of the WebIDL constructor: the default parameter
  // keeps CustomElementRegistry.length at 0 while createGlobalCustomElementRegistry supplies them.
  constructor(hooks: CustomElementRegistryHooks | undefined = undefined) {
    states.set(this, {
      byName: new Map(),
      byCtor: new WeakMap(),
      whenDefined: new Map(),
      upgraded: new WeakSet(),
      hooks,
      defining: false,
    });
  }

  define(
    name: string,
    constructor: CustomElementConstructor,
    options: ElementDefinitionOptions = {},
  ): void {
    const state = stateOf(this);
    if (!isCustomElementConstructor(constructor)) {
      throw new TypeError(
        "Failed to execute 'define' on 'CustomElementRegistry': the provided constructor is not a constructor.",
      );
    }
    const tagName = String(name);
    if (!isValidCustomElementName(tagName)) {
      throw webidlError(
        "define",
        `"${tagName}" is not a valid custom element name.`,
        "SyntaxError",
      );
    }
    if (state.byName.has(tagName)) {
      throw webidlError(
        "define",
        `the name "${tagName}" has already been used with this registry.`,
        "NotSupportedError",
      );
    }
    if (state.byCtor.has(constructor)) {
      throw webidlError(
        "define",
        "this constructor has already been used with this registry.",
        "NotSupportedError",
      );
    }
    const extendsTag = readExtends(options);
    if (
      extendsTag !== null &&
      (isValidCustomElementName(extendsTag) || !isValidBuiltinExtendsName(extendsTag))
    ) {
      throw webidlError(
        "define",
        `"${extendsTag}" is not a valid built-in element name to extend.`,
        "NotSupportedError",
      );
    }
    if (state.defining) {
      throw webidlError(
        "define",
        "a custom element definition is already running.",
        "NotSupportedError",
      );
    }
    // A getter read below can call define() again; the running flag makes that a NotSupportedError
    // instead of a re-entrant write to this registry.
    const record = withDefining(state, () => readRecord(tagName, constructor, extendsTag));
    state.byName.set(tagName, record);
    state.byCtor.set(constructor, tagName);
    try {
      state.hooks?.onDefine?.(record);
    } finally {
      // A throwing upgrade must not leave a whenDefined() caller waiting forever.
      resolveWhenDefined(state, tagName, constructor);
    }
  }

  get(name: string): CustomElementConstructor | undefined {
    return stateOf(this).byName.get(String(name))?.constructor;
  }

  getName(constructor: CustomElementConstructor): string | null {
    const candidate: unknown = constructor;
    if (typeof candidate !== "function") {
      throw new TypeError(
        "Failed to execute 'getName' on 'CustomElementRegistry': parameter 1 is not of type 'Function'.",
      );
    }
    return stateOf(this).byCtor.get(constructor) ?? null;
  }

  whenDefined(name: string): Promise<CustomElementConstructor> {
    const state = stateOf(this);
    let tagName: string;
    try {
      tagName = String(name);
    } catch (error) {
      // A promise-returning operation rejects on a failed argument conversion.
      return Promise.reject(error);
    }
    if (!isValidCustomElementName(tagName)) {
      return Promise.reject(
        webidlError(
          "whenDefined",
          `"${tagName}" is not a valid custom element name.`,
          "SyntaxError",
        ),
      );
    }
    const defined = state.byName.get(tagName);
    if (defined) return Promise.resolve(defined.constructor);
    const pending = state.whenDefined.get(tagName);
    if (pending) return pending.promise;
    const deferred = createDeferred();
    state.whenDefined.set(tagName, deferred);
    return deferred.promise;
  }

  upgrade(root: unknown): void {
    const state = stateOf(this);
    if (!isNodeLike(root)) {
      throw new TypeError(
        "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
      );
    }
    const hooks = state.hooks;
    if (hooks?.upgradeSubtree) {
      hooks.upgradeSubtree(root, this);
      return;
    }
    walkShadowIncluding(root, hooks, (node) => {
      if (node.nodeType !== ELEMENT_NODE) return;
      if (!isEligible(node, this, hooks)) return;
      const record = definitionFor(state, node);
      if (record) upgradeElement(state, node, record);
    });
  }

  initialize(root: unknown): void {
    const state = stateOf(this);
    if (!isNodeLike(root)) {
      throw new TypeError(
        "Failed to execute 'initialize' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
      );
    }
    walkShadowIncluding(root, state.hooks, (node) => {
      if (!isRegistryScope(node)) return;
      const associated = nodeRegistries.get(node);
      // initialize() only adopts nodes that have no registry yet; an existing registry wins.
      if (associated !== undefined && associated !== null) return;
      nodeRegistries.set(node, this);
      if (node.nodeType !== ELEMENT_NODE) return;
      const record = definitionFor(state, node);
      if (record) upgradeElement(state, node, record);
    });
    state.hooks?.onInitialize?.(root, this);
  }
}

/** Finalizes the interface object, prototype descriptors, and receiver brand checks. */
export function finalizeCustomElementRegistryInterface(): void {
  finalizeInterface(
    CustomElementRegistry,
    idlInterfaceMeta("CustomElementRegistry", { brandOps: true }),
  );
}

/** Creates `window.customElements`, wired to the host's upgrade pipeline. */
export function createGlobalCustomElementRegistry(
  hooks: CustomElementRegistryHooks,
): CustomElementRegistry {
  return new CustomElementRegistry(hooks);
}

/** The registry associated with a node, or undefined when the node has never been associated. */
export function getNodeCustomElementRegistry(
  node: object,
): CustomElementRegistry | null | undefined {
  return nodeRegistries.get(node);
}

/** Associates a node with a registry, or with null to mark it as belonging to no registry. */
export function setNodeCustomElementRegistry(
  node: object,
  registry: CustomElementRegistry | null,
): void {
  nodeRegistries.set(node, registry);
}

function stateOf(registry: CustomElementRegistry): RegistryState {
  const state = states.get(registry);
  if (!state) throw new TypeError("Illegal invocation");
  return state;
}

function webidlError(operation: string, message: string, name: string): DOMException {
  return new DOMException(
    `Failed to execute '${operation}' on 'CustomElementRegistry': ${message}`,
    name,
  );
}

function isCustomElementConstructor(value: unknown): value is CustomElementConstructor {
  return isConstructorNoSideEffects(value);
}

function readExtends(options: unknown): string | null {
  if (options === undefined || options === null) return null;
  if (typeof options !== "object") {
    throw new TypeError(
      "Failed to execute 'define' on 'CustomElementRegistry': the options argument is not an object.",
    );
  }
  const value: unknown = Reflect.get(options, "extends");
  return value === undefined ? null : String(value);
}

function withDefining<T>(state: RegistryState, run: () => T): T {
  state.defining = true;
  try {
    return run();
  } finally {
    state.defining = false;
  }
}

function readRecord(
  name: string,
  constructor: CustomElementConstructor,
  extendsTag: string | null,
): StoredRecord {
  const prototype: unknown = Reflect.get(constructor, "prototype");
  if (prototype === null || typeof prototype !== "object") {
    throw new TypeError(
      "Failed to execute 'define' on 'CustomElementRegistry': the constructor's prototype is not an object.",
    );
  }
  const callbacks: Record<AllCallbackName, Function | undefined> = {
    connectedCallback: undefined,
    disconnectedCallback: undefined,
    connectedMoveCallback: undefined,
    adoptedCallback: undefined,
    attributeChangedCallback: undefined,
    formAssociatedCallback: undefined,
    formDisabledCallback: undefined,
    formResetCallback: undefined,
    formStateRestoreCallback: undefined,
  };
  for (const cbName of LIFECYCLE_CALLBACKS) callbacks[cbName] = readCallback(prototype, cbName);
  // HTML reads observedAttributes only for a definition that observes attributes at all.
  const observedAttributes =
    callbacks.attributeChangedCallback === undefined
      ? EMPTY_NAMES
      : readNameSet(Reflect.get(constructor, "observedAttributes"), "observedAttributes");
  const disabledFeatures = readNameSet(
    Reflect.get(constructor, "disabledFeatures"),
    "disabledFeatures",
  );
  const formAssociated = Boolean(Reflect.get(constructor, "formAssociated"));
  if (formAssociated) {
    for (const cbName of FORM_ASSOCIATED_CALLBACKS) {
      callbacks[cbName] = readCallback(prototype, cbName);
    }
  }
  return {
    name,
    constructor,
    extendsTag,
    observedAttributes,
    disabledFeatures,
    formAssociated,
    callbacks,
  };
}

function readCallback(prototype: object, name: string): Function | undefined {
  const value: unknown = Reflect.get(prototype, name);
  if (value === undefined) return undefined;
  if (typeof value !== "function") {
    throw new TypeError(
      `Failed to execute 'define' on 'CustomElementRegistry': the '${name}' callback is not a function.`,
    );
  }
  return value;
}

function readNameSet(value: unknown, member: string): ReadonlySet<string> {
  if (value === undefined || value === null) return EMPTY_NAMES;
  if (!isIterable(value)) {
    throw new TypeError(
      `Failed to execute 'define' on 'CustomElementRegistry': the '${member}' member is not iterable.`,
    );
  }
  const names = new Set<string>();
  for (const item of value) names.add(String(item));
  return names;
}

function isIterable(value: unknown): value is Iterable<unknown> {
  if (value === null || (typeof value !== "object" && typeof value !== "function")) return false;
  return typeof Reflect.get(value, Symbol.iterator) === "function";
}

function createDeferred(): Deferred {
  const box: { resolve?: (constructor: CustomElementConstructor) => void } = {};
  const promise = new Promise<CustomElementConstructor>((resolve) => {
    box.resolve = resolve;
  });
  const resolve = box.resolve;
  // The executor runs synchronously, so resolve is assigned before this point.
  if (!resolve) throw new Error("Unreachable: the promise executor did not run");
  return { promise, resolve };
}

function resolveWhenDefined(
  state: RegistryState,
  name: string,
  constructor: CustomElementConstructor,
): void {
  const deferred = state.whenDefined.get(name);
  if (!deferred) return;
  state.whenDefined.delete(name);
  deferred.resolve(constructor);
}

interface NodeLike {
  readonly nodeType: number;
}

function isNodeLike(value: unknown): value is NodeLike {
  return (
    value !== null &&
    typeof value === "object" &&
    typeof Reflect.get(value, "nodeType") === "number"
  );
}

// Shadow-including tree order, iteratively: a host, its shadow tree, then its light children.
function walkShadowIncluding(
  root: NodeLike,
  hooks: CustomElementRegistryHooks | undefined,
  visit: (node: NodeLike) => void,
): void {
  const stack: NodeLike[] = [root];
  const visited = new Set<object>();
  let budget = MAX_TREE_WALK_NODES;
  while (stack.length > 0 && budget > 0) {
    const node = stack.pop();
    if (node === undefined) break;
    if (visited.has(node)) continue;
    visited.add(node);
    budget--;
    visit(node);
    const children = childNodesOf(node);
    for (let index = children.length - 1; index >= 0; index--) stack.push(children[index]);
    // Pushed last so it pops before the light children above.
    const shadowRoot = shadowRootOf(node, hooks);
    if (shadowRoot) stack.push(shadowRoot);
  }
}

function childNodesOf(node: NodeLike): NodeLike[] {
  const children: NodeLike[] = [];
  if (Reflect.has(node, "firstChild")) {
    let child: unknown = Reflect.get(node, "firstChild");
    while (isNodeLike(child) && children.length < MAX_TREE_WALK_NODES) {
      children.push(child);
      child = Reflect.get(child, "nextSibling");
    }
    return children;
  }
  const childNodes: unknown = Reflect.get(node, "childNodes");
  if (!isIterable(childNodes)) return children;
  for (const child of childNodes) {
    if (children.length >= MAX_TREE_WALK_NODES) break;
    if (isNodeLike(child)) children.push(child);
  }
  return children;
}

function shadowRootOf(
  node: NodeLike,
  hooks: CustomElementRegistryHooks | undefined,
): NodeLike | null {
  const fromHook = hooks?.getShadowRoot?.(node);
  if (fromHook !== undefined && fromHook !== null) return isNodeLike(fromHook) ? fromHook : null;
  const shadowRoot: unknown = Reflect.get(node, "shadowRoot");
  return isNodeLike(shadowRoot) ? shadowRoot : null;
}

// Unassociated nodes have no registry of their own: the global registry answers via
// isNodeEligible, while a standalone registry owns the subtree it is asked to upgrade.
function isEligible(
  node: object,
  registry: CustomElementRegistry,
  hooks: CustomElementRegistryHooks | undefined,
): boolean {
  const associated = nodeRegistries.get(node);
  if (associated === registry) return true;
  if (associated !== undefined) return false;
  if (hooks?.isNodeEligible) return hooks.isNodeEligible(node);
  return true;
}

function definitionFor(state: RegistryState, element: NodeLike): StoredRecord | undefined {
  const localName: unknown = Reflect.get(element, "localName");
  if (typeof localName !== "string") return undefined;
  const direct = state.byName.get(localName);
  if (direct && direct.extendsTag === null) return direct;
  const isName = attributeValue(element, "is");
  if (isName === undefined) return undefined;
  const customized = state.byName.get(isName);
  return customized && customized.extendsTag === localName ? customized : undefined;
}

function attributeValue(element: NodeLike, name: string): string | undefined {
  const getAttribute: unknown = Reflect.get(element, "getAttribute");
  if (typeof getAttribute !== "function") return undefined;
  const value: unknown = Reflect.apply(getAttribute, element, [name]);
  return value === null || value === undefined ? undefined : String(value);
}

function upgradeElement(state: RegistryState, element: object, record: StoredRecord): void {
  const hook = state.hooks?.upgradeElement;
  // Without a host hook this registry cannot construct elements; a registry that did upgrade an
  // element must not hand it to the hook twice.
  if (!hook || state.upgraded.has(element)) return;
  state.upgraded.add(element);
  hook(element, record);
}

function isRegistryScope(node: NodeLike): boolean {
  if (node.nodeType === ELEMENT_NODE || node.nodeType === DOCUMENT_NODE) return true;
  if (node.nodeType !== DOCUMENT_FRAGMENT_NODE) return false;
  // A ShadowRoot is a fragment with a host; a plain DocumentFragment is not a registry scope.
  const host: unknown = Reflect.get(node, "host");
  return host !== null && host !== undefined;
}

finalizeCustomElementRegistryInterface();
