// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { afterAll, beforeAll, describe, expect, it } from "vitest";
import {
  CHILD_NODE_UNSCOPABLES,
  DOM_EXCEPTION_CONSTANTS,
  DOM_EXCEPTION_LEGACY_CODES,
  ELEMENT_UNSCOPABLES,
  PARENT_NODE_UNSCOPABLES,
  createIllegalConstructor,
  createLegacyCallbackInterface,
  defineClassString,
  definePutForwardsSetter,
  defineReplaceableAccessor,
  defineUnscopables,
  installWebIdlBindingPatches,
  isResizableOrGrowableBuffer,
  patchAllowResizableApis,
  patchDOMException,
  toByteString,
  toDOMString,
  toDouble,
  toFloat,
  toSequence,
  toUnrestrictedDouble,
  toUSVString,
  toWebIdlInteger,
  validateBufferSource,
} from "../src/webidl-binding.js";

interface TestDOMException {
  readonly name: string;
  readonly message: string;
  readonly code: number;
  readonly stack: string;
  toString(): string;
}

interface TestDOMExceptionConstructor {
  new (message?: unknown, name?: unknown): TestDOMException;
  readonly prototype: TestDOMException;
  readonly name: string;
  readonly length: number;
}

interface ErrorConstructorWithIsError extends ErrorConstructor {
  readonly isError?: (value: unknown) => boolean;
}

const errorConstructor: ErrorConstructorWithIsError = Error;

function globalScope(): Record<string, unknown> {
  return Object(globalThis);
}

function asFunction(value: unknown): Function {
  if (typeof value !== "function") throw new Error("expected a function");
  return value;
}

function asDOMExceptionConstructor(value: unknown): TestDOMExceptionConstructor {
  return value as TestDOMExceptionConstructor;
}

function asRecord(value: unknown): Record<PropertyKey, unknown> {
  return value as Record<PropertyKey, unknown>;
}

function asObject(value: unknown): object {
  if (value === null || (typeof value !== "object" && typeof value !== "function")) {
    throw new Error("expected an object");
  }
  return value;
}

function ownGetter(target: object, key: PropertyKey): Function {
  const descriptor = Object.getOwnPropertyDescriptor(target, key);
  if (!descriptor || typeof descriptor.get !== "function") {
    throw new Error(`Missing getter ${String(key)}`);
  }
  return descriptor.get;
}

function ownSetter(target: object, key: PropertyKey): Function {
  const descriptor = Object.getOwnPropertyDescriptor(target, key);
  if (!descriptor || typeof descriptor.set !== "function") {
    throw new Error(`Missing setter ${String(key)}`);
  }
  return descriptor.set;
}

function createResizableArrayBuffer(byteLength: number, maxByteLength: number): ArrayBuffer {
  return Reflect.construct(ArrayBuffer, [byteLength, { maxByteLength }]);
}

function createGrowableSharedArrayBuffer(
  byteLength: number,
  maxByteLength: number,
): SharedArrayBuffer {
  return Reflect.construct(SharedArrayBuffer, [byteLength, { maxByteLength }]);
}

function expectConstant(holder: object, name: string, value: number): void {
  expect(Object.prototype.hasOwnProperty.call(holder, name)).toBe(true);
  const descriptor = Object.getOwnPropertyDescriptor(holder, name);
  expect(descriptor?.value).toBe(value);
  expect(descriptor?.writable).toBe(false);
  expect(descriptor?.enumerable).toBe(true);
  expect(descriptor?.configurable).toBe(false);
}

function expectClassString(prototype: object, tag: string): void {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, Symbol.toStringTag);
  expect(descriptor?.value).toBe(tag);
  expect(descriptor?.writable).toBe(false);
  expect(descriptor?.enumerable).toBe(false);
  expect(descriptor?.configurable).toBe(true);
  expect(Object.prototype.toString.call(prototype)).toBe(`[object ${tag}]`);
}

// A host DOMException shaped like workerd's: own name/message/stack, no brand-checked getters.
function createBrokenDOMException(): Function {
  class BrokenDOMException extends Error {
    constructor(message = "", name = "Error") {
      super(message);
      Object.defineProperty(this, "name", {
        value: name,
        writable: true,
        enumerable: true,
        configurable: true,
      });
      Object.defineProperty(this, "message", {
        value: message,
        writable: true,
        enumerable: true,
        configurable: true,
      });
    }

    get code(): number {
      return 0;
    }
  }
  return BrokenDOMException;
}

