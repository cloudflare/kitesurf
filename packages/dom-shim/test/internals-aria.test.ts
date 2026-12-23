// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it, vi } from "vitest";
import { WEBIDL_MODEL } from "../src/idl/model.generated.js";
import {
  CustomStateSet,
  ElementInternals,
  attachElementInternals,
  createElementInternals,
  finalizeElementInternalsInterfaces,
  ksInternals,
  type ElementInternalsHostDeps,
} from "../src/internals.js";

finalizeElementInternalsInterfaces();

const ELEMENT_REFLECTIONS = new Set([
  "ariaActiveDescendantElement",
  "ariaControlsElements",
  "ariaDescribedByElements",
  "ariaDetailsElements",
  "ariaErrorMessageElements",
  "ariaFlowToElements",
  "ariaLabelledByElements",
  "ariaOwnsElements",
]);

const STRING_ARIA_NAMES = Object.keys(WEBIDL_MODEL.ElementInternals.attributes ?? {}).filter(
  (name) => (name === "role" || name.startsWith("aria")) && !ELEMENT_REFLECTIONS.has(name),
);

const ELEMENT_LIST_NAMES = [
  "ariaControlsElements",
  "ariaDescribedByElements",
  "ariaDetailsElements",
  "ariaErrorMessageElements",
  "ariaFlowToElements",
  "ariaLabelledByElements",
  "ariaOwnsElements",
] as const;

class MockRoot {
  host: MockElement | null = null;
  nodeType = 9;
}

class MockShadowRoot extends MockRoot {
  override nodeType = 11;
}

class MockElement {
  nodeType = 1;
  parentNode: MockElement | null = null;
  root: MockRoot;

  constructor(root: MockRoot) {
    this.root = root;
  }
}

class FormAssociatedElement extends MockElement {
  static formAssociated = true;
}

function isMockElement(value: unknown): value is MockElement {
  return value instanceof MockElement;
}

function mockIsShadowIncludingDescendant(ancestor: object, candidate: object): boolean {
  let node: object | null = candidate;
  for (let hops = 0; node !== null && hops < 64; hops++) {
    if (node === ancestor) return true;
    const parent: unknown = Reflect.get(node, "parentNode");
    if (parent !== null && typeof parent === "object") {
      node = parent;
      continue;
    }
    const root: unknown = Reflect.get(node, "root");
    if (root === null || typeof root !== "object") return false;
    const host: unknown = Reflect.get(root, "host");
    node = host !== null && typeof host === "object" ? host : null;
  }
  return false;
}

function makeDeps(overrides: Partial<ElementInternalsHostDeps> = {}): ElementInternalsHostDeps {
  return {
    isElement: isMockElement,
    getRootNode(node: object): object | null {
      const root: unknown = Reflect.get(node, "root");
      return root !== null && typeof root === "object" ? root : null;
    },
    getShadowHost(root: object): object | null {
      const host: unknown = Reflect.get(root, "host");
      return host !== null && typeof host === "object" ? host : null;
    },
    getShadowRoot(): object | null {
      return null;
    },
    getForm(): object | null {
      return null;
    },
    getLabels(): unknown {
      return [];
    },
    getEmptyNodeList(): unknown {
      return [];
    },
    isBarredFromValidation(): boolean {
      return false;
    },
    setFormValue(): void {},
    dispatchInvalidEvent(): void {},
    isShadowIncludingDescendant: mockIsShadowIncludingDescendant,
    ...overrides,
  };
}

function ownDescriptor(target: object, name: string | symbol): PropertyDescriptor {
  const descriptor = Object.getOwnPropertyDescriptor(target, name);
  if (descriptor === undefined) throw new Error(`missing own property ${String(name)}`);
  return descriptor;
}

function ownGetter(target: object, name: string): () => unknown {
  const descriptor = ownDescriptor(target, name);
  if (typeof descriptor.get !== "function") throw new Error(`missing getter ${name}`);
  return descriptor.get;
}

