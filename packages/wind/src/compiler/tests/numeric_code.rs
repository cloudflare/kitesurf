// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Numeric code runs as few instructions as it can, and every shortcut gives the result that the
//! operators give one by one.

use super::*;
use alloc::format;
use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::compiler::bytecode::{
    BinaryConstOp, ChunkBody, CompareTest, Opcode, decode_c, decode_imm8, decode_op, decode_sbx,
    decode_sjx, encode_abc, encode_abx,
};
use crate::tuning;

pub(super) fn body_named<'a>(
    chunks: &'a ChunkArena,
    atoms: &AtomTable,
    name: &str,
) -> &'a ChunkBody {
    (1..=chunks.len() as u32)
        .filter_map(|raw| chunks.get(ChunkId::new(core::num::NonZeroU32::new(raw)?)))
        .filter_map(|chunk| chunk.as_resident())
        .find(|body| atoms.resolve(body.name) == Some(name))
        .unwrap_or_else(|| panic!("chunk named {name} not found"))
}

fn jump_target(body: &ChunkBody, pc: usize) -> Option<usize> {
    let word = body.code[pc];
    let distance = match decode_op(word) {
        Opcode::Jmp => decode_sjx(word) + 1,
        Opcode::JmpIfFalse | Opcode::JmpIfTrue => i32::from(decode_sbx(word)) + 1,
        Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
            i32::from(decode_imm8(word)) + 1
        }
        Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp
        | Opcode::CmpJmp
        | Opcode::CmpImmJmp
        | Opcode::CmpPrimJmp
        | Opcode::InstanceOfJmp => ((body.code[pc + 1] << 8) as i32 >> 8) + 2,
        Opcode::StepLtJmp => i32::from(decode_imm8(word)),
        _ => return None,
    };
    usize::try_from(pc as i64 + i64::from(distance)).ok()
}

#[test]
fn leading_dot_decimals_that_the_fast_scanner_cannot_take_use_the_reader() {
    let cases = [
        (".12345678912345678", "0.12345678912345678"),
        (".12345678912345678e2", "12.345678912345678"),
        (".1_25", "0.125"),
        ("(.5).toString()", "0.5"),
    ];
    for (expression, expected) in cases {
        let script = format!("String({expression})");
        assert_eq!(eval_both(&script), expected, "{script}");
    }
    assert_eq!(
        eval_both("new Function('return .12345678912345678')()"),
        "0.12345678912345678"
    );
    assert_eq!(eval_both("eval('.1_25')"), "0.125");
}

pub(super) fn ops_in(body: &ChunkBody, range: core::ops::Range<usize>) -> Vec<Opcode> {
    let mut ops = Vec::new();
    let mut pc = range.start;
    while pc < range.end {
        ops.push(decode_op(body.code[pc]));
        pc += instruction_words(body.code[pc]);
    }
    ops
}

/// Returns the instructions of one round of the innermost loop, which is the first one in the
/// code that ends with a jump back.
pub(super) fn round(source: &str) -> Vec<Opcode> {
    let source = format!("[...[]]; {source}");
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let body = body_named(&chunks, &atoms, "f");
    verify_chunk(body).expect("verify");
    let mut pc = 0;
    while pc < body.code.len() {
        if let Some(target) = jump_target(body, pc)
            && target <= pc
        {
            return ops_in(body, target..pc + 1);
        }
        pc += instruction_words(body.code[pc]);
    }
    panic!("no loop in {source}");
}

/// Exact sequences are those of the code with every switch on. A build with one of them off emits
/// other code, and only the tests of results and of the switches themselves apply to it.
pub(super) const ALL_ON: bool = tuning::MANY_LOCALS
    && tuning::LOOP_AT_END
    && tuning::COMPARISONS
    && tuning::WRAPPED_SUMS
    && tuning::INTEGER_FACTS;

pub(super) fn assert_round(source: &str, expected: &[Opcode]) {
    let ops = round(source);
    if ALL_ON {
        assert_eq!(ops, expected, "{source}");
    }
}

