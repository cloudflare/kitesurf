// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for the zero-AST deferred function-body preparser.

use alloc::format;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::AtomTable;
use crate::parser::ast::{FunctionAst, LazyBits, Program};
use crate::parser::{EvalRules, parse_direct_eval, parse_script_with_lazy};

fn parse_lazy(source: &str, min_bytes: u32) -> Result<(Program, AtomTable), crate::error::JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script_with_lazy(source, &mut atoms, false, true, min_bytes)?;
    Ok((program, atoms))
}

fn prescan_should_preparse(src: &str, open: usize, min: usize, iife: bool) -> bool {
    super::prescan_should_preparse(src, open, min, iife, &mut Default::default())
}

fn forced_engine() -> crate::Engine {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    engine
}

fn free_names(program: &Program, func: &FunctionAst, atoms: &AtomTable) -> Vec<String> {
    let mut out: Vec<String> = program
        .arena
        .names(func.free_refs)
        .iter()
        .filter_map(|&a| atoms.resolve(a).map(str::to_owned))
        .collect();
    out.sort();
    out
}

#[test]
fn preparsed_function_allocates_zero_body_ast_and_sets_flag() {
    let src = "function f(a, b) { let c = a + b; const d = ext1.foo.bar(c, 'hello world'); return d + ext2; }";
    let (full, _) = parse_lazy(src, 0).expect("full");
    let (prep, prep_atoms) = parse_lazy(src, 1).expect("preparse");
    let ff = &full.arena.functions[0];
    let pf = &prep.arena.functions[0];
    assert!(!ff.lazy.has(LazyBits::PREPARSED));
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    assert!(prep.arena.exprs.is_empty());
    assert_eq!(prep.arena.stmts.len(), 1);
    assert_eq!(
        prep.arena.strings.units_len(crate::parser::ast::StrId(1)),
        0
    );
    assert!(pf.lazy.has(LazyBits::NO_REFS));
    assert!(free_names(&prep, pf, &prep_atoms).is_empty());
    assert!(prep_atoms.find("ext1").is_none());
    assert!(prep_atoms.find("ext2").is_none());
    // Property names after '.' are not interned during preparsing.
    assert!(prep_atoms.find("foo").is_none());
    assert!(prep_atoms.find("bar").is_none());
}

#[test]
fn preparsed_es6_class_inside_function_skips_class_ast() {
    let src = "const mod = (e, t) => { class C extends Base { constructor(v) { super(v); this.v = v; } get val() { return this.v + ext; } m(x) { return x * 2; } } return new C(e); };";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    assert_eq!(prep.arena.classes.len(), 0);
    assert_eq!(prep.arena.functions.len(), 1);
    let pf = &prep.arena.functions[0];
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    let ff = full.arena.functions.last().expect("outer");
    assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
    assert_eq!(free_names(&prep, pf, &pa), ["Base", "ext"]);
}

