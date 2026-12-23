// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// View Transitions and the CSS Properties & Values API: setlike types, the transition
// promise lifecycle, CSS.registerProperty validation, and the two CSSOM rules.

import { describe, expect, it } from "vitest";
import type { PropertyRegistry, ViewTransitionHost } from "../src/view-transitions-compat.js";
import {
  CSSPropertyRuleCls,
  CSSViewTransitionRuleCls,
  MAX_REGISTERED_PROPERTIES,
  MAX_VIEW_TRANSITION_TYPES,
  ViewTransitionCls,
  ViewTransitionTypeSetCls,
  createCSSPropertyRule,
  createCSSViewTransitionRule,
  createPropertyRegistry,
  getActiveViewTransition,
  installViewTransitionsCompat,
  parseAtPropertyRule,
  parseSyntaxDefinition,
  parseViewTransitionRule,
  startViewTransitionFor,
  validateInitialValue,
} from "../src/view-transitions-compat.js";

const documentElement: object = {};

const host: ViewTransitionHost = {
  getDocumentElement: () => documentElement,
  scheduleFrame: (callback) => queueMicrotask(callback),
};

const elementHost: ViewTransitionHost = {
  ...host,
  getTransitionRoot: (target) => target,
};

function flush(): Promise<void> {
  return new Promise((resolve) => {
    setTimeout(resolve, 0);
  });
}

function thrownName(run: () => void): string {
  try {
    run();
  } catch (error) {
    return error instanceof Error ? error.name : "non-error";
  }
  return "no-throw";
}

function required<T>(value: T | null): T {
  if (value === null) throw new Error("expected a parsed value");
  return value;
}

describe("ViewTransitionTypeSet", () => {
  it("rejects direct construction", () => {
    expect(() => new ViewTransitionTypeSetCls()).toThrow(TypeError);
  });

  it("behaves as a setlike and preserves insertion order", () => {
    const transition = startViewTransitionFor({}, { types: ["slide", "fade", "slide"] }, host);
    const types = transition.types;
    expect([...types]).toEqual(["slide", "fade"]);
    expect(types.size).toBe(2);
    expect(types.has("slide")).toBe(true);
    expect(types.add("wipe")).toBe(types);
    expect(types.delete("fade")).toBe(true);
    expect(types.delete("fade")).toBe(false);
    expect([...types.keys()]).toEqual(["slide", "wipe"]);
    expect([...types.values()]).toEqual(["slide", "wipe"]);
    expect([...types.entries()]).toEqual([
      ["slide", "slide"],
      ["wipe", "wipe"],
    ]);
    const seen: string[] = [];
    types.forEach((value, key, set) => {
      seen.push(`${value}:${key}:${set === types}`);
    });
    expect(seen).toEqual(["slide:slide:true", "wipe:wipe:true"]);
    types.clear();
    expect(types.size).toBe(0);
  });

  it("throws on a foreign receiver", () => {
    const add = ViewTransitionTypeSetCls.prototype.add;
    expect(() => Reflect.apply(add, {}, ["slide"])).toThrow(TypeError);
    const size = Object.getOwnPropertyDescriptor(ViewTransitionTypeSetCls.prototype, "size")?.get;
    if (size === undefined) throw new Error("expected a size getter");
    expect(() => Reflect.apply(size, {}, [])).toThrow(TypeError);
  });

  it("rejects Symbol values instead of stringifying them", () => {
    const types = startViewTransitionFor({}, undefined, host).types;
    const add = ViewTransitionTypeSetCls.prototype.add;
    const has = ViewTransitionTypeSetCls.prototype.has;
    expect(() => Reflect.apply(add, types, [Symbol("x")])).toThrow(TypeError);
    expect(() => Reflect.apply(has, types, [Symbol("x")])).toThrow(TypeError);
  });

  it("caps the number of types", () => {
    const types = startViewTransitionFor({}, undefined, host).types;
    for (let index = 0; index < MAX_VIEW_TRANSITION_TYPES + 10; index++) {
      types.add(`type-${index}`);
    }
    expect(types.size).toBe(MAX_VIEW_TRANSITION_TYPES);
  });
});

