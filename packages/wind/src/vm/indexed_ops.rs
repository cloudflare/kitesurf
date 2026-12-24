// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions that do the work of two to four. Numeric code computes an index before nearly
//! every element, and cuts nearly every sum to 32 bits.

use super::dispatch_cold::{Pin, fast_get_elem, fast_get_elem_index, fast_set_elem_index};
use super::{ExtOutcome, OpResult, Vm, ic, ops};
use crate::builtins::number_ops::to_int32;
use crate::compiler::bytecode::{ElemIndex, Opcode, WrapOperand, decode_a, decode_b, decode_c};
use crate::host::HostHooks;
use crate::value::{TAG_INT32, Value};

type Host<'a> = &'a mut dyn HostHooks<Vm>;

/// How an instruction ended that has stored its own result, as calls and element accesses do. It
/// fits in a machine register, unlike an `OpResult` or a `CallOutcome`, which go through memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Ran {
    Done,
    /// The loop continues in the top frame, like after `OpResult::Caught`. A call that pushed a
    /// frame ends in the same way.
    Caught,
    Unhandled,
}

impl From<Ran> for ExtOutcome {
    fn from(ran: Ran) -> Self {
        match ran {
            Ran::Done => Self::Continue,
            Ran::Caught => Self::Caught,
            Ran::Unhandled => Self::Unhandled,
        }
    }
}

/// Leaves with any result that is not a value, as `?` does with errors.
/// A caught exception has already moved the frame to its handler.
macro_rules! value_of {
    ($result:expr) => {
        match $result {
            OpResult::Value(value) => value,
            other => return other,
        }
    };
}

/// Returns a key that no offset or step can move out of the range of integers. The tag is the
/// largest one, so a single comparison checks the type and both ends.
#[inline(always)]
fn small_int(key: Value) -> Option<i32> {
    const END: u64 = 0x7FFF_0000;
    let int = key.to_bits().wrapping_sub(TAG_INT32);
    (int < END).then_some(int as i32)
}

/// The register `index` of the running function. What does not fit the loop finds the registers
/// itself, as each address that the loop gave away would keep its own variables in memory.
fn register(vm: &mut Vm, index: u8) -> &mut Value {
    let base = vm.top_reg_base();
    &mut vm.regs[base + usize::from(index)]
}

/// Stores the value of an instruction that ran outside of the loop.
/// The loop finds the registers again afterwards, as they may have moved.
fn settle(vm: &mut Vm, result: OpResult, dest: Option<u8>) -> Ran {
    let value = match result {
        OpResult::Value(value) => value,
        OpResult::Caught => return Ran::Caught,
        OpResult::Unhandled => return Ran::Unhandled,
    };
    if let Some(dest) = dest {
        *register(vm, dest) = value;
    }
    Ran::Done
}

/// Runs an `AddWrap` of two integers, or returns `false`.
/// The other operands are left to `add_wrap_rest`.
#[inline(always)]
pub(super) fn fast_add_wrap(pin: Pin, word: u32, operand: u32) -> bool {
    let left = pin.reg(usize::from(decode_b(word)));
    let right = pin.reg(usize::from(decode_c(word)));
    if !Value::both_i32(left, right) {
        return false;
    }
    let operand = WrapOperand::from_word(operand);
    let sum = operand.sum(left.as_i32_unchecked(), right.as_i32_unchecked());
    pin.set_reg(usize::from(decode_a(word)), Value::from_i32(sum));
    true
}

#[inline(never)]
pub(super) fn add_wrap_rest(vm: &mut Vm, word: u32, operand: u32, pc: u32, host: Host<'_>) -> Ran {
    let operand = WrapOperand::from_word(operand);
    let left = *register(vm, decode_b(word));
    let right = match operand.constant() {
        Some(constant) => Value::from_i32(constant),
        None => *register(vm, decode_c(word)),
    };
    let result = add_and_cut(vm, host, operand, (left, right), pc);
    settle(vm, result, Some(decode_a(word)))
}