#[test]
fn negative_controls_do_not_preparse() {
    // Threshold too high, paren-IIFE heuristic, immediate invoke, dynamic.
    for (src, min) in [
        ("function small(x) { return x + 1; }", 64),
        ("(function(x) { let y = x + 1; return y * 2; })(3);", 1),
        ("((x) => { let y = x + 1; return y * 2; })(3);", 1),
        ("!function(x) { let y = x + 1; return y * 2; }();", 1),
        ("function hasEval(x) { return eval(x); }", 1),
        ("function hasWith(o) { with (o) { return x; } }", 1),
        (
            "function hasPriv() { class C { #x = 1; m() { return this.#x; } } }",
            1,
        ),
    ] {
        let (prog, _) = parse_lazy(src, min).expect(src);
        let f = &prog.arena.functions[0];
        assert!(
            !f.lazy.has(LazyBits::PREPARSED),
            "should not preparse: {src}"
        );
        assert!(!f.body.is_empty(), "body should be full-parsed: {src}");
    }
    // decode_surrogates disables preparsing even with min_bytes = 1.
    let mut atoms = AtomTable::new();
    let rules = EvalRules {
        decode_surrogates: true,
        preparse_min_bytes: 1,
        ..Default::default()
    };
    let prog = parse_direct_eval("function f() { return 1 + 2; }", &mut atoms, false, rules)
        .expect("eval");
    assert!(!prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
}

#[test]
fn metadata_parity_arguments_new_target_var_strict() {
    let cases = [
        "function f(a) { 'use strict'; var x = 1; return arguments.length + (new.target ? 1 : 0) + x + ext; }",
        "const a = (x) => { let y = x + ext; return () => y + this.z + arguments[0]; };",
        "function outer(a) { function inner(b) { var v = b; return a + v + g; } return inner; }",
        "function loops(n) { let s = 0; for (let i = 0; i < n; i++) { s += i; } try { s += k; } catch (e) { var e = 1; } return s; }",
    ];
    for src in cases {
        let (full, fa) = parse_lazy(src, 0).expect(src);
        let (prep, pa) = parse_lazy(src, 1).expect(src);
        let ff = full.arena.functions.last().expect("outer");
        let pf = prep.arena.functions.last().expect("outer");
        assert!(pf.lazy.has(LazyBits::PREPARSED), "expected preparse: {src}");
        assert_eq!(pf.strict, ff.strict, "strict: {src}");
        assert_eq!(pf.has_var, ff.has_var, "has_var: {src}");
        assert_eq!(
            pf.mentions_arguments, ff.mentions_arguments,
            "arguments: {src}"
        );
        assert_eq!(
            pf.mentions_new_target, ff.mentions_new_target,
            "new.target: {src}"
        );
        if pf.lazy.has(LazyBits::NO_REFS) {
            assert!(free_names(&prep, pf, &pa).is_empty(), "refs: {src}");
        } else {
            assert_eq!(
                free_names(&prep, pf, &pa),
                free_names(&full, ff, &fa),
                "refs: {src}"
            );
        }
    }
}

#[test]
fn early_syntax_errors_match_full_parser() {
    let invalid = [
        "function f() { let x = 1; let x = 2; }",
        "function f() { let x = 1; var x = 2; }",
        "function f(a) { let a = 1; }",
        "function f() { try {} catch (e) { let e = 1; } }",
        "function f(a = 1) { 'use strict'; return a; }",
        "function f(a, a) { 'use strict'; return a; }",
        "function f() { 'use strict'; return 010; }",
        r"function f() { 'use strict'; return '\01'; }",
        "function f() { 'use strict'; eval = 1; }",
        "function f() { 'use strict'; delete x; }",
        "function f() { break; }",
        "function f() { continue; }",
        "function f() { return super.x; }",
        "function f() { class C { constructor(){} constructor(){} } }",
        "function f() { class C { get x(a) {} } }",
        "function f() { return a ?? b && c; }",
        "function f() { return -2 ** 3; }",
        "function f() { for (async of x) {} }",
        "function f() { return new a?.b(); }",
        "function f() { a: { b: { a: ; } } }",
    ];
    for src in invalid {
        assert!(
            parse_lazy(src, 0).is_err(),
            "full parser should reject: {src}"
        );
        assert!(
            parse_lazy(src, 1).is_err(),
            "preparser should reject: {src}"
        );
    }
}

#[test]
fn duplicate_label_accepts_siblings_and_nested_functions() {
    for src in [
        "function f() { a: { b: ; } a: { b: ; } }",
        "function f() { a: { function g() { a: ; } } }",
    ] {
        assert!(parse_lazy(src, 0).is_ok(), "full: {src}");
        assert!(parse_lazy(src, 1).is_ok(), "preparse: {src}");
    }
}

#[test]
fn duplicate_let_span_is_preserved_past_the_hash_threshold() {
    let mut source = String::from("function f() {");
    for i in 0..20 {
        source.push_str(&format!(" let v{i} = {i};"));
    }
    source.push_str(" let v7 = 1; }");
    let full = parse_lazy(&source, 0).expect_err("full parser must reject");
    let prep = parse_lazy(&source, 1).expect_err("preparser must reject");
    assert_eq!(full.kind, crate::error::ErrorKind::SyntaxError);
    assert_eq!(prep.kind, crate::error::ErrorKind::SyntaxError);
    assert_eq!(full.message, prep.message);
    let duplicate = source.rfind("v7 = 1").expect("second v7") as u32;
    assert_eq!(prep.span.map(|span| span.start), Some(duplicate));
}

#[test]
fn preparsed_nested_function_records_free_ref_for_tdz_binding() {
    let src = "(function*(){ try{ f(); let y=1; function f(){y} yield 0}catch(e){yield e.name}})";
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let f = &prep.arena.functions[0];
    assert!(f.lazy.has(LazyBits::PREPARSED));
    assert_eq!(free_names(&prep, f, &pa), ["y"]);
}

#[test]
fn prescan_rejects_small_and_iife_bodies_and_handles_literals_and_comments() {
    for (src, expected) in [
        ("(function(){})", true),
        ("( /*#__PURE__*/ function(){})", true),
        ("(/**/function(){})", true),
        ("/*/*/function(){}", false),
        ("x = function(){}", false),
    ] {
        assert_eq!(
            super::preceded_by_lparen(src, src.find("function").unwrap() as u32),
            expected,
            "{src}"
        );
    }
    assert!(!prescan_should_preparse("{ return 1; }", 0, 64, false));
    let long_decl = format!("{{ {}; return 1; }}", "a = 1".repeat(20));
    assert!(prescan_should_preparse(&long_decl, 0, 64, false));
    let long_iife = format!("{{ {}; }}()", "a = 1".repeat(20));
    assert!(!prescan_should_preparse(&long_iife, 0, 64, true));
    let long_call = format!("{{ {}; }}.call(this)", "a = 1".repeat(20));
    assert!(!prescan_should_preparse(&long_call, 0, 64, true));
    let long_expr = format!("{{ {}; }};", "a = 1".repeat(20));
    assert!(prescan_should_preparse(&long_expr, 0, 64, true));
    let tricky =
        "{ let a = '}'; let b = /}/; let c = `x${{k:1}}y}z`; // }\n /* } */ return a + b + c; };";
    assert!(prescan_should_preparse(tricky, 0, 64, true));
    let tricky_iife =
        "{ let a = '}'; let b = /}/; let c = `x${{k:1}}y}z`; // }\n /* } */ return a + b + c; }()";
    assert!(!prescan_should_preparse(tricky_iife, 0, 64, true));
    let div_iife =
        "{ let a = x / y; /* 01234567890123456789012345678901234567890123456789 */ return a; }()";
    assert!(!prescan_should_preparse(div_iife, 0, 64, true));
    assert!(!prescan_should_preparse("{ let x = 1; ", 0, 4, true));
}

#[test]
fn small_scripts_skip_preparsing_unless_forced() {
    let pad = "a = 1; ".repeat(100);
    let small_src = format!("function f(x) {{ {pad} return x + ext; }}");
    let (prog, _) = parse_lazy(&small_src, 512).expect("small");
    let f = &prog.arena.functions[0];
    assert!(!f.lazy.has(LazyBits::PREPARSED));
    assert!(!f.body.is_empty());
    let (prog, _) = parse_lazy(&small_src, 1).expect("forced");
    let f = &prog.arena.functions[0];
    assert!(f.lazy.has(LazyBits::PREPARSED));
    assert!(f.body.is_empty());
    let large_src = format!("{}{small_src}", " ".repeat(super::MIN_PREPARSE_SOURCE));
    let (prog, _) = parse_lazy(&large_src, 512).expect("large");
    let f = &prog.arena.functions[0];
    assert!(f.lazy.has(LazyBits::PREPARSED));
    assert!(f.body.is_empty());
}

#[test]
fn non_paren_iife_and_small_functions_stay_eager_in_large_script() {
    let pad = "var local = 1; ".repeat(50);
    let src = format!(
        "{}function tiny(x) {{ return x + 1; }}\nvar v = function() {{ {pad} return 42; }}();\nvar w = (/*#__PURE__*/ function() {{ {pad} return 7; }})();\nfunction big(x) {{ {pad} return x + ext; }}",
        " ".repeat(super::MIN_PREPARSE_SOURCE)
    );
    let (prog, atoms) = parse_lazy(&src, 512).expect("parse");
    assert_eq!(prog.arena.functions.len(), 4);
    for i in 0..3 {
        let f = &prog.arena.functions[i];
        assert!(!f.lazy.has(LazyBits::PREPARSED), "function {i}");
        assert!(!f.body.is_empty(), "function {i}");
    }
    let f = &prog.arena.functions[3];
    assert!(f.lazy.has(LazyBits::PREPARSED));
    assert!(f.lazy.has(LazyBits::NO_REFS));
    assert!(f.body.is_empty());
    assert!(free_names(&prog, f, &atoms).is_empty());
}

#[test]
fn preparse_skips_parenthesized_slash_template_and_destructuring_assignments() {
    let src = "function f() { void (this.time = x / 1e3); (a.b = c / (d - 1)); let s = (ok || log(`msg ${x}`)); let u, v; ({ a: u, b: v } = obj); [u, v] = [v, u]; [u = 1, ...rest] = arr; for ([u, v] of pairs) { u; } (u) = 1; (obj.k) = 2; const arrow = (p = /[)]/, q = `${x}`) /* ok */ => p; return arrow(s); }";
    let _ = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let pf = prep.arena.functions.last().expect("prep outer");
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.lazy.has(LazyBits::NO_REFS));
    assert!(pf.body.is_empty());
    assert!(free_names(&prep, pf, &pa).is_empty());
}

