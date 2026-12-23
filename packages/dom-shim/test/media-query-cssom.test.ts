// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { KsEvent } from "../src/events/event.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  CSSPageDescriptors,
  CSSRuleList,
  CSSStyleProperties,
  MEDIA_QUERY_CSSOM_INTERFACES,
  MediaQueryList,
  MediaQueryListEvent,
  StyleSheetList,
  createCSSRuleList,
  createMatchMedia,
  createStyleSheetList,
  evaluateMediaQueryList,
} from "../src/media-query-cssom.js";
import type { MediaEnvironment } from "../src/media-query-cssom.js";
import { KsEventTarget } from "../src/node-base.js";
import { CSSStyleDeclarationCls } from "../src/style-declaration.js";

function descriptorOf(proto: object, key: string): PropertyDescriptor {
  const descriptor = Object.getOwnPropertyDescriptor(proto, key);
  if (!descriptor) throw new Error(`missing own property ${key}`);
  return descriptor;
}

function getterOf(proto: object, key: string): Function {
  const getter = descriptorOf(proto, key).get;
  if (!getter) throw new Error(`missing getter ${key}`);
  return getter;
}

function setterOf(proto: object, key: string): Function {
  const setter = descriptorOf(proto, key).set;
  if (!setter) throw new Error(`missing setter ${key}`);
  return setter;
}

function mediaEnv(overrides: Partial<MediaEnvironment> = {}): MediaEnvironment {
  return { getWidth: () => 1024, getHeight: () => 768, ...overrides };
}

function fakeRule(cssText: string): Idl.CSSRule {
  return { cssText, parentRule: null, parentStyleSheet: null, type: 0 };
}

// The list only carries sheet references; it never reads a member of one.
function fakeSheet(): Idl.CSSStyleSheet {
  return {} as Idl.CSSStyleSheet;
}

interface DeclarationMock {
  readonly declaration: CSSStyleDeclarationCls & Idl.CSSStyleProperties & Idl.CSSPageDescriptors;
  readonly values: Map<string, string>;
}

function makeDeclarationMock(proto: object): DeclarationMock {
  const values = new Map<string, string>();
  const declaration = Object.assign(
    Object.create(proto) as CSSStyleDeclarationCls &
      Idl.CSSStyleProperties &
      Idl.CSSPageDescriptors,
    {
      getPropertyValue(property: string): string {
        return values.get(property) ?? "";
      },
      setProperty(property: string, value: string): void {
        values.set(property, String(value));
      },
    },
  );
  return { declaration, values };
}

describe("MediaQueryList", () => {
  it("exposes the pinned interface shape", () => {
    expect(MediaQueryList.name).toBe("MediaQueryList");
    expect(MediaQueryList.length).toBe(0);
    expect(Object.getPrototypeOf(MediaQueryList)).toBe(KsEventTarget);
    expect(Object.getPrototypeOf(MediaQueryList.prototype)).toBe(KsEventTarget.prototype);
    expect(Object.prototype.toString.call(MediaQueryList.prototype)).toBe(
      "[object MediaQueryList]",
    );
    for (const name of ["media", "matches"]) {
      const descriptor = descriptorOf(MediaQueryList.prototype, name);
      expect(descriptor.enumerable).toBe(true);
      expect(typeof descriptor.get).toBe("function");
      expect(descriptor.set).toBeUndefined();
    }
    const onchange = descriptorOf(MediaQueryList.prototype, "onchange");
    expect(onchange.enumerable).toBe(true);
    expect(typeof onchange.get).toBe("function");
    expect(typeof onchange.set).toBe("function");
    for (const name of ["addListener", "removeListener"]) {
      const descriptor = descriptorOf(MediaQueryList.prototype, name);
      expect(descriptor.enumerable).toBe(true);
      expect(descriptor.value.length).toBe(1);
    }
  });

  it("is not constructible", () => {
    expect(() => Reflect.construct(MediaQueryList, [])).toThrow(TypeError);
    expect(() => Reflect.construct(MediaQueryList, [])).toThrow("Illegal constructor");
  });

  it("keeps the query text and re-evaluates matches live", () => {
    let width = 1024;
    const controller = createMatchMedia(mediaEnv({ getWidth: () => width }));
    const list = controller.matchMedia("(min-width: 600px)");
    expect(list).toBeInstanceOf(MediaQueryList);
    expect(list.media).toBe("(min-width: 600px)");
    expect(list.matches).toBe(true);
    width = 400;
    expect(list.matches).toBe(false);
  });

  it("normalises an empty query to an empty media string", () => {
    const controller = createMatchMedia(mediaEnv());
    expect(controller.matchMedia("").media).toBe("");
    expect(controller.matchMedia("   ").media).toBe("");
    expect(controller.matchMedia("  screen  ").media).toBe("screen");
  });

  it("has read-only media and matches attributes", () => {
    const list = createMatchMedia(mediaEnv()).matchMedia("screen");
    const writable = list as { media: string };
    expect(() => {
      writable.media = "print";
    }).toThrow(TypeError);
    expect(list.media).toBe("screen");
  });
});

