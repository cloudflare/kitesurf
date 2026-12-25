// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unit tests for the zero-AST deferred function-body preparser.

use crate::atom::AtomTable;
use crate::parser::ast::{FunctionAst, LazyBits, Program};
use crate::parser::{EvalRules, parse_direct_eval, parse_script_with_lazy};

fn parse_lazy(source: &str, min_bytes: u32) -> Result<(Program, AtomTable), crate::error::JsError> {
    let mut atoms = AtomTable::new();
    let program = parse_script_with_lazy(source, &mut atoms, false, true, min_bytes)?;
    Ok((program, atoms))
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
    let (full, full_atoms) = parse_lazy(src, 0).expect("full");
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
    assert_eq!(
        free_names(&prep, pf, &prep_atoms),
        free_names(&full, ff, &full_atoms)
    );
    assert_eq!(free_names(&prep, pf, &prep_atoms), ["ext1", "ext2"]);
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
    // Threshold too high, paren-IIFE heuristic, immediate invoke, async/generator, dynamic.
    for (src, min) in [
        ("function small(x) { return x + 1; }", 64),
        ("(function(x) { let y = x + 1; return y * 2; })(3);", 1),
        ("((x) => { let y = x + 1; return y * 2; })(3);", 1),
        ("!function(x) { let y = x + 1; return y * 2; }();", 1),
        ("async function af(x) { return await x; }", 1),
        ("function* gf(x) { yield x; }", 1),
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
        assert_eq!(
            free_names(&prep, pf, &pa),
            free_names(&full, ff, &fa),
            "refs: {src}"
        );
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
    assert!(!super::prescan_should_preparse(
        "{ return 1; }",
        0,
        64,
        false
    ));
    let long_decl = format!("{{ {}; return 1; }}", "a = 1".repeat(20));
    assert!(super::prescan_should_preparse(&long_decl, 0, 64, false));
    let long_iife = format!("{{ {}; }}()", "a = 1".repeat(20));
    assert!(!super::prescan_should_preparse(&long_iife, 0, 64, true));
    let long_call = format!("{{ {}; }}.call(this)", "a = 1".repeat(20));
    assert!(!super::prescan_should_preparse(&long_call, 0, 64, true));
    let long_expr = format!("{{ {}; }};", "a = 1".repeat(20));
    assert!(super::prescan_should_preparse(&long_expr, 0, 64, true));
    let tricky =
        "{ let a = '}'; let b = /}/; let c = `x${{k:1}}y}z`; // }\n /* } */ return a + b + c; };";
    assert!(super::prescan_should_preparse(tricky, 0, 64, true));
    let tricky_iife =
        "{ let a = '}'; let b = /}/; let c = `x${{k:1}}y}z`; // }\n /* } */ return a + b + c; }()";
    assert!(!super::prescan_should_preparse(tricky_iife, 0, 64, true));
    let div_iife =
        "{ let a = x / y; /* 01234567890123456789012345678901234567890123456789 */ return a; }()";
    assert!(!super::prescan_should_preparse(div_iife, 0, 64, true));
    assert!(!super::prescan_should_preparse("{ let x = 1; ", 0, 4, true));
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
    assert!(f.body.is_empty());
    assert_eq!(free_names(&prog, f, &atoms), ["ext"]);
}

#[test]
fn preparse_skips_parenthesized_slash_template_and_destructuring_assignments() {
    let src = "function f() { void (this.time = x / 1e3); (a.b = c / (d - 1)); let s = (ok || log(`msg ${x}`)); let u, v; ({ a: u, b: v } = obj); [u, v] = [v, u]; [u = 1, ...rest] = arr; for ([u, v] of pairs) { u; } (u) = 1; (obj.k) = 2; const arrow = (p = /[)]/, q = `${x}`) /* ok */ => p; return arrow(s); }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let ff = full.arena.functions.last().expect("full outer");
    let pf = prep.arena.functions.last().expect("prep outer");
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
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
    assert_eq!(free_names(&prog, f, &atoms), ["ext"]);
}

#[test]
fn preparse_skips_class_and_object_methods_and_runs_lazily() {
    let src = "class C { m(x) { return x + ext; } get g() { return ext; } constructor() { this.v = 1; } } const o = { fn(x) { return x + ext; } };";
    let (prog, atoms) = parse_lazy(src, 1).expect("methods");
    assert_eq!(prog.arena.functions.len(), 4);
    for i in [0, 1, 3] {
        let f = &prog.arena.functions[i];
        assert!(f.lazy.has(LazyBits::PREPARSED), "method {i}");
        assert!(f.body.is_empty(), "method {i}");
        assert_eq!(free_names(&prog, f, &atoms), ["ext"], "method {i}");
    }
    let ctor = &prog.arena.functions[2];
    assert!(!ctor.lazy.has(LazyBits::PREPARSED));
    assert!(!ctor.body.is_empty());
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let out = engine
        .eval_script(
            "let ext = 10; class C { m(x) { return x + ext; } get g() { return ext + 1; } } const o = { fn(x) { return x + ext; } }; [new C().m(2), new C().g, o.fn(3)].join()",
        )
        .expect("run");
    assert_eq!(out, "12,11,13");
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
fn super_call_records_new_target_in_both_full_and_preparsed_arrows() {
    let src = "class B {} class C extends B { constructor() { const init = () => { super(); return 1; }; init(); } }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let ff = full
        .arena
        .functions
        .iter()
        .find(|f| f.is_arrow)
        .expect("arrow");
    let pf = prep
        .arena
        .functions
        .iter()
        .find(|f| f.is_arrow)
        .expect("arrow");
    let full_names = free_names(&full, ff, &fa);
    assert!(full_names.contains(&"new.target".to_owned()));
    assert!(full_names.contains(&"this".to_owned()));
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    let prep_names = free_names(&prep, pf, &pa);
    assert!(prep_names.contains(&"new.target".to_owned()));
    assert!(prep_names.contains(&"this".to_owned()));
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    let out = engine
        .eval_script(
            "class B { constructor() { this.nt = new.target.name; } } class C extends B { constructor() { const init = () => { super(); }; init(); } } new C().nt",
        )
        .expect("super");
    assert_eq!(out, "C");
}
