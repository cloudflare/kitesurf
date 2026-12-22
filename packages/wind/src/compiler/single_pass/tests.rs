// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Single-pass compiler parity, verifier, and clean-bailout tests.

use core::num::NonZeroU32;

use super::try_compile_script_single_pass;
use crate::DefaultHost;
use crate::atom::AtomTable;
use crate::compiler::bytecode::{
    ChunkArena, ChunkBody, DEFINE_FUNCTION_NAME, ExtOp, Opcode, encode_abx,
};
use crate::compiler::{compile_script, verify_chunk};
use crate::heap::Heap;
use crate::parser::parse_script;
use crate::realm::Realm;
use crate::value::{ChunkId, Value};

mod comments;
mod full_compiler;
mod generated;
mod jumps;
mod operands;
mod redeclare;
mod root;
mod unresolved;

fn verify_all(chunks: &ChunkArena) {
    for index in 1..=chunks.len() {
        let raw = NonZeroU32::new(index as u32).expect("nonzero");
        let id = ChunkId::new(raw);
        let body = chunks
            .get(id)
            .and_then(|chunk| chunk.as_resident())
            .expect("resident chunk");
        verify_chunk(body).expect("emitted chunk must verify");
    }
}

fn show(vm: &crate::vm::Vm, value: Value) -> String {
    if let Some(int) = value.as_i32() {
        return format!("i{int}");
    }
    if value.is_f64() {
        return format!("f{:016x}", value.as_f64_unchecked().to_bits());
    }
    if let Some(flag) = value.as_bool() {
        return format!("b{flag}");
    }
    if value.is_undefined() {
        return "undefined".to_string();
    }
    if value.is_null() {
        return "null".to_string();
    }
    if let Some(id) = value.as_string() {
        return format!("s{}", vm.heap.strings.to_rust_string_lossy(id));
    }
    "other".to_string()
}

fn run_ast(source: &str) -> Result<String, String> {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let program = parse_script(source, &mut vm.atoms, false).map_err(|e| e.to_string())?;
    let id = compile_script(&program, &mut vm.heap, &mut vm.atoms, &mut vm.chunks, false)
        .map_err(|e| e.to_string())?;
    verify_all(&vm.chunks);
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let mut host = DefaultHost;
    match vm.execute_chunk(id, this, &[], &mut host) {
        Ok(value) => Ok(show(vm, value)),
        Err(error) => Err(format!("{:?}:{}", error.kind, error.message)),
    }
}

fn run_single(source: &str) -> Option<Result<String, String>> {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let result =
        try_compile_script_single_pass(source, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)?;
    let id = match result {
        Ok(id) => id,
        Err(error) => return Some(Err(error.to_string())),
    };
    verify_all(&vm.chunks);
    let this = vm
        .global_object
        .map_or(Value::UNDEFINED, Value::from_object);
    let mut host = DefaultHost;
    Some(match vm.execute_chunk(id, this, &[], &mut host) {
        Ok(value) => Ok(show(vm, value)),
        Err(error) => Err(format!("{:?}:{}", error.kind, error.message)),
    })
}

#[track_caller]
fn assert_parity(source: &str) {
    let expected = run_ast(source)
        .unwrap_or_else(|error| panic!("AST compile/run failed for {source}: {error}"));
    let actual = run_single(source)
        .unwrap_or_else(|| panic!("single-pass bailed on {source}"))
        .unwrap_or_else(|error| panic!("single-pass run failed for {source}: {error}"));
    assert_eq!(actual, expected, "mismatch for {source}");
}

#[test]
fn single_pass_matches_ast_across_expressions_and_loops() {
    for source in [
        "1 + 2 * 3",
        "(1 + 2) * 3 - 4 / 2",
        "let x = 5; x += 3; x * 2",
        "let x = 10; x -= 2; x %= 5; x",
        "var a = 1; { let a = 2; a; } a",
        "const W = 12; function f(x) { return x * W; } f(3)",
        "let s = 0; for (let i = 0; i < 10; i++) { if (i & 1) s += i; else s -= i; } s",
        "let i = 0; let n = 0; while (i < 5) { n += i; i++; } n",
        "let x = 3; let r = x > 2 ? (x < 5 ? 10 : 20) : 30; r",
        "let x = 0; let y = x || 7; y",
        "let x = 5; let y = x && 9; y",
        "const o = { a: 1, b: 2, sum: 0 }; o.sum = o.a + o.b; o.sum",
        "const a = [1, 2, 3]; a[0] + a[2]",
        "let s = 0; for (let i = 0; i < 10; i++) { if (i === 4) continue; if (i === 8) break; s += i; } s",
        "let x = 2; let y = 0; do { y += x; x--; } while (x > 0); y",
        "let t = 0; for (let i = 0; i < 3; i++) for (let j = 0; j < 2; j++) t += i * 2 + j; t",
    ] {
        assert_parity(source);
    }
}

