// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines the SVG element interfaces and wires the animated value types onto their content
// attributes. Each accessor hands the element to a svg-types factory, which caches one wrapper
// per element and attribute.

import type { WrapperInfo } from "../node-base.js";
import { ELEMENT_NODE, SVG_NS } from "../constants.js";
import { defineWebidlConstants } from "../webidl.js";
import { REFERRER_POLICY_KEYWORDS } from "./reflect.js";
import { Element } from "./element.js";
import { checkInternalConstruct } from "./html-element.js";
import {
  SVGAngle,
  SVGLength,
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
  svgPointList,
  svgStringList,
  type SvgAttributeHost,
  type SvgEnumerationSpec,
  type SvgLengthValue,
} from "./svg-types.js";

// nodeFor always passes the node's real identity; the defaults only keep `new SVGElement()`
// a TypeError from the token check rather than an argument-count error.
const EMPTY_INFO: WrapperInfo = Object.freeze({
  nodeType: ELEMENT_NODE,
  nodeName: "",
  localName: "",
  nodeValue: "",
});

type SvgElementCtor = new (nodeId?: number, info?: WrapperInfo, token?: symbol) => SVGElement;

// An SVG element interface is not user-constructable: only nodeFor holds the token.
// https://svgwg.org/svg2-draft/types.html#InterfaceSVGElement
class SVGElement extends Element {
  constructor(nodeId?: number, info?: WrapperInfo, token?: symbol) {
    super(nodeId ?? 0, info ?? EMPTY_INFO);
    checkInternalConstruct(token, "SVGElement");
  }
}

// Every subclass repeats the token check, so a hand-written subclass of any concrete
// interface is rejected too.
const defineSvgElementClass = (base: SvgElementCtor, name: string): SvgElementCtor => {
  const cls = class extends base {
    constructor(nodeId?: number, info?: WrapperInfo, token?: symbol) {
      super(nodeId, info, token);
      checkInternalConstruct(token, name);
    }
  };
  Object.defineProperty(cls, "name", { value: name, configurable: true });
  Object.defineProperty(cls.prototype, Symbol.toStringTag, {
    value: name,
    writable: false,
    enumerable: false,
    configurable: true,
  });
  return cls;
};

const SVGGraphicsElement = defineSvgElementClass(SVGElement, "SVGGraphicsElement");
const SVGGeometryElement = defineSvgElementClass(SVGGraphicsElement, "SVGGeometryElement");
const SVGTextContentElement = defineSvgElementClass(SVGGraphicsElement, "SVGTextContentElement");
const SVGTextPositioningElement = defineSvgElementClass(
  SVGTextContentElement,
  "SVGTextPositioningElement",
);
const SVGGradientElement = defineSvgElementClass(SVGElement, "SVGGradientElement");
const SVGComponentTransferFunctionElement = defineSvgElementClass(
  SVGElement,
  "SVGComponentTransferFunctionElement",
);

