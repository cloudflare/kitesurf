// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Defines helpers that map element IDL properties to HTML content attributes.

import { type Element, elementAttributes } from "./element.js";

type IfEquals<X, Y, A, B> =
  (<T>() => T extends X ? 1 : 2) extends <T>() => T extends Y ? 1 : 2 ? A : B;

// Reflections require writable string keys whose type is the reflection's
// type V, or a keyword union narrower than a string V. So a non-null
// reflection does not fit a nullable attribute, nor one type a union.
// IfEquals rejects readonly IDL attributes because reflections install setters.
type ReflectKey<P, V> = {
  [K in keyof P]-?: K extends string
    ? [P[K]] extends [V]
      ? [V] extends [WidenKeywords<P[K]>]
        ? WritableKey<P, K>
        : never
      : never
    : never;
}[keyof P];
type WidenKeywords<T> = T extends string ? string : T;
type WritableKey<P, K extends keyof P> = IfEquals<
  { [Q in K]: P[K] },
  { -readonly [Q in K]: P[K] },
  K,
  never
>;

// A hand-written IDL attribute: each half sees `this` as the prototype's
// type, the getter returns the attribute's type and the setter takes it.
// A readonly attribute takes no setter.
type AttributeAccessors<P, K extends keyof P> = {
  get(this: P): P[K];
} & ([WritableKey<P, K>] extends [never] ? { set?: never } : { set?(this: P, value: P[K]): void });

// Installs an attribute no reflection helper fits, in the shape they all
// install: an enumerable, configurable accessor. The name must be a key the
// prototype's type declares. On a class the module defines itself, write a
// class accessor instead; finalizeInterface gives it the same shape.
function defineAttribute<P extends object, K extends keyof P & string>(
  proto: P,
  name: K,
  accessors: AttributeAccessors<P, K>,
): void {
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    get: accessors.get,
    set: accessors.set,
  });
}

type AttributeMethods = typeof elementAttributes;
type Reflection = (attributes: AttributeMethods) => Pick<PropertyDescriptor, "get" | "set">;

// How each attribute reflects, by prototype. Parsed elements reflect the same ones through methods
// of their own, where those of page elements would look an id up in the page.
const reflections = new Map<object, Map<PropertyKey, Reflection>>();

function reflect(proto: object, name: PropertyKey, reflection: Reflection): void {
  const own = reflections.get(proto) ?? new Map<PropertyKey, Reflection>();
  reflections.set(proto, own.set(name, reflection));
  Object.defineProperty(proto, name, {
    configurable: true,
    enumerable: true,
    ...reflection(elementAttributes),
  });
}

const reflectionsOf = (proto: object): Iterable<[PropertyKey, Reflection]> =>
  reflections.get(proto) ?? [];

const stringReflection =
  (attrName: string): Reflection =>
  (attributes) => ({
    get(this: Element) {
      const v = attributes.get.call(this, attrName);
      return v == null ? "" : v;
    },
    set(this: Element, value: string) {
      attributes.set.call(this, attrName, String(value));
    },
  });

const booleanReflection =
  (attrName: string): Reflection =>
  (attributes) => ({
    get(this: Element) {
      return attributes.has.call(this, attrName);
    },
    set(this: Element, value: boolean) {
      if (value) attributes.set.call(this, attrName, "");
      else attributes.remove.call(this, attrName);
    },
  });

// URL getters resolve against baseURI but preserve invalid raw values.
// https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes
const urlReflection =
  (attrName: string): Reflection =>
  (attributes) => ({
    get(this: Element) {
      const raw = attributes.get.call(this, attrName);
      if (raw == null) return "";
      try {
        return new URL(raw, this.baseURI || undefined).toString();
      } catch {
        return raw;
      }
    },
    set(this: Element, value: string) {
      attributes.set.call(this, attrName, String(value));
    },
  });

