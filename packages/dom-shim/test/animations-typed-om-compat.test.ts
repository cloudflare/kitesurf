// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Web Animations playback model and CSS Typed OM serialization, checked against the
// behaviours the web-animations and css-typed-om WPT suites assert.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import {
  CSSImageValue,
  CSSKeywordValue,
  CSSMathInvert,
  CSSMathMax,
  CSSMathMin,
  CSSMathNegate,
  CSSMathProduct,
  CSSMathSum,
  CSSStyleValue,
  CSSUnitValue,
  CSSUnparsedValue,
  CSSVariableReferenceValue,
  StylePropertyMap,
  createComputedStylePropertyMap,
} from "../src/css-typed-om.js";
import {
  KsAnimation,
  KsCSSAnimation,
  KsCSSTransition,
  KsKeyframeEffect,
  animationsFor,
} from "../src/animations.js";
import type * as Idl from "../src/idl/types.generated.js";
import { initState } from "../src/state.js";

// The shim reads the canonicalizer and the animation timing model from the host. Unit tests
// stand in for both: a property table for the first and a no-progress sample for the second.
const TEST_PROPERTIES = new Set([
  "background-image",
  "border-bottom-width",
  "border-top-width",
  "color",
  "filter",
  "margin",
  "margin-bottom",
  "margin-left",
  "margin-right",
  "margin-top",
  "opacity",
  "width",
  "will-change",
]);

function canonicalizeInlineStyle(css: string): Array<{ name: string; value: string }> {
  const colon = css.indexOf(":");
  if (colon < 0) return [];
  const name = css.slice(0, colon).trim().toLowerCase();
  const value = css.slice(colon + 1).trim();
  if (!value || !TEST_PROPERTIES.has(name)) return [];
  return [{ name, value }];
}

const DOM_STUB_PARTIAL: Partial<DomHandle> = {
  waapiComputedTiming: () => new Float64Array([3, 0, 0, Number.NaN, Number.NaN]),
};
const DOM_STUB = DOM_STUB_PARTIAL as DomHandle;

