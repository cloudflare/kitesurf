// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Proxy own-key enumeration skips symbols before descriptors, while copying keeps them.

fn check(source: &str, expected: &str) {
    let actual = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    assert_eq!(actual, expected, "{source}");
}

#[test]
fn proxy_enumeration_skips_symbols() {
    check(
        r#"(() => {
          const o = new Proxy({ [Symbol("s")]: 1, a: 2 }, {});
          const entries = Object.entries(o).map((e) => e.join(":")).join();
          const seen = [];
          for (const k in o) seen.push(k);
          return [Object.keys(o).join(), entries, seen.join(), JSON.stringify(o)].join("|");
        })()"#,
        r#"a|a:2|a|{"a":2}"#,
    );
    check(
        r#"(() => {
          const o = new Proxy({ [Symbol()]: 1 }, {});
          return Object.keys(o).length + ":" + Object.entries(o).length + ":" + JSON.stringify(o);
        })()"#,
        "0:0:{}",
    );
}

#[test]
fn proxy_enumeration_skips_symbol_descriptor_traps() {
    check(
        r#"(() => {
          const s = Symbol("s");
          const log = [];
          const o = new Proxy({ [s]: 1, a: 2 }, {
            getOwnPropertyDescriptor(t, k) {
              log.push(typeof k + ":" + String(k));
              return Reflect.getOwnPropertyDescriptor(t, k);
            },
          });
          return Object.keys(o).join() + "|" + log.join(",");
        })()"#,
        "a|string:a",
    );
}

#[test]
fn copying_proxy_still_copies_enumerable_symbols() {
    check(
        r#"(() => {
          const s = Symbol("s");
          const o = new Proxy({ [s]: 1, a: 2 }, {});
          const assigned = Object.assign({}, o);
          const spread = { ...o };
          return [assigned[s], assigned.a, spread[s], spread.a].join();
        })()"#,
        "1,2,1,2",
    );
    check(
        r#"(() => {
          const s = Symbol("s");
          const o = new Proxy({
            [s]: { value: 1, enumerable: true },
            a: { value: 2, enumerable: true },
          }, {});
          const defined = Object.defineProperties({}, o);
          return [defined[s], defined.a, Object.getOwnPropertySymbols(o).length].join();
        })()"#,
        "1,2,1",
    );
}
