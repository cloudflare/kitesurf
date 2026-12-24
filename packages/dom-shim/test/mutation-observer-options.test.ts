// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

import { describe, expect, it } from "vitest";
import { MutationObserverImpl } from "../src/mutations/observer.js";

// The options reach observe() as the page wrote them, untyped. observe() only needs a
// target with an id, so a bare object stands in and the record queue is never reached.
function observe(options: unknown): void {
  const observer = new MutationObserverImpl(() => {});
  Reflect.apply(observer.observe, observer, [{ _id: 1 }, options]);
}

describe("MutationObserver.observe option validation", () => {
  it("rejects a contradictory attributes or characterData flag", () => {
    expect(() => observe({ attributes: false, attributeOldValue: false })).toThrow(TypeError);
    expect(() => observe({ attributes: false, attributeFilter: [] })).toThrow(TypeError);
    expect(() => observe({ characterData: false, characterDataOldValue: false })).toThrow(
      TypeError,
    );
    // Negative control: the same members without the false flag are accepted.
    expect(() => observe({ attributes: true, attributeOldValue: false })).not.toThrow();
    expect(() => observe({ characterData: true, characterDataOldValue: false })).not.toThrow();
    expect(() => observe({ childList: true })).not.toThrow();
  });

  it("converts attributeFilter as a sequence of strings", () => {
    // Only an object with a callable iterator converts to a sequence.
    expect(() => observe({ attributes: true, attributeFilter: "ab" })).toThrow(TypeError);
    expect(() => observe({ attributes: true, attributeFilter: null })).toThrow(TypeError);
    expect(() => observe({ attributes: true, attributeFilter: 5 })).toThrow(TypeError);
    const arrayLike = { length: 1, 0: "a" };
    expect(() => observe({ attributes: true, attributeFilter: arrayLike })).toThrow(TypeError);
    // A symbol entry cannot convert to a string.
    expect(() => observe({ attributes: true, attributeFilter: [Symbol("a")] })).toThrow(TypeError);
    // Negative controls: an array, a set and a generator all convert.
    expect(() => observe({ attributes: true, attributeFilter: ["a"] })).not.toThrow();
    expect(() => observe({ attributes: true, attributeFilter: new Set(["a"]) })).not.toThrow();
    const generator = (function* () {
      yield "a";
    })();
    expect(() => observe({ attributes: true, attributeFilter: generator })).not.toThrow();
    // An absent filter is not a sequence at all.
    expect(() => observe({ attributes: true, attributeFilter: undefined })).not.toThrow();
  });
});