const SVGSVGElement = defineSvgElementClass(SVGElement, "SVGSVGElement");
const SVGGElement = defineSvgElementClass(SVGGraphicsElement, "SVGGElement");
const SVGDefsElement = defineSvgElementClass(SVGGraphicsElement, "SVGDefsElement");
const SVGSymbolElement = defineSvgElementClass(SVGGraphicsElement, "SVGSymbolElement");
const SVGUseElement = defineSvgElementClass(SVGGraphicsElement, "SVGUseElement");
const SVGImageElement = defineSvgElementClass(SVGGraphicsElement, "SVGImageElement");
const SVGForeignObjectElement = defineSvgElementClass(
  SVGGraphicsElement,
  "SVGForeignObjectElement",
);
const SVGAElement = defineSvgElementClass(SVGGraphicsElement, "SVGAElement");
const SVGRectElement = defineSvgElementClass(SVGGeometryElement, "SVGRectElement");
const SVGCircleElement = defineSvgElementClass(SVGGeometryElement, "SVGCircleElement");
const SVGEllipseElement = defineSvgElementClass(SVGGeometryElement, "SVGEllipseElement");
const SVGLineElement = defineSvgElementClass(SVGGeometryElement, "SVGLineElement");
const SVGPolylineElement = defineSvgElementClass(SVGGeometryElement, "SVGPolylineElement");
const SVGPolygonElement = defineSvgElementClass(SVGGeometryElement, "SVGPolygonElement");
const SVGPathElement = defineSvgElementClass(SVGGeometryElement, "SVGPathElement");
const SVGTextElement = defineSvgElementClass(SVGTextPositioningElement, "SVGTextElement");
const SVGTSpanElement = defineSvgElementClass(SVGTextPositioningElement, "SVGTSpanElement");
const SVGTextPathElement = defineSvgElementClass(SVGTextContentElement, "SVGTextPathElement");
const SVGMarkerElement = defineSvgElementClass(SVGElement, "SVGMarkerElement");
const SVGLinearGradientElement = defineSvgElementClass(
  SVGGradientElement,
  "SVGLinearGradientElement",
);
const SVGRadialGradientElement = defineSvgElementClass(
  SVGGradientElement,
  "SVGRadialGradientElement",
);
const SVGStopElement = defineSvgElementClass(SVGElement, "SVGStopElement");
const SVGPatternElement = defineSvgElementClass(SVGElement, "SVGPatternElement");
const SVGClipPathElement = defineSvgElementClass(SVGElement, "SVGClipPathElement");
const SVGMaskElement = defineSvgElementClass(SVGElement, "SVGMaskElement");
const SVGFilterElement = defineSvgElementClass(SVGElement, "SVGFilterElement");
const SVGViewElement = defineSvgElementClass(SVGElement, "SVGViewElement");
const SVGTitleElement = defineSvgElementClass(SVGElement, "SVGTitleElement");
const SVGDescElement = defineSvgElementClass(SVGElement, "SVGDescElement");
const SVGStyleElement = defineSvgElementClass(SVGElement, "SVGStyleElement");
const SVGScriptElement = defineSvgElementClass(SVGElement, "SVGScriptElement");
const SVGMetadataElement = defineSvgElementClass(SVGElement, "SVGMetadataElement");
const SVGSwitchElement = defineSvgElementClass(SVGGraphicsElement, "SVGSwitchElement");

// The concrete interface for each local name. Local names are compared lowercased because an
// HTML parse adjusts SVG names (foreignObject, linearGradient, textPath) but createElementNS
// keeps whatever case the caller passed.
const SVG_ELEMENT_CLASSES: Record<string, SvgElementCtor> = Object.create(null);
const assignSvgClass = (localName: string, cls: SvgElementCtor): void => {
  SVG_ELEMENT_CLASSES[localName] = cls;
};
assignSvgClass("svg", SVGSVGElement);
assignSvgClass("g", SVGGElement);
assignSvgClass("defs", SVGDefsElement);
assignSvgClass("symbol", SVGSymbolElement);
assignSvgClass("use", SVGUseElement);
assignSvgClass("image", SVGImageElement);
assignSvgClass("foreignobject", SVGForeignObjectElement);
assignSvgClass("a", SVGAElement);
assignSvgClass("rect", SVGRectElement);
assignSvgClass("circle", SVGCircleElement);
assignSvgClass("ellipse", SVGEllipseElement);
assignSvgClass("line", SVGLineElement);
assignSvgClass("polyline", SVGPolylineElement);
assignSvgClass("polygon", SVGPolygonElement);
assignSvgClass("path", SVGPathElement);
assignSvgClass("text", SVGTextElement);
assignSvgClass("tspan", SVGTSpanElement);
assignSvgClass("textpath", SVGTextPathElement);
assignSvgClass("marker", SVGMarkerElement);
assignSvgClass("lineargradient", SVGLinearGradientElement);
assignSvgClass("radialgradient", SVGRadialGradientElement);
assignSvgClass("stop", SVGStopElement);
assignSvgClass("pattern", SVGPatternElement);
assignSvgClass("clippath", SVGClipPathElement);
assignSvgClass("mask", SVGMaskElement);
assignSvgClass("filter", SVGFilterElement);
assignSvgClass("view", SVGViewElement);
assignSvgClass("title", SVGTitleElement);
assignSvgClass("desc", SVGDescElement);
assignSvgClass("style", SVGStyleElement);
assignSvgClass("script", SVGScriptElement);
assignSvgClass("metadata", SVGMetadataElement);
assignSvgClass("switch", SVGSwitchElement);

