// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { KsEvent } from "../src/events/event.js";
import type * as Idl from "../src/idl/types.generated.js";
import {
  CSSRuleList,
  StyleSheetList,
  createCSSRuleList,
  createStyleSheetList,
} from "../src/cssom-modern-rules.js";
import {
  MEDIA_QUERY_CSSOM_INTERFACES,
  MediaQueryList,
  MediaQueryListEvent,
  createMatchMedia,
  evaluateMediaQueryList,
} from "../src/media-query-cssom.js";
import type { MediaEnvironment } from "../src/media-query-cssom.js";
import { KsEventTarget } from "../src/node-base.js";
import {
  CSSPageDescriptors,
  CSSStyleDeclarationCls,
  CSSStyleProperties,
} from "../src/style-declaration.js";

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

describe("interface shapes", () => {
  const interfaces: ReadonlyArray<
    readonly [string, Function, { prototype: object } | null, number]
  > = [
    ["MediaQueryList", MediaQueryList, KsEventTarget, 0],
    ["MediaQueryListEvent", MediaQueryListEvent, KsEvent, 1],
    ["CSSRuleList", CSSRuleList, null, 0],
    ["StyleSheetList", StyleSheetList, null, 0],
    ["CSSStyleProperties", CSSStyleProperties, CSSStyleDeclarationCls, 0],
    ["CSSPageDescriptors", CSSPageDescriptors, CSSStyleDeclarationCls, 0],
  ];

  it("pins names, lengths, parents, and toStringTag", () => {
    for (const [name, ctor, parent, length] of interfaces) {
      expect(ctor.name, name).toBe(name);
      expect(ctor.length, name).toBe(length);
      expect(Object.prototype.toString.call(ctor.prototype), name).toBe(`[object ${name}]`);
      if (parent) {
        expect(Object.getPrototypeOf(ctor), name).toBe(parent);
        expect(Object.getPrototypeOf(ctor.prototype), name).toBe(parent.prototype);
      }
    }
  });

  const readonlyAttributes: ReadonlyArray<readonly [object, string]> = [
    [MediaQueryList.prototype, "media"],
    [MediaQueryList.prototype, "matches"],
    [MediaQueryListEvent.prototype, "media"],
    [MediaQueryListEvent.prototype, "matches"],
    [CSSRuleList.prototype, "length"],
    [StyleSheetList.prototype, "length"],
  ];

  const operations: ReadonlyArray<readonly [object, string, number]> = [
    [MediaQueryList.prototype, "addListener", 1],
    [MediaQueryList.prototype, "removeListener", 1],
    [CSSRuleList.prototype, "item", 1],
    [StyleSheetList.prototype, "item", 1],
  ];

  it("exposes readonly attributes as enumerable getters and operations with pinned lengths", () => {
    for (const [proto, name] of readonlyAttributes) {
      const descriptor = descriptorOf(proto, name);
      expect(descriptor.enumerable, name).toBe(true);
      expect(typeof descriptor.get, name).toBe("function");
      expect(descriptor.set, name).toBeUndefined();
    }
    for (const [proto, name, length] of operations) {
      const descriptor = descriptorOf(proto, name);
      expect(descriptor.enumerable, name).toBe(true);
      expect(descriptor.value.length, name).toBe(length);
    }
  });

  const accessors: ReadonlyArray<readonly [object, string]> = [
    [MediaQueryList.prototype, "onchange"],
    [CSSStyleProperties.prototype, "cssFloat"],
    [CSSPageDescriptors.prototype, "margin"],
  ];

  it("exposes read-write accessors as enumerable get/set pairs", () => {
    for (const [proto, name] of accessors) {
      const descriptor = descriptorOf(proto, name);
      expect(descriptor.enumerable, name).toBe(true);
      expect(descriptor.get?.name, name).toBe(`get ${name}`);
      expect(descriptor.set?.name, name).toBe(`set ${name}`);
    }
    for (const proto of [CSSRuleList.prototype, StyleSheetList.prototype]) {
      expect(Object.getOwnPropertyDescriptor(proto, Symbol.iterator)?.enumerable).toBe(false);
    }
  });

  it("rejects construction for the non-constructible interfaces", () => {
    for (const ctor of [
      MediaQueryList,
      CSSRuleList,
      StyleSheetList,
      CSSStyleProperties,
      CSSPageDescriptors,
    ]) {
      expect(() => Reflect.construct(ctor, [])).toThrow(TypeError);
      expect(() => Reflect.construct(ctor, [])).toThrow("Illegal constructor");
    }
  });
});