describe("WebIDL conformance", () => {
  it("installs every modeled ElementInternals attribute as an own enumerable accessor", () => {
    const attributes = WEBIDL_MODEL.ElementInternals.attributes ?? {};
    expect(Object.keys(attributes)).toHaveLength(59);
    for (const [name, attribute] of Object.entries(attributes)) {
      const descriptor = ownDescriptor(ElementInternals.prototype, name);
      expect(typeof descriptor.get, name).toBe("function");
      expect(descriptor.set === undefined, name).toBe(Reflect.get(attribute, "readonly") === true);
      expect(descriptor.enumerable, name).toBe(true);
    }
  });

  it("installs every modeled ElementInternals operation with its exact length", () => {
    const operations = WEBIDL_MODEL.ElementInternals.operations ?? {};
    expect(Object.keys(operations)).toEqual([
      "setFormValue",
      "setValidity",
      "checkValidity",
      "reportValidity",
    ]);
    for (const [name, operation] of Object.entries(operations)) {
      const descriptor = ownDescriptor(ElementInternals.prototype, name);
      expect(descriptor.enumerable, name).toBe(true);
      expect(typeof descriptor.value, name).toBe("function");
      expect(descriptor.value.length, name).toBe(operation.length);
    }
  });

  it("has the modeled interface object and prototype shape", () => {
    expect(ElementInternals.name).toBe("ElementInternals");
    expect(ElementInternals.length).toBe(0);
    expect(Object.getPrototypeOf(ElementInternals)).toBe(Function.prototype);
    expect(Object.getPrototypeOf(ElementInternals.prototype)).toBe(Object.prototype);
    expect(Object.prototype.toString.call(ElementInternals.prototype)).toBe(
      "[object ElementInternals]",
    );
    expect(CustomStateSet.name).toBe("CustomStateSet");
    expect(CustomStateSet.length).toBe(0);
    expect(Object.getPrototypeOf(CustomStateSet)).toBe(Function.prototype);
    expect(Object.getPrototypeOf(CustomStateSet.prototype)).toBe(Object.prototype);
    expect(Object.prototype.toString.call(CustomStateSet.prototype)).toBe(
      "[object CustomStateSet]",
    );
  });

  it("points Symbol.iterator at the finalized values method", () => {
    const descriptor = ownDescriptor(CustomStateSet.prototype, Symbol.iterator);
    expect(descriptor.value).toBe(CustomStateSet.prototype.values);
    expect(descriptor.enumerable).toBe(false);
    expect(descriptor.writable).toBe(true);
    expect(descriptor.configurable).toBe(true);
  });

  it("gives the setlike members their modeled lengths and enumerability", () => {
    const lengths: Record<string, number> = {
      has: 1,
      add: 1,
      delete: 1,
      clear: 0,
      entries: 0,
      keys: 0,
      values: 0,
      forEach: 1,
    };
    for (const [name, length] of Object.entries(lengths)) {
      const descriptor = ownDescriptor(CustomStateSet.prototype, name);
      expect(descriptor.enumerable, name).toBe(true);
      expect(typeof descriptor.value, name).toBe("function");
      expect(descriptor.value.length, name).toBe(length);
    }
    const size = ownDescriptor(CustomStateSet.prototype, "size");
    expect(typeof size.get).toBe("function");
    expect(size.set).toBeUndefined();
    expect(size.enumerable).toBe(true);
  });

  it("is idempotent", () => {
    finalizeElementInternalsInterfaces();
    expect(Object.getPrototypeOf(ElementInternals.prototype)).toBe(Object.prototype);
    expect(Object.getOwnPropertyDescriptor(CustomStateSet.prototype, Symbol.iterator)?.value).toBe(
      CustomStateSet.prototype.values,
    );
  });
});

describe("illegal construction and receiver brand checks", () => {
  it("rejects illegal construction", () => {
    expect(() => Reflect.construct(ElementInternals, [])).toThrow(TypeError);
    expect(() => new CustomStateSet()).toThrow(TypeError);
  });

  it("rejects foreign receivers", () => {
    expect(() => Reflect.apply(ElementInternals.prototype.setFormValue, {}, ["x"])).toThrow(
      "Illegal invocation",
    );
    expect(() => Reflect.apply(ownGetter(ElementInternals.prototype, "ariaLabel"), {}, [])).toThrow(
      "Illegal invocation",
    );
    expect(() => Reflect.apply(CustomStateSet.prototype.add, {}, ["a"])).toThrow(
      "Illegal invocation",
    );
    expect(() => Reflect.apply(CustomStateSet.prototype[Symbol.iterator], {}, [])).toThrow(
      "Illegal invocation",
    );
  });

  it("enforces required argument counts", () => {
    const internals = createElementInternals(new MockElement(new MockRoot()), makeDeps());
    const states = internals.states;
    expect(() => Reflect.apply(internals.setFormValue, internals, [])).toThrow(TypeError);
    expect(() => Reflect.apply(states.add, states, [])).toThrow(TypeError);
    expect(() => Reflect.apply(states.has, states, [])).toThrow(TypeError);
    expect(() => Reflect.apply(states.delete, states, [])).toThrow(TypeError);
    expect(() => Reflect.apply(states.forEach, states, [])).toThrow(TypeError);
  });
});