describe("WebIDL conversions", () => {
  it("toDOMString honors [LegacyNullToEmptyString] and rejects symbols", () => {
    expect(toDOMString(null)).toBe("null");
    expect(toDOMString(null, true)).toBe("");
    expect(toDOMString(undefined, true)).toBe("undefined");
    expect(toDOMString(1)).toBe("1");
    expect(toDOMString(true)).toBe("true");
    expect(() => toDOMString(Symbol("s"))).toThrow(TypeError);
  });

  it("toUSVString replaces lone surrogates and keeps valid pairs", () => {
    expect(toUSVString("plain ascii")).toBe("plain ascii");
    expect(toUSVString("\uD83D\uDE00")).toBe("\uD83D\uDE00");
    expect(toUSVString("\uD800")).toBe("\uFFFD");
    expect(toUSVString("\uDC00")).toBe("\uFFFD");
    expect(toUSVString("\uDC00\uD800")).toBe("\uFFFD\uFFFD");
    expect(toUSVString("a\uD800b\uDC00c")).toBe("a\uFFFDb\uFFFDc");
    expect(toUSVString("a\uD800\uDC00b")).toBe("a\uD800\uDC00b");
    expect(toUSVString("\uD800\uD800")).toBe("\uFFFD\uFFFD");
    expect(toUSVString(null)).toBe("null");
    expect(toUSVString(undefined)).toBe("undefined");
    expect(toUSVString(/x/)).toBe("/x/");
    expect(() => toUSVString(Symbol("s"))).toThrow(TypeError);
  });

  it("toByteString accepts Latin-1 and rejects larger code units", () => {
    expect(toByteString("\x00\xFF")).toBe("\x00\xFF");
    expect(toByteString("ascii")).toBe("ascii");
    expect(() => toByteString("\u0100")).toThrow(TypeError);
    expect(() => toByteString(Symbol("s"))).toThrow(TypeError);
  });

  it("double and float conversions reject non-finite restricted values", () => {
    expect(toDouble("1.5")).toBe(1.5);
    expect(() => toDouble(Number.NaN)).toThrow(TypeError);
    expect(() => toDouble(Infinity)).toThrow(TypeError);
    expect(toUnrestrictedDouble(Number.NaN)).toBeNaN();
    expect(toUnrestrictedDouble(Infinity)).toBe(Infinity);
    expect(toFloat(1.1)).toBe(Math.fround(1.1));
    expect(() => toFloat(1e300)).toThrow(TypeError);
    expect(() => toFloat(Number.NaN)).toThrow(TypeError);
    expect(() => toDouble(Symbol("s"))).toThrow(TypeError);
    expect(() => toDouble(1n)).toThrow(TypeError);
  });

  it("toWebIdlInteger wraps by default", () => {
    expect(toWebIdlInteger(4294967296, 32, false)).toBe(0);
    expect(toWebIdlInteger(-1, 32, false)).toBe(4294967295);
    expect(toWebIdlInteger(128, 8, true)).toBe(-128);
    expect(toWebIdlInteger(255, 8, true)).toBe(-1);
    expect(toWebIdlInteger(1.9, 8, false)).toBe(1);
    expect(toWebIdlInteger(-1.9, 8, true)).toBe(-1);
    expect(toWebIdlInteger(Infinity, 32, false)).toBe(0);
    expect(toWebIdlInteger(Number.NaN, 32, false)).toBe(0);
    expect(Object.is(toWebIdlInteger(-0, 32, false), -0)).toBe(false);
  });

  it("toWebIdlInteger enforces the range", () => {
    expect(toWebIdlInteger(2.9, 8, false, { enforceRange: true })).toBe(2);
    expect(toWebIdlInteger(-2.9, 8, true, { enforceRange: true })).toBe(-2);
    expect(toWebIdlInteger(255, 8, false, { enforceRange: true })).toBe(255);
    expect(() => toWebIdlInteger(Number.NaN, 8, false, { enforceRange: true })).toThrow(TypeError);
    expect(() => toWebIdlInteger(Infinity, 8, false, { enforceRange: true })).toThrow(TypeError);
    expect(() => toWebIdlInteger(256, 8, false, { enforceRange: true })).toThrow(TypeError);
    expect(() => toWebIdlInteger(-129, 8, true, { enforceRange: true })).toThrow(TypeError);
  });

  it("toWebIdlInteger clamps with banker's rounding", () => {
    expect(toWebIdlInteger(2.5, 8, false, { clamp: true })).toBe(2);
    expect(toWebIdlInteger(3.5, 8, false, { clamp: true })).toBe(4);
    expect(toWebIdlInteger(0.5, 8, false, { clamp: true })).toBe(0);
    expect(toWebIdlInteger(1.5, 8, false, { clamp: true })).toBe(2);
    expect(toWebIdlInteger(-2.5, 8, true, { clamp: true })).toBe(-2);
    expect(toWebIdlInteger(-3.5, 8, true, { clamp: true })).toBe(-4);
    expect(toWebIdlInteger(Number.NaN, 8, false, { clamp: true })).toBe(0);
    expect(toWebIdlInteger(Infinity, 8, false, { clamp: true })).toBe(255);
    expect(toWebIdlInteger(-Infinity, 8, true, { clamp: true })).toBe(-128);
    expect(Object.is(toWebIdlInteger(-0, 8, true, { clamp: true }), -0)).toBe(false);
  });

  it("toSequence accepts arrays, generators, and custom iterables", () => {
    expect(toSequence([1, 2, 3], (item) => Number(item))).toEqual([1, 2, 3]);
    function* generator(): Generator<number> {
      yield 4;
      yield 5;
    }
    expect(toSequence(generator(), (item) => Number(item))).toEqual([4, 5]);

    let lookups = 0;
    const array: number[] = [1, 2];
    Object.defineProperty(array, Symbol.iterator, {
      configurable: true,
      get() {
        lookups += 1;
        return function* custom(): Generator<number> {
          yield 6;
          yield 7;
        };
      },
    });
    expect(toSequence(array, (item) => Number(item))).toEqual([6, 7]);
    expect(lookups).toBe(1);
  });

  it("toSequence respects overrides on Array.prototype and %ArrayIterator%.prototype", () => {
    const originalIterator = Object.getOwnPropertyDescriptor(Array.prototype, Symbol.iterator);
    let lookups = 0;
    let result: number[] = [];
    try {
      Object.defineProperty(Array.prototype, Symbol.iterator, {
        configurable: true,
        get() {
          lookups += 1;
          return function* overridden(): Generator<number> {
            yield 11;
            yield 12;
          };
        },
      });
      result = toSequence([1, 2], (item) => Number(item));
    } finally {
      if (originalIterator) {
        Object.defineProperty(Array.prototype, Symbol.iterator, originalIterator);
      }
    }
    expect(result).toEqual([11, 12]);
    expect(lookups).toBe(1);

    const iteratorPrototype = Object.getPrototypeOf(Array.prototype[Symbol.iterator]());
    const originalNext = iteratorPrototype.next;
    let calls = 0;
    try {
      iteratorPrototype.next = function next(): { done: boolean; value: number } {
        calls += 1;
        if (calls === 1) return { done: false, value: 8 };
        if (calls === 2) return { done: false, value: 9 };
        if (calls === 3) return { done: true, value: 10 };
        throw new Error("next() called too often");
      };
      result = toSequence([1, 2], (item) => Number(item));
    } finally {
      iteratorPrototype.next = originalNext;
    }
    expect(result).toEqual([8, 9]);
    expect(calls).toBe(3);
  });

  it("toSequence does not special-case RegExp", () => {
    const regExp = /x/;
    Object.defineProperty(regExp, Symbol.iterator, {
      configurable: true,
      value: function* iterator(): Generator<string> {
        yield "a";
        yield "b";
      },
    });
    expect(toSequence(regExp, (item) => String(item))).toEqual(["a", "b"]);
    expect(() => toSequence(/y/, (item) => item)).toThrow(TypeError);
  });

  it("toSequence rejects primitives and malformed iterators", () => {
    for (const value of [1, "x", true, undefined, null, Symbol("s")]) {
      expect(() => toSequence(value, (item) => item)).toThrow(TypeError);
    }
    expect(() =>
      toSequence(
        {
          [Symbol.iterator]() {
            return 1;
          },
        },
        (item) => item,
      ),
    ).toThrow(TypeError);
    expect(() => toSequence({ [Symbol.iterator]: () => ({}) }, (item) => item)).toThrow(TypeError);
    expect(() =>
      toSequence(
        {
          [Symbol.iterator]: () => ({
            next: () => 1,
          }),
        },
        (item) => item,
      ),
    ).toThrow(TypeError);
  });

  it("toSequence ignores the value of a done step", () => {
    const iterable = {
      [Symbol.iterator]() {
        let done = false;
        return {
          next() {
            if (done) {
              return {
                done: true,
                get value(): never {
                  throw new Error("value read after done");
                },
              };
            }
            done = true;
            return { done: false, value: 1 };
          },
        };
      },
    };
    expect(toSequence(iterable, (item) => Number(item))).toEqual([1]);
  });
});

