// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Keeps the attribute values that the core cannot store. `element.ts` and the inline style both
// write attributes, and neither can import the other for this.

import type { Element } from "./element.js";

// wasm receives UTF-8, so a lone surrogate reaches the core as U+FFFD. Reads return the exact
// string, and an ID selector can tell a real U+FFFD from one that was put in its place.
const exactLoneSurrogateAttrs = new WeakMap<Element, Map<string, string>>();

// A high surrogate without a low one after it, or a low one without a high one before it. Such a
// string has no UTF-8 form.
function hasLoneSurrogate(value: string): boolean {
  for (let i = 0; i < value.length; i++) {
    const code = value.charCodeAt(i);
    if (code >= 0xd800 && code <= 0xdbff) {
      const next = value.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) {
        i++;
        continue;
      }
      return true;
    }
    if (code >= 0xdc00 && code <= 0xdfff) return true;
  }
  return false;
}

// Records the exact value only while it has a lone surrogate; a normal write or a
// removal clears the entry, so ordinary attributes never allocate.
export function recordExactAttribute(el: Element, name: string, value: string): void {
  const exact = exactLoneSurrogateAttrs.get(el);
  if (!hasLoneSurrogate(value)) {
    if (exact) {
      exact.delete(name);
      if (exact.size === 0) exactLoneSurrogateAttrs.delete(el);
    }
    return;
  }
  if (exact) {
    exact.set(name, value);
  } else {
    const created = new Map<string, string>();
    created.set(name, value);
    exactLoneSurrogateAttrs.set(el, created);
  }
}

export function forgetExactAttribute(el: Element, name: string): void {
  const exact = exactLoneSurrogateAttrs.get(el);
  if (!exact) return;
  exact.delete(name);
  if (exact.size === 0) exactLoneSurrogateAttrs.delete(el);
}

export function exactAttributeValue(el: Element, name: string): string | undefined {
  return exactLoneSurrogateAttrs.get(el)?.get(name);
}
