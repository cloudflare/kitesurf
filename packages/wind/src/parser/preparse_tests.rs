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
fn preparsed_regexp_literal_allocates_zero_ast() {
    let src = "function f(s) { const r = /foo[0-9]+/gi; return r.test(s) && /=/.test(ext); }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let pf = &prep.arena.functions[0];
    let ff = &full.arena.functions[0];
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    assert!(prep.arena.exprs.is_empty());
    assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
    assert_eq!(free_names(&prep, pf, &pa), ["ext"]);
    let bad = "function bad() { return /a/uv; }";
    assert!(parse_lazy(bad, 0).is_err());
    assert!(parse_lazy(bad, 1).is_err());
}

#[test]
fn preparsed_nested_async_and_generator_methods_and_functions() {
    let src = "function outer(x) { class C { async load(u) { return await fetch(u); } *gen(n) { yield n; yield* iter; } } const o = { async a() { return await x; }, *g() { yield ext; } }; const fn1 = async (v) => await v; async function af(y) { return await y; } function* gf(z) { yield z; } return [C, o, fn1, af, gf]; }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    assert_eq!(prep.arena.classes.len(), 0);
    assert_eq!(prep.arena.functions.len(), 1);
    assert!(prep.arena.exprs.is_empty());
    let pf = &prep.arena.functions[0];
    let ff = full.arena.functions.last().expect("outer");
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
    assert_eq!(free_names(&prep, pf, &pa), ["ext", "fetch", "iter"]);
    for bad in [
        "function f() { async function g(await) {} }",
        "function f() { function* g(yield) {} }",
    ] {
        assert!(parse_lazy(bad, 0).is_err(), "full should reject: {bad}");
        assert!(parse_lazy(bad, 1).is_err(), "preparse should reject: {bad}");
    }
}

#[test]
fn preparsed_labeled_loop_and_invalid_label_errors() {
    let src = "function f(n) { let s = 0; outer: for (let i = 0; i < n; i++) { inner: for (let j = 0; j < n; j++) { if (j === 1) continue outer; if (i === 2) break outer; s += ext; } } blk: { break blk; } return s; }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let pf = &prep.arena.functions[0];
    let ff = &full.arena.functions[0];
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    assert!(prep.arena.exprs.is_empty());
    assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
    assert_eq!(free_names(&prep, pf, &pa), ["ext"]);
    for bad in [
        "function f() { break missing; }",
        "function f() { continue missing; }",
        "function f() { blk: { continue blk; } }",
        "function f() { a: { a: while (1) {} } }",
        "function f() { a: { function g() { break a; } } }",
    ] {
        assert!(parse_lazy(bad, 0).is_err(), "full should reject: {bad}");
        assert!(parse_lazy(bad, 1).is_err(), "preparse should reject: {bad}");
    }
}

#[test]
fn preparsed_es6_class_method_keeps_constructor_eager() {
    let method_only = "class D { m(x) { let y = x + ext; return y * 2; } }";
    let (full_d, fa_d) = parse_lazy(method_only, 0).expect("full D");
    let (prep_d, pa_d) = parse_lazy(method_only, 1).expect("preparse D");
    assert_eq!(prep_d.arena.functions.len(), 1);
    assert!(prep_d.arena.exprs.is_empty());
    let pm = &prep_d.arena.functions[0];
    let fm = &full_d.arena.functions[0];
    assert!(pm.lazy.has(LazyBits::PREPARSED));
    assert!(pm.body.is_empty());
    assert_eq!(
        free_names(&prep_d, pm, &pa_d),
        free_names(&full_d, fm, &fa_d)
    );
    assert_eq!(free_names(&prep_d, pm, &pa_d), ["ext"]);

    for src in [
        "class C { constructor(v) { this.v = v; } m(x) { let y = x + ext; return y * 2; } }",
        "class E extends Base { constructor(v) { super(v); this.v = v; } m(x) { return x + ext; } }",
    ] {
        let (prep, pa) = parse_lazy(src, 1).expect(src);
        assert_eq!(prep.arena.functions.len(), 2, "{src}");
        let ctor = &prep.arena.functions[0];
        let method = &prep.arena.functions[1];
        assert!(!ctor.lazy.has(LazyBits::PREPARSED), "ctor eager: {src}");
        assert!(!ctor.body.is_empty(), "ctor body: {src}");
        assert!(
            method.lazy.has(LazyBits::PREPARSED),
            "method preparsed: {src}"
        );
        assert!(method.body.is_empty(), "method body empty: {src}");
        assert_eq!(free_names(&prep, method, &pa), ["ext"]);
    }
}

#[test]
fn preparsed_single_param_arrow_comment_and_newline_rejection() {
    let src = "function f() { const a = x /* c */ => x + ext; const b = y => y * 2; const c = async z => await z; return [a, b, c]; }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    let pf = &prep.arena.functions[0];
    let ff = full.arena.functions.last().expect("outer");
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    assert!(prep.arena.exprs.is_empty());
    assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
    assert_eq!(free_names(&prep, pf, &pa), ["ext"]);

    for bad in [
        "function f() { return x\n=> x + 1; }",
        "function f() { return x /*\n*/ => x + 1; }",
    ] {
        assert!(parse_lazy(bad, 0).is_err(), "full should reject: {bad}");
        assert!(parse_lazy(bad, 1).is_err(), "preparse should reject: {bad}");
    }
}

#[test]
fn preparsed_class_fields_and_static_block_zero_ast() {
    let src = "function outer(k) { class C { a; b = 1 + ext1; static s = ext2; [k] = this.b\n c = 3\n static { let t = ext3; this.ready = t; } m() { return this.b; } } return new C(); }";
    let (full, fa) = parse_lazy(src, 0).expect("full");
    let (prep, pa) = parse_lazy(src, 1).expect("preparse");
    assert_eq!(prep.arena.classes.len(), 0);
    assert_eq!(prep.arena.functions.len(), 1);
    assert!(prep.arena.exprs.is_empty());
    let pf = &prep.arena.functions[0];
    let ff = full.arena.functions.last().expect("outer");
    assert!(pf.lazy.has(LazyBits::PREPARSED));
    assert!(pf.body.is_empty());
    assert_eq!(free_names(&prep, pf, &pa), free_names(&full, ff, &fa));
    assert_eq!(free_names(&prep, pf, &pa), ["ext1", "ext2", "ext3"]);

    for bad in [
        "function f() { class C { constructor = 1; } }",
        "function f() { class C { static prototype = 1; } }",
        "function f() { class C { static { return 1; } } }",
    ] {
        assert!(parse_lazy(bad, 0).is_err(), "full should reject: {bad}");
        assert!(parse_lazy(bad, 1).is_err(), "preparse should reject: {bad}");
    }
}
