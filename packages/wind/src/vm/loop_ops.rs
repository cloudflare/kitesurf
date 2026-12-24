// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions with their own number behind `Ext` that short loops run all the time. They stay
//! in the running function, so the interpreter loop can go on without looking anything up.

use core::num::NonZeroI32;

use super::{Vm, decode_extop, iter, ops, upvalue};
use crate::compiler::bytecode::{ExtOp, REST_LENGTH_ONLY, REST_MATERIALIZE, decode_a, decode_bx};
use crate::value::Value;

const STEP_TWO: NonZeroI32 = NonZeroI32::new(2).unwrap();

const IN_LOOP: u64 = set_of(&[
    ExtOp::BitNot,
    ExtOp::TypeOf,
    ExtOp::NewClosure,
    ExtOp::CloseUpvals,
    ExtOp::NewArray,
    ExtOp::RestParams,
    ExtOp::TemplateConcat,
    ExtOp::AddJoin,
    ExtOp::ToAddPrim,
    ExtOp::ForInStart,
    ExtOp::ForInNext,
    ExtOp::FindScope,
]);

const fn set_of(ops: &[ExtOp]) -> u64 {
    let (mut set, mut index) = (0, 0);
    while index < ops.len() {
        set |= 1 << ops[index] as u32;
        index += 1;
    }
    set
}

/// Whether `run` knows this instruction. The loop asks for every one behind `Ext`, and a set
/// takes the same code there however many it has.
#[inline(always)]
pub(super) fn runs_in_loop(op: u8) -> bool {
    (op < 64 && (IN_LOOP >> op) & 1 != 0)
        || op == ExtOp::IterOpen as u8
        || op == ExtOp::IterSkipClose as u8
}

/// Runs an instruction without the way through `exec_ext`, which does more than most of these.
/// Returns `None` when it has to go there, and has changed nothing then.
#[inline(never)]
pub(super) fn run(vm: &mut Vm, word: u32, payload: u32) -> Option<NonZeroI32> {
    let op = decode_extop(decode_a(word))?;
    let base = vm.top_reg_base();
    match op {
        ExtOp::BitNot => bit_not(vm, base, word, payload),
        ExtOp::ToAddPrim => to_add_prim(vm, base, payload),
        ExtOp::TypeOf => typeof_reg(vm, base, word, payload),
        ExtOp::NewArray => new_array(vm, base, word, payload),
        ExtOp::TemplateConcat => template_concat(vm, base, word, payload),
        ExtOp::AddJoin => add_join(vm, base, word, payload),
        ExtOp::IterOpen => iter::builtin::open_array_fast(vm, base, word, payload),
        ExtOp::IterSkipClose => iter::builtin::skip_close_array_fast(vm, base, word, payload),
        ExtOp::ForInNext => {
            let arg0 = decode_bx(word);
            iter::for_in_next_fast(vm, base, arg0 as u8, (arg0 >> 8) as u8, payload)
        }
        ExtOp::ForInStart => {
            let dst = decode_bx(word) as u8;
            iter::for_in_start_fast(vm, base, dst, payload as u8).then_some(STEP_TWO)
        }
        ExtOp::NewClosure | ExtOp::CloseUpvals => upvalue_op(vm, word, payload),
        ExtOp::FindScope => super::cold_ops::skip_empty_scope_step(vm, base, word, payload),
        ExtOp::RestParams => rest_in_loop(vm, word, payload).then_some(STEP_TWO),
        _ => None,
    }
}

/// Writes the result to the destination register, which is missing when the frame is short.
#[inline]
fn store(vm: &mut Vm, base: usize, word: u32, result: Value) -> Option<NonZeroI32> {
    if let Some(slot) = vm.regs.get_mut(base + usize::from(decode_bx(word) as u8)) {
        *slot = result;
    }
    Some(STEP_TWO)
}

/// `~value` for an integer or float register; other values need the host path.
#[inline]
fn bit_not(vm: &mut Vm, base: usize, word: u32, payload: u32) -> Option<NonZeroI32> {
    let value = *vm.regs.get(base + usize::from(payload as u8))?;
    let int = if value.is_i32() {
        value.as_i32_unchecked()
    } else if value.is_f64() {
        crate::builtins::number_ops::to_int32(value.as_f64_unchecked())
    } else {
        return None;
    };
    store(vm, base, word, Value::from_i32(!int))
}

