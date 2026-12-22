// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Regression tests for local register reuse and loop-head lexical resets.

use super::compile_source;
use crate::DefaultHost;
use crate::atom::AtomTable;
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ExtOp, Opcode, decode_a, decode_op};
use crate::compiler::verify_chunk;
use crate::parser::parse_script;
use crate::realm::Realm;
use crate::value::Value;

fn eval(source: &str) -> String {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let program = parse_script(source, &mut vm.atoms, false)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let id = crate::compiler::compile_script(
        &program,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
        false,
    )
    .unwrap_or_else(|error| panic!("{source}: {error}"));
    for index in 1..=vm.chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        if let Some(body) = vm
            .chunks
            .get(crate::value::ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident())
        {
            verify_chunk(body).unwrap_or_else(|error| panic!("{source}: {error}"));
        }
    }
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let mut host = DefaultHost;
    let value = vm
        .execute_chunk(id, this, &[], &mut host)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let text = crate::vm::ops::to_string_value_with_host(vm, &mut host, value)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let Some(id) = text.as_string() else {
        panic!("{source}: result is not a string");
    };
    vm.heap.strings.to_rust_string_lossy(id)
}

#[test]
fn row01_scoped_closures_across_loops() {
    let source = "(function(){ var out=[]; for (let i=0;i<2;i++){ let v='a'+i; out.push(()=>v); } for (let i=0;i<2;i++){ let v='b'+i; out.push(()=>v); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "a0,a1,b0,b1");
}

#[test]
fn row02_captured_block_keeps_value() {
    let source = "(function(){ var get; { let x=7; get=()=>x; } { let y; return [y === undefined, get()].join(','); } })()";
    assert_eq!(eval(source), "true,7");
}

#[test]
fn row03_tdz_after_sibling_block() {
    let source = "(function(){ { let a=9; } try { { b; let b; } } catch(e) { return e.name; } return 'no'; })()";
    assert_eq!(eval(source), "ReferenceError");
}

#[test]
fn row04_generator_blocks_across_yield() {
    let source = "(function(){ function* g(){ var out=[]; { let a='A'; out.push(()=>a); yield 1; } { let b='B'; out.push(()=>b); } yield out.map(f=>f()).join(','); } var it=g(); var r1=it.next().value; var r2=it.next().value; var d=it.next().done; return [r1,r2,d].join('|'); })()";
    assert_eq!(eval(source), "1|A,B|true");
}

#[test]
fn row05_try_catch_finally_blocks() {
    let source = "(function(){ var out=[]; try { { let a=1; out.push(()=>a); throw 'x'; } } catch(e) { { let b=2; out.push(()=>b); } } finally { { let c=3; out.push(()=>c); } } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "1,2,3");
}

#[test]
fn row06_try_caught_throw_keeps_captured() {
    let source = "(function(){ var g; try { let a=10; g=()=>a; throw 1; } catch(e){} finally { let b=20; } return g(); })()";
    assert_eq!(eval(source), "10");
}

#[test]
fn row07_switch_break_block() {
    let source = "(function(){ var out=[]; switch(1){ case 1: { let a='s'; out.push(()=>a); break; } case 2: break; } { let b='t'; out.push(()=>b); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "s,t");
}

#[test]
fn row08_labeled_break_block() {
    let source = "(function(){ var out=[]; outer: { let a='L'; out.push(()=>a); break outer; } { let b='M'; out.push(()=>b); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "L,M");
}

#[test]
fn row09_continue_and_sibling_loops() {
    let source = "(function(){ var out=[]; for (let i=0;i<3;i++){ let a='c'+i; out.push(()=>a); if(i<2) continue; } for (let i=0;i<2;i++){ let b='d'+i; out.push(()=>b); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "c0,c1,c2,d0,d1");
}

#[test]
fn row10_private_methods_sibling_classes() {
    let source = "(function(){ class A { #m(){ return 'A'; } get(){ return this.#m(); } } class B { #m(){ return 'B'; } get(){ return this.#m(); } } return new A().get() + new B().get(); })()";
    assert_eq!(eval(source), "AB");
}

#[test]
fn row11_named_class_expressions_sibling() {
    let source = "(function(){ var a=class D { m(){ return D; } }; var b=class D { m(){ return D; } }; var x=new a(), y=new b(); return [x.m()===a, y.m()===b, x.m()===b].join(','); })()";
    assert_eq!(eval(source), "true,true,false");
}

