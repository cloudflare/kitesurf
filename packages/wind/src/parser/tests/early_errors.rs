// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Early errors and parser depth/stack-overflow negative controls.

use super::{parse_err, parse_ok, parse_ok_strict, parse_program};

#[test]
fn duplicate_lexical_bindings_and_var_conflicts() {
    for source in [
        "let x; let x;",
        "let x; var x;",
        "var x; let x;",
        "const a = 1, a = 2;",
        "class C {} let C;",
        "{ let x; var x; }",
        "{ let x; { var x; } }",
        "function f(a) { let a; }",
        "function f() { let x; { var x; } }",
        "try {} catch (e) { let e; }",
        "try {} catch ({ a, a }) {}",
        "switch (x) { case 1: let a; case 2: let a; }",
        "for (let x = 0; x < 1; x++) { var x; }",
        "for (const x of y) { var x; }",
        "let let = 1;",
        "const let = 1;",
        "for (let let of y) {}",
    ] {
        parse_err(source);
    }
    for source in [
        "var a, a;",
        "function f(a) { var a; }",
        "{ let x; } var x;",
        "function f(a) { { let a; } }",
        "{ function f() {} function f() {} }",
        "function f() { let x; } function g() { let x; }",
        "try {} catch (e) { var e; }",
        "for (let x = 0; x < 1; x++) {}",
        "let x; { let x; }",
    ] {
        parse_ok(source);
    }
}

#[test]
fn early_errors_are_found_at_any_depth() {
    let wrap = |inner: &str| format!("x = [f(a => ({{ m() {{ return `${{{inner}}}` }} }}))];");
    for inner in [
        "function () { let a; let a; }",
        "function (a) { let a; }",
        "() => { { let a; var a; } }",
        "() => { switch (1) { case 1: let a; default: let a; } }",
        "() => { for (let a of b) { var a; } }",
        "() => { try {} catch ([a, a]) {} }",
        "() => { 'use strict'; { function g() {} function g() {} } }",
        "class { static { let a; let a; } }",
        "class { static { { var a; let a; } } }",
        "() => { try {} catch ({ a }) { { var a; } } }",
        "class { m() { this.#a; } }",
        "class { #a; m() { return class { m() { #b in o; } } } }",
        "{ a = 1 }",
        "[{ b: { a = 1 } }]",
        "{ __proto__: 1, '__proto__': 2 }",
        "({ a: { b = 1 } } = o, { c = 1 })",
    ] {
        parse_err(&wrap(inner));
    }
    for inner in [
        "() => { { function g() {} function g() {} } }",
        "function (a) { var a; { let a; } }",
        "() => { try {} catch (a) { { var a; } } }",
        "class { static { function g() {} var g; function g() {} } }",
        "class { #a; m() { return class { m() { #a in o; } } } }",
        "{ __proto__: 1, ['__proto__']: 2, __proto__() {} }",
        "({ a: { b = 1 }, __proto__: c, __proto__: d } = o)",
        "({ a = 1 }) => a",
    ] {
        parse_ok(&wrap(inner));
    }
    let names: Vec<String> = (0..40).map(|index| format!("a{index}")).collect();
    let names = names.join(", ");
    parse_ok(&format!("{{ let {names}; }} {{ var {names}; let b; }}"));
    parse_err(&format!("{{ let {names}; let a7; }}"));
    parse_err(&format!("{{ var {names}; let b, a7; }}"));
}

#[test]
fn strict_mode_parameters_and_bindings() {
    for source in [
        "function f(a, a) { \"use strict\"; }",
        "function f(a = 1, a) {}",
        "function f(a = 1) { \"use strict\"; }",
        "function f({ a, a }) {}",
        "(a, a) => a;",
        "\"use strict\"; async function f(a, a) {}",
        "async function f(a, a) { \"use strict\"; }",
        "var f = async (a, a) => a;",
        "({ m(a, a) {} });",
        "({ async m(a, a) {} });",
        "({ *m(a, a) {} });",
        "\"use strict\"; function f(eval) {}",
        "\"use strict\"; function f(arguments) {}",
        "\"use strict\"; var eval;",
        "\"use strict\"; let yield;",
        "\"use strict\"; var static;",
        "\"use strict\"; with (x) {}",
    ] {
        parse_err(source);
    }
    for source in [
        "function f(a, a) {}",
        "async function f(a, a) {}",
        "function* g(a, a) {}",
        "async function* g(a, a) {}",
        "function f(a) { \"use strict\"; }",
        "var eval;",
        "var yield;",
        "function f(let) {}",
        "async function f() { await 1; }",
        "function* g() { yield 1; yield* x; }",
        "class C { m() { var await; } }",
    ] {
        parse_ok(source);
    }
    parse_ok_strict("\"use strict\"; function f(a) { return a; }");
    assert!(parse_program("\"use strict\"; var eval;", false).is_err());
    assert!(parse_program("function f(eval) { \"use strict\"; }", false).is_err());
}

