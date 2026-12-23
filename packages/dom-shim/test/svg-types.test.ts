// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import {
  SVGAngle,
  SVGAnimatedAngle,
  SVGAnimatedBoolean,
  SVGAnimatedEnumeration,
  SVGAnimatedInteger,
  SVGAnimatedLength,
  SVGAnimatedLengthList,
  SVGAnimatedNumber,
  SVGAnimatedNumberList,
  SVGAnimatedPreserveAspectRatio,
  SVGAnimatedRect,
  SVGAnimatedString,
  SVGAnimatedTransformList,
  SVGLength,
  SVGPreserveAspectRatio,
  SVGTransform,
  SVGUnitTypes,
  svgAnimatedAngle,
  svgAnimatedEnumeration,
  svgAnimatedLength,
  svgAnimatedLengthList,
  svgAnimatedNumber,
  svgAnimatedNumberList,
  svgAnimatedPreserveAspectRatio,
  svgAnimatedRect,
  svgAnimatedString,
  svgAnimatedTransformList,
} from "../src/element/svg-types.js";

// The module only sees the content-attribute contract, so the tests use a host with the same
// getAttribute/setAttribute surface as Element. Wiring the types onto real elements is step 2.
class AttributeHost {
  readonly attributes = new Map<string, string>();
  parentNode: unknown = null;
  getAttribute(name: string): string | null {
    return this.attributes.get(name) ?? null;
  }
  setAttribute(name: string, value: string): void {
    this.attributes.set(name, String(value));
  }
}

const thrownName = (fn: () => void): string => {
  try {
    fn();
  } catch (error) {
    return error instanceof DOMException ? error.name : String(error);
  }
  throw new Error("expected the call to throw");
};

const ENUMERATION = {
  initial: 1,
  keywords: ["normal", "screen"],
};

describe("animated interface objects", () => {
  it("rejects construction of every SVGAnimated* interface", () => {
    const interfaces = [
      SVGAnimatedBoolean,
      SVGAnimatedEnumeration,
      SVGAnimatedInteger,
      SVGAnimatedNumber,
      SVGAnimatedString,
      SVGAnimatedLength,
      SVGAnimatedAngle,
      SVGAnimatedRect,
      SVGAnimatedPreserveAspectRatio,
      SVGAnimatedLengthList,
      SVGAnimatedNumberList,
      SVGAnimatedTransformList,
    ];
    for (const interfaceObject of interfaces) {
      expect(() => Reflect.construct(interfaceObject, [])).toThrow(TypeError);
    }
    expect(() => new SVGAnimatedString()).toThrow(TypeError);
    expect(() => new SVGAnimatedEnumeration()).toThrow(TypeError);
  });
});

describe("object-valued animated values", () => {
  it("keeps baseVal and animVal distinct and backed by the content attribute", () => {
    const host = new AttributeHost();
    host.setAttribute("x", "10");
    host.setAttribute("orient", "45");
    host.setAttribute("viewBox", "1 2 3 4");
    host.setAttribute("preserveAspectRatio", "xMidYMid meet");
    host.setAttribute("rotate", "10 20");
    host.setAttribute("transform", "translate(1,2) translate(3,4)");

    expect(svgAnimatedLength(host, "x").baseVal).not.toBe(svgAnimatedLength(host, "x").animVal);
    expect(svgAnimatedAngle(host, "orient").baseVal).not.toBe(
      svgAnimatedAngle(host, "orient").animVal,
    );
    expect(svgAnimatedRect(host, "viewBox").baseVal).not.toBe(
      svgAnimatedRect(host, "viewBox").animVal,
    );
    expect(svgAnimatedPreserveAspectRatio(host, "preserveAspectRatio").baseVal).not.toBe(
      svgAnimatedPreserveAspectRatio(host, "preserveAspectRatio").animVal,
    );
    expect(svgAnimatedLengthList(host, "x").baseVal).not.toBe(
      svgAnimatedLengthList(host, "x").animVal,
    );
    expect(svgAnimatedNumberList(host, "rotate").baseVal).not.toBe(
      svgAnimatedNumberList(host, "rotate").animVal,
    );
    expect(svgAnimatedTransformList(host, "transform").baseVal).not.toBe(
      svgAnimatedTransformList(host, "transform").animVal,
    );

    const length = svgAnimatedLength(host, "x");
    expect(length.baseVal).toBeInstanceOf(SVGLength);
    expect(length.baseVal.value).toBe(10);
    length.baseVal.value = 20;
    expect(host.getAttribute("x")).toBe("20");

    const rect = svgAnimatedRect(host, "viewBox");
    expect(rect.baseVal.x).toBe(1);
    expect(rect.animVal.width).toBe(3);
    rect.baseVal.x = 5;
    expect(host.getAttribute("viewBox")).toBe("5 2 3 4");

    expect(svgAnimatedAngle(host, "orient").baseVal).toBeInstanceOf(SVGAngle);
    expect(svgAnimatedPreserveAspectRatio(host, "preserveAspectRatio").baseVal).toBeInstanceOf(
      SVGPreserveAspectRatio,
    );
    const numbers = svgAnimatedNumberList(host, "rotate");
    expect(numbers.baseVal.numberOfItems).toBe(2);
    expect(numbers.baseVal.getItem(1).value).toBe(20);
    const transforms = svgAnimatedTransformList(host, "transform");
    expect(transforms.baseVal.getItem(0)).toBeInstanceOf(SVGTransform);
    expect(transforms.baseVal.getItem(1).matrix.e).toBe(3);

    expect(thrownName(() => (svgAnimatedLength(host, "x").animVal.value = 20))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("x")).toBe("20");
    expect(thrownName(() => (svgAnimatedRect(host, "viewBox").animVal.x = 5))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("viewBox")).toBe("5 2 3 4");
    expect(
      thrownName(
        () => (svgAnimatedPreserveAspectRatio(host, "preserveAspectRatio").animVal.align = 4),
      ),
    ).toBe("NoModificationAllowedError");
    expect(host.getAttribute("preserveAspectRatio")).toBe("xMidYMid meet");
    const readonlyNumbers = svgAnimatedNumberList(host, "rotate");
    expect(thrownName(() => readonlyNumbers.animVal.clear())).toBe("NoModificationAllowedError");
    expect(thrownName(() => (readonlyNumbers.animVal.getItem(0).value = 5))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("rotate")).toBe("10 20");
    expect(thrownName(() => transforms.animVal.getItem(0).setTranslate(3, 4))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("transform")).toBe("translate(1,2) translate(3,4)");
  });
});