#[test]
fn row12_using_dispose_keeps_closure() {
    let source = "(function(){ var out=[]; { using r = { [Symbol.dispose]() { out.push('disposed'); } }; let v='u'; out.push(()=>v); } { let w='v'; out.push(()=>w); } return out.map(g=> typeof g === 'function' ? g() : g).join(','); })()";
    assert_eq!(eval(source), "u,disposed,v");
}

#[test]
fn row13_wide_locals_and_sibling_loops() {
    let mut source = String::from("(function(){");
    for index in 0..300 {
        source.push_str(&format!("let v{index}={index};"));
    }
    source.push_str(" let keep=()=>v299; var out=[]; for (let i=0;i<2;i++){ let x='w'+i; out.push(()=>x); } for (let i=0;i<2;i++){ let y='z'+i; out.push(()=>y); } v299=7; return out.map(g=>g()).join(':')+':'+keep(); })()");
    assert_eq!(eval(&source), "w0:w1:z0:z1:7");
}

#[test]
fn row14_gc_zeal_sibling_loop_allocations() {
    let source = "(function(){ var out=[]; for (let i=0;i<3;i++){ let box={v:'a'+i}; out.push(()=>box.v); let junk={p:new Array(20).fill(i)}; } for (let i=0;i<3;i++){ let box={v:'b'+i}; out.push(()=>box.v); let other=[1,2,3].map(x=>x+i); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "a0,a1,a2,b0,b1,b2");
}

#[test]
fn row15_tdz_direct_read() {
    let source = "(function(){ { let a=9; } try { let b = b; } catch(e) { return e.name; } return 'no'; })()";
    assert_eq!(eval(source), "ReferenceError");
}

#[test]
fn row16_continue_keeps_loop_body_capture() {
    let source = "(function(){ var out=[]; for (let i=0;i<2;i++){ let a='p'+i; out.push(()=>a); if(i===0) continue; out.push(()=>a); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "p0,p1,p1");
}

#[test]
fn row17_throw_from_for_of_body() {
    let source = "(function(){ var out=[]; try { for (let x of [1]) { let a='F'+x; out.push(()=>a); throw 'q'; } } catch(e) { let b='G'; out.push(()=>b); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "F1,G");
}

#[test]
fn row18_using_dispose_and_throw() {
    let source = "(function(){ var out=[]; function f(){ try { using r = { [Symbol.dispose]() { out.push('d'); } }; { let a='U'; out.push(()=>a); throw 1; } } catch(e) { let b='C'; out.push(()=>b); } } f(); return out.map(g=> typeof g === 'function' ? g() : g).join(','); })()";
    assert_eq!(eval(source), "U,d,C");
}

#[test]
fn row19_for_of_continue_inside_block() {
    let source = "(function(){ var out=[]; for (let x of [1,2]){ { let a='x'+x; out.push(()=>a); if (x===1) continue; } out.push('end'+x); } return out.map(g=> typeof g==='function' ? g() : g).join(','); })()";
    assert_eq!(eval(source), "x1,x2,end2");
}

#[test]
fn row20_switch_break_and_default() {
    let source = "(function(){ var out=[]; switch(1){ case 1: { let a='S'; out.push(()=>a); break; } default: let b='D'; out.push(()=>b); } { let c='T'; out.push(()=>c); } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "S,T");
}

#[test]
fn row21_return_through_finally_keeps_capture() {
    let source = "(function(){ var g; function h(){ try { let a=6; g=()=>a; return 'r'; } finally { let b=7; } } var r=h(); return r+':'+g(); })()";
    assert_eq!(eval(source), "r:6");
}

#[test]
fn row22_nested_try_throw_keeps_capture() {
    let source = "(function(){ var g; try { try { throw 1; } catch (e) { let a='E'; g=()=>a; throw 2; } } catch (e) { let b='X'; } finally { let c='Y'; } return g(); })()";
    assert_eq!(eval(source), "E");
}

#[test]
fn row23_for_of_const_continue() {
    let source = "(function(){ var out=[]; for (const k of [1,2]) { let f = () => k; out.push(f); continue; } return out.map(g=>g()).join(','); })()";
    assert_eq!(eval(source), "1,2");
}

