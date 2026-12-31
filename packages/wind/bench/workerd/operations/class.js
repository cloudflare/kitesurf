// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Everyday operations on small data, each run `n` times by steps.mjs.
/* oxlint-disable no-unused-vars -- What an operation leaves unused is part of its work. */
var cases = (() => {
  class Model {
    static count = 0;
    name = "m";
    items = [];
    constructor(id) {
      this.id = id;
    }
    get size() {
      return this.items.length;
    }
    set label(v) {
      this.name = v;
    }
    add(x) {
      this.items.push(x);
      return this;
    }
    toString() {
      return this.name + this.id;
    }
    static make(id) {
      return new this(id);
    }
  }
  class View extends Model {
    visible = true;
    constructor(id) {
      super(id);
      this.child = null;
    }
    add(x) {
      super.add(x);
      return this;
    }
    render() {
      return this.visible ? this.toString() : "";
    }
  }
  class Priv {
    #a = 1;
    #b = 2;
    get sum() {
      return this.#a + this.#b;
    }
    set a(v) {
      this.#a = v;
    }
    #hidden() {
      return this.#a;
    }
    call() {
      return this.#hidden();
    }
    static is(o) {
      return #a in o;
    }
  }
  class Bound {
    constructor() {
      this.n = 0;
      this.click = this.click.bind(this);
    }
    click() {
      return this.n;
    }
  }
  class Arrow {
    n = 0;
    click = () => this.n;
  }
  class Err extends Error {
    constructor(m) {
      super(m);
      this.name = "Err";
    }
  }
  class List extends Array {}
  const m = new Model(1),
    v = new View(2),
    p = new Priv();
  return {
    class__new_with_fields: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Model(i);
        }
        return r;
      };
    })(),
    class__new_subclass_with_fields: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new View(i);
        }
        return r;
      };
    })(),
    class__new_without_constructor: (() => {
      let r;
      class E extends Model {}
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new E();
        }
        return r;
      };
    })(),
    class__new_plain: (() => {
      let r;
      class P {
        constructor(x, y) {
          this.x = x;
          this.y = y;
        }
      }
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new P(i, 2);
        }
        return r;
      };
    })(),
    class__new_private_fields: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new Priv();
        }
        return r;
      };
    })(),
    class__new_bound_method: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Bound();
        }
        return r;
      };
    })(),
    class__new_arrow_field: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Arrow();
        }
        return r;
      };
    })(),
    class__new_custom_error: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = new Err("x");
        }
        return r;
      };
    })(),
    class__new_list_subclass: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new List();
        }
        return r;
      };
    })(),
    class__method: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = m.toString();
        }
        return r;
      };
    })(),
    class__inherited_method: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = v.render();
        }
        return r;
      };
    })(),
    class__chained_method: (() => {
      let r;
      const o = new Model(1);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          o.items.length = 0;
          r = o.add(1).add(2);
        }
        return r;
      };
    })(),
    class__super_method: (() => {
      let r;
      const o = new View(1);
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          o.items.length = 0;
          r = o.add(i);
        }
        return r;
      };
    })(),
    class__getter: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = m.size;
        }
        return r;
      };
    })(),
    class__setter: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          m.label = "x";
        }
        return r;
      };
    })(),
    class__static_method: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Model.make(i);
        }
        return r;
      };
    })(),
    class__static_field: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          Model.count++;
        }
        return r;
      };
    })(),
    class__private_getter: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = p.sum;
        }
        return r;
      };
    })(),
    class__private_setter: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          p.a = i;
        }
        return r;
      };
    })(),
    class__private_method: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = p.call();
        }
        return r;
      };
    })(),
    class__private_in: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = Priv.is(p);
        }
        return r;
      };
    })(),
    class__bound_call: (() => {
      let r;
      const { click } = new Bound();
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = click();
        }
        return r;
      };
    })(),
    class__define_plain: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = class {
            constructor(a) {
              this.a = a;
            }
            get() {
              return this.a;
            }
          };
        }
        return r;
      };
    })(),
    class__define_with_fields: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = class {
            a = 1;
            b = [];
            static c = 2;
          };
        }
        return r;
      };
    })(),
    class__define_subclass: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = class extends Model {
            render() {
              return super.toString();
            }
          };
        }
        return r;
      };
    })(),
    class__define_8_methods: (() => {
      let r;
      return function (n) {
        const __c = n / 4;
        for (let i = 0; i < __c; i++) {
          r = class {
            a() {}
            b() {}
            c() {}
            d() {}
            e() {}
            f() {}
            g() {}
            h() {}
          };
        }
        return r;
      };
    })(),
    class__define_accessors: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = class {
            get a() {
              return 1;
            }
            set a(v) {}
            static get tag() {
              return "x";
            }
          };
        }
        return r;
      };
    })(),
    class__define_private: (() => {
      let r;
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = class {
            #a = 1;
            get a() {
              return this.#a;
            }
          };
        }
        return r;
      };
    })(),
    class__mixin: (() => {
      let r;
      const mix = (Base) =>
        class extends Base {
          extra() {
            return 1;
          }
        };
      return function (n) {
        const __c = n;
        for (let i = 0; i < __c; i++) {
          r = mix(Model);
        }
        return r;
      };
    })(),
    class__instanceof_subclass: (() => {
      let r;
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = v instanceof Model;
        }
        return r;
      };
    })(),
    class__new_target_check: (() => {
      let r;
      class T {
        constructor() {
          if (new.target === undefined) throw 1;
        }
      }
      return function (n) {
        const __c = n * 4;
        for (let i = 0; i < __c; i++) {
          r = new T();
        }
        return r;
      };
    })(),
  };
})();
