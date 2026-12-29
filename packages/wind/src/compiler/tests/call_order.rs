// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! A call reads its method before its arguments, a template converts each value before the next
//! one is evaluated, and an iterator that fails is not closed.

use alloc::format;

fn check(rows: &[(&str, &str)]) {
    for (source, expected) in rows {
        let actual = crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, *expected, "{source}");
    }
}

#[test]
fn arguments_cannot_replace_the_method_being_called() {
    let setup = "function swap(o){o.m=function(){return 'new'};return 3} \
                 var o={m(){return 'old'+arguments.length}};";
    // A template literal sends the function to the general compiler.
    for tail in ["", ",`d`"] {
        let count = if tail.is_empty() { 1 } else { 2 };
        for call in ["o.m(swap(o)", "(o.m)(swap(o)", "o.m(o.m=()=>'new'"] {
            let source = format!("{setup} function f(){{return {call}{tail})}} f()");
            check(&[(source.as_str(), &format!("old{count}"))]);
        }
    }
    check(&[
        (
            "var l=[];var o={get m(){l.push('get');return ()=>1}};o.m(l.push('arg'));l.join()",
            "get,arg",
        ),
        (
            "function f(){var l=[];var o={get m(){l.push('get');return ()=>1}};o.m(l.push('arg'),`d`);return l.join()} f()",
            "get,arg",
        ),
        (
            "var o={},r;try{o.m(o.m=()=>1)}catch(e){r=e.name} r",
            "TypeError",
        ),
        (
            "var r='';var o={a(){return {b(x){return r+x}}}};o.a(r+='1').b(r+='2')",
            "1212",
        ),
        (
            "var o={f:1,m(a,b,c,d){return [a,b,c(),d].join()}},k=2;o.m(k,'s',()=>k,null)",
            "2,s,2,",
        ),
    ]);
}

#[test]
fn a_failing_iterator_is_not_closed() {
    let step = |body: &str| {
        format!(
            "var r='';var it={{[Symbol.iterator](){{return {{{body},return(){{r+='return ';return {{}}}}}}}}}};\
             function g(){{for(var x of it){{if(x===2)throw new Error('body')}}}} try{{g()}}catch(e){{r+=e.message}} r"
        )
    };
    check(&[
        (step("next(){throw new Error('next')}").as_str(), "next"),
        (
            step("next(){return {get done(){throw new Error('done')}}}").as_str(),
            "done",
        ),
        (
            step("next(){return {done:false,get value(){throw new Error('value')}}}").as_str(),
            "value",
        ),
        (
            step("next(){return {done:false,value:2}}").as_str(),
            "return body",
        ),
    ]);
}

#[test]
fn destructuring_accepts_targets_in_parentheses() {
    check(&[
        ("var a;[(a)]=[5];a", "5"),
        ("var a;[((a))=6]=[];a", "6"),
        ("var o={},k='m';[((o[k]))]=[5];o.m", "5"),
        ("var o={};({a:(o.k)}={a:5});o.k", "5"),
        ("var a;[...(a)]=[1,2];a.join()", "1,2"),
        ("var a;for([(a)] of [[7]]);a", "7"),
        ("var a;[(a)=function(){}]=[];a.name", ""),
        (
            "var r;try{eval('[([a])]=[1]')}catch(e){r=e.name} r",
            "SyntaxError",
        ),
    ]);
}

#[test]
fn a_method_is_read_before_an_argument_that_throws() {
    let local = "(function () { var log = []; \
        var o = { get m() { log.push('get'); return () => 0; } }; \
        try { o.m(x); } catch (e) { log.push(e.name); } let x; return log.join(); })()";
    let this = "var log = []; class A extends Object { constructor() { \
        var o = { get m() { log.push('get'); return () => 0; } }; \
        try { o.m(this); } catch (e) { log.push(e.name); } super(); } } new A(); log.join()";
    for source in [local, this] {
        for prefix in ["", "`d`; "] {
            let source = source.replacen("{ var", &format!("{{ {prefix}var"), 1);
            assert_eq!(crate::eval_fresh(&source).unwrap(), "get,ReferenceError");
        }
    }
}

#[test]
fn a_template_converts_each_value_before_it_evaluates_the_next() {
    let object = "var o = { toString() { l.push('o'); return 's'; }, valueOf() { return 1; } };";
    check(&[
        ("var a = [1]; `${a}|${a.push(2)}|${a}`", "1|2|1,2"),
        ("var a = [1]; `${a}|${a[0] = 5}`", "1|5"),
        (
            &format!("var l = []; {object} `${{o}}${{l.push('x')}}`; l.join()"),
            "o,x",
        ),
        (&format!("var l = []; {object} `${{o}}-${{o}}`"), "s-s"),
        // So many parts do not fit into registers, and are added one by one instead.
        // An addition would call `valueOf`, which is wrong for a template.
        (
            &format!("var l = []; {object} `{}`", "${o}".repeat(300)),
            &"s".repeat(300),
        ),
    ]);
}