#[test]
fn preparse_preserves_v8_early_errors_for_invalid_destructuring_targets() {
    let invalid = [
        "function f() { ({a = 1}); }",
        "function f() { [a + b] = [1]; }",
        "function f() { [1] = [2]; }",
        "function f() { ({a: 1} = obj); }",
        "function f() { 'use strict'; [eval] = [1]; }",
        "function f() { 'use strict'; ({a: arguments} = obj); }",
        "function f() { 'use strict'; ({eval} = obj); }",
        "function f() { [a, ...b, c] = x; }",
        "function f() { [a, ...b,] = x; }",
        "function f() { [a, ...b = 1] = x; }",
        "function f() { ({...a, b} = x); }",
        "function f() { ({...a,} = x); }",
        "function f() { ({...a = 1} = x); }",
        "function f() { [a] += [1]; }",
        "function f() { ({a} += obj); }",
        "function f() { ([a]) = [1]; }",
        "function f() { ({a}) = obj; }",
        "function f() { ({m() {}} = obj); }",
        "function f() { ({get x() {}} = obj); }",
        "function f() { for ([a + b] of xs) {} }",
    ];
    for src in invalid {
        assert!(parse_lazy(src, 0).is_err(), "full should reject: {src}");
        assert!(parse_lazy(src, 1).is_err(), "preparse should reject: {src}");
    }
    let spread = "function f(options) { return { ...options, plugins: [ext] }; }";
    let (prog, atoms) = parse_lazy(spread, 1).expect("spread");
    let f = &prog.arena.functions[0];
    assert!(f.lazy.has(LazyBits::PREPARSED));
    assert!(f.lazy.has(LazyBits::NO_REFS));
    assert!(free_names(&prog, f, &atoms).is_empty());
}

#[test]
fn preparse_skips_class_and_object_methods_and_runs_lazily() {
    let src = "class C { m(x) { return x + ext; } get g() { return ext; } constructor() { this.v = 1; } } const o = { fn(x) { return x + ext; } };";
    let (prog, atoms) = parse_lazy(src, 1).expect("methods");
    assert_eq!(prog.arena.functions.len(), 4);
    for i in [0, 1, 3] {
        let f = &prog.arena.functions[i];
        assert!(f.lazy.has(LazyBits::PREPARSED), "method {i}");
        assert!(!f.lazy.has(LazyBits::NO_REFS), "method {i}");
        assert!(f.body.is_empty(), "method {i}");
        assert_eq!(free_names(&prog, f, &atoms), ["ext"], "method {i}");
    }
    let ctor = &prog.arena.functions[2];
    assert!(ctor.lazy.has(LazyBits::PREPARSED));
    assert!(!ctor.lazy.has(LazyBits::NO_REFS));
    assert!(ctor.body.is_empty());
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let out = engine
        .eval_script(
            "let ext = 10; class C { constructor() { this.v = 5; } m(x) { return x + ext; } get g() { return ext + 1; } } const o = { fn(x) { return x + ext; } }; [new C().m(2), new C().g, new C().v, o.fn(3)].join()",
        )
        .expect("run");
    assert_eq!(out, "12,11,5,13");
}