describe("SameObject identity and lists", () => {
  it("keeps wrappers, values, items and list mutations consistent", () => {
    const host = new AttributeHost();
    host.setAttribute("x", "10");
    host.setAttribute("rotate", "1 2");
    host.setAttribute("transform", "translate(1,2) translate(3,4)");

    const length = svgAnimatedLength(host, "x");
    const base = length.baseVal;
    const anim = length.animVal;
    const numbers = svgAnimatedNumberList(host, "rotate");
    const numbersBase = numbers.baseVal;
    const numbersAnim = numbers.animVal;
    const transformList = svgAnimatedTransformList(host, "transform").baseVal;
    const item = transformList.getItem(0);
    host.setAttribute("x", "20");
    host.setAttribute("rotate", "3 4");
    host.setAttribute("transform", "translate(5,6) translate(7,8)");

    expect(svgAnimatedLength(host, "x")).toBe(length);
    expect(length.baseVal).toBe(base);
    expect(length.animVal).toBe(anim);
    expect(base.value).toBe(20);
    expect(anim.value).toBe(20);
    expect(svgAnimatedNumberList(host, "rotate")).toBe(numbers);
    expect(numbers.baseVal).toBe(numbersBase);
    expect(numbers.animVal).toBe(numbersAnim);
    expect(numbersBase.getItem(0)).toBe(numbersBase.getItem(0));
    expect(numbersAnim.getItem(0)).toBe(numbersAnim.getItem(0));
    expect(numbersBase.getItem(0)).not.toBe(numbersAnim.getItem(0));
    expect(transformList.getItem(0)).toBe(item);
    expect(item.matrix.e).toBe(5);
    expect(item.matrix).toBe(item.matrix);

    const listHost = new AttributeHost();
    listHost.setAttribute("rotate", "1 2 3");
    const list = svgAnimatedNumberList(listHost, "rotate").baseVal;
    expect(list.length).toBe(3);
    expect(list.numberOfItems).toBe(3);
    expect(list[1]).toBe(list.getItem(1));
    expect([...list].map((entry) => entry.value)).toEqual([1, 2, 3]);
    list[1] = list.getItem(2);
    expect(listHost.getAttribute("rotate")).toBe("1 3 3");
    list.appendItem(list.getItem(0));
    expect(listHost.getAttribute("rotate")).toBe("1 3 3 1");
    const first = list.getItem(0);
    const removed = list.removeItem(0);
    expect(removed.value).toBe(1);
    expect(list.length).toBe(3);
    expect(listHost.getAttribute("rotate")).toBe("3 3 1");
    expect(list.getItem(0)).not.toBe(first);
    expect(list.getItem(0).value).toBe(3);
    list.clear();
    expect(list.length).toBe(0);
    expect(listHost.getAttribute("rotate")).toBe("");

    const detachHost = new AttributeHost();
    detachHost.setAttribute("rotate", "1 2 3");
    const detachList = svgAnimatedNumberList(detachHost, "rotate").baseVal;
    const truncated = detachList.getItem(2);
    const animList = svgAnimatedNumberList(detachHost, "rotate").animVal;
    const truncatedAnim = animList.getItem(2);
    detachHost.setAttribute("rotate", "4 5");
    expect(truncated.value).toBe(3);
    truncated.value = 42;
    expect(truncated.value).toBe(42);
    expect(detachList.getItem(0).value).toBe(4);
    expect(detachHost.getAttribute("rotate")).toBe("4 5");
    truncatedAnim.value = 42;
    expect(truncatedAnim.value).toBe(42);
    expect(detachHost.getAttribute("rotate")).toBe("4 5");
  });
});

