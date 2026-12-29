// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::string::String;

use crate::error::ErrorKind;
fn eval(source: &str) -> String {
    crate::eval_fresh(source).expect("eval")
}
fn eval_cases(cases: &[(&str, &str)]) {
    for (source, expected) in cases {
        assert_eq!(eval(source), *expected, "{source}");
    }
}
#[test]
fn read_only_property_assignments_are_rejected() {
    assert_eq!(
        eval(r#"(() => { Math.abs.name = "x"; return Math.abs.name; })()"#),
        "abs"
    );
    let error = crate::eval_fresh(r#""use strict"; Math.abs.name = "x";"#).expect_err("strict");
    assert_eq!(error.kind, ErrorKind::TypeError);
    assert!(
        error
            .message
            .starts_with("Cannot assign to read only property 'name' of function")
    );
    eval_cases(&[
        (
            r#"(() => { const o = {}; Object.defineProperty(o, "x", { value: 1, writable: false, configurable: true }); o.x = 2; return o.x; })()"#,
            "1",
        ),
        (
            r#"(() => { const o = { a: 1 }; o.a = 2; return o.a; })()"#,
            "2",
        ),
    ]);
}
#[test]
fn object_spread_reads_each_proxy_key_before_the_next() {
    let source = r#"(() => { const log = []; const p = new Proxy({ a: 1, b: 2 }, { get(t, k, r) { log.push("get:" + String(k)); return Reflect.get(t, k, r); }, ownKeys(t) { log.push("ownKeys"); return Reflect.ownKeys(t); }, getOwnPropertyDescriptor(t, k) { log.push("gopd:" + String(k)); return Reflect.getOwnPropertyDescriptor(t, k); } }); const copy = { ...p }; return [copy.a, copy.b, log.join()].join("|"); })()"#;
    assert_eq!(eval(source), "1|2|ownKeys,gopd:a,get:a,gopd:b,get:b");
}
#[test]
fn typed_array_bigint_elements_round_trip() {
    let source = r#"(() => { const a = new BigInt64Array([1n, -1n, 2n ** 63n - 1n, 2n ** 64n + 5n]); const b = new BigUint64Array([-1n, 0n, 2n ** 64n + 3n]); return [Array.from(a).join(), Array.from(b).join()].join("|"); })()"#;
    assert_eq!(
        eval(source),
        "1,-1,9223372036854775807,5|18446744073709551615,0,3"
    );
}
#[test]
fn nullish_property_and_element_access_throws_type_error() {
    for (source, message) in [
        ("null.x", "Cannot read properties of null (reading 'x')"),
        (
            "undefined.x",
            "Cannot read properties of undefined (reading 'x')",
        ),
        ("null[0]", "Cannot read properties of null (reading '0')"),
        (
            "undefined[0]",
            "Cannot read properties of undefined (reading '0')",
        ),
        ("null.x = 1", "Cannot set properties of null (setting 'x')"),
        (
            "undefined[0] = 1",
            "Cannot set properties of undefined (setting '0')",
        ),
        (
            "(() => { const x = null; x['k'] = 1; })()",
            "Cannot set properties of null (setting 'k')",
        ),
    ] {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
        assert_eq!(error.message, message, "{source}");
    }
    assert_eq!(
        eval(
            r#"(() => { const grab = (f) => { try { return f(); } catch (e) { return String(e); } }; return grab(() => { const x = null; x["k"] = 1; }); })()"#
        ),
        "TypeError: Cannot set properties of null (setting 'k')",
    );
}
#[test]
fn optional_chaining_and_primitive_access_still_work() {
    eval_cases(&[
        (
            r#"(() => { const a = null?.x; const b = undefined?.x; const c = null?.[0]; const d = undefined?.[0]; return [a === undefined, b === undefined, c === undefined, d === undefined].join(); })()"#,
            "true,true,true,true",
        ),
        (r#""abc".length"#, "3"),
        ("(1).toString()", "1"),
        ("(42).toFixed(1)", "42.0"),
        ("typeof true.toString", "function"),
        (r#"Symbol("s").description"#, "s"),
        ("(1n).toString()", "1"),
    ]);
}
#[test]
fn non_constructible_natives_reject_new() {
    assert_eq!(
        eval(
            r#"(() => { try { new Math.abs(); return "none"; } catch (e) { return e.name; } })()"#
        ),
        "TypeError"
    );
    assert_eq!(eval("new Array(2).length"), "2");
}
#[test]
fn functions_without_a_prototype_keep_one_that_is_assigned() {
    eval_cases(&[
        (
            r#"(() => { const f = () => {}; f.prototype = 5; return [f.prototype, "prototype" in f, Object.keys(f)].join(); })()"#,
            "5,true,prototype",
        ),
        (
            r#"(() => { const { m } = { m() {} }; m.prototype = { a: 1 }; return m.prototype.a; })()"#,
            "1",
        ),
        (
            r#"(() => { const b = (function () {}).bind(); Object.defineProperty(b, "prototype", { get: () => 9 }); return b.prototype; })()"#,
            "9",
        ),
        (
            r#"[(() => 1).prototype, "prototype" in (() => 1), (function () {}).bind().prototype, "prototype" in function () {}].join()"#,
            ",false,,true",
        ),
    ]);
}
#[test]
fn delete_dense_element_leaves_a_hole() {
    eval_cases(&[
        (
            r#"(() => { const a = [1, 2]; const ok = delete a[0]; return [ok, 0 in a, 1 in a, a[0] === undefined, a[1], a.length].join(); })()"#,
            "true,false,true,true,2,2",
        ),
        (
            r#"(() => { const a = [1.5, 2.5]; const ok = delete a[1]; return [ok, 0 in a, 1 in a, a[0], a.length].join(); })()"#,
            "true,true,false,1.5,2",
        ),
        (
            r#"(() => { const a = [1, 2]; const ok = delete a["0"]; return [ok, 0 in a, a[1]].join(); })()"#,
            "true,false,2",
        ),
        (
            r#"(() => { const a = [1, 2]; const ok = delete a[5]; return [ok, a.length, 5 in a].join(); })()"#,
            "true,2,false",
        ),
        (
            r#"(() => { const a = [1, 2]; Object.freeze(a); return [delete a[0], 0 in a, a[0]].join(); })()"#,
            "false,true,1",
        ),
    ]);
}
#[test]
fn extending_array_length_creates_holes() {
    eval_cases(&[
        (
            r#"(() => { const b = [1]; b.length = 3; return [b.length, 0 in b, 1 in b, 2 in b, b[0], b[1] === undefined].join(); })()"#,
            "3,true,false,false,1,true",
        ),
        (
            r#"(() => { const b = [1.5]; b.length = 2; return [b.length, 1 in b, b[0], b[1] === undefined].join(); })()"#,
            "2,false,1.5,true",
        ),
        (
            r#"(() => { const b = []; b.length = 2; return [b.length, 0 in b, 1 in b, b[0] === undefined].join(); })()"#,
            "2,false,false,true",
        ),
        (
            r#"(() => { const b = [1, 2, 3]; b.length = 1; return [b.length, 0 in b, 1 in b, b[0]].join(); })()"#,
            "1,true,false,1",
        ),
    ]);
    let error = crate::eval_fresh("[1].length = 4294967296;").expect_err("too large");
    assert_eq!(error.kind, ErrorKind::RangeError);
}
#[test]
fn delete_index_removes_named_properties() {
    eval_cases(&[
        (
            r#"(() => { const o = {}; Object.defineProperty(o, "0", { value: 7, writable: true, enumerable: true, configurable: true }); const ok = delete o[0]; return [ok, 0 in o, o[0] === undefined].join(); })()"#,
            "true,false,true",
        ),
        (
            r#"(() => { const o = {}; Object.defineProperty(o, "0", { value: 7, writable: true, enumerable: true, configurable: false }); const ok = delete o[0]; return [ok, 0 in o, o[0]].join(); })()"#,
            "false,true,7",
        ),
        (
            r#"(() => { const o = { a: 1 }; return [delete o.a, "a" in o, delete o.missing].join(); })()"#,
            "true,false,true",
        ),
    ]);
}
#[test]
fn strict_delete_of_non_configurable_property_throws() {
    let error =
        crate::eval_fresh(r#""use strict"; delete Boolean.prototype;"#).expect_err("strict");
    assert_eq!(error.kind, ErrorKind::TypeError);
    let sloppy = crate::eval_fresh(r#"(() => { const ok = delete Boolean.prototype; return [ok, typeof Boolean.prototype].join(); })()"#).expect("sloppy");
    assert_eq!(sloppy, "false,object");
    assert_eq!(
        eval(r#""use strict"; (() => { const o = { a: 1 }; return delete o.a; })()"#),
        "true"
    );
    let array_length = crate::eval_fresh(r#""use strict"; delete [].length;"#).expect_err("length");
    assert_eq!(array_length.kind, ErrorKind::TypeError);
}
#[test]
fn for_in_keys_are_strings() {
    eval_cases(&[
        (
            r#"(() => { const keys = []; for (const k in [10, 20]) keys.push(typeof k + ":" + k); return keys.join(); })()"#,
            "string:0,string:1",
        ),
        (
            r#"(() => { const keys = []; for (const k in { a: 1 }) keys.push(typeof k + ":" + k); return keys.join(); })()"#,
            "string:a",
        ),
        (
            r#"(() => { const a = [1, 2, 3]; delete a[0]; const keys = []; for (const k in a) keys.push(typeof k + ":" + k); return keys.join(); })()"#,
            "string:1,string:2",
        ),
    ]);
}
#[test]
fn callable_proxy_unwraps_target_recursively() {
    eval_cases(&[
        (
            r#"(() => { const target = function () { return { done: true }; }; const next = new Proxy(new Proxy(target, {}), {}); const iter = { next }; iter[Symbol.iterator] = function () { return iter; }; let count = 0; for (const item of iter) count++; return count; })()"#,
            "0",
        ),
        (
            r#"(() => { const pair = Proxy.revocable(function () { return { done: true }; }, {}); pair.revoke(); const iter = { next: pair.proxy }; iter[Symbol.iterator] = function () { return iter; }; try { for (const item of iter) {} return "none"; } catch (e) { return e.name; } })()"#,
            "TypeError",
        ),
        (
            r#"(() => { const iter = { next: new Proxy({}, {}) }; iter[Symbol.iterator] = function () { return iter; }; try { for (const item of iter) {} return "none"; } catch (e) { return e.name; } })()"#,
            "TypeError",
        ),
    ]);
}
#[test]
fn strict_primitive_receiver_assignment_throws_type_error() {
    for source in [
        r#"(() => { "use strict"; try { Symbol().x = 1; return "no"; } catch (e) { return e.name; } })()"#,
        r#"(() => { "use strict"; try { (1).x = 1; return "no"; } catch (e) { return e.name; } })()"#,
        r#"(() => { "use strict"; try { "a".x = 1; return "no"; } catch (e) { return e.name; } })()"#,
        r#"(() => { "use strict"; try { true.x = 1; return "no"; } catch (e) { return e.name; } })()"#,
        r#"(() => { "use strict"; try { Symbol()[0] = 1; return "no"; } catch (e) { return e.name; } })()"#,
    ] {
        assert_eq!(eval(source), "TypeError", "{source}");
    }
    eval_cases(&[
        (
            r#"(() => { Symbol().x = 1; (1).x = 2; "a".x = 3; true.x = 4; return "ok"; })()"#,
            "ok",
        ),
        (r#"(() => { const o = {}; o.x = 1; return o.x; })()"#, "1"),
    ]);
}
#[test]
fn typed_array_canonical_numeric_index_follows_exotic_rules() {
    let source = r#"(() => { const ta = new Uint8Array([7, 8]); const proto = Object.getPrototypeOf(ta); Object.defineProperty(proto, "-1", { get() { throw new Error("proto get"); }, configurable: true }); let coerced = 0; try { ta["5"] = { valueOf() { coerced++; throw new Error("convert"); } }; } catch (_) {} const r = [ta["-1"] === undefined, ta["1.5"] === undefined, ta["NaN"] === undefined, ta["Infinity"] === undefined, ta["5"] === undefined, "-1" in ta, "1.5" in ta, "0" in ta, "5" in ta, delete ta["-1"], delete ta["0"], ta.length]; ta[-1] = 5; r.push(ta.hasOwnProperty("-1"), coerced, ta[0]); ta[0] = 9; r.push(ta[0], ta["0"]); ta["1.0"] = 3; r.push(ta["1.0"]); delete proto["-1"]; return r.join(); })()"#;
    assert_eq!(
        eval(source),
        "true,true,true,true,true,false,false,true,false,true,false,2,false,1,7,9,9,3"
    );
}
#[test]
fn array_string_index_assignment_updates_dense_elements() {
    let source = r#"(() => { const a = [1, 2]; a["0"] = 9; a["4"] = 5; const r = [a[0], a["0"], a.length, Object.keys(a).join()]; const o = {}; o["0"] = "named"; r.push(o["0"], a["x"] = 3, a.x); return r.join(); })()"#;
    assert_eq!(eval(source), "9,9,5,0,1,4,named,3,3");
}

#[test]
fn object_rest_destructure_fast_path_and_bailouts() {
    let source = r#"(() => {
        const user = { id: 1, name: "Ann", email: "a@b", age: 41, admin: false, tags: [1, 2] };
        let lastId, lastRole, lastRest;
        for (let i = 0; i < 4; i++) {
            const { id, role = "guest", ...rest } = user;
            lastId = id;
            lastRole = role;
            lastRest = rest;
        }
        const wide = { a: 1, b: 2, c: 3, d: 4, e: 5, f: 6, g: 7, h: 8, i: 9, j: 10 };
        const { a: wa, b: wb, c: wc, d: wd, e: we, f: wf, g: wg, h: wh, i: wi, ...wrest } = wide;
        const order = [];
        const src = {
            get a() { order.push("get:a"); return 1; },
            get b() { order.push("get:b"); delete this.c; return 2; },
            c: 3,
            get d() { order.push("get:d"); return 4; },
        };
        const { a, ...afterDel } = src;
        const s1 = Symbol("s1");
        const s2 = Symbol("s2");
        const symSrc = { [s1]: 10, [s2]: 20, x: 30, y: 40 };
        const { [s1]: v1, x: vx, ...symRest } = symSrc;
        const plog = [];
        const psrc = new Proxy(
            { id: 1, keep: 2, more: 3 },
            {
                get(t, k, r) { plog.push("get:" + String(k)); return Reflect.get(t, k, r); },
                ownKeys(t) { plog.push("ownKeys"); return Reflect.ownKeys(t); },
                getOwnPropertyDescriptor(t, k) {
                    plog.push("gopd:" + String(k));
                    return Reflect.getOwnPropertyDescriptor(t, k);
                },
            }
        );
        const { id: pid, ...prest } = psrc;
        const { 0: ch0, ...strRest } = "abc";
        const { ...numRest } = 42;
        return [
            lastId,
            lastRole,
            Object.keys(lastRest).join(":"),
            lastRest.tags[1],
            Object.hasOwn(lastRest, "id"),
            Object.keys(wrest).join(":") + "=" + wrest.j + ":" + (wa + wi),
            a + ":" + Object.keys(afterDel).join(":") + ":" + (afterDel.b + afterDel.d)
                + ":" + Object.hasOwn(afterDel, "c") + ":" + order.join(","),
            v1 + ":" + vx + ":" + Object.hasOwn(symRest, s1) + ":" + symRest[s2]
                + ":" + symRest.y + ":" + Object.hasOwn(symRest, "x"),
            pid + ":" + Object.keys(prest).join(":") + ":" + (prest.keep + prest.more)
                + ":" + plog.join(","),
            ch0 + ":" + Object.keys(strRest).join(":") + ":" + strRest[1] + strRest[2]
                + ":" + Object.keys(numRest).length,
        ].join("|");
    })()"#;
    assert_eq!(
        eval(source),
        concat!(
            "1|guest|name:email:age:admin:tags|2|false|j=10:10|",
            "1:b:d:6:false:get:a,get:b,get:d|10:30:false:20:40:false|",
            "1:keep:more:5:get:id,ownKeys,gopd:keep,get:keep,gopd:more,get:more|",
            "a:1:2:bc:0"
        )
    );
}

#[test]
fn define_computed_prop_fast_path_and_bailouts() {
    let source = r#"(() => {
        const k1 = "alpha", k2 = "beta", pk = "__proto__";
        let o, dup, po;
        for (let i = 0; i < 4; i++) {
            o = { [k1]: i, [k2]: i + 1 };
            dup = { [k1]: 1, [k1]: 2 };
            po = { [pk]: { tag: 9 }, x: 1 };
        }
        let calls = 0;
        const objKey = { toString() { calls++; return "dyn"; } };
        const sym = Symbol("k");
        const mixed = { [objKey]: 7, [sym]: 8 };
        const gk = "val";
        let box = 5;
        const acc = { get [gk]() { return box; }, set [gk](v) { box = v; } };
        acc.val = 12;
        let protoSets = 0;
        Object.defineProperty(Object.prototype, "alpha", {
            configurable: true,
            set() { protoSets++; },
        });
        const own = { [k1]: 99 };
        delete Object.prototype.alpha;
        return [
            o.alpha + ":" + o.beta,
            dup.alpha + ":" + Object.keys(dup).join(","),
            Object.hasOwn(po, "__proto__") + ":" + po.__proto__.tag
                + ":" + (Object.getPrototypeOf(po) === Object.prototype),
            mixed.dyn + ":" + mixed[sym] + ":" + calls,
            acc.val,
            own.alpha + ":" + Object.hasOwn(own, "alpha") + ":" + protoSets,
        ].join("|");
    })()"#;
    assert_eq!(eval(source), "3:4|2:alpha|true:9:true|7:8:1|12|99:true:0");
}