#[test]
fn single_pass_matches_ast_for_functions_and_closures() {
    for source in [
        "function fib(n) { if (n < 2) return n; return fib(n - 1) + fib(n - 2); } fib(10)",
        "function counter() { let n = 0; return function () { n++; return n; }; } const c = counter(); c(); c()",
        "const add = (a, b) => a + b; const twice = (x) => x * 2; twice(add(3, 4))",
        "function outer(a) { return (b) => a + b; } outer(4)(5)",
        "const f = function (x) { return x + 1; }; f(41)",
        "typeof 1 === \"number\"",
        "const obj = { n: 3, m() { return 1; } }; 1",
    ] {
        if source.contains("m()") {
            // Object methods are outside the single-pass subset; bail cleanly.
            assert!(
                run_single(source).is_none(),
                "expected bailout for {source}"
            );
            let expected = run_ast(source).expect("AST run");
            assert!(!expected.is_empty());
            continue;
        }
        assert_parity(source);
    }
}

#[test]
fn const_stores_reach_the_checked_assignment_path() {
    for source in [
        "function f(a) { const x = a; x++; } f(1)",
        "function f(a) { const x = a; x = 3; } f(1)",
        "function f(a) { const x = a; function g() { x += 2; } g(); } f(1)",
        "const x = 1; x++",
    ] {
        let result = crate::eval_fresh(source).expect_err(source);
        assert_eq!(result.kind, crate::ErrorKind::TypeError, "{source}");
    }
}

#[test]
fn constant_subtraction_coerces_numbers_without_changing_addition() {
    for (source, expected) in [
        ("function f(x) { return x - 1; } f('5')", "i4"),
        ("function f(x) { x -= 2; return x; } f('5')", "i3"),
        ("function f(x) { return x -= -3; } f('5')", "i8"),
        ("function f(x) { return x + -1; } f('5')", "s5-1"),
        ("function f(x) { return x - 0; } f(-0)", "f8000000000000000"),
        (
            "function f(x) { return x + -0; } f(-0)",
            "f8000000000000000",
        ),
    ] {
        assert_parity(source);
        assert_eq!(run_ast(source).as_deref(), Ok(expected), "{source}");
    }
}

#[test]
fn single_pass_matches_ast_for_numeric_updates() {
    for (source, expected) in [
        (
            "var o = { p: BigInt(1) }; var k = 'p'; var a = o.p++; var b = ++o[k]; \
             String(a) + String(b) + typeof o.p",
            "s13bigint",
        ),
        (
            "var o = { s: '5' }; var r = o.s++; typeof r + r + o.s",
            "snumber56",
        ),
        ("var g = '5'; var r = g--; typeof r + r + g", "snumber54"),
        (
            "function f(x) { var old = x++; return typeof old + old + x; } f('5')",
            "snumber56",
        ),
        (
            "function f(x) { var old = x--; return typeof old + old + x; } f(BigInt(5))",
            "sbigint54",
        ),
        (
            "function f(x) { ++x; return typeof x + x; } f('5') + f(BigInt(5))",
            "snumber6bigint6",
        ),
        (
            "function f(x) { for (var i = 0; i < 1; x++) i++; return typeof x + x; } f('2')",
            "snumber3",
        ),
        (
            "function f(x) { x = x++; return typeof x + x; } f('5')",
            "snumber5",
        ),
    ] {
        assert_parity(source);
        assert_eq!(run_ast(source).as_deref(), Ok(expected), "{source}");
    }
}

#[test]
fn member_assignment_fixes_object_local_before_global_rhs() {
    let source = "function f() { var o = {}, other = {}, first = o, k = 'y'; \
        Object.defineProperty(globalThis, 'g', \
            { get: function () { o = other; return 5; }, configurable: true }); \
        o.x = g; o = first; o[k] = g; \
        return typeof other.x + typeof other.y + first.x + first.y; } f()";
    assert_parity(source);
    assert_eq!(run_ast(source).as_deref(), Ok("sundefinedundefined55"));
}

#[test]
fn element_updates_keep_the_converted_key_for_the_store() {
    let source = "var n = 0, o = { x: 3, y: 9 }; \
        var k = { toString: function () { n++; return n === 1 ? 'x' : 'y'; } }; \
        var a = o[k]++; var b = --o[k]; [a, b, n, o.x, o.y].join()";
    assert_parity(source);
    assert_eq!(run_ast(source).as_deref(), Ok("s3,8,2,4,8"));
}