/// Runs every body in a function with private locals and in one that has an inner function, whose
/// locals any call might change.
fn check(cases: &[(&str, &str)]) {
    let mut failures = Vec::new();
    for (body, expected) in cases {
        for shared in ["", "const unused = () => 0; "] {
            let source = format!("[...[]]; (function () {{ {shared}{body} }})()");
            match crate::eval_fresh(&source) {
                Ok(got) if got == *expected => {}
                Ok(got) => failures.push(format!("{source}: got {got:?}, expected {expected:?}")),
                Err(error) => failures.push(format!("{source}: error {error}")),
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[test]
fn a_relaxation_step_reads_its_neighbours_in_one_instruction_each() {
    let source = "function f(x, x0, a, invC, width, cur, last, next) {
        var lastX = x[cur]; ++cur;
        for (var i = 1; i <= width; i++)
            lastX = x[cur] = (x0[cur] + a * (lastX + x[++cur] + x[++last] + x[++next])) * invC; }";
    let expected = [
        Opcode::LeJmpFalse,
        Opcode::Mov,
        Opcode::GetElem,
        Opcode::GetElemAt,
        Opcode::Add,
        Opcode::GetElemAt,
        Opcode::Add,
        Opcode::GetElemAt,
        Opcode::Add,
        Opcode::Mul,
        Opcode::Add,
        Opcode::Mul,
        Opcode::SetElem,
        Opcode::UpdateNumericJmp,
    ];
    assert_round(source, &expected);
}

#[test]
fn a_gradient_step_writes_through_the_index_it_steps() {
    let source = "function f(u, v, p, div, h, width, size) {
        for (var j = 1; j <= width; j++) {
            var row = j * size, cur = row, next = row + 1, prev = row - 1;
            for (var i = 1; i <= width; i++) {
                div[++cur] = h * (u[++next] - u[++prev]);
                p[cur] = 0; v[cur] -= h; } } }";
    let expected = [
        Opcode::LeJmpFalse,
        Opcode::GetElemAt,
        Opcode::GetElemAt,
        Opcode::Sub,
        Opcode::Mul,
        Opcode::SetElemAt,
        Opcode::LoadSmi,
        Opcode::SetElem,
        Opcode::GetElemRef,
        Opcode::Sub,
        Opcode::SetElem,
        Opcode::UpdateNumericJmp,
    ];
    assert_round(source, &expected);
}

#[test]
fn a_multiply_and_add_loop_copies_nothing() {
    let source = "function f(i, x, w_array, this_array, j, c, n) {
        var xl = x & 0x3fff, xh = x >> 14;
        while (--n >= 0) {
            var l = this_array[i] & 0x3fff; var h = this_array[i++] >> 14; var m = xh * l + h * xl;
            l = xl * l + ((m & 0x3fff) << 14) + w_array[j] + c;
            c = (l >> 28) + (m >> 14) + xh * h;
            w_array[j++] = l & 0xfffffff; } return c }";
    let ops = round(source);
    if !ALL_ON {
        return;
    }
    assert_eq!(ops.len(), 23, "{ops:?}");
    assert!(!ops.contains(&Opcode::Mov) && !ops.contains(&Opcode::Jmp));
    let last = [Opcode::SetElemAt, Opcode::UpdateNumeric, Opcode::CmpImmJmp];
    assert_eq!(ops[20..], last);
}

#[test]
fn compiled_c_code_needs_one_instruction_for_each_step() {
    let sum = "function f(h, p, n) { p = p | 0; n = n | 0; var s = 0;
        do { s = s + (h[p >> 2] | 0) | 0; p = p + 4 | 0; n = n - 1 | 0 } while ((n | 0) != 0);
        return s | 0 }";
    let expected = [
        Opcode::GetElemAt,
        Opcode::AddWrap,
        Opcode::AddWrap,
        Opcode::AddWrap,
        Opcode::CmpImmJmp,
    ];
    assert_round(sum, &expected);
    let copy = "function f(h, p, q, end) { p = p | 0; q = q | 0; end = end | 0;
        while (true) { if (p >>> 0 >= end >>> 0) break;
            h[q + 4 >> 2] = h[p + 8 >> 2] | 0; p = p + 4 | 0; q = q + 4 | 0 } }";
    let expected = [
        Opcode::CmpJmp,
        Opcode::Jmp,
        Opcode::GetElemAt,
        Opcode::SetElemAt,
        Opcode::AddWrap,
        Opcode::AddWrap,
        Opcode::Jmp,
    ];
    assert_round(copy, &expected);
}

#[test]
fn loops_test_at_their_end_unless_the_step_jumps_as_well() {
    let step = "function f(a, n) { for (var i = 0; i < n; i++) a[i] = n }";
    let expected = [Opcode::SetElem, Opcode::StepLtJmp];
    assert_round(step, &expected);
    let walk = "function f(n) { while (n !== null) n = n.next }";
    assert_round(walk, &[Opcode::GetPropIc, Opcode::CmpPrimJmp]);
    let double = "function f(a, n) { for (var i = 1; i < n; i *= 2) a[i] = n }";
    let expected = [Opcode::SetElem, Opcode::MulImm, Opcode::CmpJmp];
    assert_round(double, &expected);
}

#[test]
fn flags_and_counters_of_an_emulator_need_no_constant_registers() {
    let source = "[...[]]; function f(o) { o.pc = (o.pc + 1) & 0xFFFF; o.zero = (o.b == 0);
        o.carry = o.sum > 0xFFFF; o.irq |= 4; o.ticks += 1; o.steps++ }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = body_named(&chunks, &atoms, "f");
    let ops = ops_in(body, 0..body.code.len());
    if !ALL_ON {
        return;
    }
    let get_set = |op| [Opcode::GetPropIc, op, Opcode::SetPropIc];
    let expected: Vec<Opcode> = [
        Opcode::AddWrap,
        Opcode::BinaryConst,
        Opcode::BinaryConst,
        Opcode::BitOrImm,
        Opcode::AddIntImm,
        Opcode::BinaryConst,
    ]
    .into_iter()
    .flat_map(get_set)
    .chain([Opcode::Return])
    .collect();
    assert_eq!(ops, expected);
}

