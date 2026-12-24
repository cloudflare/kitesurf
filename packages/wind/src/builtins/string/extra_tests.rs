// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::SYMBOL_ITERATOR;
use super::super::test_util::{TestEnv, err_kind};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::value::Value;

fn eval(src: &str) -> String {
    crate::eval_fresh(src).unwrap_or_else(|error| panic!("eval failed for {src}: {error}"))
}

#[test]
fn string_iterator_prototype_shape_and_ancestry() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());var x=Object.getOwnPropertyDescriptor(p,Symbol.toStringTag);return [x.value,x.writable,x.enumerable,x.configurable].join('|')})()"#,
            "String Iterator|false|false|true",
        ),
        (
            r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());return [p[Symbol.toStringTag],Object.prototype.toString.call('ab'[Symbol.iterator]())].join('|')})()"#,
            "String Iterator|[object String Iterator]",
        ),
        (
            r#"[Object.getPrototypeOf(Object.getPrototypeOf(''[Symbol.iterator]()))===Iterator.prototype, Object.getPrototypeOf(''[Symbol.iterator]())===Object.prototype].join('|')"#,
            "true|false",
        ),
        (
            r#"(function(){var n=Object.getPrototypeOf(new String()[Symbol.iterator]()).next;var d=Object.getOwnPropertyDescriptor(n,'length'),m=Object.getOwnPropertyDescriptor(n,'name');return [typeof n,m.value,d.value,d.writable,d.enumerable,d.configurable].join('|')})()"#,
            "function|next|0|false|false|true",
        ),
        (
            r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());return [Reflect.ownKeys(p).map(String).join(','),p[Symbol.iterator]()===p,Object.getPrototypeOf(p)===Iterator.prototype].join('|')})()"#,
            "next,Symbol(Symbol.toStringTag)|true|true",
        ),
        (
            r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());var t1=false,t2=false;try{p.next.call({})}catch(e){t1=e instanceof TypeError}var it='x'[Symbol.iterator]();try{p.next.call(Object.create(it))}catch(e){t2=e instanceof TypeError}return [t1,t2].join('|')})()"#,
            "true|true",
        ),
        (
            r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());var orig=p.next;p.next=function(){var r=orig.call(this);if(!r.done)r.value=r.value.toUpperCase();return r};try{var it='ab'[Symbol.iterator]();var out=[],st,it2='ab'[Symbol.iterator]();while(!(st=it2.next()).done)out.push(st.value);return [it.next().value,out.join(''),Object.getPrototypeOf('ab'[Symbol.iterator]())===p].join('|')}finally{p.next=orig}})()"#,
            "A|AB|true",
        ),
        (
            r#"(function(){var it='a\ud83d\ude00b'[Symbol.iterator](),out=[],s;while(!(s=it.next()).done)out.push(s.value);return out.join('|')+'|'+it.next().done+'|'+Object.keys(it).length})()"#,
            "a|😀|b|true|0",
        ),
        (
            r#"(function(){var p=Object.getPrototypeOf(''[Symbol.iterator]());Object.defineProperty(p,Symbol.toStringTag,{configurable:true,get:function(){return new String('x')}});var r=Object.prototype.toString.call('a'[Symbol.iterator]());delete p[Symbol.toStringTag];return r+'|'+Object.prototype.toString.call('a'[Symbol.iterator]())})()"#,
            "[object Object]|[object Iterator]",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval(script), expected, "{script}");
    }
}

#[test]
fn string_iterator_preserves_unpaired_units_and_cross_rope_pairs() {
    let src = r#"
        var a = String.fromCharCode(120, 55296, 55296);
        var b = String.fromCharCode(56320, 56320, 55296);
        var it = (a + b)[Symbol.iterator](), result = [], step;
        while (!(step = it.next()).done) {
            result.push(step.value.codePointAt(0));
        }
        var items = [...(a + b)];
        result.push(it.next().done, items.length, items[2].codePointAt(0));
        result.join()
    "#;
    assert_eq!(
        crate::eval_fresh(src).unwrap(),
        "120,55296,65536,56320,55296,true,5,65536"
    );
}

