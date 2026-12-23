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
  svgAnimatedBoolean,
  svgAnimatedEnumeration,
  svgAnimatedInteger,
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
  });

  it("rejects new SVGAnimatedString() and new SVGAnimatedEnumeration()", () => {
    expect(() => new SVGAnimatedString()).toThrow(TypeError);
    expect(() => new SVGAnimatedEnumeration()).toThrow(TypeError);
  });
});

describe("primitive animated values", () => {
  it("reports the base value from animVal when nothing animates", () => {
    const host = new AttributeHost();
    host.setAttribute("class", "abc def");
    host.setAttribute("slope", " 2.5 ");
    host.setAttribute("targetX", "-3");
    host.setAttribute("preserveAlpha", "true");
    host.setAttribute("clipPathUnits", "objectBoundingBox");

    const stringValue = svgAnimatedString(host, "class");
    expect(stringValue.baseVal).toBe("abc def");
    expect(stringValue.animVal).toBe(stringValue.baseVal);

    const numberValue = svgAnimatedNumber(host, "slope");
    expect(numberValue.baseVal).toBe(2.5);
    expect(numberValue.animVal).toBe(numberValue.baseVal);

    const integerValue = svgAnimatedInteger(host, "targetX");
    expect(integerValue.baseVal).toBe(-3);
    expect(integerValue.animVal).toBe(integerValue.baseVal);

    const booleanValue = svgAnimatedBoolean(host, "preserveAlpha");
    expect(booleanValue.baseVal).toBe(true);
    expect(booleanValue.animVal).toBe(booleanValue.baseVal);

    const enumerationValue = svgAnimatedEnumeration(host, "clipPathUnits", {
      initial: SVGUnitTypes.SVG_UNIT_TYPE_USERSPACEONUSE,
      keywords: ["userSpaceOnUse", "objectBoundingBox"],
    });
    expect(enumerationValue.baseVal).toBe(SVGUnitTypes.SVG_UNIT_TYPE_OBJECTBOUNDINGBOX);
    expect(enumerationValue.animVal).toBe(enumerationValue.baseVal);
  });

  it("serialises a primitive setter to the content attribute", () => {
    const host = new AttributeHost();
    const booleanValue = svgAnimatedBoolean(host, "preserveAlpha");
    booleanValue.baseVal = true;
    expect(host.getAttribute("preserveAlpha")).toBe("true");
    booleanValue.baseVal = false;
    expect(host.getAttribute("preserveAlpha")).toBe("false");

    const stringValue = svgAnimatedString(host, "class");
    stringValue.baseVal = "abc";
    expect(host.getAttribute("class")).toBe("abc");

    const enumerationValue = svgAnimatedEnumeration(host, "mode", ENUMERATION);
    enumerationValue.baseVal = 2;
    expect(host.getAttribute("mode")).toBe("screen");
  });
});

describe("object-valued animated values", () => {
  it("keeps baseVal and animVal distinct even when not animated", () => {
    const host = new AttributeHost();
    host.setAttribute("x", "10");
    host.setAttribute("orient", "45");
    host.setAttribute("viewBox", "0 0 10 10");
    host.setAttribute("preserveAspectRatio", "xMidYMid meet");
    host.setAttribute("x", "1 2 3");
    host.setAttribute("rotate", "1 2 3");
    host.setAttribute("transform", "translate(1,2)");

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
  });

  it("returns live value objects backed by the content attribute", () => {
    const host = new AttributeHost();
    host.setAttribute("x", "10");
    host.setAttribute("viewBox", "1 2 3 4");
    host.setAttribute("rotate", "10 20");
    host.setAttribute("transform", "translate(1,2) translate(3,4)");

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

    const angle = svgAnimatedAngle(host, "orient");
    expect(angle.baseVal).toBeInstanceOf(SVGAngle);

    const aspect = svgAnimatedPreserveAspectRatio(host, "preserveAspectRatio");
    expect(aspect.baseVal).toBeInstanceOf(SVGPreserveAspectRatio);

    const numbers = svgAnimatedNumberList(host, "rotate");
    expect(numbers.baseVal.numberOfItems).toBe(2);
    expect(numbers.baseVal.getItem(1).value).toBe(20);

    const transforms = svgAnimatedTransformList(host, "transform");
    expect(transforms.baseVal.getItem(0)).toBeInstanceOf(SVGTransform);
    expect(transforms.baseVal.getItem(1).matrix.e).toBe(3);
  });
});