describe("BufferSource validation", () => {
  it("enforces shared, resizable, and growable buffers", () => {
    const fixed = new ArrayBuffer(16);
    const view = new Uint8Array(fixed);
    expect(validateBufferSource(fixed)).toBe(fixed);
    expect(validateBufferSource(view)).toBe(view);

    const shared = new SharedArrayBuffer(16);
    expect(() => validateBufferSource(shared)).toThrow(TypeError);
    expect(validateBufferSource(shared, { allowShared: true })).toBe(shared);

    const resizable = createResizableArrayBuffer(16, 1024);
    expect(() => validateBufferSource(resizable, { allowShared: true })).toThrow(TypeError);
    expect(validateBufferSource(resizable, { allowResizable: true })).toBe(resizable);

    const growable = createGrowableSharedArrayBuffer(16, 1024);
    expect(() => validateBufferSource(growable, { allowShared: true })).toThrow(TypeError);
    expect(validateBufferSource(growable, { allowShared: true, allowResizable: true })).toBe(
      growable,
    );

    expect(() => validateBufferSource("nope")).toThrow(TypeError);
    expect(() => validateBufferSource(null)).toThrow(TypeError);
    expect(() => validateBufferSource({})).toThrow(TypeError);
  });

  it("reads the real resizable and growable slots", () => {
    expect(isResizableOrGrowableBuffer(new ArrayBuffer(8))).toBe(false);
    expect(isResizableOrGrowableBuffer(new SharedArrayBuffer(8))).toBe(false);
    expect(isResizableOrGrowableBuffer(createResizableArrayBuffer(8, 64))).toBe(true);
    expect(isResizableOrGrowableBuffer(createGrowableSharedArrayBuffer(8, 64))).toBe(true);
    expect(isResizableOrGrowableBuffer(null)).toBe(false);
    expect(isResizableOrGrowableBuffer({})).toBe(false);

    const fixed = new ArrayBuffer(8);
    Object.defineProperty(fixed, "resizable", { value: true, configurable: true });
    expect(isResizableOrGrowableBuffer(fixed)).toBe(false);
  });
});

describe("class strings", () => {
  it("defineClassString tracks mutation and deletion", () => {
    const prototype: Record<PropertyKey, unknown> = {};
    const instance = Object.create(prototype);
    defineClassString(prototype, "Blob");
    expectClassString(prototype, "Blob");
    expect(Object.prototype.toString.call(instance)).toBe("[object Blob]");

    Object.defineProperty(prototype, Symbol.toStringTag, { value: "NotABlob" });
    expect(Object.prototype.toString.call(prototype)).toBe("[object NotABlob]");
    expect(Object.prototype.toString.call(instance)).toBe("[object NotABlob]");

    Object.defineProperty(instance, Symbol.toStringTag, { value: "NotABlob" });
    expect(Object.prototype.toString.call(instance)).toBe("[object NotABlob]");

    delete prototype[Symbol.toStringTag];
    expect(Object.prototype.toString.call(prototype)).toBe("[object Object]");
    expect(Object.prototype.toString.call(instance)).toBe("[object NotABlob]");
  });

  it("a null-prototype instance falls back to [object Object]", () => {
    const prototype: Record<PropertyKey, unknown> = {};
    const instance = Object.create(prototype);
    defineClassString(prototype, "Blob");
    Object.setPrototypeOf(instance, null);
    expect(Object.prototype.toString.call(instance)).toBe("[object Object]");
  });

  it("installWebIdlBindingPatches tags Blob, URLSearchParams iterators, and WindowProperties", () => {
    const namedPropertiesObject: Record<PropertyKey, unknown> = {};
    installWebIdlBindingPatches(globalScope(), {
      namedPropertiesObject,
      patchDOMException: false,
      patchAllowResizable: false,
    });
    expectClassString(Blob.prototype, "Blob");
    expect(Object.prototype.toString.call(new Blob())).toBe("[object Blob]");
    expect(Object.prototype.hasOwnProperty.call(new Blob(), Symbol.toStringTag)).toBe(false);

    const iteratorPrototype = Object.getPrototypeOf(new URLSearchParams().entries());
    expectClassString(iteratorPrototype, "URLSearchParams Iterator");
    expect(Object.prototype.toString.call(new URLSearchParams().keys())).toBe(
      "[object URLSearchParams Iterator]",
    );
    expectClassString(namedPropertiesObject, "WindowProperties");
  });

  it("defineClassString leaves non-configurable tags alone", () => {
    const prototype: Record<PropertyKey, unknown> = {};
    Object.defineProperty(prototype, Symbol.toStringTag, {
      value: "Fixed",
      writable: false,
      enumerable: false,
      configurable: false,
    });
    defineClassString(prototype, "Blob");
    expect(Object.getOwnPropertyDescriptor(prototype, Symbol.toStringTag)?.value).toBe("Fixed");
  });
});

