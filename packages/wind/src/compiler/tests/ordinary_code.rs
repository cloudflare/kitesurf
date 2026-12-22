// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Code without much arithmetic must not get longer for the sake of numeric code. These are the
//! loops of the small benchmarks and the methods that object-oriented programs call most.

use super::numeric_code::{ALL_ON, assert_round, body_named, ops_in};
use super::{compile_source, instruction_words};
use crate::compiler::bytecode::{
    ChunkBody, ExtOp, Opcode, decode_a, decode_b, decode_bx, decode_c, decode_op,
};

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
    let around = |body: &[Opcode]| [&[LtJmpFalse], body, &[UpdateNumericJmp]].concat();
    let cases: [(&str, &[Opcode]); 5] = [
        ("s += i & 1", &[BitAndImm, Add]),
        ("s += o.get(i)", &[Mov, Mov, CallMethodIc, Add]),
        ("if (o instanceof p) s++", &[Ext, JmpIfFalse, UpdateNumeric]),
        (
            "if (typeof o[i % 3] === 'object') s++",
            &[BinaryConst, GetElem, Ext, CmpConstJmp, UpdateNumeric],
        ),
        (
            "{ const { a, b, c } = o; s += a + b + c }",
            &[
                Mov, Ext, Ext, GetPropIc, Mov, GetPropIc, Mov, GetPropIc, Mov, Add, Add, Add,
            ],
        ),
    ];
    for (body, expected) in cases {
        let source = format!(
            "function f(o, p, n) {{ let s = 0; for (let i = 0; i < n; i++) {body}; return s }}"
        );
        assert_round(&source, &around(expected));
    }
    // An inner function could change `s` during the call, so the sum keeps the old value apart.
    // That copy was always there.
    let shared = "function f(o, n) { const g = () => 0; let s = 0;
        for (let i = 0; i < n; i++) s += o.get(i); return s }";
    assert_round(shared, &around(&[Mov, Mov, Mov, CallMethodIc, Add]));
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
