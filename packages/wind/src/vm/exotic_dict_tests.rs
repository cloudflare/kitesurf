// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A dictionary cache entry belongs to ordinary objects only. A Proxy, Host object or TypedArray
//! whose header was rewritten to a dictionary by a private field or named accessor still answers
//! by its kind.

use alloc::format;
use alloc::string::{String, ToString};

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| error.to_string())
}

/// Warms one monomorphic read, write and `in` site on an ordinary dictionary object.
const WARM: &str = r#"
    function readX(o) { return o.x; }
    function readLen(o) { return o.length; }
    function writeX(o, v) { o.x = v; }
    function hasX(o) { return 'x' in o; }
    const d = {};
    for (let i = 0; i < 40; i++) d['p' + i] = i;
    d.x = 1; d.length = 5;
    delete d.p0;
    const warm = () => [readX(d), readLen(d), writeX(d, 2), hasX(d)];
"#;

#[test]
fn dictionary_site_keeps_proxy_traps_and_private_fields() {
    let source = format!(
        "(() => {{ {WARM}
        const proxy = new Proxy({{}}, {{
            get(t, k, r) {{ return k === 'x' ? 'trap' : Reflect.get(t, k, r); }},
            set(t, k, v, r) {{
                if (k === 'x') {{ globalThis.seen = v; return true; }}
                return Reflect.set(t, k, v, r);
            }},
            has(t, k) {{ return k === 'x' ? true : Reflect.has(t, k); }},
        }});
        class Base {{ constructor() {{ return proxy; }} }}
        class Derived extends Base {{ #p = 7; peek() {{ return this.#p; }} }}
        const inst = new Derived();
        warm();
        writeX(inst, 9);
        return [readX(inst), hasX(inst), globalThis.seen,
            Derived.prototype.peek.call(inst)].join();
    }})()"
    );
    assert_eq!(eval(&source), "trap,true,9,7");
}

#[test]
fn dictionary_site_keeps_typed_array_kind() {
    let source = format!(
        "(() => {{ {WARM}
        const ta = new Uint8Array(0);
        Object.defineProperty(ta, 'x', {{ get() {{ return 'accessor'; }}, configurable: true }});
        const frozen = new Uint8Array(0);
        Object.freeze(frozen);
        warm();
        return [readLen(ta), readX(ta), readLen(frozen)].join();
    }})()"
    );
    assert_eq!(eval(&source), "0,accessor,0");
}

#[test]
fn dictionary_site_keeps_ordinary_controls() {
    let source = format!(
        "(() => {{ {WARM}
        const d2 = {{}};
        for (let i = 0; i < 30; i++) d2['q' + i] = i;
        d2.x = 5; d2.length = 6; delete d2.q0;
        const arr = [];
        arr.x = 3;
        function fn() {{}}
        fn.x = 4;
        warm();
        return [readX(d2), readX(arr), readX(fn), hasX(d2), hasX(arr), readLen(d2)].join();
    }})()"
    );
    assert_eq!(eval(&source), "5,3,4,true,true,6");
}