describe("MediaQueryListEvent", () => {
  it("exposes the pinned interface shape", () => {
    expect(MediaQueryListEvent.name).toBe("MediaQueryListEvent");
    expect(MediaQueryListEvent.length).toBe(1);
    expect(Object.getPrototypeOf(MediaQueryListEvent)).toBe(KsEvent);
    expect(Object.getPrototypeOf(MediaQueryListEvent.prototype)).toBe(KsEvent.prototype);
    expect(Object.prototype.toString.call(MediaQueryListEvent.prototype)).toBe(
      "[object MediaQueryListEvent]",
    );
    for (const name of ["media", "matches"]) {
      const descriptor = descriptorOf(MediaQueryListEvent.prototype, name);
      expect(descriptor.enumerable).toBe(true);
      expect(typeof descriptor.get).toBe("function");
      expect(descriptor.set).toBeUndefined();
    }
  });

  it("defaults media and matches", () => {
    const event = new MediaQueryListEvent("change");
    expect(event.media).toBe("");
    expect(event.matches).toBe(false);
    expect(event.type).toBe("change");
  });

  it("exposes the dictionary values", () => {
    const event = new MediaQueryListEvent("change", {
      media: "(min-width: 600px)",
      matches: true,
    });
    expect(event.media).toBe("(min-width: 600px)");
    expect(event.matches).toBe(true);
  });

  it("requires the type argument", () => {
    expect(() => Reflect.construct(MediaQueryListEvent, [])).toThrow(TypeError);
  });
});

describe("evaluateMediaQueryList", () => {
  const cases: Array<[string, MediaEnvironment, boolean]> = [
    ["", mediaEnv(), true],
    ["   ", mediaEnv(), true],
    ["screen", mediaEnv(), true],
    ["print", mediaEnv(), false],
    ["print", mediaEnv({ getMediaType: () => "print" }), true],
    ["all", mediaEnv({ getMediaType: () => "print" }), true],
    ["(min-width: 600px)", mediaEnv(), true],
    ["(max-width: 600px)", mediaEnv(), false],
    ["(width: 1024px)", mediaEnv(), true],
    ["(min-width: 60em)", mediaEnv(), true],
    ["(min-width: 100rem)", mediaEnv(), false],
    ["(min-width: 50vw)", mediaEnv(), true],
    ["(min-height: 50vh)", mediaEnv(), true],
    ["(min-width: 50%)", mediaEnv(), true],
    ["(device-width: 1024px)", mediaEnv(), true],
    ["(orientation: landscape)", mediaEnv(), true],
    ["(orientation: portrait)", mediaEnv(), false],
    ["(orientation: landscape)", mediaEnv({ getWidth: () => 320, getHeight: () => 800 }), false],
    ["(prefers-color-scheme: dark)", mediaEnv({ getColorScheme: () => "dark" }), true],
    ["(prefers-color-scheme: dark)", mediaEnv(), false],
    ["(prefers-reduced-motion: reduce)", mediaEnv({ getReducedMotion: () => "reduce" }), true],
    ["(prefers-contrast: more)", mediaEnv({ getContrast: () => "more" }), true],
    ["(hover: none)", mediaEnv({ getHover: () => "none" }), true],
    ["(any-hover: hover)", mediaEnv(), true],
    ["(any-pointer: coarse)", mediaEnv({ getPointer: () => "coarse" }), true],
    ["(min-resolution: 96dpi)", mediaEnv(), true],
    ["(min-resolution: 2dppx)", mediaEnv(), false],
    ["(resolution: 1dppx)", mediaEnv(), true],
    ["(min-resolution: 37.7953dpcm)", mediaEnv(), true],
    ["(display-mode: standalone)", mediaEnv({ getDisplayMode: () => "standalone" }), true],
    ["(forced-colors: active)", mediaEnv({ getForcedColors: () => "active" }), true],
    ["(color)", mediaEnv(), true],
    ["(color)", mediaEnv({ getColorBits: () => 0 }), false],
    ["(min-color: 8)", mediaEnv(), true],
    ["not screen", mediaEnv(), false],
    ["not print", mediaEnv(), true],
    ["only screen", mediaEnv(), true],
    ["screen and (min-width: 600px)", mediaEnv(), true],
    ["screen and (min-width: 2000px)", mediaEnv(), false],
    ["print, screen", mediaEnv(), true],
    ["print, (min-width: 2000px)", mediaEnv(), false],
    ["(width >= 600px)", mediaEnv(), true],
    ["(width < 800px)", mediaEnv(), false],
    ["(height <= 900px)", mediaEnv(), true],
    ["(width>=600px)", mediaEnv(), true],
    ["(400px <= width <= 1000px)", mediaEnv(), false],
    ["(400px <= width <= 2000px)", mediaEnv(), true],
    ["(400px < height < 900px)", mediaEnv(), true],
  ];

  it("evaluates media query lists", () => {
    for (const [query, env, expected] of cases) {
      expect(evaluateMediaQueryList(query, env), query).toBe(expected);
    }
  });

  it("refuses an over-long query list", () => {
    const long = "screen and ".repeat(900) + "screen";
    expect(long.length).toBeGreaterThan(8192);
    expect(evaluateMediaQueryList(long, mediaEnv())).toBe(false);
    expect(evaluateMediaQueryList("screen and (min-width: 1px)", mediaEnv())).toBe(true);
  });
});

