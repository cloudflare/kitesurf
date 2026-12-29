// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Enters plain JS callees for trailing-array and kept-rest spread inside `run_u32`.
//! Any non-plain source leaves registers and frames untouched for `exec_ext` to handle.

use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::builtins::function::FLAG_BOUND;
use crate::compiler::bytecode::{Entry, SPREAD_REST_MODE, SPREAD_TAIL_MODE, decode_bx};
use crate::heap::{ElementsKind, FLAG_CTOR, ObjectKind};
use crate::value::{ElementsId, ObjectId, ShapeId, Value};

use super::super::dispatch_cold::Resume;
use super::super::frame::{FRAME_IS_ASYNC, FRAME_IS_CONSTRUCT};
use super::super::instance_of::constructor_prototype;
use super::super::slot::slot_dispatch;
use super::super::{Vm, iter};
use super::instance;
use super::leave::PackedResume;
use super::start::{Place, closure_parts, push, target_cached};

#[derive(Clone, Copy)]
enum SpreadSource {
    Empty,
    One(Value),
    Rest { src: usize, len: usize },
    Elements { id: ElementsId, len: usize },
    Inline { id: ObjectId, len: u8 },
}

impl SpreadSource {
    #[inline(always)]
    const fn len(self) -> usize {
        match self {
            Self::Empty => 0,
            Self::One(_) => 1,
            Self::Rest { len, .. } | Self::Elements { len, .. } => len,
            Self::Inline { len, .. } => len as usize,
        }
    }
}

/// Enters a plain JS callee for trailing-array or kept-rest spread without leaving `run_u32`.
/// Splits `construct` out at entry so ordinary calls keep a minimal Wasm frame.
#[inline(never)]
pub(super) fn push_spread_resume(
    vm: &mut Vm,
    construct: bool,
    word: u32,
    payload: u32,
    instr_pc: u32,
) -> Option<Resume> {
    if construct {
        return push_spread_construct(vm, word, payload, instr_pc);
    }
    let mode = (payload >> 16) as u8;
    if mode != SPREAD_TAIL_MODE && mode != SPREAD_REST_MODE {
        return None;
    }
    let (caller_base, caller_argc, depth_limit) = {
        let caller = vm.frames.last()?;
        (
            caller.reg_base() as usize,
            caller.argc(),
            caller.call_depth(vm.heap.call_limit()),
        )
    };
    if vm.frames.len() >= depth_limit || !iter::arrays_are_intact(vm) {
        return None;
    }
    let arg0 = decode_bx(word);
    let a = arg0 as u8;
    let first = payload as u8;
    let prefix = (payload >> 8) as u8;
    if usize::from(first) != usize::from(a) + 2 {
        return None;
    }
    let source = if mode == SPREAD_TAIL_MODE {
        let tail = *vm
            .regs
            .get(caller_base + usize::from(first) + usize::from(prefix))?;
        read_tail_source(vm, tail)?
    } else {
        read_rest_source(vm, caller_base, caller_argc, arg0, payload)?
    };
    let total = usize::from(prefix) + source.len();
    if usize::from(first) + total > usize::from(u8::MAX) {
        return None;
    }
    let window = caller_base + usize::from(a);
    let callee = vm.regs.get(window)?.as_object()?;
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk, marks)?;
    let base = window + 1;
    let this = *vm.regs.get(base)?;
    let replace_this = if target.entry.has(Entry::CONVERTS_THIS) {
        if this.is_nullish() {
            Some(Value::from_object(vm.global_object?))
        } else if !this.is_object() {
            return None;
        } else {
            None
        }
    } else {
        None
    };
    const ASYNC_SHIFT: u32 = Entry::ASYNC_SYNC.trailing_zeros() - FRAME_IS_ASYNC.trailing_zeros();
    let flags = ((target.entry.raw() >> ASYNC_SHIFT) as u16) & FRAME_IS_ASYNC;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc_with_upvals_len(instr_pc + 2, super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: u16::from(a),
        flags,
        ..Place::new(base, total)
    };
    let frame = push(vm, &target, place);
    if let Some(global) = replace_this {
        vm.regs[base] = global;
    }
    write_spread_args(vm, base + 1 + usize::from(prefix), source);
    Some(Resume::at_code(vm, &frame, target.code))
}

