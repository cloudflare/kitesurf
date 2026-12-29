// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::SYMBOL_ITERATOR;
use super::super::test_util::{TestEnv, err_kind};
use crate::atom::Atom;
use crate::error::ErrorKind;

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

#[cfg(feature = "local-uri")]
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

#[test]
fn string_raw_annex_html_and_replace_all_budget() {
    let mut env = TestEnv::new();
    env.cases(&[
        ("String.raw({ raw: ['a', 'b'] }, 1)", "a1b"),
        (
            "'x'.link('http://a\"b')",
            "<a href=\"http://a&quot;b\">x</a>",
        ),
        ("'x'.bold()", "<b>x</b>"),
    ]);
    assert_eq!(
        err_kind("String.raw({ raw: { length: 2 ** 32 } })"),
        ErrorKind::RangeError
    );
    assert_eq!(
        err_kind(r#""1".repeat(1 << 20).replaceAll("1".repeat(1 << 14), "$&".repeat(1 << 15))"#),
        ErrorKind::RangeError
    );
}

#[test]
fn string_iterator_hidden_slots_survive_global_and_prototype_edits() {
    let mut env = TestEnv::new();
    assert!(env.vm.hidden_globals.contains_key(&Atom::STRING_ITER_PROTO));
    env.cases(&[
        (
            r#"(function(){delete globalThis.__ks_string_iter_proto; globalThis.__ks_string_iter_proto = null; return [...'ab'].join('|')})()"#,
            "a|b",
        ),
        (
            r#"(function(){var hits=0; Object.defineProperty(Object.prototype, '\0ksStringIndex', {configurable:true, set:function(){hits++}, get:function(){hits++; return 0}}); var it='ab'[Symbol.iterator](); var a=it.next().value, b=it.next().value, d=it.next().done; delete Object.prototype['\0ksStringIndex']; return [a,b,d,hits].join('|')})()"#,
            "a|b|true|0",
        ),
    ]);
    assert!(env.vm.hidden_globals.contains_key(&Atom::STRING_ITER_PROTO));
}
#[test]
fn string_iterator_slots_are_hidden_from_page_code() {
    let cases: &[(&str, &str)] = &[
        (
            r#"(function(){var it='ab'[Symbol.iterator]();return [Object.getOwnPropertyNames(it).length,Object.getOwnPropertySymbols(it).length,Reflect.ownKeys(it).length].join('|')})()"#,
            "0|0|0",
        ),
        (
            r#"(function(){var it='ab'[Symbol.iterator]();var fake={'\0ksStringTarget':'ab','\0ksStringIndex':0};try{it.next.call(fake);return 'accepted'}catch(e){return e.name}})()"#,
            "TypeError",
        ),
        (
            r#"(function(){var it='ab'[Symbol.iterator]();var a={...it},b=Object.assign({},it);var c=typeof structuredClone!=='function'||Object.keys(structuredClone(it)).length===0;return [Object.keys(a).length,Object.keys(b).length,c].join('|')})()"#,
            "0|0|true",
        ),
        (
            r#"(function(){var out=[];for(var c of 'a\ud83d\ude00b')out.push(c.codePointAt(0));var lone=String.fromCharCode(97,55357,98);var units=[];for(var c of lone)units.push(c.charCodeAt(0));return out.join(',')+'|'+units.join(',')})()"#,
            "97,128512,98|97,55357,98",
        ),
    ];
    for (script, expected) in cases {
        assert_eq!(&eval(script), expected, "{script}");
    }
}

#[test]
fn replace_all_plain_uses_vm_charge_work() {
    let mut engine = Engine::new().expect("engine");
    engine.realm_mut().vm.reset_fuel(1000);
    let ok = engine
        .eval_script(r#""a".repeat(2000).replaceAll("a", "bb").length"#)
        .expect("1000 steps covers 2000 plain replacements");
    assert_eq!(ok, "4000");

    engine.realm_mut().vm.reset_fuel(10);
    let err = engine
        .eval_script(r#""a".repeat(2000).replaceAll("a", "bb")"#)
        .expect_err("tiny fuel must exhaust");
    assert_eq!(err.kind, ErrorKind::InternalError);
    assert_eq!(err.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
}

#[test]
fn long_replace_and_array_results_pass_the_old_limits() {
    let mut env = TestEnv::new();
    env.cases(&[
        (r#""a".repeat(200000).replaceAll("a", "b").length"#, "200000"),
        (
            r#"(function(){var s="a".repeat((1<<20)+1),r=s.replace(/a/g,"b");return [r.length,r[0],r[r.length-1]].join()})()"#,
            "1048577,b,b",
        ),
        (r#"",".repeat(1<<20).split(",").length"#, "1048577"),
        (r#""a".repeat((1<<20)+1).match(/a/g).length"#, "1048577"),
        (
            r#"(function(){function* g(){for(var i=0;i<1048577;i++)yield i}return [...g()].length})()"#,
            "1048577",
        ),
    ]);
}
