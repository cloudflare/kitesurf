// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  CustomElementRegistry,
  createGlobalCustomElementRegistry,
  getNodeCustomElementRegistry,
  isValidCustomElementName,
  setNodeCustomElementRegistry,
  type CustomElementRecord,
} from "../src/custom-element-registry-idl.js";
import {
  isConstructorNoSideEffects,
  isValidBuiltinExtendsName,
  recordParsedChildren,
  withCustomElementReactions,
} from "../src/custom-element-reactions.js";
import { WEBIDL_MODEL } from "../src/idl/model.generated.js";
import { ksInternals } from "../src/internals.js";
import { initState } from "../src/state.js";

const ELEMENT_NODE = 1;
const DOCUMENT_NODE = 9;
const SHADOW_ROOT_NODE = 11;

class FakeNode {
  readonly childNodes: FakeNode[] = [];
  shadowRoot: FakeNode | null = null;
  host: FakeNode | null = null;

  constructor(readonly nodeType: number) {}

  append(...children: FakeNode[]): this {
    this.childNodes.push(...children);
    return this;
  }

  attachShadow(): FakeNode {
    const root = new FakeNode(SHADOW_ROOT_NODE);
    root.host = this;
    this.shadowRoot = root;
    return root;
  }
}

function element(): FakeNode {
  return new FakeNode(ELEMENT_NODE);
}

function op(name: string): Function {
  const value: unknown = Reflect.get(CustomElementRegistry.prototype, name);
  if (typeof value !== "function")
    throw new Error(`CustomElementRegistry.prototype.${name} is not a function`);
  return value;
}

function defineRaw(
  registry: CustomElementRegistry,
  name: unknown,
  constructor: unknown,
  options?: unknown,
): void {
  Reflect.apply(
    op("define"),
    registry,
    options === undefined ? [name, constructor] : [name, constructor, options],
  );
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

describe("CustomElementRegistry WebIDL", () => {
  it("matches the pinned IDL model", () => {
    const model = WEBIDL_MODEL.CustomElementRegistry;
    expect([
      model.name,
      model.constructible,
      model.length,
      model.operations.whenDefined.promise,
    ]).toEqual(["CustomElementRegistry", true, 0, true]);
    expect([CustomElementRegistry.name, CustomElementRegistry.length]).toEqual([
      "CustomElementRegistry",
      0,
    ]);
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
      expect(descriptor?.enumerable, name).toBe(true);
      expect(typeof descriptor?.value, name).toBe("function");
      expect(descriptor?.value.length, name).toBe(operation.length);
    }
  });

  it("constructs instances with no own state and rejects calls without new", () => {
    const registry = new CustomElementRegistry();
    expect([
      registry instanceof CustomElementRegistry,
      Object.keys(registry),
      "byName" in registry,
    ]).toEqual([true, [], false]);
    expect(() => Reflect.apply(CustomElementRegistry, undefined, [])).toThrow(TypeError);
  });

  it("rejects foreign receivers and missing required arguments", async () => {
    const registry = new CustomElementRegistry();
    for (const name of ["define", "get", "getName", "upgrade", "initialize"]) {
      expect(() => Reflect.apply(op(name), {}, ["x-a", class {}, {}])).toThrow(
        "Illegal invocation",
      );
      expect(() => Reflect.apply(op(name), registry, [])).toThrow(TypeError);
    }
    const foreign = await rejectionOf(Reflect.apply(op("whenDefined"), {}, ["x-a"]));
    const missing = await rejectionOf(Reflect.apply(op("whenDefined"), registry, []));
    expect([foreign instanceof TypeError, missing instanceof TypeError]).toEqual([true, true]);
  });
});

describe("isValidCustomElementName", () => {
  it("validates custom element names", () => {
    for (const name of ["x-foo", "my-element", "a-", "x-\u00B7", "x-\u{10000}", "x-y_z.1"]) {
      expect(isValidCustomElementName(name), name).toBe(true);
    }
    for (const name of [
      "div",
      "X-foo",
      "1-foo",
      "x",
      "",
      "font-face",
      "missing-glyph",
      "x-A",
      "x y",
      "x-y!",
    ]) {
      expect(isValidCustomElementName(name), name).toBe(false);
    }
  });
});