#[test]
fn a_template_converts_before_a_later_getter_or_operator() {
    let object = "var l = []; \
        var a = { toString() { l.push('a'); return 'a'; } };";
    let calls = "a.toString = function () { l.push('new'); return 'A'; };";
    check(&[
        (
            &format!(
                "{object} var b = {{ get x() {{ l.push('get'); {calls} return 'b'; }} }}; \
                 var r = `${{a}}${{b.x}}`; r + ':' + l.join()"
            ),
            "ab:a,get",
        ),
        (
            &format!(
                "{object} var c = {{ valueOf() {{ l.push('c'); {calls} return 1; }} }}; \
                 var r = `${{a}}${{+c}}`; r + ':' + l.join()"
            ),
            "a1:a,c",
        ),
        (
            &format!(
                "(function(){{ {object} var r; try {{ r = `${{a}}${{t}}`; }} \
                 catch (e) {{ r = e.name; }} let t = 9; return r + ':' + l.join(); }})()"
            ),
            "ReferenceError:a",
        ),
        (
            &format!(
                "(function(){{ {object} var r; try {{ r = `${{a}}${{typeof t}}`; }} \
                 catch (e) {{ r = e.name; }} let t = 9; return r + ':' + l.join(); }})()"
            ),
            "ReferenceError:a",
        ),
        (
            &format!(
                "{object} Object.defineProperty(globalThis, 'gx', {{ get() {{ l.push('get'); \
                 {calls} return 'x'; }} }}); var r = `${{a}}${{gx}}`; r + ':' + l.join()"
            ),
            "ax:a,get",
        ),
        (
            &format!(
                "{object} var b = {{ get x() {{ l.push('get'); {calls} return false; }} }}; \
                 var r = `${{a}}${{!b.x}}`; r + ':' + l.join()"
            ),
            "atrue:a,get",
        ),
        (
            &format!(
                "{object} var x = {{ valueOf() {{ l.push('val'); return 0; }} }}; \
                 var r = `${{a}}${{!x}}`; r + ':' + l.join()"
            ),
            "afalse:a",
        ),
    ]);
}

#[test]
fn template_conversions_stay_bounded() {
    let count = |source: &str| {
        let (chunks, _, _) = super::compile_source(source).expect("compile");
        let mut count = 0;
        for index in 1..=chunks.len() {
            let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
            let id = crate::value::ChunkId::new(raw);
            if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident()) {
                let mut pc = 0;
                while pc < body.code.len() {
                    let word = body.code[pc];
                    let to_property_key = crate::compiler::bytecode::decode_op(word)
                        == crate::compiler::bytecode::Opcode::Ext
                        && crate::compiler::bytecode::decode_a(word)
                            == crate::compiler::bytecode::ExtOp::ToPropertyKey as u8;
                    if to_property_key {
                        count += 1;
                        pc += 2;
                    } else {
                        pc += 1;
                    }
                }
            }
        }
        count
    };
    assert_eq!(count("function f(a, c) { return `${a.b} ${c.d}`; }"), 1);
    assert_eq!(
        count("function f(a, c, e) { return `${a.b}${c.d}${e.f}`; }"),
        2
    );
    assert_eq!(count("function f(a, c) { return `${1 + 2}${a.b}`; }"), 0);
    assert_eq!(count("function f(a, c) { return `${a.b}${c}`; }"), 0);
}

#[test]
fn template_conversion_runs_before_captured_reads_and_throws_on_symbol() {
    check(&[
        (
            "(() => { let x = 1; const o = { toString() { x = 2; return 'o'; } }; \
             return `${o}${x}`; })()",
            "o2",
        ),
        (
            "(() => { let x = 1; const o = { toString() { x = 2; return 'o'; } }; \
             function f() { return `${o}${x}`; } return f(); })()",
            "o2",
        ),
        (
            "(() => { let ran = false; const s = Symbol('s'); \
             try { `${s}${ran = true}`; } catch (e) { return e.name + ':' + ran; } })()",
            "TypeError:false",
        ),
        (
            "(() => { let ran = false; \
             const o = { [Symbol.toPrimitive]() { return Symbol('s'); } }; \
             try { `${o}${ran = true}`; } catch (e) { return e.name + ':' + ran; } })()",
            "TypeError:false",
        ),
    ]);
}