#[test]
fn named_function_expression_methods_and_block_fns_avoid_spurious_captures() {
    let src = "var plain = function f(a, b) { return a + b; };\n\
        var recur = function r(n) { return n <= 1 ? 1 : n * r(n - 1); };\n\
        class C { m(x) { return x + 1; } selfRef() { return C.name; } }\n\
        { let unused = 99; var inBlock = function() { return 7; }; }";
    let (prog, atoms) = parse_lazy(src, 1).expect("parse");
    assert_eq!(prog.arena.functions.len(), 5);
    let expected: [(&str, &[&str]); 5] = [
        ("f", &[]),
        ("r", &["r"]),
        ("m", &[]),
        ("selfRef", &["C"]),
        ("inBlock", &[]),
    ];
    for (i, (name, names)) in expected.into_iter().enumerate() {
        let f = &prog.arena.functions[i];
        assert!(f.lazy.has(LazyBits::PREPARSED), "fn {name}");
        assert!(!f.lazy.has(LazyBits::NO_REFS), "fn {name}");
        assert_eq!(free_names(&prog, f, &atoms), names, "fn {name}");
    }
    let mut engine = forced_engine();
    engine.eval_script(src).expect("run");
    let method = engine
        .eval_value("C.prototype.m")
        .expect("method")
        .as_object()
        .expect("method object");
    {
        let vm = &mut engine.realm_mut().vm;
        for name in ["plain", "inBlock"] {
            let atom = vm.intern(name);
            let id = vm
                .global_binding(atom)
                .expect(name)
                .value
                .as_object()
                .expect("closure");
            assert_eq!(
                vm.heap.header(id).payload as u32,
                0,
                "{name} should have no ClosureData"
            );
        }
        let chunk_id = crate::vm::upvalue::closure_chunk_of_id(vm, method).expect("method chunk");
        let chunk = vm.chunks.get(chunk_id).expect("chunk");
        let empty = match &chunk.storage {
            crate::compiler::bytecode::ChunkStorage::Resident(body) => body.upvalues.is_empty(),
            crate::compiler::bytecode::ChunkStorage::Lazy(id) => {
                vm.lazy_store.plan_descs(*id).is_empty()
            }
            _ => false,
        };
        assert!(empty, "method should capture nothing");
    }
    assert_eq!(
        engine
            .eval_script(
                "[plain(3, 4), recur(5), new C().m(4), new C().selfRef(), inBlock()].join(',')"
            )
            .expect("after"),
        "7,120,5,C,7"
    );
}

#[test]
fn webpack_numeric_module_wrappers_stay_eager_while_inner_functions_preparse() {
    let pad = "var local = 1; ".repeat(50);
    let src = format!(
        "{}var mods = {{ 573: function(m) {{ function unused(x) {{ {pad} return x + ext; }} return unused; }} }};",
        " ".repeat(super::MIN_PREPARSE_SOURCE)
    );
    let (prog, atoms) = parse_lazy(&src, 512).expect("webpack");
    assert_eq!(prog.arena.functions.len(), 2);
    let inner = &prog.arena.functions[0];
    assert!(inner.lazy.has(LazyBits::PREPARSED));
    assert!(inner.body.is_empty());
    assert!(!inner.lazy.has(LazyBits::IMMEDIATE));
    assert_eq!(free_names(&prog, inner, &atoms), ["ext"]);
    let outer = &prog.arena.functions[1];
    assert!(!outer.lazy.has(LazyBits::PREPARSED));
    assert!(!outer.body.is_empty());
    assert!(outer.lazy.has(LazyBits::IMMEDIATE));
}

#[test]
fn webpack_string_path_module_wrappers_stay_eager_while_inner_and_regular_keys_preparse() {
    let pad = "var local = 1; ".repeat(20);
    let src = format!(
        "{}var mods = {{
  \"./node_modules/a/index.js\": /*! banner */ /***/ ((m) => {{
    function unused(x) {{ {pad} return x + ext; }}
    return unused;
  }}),
  '../shared/b.js': /*! note */ function(m) {{
    function helper(x) {{ {pad} return x + ext; }}
    return helper;
  }},
  \"regularKey\": function(x) {{ {pad} return x + ext; }},
  \"./method.js\"(x) {{ {pad} return x + ext; }},
}};",
        " ".repeat(super::MIN_PREPARSE_SOURCE)
    );
    let (prog, atoms) = parse_lazy(&src, 256).expect("webpack string keys");
    assert_eq!(prog.arena.functions.len(), 6);
    for i in [0, 2] {
        let inner = &prog.arena.functions[i];
        assert!(inner.lazy.has(LazyBits::PREPARSED), "inner {i}");
        assert!(inner.body.is_empty(), "inner {i}");
        assert!(!inner.lazy.has(LazyBits::IMMEDIATE), "inner {i}");
        assert_eq!(free_names(&prog, inner, &atoms), ["ext"]);
    }
    for i in [1, 3] {
        let outer = &prog.arena.functions[i];
        assert!(!outer.lazy.has(LazyBits::PREPARSED), "outer {i}");
        assert!(!outer.body.is_empty(), "outer {i}");
        assert!(outer.lazy.has(LazyBits::IMMEDIATE), "outer {i}");
    }
    let regular = &prog.arena.functions[4];
    assert!(regular.lazy.has(LazyBits::PREPARSED));
    assert!(regular.body.is_empty());
    assert!(!regular.lazy.has(LazyBits::IMMEDIATE));
    let method = &prog.arena.functions[5];
    assert!(!method.lazy.has(LazyBits::PREPARSED));
    assert!(!method.body.is_empty());
    let run_src = format!(
        "{}var mods = {{
  \"./node_modules/a/index.js\": /*! banner */ /***/ ((m) => {{
    function unused(x) {{ {pad} return x + 1; }}
    function used(x) {{ return x + 2; }}
    m.exports = used(40);
  }}),
  '../shared/b.js': function(m) {{
    function helper(x) {{ return x * 3; }}
    m.exports = helper(7);
  }},
  \"regularKey\": function(x) {{ {pad} return x + 5; }}
}};
var m1 = {{}}, m2 = {{}};
mods[\"./node_modules/a/index.js\"](m1);
mods[\"../shared/b.js\"](m2);
[m1.exports, m2.exports, mods.regularKey(4)].join(',');",
        " ".repeat(super::MIN_PREPARSE_SOURCE)
    );
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    assert_eq!(engine.eval_script(&run_src).expect("run"), "42,21,9");
}

#[test]
fn preceded_by_webpack_prop_colon_handles_comments_quotes_and_bounds() {
    let long = format!("{{ \"./{}\": function(){{}}", "a".repeat(260));
    let cases: [(&str, &str, bool); 9] = [
        ("{ \"./a/b.js\": /***/ function(){}", "function", true),
        ("{ /***/ './a.js': /*! x */ /***/ () => {}", "(", true),
        ("{ a: 1, \"../x.js\" : function(){}", "function", true),
        ("{ 42: function(){}", "function", true),
        ("{ \"regular\": function(){}", "function", false),
        ("{ \"./a\nb\": function(){}", "function", false),
        ("{ \"./\" + \"a\": function(){}", "function", false),
        ("{ /*/ \"./a.js\": function(){}", "function", false),
        (&long, "function", false),
    ];
    for (src, needle, expected) in cases {
        let start = src.find(needle).unwrap() as u32;
        assert_eq!(
            super::preceded_by_webpack_prop_colon(src, start),
            expected,
            "{src:?} at {needle:?}"
        );
    }
}

