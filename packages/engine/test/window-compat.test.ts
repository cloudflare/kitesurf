// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";

import { installWindowCompat, type WindowCompatEnv } from "../../page-script/src/window-compat.ts";

interface TestRealm {
  readonly bus: EventTarget;
  readonly global: Record<PropertyKey, unknown>;
  readonly window: Record<PropertyKey, unknown>;
  readonly env: WindowCompatEnv;
}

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
    Event,
    ErrorEvent,
    URL: RealmUrl,
    getDocumentUrl: () => "about:blank",
    getInnerDims: () => ({ width: 0, height: 0 }),
    dispatchTrustedEvent: (target, event) =>
      Reflect.apply(Reflect.get(target, "dispatchEvent") as Function, target, [event]),
    ...overrides,
  };
  return { bus, global: globalRecord, window: windowRecord, env };
}

function readField(value: unknown, name: PropertyKey): unknown {
  return typeof value === "object" && value !== null ? Reflect.get(value, name) : undefined;
}

function methodOf(target: object, name: PropertyKey): Function {
  const value: unknown = Reflect.get(target, name);
  if (typeof value !== "function") throw new Error(`missing method ${String(name)}`);
  return value;
}

function callMethod(target: object, name: string, args: readonly unknown[] = []): unknown {
  return Reflect.apply(methodOf(target, name), target, args);
}

