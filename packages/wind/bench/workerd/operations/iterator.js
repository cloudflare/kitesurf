// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const list = Array.from({ length: 12 }, (_, i) => "v" + i);
  const text = "hello worlds";
  const pairs = list.map((v, i) => [v, i]);
  const map = new Map(pairs);
  const set = new Set(list);
  const numbers = new Set([1, 5, 3, 9]);
  const object = Object.fromEntries(pairs);
  const bytes = new Uint8Array(12);
  function* gen() {
    for (let i = 0; i < 12; i++) yield i;
  }
  function* outer() {
    yield* list;
  }
  const range = {
    [Symbol.iterator]() {
      let k = 0;
      return {
        next() {
          return k < 12 ? { value: k++, done: false } : { value: undefined, done: true };
        },
      };
    },
  };
  return {
    iterator__for_of_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of list) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...list];
        }
        return r;
      };
    })(),
    iterator__from_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(list);
        }
        return r;
      };
    })(),
    iterator__for_of_array_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of list.keys()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_array_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...list.keys()];
        }
        return r;
      };
    })(),
    iterator__from_array_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(list.keys());
        }
        return r;
      };
    })(),
    iterator__for_of_array_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of list.values()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_array_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...list.values()];
        }
        return r;
      };
    })(),
    iterator__from_array_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(list.values());
        }
        return r;
      };
    })(),
    iterator__for_of_array_entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of list.entries()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_array_entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...list.entries()];
        }
        return r;
      };
    })(),
    iterator__from_array_entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(list.entries());
        }
        return r;
      };
    })(),
    iterator__for_of_string: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of text) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_string: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...text];
        }
        return r;
      };
    })(),
    iterator__from_string: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(text);
        }
        return r;
      };
    })(),
    iterator__for_of_map: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of map) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_map: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...map];
        }
        return r;
      };
    })(),
    iterator__from_map: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(map);
        }
        return r;
      };
    })(),
    iterator__for_of_map_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of map.keys()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_map_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...map.keys()];
        }
        return r;
      };
    })(),
    iterator__from_map_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(map.keys());
        }
        return r;
      };
    })(),
    iterator__for_of_map_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of map.values()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_map_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...map.values()];
        }
        return r;
      };
    })(),
    iterator__from_map_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(map.values());
        }
        return r;
      };
    })(),
    iterator__for_of_map_entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of map.entries()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_map_entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...map.entries()];
        }
        return r;
      };
    })(),
    iterator__from_map_entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(map.entries());
        }
        return r;
      };
    })(),
    iterator__for_of_set: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of set) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_set: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...set];
        }
        return r;
      };
    })(),
    iterator__from_set: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(set);
        }
        return r;
      };
    })(),
    iterator__for_of_set_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of set.values()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_set_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...set.values()];
        }
        return r;
      };
    })(),
    iterator__from_set_values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(set.values());
        }
        return r;
      };
    })(),
    iterator__for_of_typed_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of bytes) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_typed_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...bytes];
        }
        return r;
      };
    })(),
    iterator__from_typed_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(bytes);
        }
        return r;
      };
    })(),
    iterator__for_of_generator: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of gen()) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_generator: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...gen()];
        }
        return r;
      };
    })(),
    iterator__from_generator: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(gen());
        }
        return r;
      };
    })(),
    iterator__for_of_own_iterator: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of range) s++;
          r = s;
        }
        return r;
      };
    })(),
    iterator__spread_own_iterator: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = [...range];
        }
        return r;
      };
    })(),
    iterator__from_own_iterator: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = Array.from(range);
        }
        return r;
      };
    })(),
    iterator__for_of_pairs_of_map: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const [k, v] of map) s += v;
          r = s;
        }
        return r;
      };
    })(),
    iterator__for_of_Object_entries: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const [k, v] of Object.entries(object)) s += v;
          r = s;
        }
        return r;
      };
    })(),
    iterator__from_with_function: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Array.from(set, (x) => x);
        }
        return r;
      };
    })(),
    iterator__new_Map_of_pairs: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Map(pairs);
        }
        return r;
      };
    })(),
    iterator__new_Set_of_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Set(list);
        }
        return r;
      };
    })(),
    iterator__new_Map_of_map: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Map(map);
        }
        return r;
      };
    })(),
    iterator__destructure_map_entry: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const [first] = map;
          r = first;
        }
        return r;
      };
    })(),
    iterator__destructure_set: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const [a, b] = set;
          r = b;
        }
        return r;
      };
    })(),
    iterator__Object_fromEntries_of_map: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.fromEntries(map);
        }
        return r;
      };
    })(),
    iterator__call_with_spread_set: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Math.max(...numbers);
        }
        return r;
      };
    })(),
    iterator__next_by_hand: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const it = list[Symbol.iterator]();
          let step;
          while (!(step = it.next()).done) r = step.value;
        }
        return r;
      };
    })(),
    iterator__generator_delegate: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = [...outer()];
        }
        return r;
      };
    })(),
    iterator__for_of_arguments: (() => {
      let r;
      function f() {
        let s = 0;
        for (const x of arguments) s += x;
        return s;
      }
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = f(1, 2, 3, 4);
        }
        return r;
      };
    })(),
    iterator__sorted_map: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = [...map].sort((a, b) => b[1] - a[1]);
        }
        return r;
      };
    })(),
    iterator__map_filter_of_map: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = new Map([...map].filter(([k, v]) => v & 1));
        }
        return r;
      };
    })(),
  };
})();