#[test]
fn super_call_records_new_target_in_both_full_and_preparsed_arrows() {
    let src = "class B {} class C extends B { constructor() { const init = () => { super(); return 1; }; init(); } }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, _) = parse_lazy(src, 1).expect("preparse");
    let ff = full
        .arena
        .functions
        .iter()
        .find(|f| f.is_arrow)
        .expect("arrow");
    let full_names = free_names(&full, ff, &fa);
    assert!(full_names.contains(&"new.target".to_owned()));
    assert!(full_names.contains(&"this".to_owned()));
    assert_eq!(prep.arena.functions.len(), 1);
    let ctor = &prep.arena.functions[0];
    assert!(ctor.lazy.has(LazyBits::PREPARSED));
    assert!(ctor.mentions_super);
    assert!(ctor.body.is_empty());
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let out = engine
        .eval_script(
            "class B { constructor() { this.nt = new.target.name; } } class C extends B { constructor() { const init = () => { super(); }; init(); } } [new C().nt, new (class D extends C {})().nt].join()",
        )
        .expect("super");
    assert_eq!(out, "C,D");
}

#[test]
fn preparsed_constructor_early_syntax_errors() {
    for src in [
        "class Base { constructor() { super(); } }",
        "class Sub extends Object { constructor() { function f() { super(); } } }",
        "class Sub extends Object { constructor() { return { m() { super(); } }; } }",
        "class Base { constructor() { let x = ; } }",
    ] {
        assert!(parse_lazy(src, 1).is_err(), "should reject: {src}");
    }
}

#[test]
fn top_level_preparsed_functions_preserve_tdz_and_const_writes_in_scripts() {
    let src = "let log = [];
function readLet() { return topLet; }
function writeLet() { topLet = 20; return topLet; }
function readConst() { return topConst; }
function writeConst() { topConst = 31; return topConst; }
function makeClass() { return new TopClass(); }
try { log.push(readLet()); } catch (e) { log.push(e.name); }
try { log.push(writeLet()); } catch (e) { log.push(e.name); }
try { log.push(readConst()); } catch (e) { log.push(e.name); }
try { log.push(writeConst()); } catch (e) { log.push(e.name); }
try { log.push(makeClass()); } catch (e) { log.push(e.name); }
let topLet = 10;
const topConst = 30;
class TopClass { constructor() { this.v = 40; } }
try { log.push(readLet()); } catch (e) { log.push(e.name); }
try { log.push(writeLet()); } catch (e) { log.push(e.name); }
try { log.push(readConst()); } catch (e) { log.push(e.name); }
try { log.push(writeConst()); } catch (e) { log.push(e.name); }
try { log.push(makeClass().v); } catch (e) { log.push(e.name); }
log.join(',')";
    let (prog, _) = parse_lazy(src, 1).expect("parse");
    let named: Vec<_> = prog
        .arena
        .functions
        .iter()
        .filter(|f| f.name.is_some())
        .collect();
    assert_eq!(named.len(), 5);
    for f in named {
        assert!(f.lazy.has(LazyBits::PREPARSED));
        assert!(f.lazy.has(LazyBits::NO_REFS));
    }
    assert_eq!(
        forced_engine().eval_script(src).expect("run"),
        concat!(
            "ReferenceError,ReferenceError,ReferenceError,ReferenceError,",
            "ReferenceError,10,20,30,TypeError,40"
        )
    );
}

#[test]
fn preparsed_functions_in_blocks_preserve_tdz_and_captures() {
    let sloppy = "var a = 1, b = 2;
let out = [];
{
  let bx = 42;
  let BK = 5;
  function readBx() { return bx + (a - a) + (b - b); }
  function readBK() { return BK; }
  {
    if (false) { by; }
    function readBy() { return by; }
    try { out.push(readBy()); } catch (e) { out.push(e.name); }
    let by = 3;
    out.push(readBx());
    out.push(readBy());
  }
}
out.join(',')";
    let strict = "'use strict';
let out = [];
{
  if (false) { z; }
  function h() { return z; }
  try { out.push(h()); } catch (e) { out.push(e.name); }
  let z = 7;
  out.push(h());
}
out.join(',')";
    assert_eq!(
        forced_engine().eval_script(sloppy).expect("sloppy"),
        "ReferenceError,42,3"
    );
    assert_eq!(
        forced_engine().eval_script(strict).expect("strict"),
        "ReferenceError,7"
    );
}

#[test]
fn preparsed_functions_in_class_static_blocks_and_methods() {
    let src = "var outer = 5;
let result = [];
class C {
  static v = 3;
  static {
    function sf() { return s + outer + C.v; }
    try { result.push(sf()); } catch (e) { result.push(e.name); }
    let s = 10;
    result.push(sf());
  }
  m() { return outer + C.v; }
}
result.push(new C().m());
result.join(',')";
    assert_eq!(
        forced_engine().eval_script(src).expect("static"),
        "ReferenceError,18,8"
    );
    let wrap = "function wrap() { let x = 0; class D { static { x = 9; } } return x; }
wrap()";
    let (prog, _) = parse_lazy(wrap, 1).expect("parse wrap");
    let f = &prog.arena.functions[0];
    assert!(f.lazy.has(LazyBits::PREPARSED));
    assert!(f.lazy.has(LazyBits::NO_REFS));
    assert_eq!(forced_engine().eval_script(wrap).expect("wrap"), "9");
}

