// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#[test]
fn computed_accessors_install_descriptors() {
    let src = r#"(() => {
      const sym = Symbol("s"); const k = "key"; let got = 0;
      const o = {
        get [Symbol.iterator]() { return 7; },
        get [k]() { return 1; }, set [k](v) { got = v; },
        get plain() { return 2; }, [sym]: 3
      };
      const iter = Object.getOwnPropertyDescriptor(o, Symbol.iterator);
      const desc = Object.getOwnPropertyDescriptor(o, k);
      const plain = Object.getOwnPropertyDescriptor(o, "plain");
      const data = Object.getOwnPropertyDescriptor(o, sym);
      o.key = 9;
      return [typeof iter.get, iter.get(), iter.enumerable, iter.configurable,
              typeof desc.get, typeof desc.set, desc.enumerable, desc.configurable,
              o.key, got, typeof plain.get, data.value, data.writable].join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(src).expect("object accessor"),
        "function|7|true|true|function|function|true|true|1|9|function|3|true"
    );
}

#[test]
fn class_computed_accessors_are_non_enumerable() {
    let src = r#"(() => {
      const sym = Symbol("s");
      class C { get [sym]() { return 4; } set [sym](v) { this.v = v; } }
      const d = Object.getOwnPropertyDescriptor(C.prototype, sym);
      const c = new C(); c[sym] = 5;
      return [typeof d.get, typeof d.set, c[sym], c.v, d.enumerable, d.configurable,
              Object.getOwnPropertyDescriptor(C, sym)].join("|");
    })()"#;
    assert_eq!(
        crate::eval_fresh(src).expect("class accessor"),
        "function|function|4|5|false|true|"
    );
}
