// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Runs small side-effect-free JS functions without a call frame from packed plans.
//! Any read miss or unsupported operation returns `Value::EMPTY` before visible state changes.

use crate::compiler::bytecode::entry::{
    Entry, LEAF_ARG_PLAN, LEAF_ARG_RETURN_THIS, LEAF_ARG_RETURN_UNDEFINED, TRIVIAL_LEAF,
    TRIVIAL_SUB_ARGS, TrivialTag,
};
use crate::compiler::bytecode::leaf_plan::{
    LEAF_ARG_EQ_CONSTS, LEAF_ARG_IN_RANGES, LEAF_BIT_ASSIGN_THIS_GLOBAL,
    LEAF_BIT_TEST_OR_EQ_THIS_GLOBAL, LEAF_CMP_ARG_PROPS, LEAF_CMP_THIS_GLOBAL_PROP,
    LEAF_INC_THIS_PROP, LEAF_SELECT_THIS_GLOBAL_PROP, LEAF_SET_THIS_PROP, LEAF_THIS_PROP_ELEM_ARG,
    LEAF_THIS_PROP_PROP, LEAF_TYPEOF_ARG, decode_leaf_plan,
};
use crate::compiler::bytecode::{ChunkBody, CompareTest, Opcode, decode_bx, decode_op};
use crate::heap::UpvalListId;
use crate::value::{ChunkId, ObjectId, ShapeId, Value};

use super::super::compare_jumps::{compare_values, is_prim};
use super::super::dispatch_cold::{
    bool_value, compare_fast, fast_add_imm, fast_bit_op, fast_get_elem, fast_sub, strict_eq_fast,
};
use super::super::Vm;

#[inline(always)]
fn p1(plan: u64) -> u8 {
    (plan >> 8) as u8
}
#[inline(always)]
fn p2(plan: u64) -> u8 {
    (plan >> 16) as u8
}
#[inline(always)]
fn p3(plan: u64) -> u8 {
    (plan >> 24) as u8
}
#[inline(always)]
fn p4(plan: u64) -> u8 {
    (plan >> 32) as u8
}
#[inline(always)]
fn p5(plan: u64) -> u8 {
    (plan >> 40) as u8
}
#[inline(always)]
fn p6(plan: u64) -> u8 {
    (plan >> 48) as u8
}

fn read_leaf_upval_opt(vm: &Vm, list: UpvalListId, index: usize) -> Option<Value> {
    let upval = vm.heap.upval_lists.slice(list).get(index)?;
    let cell = *vm.heap.upvalues.get_raw(upval.raw())?;
    if let Some(value) = cell.closed_value() {
        Some(value)
    } else {
        Some(
            vm.regs
                .get(cell.slot_unchecked())
                .copied()
                .unwrap_or(Value::UNDEFINED),
        )
    }
}

fn leaf_const(vm: &Vm, chunk: ChunkId, index: usize) -> Value {
    vm.chunks
        .get(chunk)
        .and_then(|c| c.as_resident())
        .and_then(|body| body.consts.get(index))
        .copied()
        .unwrap_or(Value::EMPTY)
}

fn leaf_cmp_imm_or_const(body: &ChunkBody, pc: usize) -> Option<i32> {
    let &word = body.code.get(pc)?;
    match decode_op(word) {
        Opcode::CmpImmJmp | Opcode::LeJmpFalseImm => Some(i32::from(decode_bx(word))),
        Opcode::CmpConstJmp => body
            .consts
            .get(usize::from(decode_bx(word)))
            .and_then(|value| value.as_i32()),
        _ => None,
    }
}

#[inline(always)]
fn leaf_arg(regs: &[Value], base: usize, argc: usize, idx: u8) -> Value {
    if usize::from(idx) <= argc {
        regs.get(base + usize::from(idx))
            .copied()
            .unwrap_or(Value::UNDEFINED)
    } else {
        Value::UNDEFINED
    }
}

#[inline(always)]
fn leaf_global(vm: &Vm, code: &[u32], pc: u8) -> Value {
    let Some(&word) = code.get(usize::from(pc)) else {
        return Value::EMPTY;
    };
    if decode_op(word) != Opcode::GetGlobalSlot {
        return Value::EMPTY;
    }
    let value = vm.global_at(decode_bx(word));
    if value.is_empty() {
        Value::EMPTY
    } else {
        value
    }
}

