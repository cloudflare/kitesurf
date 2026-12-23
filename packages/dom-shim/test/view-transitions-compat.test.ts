// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The CSS Properties & Values API: CSS.registerProperty checks and the two CSSOM rules.

import { expect, it } from "vitest";
import {
  CSSPropertyRuleCls,
  MAX_REGISTERED_PROPERTIES,
  createCSSPropertyRule,
  createRegisterProperty,
  parseAtPropertyRule,
} from "../src/css-property-registration.js";
import { CSSOM_GLOBALS } from "../src/collections.js";
import {
  CSSViewTransitionRuleCls,
  createCSSViewTransitionRule,
  parseViewTransitionRule,
} from "../src/css-view-transition-rule.js";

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

it("registers valid definitions and validates the dictionary and name", () => {
  const registerProperty = createRegisterProperty();
  expect(() => registerProperty({ name: "--x", inherits: false })).not.toThrow();
  expect(() =>
    registerProperty({ name: "--name2, no need for escapes", inherits: false }),
  ).not.toThrow();
  expect(() => registerProperty({ name: ["--name", 3], inherits: false })).not.toThrow();
  expect(() =>
    registerProperty({
      name: "--len",
      syntax: " <length> ",
      inherits: false,
      initialValue: "10px",
    }),
  ).not.toThrow();
  expect(() =>
    registerProperty({
      name: "--col",
      syntax: "<color> | none",
      inherits: false,
      initialValue: "red",
    }),
  ).not.toThrow();
  expect(() =>
    registerProperty({
      name: "--list",
      syntax: "<length>+",
      inherits: false,
      initialValue: "1px 2px",
    }),
  ).not.toThrow();
  expect(() =>
    registerProperty({
      name: "--comma",
      syntax: "<color>#",
      inherits: false,
      initialValue: "red, blue",
    }),
  ).not.toThrow();
  expect(() =>
    registerProperty({ name: "--universal", syntax: "*", inherits: false }),
  ).not.toThrow();

  const withoutName = { inherits: false };
  const withoutInherits = { name: "--no-inherits" };
  for (const bad of [undefined, null, true, 2, "css", {}, withoutName, withoutInherits]) {
    expect(() => registerProperty(bad)).toThrow(TypeError);
  }
  for (const name of ["", "no-dash", "--", "\\--name"]) {
    expect(thrownName(() => registerProperty({ name, inherits: false }))).toBe("SyntaxError");
  }
});

it("rejects invalid syntax, missing initial values, duplicates and overflow", () => {
  const registerProperty = createRegisterProperty();
  for (const [index, syntax] of ["<unknown>", "<transform-list>+", "initial", ""].entries()) {
    expect(
      thrownName(() => registerProperty({ name: `--syntax-${index}`, syntax, inherits: false })),
    ).toBe("SyntaxError");
  }
  expect(
    thrownName(() => registerProperty({ name: "--no-init", syntax: "<length>", inherits: false })),
  ).toBe("SyntaxError");
  registerProperty({ name: "--dup", inherits: false });
  expect(thrownName(() => registerProperty({ name: "--dup", inherits: false }))).toBe(
    "InvalidModificationError",
  );

  const capped = createRegisterProperty();
  for (let index = 0; index < MAX_REGISTERED_PROPERTIES; index++) {
    capped({ name: `--p${index}`, inherits: false });
  }
  expect(thrownName(() => capped({ name: "--overflow", inherits: false }))).toBe(
    "QuotaExceededError",
  );
});

