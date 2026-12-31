// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use alloc::format;
use alloc::string::ToString;
use alloc::vec::Vec;

#[track_caller]
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for &(source, expected) in cases {
        let actual = crate::eval_fresh(source).map_err(|error| error.to_string());
        if actual.as_deref() != Ok(expected) {
            failures.push(format!(
                "{source}\n    got {actual:?}\n    expected {expected:?}"
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn fast_dyadic_and_safe_integer_floats_match_v8() {
    let first = concat!(
        "var a=[-0,0,0.125,0.25,0.375,0.5,0.625,0.75,0.875,-0.125,-12.5,",
        "12.5,999999999.875,-999999999.875]; [JSON.stringify(a),",
        "JSON.stringify((function(){var o={};for(var i=0;i<a.length;i++)o['p'+i]=a[i];return o})())].join('|')"
    );
    let first_expected = concat!(
        r#"[0,0,0.125,0.25,0.375,0.5,0.625,0.75,0.875,-0.125,-12.5,12.5,999999999.875,-999999999.875]"#,
        "|",
        r#"{"p0":0,"p1":0,"p2":0.125,"p3":0.25,"p4":0.375,"p5":0.5,"p6":0.625,"p7":0.75,"p8":0.875,"p9":-0.125,"p10":-12.5,"p11":12.5,"p12":999999999.875,"p13":-999999999.875}"#
    );
    check(&[(first, first_expected)]);
    let second = concat!(
        "JSON.stringify([1000000000,-1000000000,1000000000.5,9007199254740991,",
        "-9007199254740991,9007199254740992,1e20,1e21,1e-6,1e-7,NaN,Infinity,-Infinity])"
    );
    let second_expected = concat!(
        "[1000000000,-1000000000,1000000000.5,9007199254740991,-9007199254740991,",
        "9007199254740992,100000000000000000000,1e+21,0.000001,1e-7,null,null,null]"
    );
    check(&[(second, second_expected)]);
    let obj = concat!(
        "var b=[1000000000,-1000000000,1000000000.5,9007199254740991,",
        "-9007199254740991,9007199254740992,1e20,1e21,1e-6,1e-7,NaN,Infinity,-Infinity];",
        "JSON.stringify((function(){var o={};for(var i=0;i<b.length;i++)o['p'+i]=b[i];return o})())"
    );
    let obj_expected = concat!(
        r#"{"p0":1000000000,"p1":-1000000000,"p2":1000000000.5,"p3":9007199254740991,"#,
        r#""p4":-9007199254740991,"p5":9007199254740992,"p6":100000000000000000000,"#,
        r#""p7":1e+21,"p8":0.000001,"p9":1e-7,"p10":null,"p11":null,"p12":null}"#
    );
    check(&[(obj, obj_expected)]);
}

#[test]
fn fast_strings_simd_boundaries_static_chars_and_surrogates() {
    check(&[
        (
            r#"JSON.stringify({ e: "", c: "a", q: "\"", bs: "\\", nl: "\n", ctl: "\u0000\u001f", s12: "0123456789ab", s12q: "0123456789\"b" })"#,
            r#"{"e":"","c":"a","q":"\"","bs":"\\","nl":"\n","ctl":"\u0000\u001f","s12":"0123456789ab","s12q":"0123456789\"b"}"#,
        ),
        (
            r#"JSON.stringify({ s15: "a".repeat(15), s16: "a".repeat(16), s17: "a".repeat(17), q15: "a".repeat(15) + "\"", q16: "a".repeat(16) + "\"", q17: "a".repeat(17) + "\"", bs32: "a".repeat(32) + "\\x" })"#,
            r#"{"s15":"aaaaaaaaaaaaaaa","s16":"aaaaaaaaaaaaaaaa","s17":"aaaaaaaaaaaaaaaaa","q15":"aaaaaaaaaaaaaaa\"","q16":"aaaaaaaaaaaaaaaa\"","q17":"aaaaaaaaaaaaaaaaa\"","bs32":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\\x"}"#,
        ),
        (
            r#"JSON.stringify({ a: "plain", b: "\ud800", c: "\udfff", d: "\ud83d\ude00", e: "\ud83d\ud83d\ude00", f: "caf\u00e9", g: "a".repeat(20) + "\ud800" })"#,
            r#"{"a":"plain","b":"\ud800","c":"\udfff","d":"😀","e":"\ud83d😀","f":"café","g":"aaaaaaaaaaaaaaaaaaaa\ud800"}"#,
        ),
    ]);
}

#[test]
fn fast_padded_keys_inline_arrays_and_fallbacks() {
    let keys = concat!(
        "var o={}; o['a']=1; o['k12345678901']=2; o['k123456789012']=3;",
        "o['k1234567890123']=4; o['k12345678901234']=5; o['expressionLocation']=6;",
        "o['k1234567890123456789012345678901']=7;",
        "o['k12345678901234567890123456789012']=8; JSON.stringify(o)+'|'+JSON.stringify(o)"
    );
    let keys_expected = concat!(
        r#"{"a":1,"k12345678901":2,"k123456789012":3,"k1234567890123":4,"#,
        r#""k12345678901234":5,"expressionLocation":6,"#,
        r#""k1234567890123456789012345678901":7,"#,
        r#""k12345678901234567890123456789012":8}"#,
        "|",
        r#"{"a":1,"k12345678901":2,"k123456789012":3,"k1234567890123":4,"#,
        r#""k12345678901234":5,"expressionLocation":6,"#,
        r#""k1234567890123456789012345678901":7,"#,
        r#""k12345678901234567890123456789012":8}"#
    );
    check(&[
        (keys, keys_expected),
        (
            r#"JSON.stringify({ a: ["new", "sale"], b: [1, undefined, Symbol("x"), null], c: [true, false, "", "z"], d: ["a\"b", "ok"] })"#,
            r#"{"a":["new","sale"],"b":[1,null,null,null],"c":[true,false,"","z"],"d":["a\"b","ok"]}"#,
        ),
        (
            r#"Array.prototype[1] = 99; try { JSON.stringify({ a: [1, , 3] }) } finally { delete Array.prototype[1]; }"#,
            r#"{"a":[1,99,3]}"#,
        ),
        (
            r#"BigInt.prototype.toJSON = function() { return "bi:" + this; }; try { JSON.stringify({ a: [1n, 2] }) } finally { delete BigInt.prototype.toJSON; }"#,
            r#"{"a":["bi:1",2]}"#,
        ),
        (
            r#"JSON.stringify({ a: { b: { toJSON() { return { ok: 1 }; } } } })"#,
            r#"{"a":{"b":{"ok":1}}}"#,
        ),
        (
            r#"var o = { a: 1, b: { get x() { o.c = 9; return 2; } } }; JSON.stringify(o) + "|" + o.c"#,
            r#"{"a":1,"b":{"x":2}}|9"#,
        ),
        (
            r#"(function(){ var o = {}; o.self = o; try { JSON.stringify(o); return "no"; } catch (e) { return e.name; } })()"#,
            "TypeError",
        ),
        (
            r#"(function(){ var a = []; a.push(a); try { JSON.stringify(a); return "no"; } catch (e) { return e.name; } })()"#,
            "TypeError",
        ),
        (
            r#"(function(){ var o = {}; o.a = [o]; try { JSON.stringify(o); return "no"; } catch (e) { return e.name; } })()"#,
            "TypeError",
        ),
    ]);
}

#[test]
fn fast_pretty_indent_buffer_reuse_and_many_shapes() {
    let pretty = r#"JSON.stringify({ id: 7, name: "Ann", tags: ["a", "b"], price: 12.5, stock: { here: 3, there: 0 }, active: true, note: null }, null, 2)"#;
    let pretty_expected = concat!(
        "{\n",
        "  \"id\": 7,\n",
        "  \"name\": \"Ann\",\n",
        "  \"tags\": [\n",
        "    \"a\",\n",
        "    \"b\"\n",
        "  ],\n",
        "  \"price\": 12.5,\n",
        "  \"stock\": {\n",
        "    \"here\": 3,\n",
        "    \"there\": 0\n",
        "  },\n",
        "  \"active\": true,\n",
        "  \"note\": null\n",
        "}"
    );
    check(&[(pretty, pretty_expected)]);
    let deep_source = "var x=1; for(var i=0;i<10;i++) x={a:x}; JSON.stringify(x, null, '12345678')";
    let deep_expected = concat!(
        "{\n",
        "12345678\"a\": {\n",
        "1234567812345678\"a\": {\n",
        "123456781234567812345678\"a\": {\n",
        "12345678123456781234567812345678\"a\": {\n",
        "1234567812345678123456781234567812345678\"a\": {\n",
        "123456781234567812345678123456781234567812345678\"a\": {\n",
        "12345678123456781234567812345678123456781234567812345678\"a\": {\n",
        "1234567812345678123456781234567812345678123456781234567812345678\"a\": {\n",
        "123456781234567812345678123456781234567812345678123456781234567812345678\"a\": {\n",
        "12345678123456781234567812345678123456781234567812345678123456781234567812345678\"a\": 1\n",
        "123456781234567812345678123456781234567812345678123456781234567812345678}\n",
        "1234567812345678123456781234567812345678123456781234567812345678}\n",
        "12345678123456781234567812345678123456781234567812345678}\n",
        "123456781234567812345678123456781234567812345678}\n",
        "1234567812345678123456781234567812345678}\n",
        "12345678123456781234567812345678}\n",
        "123456781234567812345678}\n",
        "1234567812345678}\n",
        "12345678}\n",
        "}"
    );
    check(&[(deep_source, deep_expected)]);
    let reuse = concat!(
        "var rec={id:1,name:'abcdefghij',tags:['a','b'],price:12.5,active:true,",
        "note:'x'.repeat(33)};",
        "var pad=function(n){var r={id:rec.id,name:rec.name,tags:rec.tags,price:rec.price,",
        "active:rec.active,note:rec.note}; r.p='x'.repeat(n); return r;};",
        "var l20=[pad(3)].concat(Array(19).fill(rec));",
        "var l40=[pad(23)].concat(Array(39).fill(rec));",
        "[JSON.stringify(l20).length,JSON.stringify(l20).length,",
        "JSON.stringify(l40).length,JSON.stringify(rec).length].join('|')"
    );
    check(&[(reuse, "2331|2331|4671|115")]);
    let shapes = concat!(
        "var arr=[]; for(var i=0;i<150;i++){var o={};o['k'+i]=i;o['v'+i]='x'.repeat(i%7);",
        "arr.push(o);} var s1=JSON.stringify(arr); var s2=JSON.stringify({obj:arr});",
        "[s1===JSON.stringify({obj:arr}.obj),s2.length].join('|')"
    );
    check(&[(shapes, "true|3573")]);
}

#[test]
fn fast_dates_picked_keys_and_replacers_preserve_semantics() {
    check(&[
        (
            r#"var o = { d: new Date(0), n: 1 }; JSON.stringify(o) + "|" + JSON.stringify(o)"#,
            r#"{"d":"1970-01-01T00:00:00.000Z","n":1}|{"d":"1970-01-01T00:00:00.000Z","n":1}"#,
        ),
        (
            r#"JSON.stringify({ a: [new Date(1000)] })"#,
            r#"{"a":["1970-01-01T00:00:01.000Z"]}"#,
        ),
        (
            r#"JSON.stringify({ d: new Date(0) }, null, 2)"#,
            "{\n  \"d\": \"1970-01-01T00:00:00.000Z\"\n}",
        ),
        (
            r#"Date.prototype.toJSON = function() { return "custom"; }; try { JSON.stringify({ d: new Date(0) }) } finally { delete Date.prototype.toJSON; }"#,
            r#"{"d":"custom"}"#,
        ),
        (r#"JSON.stringify({ a: 1, b: 2 }, ["b"])"#, r#"{"b":2}"#),
        (
            r#"JSON.stringify({ a: 1, b: 2 }, function(k, v) { return k === "a" ? v + 1 : v; })"#,
            r#"{"a":2,"b":2}"#,
        ),
        (
            concat!(
                "var list=[]; for(var i=0;i<150;i++){var o={};o['k'+i]=i;o['v'+i]=i+1;",
                "list.push(o);} var s=JSON.stringify({list:list},['list','k0','k149','v149']);",
                "[s.length,s.slice(0,23),s.slice(-20)].join('|')"
            ),
            r#"487|{"list":[{"k0":0},{},{}|9":149,"v149":150}]}"#,
        ),
    ]);
}