fn prim_value(prim: u8) -> Option<Value> {
    Some(match prim {
        0 => Value::UNDEFINED,
        1 => Value::NULL,
        2 => Value::FALSE,
        3 => Value::TRUE,
        _ => return None,
    })
}

fn compare_test(value: u8) -> Option<CompareTest> {
    Some(match value {
        0 => CompareTest::StrictEq,
        1 => CompareTest::LooseEq,
        2 => CompareTest::Lt,
        3 => CompareTest::Le,
        4 => CompareTest::Gt,
        5 => CompareTest::Ge,
        _ => return None,
    })
}

fn leaf_cmp(vm: &Vm, op: u8, left: Value, right: Value) -> Option<bool> {
    match op {
        0 => super::super::fast_ops::loose_eq_fast(vm, left, right),
        1 => super::super::fast_ops::loose_eq_fast(vm, left, right).map(|equal| !equal),
        2 => strict_eq_fast(left, right),
        3 => strict_eq_fast(left, right).map(|equal| !equal),
        4 => compare_fast(Opcode::Lt, left, right),
        5 => compare_fast(Opcode::Le, left, right),
        6 => compare_fast(Opcode::Lt, right, left),
        7 => compare_fast(Opcode::Le, right, left),
        _ => None,
    }
}

#[cold]
#[inline(never)]
fn demote_on_bailout(vm: &mut Vm, chunk: ChunkId, entry: Entry, method_slot: Option<usize>) {
    if vm.call_cache.note_leaf_bailout(chunk, method_slot)
        && entry.is_general_leaf()
        && let Some(slot) = vm.chunks.get_mut(chunk)
    {
        slot.entry = slot.entry.without_leaf();
    }
}

#[inline(never)]
pub(super) fn run_leaf_proto(vm: &mut Vm, slot: u32, a_argc: u32) -> Value {
    let Some(caller) = vm.frames.last() else {
        return Value::EMPTY;
    };
    if vm.frames.len() >= caller.call_depth(vm.heap.call_limit()) {
        return Value::EMPTY;
    }
    let a = a_argc as u8;
    let argc = (a_argc >> 8) as usize;
    let base = caller.reg_base() as usize + usize::from(a) + 1;
    let cached = {
        let Some(entries) = vm.call_cache.methods_ref() else {
            return Value::EMPTY;
        };
        entries[slot as usize & super::cache::METHOD_MASK]
    };
    let Some(chunk) = cached.chunk else {
        return Value::EMPTY;
    };
    let entry = cached.entry;
    let upvals = if entry.has(Entry::CAPTURES) {
        let Some(closure) = cached.closure else {
            return Value::EMPTY;
        };
        super::start::closure_parts(vm, closure)
            .and_then(|(idx, _, marks)| super::start::closure_upval_list(&vm.heap, idx, marks))
    } else {
        None
    };
    run_leaf_entry::<false>(vm, chunk, entry, base, argc, upvals, Some(slot as usize))
}

#[inline(never)]
pub(super) fn run_leaf_call(vm: &mut Vm, chunk_raw: u32, closure_index: u32, site: u64) -> Value {
    let a = site as u8;
    let argc = ((site >> 8) as u8) as usize;
    let marks = (site >> 16) as u16;
    let caller_base = (site >> 32) as usize;
    let base = caller_base + usize::from(a) + 1;
    let Some(chunk) = core::num::NonZeroU32::new(chunk_raw).map(ChunkId::new) else {
        return Value::EMPTY;
    };
    let Some(cached) = super::cache::lookup(&mut vm.chunks, &mut vm.call_cache, chunk) else {
        return Value::EMPTY;
    };
    let entry = cached.entry;
    let upvals = if entry.has(Entry::CAPTURES) {
        super::start::closure_upval_list(&vm.heap, closure_index, marks)
    } else {
        None
    };
    run_leaf_entry::<true>(vm, chunk, entry, base, argc, upvals, None)
}

