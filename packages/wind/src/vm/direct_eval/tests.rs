// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use std::cell::RefCell;
use alloc::{format, vec};
use alloc::boxed::Box;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::ErrorKind;
use crate::eval_fresh;
use crate::host::CodeStore as SwapStore;
use crate::DefaultHost;

#[test]
fn global_object_properties_resolve_as_identifiers() {
    assert_eq!(
        eval_fresh("this.foo = 42; foo").expect("this property"),
        "42"
    );
    assert_eq!(
        eval_fresh("globalThis.bar = 7; bar").expect("globalThis property"),
        "7"
    );
    assert_eq!(
        eval_fresh("this.p = 1; this.p = 2; p").expect("updated property"),
        "2"
    );
    assert_eq!(
        eval_fresh("Object.defineProperty(globalThis, 'g', { get() { return 7; } }); g")
            .expect("global getter"),
        "7"
    );
    assert_eq!(
        eval_fresh(
            "Object.defineProperty(globalThis, 'g', { get() { return 7 }, set() {} }); \
             g = 1; globalThis.g = 2; [g, globalThis.g].join()"
        )
        .expect("write to a global setter"),
        "7,7"
    );
}

#[test]
fn missing_globals_and_tdz_still_throw() {
    let missing = eval_fresh("bar").expect_err("undeclared global");
    assert_eq!(missing.kind, ErrorKind::ReferenceError);
    assert!(missing.message.contains("bar is not defined"));
    assert_eq!(
        eval_fresh("typeof bar").expect("typeof undeclared"),
        "undefined"
    );
    let tdz = eval_fresh("x; let x = 1;").expect_err("global tdz");
    assert_eq!(tdz.kind, ErrorKind::ReferenceError);
    assert!(tdz.message.contains("before initialization"));
}

#[test]
fn global_declarations_and_deletion_stay_in_sync() {
    assert_eq!(eval_fresh("var v = 3; this.v").expect("var property"), "3");
    assert_eq!(
        eval_fresh("var v = 3; [delete this.v, v].join()").expect("var delete"),
        "false,3"
    );
    assert_eq!(eval_fresh("q = 5; this.q").expect("sloppy property"), "5");
    assert_eq!(
        eval_fresh("this.q = 5; delete globalThis.q; typeof q").expect("delete property"),
        "undefined"
    );
    let deleted = eval_fresh("this.q = 5; delete globalThis.q; q").expect_err("deleted global");
    assert_eq!(deleted.kind, ErrorKind::ReferenceError);
    assert_eq!(
        eval_fresh("let shadow = 4; [shadow, this.hasOwnProperty('shadow')].join()")
            .expect("lexical shadow"),
        "4,false"
    );
    assert_eq!(
        eval_fresh("with ({}) { w = 8; } w").expect("with sloppy global"),
        "8"
    );
}

#[test]
fn eval_preserves_placeholders_and_lone_surrogates() {
    let high = "\u{10F800}";
    let placeholder = "\u{10F000}";
    assert_eq!(
        eval_fresh(&format!(
            "'{high}'.length + ':' + ('{high}' === String.fromCodePoint(0x10F800))"
        ))
        .expect("string literal"),
        "2:true"
    );
    assert_eq!(
        eval_fresh(&format!("/{high}/.source === '{high}'")).expect("regexp literal"),
        "true"
    );
    assert_eq!(
        eval_fresh(&format!(
            "'{placeholder}' === String.fromCodePoint(0x10F000)"
        ))
        .expect("placeholder string"),
        "true"
    );
    assert_eq!(
        eval_fresh(&format!("/{placeholder}/.source === '{placeholder}'"))
            .expect("placeholder regexp"),
        "true"
    );
    assert_eq!(
        eval_fresh(
            r#"var c=String.fromCodePoint(0x10F800); [eval("'"+c+"'")===c, eval("/"+c+"/").source===c].join("|")"#
        )
        .expect("eval placeholder text"),
        "true|true"
    );
    assert_eq!(
        eval_fresh(
            r#"var s=String.fromCharCode(0xD800); [eval("'"+s+"'").charCodeAt(0), eval("'"+s+"'")===s, eval("`"+s+"`")===s, eval("((x)=>x.raw[0])`"+s+"`")===s].join("|")"#
        )
        .expect("eval lone surrogate"),
        "55296|true|true|true"
    );
}

