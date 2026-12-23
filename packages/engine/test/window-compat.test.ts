// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// `@kitesurf/page-script` has no vitest config of its own, so this unit test lives here and
// imports window-compat.ts directly, matching browser-env-idl.test.ts.

import { beforeEach, describe, expect, it } from "vitest";

import {
  installWindowCompat,
  resetWindowCompatState,
  type WindowCompatEnv,
  type WindowCompatHandle,
} from "../../page-script/src/window-compat.ts";

interface TestRealm {
  readonly bus: EventTarget;
  readonly global: Record<PropertyKey, unknown>;
  readonly window: Record<PropertyKey, unknown>;
  readonly env: WindowCompatEnv;
}

const DEFAULT_METHODS = [{ supportedMethods: "https://example.com/pay" }];
const DEFAULT_DETAILS = {
  total: { label: "Total", amount: { currency: "USD", value: "1.00" } },
};

class RealmUrl extends URL {}

function bindBus(bus: EventTarget): Record<PropertyKey, unknown> {
  return {
    addEventListener: bus.addEventListener.bind(bus),
    removeEventListener: bus.removeEventListener.bind(bus),
    dispatchEvent: bus.dispatchEvent.bind(bus),
  };
}

function createRealm(overrides: Partial<WindowCompatEnv> = {}): TestRealm {
  const bus = new EventTarget();
  const globalRecord = bindBus(bus);
  const windowRecord = bindBus(bus);
  const env: WindowCompatEnv = {
    global: globalRecord,
    window: windowRecord,
    EventTarget,
    Event,
    ErrorEvent,
    DOMException,
    isSecureContext: true,
    ...overrides,
  };
  return { bus, global: globalRecord, window: windowRecord, env };
}

function readField(value: unknown, name: PropertyKey): unknown {
  if (typeof value !== "object" || value === null) return undefined;
  return Reflect.get(value, name);
}

function methodOf(target: object, name: PropertyKey): Function {
  const value: unknown = Reflect.get(target, name);
  if (typeof value !== "function") throw new Error(`missing method ${String(name)}`);
  return value;
}

function callMethod(target: object, name: string, args: readonly unknown[] = []): unknown {
  return Reflect.apply(methodOf(target, name), target, args);
}

async function rejection(promise: unknown): Promise<unknown> {
  try {
    await promise;
  } catch (error) {
    return error;
  }
  throw new Error("expected the promise to reject");
}

async function rejectionName(promise: unknown): Promise<unknown> {
  return readField(await rejection(promise), "name");
}

function paymentRequestOf(handle: WindowCompatHandle, methods: unknown, details: unknown): object {
  if (handle.PaymentRequest === null) throw new Error("PaymentRequest was not installed");
  return Reflect.construct(handle.PaymentRequest, [methods, details]);
}

function paymentRequestConstructor(handle: WindowCompatHandle): Function {
  if (handle.PaymentRequest === null) throw new Error("PaymentRequest was not installed");
  return handle.PaymentRequest;
}

beforeEach(() => {
  resetWindowCompatState();
});