describe("MediaQueryList", () => {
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
  it("defaults media and matches and exposes the dictionary values", () => {
    const event = new MediaQueryListEvent("change");
    expect(event.media).toBe("");
    expect(event.matches).toBe(false);
    expect(event.type).toBe("change");
    const named = new MediaQueryListEvent("change", {
      media: "(min-width: 600px)",
      matches: true,
    });
    expect(named.media).toBe("(min-width: 600px)");
    expect(named.matches).toBe(true);
    const nullInit = new MediaQueryListEvent("change", null);
    expect(nullInit.media).toBe("");
    expect(nullInit.matches).toBe(false);
  });

  it("requires the type argument and rejects a non-object or Symbol init", () => {
    expect(() => Reflect.construct(MediaQueryListEvent, [])).toThrow(TypeError);
    for (const init of [5, "x", true]) {
      expect(() => Reflect.construct(MediaQueryListEvent, ["change", init])).toThrow(TypeError);
    }
    expect(() =>
      Reflect.construct(MediaQueryListEvent, ["change", { media: Symbol("m") }]),
    ).toThrow(TypeError);
  });
});

describe("evaluateMediaQueryList", () => {
  const empty = mediaEnv({ getWidth: () => 0, getHeight: () => 0 });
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
    // Physical and font-relative units.
    ["(min-width: 1in)", mediaEnv(), true],
    ["(max-width: 1in)", mediaEnv(), false],
    ["(min-width: 1cm)", mediaEnv(), true],
    ["(min-width: 1mm)", mediaEnv(), true],
    ["(min-width: 1q)", mediaEnv(), true],
    ["(min-width: 1pt)", mediaEnv(), true],
    ["(min-width: 1pc)", mediaEnv(), true],
    ["(min-width: 1ch)", mediaEnv(), true],
    ["(min-width: 1ex)", mediaEnv(), true],
    ["(min-width: 1vmin)", mediaEnv(), true],
    ["(min-width: 1vmax)", mediaEnv(), true],
    ["(min-width: 1IN)", mediaEnv(), true],
    ["(width: 0)", mediaEnv(), false],
    ["(width: 0px)", mediaEnv(), false],
    // The x resolution unit, case-insensitively.
    ["(resolution: 1x)", mediaEnv(), true],
    ["(min-resolution: 2x)", mediaEnv(), false],
    ["(min-resolution: 96DPI)", mediaEnv(), true],
    ["(min-resolution: 1DPPX)", mediaEnv(), true],
    ["(min-resolution: 37.7953DPCM)", mediaEnv(), true],
    ["(min-resolution: -1dppx)", mediaEnv(), false],
    // Aspect ratio against the viewport ratio, named and as a range.
    ["(aspect-ratio: 4/3)", mediaEnv(), true],
    ["(aspect-ratio: 16/9)", mediaEnv(), false],
    ["(min-aspect-ratio: 1/1)", mediaEnv(), true],
    ["(min-aspect-ratio: 2/1)", mediaEnv(), false],
    ["(max-aspect-ratio: 2/1)", mediaEnv(), true],
    ["(max-aspect-ratio: 1/1)", mediaEnv(), false],
    ["(device-aspect-ratio: 4/3)", mediaEnv(), true],
    ["(aspect-ratio >= 4/3)", mediaEnv(), true],
    ["(aspect-ratio > 4/3)", mediaEnv(), false],
    ["(aspect-ratio = 4/3)", mediaEnv(), true],
    ["(1/1 <= aspect-ratio <= 2/1)", mediaEnv(), true],
    // Negative control: a zero or negative denominator never matches.
    ["(aspect-ratio: 1/0)", mediaEnv(), false],
    ["(min-aspect-ratio: 1/0)", mediaEnv(), false],
    ["(aspect-ratio: -4/3)", mediaEnv(), false],
    // Boolean features.
    ["(width)", mediaEnv(), true],
    ["(height)", mediaEnv(), true],
    ["(aspect-ratio)", mediaEnv(), true],
    ["(color)", mediaEnv(), true],
    ["(monochrome)", mediaEnv(), false],
    ["(orientation)", mediaEnv(), true],
    ["(hover)", mediaEnv(), true],
    ["(any-hover)", mediaEnv(), true],
    ["(pointer)", mediaEnv(), true],
    ["(resolution)", mediaEnv(), true],
    ["(prefers-reduced-motion)", mediaEnv(), false],
    ["(prefers-contrast)", mediaEnv(), false],
    ["(forced-colors)", mediaEnv(), false],
    // Negative control: a zero-sized viewport has no width, height, or ratio.
    ["(width)", empty, false],
    ["(height)", empty, false],
    ["(aspect-ratio)", empty, false],
    ["(monochrome: 0)", mediaEnv(), true],
    ["(monochrome: 1)", mediaEnv(), false],
    ["(min-monochrome: 1)", mediaEnv(), false],
    ["(max-monochrome: 0)", mediaEnv(), true],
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
    // MQ4 conditions with or and nested not.
    ["not (min-width: 1000px)", mediaEnv(), false],
    ["not (min-width: 2000px)", mediaEnv(), true],
    ["((min-width: 100px) or (max-width: 50px))", mediaEnv(), true],
    ["((min-width: 2000px) or (max-width: 50px))", mediaEnv(), false],
    ["(min-width: 100px) or (max-width: 50px)", mediaEnv(), true],
    ["(min-width: 2000px) or (max-width: 50px)", mediaEnv(), false],
    ["(min-width: 100px) and (max-width: 2000px)", mediaEnv(), true],
    ["not ((min-width: 2000px) or (max-width: 50px))", mediaEnv(), true],
    ["NOT (min-width: 2000px)", mediaEnv(), true],
    // Negative control: and and or never mix at one level.
    ["(min-width: 1px) and (color) or (monochrome)", mediaEnv(), false],
    // An invalid query is not all, even under not; an unknown feature never negates to true.
    ["not bad$", mediaEnv(), false],
    ["bad$", mediaEnv(), false],
    ["screen and", mediaEnv(), false],
    ["not (min-width: banana)", mediaEnv(), false],
    ["not (unknown())", mediaEnv(), false],
    // Object.prototype keys are not features: the table lookups ignore the prototype.
    ["(constructor: 1px)", mediaEnv(), false],
    ["(width: constructor)", mediaEnv(), false],
    ["(constructor)", mediaEnv(), false],
    ["(toString)", mediaEnv(), false],
    // Nested conditions and `not` after a media type are conditions, not invalid.
    ["((min-width: 100px) or (max-width: 50px))", mediaEnv(), true],
    ["screen and not (min-width: 2000px)", mediaEnv(), true],
    // A value-first comparison, a spaced ratio value, and an invalid range pair.
    ["(600px <= width)", mediaEnv(), true],
    ["(1200px <= width)", mediaEnv(), false],
    ["(4 / 3 <= aspect-ratio)", mediaEnv(), true],
    ["(16 / 9 <= aspect-ratio)", mediaEnv(), false],
    ["(width = 1024px)", mediaEnv(), true],
    ["(400px < width > 100px)", mediaEnv(), false],
    ["(400px <= width = 1000px)", mediaEnv(), false],
    // Keyword features in a boolean context: true unless none or no-preference.
    ["(prefers-color-scheme)", mediaEnv(), true],
    ["(display-mode)", mediaEnv(), true],
    ["(update)", mediaEnv(), true],
    ["(scripting)", mediaEnv(), true],
    ["(color-gamut)", mediaEnv(), true],
    ["(overflow-block)", mediaEnv(), true],
    ["(inverted-colors)", mediaEnv(), false],
    ["(prefers-reduced-transparency)", mediaEnv(), false],
    // A keyword value the feature does not accept is unknown, so `not` stays unknown.
    ["(hover: banana)", mediaEnv(), false],
    ["not (hover: banana)", mediaEnv(), false],
    // WebKit's prefixed pixel-ratio features compare the device pixel ratio.
    ["(-webkit-device-pixel-ratio: 1)", mediaEnv(), true],
    ["(-webkit-device-pixel-ratio: 2)", mediaEnv(), false],
    ["(-webkit-min-device-pixel-ratio: 1)", mediaEnv(), true],
    ["(-webkit-min-device-pixel-ratio: 2)", mediaEnv(), false],
    ["(-webkit-min-device-pixel-ratio: 2)", mediaEnv({ getDpr: () => 2 }), true],
    ["(-webkit-max-device-pixel-ratio: 1)", mediaEnv(), true],
    ["(-webkit-max-device-pixel-ratio: 2)", mediaEnv({ getDpr: () => 2 }), true],
  ];

  it("evaluates media query lists", () => {
    for (const [query, env, expected] of cases) {
      expect(evaluateMediaQueryList(query, env), query).toBe(expected);
    }
  });

  it("refuses an over-long query list without parsing it", () => {
    const long = "screen and ".repeat(900) + "screen";
    expect(long.length).toBeGreaterThan(8192);
    expect(evaluateMediaQueryList(long, mediaEnv())).toBe(false);
    expect(evaluateMediaQueryList("screen and (min-width: 1px)", mediaEnv())).toBe(true);
    const list = createMatchMedia(mediaEnv()).matchMedia(long);
    expect(list.matches).toBe(false);
    expect(list.media).toBe("not all");
  });
});