/// `ID` becomes a call that hides the operand from the compiler, or nothing. The call computes
/// what the operators mean, so both must agree for all operands.
const FORMS: [&str; 44] = [
    "ID(a + b) | 0",
    "ID(a - b) | 0",
    "ID(a + b) & 255",
    "ID(a - b) & 2147483647",
    "ID(a + b) & 1",
    "ID(a + 1) | 0",
    "ID(a - 1) | 0",
    "ID(a + 32767) | 0",
    "ID(a - 32767) & 65535",
    "ID(a + 40000) | 0",
    "ID(a + -32768) | 0",
    "ID(a - 32768) & 255",
    "ID(a - -7) | 0",
    "ID(a - a) & 65535",
    "ID(a + 0.5) | 0",
    "ID(a >>> 0) < ID(b >>> 0) ? 1 : 2",
    "ID(a >>> 0) <= ID(b >>> 0) ? 1 : 2",
    "ID(a >>> 0) > ID(b >>> 0) ? 1 : 2",
    "ID(a >>> 0) >= ID(b >>> 0) ? 1 : 2",
    "ID(a >>> 0) >= 6 ? 1 : 2",
    "!(ID(a >>> 0) < 65535) ? 1 : 2",
    "ID(a | 0) == ID(b | 0) ? 1 : 2",
    "o[ID(a + 1)]",
    "o[ID(a - 1)]",
    "o[ID(a >> 1)]",
    "o[ID(ID(a + 2) >> 1)]",
    "o[ID(ID(a - 2) >> 31)]",
    "o[ID(a | 0)]",
    "o[ID(ID(a + 3) | 0)]",
    "ID(o[a]) | 0",
    "ID(o[ID(a >> 1)]) | 0",
    "ID(o[ID(ID(a + 1) | 0)]) | 0",
    "a == ID(0)",
    "a != ID(5)",
    "a == ID(null)",
    "a != ID(true)",
    "a === ID(-1)",
    "a !== ID(1.5)",
    "a > ID(1)",
    "a >= ID(-1)",
    "a < ID(1.5)",
    "ID(5) > a",
    "ID(1.5) >= a",
    "ID(3) != a",
];

#[test]
fn fused_operators_agree_with_single_ones() {
    // Zeal collects before every allocation and is too slow for all values. Every fifth is a
    // number, a string, an object and a BigInt.
    let step = if cfg!(feature = "gc_zeal") { 5 } else { 1 };
    for form in FORMS {
        let (fused, single) = (form.replace("ID", ""), form.replace("ID", "id"));
        let source = format!(
            "[...[]]; const id = (x) => x, bad = [];
             const values = [0, 1, -1, 5, 255, '7', 65536, 2147483647, -2147483648, 4294967295,
                 {{ valueOf() {{ return 3 }} }}, 1e20, 1.5, -0.5, NaN, 2n, Infinity, -0, 'x', '',
                 null, undefined, true, Symbol('s'), -2147483647, 1, 2]
                 .filter((_, i) => i % {step} === 0);
             const objects = [[1.5, 'x', , 7], new Int32Array([3, -4, 5]),
                 new Uint32Array(4).fill(-1), 'text', new Proxy({{}}, {{ get: (_, key) => String(key) }})];
             const fused = (o, a, b) => {fused}, single = (o, a, b) => {single};
             const run = (f, ...args) => {{
                 try {{ return f(...args) }} catch (e) {{ return e.name }}
             }};
             for (const o of objects) for (const a of values)
                 for (const b of [a, 1, -1, '2', null]) {{
                     const [x, y] = [run(fused, o, a, b), run(single, o, a, b)];
                     if (!Object.is(x, y)) bad.push([a, b, x, y].map(String).join('/'));
                 }}
             bad.slice(0, 5).join(' ')"
        );
        let result = crate::eval_fresh(&source).unwrap_or_else(|error| error.to_string());
        assert_eq!(result, "", "{form}");
    }
}

#[test]
fn computed_indices_reach_the_same_element() {
    check(&[
        (
            "let a=[10,20,30,40],i=1; return [a[i+1],a[i-1],a[i>>1],a[(i+5)>>1],a[i|0],a[++i],\
             a[i++],a[--i],a[i--],i].join()",
            "30,10,10,40,20,30,30,30,30,1",
        ),
        (
            "let o={'51':'s','4':'n','25':'q'},k='5'; return o[k+1]+o[k-1]+o[(k+1)>>1]",
            "snq",
        ),
        (
            "let o={5:'a',6:'b'},k='5'; const x=o[k++]; return x+typeof k+k",
            "anumber6",
        ),
        (
            "let o={1:'a',2:'b'},k=1n; const x=o[k++]; return x+typeof k+o[k]+o[--k]",
            "abigintba",
        ),
        (
            "let o={}; try { return o[1n+1] } catch (e) { return e.name }",
            "TypeError",
        ),
        (
            "let o={2147483648:'big','-1073741824':'half'},i=2147483647; \
             return o[i+1]+o[(i+1)>>1]+o[++i]+i",
            "bighalfbig2147483648",
        ),
        (
            "let a=[7],z=-0; return a[z|0]+a[z>>1]+a[z++]+''+Object.is(z,1)",
            "21true",
        ),
        (
            "let a=[1,2,3],i=0.5; return [a[i+1],a[(i+2)>>1],a[i|0]].join()",
            ",2,1",
        ),
        ("let i=0,a=[3,1]; i=a[i++]; return i+a.join()", "33,1"),
        (
            "let a=[[1,2],[3,4]],i=0; return a[i+1][i]+a[i][++i]+''+i",
            "51",
        ),
        (
            "let f=[()=>1,()=>2],i=0; return f[i+1]()+f[i++]()+''+i",
            "31",
        ),
        ("let a=[1,2,3],i=0; return a[i]+(i=2)+a[i-2]+a[++i-1]", "7"),
    ]);
}