describe("createMatchMedia", () => {
  it("notifies addListener callbacks when matches flips", () => {
    let width = 1024;
    const controller = createMatchMedia(mediaEnv({ getWidth: () => width }));
    const list = controller.matchMedia("(min-width: 600px)");
    const seen: Idl.Event[] = [];
    const listener = (event: Idl.Event): void => {
      seen.push(event);
    };
    list.addListener(listener);
    width = 400;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(1);
    expect(seen[0]).toBeInstanceOf(MediaQueryListEvent);
    const event = seen[0] as MediaQueryListEvent;
    expect(event.type).toBe("change");
    expect(event.isTrusted).toBe(true);
    expect(event.matches).toBe(false);
    expect(event.media).toBe("(min-width: 600px)");
    expect(list.matches).toBe(false);
    list.removeListener(listener);
    width = 1024;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(1);
  });

  it("does not fire while matches stays the same", () => {
    let width = 1024;
    const controller = createMatchMedia(mediaEnv({ getWidth: () => width }));
    const list = controller.matchMedia("(min-width: 600px)");
    const seen: Idl.Event[] = [];
    list.addListener((event) => {
      seen.push(event);
    });
    width = 1200;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(0);
    width = 400;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(1);
  });

  it("runs onchange in registration order and detaches on null", () => {
    let width = 1024;
    const controller = createMatchMedia(mediaEnv({ getWidth: () => width }));
    const list = controller.matchMedia("(min-width: 600px)");
    const order: string[] = [];
    const handler = (): void => {
      order.push("handler");
    };
    list.addEventListener("change", () => {
      order.push("listener");
    });
    list.onchange = handler;
    expect(list.onchange).toBe(handler);
    width = 400;
    controller.notifyEnvironmentChange();
    expect(order).toEqual(["listener", "handler"]);
    list.onchange = null;
    expect(list.onchange).toBeNull();
    width = 1024;
    controller.notifyEnvironmentChange();
    expect(order).toEqual(["listener", "handler", "listener"]);
  });

  it("treats null listeners as no-ops", () => {
    const list = createMatchMedia(mediaEnv()).matchMedia("screen");
    expect(() => list.addListener(null)).not.toThrow();
    expect(() => list.removeListener(null)).not.toThrow();
    expect(list.onchange).toBeNull();
  });

  it("requires one argument on addListener and removeListener", () => {
    const list = createMatchMedia(mediaEnv()).matchMedia("screen");
    expect(() => Reflect.apply(list.addListener, list, [])).toThrow(TypeError);
    expect(() => Reflect.apply(list.removeListener, list, [])).toThrow(TypeError);
  });

  it("rejects a non-callable listener", () => {
    const list = createMatchMedia(mediaEnv()).matchMedia("screen");
    expect(() => Reflect.apply(list.addListener, list, [5])).toThrow(TypeError);
  });
});

