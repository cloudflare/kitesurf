// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::{String, ToString};

use crate::error::ErrorKind;
use crate::vm::FUEL_EXHAUSTED_MESSAGE;
use crate::{Engine, eval_fresh};

fn eval(source: &str) -> String {
    eval_fresh(source).unwrap_or_else(|error| panic!("eval failed: {error}"))
}

fn eval_err(source: &str) -> (ErrorKind, String) {
    let error = eval_fresh(source).expect_err(source);
    (error.kind, error.message.to_string())
}

fn eval_with_fuel(source: &str, fuel: u64) -> Result<String, crate::error::JsError> {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(fuel);
    engine.eval_script(source)
}

fn assert_fuel(source: &str, fuel: u64) {
    let error = eval_with_fuel(source, fuel).expect_err(source);
    assert_eq!(error.kind, ErrorKind::InternalError, "{source}");
    assert_eq!(error.message, FUEL_EXHAUSTED_MESSAGE, "{source}");
}

#[test]
fn join_sparse_empty_separator_and_bounds() {
    for fuel in [u64::MAX, 1_000] {
        let empty = eval_with_fuel("new Array(1e8).join('')", fuel).expect("empty join");
        assert_eq!(empty, "");
        let one =
            eval_with_fuel("let a = []; a[1e8] = 'x'; a.join('')", fuel).expect("one element join");
        assert_eq!(one, "x");
        let max = eval_with_fuel("new Array(2**32 - 1).join('')", fuel).expect("max join");
        assert_eq!(max, "");
    }
    let (kind, message) = eval_err("new Array(2**32 - 1).join(',')");
    assert_eq!(kind, ErrorKind::RangeError);
    assert_eq!(message, "Invalid string length");
    assert_fuel("new Array(2**32 - 1).join(',')", 1_000);
    assert_fuel("new Array(1e8).join(',')", 1_000);
    let separator_order = r#"(function () {
        var log = "";
        Object.defineProperty(Array.prototype, 0, {
            get: function () { log += "get0|"; return "x"; },
            configurable: true
        });
        var sep = { toString: function () { log += "sep|"; return ","; } };
        try { new Array(2**32 - 1).join(sep); } catch (e) {
            log += e.name + ":" + e.message + "|";
        }
        delete Array.prototype[0];
        return log;
    })()"#;
    assert_eq!(
        eval(separator_order),
        "sep|RangeError:Invalid string length|"
    );
    let element_order = r#"(function () {
        var log = "";
        var a = [];
        a[0] = { toString: function () { log += "e0"; return "a"; } };
        a.length = 2**32 - 1;
        try { a.join(","); } catch (e) {
            log += e.name + ":" + e.message + "|";
        }
        return log;
    })()"#;
    assert_eq!(eval(element_order), "RangeError:Invalid string length|");
}

#[test]
fn join_sparse_preserves_proto_getters_proxies_and_mutations() {
    let short = r#"(function () {
        var a = new Array(2000000);
        a.length = 4;
        a[3] = "x";
        return [a.join(""), a.join("-"), a.join(",")].join("|");
    })()"#;
    assert_eq!(eval(short), "x|---x|,,,x");
    let large = r#"(function () {
        var a = new Array(2000000);
        a[0] = "a";
        a[1999999] = "z";
        return a.join("");
    })()"#;
    assert_eq!(eval(large), "az");
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.heap.strings.set_max_string_units(100);
    let error = engine
        .eval_script(
            r#"(function () {
                var a = new Array(2000000);
                a[0] = "a";
                a[1999999] = "z";
                return a.join(",");
            })()"#,
        )
        .expect_err("separator bound");
    assert_eq!(error.kind, ErrorKind::RangeError);
    assert_eq!(error.message, "Invalid string length");
    let proto = r#"(function () {
        var log = "";
        var a = new Array(2000000);
        a.length = 4;
        a[3] = "x";
        Object.defineProperty(Array.prototype, 1, {
            get: function () { log += "a1|"; return "p"; },
            configurable: true
        });
        Object.defineProperty(Object.prototype, 2, {
            get: function () { log += "o2|"; return "q"; },
            configurable: true
        });
        var r = a.join("-");
        delete Array.prototype[1];
        delete Object.prototype[2];
        return r + "|" + log;
    })()"#;
    assert_eq!(eval(proto), "-p-q-x|a1|o2|");
    let mutating = r#"(function () {
        var a = new Array(2000000);
        a[0] = {
            toString: function () { Array.prototype[1] = "p"; return "a"; }
        };
        return a.join("");
    })()"#;
    assert_fuel(mutating, 1_000);
    let mutated_short = r#"(function () {
        var a = new Array(2000000);
        a.length = 4;
        a[0] = {
            toString: function () { Array.prototype[1] = "p"; return "a"; }
        };
        var r = a.join("");
        delete Array.prototype[1];
        return r;
    })()"#;
    assert_eq!(eval(mutated_short), "ap");
    let proxy = r#"(function () {
        var log = [];
        var p = new Proxy([1, , 3], {
            get: function (t, k, r) { log.push(String(k)); return Reflect.get(t, k, r); }
        });
        var r = Array.prototype.join.call(p, "-");
        return r + "|" + log.join(",");
    })()"#;
    assert_eq!(eval(proxy), "1--3|length,0,1,2");
    assert_fuel(
        "Array.prototype.join.call(new Proxy(new Array(1e8), {}), '')",
        1_000,
    );
    assert_fuel("Array.prototype.join.call({ length: 1e8 }, '')", 1_000);
}

