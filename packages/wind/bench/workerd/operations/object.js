// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const user = {
    id: 1,
    name: "Ann",
    email: "ann@example.com",
    age: 41,
    admin: false,
    tags: ["a", "b"],
  };
  const defaults = { color: "red", size: 10, visible: true };
  const deep = { a: { b: { c: { d: 5 } } } };
  const keys = ["id", "name", "email", "age", "missing"];
  const shapes = [{ x: 1 }, { y: 0, x: 2 }, { z: 0, y: 0, x: 3 }, { w: 0, x: 4 }];
  return {
    object__literal: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = { id: i, name: "n", done: false };
        }
        return r;
      };
    })(),
    object__empty_then_add: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const o = {};
          o.a = i;
          o.b = 2;
          o.c = 3;
          r = o;
        }
        return r;
      };
    })(),
    object__read: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = user.age;
        }
        return r;
      };
    })(),
    object__read_deep: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = deep.a.b.c.d;
        }
        return r;
      };
    })(),
    object__read_four_shapes: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = shapes[i & 3].x;
        }
        return r;
      };
    })(),
    object__write: (() => {
      let r;
      const target = { age: 0 };
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          target.age = i;
        }
        return r;
      };
    })(),
    object__computed_read: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = user[keys[i % 5]];
        }
        return r;
      };
    })(),
    object__computed_write: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const o = {};
          for (const k of keys) o[k] = i;
          r = o;
        }
        return r;
      };
    })(),
    object__optional_chain: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = deep?.a?.x?.c ?? "none";
        }
        return r;
      };
    })(),
    object__destructure: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const { id, name, email } = user;
          r = id + name.length + email.length;
        }
        return r;
      };
    })(),
    object__destructure_default: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          const { id, role = "guest", ...rest } = user;
          r = rest;
        }
        return r;
      };
    })(),
    object__spread: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = { ...user };
        }
        return r;
      };
    })(),
    object__spread_override: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = { ...user, age: i };
        }
        return r;
      };
    })(),
    object__assign: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.assign({}, defaults, user);
        }
        return r;
      };
    })(),
    object__keys: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.keys(user);
        }
        return r;
      };
    })(),
    object__values: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.values(user);
        }
        return r;
      };
    })(),
    object__entries: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.entries(user);
        }
        return r;
      };
    })(),
    object__entries_loop: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const [k, v] of Object.entries(user)) s += k.length;
          r = s;
        }
        return r;
      };
    })(),
    object__for_in: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          let s = 0;
          for (const k in user) s += k.length;
          r = s;
        }
        return r;
      };
    })(),
    object__fromEntries: (() => {
      let r;
      const pairs = Object.entries(user);
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.fromEntries(pairs);
        }
        return r;
      };
    })(),
    object__in: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = "email" in user;
        }
        return r;
      };
    })(),
    object__hasOwnProperty: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = user.hasOwnProperty("email");
        }
        return r;
      };
    })(),
    object__hasOwn_call: (() => {
      let r;
      const has = Object.prototype.hasOwnProperty;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = has.call(user, keys[i % 5]);
        }
        return r;
      };
    })(),
    object__Object_hasOwn: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.hasOwn(user, "missing");
        }
        return r;
      };
    })(),
    object__delete: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const o = { a: 1, b: 2, c: 3 };
          delete o.b;
          r = o;
        }
        return r;
      };
    })(),
    object__freeze: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.freeze({ a: i, b: 2 });
        }
        return r;
      };
    })(),
    object__defineProperty: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.defineProperty({}, "x", { value: i, enumerable: true });
        }
        return r;
      };
    })(),
    object__define_getter: (() => {
      let r;
      const get = () => 1;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.defineProperty({}, "x", { get: get, enumerable: true });
        }
        return r;
      };
    })(),
    object__getter_setter: (() => {
      let r;
      const o = {
        n: 0,
        get value() {
          return this.n;
        },
        set value(v) {
          this.n = v;
        },
      };
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          o.value = i;
          r = o.value;
        }
        return r;
      };
    })(),
    object__typeof: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = typeof keys[i % 5] === "string" && typeof user === "object";
        }
        return r;
      };
    })(),
    object__truthy_chain: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = user && user.tags && user.tags.length > 0;
        }
        return r;
      };
    })(),
    object__toString_tag: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.prototype.toString.call(user);
        }
        return r;
      };
    })(),
    object__dictionary_count: (() => {
      let r;
      const counts = {};
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const w = keys[i % 5];
          counts[w] = (counts[w] || 0) + 1;
        }
        return r;
      };
    })(),
  };
})();