/// Enters a plain JS constructor for trailing-array or kept-rest spread inside `run_u32`.
/// Allocates the instance before pushing so GC sees live caller args and tail array in regs.
#[inline(never)]
fn push_spread_construct(vm: &mut Vm, word: u32, payload: u32, instr_pc: u32) -> Option<Resume> {
    let mode = (payload >> 16) as u8;
    if mode != SPREAD_TAIL_MODE && mode != SPREAD_REST_MODE {
        return None;
    }
    let (caller_base, caller_argc, depth_limit) = {
        let caller = vm.frames.last()?;
        (
            caller.reg_base() as usize,
            caller.argc(),
            caller.call_depth(vm.heap.call_limit()),
        )
    };
    if vm.frames.len() >= depth_limit || !iter::arrays_are_intact(vm) {
        return None;
    }
    let arg0 = decode_bx(word);
    let a = arg0 as u8;
    let first = payload as u8;
    let prefix = (payload >> 8) as u8;
    if usize::from(first) != usize::from(a) + 1 {
        return None;
    }
    let source = if mode == SPREAD_TAIL_MODE {
        let tail = *vm
            .regs
            .get(caller_base + usize::from(first) + usize::from(prefix))?;
        read_tail_source(vm, tail)?
    } else {
        read_rest_source(vm, caller_base, caller_argc, arg0, payload)?
    };
    let total = usize::from(prefix) + source.len();
    if usize::from(first) + total > usize::from(u8::MAX) {
        return None;
    }
    let window = caller_base + usize::from(a);
    let callee = vm.regs.get(window)?.as_object()?;
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & (FLAG_NON_CONSTRUCTIBLE | FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    let target = target_cached(vm, callee, index, chunk, marks)?;
    if !target.entry.has(Entry::CONSTRUCTS) {
        return None;
    }
    let proto = constructor_prototype(vm, callee)?.or(vm.intrinsics.object_proto);
    let (this, sampled) = instance::create_inline(vm, proto);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc_with_upvals_len(instr_pc + 2, super::super::slot::active_upvals_len());
    }
    let place = Place {
        ret_dst: u16::from(a),
        flags: FRAME_IS_CONSTRUCT | sampled,
        ..Place::new(window, total)
    };
    let frame = push(vm, &target, place);
    vm.regs[window] = this;
    write_spread_args(vm, window + 1 + usize::from(prefix), source);
    Some(Resume::at_code(vm, &frame, target.code))
}

#[inline(always)]
fn read_rest_source(
    vm: &Vm,
    caller_base: usize,
    caller_argc: u16,
    arg0: u16,
    payload: u32,
) -> Option<SpreadSource> {
    let rest_obj = *vm.regs.get(caller_base + usize::from((arg0 >> 8) as u8))?;
    if !rest_obj.is_undefined() {
        return None;
    }
    let leading = usize::from((payload >> 24) as u8);
    let len = usize::from(caller_argc).saturating_sub(leading);
    if len == 0 {
        return Some(SpreadSource::Empty);
    }
    Some(SpreadSource::Rest {
        src: caller_base + 1 + leading,
        len,
    })
}

/// Validates a plain dense array from two cell granules without copying the 32-byte header.
/// One `u64` compare checks both `ShapeId::DENSE_ARRAY` and `Array.prototype` together.
#[inline(always)]
fn read_tail_source(vm: &Vm, value: Value) -> Option<SpreadSource> {
    let id = value.as_object()?;
    let array_proto = vm.intrinsics.array_proto?;
    let g = id.raw() as usize;
    let &[g0, g1] = vm.heap.cells.get(g..)?.first_chunk::<2>()?;
    let expected_word0 = u64::from(ShapeId::DENSE_ARRAY.0) | (u64::from(array_proto.raw()) << 32);
    if g0[0] != expected_word0 || ((g1[1] >> 16) & 0xFF) as u8 != ObjectKind::Array as u8 {
        return None;
    }
    if ((g1[1] >> 16) & 0xFF) == ObjectKind::Array as u64
        && g1[1] & u64::from(crate::heap::FLAG_INLINE_ELEMENTS) != 0
    {
        let len = (g1[1] >> 32) as usize;
        if len > 4 {
            return None;
        }
        let mut first = Value::EMPTY;
        for index in 0..len {
            let value = vm.heap.inline_value(id, index as u8);
            if value.is_empty() {
                return None;
            }
            if index == 0 {
                first = value;
            }
        }
        return match len {
            0 => Some(SpreadSource::Empty),
            1 => Some(SpreadSource::One(first)),
            _ => Some(SpreadSource::Inline { id, len: len as u8 }),
        };
    }
    let Some(elements) = ElementsId::from_raw(g0[1] as u32) else {
        return Some(SpreadSource::Empty);
    };
    read_elements_source(vm.heap.elements.get(elements)?, elements)
}