describe("CSSRuleList", () => {
  it("exposes the pinned interface shape", () => {
    expect(CSSRuleList.name).toBe("CSSRuleList");
    expect(CSSRuleList.length).toBe(0);
    expect(Object.prototype.toString.call(CSSRuleList.prototype)).toBe("[object CSSRuleList]");
    const length = descriptorOf(CSSRuleList.prototype, "length");
    expect(length.enumerable).toBe(true);
    expect(typeof length.get).toBe("function");
    expect(length.set).toBeUndefined();
    const item = descriptorOf(CSSRuleList.prototype, "item");
    expect(item.enumerable).toBe(true);
    expect(item.value.length).toBe(1);
    expect(
      Object.getOwnPropertyDescriptor(CSSRuleList.prototype, Symbol.iterator)?.enumerable,
    ).toBe(false);
    expect(() => Reflect.construct(CSSRuleList, [])).toThrow(TypeError);
  });

  it("reads a live backing array through indices and item()", () => {
    const rules: Idl.CSSRule[] = [fakeRule("a"), fakeRule("b")];
    const list = createCSSRuleList(() => rules);
    expect(list).toBeInstanceOf(CSSRuleList);
    expect(list.length).toBe(2);
    expect(list[0]).toBe(rules[0]);
    expect(list[1]).toBe(rules[1]);
    expect(list.item(0)).toBe(rules[0]);
    expect(list.item(1)).toBe(rules[1]);
    expect(Reflect.apply(CSSRuleList.prototype.item, list, [0])).toBe(rules[0]);
    expect(list.item(99)).toBeNull();
    expect(list.item(-1)).toBeNull();
    expect([...list]).toEqual([rules[0], rules[1]]);
    expect(Object.keys(list)).toEqual(["0", "1"]);
    const added = fakeRule("c");
    rules.push(added);
    expect(list.length).toBe(3);
    expect(list[2]).toBe(added);
    expect(list.item(2)).toBe(added);
  });

  it("is read-only", () => {
    const list = createCSSRuleList(() => [fakeRule("a")]);
    expect(Reflect.set(list, 0, fakeRule("b"))).toBe(false);
    expect(Reflect.set(list, "length", 5)).toBe(false);
    expect(() => Object.assign(list, { 0: fakeRule("b") })).toThrow(TypeError);
  });

  it("brand-checks item() and length", () => {
    const list = createCSSRuleList(() => [fakeRule("a")]);
    expect(() => Reflect.apply(CSSRuleList.prototype.item, {}, [0])).toThrow(TypeError);
    expect(() => Reflect.apply(CSSRuleList.prototype.item, list, [])).toThrow(TypeError);
    expect(() => Reflect.apply(getterOf(CSSRuleList.prototype, "length"), {}, [])).toThrow(
      TypeError,
    );
  });
});

describe("StyleSheetList", () => {
  it("exposes the pinned interface shape", () => {
    expect(StyleSheetList.name).toBe("StyleSheetList");
    expect(StyleSheetList.length).toBe(0);
    expect(Object.prototype.toString.call(StyleSheetList.prototype)).toBe(
      "[object StyleSheetList]",
    );
    const length = descriptorOf(StyleSheetList.prototype, "length");
    expect(length.enumerable).toBe(true);
    expect(typeof length.get).toBe("function");
    expect(length.set).toBeUndefined();
    const item = descriptorOf(StyleSheetList.prototype, "item");
    expect(item.enumerable).toBe(true);
    expect(item.value.length).toBe(1);
    expect(() => Reflect.construct(StyleSheetList, [])).toThrow(TypeError);
  });

  it("reads a live backing array through indices and item()", () => {
    const sheets: Idl.CSSStyleSheet[] = [fakeSheet(), fakeSheet()];
    const list = createStyleSheetList(() => sheets);
    expect(list).toBeInstanceOf(StyleSheetList);
    expect(list.length).toBe(2);
    expect(list[0]).toBe(sheets[0]);
    expect(list.item(1)).toBe(sheets[1]);
    expect(Reflect.apply(StyleSheetList.prototype.item, list, [1])).toBe(sheets[1]);
    expect(list.item(99)).toBeNull();
    expect(list.item(-1)).toBeNull();
    expect([...list]).toEqual(sheets);
    const added = fakeSheet();
    sheets.push(added);
    expect(list.length).toBe(3);
    expect(list[2]).toBe(added);
  });

  it("is read-only and brand-checked", () => {
    const list = createStyleSheetList(() => [fakeSheet()]);
    expect(Reflect.set(list, 0, fakeSheet())).toBe(false);
    expect(Reflect.set(list, "length", 5)).toBe(false);
    expect(() => Object.assign(list, { 0: fakeSheet() })).toThrow(TypeError);
    expect(() => Reflect.apply(StyleSheetList.prototype.item, {}, [0])).toThrow(TypeError);
    expect(() => Reflect.apply(StyleSheetList.prototype.item, list, [])).toThrow(TypeError);
    expect(() => Reflect.apply(getterOf(StyleSheetList.prototype, "length"), {}, [])).toThrow(
      TypeError,
    );
  });
});

