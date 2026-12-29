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

fn prescan_should_preparse(src: &str, open: usize, min: usize, iife: bool) -> bool {
    super::prescan_should_preparse(src, open, min, iife, &mut Default::default())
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
    assert!(!prescan_should_preparse("{ return 1; }", 0, 64, false));
    assert!(prescan_should_preparse(&long_decl, 0, 64, false));
    assert!(!prescan_should_preparse(&long_iife, 0, 64, true));
    assert!(!prescan_should_preparse(&long_call, 0, 64, true));
    assert!(prescan_should_preparse(&long_expr, 0, 64, true));
    assert!(prescan_should_preparse(tricky, 0, 64, true));
    assert!(!prescan_should_preparse(tricky_iife, 0, 64, true));
    assert!(!prescan_should_preparse(div_iife, 0, 64, true));
    assert!(!prescan_should_preparse("{ let x = 1; ", 0, 4, true));
        assert!(!prescan_should_preparse(&format!("{body}()"), 0, 64, true));
        assert!(prescan_should_preparse(&format!("{body};"), 0, 64, true));
    assert!(!prescan_should_preparse(&format!("{s}()"), 0, 64, true));
    assert!(prescan_should_preparse(&format!("{s};"), 0, 64, true));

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