describe("@@unscopables", () => {
  it("defineUnscopables builds a null-prototype object", () => {
    const prototype: Record<PropertyKey, unknown> = {};
    defineUnscopables(prototype, ELEMENT_UNSCOPABLES);
    const unscopables = asRecord(prototype[Symbol.unscopables]);
    expect(Object.getPrototypeOf(unscopables)).toBeNull();
    for (const name of ELEMENT_UNSCOPABLES) expect(unscopables[name]).toBe(true);
    const descriptor = Object.getOwnPropertyDescriptor(prototype, Symbol.unscopables);
    expect(descriptor?.writable).toBe(false);
    expect(descriptor?.enumerable).toBe(false);
    expect(descriptor?.configurable).toBe(true);
    expect(ELEMENT_UNSCOPABLES).toEqual([
      "before",
      "after",
      "replaceWith",
      "remove",
      "prepend",
      "append",
      "replaceChildren",
    ]);
    expect(CHILD_NODE_UNSCOPABLES).toEqual(["before", "after", "replaceWith", "remove"]);
    expect(PARENT_NODE_UNSCOPABLES).toEqual(["prepend", "append", "replaceChildren"]);
  });

  it("installWebIdlBindingPatches covers the ChildNode and ParentNode mixins", () => {
    class FakeElement {}
    class FakeCharacterData {}
    class FakeDocumentType {}
    class FakeDocument {}
    class FakeDocumentFragment {}
    const interfaces: Record<string, unknown> = {
      Element: FakeElement,
      CharacterData: FakeCharacterData,
      DocumentType: FakeDocumentType,
      Document: FakeDocument,
      DocumentFragment: FakeDocumentFragment,
    };
    installWebIdlBindingPatches(globalScope(), {
      interfaces,
      patchDOMException: false,
      patchAllowResizable: false,
    });
    expect(asRecord(FakeElement.prototype)[Symbol.unscopables]).toBeDefined();
    expect(asRecord(FakeElement.prototype)[Symbol.unscopables]).not.toBe(
      asRecord(FakeCharacterData.prototype)[Symbol.unscopables],
    );
    expect(asRecord(asRecord(FakeElement.prototype)[Symbol.unscopables]).before).toBe(true);
    expect(asRecord(asRecord(FakeCharacterData.prototype)[Symbol.unscopables]).remove).toBe(true);
    expect(asRecord(asRecord(FakeDocumentType.prototype)[Symbol.unscopables]).replaceWith).toBe(
      true,
    );
    expect(asRecord(asRecord(FakeDocument.prototype)[Symbol.unscopables]).append).toBe(true);
    expect(
      asRecord(asRecord(FakeDocumentFragment.prototype)[Symbol.unscopables]).replaceChildren,
    ).toBe(true);
  });
});

