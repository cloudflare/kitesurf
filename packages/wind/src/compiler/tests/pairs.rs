// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Two reads or two moves in a row run as one step. Nothing may depend on whether they did.

use super::compile_source;
use crate::compiler::bytecode::{Opcode, decode_op};
use crate::compiler::instruction_words;
use crate::value::ChunkId;

fn check(source: &str) {
    let source = format!("(() => {{ {source} }})()");
    let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
    assert_eq!(result, "true", "{source}");
}

fn ops(source: &str) -> Vec<Opcode> {
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = (1..=chunks.len())
        .filter_map(|index| {
            let raw = core::num::NonZeroU32::new(index as u32)?;
            chunks.get(ChunkId::new(raw))?.as_resident()
        })
        .find(|body| atoms.resolve(body.name) == Some("f"))
        .expect("f");
    let mut ops = Vec::new();
    let mut pc = 0;
    while pc < body.code.len() {
        ops.push(decode_op(body.code[pc]));
        pc += instruction_words(body.code[pc]);
    }
    ops
}

#[test]
fn neighbors_of_one_kind_become_pairs() {
    assert_eq!(
        ops("function f(a) { return a.b.c.d }"),
        [
            Opcode::GetPropPair,
            Opcode::GetPropIc,
            Opcode::GetPropIc,
            Opcode::Return
        ]
    );
    assert!(ops("function f(a, b) { return a.x + b.x }").contains(&Opcode::GetPropPair));
    assert!(!ops("function f(a) { return a.x + 1 }").contains(&Opcode::GetPropPair));
}

#[test]
fn chained_reads_behave_like_single_ones() {
    for source in [
        "const f = (o) => o.a.b.c.d; const o = { a: { b: { c: { d: 1 } } } };
            for (let i = 0; i < 5; i++) if (f(o) !== 1) return i;
            o.a.b.c = { x: 0, d: 2 }; const second = f(o); o.a = { y: 0, b: { c: { d: 3 } } };
            return second === 2 && f(o) === 3",
        "const log = []; const f = (o) => o.a.b; f({ a: { b: 1 } }); f({ a: { b: 1 } });
            const inner = { get b() { log.push('b'); return 2 } }, outer = { get a() { log.push('a'); return inner } };
            return f(outer) === 2 && f({ a: inner }) === 2 && log.join() === 'a,b,b'",
        "class P { get two() { return 2 } three() { return 3 } } const f = (o) => o.p.two + o.p.three();
            const o = { p: new P }; for (let i = 0; i < 5; i++) if (f(o) !== 5) return false; return true",
        "const f = (o) => o.a.length; return [[1, 2], 'abc', { length: 7 }, new Uint8Array(4), [1]].map((a) => f({ a })).join() === '2,3,7,4,1'",
        "const f = (x, y) => x.v - y.v, a = { v: 5 }, b = { v: 3 }; f(a, b); f(a, b); return f(a, b) === 2 && f(b, a) === -2 && f(a, { w: 0, v: 1 }) === 4",
        "const f = (c, o) => { let r = 0; if (c) r = o.a; const s = o.b; return r + ':' + s }; const o = { a: 1, b: 2 };
            for (let i = 0; i < 4; i++) if (f(i % 2, o) !== (i % 2 ? '1:2' : '0:2')) return false; return true",
        "const f = (o) => { let a = o; a = a.next; a = a.next; a = a.next; return a.v }; const l = { next: { next: { next: { v: 9 } } } }; l.next.next.next.next = l; f(l); return f(l) === 9",
    ] {
        check(source);
    }
}

#[test]
fn errors_name_the_read_that_failed() {
    let source = "const f = (o) => o.first.second.third;
        const good = { first: { second: { third: 1 } } }; f(good); f(good);
        const messages = [];
        for (const o of [undefined, {}, { first: {} }, { first: null }, good])
            try { messages.push(f(o)) } catch (e) { messages.push(e.message.match(/'(\\w+)'/)[1]) }
        return messages.join() === 'first,second,third,second,1'";
    check(source);
}

#[test]
fn moves_keep_their_order() {
    for source in [
        "let a = 1, b = 2, c = 3; for (let i = 0; i < 4; i++) { const t = a; a = b; b = c; c = t } return [a, b, c].join() === '2,3,1'",
        "let a = 1, b = 2; [a, b] = [b, a]; [a, b] = [b, a]; [a, b] = [b, a]; return a === 2 && b === 1",
        "function f(x, y, z) { const p = x, q = y, r = z; x = r; y = p; z = q; return [x, y, z, p, q, r].join() } return f(1, 2, 3) === '3,1,2,1,2,3'",
        "const g = (...a) => a.join(); function f(a, b) { return g(b, a, b, a) + g(a, a) } return f(1, 2) === '2,1,2,11,1'",
        "let a = 0, b = 1; const next = () => { const t = b; b = a + b; a = t; return a }; let s = []; for (let i = 0; i < 8; i++) s.push(next()); return s.join() === '1,1,2,3,5,8,13,21'",
    ] {
        check(source);
    }
}
