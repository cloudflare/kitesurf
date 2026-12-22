// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Implements `element.style` on the declarations that the core parsed for the cascade, so a page
// that moves many elements by script holds no second copy of them.

import type { DomHandle } from "../../../core/pkg/kitesurf_core";
import { ksInternals } from "../internals.js";
import { recordAttributeMutation, wantsOldAttributeValues } from "../mutations/observer.js";
import { bumpMutationSeq } from "../mutations/seq.js";
import { nodeHandle } from "../node-base.js";
import { cdpMutations, dom } from "../state.js";
import { EditableStyle, IN_STYLE_RULE, type StyleDeclaration } from "../style-declaration.js";
import { cssPropToCamel } from "../util/strings.js";
import type { Element } from "./element.js";
import { exactAttributeValue, forgetExactAttribute } from "./exact-attributes.js";

const styles = new WeakMap<Element, StyleDeclaration>();

// The same object for each read, as scripts keep it and put their own properties on it.
// https://drafts.csswg.org/cssom/#dom-elementcssinlinestyle-style
export function inlineStyleOf(element: Element): StyleDeclaration {
  let style = styles.get(element);
  if (!style) {
    style = new InlineStyle(element).declaration();
    styles.set(element, style);
  }
  return style;
}

function styleText(id: number): string | null {
  const flat = dom.attributeList(id)?.attributes ?? [];
  for (let i = 0; i < flat.length; i += 2) {
    if (flat[i] === "style") return flat[i + 1];
  }
  return null;
}

// Does around the write what setAttribute does for a new text. The core makes the text only for who
// reads it, so nothing here may read it without need.
function writeStyle(element: Element, write: (handle: DomHandle, id: number) => boolean): void {
  const handle = nodeHandle(element);
  const id = element._id;
  // A parsed document records no change and has no custom elements. Its attributes are always read
  // from its own handle.
  if (handle !== dom) {
    write(handle, id);
    return;
  }
  const isObserved = ksInternals.customElementObservesAttribute?.(element, "style");
  const notify = isObserved ? ksInternals.notifyCustomElementAttributeChanged : undefined;
  let old: string | null = null;
  if (notify || wantsOldAttributeValues()) {
    old = exactAttributeValue(element, "style") ?? styleText(id);
  }
  if (!write(handle, id)) return;
  forgetExactAttribute(element, "style");
  bumpMutationSeq({ attribute: "style", node: id });
  if (ksInternals.cdpDomActive) {
    const value = styleText(id) ?? "";
    cdpMutations.push({ kind: "attributeModified", nodeId: id, name: "style", value });
  }
  recordAttributeMutation(id, "style", null, old);
  notify?.(element, "style", old, styleText(id), null);
}

// A page has one of these for each element it moves or colors, so it knows its element and no more.
// An attribute write leaves nothing here to update.
class InlineStyle extends EditableStyle {
  readonly #element: Element;
  constructor(element: Element) {
    super();
    this.#element = element;
  }
  kind(): number {
    return IN_STYLE_RULE;
  }
  cssText(): string {
    return nodeHandle(this.#element).inlineStyleText(this.#element._id);
  }
  setCssText(text: unknown): void {
    const value = text == null ? "" : String(text);
    writeStyle(this.#element, (handle, id) => handle.setInlineStyleText(id, value));
  }
  length(): number {
    return nodeHandle(this.#element).inlineStyleLength(this.#element._id);
  }
  item(index: number): string {
    return nodeHandle(this.#element).inlineStyleItem(this.#element._id, index);
  }
  getPropertyValue(property: unknown): string {
    return nodeHandle(this.#element).inlineStyleValue(this.#element._id, String(property));
  }
  getPropertyPriority(property: unknown): string {
    const handle = nodeHandle(this.#element);
    const isImportant = handle.inlineStyleIsImportant(this.#element._id, String(property));
    return isImportant ? "important" : "";
  }
  // An empty value removes the property, and an unknown priority makes the call do nothing.
  // https://drafts.csswg.org/cssom/#dom-cssstyledeclaration-setproperty
  setProperty(property: unknown, value: unknown, priority?: unknown): void {
    const text = value == null ? "" : String(value);
    if (text === "") {
      this.removeProperty(property);
      return;
    }
    const flag = priority == null ? "" : String(priority).toLowerCase();
    if (flag !== "" && flag !== "important") return;
    const name = String(property);
    writeStyle(this.#element, (handle, id) =>
      handle.setInlineStyleProperty(id, name, text, flag !== ""),
    );
  }
  removeProperty(property: unknown): string {
    const name = String(property);
    let old: string | undefined;
    writeStyle(this.#element, (handle, id) => {
      old = handle.removeInlineStyleProperty(id, name);
      return old !== undefined;
    });
    return old ?? "";
  }
  parentRule(): null {
    return null;
  }

  // The declared properties are keys of the object, for scripts that copy or list a style. What the
  // page put there comes after them.
  ownKeys(target: StyleDeclaration): Array<string | symbol> {
    const keys = new Set<string | symbol>();
    for (let i = 0; i < this.length(); i++) keys.add(cssPropToCamel(this.item(i)));
    for (const key of Reflect.ownKeys(target)) keys.add(key);
    return Array.from(keys);
  }
  getOwnPropertyDescriptor(
    target: StyleDeclaration,
    prop: string | symbol,
  ): PropertyDescriptor | undefined {
    const name = this.cssName(target, prop);
    for (let i = 0; name !== null && i < this.length(); i++) {
      if (this.item(i) !== name) continue;
      const value = this.getPropertyValue(name);
      return { value, writable: true, enumerable: true, configurable: true };
    }
    return Reflect.getOwnPropertyDescriptor(target, prop);
  }
}