#[test]
fn keys_near_the_ends_of_the_range_step_like_all_others() {
    let mut cases = Vec::new();
    for key in [-1i64, 0, 2_147_418_111, 2_147_418_112, 2_147_483_647] {
        for (step, by) in [("i++", 1), ("++i", 1), ("i--", -1), ("--i", -1)] {
            let after = key + by;
            let read = if step.starts_with('i') { key } else { after };
            // The first object knows no such key, and a typed array never has one.
            let source = format!(
                "let i={key}; const o={{'{read}':'x'}}; const x=o[{step}]; \
                 let j={key}; const t=new Uint8Array(1), y=t[{}]; \
                 let k={key}; const s={{}}; s[{}]=1; \
                 return [x,i,y===(t[{read}]),j,k].join()+Object.keys(s)",
                step.replace('i', "j"),
                step.replace('i', "k"),
            );
            cases.push((source, format!("x,{after},true,{after},{after}{read}")));
        }
    }
    let cases: Vec<(&str, &str)> = cases
        .iter()
        .map(|(source, expected)| (source.as_str(), expected.as_str()))
        .collect();
    check(&cases);
}

#[test]
fn a_step_is_taken_once_even_when_the_element_needs_the_full_path() {
    check(&[
        ("let i=-1; const a=[7]; return a[++i]+','+i", "7,0"),
        (
            "let i=0; const a=[7],o={'-1':'m'}; return o[i-1]+a[i++]+a[i]+i",
            "m7undefined1",
        ),
        (
            "let i=0; const a=Object.freeze([1]); a[i++]=5; return a.join()+i",
            "11",
        ),
        (
            "let i=0; const a=[]; a[i++]=4; a[i++]=5; a[i+1]=6; return a.join()+i",
            "4,5,,62",
        ),
        (
            "let i=0; const a=[1]; Object.defineProperty(a,1,{get(){ return 'g'+i }}); \
             return a[++i]+i",
            "g11",
        ),
        (
            "let i=0; const o={get 1(){ throw i }}; try { o[++i] } catch (e) { return e+','+i }",
            "1,1",
        ),
        (
            "let i=0; const o={set 0(v){ this.seen=v+','+i }}; o[i++]=9; return o.seen",
            "9,1",
        ),
        (
            "let i=0; const f=new Float32Array([1.5,-2.5]),h=[,3]; \
             return [f[i]|0,f[i+1]|0,h[i]|0,h[i+1]|0,f[i++]|0,i].join()",
            "1,-2,0,3,1,1",
        ),
        (
            "let i=0; const s='abc'; return s[i+1]+s[++i]+s[i++]+i",
            "bbb2",
        ),
    ]);
}

fn count(body: &ChunkBody, wanted: impl Fn(u32, u32) -> bool) -> usize {
    let mut found = 0;
    let mut pc = 0;
    while pc < body.code.len() {
        let next = body.code.get(pc + 1).copied().unwrap_or_default();
        found += usize::from(wanted(body.code[pc], next));
        pc += instruction_words(body.code[pc]);
    }
    found
}

#[test]
fn each_switch_alone_decides_whether_its_code_appears() {
    let source = "[...[]]; function f(a, i, n) {
        i = i | 0; a[i + 1] = 5; const x = a[i - 1], y = (i + n) | 0, z = n > 3;
        switch (n) { case 1: return x; case 2: return y; case 3: return z }
        do { n = n.next } while (n.more);
        if ((y >>> 0) < 9) return i | 0 }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = body_named(&chunks, &atoms, "f");
    verify_chunk(body).expect("verify");
    let of = |op: Opcode| count(body, |word, _| decode_op(word) == op);
    assert_eq!([Opcode::GetElemAt, Opcode::SetElemAt].map(of), [1; 2]);
    assert_eq!(of(Opcode::AddWrap), usize::from(tuning::WRAPPED_SUMS));
    assert_eq!(of(Opcode::JmpIfTrue), usize::from(tuning::LOOP_AT_END));
    // The parameter needs its conversion, and the returned variable does not. A sum has one of
    // its own when nothing else cuts it.
    let cuts = 1 + usize::from(!tuning::WRAPPED_SUMS) + usize::from(!tuning::INTEGER_FACTS);
    assert_eq!(of(Opcode::BitOrImm), cuts);
    let greater = count(body, |word, _| {
        decode_op(word) == Opcode::BinaryConst && decode_c(word) == BinaryConstOp::Gt as u8
    });
    let below = count(body, |word, next| {
        decode_op(word) == Opcode::CmpImmJmp && next >> 24 == CompareTest::Below as u32
    });
    let compares = usize::from(tuning::COMPARISONS);
    assert_eq!((greater, below), (compares, compares));
}