describe("legacy callback interface", () => {
  it("matches the legacy callback interface object contract", () => {
    const NodeFilter = createLegacyCallbackInterface("NodeFilter", {
      FILTER_ACCEPT: 1,
      SHOW_ALL: 0xffffffff,
    });
    expect(typeof NodeFilter).toBe("function");
    expect(Object.getPrototypeOf(NodeFilter)).toBe(Function.prototype);
    expect(Object.prototype.hasOwnProperty.call(NodeFilter, "prototype")).toBe(false);
    expect(() => Reflect.apply(NodeFilter, undefined, [])).toThrow(TypeError);
    expect(() => Reflect.construct(NodeFilter, [])).toThrow(TypeError);
    expect(NodeFilter.name).toBe("NodeFilter");
    expect(NodeFilter.length).toBe(0);

    const nameDescriptor = Object.getOwnPropertyDescriptor(NodeFilter, "name");
    expect(nameDescriptor?.value).toBe("NodeFilter");
    expect(nameDescriptor?.writable).toBe(false);
    expect(nameDescriptor?.enumerable).toBe(false);
    expect(nameDescriptor?.configurable).toBe(true);

    const lengthDescriptor = Object.getOwnPropertyDescriptor(NodeFilter, "length");
    expect(lengthDescriptor?.value).toBe(0);
    expect(lengthDescriptor?.writable).toBe(false);
    expect(lengthDescriptor?.enumerable).toBe(false);
    expect(lengthDescriptor?.configurable).toBe(true);

    expect(Reflect.get(NodeFilter, "FILTER_ACCEPT")).toBe(1);
    const constantDescriptor = Object.getOwnPropertyDescriptor(NodeFilter, "FILTER_ACCEPT");
    expect(constantDescriptor?.writable).toBe(false);
    expect(constantDescriptor?.enumerable).toBe(true);
    expect(constantDescriptor?.configurable).toBe(false);

    const ordinaryHasInstance = Function.prototype[Symbol.hasInstance];
    expect(Reflect.apply(ordinaryHasInstance, NodeFilter, [5])).toBe(false);
    expect(() => Reflect.apply(ordinaryHasInstance, NodeFilter, [{}])).toThrow(TypeError);
    expect(() => Reflect.apply(ordinaryHasInstance, NodeFilter, [function () {}])).toThrow(
      TypeError,
    );
  });

  it("installWebIdlBindingPatches replaces a plain NodeFilter object", () => {
    const scope: Record<string, unknown> = {
      NodeFilter: Object.freeze({ FILTER_ACCEPT: 1, FILTER_REJECT: 2 }),
    };
    installWebIdlBindingPatches(scope, {
      patchDOMException: false,
      patchAllowResizable: false,
    });
    expect(typeof scope.NodeFilter).toBe("function");
    const descriptor = Object.getOwnPropertyDescriptor(scope, "NodeFilter");
    expect(descriptor?.writable).toBe(true);
    expect(descriptor?.enumerable).toBe(false);
    expect(descriptor?.configurable).toBe(true);
    expect(Reflect.get(asFunction(scope.NodeFilter), "FILTER_ACCEPT")).toBe(1);
    expect(Reflect.get(asFunction(scope.NodeFilter), "FILTER_REJECT")).toBe(2);
  });

  it("installWebIdlBindingPatches keeps an existing NodeFilter function", () => {
    const existing = createLegacyCallbackInterface("NodeFilter", { FILTER_ACCEPT: 1 });
    const scope: Record<string, unknown> = { NodeFilter: existing };
    installWebIdlBindingPatches(scope, {
      patchDOMException: false,
      patchAllowResizable: false,
    });
    expect(scope.NodeFilter).toBe(existing);
  });
});

describe("[PutForwards]", () => {
  interface PutForwardsFixture {
    readonly prototype: Record<PropertyKey, unknown>;
    readonly target: Record<string, unknown>;
  }

  function createFixture(): PutForwardsFixture {
    const target: Record<string, unknown> = { cssText: "" };
    const prototype: Record<PropertyKey, unknown> = {};
    Object.defineProperty(prototype, "style", {
      configurable: true,
      enumerable: true,
      get() {
        return target;
      },
    });
    definePutForwardsSetter(prototype, "style", "cssText");
    return { prototype, target };
  }

  function createInstance(fixture: PutForwardsFixture): Record<PropertyKey, unknown> {
    return Object.create(fixture.prototype);
  }

  it("calls an overridden getter on the instance", () => {
    const fixture = createFixture();
    const instance = createInstance(fixture);
    let getterCalled = false;
    Object.defineProperty(instance, "style", {
      configurable: true,
      get() {
        getterCalled = true;
        return fixture.target;
      },
      set: Object.getOwnPropertyDescriptor(fixture.prototype, "style")?.set,
    });
    instance.style = "color: green";
    expect(getterCalled).toBe(true);
    expect(fixture.target.cssText).toBe("color: green");
  });

  it("calls an overridden setter on the target", () => {
    const fixture = createFixture();
    const instance = createInstance(fixture);
    let setterCalled = false;
    let received: unknown;
    Object.defineProperty(fixture.target, "cssText", {
      configurable: true,
      get() {
        return "";
      },
      set(value: unknown) {
        setterCalled = true;
        received = value;
      },
    });
    instance.style = "color: green";
    expect(setterCalled).toBe(true);
    expect(received).toBe("color: green");
  });

  it("updates a fake target and leaves the original intact", () => {
    const fixture = createFixture();
    const instance = createInstance(fixture);
    const fakeTarget: Record<string, unknown> = { cssText: "original" };
    Object.defineProperty(instance, "style", {
      configurable: true,
      get() {
        return fakeTarget;
      },
      set: Object.getOwnPropertyDescriptor(fixture.prototype, "style")?.set,
    });
    instance.style = "color: green";
    expect(fixture.target.cssText).toBe("");
    expect(fakeTarget.cssText).toBe("color: green");
  });

  it("propagates getter and setter exceptions", () => {
    const fixture = createFixture();
    const instance = createInstance(fixture);
    Object.defineProperty(instance, "style", {
      configurable: true,
      get(): never {
        throw new SyntaxError("getter");
      },
      set: Object.getOwnPropertyDescriptor(fixture.prototype, "style")?.set,
    });
    expect(() => {
      instance.style = "color: green";
    }).toThrow(SyntaxError);

    const second = createFixture();
    const secondInstance = createInstance(second);
    Object.defineProperty(second.target, "cssText", {
      configurable: true,
      get() {
        return "";
      },
      set(): never {
        throw new SyntaxError("setter");
      },
    });
    expect(() => {
      secondInstance.style = "color: green";
    }).toThrow(SyntaxError);
  });

  it("throws TypeError when the getter returns a non-object", () => {
    const fixture = createFixture();
    const instance = createInstance(fixture);
    Object.defineProperty(instance, "style", {
      configurable: true,
      get() {
        return null;
      },
      set: Object.getOwnPropertyDescriptor(fixture.prototype, "style")?.set,
    });
    expect(() => {
      instance.style = "color: green";
    }).toThrow(TypeError);
  });

  it("does not throw when the target property is non-writable", () => {
    const target: Record<string, unknown> = {};
    Object.defineProperty(target, "cssText", { value: null, writable: false });
    const prototype: Record<PropertyKey, unknown> = {};
    Object.defineProperty(prototype, "style", {
      configurable: true,
      get() {
        return target;
      },
    });
    definePutForwardsSetter(prototype, "style", "cssText");
    const instance = Object.create(prototype);
    expect(() => {
      instance.style = "color: green";
    }).not.toThrow();
    expect(target.cssText).toBeNull();
  });

  it("installWebIdlBindingPatches wires style and relList only when a getter exists", () => {
    class FakeHTMLElement {}
    const style: Record<string, unknown> = { cssText: "" };
    Object.defineProperty(FakeHTMLElement.prototype, "style", {
      configurable: true,
      enumerable: true,
      get() {
        return style;
      },
    });
    class FakeAnchorElement {}
    const relList: Record<string, unknown> = { value: "" };
    Object.defineProperty(FakeAnchorElement.prototype, "relList", {
      configurable: true,
      enumerable: true,
      get() {
        return relList;
      },
    });
    class FakeDiv {}
    const interfaces: Record<string, unknown> = {
      HTMLElement: FakeHTMLElement,
      HTMLAnchorElement: FakeAnchorElement,
      HTMLDivElement: FakeDiv,
    };
    installWebIdlBindingPatches(globalScope(), {
      interfaces,
      patchDOMException: false,
      patchAllowResizable: false,
    });
    const element = Object.create(FakeHTMLElement.prototype);
    element.style = "color: red";
    expect(style.cssText).toBe("color: red");
    const anchor = Object.create(FakeAnchorElement.prototype);
    anchor.relList = "noreferrer";
    expect(relList.value).toBe("noreferrer");
    expect(Object.getOwnPropertyDescriptor(FakeDiv.prototype, "style")).toBeUndefined();
  });
});