#[test]
fn row24_sibling_const_captures() {
    let source = "(function(){ const a=5; { const a=9; var g=()=>a; } { const a=7; const h=()=>a; return h(); } })()";
    assert_eq!(eval(source), "7");
}

#[test]
fn row24a_labeled_break_from_while() {
    let source = r#"(function(){var f,n=0;outer:{let a="A";while(true){if(n++)break outer;f=()=>a;}}{let b="B";b;}return f()})()"#;
    assert_eq!(eval(source), "A");
}

#[test]
fn row24b_continue_outer_loop() {
    let source = r#"(function(){var f,n=0,r=[];outer:for(let i=0;i<2;i++){let a="a"+i;for(let j=0;j<3;j++){if(j==1)continue outer;r.push(()=>a+j)}}{let x="X",y="Y";x+y}return r.map(g=>g()).join()})()"#;
    assert_eq!(eval(source), "a00,a10");
}

#[test]
fn row25_for_head_initializer_reads_before_init() {
    let source = "(function(){ try { for (let x = x; ; ) break; return 'no'; } catch(e){ return e.name; } })()";
    assert_eq!(eval(source), "ReferenceError");
}

#[test]
fn row26_pattern_default_reads_before_init() {
    let source = "(function(){ try { for (let [a = b, b = 1] of [[]]) {} return 'no'; } catch(e){ return e.name; } })()";
    assert_eq!(eval(source), "ReferenceError");
}

#[test]
fn row27_pattern_default_reads_bound_name() {
    let source = "(function(){ var out=[]; for (let [a, b = a] of [[3]]) out.push(a+':'+b); return out.join(','); })()";
    assert_eq!(eval(source), "3:3");
}

#[test]
fn row28_pattern_default_across_iterations() {
    let source = "(function(){ for (let [a, b=a] of [[1,2],[3,4]]) {} return 'ok'; })()";
    assert_eq!(eval(source), "ok");
}

#[test]
fn row29_pattern_default_resets_each_iteration() {
    let source = "(function(){ try { for (let [a = b, b = 1] of [[9,1],[undefined,1]]) {} return 'no'; } catch(e){ return e.name; } })()";
    assert_eq!(eval(source), "ReferenceError");
}

#[test]
fn pattern_without_defaults_emits_no_resets() {
    let source = "function f(){ for (let [a, b] of [[1,2]]) {} return 0; } f();";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    assert_eq!(close_upvals(body), 0);
    assert!(body.max_regs <= 38, "{}", body.max_regs);
}

#[test]
fn row33_many_destructuring_declarators() {
    let decls: String = (0..120)
        .map(|index| format!("[a{index},b{index}]=[{index},{}]", index + 1))
        .collect::<Vec<_>>()
        .join(",");
    let source = format!("(function(){{ let {decls}; return a0+':'+b119+':'+(a119+b119); }})()");
    assert_eq!(eval(&source), "0:120:239");
}

#[test]
fn row34_large_array_pattern() {
    let names: String = (0..300)
        .map(|index| format!("e{index}"))
        .collect::<Vec<_>>()
        .join(",");
    let values: String = (0..300)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join(",");
    let source =
        format!("(function(){{ let [{names}]=[{values}]; return e0+':'+e150+':'+e299; }})()");
    assert_eq!(eval(&source), "0:150:299");
}

#[test]
fn row35_pattern_defaults_with_closures() {
    let source = "(function(){ let [a=1,b=a]=[]; let [x=()=>1]=[]; let [y=()=>2]=[]; return a+':'+b+':'+(x()+y()); })()";
    assert_eq!(eval(source), "1:1:3");
}

#[test]
fn row36_object_pattern_with_nested_arrays() {
    let props: String = (0..100)
        .map(|index| format!("p{index}:[x{index}]"))
        .collect::<Vec<_>>()
        .join(",");
    let values: String = (0..100)
        .map(|index| format!("p{index}:[{index}]"))
        .collect::<Vec<_>>()
        .join(",");
    let source =
        format!("(function(){{ let {{{props}}}={{{values}}}; return x0+':'+x50+':'+x99; }})()");
    assert_eq!(eval(&source), "0:50:99");
}