#[inline(always)]
fn read_elements_source(kind: &ElementsKind, id: ElementsId) -> Option<SpreadSource> {
    match kind {
        ElementsKind::Empty => Some(SpreadSource::Empty),
        ElementsKind::InlineValue(v) => Some(SpreadSource::One(*v)),
        ElementsKind::InlineI32 { len, data } => match ElementsKind::inline_i32_slice(*len, data) {
            [] => Some(SpreadSource::Empty),
            &[v] => Some(SpreadSource::One(Value::from_i32(v))),
            slice => Some(SpreadSource::Elements {
                id,
                len: slice.len(),
            }),
        },
        ElementsKind::PackedI32(items) => match items.as_slice() {
            [] => Some(SpreadSource::Empty),
            &[v] => Some(SpreadSource::One(Value::from_i32(v))),
            _ => Some(SpreadSource::Elements {
                id,
                len: items.len(),
            }),
        },
        ElementsKind::PackedF64(items) => match items.as_slice() {
            [] => Some(SpreadSource::Empty),
            &[v] => Some(SpreadSource::One(Value::from_f64(v))),
            _ => Some(SpreadSource::Elements {
                id,
                len: items.len(),
            }),
        },
        ElementsKind::PackedValues(items) => match items.as_slice() {
            [] => Some(SpreadSource::Empty),
            &[v] if !v.is_empty() => Some(SpreadSource::One(v)),
            _ if !items.iter().any(|v| v.is_empty()) => Some(SpreadSource::Elements {
                id,
                len: items.len(),
            }),
            _ => None,
        },
        ElementsKind::Sparse(_) => None,
    }
}

#[inline(always)]
fn write_spread_args(vm: &mut Vm, dst: usize, source: SpreadSource) {
    match source {
        SpreadSource::Empty => {}
        SpreadSource::One(v) => vm.regs[dst] = v,
        SpreadSource::Rest { src, len } => copy_rest_regs(vm, src, dst, len),
        SpreadSource::Elements { id, len } => copy_elements_to_regs(vm, id, dst, len),
        SpreadSource::Inline { id, len } => {
            for index in 0..usize::from(len) {
                let value = vm.heap.inline_value(id, index as u8);
                if let Some(slot) = vm.regs.get_mut(dst + index) {
                    *slot = value;
                }
            }
        }
    }
}

#[inline(always)]
fn copy_rest_regs(vm: &mut Vm, src: usize, dst: usize, count: usize) {
    match count {
        0 => {}
        1 => vm.regs[dst] = vm.regs[src],
        2 => {
            let a0 = vm.regs[src];
            let a1 = vm.regs[src + 1];
            vm.regs[dst] = a0;
            vm.regs[dst + 1] = a1;
        }
        _ => vm.regs.copy_within(src..src + count, dst),
    }
}

/// Copies validated dense elements into `regs[dst..dst + len]`, kept out of line so
/// callers stay branch-light.
#[inline(never)]
pub(crate) fn copy_elements_to_regs(vm: &mut Vm, elements: ElementsId, dst: usize, len: usize) {
    let Some(kind) = vm.heap.elements.get(elements) else {
        return;
    };
    let Some(slots) = vm.regs.get_mut(dst..dst + len) else {
        return;
    };
    match kind {
        ElementsKind::PackedI32(items) => {
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = Value::from_i32(item);
            }
        }
        ElementsKind::PackedF64(items) => {
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = Value::from_f64(item);
            }
        }
        ElementsKind::PackedValues(items) => {
            for (slot, &item) in slots.iter_mut().zip(items.iter()) {
                *slot = item;
            }
        }
        ElementsKind::InlineI32 { len: n, data } => {
            for (slot, &item) in slots
                .iter_mut()
                .zip(ElementsKind::inline_i32_slice(*n, data))
            {
                *slot = Value::from_i32(item);
            }
        }
        ElementsKind::InlineValue(item) => {
            if let Some(slot) = slots.first_mut() {
                *slot = *item;
            }
        }
        ElementsKind::Empty | ElementsKind::Sparse(_) => {}
    }
}

