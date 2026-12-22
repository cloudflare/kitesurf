// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The objects that SVG elements reflect their attributes with: lengths, transforms and lists of
// them. Each one is a view of a piece of text, so a write reaches the attribute at once.

import { DOMMatrix } from "../css-typed-om.js";

// A piece of text that an object shows and writes: an attribute, or one item of a list. Reading it
// each time keeps the object right after a script writes the attribute.
export interface TextSlot {
  read(): string;
  write(text: string): void;
}

const ValueToken = Symbol("kitesurfSvgValue");

function checkToken(token: unknown): void {
  if (token !== ValueToken) throw new TypeError("Illegal constructor");
}

// The text of an item that is in a list, or that a script made and did not add to one yet.
// `changed` writes the list that it is in.
class ItemSlot implements TextSlot {
  changed: (() => void) | null = null;
  constructor(public text: string) {}
  read(): string {
    return this.text;
  }
  write(text: string): void {
    this.text = text;
    this.changed?.();
  }
}

const itemSlots = new WeakMap<object, ItemSlot>();

const LENGTH_UNITS = ["", "", "%", "em", "ex", "px", "cm", "mm", "in", "pt", "pc"];

function unitTypeOf(text: string): number {
  const unit = /[a-z%]*$/i.exec(text.trim())?.[0].toLowerCase() ?? "";
  return Math.max(LENGTH_UNITS.lastIndexOf(unit), 0);
}