fn run_leaf_entry<const CHECK_THIS: bool>(
    vm: &mut Vm,
    chunk: ChunkId,
    entry: Entry,
    base: usize,
    argc: usize,
    upvals: Option<UpvalListId>,
    method_slot: Option<usize>,
) -> Value {
    let Some(raw_this) = vm.regs.get(base).copied() else {
        return Value::EMPTY;
    };
    let this = if CHECK_THIS && entry.has(Entry::CONVERTS_THIS) && !raw_this.is_object() {
        if !raw_this.is_nullish() {
            demote_on_bailout(vm, chunk, entry, method_slot);
            return Value::EMPTY;
        }
        let Some(global) = vm.global_object else {
            return Value::EMPTY;
        };
        Value::from_object(global)
    } else {
        raw_this
    };
    let result = leaf_tag_result(vm, chunk, entry, this, base, argc, upvals);
    if result.is_empty() {
        demote_on_bailout(vm, chunk, entry, method_slot);
        return Value::EMPTY;
    }
    result
}

fn leaf_tag_result(
    vm: &mut Vm,
    chunk: ChunkId,
    entry: Entry,
    this: Value,
    base: usize,
    argc: usize,
    upvals: Option<UpvalListId>,
) -> Value {
    let tag = entry.trivial_tag();
    let arg = entry.trivial_arg();
    match tag {
        tag if tag == TrivialTag::Prim as u8 => match arg {
            0 => Value::UNDEFINED,
            1 => Value::NULL,
            2 => Value::FALSE,
            3 => Value::TRUE,
            4 => this,
            _ => Value::EMPTY,
        },
        tag if tag == TrivialTag::Smi as u8 => Value::from_i32(i32::from(arg as i16)),
        tag if tag == TrivialTag::ConstIdx as u8 => leaf_const(vm, chunk, usize::from(arg)),
        tag if tag == TrivialTag::UpvalIdx as u8 => {
            let Some(list) = upvals else {
                return Value::EMPTY;
            };
            read_leaf_upval_opt(vm, list, usize::from(arg)).unwrap_or(Value::EMPTY)
        }
        tag if tag == TrivialTag::OwnFieldIc as u8 => {
            let body = vm.chunks.get(chunk).and_then(|c| c.as_resident());
            let Some((ic, pics)) =
                body.and_then(|b| b.ics.get(usize::from(arg as u8)).map(|ic| (ic, &b.pics)))
            else {
                return Value::EMPTY;
            };
            super::super::ic::leaf_get_prop(vm, ic, pics, this)
        }
        tag if tag == TRIVIAL_SUB_ARGS => {
            let left = if argc >= 1 {
                vm.regs.get(base + 1).copied().unwrap_or(Value::UNDEFINED)
            } else {
                Value::UNDEFINED
            };
            let right = if argc >= 2 {
                vm.regs.get(base + 2).copied().unwrap_or(Value::UNDEFINED)
            } else {
                Value::UNDEFINED
            };
            let (a, b) = if arg != 0 {
                (right, left)
            } else {
                (left, right)
            };
            fast_sub(a, b).unwrap_or(Value::EMPTY)
        }
        tag if tag == TRIVIAL_LEAF => match arg {
            LEAF_ARG_PLAN => run_leaf_plan_entry(vm, chunk, this, base, argc),
            LEAF_ARG_RETURN_UNDEFINED => Value::UNDEFINED,
            LEAF_ARG_RETURN_THIS => this,
            1..=255 => leaf_arg(&vm.regs, base, argc, arg as u8),
            _ => Value::EMPTY,
        },
        _ => Value::EMPTY,
    }
}

fn run_leaf_plan_entry(
    vm: &mut Vm,
    chunk: ChunkId,
    this: Value,
    base: usize,
    argc: usize,
) -> Value {
    let evictions = vm.chunks.evictions();
    if evictions == u32::MAX {
        return Value::EMPTY;
    }
    let plan = match vm.call_cache.leaf_plan_at(chunk, evictions) {
        Some(plan) => plan,
        None => fill_leaf_plan(vm, chunk, evictions),
    };
    if plan == 0 {
        return Value::EMPTY;
    }
    run_leaf_plan(vm, chunk, this, base, argc, plan)
}

