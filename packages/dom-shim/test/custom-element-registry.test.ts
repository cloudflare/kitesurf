// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  CustomElementRegistry,
  createGlobalCustomElementRegistry,
  finalizeCustomElementRegistryInterface,
  getNodeCustomElementRegistry,
  isValidCustomElementName,
  setNodeCustomElementRegistry,
  type CustomElementRecord,
} from "../src/custom-element-registry-idl.js";
import { WEBIDL_MODEL } from "../src/idl/model.generated.js";

const ELEMENT_NODE = 1;
const DOCUMENT_NODE = 9;
const SHADOW_ROOT_NODE = 11;

// Minimal node graph: the registry walk reads nodeType, localName, childNodes, shadowRoot, host and
// getAttribute, which is the whole surface it is allowed to touch.
class FakeNode {
  readonly nodeType: number;
  readonly localName: string | null;
  readonly childNodes: FakeNode[] = [];
  readonly attributes = new Map<string, string>();
  shadowRoot: FakeNode | null = null;
  host: FakeNode | null = null;

  constructor(nodeType: number, localName: string | null = null) {
    this.nodeType = nodeType;
    this.localName = localName;
  }

  append(...children: FakeNode[]): this {
    this.childNodes.push(...children);
    return this;
  }

  setAttribute(name: string, value: string): this {
    this.attributes.set(name, value);
    return this;
  }

  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }

  attachShadow(): FakeNode {
    const root = new FakeNode(SHADOW_ROOT_NODE);
    root.host = this;
    this.shadowRoot = root;
    return root;
  }
}

function element(localName: string): FakeNode {
  return new FakeNode(ELEMENT_NODE, localName);
}

function op(name: string): Function {
  const value: unknown = Reflect.get(CustomElementRegistry.prototype, name);
  if (typeof value !== "function") {
    throw new Error(`CustomElementRegistry.prototype.${name} is not a function`);
  }
  return value;
}

// Calls define through Reflect so negative controls can pass values TypeScript rejects.
function defineRaw(
  registry: CustomElementRegistry,
  name: unknown,
  constructor: unknown,
  options?: unknown,
): void {
  const args: unknown[] =
    options === undefined ? [name, constructor] : [name, constructor, options];
  Reflect.apply(op("define"), registry, args);
}

function callWithoutThrowing<T>(run: () => T): T {
  try {
    return run();
  } catch (error) {
    throw new Error(`expected no synchronous throw, received ${String(error)}`);
  }
}

function rejectionOf(promise: Promise<unknown>): Promise<unknown> {
  return promise.then(
    () => {
      throw new Error("expected the promise to reject");
    },
    (reason: unknown) => reason,
  );
}

function expectDomException(run: () => unknown, name: string): void {
  let caught: unknown;
  try {
    run();
  } catch (error) {
    caught = error;
  }
  expect(caught).toBeInstanceOf(DOMException);
  expect(caught instanceof DOMException ? caught.name : "").toBe(name);
}