describe("ViewTransition lifecycle", () => {
  it("resolves updateCallbackDone, ready, and finished in order", async () => {
    const order: string[] = [];
    const transition = startViewTransitionFor(
      {},
      () => {
        order.push("update");
      },
      host,
    );
    transition.updateCallbackDone.then(() => order.push("updateCallbackDone"));
    transition.ready.then(() => order.push("ready"));
    await transition.finished;
    expect(order).toEqual(["update", "updateCallbackDone", "ready"]);
    await expect(transition.updateCallbackDone).resolves.toBeUndefined();
  });

  it("accepts a callback function, an options object, and no argument", async () => {
    const callback = startViewTransitionFor({}, () => undefined, host);
    const options = startViewTransitionFor({}, { update: () => undefined, types: ["a"] }, host);
    const empty = startViewTransitionFor({}, undefined, host);
    await callback.finished;
    await options.finished;
    await empty.finished;
    expect(callback.types.size).toBe(0);
    expect(options.types.has("a")).toBe(true);
  });

  it("keeps one types object and resolves transitionRoot", async () => {
    const target: object = {};
    const transition = startViewTransitionFor(target, undefined, host);
    expect(transition.types).toBe(transition.types);
    expect(transition.transitionRoot).toBe(documentElement);
    const element: object = {};
    const elementTransition = startViewTransitionFor(element, undefined, elementHost);
    expect(elementTransition.transitionRoot).toBe(element);
    await transition.finished;
    await elementTransition.finished;
  });

  it("delays ready and finished until an async update resolves", async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const transition = startViewTransitionFor({}, () => gate, host);
    let readyResolved = false;
    void transition.ready.then(() => {
      readyResolved = true;
    });
    await flush();
    expect(readyResolved).toBe(false);
    release();
    await transition.ready;
    await transition.finished;
  });

  it("keeps activeViewTransition live and clears it after finished", async () => {
    const target: object = {};
    const transition = startViewTransitionFor(target, undefined, host);
    expect(getActiveViewTransition(target)).toBe(transition);
    await transition.finished;
    expect(getActiveViewTransition(target)).toBeNull();
  });

  it("delays finished until a waitUntil promise settles", async () => {
    let release: () => void = () => {};
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const transition = startViewTransitionFor({}, undefined, host);
    transition.waitUntil(gate);
    await transition.ready;
    let finished = false;
    void transition.finished.then(() => {
      finished = true;
    });
    await flush();
    expect(finished).toBe(false);
    release();
    await transition.finished;
  });

  it("still finishes when a waitUntil promise rejects", async () => {
    const rejected = Promise.reject(new Error("boom"));
    rejected.catch(() => {});
    const transition = startViewTransitionFor({}, undefined, host);
    transition.waitUntil(rejected);
    await expect(transition.finished).resolves.toBeUndefined();
  });

  it("skipTransition before ready rejects ready but resolves the other promises", async () => {
    const target: object = {};
    const transition = startViewTransitionFor(target, () => undefined, host);
    transition.skipTransition();
    await expect(transition.ready).rejects.toMatchObject({ name: "AbortError" });
    await expect(transition.updateCallbackDone).resolves.toBeUndefined();
    await expect(transition.finished).resolves.toBeUndefined();
    expect(getActiveViewTransition(target)).toBeNull();
  });

  it("starting a second transition skips the first", async () => {
    const target: object = {};
    const first = startViewTransitionFor(target, () => undefined, host);
    const second = startViewTransitionFor(target, () => undefined, host);
    expect(getActiveViewTransition(target)).toBe(second);
    await expect(first.ready).rejects.toMatchObject({ name: "AbortError" });
    await second.finished;
    expect(getActiveViewTransition(target)).toBeNull();
  });

  it("skips a hidden document but still runs update and finishes", async () => {
    const hiddenHost: ViewTransitionHost = { ...host, isDocumentHidden: () => true };
    let updates = 0;
    const transition = startViewTransitionFor(
      {},
      () => {
        updates++;
      },
      hiddenHost,
    );
    await expect(transition.ready).rejects.toMatchObject({ name: "AbortError" });
    await expect(transition.finished).resolves.toBeUndefined();
    expect(updates).toBe(1);
  });

  it("rejects all three promises with a synchronous update throw", async () => {
    const error = new Error("sync");
    const transition = startViewTransitionFor(
      {},
      () => {
        throw error;
      },
      host,
    );
    await expect(transition.updateCallbackDone).rejects.toBe(error);
    await expect(transition.ready).rejects.toBe(error);
    await expect(transition.finished).rejects.toBe(error);
  });

  it("rejects all three promises with a rejected update promise", async () => {
    const error = new Error("async");
    const transition = startViewTransitionFor({}, () => Promise.reject(error), host);
    await expect(transition.updateCallbackDone).rejects.toBe(error);
    await expect(transition.ready).rejects.toBe(error);
    await expect(transition.finished).rejects.toBe(error);
  });

  it("rejects invalid callback options and direct construction", () => {
    expect(() => startViewTransitionFor({}, 123, host)).toThrow(TypeError);
    expect(() => startViewTransitionFor({}, { update: 5 }, host)).toThrow(TypeError);
    expect(() => startViewTransitionFor({}, { types: 5 }, host)).toThrow(TypeError);
    expect(() => new ViewTransitionCls()).toThrow(TypeError);
  });

  it("makes skipTransition idempotent and brand-checked", async () => {
    const transition = startViewTransitionFor({}, undefined, host);
    transition.skipTransition();
    expect(() => transition.skipTransition()).not.toThrow();
    await expect(transition.finished).resolves.toBeUndefined();
    expect(() => ViewTransitionCls.prototype.skipTransition.call({})).toThrow(TypeError);
  });
});

