// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements the WebIDL CustomElementRegistry: the definition table, the node-to-registry
// association scoped registries need, and the shadow-including initialize walk. The global
// registry plugs into the host's upgrade pipeline through CustomElementRegistryHooks.

import {
  isConstructorNoSideEffects,
  isValidBuiltinExtendsName,
  type CustomElementConstructorLike,
} from "./custom-element-reactions.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

export type CustomElementConstructor = CustomElementConstructorLike;

export interface CustomElementRecord {
  readonly name: string;
  readonly constructor: CustomElementConstructor;
  readonly extendsTag: string | null;
  readonly observedAttributes: ReadonlySet<string>;
  readonly disabledFeatures: ReadonlySet<string>;
  readonly formAssociated: boolean;
}

export interface CustomElementRegistryHooks {
  onDefine?: (record: CustomElementRecord) => void;
  upgradeSubtree?: (root: object, registry: CustomElementRegistry) => void;
}

// HTML §4.13.4 step 14.3 exact order: connectedMoveCallback is read 3rd, before adoptedCallback.
const CALLBACKS =
  "connectedCallback disconnectedCallback connectedMoveCallback adoptedCallback attributeChangedCallback".split(
    " ",
  );
const FORM_CALLBACKS =
  "formAssociatedCallback formDisabledCallback formResetCallback formStateRestoreCallback".split(
    " ",
  );
const FORBIDDEN = new Set(
  "annotation-xml color-profile font-face font-face-src font-face-uri font-face-format font-face-name missing-glyph".split(
    " ",
  ),
);
const PCEN_CHAR =
  "\\-\\.0-9_a-z\\u00B7\\u00C0-\\u00D6\\u00D8-\\u00F6\\u00F8-\\u037D\\u037F-\\u1FFF" +
  "\\u200C-\\u200D\\u203F-\\u2040\\u2070-\\u218F\\u2C00-\\u2FEF\\u3001-\\uD7FF" +
  "\\uF900-\\uFDCF\\uFDF0-\\uFFFD\\u{10000}-\\u{EFFFF}";
const VALID_NAME = new RegExp(`^[a-z][${PCEN_CHAR}]*$`, "u");

/** True for a name that may be registered with define(), per HTML's valid custom element name. */
export function isValidCustomElementName(name: string): boolean {
  return name.length >= 2 && VALID_NAME.test(name) && name.includes("-") && !FORBIDDEN.has(name);
}

type Deferred = {
  promise: Promise<CustomElementConstructor>;
  resolve: (c: CustomElementConstructor) => void;
};

interface RegistryState {
  readonly byName: Map<string, CustomElementRecord>;
  readonly byCtor: WeakMap<object, string>;
  readonly whenDefined: Map<string, Deferred>;
  readonly hooks: CustomElementRegistryHooks | undefined;
  defining: boolean;
}
const states = new WeakMap<CustomElementRegistry, RegistryState>();
// Every node starts with no registry of its own. null means "explicitly no registry" (a scoped tree
// that initialize() has not adopted yet); undefined means the walk has never assigned one.
const nodeRegistries = new WeakMap<object, CustomElementRegistry | null>();
const EMPTY_NAMES: ReadonlySet<string> = new Set();
const MAX_TREE_WALK_NODES = 100_000;