describe("WebIDL conformance", () => {
  const model = WEBIDL_MODEL.CustomElementRegistry;

  it("matches the pinned CustomElementRegistry model", () => {
    expect(model.name).toBe("CustomElementRegistry");
    expect(model.constructible).toBe(true);
    expect(model.length).toBe(0);
    expect(Object.keys(model.operations)).toEqual([
      "define",
      "get",
      "getName",
      "whenDefined",
      "upgrade",
      "initialize",
    ]);
    expect(model.operations.whenDefined.promise).toBe(true);
  });

  it("exposes the interface object shape", () => {
    expect(CustomElementRegistry.name).toBe("CustomElementRegistry");
    expect(CustomElementRegistry.length).toBe(0);
    expect(Object.getPrototypeOf(CustomElementRegistry)).toBe(Function.prototype);
    expect(Object.getPrototypeOf(CustomElementRegistry.prototype)).toBe(Object.prototype);
    expect(Object.prototype.toString.call(CustomElementRegistry.prototype)).toBe(
      "[object CustomElementRegistry]",
    );
  });

  it("pins every operation as an own enumerable function with its IDL length", () => {
    expect(Object.keys(CustomElementRegistry.prototype)).toEqual([
      "define",
      "get",
      "getName",
      "whenDefined",
      "upgrade",
      "initialize",
    ]);
    for (const [name, operation] of Object.entries(model.operations)) {
      const descriptor = Object.getOwnPropertyDescriptor(CustomElementRegistry.prototype, name);
      expect(descriptor).toBeDefined();
      expect(descriptor?.enumerable).toBe(true);
      expect(typeof descriptor?.value).toBe("function");
      expect(descriptor?.value.length).toBe(operation.length);
    }
  });

  it("constructs instances and keeps internal state off the instance", () => {
    const registry = new CustomElementRegistry();
    expect(registry).toBeInstanceOf(CustomElementRegistry);
    expect(Object.keys(registry)).toEqual([]);
    expect("byName" in registry).toBe(false);
    expect("byCtor" in registry).toBe(false);
  });

  it("throws TypeError when called without new", () => {
    expect(() => Reflect.apply(CustomElementRegistry, undefined, [])).toThrow(TypeError);
  });

  it("throws Illegal invocation for operations on a foreign receiver", () => {
    for (const name of ["define", "get", "getName", "upgrade", "initialize"]) {
      expect(() => Reflect.apply(op(name), {}, ["x-a", class {}, {}])).toThrow(
        "Illegal invocation",
      );
    }
  });

  it("rejects whenDefined on a foreign receiver instead of throwing", async () => {
    const reason = await rejectionOf(Reflect.apply(op("whenDefined"), {}, ["x-a"]));
    expect(reason).toBeInstanceOf(TypeError);
  });

  it("throws TypeError when a required argument is missing", () => {
    const registry = new CustomElementRegistry();
    expect(() => Reflect.apply(op("define"), registry, ["x-a"])).toThrow(TypeError);
    expect(() => Reflect.apply(op("get"), registry, [])).toThrow(TypeError);
    expect(() => Reflect.apply(op("getName"), registry, [])).toThrow(TypeError);
    expect(() => Reflect.apply(op("upgrade"), registry, [])).toThrow(TypeError);
    expect(() => Reflect.apply(op("initialize"), registry, [])).toThrow(TypeError);
  });

  it("rejects whenDefined with no argument", async () => {
    const reason = await rejectionOf(
      Reflect.apply(op("whenDefined"), new CustomElementRegistry(), []),
    );
    expect(reason).toBeInstanceOf(TypeError);
  });

  it("stays finalized when finalized again", () => {
    finalizeCustomElementRegistryInterface();
    expect(CustomElementRegistry.prototype.define.length).toBe(2);
    expect(Object.prototype.toString.call(CustomElementRegistry.prototype)).toBe(
      "[object CustomElementRegistry]",
    );
  });
});

describe("isValidCustomElementName", () => {
  it("accepts valid names", () => {
    for (const name of ["x-foo", "my-element", "a-", "x-\u00B7", "x-\u{10000}", "x-y_z.1"]) {
      expect(isValidCustomElementName(name)).toBe(true);
    }
  });

  it("rejects invalid names", () => {
    for (const name of [
      "div",
      "X-foo",
      "1-foo",
      "-x",
      "x",
      "",
      "font-face",
      "annotation-xml",
      "color-profile",
      "missing-glyph",
      "x-A",
      "x y",
      "x-y!",
    ]) {
      expect(isValidCustomElementName(name)).toBe(false);
    }
  });
});