#[test]
fn global_declaration_restrictions() {
    let restricted = eval_fresh("let undefined;").expect_err("restricted lexical");
    assert_eq!(restricted.kind, ErrorKind::SyntaxError);
    let sealed = eval_fresh("Object.preventExtensions(this); eval('var nope;');")
        .expect_err("non-extensible global var");
    assert_eq!(sealed.kind, ErrorKind::TypeError);
    assert_eq!(
        eval_fresh(
            "eval('var ev = 1;'); \
             [ev, Object.getOwnPropertyDescriptor(this, 'ev').configurable].join()"
        )
        .expect("eval var configurable"),
        "1,true"
    );
}

fn lazy_engine() -> crate::Engine {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    engine
}

#[test]
fn lazy_indirect_eval_keeps_early_errors_and_compiles_on_first_call() {
    let pad = "/* pad */ ".repeat(600);
    let mut engine = lazy_engine();
    let bad = format!("(0, eval)('function bad() {{ let a; let a; {pad} }}')");
    let error = engine.eval_script(&bad).expect_err("early error");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
    assert!(
        error.message.contains("already been declared"),
        "{}",
        error.message
    );
    assert_eq!(engine.realm().vm.lazy_mem_stats().live_entries, 0);

    let good = format!("(0, eval)('function good() {{ {pad} return 41 }}')");
    engine.eval_script(&good).expect("indirect eval");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created > 0, "created {created}");
    assert_eq!(compiled, 0, "compiled before the first call");
    assert_eq!(engine.eval_script("good() + 1").expect("call"), "42");
    let (_, compiled_after, _) = engine.realm().vm.lazy_run_stats();
    assert!(compiled_after > 0);
    assert_eq!(
        engine
            .eval_script("good.toString().startsWith('function good()')")
            .expect("source"),
        "true"
    );
}

#[test]
fn small_eval_stays_eager_and_large_scripts_without_functions_are_dropped() {
    let mut engine = lazy_engine();
    for _ in 0..50 {
        engine
            .eval_script("(0, eval)('var small = 1; small')")
            .expect("small eval");
    }
    let (created, _, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!(created, 0);
    assert_eq!(engine.realm().vm.lazy_mem_stats().script_bytes, 0);

    let pad = "/* pad */ ".repeat(600);
    let source = format!("(0, eval)('var large = 1; {pad}')");
    engine.eval_script(&source).expect("large eval");
    let stats = engine.realm().vm.lazy_mem_stats();
    assert_eq!(stats.live_entries, 0);
    assert_eq!(stats.script_bytes, 0);
}

#[test]
fn lazy_new_function_compiles_on_first_call_and_keeps_metadata() {
    let pad = "/* pad */ ".repeat(600);
    let body = format!("{pad} return 41");
    let mut engine = lazy_engine();
    let source = format!("var f = new Function('a', '{body}'); [f.name, f.length].join('|')");
    assert_eq!(
        engine.eval_script(&source).expect("new Function"),
        "anonymous|1"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created > 0, "created {created}");
    assert_eq!(compiled, 0, "compiled before the first call");
    assert_eq!(engine.eval_script("f() + 1").expect("call"), "42");
    let expected = format!("function anonymous(a\n) {{\n{body}\n}}");
    assert_eq!(
        engine.eval_script("f.toString()").expect("toString"),
        expected
    );
    let bad = format!("try {{ new Function('a', '{pad} let a; let a;') }} catch (e) {{ e.name }}");
    assert_eq!(
        engine.eval_script(&bad).expect("early error"),
        "SyntaxError"
    );
}

#[test]
fn lazy_new_function_with_many_inner_functions_defers_them_until_the_call() {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(512);
    let mut body = String::new();
    for i in 0..200 {
        body.push_str(&format!("function f{i}(x) {{ return x + {i}; }}\n"));
    }
    engine
        .eval_script(&format!("var body = {body:?}; var made;"))
        .expect("setup");
    let before = engine.realm().vm.chunks.used_len();
    engine
        .eval_script("made = new Function(body + 'return f7;')")
        .expect("compile");
    let compiled = engine.realm().vm.chunks.used_len();
    let added = compiled - before;
    assert!(added >= 1, "added {added}");
    assert!(added < 50, "added {added}");
    assert_eq!(engine.eval_script("made()(1)").expect("call"), "8");
    let ran = engine.realm().vm.chunks.used_len() - before;
    assert!(ran >= 201, "ran {ran}");
    assert!(ran < 300, "ran {ran}");
}

#[test]
fn large_direct_eval_defers_functions_and_small_stays_eager() {
    let small = "var x = 5; eval('function inner() { return x } inner()')";
    let mut engine = lazy_engine();
    assert_eq!(engine.eval_script(small).expect("small direct eval"), "5");
    let (created, _, _) = engine.realm().vm.lazy_run_stats();
    assert!(cfg!(feature = "preparse_all") || created == 0);

    let pad = "/* pad */ ".repeat(600);
    let source = format!(
        "var x = 5; eval('function used() {{ {pad} return x }} \
         function unused() {{ {pad} return x + 1 }} used()')"
    );
    let mut engine = lazy_engine();
    assert_eq!(engine.eval_script(&source).expect("forced eval"), "5");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 1));

    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    let pad = "/* pad */ ".repeat(800);
    let source = format!(
        "var x = 5; eval('function used() {{ {pad} return x }} \
         function unused() {{ {pad} return x + 1 }} used()')"
    );
    assert_eq!(engine.eval_script(&source).expect("small eval"), "5");
    let (created, _, _) = engine.realm().vm.lazy_run_stats();
    assert!(cfg!(feature = "preparse_all") || created == 0);

    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    let pad = "/* pad */ ".repeat(7000);
    let source = format!(
        "var x = 5; eval('function used() {{ {pad} return x }} \
         function unused() {{ {pad} return x + 1 }} used()')"
    );
    assert_eq!(engine.eval_script(&source).expect("large eval"), "5");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 1));
}