describe("CustomStateSet", () => {
  function makeStates(): CustomStateSet {
    return createElementInternals(new MockElement(new MockRoot()), makeDeps()).states;
  }

  it("behaves like an ordered set of strings", () => {
    const states = makeStates();
    expect(states.size).toBe(0);
    expect(states.add("a")).toBe(states);
    states.add(42);
    states.add("b");
    expect(states.size).toBe(3);
    expect(states.has("a")).toBe(true);
    expect(states.has(42)).toBe(true);
    expect([...states]).toEqual(["a", "42", "b"]);
    expect(states.keys().next().value).toBe("a");
    expect([...states.values()]).toEqual(["a", "42", "b"]);
    expect([...states.entries()]).toEqual([
      ["a", "a"],
      ["42", "42"],
      ["b", "b"],
    ]);
    expect(states.delete("42")).toBe(true);
    expect(states.delete("missing")).toBe(false);
    expect(states.size).toBe(2);
    states.clear();
    expect(states.size).toBe(0);
  });

  it("iterates with for..of and forEach in insertion order", () => {
    const states = makeStates();
    states.add("first");
    states.add("second");
    const seen: string[] = [];
    for (const value of states) seen.push(value);
    expect(seen).toEqual(["first", "second"]);
    const visited: Array<[string, string, CustomStateSet]> = [];
    states.forEach((value, key, set) => visited.push([value, key, set]));
    expect(visited).toEqual([
      ["first", "first", states],
      ["second", "second", states],
    ]);
    const thisArg = {};
    let received: unknown = null;
    states.forEach(function (this: unknown) {
      received = this;
    }, thisArg);
    expect(received).toBe(thisArg);
  });

  it("returns the same instance for repeated states reads", () => {
    const internals = createElementInternals(new MockElement(new MockRoot()), makeDeps());
    expect(internals.states).toBe(internals.states);
  });
});

describe("string ARIA reflection", () => {
  function makeInternals(): ElementInternals {
    return createElementInternals(new MockElement(new MockRoot()), makeDeps());
  }

  it("derives the 44 modeled string attributes and defaults them to null", () => {
    expect(STRING_ARIA_NAMES).toHaveLength(44);
    const internals = makeInternals();
    for (const name of STRING_ARIA_NAMES) {
      expect(Reflect.get(internals, name), name).toBeNull();
    }
  });

  it("stores, coerces, and clears values", () => {
    const internals = makeInternals();
    Reflect.set(internals, "ariaLabel", "hello");
    expect(internals.ariaLabel).toBe("hello");
    Reflect.set(internals, "ariaLabel", 42);
    expect(internals.ariaLabel).toBe("42");
    Reflect.set(internals, "ariaLabel", null);
    expect(internals.ariaLabel).toBeNull();
    Reflect.set(internals, "ariaLabel", "again");
    Reflect.set(internals, "ariaLabel", undefined);
    expect(internals.ariaLabel).toBeNull();
    internals.role = "button";
    expect(internals.role).toBe("button");
  });

  it("never touches the host's content attributes", () => {
    const host = new MockElement(new MockRoot());
    const internals = createElementInternals(host, makeDeps());
    internals.ariaLabel = "foo";
    internals.role = "button";
    expect(Reflect.ownKeys(host)).not.toContain("aria-label");
    expect(Reflect.ownKeys(host)).not.toContain("ariaLabel");
    expect(Reflect.ownKeys(host)).not.toContain("role");
  });
});