#[test]
fn element_reads_reject_nullish_bases_before_key_conversion() {
    for expr in ["null[k]", "null[k]++", "null[k] += 2"] {
        let source = format!("var k = {{ toString: function () {{ throw 1; }} }}; {expr}");
        let error = run_single(&source).expect("single-pass").unwrap_err();
        assert!(error.starts_with("TypeError:"), "{expr}: {error}");
        assert!(run_ast(&source).unwrap_err().starts_with("TypeError:"));
    }
}

#[test]
fn object_literal_defines_properties_over_inherited_read_only_data() {
    let source = "var p = Object.freeze({ x: 1 }); \
        var o = { __proto__: p, x: 2 }; o.x + ':' + Object.keys(o).join()";
    assert_parity(source);
    assert_eq!(run_ast(source).as_deref(), Ok("s2:x"));
}

#[test]
fn object_literal_shorthand_is_not_a_prototype_setter() {
    let source = "var __proto__ = { x: 1 }, o = { __proto__ }; \
        [Object.keys(o).join(), Object.getPrototypeOf(o) === Object.prototype, o.x].join()";
    assert_parity(source);
    assert_eq!(run_ast(source).as_deref(), Ok("s__proto__,true,"));
}

#[test]
fn duplicate_proto_in_object_literal_bails() {
    for source in [
        "({__proto__: 1, __proto__: 2})",
        "({__proto__: 1, \"__proto__\": 2})",
        "({ \"__proto__\": 1, __proto__: 2, __proto__: 3})",
        "({a: {__proto__: 1, __proto__: 2}})",
    ] {
        assert!(run_single(source).is_none(), "{source}");
        let error = run_ast(source).unwrap_err();
        assert!(error.starts_with("SyntaxError:"), "{source}: {error}");
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::ErrorKind::SyntaxError, "{source}");
    }
    for (source, expected, evaluated) in [
        (
            "var o = {__proto__: 1, ['__proto__']: 2}; \
             Object.getPrototypeOf(o) === Object.prototype",
            "btrue",
            "true",
        ),
        (
            "var o = {['__proto__']: 1, __proto__: 2}; Object.keys(o).join()",
            "s__proto__",
            "__proto__",
        ),
        (
            "var __proto__ = 1, o = {__proto__, __proto__: 2}; o.__proto__",
            "i1",
            "1",
        ),
        (
            "var o = {__proto__: 1, get __proto__(){ return 1 }}; o.__proto__",
            "i1",
            "1",
        ),
        (
            "var o = {__proto__: 1, *__proto__(){}}; typeof o.__proto__",
            "sfunction",
            "function",
        ),
        (
            "var o = {__proto__: null}; Object.getPrototypeOf(o) === null",
            "btrue",
            "true",
        ),
    ] {
        assert_eq!(run_ast(source).as_deref(), Ok(expected), "{source}");
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(evaluated),
            "{source}"
        );
        if let Some(result) = run_single(source) {
            assert_eq!(result.as_deref(), Ok(expected), "{source}");
        }
    }
}

#[test]
fn object_literal_numeric_keys_format_like_es() {
    for (source, expected) in [
        ("Object.keys({1e21: 1})[0]", "s1e+21"),
        ("Object.keys({1e-7: 1})[0]", "s1e-7"),
        ("Object.keys({1e20: 1})[0]", "s100000000000000000000"),
        ("Object.keys({1e-6: 1})[0]", "s0.000001"),
        ("Object.keys({1e3000: 1})[0]", "sInfinity"),
        ("Object.keys({0.1: 1})[0]", "s0.1"),
        ("Object.keys({255: 1})[0]", "s255"),
        ("Object.keys({1.0: 1})[0]", "s1"),
        ("Object.keys({1e21: 1, 1: 2}).join()", "s1,1e+21"),
        ("({1e21: 1})['1e+21']", "i1"),
        ("({1e21: 1})['1000000000000000000000']", "undefined"),
    ] {
        assert_parity(source);
        assert_eq!(run_ast(source).as_deref(), Ok(expected), "{source}");
    }
}

#[test]
fn object_literal_converts_a_computed_key_before_its_value() {
    let source = "var log = '', k = { toString: function () { log += 'k'; return 'p'; } }; \
        var o = { [k]: (log += 'v', 2) }; log + o.p";
    assert_parity(source);
    assert_eq!(run_ast(source).as_deref(), Ok("skv2"));
}

