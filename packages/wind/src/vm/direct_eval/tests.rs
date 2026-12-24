// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::error::ErrorKind;
use crate::eval_fresh;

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
fn large_direct_eval_stays_eager() {
    let pad = "/* pad */ ".repeat(600);
    let mut engine = lazy_engine();
    let source = format!("var x = 5; eval('function inner() {{ {pad} return x }} inner()')");
    assert_eq!(engine.eval_script(&source).expect("direct eval"), "5");
    let (created, _, _) = engine.realm().vm.lazy_run_stats();
    assert_eq!(created, 0);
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
    assert!(read.body.is_empty());
    let names: Vec<&str> = program
        .arena
        .names(read.free_refs)
        .iter()
        .filter_map(|&atom| atoms.resolve(atom))
        .collect();
    assert!(names.contains(&"captured"));
}