describe("replaceable accessors", () => {
  it("replaces the prototype accessor on assignment", () => {
    const target: Record<string, unknown> = {};
    defineReplaceableAccessor(target, "value", () => 1);
    expect(target.value).toBe(1);
    target.value = 2;
    expect(target.value).toBe(2);
    const descriptor = Object.getOwnPropertyDescriptor(target, "value");
    expect(descriptor?.value).toBe(2);
    expect(descriptor?.writable).toBe(true);
    expect(descriptor?.enumerable).toBe(true);
    expect(descriptor?.configurable).toBe(true);
  });

  it("falls back to the target when called without a receiver", () => {
    const target: Record<string, unknown> = {};
    defineReplaceableAccessor(target, "value", () => 1);
    const setter = ownSetter(target, "value");
    Reflect.apply(setter, undefined, [undefined]);
    expect(Object.prototype.hasOwnProperty.call(target, "value")).toBe(true);
    expect(target.value).toBeUndefined();
    Reflect.apply(setter, null, [5]);
    expect(target.value).toBe(5);
  });
});

describe("illegal constructors", () => {
  it("throws for calls and constructions and links to the parent", () => {
    class Parent {}
    const Constructor = createIllegalConstructor("IllegalThing", Parent);
    expect(() => Reflect.apply(Constructor, undefined, [])).toThrow(TypeError);
    expect(() => Reflect.construct(Constructor, [])).toThrow(TypeError);
    expect(Constructor.name).toBe("IllegalThing");
    expect(Constructor.length).toBe(0);
    expect(Object.getPrototypeOf(Constructor)).toBe(Parent);
    const prototypeDescriptor = Object.getOwnPropertyDescriptor(Constructor, "prototype");
    expect(prototypeDescriptor?.writable).toBe(false);
    expect(prototypeDescriptor?.enumerable).toBe(false);
    expect(prototypeDescriptor?.configurable).toBe(false);
    const prototype = asRecord(Reflect.get(Constructor, "prototype"));
    expect(Object.getPrototypeOf(prototype)).toBe(Parent.prototype);
    expect(Reflect.get(prototype, Symbol.toStringTag)).toBe("IllegalThing");
  });
});

