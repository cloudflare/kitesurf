// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `using` and `await using` parsing parity between the full parser and the preparser.
//! Covers `for` heads, `switch` clauses, nested blocks, modules and large lazy scripts.

use alloc::string::String;

use super::{parse_module_err, parse_module_ok};
use crate::atom::AtomTable;
use crate::parser::ast::{FunctionAst, LazyBits, Program};
use crate::parser::{parse_script_with_lazy, preparse::MIN_PREPARSE_SOURCE};

fn assert_both_ok(src: &str) {
    if let Err(err) = parse_script_with_lazy(src, &mut AtomTable::new(), false, true, 0) {
        panic!("full parse failed for {src:?}: {err:?}");
    }
    if let Err(err) = parse_script_with_lazy(src, &mut AtomTable::new(), false, true, 1) {
        panic!("preparse failed for {src:?}: {err:?}");
    }
}

fn assert_both_err(src: &str) {
    if parse_script_with_lazy(src, &mut AtomTable::new(), false, true, 0).is_ok() {
        panic!("expected full parse SyntaxError for {src:?}");
    }
    if parse_script_with_lazy(src, &mut AtomTable::new(), false, true, 1).is_ok() {
        panic!("expected preparse SyntaxError for {src:?}");
    }
}

fn named_function<'a>(program: &'a Program, atoms: &AtomTable, name: &str) -> &'a FunctionAst {
    program
        .arena
        .functions
        .iter()
        .find(|func| {
            func.name
                .is_some_and(|atom| atoms.resolve(atom) == Some(name))
        })
        .unwrap_or_else(|| panic!("missing function {name}"))
}

#[test]
fn for_using_of_disambiguation_matches_full_and_preparser() {
    let valid = [
        "function f() { for (using of [1, 2]) {} }",
        "function f() { for (using of x) {} }",
        "function f() { for (using of of) {} }",
        "function f() { for (using of (x)) {} }",
        "function f() { for (using of of [1]) {} }",
        "function f() { for (using of\n[1, 2]) {} }",
        "function f() { for (using of = null; false; ) {} }",
        "function f() { for (using of\n= null; false; ) {} }",
        "function f() { for (using of = null, y = null; false; ) {} }",
        "function f() { 'use strict'; for (using of [1, 2]) {} }",
        "function f() { 'use strict'; for (using of = null; false; ) {} }",
        "function f() { for (using \\u006ff of [null]) {} }",
        "function f() { for (using \\u006ff = null; false; ) {} }",
        "function f() { for (using [x] of [1]) {} }",
        "function f() { for (using in {}) {} }",
        "function f() { for (using using of [null]) {} }",
        "function f() { for (using x of [null]) {} }",
        "function f() { for (using x = null; false; ) {} }",
        "function f() { for (using x = (a in b); false; ) {} }",
        "async function f() { for await (using of [1, 2]) {} }",
        "async function f() { for await (using of of [1]) {} }",
        "async function f() { for await (using x of [null]) {} }",
    ];
    for src in valid {
        assert_both_ok(src);
    }
    let invalid = [
        "function f() { for (using of = 1 of [1]) {} }",
        "function f() { for (using of = 1 in x) {} }",
        "function f() { for (using of, x; ; ) {} }",
        "function f() { for (using of in {}) {} }",
        "function f() { for (using of of x) {} }",
        "function f() { for (using of of of [1]) {} }",
        "function f() { for (using of < 1; ; ) {} }",
        "function f() { for (using of.x; ; ) {} }",
        "function f() { for (using of[0]; ; ) {} }",
        "function f() { for (using of(1); ; ) {} }",
        "function f() { for (using\nof = null; false; ) {} }",
        "function f() { for (using\nx of [1]) {} }",
        "function f() { for (us\\u0069ng x of [1]) {} }",
        "function f() { for (using x o\\u0066 [1]) {} }",
        "function f() { for (using {x} of [1]) {} }",
        "function f() { for (using x in {}) {} }",
        "function f() { for (using x = 1 of [1]) {} }",
        "function f() { for (using x = 1 in y) {} }",
        "function f() { for (using x = a in b; false; ) {} }",
        "function f() { for (using x, y of [1]) {} }",
        "function f() { for (using x = null, y; false; ) {} }",
        "function f() { for (using x = null, {y} = {}; false; ) {} }",
        "function f() { for (using x = null, x = null; false; ) {} }",
        "function f() { for (using x of [null]) { var x = 1; } }",
        "function f() { for (using x = null; false; ) { var x = 1; } }",
        "function f() { for (using let of [null]) {} }",
        "function f() { for (using let = null; false; ) {} }",
        "async function f() { for (using await of [null]) {} }",
        "function f() { 'use strict'; for (using yield of [null]) {} }",
        "function* g() { for (using yield of [null]) {} }",
        "function f() { 'use strict'; for (using eval of [null]) {} }",
        "function f() { 'use strict'; for (using arguments of [null]) {} }",
        "async function f() { for await (using of = null; false; ) {} }",
    ];
    for src in invalid {
        assert_both_err(src);
    }
}

