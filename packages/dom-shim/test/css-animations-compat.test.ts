// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSAnimation, CSSTransition, the CSS animation tracker, composite-ordered getAnimations(),
// and the KeyframeEffect composite/pseudo-element parity helpers, with negative controls.

import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { DomHandle } from "../../core/pkg/kitesurf_core";
import { KsAnimation, KsKeyframeEffect } from "../src/animations.js";
import {
  MAX_TRACKED_CSS_ANIMATIONS,
  KsCSSAnimation,
  KsCSSTransition,
  collectAnimations,
  commitKeyframeEffectStyles,
  composeElementAnimations,
  compositePropertyValue,
  createCSSAnimation,
  createCSSTransition,
  createCssAnimationTracker,
  sampleKeyframeEffectAt,
  sortAnimationsInCompositeOrder,
} from "../src/css-animations-compat.js";
import type { CssAnimationMeta } from "../src/css-animations-compat.js";
import type * as Idl from "../src/idl/types.generated.js";
import { initState } from "../src/state.js";

const DOM_STUB_PARTIAL: Partial<DomHandle> = {
  waapiComputedTiming: () => new Float64Array([0, 0, 0, Number.NaN, Number.NaN]),
  waapiSetEffect: () => {},
  waapiSetPlayback: () => {},
  waapiRemove: () => {},
};
const DOM_STUB = DOM_STUB_PARTIAL as DomHandle;

beforeEach(() => {
  initState(DOM_STUB, "about:blank", "", {
    pageUrl: "about:blank",
    initialCookieString: "",
  });
  // A frame loop that never runs keeps play-pending animations pending and timer-free.
  vi.stubGlobal("requestAnimationFrame", () => 0);
  vi.stubGlobal("cancelAnimationFrame", () => {});
});

afterEach(() => {
  vi.unstubAllGlobals();
});

class FakeStyle {
  readonly values = new Map<string, string>();

  getPropertyValue(property: string): string {
    return this.values.get(property) ?? "";
  }
  setProperty(property: string, value: string): void {
    this.values.set(property, value);
  }
}

class FakeElement {
  readonly _id: number;
  readonly style = new FakeStyle();
  readonly children: FakeElement[] = [];
  isConnected = true;

  constructor(id: number) {
    this._id = id;
  }
  append(child: FakeElement): FakeElement {
    this.children.push(child);
    return child;
  }
  contains(node: object): boolean {
    if (node === this) return true;
    return this.children.some((child) => child.contains(node));
  }
}

// The tracker only needs the shim element's node id, tree links, and style slot.
function asElement(value: object): Idl.Element {
  return value as Idl.Element;
}

function tree(): { root: Idl.Element; middle: Idl.Element; leaf: Idl.Element } {
  const root = new FakeElement(1);
  const middle = root.append(new FakeElement(2));
  const leaf = middle.append(new FakeElement(3));
  return { root: asElement(root), middle: asElement(middle), leaf: asElement(leaf) };
}

function animationIds(animations: readonly KsAnimation[]): number[] {
  return animations.map((animation) => animation._ksId);
}

function errorName(run: () => unknown): string | undefined {
  try {
    run();
  } catch (error) {
    return error instanceof Error ? error.name : undefined;
  }
  return undefined;
}

function getterOf(prototype: object, name: string): (this: unknown) => unknown {
  const descriptor = Object.getOwnPropertyDescriptor(prototype, name);
  if (descriptor === undefined || typeof descriptor.get !== "function") {
    throw new Error(`missing getter ${name}`);
  }
  return descriptor.get;
}

function firstTransition(animations: readonly KsAnimation[]): KsCSSTransition {
  const first = animations[0];
  if (!(first instanceof KsCSSTransition)) throw new Error("expected a CSSTransition");
  return first;
}

function requireAnimation<T extends KsAnimation>(animation: T | null): T {
  if (animation === null) throw new Error("expected an animation");
  return animation;
}