describe("define, get and getName", () => {
  it("registers a name and resolves it back", () => {
    const registry = new CustomElementRegistry();
    class XFoo {}
    registry.define("x-foo", XFoo);
    expect(registry.get("x-foo")).toBe(XFoo);
    expect(registry.getName(XFoo)).toBe("x-foo");
    expect(registry.get("x-missing")).toBeUndefined();
    expect(registry.getName(class Unregistered {})).toBeNull();
  });

  it("rejects invalid custom element names with SyntaxError", () => {
    const registry = new CustomElementRegistry();
    class XName {}
    for (const name of [
      "div",
      "X-foo",
      "1-foo",
      "font-face",
      "annotation-xml",
      "x-A",
      "x foo",
      "x-a\n",
    ]) {
      expectDomException(() => defineRaw(registry, name, XName), "SyntaxError");
    }
  });

  it("requires a real constructor", () => {
    const registry = new CustomElementRegistry();
    expect(() => defineRaw(registry, "x-arrow", () => {})).toThrow(TypeError);
    expect(() => defineRaw(registry, "x-object", {})).toThrow(TypeError);
    expect(() => defineRaw(registry, "x-primitive", 42)).toThrow(TypeError);
  });

  it("rejects duplicate names and duplicate constructors", () => {
    const registry = new CustomElementRegistry();
    class XFirst {}
    class XSecond {}
    registry.define("x-dup", XFirst);
    expectDomException(() => defineRaw(registry, "x-dup", XSecond), "NotSupportedError");
    expectDomException(() => defineRaw(registry, "x-other", XFirst), "NotSupportedError");
  });

  it("keeps registries isolated", () => {
    const regA = new CustomElementRegistry();
    const regB = new CustomElementRegistry();
    class Shared {}
    regA.define("x-a", Shared);
    expect(regA.getName(Shared)).toBe("x-a");
    expect(regB.getName(Shared)).toBeNull();
    expect(regB.get("x-a")).toBeUndefined();
    regB.define("x-a", Shared);
    expect(regB.getName(Shared)).toBe("x-a");
  });

  it("reads extends, observedAttributes, disabledFeatures and formAssociated", () => {
    const records: CustomElementRecord[] = [];
    const registry = createGlobalCustomElementRegistry({
      onDefine: (record) => records.push(record),
    });
    class XButton {
      static formAssociated = true;
      static disabledFeatures = ["delegatesFocus"];
      static observedAttributes = ["data-x", "data-y"];
      attributeChangedCallback(): void {}
    }
    registry.define("x-button", XButton, { extends: "button" });
    expect(records).toHaveLength(1);
    const record = records[0];
    expect(record.name).toBe("x-button");
    expect(record.constructor).toBe(XButton);
    expect(record.extendsTag).toBe("button");
    expect(record.formAssociated).toBe(true);
    expect([...record.disabledFeatures]).toEqual(["delegatesFocus"]);
    expect([...record.observedAttributes]).toEqual(["data-x", "data-y"]);
  });

  it("ignores observedAttributes without attributeChangedCallback", () => {
    const records: CustomElementRecord[] = [];
    const registry = createGlobalCustomElementRegistry({
      onDefine: (record) => records.push(record),
    });
    class XQuiet {
      static observedAttributes = ["data-x"];
    }
    registry.define("x-quiet", XQuiet);
    expect(records[0].observedAttributes.size).toBe(0);
    expect(records[0].extendsTag).toBeNull();
    expect(records[0].formAssociated).toBe(false);
  });

  it("rejects a non-function lifecycle callback", () => {
    const registry = new CustomElementRegistry();
    class XBadCallback {}
    // The spec reads callbacks from the prototype, where a class field never lands.
    Object.defineProperty(XBadCallback.prototype, "connectedCallback", {
      value: 5,
      configurable: true,
      writable: true,
    });
    expect(() => registry.define("x-bad-callback", XBadCallback)).toThrow(TypeError);
  });

  it("refuses to extend another custom element", () => {
    const registry = new CustomElementRegistry();
    class XBase {}
    registry.define("x-base", XBase);
    class XDerived {}
    expectDomException(
      () => registry.define("x-derived", XDerived, { extends: "x-base" }),
      "NotSupportedError",
    );
  });

  it("rejects non-object options but accepts null", () => {
    const registry = new CustomElementRegistry();
    class XOptions {}
    expect(() => defineRaw(registry, "x-options", XOptions, 5)).toThrow(TypeError);
    expect(() => defineRaw(registry, "x-null-options", XOptions, null)).not.toThrow();
    expect(registry.get("x-null-options")).toBe(XOptions);
  });

  it("refuses a re-entrant define from a definition getter", () => {
    const registry = new CustomElementRegistry();
    class XReentrant {
      attributeChangedCallback(): void {}
      static get observedAttributes(): string[] {
        registry.define("x-inner", class {});
        return [];
      }
    }
    expectDomException(() => registry.define("x-reentrant", XReentrant), "NotSupportedError");
    expect(registry.get("x-inner")).toBeUndefined();
  });
});