describe("element and FrozenArray ARIA reflection", () => {
  it("resolves ariaActiveDescendantElement in same, ancestor, and own shadow trees", () => {
    const documentRoot = new MockRoot();
    const host = new MockElement(documentRoot);
    const sameTree = new MockElement(documentRoot);

    const shadowRoot = new MockShadowRoot();
    shadowRoot.host = new MockElement(documentRoot);
    const hostInShadowTree = new MockElement(shadowRoot);
    const inAncestorTree = new MockElement(documentRoot);
    const inDescendantTree = new MockElement(shadowRoot);

    const ownShadowRoot = new MockShadowRoot();
    ownShadowRoot.host = host;
    const inOwnShadowTree = new MockElement(ownShadowRoot);
    const deps = makeDeps({
      getShadowRoot(target: object): object | null {
        return target === host ? ownShadowRoot : null;
      },
    });

    const internals = createElementInternals(host, deps);
    expect(internals.ariaActiveDescendantElement).toBeNull();
    internals.ariaActiveDescendantElement = sameTree;
    expect(internals.ariaActiveDescendantElement).toBe(sameTree);
    internals.ariaActiveDescendantElement = inOwnShadowTree;
    expect(internals.ariaActiveDescendantElement).toBe(inOwnShadowTree);
    // A descendant shadow tree is out of scope for the shadow host.
    internals.ariaActiveDescendantElement = inDescendantTree;
    expect(internals.ariaActiveDescendantElement).toBeNull();

    const shadowInternals = createElementInternals(hostInShadowTree, makeDeps());
    shadowInternals.ariaActiveDescendantElement = inAncestorTree;
    expect(shadowInternals.ariaActiveDescendantElement).toBe(inAncestorTree);
  });

  it("hides out-of-scope references without deleting them", () => {
    const documentRoot = new MockRoot();
    const otherRoot = new MockRoot();
    const host = new MockElement(documentRoot);
    const other = new MockElement(documentRoot);
    const internals = createElementInternals(host, makeDeps());
    internals.ariaActiveDescendantElement = other;
    other.root = otherRoot;
    expect(internals.ariaActiveDescendantElement).toBeNull();
    other.root = documentRoot;
    expect(internals.ariaActiveDescendantElement).toBe(other);
  });

  it("clears and validates ariaActiveDescendantElement writes", () => {
    const internals = createElementInternals(new MockElement(new MockRoot()), makeDeps());
    const element = new MockElement(new MockRoot());
    internals.ariaActiveDescendantElement = element;
    internals.ariaActiveDescendantElement = null;
    expect(internals.ariaActiveDescendantElement).toBeNull();
    internals.ariaActiveDescendantElement = element;
    internals.ariaActiveDescendantElement = undefined;
    expect(internals.ariaActiveDescendantElement).toBeNull();
    expect(() => Reflect.set(internals, "ariaActiveDescendantElement", "id")).toThrow(TypeError);
    expect(() => Reflect.set(internals, "ariaActiveDescendantElement", {})).toThrow(TypeError);
  });

  it("reflects frozen element lists with a stable identity", () => {
    const root = new MockRoot();
    const host = new MockElement(root);
    const first = new MockElement(root);
    const second = new MockElement(root);
    const internals = createElementInternals(host, makeDeps());
    for (const name of ELEMENT_LIST_NAMES) {
      expect(Reflect.get(internals, name), name).toBeNull();
    }
    internals.ariaControlsElements = [first, second];
    const list = internals.ariaControlsElements;
    expect(list).toEqual([first, second]);
    expect(Object.isFrozen(list)).toBe(true);
    expect(internals.ariaControlsElements).toBe(list);
    expect(Reflect.set(internals, "ariaControlsElements", new Set([second]))).toBe(true);
    expect(internals.ariaControlsElements).toEqual([second]);
  });

  it("filters out-of-scope elements and clears to null", () => {
    const root = new MockRoot();
    const otherRoot = new MockRoot();
    const host = new MockElement(root);
    const inScope = new MockElement(root);
    const outOfScope = new MockElement(otherRoot);
    const internals = createElementInternals(host, makeDeps());
    internals.ariaOwnsElements = [inScope, outOfScope];
    expect(internals.ariaOwnsElements).toEqual([inScope]);
    internals.ariaOwnsElements = [outOfScope];
    const empty = internals.ariaOwnsElements;
    expect(empty).toEqual([]);
    expect(Object.isFrozen(empty)).toBe(true);
    internals.ariaOwnsElements = null;
    expect(internals.ariaOwnsElements).toBeNull();
    expect(Reflect.set(internals, "ariaOwnsElements", undefined)).toBe(true);
    expect(internals.ariaOwnsElements).toBeNull();
  });

  it("rejects non-iterable and non-Element list writes", () => {
    const root = new MockRoot();
    const internals = createElementInternals(new MockElement(root), makeDeps());
    const element = new MockElement(root);
    expect(() => Reflect.set(internals, "ariaLabelledByElements", 123)).toThrow(TypeError);
    expect(() => Reflect.set(internals, "ariaLabelledByElements", {})).toThrow(TypeError);
    expect(() => Reflect.set(internals, "ariaLabelledByElements", [element, {}])).toThrow(
      TypeError,
    );
  });
});

