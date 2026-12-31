// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Code without much arithmetic must not get longer for the sake of numeric code. These are the
//! loops of the small benchmarks and the methods that object-oriented programs call most.

use alloc::{format, vec};
use alloc::string::String;
use std::println;

use super::numeric_code::{ALL_ON, assert_round, body_named, ops_in};
use super::{compile_source, instruction_words};
use crate::compiler::bytecode::{
    ChunkBody, ExtOp, Opcode, decode_a, decode_b, decode_bx, decode_c, decode_op,
};
use crate::eval_fresh;
use crate::value::ChunkId;

fn function(source: &str) -> ChunkBody {
    let source = format!("[...[]]; {source}");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    body_named(&chunks, &atoms, "f").clone()
}

/// One line for each instruction: where it is, its name and operands, and its second word. What
/// two builds print for a program shows how the changes between them affect it.
fn listing(body: &ChunkBody) -> String {
    let mut lines = format!("{} registers\n", body.max_regs);
    let mut pc = 0;
    while let Some(&word) = body.code.get(pc) {
        let op = decode_op(word);
        let name = match ExtOp::from_byte(decode_a(word)).filter(|_| op == Opcode::Ext) {
            Some(ext) => format!("{ext:?} {}", decode_bx(word)),
            None => format!(
                "{op:?} {} {} {}",
                decode_a(word),
                decode_b(word),
                decode_c(word)
            ),
        };
        let words = instruction_words(word);
        let second = body.code.get(pc + 1).filter(|_| words == 2);
        let second = second.map_or(String::new(), |second| format!(" {second:#x}"));
        lines += &format!("{pc:4} {name}{second}\n");
        pc += words;
    }
    lines
}

/// Pass the source as `--test_env=WIND_SOURCE=...`, and `print_bytecode`, `--ignored` and
/// `--nocapture` as one `--test_arg` each.
#[test]
#[ignore = "prints the bytecode of a program for people to read"]
fn print_bytecode() {
    let source = std::env::var("WIND_SOURCE").expect("WIND_SOURCE");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    for index in 1..=chunks.len() as u32 {
        let id = core::num::NonZeroU32::new(index).map(crate::value::ChunkId::new);
        if let Some(body) = id.and_then(|id| chunks.get(id)?.as_resident()) {
            let name = atoms.resolve(body.name).unwrap_or("(no name)");
            println!("{name}: {}", listing(body));
        }
    }
}

#[test]
fn counted_loops_have_nothing_but_their_body_and_two_instructions() {
    use Opcode::*;
    let around = |body: &[Opcode]| [body, &[StepLtJmp]].concat();
    let cases: [(&str, &[Opcode]); 5] = [
        ("s += i & 1", &[BitAndImm, Add]),
        ("s += o.get(i)", &[Mov, Mov, CallMethodIc, Add]),
        ("if (o instanceof p) s++", &[Ext, JmpIfFalse, UpdateNumeric]),
        (
            "if (typeof o[i % 3] === 'object') s++",
            &[BinaryConst, GetElem, CmpPrimJmp, UpdateNumeric],
        ),
        (
            "{ const { a, b, c } = o; s += a + b + c }",
            &[
                Mov, CmpPrimJmp, Ext, GetPropIc, Mov, GetPropIc, Mov, GetPropIc, Mov, Add, Add, Add,
            ],
        ),
    ];
    for (body, expected) in cases {
        let source = format!(
            "function f(o, p, n) {{ let s = 0; for (let i = 0; i < n; i++) {body}; return s }}"
        );
        assert_round(&source, &around(expected));
    }
    // An inner function that does not mention `s` cannot change it during the call.
    // Only a closure referencing `s` keeps the extra copy of the old sum.
    let uncaptured = "function f(o, n) { const g = () => 0; let s = 0;
        for (let i = 0; i < n; i++) s += o.get(i); return s }";
    assert_round(uncaptured, &around(&[Mov, Mov, CallMethodIc, Add]));
    let shared = "function f(o, n) { const g = () => (s = 1); let s = 0;
        for (let i = 0; i < n; i++) s += o.get(i); return s }";
    assert_round(shared, &around(&[Mov, Mov, Mov, CallMethodIc, Add]));
    let uncaptured_prop = concat!(
        "function f(o, n) { const g = () => 0; let s = 0; ",
        "for (let i = 0; i < n; i++) s += o.p; return s }"
    );
    assert_round(uncaptured_prop, &around(&[GetPropIc, Add]));
    let shared_prop = concat!(
        "function f(o, n) { let s = 0; for (let i = 0; i < n; i++) s += o.p; ",
        "const g = () => (s = 1); return s }"
    );
    assert_round(shared_prop, &around(&[Mov, GetPropIc, Add]));
}

