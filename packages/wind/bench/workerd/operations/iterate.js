// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const pairs = [
    ["a", 1],
    ["b", 2],
    ["c", 3],
    ["d", 4],
  ];
  const list = [1, 2, 3, 4, 5, 6, 7, 8];
  const map = new Map(pairs);
  const set = new Set(list);
  return {
    iterate__for_of_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of list) s += x;
          r = s;
        }
        return r;
      };
    })(),
    iterate__for_of_pairs: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const [k, v] of pairs) s += v;
          r = s;
        }
        return r;
      };
    })(),
    iterate__for_of_entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const [k, v] of list.entries()) s += k * v;
          r = s;
        }
        return r;
      };
    })(),
    iterate__for_of_map: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const [k, v] of map) s += v;
          r = s;
        }
        return r;
      };
    })(),
    iterate__for_of_set: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const v of set) s += v;
          r = s;
        }
        return r;
      };
    })(),
    iterate__array_destructure: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const [a, b] = pairs[i & 3];
          r = b;
        }
        return r;
      };
    })(),
    iterate__array_rest: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const [head, ...tail] = list;
          r = tail;
        }
        return r;
      };
    })(),
    iterate__swap: (() => {
      let r;
      let a = 1,
        b = 2;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          [a, b] = [b, a];
          r = a;
        }
        return r;
      };
    })(),
    iterate__generator_8: (() => {
      let r;
      function* g() {
        for (let k = 0; k < 8; k++) yield k;
      }
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const x of g()) s += x;
          r = s;
        }
        return r;
      };
    })(),
    iterate__custom_iterator: (() => {
      let r;
      const o = {
        [Symbol.iterator]() {
          let k = 0;
          return { next: () => ({ value: k, done: k++ >= 4 }) };
        },
      };
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = [...o];
        }
        return r;
      };
    })(),
    iterate__break_early: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          for (const x of list)
            if (x === 2) {
              r = x;
              break;
            }
        }
        return r;
      };
    })(),
  };
})();