describe("form participation and validity", () => {
  it("keeps internals inert on a non-form-associated element", () => {
    const host = new MockElement(new MockRoot());
    const setFormValue = vi.fn();
    const dispatchInvalidEvent = vi.fn();
    const internals = createElementInternals(
      host,
      makeDeps({ setFormValue, dispatchInvalidEvent }),
    );
    expect(() => internals.setFormValue("ignored")).not.toThrow();
    expect(setFormValue).not.toHaveBeenCalled();
    expect(internals.willValidate).toBe(false);
    expect(internals.form).toBeNull();
    expect(internals.labels).toEqual([]);
    expect(internals.checkValidity()).toBe(true);
    expect(dispatchInvalidEvent).not.toHaveBeenCalled();
  });

  it("submits values for a form-associated element", () => {
    const host = new FormAssociatedElement(new MockRoot());
    const setFormValue = vi.fn();
    const internals = createElementInternals(host, makeDeps({ setFormValue }));
    internals.setFormValue("ok");
    expect(setFormValue).toHaveBeenCalledWith(host, "ok", undefined);
    internals.setFormValue("ok", "state");
    expect(setFormValue).toHaveBeenCalledWith(host, "ok", "state");
    expect(internals.willValidate).toBe(true);
  });

  it("tracks validity flags, message, and the invalid event", () => {
    const host = new FormAssociatedElement(new MockRoot());
    const dispatchInvalidEvent = vi.fn();
    const internals = createElementInternals(host, makeDeps({ dispatchInvalidEvent }));
    const validity = internals.validity;
    expect(internals.validity).toBe(validity);
    expect(validity.valid).toBe(true);
    internals.setValidity({ valueMissing: true }, "Required");
    expect(validity.valueMissing).toBe(true);
    expect(validity.valid).toBe(false);
    expect(internals.validationMessage).toBe("Required");
    expect(internals.checkValidity()).toBe(false);
    expect(dispatchInvalidEvent).toHaveBeenCalledWith(host);
    expect(internals.reportValidity()).toBe(false);
    expect(dispatchInvalidEvent).toHaveBeenCalledTimes(2);
    internals.setValidity({});
    expect(validity.valueMissing).toBe(false);
    expect(validity.valid).toBe(true);
    expect(internals.validationMessage).toBe("");
    expect(internals.checkValidity()).toBe(true);
  });

  it("uses the provided validity prototype", () => {
    class FakeValidityState {}
    const internals = createElementInternals(
      new FormAssociatedElement(new MockRoot()),
      makeDeps({ validityStateProto: FakeValidityState.prototype }),
    );
    expect(internals.validity instanceof FakeValidityState).toBe(true);
    expect(internals.validity.valueMissing).toBe(false);
    expect(internals.validity.valid).toBe(true);
  });

  it("requires a message when a flag is set and validates the anchor", () => {
    const root = new MockRoot();
    const host = new FormAssociatedElement(root);
    const descendant = new MockElement(root);
    descendant.parentNode = host;
    const sibling = new MockElement(root);
    const internals = createElementInternals(host, makeDeps());
    expect(() => internals.setValidity({ valueMissing: true })).toThrow(TypeError);
    expect(() => internals.setValidity({ valueMissing: true }, "")).toThrow(TypeError);
    expect(() => Reflect.apply(internals.setValidity, internals, ["nope"])).toThrow(TypeError);
    expect(() =>
      Reflect.apply(internals.setValidity, internals, [
        { valueMissing: true },
        "Required",
        "anchor",
      ]),
    ).toThrow(TypeError);
    expect(() => internals.setValidity({ valueMissing: true }, "Required", sibling)).toThrow(
      "not a descendant",
    );
    expect(() =>
      internals.setValidity({ valueMissing: true }, "Required", descendant),
    ).not.toThrow();
  });

  it("exposes the shadow root and labels from the host deps", () => {
    const closedRoot = new MockShadowRoot();
    const labels = { length: 1 };
    const internals = createElementInternals(
      new FormAssociatedElement(new MockRoot()),
      makeDeps({
        getShadowRoot: () => closedRoot,
        getLabels: () => labels,
      }),
    );
    expect(internals.shadowRoot).toBe(closedRoot);
    expect(internals.labels).toBe(labels);
  });

  it("rejects attaching twice", () => {
    const host = new MockElement(new MockRoot());
    attachElementInternals(host, makeDeps());
    expect(() => attachElementInternals(host, makeDeps())).toThrow(
      expect.objectContaining({ name: "NotSupportedError" }),
    );
  });
});

describe("existing wiring", () => {
  it("still exports the internals record", () => {
    expect(ksInternals).toBeDefined();
    expect(typeof ksInternals).toBe("object");
  });
});