#[test]
fn loops_over_method_calls_copy_only_receivers_and_arguments() {
    use Opcode::*;
    let execute = "function f() { for (var i = 0; i < this.size(); i++) {
        var c = this.constraintAt(i); c.execute() } }";
    let expected = [
        Mov,
        CallMethodIc,
        LtJmpFalse,
        Mov,
        Mov,
        CallMethodIc,
        Mov,
        Mov,
        CallMethodIc,
        UpdateNumericJmp,
    ];
    assert_round(execute, &expected);
    let propagate = "function f(todo, mark) { while (todo.size() > 0) {
        var d = todo.removeFirst(); if (d.mark == mark) return false; d.recalculate() } }";
    let expected = [
        Mov,
        CallMethodIc,
        Mov,
        GetPropIc,
        CmpJmp,
        LoadPrim,
        Return,
        Mov,
        CallMethodIc,
        Mov,
        CallMethodIc,
        CmpImmJmp,
    ];
    assert_round(propagate, &expected);
}

#[test]
fn short_methods_do_only_what_they_say() {
    use Opcode::*;
    let product = [GetPropIc, GetPropIc, Mul];
    let dot = [&product[..], &product, &[Add], &product, &[Add, Return]].concat();
    for (source, expected) in [
        (
            "(index) { return this.elms[index] }",
            vec![GetPropIc, GetElem, Return],
        ),
        (
            "() { return this.elms.length }",
            vec![GetPropIc, GetPropIc, Return],
        ),
        (
            "(a) { this.a = a; this.b = 1 }",
            vec![SetPropIc, LoadSmi, SetPropIc, Return],
        ),
        (
            "(w) { return this.x * w.x + this.y * w.y + this.z * w.z }",
            dot,
        ),
        (
            "() { this.red = this.red > 0 ? (this.red > 1 ? 1 : this.red) : 0 }",
            vec![
                GetPropIc, CmpImmJmp, GetPropIc, CmpImmJmp, LoadSmi, Jmp, GetPropIc, Jmp, LoadSmi,
                SetPropIc, Return,
            ],
        ),
    ] {
        let body = function(&format!("function f{source}"));
        let ops = ops_in(&body, 0..body.code.len());
        assert!(!ALL_ON || ops == expected, "{source}: {}", listing(&body));
    }
}

#[test]
fn recursive_arrow_and_function_bindings_skip_tdz_and_keep_real_tdz() {
    use Opcode::*;
    let source = "[...[]]; (() => { const fib = (n) => \
        (n < 2 ? n : fib(n - 1) + fib(n - 2)); return fib; })()";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let fib = (1..=chunks.len() as u32)
        .filter_map(|raw| Some(ChunkId::new(core::num::NonZeroU32::new(raw)?)))
        .filter_map(|id| chunks.get(id)?.as_resident())
        .find(|body| atoms.resolve(body.property_name()) == Some("fib"))
        .expect("fib chunk");
    let ops = ops_in(fib, 0..fib.code.len());
    let expected = vec![
        LtJmpFalseImm,
        Return,
        GetUpval,
        UpdateNumeric,
        Call,
        GetUpval,
        UpdateNumeric,
        Call,
        Add,
        Return,
    ];
    assert!(!ALL_ON || ops == expected, "fib ops: {ops:?}");
    let cases = [
        (
            "(() => { const fib = (n) => \
             (n < 2 ? n : fib(n - 1) + fib(n - 2)); return fib(10); })()",
            "55",
        ),
        (
            "(() => { let f = function (n) { return n < 2 ? n : \
             f(n - 1) + f(n - 2); }; return f(10); })()",
            "55",
        ),
        (
            "(() => { const f = (x = f) => x; return f() === f; })()",
            "true",
        ),
        (
            "(() => { try { const f = () => g(), x = f(), g = () => f(); \
             return 'ok'; } catch (e) { return e.name; } })()",
            "ReferenceError",
        ),
        (
            "(() => { try { const x = f(); const f = () => f; return 'ok'; } \
             catch (e) { return e.name; } })()",
            "ReferenceError",
        ),
        (
            "(() => { try { return evil(); function evil() { return f; } \
             const f = () => f; } catch (e) { return e.name; } })()",
            "ReferenceError",
        ),
        (
            "(() => { try { const f = (() => f)(); return 'ok'; } \
             catch (e) { return e.name; } })()",
            "ReferenceError",
        ),
        (
            "(() => { Object.defineProperty(Function.prototype, Symbol.dispose, { \
             configurable: true, get() { return this(); } }); try { \
             { using f = () => f; } return 'ok'; } catch (e) { return e.name; } \
             finally { delete Function.prototype[Symbol.dispose]; } })()",
            "ReferenceError",
        ),
    ];
    for (source, expected) in cases {
        let got = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(got, expected, "{source}");
    }
}