#[test]
fn lazy_direct_eval_reads_and_writes_caller_closures_tdz_and_later_decls() {
    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "function outer(p) {{\n\
         let a = 10; const b = 20; var c = 30;\n\
         let f = eval('function readWrite(d) {{ {pad} a += d; c += d; \
         return a + b + c + p + laterVar + laterLet; }} \
         function unused() {{ {pad} return a; }} readWrite');\n\
         let tdzErr = '';\n\
         try {{ f(1); }} catch (e) {{ tdzErr = e.name; }}\n\
         var laterVar = 4; let laterLet = 5;\n\
         let r1 = f(1); let r2 = f(2);\n\
         return [tdzErr, r1, r2, a, c].join('|');\n\
         }}\n\
         outer(100)"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("caller closures"),
        "ReferenceError|173|177|14|34"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 1));

    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "let outer = 'outer';\n\
         function make() {{\n\
         let outer = 'caller';\n\
         return eval('function read() {{ {pad} return outer; }} \
         function unused() {{ {pad} return outer; }} read');\n\
         }}\n\
         let fn1 = make();\n\
         [outer, fn1()].join('|')"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("recorded scope"),
        "outer|caller"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 1));
}

#[test]
fn lazy_direct_eval_sloppy_vars_second_eval_and_delete() {
    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "function sloppyCaller() {{\n\
         eval('var ev = 7; function ef() {{ {pad} return ev + added; }} \
         function unused() {{ {pad} return ev; }}');\n\
         eval('var added = 3;');\n\
         let before = ef();\n\
         ev = 10;\n\
         let afterWrite = ef();\n\
         let delOk = delete ev;\n\
         let afterDel = '';\n\
         try {{ ef(); }} catch (e) {{ afterDel = e.name; }}\n\
         return [before, afterWrite, delOk, afterDel].join('|');\n\
         }}\n\
         sloppyCaller()"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("sloppy vars"),
        "10|13|true|ReferenceError"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 1));
}