/// The interpreter reads the second word and every register without a check of its own.
#[test]
fn operands_outside_of_the_function_are_rejected() {
    let body = |code: &[u32]| ChunkBody {
        max_regs: 300,
        code: [code, &[Opcode::Return as u32]].concat().into_boxed_slice(),
        ..ChunkBody::default()
    };
    let mov = |slot: u16| encode_abx(Opcode::Mov, 1, slot);
    assert!(verify_chunk(&body(&[mov(299)])).is_ok());
    assert!(verify_chunk(&body(&[mov(300)])).is_err());
    for op in [Opcode::GetElemAt, Opcode::SetElemAt, Opcode::AddWrap] {
        let word = encode_abc(op, 1, 2, 3);
        let known = op != Opcode::AddWrap || tuning::WRAPPED_SUMS;
        assert_eq!(verify_chunk(&body(&[word, 0])).is_ok(), known, "{op:?}");
        let mut small = body(&[word, 0]);
        small.max_regs = 3;
        assert!(verify_chunk(&small).is_err(), "{op:?}");
        let cut_off = ChunkBody {
            max_regs: 300,
            code: Box::from([Opcode::Return as u32, word]),
            ..ChunkBody::default()
        };
        assert!(verify_chunk(&cut_off).is_err(), "{op:?}");
    }
}

#[test]
fn stores_convert_their_key_before_the_value_is_seen() {
    check(&[
        (
            "const log=[],k={valueOf(){log.push('k');return 1}},v=()=>{log.push('v');return 9}; \
             const a=[5,6,7]; a[k+1]=v(); return log.join('')+a.join()",
            "kv5,6,9",
        ),
        (
            "const log=[],v=()=>{log.push('v');return 9}; \
             let k={valueOf(){log.push('k');return 1}}; const a=[5,6,7]; a[k++]=v(); return log.join('')+a.join()+k",
            "kv5,9,72",
        ),
        (
            "let j=1,k={valueOf(){j=8;return 0}}; const a=[0,0]; a[k+1]=j; a[k++]=j+1; \
             return a.join()+k",
            "9,81",
        ),
        (
            "let b=5; const a={valueOf(){b=1;return 3}}; \
             if ((a>>>0) < (b>>>0)) return 'less'; return 'more'",
            "more",
        ),
        (
            "let i=0; const a=[0,0,0]; a[i++]=i; a[++i]=i; return a.join()+i",
            "1,0,22",
        ),
        (
            "let i=0; const a=[]; try { a[i++]=null.x } catch (e) { return e.name+i }",
            "TypeError1",
        ),
        (
            "let i=0,n; const a=[0,0]; a[i++]=(n=i,7); a[i+1]=a[i-1]; return a.join()+n",
            "7,0,71",
        ),
        (
            "let a=[1,2],b=a,i=0; a[i+1]=(a=[5],i=9); return b.join()+a.join()+i",
            "1,959",
        ),
        (
            "let i=1,a=[0,0,0]; i=a[i]=2; i=a[i++]=5; return a.join()+i",
            "0,2,55",
        ),
        ("let a=[1],b=a; a=a[0]=9; return a+b.join()", "99"),
        (
            "let x=1; const seen=[],o={set p(v){seen.push(x)}}; x=o.p=5; return seen.join()+x",
            "15",
        ),
        (
            "let x=1; try { x=null.p=5 } catch (e) { return e.name+x }",
            "TypeError1",
        ),
    ]);
    let frozen = "[...[]]; (function () { 'use strict'; let x = 1; const o = Object.freeze([0]); \
        try { x = o[0] = 5 } catch (e) { return e.name + x } })()";
    assert_eq!(crate::eval_fresh(frozen).expect("eval"), "TypeError1");
}

#[test]
fn compound_assignments_evaluate_their_target_once() {
    check(&[
        (
            "let i=0; const a=[1,2]; a[i]+=5; a[++i]-=1; a[i]*=a[i]; a[i--]|=8; a[i]++; ++a[i]; \
             return a.join()+i",
            "8,90",
        ),
        (
            "let i=0; const a=[1,2]; a[i]+=(i=1); return a.join()+i",
            "2,21",
        ),
        (
            "let a=[1,2],b=a; a[0]+=(a=[7],3); return b.join()+a",
            "4,27",
        ),
        (
            "const o={s:'a',n:5}; o.s+=1; o.s+='b'; o.n-=2; o.n<<=3; o.n>>>=1; o.n%=5; o.n**=3; \
             return o.s+o.n",
            "a1b8",
        ),
        (
            "let n=0; const k={toString(){n++;return 'p'}},o={p:1}; o[k]+=1; o[k]++; \
             return typeof k+n+o.p",
            "object23",
        ),
        (
            "let x=7; x&=3; x<<=4; x|=1; x^=3; x-=1; x*=0.5; x/=2; return x",
            "12.25",
        ),
        (
            "const o={v:5}; const old=o.v--; const now=--o.v; return [old,now,o.v].join()",
            "5,3,3",
        ),
        (
            "const o={v:'5'}; o.v++; const p={v:'5'}; p.v+=1; return typeof o.v+o.v+p.v",
            "number651",
        ),
        (
            "let i=0; const a=[1]; try { a[i++]+=null.x } catch (e) { return i+a.join() }",
            "11",
        ),
    ]);
}