beforeEach(() => {
  initState(DOM_STUB, "about:blank", "", {
    pageUrl: "about:blank",
    initialCookieString: "",
    canonicalizeInlineStyle,
  });
  // Pending play/pause tasks fall back to the task scheduler when no frame loop exists.
  vi.stubGlobal("requestAnimationFrame", undefined);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

function errorName(run: () => unknown): string | undefined {
  try {
    run();
  } catch (error) {
    return error instanceof Error ? error.name : undefined;
  }
  return undefined;
}

function animationWith(duration: number): KsAnimation {
  return new KsAnimation(new KsKeyframeEffect(null, null, duration));
}

function getterOf(prototype: object, name: string): (this: unknown) => unknown {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
  if (descriptor === undefined || typeof descriptor.get !== "function") {
    throw new Error(`missing getter ${name}`);
  }
  return descriptor.get;
}

function animationIds(animations: readonly KsAnimation[]): number[] {
  return animations.map((animation) => animation._ksId);
}

// getAnimations() reads a shim element's node id and tree links.
class FakeElement {
  readonly _id: number;
  readonly children: FakeElement[] = [];

  constructor(id: number) {
    this._id = id;
  }
  append(child: FakeElement): FakeElement {
    this.children.push(child);
    return child;
  }
  contains(node: object): boolean {
    return node === this || this.children.some((child) => child.contains(node));
  }
}

function asElement(value: object): Idl.Element {
  return value as Idl.Element;
}

const MARGIN_LONGHANDS = ["margin-top", "margin-right", "margin-bottom", "margin-left"] as const;

class FakeDeclaration {
  #values = new Map<string, string>();

  get cssText(): string {
    return [...this.#values].map(([name, value]) => `${name}: ${value}`).join("; ");
  }
  set cssText(text: string) {
    this.#values.clear();
    if (text.trim()) this.setProperty("css-text", text);
  }
  get length(): number {
    return this.#values.size;
  }
  item(index: number): string {
    return [...this.#values.keys()][index] ?? "";
  }
  getPropertyValue(name: string): string {
    return this.#values.get(name) ?? "";
  }
  setProperty(name: string, value: string): void {
    this.#values.set(name, value);
    if (name === "margin") for (const side of MARGIN_LONGHANDS) this.#values.set(side, value);
  }
  removeProperty(name: string): string {
    const previous = this.getPropertyValue(name);
    this.#values.delete(name);
    if (name === "margin") for (const side of MARGIN_LONGHANDS) this.#values.delete(side);
    return previous;
  }
  *[Symbol.iterator](): IterableIterator<string> {
    yield* [...this.#values.keys()];
  }
}

describe("Web Animations playback model", () => {
  it("stays play-pending until the ready promise settles", async () => {
    const animation = animationWith(100);
    animation.play();

    expect(animation.pending).toBe(true);
    expect(animation.playState).toBe("running");
    expect(animation.startTime).toBeNull();
    expect(animation.currentTime).toBe(0);

    await animation.ready;

    expect(animation.pending).toBe(false);
    expect(animation.startTime).not.toBeNull();
    expect(animation.playState).toBe("running");
  });

  it("reports finished for a play-pending zero-length animation", () => {
    const animation = animationWith(0);
    animation.play();

    expect(animation.pending).toBe(true);
    expect(animation.playState).toBe("finished");
    animation.cancel();
  });

  it("creates a ready promise for pause and reuses it when play aborts the pause", async () => {
    const animation = animationWith(100);
    animation.play();
    await animation.ready;
    const settled = animation.ready;

    animation.pause();
    expect(animation.ready).not.toBe(settled);
    const pausing = animation.ready;
    expect(animation.pending).toBe(true);
    expect(animation.playState).toBe("paused");
    // A pause task does not clear the start time until it commits.
    expect(animation.startTime).not.toBeNull();

    animation.play();
    expect(animation.ready).toBe(pausing);
    expect(animation.pending).toBe(true);

    await animation.ready;

    expect(animation.pending).toBe(false);
    expect(animation.playState).toBe("running");
    expect(animation.startTime).not.toBeNull();
  });

  it("clears the start time once a pause commits", async () => {
    const animation = animationWith(100);
    animation.play();
    await animation.ready;

    animation.pause();
    await animation.ready;

    expect(animation.startTime).toBeNull();
    expect(animation.playState).toBe("paused");
    expect(animation.pending).toBe(false);
  });

  it("rejects ready and finished with AbortError when cancelled while pending", async () => {
    const animation = animationWith(100);
    animation.play();
    const ready = animation.ready;
    const finished = animation.finished;

    animation.cancel();

    await expect(ready).rejects.toMatchObject({ name: "AbortError" });
    await expect(finished).rejects.toMatchObject({ name: "AbortError" });
    expect(animation.ready).not.toBe(ready);
    expect(animation.finished).not.toBe(finished);
    await expect(animation.ready).resolves.toBe(animation);
  });

  it("reports the computed timing an effect alone starts from", () => {
    const zeroLength = new KsKeyframeEffect(null, null, 0);
    zeroLength.updateTiming({ iterations: Infinity });
    const timing = zeroLength.getComputedTiming();

    expect(timing.startTime).toBe(0);
    // Negative control: 0 * Infinity is NaN, but a zero-length effect has no active time.
    expect(timing.activeDuration).toBe(0);
    expect(Number.isNaN(timing.activeDuration)).toBe(false);
    expect(timing.endTime).toBe(0);
    expect(new KsKeyframeEffect(null, null, 100).getComputedTiming().activeDuration).toBe(100);
  });

  it("never reads non-animatable keyframe properties", () => {
    const indexed: string[] = [];
    new KsKeyframeEffect(null, {
      get animationDelay(): string {
        indexed.push("animationDelay");
        return "1s";
      },
      get transition(): string {
        indexed.push("transition");
        return "none";
      },
      get opacity(): string {
        indexed.push("opacity");
        return "0.5";
      },
    });
    expect(indexed).toEqual(["opacity"]);

    const sequenced: string[] = [];
    new KsKeyframeEffect(null, [
      {
        get animationDelay(): string {
          sequenced.push("animationDelay");
          return "1s";
        },
        get opacity(): string {
          sequenced.push("opacity");
          return "0.5";
        },
      },
    ]);
    expect(sequenced).toEqual(["opacity"]);
  });

  it("applies updatePlaybackRate through a pending play task", async () => {
    const animation = animationWith(1000);
    animation.play();
    await animation.ready;

    animation.updatePlaybackRate(2);
    expect(animation.pending).toBe(true);
    expect(animation.playbackRate).toBe(1);

    await animation.ready;

    expect(animation.playbackRate).toBe(2);
    expect(animation.pending).toBe(false);
  });

  it("normalizes pseudo-elements and rejects invalid ones", () => {
    const effect = new KsKeyframeEffect(null, null, { pseudoElement: ":before" });
    expect(effect.pseudoElement).toBe("::before");
    expect(new KsKeyframeEffect(effect).pseudoElement).toBe("::before");

    effect.pseudoElement = "::placeHOLDER";
    expect(effect.pseudoElement).toBe("::placeholder");
    effect.pseudoElement = "::highlight(camelCase)";
    expect(effect.pseudoElement).toBe("::highlight(camelCase)");

    expect(errorName(() => new KsKeyframeEffect(null, null, { pseudoElement: ":hover" }))).toBe(
      "SyntaxError",
    );
    expect(errorName(() => (effect.pseudoElement = "before"))).toBe("SyntaxError");
    expect(errorName(() => (effect.pseudoElement = "::abc"))).toBe("SyntaxError");
  });
});

describe("CSSAnimation and CSSTransition interfaces", () => {
  it("chain to Animation and brand their interface names", () => {
    expect(Object.getPrototypeOf(KsCSSAnimation.prototype)).toBe(KsAnimation.prototype);
    expect(Object.getPrototypeOf(KsCSSTransition.prototype)).toBe(KsAnimation.prototype);
    expect(KsCSSAnimation.name).toBe("CSSAnimation");
    expect(KsCSSTransition.name).toBe("CSSTransition");
    expect(KsCSSAnimation.length).toBe(0);
    expect(KsCSSTransition.length).toBe(0);
    expect(Object.prototype.toString.call(KsCSSAnimation.prototype)).toBe("[object CSSAnimation]");
    expect(Object.prototype.toString.call(KsCSSTransition.prototype)).toBe(
      "[object CSSTransition]",
    );
    // animationName is a getter-only accessor.
    expect(Object.getOwnPropertyDescriptor(KsCSSAnimation.prototype, "animationName")?.set).toBe(
      undefined,
    );
  });

  it("reject construction and foreign receivers", () => {
    expect(() => new KsCSSAnimation()).toThrow(new TypeError("Illegal constructor"));
    expect(() => new KsCSSTransition()).toThrow(new TypeError("Illegal constructor"));

    const nameGetter = getterOf(KsCSSAnimation.prototype, "animationName");
    const propertyGetter = getterOf(KsCSSTransition.prototype, "transitionProperty");
    const plainAnimation = new KsAnimation(null);
    expect(() => Reflect.apply(nameGetter, plainAnimation, [])).toThrow(
      new TypeError("Illegal invocation"),
    );
    expect(() => Reflect.apply(propertyGetter, plainAnimation, [])).toThrow(
      new TypeError("Illegal invocation"),
    );
    // Negative control: a CSSAnimation receiver is still not a CSSTransition receiver.
    expect(() => Reflect.apply(propertyGetter, KsCSSAnimation.prototype, [])).toThrow(TypeError);
  });
});

describe("getAnimations() over script animations", () => {
  it("lists relevant script animations in creation order, scoped by element and subtree", () => {
    const root = new FakeElement(1);
    const middle = root.append(new FakeElement(2));
    const leaf = middle.append(new FakeElement(3));
    const onRoot = new KsAnimation(new KsKeyframeEffect(asElement(root), null, 100));
    const onLeaf = new KsAnimation(new KsKeyframeEffect(asElement(leaf), null, 100));
    onRoot.play();
    onLeaf.play();
    const idle = new KsAnimation(new KsKeyframeEffect(asElement(leaf), null, 100));

    expect(animationIds(animationsFor(asElement(root), false))).toEqual([onRoot._ksId]);
    expect(animationIds(animationsFor(asElement(middle), true))).toEqual([onLeaf._ksId]);
    expect(animationIds(animationsFor(asElement(root), true))).toEqual([
      onRoot._ksId,
      onLeaf._ksId,
    ]);
    expect(animationIds(animationsFor(asElement(root), true))).not.toContain(idle._ksId);

    // A reversed animation that finished at its start draws nothing, even though the
    // playback model keeps it listed as live.
    const reversed = new KsAnimation(new KsKeyframeEffect(asElement(leaf), null, 100));
    reversed.playbackRate = -1;
    reversed.play();
    reversed.finish();
    expect(reversed.playState).toBe("finished");
    expect(animationIds(animationsFor(asElement(root), true))).toEqual([
      onRoot._ksId,
      onLeaf._ksId,
    ]);
  });
});

describe("CSSUnparsedValue", () => {
  it("appends through the indexed setter and keeps length in sync", () => {
    const value = new CSSUnparsedValue([" "]);
    expect(value.length).toBe(1);

    value[1] = new CSSVariableReferenceValue("--A");
    expect(value.length).toBe(2);
    expect(value[1]).toBeInstanceOf(CSSVariableReferenceValue);

    value[2] = "lemon";
    expect(value.length).toBe(3);
    expect(value[2]).toBe("lemon");
  });

  it("rejects out-of-range and invalid members, and reads past the end as undefined", () => {
    const value = new CSSUnparsedValue(["foo", "bar"]);

    expect(value[3]).toBeUndefined();
    expect(value[-1]).toBeUndefined();
    expect(() => {
      value[3] = "x";
    }).toThrow(RangeError);
    expect(value.length).toBe(2);
    // Negative control: a string is a valid member, a number is not.
    expect(() => Reflect.set(value, "0", 123)).toThrow(TypeError);
    expect(value[0]).toBe("foo");
  });

  it("separates tokens that would otherwise fuse", () => {
    expect(new CSSUnparsedValue(["lem", "on", "ade"]).toString()).toBe("lem/**/on/**/ade");
    expect(new CSSUnparsedValue(["bar", new CSSVariableReferenceValue("--foo")]).toString()).toBe(
      "bar/**/var(--foo)",
    );
    expect(
      new CSSUnparsedValue([
        "foo",
        "bar ",
        new CSSVariableReferenceValue(
          "--A",
          new CSSUnparsedValue(["baz ", new CSSVariableReferenceValue("--B"), "lemon"]),
        ),
        new CSSVariableReferenceValue("--C", new CSSUnparsedValue(["ade"])),
      ]).toString(),
    ).toBe("foo/**/bar var(--A,baz var(--B)lemon)var(--C,ade)");
  });

  it("serializes a variable reference without a space after the comma", () => {
    const reference = new CSSVariableReferenceValue(
      "--A",
      new CSSUnparsedValue([new CSSVariableReferenceValue("--B")]),
    );
    expect(reference.toString()).toBe("var(--A,var(--B))");
    // A name read back from CSSOM keeps its escape; a raw comma is escaped on the way out.
    expect(new CSSVariableReferenceValue("--a\\,fail").toString()).toBe("var(--a\\,fail)");
    expect(new CSSVariableReferenceValue("--a,b").toString()).toBe("var(--a\\,b)");
  });
});

describe("CSS Typed OM serialization", () => {
  it("escapes keyword values while the value getter stays raw", () => {
    const keyword = new CSSKeywordValue(" Hello World");
    expect(keyword.toString()).toBe("\\ Hello\\ World");
    expect(keyword.value).toBe(" Hello World");
    expect(new CSSKeywordValue("3").toString()).toBe("\\33 ");
    expect(new CSSKeywordValue("auto").toString()).toBe("auto");
  });

  it("serializes nested math without redundant calc() wrappers", () => {
    expect(new CSSMathSum(1, 2).toString()).toBe("calc(1 + 2)");
    expect(new CSSMathSum(1).toString()).toBe("calc(1)");
    expect(new CSSMathMax(new CSSMathSum(1, 2), 3).toString()).toBe("max(1 + 2, 3)");
    expect(new CSSMathMin(new CSSMathSum(1, 2), 3).toString()).toBe("min(1 + 2, 3)");
    expect(new CSSMathSum(new CSSMathSum(1, 2), 3).toString()).toBe("calc((1 + 2) + 3)");
    expect(new CSSMathProduct(new CSSMathSum(1, 2), 3).toString()).toBe("calc((1 + 2) * 3)");
    expect(new CSSMathSum(new CSSMathNegate(1), 2, 3).toString()).toBe("calc((-1) + 2 + 3)");
    expect(new CSSMathNegate(1).toString()).toBe("calc(-1)");
    expect(new CSSMathProduct(new CSSMathNegate(1)).toString()).toBe("calc((-1))");
    expect(new CSSMathSum(1, new CSSMathNegate(2), 3).toString()).toBe("calc(1 - 2 + 3)");
    expect(new CSSMathProduct(1, 2, 3).toString()).toBe("calc(1 * 2 * 3)");
    expect(new CSSMathProduct(new CSSMathInvert(1), 2, 3).toString()).toBe("calc((1 / 1) * 2 * 3)");
    expect(new CSSMathProduct(1, new CSSMathInvert(2), 3).toString()).toBe("calc(1 / 2 * 3)");
    expect(new CSSMathProduct(new CSSMathProduct(1, 2), 3).toString()).toBe("calc((1 * 2) * 3)");
    expect(new CSSMathInvert(1).toString()).toBe("calc(1 / 1)");
    expect(new CSSMathSum(new CSSMathInvert(1)).toString()).toBe("calc((1 / 1))");
  });

  it("reifies gradient values as CSSImageValue", () => {
    expect(CSSStyleValue.parse("background-image", "linear-gradient(red, orange)")).toBeInstanceOf(
      CSSImageValue,
    );
    expect(CSSStyleValue.parse("background-image", 'url("a.png")')).toBeInstanceOf(CSSImageValue);
  });

  it("keeps the whitespace a var() fallback starts with", () => {
    const parsed = CSSStyleValue.parse("color", "var(--A, 1em)");
    if (!(parsed instanceof CSSUnparsedValue)) throw new Error("expected a CSSUnparsedValue");
    expect(parsed.length).toBe(1);
    const reference = parsed[0];
    if (!(reference instanceof CSSVariableReferenceValue)) throw new Error("expected a variable");
    expect(reference.variable).toBe("--A");
    expect(reference.fallback?.toString()).toBe(" 1em");

    const nested = CSSStyleValue.parse("margin", "var(--A, var(--B))");
    if (!(nested instanceof CSSUnparsedValue)) throw new Error("expected a CSSUnparsedValue");
    const nestedReference = nested[0];
    if (!(nestedReference instanceof CSSVariableReferenceValue)) {
      throw new Error("expected a variable");
    }
    expect(nestedReference.fallback?.toString()).toBe(" var(--B)");

    expect(CSSStyleValue.parse("color", "calc(42px + var(--foo, 15em))").toString()).toBe(
      "calc(42px + var(--foo, 15em))",
    );
  });

  it("reifies border width keywords to pixels", () => {
    expect(CSSStyleValue.parse("border-top-width", "thin").toString()).toBe("1px");
    expect(CSSStyleValue.parse("border-top-width", "medium").toString()).toBe("3px");
    expect(CSSStyleValue.parse("border-top-width", "thick").toString()).toBe("5px");
  });
});

describe("StylePropertyMap lists and shorthands", () => {
  it("joins space-separated lists with spaces and comma lists with commas", () => {
    const declaration = new FakeDeclaration();
    const map = new StylePropertyMap(() => declaration);

    map.append("filter", "blur(1px)", "grayscale(1)");
    expect(declaration.getPropertyValue("filter")).toBe("blur(1px) grayscale(1)");
    map.append("filter", "invert(1) opacity(0.5)");
    expect(declaration.getPropertyValue("filter")).toBe(
      "blur(1px) grayscale(1) invert(1) opacity(0.5)",
    );
    // Unsupported filter values reify as a single unsplit CSSStyleValue in getAll().
    expect(map.getAll("filter").length).toBe(1);

    // Negative control: comma-separated lists keep the comma separator.
    const images = new FakeDeclaration();
    const imageMap = new StylePropertyMap(() => images);
    imageMap.append("background-image", "url(a.png)", "url(b.png)");
    expect(images.getPropertyValue("background-image")).toBe("url(a.png), url(b.png)");
    expect(imageMap.getAll("background-image").length).toBe(2);

    // will-change is a comma-separated list, unlike filter.
    const changes = new FakeDeclaration();
    const changeMap = new StylePropertyMap(() => changes);
    changeMap.append("will-change", "transform", "opacity");
    expect(changes.getPropertyValue("will-change")).toBe("transform, opacity");
    // Unsupported will-change values reify as a single unsplit CSSStyleValue in getAll().
    expect(changeMap.getAll("will-change").length).toBe(1);
  });

  it("rejects appending to a value that is not a list", () => {
    const declaration = new FakeDeclaration();
    declaration.setProperty("filter", "none");
    const map = new StylePropertyMap(() => declaration);
    expect(() => map.append("filter", "blur(1px)")).toThrow(TypeError);
    expect(declaration.getPropertyValue("filter")).toBe("none");
  });

  it("deletes a shorthand together with its longhands and cached values", () => {
    const declaration = new FakeDeclaration();
    const map = new StylePropertyMap(() => declaration);
    map.set("margin", new CSSUnitValue(10, "px"));

    expect(map.get("margin")?.toString()).toBe("10px");
    expect(declaration.getPropertyValue("margin-top")).toBe("10px");

    map.delete("margin");

    for (const name of ["margin", ...MARGIN_LONGHANDS]) {
      expect(declaration.getPropertyValue(name)).toBe("");
      expect(map.get(name)).toBeUndefined();
    }

    // Negative control: deleting one longhand leaves its siblings alone.
    const longhandDeclaration = new FakeDeclaration();
    longhandDeclaration.setProperty("margin", "10px");
    const longhandMap = new StylePropertyMap(() => longhandDeclaration);
    longhandMap.delete("margin-top");
    expect(longhandDeclaration.getPropertyValue("margin-top")).toBe("");
    expect(longhandDeclaration.getPropertyValue("margin-left")).toBe("10px");
  });

  it("enumerates a computed map over the declaration's own iterator", () => {
    const declaration = new FakeDeclaration();
    declaration.setProperty("opacity", "0.5");
    declaration.setProperty("--token", "auto");
    const map = createComputedStylePropertyMap({}, () => declaration);

    expect([...map.keys()]).toEqual(["opacity", "--token"]);
    expect(map.get("--token")?.toString()).toBe("auto");
    expect(map.size).toBe(2);
  });
});