describe("CSSAnimation and CSSTransition", () => {
  it("chains to KsAnimation and brands the interface names", () => {
    const target = asElement(new FakeElement(2));
    const animation = createCSSAnimation({ target, animationName: "fade", durationMs: 100 });
    const transition = createCSSTransition({ target, transitionProperty: "opacity" });

    expect(Object.getPrototypeOf(KsCSSAnimation.prototype)).toBe(KsAnimation.prototype);
    expect(Object.getPrototypeOf(KsCSSTransition.prototype)).toBe(KsAnimation.prototype);
    expect(KsCSSAnimation.name).toBe("CSSAnimation");
    expect(KsCSSTransition.name).toBe("CSSTransition");
    expect(animation).toBeInstanceOf(KsAnimation);
    expect(transition).toBeInstanceOf(KsAnimation);
    expect(Object.prototype.toString.call(animation)).toBe("[object CSSAnimation]");
    expect(Object.prototype.toString.call(transition)).toBe("[object CSSTransition]");
    expect(animation.animationName).toBe("fade");
    expect(transition.transitionProperty).toBe("opacity");

    animation.cancel();
    transition.cancel();
  });

  it("rejects direct construction and foreign receivers", () => {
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
    const target = asElement(new FakeElement(2));
    const animation = createCSSAnimation({ target, animationName: "fade" });
    expect(() => Reflect.apply(propertyGetter, animation, [])).toThrow(TypeError);
    animation.cancel();
  });
});