describe("read-only animVal", () => {
  it("rejects property setters on animVal values", () => {
    const host = new AttributeHost();
    host.setAttribute("x", "10");
    host.setAttribute("viewBox", "1 2 3 4");
    host.setAttribute("preserveAspectRatio", "xMidYMid meet");

    expect(thrownName(() => (svgAnimatedLength(host, "x").animVal.value = 20))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("x")).toBe("10");

    expect(thrownName(() => (svgAnimatedRect(host, "viewBox").animVal.x = 5))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("viewBox")).toBe("1 2 3 4");

    expect(
      thrownName(
        () =>
          (svgAnimatedPreserveAspectRatio(host, "preserveAspectRatio").animVal.align =
            SVGPreserveAspectRatio.SVG_PRESERVEASPECTRATIO_XMAXYMIN),
      ),
    ).toBe("NoModificationAllowedError");
    expect(host.getAttribute("preserveAspectRatio")).toBe("xMidYMid meet");
  });

  it("rejects list mutators and item setters on animVal", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "10 20");
    host.setAttribute("transform", "translate(1,2)");

    const numbers = svgAnimatedNumberList(host, "rotate");
    expect(thrownName(() => numbers.animVal.clear())).toBe("NoModificationAllowedError");
    expect(thrownName(() => (numbers.animVal.getItem(0).value = 5))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("rotate")).toBe("10 20");

    const transforms = svgAnimatedTransformList(host, "transform");
    expect(thrownName(() => transforms.animVal.getItem(0).setTranslate(3, 4))).toBe(
      "NoModificationAllowedError",
    );
    expect(host.getAttribute("transform")).toBe("translate(1,2)");
  });
});

describe("SameObject identity", () => {
  it("returns the same wrapper and value objects across attribute mutations", () => {
    const host = new AttributeHost();
    host.setAttribute("x", "10");

    const length = svgAnimatedLength(host, "x");
    const base = length.baseVal;
    const anim = length.animVal;
    host.setAttribute("x", "20");

    expect(svgAnimatedLength(host, "x")).toBe(length);
    expect(length.baseVal).toBe(base);
    expect(length.animVal).toBe(anim);
    expect(base.value).toBe(20);
    expect(anim.value).toBe(20);
  });

  it("returns the same list wrapper and list objects across attribute mutations", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2");

    const numbers = svgAnimatedNumberList(host, "rotate");
    const base = numbers.baseVal;
    const anim = numbers.animVal;
    host.setAttribute("rotate", "3 4");

    expect(svgAnimatedNumberList(host, "rotate")).toBe(numbers);
    expect(numbers.baseVal).toBe(base);
    expect(numbers.animVal).toBe(anim);
    expect(base.getItem(0)).toBe(base.getItem(0));
    expect(anim.getItem(0)).toBe(anim.getItem(0));
    expect(base.getItem(0)).not.toBe(anim.getItem(0));
  });

  it("returns the same item object for an unchanged index", () => {
    const host = new AttributeHost();
    host.setAttribute("transform", "translate(1,2) translate(3,4)");

    const list = svgAnimatedTransformList(host, "transform").baseVal;
    const item = list.getItem(0);
    host.setAttribute("transform", "translate(5,6) translate(7,8)");

    expect(list.getItem(0)).toBe(item);
    expect(item.matrix.e).toBe(5);
    expect(item.matrix).toBe(item.matrix);
  });
});

describe("list interfaces", () => {
  it("supports indexed access, iteration, and list mutators", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2 3");
    const list = svgAnimatedNumberList(host, "rotate").baseVal;

    expect(list.length).toBe(3);
    expect(list.numberOfItems).toBe(3);
    expect(list[1]).toBe(list.getItem(1));
    expect([...list].map((item) => item.value)).toEqual([1, 2, 3]);

    list[1] = list.getItem(2);
    expect(host.getAttribute("rotate")).toBe("1 3 3");

    list.appendItem(list.getItem(0));
    expect(host.getAttribute("rotate")).toBe("1 3 3 1");

    list.removeItem(0);
    expect(list.length).toBe(3);
    expect(host.getAttribute("rotate")).toBe("3 3 1");

    list.clear();
    expect(list.length).toBe(0);
    expect(host.getAttribute("rotate")).toBe("");
  });
});

