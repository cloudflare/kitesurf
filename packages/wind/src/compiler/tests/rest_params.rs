// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Bytecode classification and runtime behavior of virtual rest parameters,
//! including iterator fallbacks, mutations, and GC rooting.

use alloc::format;
use alloc::string::String;

use super::compile_source;
use crate::compiler::bytecode::{
    ExtOp, Opcode, REST_LENGTH_ONLY, SPREAD_REST_MODE, decode_a, decode_bx, decode_op,
};
use crate::value::ChunkId;

fn eval(source: &str) -> String {
    crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
}

fn count_rest_ext(word: u32, payload: u32, counts: &mut [usize; 5]) {
    let ext = decode_a(word);
    if ext == ExtOp::RestParams as u8 {
        match (decode_bx(word) >> 8) as u8 {
            0 => counts[0] += 1,
            REST_LENGTH_ONLY => counts[1] += 1,
            1..=0xFD => counts[2] += 1,
            _ => {}
        }
    }
    let spread = ext == ExtOp::CallSpread as u8 || ext == ExtOp::ConstructSpread as u8;
    if spread && ((payload >> 16) & 0xFF) as u8 == SPREAD_REST_MODE {
        counts[3] += 1;
    }
    if ext == ExtOp::GetArgument as u8 && payload & crate::vm::arguments::ARG_REST != 0 {
        counts[4] += 1;
    }
}

fn rest_op_stats(source: &str) -> [usize; 5] {
    let (chunks, _, _) = compile_source(source).expect("compile");
    let mut counts = [0; 5];
    for index in 1..=chunks.len() {
        let raw = core::num::NonZeroU32::new(index as u32).expect("nonzero");
        let chunk = chunks.get(ChunkId::new(raw)).expect("chunk");
        let code = &chunk.as_resident().expect("resident").code;
        let mut pc = 0;
        while let Some(&word) = code.get(pc) {
            if decode_op(word) == Opcode::Ext {
                count_rest_ext(word, code[pc + 1], &mut counts);
            }
            pc += crate::compiler::instruction_words(word);
        }
    }
    counts
}

fn assert_optimized(
    source: &str,
    length_only: usize,
    kept: usize,
    spread_rest: usize,
    get_rest_elem: usize,
) {
    let counts = rest_op_stats(source);
    assert_eq!(counts[0], 0, "eager rest of {source}: {counts:?}");
    assert_eq!(
        counts[1], length_only,
        "length-only rest of {source}: {counts:?}"
    );
    assert_eq!(counts[2], kept, "kept rest of {source}: {counts:?}");
    assert_eq!(
        counts[3], spread_rest,
        "spread rest of {source}: {counts:?}"
    );
    assert_eq!(
        counts[4], get_rest_elem,
        "get rest elem of {source}: {counts:?}"
    );
}

fn assert_eager(source: &str) {
    let counts = rest_op_stats(source);
    assert_eq!(counts[0], 1, "eager rest of {source}: {counts:?}");
    assert_eq!(counts[1], 0, "length-only rest of {source}: {counts:?}");
    assert_eq!(counts[2], 0, "kept rest of {source}: {counts:?}");
}

#[test]
fn rest_bytecode_classification() {
    for source in [
        "(function (...a) { return a.length })",
        "((x, ...a) => a.length)",
    ] {
        assert_optimized(source, 1, 0, 0, 0);
    }
    for source in [
        "(function (x, f, ...a) { return f(x, ...a) })",
        "(function (...a) { return new C(1, ...a) })",
        "({ m(...a) { this.x.push(...a) } })",
        "(class B extends A { m(...a) { return super.m(...a) } })",
    ] {
        assert_optimized(source, 0, 1, 1, 0);
    }
    assert_optimized(
        "(function (x, ...a) { return a[0] + a.length })",
        0,
        1,
        0,
        1,
    );
    assert_optimized(
        "(function (a, ...i) { if (!a) throw new Error(String(i)) })",
        0,
        1,
        0,
        0,
    );
    for source in [
        "(function (...a) { return a })",
        "(function (...a) { a = []; return a.length })",
        "(function (...a) { return () => a.length })",
        "(function (...a) { return function () { return a[0] } })",
        "(function (...a) { eval(''); return a.length })",
        "(function (...a) { return (() => eval('a'))() })",
        "(function (o, ...a) { with (o) { return a.length } })",
        "(function (...a) { var a; return a.length })",
        "(function (...a) { { let a = [1]; return a.length } })",
        "(function (...a) { function a() {} return a.length })",
        "(function (...a) { try { throw 1 } catch (a) { return a.length } })",
        "(function (x = 1, ...a) { return a.length })",
        "(function ({ x }, ...a) { return a.length })",
        "(function (...[x]) { return x })",
        "(function (...a) { return arguments.length + a.length })",
        "(function (...r) { return r + (c ? 1 : 2) })",
        "(function* (...a) { yield a.length })",
        "(async function (...a) { return a.length })",
        "(class B extends A { constructor(...a) { super(...a) } })",
    ] {
        assert_eager(source);
    }
}

