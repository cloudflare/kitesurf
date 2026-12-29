// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::num::NonZeroU32;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::DefaultHost;
use crate::atom::{Atom, AtomTable};
use crate::compiler::bytecode::ChunkArena;
use crate::compiler::{compile_script, verify_chunk};
use crate::error::{ErrorKind, JsError};
use crate::heap::Heap;
use crate::parser::parse_script;
use crate::realm::Realm;
use crate::value::{ChunkId, Value};

use super::small_collections::{self, capture_binding_probes, reset_capture_binding_probes};
use super::{Binding, BindingKind, ScopeFrame};

fn eval_ast(source: &str) -> Result<Value, JsError> {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let program = parse_script(source, &mut vm.atoms, false)?;
    let id = compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false)?;
    for index in 1..=vm.chunks.len() {
        let raw = NonZeroU32::new(index as u32).expect("nonzero chunk id");
        let body = vm
            .chunks
            .get(ChunkId::new(raw))
            .and_then(|chunk| chunk.as_resident())
            .expect("resident chunk");
        verify_chunk(body).expect("emitted chunk verifies");
    }
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let mut host = DefaultHost;
    vm.execute_chunk(id, this, &[], &mut host)
}

fn is_undefined(source: &str) -> bool {
    matches!(eval_ast(source), Ok(value) if value.is_undefined())
}

fn is_true(source: &str) -> bool {
    matches!(eval_ast(source), Ok(value) if value.as_bool() == Some(true))
}

fn throws_reference_error(source: &str) -> bool {
    matches!(eval_ast(source), Err(error) if error.kind == ErrorKind::ReferenceError)
}

fn with_wide_locals(body: &str) -> String {
    let locals: String = (0..300)
        .map(|index| format!("let v{index} = {index};"))
        .collect();
    format!("(() => {{ {locals} {body} }})()")
}

fn compile_ast(source: &str) -> Result<(ChunkArena, AtomTable, ChunkId), JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script(source, &mut atoms, false)?;
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    let id = compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)?;
    Ok((chunks, atoms, id))
}