describe("CSS.registerProperty", () => {
  it("applies WebIDL defaults and stringifies names", () => {
    const registry = createPropertyRegistry();
    const definition = registry.register({ name: "--x" });
    expect(definition).toEqual({ name: "--x", syntax: "*", inherits: true, initialValue: null });
    expect(Object.isFrozen(definition)).toBe(true);
    expect(registry.has("--x")).toBe(true);
    expect(registry.get("--x")).toBe(definition);
    expect(registry.size).toBe(1);
    expect([...registry.entries()]).toEqual([["--x", definition]]);
  });

  it("accepts the names and definitions the WPT registration tests use", () => {
    const registry = createPropertyRegistry();
    expect(() =>
      registry.register({ name: "--name2, no need for escapes", inherits: false }),
    ).not.toThrow();
    expect(registry.register({ name: ["--name", 3] }).name).toBe("--name,3");
    expect(registry.register({ name: "--name4" }).inherits).toBe(true);
    const length = registry.register({
      name: "--len",
      syntax: " <length> ",
      inherits: false,
      initialValue: "10px",
    });
    expect(length).toEqual({
      name: "--len",
      syntax: " <length> ",
      inherits: false,
      initialValue: "10px",
    });
    expect(
      registry.register({ name: "--col", syntax: "<color> | none", initialValue: "red" }).name,
    ).toBe("--col");
    expect(
      registry.register({ name: "--list", syntax: "<length>+", initialValue: "1px 2px" }).name,
    ).toBe("--list");
    expect(
      registry.register({ name: "--comma", syntax: "<color>#", initialValue: "red, blue" }).name,
    ).toBe("--comma");
  });

  it("allows omitting initialValue for any syntax", () => {
    const registry = createPropertyRegistry();
    expect(registry.register({ name: "--universal", syntax: "*" }).initialValue).toBeNull();
    expect(registry.register({ name: "--no-init", syntax: "<length>" }).initialValue).toBeNull();
  });

  it("requires a dictionary argument and a name member", () => {
    const registry = createPropertyRegistry();
    const register = Reflect.get(registry, "register");
    expect(() => Reflect.apply(register, registry, [])).toThrow(TypeError);
    expect(() => registry.register(undefined)).toThrow(TypeError);
    expect(() => registry.register(null)).toThrow(TypeError);
    expect(() => registry.register(true)).toThrow(TypeError);
    expect(() => registry.register(2)).toThrow(TypeError);
    expect(() => registry.register("css")).toThrow(TypeError);
    expect(() => registry.register({})).toThrow(TypeError);
  });

  it("rejects names that are not custom properties", () => {
    const registry = createPropertyRegistry();
    expect(thrownName(() => registry.register({ name: "" }))).toBe("SyntaxError");
    expect(thrownName(() => registry.register({ name: "no-dash" }))).toBe("SyntaxError");
    expect(thrownName(() => registry.register({ name: "--" }))).toBe("SyntaxError");
    expect(thrownName(() => registry.register({ name: "\\--name" }))).toBe("SyntaxError");
  });

  it("rejects an already registered name", () => {
    const registry = createPropertyRegistry();
    registry.register({ name: "--dup" });
    expect(thrownName(() => registry.register({ name: "--dup" }))).toBe("InvalidModificationError");
  });

  it("rejects invalid syntax strings", () => {
    const registry = createPropertyRegistry();
    const invalid = ["<unknown>", "<transform-list>+", "initial", ""];
    invalid.forEach((syntax, index) => {
      expect(thrownName(() => registry.register({ name: `--syntax-${index}`, syntax }))).toBe(
        "SyntaxError",
      );
    });
  });

  it("rejects initial values that do not match the syntax", () => {
    const registry = createPropertyRegistry();
    const invalid = [
      { name: "--bad-length-unit", syntax: "<length>", initialValue: "10em" },
      { name: "--bad-color", syntax: "<color>", initialValue: "currentcolor" },
      { name: "--bad-var", syntax: "<length>", initialValue: "var(--a)" },
      { name: "--bad-keyword", syntax: "<length>", initialValue: "inherit" },
      { name: "--bad-color-for-length", syntax: "<length>", initialValue: "red" },
    ];
    for (const definition of invalid) {
      expect(thrownName(() => registry.register(definition))).toBe("SyntaxError");
    }
  });

  it("caps the registry so a page cannot exhaust memory", () => {
    const registry = createPropertyRegistry();
    for (let index = 0; index < MAX_REGISTERED_PROPERTIES; index++) {
      registry.register({ name: `--p${index}` });
    }
    expect(registry.size).toBe(MAX_REGISTERED_PROPERTIES);
    expect(thrownName(() => registry.register({ name: "--overflow" }))).toBe("QuotaExceededError");
    expect(registry.size).toBe(MAX_REGISTERED_PROPERTIES);
  });

  it("uses the supplied DOMException factory", () => {
    const registry = createPropertyRegistry(
      (message, name) => new DOMException(`custom:${message}`, name),
    );
    let message = "";
    try {
      registry.register({ name: "bad" });
    } catch (error) {
      message = error instanceof Error ? error.message : "";
    }
    expect(message.startsWith("custom:")).toBe(true);
  });
});