describe("createMatchMedia", () => {
  it("notifies listeners when matches flips, and not while it stays the same", () => {
    let width = 1024;
    const controller = createMatchMedia(mediaEnv({ getWidth: () => width }));
    const list = controller.matchMedia("(min-width: 600px)");
    const seen: Idl.Event[] = [];
    const listener = (event: Idl.Event): void => {
      seen.push(event);
    };
    list.addListener(listener);
    width = 1200;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(0);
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

  it("accepts an EventListenerObject and deduplicates it", () => {
    let width = 1024;
    const controller = createMatchMedia(mediaEnv({ getWidth: () => width }));
    const list = controller.matchMedia("(min-width: 600px)");
    const seen: Idl.Event[] = [];
    const listener = {
      handleEvent(event: Idl.Event): void {
        seen.push(event);
      },
    };
    list.addListener(listener);
    list.addListener(listener);
    width = 400;
    controller.notifyEnvironmentChange();
    expect(seen).toHaveLength(1);
    list.removeListener(listener);
    width = 1024;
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

  it("treats null listeners as no-ops and validates the callback", () => {
    const list = createMatchMedia(mediaEnv()).matchMedia("screen");
    expect(() => list.addListener(null)).not.toThrow();
    expect(() => list.removeListener(null)).not.toThrow();
    expect(list.onchange).toBeNull();
    expect(() => Reflect.apply(list.addListener, list, [])).toThrow(TypeError);
    expect(() => Reflect.apply(list.removeListener, list, [])).toThrow(TypeError);
    expect(() => Reflect.apply(list.addListener, list, [5])).toThrow(TypeError);
  });
});

interface ListSurface<T> {
  readonly [index: number]: T | null;
  readonly length: number;
  item(index: number): T | null;
  [Symbol.iterator](): IterableIterator<T>;
}

// The two live list interfaces differ only in their item type, so one suite covers both.
function listCases<T>(
  label: string,
  ctor: Function,
  create: (source: () => readonly T[]) => ListSurface<T>,
  makeItem: (index: number) => T,
): void {
  describe(label, () => {
    it("reads a live backing array through indices and item()", () => {
      const items: T[] = [makeItem(0), makeItem(1)];
      const list = create(() => items);
      expect(list).toBeInstanceOf(ctor);
      expect(list.length).toBe(2);
      expect(list[0]).toBe(items[0]);
      expect(list[1]).toBe(items[1]);
      expect(list.item(0)).toBe(items[0]);
      expect(list.item(1)).toBe(items[1]);
      expect(list.item(99)).toBeNull();
      expect(list.item(-1)).toBeNull();
      expect([...list]).toEqual([items[0], items[1]]);
      expect(Object.keys(list)).toEqual(["0", "1"]);
      const added = makeItem(2);
      items.push(added);
      expect(list.length).toBe(3);
      expect(list[2]).toBe(added);
      expect(list.item(2)).toBe(added);
    });

    it("is read-only", () => {
      const list = create(() => [makeItem(0)]);
      expect(Reflect.set(list, 0, makeItem(1))).toBe(false);
      expect(Reflect.set(list, "length", 5)).toBe(false);
      expect(() => Object.assign(list, { 0: makeItem(1) })).toThrow(TypeError);
    });
  });
}

listCases<Idl.CSSRule>("CSSRuleList", CSSRuleList, createCSSRuleList, (index) =>
  fakeRule(`rule${index}`),
);
listCases<Idl.CSSStyleSheet>("StyleSheetList", StyleSheetList, createStyleSheetList, () =>
  fakeSheet(),
);

describe("CSSStyleProperties", () => {
  it("delegates cssFloat to the float property", () => {
    const { declaration, values } = makeDeclarationMock(CSSStyleProperties.prototype);
    declaration.cssFloat = "left";
    expect(values.get("float")).toBe("left");
    values.set("float", "right");
    expect(declaration.cssFloat).toBe("right");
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
  it("installs all 14 page descriptor accessors and delegates each to its CSS property", () => {
    for (const [jsName, cssName] of PAGE_DESCRIPTOR_CASES) {
      const descriptor = descriptorOf(CSSPageDescriptors.prototype, jsName);
      expect(descriptor.enumerable, jsName).toBe(true);
      expect(typeof descriptor.get, jsName).toBe("function");
      expect(typeof descriptor.set, jsName).toBe("function");
      expect(descriptor.get?.name, jsName).toBe(`get ${jsName}`);
      expect(descriptor.set?.name, jsName).toBe(`set ${jsName}`);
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