// The interface nodeFor builds for an SVG-namespace element, falling back to SVGElement.
function resolveSvgElementClass(localName: string): SvgElementCtor {
  return SVG_ELEMENT_CLASSES[String(localName || "").toLowerCase()] ?? SVGElement;
}

const SVG_ELEMENT_INTERFACES = {
  SVGElement,
  SVGGraphicsElement,
  SVGGeometryElement,
  SVGTextContentElement,
  SVGTextPositioningElement,
  SVGGradientElement,
  SVGComponentTransferFunctionElement,
  SVGSVGElement,
  SVGGElement,
  SVGDefsElement,
  SVGSymbolElement,
  SVGUseElement,
  SVGImageElement,
  SVGForeignObjectElement,
  SVGAElement,
  SVGRectElement,
  SVGCircleElement,
  SVGEllipseElement,
  SVGLineElement,
  SVGPolylineElement,
  SVGPolygonElement,
  SVGPathElement,
  SVGTextElement,
  SVGTSpanElement,
  SVGTextPathElement,
  SVGMarkerElement,
  SVGLinearGradientElement,
  SVGRadialGradientElement,
  SVGStopElement,
  SVGPatternElement,
  SVGClipPathElement,
  SVGMaskElement,
  SVGFilterElement,
  SVGViewElement,
  SVGTitleElement,
  SVGDescElement,
  SVGStyleElement,
  SVGScriptElement,
  SVGMetadataElement,
  SVGSwitchElement,
} as const;

// An IDL attribute whose value is one animated wrapper per element and attribute.
const defineAnimatedAttribute = (
  proto: object,
  name: string,
  accessor: (element: SvgAttributeHost) => unknown,
): void => {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: SvgAttributeHost) {
      return accessor(this);
    },
  });
};

// A plain string IDL attribute reflecting a content attribute, defaulting to "".
const defineStringAttribute = (proto: object, name: string, attribute: string): void => {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: SvgAttributeHost) {
      return this.getAttribute(attribute) ?? "";
    },
    set(this: SvgAttributeHost, value: unknown) {
      this.setAttribute(attribute, String(value));
    },
  });
};

// A boolean IDL attribute, true exactly when the content attribute is present.
const defineBooleanAttribute = (proto: object, name: string, attribute: string): void => {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get(this: SvgAttributeHost & { hasAttribute(name: string): boolean }) {
      return this.hasAttribute(attribute);
    },
    set(
      this: SvgAttributeHost & { toggleAttribute(name: string, force: boolean): boolean },
      value: unknown,
    ) {
      this.toggleAttribute(attribute, Boolean(value));
    },
  });
};

// IDL constants are frozen on both the interface object and its prototype.
// https://webidl.spec.whatwg.org/#idl-constants
const defineSvgConstants = (cls: SvgElementCtor, constants: Readonly<Record<string, number>>) => {
  defineWebidlConstants(cls, cls.prototype, constants);
};

const length = (value: number, unit: number = SVGLength.SVG_LENGTHTYPE_NUMBER): SvgLengthValue => ({
  value,
  unit,
});
const percent = (value: number): SvgLengthValue =>
  length(value, SVGLength.SVG_LENGTHTYPE_PERCENTAGE);