export class SVGLength {
  static readonly SVG_LENGTHTYPE_UNKNOWN = 0;
  static readonly SVG_LENGTHTYPE_NUMBER = 1;
  static readonly SVG_LENGTHTYPE_PERCENTAGE = 2;
  static readonly SVG_LENGTHTYPE_EMS = 3;
  static readonly SVG_LENGTHTYPE_EXS = 4;
  static readonly SVG_LENGTHTYPE_PX = 5;
  static readonly SVG_LENGTHTYPE_CM = 6;
  static readonly SVG_LENGTHTYPE_MM = 7;
  static readonly SVG_LENGTHTYPE_IN = 8;
  static readonly SVG_LENGTHTYPE_PT = 9;
  static readonly SVG_LENGTHTYPE_PC = 10;
  readonly #slot: TextSlot;
  readonly #resolve: (text: string) => number;
  constructor(slot: TextSlot, resolve: (text: string) => number, token?: symbol) {
    checkToken(token);
    this.#slot = slot;
    this.#resolve = resolve;
  }
  get unitType(): number {
    return unitTypeOf(this.#slot.read());
  }
  // Most lengths are plain numbers, which need no layout to refer to.
  // Only the others are worth a call into the core.
  get value(): number {
    const text = this.#slot.read();
    const number = parseFloat(text);
    const isPlain = unitTypeOf(text) === SVGLength.SVG_LENGTHTYPE_NUMBER && !Number.isNaN(number);
    return isPlain ? number : this.#resolve(text);
  }
  set value(value: number) {
    this.#slot.write(String(Number(value)));
  }
  get valueInSpecifiedUnits(): number {
    return parseFloat(this.#slot.read()) || 0;
  }
  set valueInSpecifiedUnits(value: number) {
    this.newValueSpecifiedUnits(this.unitType, value);
  }
  get valueAsString(): string {
    return this.#slot.read();
  }
  set valueAsString(text: string) {
    this.#slot.write(String(text));
  }
  newValueSpecifiedUnits(unitType: number, value: number): void {
    this.#slot.write(`${Number(value)}${LENGTH_UNITS[unitType] ?? ""}`);
  }
}

const TRANSFORM_NAMES = ["", "matrix", "translate", "scale", "rotate", "skewX", "skewY"];

function matrixOf(name: string, numbers: readonly number[]): DOMMatrix {
  const [x = 0, y, z = 0] = numbers;
  const identity = new DOMMatrix();
  switch (name) {
    case "matrix":
      return numbers.length === 6 ? new DOMMatrix(numbers) : identity;
    case "translate":
      return identity.translate(x, y ?? 0);
    case "scale":
      return identity.scale(x, y ?? x);
    case "rotate":
      return identity
        .translate(y ?? 0, z)
        .rotate(x)
        .translate(-(y ?? 0), -z);
    case "skewX":
      return identity.skewX(x);
    case "skewY":
      return identity.skewY(x);
    default:
      return identity;
  }
}

export type Matrix2D = Readonly<Record<"a" | "b" | "c" | "d" | "e" | "f", number>>;

export class SVGTransform {
  static readonly SVG_TRANSFORM_UNKNOWN = 0;
  static readonly SVG_TRANSFORM_MATRIX = 1;
  static readonly SVG_TRANSFORM_TRANSLATE = 2;
  static readonly SVG_TRANSFORM_SCALE = 3;
  static readonly SVG_TRANSFORM_ROTATE = 4;
  static readonly SVG_TRANSFORM_SKEWX = 5;
  static readonly SVG_TRANSFORM_SKEWY = 6;
  readonly #slot: TextSlot;
  constructor(slot: TextSlot, token?: symbol) {
    checkToken(token);
    this.#slot = slot;
  }
  get #name(): string {
    return this.#slot.read().split("(")[0].trim();
  }
  get #numbers(): number[] {
    const [, list = ""] = this.#slot.read().split("(");
    return Array.from(list.matchAll(/[-+]?(?:\d+\.?\d*|\.\d+)(?:e[-+]?\d+)?/gi), Number);
  }
  #set(type: number, ...numbers: number[]): void {
    this.#slot.write(`${TRANSFORM_NAMES[type]}(${numbers.map(Number).join(" ")})`);
  }
  get type(): number {
    return Math.max(TRANSFORM_NAMES.indexOf(this.#name), 0);
  }
  get matrix(): DOMMatrix {
    return matrixOf(this.#name, this.#numbers);
  }
  get angle(): number {
    return this.type >= SVGTransform.SVG_TRANSFORM_ROTATE ? (this.#numbers[0] ?? 0) : 0;
  }
  setMatrix({ a, b, c, d, e, f }: Matrix2D): void {
    this.#set(SVGTransform.SVG_TRANSFORM_MATRIX, a, b, c, d, e, f);
  }
  setTranslate(x: number, y: number): void {
    this.#set(SVGTransform.SVG_TRANSFORM_TRANSLATE, x, y);
  }
  setScale(x: number, y: number): void {
    this.#set(SVGTransform.SVG_TRANSFORM_SCALE, x, y);
  }
  setRotate(angle: number, x: number, y: number): void {
    this.#set(SVGTransform.SVG_TRANSFORM_ROTATE, angle, x, y);
  }
  setSkewX(angle: number): void {
    this.#set(SVGTransform.SVG_TRANSFORM_SKEWX, angle);
  }
  setSkewY(angle: number): void {
    this.#set(SVGTransform.SVG_TRANSFORM_SKEWY, angle);
  }
}

// A list whose items are the matches of `pattern` in an attribute. Its items are published under
// their indices too, because pages read both `list[0]` and `list.getItem(0)`.
class ValueList<T extends object> {
  readonly [index: number]: T;
  readonly #slot: TextSlot;
  readonly #pattern: RegExp;
  readonly #make: (slot: ItemSlot) => T;
  #text: string | null = null;
  #items: T[] = [];
  #published = 0;
  constructor(slot: TextSlot, pattern: RegExp, make: (slot: ItemSlot) => T, token?: symbol) {
    checkToken(token);
    this.#slot = slot;
    this.#pattern = pattern;
    this.#make = make;
    this.#current();
  }
  #newItem(text: string): T {
    const slot = new ItemSlot(text);
    const item = this.#make(slot);
    itemSlots.set(item, slot);
    return item;
  }
  // An item that is in a list stays there, and the other list gets a copy.
  // Two lists cannot both write the same item.
  #adopt(item: T): T {
    const slot = itemSlots.get(item);
    if (!slot) throw new TypeError("The item has another type than the list");
    const own = slot.changed ? this.#newItem(slot.text) : item;
    this.#own(own);
    return own;
  }
  #own(item: T): void {
    const slot = itemSlots.get(item);
    if (slot) slot.changed = () => this.#commit();
  }
  #current(): T[] {
    const text = this.#slot.read();
    if (text === this.#text) return this.#items;
    this.#text = text;
    this.#items = Array.from(text.matchAll(this.#pattern), ([item]) => this.#newItem(item));
    for (const item of this.#items) this.#own(item);
    this.#publish();
    return this.#items;
  }
  #publish(): void {
    for (let i = 0; i < Math.max(this.#published, this.#items.length); i++) {
      if (i >= this.#items.length) Reflect.deleteProperty(this, i);
      else {
        const value = this.#items[i];
        Object.defineProperty(this, i, { value, enumerable: true, configurable: true });
      }
    }
    this.#published = this.#items.length;
  }
  #commit(): void {
    this.#text = this.#items.map((item) => itemSlots.get(item)?.text ?? "").join(" ");
    this.#publish();
    this.#slot.write(this.#text);
  }
  #checkIndex(index: number): void {
    if (index >>> 0 < this.#current().length) return;
    throw new DOMException(`The index ${index} is out of bounds`, "IndexSizeError");
  }
  get length(): number {
    return this.#current().length;
  }
  get numberOfItems(): number {
    return this.#current().length;
  }
  getItem(index: number): T {
    this.#checkIndex(index);
    return this.#items[index >>> 0];
  }
  clear(): void {
    this.#current().length = 0;
    this.#commit();
  }
  initialize(item: T): T {
    this.clear();
    return this.appendItem(item);
  }
  appendItem(item: T): T {
    return this.insertItemBefore(item, this.length);
  }
  insertItemBefore(item: T, index: number): T {
    const own = this.#adopt(item);
    this.#current().splice(index >>> 0, 0, own);
    this.#commit();
    return own;
  }
  replaceItem(item: T, index: number): T {
    this.#checkIndex(index);
    const own = this.#adopt(item);
    this.#items.splice(index >>> 0, 1, own);
    this.#commit();
    return own;
  }
  removeItem(index: number): T {
    this.#checkIndex(index);
    const [item] = this.#items.splice(index >>> 0, 1);
    const slot = itemSlots.get(item);
    if (slot) slot.changed = null;
    this.#commit();
    return item;
  }
  [Symbol.iterator](): IterableIterator<T> {
    return this.#current()[Symbol.iterator]();
  }
}

export class SVGLengthList extends ValueList<SVGLength> {}

export function createTransform(): SVGTransform {
  const slot = new ItemSlot("matrix(1 0 0 1 0 0)");
  const transform = new SVGTransform(slot, ValueToken);
  itemSlots.set(transform, slot);
  return transform;
}

export class SVGTransformList extends ValueList<SVGTransform> {
  createSVGTransformFromMatrix(matrix: Matrix2D): SVGTransform {
    const transform = createTransform();
    transform.setMatrix(matrix);
    return transform;
  }
  consolidate(): SVGTransform | null {
    if (this.length === 0) return null;
    const matrices = Array.from(this, (transform) => transform.matrix);
    const product = matrices.reduce((left, right) => left.multiply(right));
    return this.initialize(this.createSVGTransformFromMatrix(product));
  }
}

// Nothing animates, so both values are the same object.
// https://svgwg.org/svg2-draft/types.html#InterfaceSVGAnimatedLength
class AnimatedValue<T> {
  readonly #value: T;
  constructor(value: T, token?: symbol) {
    checkToken(token);
    this.#value = value;
  }
  get baseVal(): T {
    return this.#value;
  }
  get animVal(): T {
    return this.#value;
  }
}

export class SVGAnimatedLength extends AnimatedValue<SVGLength> {}
export class SVGAnimatedLengthList extends AnimatedValue<SVGLengthList> {}
export class SVGAnimatedTransformList extends AnimatedValue<SVGTransformList> {}

type ResolveLength = (text: string) => number;

export function animatedLength(slot: TextSlot, resolve: ResolveLength): SVGAnimatedLength {
  return new SVGAnimatedLength(new SVGLength(slot, resolve, ValueToken), ValueToken);
}

export function animatedLengthList(slot: TextSlot, resolve: ResolveLength): SVGAnimatedLengthList {
  const make = (item: TextSlot) => new SVGLength(item, resolve, ValueToken);
  const list = new SVGLengthList(slot, /[^\s,]+/g, make, ValueToken);
  return new SVGAnimatedLengthList(list, ValueToken);
}

export function animatedTransformList(slot: TextSlot): SVGAnimatedTransformList {
  const make = (item: TextSlot) => new SVGTransform(item, ValueToken);
  const list = new SVGTransformList(slot, /[a-z]+\s*\([^)]*\)/gi, make, ValueToken);
  return new SVGAnimatedTransformList(list, ValueToken);
}