#[test]
fn lazy_direct_eval_strict_scoping_and_const_assignment() {
    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "function strictCaller() {{\n\
         \"use strict\";\n\
         const k = 1;\n\
         let f = eval('var sv = 41; function sf() {{ {pad} return sv + k; }} \
         function badConst() {{ {pad} k = 2; }} \
         function unused() {{ {pad} return sv; }} [sf, badConst]');\n\
         let leaked = typeof sv;\n\
         let err = '';\n\
         try {{ f[1](); }} catch (e) {{ err = e.name; }}\n\
         return [f[0](), leaked, err].join('|');\n\
         }}\n\
         strictCaller()"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("strict eval"),
        "42|undefined|TypeError"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (3, 2));
}

#[test]
fn lazy_direct_eval_arrows_capture_this_arguments_new_target_and_super() {
    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "class Base {{\n\
         constructor(v) {{ this.v = v; }}\n\
         m() {{ return this.v * 2; }}\n\
         }}\n\
         class Sub extends Base {{\n\
         constructor(x) {{\n\
         let arr = eval('const init = () => {{ {pad} super(x + 1); \
         return [new.target.name, arguments[0], this.v, super.m()].join(\",\"); }}; \
         const unused = () => {{ {pad} return this; }}; init');\n\
         const r = arr();\n\
         this.res = r;\n\
         }}\n\
         }}\n\
         new Sub(20).res"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("arrows capture"),
        "Sub,20,21,42"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created >= 2, "created {created}");
    assert_eq!(created - compiled, 1);
}

#[test]
fn lazy_direct_eval_class_private_names_and_nested_direct_eval() {
    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "class Secret {{\n\
         #x = 41;\n\
         #bump() {{ return this.#x + 1; }}\n\
         run() {{\n\
         let pair = eval('function readPriv() {{ {pad} return this.#bump(); }} \
         function plain(n) {{ {pad} return n + 10; }} \
         function unused() {{ {pad} return 0; }} \
         [readPriv.call(this), plain(5)]');\n\
         return pair.join('|');\n\
         }}\n\
         }}\n\
         new Secret().run()"
    );
    let mut engine = lazy_engine();
    assert_eq!(engine.eval_script(&script).expect("private names"), "42|15");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created >= 2, "created {created}");
    assert!(compiled < created, "compiled {compiled} created {created}");

    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "function nestCaller() {{\n\
         let secret = 39;\n\
         let pair = eval('function hasNested(k) {{ {pad} \
         return eval(\"secret + k\"); }} \
         function lazySibling(k) {{ {pad} return secret + k; }} \
         function unused() {{ {pad} return 0; }} \
         [hasNested(3), lazySibling(1)]');\n\
         return pair.join('|');\n\
         }}\n\
         nestCaller()"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("nested direct eval"),
        "42|40"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 1));
}

#[test]
fn lazy_direct_eval_with_around_eval() {
    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "function withCaller() {{\n\
         let x = 1; let y = 10; let obj = {{ x: 2 }}; let fn1;\n\
         with (obj) {{\n\
         fn1 = eval('function read() {{ {pad} return x + y; }} \
         function unused() {{ {pad} return x; }} read');\n\
         }}\n\
         let r1 = fn1();\n\
         obj.x = 5;\n\
         let r2 = fn1();\n\
         delete obj.x;\n\
         let r3 = fn1();\n\
         return [r1, r2, r3].join('|');\n\
         }}\n\
         withCaller()"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("with around eval"),
        "12|15|11"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 1));
}