export class CustomElementRegistry {
  // The optional hooks are a host seam, not part of the WebIDL constructor: the default parameter
  // keeps CustomElementRegistry.length at 0 while createGlobalCustomElementRegistry supplies them.
  constructor(hooks: CustomElementRegistryHooks | undefined = undefined) {
    states.set(this, {
      byName: new Map(),
      byCtor: new WeakMap(),
      whenDefined: new Map(),
      hooks,
      defining: false,
    });
  }
  define(
    name: string,
    constructor: CustomElementConstructor,
    options: { extends?: string } = {},
  ): void {
    const state = stateOf(this);
    const tagName = String(name);
    if (!isConstructorNoSideEffects(constructor)) {
      throw new TypeError(
        "Failed to execute 'define' on 'CustomElementRegistry': the provided constructor is not a constructor.",
      );
    }
    const extendsTag = readExtends(options);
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
    const record = (() => {
      state.defining = true;
      try {
        return readRecord(tagName, constructor, extendsTag);
      } finally {
        state.defining = false;
      }
    })();
    state.byName.set(tagName, record);
    state.byCtor.set(constructor, tagName);
    try {
      state.hooks?.onDefine?.(record);
    } finally {
      // A throwing upgrade must not leave a whenDefined() caller waiting forever.
      const deferred = state.whenDefined.get(tagName);
      if (deferred) {
        state.whenDefined.delete(tagName);
        deferred.resolve(constructor);
      }
    }
  }
  get(name: string): CustomElementConstructor | undefined {
    return stateOf(this).byName.get(String(name))?.constructor;
  }
  getName(constructor: CustomElementConstructor): string | null {
    if (typeof constructor !== "function") {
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
    let resolve: (constructor: CustomElementConstructor) => void = () => {};
    const promise = new Promise<CustomElementConstructor>((r) => {
      resolve = r;
    });
    state.whenDefined.set(tagName, { promise, resolve });
    return promise;
  }
  upgrade(root: unknown): void {
    const state = stateOf(this);
    if (!isNodeLike(root)) {
      throw new TypeError(
        "Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
      );
    }
    state.hooks?.upgradeSubtree?.(root, this);
  }
  initialize(root: unknown): void {
    if (!isNodeLike(root)) {
      throw new TypeError(
        "Failed to execute 'initialize' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.",
      );
    }
    walk(root, (node) => {
      if (!isRegistryScope(node)) return;
      const associated = nodeRegistries.get(node);
      // initialize() only adopts nodes that have no registry yet; an existing registry wins.
      if (associated !== undefined && associated !== null) return;
      nodeRegistries.set(node, this);
    });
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
export const createGlobalCustomElementRegistry = (
  hooks: CustomElementRegistryHooks,
): CustomElementRegistry => {
  return new CustomElementRegistry(hooks);
};
/** The registry associated with a node, or undefined when the node has never been associated. */
export const getNodeCustomElementRegistry = (
  node: object,
): CustomElementRegistry | null | undefined => nodeRegistries.get(node);
/** Associates a node with a registry, or with null to mark it as belonging to no registry. */
export const setNodeCustomElementRegistry = (
  node: object,
  registry: CustomElementRegistry | null,
): void => {
  nodeRegistries.set(node, registry);
};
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

function readExtends(options: unknown): string | null {
  if (options === undefined || options === null) return null;
  if (typeof options !== "object")
    throw new TypeError(
      "Failed to execute 'define' on 'CustomElementRegistry': the options argument is not an object.",
    );
  const value: unknown = Reflect.get(options, "extends");
  return value === undefined ? null : String(value);
}

function readRecord(
  name: string,
  constructor: CustomElementConstructor,
  extendsTag: string | null,
): CustomElementRecord {
  const prototype: unknown = Reflect.get(constructor, "prototype");
  if (prototype === null || typeof prototype !== "object") {
    throw new TypeError(
      "Failed to execute 'define' on 'CustomElementRegistry': the constructor's prototype is not an object.",
    );
  }
  let observesAttributes = false;
  for (const cbName of CALLBACKS) {
    const callback = readCallback(prototype, cbName);
    if (cbName === "attributeChangedCallback" && callback !== undefined) observesAttributes = true;
  }
  // HTML reads observedAttributes only for a definition that observes attributes at all.
  const observedAttributes = observesAttributes
    ? readNameSet(Reflect.get(constructor, "observedAttributes"), "observedAttributes")
    : EMPTY_NAMES;
  const disabledFeatures = readNameSet(
    Reflect.get(constructor, "disabledFeatures"),
    "disabledFeatures",
  );
  const formAssociated = Boolean(Reflect.get(constructor, "formAssociated"));
  if (formAssociated) {
    for (const cbName of FORM_CALLBACKS) readCallback(prototype, cbName);
  }
  return { name, constructor, extendsTag, observedAttributes, disabledFeatures, formAssociated };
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
  return (
    value !== null &&
    (typeof value === "object" || typeof value === "function") &&
    typeof Reflect.get(value, Symbol.iterator) === "function"
  );
}

interface NodeLike {
  readonly nodeType: number;
}

function isNodeLike(value: unknown): value is NodeLike {
  return (
    typeof value === "object" &&
    value !== null &&
    typeof Reflect.get(value, "nodeType") === "number"
  );
}

// Shadow-including tree order, iteratively: a host, its shadow tree, then its light children.
function walk(root: NodeLike, visit: (node: NodeLike) => void): void {
  const stack: NodeLike[] = [root];
  const visited = new Set<object>();
  let budget = MAX_TREE_WALK_NODES;
  while (stack.length > 0 && budget > 0) {
    const node = stack.pop();
    if (!node || visited.has(node)) continue;
    visited.add(node);
    budget--;
    visit(node);
    const list: unknown = Reflect.get(node, "childNodes");
    if (isIterable(list)) {
      const children: NodeLike[] = [];
      for (const child of list) {
        if (children.length >= MAX_TREE_WALK_NODES) break;
        if (isNodeLike(child)) children.push(child);
      }
      for (let index = children.length - 1; index >= 0; index--) {
        const child = children[index];
        if (child) stack.push(child);
      }
    }
    const shadowRoot: unknown = Reflect.get(node, "shadowRoot");
    if (isNodeLike(shadowRoot)) stack.push(shadowRoot);
  }
}

function isRegistryScope(node: NodeLike): boolean {
  if (node.nodeType === 1 || node.nodeType === 9) return true;
  // A ShadowRoot is a fragment with a host; a plain DocumentFragment is not a registry scope.
  return node.nodeType === 11 && Reflect.get(node, "host") != null;
}

finalizeCustomElementRegistryInterface();
