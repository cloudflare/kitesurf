// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Goes in front of the bundles that share a global with the page. Their collections get their own
// copies of the methods, so a page that replaces Map.prototype.get and the like cannot break them.
// Code that takes a collection from the page, or gives it one, must name globalThis.Map.
export const OWN_COLLECTIONS = `const [Map, Set, WeakMap, WeakSet] = (() => {
  const O = globalThis.Object;
  const R = globalThis.Reflect;
  const own = (Native, Own) => {
    for (const key of R.ownKeys(Native.prototype)) {
      if (key === "constructor") continue;
      O.defineProperty(Own.prototype, key, O.getOwnPropertyDescriptor(Native.prototype, key));
    }
    return Own;
  };
  const { Map, Set, WeakMap, WeakSet } = globalThis;
  return [
    own(Map, class extends Map {}),
    own(Set, class extends Set {}),
    own(WeakMap, class extends WeakMap {}),
    own(WeakSet, class extends WeakSet {}),
  ];
})();
`;
