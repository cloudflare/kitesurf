// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// CSSStyleDeclaration is a Proxy over a bare target: prototype members route
// to the backend, while CSS property names route to the handler.
import type * as Idl from "./idl/types.generated.js";
import { markPageProxy } from "./page-proxy-hooks.js";
import { dom } from "./state.js";
import { cssPropCamelToKebab } from "./util/strings.js";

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

// The names behind the indexes come from the handlers of the proxies, since no class can declare a
// member for each.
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
    // The members are on the prototype, so no CSS property has to be computed for them.
    if (isMember(target, prop) || !this.#css.getOwnPropertyDescriptor) {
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

function declarationProxy(
  backend: StyleDeclarationBackend,
  traps: ProxyHandler<StyleDeclaration>,
): StyleDeclaration {
  const target: StyleDeclaration = Object.create(CSSStyleDeclarationCls.prototype);
  const proxy = new Proxy(target, traps);
  markPageProxy(proxy);
  backends.set(proxy, backend);
  return proxy;
}

export function makeStyleDeclaration(
  backend: StyleDeclarationBackend,
  handler: ProxyHandler<object>,
): StyleDeclaration {
  return declarationProxy(backend, new DeclarationTraps(handler));
}

// The rules that have a name as a property, as the bits that the core answers. An element's style
// has the properties of a style rule.
export const IN_STYLE_RULE = 1;
export const IN_PAGE_RULE = 2;
export const IN_FONT_FACE_RULE = 4;
const IN_ANY_RULE = IN_STYLE_RULE | IN_PAGE_RULE | IN_FONT_FACE_RULE;

interface StyleName {
  css: string;
  kinds: number;
}

// What each name that scripts used on a style object stands for. Pages use few names, but nothing
// stops one from making them up without end.
const MAX_STYLE_NAMES = 2048;
const styleNames = new Map<string, StyleName>();

const DASHED_NAME = /^-?[a-z][a-z0-9]*(?:-[a-z0-9]+)*$/;
const CAMEL_NAME = /^[A-Za-z][A-Za-z0-9]*$/;
// `webkitTransform` has a lower case twin of `WebkitTransform`. The other vendors have none, and
// a dashed name starts with the dash.
const NO_VENDOR_NAME = /^(?:(?:webkit|moz|ms|o)-|(?:moz|ms|o)[A-Z])/;
const INDEX = /^(?:0|[1-9][0-9]*)$/;

function readStyleName(prop: string): StyleName {
  if (prop.startsWith("--")) return { css: prop, kinds: IN_ANY_RULE };
  const isName = (prop.includes("-") ? DASHED_NAME : CAMEL_NAME).test(prop);
  if (!isName || NO_VENDOR_NAME.test(prop)) return { css: "", kinds: 0 };
  const css = prop === "cssFloat" ? "float" : cssPropCamelToKebab(prop);
  return { css, kinds: dom.styleNameKinds(css) };
}

function styleName(prop: string): StyleName {
  let name = styleNames.get(prop);
  if (!name) {
    name = readStyleName(prop);
    if (styleNames.size >= MAX_STYLE_NAMES) styleNames.clear();
    styleNames.set(prop, name);
  }
  return name;
}

// A style object that a script can change: of an element or of a rule. The object is its own proxy
// handler, so a page that holds thousands keeps for each only what the subclass has to know.
export abstract class EditableStyle
  implements StyleDeclarationBackend, ProxyHandler<StyleDeclaration>
{
  // Which of the bits above says that the object has a property. The rule decides it, so nothing
  // has to be kept for it.
  abstract kind(): number;
  abstract cssText(): string;
  abstract setCssText(text: unknown): void;
  abstract length(): number;
  abstract item(index: number): string;
  abstract getPropertyValue(property: unknown): string;
  abstract getPropertyPriority(property: unknown): string;
  abstract setProperty(property: unknown, value: unknown, priority?: unknown): void;
  abstract removeProperty(property: unknown): string;
  abstract parentRule(): Idl.CSSRule | null;

  declaration(): StyleDeclaration {
    return declarationProxy(this, this);
  }
  // The page runs between two of the names and can change the declarations, so each is looked up
  // when it is due.
  *names(): Iterator<string> {
    for (let i = 0; i < this.length(); i++) yield this.item(i);
  }

  // The CSS name that `prop` stands for. Null is for the members, and for all other names: those
  // belong to the page, which finds there what it put there.
  protected cssName(target: object, prop: string | symbol): string | null {
    if (typeof prop === "symbol" || isMember(target, prop)) return null;
    const { css, kinds } = styleName(prop);
    return kinds & this.kind() ? css : null;
  }
  get(target: StyleDeclaration, prop: string | symbol, receiver: unknown): unknown {
    if (typeof prop === "symbol" || isMember(target, prop)) {
      return Reflect.get(target, prop, receiver);
    }
    const { css, kinds } = styleName(prop);
    if (kinds & this.kind()) return this.getPropertyValue(css);
    return INDEX.test(prop) ? this.item(Number(prop)) || undefined : undefined;
  }
  set(target: StyleDeclaration, prop: string | symbol, value: unknown, receiver: unknown): boolean {
    const name = this.cssName(target, prop);
    if (name === null) return Reflect.set(target, prop, value, receiver);
    this.setProperty(name, value);
    return true;
  }
  // Scripts test this way whether a property is supported, declared or not. A custom property has
  // no attribute on the object, so it never is.
  has(target: StyleDeclaration, prop: string | symbol): boolean {
    const name = this.cssName(target, prop);
    return name === null ? prop in target : !name.startsWith("--");
  }
  deleteProperty(target: StyleDeclaration, prop: string | symbol): boolean {
    const name = this.cssName(target, prop);
    if (name === null) return Reflect.deleteProperty(target, prop);
    this.removeProperty(name);
    return true;
  }
  // As for a computed style, because the live names cannot be on a non-extensible target.
  // A script that freezes the object gets a TypeError.
  preventExtensions(): boolean {
    return false;
  }
}
