// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const base = {
    kind() {
      return 1;
    },
  };
  const user = { id: 1, name: "Ann", tags: [] };
  class A {
    m() {}
  }
  class B extends A {}
  const b = new B();
  const sym = Symbol("s");
  return {
    prototype__create_null: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.create(null);
        }
        return r;
      };
    })(),
    prototype__create_null_fill: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const o = Object.create(null);
          o.a = i;
          o.b = 2;
          r = o;
        }
        return r;
      };
    })(),
    prototype__create_from: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.create(base);
        }
        return r;
      };
    })(),
    prototype__create_descriptors: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.create(base, {
            x: { value: i, writable: true, enumerable: true, configurable: true },
          });
        }
        return r;
      };
    })(),
    prototype__getPrototypeOf: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.getPrototypeOf(b);
        }
        return r;
      };
    })(),
    prototype__setPrototypeOf: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.setPrototypeOf({ x: i }, base);
        }
        return r;
      };
    })(),
    prototype__defineProperties: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.defineProperties(
            {},
            {
              a: { value: i },
              b: {
                get() {
                  return 1;
                },
              },
            },
          );
        }
        return r;
      };
    })(),
    prototype__getOwnPropertyDescriptor: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.getOwnPropertyDescriptor(user, "name");
        }
        return r;
      };
    })(),
    prototype__getOwnPropertyNames: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.getOwnPropertyNames(A.prototype);
        }
        return r;
      };
    })(),
    prototype__getOwnPropertySymbols: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Object.getOwnPropertySymbols(user);
        }
        return r;
      };
    })(),
    prototype__getOwnPropertyDescriptors: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = Object.getOwnPropertyDescriptors(user);
        }
        return r;
      };
    })(),
    prototype__inherited_method: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = b.m();
        }
        return r;
      };
    })(),
    prototype__isPrototypeOf: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = A.prototype.isPrototypeOf(b);
        }
        return r;
      };
    })(),
    prototype__Reflect_ownKeys: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Reflect.ownKeys(user);
        }
        return r;
      };
    })(),
    prototype__Reflect_construct: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Reflect.construct(A, []);
        }
        return r;
      };
    })(),
    prototype__symbol_for: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Symbol.for("app.key");
        }
        return r;
      };
    })(),
    prototype__constructor_name: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = b.constructor.name;
        }
        return r;
      };
    })(),
    prototype__plain_object_check: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          const p = Object.getPrototypeOf(user);
          r = p === null || p === Object.prototype;
        }
        return r;
      };
    })(),
  };
})();