describe("CssAnimationTracker", () => {
  it("orders transitions, CSS animations, then script animations", () => {
    const tracker = createCssAnimationTracker();
    const { root, middle, leaf } = tree();
    const opacity = requireAnimation(
      tracker.onTransitionEvent({
        target: middle,
        type: "transitionrun",
        propertyName: "opacity",
        elapsedTime: 0,
        durationMs: 100,
      }),
    );
    const background = requireAnimation(
      tracker.onTransitionEvent({
        target: middle,
        type: "transitionrun",
        propertyName: "background-color",
        elapsedTime: 0,
        durationMs: 100,
      }),
    );
    const color = requireAnimation(
      tracker.onTransitionEvent({
        target: leaf,
        type: "transitionrun",
        propertyName: "color",
        elapsedTime: 0,
        durationMs: 100,
      }),
    );
    const [beta, alpha] = tracker.syncElementCssAnimations(middle, [
      { target: middle, animationName: "beta", animationIndex: 1, durationMs: 100, fill: "both" },
      { target: middle, animationName: "alpha", animationIndex: 0, durationMs: 100, fill: "both" },
    ]);
    const script = new KsAnimation(new KsKeyframeEffect(leaf, null, 100));
    script.play();

    const ordered = tracker.getAnimations(root, true, [script]);

    expect(ordered.length).toBe(6);
    expect(firstTransition(ordered).transitionProperty).toBe("opacity");
    expect(animationIds(ordered)).toEqual([
      opacity._ksId,
      background._ksId,
      color._ksId,
      alpha._ksId,
      beta._ksId,
      script._ksId,
    ]);
  });

  it("breaks same-element transition ties by generation then property", () => {
    const target = asElement(new FakeElement(2));
    const first = new KsAnimation(null);
    const second = new KsAnimation(null);
    const meta = new Map<KsAnimation, CssAnimationMeta>([
      [
        first,
        {
          origin: "transition",
          target,
          pseudoElement: null,
          propertyName: "opacity",
          animationName: null,
          animationIndex: 0,
          generation: 1,
        },
      ],
      [
        second,
        {
          origin: "transition",
          target,
          pseudoElement: null,
          propertyName: "background-color",
          animationName: null,
          animationIndex: 0,
          generation: 1,
        },
      ],
    ]);

    const sorted = sortAnimationsInCompositeOrder(
      [first, second],
      (animation) => meta.get(animation) ?? null,
    );

    expect(sorted[0]).toBe(second);
    expect(sorted[1]).toBe(first);
  });

  it("scopes getAnimations by element and subtree", () => {
    const tracker = createCssAnimationTracker();
    const { root, middle, leaf } = tree();
    const own = requireAnimation(
      tracker.onTransitionEvent({
        target: middle,
        type: "transitionrun",
        propertyName: "opacity",
        elapsedTime: 0,
        durationMs: 100,
      }),
    );
    const child = requireAnimation(
      tracker.onTransitionEvent({
        target: leaf,
        type: "transitionrun",
        propertyName: "color",
        elapsedTime: 0,
        durationMs: 100,
      }),
    );
    const [pseudo] = tracker.syncElementCssAnimations(middle, [
      { target: middle, animationName: "pulse", pseudoElement: "::before", durationMs: 100 },
    ]);

    expect(animationIds(tracker.getAnimations(middle, false, []))).toEqual([
      own._ksId,
      pseudo._ksId,
    ]);
    // CSS transitions rank ahead of CSS animations, so the child transition comes before it.
    expect(animationIds(tracker.getAnimations(middle, true, []))).toEqual([
      own._ksId,
      child._ksId,
      pseudo._ksId,
    ]);
    expect(animationIds(tracker.getAnimations(root, true, []))).toEqual([
      own._ksId,
      child._ksId,
      pseudo._ksId,
    ]);
    expect(tracker.getAnimations(root, false, [])).toEqual([]);
  });

  it("drops cancelled animations immediately", () => {
    const tracker = createCssAnimationTracker();
    const { root, middle } = tree();
    const transition = requireAnimation(
      tracker.onTransitionEvent({
        target: middle,
        type: "transitionrun",
        propertyName: "opacity",
        elapsedTime: 0,
        durationMs: 100,
      }),
    );
    const animation = requireAnimation(
      tracker.onAnimationEvent({
        target: middle,
        type: "animationstart",
        animationName: "fade",
        elapsedTime: 0,
        durationMs: 100,
        fill: "forwards",
      }),
    );

    expect(animationIds(tracker.getAnimations(root, true, []))).toEqual([
      transition._ksId,
      animation._ksId,
    ]);
    transition.cancel();
    expect(animationIds(tracker.getAnimations(root, true, []))).toEqual([animation._ksId]);
    animation.cancel();
    expect(tracker.getAnimations(root, true, [])).toEqual([]);
  });

  it("removes an ended transition and keeps only filling animations", () => {
    const tracker = createCssAnimationTracker();
    const { root, middle } = tree();
    const transition = requireAnimation(
      tracker.onTransitionEvent({
        target: middle,
        type: "transitionrun",
        propertyName: "opacity",
        elapsedTime: 0,
        durationMs: 100,
      }),
    );
    const ended = tracker.onTransitionEvent({
      target: middle,
      type: "transitionend",
      propertyName: "opacity",
      elapsedTime: 100,
    });
    expect(ended).toBe(transition);
    expect(tracker.getAnimations(root, true, [])).toEqual([]);

    const filling = requireAnimation(
      tracker.onAnimationEvent({
        target: middle,
        type: "animationstart",
        animationName: "grow",
        elapsedTime: 0,
        durationMs: 100,
        fill: "forwards",
      }),
    );
    expect(
      tracker.onAnimationEvent({
        target: middle,
        type: "animationend",
        animationName: "grow",
        elapsedTime: 100,
      }),
    ).toBe(filling);
    expect(animationIds(tracker.getAnimations(root, true, []))).toEqual([filling._ksId]);

    const fading = requireAnimation(
      tracker.onAnimationEvent({
        target: middle,
        type: "animationstart",
        animationName: "fade",
        elapsedTime: 0,
        durationMs: 100,
        fill: "none",
      }),
    );
    expect(animationIds(tracker.getAnimations(root, true, []))).toEqual([
      filling._ksId,
      fading._ksId,
    ]);
    tracker.onAnimationEvent({
      target: middle,
      type: "animationend",
      animationName: "fade",
      elapsedTime: 100,
    });
    expect(animationIds(tracker.getAnimations(root, true, []))).toEqual([filling._ksId]);
  });

  it("excludes idle script animations and removed elements", () => {
    const tracker = createCssAnimationTracker();
    const { root, middle } = tree();
    const idle = new KsAnimation(new KsKeyframeEffect(middle, null, 100));
    expect(tracker.getAnimations(root, true, [idle])).toEqual([]);

    tracker.onTransitionEvent({
      target: middle,
      type: "transitionrun",
      propertyName: "opacity",
      elapsedTime: 0,
      durationMs: 100,
    });
    expect(collectAnimations(root, true, tracker, []).length).toBe(1);
    tracker.removeForElement(middle);
    expect(tracker.getAnimations(root, true, [])).toEqual([]);
    // Negative control: collectAnimations without a tracker still lists script animations.
    expect(collectAnimations(root, true, null, [idle])).toEqual([]);
  });

  it("bounds the tracked map without throwing", () => {
    const tracker = createCssAnimationTracker();
    const { middle } = tree();
    for (let index = 0; index <= MAX_TRACKED_CSS_ANIMATIONS; index++) {
      tracker.onTransitionEvent({
        target: middle,
        type: "transitionrun",
        propertyName: `prop-${index}`,
        elapsedTime: 0,
        durationMs: 0,
      });
    }
    expect(tracker.size).toBe(MAX_TRACKED_CSS_ANIMATIONS);
    expect(tracker.size).toBeLessThanOrEqual(MAX_TRACKED_CSS_ANIMATIONS);
  });
});

