// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  const add = (a, b) => a + b;
  function three(a, b, c) {
    return a + b + c;
  }
  class Shape {
    constructor(x, y) {
      this.x = x;
      this.y = y;
    }
    area() {
      return this.x * this.y;
    }
    static make(x) {
      return new Shape(x, 1);
    }
    get wide() {
      return this.x > this.y;
    }
  }
  class Box extends Shape {
    constructor(x, y, z) {
      super(x, y);
      this.z = z;
    }
    area() {
      return super.area() * this.z;
    }
  }
  class Secret {
    #n = 0;
    bump() {
      return ++this.#n;
    }
  }
  function Old(x) {
    this.x = x;
  }
  Old.prototype.get = function () {
    return this.x;
  };
  return {
    function__call_arrow: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = add(i, 1);
        }
        return r;
      };
    })(),
    function__call_function: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = three(i, 1, 2);
        }
        return r;
      };
    })(),
    function__missing_argument: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = three(i, 1);
        }
        return r;
      };
    })(),
    function__default_argument: (() => {
      let r;
      const f = (a, b = 2) => a + b;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = f(i);
        }
        return r;
      };
    })(),
    function__options_argument: (() => {
      let r;
      const f = ({ width = 1, height = 2 } = {}) => width + height;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = f({ width: i });
        }
        return r;
      };
    })(),
    function__rest_argument: (() => {
      let r;
      const f = (...all) => all.length;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = f(1, 2, i);
        }
        return r;
      };
    })(),
    function__spread_call: (() => {
      let r;
      const args = [1, 2, 3];
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = three(...args);
        }
        return r;
      };
    })(),
    function__apply: (() => {
      let r;
      const args = [1, 2, 3];
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = three.apply(null, args);
        }
        return r;
      };
    })(),
    function__call_this: (() => {
      let r;
      const o = { x: 4 };
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Old.prototype.get.call(o);
        }
        return r;
      };
    })(),
    function__bind_call: (() => {
      let r;
      const f = three.bind(null, 1, 2);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = f(i);
        }
        return r;
      };
    })(),
    function__bind_create: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = three.bind(null, i);
        }
        return r;
      };
    })(),
    function__arguments: (() => {
      let r;
      function f() {
        let s = 0;
        for (let k = 0; k < arguments.length; k++) s += arguments[k];
        return s;
      }
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = f(1, 2, 3);
        }
        return r;
      };
    })(),
    function__closure_create: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = () => i;
        }
        return r;
      };
    })(),
    function__closure_counter: (() => {
      let r;
      const next = (() => {
        let n = 0;
        return () => ++n;
      })();
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = next();
        }
        return r;
      };
    })(),
    function__iife: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = (function (x) {
            return x + 1;
          })(i);
        }
        return r;
      };
    })(),
    function__recursion_fib_10: (() => {
      let r;
      const fib = (n) => (n < 2 ? n : fib(n - 1) + fib(n - 2));
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = fib(10);
        }
        return r;
      };
    })(),
    function__class_new: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Shape(i, 2);
        }
        return r;
      };
    })(),
    function__class_method: (() => {
      let r;
      const s = new Shape(3, 4);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = s.area();
        }
        return r;
      };
    })(),
    function__class_getter: (() => {
      let r;
      const s = new Shape(3, 4);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = s.wide;
        }
        return r;
      };
    })(),
    function__class_static: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Shape.make(i);
        }
        return r;
      };
    })(),
    function__subclass_new: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Box(i, 2, 3);
        }
        return r;
      };
    })(),
    function__super_method: (() => {
      let r;
      const b = new Box(1, 2, 3);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = b.area();
        }
        return r;
      };
    })(),
    function__private_field: (() => {
      let r;
      const s = new Secret();
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = s.bump();
        }
        return r;
      };
    })(),
    function__prototype_new: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Old(i);
        }
        return r;
      };
    })(),
    function__prototype_method: (() => {
      let r;
      const o = new Old(5);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = o.get();
        }
        return r;
      };
    })(),
    function__instanceof: (() => {
      let r;
      const b = new Box(1, 2, 3);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = b instanceof Shape;
        }
        return r;
      };
    })(),
    function__class_define: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          class A {
            constructor() {
              this.a = 1;
            }
            one() {}
            two() {}
          }
          r = A;
        }
        return r;
      };
    })(),
    function__try_catch_no_throw: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          try {
            r = add(i, 1);
          } catch (e) {
            r = e;
          }
        }
        return r;
      };
    })(),
    function__throw_catch: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          try {
            throw new Error("bad");
          } catch (e) {
            r = e.message;
          }
        }
        return r;
      };
    })(),
    function__switch_string: (() => {
      let r;
      const kinds = ["add", "remove", "update", "other"];
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          switch (kinds[i & 3]) {
            case "add":
              r = 1;
              break;
            case "remove":
              r = 2;
              break;
            case "update":
              r = 3;
              break;
            default:
              r = 0;
          }
        }
        return r;
      };
    })(),
  };
})();