#[test]
fn duplicate_proto_and_object_properties() {
    for source in [
        "({ __proto__: 1, __proto__: 2 });",
        "({ __proto__: 1, \"__proto__\": 2 });",
        "({ \"__proto__\": 1, __proto__: 2 });",
        "({ __proto__: 1, __proto__: 2 } = o);",
        "({ a: { __proto__: 1, __proto__: 2 } });",
    ] {
        parse_err(source);
    }
    for source in [
        "({ __proto__: 1, [\"__proto__\"]: 2 });",
        "({ __proto__: 1, __proto__() {} });",
        "({ __proto__, __proto__ });",
        "({ __proto__: 1, m() {} });",
        "({ get x() {}, set x(v) {} });",
        "({ __proto__: x, __proto__: y } = o);",
        "({ a: { __proto__: x, __proto__: y } } = o);",
        "([{ __proto__: x, __proto__: y }] = o);",
    ] {
        parse_ok(source);
    }
}

#[test]
fn await_and_yield_contexts() {
    for source in [
        "function f() { await 1; }",
        "function f() { yield 1; }",
        "async function f(await) {}",
        "function* g(yield) {}",
        "async function f() { await; }",
        "\"use strict\"; var yield = 1;",
        "async () => { await; }",
        "async () => { await await; }",
    ] {
        parse_err(source);
    }
    for source in [
        "async function f() { await 1; }",
        "function* g() { const x = yield 1; yield* x; }",
        "function f() { var await = 1; }",
        "function f() { var yield = 1; }",
        "function f() { return; }",
        "async function f() { await x; }",
        "async () => await x;",
    ] {
        parse_ok(source);
    }
}

#[test]
fn function_name_contexts() {
    for source in [
        r"(function* yield() {})",
        r"(async function await() {})",
        r"async function f() { function await() {} }",
        r"function* g() { function yield() {} }",
        r#"function* yield() { "use strict"; }"#,
        r#"function f() { "use strict"; function* yield() {} }"#,
    ] {
        parse_err(source);
    }
    for source in [
        "function* yield() {}",
        "async function await() {}",
        "function f() { function* yield() {} }",
        r#"function f() { "use strict"; async function await() {} }"#,
        r"function* \u0079ield() {}",
        "async function* yield() {}",
    ] {
        parse_ok(source);
    }
}

#[test]
fn break_continue_and_labels() {
    for source in [
        "break;",
        "continue;",
        "break missing;",
        "continue missing;",
        "while (1) { continue; } switch (x) { case 1: continue; }",
        "label: { continue label; }",
        "a: { a: while (1) {} }",
        "function f() { break; }",
        "label: { break label; } break label;",
    ] {
        parse_err(source);
    }
    for source in [
        "while (1) break;",
        "do { continue; } while (0);",
        "for (;;) break;",
        "switch (x) { case 1: break; default: break; }",
        "label: while (1) { continue label; break label; }",
        "outer: inner: for (;;) { break outer; continue outer; }",
        "label: { break label; }",
        "label: while (1) {} label: while (1) {}",
        "while (1) { function f() { return; } }",
    ] {
        parse_ok(source);
    }
}