#[test]
fn row37_computed_keys_and_object_rest() {
    let source = r#"(function(){ var log=[],s=Symbol(),k={ [Symbol.toPrimitive](){log.push('key');return s;} }; var data={[s]:7,get a(){delete this.b;return 1;},b:2}; var p=new Proxy(data,{getOwnPropertyDescriptor(o,n){log.push(n===s?'symbol':n);return Reflect.getOwnPropertyDescriptor(o,n);}}); var v,r; ({[k]:v,...r}=p); return [v,r.a,Object.hasOwn(r,'b'),Object.hasOwn(r,s),log.join()].join('|'); })()"#;
    assert_eq!(eval(source), "7|1|false|false|key,a,b");
}

#[test]
fn destructuring_declarators_reuse_iterator_registers() {
    let wide = "function f(x){ let [a,b,c,d]=x; return a+b+c+d; }";
    let (chunks, atoms, _) = compile_source(wide).expect("compile");
    let wide_regs = function_body(&chunks, &atoms, "f").max_regs;
    let split = "function f(x){ let [a,b]=x; let [c,d]=x; return a+c; }";
    let (chunks, atoms, _) = compile_source(split).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    assert_eq!(body.max_regs, wide_regs);
    assert!(body.max_regs <= 22, "{}", body.max_regs);
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext {
            let sub = decode_a(word);
            assert!(
                sub != ExtOp::GetIter as u8 && sub != ExtOp::IterNext as u8,
                "unexpected iterator opcode"
            );
            pc += 2;
        } else {
            pc += 1;
        }
    }
}

#[test]
fn row38_deep_nested_array_literal() {
    let mut source = String::from("(function(){");
    for index in 0..100 {
        source.push_str(&format!("let v{index}={index};"));
    }
    source.push_str("var a=[");
    let values: String = (0..179)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join(",");
    source.push_str(&values);
    source.push(',');
    for _ in 0..60 {
        source.push('[');
    }
    source.push('7');
    for _ in 0..60 {
        source.push(']');
    }
    source.push_str("];var n=0,x=a[179];while(Array.isArray(x)){x=x[0];n++;}return a.length+':'+x+':'+n+':'+v99;})()");
    assert_eq!(eval(&source), "180:7:60:99");
}

#[test]
fn row39_small_array_literal() {
    let source = "var a=[1,2,3]; a.length+':'+a[0]+':'+a[2]";
    assert_eq!(eval(source), "3:1:3");
}

#[test]
fn small_array_literal_uses_window_new_array() {
    let source = "var a=[1,2,3];";
    let (chunks, atoms, id) = compile_source(source).expect("compile");
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("resident");
    let mut new_arrays = 0;
    let mut set_elem = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        let op = decode_op(word);
        if op == Opcode::SetElem {
            set_elem += 1;
        }
        if op == Opcode::Ext {
            if decode_a(word) == ExtOp::NewArray as u8 {
                let payload = body.code[pc + 1];
                if (payload >> 8) != 0 {
                    new_arrays += 1;
                }
            }
            pc += 2;
        } else {
            pc += 1;
        }
    }
    let _ = atoms;
    assert_eq!(new_arrays, 1);
    assert_eq!(set_elem, 0);
}

#[test]
fn row40_long_template_literal() {
    let locals: String = (0..100)
        .map(|index| format!("let v{index}={index};"))
        .collect();
    let parts: String = (0..96)
        .map(|index| format!("${{v{index}}}"))
        .collect::<Vec<_>>()
        .join("-");
    let source = format!("(function(){{{locals} return `{parts}`.length; }})()");
    assert_eq!(eval(&source), "277");
}

#[test]
fn row41_large_tagged_template() {
    let locals: String = (0..100)
        .map(|index| format!("let v{index}={index};"))
        .collect();
    let parts: String = (0..100)
        .map(|index| format!("q{index}${{v{index}}}"))
        .collect();
    let source = format!(
        "(function(){{{locals} function tag(s,...v){{return s.length+':'+v.length+':'+s.raw.length+':'+v[99];}} return tag`{parts}`; }})()"
    );
    assert_eq!(eval(&source), "101:100:101:99");
}

#[test]
fn row42_small_template_literal() {
    let source = r#"var x=2; `a${x}b`.length"#;
    assert_eq!(eval(source), "3");
}