const enumeration = (initial: number, keywords: readonly string[]): SvgEnumerationSpec => ({
  initial,
  keywords,
});

const UNIT_KEYWORDS = ["userSpaceOnUse", "objectBoundingBox"];

const SVG_GEOMETRY_LOCALS = new Set([
  "circle",
  "ellipse",
  "line",
  "path",
  "polygon",
  "polyline",
  "rect",
]);
// An HTML element named path must not receive the SVG geometry API.
const isSvgNsElement = (el: Element): boolean => String(el?.namespaceURI || "") === SVG_NS;

// SVGGeometryElement keeps the receiver checks the old Element-wide method had, so an
// element reached through a borrowed prototype still throws.
Object.defineProperty(SVGGeometryElement.prototype, "getTotalLength", {
  writable: true,
  enumerable: true,
  configurable: true,
  value: function getTotalLength(this: Element) {
    if (
      !isSvgNsElement(this) ||
      !SVG_GEOMETRY_LOCALS.has(String(this.localName || "").toLowerCase())
    ) {
      throw new TypeError("getTotalLength is only defined on SVG geometry elements");
    }
    const num = (name: string, fallback = 0): number => {
      const raw = this.getAttribute(name);
      if (raw === null) return fallback;
      const value = parseFloat(raw);
      return Number.isFinite(value) ? value : fallback;
    };
    const points = (): Array<[number, number]> => {
      const raw = String(this.getAttribute("points") || "").trim();
      if (raw === "") return [];
      const parts = raw.split(/[\s,]+/).map((v: string) => parseFloat(v));
      const out: Array<[number, number]> = [];
      for (let i = 0; i + 1 < parts.length; i += 2) {
        const x = parts[i];
        const y = parts[i + 1];
        if (Number.isFinite(x) && Number.isFinite(y)) out.push([x, y]);
      }
      return out;
    };
    const polylineLength = (pts: Array<[number, number]>, close: boolean): number => {
      let total = 0;
      for (let i = 1; i < pts.length; i++) {
        total += Math.hypot(pts[i][0] - pts[i - 1][0], pts[i][1] - pts[i - 1][1]);
      }
      if (close && pts.length > 2) {
        total += Math.hypot(pts[0][0] - pts[pts.length - 1][0], pts[0][1] - pts[pts.length - 1][1]);
      }
      return total;
    };

    switch (String(this.localName).toLowerCase()) {
      case "circle": {
        const radius = num("r");
        return radius > 0 ? 2 * Math.PI * radius : 0;
      }
      case "ellipse": {
        const rx = num("rx");
        const ry = num("ry");
        if (rx <= 0 || ry <= 0) return 0;
        const h = ((rx - ry) * (rx - ry)) / ((rx + ry) * (rx + ry));
        return Math.PI * (rx + ry) * (1 + (3 * h) / (10 + Math.sqrt(4 - 3 * h)));
      }
      case "line":
        return Math.hypot(num("x2") - num("x1"), num("y2") - num("y1"));
      case "rect": {
        const width = num("width");
        const height = num("height");
        return width > 0 && height > 0 ? 2 * (width + height) : 0;
      }
      case "polyline":
        return polylineLength(points(), false);
      case "polygon":
        return polylineLength(points(), true);
      default:
        return 0;
    }
  },
});

// SVGFitToViewBox: the five interfaces that carry viewBox and preserveAspectRatio.
for (const cls of [
  SVGSVGElement,
  SVGSymbolElement,
  SVGMarkerElement,
  SVGPatternElement,
  SVGViewElement,
]) {
  // Keep this attribute-backed because usvg reads viewBox during its next snapshot.
  defineAnimatedAttribute(cls.prototype, "viewBox", (el) => svgAnimatedRect(el, "viewBox"));
  defineAnimatedAttribute(cls.prototype, "preserveAspectRatio", (el) =>
    svgAnimatedPreserveAspectRatio(el, "preserveAspectRatio"),
  );
}

