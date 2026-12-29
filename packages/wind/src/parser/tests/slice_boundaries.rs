// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Boundary tests for lexer jumps, seeks, and rewinds feeding `Parser::slice`.
//! Debug builds check UTF-8 and length bounds on every slice during full and lazy parsing.

use super::{parse_err, parse_ok};
use crate::atom::AtomTable;
use crate::parser::ast::{LazyBits, Program};
use crate::parser::{parse_script, parse_script_with_lazy};

fn parse_lazy(source: &str) -> Result<Program, crate::error::JsError> {
    parse_script_with_lazy(source, &mut AtomTable::new(), false, true, 1)
}

fn forced_engine() -> crate::Engine {
    let mut engine = crate::Engine::new().expect("engine");
    engine.realm_mut().vm.enable_lazy_compilation_forced();
    engine
}

fn assert_eval_both(source: &str, expected: &str) {
    assert_eq!(
        crate::eval_fresh(source).unwrap_or_else(|err| panic!("eager {source:?}: {err}")),
        expected
    );
    assert_eq!(
        forced_engine()
            .eval_script(source)
            .unwrap_or_else(|err| panic!("lazy {source:?}: {err}")),
        expected
    );
}

/// Exercises `pp_dot_chain_member` jumps and rewinds (`preparse/expr.rs:499,504`) and
/// `pp_regexp` / `parse_regexp_literal` seeks (`preparse/expr.rs:696`) beside UTF-8 and EOF.
#[test]
fn preparse_dot_chain_and_regexp_jumps_beside_utf8_and_eof() {
    let dot_src = concat!(
        "function f(o) {\n",
        "    const a = o.a.b/*é*/;\n",
        "    const b = o.aé + o.b\\u0063;\n",
        "    const c = o.k\u{2028}+ o.k\u{00A0};\n",
        "    const d = this.x.y + this.xé + this.z\\u0061;\n",
        "    const e = `é${o.a.b}😀${o.aé}`;\n",
        "    return [a, b, c, d, e].join('|');\n",
        "}\n",
        "f.call({ x: { y: 10 }, xé: 20, za: 30 }, { a: { b: 1 }, aé: 2, bc: 3, k: 4 })",
    );
    let dot_prog = parse_lazy(dot_src).expect("dot preparse");
    assert!(dot_prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert_eval_both(dot_src, "1|5|8|60|é1😀2");

    let rx_src = concat!(
        "function g(café) {\n",
        "    const r1 = /é😀/u;\n",
        "    const r2 = /=λ/g;\n",
        "    const r3 = /[/]é\\//i;\n",
        "    const r4 = /(?:日本語)+/u;\n",
        "    return [r1.test('é😀'), r2.test('=λ'), r3.test('/é/'), ",
        "r4.test('日本語'), café].join(',');\n",
        "}\n",
        "g('ok')",
    );
    let rx_prog = parse_lazy(rx_src).expect("regexp preparse");
    assert!(rx_prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert_eval_both(rx_src, "true,true,true,true,ok");

    for eof_case in [
        "const café = /é😀/u",
        "const λ = /=é/gu",
        "const ω = /é😀/u/*😀*/",
        "function f(){return /é😀/u}",
        "function f(){return /=λ/g}",
    ] {
        parse_ok(eof_case);
        parse_lazy(eof_case).unwrap_or_else(|err| panic!("lazy {eof_case:?}: {err}"));
    }
}

/// Exercises arrow, parenthesized, async, destructuring, preparse-fallback, label, `using`,
/// private-identifier, and template continuation rewinds beside multi-byte UTF-8 and EOF.
#[test]
fn preparse_rewinds_arrows_async_destructuring_and_lookaheads_beside_utf8() {
    let arrow_src = concat!(
        "function h(café) {\n",
        "    const a = (é = '😀', λ = `t${café}😀`) /*é*/ => é + λ;\n",
        "    const b = async (π) => π;\n",
        "    const c = async/*é*/(ω) => ω;\n",
        "    const d = (({ café: x = 1, [/*é*/'λ']: [y = 2] }) => x + y)",
        "({ café: 3, λ: [4] });\n",
        "    const e = (café/*é*/);\n",
        "    let u, v;\n",
        "    ({ é: u, λ: [v = 5] } = { é: '😀', λ: [] });\n",
        "    return [a(), typeof b, typeof c, d, e, u, v].join('|');\n",
        "}\n",
        "h('λ')",
    );
    parse_ok(arrow_src);
    parse_lazy(arrow_src).expect("arrow preparse");
    assert_eval_both(arrow_src, "😀tλ😀|function|function|7|λ|😀|5");

    let fallback_src = concat!(
        "function fallbackWith(o) {\n",
        "    const café = o.aé;\n",
        "    with (o) { return café + λ; }\n",
        "}\n",
        "fallbackWith({ aé: 'é', λ: '😀' })",
    );
    let fb_prog = parse_lazy(fallback_src).expect("fallback parse");
    assert!(!fb_prog.arena.functions[0].lazy.has(LazyBits::PREPARSED));
    assert_eval_both(fallback_src, "é😀");

    for ok_case in [
        "const async = 'é'; async + '😀'",
        "async\u{00A0}(café) => café",
        "async/*😀*/function café(){}",
        "café: λ: for (let i = 0; i < 1; i++) { break café; }",
        "café: { break café; }",
        "{ using café = null; }",
        "async function f() { await using λ = null; }",
        "for (using café of [null]) {}",
        "const café = `😀${'é'}λ${`nested😀${1}é`}日本語`",
    ] {
        parse_ok(ok_case);
        parse_lazy(ok_case).unwrap_or_else(|err| panic!("lazy {ok_case:?}: {err}"));
    }

    let priv_src = concat!(
        "class C { #café = 1; #λ() { return this.#café; } run() { return this.#λ(); } }\n",
        "new C().run()",
    );
    assert_eval_both(priv_src, "1");
}

/// Exercises `try_parse_const_number_array` seeks (`expr/number_array.rs:396`) and bailouts
/// right beside signed floats, hex, non-numeric UTF-8 tokens, comments, and EOF.
#[test]
fn number_array_seek_and_bailout_beside_utf8_and_eof() {
    for (src, expected_arrays) in [
        ("[1, -2, +3.5, 4]", 1usize),
        ("[-0, +0, .5, 1., 1e2, -1.5e-2, 0xff, -0x10,]", 1),
        ("[[1, -2], [+3.5, 0x10]]", 2),
        ("[1, 2, 3, 4]/é", 1),
    ] {
        let prog = parse_script(src, &mut AtomTable::new(), false)
            .unwrap_or_else(|err| panic!("{src:?}: {err}"));
        assert_eq!(prog.arena.const_arrays.len(), expected_arrays, "{src}");
    }

    let adjacent_utf8 = concat!(
        "const a = [1, -2, +3.5, 4]/*é😀*/;\n",
        "const café = [0, -0, .5, 1e2]\u{2028}",
        "const λ = [[1, 2], [-3, +4]]\u{00A0};\n",
        "[a.length, café.length, λ[1][0]].join(',')",
    );
    let prog = parse_script(adjacent_utf8, &mut AtomTable::new(), false).expect("adjacent");
    assert_eq!(prog.arena.const_arrays.len(), 4);
    assert_eval_both(adjacent_utf8, "4,4,-3");

    let mapped = "[1, 2, 3, 4].map(é => é + 1).join(',')";
    let mapped_prog = parse_script(mapped, &mut AtomTable::new(), false).expect("mapped");
    assert_eq!(mapped_prog.arena.const_arrays.len(), 1);
    assert_eval_both(mapped, "2,3,4,5");

    for (src, expected) in [
        ("[1, // café😀\n 2, 3, 4].join(',')", "1,2,3,4"),
        (
            "const café = 5; [1, -café, +2.5, 4].join(',')",
            "1,-5,2.5,4",
        ),
        ("[1, 2, 3, 'café😀'].join(',')", "1,2,3,café😀"),
        ("const café = 9; [[1, 2], [3, café]][1][1]", "9"),
    ] {
        let bail_prog = parse_script(src, &mut AtomTable::new(), false)
            .unwrap_or_else(|err| panic!("bailout {src:?}: {err}"));
        assert!(bail_prog.arena.const_arrays.is_empty(), "{src}");
        assert_eval_both(src, expected);
    }

    for bad in [
        "[1, 2, 3, 4é]",
        "[1, 2e+, 3, 4]",
        "[1, 2, 3, 4",
        "[[1, 2], [3, 4]",
        "[1, 2, 3, 4]/*😀",
        "[1, 2, 3, 4]; /é",
    ] {
        parse_err(bad);
        assert!(parse_lazy(bad).is_err(), "expected lazy err for {bad:?}");
    }
}

/// Verifies malformed and mid-token truncated UTF-8 inputs return `Err` cleanly in both full
/// and preparsed modes without triggering any `Parser::slice` debug assertion.
#[test]
fn malformed_and_truncated_utf8_scripts_return_err_without_slice_panic() {
    let malformed = [
        "café.",
        "o.aé.",
        "o.a\u{2028}.",
        "function f(o) { return o.aé",
        "function f(o) { return o.a.",
        "function f(o) { return o.a.b",
        "class C { #café",
        "class C { #",
        "class C { #😀 }",
        "\"café😀",
        "'λ\\",
        "\"é\\u",
        "\"é\\u{1F600",
        "function f() { return \"café😀",
        "`café😀",
        "`café${",
        "`café${1",
        "`café${1}λ",
        "`café\\",
        "function f() { return `café${x",
        "/café😀",
        "/=é",
        "/café\n/",
        "/café\u{2028}/",
        "/café/é",
        "/[café",
        "function f() { return /café😀",
        "function f() { return /=é",
        "/* café😀",
        "/* café *",
        "// café😀\n/",
        "function f() { /* é",
        "function f() { return (café =>",
        "function f() { return (café, λ) =>",
        "function f() { return async (café",
        "function f() { return async café =>",
        "function f() { ({ café: [λ = 1",
        "function f() { return (café",
        "[1, 2, 3, 4",
        "[1, 2, 3, 4] + é.",
        "[1, 2, 3, 4]; /é",
        "[1, 2, 3, 4] `é",
        "[[1, 2], [3, 4]",
        "😀",
        "const a = 😀;",
        "const \\u{110000} = 1;",
        "const a\\u00 = 1;",
        "function f() { return 😀; }",
    ];
    for bad in malformed {
        parse_err(bad);
        assert!(parse_lazy(bad).is_err(), "expected lazy err for {bad:?}");
    }

    let rich = concat!(
        "function f(o, café) { const a = [1, -2, +3.5, 4]/*😀*/; ",
        "const r = /=é/u; const g = async (λ = `k${o.aé}😀`) => ",
        "o.a.b + r.source + λ + a[0]; return g(café); }",
    );
    for (byte_idx, _) in rich.char_indices() {
        let prefix = &rich[..byte_idx];
        let _ = parse_script(prefix, &mut AtomTable::new(), false);
        let _ = parse_lazy(prefix);
    }
}