describe("syntax and initial-value helpers", () => {
  it("parses universal, typed, literal, and custom-ident syntaxes", () => {
    expect(parseSyntaxDefinition(" * ")).toEqual({ kind: "universal", components: [] });
    const parsed = required(parseSyntaxDefinition("<length>+ | <color># | none"));
    expect(parsed.kind).toBe("components");
    expect(parsed.components).toHaveLength(3);
    expect(validateInitialValue(parsed, "1px 2px")).toBe(true);
    expect(validateInitialValue(parsed, "red, blue")).toBe(true);
    expect(validateInitialValue(parsed, "none")).toBe(true);
    expect(validateInitialValue(parsed, "1px, 2px")).toBe(false);
  });

  it("rejects malformed syntax strings", () => {
    for (const syntax of ["", "<", "<length", "<length> +", "*|none", "initial", "foo bar"]) {
      expect(parseSyntaxDefinition(syntax)).toBeNull();
    }
  });
});

describe("CSSPropertyRule", () => {
  it("parses descriptors in any order", () => {
    const parsed = required(
      parseAtPropertyRule(
        "--valid-reverse",
        'initial-value: 0px; inherits: true; syntax: "<length>";',
      ),
    );
    expect(parsed).toEqual({
      name: "--valid-reverse",
      syntax: "<length>",
      inherits: true,
      initialValue: "0px",
    });
  });

  it("defaults omitted descriptors", () => {
    expect(parseAtPropertyRule("--no-descriptors", "")).toEqual({
      name: "--no-descriptors",
      syntax: "*",
      inherits: true,
      initialValue: null,
    });
    expect(parseAtPropertyRule("--inherits-only", "inherits: true;")?.initialValue).toBeNull();
  });

  it("serializes cssText and the rule type", () => {
    const rule = createCSSPropertyRule({
      name: "--valid",
      syntax: "<color> | none",
      inherits: false,
      initialValue: "red",
    });
    expect(rule.type).toBe(0);
    expect(rule.cssText).toBe(
      '@property --valid { syntax: "<color> | none"; inherits: false; initial-value: red; }',
    );
    const noInitial = createCSSPropertyRule({ name: "--none", syntax: "*", inherits: true });
    expect(noInitial.cssText).toBe('@property --none { syntax: "*"; inherits: true; }');
    expect(noInitial.initialValue).toBeNull();
  });

  it("unescapes and re-escapes a tab in the name", () => {
    const parsed = required(parseAtPropertyRule("--tab\\9 tab", 'syntax: "*"; inherits: true;'));
    expect(parsed.name).toBe("--tab\ttab");
    const rule = createCSSPropertyRule(parsed);
    expect(rule.cssText).toBe('@property --tab\\9 tab { syntax: "*"; inherits: true; }');
  });

  it("keeps escaped syntax and initial values", () => {
    const parsed = required(
      parseAtPropertyRule(
        "--escape-syntax",
        'syntax: "I\\\\ dent|none"; inherits: false; initial-value: I\\ dent;',
      ),
    );
    expect(parsed.syntax).toBe("I\\ dent|none");
    expect(parsed.initialValue).toBe("I\\ dent");
    const rule = createCSSPropertyRule(parsed);
    expect(rule.cssText).toBe(
      '@property --escape-syntax { syntax: "I\\\\ dent|none"; inherits: false; initial-value: I\\ dent; }',
    );
  });

  it("rejects invalid preludes and direct construction", () => {
    expect(() => new CSSPropertyRuleCls()).toThrow(TypeError);
    expect(parseAtPropertyRule("foo", "")).toBeNull();
    expect(parseAtPropertyRule("--", "")).toBeNull();
    expect(parseAtPropertyRule("--x extra", "")).toBeNull();
    expect(parseAtPropertyRule("", "")).toBeNull();
  });

  it("brand-checks attribute getters and ignores cssText writes", () => {
    const nameGetter = Object.getOwnPropertyDescriptor(CSSPropertyRuleCls.prototype, "name")?.get;
    const syntaxGetter = Object.getOwnPropertyDescriptor(
      CSSPropertyRuleCls.prototype,
      "syntax",
    )?.get;
    if (nameGetter === undefined) throw new Error("expected a name getter");
    if (syntaxGetter === undefined) throw new Error("expected a syntax getter");
    expect(() => Reflect.apply(nameGetter, {}, [])).toThrow(TypeError);
    expect(() => Reflect.apply(syntaxGetter, {}, [])).toThrow(TypeError);
    const rule = createCSSPropertyRule({ name: "--x", syntax: "*", inherits: true });
    const before = rule.cssText;
    rule.cssText = "nonsense";
    expect(rule.cssText).toBe(before);
  });
});