describe("define, get and getName", () => {
  it("registers and isolates names and constructors", () => {
    const registry = new CustomElementRegistry();
    const other = new CustomElementRegistry();
    class XFirst {}
    registry.define("x-first", XFirst);
    expect([
      registry.get("x-first"),
      registry.getName(XFirst),
      registry.get("x-missing"),
      registry.getName(class {}),
    ]).toEqual([XFirst, "x-first", undefined, null]);
    expect([other.getName(XFirst), other.get("x-first")]).toEqual([null, undefined]);
  });

  it("rejects invalid names, constructors, duplicates and extends", () => {
    const registry = new CustomElementRegistry();
    class XFirst {}
    registry.define("x-first", XFirst);
    expectDomException(() => defineRaw(registry, "x-first", class {}), "NotSupportedError");
    expectDomException(() => defineRaw(registry, "x-other", XFirst), "NotSupportedError");
    expectDomException(() => defineRaw(registry, "div", class {}), "SyntaxError");
    for (const value of [() => {}, {}, 42]) {
      expect(() => defineRaw(registry, "x-bad", value)).toThrow(TypeError);
    }
    registry.define("x-base", class {});
    expectDomException(
      () => registry.define("x-derived", class {}, { extends: "x-base" }),
      "NotSupportedError",
    );
  });

  it("validates options before registry checks", () => {
    const registry = new CustomElementRegistry();
    class XFirst {}
    registry.define("x-first", XFirst);
    expect(() => defineRaw(registry, "x-options", XFirst, 5)).toThrow(TypeError);
    class XOptions {}
    expect(() => defineRaw(registry, "x-options", XOptions, null)).not.toThrow();
  });

  it("rejects a non-function lifecycle callback", () => {
    const registry = new CustomElementRegistry();
    class XBadCallback {}
    Object.defineProperty(XBadCallback.prototype, "connectedCallback", {
      value: 5,
      configurable: true,
      writable: true,
    });
    expect(() => registry.define("x-bad-callback", XBadCallback)).toThrow(TypeError);
  });

  it("rejects a re-entrant define from a definition getter", () => {
    const registry = new CustomElementRegistry();
    class XReentrant {
      attributeChangedCallback(): void {}

      static get observedAttributes(): string[] {
        registry.define("x-inner", class {});
        return [];
      }
    }
    expectDomException(() => registry.define("x-reentrant", XReentrant), "NotSupportedError");
  });

  it("reads definition metadata", () => {
    const records: CustomElementRecord[] = [];
    const registry = createGlobalCustomElementRegistry({
      onDefine: (record) => records.push(record),
    });
    class XButton {
      static formAssociated = true;
      static disabledFeatures = ["delegatesFocus"];
      static observedAttributes = ["data-x"];
      attributeChangedCallback(): void {}
    }
    registry.define("x-button", XButton, { extends: "button" });
    class XQuiet {
      static observedAttributes = ["data-x"];
    }
    registry.define("x-quiet", XQuiet);
    const record = records[0];
    expect([record.name, record.constructor, record.extendsTag, record.formAssociated]).toEqual([
      "x-button",
      XButton,
      "button",
      true,
    ]);
    expect([...record.disabledFeatures]).toEqual(["delegatesFocus"]);
    expect([...record.observedAttributes]).toEqual(["data-x"]);
    expect(records[1].observedAttributes.size).toBe(0);
  });
});

describe("whenDefined", () => {
  it("resolves defined names and reuses one pending promise", async () => {
    const registry = new CustomElementRegistry();
    class XDefined {}
    registry.define("x-defined", XDefined);
    await expect(registry.whenDefined("x-defined")).resolves.toBe(XDefined);
    class XLater {}
    const first = registry.whenDefined("x-later");
    const second = registry.whenDefined("x-later");
    expect(first).toBeInstanceOf(Promise);
    expect(second).toBe(first);
    registry.define("x-later", XLater);
    await expect(first).resolves.toBe(XLater);
    await expect(second).resolves.toBe(XLater);
  });

  it("rejects invalid names with SyntaxError", async () => {
    const registry = new CustomElementRegistry();
    const reason = await rejectionOf(registry.whenDefined("invalid"));
    expect([
      reason instanceof DOMException,
      reason instanceof DOMException ? reason.name : "",
    ]).toEqual([true, "SyntaxError"]);
  });
});