// SVGElement
defineAnimatedAttribute(SVGElement.prototype, "className", (el) => svgAnimatedString(el, "class"));

// SVGGraphicsElement
defineAnimatedAttribute(SVGGraphicsElement.prototype, "transform", (el) =>
  svgAnimatedTransformList(el, "transform"),
);
// SVGTests: plain string lists, not an animated wrapper.
defineAnimatedAttribute(SVGGraphicsElement.prototype, "requiredExtensions", (el) =>
  svgStringList(el, "requiredExtensions"),
);
defineAnimatedAttribute(SVGGraphicsElement.prototype, "systemLanguage", (el) =>
  svgStringList(el, "systemLanguage"),
);

// SVGGeometryElement
defineAnimatedAttribute(SVGGeometryElement.prototype, "pathLength", (el) =>
  svgAnimatedNumber(el, "pathLength", 0),
);

// SVGSVGElement
defineAnimatedAttribute(SVGSVGElement.prototype, "x", (el) =>
  svgAnimatedLength(el, "x", length(0)),
);
defineAnimatedAttribute(SVGSVGElement.prototype, "y", (el) =>
  svgAnimatedLength(el, "y", length(0)),
);
defineAnimatedAttribute(SVGSVGElement.prototype, "width", (el) =>
  svgAnimatedLength(el, "width", percent(100)),
);
defineAnimatedAttribute(SVGSVGElement.prototype, "height", (el) =>
  svgAnimatedLength(el, "height", percent(100)),
);

// The boxes SVGUseElement, SVGForeignObjectElement, SVGImageElement and SVGRectElement share.
const defineLengthAttributes = (
  cls: SvgElementCtor,
  attributes: ReadonlyArray<[name: string, initial: SvgLengthValue]>,
): void => {
  for (const [name, initial] of attributes) {
    defineAnimatedAttribute(cls.prototype, name, (el) => svgAnimatedLength(el, name, initial));
  }
};
const defineBoxAttributes = (cls: SvgElementCtor): void => {
  defineLengthAttributes(cls, [
    ["x", length(0)],
    ["y", length(0)],
    ["width", length(0)],
    ["height", length(0)],
  ]);
};
defineBoxAttributes(SVGUseElement);
defineBoxAttributes(SVGForeignObjectElement);
defineBoxAttributes(SVGImageElement);
defineBoxAttributes(SVGRectElement);
defineLengthAttributes(SVGRectElement, [
  ["rx", length(0)],
  ["ry", length(0)],
]);
defineLengthAttributes(SVGCircleElement, [
  ["cx", length(0)],
  ["cy", length(0)],
  ["r", length(0)],
]);
defineLengthAttributes(SVGEllipseElement, [
  ["cx", length(0)],
  ["cy", length(0)],
  ["rx", length(0)],
  ["ry", length(0)],
]);
defineLengthAttributes(SVGLineElement, [
  ["x1", length(0)],
  ["y1", length(0)],
  ["x2", length(0)],
  ["y2", length(0)],
]);

// SVGAElement
defineAnimatedAttribute(SVGAElement.prototype, "target", (el) => svgAnimatedString(el, "target"));
defineAnimatedAttribute(SVGAElement.prototype, "href", (el) => svgAnimatedString(el, "href"));
defineStringAttribute(SVGAElement.prototype, "download", "download");
defineStringAttribute(SVGAElement.prototype, "rel", "rel");
defineStringAttribute(SVGAElement.prototype, "hreflang", "hreflang");
defineStringAttribute(SVGAElement.prototype, "type", "type");
defineStringAttribute(SVGAElement.prototype, "text", "text");
// referrerPolicy reflects only known policies, lowercased, and "" otherwise.
// The keyword list is shared with HTML <a> so the two cannot diverge.
const REFERRER_POLICIES = new Set<string>(REFERRER_POLICY_KEYWORDS);
Object.defineProperty(SVGAElement.prototype, "referrerPolicy", {
  configurable: true,
  enumerable: true,
  get(this: SvgAttributeHost) {
    const raw = (this.getAttribute("referrerpolicy") ?? "").toLowerCase();
    return REFERRER_POLICIES.has(raw) ? raw : "";
  },
  set(this: SvgAttributeHost, value: unknown) {
    this.setAttribute("referrerpolicy", String(value));
  },
});