describe("whenDefined", () => {
  it("resolves immediately for an already defined name", async () => {
    const registry = new CustomElementRegistry();
    class XDefined {}
    registry.define("x-defined", XDefined);
    const promise = registry.whenDefined("x-defined");
    expect(promise).toBeInstanceOf(Promise);
    await expect(promise).resolves.toBe(XDefined);
  });

  it("reuses one pending promise and resolves every caller", async () => {
    const registry = new CustomElementRegistry();
    class XLater {}
    const first = registry.whenDefined("x-later");
    const second = registry.whenDefined("x-later");
    expect(second).toBe(first);
    registry.define("x-later", XLater);
    await expect(first).resolves.toBe(XLater);
    await expect(second).resolves.toBe(XLater);
  });

  it("rejects an invalid name without throwing synchronously", async () => {
    const registry = new CustomElementRegistry();
    const promise = callWithoutThrowing(() => registry.whenDefined("invalid"));
    const reason = await rejectionOf(promise);
    expect(reason).toBeInstanceOf(DOMException);
    expect(reason instanceof DOMException ? reason.name : "").toBe("SyntaxError");
  });
});

describe("upgrade", () => {
  it("upgrades in shadow-including pre-order and never twice", () => {
    const log: string[] = [];
    const registry = createGlobalCustomElementRegistry({
      upgradeElement: (_element, record) => log.push(record.name),
    });
    class XA {}
    class XB {}
    class XC {}
    registry.define("x-a", XA);
    registry.define("x-b", XB);
    registry.define("x-c", XC);

    const doc = new FakeNode(DOCUMENT_NODE);
    const host = element("x-a");
    const shadow = host.attachShadow();
    shadow.append(element("x-b"));
    const plain = element("div").append(element("x-c"));
    doc.append(host, plain);

    registry.upgrade(doc);
    expect(log).toEqual(["x-a", "x-b", "x-c"]);

    registry.upgrade(doc);
    expect(log).toEqual(["x-a", "x-b", "x-c"]);
  });

  it("upgrades a customized built-in through its is attribute", () => {
    const log: string[] = [];
    const registry = createGlobalCustomElementRegistry({
      upgradeElement: (_element, record) => log.push(record.name),
    });
    class XButton {}
    registry.define("x-button", XButton, { extends: "button" });
    const doc = new FakeNode(DOCUMENT_NODE);
    doc.append(element("button").setAttribute("is", "x-button"));
    doc.append(element("button").setAttribute("is", "x-unknown"));
    doc.append(element("button"));
    registry.upgrade(doc);
    expect(log).toEqual(["x-button"]);
  });

  it("skips elements associated with another registry", () => {
    const log: string[] = [];
    const registry = createGlobalCustomElementRegistry({
      upgradeElement: (_element, record) => log.push(record.name),
    });
    const other = new CustomElementRegistry();
    class XOwned {}
    registry.define("x-owned", XOwned);
    const doc = new FakeNode(DOCUMENT_NODE);
    const node = element("x-owned");
    doc.append(node);
    setNodeCustomElementRegistry(node, other);
    registry.upgrade(doc);
    expect(log).toEqual([]);
  });

  it("consults isNodeEligible for unassociated nodes", () => {
    const allowed = element("x-allowed");
    const denied = element("x-denied");
    const log: string[] = [];
    const registry = createGlobalCustomElementRegistry({
      isNodeEligible: (node) => node === allowed,
      upgradeElement: (_element, record) => log.push(record.name),
    });
    class XAllowed {}
    class XDenied {}
    registry.define("x-allowed", XAllowed);
    registry.define("x-denied", XDenied);
    const doc = new FakeNode(DOCUMENT_NODE);
    doc.append(allowed, denied);
    registry.upgrade(doc);
    expect(log).toEqual(["x-allowed"]);
  });

  it("delegates the whole walk to the upgradeSubtree hook", () => {
    const calls: Array<{ root: object; registry: CustomElementRegistry }> = [];
    const registry = createGlobalCustomElementRegistry({
      upgradeSubtree: (root, owner) => calls.push({ root, registry: owner }),
    });
    const doc = new FakeNode(DOCUMENT_NODE);
    registry.upgrade(doc);
    expect(calls).toEqual([{ root: doc, registry }]);
  });

  it("descends into a shadow root supplied by the getShadowRoot hook", () => {
    const closedRoots = new Map<object, FakeNode>();
    const log: string[] = [];
    const registry = createGlobalCustomElementRegistry({
      getShadowRoot: (host) => closedRoots.get(host) ?? null,
      upgradeElement: (_element, record) => log.push(record.name),
    });
    class XHost {}
    class XInner {}
    registry.define("x-host", XHost);
    registry.define("x-inner", XInner);

    const host = element("x-host");
    const shadow = new FakeNode(SHADOW_ROOT_NODE);
    shadow.host = host;
    shadow.append(element("x-inner"));
    closedRoots.set(host, shadow);

    registry.upgrade(host);
    expect(log).toEqual(["x-host", "x-inner"]);
  });

  it("throws TypeError for a non-Node argument", () => {
    const registry = new CustomElementRegistry();
    for (const value of [null, {}, "div", 123, undefined]) {
      expect(() => registry.upgrade(value)).toThrow(TypeError);
    }
  });
});