describe("upgrade and initialize", () => {
  it("delegates upgrade and rejects non-Node roots", () => {
    const calls: Array<{ root: object; registry: CustomElementRegistry }> = [];
    const registry = createGlobalCustomElementRegistry({
      upgradeSubtree: (root, owner) => calls.push({ root, registry: owner }),
    });
    const doc = new FakeNode(DOCUMENT_NODE);
    registry.upgrade(doc);
    expect(calls).toEqual([{ root: doc, registry }]);
    const scoped = new CustomElementRegistry();
    for (const value of [null, {}, "div", 123, undefined]) {
      expect(() => scoped.upgrade(value)).toThrow(TypeError);
      expect(() => scoped.initialize(value)).toThrow(TypeError);
    }
  });

  it("associates registry scopes during initialize", () => {
    const registry = new CustomElementRegistry();
    const doc = new FakeNode(DOCUMENT_NODE);
    const host = element();
    const shadow = host.attachShadow();
    const plain = element().append(element());
    doc.append(host, plain);
    registry.initialize(doc);
    expect([
      getNodeCustomElementRegistry(doc),
      getNodeCustomElementRegistry(host),
      getNodeCustomElementRegistry(shadow),
      getNodeCustomElementRegistry(plain),
    ]).toEqual([registry, registry, registry, registry]);
    const other = new CustomElementRegistry();
    const owned = element();
    setNodeCustomElementRegistry(owned, other);
    registry.initialize(owned);
    expect(getNodeCustomElementRegistry(owned)).toBe(other);
    const node = element();
    expect(getNodeCustomElementRegistry(node)).toBeUndefined();
    setNodeCustomElementRegistry(node, null);
    expect(getNodeCustomElementRegistry(node)).toBeNull();
    registry.initialize(node);
    expect(getNodeCustomElementRegistry(node)).toBe(registry);
  });
});

describe("reaction helpers", () => {
  it("accepts only built-in HTML element names for extends", () => {
    for (const name of ["p", "div", "button", "h2", "input"]) {
      expect(isValidBuiltinExtendsName(name), name).toBe(true);
    }
    for (const name of ["my-el", "foo", "", "bgsound", "blink", "keygen", "spacer"]) {
      expect(isValidBuiltinExtendsName(name), name).toBe(false);
    }
  });

  it("checks IsConstructor without reading prototype", () => {
    const reads: string[] = [];
    class Recorder {}
    const proxied = new Proxy(Recorder, {
      get(target, key, receiver) {
        if (typeof key === "string") reads.push(key);
        return Reflect.get(target, key, receiver);
      },
    });
    const hostile = new Proxy(class {}, {
      get(): never {
        throw new Error("no getter may run");
      },
    });
    for (const value of [proxied, hostile, class {}, function () {}, class extends Object {}]) {
      expect(isConstructorNoSideEffects(value)).toBe(true);
    }
    expect(reads).toEqual([]);
    for (const value of [
      () => {},
      { m() {} }.m,
      Math.sin,
      async function () {},
      function* () {},
      1,
      "123",
      {},
      [],
      null,
      undefined,
    ]) {
      expect(isConstructorNoSideEffects(value)).toBe(false);
    }
  });
});

describe("parsed markup batches", () => {
  const installFakeDom = (childIds: (id: number) => number[]): void => {
    const fakeDom = Object.create(null);
    fakeDom.childIds = childIds;
    initState(fakeDom, "about:blank", "");
  };

  it("records nothing outside a [CEReactions] scope or without an upgrade hook", () => {
    const calls: number[][] = [];
    const previous = ksInternals.upgradeParsedCustomElements;
    ksInternals.upgradeParsedCustomElements = (ids) => calls.push([...ids]);
    try {
      installFakeDom(() => {
        throw new Error("dom must not be read");
      });
      recordParsedChildren({ _id: 1 });
      expect(calls).toEqual([]);
      ksInternals.upgradeParsedCustomElements = undefined;
      installFakeDom(() => {
        throw new Error("dom must not be read");
      });
      withCustomElementReactions(() => recordParsedChildren({ _id: 1 }));
    } finally {
      ksInternals.upgradeParsedCustomElements = previous;
    }
  });

  it("flushes batches when the outermost scope exits", () => {
    const calls: number[][] = [];
    const previous = ksInternals.upgradeParsedCustomElements;
    ksInternals.upgradeParsedCustomElements = (ids) => calls.push([...ids]);
    try {
      installFakeDom((id) => [id * 10]);
      withCustomElementReactions(() => {
        recordParsedChildren({ _id: 1 });
        withCustomElementReactions(() => recordParsedChildren({ _id: 2 }));
        expect(calls).toEqual([]);
        recordParsedChildren({ _id: 3 });
      });
      expect(calls).toEqual([[10], [20], [30]]);
    } finally {
      ksInternals.upgradeParsedCustomElements = previous;
    }
  });
});