describe("window geometry", () => {
  it("exposes screen coordinates on window and global", () => {
    const realm = createRealm({ getScreenPosition: () => ({ x: 12, y: 34 }) });
    installWindowCompat(realm.env);
    for (const target of [realm.window, realm.global]) {
      expect(typeof readField(target, "screenX")).toBe("number");
      expect(readField(target, "screenX")).toBe(12);
      expect(readField(target, "screenLeft")).toBe(12);
      expect(readField(target, "screenY")).toBe(34);
      expect(readField(target, "screenTop")).toBe(34);
    }
  });

  it("reads live screen positions", () => {
    let position = { x: 1, y: 2 };
    const realm = createRealm({ getScreenPosition: () => position });
    installWindowCompat(realm.env);
    expect(readField(realm.window, "screenX")).toBe(1);
    position = { x: 7, y: 8 };
    expect(readField(realm.window, "screenX")).toBe(7);
    expect(readField(realm.window, "screenTop")).toBe(8);
  });

  it("reports outer dimensions from the host callback", () => {
    const realm = createRealm({
      getInnerDims: () => ({ width: 800, height: 600 }),
      getOuterDims: () => ({ width: 1024, height: 768 }),
    });
    installWindowCompat(realm.env);
    expect(readField(realm.window, "outerWidth")).toBe(1024);
    expect(readField(realm.window, "outerHeight")).toBe(768);
    expect(readField(realm.global, "outerWidth")).toBe(1024);
  });

  it("falls back to inner dimensions and never returns NaN or negatives", () => {
    const realm = createRealm({
      getInnerDims: () => ({ width: 640, height: 480 }),
      getOuterDims: () => ({ width: Number.NaN, height: -20 }),
    });
    installWindowCompat(realm.env);
    expect(readField(realm.global, "outerWidth")).toBe(640);
    expect(readField(realm.global, "outerHeight")).toBe(480);
  });

  it("falls back to the target's own inner dimensions", () => {
    const realm = createRealm();
    Reflect.set(realm.window, "innerWidth", 720);
    Reflect.set(realm.window, "innerHeight", 540);
    installWindowCompat(realm.env);
    expect(readField(realm.window, "outerWidth")).toBe(720);
    expect(readField(realm.window, "outerHeight")).toBe(540);
  });

  it("shadows [Replaceable] geometry on assignment", () => {
    const realm = createRealm({ getScreenPosition: () => ({ x: 3, y: 4 }) });
    installWindowCompat(realm.env);
    expect(Reflect.set(realm.window, "screenX", 99)).toBe(true);
    expect(readField(realm.window, "screenX")).toBe(99);
    expect(readField(realm.global, "screenX")).toBe(3);
    const descriptor = Object.getOwnPropertyDescriptor(realm.window, "screenX");
    expect(descriptor?.value).toBe(99);
    expect(descriptor?.writable).toBe(true);
  });
});

describe("confirm and prompt", () => {
  it("return false and null without throwing", () => {
    const realm = createRealm();
    installWindowCompat(realm.env);
    expect(callMethod(realm.window, "confirm")).toBe(false);
    expect(callMethod(realm.window, "confirm", ["ok?"])).toBe(false);
    expect(callMethod(realm.window, "prompt")).toBeNull();
    expect(callMethod(realm.window, "prompt", ["q", "d"])).toBeNull();
    expect(callMethod(realm.global, "confirm", [""])).toBe(false);
  });

  it("carries the WebIDL name and length", () => {
    const realm = createRealm();
    installWindowCompat(realm.env);
    expect(methodOf(realm.window, "confirm").length).toBe(0);
    expect(methodOf(realm.window, "confirm").name).toBe("confirm");
    expect(methodOf(realm.window, "prompt").length).toBe(0);
    expect(methodOf(realm.window, "prompt").name).toBe("prompt");
  });

  it("rejects Symbol arguments with a TypeError", () => {
    const realm = createRealm();
    installWindowCompat(realm.env);
    expect(() => callMethod(realm.window, "confirm", [Symbol("prompt")])).toThrow(TypeError);
    expect(() => callMethod(realm.window, "prompt", ["q", Symbol("default")])).toThrow(TypeError);
  });
});