fn add_and_cut(
    vm: &mut Vm,
    host: Host<'_>,
    operand: WrapOperand,
    (left, right): (Value, Value),
    pc: u32,
) -> OpResult {
    if let (Some(a), Some(b)) = (left.as_f64(), right.as_f64()) {
        let sum = if operand.subtracts() { a - b } else { a + b };
        return OpResult::Value(Value::from_i32(operand.cut(to_int32(sum))));
    }
    let sum = value_of!(if operand.subtracts() {
        ops::sub_slow(vm, host, left, right, pc)
    } else {
        ops::add_slow(vm, host, left, right, pc)
    });
    let (cut, mask) = operand.cutter();
    let roots = vm.enter_roots();
    vm.root_temp(sum);
    let result = ops::bitwise_slow(vm, host, cut, sum, Value::from_i32(mask), pc);
    vm.exit_roots(roots);
    result
}

/// Runs a `GetElemAt` whose key and element need no conversion, or returns `false` before
/// anything has happened. It must not use closures: only this function is sure to be inlined.
#[inline(always)]
pub(super) fn fast_get_at(vm: &Vm, pin: Pin, word: u32, index: u32) -> bool {
    let index = ElemIndex::from_word(index);
    let slot = usize::from(decode_c(word));
    let Some(key) = small_int(pin.reg(slot)) else {
        return false;
    };
    let Some(at) = index.index_u32(key) else {
        return false;
    };
    let object = pin.reg(usize::from(decode_b(word)));
    let Some(value) = fast_get_elem_index(vm, object, at) else {
        return false;
    };
    if value.to_bits() < index.least_bits() {
        return false;
    }
    pin.set_reg(slot, Value::from_i32(key + index.step_by()));
    pin.set_reg(usize::from(decode_a(word)), value);
    true
}

/// See `fast_get_at`. Appending to an array is part of this, and storing cannot run any code, so
/// the key may take its step afterwards.
#[inline(always)]
pub(super) fn fast_set_at(vm: &mut Vm, pin: Pin, word: u32, index: u32) -> bool {
    let index = ElemIndex::from_word(index);
    let slot = usize::from(decode_b(word));
    let Some(key) = small_int(pin.reg(slot)) else {
        return false;
    };
    let Some(at) = index.index_u32(key) else {
        return false;
    };
    let target = pin.reg(usize::from(decode_a(word)));
    let value = pin.reg(usize::from(decode_c(word)));
    if fast_set_elem_index(vm, target, at, value) != Some(true) {
        return false;
    }
    pin.set_reg(slot, Value::from_i32(key + index.step_by()));
    true
}

/// Runs a `GetElemAt` that needs a conversion, a getter or the prototypes.
/// Nothing of it has happened yet.
#[inline(never)]
pub(super) fn get_at_rest(vm: &mut Vm, word: u32, index: u32, pc: u32, host: Host<'_>) -> Ran {
    let index = ElemIndex::from_word(index);
    let object = *register(vm, decode_b(word));
    let place = (vm.top_reg_base() + usize::from(decode_c(word)), index);
    let result = if let Some(key) = number_key(vm, place) {
        read_at(vm, host, (object, key), index, pc)
    } else {
        let roots = vm.enter_roots();
        vm.root_temp(object);
        let result = match convert_key(vm, host, place, pc) {
            OpResult::Value(key) => {
                vm.root_temp(key);
                read_at(vm, host, (object, key), index, pc)
            }
            other => other,
        };
        vm.exit_roots(roots);
        result
    };
    settle(vm, result, Some(decode_a(word)))
}