#[test]
fn small_template_literal_uses_template_concat() {
    let source = r#"var x=2; `a${x}b`;"#;
    let (chunks, _atoms, id) = compile_source(source).expect("compile");
    let body = chunks
        .get(id)
        .and_then(|chunk| chunk.as_resident())
        .expect("resident");
    let mut template_concat = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext {
            if decode_a(word) == ExtOp::TemplateConcat as u8 {
                template_concat += 1;
            }
            pc += 2;
        } else {
            pc += 1;
        }
    }
    assert_eq!(template_concat, 1);
}

#[test]
fn row43_deep_plain_call_chain() {
    let mut source = String::from("function f(){var calls=0; function g(){calls++; return g;} g()");
    for _ in 0..299 {
        source.push_str("()");
    }
    source.push_str("; return calls;} f()");
    assert_eq!(eval(&source), "300");
}

#[test]
fn row44_long_method_chain() {
    let mut source =
        String::from("(function(){ var o={n:0,m(x){this.n+=x; return this;}}; return o.m(1)");
    for _ in 0..299 {
        source.push_str(".m(1)");
    }
    source.push_str(".n; })()");
    assert_eq!(eval(&source), "300");
}

#[test]
fn row45_method_chain_argument_order() {
    let source = "(function(){ var log=[]; var o={a(x){log.push('a:'+x);return this;},b(x){log.push('b:'+x);return this;}}; o.a(log.push('arg-a'),1).b(log.push('arg-b'),2); return log.join(','); })()";
    assert_eq!(eval(source), "arg-a,a:1,arg-b,b:3");
}

#[test]
fn row46_deep_two_argument_call_nesting() {
    let mut inner = String::from("0");
    for _ in 0..100 {
        inner = format!("add({inner},1)");
    }
    let source = format!("(function(){{ function add(x,y){{return x+y;}} return {inner}; }})()");
    assert_eq!(eval(&source), "100");
}

#[test]
fn row47_base_object_evaluated_once_in_chain() {
    let source = "(function(){ var n=0; function get(){n++; return {m(){return this;}};} var a=get().m().m(); return n+':'+(a===a); })()";
    assert_eq!(eval(source), "1:true");
}

#[test]
fn row48_optional_method_call() {
    let source = "var o={m(){return this;}}; (o?.m())===o";
    assert_eq!(eval(source), "true");
}

#[test]
fn method_chain_uses_fixed_window() {
    let mut source = String::from("function f(){ var o={m(x){return this;}}; return o.m(1)");
    for _ in 0..299 {
        source.push_str(".m(1)");
    }
    source.push_str("; }");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    assert!(body.max_regs <= 20, "max_regs {}", body.max_regs);
}