#[test]
fn conditional_returns_preserve_finally_and_iter_results() {
    let cases = [
        (
            "(() => { let log = ''; function f(x) { try { return x ? 1 : 2; } \
             finally { log += 'F'; } } \
             return f(true) + ':' + f(false) + ':' + log; })()",
            "1:2:FF",
        ),
        (
            "(() => { function chain(n) { return n === 0 ? 0 : n === 1 ? 1 : \
             n === 2 ? 2 : n === 3 ? 3 : 9; } \
             return [0, 1, 2, 3, 4].map(chain).join(','); })()",
            "0,1,2,3,9",
        ),
        (
            "(() => { function left(a, b) { return a ? (b ? 1 : 2) : 3; } \
             return [left(1, 1), left(1, 0), left(0, 1)].join(','); })()",
            "1,2,3",
        ),
        (
            "(() => { const it = { [Symbol.iterator]() { let i = 0; \
             return { next() { return i >= 3 ? { value: undefined, done: true } : \
             { value: i++, done: false }; } }; } }; return [...it].join(','); })()",
            "0,1,2",
        ),
    ];
    for (source, expected) in cases {
        let got = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(got, expected, "{source}");
    }
}

#[test]
fn immediate_subtraction_separates_bigint_updates_from_sub() {
    let cases = [
        (
            "(() => { let x = 10n; try { return x - 1; } \
             catch (e) { return e.name; } })()",
            "TypeError",
        ),
        (
            "(() => { let x = 10n; try { return x - 2; } \
             catch (e) { return e.name; } })()",
            "TypeError",
        ),
        (
            "(() => { let x = 10n; try { x = x - 1; return x; } \
             catch (e) { return e.name; } })()",
            "TypeError",
        ),
        (
            "(() => { let x = 10n; try { x -= 2; return x; } \
             catch (e) { return e.name; } })()",
            "TypeError",
        ),
        (
            "(() => { let x = 10n; let y = x--; return y + ':' + x; })()",
            "10:9",
        ),
        (
            "(() => { let s = 0n; for (let i = 0n; i < 4n; i++) s += i; \
             return String(s); })()",
            "6",
        ),
        (
            "(() => { let x = { valueOf() { return 10n; } }; \
             try { return x - 1; } catch (e) { return e.name; } })()",
            "TypeError",
        ),
        (
            "(() => { let x = { valueOf() { return '10'; } }; \
             return (x - 1) + ':' + (x - 2) + ':' + (x - 128) + ':' + (x - (-127)); })()",
            "9:8:-118:137",
        ),
        (
            "(() => { let x = -2147483648; let y = 2147483647; \
             return (x - 1) + ':' + (y - (-1)) + ':' + Object.is(-0 - 0, -0); })()",
            "-2147483649:2147483648:true",
        ),
        (
            "(() => { let x = 10n; for (let i = 0; i < 1; i++) { \
             try { let y = x - 1; return y; } catch (e) { return e.name; } } })()",
            "TypeError",
        ),
    ];
    for (source, expected) in cases {
        let got = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(got, expected, "{source}");
    }
}

#[test]
fn per_local_privacy_keeps_save_when_later_closure_or_class_field_mutates_local() {
    let cases = [
        (
            "(() => { let s = 0, g; const o = { get(i) { return g ? g() : i; } }; \
             for (let i = 0; i < 3; i++) { s += o.get(i); \
             if (!g) g = () => { s = 100; return 1; }; } return s; })()",
            "2",
        ),
        (
            "(() => { let s = 1; class C { x = (s = 10, 2); } \
             s += new C().x; return s; })()",
            "3",
        ),
    ];
    for (source, expected) in cases {
        let got = eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(got, expected, "{source}");
    }
}