describe("CSSStyleProperties", () => {
  it("exposes the pinned interface shape", () => {
    expect(CSSStyleProperties.name).toBe("CSSStyleProperties");
    expect(CSSStyleProperties.length).toBe(0);
    expect(Object.getPrototypeOf(CSSStyleProperties)).toBe(CSSStyleDeclarationCls);
    expect(Object.getPrototypeOf(CSSStyleProperties.prototype)).toBe(
      CSSStyleDeclarationCls.prototype,
    );
    expect(Object.prototype.toString.call(CSSStyleProperties.prototype)).toBe(
      "[object CSSStyleProperties]",
    );
    const cssFloat = descriptorOf(CSSStyleProperties.prototype, "cssFloat");
    expect(cssFloat.enumerable).toBe(true);
    expect(typeof cssFloat.get).toBe("function");
    expect(typeof cssFloat.set).toBe("function");
    expect(cssFloat.get?.name).toBe("get cssFloat");
    expect(cssFloat.set?.name).toBe("set cssFloat");
    expect(() => new CSSStyleProperties()).toThrow(TypeError);
    expect(() => new CSSStyleProperties()).toThrow("Illegal constructor");
  });

  it("delegates cssFloat to the float property", () => {
    const { declaration, values } = makeDeclarationMock(CSSStyleProperties.prototype);
    declaration.cssFloat = "left";
    expect(values.get("float")).toBe("left");
    values.set("float", "right");
    expect(declaration.cssFloat).toBe("right");
  });

  it("brand-checks cssFloat", () => {
    expect(() => Reflect.apply(getterOf(CSSStyleProperties.prototype, "cssFloat"), {}, [])).toThrow(
      TypeError,
    );
    expect(() =>
      Reflect.apply(setterOf(CSSStyleProperties.prototype, "cssFloat"), {}, ["left"]),
    ).toThrow(TypeError);
  });
});

const PAGE_DESCRIPTOR_CASES: ReadonlyArray<readonly [string, string]> = [
  ["margin", "margin"],
  ["marginTop", "margin-top"],
  ["marginRight", "margin-right"],
  ["marginBottom", "margin-bottom"],
  ["marginLeft", "margin-left"],
  ["margin-top", "margin-top"],
  ["margin-right", "margin-right"],
  ["margin-bottom", "margin-bottom"],
  ["margin-left", "margin-left"],
  ["size", "size"],
  ["pageOrientation", "page-orientation"],
  ["page-orientation", "page-orientation"],
  ["marks", "marks"],
  ["bleed", "bleed"],
];