#[test]
fn regexp_replace_split_match_and_iterators() {
    let mut env = TestEnv::new();
    env.cases(&[
        ("'aa'.match(/a/g)[0] + 'ab'.match(/a(b)/)[1]", "ab"),
        ("'2026-12'.replace(/(\\d{4})-(\\d{2})/, '$2/$1')", "12/2026"),
    ]);
    assert_eq!(err_kind("'aaa'.replaceAll(/a/, 'b')"), ErrorKind::TypeError);
    assert_eq!(err_kind("'a1'.matchAll(/(\\d)/)"), ErrorKind::TypeError);
    let atom = Atom::from_symbol(SYMBOL_ITERATOR);
    let text = Value::from_string(env.vm.heap.strings.intern_str("a😀"));
    let method = crate::vm::get_property(&mut env.vm, &mut env.host, text, atom).unwrap();
    let iter = env.vm.call_value(method, text, &[], &mut env.host).unwrap();
    let next_atom = env.vm.atoms.intern("next");
    let next = crate::vm::get_property(&mut env.vm, &mut env.host, iter, next_atom).unwrap();
    let result = env.vm.call_value(next, iter, &[], &mut env.host).unwrap();
    let value_atom = env.vm.atoms.intern("value");
    let value = crate::vm::get_property(&mut env.vm, &mut env.host, result, value_atom).unwrap();
    let id = value.as_string().expect("string");
    assert_eq!(env.vm.heap.strings.to_rust_string_lossy(id), "a");
}

#[test]
fn replace_rejects_lengths_past_the_cap() {
    let mut env = TestEnv::new();
    env.cases(&[(r#""xay".replace("a", "[$`|$'|$&]")"#, "x[x|y|a]y")]);
    for source in [
        r#""1".repeat(1 << 20).replace("1".repeat(1 << 14), "$&".repeat(1 << 15))"#,
        r#""1".repeat(1 << 20).replaceAll("1".repeat(1 << 14), "$&".repeat(1 << 15))"#,
    ] {
        let wrapped = format!(
            "(function(){{try{{{source};return 'no error'}}catch(e){{return (e instanceof RangeError)+'|'+e.message}}}})()"
        );
        assert_eq!(env.text(&wrapped), "true|Invalid string length", "{source}");
    }
}

#[test]
fn regexp_pattern_is_stringified_before_construction() {
    let mut env = TestEnv::new();
    env.cases(&[
        ("(function(){var re=/a/;re[Symbol.match]=undefined;return String('abc'.match(re))})()", "null"),
        ("(function(){var re=/a/;re[Symbol.match]=undefined;return 'x/a/y'.match(re)[0]})()", "/a/"),
        ("(function(){var re=/a/;re[Symbol.search]=undefined;return String('x/a/y'.search(re))})()", "1"),
        ("(function(){var re=/a/g;re[Symbol.matchAll]=undefined;return Array.from('x/a/g'.matchAll(re)).map(function(m){return m[0]}).join('|')})()", "/a/g"),
        ("'abc'.match('b')[0]", "b"),
        ("JSON.stringify('abc'.match()[0])", "\"\""),
    ]);
}

#[test]
fn annex_b_html_and_uri_edge_cases() {
    let mut env = TestEnv::new();
    env.cases(&[
        ("'x'.bold()", "<b>x</b>"),
        ("'x'.anchor('a\"b&c')", "<a name=\"a&quot;b&c\">x</a>"),
        ("encodeURIComponent('é') + unescape('%u0041')", "%C3%A9A"),
        ("escape('😀')", "%uD83D%uDE00"),
        ("decodeURIComponent('%E2%82%AC')", "€"),
    ]);
    for source in [
        "encodeURI(String.fromCharCode(0xD800))",
        "decodeURIComponent('%C0%AF')",
    ] {
        assert_eq!(err_kind(source), ErrorKind::UriError, "{source}");
    }
}