fn args(n: usize) -> String {
    (0..n)
        .map(|index| index.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

fn side_args(n: usize) -> String {
    (0..n)
        .map(|index| format!("(log.push('a{index}'),{index})"))
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn large_argument_lists_use_array_spread_path() {
    let cases: Vec<(String, &str)> = vec![
        (
            format!(
                "(function(){{function f(){{return arguments.length}} return f({})}})()",
                args(300)
            ),
            "300",
        ),
        (
            format!(
                "(function(){{function f(){{return arguments.length}} return f({})+':'+f({})}})()",
                args(251),
                args(252)
            ),
            "251:252",
        ),
        (
            format!(
                "(function(){{var o={{v:7,m:function(){{return this.v+':'+arguments.length+':'+arguments[299]}}}}; return o.m({})}})()",
                args(300)
            ),
            "7:300:299",
        ),
        (
            format!(
                "(function(){{function C(){{this.n=arguments.length;this.last=arguments[299]}} return new C({}).n+':'+new C({}).last}})()",
                args(300),
                args(300)
            ),
            "300:299",
        ),
        (
            format!(
                "(function(){{class A{{constructor(){{this.n=arguments.length}}}} class B extends A{{constructor(){{super({});this.d=1}}}} var b=new B(); return b.n+':'+b.d}})()",
                args(300)
            ),
            "300:1",
        ),
        (
            format!("Math.max({})", args(300)),
            "299",
        ),
        (
            format!(
                "(function(){{var log=[];function f(){{log.push('body');return arguments.length}}return (log.push('callee'),f)({})+':'+log.slice(0,4).join(',')+':'+log[log.length-1]}})()",
                side_args(300)
            ),
            "300:callee,a0,a1,a2:body",
        ),
        (
            format!(
                "(function(){{var log=[];var o={{get m(){{log.push('get');return function(){{log.push('body');return (this===o)+':'+arguments.length}}}}}};return (log.push('obj'),o).m({})+':'+log.slice(0,4).join(',')+':'+log[log.length-1]}})()",
                side_args(300)
            ),
            "true:300:obj,get,a0,a1:body",
        ),
        (
            format!(
                "(function(){{var log=[];class A{{constructor(){{log.push('base')}}}}class B extends A{{constructor(){{super({});log.push('after')}}}}new B();return log.slice(0,4).join(',')+':'+log[log.length-1]}})()",
                side_args(300)
            ),
            "a0,a1,a2,a3:after",
        ),
        (
            "(function(){function f(){return arguments.length} var a=[];for(var i=0;i<400;i++)a.push(i);return f(...a)+':'+f(...[1,2],99)})()".to_string(),
            "400:3",
        ),
        (
            format!(
                "(function(){{function f(){{return arguments.length}} return f(...[1,2],{})}})()",
                args(300)
            ),
            "302",
        ),
        (
            format!(
                "(function(){{function f(){{return arguments.length}} function g(){{let p0=0,p1=0;return f({})}} return g()}})()",
                args(240)
            ),
            "240",
        ),
        (
            format!(
                "(function(){{function f(){{return arguments.length+'|'+arguments[0]+'|'+arguments[299]}}var oi=Array.prototype[Symbol.iterator];Array.prototype[Symbol.iterator]=function(){{throw new Error('iter')}};try{{return f({})}}finally{{Array.prototype[Symbol.iterator]=oi}}}})()",
                args(300)
            ),
            "300|0|299",
        ),
        (
            format!(
                "(function(){{var o={{v:7,f:function(){{return this.v+':'+arguments.length+':'+arguments[299]}}}};var k='f';return o[k]({})}})()",
                args(300)
            ),
            "7:300:299",
        ),
        (
            format!(
                "(function(){{class C{{#m(){{return this.v+':'+arguments.length+':'+arguments[299]}}constructor(){{this.v=9}}f(){{return this.#m({})}}}}return new C().f()}})()",
                args(300)
            ),
            "9:300:299",
        ),
        (
            format!(
                "(function(){{class A{{constructor(...a){{this.n=a.length;this.last=a[a.length-1]}}}}class B extends A{{f=7;constructor(...a){{super(...a);this.m=2}}}}var b=new B({});return [b.n,b.last,b.f,b.m].join(':')}})()",
                args(300)
            ),
            "300:299:7:2",
        ),
        (
            "(function(){class A{constructor(...a){this.n=a.length}} class B extends A{f=1;constructor(){super(...arguments);this.m=2}} var b=new B(1,2,3); return [b.n,b.f,b.m].join('|')})()".to_string(),
            "3|1|2",
        ),
    ];
    for (source, expected) in cases {
        assert_eq!(eval(&source), expected, "{source}");
    }
}

fn params_names(n: usize) -> String {
    (0..n)
        .map(|index| format!("a{index}"))
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn row49_sixty_four_plus_parameters() {
    let source = format!(
        "(function(){{ function f({}){{return a69;}} return f({}); }})()",
        params_names(70),
        args(70)
    );
    assert_eq!(eval(&source), "69");
}

#[test]
fn row50_three_hundred_parameters() {
    let source = format!(
        "(function(){{ function f({}){{return a0+'|'+a150+'|'+a299;}} return f({}); }})()",
        params_names(300),
        args(300)
    );
    assert_eq!(eval(&source), "0|150|299");
}

#[test]
fn row51_three_hundred_parameters_captured() {
    let source = format!(
        "(function(){{ function f({}){{return ()=>a299;}} return f({})(); }})()",
        params_names(300),
        args(300)
    );
    assert_eq!(eval(&source), "299");
}

#[test]
fn row52_arguments_path_unchanged() {
    let source = format!(
        "(function(){{ function f({}){{var g=()=>a69; return arguments.length+':'+arguments[0]+':'+arguments[69]+':'+g();}} return f({}); }})()",
        params_names(70),
        args(70)
    );
    assert_eq!(eval(&source), "70:0:69:69");
}

#[test]
fn row53_complex_parameters_unchanged() {
    let source = "(function(){ function f({a=1}={},b=2){return a+b;} return f(); })()";
    assert_eq!(eval(source), "3");
}

#[test]
fn spilled_parameters_bind_wide_slots() {
    let source = format!("function f({}){{return a69;}}", params_names(70));
    let (chunks, atoms, _root) = compile_source(&source).expect("compile");
    let mut found = None;
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|chunk| chunk.as_resident())
            && atoms.resolve(body.name) == Some("f")
        {
            found = Some((id, body));
            break;
        }
    }
    let (id, body) = found.expect("function f chunk");
    let mut get_wide = 0;
    let mut set_wide = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext {
            let sub = decode_a(word);
            if sub == ExtOp::GetWideLocal as u8 {
                get_wide += 1;
            }
            if sub == ExtOp::SetWideLocal as u8 {
                set_wide += 1;
            }
            pc += 2;
        } else {
            pc += 1;
        }
    }
    assert!(get_wide > 0);
    assert!(set_wide > 0);
    let fast_regs = chunks.fast_regs(id).expect("fast_regs");
    assert!(fast_regs <= 65, "fast_regs {fast_regs}");
}

#[test]
fn row54_large_tagged_template_spills_to_holder() {
    let locals: String = (0..20)
        .map(|index| format!("let v{index}={index};"))
        .collect();
    let parts: String = (0..260)
        .map(|index| format!("q{index}${{{index}}}"))
        .collect();
    let source = format!(
        "(function(){{{locals} function tag(s,...v){{return s.length+':'+s.raw.length+':'+v.length+':'+v[0]+':'+v[259]+':'+Object.isFrozen(s);}} return tag`{parts}`; }})()"
    );
    assert_eq!(eval(&source), "261:261:260:0:259:true");
}

#[test]
fn row55_small_tagged_template_unchanged() {
    let source = "(function(){ function tag(s,...v){return s.length+':'+v.length+':'+Object.isFrozen(s);} return tag`a${1}b${2}c`; })()";
    assert_eq!(eval(source), "3:2:true");
}

#[test]
fn large_tagged_template_uses_holder_call_spread() {
    let locals: String = (0..20)
        .map(|index| format!("let v{index}={index};"))
        .collect();
    let parts: String = (0..260)
        .map(|index| format!("q{index}${{{index}}}"))
        .collect();
    let source = format!("function f(tag){{{locals} return tag`{parts}`;}}");
    let (chunks, atoms, _root) = compile_source(&source).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    let mut holder_calls = 0;
    let mut plain_calls = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Call {
            plain_calls += 1;
        }
        if decode_op(word) == Opcode::Ext {
            if decode_a(word) == ExtOp::CallSpread as u8 {
                let payload = body.code[pc + 1];
                if (payload >> 16) & 0xFF == 1 {
                    holder_calls += 1;
                }
            }
            pc += 2;
        } else {
            pc += 1;
        }
    }
    assert_eq!(holder_calls, 1);
    assert_eq!(plain_calls, 0);
}

