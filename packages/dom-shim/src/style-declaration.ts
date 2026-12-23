// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSStyleDeclaration is a Proxy over a bare target: prototype members route
// to the backend, while CSS property names route to the handler.
import { scanDeclarationValue } from "./cssom-compat.js";
import type * as Idl from "./idl/types.generated.js";
import { toDOMString } from "./webidl-binding.js";
import { finalizeInterface, idlInterfaceMeta } from "./webidl.js";

const IMPORTANT_TAIL = /^\s*important\s*$/i;

// `!important` is a declaration flag, so a value that carries its own is invalid
// and the whole setProperty() call is ignored.
function carriesImportantFlag(value: string): boolean {
  const scan = scanDeclarationValue(value);
  if (scan.lastTopLevelBang < 0) return false;
  return IMPORTANT_TAIL.test(value.slice(scan.lastTopLevelBang + 1));
}

export interface StyleDeclarationBackend {
  cssText(): string;
  setCssText(text: unknown): void;
  length(): number;
  // An unsigned long already: the prototype's item() converts it.
  item(index: number): string;
  getPropertyValue(property: unknown): string;
  getPropertyPriority(property: unknown): string;
  setProperty(property: unknown, value: unknown, priority: unknown): void;
  removeProperty(property: unknown): string;
  parentRule(): Idl.CSSRule | null;
  names(): Iterator<string>;
}

const backends = new WeakMap<object, StyleDeclarationBackend>();

function backendOf(self: object): StyleDeclarationBackend {
  const backend = backends.get(self);
  if (!backend) throw new TypeError("Illegal invocation");
  return backend;
}

// Only the computed style's handler serves the indexed reads.
export class CSSStyleDeclarationCls implements Idl.CSSStyleDeclaration {
  readonly [index: number]: string;
  constructor() {
    throw new TypeError("Illegal constructor");
  }
  get cssText() {
    return backendOf(this).cssText();
  }
  // [LegacyNullToEmptyString]: null clears the block, while undefined reaches
  // the parser as "undefined" and parses to no declarations.
  set cssText(text: string) {
    backendOf(this).setCssText(toDOMString(text, true));
  }
  get length() {
    return backendOf(this).length();
  }
  // The IDL's unsigned long, converted once for every backend.
  item(index: number) {
    if (arguments.length < 1) throw new TypeError("item: 1 argument required");
    return backendOf(this).item(Number(index) >>> 0);
  }
  getPropertyValue(property: string) {
    if (arguments.length < 1) throw new TypeError("getPropertyValue: 1 argument required");
    return backendOf(this).getPropertyValue(property);
  }
  getPropertyPriority(property: string) {
    if (arguments.length < 1) throw new TypeError("getPropertyPriority: 1 argument required");
    return backendOf(this).getPropertyPriority(property);
  }
  setProperty(property: string, value: string, priority?: string) {
    if (arguments.length < 2) throw new TypeError("setProperty: 2 arguments required");
    const backend = backendOf(this);
    const name = toDOMString(property);
    // The optional priority defaults to "" and is [LegacyNullToEmptyString].
    const priorityText = priority === undefined ? "" : toDOMString(priority, true);
    // Only "" or "important" (ASCII case-insensitive) is a priority; any other
    // value, and a value that carries `!important`, leaves the declaration alone.
    const important = priorityText.toLowerCase() === "important";
    if (priorityText !== "" && !important) return;
    const text = toDOMString(value, true);
    if (carriesImportantFlag(text)) return;
    backend.setProperty(name, text, important ? "important" : "");
  }
  removeProperty(property: string) {
    if (arguments.length < 1) throw new TypeError("removeProperty: 1 argument required");
    return backendOf(this).removeProperty(property);
  }
  get parentRule() {
    return backendOf(this).parentRule();
  }
  [Symbol.iterator](): Iterator<string> {
    return backendOf(this).names();
  }
}

// What a declaration object answers: CSSStyleDeclaration's members from the
// prototype, and every CSS property (cssFloat, margin-top, ...) from the
// handler.
export type StyleDeclaration = CSSStyleDeclarationCls &
  Idl.CSSStyleProperties &
  Idl.CSSPageDescriptors;