describe("strict parsing", () => {
  it("parses <number> strictly with CSS whitespace and signs", () => {
    const host = new AttributeHost();
    const value = svgAnimatedNumber(host, "slope", 1);
    for (const invalid of ["", "5px", "12abc", "5.", "--3", "-", "3 4"]) {
      host.setAttribute("slope", "7");
      expect(value.baseVal).toBe(7);
      host.setAttribute("slope", invalid);
      expect(value.baseVal).toBe(1);
      expect(host.getAttribute("slope")).toBe(invalid);
    }
    for (const accepted of [" 5 ", "\n5\n", "\t5\t"]) {
      host.setAttribute("slope", accepted);
      expect(value.baseVal).toBe(5);
    }
    host.setAttribute("slope", "+5");
    expect(value.baseVal).toBe(5);
    host.setAttribute("slope", ".5");
    expect(value.baseVal).toBe(0.5);
    host.setAttribute("rotate", "1");
    const number = svgAnimatedNumberList(host, "rotate").baseVal.getItem(0);
    expect(() => {
      number.value = 3.402824e38;
    }).toThrow(TypeError);
    expect(() => {
      number.value = -3.402824e38;
    }).toThrow(TypeError);
    expect(() => {
      svgAnimatedNumber(host, "slope").baseVal = Infinity;
    }).toThrow(TypeError);
  });

  it("parses <enum> and string values strictly", () => {
    const host = new AttributeHost();
    const value = svgAnimatedEnumeration(host, "mode", ENUMERATION);
    host.setAttribute("mode", "screen");
    expect(value.baseVal).toBe(2);
    expect(value.animVal).toBe(2);
    value.baseVal = 2;
    expect(host.getAttribute("mode")).toBe("screen");
    host.setAttribute("mode", "Screen");
    expect(value.baseVal).toBe(1);
    expect(host.getAttribute("mode")).toBe("Screen");
    host.setAttribute("mode", "screen");
    for (const invalid of [0, 3, -1]) {
      expect(() => (value.baseVal = invalid)).toThrow(TypeError);
      expect(value.baseVal).toBe(2);
      expect(host.getAttribute("mode")).toBe("screen");
    }
    host.setAttribute("mode", "foobar");
    expect(svgAnimatedEnumeration(host, "mode", ENUMERATION).baseVal).toBe(1);
    expect(host.getAttribute("mode")).toBe("foobar");
    expect(
      svgAnimatedEnumeration(host, "clipPathUnits", {
        initial: SVGUnitTypes.SVG_UNIT_TYPE_USERSPACEONUSE,
        keywords: ["userSpaceOnUse", "objectBoundingBox"],
      }).baseVal,
    ).toBe(1);
    const classHost = new AttributeHost();
    const className = svgAnimatedString(classHost, "class");
    classHost.setAttribute("class", "abc def");
    expect(className.baseVal).toBe("abc def");
    expect(className.animVal).toBe("abc def");
    className.baseVal = "abc";
    expect(classHost.getAttribute("class")).toBe("abc");
  });

  it("resolves percentage lengths by attribute direction", () => {
    const viewport = {
      localName: "svg",
      parentNode: null,
      attributes: new Map([["viewBox", "0 0 200 100"]]),
      getAttribute(name: string): string | null {
        return this.attributes.get(name) ?? null;
      },
    };
    const host = new AttributeHost();
    host.parentNode = viewport;
    host.setAttribute("width", "50%");
    host.setAttribute("height", "50%");
    host.setAttribute("r", "50%");
    const width = svgAnimatedLength(host, "width");
    width.baseVal.convertToSpecifiedUnits(1);
    expect(width.baseVal.value).toBe(100);
    const height = svgAnimatedLength(host, "height");
    height.baseVal.convertToSpecifiedUnits(1);
    expect(height.baseVal.value).toBe(50);
    const radius = svgAnimatedLength(host, "r");
    radius.baseVal.convertToSpecifiedUnits(1);
    expect(radius.baseVal.value).toBeCloseTo(Math.hypot(200, 100) / Math.SQRT2 / 2);
  });
});