#[test]
fn row30_many_locals_and_deep_nested_array() {
    let mut source = String::from("(function(){");
    for index in 0..250 {
        source.push_str(&format!("let v{index}={index};"));
    }
    source.push_str("var a=");
    for _ in 0..60 {
        source.push('[');
    }
    source.push_str("42");
    for _ in 0..60 {
        source.push(']');
    }
    source
        .push_str(";var n=0,x=a;while(Array.isArray(x)){x=x[0];n++;}return x+':'+n+':'+v249;})()");
    assert_eq!(eval(&source), "42:60:249");
}

#[test]
fn row31_wide_captured_local_through_arrow() {
    let mut source = String::from("(function(){");
    for index in 0..300 {
        source.push_str(&format!("let v{index}={index};"));
    }
    source.push_str("return (()=>v299)(); })()");
    assert_eq!(eval(&source), "299");
}

#[test]
fn row32_small_function_uses_fast_locals() {
    let source = "function f(a){ let b = 2; return a + b; } f(5)";
    assert_eq!(eval(source), "7");
}

#[test]
fn fast_local_limit_spills_only_large_frames() {
    let small = "function f(a){ let b = 2; return a + b; }";
    let (chunks, atoms, _root) = compile_source(small).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    for word in body.code.iter().step_by(1) {
        if decode_op(*word) == Opcode::Ext {
            let sub = decode_a(*word);
            assert!(
                sub != ExtOp::GetWideLocal as u8 && sub != ExtOp::SetWideLocal as u8,
                "small function used a wide local"
            );
        }
    }
    let mut wide = String::from("function g(){");
    for index in 0..64 {
        wide.push_str(&format!("let v{index}={index};"));
    }
    wide.push_str("return v63;}");
    let (chunks, atoms, _root) = compile_source(&wide).expect("compile");
    let body = function_body(&chunks, &atoms, "g");
    let mut get_wide = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext {
            if decode_a(word) == ExtOp::GetWideLocal as u8 {
                get_wide += 1;
            }
            pc += 2;
        } else {
            pc += 1;
        }
    }
    assert!(get_wide > 0);
    assert!(body.max_regs >= 257);
}