/// An operand that is already a primitive needs no conversion before the addition.
#[inline]
fn to_add_prim(vm: &Vm, base: usize, payload: u32) -> Option<NonZeroI32> {
    let primitive = vm
        .regs
        .get(base + usize::from(payload as u8))
        .is_none_or(|value| !value.is_object() && !value.is_symbol());
    primitive.then_some(STEP_TWO)
}

/// `typeof` of one register, which is undefined when the register is missing.
#[inline]
fn typeof_reg(vm: &mut Vm, base: usize, word: u32, payload: u32) -> Option<NonZeroI32> {
    let source = vm.regs.get(base + usize::from(payload as u8)).copied();
    let result = ops::typeof_value(vm, source.unwrap_or(Value::UNDEFINED));
    store(vm, base, word, result)
}

/// The register window that `NewArray`, `TemplateConcat` and `AddJoin` read.
#[inline]
fn window(payload: u32) -> (u8, u8) {
    (payload as u8, (payload >> 8) as u8)
}

#[inline]
fn new_array(vm: &mut Vm, base: usize, word: u32, payload: u32) -> Option<NonZeroI32> {
    let (first, count) = window(payload);
    let result = iter::array_from_window(vm, base, first, count);
    store(vm, base, word, result)
}

#[inline]
fn template_concat(vm: &mut Vm, base: usize, word: u32, payload: u32) -> Option<NonZeroI32> {
    let (first, count) = window(payload);
    let result = iter::short_template(vm, base, first, count)?;
    store(vm, base, word, result)
}

#[inline]
fn add_join(vm: &mut Vm, base: usize, word: u32, payload: u32) -> Option<NonZeroI32> {
    let (first, count) = window(payload);
    let result = iter::short_add_join(vm, base, first, count)?;
    store(vm, base, word, result)
}

/// Closure creation and scope closing: a call each time, but not a per-iteration op.
#[inline(never)]
fn upvalue_op(vm: &mut Vm, word: u32, payload: u32) -> Option<NonZeroI32> {
    upvalue::run_in_loop(vm, word, payload).then_some(STEP_TWO)
}

/// Rest arguments run once per call, so they stay out of the loop-op frame.
#[inline(never)]
#[cold]
#[optimize(size)]
fn rest_in_loop(vm: &mut Vm, word: u32, payload: u32) -> bool {
    let bx = decode_bx(word);
    let mode = (bx >> 8) as u8;
    if mode == 0 {
        return false;
    }
    let Some(frame) = vm.frames.last().copied() else {
        return false;
    };
    let slot = frame.reg_base as usize + usize::from(bx as u8);
    if mode == REST_LENGTH_ONLY {
        let len = frame.argc.saturating_sub(payload as u16) as i32;
        if let Some(reg) = vm.regs.get_mut(slot) {
            *reg = Value::from_i32(len);
        }
        return true;
    }
    if mode == REST_MATERIALIZE {
        return vm.regs.get(slot).is_some_and(|v| !v.is_undefined());
    }
    if frame.argc <= u16::from(mode) {
        if let Some(reg) = vm.regs.get_mut(slot) {
            *reg = Value::UNDEFINED;
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    #[test]
    fn bit_not_fast_and_fallback_values() {
        let source = r#"
            function bnot(v) { return ~v; }
            var vals = [
                0, -1, 42, -2147483648, -0, 1.5, -1.9, NaN, Infinity, -Infinity,
                2147483648, 4294967296, "42", "", "abc", true, false, null, undefined,
                { valueOf() { return 7; } }
            ];
            var r1 = vals.map(bnot).join(",");
            var r2 = [
                ~0n, ~1n, ~(-1n), ~123456789012345678901234567890n,
                bnot({ valueOf() { return 5n; } })
            ].map(String).join(",");
            var symErr = "";
            try { bnot(Symbol("s")); } catch (e) { symErr = e.name; }
            var throwErr = "";
            try { bnot({ valueOf() { throw new RangeError("boom"); } }); }
            catch (e) { throwErr = e.name + ":" + e.message; }
            [r1, r2, symErr, throwErr].join("|")
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("bit_not"),
            "-1,0,-43,2147483647,-1,-2,0,-1,-1,-1,2147483647,-1,-43,-1,-1,-2,-1,-1,-1,-8\
             |-1,-2,0,-123456789012345678901234567891,-6|TypeError|RangeError:boom"
        );
    }
}