#[test]
fn for_await_using_matches_full_and_preparser() {
    let valid = [
        "async function f() { for (await using x of [null]) {} }",
        "async function f() { for (await using x = null; false; ) {} }",
        "async function f() { for (await using x = null, y = null; false; ) {} }",
        "async function f() { for (await using of of [null]) {} }",
        "async function f() { for (await using of = null; false; ) {} }",
        "async function f() { for await (await using x of [null]) {} }",
        "async function f() { for await (await using of of [null]) {} }",
        "function f() { for (await of [1]) {} }",
    ];
    for src in valid {
        assert_both_ok(src);
    }
    let invalid = [
        "function f() { for (await using x of [null]) {} }",
        "function f() { for (await using x = null; false; ) {} }",
        "function f() { for (await using of [null]) {} }",
        "function f() { for (await using of of [null]) {} }",
        "async function f() { for (await using of [null]) {} }",
        "async function f() { for await (await using of [null]) {} }",
        "async function f() { for (await using x in {}) {} }",
        "async function f() { for (await using of of in x) {} }",
        "async function f() { for (await using x = null, x = null; false; ) {} }",
        "async function f() { for (await using x of [null]) { var x = 1; } }",
        "async function f() { for (await using x = null; false; ) { var x = 1; } }",
        "async function f() { for (await\nusing x of [null]) {} }",
        "async function f() { for (await using\nx of [null]) {} }",
        "async function f() { for (aw\\u0061it using x of [null]) {} }",
        "async function f() { for (await us\\u0069ng x of [null]) {} }",
        "async function f() { for (await of [1]) {} }",
    ];
    for src in invalid {
        assert_both_err(src);
    }
}

#[test]
fn switch_using_cases_and_blocks_match_full_and_preparser() {
    let valid = [
        "function f() { switch (0) { case 0: { using x = null; break; } } }",
        "function f() { switch (0) { default: { using x = null; } } }",
        "function f() { switch (0) { case 0: { { using x = null; } } } }",
        "function f() { switch (0) { case 0: { switch (1) { case 1: { using x = null; } } } } }",
        "async function f() { switch (0) { case 0: { await using x = null; } } }",
        "function f() { switch (0) { case 0: for (using x of [null]) {} } }",
        "function f() { switch (0) { case 0: for (using x = null; false; ) {} } }",
        "async function f() { switch (0) { case 0: for (await using x of [null]) {} } }",
        "function f() { switch (0) { case 0: try { using x = null; } finally {} } }",
        "function f() { switch (0) { case 0: if (1) { using x = null; } } }",
        "function f() { switch (0) { case 0: function g() { using x = null; } } }",
        "function f() { switch (0) { case 0: class C { static { using x = null; } } } }",
        "function f() { switch (0) { case 0: using = 1; } }",
        "function f() { switch (0) { case 0: using\nx = 1; } }",
        "function f() { switch (0) { case 0: using: for (;;) break using; } }",
        "async function f() { switch (0) { case 0: await using; } }",
        "function f() { switch (0) { case 0: const x = 1; case 1: let y = 2; } }",
        "{ using x = null; }",
        "switch (0) { case 0: { using x = null; } }",
        "for (using x of [null]) {}",
        "for (using of [1, 2]) {}",
        "for (using of = null; false; ) {}",
        "class C { static { using x = null; } }",
    ];
    for src in valid {
        assert_both_ok(src);
    }
    let invalid = [
        "function f() { switch (0) { case 0: using x = null; } }",
        "function f() { switch (0) { default: using x = null; } }",
        "async function f() { switch (0) { case 0: await using x = null; } }",
        "async function f() { switch (0) { default: await using x = null; } }",
        "function f() { switch (0) { case 0: { switch (1) { case 1: using x = null; } } } }",
        "switch (0) { case 0: using x = null; }",
        "using x = null;",
        "function f() { if (1) using x = null; }",
        "function f() { a: using x = null; }",
    ];
    for src in invalid {
        assert_both_err(src);
    }
    for src in [
        "using x = null;",
        "await using x = null;",
        "switch (0) { case 0: { using x = null; } }",
        "switch (0) { case 0: { await using x = null; } }",
    ] {
        parse_module_ok(src);
    }
    for src in [
        "switch (0) { case 0: using x = null; }",
        "switch (0) { case 0: await using x = null; }",
    ] {
        parse_module_err(src);
    }
}