#[test]
fn preparsed_functions_in_indirect_eval_preserve_lexical_and_strict_var_captures() {
    let pad = "/* pad */ ".repeat(500);
    let text1 = format!(
        "let a = 40; const b = 2;
function read() {{ {pad} return a + b; }}
read()"
    );
    let text2 = format!(
        "let out;
if (false) late;
function f() {{ {pad} return late; }}
try {{ out = f(); }} catch (e) {{ out = e.name; }}
let late = 9;
out + ':' + f()"
    );
    let text3 = format!(
        "'use strict';
var v = 15;
function read() {{ {pad} return v; }}
read()"
    );
    let text4 = format!(
        "const c = 1;
function write() {{ {pad} c = 2; }}
let r;
try {{ write(); }} catch (e) {{ r = e.name; }}
r"
    );
    let text5 = format!(
        "let r;
{{
  if (false) late;
  function read() {{ {pad} return late; }}
  try {{ r = read(); }} catch (e) {{ r = e.name; }}
  let late = 11;
  r = r + ':' + read();
}}
r"
    );
    let mut engine = forced_engine();
    let mut out = Vec::new();
    for text in [text1, text2, text3, text4, text5] {
        let script = format!("(0, eval)({text:?})");
        out.push(engine.eval_script(&script).expect("indirect eval"));
    }
    assert_eq!(
        out.join("|"),
        "42|ReferenceError:9|15|TypeError|ReferenceError:11"
    );
    let (created, compiled, _) = engine.realm().vm.lazy_run_stats();
    assert!(created >= 5, "created {created}");
    assert!(compiled >= 5, "compiled {compiled}");
}

#[test]
fn preparsed_functions_in_modules_keep_free_refs_and_run_with_tdz() {
    let mut atoms = AtomTable::new();
    let rules = EvalRules {
        is_module: true,
        preparse_min_bytes: 1,
        ..Default::default()
    };
    let source = "function f() { return m + ext; } let m = 5;";
    let prog =
        crate::parser::parse_script_rules(source, &mut atoms, true, rules).expect("module parse");
    let f = &prog.arena.functions[0];
    assert!(f.lazy.has(LazyBits::PREPARSED));
    assert!(!f.lazy.has(LazyBits::NO_REFS));
    assert_eq!(free_names(&prog, f, &atoms), ["ext", "m"]);
    let module_src = "function read() { return m; }
let r;
try { r = read(); } catch (e) { r = e.name; }
let m = 42;
globalThis.__module_result = r + ',' + read();";
    let mut engine = crate::Engine::new().expect("engine");
    {
        let vm = &mut engine.realm_mut().vm;
        let program = crate::parser::parse_module_with_proposals(module_src, &mut vm.atoms, true)
            .expect("module");
        let chunk =
            crate::compiler::compile_module(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)
                .expect("compile");
        vm.execute_chunk(
            chunk,
            crate::value::Value::UNDEFINED,
            &[],
            &mut crate::DefaultHost,
        )
        .expect("execute");
    }
    assert_eq!(
        engine.eval_script("__module_result").expect("result"),
        "ReferenceError,42"
    );
}