describe("window compatibility", () => {
  it("exposes replaceable geometry and clamps dimensions", () => {
    const realm = createRealm({ getInnerDims: () => ({ width: 800, height: 600 }) });
    installWindowCompat(realm.env);
    for (const target of [realm.window, realm.global]) {
      expect(readField(target, "screenX")).toBe(0);
      expect(readField(target, "outerWidth")).toBe(800);
      expect(readField(target, "outerHeight")).toBe(600);
    }
    expect(Reflect.set(realm.window, "screenX", 99)).toBe(true);
    expect(readField(realm.window, "screenX")).toBe(99);
    expect(readField(realm.global, "screenX")).toBe(0);
    const clamped = createRealm({ getInnerDims: () => ({ width: Number.NaN, height: -20 }) });
    installWindowCompat(clamped.env);
    expect(readField(clamped.global, "outerWidth")).toBe(0);
    expect(readField(clamped.global, "outerHeight")).toBe(0);
  });

  it("returns false/null from confirm, prompt and find with WebIDL shape", () => {
    const realm = createRealm();
    installWindowCompat(realm.env);
    expect(callMethod(realm.window, "confirm")).toBe(false);
    expect(callMethod(realm.window, "confirm", ["ok?"])).toBe(false);
    expect(callMethod(realm.window, "prompt")).toBeNull();
    expect(callMethod(realm.window, "prompt", ["q", "d"])).toBeNull();
    expect(callMethod(realm.window, "find", ["hello"])).toBe(false);
    for (const name of ["confirm", "prompt", "find"]) {
      expect(methodOf(realm.window, name).length).toBe(0);
      expect(methodOf(realm.window, name).name).toBe(name);
    }
    expect(() => callMethod(realm.window, "confirm", [Symbol("prompt")])).toThrow(TypeError);
  });

  it("dispatches synchronous cancelable error events and preserves undefined", () => {
    for (const ErrorEventOverride of [ErrorEvent, undefined]) {
      const realm = createRealm({ ErrorEvent: ErrorEventOverride });
      const events: unknown[] = [];
      realm.bus.addEventListener("error", (event) => events.push(event));
      installWindowCompat(realm.env);
      callMethod(realm.window, "reportError", [1]);
      const error = new TypeError("boom");
      callMethod(realm.window, "reportError", [error]);
      callMethod(realm.window, "reportError", [undefined]);
      expect(events).toHaveLength(3);
      expect(readField(events[0], "cancelable")).toBe(true);
      expect(readField(events[0], "error")).toBe(1);
      expect(readField(events[1], "error")).toBe(error);
      expect(String(readField(events[1], "message"))).toContain("boom");
      expect(readField(events[2], "error")).toBeUndefined();
    }
  });

  it("throws without reportError arguments and never invokes getters", () => {
    const realm = createRealm();
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => events.push(event));
    installWindowCompat(realm.env);
    expect(() => callMethod(realm.window, "reportError")).toThrow(TypeError);
    let invoked = false;
    const throwable = {
      get name(): string {
        invoked = true;
        throw new Error("name");
      },
      get message(): string {
        invoked = true;
        throw new Error("message");
      },
    };
    callMethod(realm.window, "reportError", [throwable]);
    expect(invoked).toBe(false);
    expect(readField(events[0], "message")).not.toBe("");
  });

  it("reads stack location, falls back to document url and caps depth", () => {
    const realm = createRealm({ getDocumentUrl: () => "https://example.com/app.js" });
    const events: unknown[] = [];
    realm.bus.addEventListener("error", (event) => events.push(event));
    installWindowCompat(realm.env);
    const error = new Error("boom");
    Object.defineProperty(error, "stack", {
      value: "Error: boom\n    at run (https://example.com/app.js:12:34)",
      configurable: true,
    });
    callMethod(realm.window, "reportError", [error]);
    expect(readField(events[0], "filename")).toBe("https://example.com/app.js");
    expect(readField(events[0], "lineno")).toBe(12);
    callMethod(realm.window, "reportError", [{ code: 500 }]);
    expect(readField(events[1], "filename")).toBe("https://example.com/app.js");
    expect(readField(events[1], "lineno")).toBe(1);
    let dispatches = 0;
    const recursive = createRealm();
    recursive.bus.addEventListener("error", () => {
      dispatches += 1;
      callMethod(recursive.window, "reportError", [new Error("nested")]);
    });
    installWindowCompat(recursive.env);
    callMethod(recursive.window, "reportError", [new Error("root")]);
    expect(dispatches).toBe(16);
  });

  it("orders print events, guards re-entrancy and chains stop", () => {
    const order: string[] = [];
    const realm = createRealm();
    realm.bus.addEventListener("beforeprint", () => {
      order.push("beforeprint");
      callMethod(realm.window, "print");
    });
    realm.bus.addEventListener("afterprint", () => order.push("afterprint"));
    const calls: string[] = [];
    Reflect.set(realm.window, "stop", () => calls.push("previous"));
    installWindowCompat(realm.env);
    callMethod(realm.window, "print");
    expect(order).toEqual(["beforeprint", "afterprint"]);
    callMethod(realm.window, "stop");
    expect(calls).toEqual(["previous"]);
  });

  it("installs URL.parse and URL.canParse with WebIDL shape", () => {
    const realm = createRealm();
    installWindowCompat(realm.env);
    const parse = methodOf(RealmUrl, "parse");
    const canParse = methodOf(RealmUrl, "canParse");
    const parseCases: ReadonlyArray<readonly [unknown, unknown, string | null]> = [
      [undefined, undefined, null],
      ["aaa:b", undefined, new URL("aaa:b").href],
      [undefined, "aaa:b", null],
      ["a", "https://b/", "https://b/a"],
    ];
    for (const [url, base, expected] of parseCases) {
      const result = Reflect.apply(parse, RealmUrl, [url, base]);
      expect(result === null ? null : readField(result, "href"), String(url)).toBe(expected);
    }
    const canParseCases: ReadonlyArray<readonly [unknown, unknown, boolean]> = [
      [undefined, undefined, false],
      ["aaa:b", undefined, true],
      [undefined, "aaa:b", false],
      ["aaa:/b", undefined, true],
      ["a", "https://b/", true],
    ];
    for (const [url, base, expected] of canParseCases) {
      expect(Reflect.apply(canParse, RealmUrl, [url, base]), String(url)).toBe(expected);
    }
    expect(() => Reflect.apply(parse, RealmUrl, [])).toThrow(TypeError);
    expect(() => Reflect.apply(canParse, RealmUrl, [])).toThrow(TypeError);
    expect(parse.length).toBe(1);
    expect(parse.name).toBe("parse");
    expect(canParse.length).toBe(1);
    expect(canParse.name).toBe("canParse");
  });
});