describe("reportError", () => {
  it("dispatches a synchronous cancelable error event", () => {
    const realm = createRealm();
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => {
      events.push(event);
    });
    installWindowCompat(realm.env);

    callMethod(realm.window, "reportError", [1]);
    expect(events).toHaveLength(1);
    expect(readField(events[0], "message")).not.toBe("");
    expect(readField(events[0], "cancelable")).toBe(true);
    expect(readField(events[0], "error")).toBe(1);

    const error = new TypeError("boom");
    callMethod(realm.window, "reportError", [error]);
    expect(events).toHaveLength(2);
    expect(readField(events[1], "error")).toBe(error);
    expect(readField(events[1], "message")).toContain("boom");
  });

  it("preserves undefined through the host ErrorEvent", () => {
    const realm = createRealm();
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => {
      events.push(event);
    });
    installWindowCompat(realm.env);
    callMethod(realm.window, "reportError", [undefined]);
    expect(readField(events[0], "message")).not.toBe("");
    // The init member is present as undefined, so the ErrorEventInit default does not apply.
    expect(readField(events[0], "error")).toBeUndefined();
  });

  it("preserves undefined through the fallback event path", () => {
    const realm = createRealm({ ErrorEvent: undefined });
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => {
      events.push(event);
    });
    installWindowCompat(realm.env);
    callMethod(realm.window, "reportError", [undefined]);
    expect(readField(events[0], "error")).toBeUndefined();
  });

  it("throws a TypeError without arguments", () => {
    const realm = createRealm();
    installWindowCompat(realm.env);
    expect(() => callMethod(realm.window, "reportError")).toThrow(TypeError);
  });

  it("never invokes getters on the reported value", () => {
    const realm = createRealm();
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => {
      events.push(event);
    });
    installWindowCompat(realm.env);

    let invoked = false;
    const throwable = {
      get name(): string {
        invoked = true;
        throw new Error("name getter");
      },
      get message(): string {
        invoked = true;
        throw new Error("message getter");
      },
      get fileName(): string {
        invoked = true;
        throw new Error("fileName getter");
      },
      get lineNumber(): number {
        invoked = true;
        throw new Error("lineNumber getter");
      },
    };
    callMethod(realm.window, "reportError", [throwable]);
    expect(invoked).toBe(false);
    expect(readField(events[0], "message")).not.toBe("");
  });

  it("reads the location from an error stack", () => {
    const realm = createRealm({ getDocumentUrl: () => "https://example.com/app.js" });
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => {
      events.push(event);
    });
    installWindowCompat(realm.env);
    const error = new Error("boom");
    Object.defineProperty(error, "stack", {
      value: "Error: boom\n    at run (https://example.com/app.js:12:34)",
      configurable: true,
    });
    callMethod(realm.window, "reportError", [error]);
    expect(readField(events[0], "filename")).toBe("https://example.com/app.js");
    expect(readField(events[0], "lineno")).toBe(12);
    expect(readField(events[0], "colno")).toBe(34);
  });

  it("falls back to the document url when no stack frame parses", () => {
    const realm = createRealm({ getDocumentUrl: () => "https://example.com/app.js" });
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => {
      events.push(event);
    });
    installWindowCompat(realm.env);
    callMethod(realm.window, "reportError", [{ code: 500 }]);
    expect(readField(events[0], "filename")).toBe("https://example.com/app.js");
    expect(readField(events[0], "lineno")).toBe(1);
    expect(readField(events[0], "colno")).toBe(1);
  });

  it("caps recursive reporting at the depth limit", () => {
    const realm = createRealm();
    let dispatches = 0;
    realm.bus.addEventListener("error", () => {
      dispatches += 1;
      callMethod(realm.window, "reportError", [new Error("nested")]);
    });
    installWindowCompat(realm.env);
    callMethod(realm.window, "reportError", [new Error("root")]);
    expect(dispatches).toBe(16);
  });
});

describe("find, print and stop", () => {
  it("returns false from find", () => {
    const realm = createRealm();
    installWindowCompat(realm.env);
    expect(callMethod(realm.window, "find", ["hello"])).toBe(false);
    expect(methodOf(realm.window, "find").length).toBe(0);
  });

  it("orders print events around onPrint", () => {
    const order: string[] = [];
    const realm = createRealm({
      onPrint: () => {
        order.push("print");
      },
    });
    realm.bus.addEventListener("beforeprint", () => {
      order.push("beforeprint");
    });
    realm.bus.addEventListener("afterprint", () => {
      order.push("afterprint");
    });
    installWindowCompat(realm.env);
    callMethod(realm.window, "print");
    expect(order).toEqual(["beforeprint", "print", "afterprint"]);
  });

  it("guards re-entrant print and still fires afterprint once", () => {
    let beforeprint = 0;
    let afterprint = 0;
    const realm = createRealm();
    realm.bus.addEventListener("beforeprint", () => {
      beforeprint += 1;
      callMethod(realm.window, "print");
    });
    realm.bus.addEventListener("afterprint", () => {
      afterprint += 1;
    });
    installWindowCompat(realm.env);
    callMethod(realm.window, "print");
    expect(beforeprint).toBe(1);
    expect(afterprint).toBe(1);
  });

  it("calls the previous stop and the host hook", () => {
    const calls: string[] = [];
    const realm = createRealm({ onStop: () => calls.push("onStop") });
    Reflect.set(realm.window, "stop", () => calls.push("previous"));
    installWindowCompat(realm.env);
    callMethod(realm.window, "stop");
    expect(calls).toEqual(["previous", "onStop"]);
  });
});