#[test]
fn a_conversion_is_only_dropped_when_it_changes_nothing() {
    check(&[
        ("let x; return typeof (x|0)+(x|0)", "number0"),
        ("var x=1; x='5'; return typeof (x|0)", "number"),
        ("let i=2147483647; i++; return i|0", "-2147483648"),
        ("let i=1; i/=2; return i|0", "0"),
        (
            "let x=0; for (let n=0;n<3;n++) { x=x+1|0 } return (x|0)+typeof x",
            "3number",
        ),
        (
            "var x; for (let x=0;x<1;x++); return typeof (x|0)",
            "number",
        ),
        ("for (var x=0;x<1;x++); return x|0", "1"),
        ("if (Math.abs(0)) var q=1; return typeof (q|0)", "number"),
        (
            "let e=1; try { throw 'x' } catch (e) { return typeof (e|0)+e }",
            "numberx",
        ),
        (
            "const r=[]; for (var k in { 7: 1 }) r.push(k|0, typeof (k|0)); return r.join()",
            "7,number",
        ),
        ("let [x]=['7']; return typeof (x|0)+(x|0)", "number7"),
        (
            "let a=1,b='4'; [a,b]=[b,a]; return typeof (a|0)+(a|0)+(b|0)",
            "number41",
        ),
        ("let s=1; s+='2'; return typeof (s|0)+(s|0)", "number12"),
        (
            "let a=1,b=2; b=a; a='3'; return typeof (b|0)+typeof (a|0)+(a|0)",
            "numbernumber3",
        ),
        (
            "let x=1; const o={x:'9'}; const f=Function('o','var x=1; with (o) { return x|0 }'); \
             return f(o)+','+x",
            "9,1",
        ),
    ]);
    let params = "[...[]]; const f = (a, b) => { const c = a | 0; a = a | 0; \
        return typeof (a | 0) + (a | 0) + typeof (b | 0) + c }; f('6', '7')";
    assert_eq!(crate::eval_fresh(params).expect("eval"), "number6number6");
    let mapped = "[...[]]; function f(a) { a = a | 0; arguments[0] = '8'; \
        return typeof (a | 0) + (a | 0) } f(1)";
    assert_eq!(crate::eval_fresh(mapped).expect("eval"), "number8");
}

#[test]
fn loops_run_the_same_rounds_wherever_they_test() {
    check(&[
        ("let n=3,s=0; while (--n>=0) s+=n; return s+','+n", "3,-1"),
        ("let s=0; for (let i=0;i<5;i+=2) s+=i; return s", "6"),
        ("let s=0; for (let i=1;i<50;i=i*3|0) s+=i; return s", "40"),
        (
            "let s=''; for (let i=0,j=9;i<j;i++,j-=2) { if (i==1) continue; s+=i+'-'+j+' ' } \
             return s",
            "0-9 2-5 ",
        ),
        (
            "let n=0; do { n++; if (n==2) continue; if (n>4) break } while (n<10); return n",
            "5",
        ),
        (
            "let n=0; do { n++ } while (0); while (0) n=9; for (;false;) n=9; \
             while (true) { if (++n>3) break } return n",
            "4",
        ),
        (
            "let i=0; outer: while (i<5) { i++; while (true) { if (i%2) continue outer; break } \
             if (i==4) break } return i",
            "4",
        ),
        (
            "const r=[]; let i=0,g; while (g=()=>i*10,i<2) { r.push(g()); i++ } return r.join()",
            "0,10",
        ),
        (
            "let x=1,s=0,n=0,f; const o={get p(){ return f() }}; \
             while (f=()=>{x=5;return 1},n++<2) { s+=x+o.p } return s",
            "8",
        ),
        (
            "const r=[]; for (let i=0;i<3;i=i+1|0) r.push(()=>i); return r.map(f=>f()).join()",
            "0,1,2",
        ),
        (
            "let i=0,s=0; while (i<3&&s<9||i==5) { s+=++i } return s+','+i",
            "6,3",
        ),
        (
            "let i=0; for (;;) { try { if (i>2) break; continue } finally { i++ } } return i",
            "4",
        ),
    ]);
}

#[test]
fn generators_keep_their_operands_across_a_yield() {
    let steps = "[...[]]; function* g(a) { let i = 0; a[i++] = yield 1; a[(yield 2) + 1] = i; \
        a[i] += yield 3; return a.join() } \
        const it = g([0, 0, 0]); it.next(); it.next(5); it.next(1); it.next(4).value";
    assert_eq!(crate::eval_fresh(steps).expect("eval"), "5,4,1");
    let closed = "[...[]]; function* g(a) { let i = 0; \
        try { a[i++] = yield 1 } finally { a.push(i) } } \
        const a = [], it = g(a); it.next(); it.return(); a.join()";
    assert_eq!(crate::eval_fresh(closed).expect("eval"), "1");
    // The end of the parameters is found by the jumps over their defaults.
    let defaults = "[...[]]; let n = 0; function* g(a = (n++, 1)) { while (a < 3) yield a++ } \
        const it = g(); const before = n; [before, ...it].join()";
    assert_eq!(crate::eval_fresh(defaults).expect("eval"), "1,1,2");
}