fn decl_list(prefix: &str, n: usize) -> String {
    (0..n)
        .map(|index| format!("{prefix}{index}={index}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn ref_list(prefix: &str, n: usize) -> String {
    (0..n)
        .map(|index| format!("{prefix}{index}"))
        .collect::<Vec<_>>()
        .join(",")
}

fn upvvar_source(n: usize) -> String {
    format!(
        "function outer(){{var {};return function inner(){{return [{}];}};}} outer();",
        decl_list("v", n),
        ref_list("v", n)
    )
}

fn upvvar_chain_source(n: usize) -> String {
    format!(
        "function outer(){{var {};return function mid(){{return function inner(){{return [{}];}};}};}} outer();",
        decl_list("v", n),
        ref_list("v", n)
    )
}

fn upvvar_repeat_source(n: usize, repeats: usize) -> String {
    let tail = (0..repeats)
        .map(|_| format!("v{}", n - 1))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "function outer(){{var {};return function inner(){{return [{},{}];}};}} outer();",
        decl_list("v", n),
        ref_list("v", n),
        tail
    )
}

#[test]
fn capturing_many_vars_is_linear() {
    const N: usize = 512;
    let bound = 4 * N as u64;
    let source = upvvar_source(N);
    small_collections::reset_upvalue_cache_probes();
    compile_ast(&source).expect("compile");
    let probes = small_collections::upvalue_cache_probes();
    assert!(
        probes <= bound,
        "upvalue cache probes {probes} for {N} captures"
    );

    let chain = upvvar_chain_source(N);
    small_collections::reset_upvalue_cache_probes();
    compile_ast(&chain).expect("compile chain");
    let chain_probes = small_collections::upvalue_cache_probes();
    let chain_bound = 8 * N as u64;
    assert!(
        chain_probes <= chain_bound,
        "chain upvalue cache probes {chain_probes} for {N} captures"
    );

    let repeats = 64;
    let repeated = upvvar_repeat_source(N, repeats);
    small_collections::reset_upvalue_cache_probes();
    compile_ast(&repeated).expect("compile repeated");
    let repeated_probes = small_collections::upvalue_cache_probes();
    assert!(
        repeated_probes <= probes + 4 * repeats as u64,
        "repeated references raised probes from {probes} to {repeated_probes}"
    );
}

fn test_binding(atom: u32, id: u32) -> Binding {
    Binding {
        atom: Atom(atom),
        reg: 0,
        wide_slot: None,
        id,
        owner: 0,
        kind: BindingKind::Var,
        global: false,
        init_pos: 0,
        needs_tdz: false,
        captured: false,
    }
}

#[test]
fn marking_n_captures_is_linear() {
    const N: usize = 512;
    let source = upvvar_source(N);
    reset_capture_binding_probes();
    compile_ast(&source).expect("compile");
    let probes = capture_binding_probes();
    let bound = 4 * N as u64 + 64;
    assert!(
        probes <= bound,
        "capture binding probes {probes} for {N} captures"
    );

    let shadowing = "function outer(){ var a=1,b=2,c=3; \
        var first = function(){ return a + c; }; \
        var second = function(){ let a = 5; \
        return function(){ return a + b; }; }; \
        return first() + ',' + second()(); } outer() === '4,7'";
    reset_capture_binding_probes();
    compile_ast(shadowing).expect("compile shadowing");
    let shadow_probes = capture_binding_probes();
    assert!(
        shadow_probes <= 64,
        "shadowing capture probes {shadow_probes}"
    );
    assert!(is_true(shadowing));
}

#[test]
fn scope_frame_id_index_marks_only_matching_bindings() {
    let mut frame = ScopeFrame::new(0, 0);
    for index in 0..20u32 {
        frame.push_binding(test_binding(index + 1, 100 + index));
    }
    assert!(frame.mark_captured(103));
    assert!(frame.mark_captured(117));
    assert!(!frame.mark_captured(999));
    for (index, binding) in frame.owned_bindings().iter().enumerate() {
        let expected = index == 3 || index == 17;
        assert_eq!(binding.captured, expected, "binding {index}");
    }

    let mut small = ScopeFrame::new(0, 0);
    small.push_binding(test_binding(1, 7));
    small.push_binding(test_binding(2, 7));
    assert!(small.mark_captured(7));
    assert!(small.owned_bindings()[0].captured);
    assert!(!small.owned_bindings()[1].captured);
}

#[test]
fn uninitialized_let_initializes_to_undefined_at_declaration() {
    assert!(is_undefined("let x; x"));
    assert!(is_undefined("function f() { let x; return x; } f()"));
    assert!(is_undefined("function f() { { let x; return x; } } f()"));
    assert!(is_undefined(
        "function f() { { if (false) x; let x; return x; } } f()"
    ));
    assert!(is_undefined(
        "function f() { const g = () => x; let x; return g(); } f()"
    ));
    assert!(is_undefined("let g = () => x; let x; g()"));
    assert!(is_true(
        "function f() { let x, y; return x === undefined && y === undefined; } f()"
    ));
    assert!(is_true(
        "function f() { var out = []; \
         for (var i = 0; i < 2; i++) { let x; out.push(x === undefined); if (i === 0) x = 5; } \
         return out[0] && out[1]; } f()"
    ));
}

#[test]
fn uninitialized_let_keeps_tdz_before_declaration() {
    assert!(throws_reference_error("x; let x;"));
    assert!(throws_reference_error("{ x; let x; }"));
    assert!(throws_reference_error(
        "function f() { return x; } f(); let x;"
    ));
    assert!(throws_reference_error("function f() { x; let x; } f()"));
    assert!(throws_reference_error("function f() { { x; let x; } } f()"));
    assert!(throws_reference_error("function f() { let x = x; } f()"));
    assert!(throws_reference_error(
        "function f() { const g = () => x; g(); let x; } f()"
    ));
}

#[test]
fn annex_b_block_functions_hoist_and_update_outer_var() {
    assert!(is_true(
        "var init, after; (function() { init = f; { function f() { return 1; } } \
         after = typeof f; }()); init === undefined && after === 'function'"
    ));
    assert!(is_true(
        "var seen; (function() { { function f() { return 1; } } \
         if (true) function f() { return 2; } seen = f(); }()); seen === 2"
    ));
    assert!(is_true(
        "(function() { if (true) function f() { return 3; } return f(); }()) === 3"
    ));
    assert!(is_true(
        "(function() { if (false) function f() {} return typeof f; }()) === 'undefined'"
    ));
}

#[test]
fn annex_b_block_functions_respect_strict_early_errors_and_params() {
    assert!(throws_reference_error(
        "\"use strict\"; { function f() {} } f;"
    ));
    assert!(is_true(
        "(function() { let f = 1; { function f() {} } return f === 1; }())"
    ));
    assert!(is_true(
        "(function() { { function f() { return 1; } { function f() { return 2; } } \
         return f() === 1; } }())"
    ));
    assert!(is_true(
        "(function(f) { { function f() {} } return f === 7; }(7))"
    ));
    assert!(is_true(
        "(function() { try { throw 1; } catch ({ f }) { \
         if (true) function f() {} } return typeof f === 'undefined'; }())"
    ));
    assert!(is_true(
        "(function() { try { throw 1; } catch (f) { \
         if (true) function f() {} } return typeof f === 'function'; }())"
    ));
    assert!(is_true(
        "(function() { let f = 5; if (true) function f() {} return f === 5; }())"
    ));
    assert!(is_true(
        "(function() { var after; if (true) function f() { return 1; } \
         after = f(); var f = 2; return after === 1; }())"
    ));
}

#[test]
fn wide_scope_close_leaves_outer_captured_wide_locals_open() {
    assert!(is_true(&with_wide_locals(
        "let x = 0, get = null, keep, n = 0; \
         while (n < 2) { { let y = n; keep = () => y; } \
         if (get === null) get = () => x; n = n + 1; x = n * 10; } \
         return get() === 20 && keep() === 1;"
    )));
}

#[test]
fn wide_loop_bindings_stay_per_iteration_beside_captured_wide_locals() {
    assert!(is_true(&with_wide_locals(
        "const g = () => v299, fs = []; \
         for (let i = 0; i < 2; i = i + 1) fs.push(() => i); \
         for (const k of ['a', 'b']) fs.push(() => k); \
         return fs.map((f) => f()).join() + g() === '0,1,a,b299';"
    )));
}

#[test]
fn wide_named_function_expressions_reuse_their_name_temps() {
    let pushes: String = (0..64)
        .map(|index| format!("out.push(function f{index}() {{ return f{index}; }});"))
        .collect();
    assert!(is_true(&with_wide_locals(&format!(
        "const g = () => v299, out = []; {pushes} \
         return out.length === 64 && out.every((f) => f() === f) && g() === 299;"
    ))));
}

fn assert_eager_and_lazy(source: &str, expected: &str) {
    assert_eq!(crate::eval_fresh(source).expect("eager"), expected);
    let options = crate::realm::RealmOptions {
        lazy: crate::compiler::lazy_store::LazyPolicy {
            min_bytes: 0,
            force: true,
        },
        ..Default::default()
    };
    assert_eq!(
        crate::eval_fresh_with_options(source, options).expect("lazy"),
        expected
    );
}

#[test]
fn free_refs_dynamic_eval_with_and_private_keep_tdz() {
    let source = "(function() {
        let out = [];
        function run(src) {
            try { out.push(eval(src)); } catch (e) { out.push(e.name); }
        }
        run(\"function f() { return eval('x'); } let r = f(); let x = 1; r\");
        run(\"let f = () => eval('x'); let r = f(); let x = 2; r\");
        run(\"function f(a = eval('x')) { return a; } let r = f(); let x = 3; r\");
        run(\"function f() { return eval('x'); } let x = 4; f()\");
        run(\"function f(o) { with (o) { return x; } } let r = f({}); let x = 1; r\");
        run(\"function f(o) { with (o) { return x; } } let r = f({ x: 9 }); let x = 1; r\");
        run(\"function f(o) { with (o) { return x; } } let x = 5; f({})\");
        run(\"function f() { class K { #p = x; get() { return this.#p; } } return new K().get(); \
            } let r = f(); let x = 5; r\");
        run(\"function f() { class K { #p = x; get() { return this.#p; } } return new K().get(); \
            } let x = 5; f()\");
        return out.join(',');
    })()";
    assert_eager_and_lazy(
        source,
        "ReferenceError,ReferenceError,ReferenceError,4,ReferenceError,9,5,ReferenceError,5",
    );
}

#[test]
fn free_refs_arguments_in_arrow_vs_function_and_defaults() {
    let source = "(function() {
        let out = [];
        function run(src) {
            try { out.push(eval(src)); } catch (e) { out.push(e.name); }
        }
        run(\"(() => { const f = () => arguments; const r = f(); let arguments = 7; return r; \
            })()\");
        run(\"(() => { function f() { return arguments.length; } const r = f(1, 2); let arguments \
            = 7; return r + ':' + arguments; })()\");
        run(\"(() => { const f = (a = arguments) => a; const r = f(); let arguments = 7; return \
            r; })()\");
        run(\"(() => { function f(a = arguments.length) { return a; } const r = f(); let \
            arguments = 7; return r + ':' + arguments; })()\");
        return out.join(',');
    })()";
    assert_eager_and_lazy(source, "ReferenceError,2:7,ReferenceError,0:7");
}

#[test]
fn free_refs_this_new_target_and_super_in_arrows() {
    let body = "(function() {
        class Base { tag() { return 'B:' + this.v; } }
        class Sub extends Base {
            constructor(v) {
                super();
                this.v = v;
                this.getThis = () => this.v;
                this.getNT = () => new.target === Sub;
                this.getSuper = () => super.tag();
            }
        }
        const s = new Sub(42);
        return [s.getThis(), s.getNT(), s.getSuper()].join(',');
    })()";
    assert_eager_and_lazy(body, "42,true,B:42");
    assert_eager_and_lazy(&format!("eval(`{body}`)"), "42,true,B:42");
}

#[test]
fn free_refs_param_defaults_hoisted_fns_and_block_shadowing() {
    let source = "(function() {
        let out = [];
        function run(src) {
            try { out.push(eval(src)); } catch (e) { out.push(e.name); }
        }
        run(\"function f(a = x) { var x = 2; return a; } let r = f(); let x = 1; r\");
        run(\"function f(a = x) { var x = 2; return a; } let x = 10; f()\");
        run(\"let [a = (() => b)(), b = 1] = []; a\");
        run(\"let [a = () => b, b = 1] = []; a()\");
        run(\"f(); let x = 1; function f() { return g(); } function g() { return x; }\");
        run(\"let x = 11; function f() { return g(); } function g() { return x; } f()\");
        run(\"function outer() { let a = 1, b = 2; return (function f() { { let a = 3; var t = a \
            + b; } return t + a; })(); } outer()\");
        run(\"let x = 1; function f() { { let x = 2; var t = x; } return t + x; } f()\");
        run(\"function f() { { let x = 2; x; } return x; } let r = f(); let x = 1; r\");
        run(\"let C = 9; function f(a = class C { static v() { return 1; } }) { return a.v() + C; \
            } f()\");
        return out.join(',');
    })()";
    assert_eager_and_lazy(
        source,
        "ReferenceError,10,ReferenceError,1,ReferenceError,11,6,3,ReferenceError,10",
    );
}

#[test]
fn annex_b_for_head_initializer_reads_later_let_as_tdz() {
    assert!(throws_reference_error(
        "function f(o) { for (var x = y in o) {} let y = 1; return x; } f({});"
    ));
    assert!(throws_reference_error(
        "function leave(v) { let a = 1; let b = v; return 0; } \
         function read(o) { for (var x = y in o) {} let y = 1; return x; } \
         function invoke(f, v) { return f(v); } \
         var fn = leave, arg = { secret: 42 }, got; \
         for (var i = 0; i < 2; i++) { got = invoke(fn, arg); fn = read; arg = {}; } \
         got;"
    ));
}

#[test]
fn annex_b_for_head_initializer_does_not_leak_empty() {
    assert!(throws_reference_error(
        "function poison() { let a = 1; if (1e9 === 0) { t; } return; let t = 2; } \
         function leak(o) { for (var x = y in o) {} let y = 1; return x; } \
         function invoke(f, v) { return f(v); } \
         var fn = poison, got; \
         for (var i = 0; i < 2; i++) { got = invoke(fn, {}); fn = leak; } \
         got;"
    ));
}

#[test]
fn annex_b_for_head_initializer_counts_arguments_and_rest() {
    assert_eq!(
        crate::eval_fresh(
            "function f() { for (var x = arguments in {}) {} return x.length; } f(1, 2)"
        )
        .expect("arguments"),
        "2"
    );
    assert_eq!(
        crate::eval_fresh(
            "function g(...r) { for (var x = r in {}) {} \
             return x[0] + ',' + x[1] + ',' + r.length; } g(1, 2)"
        )
        .expect("rest"),
        "1,2,2"
    );
}

#[test]
fn annex_b_for_head_initializer_closure_captures_later_bindings() {
    assert_eq!(
        crate::eval_fresh(
            "function f(p) { \
             for (var x = function () { return [q, c, p].join(','); } in {}) {} \
             let q = 1; const c = 2; return x(); } f(3)"
        )
        .expect("closure"),
        "1,2,3"
    );
    assert!(throws_reference_error(
        "function f() { for (var x = (() => q)() in {}) {} let q = 1; } f();"
    ));
}

#[test]
fn annex_b_for_head_initializer_reads_before_the_loop_object() {
    assert_eq!(
        crate::eval_fresh(
            "function f(o) { for (var x = a in (a = 1, o)) {} var a; return x; } \
             String(f({}))"
        )
        .expect("initializer order"),
        "undefined"
    );
}