#[test]
fn concat_sparse_preserves_holes_and_bounds_fuel() {
    let trailing = "let a = []; a[1e8] = 'x'; let r = a.concat([]); \
        [r.length, 0 in r, 1e8 in r, r[1e8]].join(',')";
    for fuel in [u64::MAX, 1_000] {
        assert_eq!(
            eval_with_fuel(trailing, fuel).expect("trailing sparse concat"),
            "100000001,false,true,x"
        );
    }
    let leading = "let a = new Array(1e8); let r = a.concat([1]); \
        [r.length, 0 in r, 1e8 in r, r[1e8]].join(',')";
    assert_eq!(
        eval_with_fuel(leading, 1_000).expect("leading sparse concat"),
        "100000001,false,true,1"
    );
    let mixed_values = r#"(function () {
        var r = [1, 2].concat(new Array(2000000), [3], 4);
        return [r.length, r[0], r[1], 2 in r, r[2000002], r[2000003],
            r.hasOwnProperty(2)].join(",");
    })()"#;
    assert_eq!(eval(mixed_values), "2000004,1,2,false,3,4,false");
    let mixed_strings = r#"(function () {
        var r = ["a"].concat(new Array(2000000), ["b"]);
        return [r.length, r[0], 1 in r, r[2000001]].join(",");
    })()"#;
    assert_eq!(eval(mixed_strings), "2000002,a,false,b");
    let (kind, message) = eval_err("new Array(2**32 - 1).concat([1])");
    assert_eq!(kind, ErrorKind::RangeError);
    assert_eq!(message, "Invalid array length");
    let proto = r#"(function () {
        Object.defineProperty(Array.prototype, 1, {
            get: function () { return "p"; },
            configurable: true
        });
        try {
            var a = [];
            a[2] = "x";
            var r = a.concat([]);
            return r.join("|") + "|" + r.hasOwnProperty(1);
        } finally {
            delete Array.prototype[1];
        }
    })()"#;
    assert_eq!(eval(proto), "|p|x|true");
    let species = r#"(function () {
        class Sub extends Array {}
        var a = new Sub(2000000);
        a[3] = "x";
        var r = a.concat([]);
        return [r instanceof Sub, r.length, 0 in r, 3 in r, r[3]].join(",");
    })()"#;
    assert_eq!(eval(species), "true,2000000,false,true,x");
    assert_fuel(
        "[].concat({ [Symbol.isConcatSpreadable]: true, length: 1e8 })",
        1_000,
    );
}

#[test]
fn from_array_like_bounds_huge_length_and_materializes_holes() {
    for source in [
        "Array.from({ length: 1e8 })",
        "Array.from({ length: 2**32 - 1 })",
        "Array.from.call(function () { return {}; }, { length: 2**53 - 1 })",
        "Array.from(new Array(1e8))",
        "Array.from(new Array(1e8), (v, i) => i)",
    ] {
        assert_fuel(source, 1_000);
    }
    let sparse = r#"(function () {
        var r = Array.from(new Array(3));
        return [r.length, 0 in r, r[0] === undefined, 1 in r].join(",");
    })()"#;
    assert_eq!(eval(sparse), "3,true,true,true");
    let array_like = r#"(function () {
        var r = Array.from({ length: 3, 1: "x" });
        return [r.length, 0 in r, r[0] === undefined, r[1], 2 in r].join(",");
    })()"#;
    assert_eq!(eval(array_like), "3,true,true,x,true");
    let mapped = r#"(function () {
        var seen = [];
        var r = Array.from({ length: 3 }, function (v, i) {
            seen.push(i + ":" + String(v));
            return i * 2;
        });
        return r.join(",") + "|" + seen.join(",");
    })()"#;
    assert_eq!(eval(mapped), "0,2,4|0:undefined,1:undefined,2:undefined");
    let proxy = r#"(function () {
        var log = [];
        var p = new Proxy({ 0: "a", 1: "b", length: 2 }, {
            get: function (t, k, r) { log.push(String(k)); return Reflect.get(t, k, r); }
        });
        var r = Array.from(p);
        return r.join(",") + "|" + log.join(",");
    })()"#;
    assert_eq!(eval(proxy), "a,b|Symbol(Symbol.iterator),length,0,1");
}