describe("CSSViewTransitionRule", () => {
  it("parses navigation and types, then round-trips cssText", () => {
    const parsed = required(parseViewTransitionRule("navigation: auto; types: slide fade;"));
    expect(parsed.navigation).toBe("auto");
    expect(parsed.types).toEqual(["slide", "fade"]);
    const rule = createCSSViewTransitionRule(parsed);
    expect(rule.type).toBe(0);
    expect(rule.navigation).toBe("auto");
    expect(rule.types).toEqual(["slide", "fade"]);
    expect(Object.isFrozen(rule.types)).toBe(true);
    expect(rule.cssText).toBe("@view-transition { navigation: auto; types: slide fade; }");
  });

  it("serializes an empty rule and reads the navigation initial value", () => {
    const parsed = required(parseViewTransitionRule(""));
    const rule = createCSSViewTransitionRule(parsed);
    expect(rule.navigation).toBe("none");
    expect(rule.types).toEqual([]);
    expect(rule.cssText).toBe("@view-transition { }");
  });

  it("drops invalid descriptors", () => {
    const parsed = required(parseViewTransitionRule("navigation: sometimes; types: slide none;"));
    expect(parsed.navigation).toBeNull();
    expect(parsed.types).toEqual([]);
  });

  it("brand-checks attributes, rejects construction, and freezes types", () => {
    expect(() => new CSSViewTransitionRuleCls()).toThrow(TypeError);
    const navigationGetter = Object.getOwnPropertyDescriptor(
      CSSViewTransitionRuleCls.prototype,
      "navigation",
    )?.get;
    if (navigationGetter === undefined) throw new Error("expected a navigation getter");
    expect(() => Reflect.apply(navigationGetter, {}, [])).toThrow(TypeError);
    const rule = createCSSViewTransitionRule({ navigation: "auto", types: ["slide"] });
    expect(() => Reflect.apply(Array.prototype.push, rule.types, ["x"])).toThrow(TypeError);
    const before = rule.cssText;
    rule.cssText = "nonsense";
    expect(rule.cssText).toBe(before);
  });
});