#[test]
fn directive_prologue_strict_escapes() {
    for source in [
        r#"function f() { "\1"; "use strict"; }"#,
        r#"(function () { "\052"; "use strict"; });"#,
        r#"function f() { "\8"; "use strict"; }"#,
        r#"function f() { "\01"; "use strict"; }"#,
    ] {
        parse_err(source);
    }
    for source in [
        r#"function f() { "\1"; 0; "use strict"; }"#,
        r#"function f() { "\0"; "use strict"; }"#,
        r#"{ "use strict"; } with ({}) {}"#,
        r#"function f() { { "\1"; "use strict"; } }"#,
        r#"function f() { 5; "\145"; function g() { "use strict"; } }"#,
    ] {
        parse_ok(source);
    }
}

#[test]
fn let_declaration_across_newline() {
    for source in [
        "let\nlet;",
        "let\nlet = 1;",
        "async function f() { let\nawait 0; }",
        "function* g() { let\nyield 0; }",
        "let let = 1;",
    ] {
        parse_err(source);
    }
    for source in [
        "let\nx = 1;",
        "let\nx;",
        "let\n;",
        "let\n{a} = obj;",
        "let\n[a] = arr;",
        "if (false) let\n{}",
        "if (false) let\nx = 1;",
    ] {
        parse_ok(source);
    }
}

#[test]
fn for_await_requires_for_of() {
    for source in [
        "async function* g() { for await (;;) ; }",
        "async function* g() { for await (a = 0;;) ; }",
        "async function g() { for await (a in null) ; }",
        "function f() { for await (;;) ; }",
    ] {
        parse_err(source);
    }
    for source in [
        "async function* g() { for await (const x of y) {} }",
        "async function* g() { for await (a of []) ; }",
    ] {
        parse_ok(source);
    }
}

#[test]
fn deep_nesting_returns_syntax_error_without_overflow() {
    let parens = format!("{}1{}", "(".repeat(1000), ")".repeat(1000));
    assert!(parse_program(&parens, false).is_err());
    let braces = format!("{}1{}", "{{".repeat(500), "}}".repeat(500));
    assert!(parse_program(&braces, false).is_err());
    let brackets = format!("{}1{}", "[".repeat(1000), "]".repeat(1000));
    assert!(parse_program(&brackets, false).is_err());
    let unary = format!("{}1", "!".repeat(1000));
    assert!(parse_program(&unary, false).is_ok());
    let unary_too_long = format!("{}1", "!".repeat(1025));
    assert!(parse_program(&unary_too_long, false).is_err());
    let calls = format!("{}1{}", "f(".repeat(1000), ")".repeat(1000));
    assert!(parse_program(&calls, false).is_err());
    let ok = format!("{}1{}", "(".repeat(20), ")".repeat(20));
    parse_ok(&ok);
}

#[test]
fn deeply_nested_blocks_track_vars_without_rewalking() {
    for depth in [10_000usize, 100_000] {
        let source = format!("{}1{}", "{".repeat(depth), "}".repeat(depth));
        for strict in [false, true] {
            assert!(parse_program(&source, strict).is_err());
        }
    }
    let depth = 200;
    let wrap = |prefix: &str, inner: &str| {
        format!("{prefix}{}{inner}{}", "{".repeat(depth), "}".repeat(depth))
    };
    parse_err(&wrap("let x; ", "var x;"));
    parse_ok(&wrap("let x; ", "var y;"));
    parse_ok_strict(&wrap("let x; ", "var y;"));
    parse_err(&wrap("", "let x; var x;"));
    let statements = "var b; ".repeat(200);
    parse_err(&wrap("let b; ", &statements));
    parse_ok(&wrap("let a; ", &format!("{statements}var c;")));
}

#[test]
fn asm_script_goals_and_statement_contexts() {
    parse_ok("let x = 1; let;");
    parse_err("if (x) let y = 1;");
    parse_err("if (x) const y = 1;");
    parse_err("if (x) class C {}");
    parse_err("\"use strict\"; if (x) function f() {}");
    parse_ok("if (x) var y = 1;");
    parse_ok("if (x) function f() {}");
    parse_ok("if (x) y = 1;");
    parse_ok("while (x) { let y = 1; }");
    parse_err("return 1;");
    parse_err("throw\n1;");
    parse_ok("throw 1;");
    parse_ok("throw x;\ny;");
    parse_ok("function f() { return\n1; }");
    parse_err("function f() { 'use strict'; with (x) {} }");
}