describe("URL.parse and URL.canParse", () => {
  function installUrlStatics(): { parse: Function; canParse: Function } {
    const realm = createRealm({ URL: RealmUrl });
    installWindowCompat(realm.env);
    return { parse: methodOf(RealmUrl, "parse"), canParse: methodOf(RealmUrl, "canParse") };
  }

  it("matches the WPT parse matrix", () => {
    const { parse } = installUrlStatics();
    const cases: ReadonlyArray<readonly [unknown, unknown, string | null]> = [
      [undefined, undefined, null],
      ["aaa:b", undefined, new URL("aaa:b").href],
      [undefined, "aaa:b", null],
      [undefined, "aaa:/b", "aaa:/undefined"],
      ["https://test:test", undefined, null],
      ["a", "https://b/", "https://b/a"],
    ];
    for (const [url, base, expected] of cases) {
      const result = Reflect.apply(parse, RealmUrl, [url, base]);
      expect(result === null ? null : readField(result, "href"), String(url)).toBe(expected);
    }
  });

  it("matches the WPT canParse matrix", () => {
    const { canParse } = installUrlStatics();
    const cases: ReadonlyArray<readonly [unknown, unknown, boolean]> = [
      [undefined, undefined, false],
      ["aaa:b", undefined, true],
      [undefined, "aaa:b", false],
      [undefined, "https://test:test/", false],
      ["aaa:/b", undefined, true],
      [undefined, "aaa:/b", true],
      ["https://test:test", undefined, false],
      ["a", "https://b/", true],
    ];
    for (const [url, base, expected] of cases) {
      expect(Reflect.apply(canParse, RealmUrl, [url, base]), String(url)).toBe(expected);
    }
  });

  it("returns a new URL object per call", () => {
    const { parse } = installUrlStatics();
    const first = Reflect.apply(parse, RealmUrl, ["https://example/"]);
    const second = Reflect.apply(parse, RealmUrl, ["https://example/"]);
    expect(first).not.toBeNull();
    expect(second).not.toBeNull();
    expect(first).not.toBe(second);
  });

  it("throws without arguments and reports the WebIDL shape", () => {
    const { parse, canParse } = installUrlStatics();
    expect(() => Reflect.apply(parse, RealmUrl, [])).toThrow(TypeError);
    expect(() => Reflect.apply(canParse, RealmUrl, [])).toThrow(TypeError);
    expect(parse.length).toBe(1);
    expect(parse.name).toBe("parse");
    expect(canParse.length).toBe(1);
    expect(canParse.name).toBe("canParse");
  });
});