// SVGStyleElement
defineStringAttribute(SVGStyleElement.prototype, "type", "type");
defineStringAttribute(SVGStyleElement.prototype, "media", "media");
defineStringAttribute(SVGStyleElement.prototype, "title", "title");
defineBooleanAttribute(SVGStyleElement.prototype, "disabled", "disabled");

// SVGScriptElement
defineStringAttribute(SVGScriptElement.prototype, "type", "type");
defineAnimatedAttribute(SVGScriptElement.prototype, "href", (el) => svgAnimatedString(el, "href"));
defineBooleanAttribute(SVGScriptElement.prototype, "async", "async");
defineBooleanAttribute(SVGScriptElement.prototype, "defer", "defer");

// SVGStopElement
defineAnimatedAttribute(SVGStopElement.prototype, "offset", (el) =>
  svgAnimatedNumber(el, "offset", 0),
);

// SVGPolylineElement and SVGPolygonElement
for (const cls of [SVGPolylineElement, SVGPolygonElement]) {
  defineAnimatedAttribute(cls.prototype, "points", (el) => svgPointList(el, "points"));
  defineAnimatedAttribute(cls.prototype, "animatedPoints", (el) =>
    svgPointList(el, "points", true),
  );
}

// SVGTextContentElement
defineAnimatedAttribute(SVGTextContentElement.prototype, "textLength", (el) =>
  svgAnimatedLength(el, "textLength", length(0)),
);
defineAnimatedAttribute(SVGTextContentElement.prototype, "lengthAdjust", (el) =>
  svgAnimatedEnumeration(el, "lengthAdjust", enumeration(1, ["spacing", "spacingAndGlyphs"])),
);

// SVGTextPositioningElement
for (const name of ["x", "y", "dx", "dy"]) {
  defineAnimatedAttribute(SVGTextPositioningElement.prototype, name, (el) =>
    svgAnimatedLengthList(el, name),
  );
}
defineAnimatedAttribute(SVGTextPositioningElement.prototype, "rotate", (el) =>
  svgAnimatedNumberList(el, "rotate"),
);

// SVGTextPathElement
defineAnimatedAttribute(SVGTextPathElement.prototype, "startOffset", (el) =>
  svgAnimatedLength(el, "startOffset", length(0)),
);
defineAnimatedAttribute(SVGTextPathElement.prototype, "method", (el) =>
  svgAnimatedEnumeration(el, "method", enumeration(1, ["align", "stretch"])),
);
defineAnimatedAttribute(SVGTextPathElement.prototype, "spacing", (el) =>
  svgAnimatedEnumeration(el, "spacing", enumeration(2, ["auto", "exact"])),
);
defineAnimatedAttribute(SVGTextPathElement.prototype, "side", (el) =>
  svgAnimatedEnumeration(el, "side", enumeration(1, ["left", "right"])),
);