describe("installViewTransitionsCompat", () => {
  it("installs the transition surface, registry, and rule parents", async () => {
    const documentPrototype: object = {};
    const detachedPrototype: object = {};
    const elementPrototype: object = {};
    const cssNamespace: { registerProperty?(definition: unknown): void } = {};
    const registry: PropertyRegistry = createPropertyRegistry();
    class FakeCSSRule {}
    installViewTransitionsCompat({
      DocumentPrototype: documentPrototype,
      DetachedDocumentPrototype: detachedPrototype,
      ElementPrototype: elementPrototype,
      CSSRuleConstructor: FakeCSSRule,
      CSSNamespace: cssNamespace,
      propertyRegistry: registry,
      getDocumentElement: () => documentElement,
      scheduleFrame: (callback) => queueMicrotask(callback),
    });
    for (const proto of [documentPrototype, detachedPrototype, elementPrototype]) {
      expect(typeof Reflect.get(proto, "startViewTransition")).toBe("function");
      expect(Object.getOwnPropertyDescriptor(proto, "activeViewTransition")?.get).toBeTypeOf(
        "function",
      );
    }
    const start = Reflect.get(documentPrototype, "startViewTransition");
    expect(() => Reflect.apply(start, {}, [])).toThrow(TypeError);
    const activeGetter = Object.getOwnPropertyDescriptor(
      documentPrototype,
      "activeViewTransition",
    )?.get;
    if (activeGetter === undefined) throw new Error("expected an activeViewTransition getter");
    expect(() => Reflect.apply(activeGetter, {}, [])).toThrow(TypeError);
    const doc: object = Object.create(documentPrototype);
    const transition: unknown = Reflect.apply(start, doc, []);
    expect(transition).toBeInstanceOf(ViewTransitionCls);
    expect(getActiveViewTransition(doc)).toBe(transition);
    const started = getActiveViewTransition(doc);
    if (started === null) throw new Error("expected an active transition");
    await started.finished;
    const register = Reflect.get(cssNamespace, "registerProperty");
    if (register === undefined) throw new Error("expected registerProperty");
    Reflect.apply(register, cssNamespace, [{ name: "--via-css" }]);
    expect(registry.has("--via-css")).toBe(true);
    expect(Object.getPrototypeOf(CSSPropertyRuleCls.prototype)).toBe(FakeCSSRule.prototype);
    expect(Object.getPrototypeOf(CSSViewTransitionRuleCls.prototype)).toBe(FakeCSSRule.prototype);
  });
});