describe("strict parsing", () => {
  it("rejects unparseable <number> attributes and keeps the initial value", () => {
    const host = new AttributeHost();
    const value = svgAnimatedNumber(host, "slope", 1);
    for (const invalid of ["", "5px", "12abc", "5.", "--3", "-", "3 4"]) {
      host.setAttribute("slope", "7");
      expect(value.baseVal).toBe(7);
      host.setAttribute("slope", invalid);
      expect(value.baseVal).toBe(1);
      expect(host.getAttribute("slope")).toBe(invalid);
    }
  });

  it("accepts CSS whitespace around a <number> and explicit signs", () => {
    const host = new AttributeHost();
    const value = svgAnimatedNumber(host, "slope", 1);
    for (const accepted of [" 5 ", "\n5\n", "\t5\t"]) {
      host.setAttribute("slope", accepted);
      expect(value.baseVal).toBe(5);
    }
    host.setAttribute("slope", "+5");
    expect(value.baseVal).toBe(5);
    host.setAttribute("slope", ".5");
    expect(value.baseVal).toBe(0.5);
  });

  it("parses <integer> strictly but applies ToInt32 in the setter", () => {
    const host = new AttributeHost();
    const value = svgAnimatedInteger(host, "order", 3);

    host.setAttribute("order", "5");
    expect(value.baseVal).toBe(5);
    host.setAttribute("order", "-1.5");
    expect(value.baseVal).toBe(3);

    value.baseVal = -2;
    expect(value.baseVal).toBe(-2);
    expect(host.getAttribute("order")).toBe("-2");
    Reflect.set(value, "baseVal", "aString");
    expect(value.baseVal).toBe(0);
  });

  it("matches <enum> keywords exactly and case-sensitively", () => {
    const host = new AttributeHost();
    const value = svgAnimatedEnumeration(host, "mode", ENUMERATION);

    host.setAttribute("mode", "screen");
    expect(value.baseVal).toBe(2);
    host.setAttribute("mode", "Screen");
    expect(value.baseVal).toBe(1);
    expect(host.getAttribute("mode")).toBe("Screen");
  });

  it("throws TypeError for enum setter values outside 1..length", () => {
    const host = new AttributeHost();
    const value = svgAnimatedEnumeration(host, "mode", ENUMERATION);
    host.setAttribute("mode", "screen");

    for (const invalid of [0, 3, -1]) {
      expect(() => (value.baseVal = invalid)).toThrow(TypeError);
      expect(value.baseVal).toBe(2);
      expect(host.getAttribute("mode")).toBe("screen");
    }
  });

  it("accepts only true and false for <boolean>", () => {
    const host = new AttributeHost();
    const value = svgAnimatedBoolean(host, "preserveAlpha");

    host.setAttribute("preserveAlpha", "true");
    expect(value.baseVal).toBe(true);
    for (const invalid of ["TRUE", "falsey", "", "1"]) {
      host.setAttribute("preserveAlpha", invalid);
      expect(value.baseVal).toBe(false);
      expect(host.getAttribute("preserveAlpha")).toBe(invalid);
    }
  });

  it("rejects non-finite single-precision floats", () => {
    const host = new AttributeHost();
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

  it("detaches items the attribute no longer covers", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2 3");
    const list = svgAnimatedNumberList(host, "rotate").baseVal;
    const truncated = list.getItem(2);

    host.setAttribute("rotate", "4 5");
    expect(truncated.value).toBe(3);
    truncated.value = 42;
    expect(truncated.value).toBe(42);
    expect(list.getItem(0).value).toBe(4);
    expect(host.getAttribute("rotate")).toBe("4 5");
  });

  it("lets a detached animVal item accept writes locally", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2 3");
    const anim = svgAnimatedNumberList(host, "rotate").animVal;
    const truncated = anim.getItem(2);

    host.setAttribute("rotate", "4 5");
    truncated.value = 42;
    expect(truncated.value).toBe(42);
    expect(host.getAttribute("rotate")).toBe("4 5");
  });

  it("preserves invalid attribute text on read", () => {
    const host = new AttributeHost();
    host.setAttribute("mode", "foobar");
    expect(svgAnimatedEnumeration(host, "mode", ENUMERATION).baseVal).toBe(1);
    expect(host.getAttribute("mode")).toBe("foobar");
  });
});

describe("SVGRect derived members", () => {
  // SVGRect extends DOMRect, whose top/right/bottom/left read the base rect state
  // that super() zeroed. They must read the attribute instead.
  it("derives top, right, bottom and left from the slot", () => {
    const host = new AttributeHost();
    host.setAttribute("viewBox", "10 20 30 40");
    const rect = svgAnimatedRect(host, "viewBox").baseVal;
    expect(rect.left).toBe(10);
    expect(rect.top).toBe(20);
    expect(rect.right).toBe(40);
    expect(rect.bottom).toBe(60);
    expect(rect.toJSON()).toEqual({
      x: 10,
      y: 20,
      width: 30,
      height: 40,
      top: 20,
      right: 40,
      bottom: 60,
      left: 10,
    });
  });

  it("normalises negative dimensions like DOMRect", () => {
    const host = new AttributeHost();
    host.setAttribute("viewBox", "10 10 -4 -6");
    const rect = svgAnimatedRect(host, "viewBox").baseVal;
    expect(rect.left).toBe(6);
    expect(rect.top).toBe(4);
    expect(rect.right).toBe(10);
    expect(rect.bottom).toBe(10);
  });
});

describe("SVG list item identity across mutations", () => {
  it("returns the removed item, not its successor", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2 3");
    const list = svgAnimatedNumberList(host, "rotate").baseVal;
    const removed = list.removeItem(0);
    expect(removed.value).toBe(1);
    expect(host.getAttribute("rotate")).toBe("2 3");
  });

  it("does not hand back a stale item for a shifted index", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2 3");
    const list = svgAnimatedNumberList(host, "rotate").baseVal;
    const first = list.getItem(0);
    list.removeItem(0);
    expect(list.getItem(0)).not.toBe(first);
    expect(list.getItem(0).value).toBe(2);
  });

  it("keeps the same object for an unchanged index", () => {
    const host = new AttributeHost();
    host.setAttribute("rotate", "1 2 3");
    const list = svgAnimatedNumberList(host, "rotate").baseVal;
    expect(list.getItem(1)).toBe(list.getItem(1));
  });
});