slot_dispatch! {
    pub(crate) fn push_apply_arguments_fast -> (
        push_apply_arguments_fast_slot,
        push_apply_arguments_fast_slow,
        push_apply_arguments_fast_body
    )(vm: &mut Vm, a: u8, resume_pc: u32) -> PackedResume
}

/// Enters a plain JS closure for `f.apply(this, arguments)` without leaving `run_u32`.
/// Caller already checked the `arguments` slot is undefined; `NONE` leaves state untouched.
#[inline(always)]
fn push_apply_arguments_fast_body(vm: &mut Vm, a: u8, resume_pc: u32) -> PackedResume {
    let (caller_base, argc, depth_limit) = {
        let Some(caller) = vm.frames.last() else {
            return PackedResume::NONE;
        };
        (
            caller.reg_base() as usize,
            usize::from(caller.argc()),
            caller.call_depth(vm.heap.call_limit()),
        )
    };
    if vm.frames.len() >= depth_limit || usize::from(a) + 2 + argc > usize::from(u8::MAX) {
        return PackedResume::NONE;
    }
    let window = caller_base + usize::from(a);
    let Some(apply_fn) = vm.regs.get(window).and_then(|value| value.as_object()) else {
        return PackedResume::NONE;
    };
    if Some(apply_fn) != vm.intrinsics.function_apply {
        return PackedResume::NONE;
    }
    let Some(target_id) = vm.regs.get(window + 1).and_then(|value| value.as_object()) else {
        return PackedResume::NONE;
    };
    let Some((index, chunk, marks)) = closure_parts(vm, target_id) else {
        return PackedResume::NONE;
    };
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return PackedResume::NONE;
    }
    let Some(target) = target_cached(vm, target_id, index, chunk, marks) else {
        return PackedResume::NONE;
    };
    let Some(mut this) = vm.regs.get(window + 2).copied() else {
        return PackedResume::NONE;
    };
    if target.entry.has(Entry::CONVERTS_THIS) {
        if this.is_nullish() {
            let Some(global) = vm.global_object else {
                return PackedResume::NONE;
            };
            this = Value::from_object(global);
        } else if !this.is_object() {
            return PackedResume::NONE;
        }
    }
    const ASYNC_SHIFT: u32 = Entry::ASYNC_SYNC.trailing_zeros() - FRAME_IS_ASYNC.trailing_zeros();
    let flags = ((target.entry.raw() >> ASYNC_SHIFT) as u16) & FRAME_IS_ASYNC;
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc_with_upvals_len(resume_pc, super::super::slot::active_upvals_len());
    }
    let base = window + 1;
    let place = Place {
        ret_dst: u16::from(a),
        flags,
        ..Place::new(base, argc)
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = this;
    copy_rest_regs(vm, caller_base + 1, base + 1, argc);
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::String;

    use crate::counters::{Event, total};
    use crate::compiler::bytecode::{ExtOp, Opcode, SPREAD_TAIL_MODE, decode_a, decode_op};
    use crate::compiler::instruction_words;
    use crate::value::ChunkId;
    use crate::Engine;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn tail_and_rest_spread_in_loop_calls_and_constructs() {
        let source = r#"
(() => {
  const join = (...xs) => xs.length + ':' + xs.join(',');
  const add = (...xs) => xs.reduce((s, x) => s + x, 0);
  const obj = {
    v: 10,
    m(a, b, c = 0) { return this.v + a + b + c; },
  };
  class Base {
    constructor() { this.v = 36; }
    m(a, b, c = 0) { return this.v + a + b + c; }
  }
  class Child extends Base {
    m(a, b) { return super.m(a, ...[b]) + 1; }
  }
  function sloppy(a, b) {
    return (this === globalThis ? 'g' : typeof this) + '/' + a + '/' + b +
      '/' + arguments.length;
  }
  function strict(a, b) {
    'use strict';
    return typeof this + '/' + a + '/' + b + '/' + arguments.length;
  }
  function Box(...a) {
    this.s = a.reduce((x, y) => x + y, 0);
    this.n = new.target === Box;
    this.i = this instanceof Box;
  }
  Box.prototype = { tag: 99 };
  function RetObj(a) { this.v = 0; return { v: a + 1 }; }
  function RetPrim(a) { this.v = a; return 5; }
  function fwdCall(...r) { return add(...r); }
  function fwdPrefix(...r) { return add(10, ...r); }
  function fwdNew(...r) { return new Box(10, ...r).s; }
  async function syncAsync(a, b) { return a + b; }
  const emptyBox = () => {
    const b = new Box(...[]);
    return b.s + ':' + b.n + ':' + b.i;
  };
  const pairBox = () => {
    const b = new Box(...[2, 3]);
    return b.s + ':' + b.n;
  };
  const syncThrow = () => {
    try { new syncAsync(...[1]); return 'no'; } catch (e) { return e.name; }
  };
  try {
    String.prototype.sloppySpread = function (a) {
      return typeof this + ':' + this + ':' + a;
    };
    String.prototype.strictSpread = function (a) {
      'use strict';
      return typeof this + ':' + this + ':' + a;
    };
    let out = '';
    for (let round = 0; round < 3; round++) {
      out = [
        join(...[]),
        join(...[7]),
        join(...[2, 3]),
        join(...[1, 2, 3]),
        join(...[1, 2, 3, 4]),
        join(...[1.5]),
        join(...[1.5, 2.5]),
        join(...['a']),
        join(...['a', 'b']),
        add(10, ...[]),
        add(10, ...[2]),
        add(10, 20, ...[3, 4]),
        obj.m(1, ...[2, 3]),
        new Child().m(4, 5),
        sloppy(...[1, 2]),
        strict(...[1, 2]),
        's'.sloppySpread(...[9]),
        's'.strictSpread(...[9]),
        emptyBox(),
        pairBox(),
        new Box(10, ...[5]).s,
        new RetObj(...[6]).v,
        new RetPrim(...[8]).v,
        fwdCall(1, 2, 3),
        fwdPrefix(2, 3),
        fwdNew(4),
        typeof syncAsync(1, ...[2]).then,
        syncThrow(),
        new Box(...[1, 2]).tag,
      ].join('|');
    }
    return out;
  } finally {
    delete String.prototype.sloppySpread;
    delete String.prototype.strictSpread;
  }
})()
"#;
        let expected = "0:|1:7|2:2,3|3:1,2,3|4:1,2,3,4|1:1.5|2:1.5,2.5|1:a|\
                        2:a,b|10|12|37|16|46|g/1/2/2|undefined/1/2/2|object:s:9|\
                        string:s:9|0:true:true|5:true|15|7|8|6|15|14|function|TypeError|99";
        assert_eq!(eval(source), expected);
    }

    #[test]
    fn spread_bailouts_preserve_semantics() {
        let source = r#"
(() => {
  const add = (a, b = 0, c = 0) => a + b + c;
  function Box(...a) { this.s = a.reduce((x, y) => x + y, 0); }
  const out = [];
  let holeSum;
  let holeSecond;
  let holeBox;
  Array.prototype[1] = 20;
  try {
    holeSum = add(...[1, , 3]);
    holeSecond = add(5, ...Array(2));
    holeBox = new Box(...[1, , 3]).s;
  } finally {
    delete Array.prototype[1];
  }
  out.push(holeSum, holeSecond, holeBox);

  const sp = [];
  sp[0] = 1;
  sp[2000] = 2;
  out.push(((...r) => r.length)(...sp));

  const origIter = Array.prototype[Symbol.iterator];
  let iterSum;
  Array.prototype[Symbol.iterator] = function* () { yield 7; yield 8; };
  try {
    iterSum = add(1, ...[2, 3]);
  } finally {
    Array.prototype[Symbol.iterator] = origIter;
  }
  out.push(iterSum);

  const iterProto = Object.getPrototypeOf([][Symbol.iterator]());
  const origNext = iterProto.next;
  let nextCalls = 0;
  let nextSum;
  iterProto.next = function () {
    nextCalls++;
    return origNext.call(this);
  };
  try {
    nextSum = add(1, ...[2, 3]);
  } finally {
    iterProto.next = origNext;
  }
  out.push(nextSum + ':' + nextCalls);

  const shaped = [2, 3];
  shaped.extra = 1;
  out.push(add(1, ...shaped));

  class SubArr extends Array {}
  out.push(add(1, ...new SubArr(4, 5)));

  out.push('!' + ((...r) => r.join(''))(...'ab'));
  out.push(add(1, ...new Set([6, 7])));
  out.push(add(0, ...(function* () { yield 8; yield 10; })()));
  out.push(add(1, ...{ [Symbol.iterator]: function* () { yield 1; yield 2; } }));

  function strictJoin(a, b) {
    'use strict';
    return this + ',' + a + ',' + b;
  }
  out.push(strictJoin.bind('b', 1)(...[2]));

  const proxy = new Proxy((a, b) => a * b, {
    apply(target, thisArg, args) { return args[0] * args[1] * 10; },
  });
  out.push(proxy(...[2, 3]));

  class K { constructor(a, b) { this.s = a + b; } }
  class D extends K {
    constructor(a, b) { super(a, b + 1); }
  }
  out.push(new K(1, ...[2]).s);
  out.push(new D(1, ...[2]).s);
  out.push(Math.max(1, ...[9, 3]));

  const pushed = [1];
  pushed.push(2, ...[3, 4]);
  out.push(pushed.join(','));

  const many = Array.from({ length: 300 }, (_, i) => i);
  out.push(((...r) => r.length + ':' + r[10] + ':' + r[1])(...many));

  function mutRest(a, ...r) {
    let extra = 0;
    if (a) extra = String(r).length - 1;
    return add(100, ...r) + extra;
  }
  out.push(mutRest(1, 2));

  const errors = [];
  const attempt = (f) => {
    try { f(); return 'ok'; } catch (e) { return e.name; }
  };
  errors.push(attempt(() => add(...5)));
  errors.push(attempt(() => add(...null)));
  errors.push(attempt(() => K(...[1, 2])));
  function deep(...a) { return deep(...a); }
  errors.push(attempt(() => deep()));
  out.push(errors.join(','));
  return out.join('|');
})()
"#;
        let expected = "24|25|24|2001|16|6:3|6|10|!ab|14|18|4|b,1,2|60|3|4|9|\
                        1,2,3,4|300:10:1|102|\
                        TypeError,TypeError,TypeError,RangeError";
        assert_eq!(eval(source), expected);
    }

    #[test]
    fn spread_in_loop_counters_parked_gen_wide_lazy_eviction_and_async() {
        let setup = r#"
var add = (a, b = 0, c = 0) => a + b + c;
function Pair(a, b) { this.sum = a + b; }
var fwd = (...r) => add(1, ...r);
var pair = [2, 3];
var single = [4];
var empty = [];
var asyncOut = '';
var parked = 0;
function* gen() { yield 1; yield 2; yield 3; yield 4; }
new Pair(0, 0);
"#;
        let mut engine = Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        let before_runs = total(Event::NestedRun);
        let before_slow = total(Event::SlowCall);
        let loop_source = "let sum = 0; for (let i = 0; i < 40; i++) \
            sum += add(i, ...pair) + add(i, ...empty) + \
            new Pair(i, ...single).sum + fwd(i, 2); sum";
        assert_eq!(engine.eval_script(loop_source).expect("loop"), "3600");
        assert_eq!(total(Event::NestedRun) - before_runs, 1);
        assert_eq!(total(Event::SlowCall) - before_slow, 0);

        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(
            engine
                .eval_script("add(1, ...pair) + new Pair(1, ...single).sum")
                .expect("evicted"),
            "11"
        );

        let promise = engine
            .eval_value("(async (a, b) => a + b)(1, ...[2]).then(v => { asyncOut = v; })")
            .expect("async spread");
        crate::finish_job(
            &mut engine.realm_mut().vm,
            &mut crate::DefaultHost,
            promise,
            usize::MAX,
        )
        .expect("jobs");
        assert_eq!(engine.eval_script("asyncOut").expect("async out"), "3");

        let parked_source = "for (const x of gen()) \
            parked += add(x, ...pair) + new Pair(x, ...single).sum + fwd(x, 1); parked";
        assert_eq!(engine.eval_script(parked_source).expect("parked"), "74");

        let mut wide = String::from("(() => { let v0 = 0");
        for index in 1..300 {
            wide.push_str(&format!(", v{index} = {index}"));
        }
        wide.push_str(
            "; return [add(v298, ...[1, v299]) + \
             new Pair(v298, ...[v299]).sum, v298, v299].join(','); })()",
        );
        assert_eq!(engine.eval_script(&wide).expect("wide"), "1195,298,299");

        let mut lazy = Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        lazy.eval_script(setup).expect("lazy setup");
        assert_eq!(
            lazy.eval_script("add(1, ...[2, 3]) + new Pair(1, ...[2]).sum + fwd(1, 2)")
                .expect("lazy spread"),
            "13"
        );
    }

    fn count_spread_ops(code: &[u32], counts: &mut [usize; 3]) {
        let mut pc = 0;
        while let Some(&word) = code.get(pc) {
            if decode_op(word) == Opcode::Ext {
                let op = decode_a(word);
                let payload = code.get(pc + 1).copied().unwrap_or(0);
                let mode = (payload >> 16) as u8;
                if op == ExtOp::CallSpread as u8 && mode == SPREAD_TAIL_MODE {
                    counts[0] += 1;
                }
                if op == ExtOp::ConstructSpread as u8 && mode == SPREAD_TAIL_MODE {
                    counts[1] += 1;
                }
                if op == ExtOp::NewArray as u8 {
                    counts[2] += 1;
                }
            }
            pc += instruction_words(word);
        }
    }

    #[test]
    fn tail_spread_emits_no_wrapper_array() {
        let mut engine = Engine::new().expect("engine");
        engine.realm_mut().vm.lazy_enabled = false;
        let before = engine.realm().vm.chunks.len();
        engine
            .eval_script("function run(o, a, i) { return o(a, ...i) + new o(a, ...i).x; }")
            .expect("compile");
        let mut counts = [0; 3];
        for index in before..engine.realm().vm.chunks.len() {
            let body = engine
                .realm()
                .vm
                .chunks
                .get(ChunkId::from_index(index))
                .and_then(|chunk| chunk.as_resident());
            if let Some(body) = body {
                count_spread_ops(&body.code, &mut counts);
            }
        }
        assert_eq!(counts, [1, 1, 0]);
    }

    #[test]
    fn apply_arguments_in_loop_fast_path_and_bailouts() {
        let source = r#"
(() => {
  function take() {
    let out = '';
    for (let i = 0; i < arguments.length; i++) {
      out += (i ? ',' : '') + arguments[i];
    }
    return arguments.length + ':' + out;
  }
  function sloppyText(a, b) {
    return (this === globalThis ? 'g' : String(this)) + '/' + a + '/' + b +
      '/' + arguments.length;
  }
  function sloppyPrim(a, b) {
    return typeof this + ':' + this + '/' + a + '/' + b + '/' + arguments.length;
  }
  function strictText(a, b) {
    'use strict';
    return (this === null ? 'null' : this === undefined ? 'undefined' : String(this)) +
      '/' + a + '/' + b + '/' + arguments.length;
  }
  const cap = 17;
  function capTarget(a) { return a + cap; }
  const arrowTarget = (a, b) => a * b + 5;
  async function asyncTarget(a, b) { return a + b; }
  function* genTarget(a, b) { return a * b + 9; }
  function boundTarget(a, b) {
    'use strict';
    return this + '/' + a + '/' + b + '/' + arguments.length;
  }
  const bound = boundTarget.bind('b', 1);
  const proxyTarget = new Proxy((a, b) => 'p:' + a + ',' + b, {});
  class ClassTarget { constructor(a) { this.a = a; } }
  function customTarget(a, b) { return a + b; }
  customTarget.apply = function (thisArg, args) {
    return 'custom:' + thisArg + ':' + args.length + ':' + args[0];
  };

  function fTake() { return take.apply(null, arguments); }
  function fSloppyBox() { return sloppyText.apply('box', arguments); }
  function fSloppyNull() { return sloppyText.apply(null, arguments); }
  function fSloppyUndef() { return sloppyText.apply(undefined, arguments); }
  function fSloppyPrim() { return sloppyPrim.apply('p', arguments); }
  function fStrictBox() { return strictText.apply('box', arguments); }
  function fStrictNull() { return strictText.apply(null, arguments); }
  function fStrictPrim() { return strictText.apply(5, arguments); }
  function fArrow() { return arrowTarget.apply(null, arguments); }
  function fCap() { return capTarget.apply(null, arguments); }
  function fAsync() { return asyncTarget.apply(null, arguments); }
  function fGen() { return genTarget.apply(null, arguments); }
  function fBound() { return bound.apply(null, arguments); }
  function fProxy() { return proxyTarget.apply(null, arguments); }
  function fClass() {
    try {
      ClassTarget.apply(null, arguments);
      return 'ok';
    } catch (e) {
      return e.name;
    }
  }
  function fMax() { return Math.max.apply(null, arguments); }
  function mapped(a) {
    a = 99;
    return take.apply(null, arguments);
  }
  function written(a) {
    arguments[0] = 88;
    return take.apply(null, arguments);
  }
  function callCustom() { return customTarget.apply('s', arguments); }
  function rec(n) { return rec.apply(null, arguments); }
  function fRec() {
    try {
      rec(1);
      return 'ok';
    } catch (e) {
      return e.name;
    }
  }
  let out = '';
  for (let round = 0; round < 3; round++) {
    out = [
      fTake(),
      fTake(1),
      fTake(1, 2),
      fTake(1, 2, 3),
      fTake(1, 2, 3, 4),
      fTake(1, 2, 3, 4, 5, 6, 7, 8, 9),
      fSloppyBox(2, 3),
      fSloppyNull(2),
      fSloppyUndef(2),
      fSloppyPrim(2),
      fStrictBox(2, 3),
      fStrictNull(2),
      fStrictPrim(2),
      fArrow(3, 4),
      fCap(5),
      typeof fAsync(2, 3).then,
      fGen(2, 3).next().value,
      fBound(2),
      fProxy(2, 3),
      fClass(1),
      fMax(3, 9, 4),
      mapped(1, 2),
      written(1, 2),
      callCustom(7, 8),
      fRec(),
    ].join('|');
  }
  return out;
})()
"#;
        let expected = "0:|1:1|2:1,2|3:1,2,3|4:1,2,3,4|\
            9:1,2,3,4,5,6,7,8,9|box/2/3/2|g/2/undefined/1|g/2/undefined/1|\
            object:p/2/undefined/1|box/2/3/2|null/2/undefined/1|5/2/undefined/1|\
            17|22|function|15|b/1/2/2|p:2,3|TypeError|9|2:99,2|2:88,2|\
            custom:s:2:7|RangeError";
        assert_eq!(eval(source), expected);
    }

    #[test]
    fn apply_arguments_in_loop_counters_parked_gen_wide_lazy_eviction_and_async() {
        let setup = r#"
function sum(a, b, c) { return (a || 0) + (b || 0) + (c || 0); }
function fwd() { return sum.apply(null, arguments); }
async function syncSum(a, b) { return a + b; }
function fwdAsync() { return syncSum.apply(null, arguments); }
var asyncOut = '';
var parked = 0;
function* gen() { yield 1; yield 2; yield 3; yield 4; }
"#;
        let mut engine = Engine::new().expect("engine");
        engine.eval_script(setup).expect("setup");
        let before_runs = total(Event::NestedRun);
        let before_slow = total(Event::SlowCall);
        let before_args = total(Event::ArgumentsObject);
        let loop_source = "let s = 0; for (let i = 0; i < 40; i++) \
            s += fwd() + fwd(i) + fwd(i, 2) + fwd(i, 2, 3); s";
        assert_eq!(engine.eval_script(loop_source).expect("loop"), "2620");
        if !cfg!(feature = "gc_zeal") {
            assert_eq!(total(Event::NestedRun) - before_runs, 1);
            assert_eq!(total(Event::SlowCall) - before_slow, 0);
            assert_eq!(total(Event::ArgumentsObject) - before_args, 0);
        }

        engine.realm_mut().vm.chunks.note_eviction();
        assert_eq!(engine.eval_script("fwd(5, 6)").expect("evicted"), "11");

        let promise = engine
            .eval_value("fwdAsync(4, 5).then(v => { asyncOut = v; })")
            .expect("async apply");
        crate::finish_job(
            &mut engine.realm_mut().vm,
            &mut crate::DefaultHost,
            promise,
            usize::MAX,
        )
        .expect("jobs");
        assert_eq!(engine.eval_script("asyncOut").expect("async out"), "9");

        assert_eq!(
            engine
                .eval_script("for (const x of gen()) parked += fwd(x, 2); parked")
                .expect("parked"),
            "18"
        );

        let mut wide = String::from("(() => { let v0 = 0");
        for index in 1..300 {
            wide.push_str(&format!(", v{index} = {index}"));
        }
        wide.push_str("; return [fwd(v298, v299), v298, v299].join(','); })()");
        assert_eq!(engine.eval_script(&wide).expect("wide"), "597,298,299");

        let mut lazy = Engine::new().expect("lazy");
        lazy.realm_mut().vm.enable_lazy_compilation_forced();
        lazy.eval_script(setup).expect("lazy setup");
        assert_eq!(lazy.eval_script("fwd(3, 4)").expect("lazy apply"), "7");
    }
}