function describeDOMExceptionConformance(
  label: string,
  createScope: () => Record<string, unknown>,
): void {
  describe(label, () => {
    let scope: Record<string, unknown>;
    let DOMExceptionCtor: TestDOMExceptionConstructor;

    beforeAll(() => {
      scope = createScope();
      patchDOMException(scope);
      DOMExceptionCtor = asDOMExceptionConstructor(scope.DOMException);
    });

    it("installs all 25 constants on the constructor and prototype", () => {
      expect(Object.keys(DOM_EXCEPTION_CONSTANTS)).toHaveLength(25);
      for (const [name, value] of Object.entries(DOM_EXCEPTION_CONSTANTS)) {
        expectConstant(DOMExceptionCtor, name, value);
        expectConstant(DOMExceptionCtor.prototype, name, value);
      }
    });

    it("has the WebIDL global, prototype, and constructor descriptors", () => {
      const globalDescriptor = Object.getOwnPropertyDescriptor(scope, "DOMException");
      expect(globalDescriptor?.writable).toBe(true);
      expect(globalDescriptor?.enumerable).toBe(false);
      expect(globalDescriptor?.configurable).toBe(true);

      const prototypeDescriptor = Object.getOwnPropertyDescriptor(DOMExceptionCtor, "prototype");
      expect(prototypeDescriptor?.writable).toBe(false);
      expect(prototypeDescriptor?.enumerable).toBe(false);
      expect(prototypeDescriptor?.configurable).toBe(false);

      const constructorDescriptor = Object.getOwnPropertyDescriptor(
        DOMExceptionCtor.prototype,
        "constructor",
      );
      expect(constructorDescriptor?.value).toBe(DOMExceptionCtor);
      expect(constructorDescriptor?.writable).toBe(true);
      expect(constructorDescriptor?.enumerable).toBe(false);
      expect(constructorDescriptor?.configurable).toBe(true);

      expect(Object.getPrototypeOf(DOMExceptionCtor.prototype)).toBe(Error.prototype);
      expect(Object.getPrototypeOf(DOMExceptionCtor)).toBe(Function.prototype);
    });

    it("converts constructor arguments like WebIDL", () => {
      const empty = new DOMExceptionCtor();
      expect(empty.name).toBe("Error");
      expect(empty.message).toBe("");
      expect(empty.code).toBe(0);
      expect(new DOMExceptionCtor(null).message).toBe("null");
      expect(new DOMExceptionCtor(undefined).message).toBe("");
      expect(new DOMExceptionCtor("bar", undefined).name).toBe("Error");
      const notSupported = new DOMExceptionCtor("bar", "NotSupportedError");
      expect(notSupported.name).toBe("NotSupportedError");
      expect(notSupported.message).toBe("bar");
      expect(notSupported.code).toBe(DOM_EXCEPTION_CONSTANTS.NOT_SUPPORTED_ERR);
    });

    it("keeps name, message, code, and stack inherited", () => {
      const instance = new DOMExceptionCtor("message", "SyntaxError");
      for (const key of ["name", "message", "code", "stack", "toString"]) {
        expect(Object.prototype.hasOwnProperty.call(instance, key)).toBe(false);
      }
    });

    it("brand-checks the name, message, and code getters", () => {
      for (const key of ["name", "message", "code"]) {
        const getter = ownGetter(DOMExceptionCtor.prototype, key);
        expect(() => Reflect.apply(getter, {}, [])).toThrow(TypeError);
      }
    });

    it("derives code from the internal name, not a shadowed property", () => {
      const instance = new DOMExceptionCtor("message", "InvalidCharacterError");
      expect(instance.code).toBe(5);
      Object.defineProperty(instance, "name", { value: "WrongDocumentError" });
      expect(instance.code).toBe(5);
    });

    it("maps only the 22 active legacy names", () => {
      expect(Object.keys(DOM_EXCEPTION_LEGACY_CODES)).toHaveLength(22);
      for (const [name, code] of Object.entries(DOM_EXCEPTION_LEGACY_CODES)) {
        const instance = new DOMExceptionCtor("msg", name);
        expect(instance.name).toBe(name);
        expect(instance.message).toBe("msg");
        expect(instance.code).toBe(code);
      }
      for (const name of [
        "DOMStringSizeError",
        "NoDataAllowedError",
        "ValidationError",
        "EncodingError",
        "NotAllowedError",
      ]) {
        expect(new DOMExceptionCtor("msg", name).code).toBe(0);
      }
    });

    it("rejects calls without new", () => {
      const constructor = asFunction(scope.DOMException);
      expect(() => Reflect.apply(constructor, undefined, [])).toThrow(TypeError);
    });

    it("inherits toString from Error.prototype", () => {
      expect(Object.prototype.hasOwnProperty.call(DOMExceptionCtor.prototype, "toString")).toBe(
        false,
      );
      const instance = new DOMExceptionCtor("message", "name");
      expect(instance.toString()).toBe("name: message");
      Object.defineProperty(instance, "name", { value: "new name" });
      Object.defineProperty(instance, "message", { value: "new message" });
      expect(instance.toString()).toBe("new name: new message");
      expect(() => Reflect.apply(instance.toString, DOMExceptionCtor.prototype, [])).toThrow(
        TypeError,
      );
    });

    it("has a DOMException class string", () => {
      expectClassString(DOMExceptionCtor.prototype, "DOMException");
      expect(Object.prototype.toString.call(new DOMExceptionCtor())).toBe("[object DOMException]");
    });

    it("is an Error instance", () => {
      expect(typeof errorConstructor.isError).toBe("function");
      expect(errorConstructor.isError?.(new DOMExceptionCtor())).toBe(true);
    });

    it("exposes stack through an Error.prototype accessor", () => {
      const instance = new DOMExceptionCtor("message", "SyntaxError");
      expect(typeof instance.stack).toBe("string");
      expect(Object.prototype.hasOwnProperty.call(instance, "stack")).toBe(false);
      expect(Object.prototype.hasOwnProperty.call(DOMExceptionCtor.prototype, "stack")).toBe(false);

      const descriptor = Object.getOwnPropertyDescriptor(Error.prototype, "stack");
      expect(typeof descriptor?.get).toBe("function");
      expect(typeof descriptor?.set).toBe("function");
      expect(descriptor?.enumerable).toBe(false);
      expect(descriptor?.configurable).toBe(true);

      const getter = ownGetter(Error.prototype, "stack");
      expect(Reflect.apply(getter, instance, [])).toBe(instance.stack);

      const setter = ownSetter(Error.prototype, "stack");
      Reflect.apply(setter, instance, ["custom stack"]);
      expect(Object.prototype.hasOwnProperty.call(instance, "stack")).toBe(true);
      expect(instance.stack).toBe("custom stack");
      const own = Object.getOwnPropertyDescriptor(instance, "stack");
      expect(own?.value).toBe("custom stack");
      expect(own?.writable).toBe(true);
      expect(own?.enumerable).toBe(true);
      expect(own?.configurable).toBe(true);

      const before = Object.getOwnPropertyDescriptor(Error.prototype, "stack");
      Reflect.apply(setter, Error.prototype, ["custom stack"]);
      const after = Object.getOwnPropertyDescriptor(Error.prototype, "stack");
      expect(typeof after?.get).toBe("function");
      expect(after?.get).toBe(before?.get);
    });

    it("leaves normal errors untouched", () => {
      const error = new TypeError("x");
      expect(typeof error.stack).toBe("string");
      expect(error.toString()).toBe("TypeError: x");
      expect(Object.prototype.hasOwnProperty.call(error, "stack")).toBe(true);
    });
  });
}

describeDOMExceptionConformance("DOMException conformance (broken host)", () => ({
  DOMException: createBrokenDOMException(),
}));
describeDOMExceptionConformance("DOMException conformance (runtime host)", () => globalScope());

