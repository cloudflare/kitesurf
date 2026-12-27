// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const names = Array.from({ length: 64 }, (_, i) => "key" + i);
  const map = new Map(names.map((n, i) => [n, i]));
  const set = new Set(names);
  const objects = names.map((n) => ({ n }));
  const weak = new WeakMap(objects.map((o) => [o, 1]));
  const bytes = new Uint8Array(256);
  return {
    collection__map_get_string: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = map.get(names[i & 63]);
        }
        return r;
      };
    })(),
    collection__map_set_existing: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          map.set(names[i & 63], i);
        }
        return r;
      };
    })(),
    collection__map_has_missing: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = map.has("nothing");
        }
        return r;
      };
    })(),
    collection__map_build_16: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const m = new Map();
          for (let k = 0; k < 16; k++) m.set(names[k], k);
          r = m;
        }
        return r;
      };
    })(),
    collection__map_number_keys: (() => {
      let r;
      const m = new Map(names.map((n, k) => [k, n]));
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = m.get(i & 63);
        }
        return r;
      };
    })(),
    collection__map_object_keys: (() => {
      let r;
      const m = new Map(objects.map((o) => [o, 1]));
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = m.get(objects[i & 63]);
        }
        return r;
      };
    })(),
    collection__map_forEach: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          map.forEach((v) => {
            s += v;
          });
          r = s;
        }
        return r;
      };
    })(),
    collection__map_to_array: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = Array.from(map.values());
        }
        return r;
      };
    })(),
    collection__map_add_delete: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          map.set("extra", i);
          r = map.delete("extra");
        }
        return r;
      };
    })(),
    collection__set_has: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = set.has(names[i & 63]);
        }
        return r;
      };
    })(),
    collection__set_add_delete: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          set.add("extra");
          r = set.delete("extra");
        }
        return r;
      };
    })(),
    collection__set_build_16: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const s = new Set();
          for (let k = 0; k < 16; k++) s.add(names[k]);
          r = s;
        }
        return r;
      };
    })(),
    collection__weakmap_get: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = weak.get(objects[i & 63]);
        }
        return r;
      };
    })(),
    collection__weakmap_set: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          weak.set(objects[i & 63], i);
        }
        return r;
      };
    })(),
    collection__symbol_key: (() => {
      let r;
      const key = Symbol("k");
      const o = { [key]: 1 };
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = o[key];
        }
        return r;
      };
    })(),
    collection__typed_read_write: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          bytes[i & 255] = i;
          r = bytes[(i + 1) & 255];
        }
        return r;
      };
    })(),
    collection__typed_create_64: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Uint8Array(64);
        }
        return r;
      };
    })(),
    collection__typed_set: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Uint8Array(256);
          r.set(bytes);
        }
        return r;
      };
    })(),
    collection__typed_subarray: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = bytes.subarray(8, 64);
        }
        return r;
      };
    })(),
    collection__object_as_map: (() => {
      let r;
      const o = Object.fromEntries(map);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = o[names[i & 63]];
        }
        return r;
      };
    })(),
  };
})();