#[test]
fn virtual_rest_forwarding_and_indexing_both_modes() {
    let body = r#"
function sum(...a) {
    let s = 0;
    for (let i = 0; i < a.length; i++) s += a[i];
    return s;
}
function lenOnly(...a) {
    return a.length;
}
function lenLead(x, y, ...a) {
    return x + ':' + a.length;
}
function fwd(...a) {
    return sum(...a);
}
function fwdLead(x, f, ...a) {
    return x + f(...a);
}
function tag(...xs) {
    return this.k + ':' + xs.join(':');
}
function fwdCall(f, o, ...a) {
    return f.call(o, ...a);
}
const box = {
    xs: [10],
    add(...a) {
        this.xs.push(...a);
    },
};
class Base {
    join(...a) {
        return 'B:' + a.length + ':' + a.join(':') + '!';
    }
}
class Sub extends Base {
    join(...a) {
        return super.join(...a);
    }
}
function Pair(...a) {
    this.v = a.join('-');
}
function makePair(...a) {
    return new Pair(...a);
}
function makePairLead(x, ...a) {
    return new Pair(x, ...a);
}
function idxSum(tag, ...a) {
    let s = 0;
    for (let i = 0; i < a.length; i++) s += a[i];
    return tag + ':' + s + ':' + a[1];
}
function cold(ok, ...a) {
    if (!ok) return 'bad:' + a.join(',');
    return 'ok';
}
let ones = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
let out = [
    lenOnly(),
    lenOnly(1, 2, 3),
    lenOnly(...ones),
    lenLead(5),
    lenLead(5, 6),
    lenLead(5, 6, 7, 8),
    fwd(),
    fwd(1, 2, 3),
    fwdLead(10, sum, 20, 30),
    fwdCall(tag, { k: 'T' }, 'x', 'y'),
    (box.add(20, 30), box.xs.join(',')),
    new Sub().join('p', 'q'),
    makePair(1, 2, 3).v,
    makePairLead(9, 8, 7).v,
    idxSum('s', 2, 4, 6),
    idxSum('s'),
    cold(true, 1, 2),
    cold(false, 1, 2),
    idxSum('big', ...ones),
    ((...a) => ((...b) => b.length + ':' + b[9])(...a))(...ones),
    ((...a) => ((...b) => b.length + ':' + b[299])(...a))(...Array(300).fill(7)),
];
out.join('|')
"#;
    for mode in ["", "'use strict';"] {
        let source = format!("{mode}{body}");
        assert_eq!(
            eval(&source),
            "0|3|10|5:0|5:0|5:2|0|6|60|T:x:y|10,20,30|B:2:p:q!|1-2-3|9-8-7|s:12:4|s:0:undefined|ok|bad:1,2|big:55:2|10:10|300:7",
            "mode {mode}"
        );
    }
}

