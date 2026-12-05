// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Stores explicitly set element references, keyed by element and content attribute. ARIA element
// reflection and popovertarget each hold several attributes on one element, so the attribute is
// part of the key. Element's attribute mutation path clears the entry for the attribute it writes,
// which is what makes a page write replace an explicitly set reference.

import type { Element } from "./element.js";

const explicitElements = new WeakMap<object, Map<string, Element>>();
const explicitElementLists = new WeakMap<object, Map<string, ReadonlyArray<Element>>>();

function byAttribute<T>(registry: WeakMap<object, Map<string, T>>, owner: object): Map<string, T> {
  let map = registry.get(owner);
  if (!map) {
    map = new Map();
    registry.set(owner, map);
  }
  return map;
}

function setExplicitElement(owner: object, attribute: string, value: Element): void {
  byAttribute(explicitElements, owner).set(attribute, value);
}

function getExplicitElement(owner: object, attribute: string): Element | undefined {
  return explicitElements.get(owner)?.get(attribute);
}

function setExplicitElementList(
  owner: object,
  attribute: string,
  value: ReadonlyArray<Element>,
): void {
  byAttribute(explicitElementLists, owner).set(attribute, value);
}

function getExplicitElementList(
  owner: object,
  attribute: string,
): ReadonlyArray<Element> | undefined {
  return explicitElementLists.get(owner)?.get(attribute);
}

function clearExplicitElement(owner: object, attribute: string): void {
  explicitElements.get(owner)?.delete(attribute);
  explicitElementLists.get(owner)?.delete(attribute);
}

export {
  clearExplicitElement,
  getExplicitElement,
  getExplicitElementList,
  setExplicitElement,
  setExplicitElementList,
};