#[test]
fn lazy_direct_eval_early_errors_stacks_to_string_and_gc_before_call() {
    let pad = "/* pad */ ".repeat(600);
    let script = format!(
        "let ran = false; let res = ''; \
         try {{ (function() {{ eval('ran = true; \
         function bad() {{ {pad} let a; let a; }}'); }})(); }} \
         catch (e) {{ res = [e.name, ran].join('|'); }} res"
    );
    let mut engine = lazy_engine();
    assert_eq!(
        engine.eval_script(&script).expect("early error"),
        "SyntaxError|false"
    );
    assert_eq!(engine.realm().vm.lazy_mem_stats().live_entries, 0);

    let pad = "/* pad */ ".repeat(600);
    let text = format!("function boom() {{\n{pad}\n  throw new Error('kaboom');\n}}\nboom");
    let run = format!(
        "var fn1 = (function() {{ return eval({text:?}); }})(); \
         var before = fn1.toString(); var st = ''; \
         try {{ fn1(); }} catch (e) {{ st = e.stack; }} \
         [before, st, fn1.toString()].join('\\n---\\n')"
    );
    let mut eager = crate::Engine::new().expect("eager");
    eager.realm_mut().vm.lazy_enabled = false;
    let mut lazy = lazy_engine();
    let eager_out = eager.eval_script(&run).expect("eager stack");
    let lazy_out = lazy.eval_script(&run).expect("lazy stack");
    assert_eq!(lazy_out, eager_out);
    assert!(lazy_out.contains(":3:9"), "{lazy_out}");

    let pad = "/* pad */ ".repeat(600);
    let text = format!(
        "function read() {{ {pad} return x + 2; }} \
         function unused() {{ {pad} return x; }} read"
    );
    let setup = format!(
        "var kept; (function() {{ let x = 40; let src = {text:?}; \
         kept = eval(src); src = ''; }})(); 0"
    );
    let mut engine = lazy_engine();
    engine.eval_script(&setup).expect("setup");
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!((created, compiled), (2, 0));
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    assert_eq!(
        engine
            .eval_script("kept.toString().startsWith('function read()')")
            .expect("toString"),
        "true"
    );
    assert_eq!(engine.eval_script("kept()").expect("call"), "42");
    let (_, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!(compiled, 1);
    engine.eval_script("kept = null; 0").expect("drop");
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    engine.realm_mut().vm.collect_garbage(&mut DefaultHost);
    let stats = engine.realm().vm.lazy_mem_stats();
    assert_eq!(stats.live_entries, 0);
    assert_eq!(stats.script_bytes, 0);
}

#[test]
fn lazy_direct_eval_survives_chunk_eviction_and_restore() {
    let pad = "/* pad */ ".repeat(600);
    let text = format!("function read() {{ {pad} return x + 2; }} read");
    let setup = format!("function make(x) {{ return eval({text:?}); }} var fn1 = make(40); 0");
    let mut engine = lazy_engine();
    engine.eval_script(&setup).expect("setup");
    let (make_chunk, fn1_chunk) = {
        let vm = &mut engine.realm_mut().vm;
        let make_atom = vm.intern("make");
        let make = vm
            .global_binding(make_atom)
            .expect("make")
            .value
            .as_object();
        let fn1_atom = vm.intern("fn1");
        let fn1 = vm.global_binding(fn1_atom).expect("fn1").value.as_object();
        let make_chunk = crate::vm::upvalue::closure_chunk(vm.heap.header(make.expect("make")))
            .expect("make chunk");
        let fn1_chunk = crate::vm::upvalue::closure_chunk(vm.heap.header(fn1.expect("fn1")))
            .expect("fn1 chunk");
        (make_chunk, fn1_chunk)
    };
    let store = MemStore::default();
    {
        let vm = &mut engine.realm_mut().vm;
        let evicted = crate::compiler::evict_chunk(&mut vm.chunks, &vm.frames, make_chunk, &store)
            .expect("evict caller");
        assert!(evicted);
        let evicted = crate::compiler::evict_chunk(&mut vm.chunks, &vm.frames, fn1_chunk, &store)
            .expect("evict stub");
        assert!(!evicted);
    }
    assert_eq!(engine.eval_script("fn1()").expect("call"), "42");
    {
        let vm = &mut engine.realm_mut().vm;
        let evicted = crate::compiler::evict_chunk(&mut vm.chunks, &vm.frames, fn1_chunk, &store)
            .expect("evict compiled");
        assert!(evicted);
        crate::compiler::restore_chunk(&mut vm.chunks, fn1_chunk, &store).expect("restore");
    }
    assert_eq!(engine.eval_script("fn1()").expect("again"), "42");
}

#[derive(Default)]
struct MemStore {
    entries: RefCell<Vec<Option<Vec<u8>>>>,
}

impl SwapStore for MemStore {
    fn min_bytes(&self) -> usize {
        1
    }

    fn put(&self, bytes: &[u8]) -> Option<u32> {
        let mut entries = self.entries.borrow_mut();
        entries.push(Some(bytes.to_vec()));
        Some(entries.len() as u32)
    }

    fn read(&self, key: u32, offset: usize, len: usize, out: &mut Vec<u8>) -> bool {
        let entries = self.entries.borrow();
        let Some(Some(bytes)) = entries.get((key as usize).saturating_sub(1)) else {
            return false;
        };
        if offset + len > bytes.len() {
            return false;
        }
        out.clear();
        out.extend_from_slice(&bytes[offset..offset + len]);
        true
    }

    fn release(&self, _key: u32, _len: usize) {}
}

#[test]
fn lazy_indirect_eval_preparses_captures_and_keeps_values() {
    let pad = "/* pad */ ".repeat(600);
    let text = format!(
        "function make() {{\n\
         let local = 40;\n\
         function read() {{ {pad} return local + 2; }}\n\
         return read;\n\
         }}\n\
         var read = make();\n\
         function addTwo(x) {{ {pad} return x + 2; }}\n\
         function never() {{ {pad} return 99; }}\n\
         [read(), addTwo(5)].join(',')"
    );
    let mut engine = lazy_engine();
    let script = format!("(0, eval)({text:?})");
    assert_eq!(engine.eval_script(&script).expect("indirect eval"), "42,7");
}

#[test]
fn lazy_indirect_eval_reports_syntax_error_in_uncalled_function() {
    let pad = "/* pad */ ".repeat(600);
    let text = format!("function bad() {{ {pad} let a; let a; }}");
    let mut engine = lazy_engine();
    let error = engine
        .eval_script(&format!("(0, eval)({text:?})"))
        .expect_err("early error in uncalled function");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
}

#[test]
fn direct_eval_reads_caller_local_from_nested_function() {
    let pad = "/* pad */ ".repeat(600);
    let text = format!(
        "function read() {{ {pad} return local + 2; }}\n\
         function addTwo(x) {{ {pad} return x + 2; }}\n\
         function never() {{ {pad} return 99; }}\n\
         [read(), addTwo(5)].join(',')"
    );
    let mut engine = lazy_engine();
    let script = format!(
        "var src = {text:?};\n\
         (function() {{ let local = 40; return eval(src); }})()"
    );
    assert_eq!(engine.eval_script(&script).expect("direct eval"), "42,7");
}

#[test]
fn lazy_indirect_eval_rejects_strict_duplicate_parameters() {
    let pad = "/* pad */ ".repeat(600);
    let text = format!("function dup(a, a) {{ \"use strict\"; {pad} return a; }}");
    let mut engine = lazy_engine();
    let error = engine
        .eval_script(&format!("(0, eval)({text:?})"))
        .expect_err("strict duplicate parameter");
    assert_eq!(error.kind, ErrorKind::SyntaxError);
}

#[test]
fn lazy_indirect_eval_source_is_preparsed() {
    let pad = "/* pad */ ".repeat(600);
    let text = format!("let captured = 1; function read() {{ {pad} return captured; }}");
    let mut atoms = crate::atom::AtomTable::new();
    let rules = crate::parser::EvalRules {
        proposals: true,
        preparse_min_bytes: 1,
        ..Default::default()
    };
    let program = crate::parser::parse_direct_eval(&text, &mut atoms, false, rules)
        .expect("preparsed eval source");
    let read = &program.arena.functions[0];
    assert!(read.lazy.has(crate::parser::ast::LazyBits::PREPARSED));
    assert!(read.lazy.has(crate::parser::ast::LazyBits::NO_REFS));
    assert!(matches!(
        read.body(&program.arena),
        crate::parser::ast::FunctionBody::Preparsed {
            free_refs,
            no_refs: true,
        } if free_refs.is_empty()
    ));
    let names: Vec<&str> = program
        .arena
        .names(read.free_refs)
        .iter()
        .filter_map(|&atom| atoms.resolve(atom))
        .collect();
    assert!(names.is_empty());
}

#[test]
fn top_level_with_direct_eval_vars_and_functions_search_with_scope() {
    let pad = "/* pad */ ".repeat(600);
    let shadowed = format!(
        "var obj = {{ x: 2, y: 20 }};\n\
         var f1;\n\
         with (obj) {{\n\
         f1 = eval('var x = 1; function y() {{ {pad} return 99; }} \
         function read() {{ {pad} \
         return [x, typeof y, obj.x].join(\",\"); }} read');\n\
         }}\n\
         obj.x = 5;\n\
         [f1(), typeof x, typeof y, y()].join('|')"
    );
    let unshadowed = format!(
        "var obj2 = {{ other: 1 }};\n\
         var f2;\n\
         with (obj2) {{\n\
         f2 = eval('var z = 7; function readZ() {{ {pad} return z; }} readZ');\n\
         }}\n\
         [f2(), z, 'z' in obj2].join('|')"
    );
    for lazy in [false, true] {
        let mut engine = if lazy {
            lazy_engine()
        } else {
            let mut engine = crate::Engine::new().expect("engine");
            engine.realm_mut().vm.lazy_enabled = false;
            engine
        };
        assert_eq!(
            engine.eval_script(&shadowed).expect("shadowed with eval"),
            "5,number,5|undefined|function|99"
        );
        assert_eq!(
            engine
                .eval_script(&unshadowed)
                .expect("unshadowed with eval"),
            "7|7|false"
        );
    }
}

#[test]
fn small_eval_tdz_scope_and_dynamic_function_paths() {
    let cases: &[(&str, &str)] = &[
        (
            r#"eval("(function() { function f() { return x; } try { f(); return 'no'; } catch (e) { return e.name; } let x = 1; })()")"#,
            "ReferenceError",
        ),
        (
            r#"eval("(function() { var a = 1; function f(x) { return x + a; } return f(2); })()")"#,
            "3",
        ),
        (r#"eval("((a = 1, b = a + 2) => a * 10 + b)()")"#, "13"),
        (
            r#"eval("(({ a, b: [c] = [1] }) => `${a}-${c}`)({ a: 5 })")"#,
            "5-1",
        ),
        (r#"eval("((a = 1) => { var a = 2; return a; })()")"#, "2"),
        (
            r#"eval("((a = 1) => { let b = a + 3; return b; })()")"#,
            "4",
        ),
        (r#"eval("(function(a, a) { return a; })(1, 2)")"#, "2"),
        (r#"eval("((x) /* ok */ => x + 1)(4)")"#, "5"),
        (r#"eval("((a) /* caf\u{00e9} */ => a + 1)(4)")"#, "5"),
        (
            r#"eval("new Function('a', 'return \"\\u00e9\" + a')('!')")"#,
            "\u{00e9}!",
        ),
        (
            r#"eval("var s = 'return a + b + ' + 10; new Function('a', 'b', s)(1, 2)")"#,
            "13",
        ),
        (
            r#"eval("(() => { try { eval('((a)) => a'); return 'ok'; } catch (e) { return e.name; } })()")"#,
            "SyntaxError",
        ),
        (
            r#"eval("(() => { try { eval('(a) /*\\n*/ => a'); return 'ok'; } catch (e) { return e.name; } })()")"#,
            "SyntaxError",
        ),
    ];
    for &(source, expected) in cases {
        let got = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(got, expected, "{source}");
    }
}

fn probe_receiver_and_argc(
    _vm: &mut crate::vm::Vm,
    _host: &mut dyn crate::host::HostHooks<crate::vm::Vm>,
    this: crate::value::Value,
    args: &[crate::value::Value],
) -> Result<crate::value::Value, crate::error::JsError> {
    let recv = this.as_i32().unwrap_or(-1);
    Ok(crate::value::Value::from_i32(
        recv * 100 + args.len() as i32,
    ))
}

#[test]
fn direct_eval_spread_boundary_windows_do_not_overflow_u8() {
    use crate::compiler::bytecode::{
        ChunkBody, ExtOp, Opcode, SCOPE_FROM_CLOSURE, VerifiedChunkBody, encode_abx,
    };
    use crate::value::Value;
    use crate::vm::encode_ext;

    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;

    let arg0_254 = u16::from(254u8) | (u16::from(SCOPE_FROM_CLOSURE) << 8);
    let [eval_254_hdr, eval_254_payload] = encode_ext(ExtOp::CallDirectEval, arg0_254, 2u32 << 8);

    let probe_atom = vm.intern("probe");
    let root_base = vm.enter_roots();
    let probe = vm.register_native(probe_atom, probe_receiver_and_argc);
    vm.root_temp(probe);
    let non_eval_body = ChunkBody {
        max_regs: 256,
        consts: vec![probe, Value::from_i32(42), Value::from_i32(77)],
        code: Box::from([
            encode_abx(Opcode::LoadConst, 0, 2),
            encode_abx(Opcode::LoadConst, 254, 0),
            encode_abx(Opcode::LoadConst, 255, 1),
            eval_254_hdr,
            eval_254_payload,
            encode_abx(Opcode::Return, 254, 0),
        ]),
        ..ChunkBody::default()
    };
    let verified =
        VerifiedChunkBody::verify(non_eval_body).expect("a=254 b0=0 spread chunk must verify");
    let chunk = vm.register_chunk(verified);
    vm.exit_roots(root_base);
    let got = vm
        .execute_chunk(chunk, Value::UNDEFINED, &[], &mut DefaultHost)
        .expect("non-intrinsic boundary spread call");
    assert_eq!(got, Value::from_i32(4200));

    let eval_atom = vm.intern("eval");
    let root_base = vm.enter_roots();
    let eval_fn = vm.register_native(eval_atom, probe_receiver_and_argc);
    vm.root_temp(eval_fn);
    let canary = Value::from_string(vm.heap.strings.intern_str("1 + 2"));
    vm.root_temp(canary);
    let intrinsic_body = ChunkBody {
        max_regs: 256,
        consts: vec![eval_fn, canary],
        code: Box::from([
            encode_abx(Opcode::LoadConst, 0, 1),
            encode_abx(Opcode::LoadConst, 254, 0),
            eval_254_hdr,
            eval_254_payload,
            encode_abx(Opcode::Return, 254, 0),
        ]),
        ..ChunkBody::default()
    };
    let verified =
        VerifiedChunkBody::verify(intrinsic_body).expect("a=254 b0=0 eval chunk must verify");
    let chunk = vm.register_chunk(verified);
    vm.exit_roots(root_base);
    let got = vm
        .execute_chunk(chunk, Value::UNDEFINED, &[], &mut DefaultHost)
        .expect("intrinsic boundary spread eval");
    assert_eq!(got, Value::UNDEFINED);

    let root_base = vm.enter_roots();
    let probe2 = vm.register_native(probe_atom, probe_receiver_and_argc);
    vm.root_temp(probe2);
    let spread_str = Value::from_string(vm.heap.strings.intern_str("xy"));
    vm.root_temp(spread_str);
    let arg0_253 = u16::from(253u8) | (u16::from(SCOPE_FROM_CLOSURE) << 8);
    let [eval_253_hdr, eval_253_payload] =
        encode_ext(ExtOp::CallDirectEval, arg0_253, 1u32 | (2u32 << 8));
    let tight_body = ChunkBody {
        max_regs: 256,
        consts: vec![probe2, Value::from_i32(5), spread_str],
        code: Box::from([
            encode_abx(Opcode::LoadConst, 253, 0),
            encode_abx(Opcode::LoadConst, 254, 1),
            encode_abx(Opcode::LoadConst, 255, 2),
            eval_253_hdr,
            eval_253_payload,
            encode_abx(Opcode::Return, 253, 0),
        ]),
        ..ChunkBody::default()
    };
    let verified =
        VerifiedChunkBody::verify(tight_body).expect("a=253 b0=1 spread chunk must verify");
    let chunk = vm.register_chunk(verified);
    vm.exit_roots(root_base);
    let got = vm
        .execute_chunk(chunk, Value::UNDEFINED, &[], &mut DefaultHost)
        .expect("a=253 b0=1 tight boundary spread call");
    assert_eq!(got, Value::from_i32(502));
}