describe("CSSPageDescriptors", () => {
  it("exposes the pinned interface shape", () => {
    expect(CSSPageDescriptors.name).toBe("CSSPageDescriptors");
    expect(CSSPageDescriptors.length).toBe(0);
    expect(Object.getPrototypeOf(CSSPageDescriptors)).toBe(CSSStyleDeclarationCls);
    expect(Object.getPrototypeOf(CSSPageDescriptors.prototype)).toBe(
      CSSStyleDeclarationCls.prototype,
    );
    expect(Object.prototype.toString.call(CSSPageDescriptors.prototype)).toBe(
      "[object CSSPageDescriptors]",
    );
    expect(() => new CSSPageDescriptors()).toThrow(TypeError);
    expect(() => new CSSPageDescriptors()).toThrow("Illegal constructor");
  });

  it("installs all 14 page descriptor accessors", () => {
    for (const [jsName] of PAGE_DESCRIPTOR_CASES) {
      const descriptor = descriptorOf(CSSPageDescriptors.prototype, jsName);
      expect(descriptor.enumerable).toBe(true);
      expect(typeof descriptor.get).toBe("function");
      expect(typeof descriptor.set).toBe("function");
      expect(descriptor.get?.name).toBe(`get ${jsName}`);
      expect(descriptor.set?.name).toBe(`set ${jsName}`);
    }
  });

  it("delegates every page descriptor to its CSS property", () => {
    for (const [jsName, cssName] of PAGE_DESCRIPTOR_CASES) {
      const { declaration, values } = makeDeclarationMock(CSSPageDescriptors.prototype);
      Reflect.set(declaration, jsName, "1cm");
      expect(values.get(cssName), jsName).toBe("1cm");
      values.set(cssName, "2cm");
      expect(Reflect.get(declaration, jsName), jsName).toBe("2cm");
    }
  });

  it("writes camelCase and kebab-case names directly", () => {
    const { declaration, values } = makeDeclarationMock(CSSPageDescriptors.prototype);
    declaration.marginTop = "3cm";
    declaration["margin-top"] = "4cm";
    declaration.pageOrientation = "landscape";
    declaration["page-orientation"] = "portrait";
    declaration.size = "A4";
    declaration.marks = "crop";
    declaration.bleed = "6pt";
    expect(values.get("margin-top")).toBe("4cm");
    expect(values.get("page-orientation")).toBe("portrait");
    expect(values.get("size")).toBe("A4");
    expect(values.get("marks")).toBe("crop");
    expect(values.get("bleed")).toBe("6pt");
  });

  it("brand-checks the page descriptors", () => {
    expect(() => Reflect.apply(getterOf(CSSPageDescriptors.prototype, "margin"), {}, [])).toThrow(
      TypeError,
    );
    expect(() =>
      Reflect.apply(setterOf(CSSPageDescriptors.prototype, "margin-top"), {}, ["1cm"]),
    ).toThrow(TypeError);
  });
});

describe("brand checks", () => {
  const getterSurface: ReadonlyArray<readonly [string, object, readonly string[]]> = [
    ["MediaQueryList", MediaQueryList.prototype, ["media", "matches", "onchange"]],
    ["MediaQueryListEvent", MediaQueryListEvent.prototype, ["media", "matches"]],
    ["CSSRuleList", CSSRuleList.prototype, ["length"]],
    ["StyleSheetList", StyleSheetList.prototype, ["length"]],
    ["CSSStyleProperties", CSSStyleProperties.prototype, ["cssFloat"]],
    ["CSSPageDescriptors", CSSPageDescriptors.prototype, ["margin"]],
  ];

  it("rejects foreign receivers on every getter", () => {
    for (const [label, proto, names] of getterSurface) {
      for (const name of names) {
        for (const receiver of [{}, proto]) {
          expect(() => getterOf(proto, name).call(receiver), `${label}.${name}`).toThrow(TypeError);
        }
      }
    }
  });

  it("rejects foreign receivers on every setter", () => {
    for (const [label, proto, name] of [
      ["MediaQueryList.onchange", MediaQueryList.prototype, "onchange"],
      ["CSSStyleProperties.cssFloat", CSSStyleProperties.prototype, "cssFloat"],
      ["CSSPageDescriptors.margin", CSSPageDescriptors.prototype, "margin"],
    ] as const) {
      for (const receiver of [{}, proto]) {
        expect(() => setterOf(proto, name).call(receiver, "x"), label).toThrow(TypeError);
      }
    }
  });

  it("rejects foreign receivers on every operation", () => {
    const operations: ReadonlyArray<readonly [string, object, Function, readonly unknown[]]> = [
      [
        "MediaQueryList.addListener",
        MediaQueryList.prototype,
        MediaQueryList.prototype.addListener,
        [],
      ],
      [
        "MediaQueryList.removeListener",
        MediaQueryList.prototype,
        MediaQueryList.prototype.removeListener,
        [],
      ],
      ["CSSRuleList.item", CSSRuleList.prototype, CSSRuleList.prototype.item, [0]],
      ["StyleSheetList.item", StyleSheetList.prototype, StyleSheetList.prototype.item, [0]],
    ];
    for (const [label, proto, operation, args] of operations) {
      for (const receiver of [{}, proto]) {
        expect(() => Reflect.apply(operation, receiver, [...args]), label).toThrow(TypeError);
      }
    }
  });
});

describe("MEDIA_QUERY_CSSOM_INTERFACES", () => {
  it("collects the six interfaces for the global wiring", () => {
    expect(MEDIA_QUERY_CSSOM_INTERFACES).toEqual({
      MediaQueryList,
      MediaQueryListEvent,
      CSSRuleList,
      StyleSheetList,
      CSSStyleProperties,
      CSSPageDescriptors,
    });
  });
});