// These helpers implement the common Web IDL reflection patterns. Each one
// takes the prototype and checks the property name against its type, so a
// typo or a reflection of the wrong kind fails to compile.
function defineReflectedString<P extends Element>(
  proto: P,
  propName: ReflectKey<P, string>,
  attrName: string,
): void {
  reflect(proto, propName, stringReflection(attrName));
}
// [LegacyNullToEmptyString] maps null to an empty string.
function defineReflectedStringNullEmpty<P extends Element>(
  proto: P,
  propName: ReflectKey<P, string>,
  attrName: string,
): void {
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const v = attributes.get.call(this, attrName);
      return v == null ? "" : v;
    },
    set(this: Element, value: string | null) {
      if (value === null) {
        attributes.set.call(this, attrName, "");
        return;
      }
      attributes.set.call(this, attrName, String(value));
    },
  }));
}
function defineReflectedBoolean<P extends Element>(
  proto: P,
  propName: ReflectKey<P, boolean>,
  attrName: string,
): void {
  reflect(proto, propName, booleanReflection(attrName));
}
// The getter canonicalizes known keywords; the setter preserves the input.
// https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes
function defineReflectedEnum<P extends Element>(
  proto: P,
  propName: ReflectKey<P, string>,
  attrName: string,
  keywords: readonly string[],
): void {
  defineReflectedEnumWithDefaults(proto, propName, attrName, keywords, "", "");
}
function defineReflectedEnumWithDefaults<P extends Element>(
  proto: P,
  propName: ReflectKey<P, string>,
  attrName: string,
  keywords: readonly string[],
  missingDefault: string,
  invalidDefault: string,
): void {
  const lookup = new Set(keywords.map(asciiLowercaseFast));
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const v = attributes.get.call(this, attrName);
      if (v == null) return missingDefault;
      const lc = asciiLowercaseFast(String(v));
      return lookup.has(lc) ? lc : invalidDefault;
    },
    set(this: Element, value: string) {
      attributes.set.call(this, attrName, String(value));
    },
  }));
}
// A DOMString? enumerated attribute limited to known values reads as null
// while the content attribute is missing, and setting null removes it.
// https://html.spec.whatwg.org/#reflecting-content-attributes-in-idl-attributes
function defineReflectedNullableEnum<P extends Element>(
  proto: P,
  propName: ReflectKey<P, string | null>,
  attrName: string,
  keywords: readonly string[],
  emptyDefault: string | null,
  invalidDefault: string | null,
): void {
  const lookup = new Set(keywords.map(asciiLowercaseFast));
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const v = attributes.get.call(this, attrName);
      if (v == null) return null;
      const lc = asciiLowercaseFast(String(v));
      if (lc === "") return emptyDefault;
      return lookup.has(lc) ? lc : invalidDefault;
    },
    set(this: Element, value: string | null | undefined) {
      if (value == null) attributes.remove.call(this, attrName);
      else attributes.set.call(this, attrName, String(value));
    },
  }));
}
function htmlParseInteger(raw: string): number | null {
  const m = /^[\t\n\f\r ]*([+-]?\d+)/.exec(raw);
  if (!m) return null;
  const n = parseInt(m[1], 10);
  if (!Number.isFinite(n) || n < -2147483648 || n > 2147483647) {
    return null;
  }
  return n === 0 ? 0 : n;
}
function defineReflectedLong<P extends Element>(
  proto: P,
  propName: ReflectKey<P, number>,
  attrName: string,
  def: number,
): void {
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const raw = attributes.get.call(this, attrName);
      if (raw == null) return def;
      const n = htmlParseInteger(raw);
      return n == null ? def : n;
    },
    set(this: Element, value) {
      const n = value | 0;
      attributes.set.call(this, attrName, String(n));
    },
  }));
}
// Clamp parsed values to the element's allowed range.
function defineClampedLong<P extends Element>(
  proto: P,
  propName: ReflectKey<P, number>,
  attrName: string,
  min: number,
  max: number,
  def: number,
): void {
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const raw = attributes.get.call(this, attrName);
      if (raw == null) return def;
      const m = /^[\t\n\f\r ]*([+-]?\d+)/.exec(raw);
      if (!m) return def;
      let n = parseInt(m[1], 10);
      if (!Number.isFinite(n)) return def;
      if (n === 0) n = 0;
      if (n < min) return def;
      if (n > max) return max;
      return n;
    },
    set(this: Element, value) {
      const u = value >>> 0;
      const n = u > 2147483647 ? def : u;
      attributes.set.call(this, attrName, String(n));
    },
  }));
}
function defineReflectedUrl<P extends Element>(
  proto: P,
  propName: ReflectKey<P, string>,
  attrName: string,
): void {
  reflect(proto, propName, urlReflection(attrName));
}
// Unsigned getters map negative and invalid values to their default.
function defineReflectedUnsignedLong<P extends Element>(
  proto: P,
  propName: ReflectKey<P, number>,
  attrName: string,
  def: number,
): void {
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const raw = attributes.get.call(this, attrName);
      if (raw == null) return def;
      const n = htmlParseInteger(raw);
      if (n == null || n < 0) return def;
      return n;
    },
    set(this: Element, value) {
      const u = value >>> 0;
      const n = u > 2147483647 ? def : u;
      attributes.set.call(this, attrName, String(n));
    },
  }));
}