fn close_upvals(body: &ChunkBody) -> usize {
    let mut count = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let word = body.code[pc];
        if decode_op(word) == Opcode::Ext && decode_a(word) == ExtOp::CloseUpvals as u8 {
            count += 1;
        }
        pc += if decode_op(word) == Opcode::Ext { 2 } else { 1 };
    }
    count
}

fn function_body<'a>(chunks: &'a ChunkArena, atoms: &AtomTable, name: &str) -> &'a ChunkBody {
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let id = crate::value::ChunkId::new(raw);
        if let Some(body) = chunks.get(id).and_then(|c| c.as_resident())
            && atoms.resolve(body.name) == Some(name)
        {
            return body;
        }
    }
    panic!("chunk {name} not found");
}

#[test]
fn sibling_for_of_loops_reuse_registers_without_closes() {
    let loops: String = (0..29)
        .map(|i| format!("for (let b{i} of []) {{ b{i}; }}"))
        .collect();
    let source = format!("function f() {{ {loops} }} f();");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    assert_eq!(body.max_regs, 14);
    assert_eq!(close_upvals(body), 0);
}

#[test]
fn sibling_blocks_reuse_registers_and_keep_code_small() {
    let blocks: String = (0..100).map(|_| "{ let x = 1; x; }").collect();
    let source = format!("function f() {{ {blocks} }} f();");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    assert_eq!(body.max_regs, 3);
    assert_eq!(close_upvals(body), 0);
    assert!(
        body.code.len() <= 300,
        "bytecode grew to {}",
        body.code.len()
    );
}

#[test]
fn captured_sibling_blocks_close_once_each() {
    let blocks: String = (0..29)
        .map(|i| format!("{{ let x = {i}; out.push(() => x); }}"))
        .collect();
    let source = format!("function f(out) {{ {blocks} }} f([]);");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let body = function_body(&chunks, &atoms, "f");
    assert_eq!(close_upvals(body), 29);
}

#[test]
fn closing_an_iterator_does_not_call_the_global_object_function() {
    let close = |result: &str| {
        format!(
            "var Object = function(){{ throw 'called' }}; (function(){{ var it={{[Symbol.iterator](){{ return {{next(){{ return {{value:1,done:false}} }}, return(){{ return {result} }}}} }}}}; try {{ var [a]=it; return a }} catch(e) {{ return e.name || e }} }})()"
        )
    };
    assert_eq!(eval(&close("{}")), "1");
    assert_eq!(eval(&close("function(){}")), "1");
    assert_eq!(eval(&close("1")), "TypeError");
}

#[test]
fn an_argument_after_a_destructuring_assignment_keeps_its_place() {
    for (arguments, expected) in [
        ("([a] = [1]), 5", "1,5"),
        ("([a, { x: b = 2 }] = [1, {}], b), 5, 6", "2,5,6"),
        ("({ x: [a] } = { x: [1] }, a), 5", "1,5"),
        ("([[a], ...b] = [[1], 2], b), ([a] = [7], a), 5", "2,7,5"),
        ("4, ...([a] = [1]), 5", "4,1,5"),
    ] {
        let source = format!(
            "(function () {{ var a, b; function f(...all) {{ return all.join() }}
                const plain = f({arguments}), made = new (function (...all) {{ this.x = f(...all) }})({arguments}).x;
                return plain === made && o.f({arguments}) === plain ? plain : 'they differ' }})()"
        );
        let source = format!("var o = {{ f(...all) {{ return all.join() }} }}; {source}");
        assert_eq!(eval(&source), expected, "{arguments}");
    }
}