#[test]
fn compound_member_assignment_converts_key_once_before_rhs() {
    let source = "var log = ''; var o = { p: 1 }; \
        var k = { toString: function () { log += 'k'; return 'p'; } }; \
        o[k] += (log += 'r', 2); log + o.p";
    assert_parity(source);
    assert_eq!(run_ast(source).as_deref(), Ok("skr3"));
}

const RELATIONAL_SETUP: &str = "var log = ''; \
    var a = { valueOf: function () { log += 'a'; return 1; } }; \
    var b = { valueOf: function () { log += 'b'; return 2; } }; \
    var l = { valueOf: function () { log += 'l'; throw 'L' + log; } }; \
    var r = { valueOf: function () { log += 'r'; throw 'R' + log; } }; ";

#[test]
fn relational_order_converts_the_left_operand_first() {
    let mut failures = Vec::new();
    for (body, expected) in [
        ("(a > b) + log", Ok("sfalseab")),
        ("(a >= b) + log", Ok("sfalseab")),
        ("(b > a) + log", Ok("strueba")),
        ("(b >= a) + log", Ok("strueba")),
        ("(a < b) + log", Ok("strueab")),
        ("(b <= a) + log", Ok("sfalseba")),
        ("(a > 1) + log", Ok("sfalsea")),
        ("(2 >= b) + log", Ok("strueb")),
        ("(a > b ? 'T' : 'F') + log", Ok("sFab")),
        ("var x = 'F'; if (b >= a) x = 'T'; x + log", Ok("sTba")),
        ("l > a", Err("Error:Ll")),
        ("l >= a", Err("Error:Ll")),
        ("a > r", Err("Error:Rar")),
        ("a >= r", Err("Error:Rar")),
        ("l > r", Err("Error:Ll")),
        ("l < r", Err("Error:Ll")),
        ("a <= r", Err("Error:Rar")),
    ] {
        let source = format!("{RELATIONAL_SETUP}{body}");
        let expected = expected.map(str::to_string).map_err(str::to_string);
        let single = run_single(&source);
        let ast = run_ast(&source);
        if single.as_ref() != Some(&expected) || ast != expected {
            failures.push(format!("{body}: single {single:?}, ast {ast:?}"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

const EQUALITY_SETUP: &str = "var log = '', s = Symbol(); \
    var o = { valueOf: function () { log += 'o'; return 1; } }; \
    var p = { valueOf: function () { log += 'p'; return 1; } }; \
    var t = { toString: function () { log += 't'; return 'x'; }, valueOf: null }; \
    var l = { valueOf: function () { log += 'l'; throw 'L' + log; } }; ";

const EQUALITY_CATCH: &str = "var e1 = {}, m = { valueOf: function () { throw e1; } }, r = []; \
    try { m == 1; } catch (e) { r.push(e === e1); } \
    try { 1 != m; } catch (e) { r.push(e === e1); } r.join()";

#[test]
fn loose_equality_coerces_once_and_propagates_errors() {
    let mut failures = Vec::new();
    for (body, expected) in [
        ("l == 1", Err("Error:Ll")),
        ("1 == l", Err("Error:Ll")),
        ("l != 'x'", Err("Error:Ll")),
        ("'x' != l", Err("Error:Ll")),
        ("l == true", Err("Error:Ll")),
        ("false != l", Err("Error:Ll")),
        ("s == l", Err("Error:Ll")),
        ("l != BigInt(1)", Err("Error:Ll")),
        ("(l == p) + log", Ok("sfalse")),
        ("(o == p) + log", Ok("sfalse")),
        ("(o != o) + log", Ok("sfalse")),
        ("(l == null) + log", Ok("sfalse")),
        ("(undefined != l) + log", Ok("strue")),
        ("(o == 1) + log", Ok("strueo")),
        ("(1 != o) + log", Ok("sfalseo")),
        ("(o == true) + log", Ok("strueo")),
        ("(o == BigInt(1)) + log", Ok("strueo")),
        ("(t == 'x') + log", Ok("struet")),
        ("(Object(s) == s) + log", Ok("strue")),
        ("(s == o) + log", Ok("sfalseo")),
    ] {
        let source = format!("{EQUALITY_SETUP}{body}");
        let expected = expected.map(str::to_string).map_err(str::to_string);
        let single = run_single(&source);
        let ast = run_ast(&source);
        if single.as_ref() != Some(&expected) || ast != expected {
            failures.push(format!("{body}: single {single:?}, ast {ast:?}"));
        }
    }
    let caught = run_ast(EQUALITY_CATCH);
    if caught.as_deref() != Ok("strue,true") {
        failures.push(format!("catch: {caught:?}"));
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[track_caller]
fn assert_bails(source: &str) {
    let mut atoms = AtomTable::new();
    let mut heap = Heap::new();
    let mut chunks = ChunkArena::new();
    chunks.push(ChunkBody::default());
    let outcome = try_compile_script_single_pass(source, &mut heap, &mut atoms, &mut chunks);
    assert!(outcome.is_none(), "expected clean bailout for {source}");
    assert_eq!(chunks.len(), 1, "bailout must not emit chunks for {source}");
}

#[test]
fn unary_operand_cannot_precede_exponentiation() {
    for source in [
        "var a = 1, b = 2; -a ** b",
        "var a = 1, b = 2; typeof a ** b",
        "var a = 1, b = 2; !a ** b",
        "var a = 1, b = 2; 2 * -a ** b",
        "var a = 1, b = 2; -a ** b ** 2",
        "var a = 1, b = 2; void a ** b",
        "var a = 1, b = 2; ~a ** b",
        "var a = 1, b = 2; +a ** b",
        "var a = 1, b = 2; if (!a ** b) 1;",
    ] {
        assert_bails(source);
        let error = run_ast(source).unwrap_err();
        assert!(error.starts_with("SyntaxError:"), "{source}: {error}");
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::ErrorKind::SyntaxError, "{source}");
    }
    for (source, expected) in [
        ("var a = 2, b = 3; (-a) ** b", "-8"),
        ("var a = 2, b = 3; -(a ** b)", "-8"),
        ("var a = 2, b = 3; a ** -b", "0.125"),
        ("2 ** 3 ** 2", "512"),
        ("var a = 2, b = 3; a++ ** b", "8"),
        ("var a = 2, b = 3; --a ** b", "1"),
        ("var a = 2, b = 3; 2 * (-a) ** b", "-16"),
        ("var a = 2, b = 3; a ** -b * 4", "0.5"),
    ] {
        assert_parity(source);
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(expected),
            "{source}"
        );
    }
}

#[test]
fn duplicate_simple_parameters_are_allowed_in_sloppy_functions() {
    for (source, expected) in [
        ("function f(a, a) { return a } ; f(1, 2)", "2"),
        (
            "async function f(a, a) { return a } ; var r; f(1, 2).then(function (v) { r = v; }); \
             ({ toString: function () { return '' + r; } })",
            "2",
        ),
        ("function* f(a, a) { yield a } ; f(1, 2).next().value", "2"),
        (
            "async function* f(a, a) { yield a } ; var r; \
             f(1, 2).next().then(function (s) { r = s.value; }); \
             ({ toString: function () { return '' + r; } })",
            "2",
        ),
        (
            "var f = async function (a, a) { return a }; var r; \
             f(1, 2).then(function (v) { r = v; }); \
             ({ toString: function () { return '' + r; } })",
            "2",
        ),
        (
            "var f = function* (a, a) { yield a }; f(1, 2).next().value",
            "2",
        ),
    ] {
        assert_bails(source);
        assert!(run_ast(source).is_ok(), "{source}");
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(expected),
            "{source}"
        );
    }
    for source in [
        "\"use strict\"; function f(a, a) {}",
        "function f(a, a) { \"use strict\"; }",
        "\"use strict\"; async function f(a, a) {}",
        "async function f(a, a) { \"use strict\"; }",
        "function* f(a, a) { \"use strict\"; }",
        "async function* f(a, a) { \"use strict\"; }",
        "function f(a, a = 1) {}",
        "async function f(a, a = 1) {}",
        "async function f({ a }, { a }) {}",
        "var f = (a, a) => a;",
        "var f = async (a, a) => a;",
        "var o = { m(a, a) {} };",
        "var o = { async m(a, a) {} };",
        "var o = { *m(a, a) {} };",
        "var o = { async *m(a, a) {} };",
        "class C { m(a, a) {} }",
        "class C { async m(a, a) {} }",
        "class C { *m(a, a) {} }",
        "class C { async *m(a, a) {} }",
    ] {
        assert_bails(source);
        let error = run_ast(source).unwrap_err();
        assert!(error.starts_with("SyntaxError:"), "{source}: {error}");
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::ErrorKind::SyntaxError, "{source}");
    }
}

#[test]
fn stacked_labels_apply_to_the_loop_they_precede() {
    for (source, expected) in [
        (
            "var n = 0; a: b: for (var i = 0; i < 3; i++) { \
             for (;;) { n++; continue a; } } n",
            "3",
        ),
        (
            "var n = 0; a: b: for (var i = 0; i < 3; i++) { \
             for (;;) { n++; continue b; } } n",
            "3",
        ),
        (
            "var n = 0, i = 0; a: b: while (i < 3) { i++; \
             for (;;) { n++; continue a; } } n",
            "3",
        ),
        (
            "var n = 0, i = 0; a: b: while (i < 3) { i++; \
             for (;;) { n++; continue b; } } n",
            "3",
        ),
        (
            "var n = 0, i = 0; a: b: do { i++; \
             for (;;) { n++; continue a; } } while (i < 3); n",
            "3",
        ),
        (
            "var n = 0, i = 0; a: b: do { i++; \
             for (;;) { n++; continue b; } } while (i < 3); n",
            "3",
        ),
        (
            "var n = 0; a: b: for (var k in { x: 1, y: 1, z: 1 }) { \
             for (;;) { n++; continue a; } } n",
            "3",
        ),
        (
            "var n = 0; a: b: for (var x of [1, 2, 3]) { \
             for (;;) { n++; continue b; } } n",
            "3",
        ),
        (
            "var n = 0, i = 0; a: b: c: while (i < 3) { i++; \
             for (;;) { n++; continue a; } } n",
            "3",
        ),
        (
            "var n = 0, i = 0; a: b: c: while (i < 3) { i++; \
             for (;;) { n++; continue b; } } n",
            "3",
        ),
        (
            "var n = 0, i = 0; a: b: c: while (i < 3) { i++; \
             for (;;) { n++; continue c; } } n",
            "3",
        ),
        ("var x = 0; a: b: while (1) { x = 3; break a; } x", "3"),
        ("var x = 0; a: b: while (1) { x = 3; break b; } x", "3"),
        ("var x = 0; a: { b: while (1) { x = 2; break a; } } x", "2"),
    ] {
        assert_bails(source);
        assert!(run_ast(source).is_ok(), "{source}");
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(expected),
            "{source}"
        );
    }
    let source = "a: { while (0) { continue a; } }";
    assert_bails(source);
    let error = run_ast(source).unwrap_err();
    assert!(error.starts_with("SyntaxError:"), "{source}: {error}");
    let error = crate::eval_fresh(source).expect_err(source);
    assert_eq!(error.kind, crate::ErrorKind::SyntaxError, "{source}");
}

#[test]
fn single_pass_bails_cleanly_on_unsupported_or_complex_syntax() {
    for source in [
        "with ({ a: 1 }) { a; }",
        "eval(\"1 + 1\")",
        "function* g() { yield 1; }",
        "class A extends Object {}",
        "const f = ({ a }) => a;",
        "`hello`",
        "try { 1; } catch (e) { 2; }",
        "for (const x of [1, 2]) x;",
        "x; let x = 1;",
        "function f() { return g(); } function g() { return 1; } f()",
        "let g = new.target;",
        "let x = 1; delete x;",
    ] {
        assert_bails(source);
    }
    assert_parity("({ a: 1 }).a");
}

/// Counts the naming ops that the single-pass compiler emits for `source`.
/// Every one costs a string load and a property definition per created closure.
fn naming_ops(source: &str) -> usize {
    let mut realm = Realm::new().expect("realm");
    let vm = &mut realm.vm;
    let first = vm.chunks.len() + 1;
    try_compile_script_single_pass(source, &mut vm.heap, &mut vm.atoms, &mut vm.chunks)
        .expect("single-pass")
        .expect("compile");
    let naming = encode_abx(
        Opcode::Ext,
        ExtOp::DefineDataProp as u8,
        DEFINE_FUNCTION_NAME,
    );
    (first..=vm.chunks.len())
        .filter_map(|raw| NonZeroU32::new(raw as u32))
        .filter_map(|raw| vm.chunks.get(ChunkId::new(raw))?.as_resident())
        .map(|body| body.code.iter().filter(|&&word| word == naming).count())
        .sum()
}

#[test]
fn single_pass_names_anonymous_functions_after_their_binding() {
    let mut failures = Vec::new();
    for (source, expected, ops) in [
        (
            "let a = () => 1, b = x => x, c = function () {}; [a.name, b.name, c.name].join()",
            "a,b,c",
            3,
        ),
        (
            "const a = (x) => { return x; }, b = function () {}; a.name + b.name",
            "ab",
            2,
        ),
        (
            "var a = () => 1, b = function () {}; a.name + b.name",
            "ab",
            2,
        ),
        (
            "function t() { let a = () => 1; const b = function () {}; var c = x => x; \
                return a.name + b.name + c.name; } t()",
            "abc",
            3,
        ),
        (
            "function t(p) { var v = 1; var v = () => 2; p = function () {}; \
                return v.name + p.name; } t()",
            "vp",
            2,
        ),
        (
            "function t() { for (let f = () => 1; f; ) return f.name; } t()",
            "f",
            1,
        ),
        (
            "function t() { let f = 0; const set = () => { f = () => 1; }; set(); \
                return f.name + set.name; } t()",
            "fset",
            2,
        ),
        ("var f = 0; f = () => 1; f.name", "f", 1),
        (
            "undeclared = function () {}; undeclared.name",
            "undeclared",
            1,
        ),
        ("var a, b; a = b = () => 1; a.name + b.name", "bb", 1),
        ("var f; (f = () => 1).name", "f", 1),
        (
            "let a = (() => 1), b = ( ( function () {} ) ), c = /* c */ (x => x /* d */); \
                a.name + b.name + c.name",
            "abc",
            3,
        ),
        (
            "function t(p) { p = ((() => 1)); return p.name; } t()",
            "p",
            1,
        ),
        (
            "var seen; Object.defineProperty(globalThis, 'g', \
                { set: function (f) { seen = f.name; } }); g = () => 1; seen",
            "g",
            1,
        ),
        (
            "let f = () => 1; let d = Object.getOwnPropertyDescriptor(f, 'name'); \
                [d.value, d.writable, d.enumerable, d.configurable].join()",
            "f,false,false,true",
            1,
        ),
        ("let f = () => () => 1; f.name + f().name", "f", 1),
    ] {
        let expected = Ok(format!("s{expected}"));
        let (single, ast) = (run_single(source), run_ast(source));
        let count = naming_ops(source);
        if single.as_ref() != Some(&expected) || ast != expected || count != ops {
            failures.push(format!("{source}: {single:?}, ast {ast:?}, {count} ops"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn single_pass_leaves_other_function_values_unnamed() {
    let mut failures = Vec::new();
    for (source, expected) in [
        ("let f = (0, function () {}); f.name", ""),
        ("let f = (0, () => 1); f.name", ""),
        ("var f; f = (0, () => 1); f.name", ""),
        ("let f = (() => () => 1)(); f.name", ""),
        ("let f = function () { return () => 1; }(); f.name", ""),
        ("let f = [() => 1][0]; f.name", ""),
        ("let f = 1 ? () => 1 : 0; f.name", ""),
        ("let f = 0 ? 1 : () => 1; f.name", ""),
        ("let f = 0 || (() => 1); f.name", ""),
        ("let f = 1 && function () {}; f.name", ""),
        ("let f = null ?? (() => 1); f.name", ""),
        (
            "function t(p) { p = p ? 0 : () => 1; return p.name; } t()",
            "",
        ),
        (
            "function t(p) { p = p || (() => 1); return p.name; } t()",
            "",
        ),
        (
            "var o = {}; o.f = () => 1; o['g'] = function () {}; o.f.name + o.g.name",
            "",
        ),
        ("function g() {} let f = g; f.name", "g"),
        ("let f = ''; f += () => 1; typeof f", "string"),
        ("(() => 1).name + (function () {}).name", ""),
    ] {
        let expected = Ok(format!("s{expected}"));
        let (single, ast) = (run_single(source), run_ast(source));
        let count = naming_ops(source);
        if single.as_ref() != Some(&expected) || ast != expected || count != 0 {
            failures.push(format!("{source}: {single:?}, ast {ast:?}, {count} ops"));
        }
    }
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn unsupported_named_evaluation_still_reaches_the_ast_compiler() {
    for (source, expected) in [
        ("let f = function own() {}; f.name", "own"),
        ("class A {} A.name", "A"),
        ("class A { constructor() {} } let B = A; B.name", "A"),
        (
            "function t() { class A { name() {} } return A.name; } t()",
            "A",
        ),
        ("let C = class {}; C.name", "C"),
        ("let C = class Own {}; C.name", "Own"),
        ("let C = class { static name = 'own'; }; C.name", "own"),
        (
            "let C = class { static name() { return 'own'; } }; C.name()",
            "own",
        ),
        (
            "class C { static name() { return 'own'; } } C.name()",
            "own",
        ),
        ("let f; f ??= () => 1; f.name", "f"),
        ("let f = 0; f ||= () => 1; f.name", "f"),
        ("let f = 1; f &&= () => 1; f.name", "f"),
        ("var f; (f) = () => 1; f.name", ""),
    ] {
        assert_bails(source);
        assert_eq!(
            crate::eval_fresh(source).as_deref(),
            Ok(expected),
            "{source}"
        );
    }
}

#[test]
fn single_pass_decodes_non_ascii_and_line_continuation_escapes() {
    for (source, expected) in [
        ("var s = \"\\\u{00e9}\"; s", "sé"),
        ("var s = \"\\\u{1f600}\"; s", "s😀"),
        ("var s = \"\\\u{fffd}\"; s", "s\u{fffd}"),
        ("var s = \"a\\\u{2028}b\"; s", "sab"),
        ("var s = \"a\\\u{2029}b\"; s", "sab"),
        ("var s = \"\\\u{2028}\"; s", "s"),
        ("var s = \"\\\\\u{00e9}\"; s", "s\\é"),
        ("var s = \"a\u{2028}b\"; s", "sa\u{2028}b"),
        ("var s = \"\\0\"; s", "s\0"),
    ] {
        assert_eq!(run_single(source).unwrap().unwrap(), expected, "{source:?}");
        assert_eq!(run_ast(source).unwrap(), expected, "{source:?}");
    }
    for source in [
        "var r = /a\\\n/;",
        "var r = /a\\\r/;",
        "var r = /a\\\u{2028}/;",
        "var r = /a\\\u{2029}/;",
        "var r = /a\u{2028}b/;",
        "var r = /a\u{2029}b/;",
        "var r = /a\\\\\u{2028}/;",
    ] {
        assert_bails(source);
        assert!(run_ast(source).is_err(), "{source:?}");
    }
    assert_parity("var r = /a\\é/; r.source");
    assert_eq!(
        run_single("var r = /a\\é/; r.source").unwrap().unwrap(),
        "sa\\é"
    );
    assert!(run_single("var s = `a\\é`;").is_none());
    assert!(run_single("var \\u0061 = 1;").is_none());
}

#[test]
fn octal_escapes_reach_the_ast_compiler() {
    for (text, expected) in [
        ("\\033[1m", "4:27"),
        ("\\101", "1:65"),
        ("\\08", "2:0"),
        ("\\00", "1:0"),
    ] {
        let source = format!("var s = '{text}'; s.length + ':' + s.charCodeAt(0)");
        assert_bails(&source);
        assert_eq!(
            crate::eval_fresh(&source).as_deref(),
            Ok(expected),
            "{source}"
        );
    }
}

#[test]
fn single_pass_bailout_falls_back_to_ast_cleanly() {
    let source = "let a = 1; with ({ a: 2 }) { a; }";
    assert!(run_single(source).is_none());
    assert!(run_ast(source).is_ok());
}

#[test]
fn block_vars_stay_in_single_pass_until_read_outside_the_block() {
    assert_parity(
        "(() => { var s = 0; for (var i = 0; i < 3; i++) { var t = i * 2; s += t; } return s + i; })()",
    );
    assert_parity(
        "(() => { var s = 0; if (s == 0) { var a = 1; s += a; } else { var a = 2; s += a; } return s; })()",
    );
    for source in [
        "(() => { if (0) { var a = 1; } return a; })()",
        "(() => { if (0) var a = 1; return 1; })()",
        "(() => { if (1) { var a = 1; } var a; return a; })()",
        "(() => { if (1) { var a = 1; let f = () => a; } return 1; })()",
    ] {
        assert!(run_single(source).is_none(), "{source}");
    }
}

#[test]
fn block_let_conflicts_with_var_from_a_nested_block() {
    for source in [
        "{ { var q; } let q = 1; }",
        "{ { var q; } const q = 1; }",
        "{ { var q; } let q; }",
        "{ var q; } let q = 1;",
        "function f(){ { var q; } let q = 1; }",
        "{ let q = 1; { var q; } }",
        "{ { var q; } } let q = 1;",
        "{ var q; { var q; } let q = 1; }",
        "function f(){ { var q; } q; let q = 1; }",
    ] {
        assert!(run_single(source).is_none(), "{source}");
        let error = run_ast(source).unwrap_err();
        assert!(error.starts_with("SyntaxError:"), "{source}: {error}");
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, crate::ErrorKind::SyntaxError, "{source}");
    }
    for source in [
        "{ var q; { let q = 1; } }",
        "{ var q; } { let q = 1; }",
        "{ var q = 1; { let q = 2; } }",
        "{ { var q; } } { let q = 1; }",
    ] {
        let script = format!("{source} 'ok'");
        assert_eq!(run_single(&script), Some(Ok("sok".to_string())), "{source}");
        assert_eq!(run_ast(&script).as_deref(), Ok("sok"), "{source}");
        assert_eq!(crate::eval_fresh(&script).as_deref(), Ok("ok"), "{source}");
    }
}