#[test]
fn a_switch_over_integers_finds_the_first_equal_case() {
    let source = "[...[]]; function f(v) { let r = ''; switch (v) {
            case 1: r += 'a'; case 2: r += 'b'; break; default: r += 'd'; case 3: r += 'c'; break;
            case -1: r += 'm'; break; case 5: return 'five'; case 2: r += 'no' } return r }
        const doubles = new Float64Array([3, -1, 2.5, NaN, -0]);
        [1, 2, 3, 5, -1, 0, 4, 6, 1e10, -1e10, 4294967297, '1', null, undefined, 1n, {}, true,
            ...doubles].map(f).join()";
    let expected = "ab,b,c,five,m,dc,dc,dc,dc,dc,dc,dc,dc,dc,dc,dc,dc,c,m,dc,dc,dc";
    assert_eq!(crate::eval_fresh(source).expect("eval"), expected);
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = body_named(&chunks, &atoms, "f");
    let compares = |op| count(body, |word, _| decode_op(word) == op);
    assert_eq!(compares(Opcode::StrictEq), 0);
    assert_eq!(
        (compares(Opcode::CmpImmJmp), compares(Opcode::Switch)),
        (0, 1)
    );
}

#[test]
fn a_switch_compares_its_cases_in_order() {
    check(&[
        (
            "const log=[],c=v=>{log.push(v);return v}; \
             switch (2) { case c(1): case c(2): log.push('hit'); case c(3): } return log.join()",
            "1,2,hit",
        ),
        (
            "let x=1; switch (x) { case (x=2,1): return 'first'+x; case 2: return 'second' }",
            "first2",
        ),
        (
            "const f=v=>{ switch (v) { case 'a': return 1; case 'b': case 'c': return 2; \
             case 70000: return 3; case -5: return 4; case 1.5: return 5; case null: return 6; \
             case undefined: return 7; case true: return 8 } return 0 }; \
             return ['a','c',70000,-5,1.5,null,undefined,true,false,'d',0].map(f).join()",
            "1,2,3,4,5,6,7,8,0,0,0",
        ),
        (
            "const f=v=>{ switch (v) { case -2147483648: return 'low'; \
             case 2147483647: return 'high'; case 0: return 'zero' } return '-' }; \
             return [-2147483648,2147483647,0,-0,1,2147483648].map(f).join()",
            "low,high,zero,zero,-,-",
        ),
        (
            "const f=v=>{ switch (v) { case 2147483645: return 'a'; case 2147483646: return 'b'; \
             case 2147483647: return 'c' } return '-' }; \
             return [2147483645,2147483647,2147483648,-2147483648,0].map(f).join()",
            "a,c,-,-,-",
        ),
        (
            "let s='',i=0; while (true) { switch (i++) { case 0: continue; case 1: s+='b'; \
             case 2: s+='c'; break; case 3: s+='d'; continue; default: return s } s+='.' }",
            "bc.c.d",
        ),
        (
            "let x=3; switch (x) { case 1: case 2: case 3: x=1; case 4: x+=1 } return x",
            "2",
        ),
        (
            "switch (NaN) { case NaN: return 'nan' } return 'none'",
            "none",
        ),
        (
            "switch (1) {} switch (1) { default: return 'only' }",
            "only",
        ),
    ]);
}

#[test]
fn the_most_used_variables_get_the_registers() {
    let names: Vec<String> = (0..400).map(|i| format!("v{i}={i}")).collect();
    let source = format!(
        "[...[]]; function f(n) {{ var {}; \
         for (var i = 0; i < n; i++) {{ v399 = v399 + v398 | 0; v397 = v399 ^ v397 }} \
         return [v0, v159, v300, v397, v398, v399].join() }} f(3)",
        names.join(",")
    );
    let expected = crate::eval_fresh(
        "let a = 399, b = 397; for (let i = 0; i < 3; i++) { a += 398; b ^= a } \
         [0, 159, 300, b, 398, a].join()",
    );
    let result = crate::eval_fresh(&source).expect("eval");
    assert_eq!(result, expected.expect("eval"));
    if !ALL_ON {
        return;
    }
    let (chunks, atoms, _) = compile_source(&source).expect("compile");
    let body = body_named(&chunks, &atoms, "f");
    let ops = round(&source["[...[]]; ".len()..]);
    let expected = [Opcode::AddWrap, Opcode::BitXor, Opcode::StepLtJmp];
    assert_eq!(ops, expected);
    assert!(body.max_regs > 256, "the others are in wide slots");
}