fn read_at(
    vm: &mut Vm,
    host: Host<'_>,
    (object, key): (Value, Value),
    index: ElemIndex,
    pc: u32,
) -> OpResult {
    let mut value =
        fast_get_elem(vm, object, key).unwrap_or_else(|| ic::get_elem_by_name(vm, object, key));
    if value.is_empty() {
        value = value_of!(ic::get_elem_slow(vm, host, object, key, None, pc));
    }
    if !index.value_to_int() {
        return OpResult::Value(value);
    }
    if let Some(number) = value.as_f64() {
        return OpResult::Value(Value::from_i32(to_int32(number)));
    }
    let roots = vm.enter_roots();
    vm.root_temp(value);
    let result = ops::bitwise_slow(vm, host, Opcode::BitOr, value, Value::from_i32(0), pc);
    vm.exit_roots(roots);
    result
}

/// See `get_at_rest`. The value has been computed before this instruction, so only the key can
/// still need a conversion.
#[inline(never)]
pub(super) fn set_at_rest(vm: &mut Vm, word: u32, index: u32, pc: u32, host: Host<'_>) -> Ran {
    let index = ElemIndex::from_word(index);
    let target = *register(vm, decode_a(word));
    let value = *register(vm, decode_c(word));
    let place = (vm.top_reg_base() + usize::from(decode_b(word)), index);
    let result = if let Some(key) = number_key(vm, place) {
        write_at(vm, host, target, key, value, pc)
    } else {
        let roots = vm.enter_roots();
        vm.root_temp(target);
        vm.root_temp(value);
        let result = match convert_key(vm, host, place, pc) {
            OpResult::Value(key) => {
                vm.root_temp(key);
                write_at(vm, host, target, key, value, pc)
            }
            other => other,
        };
        vm.exit_roots(roots);
        result
    };
    settle(vm, result, None)
}

fn write_at(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    key: Value,
    value: Value,
    pc: u32,
) -> OpResult {
    if ic::set_elem_by_name(vm, target, key, value) {
        return OpResult::Value(value);
    }
    ic::set_elem_slow(vm, host, target, key, value, pc)
}

/// Computes the index for a number and takes the step, with doubles where integers are too small.
/// Nothing is allocated, so the operands stay safe in their registers.
fn number_key(vm: &mut Vm, (slot, index): (usize, ElemIndex)) -> Option<Value> {
    let key = vm.regs[slot].as_f64()?;
    let sum = key + f64::from(index.offset());
    if index.steps() {
        vm.regs[slot] = Value::from_number(key + f64::from(index.step_by()));
    }
    Some(match (index.shift(), index.to_int()) {
        (0, false) => Value::from_number(sum),
        (shift, _) => Value::from_i32(to_int32(sum) >> shift),
    })
}

/// Computes the index operator by operator, as the source has it. A string key joins with an
/// added constant, and a BigInt key steps but does not mix with one.
fn convert_key(
    vm: &mut Vm,
    host: Host<'_>,
    (slot, index): (usize, ElemIndex),
    pc: u32,
) -> OpResult {
    let key = vm.regs[slot];
    let offset = index.offset();
    if index.steps() {
        let step = Value::from_i32(-index.step_by());
        let old = value_of!(ops::numeric_sub_slow(vm, host, key, Value::from_i32(0), pc));
        vm.root_temp(old);
        let new = value_of!(ops::numeric_sub_slow(vm, host, old, step, pc));
        vm.regs[slot] = new;
        return OpResult::Value(if offset == 0 { old } else { new });
    }
    let moved = if index.subtracts() {
        value_of!(ops::sub_slow(vm, host, key, Value::from_i32(-offset), pc))
    } else if offset != 0 {
        value_of!(ops::add_slow(vm, host, key, Value::from_i32(offset), pc))
    } else {
        key
    };
    vm.root_temp(moved);
    let shift = Value::from_i32(index.shift() as i32);
    match (index.shift(), index.to_int()) {
        (0, false) => OpResult::Value(moved),
        (0, true) => ops::bitwise_slow(vm, host, Opcode::BitOr, moved, shift, pc),
        _ => ops::bitwise_slow(vm, host, Opcode::Shr, moved, shift, pc),
    }
}