#[test]
fn large_source_preparses_bodies_from_32_bytes() {
    assert_eq!(super::effective_min_bytes(256, 1000, false), 0);
    assert_eq!(super::effective_min_bytes(256, 1000, true), 0);
    assert_eq!(
        super::effective_min_bytes(256, super::MIN_PREPARSE_INDIRECT_EVAL_SOURCE, false),
        0
    );
    assert_eq!(
        super::effective_min_bytes(256, super::MIN_PREPARSE_INDIRECT_EVAL_SOURCE, true),
        32
    );
    assert_eq!(
        super::effective_min_bytes(256, super::MIN_PREPARSE_SOURCE, false),
        32
    );
    assert_eq!(super::effective_min_bytes(1, 10, false), 1);
    assert_eq!(
        super::effective_min_bytes(0, super::MIN_PREPARSE_SOURCE, false),
        0
    );
    let pad = " ".repeat(super::MIN_PREPARSE_SOURCE);
    let src = format!(
        "{pad}function tiny(x) {{ return x + 1; }}
function mid(x) {{
  let q = x;
  let r = 20;
  /* padding padding padding padding padding padding padding padding */
  return q + r;
}}
tiny(9) + mid(10) - 10"
    );
    let (prog, _) = parse_lazy(&src, 256).expect("parse");
    assert_eq!(prog.arena.functions.len(), 2);
    assert!(!prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert!(prog.arena.functions[1].lazy.has(LazyBits::PREPARSED));
    assert!(prog.arena.functions[1].lazy.has(LazyBits::NO_REFS));
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    assert_eq!(engine.eval_script(&src).expect("run"), "30");
    assert!(engine.realm().vm.lazy_run_stats().1 >= 1);
}

#[test]
fn indirect_eval_preparses_at_8kib_and_colon_comma_iife_falls_back() {
    let pad = " ".repeat(super::MIN_PREPARSE_INDIRECT_EVAL_SOURCE);
    let fill = "/* padding padding padding padding padding padding padding */";
    let src = format!(
        "{pad}var obj = {{ unused: function(x) {{ let a = x + 1; {fill} return a + 2; }}, iife: function() {{ let b = 20; {fill} return b + 1; }}() }}; function applySecond(a, f) {{ return f(a); }} var r1 = applySecond(5, function(v) {{ let c = v * 2; {fill} return c + 1; }}); var r2 = (0, function() {{ let d = 7; {fill} return d; }}()); obj.iife + obj.unused(10) + r1 + r2"
    );
    let mut atoms = AtomTable::new();
    let rules = EvalRules {
        preparse_min_bytes: 256,
        in_indirect_eval: false,
        ..Default::default()
    };
    let prog = parse_direct_eval(&src, &mut atoms, false, rules).expect("parse eager");
    assert_eq!(prog.arena.functions.len(), 5);
    for f in &prog.arena.functions {
        assert!(!f.lazy.has(LazyBits::PREPARSED));
    }
    let mut atoms = AtomTable::new();
    let rules = EvalRules {
        preparse_min_bytes: 256,
        in_indirect_eval: true,
        ..Default::default()
    };
    let prog = parse_direct_eval(&src, &mut atoms, false, rules).expect("parse indirect");
    assert_eq!(prog.arena.functions.len(), 5);
    for i in [0, 3] {
        let f = &prog.arena.functions[i];
        assert!(f.lazy.has(LazyBits::PREPARSED), "function {i}");
        assert!(f.body.is_empty(), "function {i}");
    }
    for i in [1, 2, 4] {
        let f = &prog.arena.functions[i];
        assert!(!f.lazy.has(LazyBits::PREPARSED), "function {i}");
        assert!(!f.body.is_empty(), "function {i}");
    }
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation(256);
    assert_eq!(
        engine
            .eval_script(&format!("(0, eval)({src:?})"))
            .expect("run"),
        "52"
    );
    assert!(engine.realm().vm.lazy_run_stats().1 >= 2);
}

#[test]
fn no_refs_early_errors_cover_reserved_words_strict_names_and_private_names() {
    let invalid = [
        "function f() { 'use strict'; return yield; }",
        "function f() { 'use strict'; return let; }",
        "function f() { 'use strict'; return implements; }",
        "function f() { 'use strict'; return package; }",
        "function f() { 'use strict'; return private; }",
        "function f() { 'use strict'; return protected; }",
        "function f() { 'use strict'; return public; }",
        "function f() { 'use strict'; return static; }",
        "function f() { 'use strict'; return interface; }",
        "function f() { 'use strict'; arguments = 1; }",
        "function f() { 'use strict'; ++eval; }",
        "function f() { 'use strict'; arguments++; }",
        "function f() { class C { x = arguments; } }",
        "function f() { class C { #a = 1; m() { return this.#b; } } }",
        "async function g() { return await; }",
        "function* g() { let yield = 1; }",
    ];
    for src in invalid {
        assert!(parse_lazy(src, 0).is_err(), "full should reject: {src}");
        assert!(parse_lazy(src, 1).is_err(), "preparse should reject: {src}");
    }
}

#[test]
fn top_level_functions_omit_empty_snapshots_and_share_lexical_snapshots() {
    let mut engine = forced_engine();
    let src: String = (0..60)
        .map(|i| format!("function f{i}() {{ return {i}; }}"))
        .collect();
    let vm = &mut engine.realm_mut().vm;
    vm.compile_script_deferred(&src, None).expect("compile");
    let stats = vm.lazy_mem_stats();
    assert!(stats.live_entries >= 60, "entries {}", stats.live_entries);
    assert_eq!(stats.snapshot_bytes, 0);
    let mut engine = forced_engine();
    let mut src = String::new();
    for i in 0..50 {
        src.push_str(&format!("const c{i} = {i};"));
    }
    for i in 0..50 {
        src.push_str(&format!("function f{i}() {{ return c{i}; }}"));
    }
    let vm = &mut engine.realm_mut().vm;
    vm.compile_script_deferred(&src, None).expect("compile");
    let stats = vm.lazy_mem_stats();
    assert!(stats.live_entries >= 50, "entries {}", stats.live_entries);
    assert_eq!(stats.snapshot_count, 1);
}

#[test]
fn prescan_swar_handles_all_offsets_and_prop_iife() {
    for pad in 0..16usize {
        let body = format!("{{ {} }}", "a".repeat(pad + 70));
        assert!(!prescan_should_preparse(&format!("{body}()"), 0, 64, true));
        assert!(prescan_should_preparse(&format!("{body};"), 0, 64, true));
    }
    let s = "{ let s = '01234567}89'; /* 01234567 * } */ // }\n let t = `01234567${ {a:1} }`; return 1; }";
    assert!(!prescan_should_preparse(&format!("{s}()"), 0, 64, true));
    assert!(prescan_should_preparse(&format!("{s};"), 0, 64, true));
    let body = "var local = 1; ".repeat(10);
    let src = format!(
        "{}obj.support = function() {{ {body} return 1; }}();",
        " ".repeat(super::MIN_PREPARSE_SOURCE)
    );
    let (prog, _) = parse_lazy(&src, 64).expect("prop iife");
    assert!(!prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
}

#[test]
fn preparse_postfix_update_expr_errors_and_arrows() {
    let exp = "function f(a, b) { return a++ ** b + a-- ** b; } f(2, 3)";
    let (prog, _) = parse_lazy(exp, 1).expect("postfix exp");
    assert!(prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert_eq!(forced_engine().eval_script(exp).expect("eval"), "35");
    let pre = "function f(a, b) { return ++a ** b; } f(2, 3)";
    let (prog, _) = parse_lazy(pre, 1).expect("prefix update exp");
    assert!(prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert_eq!(forced_engine().eval_script(pre).expect("eval pre"), "27");
    assert!(parse_lazy("function f(a, b) { return -a ** b; }", 1).is_err());
    for bad in [
        "function f() { return (1 + ); }",
        "function f() { return foo(1, 2; }",
        "function f() { 'use strict'; return 010; }",
        "function f() { 'use strict'; let x = implements; return x; }",
        "function f() { return a\n=> 1; }",
    ] {
        assert!(parse_lazy(bad, 1).is_err(), "{bad}");
    }
    let g = "function g(async) { let a = 1; let b = a == 1 ? (x=>x+1)(a) : 0; let c = (x => x + 2)(b); let d = async + c; let o = { get v() { return d; }, k: 4, m() { return 5; } }; return o.v + o.k + o.m(); } g(10)";
    let (prep, pa) = parse_lazy(g, 1).expect("prep g");
    let (full, fa) = parse_lazy(g, 0).expect("full g");
    assert!(prep.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert_eq!(
        free_names(&prep, &prep.arena.functions[0], &pa),
        free_names(&full, &full.arena.functions[0], &fa)
    );
    assert_eq!(forced_engine().eval_script(g).expect("eval g"), "23");
}

#[test]
fn preparsed_async_and_generator_early_syntax_errors() {
    let ok = "async function af(x) { return await x; }|function* gf(x) { yield x; }|\
        async function* agf(x) { yield await x; }";
    for src in ok.split('|') {
        let (prog, _) = parse_lazy(src, 1).expect(src);
        let f = &prog.arena.functions[0];
        assert!(
            f.lazy.has(LazyBits::PREPARSED) && f.body.is_empty(),
            "{src}"
        );
    }
    let bad = "async function f() { return await; }|async function f() { var await = 1; }|\
        async function f() { const a = (await) => 1; }|\
        async function f() { return await 1 ** 2; }|function* g() { let yield = 1; }|\
        function* g() { return 1 + yield 2; }|function* g() { const a = (yield) => 1; }|\
        function f() { for await (const x of y) {} }|class C { async m() { return await; } }|\
        class C { *g() { var yield = 1; } }|class C { async *ag() { var await = 1; } }|\
        class C { async *ag() { var yield = 1; } }";
    for src in bad.split('|') {
        assert!(parse_lazy(src, 1).is_err(), "should reject: {src}");
    }
}

#[test]
fn preparse_matches_full_for_super_escaped_keys_and_object_rest() {
    for (src, want_super) in [
        (
            "function f() { return { m() { return super.x; } }; }",
            false,
        ),
        (
            "function f() { class B {} class C extends B { m() { return super.x; } static { super.y; } } return C; }",
            false,
        ),
        (
            "class B {} class C extends B { m() { const g = () => super.x; return g(); } }",
            true,
        ),
        ("function f() { class C { x = super.y; } }", true),
        (
            "function f() { class C extends B { static x = () => super.y; } }",
            true,
        ),
    ] {
        let (full, _) = parse_lazy(src, 0).expect(src);
        let (prep, _) = parse_lazy(src, 1).expect(src);
        let ff = full.arena.functions.last().expect("full");
        let pf = prep.arena.functions.last().expect("prep");
        assert!(pf.lazy.has(LazyBits::PREPARSED), "preparse: {src}");
        assert_eq!(pf.mentions_super, want_super, "super: {src}");
        assert_eq!(pf.mentions_super, ff.mentions_super, "parity: {src}");
    }
    for src in [
        r#"function f() { class C { async c\u006fnstructor() {} } }"#,
        r#"function f() { class C { "\u0063onstructor" = 1; } }"#,
        r#"function f() { class C { static p\u0072ototype() {} } }"#,
        r#"function f() { class C { static "proto\u0074ype"() {} } }"#,
        r#"function f() { return { __proto__: 1, \u005f_proto__: 2 }; }"#,
        r#"function f() { return { __proto__: 1, "\u005f_proto__": 2 }; }"#,
        "function f(x) { let { ...[a] } = x; }",
        "function f(x) { let { ...{ a } } = x; }",
        "function f(x) { let { ...let } = x; }",
        "function f(x) { 'use strict'; var { ...eval } = x; }",
    ] {
        assert_eq!(
            parse_lazy(src, 1).is_err(),
            parse_lazy(src, 0).is_err(),
            "{src}"
        );
        assert!(parse_lazy(src, 1).is_err(), "reject: {src}");
    }
    for src in [
        r#"function f() { class C { constructor() {} foo() { return 1; } "bar"() { return 2; } } return C; }"#,
        r#"function f() { return { __proto__: null, foo: 1, "bar": 2 }; }"#,
        "function f(x) { let { a, ...rest } = x; return a + rest.b; }",
    ] {
        let (full, fa) = parse_lazy(src, 0).expect(src);
        let (prep, pa) = parse_lazy(src, 1).expect(src);
        let ff = full.arena.functions.last().expect("full");
        let pf = prep.arena.functions.last().expect("prep");
        assert!(pf.lazy.has(LazyBits::PREPARSED), "negative control: {src}");
        assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
    }
}

#[test]
fn nested_functions_and_preparsed_arrows_scan_linearly() {
    let fn_builders: [fn(usize) -> String; 2] = [
        |d| {
            format!(
                "{}eval();{}",
                "var f = function() { ".repeat(d),
                " };".repeat(d)
            )
        },
        |d| {
            format!(
                "var f = {}1{};",
                "function() { return ".repeat(d),
                " }".repeat(d)
            )
        },
    ];
    for build in fn_builders {
        parse_lazy(&build(24), 1).expect("parse 24");
        let (b1, a1) = super::take_preparse_work();
        parse_lazy(&build(48), 1).expect("parse 48");
        let (b2, a2) = super::take_preparse_work();
        assert!(b1 > 0 && b2 * 10 <= b1 * 25 + 64, "prescan {b1} -> {b2}");
        assert!(a1 <= 1 && a2 <= 1, "preparse attempts {a1} -> {a2}");
    }
    let pp_builders: [fn(usize) -> String; 2] = [
        |d| {
            format!(
                "function f() {{ return {} (() => 1) {}; }}",
                "(a = ".repeat(d),
                ")".repeat(d)
            )
        },
        |d| {
            format!(
                "function f() {{ return {}1{}; }}",
                "(a = ".repeat(d),
                ") => a".repeat(d)
            )
        },
    ];
    for build in pp_builders {
        let _ = crate::parser::expr::take_arrow_work();
        let (p1, _) = parse_lazy(&build(24), 1).expect("prep 24");
        assert!(p1.arena.functions[0].lazy.has(LazyBits::PREPARSED));
        let b1 = crate::parser::expr::take_arrow_work().0;
        let (p2, _) = parse_lazy(&build(48), 1).expect("prep 48");
        assert!(p2.arena.functions[0].lazy.has(LazyBits::PREPARSED));
        let b2 = crate::parser::expr::take_arrow_work().0;
        assert!(b1 > 0 && b2 * 10 <= b1 * 25 + 64, "pp arrow {b1} -> {b2}");
    }
}