#[test]
fn virtual_rest_iterator_mutation_and_fallback_edges() {
    let seen = r#"
const seen = [];
const orig = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () {
    seen.push(this);
    this.push(99);
    yield* orig.call(this);
};
function both(...a) {
    return [
        ((...b) => b.join(','))(...a),
        ((...c) => c.join(','))(...a),
        a.length,
        seen[0] === seen[1],
    ].join('|');
}
let result;
try {
    result = both(1, 2);
} finally {
    Array.prototype[Symbol.iterator] = orig;
}
result
"#;
    assert_eq!(eval(seen), "1,2,99|1,2,99,99|4|true");

    let steps = r#"
const proto = Object.getPrototypeOf([][Symbol.iterator]());
const next = proto.next;
let steps = 0;
proto.next = function () {
    const result = next.call(this);
    if (!result.done) steps++;
    return result;
};
function f(...a) {
    return ((x, y, z) => x + y + z)(...a) + ':' + steps;
}
let result;
try {
    result = f(10, 20, 30);
} finally {
    proto.next = next;
}
result
"#;
    assert_eq!(eval(steps), "60:3");

    let prefix = r#"
const orig = Array.prototype[Symbol.iterator];
function joinAll(...xs) {
    return xs.join(',');
}
function first(...a) {
    const out = joinAll(
        (Array.prototype[Symbol.iterator] = function* () { yield 'patched'; }, 'lead'),
        ...a
    );
    Array.prototype[Symbol.iterator] = orig;
    return out;
}
function second(...a) {
    return joinAll((a.push(9), 'lead'), ...a);
}
[first(1, 2), second(1, 2)].join('|')
"#;
    assert_eq!(eval(prefix), "lead,patched|lead,1,2,9");

    let mutated = r#"
function pushed(...a) {
    const n = a.length;
    a.push(77);
    return [n, a[0], a.length, a[2]].join(',');
}
const first = pushed(10, 20);
Object.defineProperty(Array.prototype, 5, {
    configurable: true,
    get() {
        this.push(88);
        return 'proto';
    },
});
function oob(...a) {
    const v = a[5];
    return [v, a.length, a[2]].join(',');
}
const second = oob(10, 20);
delete Array.prototype[5];
[first, second].join('|')
"#;
    assert_eq!(eval(mutated), "2,10,3,77|proto,3,88");

    let keys = r#"
const log = [];
function keys(...a) {
    const v0 = a['0'];
    const v1 = a['length'];
    const v2 = a[{ toString() { log.push('k'); return '1'; } }];
    return [v0, v1, v2, log.join(',')].join(',');
}
function boom(...a) {
    try {
        return String(a[{ toString() { throw new Error('boom'); } }]);
    } catch (error) {
        return error.message;
    }
}
[keys(10, 20), boom(10, 20)].join('|')
"#;
    assert_eq!(eval(keys), "10,2,20,k|boom");

    assert_eq!(
        eval(
            "const deep = (...a) => deep(1, ...a); \
             let name; try { deep() } catch (e) { name = e.name } name"
        ),
        "RangeError"
    );

    for (source, expected) in [
        (
            "(function (x = 10, ...a) { return x + ':' + a })(undefined, 1, 2)",
            "10:1,2",
        ),
        (
            "(function ({ x }, ...a) { return x + ':' + a })({ x: 3 }, 4, 5)",
            "3:4,5",
        ),
        (
            "(function (...a) { return (() => a.join(','))() })(1, 2)",
            "1,2",
        ),
        (
            "(function (...a) { a = [1]; return a.join(',') })(1, 2)",
            "1",
        ),
        (
            "(function (...a) { eval(''); return a.join(',') })(1, 2)",
            "1,2",
        ),
        (
            "(function (o, ...a) { with (o) { return a.length } })({}, 1, 2)",
            "2",
        ),
        (
            "[...(function* (...a) { yield a.length; yield a[1]; })(10, 20)].join(',')",
            "2,20",
        ),
        (
            "(() => { class A { constructor(...a) { this.a = a } } \
             class B extends A { constructor(...a) { super(...a) } } \
             return new B(1, 2).a.join(',') })()",
            "1,2",
        ),
    ] {
        assert_eq!(eval(source), expected, "{source}");
    }
}

fn gc_native(
    vm: &mut crate::vm::Vm,
    host: &mut dyn crate::host::HostHooks<crate::vm::Vm>,
    _this: crate::value::Value,
    _args: &[crate::value::Value],
) -> Result<crate::value::Value, crate::error::JsError> {
    let _ = vm.collect_garbage(host);
    for index in 0..180 {
        let class = match index % 3 {
            0 => crate::heap::SlabClass::Class0,
            1 => crate::heap::SlabClass::Class1,
            _ => crate::heap::SlabClass::Class2,
        };
        let _ = vm.alloc_plain_object(class, crate::ShapeId::EMPTY);
    }
    let text = vm.heap.strings.intern_latin1(b"ok");
    Ok(crate::value::Value::from_string(text))
}

#[test]
fn kept_rest_arguments_survive_gc_during_spread_setup() {
    let mut engine = crate::Engine::new().expect("engine");
    let vm = &mut engine.realm_mut().vm;
    let atom = vm.intern("gc");
    let value = vm.register_native(atom, gc_native as crate::vm::NativeFnPtr);
    vm.declare_global(atom, value, true);
    let source = "function pass(...a) { \
        return ((g, q, r) => g + ':' + q.v + ':' + r.v)(gc(), ...a); \
    } \
    function run() { return pass({ v: 11 }, { v: 22 }); } \
    [run(), run(), run()].join('|')";
    let result = engine
        .eval_script(source)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    assert_eq!(result, "ok:11:22|ok:11:22|ok:11:22");
}