// SVGMarkerElement
defineLengthAttributes(SVGMarkerElement, [
  ["refX", length(0)],
  ["refY", length(0)],
  ["markerWidth", length(3)],
  ["markerHeight", length(3)],
]);
defineAnimatedAttribute(SVGMarkerElement.prototype, "markerUnits", (el) =>
  svgAnimatedEnumeration(el, "markerUnits", enumeration(2, ["userSpaceOnUse", "strokeWidth"])),
);
defineAnimatedAttribute(SVGMarkerElement.prototype, "orientType", (el) =>
  svgAnimatedEnumeration(el, "orient", enumeration(2, ["auto", "angle", "auto-start-reverse"])),
);
defineAnimatedAttribute(SVGMarkerElement.prototype, "orientAngle", (el) =>
  svgAnimatedAngle(el, "orient"),
);
Object.defineProperty(SVGMarkerElement.prototype, "setOrientToAuto", {
  writable: true,
  enumerable: true,
  configurable: true,
  value: function setOrientToAuto(this: SvgAttributeHost) {
    this.setAttribute("orient", "auto");
  },
});
Object.defineProperty(SVGMarkerElement.prototype, "setOrientToAngle", {
  writable: true,
  enumerable: true,
  configurable: true,
  value: function setOrientToAngle(this: SvgAttributeHost, angle: SVGAngle) {
    if (!(angle instanceof SVGAngle)) throw new TypeError("The argument is not an SVGAngle.");
    this.setAttribute("orient", angle.valueAsString);
  },
});
defineSvgConstants(SVGMarkerElement, {
  SVG_MARKERUNITS_UNKNOWN: 0,
  SVG_MARKERUNITS_USERSPACEONUSE: 1,
  SVG_MARKERUNITS_STROKEWIDTH: 2,
  SVG_MARKER_ORIENT_UNKNOWN: 0,
  SVG_MARKER_ORIENT_AUTO: 1,
  SVG_MARKER_ORIENT_ANGLE: 2,
  SVG_MARKER_ORIENT_AUTO_START_REVERSE: 3,
});

// SVGGradientElement
defineAnimatedAttribute(SVGGradientElement.prototype, "gradientUnits", (el) =>
  svgAnimatedEnumeration(el, "gradientUnits", enumeration(2, UNIT_KEYWORDS)),
);
defineAnimatedAttribute(SVGGradientElement.prototype, "gradientTransform", (el) =>
  svgAnimatedTransformList(el, "gradientTransform"),
);
defineAnimatedAttribute(SVGGradientElement.prototype, "spreadMethod", (el) =>
  svgAnimatedEnumeration(el, "spreadMethod", enumeration(1, ["pad", "reflect", "repeat"])),
);
defineSvgConstants(SVGGradientElement, {
  SVG_SPREADMETHOD_UNKNOWN: 0,
  SVG_SPREADMETHOD_PAD: 1,
  SVG_SPREADMETHOD_REFLECT: 2,
  SVG_SPREADMETHOD_REPEAT: 3,
});

// SVGLinearGradientElement
defineLengthAttributes(SVGLinearGradientElement, [
  ["x1", percent(0)],
  ["y1", percent(0)],
  ["x2", percent(100)],
  ["y2", percent(0)],
]);

// SVGRadialGradientElement
defineLengthAttributes(SVGRadialGradientElement, [
  ["cx", percent(50)],
  ["cy", percent(50)],
  ["r", percent(50)],
  ["fx", percent(50)],
  ["fy", percent(50)],
  ["fr", percent(0)],
]);

// SVGPatternElement
defineAnimatedAttribute(SVGPatternElement.prototype, "patternUnits", (el) =>
  svgAnimatedEnumeration(el, "patternUnits", enumeration(2, UNIT_KEYWORDS)),
);
defineAnimatedAttribute(SVGPatternElement.prototype, "patternContentUnits", (el) =>
  svgAnimatedEnumeration(el, "patternContentUnits", enumeration(1, UNIT_KEYWORDS)),
);
defineAnimatedAttribute(SVGPatternElement.prototype, "patternTransform", (el) =>
  svgAnimatedTransformList(el, "patternTransform"),
);
defineBoxAttributes(SVGPatternElement);