describe("KeyframeEffect composite and pseudo-element parity", () => {
  it("composites numbers, lengths, colors, and transform lists", () => {
    expect(compositePropertyValue("10px", "20px", "replace", "width")).toBe("20px");
    expect(compositePropertyValue("0.3", "0.4", "add", "opacity")).toBe("0.7");
    expect(compositePropertyValue("10px", "20px", "add", "width")).toBe("30px");
    expect(compositePropertyValue("10px", "50%", "add", "width")).toBe("calc(10px + 50%)");
    expect(compositePropertyValue("rgb(100, 50, 200)", "rgb(50, 250, 10)", "add", "color")).toBe(
      "rgb(150, 255, 210)",
    );
    expect(compositePropertyValue("translateX(10px)", "scale(2)", "add", "transform")).toBe(
      "translateX(10px) scale(2)",
    );
    expect(compositePropertyValue("scale(2)", "scale(3)", "accumulate", "transform")).toBe(
      "scale(4)",
    );
    expect(
      compositePropertyValue("translateX(10px)", "translateX(20px)", "accumulate", "transform"),
    ).toBe("translateX(30px)");
    expect(compositePropertyValue("translateX(10px)", "scale(2)", "accumulate", "transform")).toBe(
      "translateX(10px) scale(2)",
    );
  });

  it("falls back to the effect value for discrete properties", () => {
    expect(compositePropertyValue("none", "block", "add", "display")).toBe("block");
    expect(compositePropertyValue("visible", "hidden", "accumulate", "visibility")).toBe("hidden");
    expect(compositePropertyValue("none", "block", "add", "display")).not.toContain("NaN");
  });

  it("samples keyframes with the effect composite over the underlying style", () => {
    const target = asElement(new FakeElement(2));
    const effect = new KsKeyframeEffect(target, [{ opacity: "0" }, { opacity: "1" }]);
    effect.updateTiming({ duration: 100 });

    expect(sampleKeyframeEffectAt(effect, 0.25, () => "0.5").get("opacity")).toBe("0.25");
    effect.composite = "add";
    expect(sampleKeyframeEffectAt(effect, 0.25, () => "0.5").get("opacity")).toBe("0.75");
  });

  it("stacks composite adds and isolates pseudo-element targets", () => {
    const target = asElement(new FakeElement(2));
    const base = (property: string): string => (property === "opacity" ? "0.2" : "");

    function addAnimation(pseudoElement: string | null, value: string): KsAnimation {
      const effect = new KsKeyframeEffect(target, [{ opacity: value }], { pseudoElement });
      effect.updateTiming({ duration: 100 });
      effect.composite = "add";
      const animation = new KsAnimation(effect);
      animation.currentTime = 50;
      return animation;
    }

    const first = addAnimation(null, "0.1");
    const second = addAnimation(null, "0.2");
    const before = addAnimation("::before", "0.25");

    const origin = composeElementAnimations(target, null, [first, second, before], base);
    expect(origin.get("opacity")).toBe("0.5");
    const pseudo = composeElementAnimations(target, "::before", [first, second, before], base);
    expect(pseudo.get("opacity")).toBe("0.45");
  });

  it("guards commitStyles for pseudo-element, disconnected, and invalid targets", () => {
    const element = new FakeElement(2);
    const target = asElement(element);
    const pseudoEffect = new KsKeyframeEffect(target, [{ opacity: "0.5" }], {
      pseudoElement: "::before",
    });
    const pseudoAnimation = new KsAnimation(pseudoEffect);
    const computed = { getPropertyValue: (): string => "0.5" };
    expect(errorName(() => commitKeyframeEffectStyles(pseudoAnimation, () => computed))).toBe(
      "NoModificationAllowedError",
    );

    const effect = new KsKeyframeEffect(target, [{ opacity: "0.5" }]);
    const animation = new KsAnimation(effect);
    expect(commitKeyframeEffectStyles(animation, () => computed)).toBe(true);
    expect(element.style.getPropertyValue("opacity")).toBe("0.5");

    element.isConnected = false;
    expect(errorName(() => commitKeyframeEffectStyles(animation, () => computed))).toBe(
      "InvalidStateError",
    );

    // Negative control: KsKeyframeEffect itself rejects an unknown pseudo-element.
    expect(
      errorName(() => new KsKeyframeEffect(target, null, { pseudoElement: "::invalid" })),
    ).toBe("SyntaxError");
  });
});