it("parses, serializes and brand-checks CSSPropertyRule", () => {
  expect(
    required(
      parseAtPropertyRule(
        "--valid-reverse",
        'initial-value: 0px; inherits: true; syntax: "<length>";',
      ),
    ),
  ).toEqual({ name: "--valid-reverse", syntax: "<length>", inherits: true, initialValue: "0px" });
  expect(parseAtPropertyRule("--no-descriptors", "")).toEqual({
    name: "--no-descriptors",
    syntax: "*",
    inherits: true,
    initialValue: null,
  });
  expect(parseAtPropertyRule("--inherits-only", "inherits: true;")?.initialValue).toBeNull();

  const tab = required(parseAtPropertyRule("--tab\\9 tab", 'syntax: "*"; inherits: true;'));
  expect(tab.name).toBe("--tab\ttab");
  expect(createCSSPropertyRule(tab).cssText).toBe(
    '@property --tab\\9 tab { syntax: "*"; inherits: true; }',
  );

  const escaped = required(
    parseAtPropertyRule(
      "--escape-syntax",
      'syntax: "I\\\\ dent|none"; inherits: false; initial-value: I\\ dent;',
    ),
  );
  expect(escaped.syntax).toBe("I\\ dent|none");
  expect(escaped.initialValue).toBe("I\\ dent");
  expect(createCSSPropertyRule(escaped).cssText).toBe(
    '@property --escape-syntax { syntax: "I\\\\ dent|none"; inherits: false; initial-value: I\\ dent; }',
  );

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

  expect(() => new CSSPropertyRuleCls()).toThrow(TypeError);
  for (const prelude of ["foo", "--", "--x extra"]) {
    expect(parseAtPropertyRule(prelude, "")).toBeNull();
  }
  for (const name of ["name", "syntax"]) {
    const getter = Object.getOwnPropertyDescriptor(CSSPropertyRuleCls.prototype, name)?.get;
    if (getter === undefined) throw new Error(`expected a ${name} getter`);
    expect(() => Reflect.apply(getter, {}, [])).toThrow(TypeError);
  }
  const before = rule.cssText;
  rule.cssText = "nonsense";
  expect(rule.cssText).toBe(before);
});

it("parses, serializes and brand-checks CSSViewTransitionRule", () => {
  const parsed = required(parseViewTransitionRule("navigation: auto; types: slide fade;"));
  expect(parsed.navigation).toBe("auto");
  expect(parsed.types).toEqual(["slide", "fade"]);
  const rule = createCSSViewTransitionRule(parsed);
  expect(rule.type).toBe(0);
  expect(rule.navigation).toBe("auto");
  expect(rule.types).toEqual(["slide", "fade"]);
  expect(Object.isFrozen(rule.types)).toBe(true);
  expect(rule.cssText).toBe("@view-transition { navigation: auto; types: slide fade; }");

  const empty = createCSSViewTransitionRule(required(parseViewTransitionRule("")));
  expect(empty.navigation).toBe("none");
  expect(empty.types).toEqual([]);
  expect(empty.cssText).toBe("@view-transition { }");

  const invalid = required(parseViewTransitionRule("navigation: sometimes; types: slide none;"));
  expect(invalid.navigation).toBeNull();
  expect(invalid.types).toEqual([]);
  expect(() => new CSSViewTransitionRuleCls()).toThrow(TypeError);
  const navigationGetter = Object.getOwnPropertyDescriptor(
    CSSViewTransitionRuleCls.prototype,
    "navigation",
  )?.get;
  if (navigationGetter === undefined) throw new Error("expected a navigation getter");
  expect(() => Reflect.apply(navigationGetter, {}, [])).toThrow(TypeError);
  const custom = createCSSViewTransitionRule({ navigation: "auto", types: ["slide"] });
  expect(() => Reflect.apply(Array.prototype.push, custom.types, ["x"])).toThrow(TypeError);
  const before = custom.cssText;
  custom.cssText = "nonsense";
  expect(custom.cssText).toBe(before);
});

it("publishes both rule interfaces under CSSRule", () => {
  for (const C of [CSSOM_GLOBALS.CSSPropertyRule, CSSOM_GLOBALS.CSSViewTransitionRule]) {
    expect(Object.getPrototypeOf(C)).toBe(CSSOM_GLOBALS.CSSRule);
    expect(Object.getPrototypeOf(C.prototype)).toBe(CSSOM_GLOBALS.CSSRule.prototype);
  }
});
