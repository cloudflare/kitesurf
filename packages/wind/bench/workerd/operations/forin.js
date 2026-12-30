// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const user = { id: 1, name: "Ann", email: "a@b.c", age: 4 };
  const names = ["id", "name", "nope", "age"];
  const wide = {};
  for (let k = 0; k < 12; k++) wide["key" + k] = k;
  const child = Object.create(user);
  child.own = 1;
  class Model {
    constructor() {
      this.a = 1;
      this.b = 2;
      this.c = 3;
    }
    get() {}
  }
  const model = new Model();
  const table = {};
  for (let k = 0; k < 100; k++) table["row" + k] = k;
  const byId = {};
  for (let k = 0; k < 12; k++) byId[k * 7] = k;
  const list = [1, 2, 3, 4, 5, 6];
  const empty = {};
  const many = Array.from({ length: 16 }, (_, k) => {
    const o = {};
    for (let n = 0; n <= k % 6; n++) o["p" + k + "_" + n] = n;
    return o;
  });
  return {
    forin__for_in_4_keys: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in user) s++;
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_12_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in wide) s++;
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_and_read: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in wide) s += wide[k];
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_with_own_check: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in wide) if (Object.prototype.hasOwnProperty.call(wide, k)) s += wide[k];
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_with_method_check: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in wide) if (wide.hasOwnProperty(k)) s++;
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_and_copy: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const o = {};
          for (const k in user) o[k] = user[k];
          r = o;
        }
        return r;
      };
    })(),
    forin__for_in_inherited: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in child) s++;
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_class_object: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in model) s++;
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_table_100: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in table) s += table[k];
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_number_keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in byId) s += byId[k];
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_array: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in list) s += list[k];
          r = s;
        }
        return r;
      };
    })(),
    forin__for_in_empty: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in empty) s++;
          r = s;
        }
        return r;
      };
    })(),
    forin__is_empty_object: (() => {
      let r;
      function isEmpty(o) {
        for (const k in o) return false;
        return true;
      }
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = isEmpty(user);
        }
        return r;
      };
    })(),
    forin__for_in_nothing: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          for (const k in undefined) r = k;
        }
        return r;
      };
    })(),
    forin__for_in_and_delete: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const o = { a: 1, b: 2, c: 3 };
          for (const k in o) delete o[k];
          r = o;
        }
        return r;
      };
    })(),
    forin__for_in_16_shapes: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in many[i & 15]) s++;
          r = s;
        }
        return r;
      };
    })(),
    forin__own_check: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.prototype.hasOwnProperty.call(user, "name");
        }
        return r;
      };
    })(),
    forin__own_check_cached: (() => {
      let r;
      const has = Object.prototype.hasOwnProperty;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = has.call(user, "name");
        }
        return r;
      };
    })(),
    forin__own_check_changing_key: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = user.hasOwnProperty(names[i & 3]);
        }
        return r;
      };
    })(),
    forin__Object_hasOwn: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.hasOwn(user, names[i & 3]);
        }
        return r;
      };
    })(),
    forin__in_changing_key: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = names[i & 3] in user;
        }
        return r;
      };
    })(),
    forin__Object_keys_and_read: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          const ks = Object.keys(wide);
          for (let k = 0; k < ks.length; k++) s += wide[ks[k]];
          r = s;
        }
        return r;
      };
    })(),
    forin__Object_keys_forEach: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          Object.keys(wide).forEach((k) => {
            s += wide[k];
          });
          r = s;
        }
        return r;
      };
    })(),
  };
})();