// The target holds page expandos. Reflection traps merge those keys with CSS
// properties; preventExtensions refuses because its live indexed surface
// cannot be represented on a non-extensible target.
export function makeStyleDeclaration(
  backend: StyleDeclarationBackend,
  handler: ProxyHandler<object>,
): StyleDeclaration {
  const target: StyleDeclaration = Object.create(CSSStyleDeclarationCls.prototype);
  const ownsProp = (t: object, prop: PropertyKey) => Object.prototype.hasOwnProperty.call(t, prop);
  const isMember = (t: object, prop: PropertyKey) =>
    typeof prop === "symbol" || prop in CSSStyleDeclarationCls.prototype || ownsProp(t, prop);
  const proxy = new Proxy<StyleDeclaration>(target, {
    ...handler,
    get(t, prop, receiver) {
      if (isMember(t, prop)) return Reflect.get(t, prop, receiver);
      return handler.get ? handler.get(t, prop, receiver) : undefined;
    },
    set(t, prop, value, receiver) {
      if (isMember(t, prop)) return Reflect.set(t, prop, value, receiver);
      return handler.set ? handler.set(t, prop, value, receiver) : false;
    },
    has(t, prop) {
      if (prop in t) return true;
      return handler.has ? handler.has(t, prop) : false;
    },
    deleteProperty(t, prop) {
      if (ownsProp(t, prop) || !handler.deleteProperty) return Reflect.deleteProperty(t, prop);
      return handler.deleteProperty(t, prop);
    },
    ownKeys(t) {
      const keys = handler.ownKeys ? Array.from(handler.ownKeys(t)) : [];
      const seen = new Set(keys);
      for (const key of Reflect.ownKeys(t)) {
        if (!seen.has(key)) keys.push(key);
      }
      return keys;
    },
    getOwnPropertyDescriptor(t, prop) {
      if (ownsProp(t, prop) || !handler.getOwnPropertyDescriptor) {
        return Reflect.getOwnPropertyDescriptor(t, prop);
      }
      return handler.getOwnPropertyDescriptor(t, prop);
    },
    preventExtensions() {
      return false;
    },
  });
  backends.set(proxy, backend);
  backends.set(target, backend);
  return proxy;
}

// The declaration interfaces install their attributes on the prototype; the instances come
// from makeStyleDeclaration, whose proxy target already carries CSSStyleDeclarationCls's
// prototype, so the CSS property names keep routing to the handler.
function defineDelegatingAccessor(proto: object, jsName: string, cssName: string): void {
  Object.defineProperty(proto, jsName, {
    configurable: true,
    enumerable: true,
    get(this: CSSStyleDeclarationCls): string {
      return this.getPropertyValue(cssName);
    },
    set(this: CSSStyleDeclarationCls, value: string): void {
      this.setProperty(cssName, String(value));
    },
  });
}

class CSSStyleProperties extends CSSStyleDeclarationCls {
  constructor() {
    // CSSStyleDeclarationCls's constructor throws Illegal constructor, so neither can be newed.
    super();
  }
}

// The interface members are the delegating accessors installed below.
interface CSSStyleProperties extends Idl.CSSStyleProperties {}

defineDelegatingAccessor(CSSStyleProperties.prototype, "cssFloat", "float");

class CSSPageDescriptors extends CSSStyleDeclarationCls {
  constructor() {
    // CSSStyleDeclarationCls's constructor throws Illegal constructor, so neither can be newed.
    super();
  }
}

interface CSSPageDescriptors extends Idl.CSSPageDescriptors {}

const PAGE_DESCRIPTOR_MAP: ReadonlyArray<readonly [string, string]> = [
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

for (const [jsName, cssName] of PAGE_DESCRIPTOR_MAP) {
  defineDelegatingAccessor(CSSPageDescriptors.prototype, jsName, cssName);
}

for (const [name, ctor] of [
  ["CSSStyleProperties", CSSStyleProperties],
  ["CSSPageDescriptors", CSSPageDescriptors],
] as const) {
  finalizeInterface(
    ctor,
    idlInterfaceMeta(name, { parent: CSSStyleDeclarationCls, brandOps: true, brandAttrs: true }),
  );
}

export { CSSStyleProperties, CSSPageDescriptors };
