// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSStyleDeclaration is a Proxy over a bare target: prototype members route
// to the backend, while CSS property names route to the handler.
import type * as Idl from "./idl/types.generated.js";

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
  set cssText(text: string) {
    backendOf(this).setCssText(text);
  }
  get length() {
    return backendOf(this).length();
  }
  // The IDL's unsigned long, converted once for every backend.
  item(index: number) {
    return backendOf(this).item(Number(index) >>> 0);
  }
  getPropertyValue(property: string) {
    return backendOf(this).getPropertyValue(property);
  }
  getPropertyPriority(property: string) {
    return backendOf(this).getPropertyPriority(property);
  }
  // The backends convert the property names and values, so these arguments
  // pass through as the page gave them.
  setProperty(property: string, value: string, priority?: string) {
    backendOf(this).setProperty(property, value, priority);
  }
  removeProperty(property: string) {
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

const ownsProp = (target: object, prop: PropertyKey): boolean =>
  Object.prototype.hasOwnProperty.call(target, prop);

const isMember = (target: object, prop: PropertyKey): boolean =>
  typeof prop === "symbol" || prop in CSSStyleDeclarationCls.prototype || ownsProp(target, prop);

// The target holds page expandos, and `css` answers for the CSS properties. The traps are shared:
// as closures they would cost each object more than all that it has to remember.
class DeclarationTraps implements ProxyHandler<StyleDeclaration> {
  readonly #css: ProxyHandler<object>;
  constructor(css: ProxyHandler<object>) {
    this.#css = css;
  }
  get(target: StyleDeclaration, prop: string | symbol, receiver: unknown): unknown {
    if (isMember(target, prop)) return Reflect.get(target, prop, receiver);
    return this.#css.get?.(target, prop, receiver);
  }
  set(target: StyleDeclaration, prop: string | symbol, value: unknown, receiver: unknown): boolean {
    if (isMember(target, prop)) return Reflect.set(target, prop, value, receiver);
    return this.#css.set?.(target, prop, value, receiver) ?? false;
  }
  has(target: StyleDeclaration, prop: string | symbol): boolean {
    return prop in target || (this.#css.has?.(target, prop) ?? false);
  }
  deleteProperty(target: StyleDeclaration, prop: string | symbol): boolean {
    if (ownsProp(target, prop) || !this.#css.deleteProperty) {
      return Reflect.deleteProperty(target, prop);
    }
    return this.#css.deleteProperty(target, prop);
  }
  ownKeys(target: StyleDeclaration): ArrayLike<string | symbol> {
    const keys = Array.from(this.#css.ownKeys?.(target) ?? []);
    const seen = new Set(keys);
    for (const key of Reflect.ownKeys(target)) {
      if (!seen.has(key)) keys.push(key);
    }
    return keys;
  }
  getOwnPropertyDescriptor(
    target: StyleDeclaration,
    prop: string | symbol,
  ): PropertyDescriptor | undefined {
    if (ownsProp(target, prop) || !this.#css.getOwnPropertyDescriptor) {
      return Reflect.getOwnPropertyDescriptor(target, prop);
    }
    return this.#css.getOwnPropertyDescriptor(target, prop);
  }
  // Refused, because the live indexed surface cannot be represented on a non-extensible target.
  // A script that freezes the object gets a TypeError.
  preventExtensions(): boolean {
    return false;
  }
}

export function makeStyleDeclaration(
  backend: StyleDeclarationBackend,
  handler: ProxyHandler<object>,
): StyleDeclaration {
  const target: StyleDeclaration = Object.create(CSSStyleDeclarationCls.prototype);
  const proxy = new Proxy(target, new DeclarationTraps(handler));
  backends.set(proxy, backend);
  return proxy;
}