// SVGClipPathElement
defineAnimatedAttribute(SVGClipPathElement.prototype, "clipPathUnits", (el) =>
  svgAnimatedEnumeration(el, "clipPathUnits", enumeration(1, UNIT_KEYWORDS)),
);
defineAnimatedAttribute(SVGClipPathElement.prototype, "transform", (el) =>
  svgAnimatedTransformList(el, "transform"),
);

// SVGMaskElement
defineAnimatedAttribute(SVGMaskElement.prototype, "maskUnits", (el) =>
  svgAnimatedEnumeration(el, "maskUnits", enumeration(2, UNIT_KEYWORDS)),
);
defineAnimatedAttribute(SVGMaskElement.prototype, "maskContentUnits", (el) =>
  svgAnimatedEnumeration(el, "maskContentUnits", enumeration(1, UNIT_KEYWORDS)),
);
defineLengthAttributes(SVGMaskElement, [
  ["x", percent(-10)],
  ["y", percent(-10)],
  ["width", percent(120)],
  ["height", percent(120)],
]);

// SVGFilterElement
defineAnimatedAttribute(SVGFilterElement.prototype, "filterUnits", (el) =>
  svgAnimatedEnumeration(el, "filterUnits", enumeration(2, UNIT_KEYWORDS)),
);
defineAnimatedAttribute(SVGFilterElement.prototype, "primitiveUnits", (el) =>
  svgAnimatedEnumeration(el, "primitiveUnits", enumeration(1, UNIT_KEYWORDS)),
);
defineLengthAttributes(SVGFilterElement, [
  ["x", percent(-10)],
  ["y", percent(-10)],
  ["width", percent(120)],
  ["height", percent(120)],
]);

defineSvgConstants(SVGTextContentElement, {
  LENGTHADJUST_UNKNOWN: 0,
  LENGTHADJUST_SPACING: 1,
  LENGTHADJUST_SPACINGANDGLYPHS: 2,
});

defineSvgConstants(SVGTextPathElement, {
  TEXTPATH_METHODTYPE_UNKNOWN: 0,
  TEXTPATH_METHODTYPE_ALIGN: 1,
  TEXTPATH_METHODTYPE_STRETCH: 2,
  TEXTPATH_SPACINGTYPE_UNKNOWN: 0,
  TEXTPATH_SPACINGTYPE_AUTO: 1,
  TEXTPATH_SPACINGTYPE_EXACT: 2,
  TEXTPATH_SIDETYPE_LEFT: 1,
  TEXTPATH_SIDETYPE_RIGHT: 2,
});

// SVGUnitTypes is the interface whose members are only constants; page-script publishes the
// frozen object svg-types exports as that global.

// TODO: animate SVG. The timing API exists so callers do not throw, but nothing
// animates and the clock stays at zero.
// https://www.w3.org/TR/SVG11/animation.html#InterfaceSVGSVGElement
const assertSvgRoot = (receiver: unknown): void => {
  const el = receiver as Element;
  if (!isSvgNsElement(el) || String(el?.localName || "").toLowerCase() !== "svg") {
    throw new TypeError("Illegal invocation");
  }
};
for (const [name, body] of Object.entries({
  pauseAnimations(this: unknown) {
    assertSvgRoot(this);
  },
  unpauseAnimations(this: unknown) {
    assertSvgRoot(this);
  },
  animationsPaused(this: unknown): boolean {
    assertSvgRoot(this);
    return false;
  },
  getCurrentTime(this: unknown): number {
    assertSvgRoot(this);
    return 0;
  },
  setCurrentTime(this: unknown, _seconds?: unknown): void {
    assertSvgRoot(this);
  },
})) {
  Reflect.set(Element.prototype, name, body);
}

export {
  SVGElement,
  SVGGraphicsElement,
  SVGGeometryElement,
  SVGTextContentElement,
  SVGTextPositioningElement,
  SVGGradientElement,
  SVGComponentTransferFunctionElement,
  SVG_ELEMENT_INTERFACES,
  resolveSvgElementClass,
};