describe("initialize", () => {
  it("adopts null-registry nodes and upgrades matches in tree order", () => {
    const log: string[] = [];
    const registry = createGlobalCustomElementRegistry({
      upgradeElement: (_element, record) => log.push(record.name),
    });
    class XA {}
    class XB {}
    class XC {}
    registry.define("x-a", XA);
    registry.define("x-b", XB);
    registry.define("x-c", XC);

    const doc = new FakeNode(DOCUMENT_NODE);
    const host = element("x-a");
    const shadow = host.attachShadow();
    shadow.append(element("x-b"));
    const plain = element("div").append(element("x-c"));
    doc.append(host, plain);

    registry.initialize(doc);
    expect(log).toEqual(["x-a", "x-b", "x-c"]);
    expect(getNodeCustomElementRegistry(doc)).toBe(registry);
    expect(getNodeCustomElementRegistry(host)).toBe(registry);
    expect(getNodeCustomElementRegistry(shadow)).toBe(registry);
    expect(getNodeCustomElementRegistry(plain)).toBe(registry);
  });

  it("leaves nodes that already have a registry alone", () => {
    const log: string[] = [];
    const registry = createGlobalCustomElementRegistry({
      upgradeElement: (_element, record) => log.push(record.name),
    });
    const other = new CustomElementRegistry();
    class XOwned {}
    registry.define("x-owned", XOwned);
    const doc = new FakeNode(DOCUMENT_NODE);
    const node = element("x-owned");
    doc.append(node);
    setNodeCustomElementRegistry(node, other);

    registry.initialize(doc);
    expect(getNodeCustomElementRegistry(node)).toBe(other);
    expect(getNodeCustomElementRegistry(doc)).toBe(registry);
    expect(log).toEqual([]);
  });

  it("adopts nodes explicitly marked with a null registry", () => {
    const registry = new CustomElementRegistry();
    const node = element("x-node");
    setNodeCustomElementRegistry(node, null);
    registry.initialize(node);
    expect(getNodeCustomElementRegistry(node)).toBe(registry);
  });

  it("calls onInitialize with the root and the registry", () => {
    const seen: Array<{ root: object; registry: CustomElementRegistry }> = [];
    const registry = createGlobalCustomElementRegistry({
      onInitialize: (root, owner) => seen.push({ root, registry: owner }),
    });
    const doc = new FakeNode(DOCUMENT_NODE);
    registry.initialize(doc);
    expect(seen).toEqual([{ root: doc, registry }]);
  });

  it("throws TypeError for a non-Node argument", () => {
    const registry = new CustomElementRegistry();
    for (const value of [null, {}, "div", 123, undefined]) {
      expect(() => registry.initialize(value)).toThrow(TypeError);
    }
  });

  it("reports and sets node associations", () => {
    const node = element("x-node");
    expect(getNodeCustomElementRegistry(node)).toBeUndefined();
    setNodeCustomElementRegistry(node, null);
    expect(getNodeCustomElementRegistry(node)).toBeNull();
    const registry = new CustomElementRegistry();
    setNodeCustomElementRegistry(node, registry);
    expect(getNodeCustomElementRegistry(node)).toBe(registry);
  });
});