#[cold]
#[inline(never)]
fn fill_leaf_plan(vm: &mut Vm, chunk: ChunkId, evictions: u32) -> u64 {
    let plan = vm
        .chunks
        .get(chunk)
        .and_then(|c| c.as_resident())
        .and_then(decode_leaf_plan)
        .unwrap_or(0);
    vm.call_cache.record_leaf_plan(chunk, evictions, plan);
    plan
}

fn run_leaf_plan(
    vm: &mut Vm,
    chunk: ChunkId,
    this: Value,
    base: usize,
    argc: usize,
    plan: u64,
) -> Value {
    let kind = plan as u8;
    if matches!(
        kind,
        LEAF_SET_THIS_PROP | LEAF_BIT_ASSIGN_THIS_GLOBAL | LEAF_INC_THIS_PROP
    ) {
        return run_leaf_write_plan(vm, chunk, this, base, argc, plan);
    }
    let Some(body) = vm.chunks.get(chunk).and_then(|c| c.as_resident()) else {
        return Value::EMPTY;
    };
    run_leaf_read_plan(vm, body, this, base, argc, plan)
}

fn run_leaf_read_plan(
    vm: &Vm,
    body: &ChunkBody,
    this: Value,
    base: usize,
    argc: usize,
    plan: u64,
) -> Value {
    let code = &body.code[..];
    match plan as u8 {
        LEAF_THIS_PROP_PROP => {
            let Some(ic0) = body.ics.get(usize::from(p1(plan))) else {
                return Value::EMPTY;
            };
            let v0 = super::super::ic::leaf_get_prop(vm, ic0, &body.pics, this);
            let Some(ic1) = body.ics.get(usize::from(p2(plan))) else {
                return Value::EMPTY;
            };
            super::super::ic::leaf_get_prop(vm, ic1, &body.pics, v0)
        }
        LEAF_THIS_PROP_ELEM_ARG => {
            let Some(ic) = body.ics.get(usize::from(p1(plan))) else {
                return Value::EMPTY;
            };
            let arr = super::super::ic::leaf_get_prop(vm, ic, &body.pics, this);
            if arr.is_empty() {
                return Value::EMPTY;
            }
            let arg = leaf_arg(&vm.regs, base, argc, p2(plan));
            fast_get_elem(vm, arr, arg).unwrap_or(Value::EMPTY)
        }
        LEAF_BIT_TEST_OR_EQ_THIS_GLOBAL => {
            let (ic0, ic1) = (p1(plan), p2(plan));
            let Some(ic) = body.ics.get(usize::from(ic0)) else {
                return Value::EMPTY;
            };
            let v0 = super::super::ic::leaf_get_prop(vm, ic, &body.pics, this);
            if v0.is_empty() {
                return Value::EMPTY;
            }
            let g0 = leaf_global(vm, code, p3(plan));
            if g0.is_empty() {
                return Value::EMPTY;
            }
            let Some(masked) = fast_bit_op(Opcode::BitAnd, v0, g0) else {
                return Value::EMPTY;
            };
            if masked.is_i32() && masked.as_i32_unchecked() != 0 {
                return Value::TRUE;
            }
            let v1 = if ic1 == ic0 {
                v0
            } else {
                let Some(ic) = body.ics.get(usize::from(ic1)) else {
                    return Value::EMPTY;
                };
                let value = super::super::ic::leaf_get_prop(vm, ic, &body.pics, this);
                if value.is_empty() {
                    return Value::EMPTY;
                }
                value
            };
            let g1 = leaf_global(vm, code, p4(plan));
            if g1.is_empty() {
                return Value::EMPTY;
            }
            let equal = if p5(plan) != 0 {
                strict_eq_fast(v1, g1)
            } else {
                super::super::fast_ops::loose_eq_fast(vm, v1, g1)
            };
            let Some(equal) = equal else {
                return Value::EMPTY;
            };
            bool_value(equal)
        }
        LEAF_CMP_THIS_GLOBAL_PROP => {
            let Some(ic0) = body.ics.get(usize::from(p1(plan))) else {
                return Value::EMPTY;
            };
            let v0 = super::super::ic::leaf_get_prop(vm, ic0, &body.pics, this);
            if v0.is_empty() {
                return Value::EMPTY;
            }
            let g = leaf_global(vm, code, p2(plan));
            if g.is_empty() {
                return Value::EMPTY;
            }
            let Some(ic1) = body.ics.get(usize::from(p3(plan))) else {
                return Value::EMPTY;
            };
            let v1 = super::super::ic::leaf_get_prop(vm, ic1, &body.pics, g);
            if v1.is_empty() {
                return Value::EMPTY;
            }
            let Some(result) = leaf_cmp(vm, p4(plan), v0, v1) else {
                return Value::EMPTY;
            };
            bool_value(result)
        }
        LEAF_SELECT_THIS_GLOBAL_PROP => {
            let Some(ic0) = body.ics.get(usize::from(p1(plan))) else {
                return Value::EMPTY;
            };
            let v0 = super::super::ic::leaf_get_prop(vm, ic0, &body.pics, this);
            if v0.is_empty() {
                return Value::EMPTY;
            }
            let g = leaf_global(vm, code, p2(plan));
            if g.is_empty() {
                return Value::EMPTY;
            }
            let Some(ic1) = body.ics.get(usize::from(p3(plan))) else {
                return Value::EMPTY;
            };
            let v1 = super::super::ic::leaf_get_prop(vm, ic1, &body.pics, g);
            if v1.is_empty() {
                return Value::EMPTY;
            }
            let Some(test) = compare_test(p6(plan)) else {
                return Value::EMPTY;
            };
            let Some(matched) = compare_values(vm, test, v0, v1) else {
                return Value::EMPTY;
            };
            let chosen = if matched { p4(plan) } else { p5(plan) };
            let Some(ic) = body.ics.get(usize::from(chosen)) else {
                return Value::EMPTY;
            };
            super::super::ic::leaf_get_prop(vm, ic, &body.pics, this)
        }
        LEAF_CMP_ARG_PROPS => {
            let left = leaf_arg(&vm.regs, base, argc, p1(plan));
            let right = leaf_arg(&vm.regs, base, argc, p3(plan));
            let Some(ic_a) = body.ics.get(usize::from(p2(plan))) else {
                return Value::EMPTY;
            };
            let v0 = super::super::ic::leaf_get_prop(vm, ic_a, &body.pics, left);
            if v0.is_empty() {
                return Value::EMPTY;
            }
            let Some(ic_b) = body.ics.get(usize::from(p4(plan))) else {
                return Value::EMPTY;
            };
            let v1 = super::super::ic::leaf_get_prop(vm, ic_b, &body.pics, right);
            if v1.is_empty() {
                return Value::EMPTY;
            }
            let Some(result) = leaf_cmp(vm, p5(plan), v0, v1) else {
                return Value::EMPTY;
            };
            bool_value(result)
        }
        LEAF_ARG_EQ_CONSTS => {
            let arg = leaf_arg(&vm.regs, base, argc, p1(plan));
            if !arg.is_i32() {
                return if arg.is_f64() {
                    Value::EMPTY
                } else {
                    Value::FALSE
                };
            }
            let count = p2(plan);
            if !(2..=4).contains(&count) {
                return Value::EMPTY;
            }
            let x = arg.as_i32_unchecked();
            for i in 0..usize::from(count) {
                let Some(val) = leaf_cmp_imm_or_const(body, i * 2) else {
                    return Value::EMPTY;
                };
                if val == x {
                    return Value::TRUE;
                }
            }
            Value::FALSE
        }
        LEAF_ARG_IN_RANGES => {
            let arg = leaf_arg(&vm.regs, base, argc, p1(plan));
            if !arg.is_i32() {
                return Value::EMPTY;
            }
            let x = arg.as_i32_unchecked();
            let (Some(lo0), Some(hi0)) = (
                leaf_cmp_imm_or_const(body, usize::from(p3(plan))),
                leaf_cmp_imm_or_const(body, usize::from(p4(plan))),
            ) else {
                return Value::EMPTY;
            };
            let mut matched = x >= lo0 && x <= hi0;
            let count = p2(plan);
            if count == 2 {
                let (Some(lo1), Some(hi1)) = (
                    leaf_cmp_imm_or_const(body, usize::from(p5(plan))),
                    leaf_cmp_imm_or_const(body, usize::from(p6(plan))),
                ) else {
                    return Value::EMPTY;
                };
                matched = matched || (x >= lo1 && x <= hi1);
            } else if count != 1 {
                return Value::EMPTY;
            }
            bool_value(matched)
        }
        LEAF_TYPEOF_ARG => {
            let arg = leaf_arg(&vm.regs, base, argc, p1(plan));
            if p3(plan) != 0 && arg.is_null() {
                return Value::FALSE;
            }
            bool_value(is_prim(vm, arg, u16::from(p2(plan))))
        }
        _ => Value::EMPTY,
    }
}

