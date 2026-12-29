// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const text = "The quick brown fox jumps over the lazy dog";
  const when = new Date(2024, 2, 15, 13, 45);
  const enc = new Uint8Array(64);
  const err = new Error("x");
  return {
    more__lastIndexOf: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.lastIndexOf("o");
        }
        return r;
      };
    })(),
    more__search: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = text.search(/fox/);
        }
        return r;
      };
    })(),
    more__codePointAt: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.codePointAt(i & 31);
        }
        return r;
      };
    })(),
    more__fromCodePoint: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = String.fromCodePoint(128512);
        }
        return r;
      };
    })(),
    more__normalize: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.normalize("NFC");
        }
        return r;
      };
    })(),
    more__concat_method: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = text.concat("a", "b");
        }
        return r;
      };
    })(),
    more__getTime: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = when.getTime();
        }
        return r;
      };
    })(),
    more__date_hours: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = when.getHours() * 60 + when.getMinutes();
        }
        return r;
      };
    })(),
    more__date_day: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = when.getDay();
        }
        return r;
      };
    })(),
    more__date_valueOf: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = +when;
        }
        return r;
      };
    })(),
    more__Math_ceil: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.ceil(i / 3);
        }
        return r;
      };
    })(),
    more__Math_pow: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.pow(i & 7, 2);
        }
        return r;
      };
    })(),
    more__Math_sin_cos: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Math.sin(i) + Math.cos(i);
        }
        return r;
      };
    })(),
    more__Number_isFinite: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Number.isFinite(i) && isFinite(1.5);
        }
        return r;
      };
    })(),
    more__set_clear: (() => {
      let r;
      const s = new Set();
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          s.add(i);
          s.clear();
        }
        return r;
      };
    })(),
    more__weakset: (() => {
      let r;
      const w = new WeakSet(),
        text2 = {};
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          w.add(text2);
          r = w.has(text2);
        }
        return r;
      };
    })(),
    more__Float32Array: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Float32Array(16);
        }
        return r;
      };
    })(),
    more__Float64Array_from: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Float64Array([1, 2, 3, 4]);
        }
        return r;
      };
    })(),
    more__DataView: (() => {
      let r;
      const v = new DataView(new ArrayBuffer(16));
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          v.setUint32(0, i);
          r = v.getUint16(2);
        }
        return r;
      };
    })(),
    more__typed_fill: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = enc.fill(i & 255);
        }
        return r;
      };
    })(),
    more__new_TypeError: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = new TypeError("bad value");
        }
        return r;
      };
    })(),
    more__error_stack: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = new Error("x").stack.length;
        }
        return r;
      };
    })(),
    more__valueOf: (() => {
      let r;
      const user = {};
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = user.valueOf();
        }
        return r;
      };
    })(),
    more__sort_by_number_key: (() => {
      let r;
      const rows = Array.from({ length: 200 }, (_, k) => ({ n: (k * 73) % 200 }));
      return function (n) {
        const __c = n / 64;
        for (let i = 0; i < __c; i++) {
          r = rows.slice().sort((a, b) => b.n - a.n);
        }
        return r;
      };
    })(),
    more__large_map_filter: (() => {
      let r;
      const big = Array.from({ length: 1000 }, (_, k) => k);
      return function (n) {
        const __c = n / 64;
        for (let i = 0; i < __c; i++) {
          r = big.map((x) => x + 1).filter((x) => x & 1).length;
        }
        return r;
      };
    })(),
  };
})();