describe("allow-resizable API guards", () => {
  let originalResponse: unknown;
  let originalResponseDescriptor: PropertyDescriptor | undefined;
  let originalEncodeInto: PropertyDescriptor | undefined;
  let responsePrototype: object;
  let originalConstructor: PropertyDescriptor | undefined;

  beforeAll(() => {
    const scope = globalScope();
    originalResponse = scope.Response;
    originalResponseDescriptor = Object.getOwnPropertyDescriptor(scope, "Response");
    originalEncodeInto = Object.getOwnPropertyDescriptor(TextEncoder.prototype, "encodeInto");
    responsePrototype = asObject(Reflect.get(asFunction(originalResponse), "prototype"));
    originalConstructor = Object.getOwnPropertyDescriptor(responsePrototype, "constructor");
    patchAllowResizableApis(scope);
  });

  afterAll(() => {
    if (originalResponseDescriptor) {
      Object.defineProperty(globalScope(), "Response", originalResponseDescriptor);
    } else {
      Reflect.set(globalScope(), "Response", originalResponse);
    }
    if (originalEncodeInto) {
      Object.defineProperty(TextEncoder.prototype, "encodeInto", originalEncodeInto);
    }
    if (originalConstructor) {
      Object.defineProperty(responsePrototype, "constructor", originalConstructor);
    }
  });

  it("rejects resizable ArrayBuffer bodies", () => {
    expect(() => new Response(new Uint8Array(new ArrayBuffer(16)))).not.toThrow();
    const resizable = createResizableArrayBuffer(16, 1024);
    expect(() => new Response(new Uint8Array(resizable))).toThrow(TypeError);
    expect(() => new Response(resizable)).toThrow(TypeError);
  });

  it("keeps non-buffer bodies working", () => {
    expect(() => new Response("hello")).not.toThrow();
    expect(() => new Response(null)).not.toThrow();
    expect(() => new Response(undefined)).not.toThrow();
    expect(() => new Response()).not.toThrow();
    expect(() => new Response(new Blob(["x"]))).not.toThrow();
    expect(() => new Response(new URLSearchParams({ a: "b" }))).not.toThrow();
  });

  it("rejects resizable and growable encodeInto destinations", () => {
    const encoder = new TextEncoder();
    expect(() => encoder.encodeInto("foobar", new Uint8Array(new ArrayBuffer(16)))).not.toThrow();
    expect(() =>
      encoder.encodeInto("foobar", new Uint8Array(new SharedArrayBuffer(16))),
    ).not.toThrow();
    expect(() =>
      encoder.encodeInto("foobar", new Uint8Array(createGrowableSharedArrayBuffer(16, 1024))),
    ).toThrow(TypeError);
    expect(() =>
      encoder.encodeInto("foobar", new Uint8Array(createResizableArrayBuffer(16, 1024))),
    ).toThrow(TypeError);
  });

  it("keeps the encodeInto result shape", () => {
    const encoder = new TextEncoder();
    const destination = new Uint8Array(16);
    const result = encoder.encodeInto("foobar", destination);
    expect(result.read).toBe(6);
    expect(result.written).toBe(6);
  });

  it("preserves Response statics and subclassing", () => {
    expect(typeof Reflect.get(asFunction(globalScope().Response), "json")).toBe("function");
    expect(typeof Reflect.get(asFunction(globalScope().Response), "redirect")).toBe("function");
    expect(typeof Reflect.get(asFunction(globalScope().Response), "error")).toBe("function");
    class CustomResponse extends Response {}
    const custom = new CustomResponse("hello");
    expect(custom instanceof CustomResponse).toBe(true);
    expect(custom instanceof Response).toBe(true);
    expect(custom.bodyUsed).toBe(false);
  });

  it("is idempotent", () => {
    const scope = globalScope();
    const responseBefore = scope.Response;
    const encodeIntoBefore = Object.getOwnPropertyDescriptor(
      TextEncoder.prototype,
      "encodeInto",
    )?.value;
    patchAllowResizableApis(scope);
    patchAllowResizableApis(scope);
    expect(scope.Response).toBe(responseBefore);
    expect(Object.getOwnPropertyDescriptor(TextEncoder.prototype, "encodeInto")?.value).toBe(
      encodeIntoBefore,
    );
  });
});

describe("installWebIdlBindingPatches idempotency", () => {
  it("does not double-wrap Response, encodeInto, or DOMException", () => {
    const scope = globalScope();
    installWebIdlBindingPatches(scope);
    const response = scope.Response;
    const encodeInto = Object.getOwnPropertyDescriptor(TextEncoder.prototype, "encodeInto")?.value;
    const DOMExceptionCtor = scope.DOMException;
    installWebIdlBindingPatches(scope);
    installWebIdlBindingPatches(scope);
    expect(scope.Response).toBe(response);
    expect(Object.getOwnPropertyDescriptor(TextEncoder.prototype, "encodeInto")?.value).toBe(
      encodeInto,
    );
    expect(scope.DOMException).toBe(DOMExceptionCtor);
  });

  it("strips configurable own Symbol.hasInstance when requested", () => {
    class FakeEventTarget {}
    Object.defineProperty(FakeEventTarget, Symbol.hasInstance, {
      value: () => true,
      writable: false,
      enumerable: false,
      configurable: true,
    });
    const interfaces: Record<string, unknown> = { EventTarget: FakeEventTarget };
    installWebIdlBindingPatches(globalScope(), {
      interfaces,
      stripOwnHasInstanceFrom: ["EventTarget"],
      patchDOMException: false,
      patchAllowResizable: false,
    });
    expect(Object.prototype.hasOwnProperty.call(FakeEventTarget, Symbol.hasInstance)).toBe(false);
  });
});