fn prepare_write(
    vm: &Vm,
    body: &ChunkBody,
    this: Value,
    base: usize,
    argc: usize,
    plan: u64,
) -> Option<(ObjectId, ShapeId, u32, Value, Value)> {
    let kind = plan as u8;
    let (value, result) = match kind {
        LEAF_SET_THIS_PROP => {
            let value = match p2(plan) {
                0 => prim_value(p3(plan))?,
                1 => leaf_arg(&vm.regs, base, argc, p3(plan)),
                2 => leaf_global(vm, &body.code, p3(plan)),
                _ => {
                    let g = leaf_global(vm, &body.code, p3(plan));
                    if g.is_empty() {
                        return None;
                    }
                    let ic = body.ics.get(usize::from(p4(plan)))?;
                    super::super::ic::leaf_get_prop(vm, ic, &body.pics, g)
                }
            };
            if value.is_empty() {
                return None;
            }
            (value, Value::UNDEFINED)
        }
        LEAF_BIT_ASSIGN_THIS_GLOBAL => {
            let ic = body.ics.get(usize::from(p1(plan)))?;
            let cur = super::super::ic::leaf_get_prop(vm, ic, &body.pics, this);
            if cur.is_empty() {
                return None;
            }
            let g = leaf_global(vm, &body.code, p3(plan));
            if g.is_empty() {
                return None;
            }
            let op = match p4(plan) {
                0 => Opcode::BitAnd,
                1 => Opcode::BitOr,
                2 => Opcode::BitXor,
                _ => return None,
            };
            let res = fast_bit_op(op, cur, g)?;
            (res, Value::UNDEFINED)
        }
        LEAF_INC_THIS_PROP => {
            let ic = body.ics.get(usize::from(p1(plan)))?;
            let cur = super::super::ic::leaf_get_prop(vm, ic, &body.pics, this);
            if cur.is_empty() {
                return None;
            }
            let delta = p3(plan) as i8 as i32;
            let next = fast_add_imm(cur, delta, true)?;
            let result = match p4(plan) {
                0 => cur,
                1 => next,
                2 => Value::UNDEFINED,
                _ => return None,
            };
            (next, result)
        }
        _ => return None,
    };
    let ic_index = match kind {
        LEAF_SET_THIS_PROP => p1(plan),
        LEAF_BIT_ASSIGN_THIS_GLOBAL | LEAF_INC_THIS_PROP => p2(plan),
        _ => return None,
    };
    let ic = body.ics.get(usize::from(ic_index))?;
    let (id, shape, slot) = super::super::ic::leaf_find_writable_own(vm, ic, &body.pics, this)?;
    Some((id, shape, slot, value, result))
}

fn run_leaf_write_plan(
    vm: &mut Vm,
    chunk: ChunkId,
    this: Value,
    base: usize,
    argc: usize,
    plan: u64,
) -> Value {
    let prepared = {
        let Some(body) = vm.chunks.get(chunk).and_then(|c| c.as_resident()) else {
            return Value::EMPTY;
        };
        prepare_write(vm, body, this, base, argc, plan)
    };
    let Some((id, shape, slot, value, result)) = prepared else {
        return Value::EMPTY;
    };
    if super::super::ic::leaf_store_own(vm, id, shape, slot, value) {
        result
    } else {
        Value::EMPTY
    }
}

#[cfg(test)]
#[path = "leaf_tests.rs"]
mod tests;