describe("PaymentRequest", () => {
  it("installs a constructible EventTarget subclass", () => {
    const realm = createRealm();
    const handle = installWindowCompat(realm.env);
    const ctor = paymentRequestConstructor(handle);
    expect(ctor.length).toBe(2);
    const request = paymentRequestOf(handle, DEFAULT_METHODS, DEFAULT_DETAILS);
    expect(request instanceof EventTarget).toBe(true);
    expect(readField(request, Symbol.toStringTag)).toBe("PaymentRequest");
  });

  it("generates unique ids and preserves explicit ids", () => {
    const realm = createRealm();
    const handle = installWindowCompat(realm.env);
    const ids = new Set<string>();
    for (let index = 0; index < 1024; index += 1) {
      const id = readField(paymentRequestOf(handle, DEFAULT_METHODS, DEFAULT_DETAILS), "id");
      expect(typeof id).toBe("string");
      expect(id).toBeTruthy();
      ids.add(String(id));
    }
    expect(ids.size).toBe(1024);
    const explicit = paymentRequestOf(handle, DEFAULT_METHODS, {
      ...DEFAULT_DETAILS,
      id: "test123",
    });
    expect(readField(explicit, "id")).toBe("test123");
  });

  it("reports unsupported payments through promises", async () => {
    const realm = createRealm();
    const handle = installWindowCompat(realm.env);
    const request = paymentRequestOf(handle, DEFAULT_METHODS, DEFAULT_DETAILS);

    const canPay = Reflect.apply(methodOf(request, "canMakePayment"), request, []);
    expect(canPay).toBeInstanceOf(Promise);
    expect(await canPay).toBe(false);

    const show = methodOf(request, "show");
    const firstShow = Reflect.apply(show, request, []);
    expect(firstShow).toBeInstanceOf(Promise);
    expect(await rejectionName(firstShow)).toBe("NotSupportedError");

    const secondShow = Reflect.apply(show, request, []);
    expect(secondShow).not.toBe(firstShow);
    expect(await rejectionName(secondShow)).toBe("InvalidStateError");

    expect(await rejectionName(Reflect.apply(methodOf(request, "abort"), request, []))).toBe(
      "InvalidStateError",
    );
  });

  it("rejects invalid constructor arguments", () => {
    const realm = createRealm();
    const ctor = paymentRequestConstructor(installWindowCompat(realm.env));

    expect(() => Reflect.apply(ctor, undefined, [DEFAULT_METHODS, DEFAULT_DETAILS])).toThrow(
      TypeError,
    );
    expect(() => Reflect.construct(ctor, [[], DEFAULT_DETAILS])).toThrow(TypeError);
    expect(() =>
      Reflect.construct(ctor, [
        DEFAULT_METHODS,
        { total: { label: "Total", amount: { currency: "US", value: "1.00" } } },
      ]),
    ).toThrow(RangeError);
    expect(() =>
      Reflect.construct(ctor, [
        DEFAULT_METHODS,
        { total: { label: "Total", amount: { currency: "USD", value: "-1.00" } } },
      ]),
    ).toThrow(RangeError);
  });

  it("does not expose PaymentRequest outside a secure context", () => {
    const realm = createRealm({ isSecureContext: false });
    const handle = installWindowCompat(realm.env);
    expect(handle.PaymentRequest).toBeNull();
    expect(Reflect.get(realm.global, "PaymentRequest")).toBeUndefined();
    expect(Reflect.get(realm.window, "PaymentRequest")).toBeUndefined();
  });

  it("rejects brand checks on foreign receivers", async () => {
    const realm = createRealm();
    const handle = installWindowCompat(realm.env);
    const request = paymentRequestOf(handle, DEFAULT_METHODS, DEFAULT_DETAILS);
    const rejected = Reflect.apply(methodOf(request, "canMakePayment"), {}, []);
    expect(rejected).toBeInstanceOf(Promise);
    expect(await rejection(rejected)).toBeInstanceOf(TypeError);
  });
});

describe("reset", () => {
  it("resets generated ids and the print guard", () => {
    let beforeprint = 0;
    const realm = createRealm({
      onPrint: () => {
        throw new Error("print failed");
      },
    });
    realm.bus.addEventListener("beforeprint", () => {
      beforeprint += 1;
    });
    const handle = installWindowCompat(realm.env);

    paymentRequestOf(handle, DEFAULT_METHODS, DEFAULT_DETAILS);
    handle.reset();
    const id = readField(paymentRequestOf(handle, DEFAULT_METHODS, DEFAULT_DETAILS), "id");
    expect(String(id).startsWith("ks-pay-1-")).toBe(true);

    expect(() => callMethod(realm.window, "print")).toThrow("print failed");
    expect(() => callMethod(realm.window, "print")).toThrow("print failed");
    expect(beforeprint).toBe(2);
  });

  it("exposes the shared reset hook", () => {
    const realm = createRealm();
    const handle = installWindowCompat(realm.env);
    expect(handle.reset).toBe(resetWindowCompatState);
    handle.reset();
    resetWindowCompatState();
  });
});