fn large_script() -> String {
    let mut script = " ".repeat(MIN_PREPARSE_SOURCE);
    script.push_str(concat!(
        "var log = [];\n",
        "function r(name) { return { [Symbol.dispose]() { log.push(name); } }; }\n",
        "function ofLoop() {\n",
        "  var own = [];\n",
        "  function add(name) { return { [Symbol.dispose]() { own.push(name); } }; }\n",
        "  var r1 = add('d1'), r2 = add('d2'), i = 0;\n",
        "  for (using x of [r1, r2]) { own.push('b' + (++i)); }\n",
        "  /* padding padding padding padding padding padding padding padding */\n",
        "  return own.join(',');\n",
        "}\n",
        "function classic() {\n",
        "  var own = [];\n",
        "  var r = { [Symbol.dispose]() { own.push('d'); } };\n",
        "  var i = 0;\n",
        "  for (using x = r; i < 1; i++) { own.push('b'); }\n",
        "  /* padding padding padding padding padding padding padding padding */\n",
        "  return own.join(',');\n",
        "}\n",
        "function exprOf() {\n",
        "  let using = 1;\n",
        "  var seen = [];\n",
        "  for (using of [2, 3]) { seen.push(using); }\n",
        "  /* padding padding padding padding padding padding padding padding */\n",
        "  return seen.join(',') + ':' + using;\n",
        "}\n",
        "function declOf() {\n",
        "  var own = [];\n",
        "  var r = { [Symbol.dispose]() { own.push('d'); } };\n",
        "  var i = 0;\n",
        "  for (using of = r; i < 1; i++) { own.push('b'); }\n",
        "  /* padding padding padding padding padding padding padding padding */\n",
        "  return own.join(',');\n",
        "}\n",
        "function sw() {\n",
        "  var own = [];\n",
        "  var r = { [Symbol.dispose]() { own.push('d'); } };\n",
        "  switch (0) { case 0: { using x = r; own.push('b'); break; } }\n",
        "  /* padding padding padding padding padding padding padding padding */\n",
        "  return own.join(',');\n",
        "}\n",
        "async function a() { for (await using x of [null]) {} }\n",
        "function sibling(v) {\n",
        "  /* padding padding padding padding padding padding padding padding */\n",
        "  return v + 1;\n",
        "}\n",
        "[ofLoop(), classic(), exprOf(), declOf(), sw(), sibling(41)].join('|')\n",
    ));
    script
}

#[test]
fn large_script_preparser_and_runtime_using_parity() {
    let src = large_script();
    let expected = "b1,d1,b2,d2|b,d|2,3:3|b,d|b,d|42";

    let mut atoms = AtomTable::new();
    let program =
        parse_script_with_lazy(&src, &mut atoms, false, true, 256).expect("parse large script");
    assert!(
        named_function(&program, &atoms, "exprOf")
            .lazy
            .has(LazyBits::PREPARSED)
    );
    assert!(
        named_function(&program, &atoms, "sibling")
            .lazy
            .has(LazyBits::PREPARSED)
    );

    let eager = crate::eval_fresh(&src).expect("eager");
    assert_eq!(eager, expected);

    let mut lazy = crate::Engine::new().expect("engine");
    lazy.realm_mut().vm.enable_lazy_compilation(256);
    assert_eq!(lazy.eval_script(&src).expect("lazy"), expected);

    let mut forced = crate::Engine::new().expect("engine");
    forced.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(forced.eval_script(&src).expect("forced"), expected);

    let throws = concat!(
        "(function() { try { var using = 1; var of = [42]; ",
        "for (using of of [1]) {} return 'no'; } catch (e) { return e.name; } })()",
    );
    assert_eq!(
        crate::eval_fresh(throws).expect("eager throws"),
        "TypeError"
    );
    let mut forced = crate::Engine::new().expect("engine");
    forced.realm_mut().vm.enable_lazy_compilation_forced();
    assert_eq!(
        forced.eval_script(throws).expect("forced throws"),
        "TypeError"
    );
}