#[test]
fn wide_variables_work_in_every_place() {
    let names: Vec<String> = (0..300).map(|i| format!("w{i}={i}")).collect();
    let source = format!(
        "[...[]]; (function () {{ var {}, a = [1, 2, 3], o = {{ p: 1 }}, log = []; \
         for (w299 = 0; w299 < 3; w299++) {{ log.push(a[w299]); w298 += a[w299 - w0] }} \
         a[w1++] = w1; a[w1 | 0] = w2 = o.p = 8; w297 ||= 5; w296 &&= w295; \
         switch (w3) {{ case 1: case 2: log.push('no'); case 3: log.push(w3++) }} \
         return [log, w298, a, w1, w2, w297, w296, w3, w299].join('|') }})()",
        names.join(",")
    );
    let result = crate::eval_fresh(&source).expect("eval");
    assert_eq!(result, "1,2,3,3|304|1,2,8|2|8|297|295|4|3");
}

#[test]
fn jumps_to_jumps_keep_their_destination() {
    check(&[
        (
            "let s=''; for (let i=0;i<4;i++) { if (i==0) { if (s) s+='x'; else s+='a' } \
             else if (i==1) { s+='b' } else { if (i==3) break; s+='c' } } return s",
            "abc",
        ),
        (
            "let n=0; a: for (;;) { for (;;) { if (n>2) break a; n++; \
             if (n==2) continue a; break } } return n",
            "3",
        ),
    ]);
    let mut body = String::new();
    for i in 0..300 {
        body.push_str(&format!("s+=i>{i}?1:2;"));
    }
    let source = format!(
        "[...[]]; (function () {{ let s=0,i=0; \
         while (i<=2) {{ {body} if (i===1) {{ i+=2; continue }} i++ }} return s+','+i }})()"
    );
    assert_eq!(crate::eval_fresh(&source).expect("eval"), "1199,3");
}

#[test]
fn step_lt_jmp_handles_fast_path_overflow_slow_types_and_class_fields() {
    let basic = "(function () {
        function sum(start, limit) {
            let total = 0;
            for (let i = start; i < limit; i++) total += i;
            return total;
        }
        return [sum(0, 5), sum(5, 5), sum(6, 5), sum(-3, 2)].join();
    })()";
    assert_eq!(crate::eval_fresh(basic).expect("basic"), "10,0,0,-5");

    let f64_limit = "(function () {
        let limit = 2147483650, hits = [];
        for (let i = 2147483646; i < limit; i++) hits.push(i);
        return hits.join();
    })()";
    assert_eq!(
        crate::eval_fresh(f64_limit).expect("f64_limit"),
        "2147483646,2147483647,2147483648,2147483649"
    );

    let max_i32 = "(function () {
        let limit = 2147483647, log = [];
        for (let i = 2147483646; i < limit; i++) {
            log.push(i);
            i = 2147483647;
        }
        return log.join();
    })()";
    assert_eq!(crate::eval_fresh(max_i32).expect("max_i32"), "2147483646");

    let slow = "(function () {
        let calls = 0, lim = { valueOf() { calls++; return 3; } }, sum = 0;
        for (let i = 0; i < lim; i++) sum += i;
        let bsum = 0n, blim = 3n;
        for (let j = 0n; j < blim; j++) bsum += j;
        let dyn = 2, count = 0;
        for (let k = 0; k < dyn; k++) { count++; if (k === 1) dyn = 4; }
        let n = 0, lim2 = 3, caughtStep = '';
        let obj = { valueOf() { n++; if (n === 2) throw new Error('step'); return 0; } };
        try {
            for (let x = obj; x < lim2; x++) caughtStep += 'b';
        } catch (e) { caughtStep += e.message; }
        return [sum, calls, String(bsum), count, caughtStep].join();
    })()";
    assert_eq!(crate::eval_fresh(slow).expect("slow"), "3,4,3,4,bstep");

    let derived = "(function () {
        class Base { constructor(v) { this.base = v; } }
        class Sub extends Base {
            f1 = 10;
            f2 = 20;
            constructor(n) {
                let s = 0;
                for (let i = 0; i < n; i++) s += i;
                super(s);
                let t = 0;
                for (let j = 0; j < n; j++) t += j * 2;
                this.after = t;
            }
        }
        const o = new Sub(5);
        return [o.base, o.f1, o.f2, o.after].join();
    })()";
    assert_eq!(crate::eval_fresh(derived).expect("derived"), "10,10,20,20");

    let ops = round("function f(n) { let s = 0; for (let i = 0; i < n; i++) s += i; return s }");
    if ALL_ON {
        assert_eq!(ops, [Opcode::Add, Opcode::StepLtJmp]);
    }
}

#[test]
fn bitand_full_mask_emits_add_wrap() {
    let source = "function f(a, b) { return ((a + b) & 0xffffffff) + ((a - b) & -1); }";
    let (chunks, atoms, _) = compile_source(source).expect("compile");
    let body = body_named(&chunks, &atoms, "f");
    if ALL_ON {
        let ops = ops_in(body, 0..body.code.len());
        let wraps = ops.iter().filter(|&&op| op == Opcode::AddWrap).count();
        assert_eq!(wraps, 2);
    }
    let error = crate::eval_fresh("((x) => (x + 2) & -1n)(1)").unwrap_err();
    assert_eq!(error.kind, crate::error::ErrorKind::TypeError);
}