// Getters use the default for zero; setters reject it.
function defineReflectedLimitedPositiveUnsignedLong<P extends Element>(
  proto: P,
  propName: ReflectKey<P, number>,
  attrName: string,
  def: number,
): void {
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const raw = attributes.get.call(this, attrName);
      if (raw == null) return def;
      const n = htmlParseInteger(raw);
      if (n == null || n <= 0 || n > 2147483647) return def;
      return n;
    },
    set(this: Element, value) {
      const u = value >>> 0;
      if (u === 0) {
        throw new DOMException(
          "Failed to set the '" +
            propName +
            "' property: The value " +
            "provided is 0, which is not a valid positive integer.",
          "IndexSizeError",
        );
      }
      const n = u > 2147483647 ? def : u;
      attributes.set.call(this, attrName, String(n));
    },
  }));
}

// Textarea dimensions use the default instead of throwing on zero.
function defineReflectedLimitedPositiveUnsignedLongFallback<P extends Element>(
  proto: P,
  propName: ReflectKey<P, number>,
  attrName: string,
  def: number,
): void {
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const raw = attributes.get.call(this, attrName);
      if (raw == null) return def;
      const n = htmlParseInteger(raw);
      if (n == null || n <= 0 || n > 2147483647) return def;
      return n;
    },
    set(this: Element, value) {
      const u = value >>> 0;
      const n = u === 0 || u > 2147483647 ? def : u;
      attributes.set.call(this, attrName, String(n));
    },
  }));
}

// Non-negative long setters reject negative values.
function defineReflectedNonNegativeLong<P extends Element>(
  proto: P,
  propName: ReflectKey<P, number>,
  attrName: string,
  def: number,
): void {
  reflect(proto, propName, (attributes) => ({
    get(this: Element) {
      const raw = attributes.get.call(this, attrName);
      if (raw == null) return def;
      const n = htmlParseInteger(raw);
      if (n == null || n < 0) return def;
      return n;
    },
    set(this: Element, value) {
      const n = value | 0;
      if (n < 0) {
        throw new DOMException(
          "Failed to set the '" +
            propName +
            "' property: The value provided (" +
            value +
            ") is negative.",
          "IndexSizeError",
        );
      }
      attributes.set.call(this, attrName, String(n));
    },
  }));
}
function asciiLowercaseFast(s: string): string {
  return s.replace(/[A-Z]/g, (c) => String.fromCharCode(c.charCodeAt(0) | 0x20));
}

// The referrerpolicy attribute's keywords.
// https://w3c.github.io/webappsec-referrer-policy/#referrer-policies
const REFERRER_POLICY_KEYWORDS = [
  "no-referrer",
  "no-referrer-when-downgrade",
  "same-origin",
  "origin",
  "strict-origin",
  "origin-when-cross-origin",
  "strict-origin-when-cross-origin",
  "unsafe-url",
] as const;

// crossorigin is nullable; unknown and empty values map to anonymous.
// https://html.spec.whatwg.org/#cors-settings-attribute
// readonly does not affect assignability, so a prototype without a writable
// crossOrigin must match a type no attribute has.
function defineReflectedCrossOrigin<P extends Element>(
  proto: P &
    ("crossOrigin" extends ReflectKey<P, string | null>
      ? unknown
      : { crossOrigin: "a writable string | null attribute" }),
): void {
  reflect(proto, "crossOrigin", (attributes) => ({
    get(this: Element) {
      const v = attributes.get.call(this, "crossorigin");
      if (v == null) return null;
      const lc = String(v).toLowerCase();
      if (lc === "use-credentials") return "use-credentials";
      return "anonymous";
    },
    set(this: Element, value: string | null) {
      if (value === null || value === undefined) {
        attributes.remove.call(this, "crossorigin");
        return;
      }
      attributes.set.call(this, "crossorigin", String(value));
    },
  }));
}

export {
  defineAttribute,
  asciiLowercaseFast,
  booleanReflection,
  defineClampedLong,
  defineReflectedBoolean,
  defineReflectedCrossOrigin,
  defineReflectedEnum,
  defineReflectedEnumWithDefaults,
  defineReflectedLimitedPositiveUnsignedLong,
  defineReflectedLimitedPositiveUnsignedLongFallback,
  defineReflectedLong,
  defineReflectedNonNegativeLong,
  defineReflectedNullableEnum,
  defineReflectedString,
  defineReflectedStringNullEmpty,
  defineReflectedUnsignedLong,
  defineReflectedUrl,
  htmlParseInteger,
  REFERRER_POLICY_KEYWORDS,
  reflectionsOf,
  stringReflection,
  urlReflection,
};
export type { AttributeMethods, Reflection };
