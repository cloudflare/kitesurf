// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Hot per-opcode element, typed-array, arithmetic, compare, and upvalue helpers.
use crate::builtins::number_ops::to_int32;
use crate::host::HostHooks;
use crate::value::{ElementsId, ObjectId, ShapeId, Value};
type Host<'a> = &'a mut dyn HostHooks<Vm>;
type Op = OpResult;
#[inline]
pub(super) fn bool_value(value: bool) -> Value {
    if value { Value::TRUE } else { Value::FALSE }
}
#[inline(always)]
pub(super) fn cell_base(id: ObjectId) -> u32 {
    id.raw() << 1
}
#[derive(Clone, Copy)]
}
    }
    }
    }
    #[inline(always)]
        unsafe { *self.regs.add(index) }
    }
    #[inline(always)]
        unsafe { *self.regs.add(index) = value }
    }
    #[inline(always)]
    }
    #[inline(always)]
        super::ic::RawView {
        }
    }
    #[inline(always)]
    }
}
#[derive(Clone, Copy)]
pub(super) enum CompareVerdict {
    Bool(bool),
    Caught,
    Unhandled,
}
#[inline(always)]
    let id = obj.as_object()?;
    let base = cell_base(id);
    let (word1, word3) = unsafe {
        (
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
    }
    let elements_raw = word1 as u32;
    if elements_raw == 0 || kind == ObjectKind::Host as u64 {
        return None;
    }
    let elements = ElementsId::from_raw(elements_raw)?;
    let kind = vm.heap.elements.get(elements)?;
    let value = if let ElementsKind::PackedF64(data) = kind {
        Value::from_f64(*data.get(index as usize)?)
    } else if let ElementsKind::PackedI32(data) = kind {
        Value::from_i32(*data.get(index as usize)?)
    } else if let ElementsKind::PackedValues(data) = kind {
        *data.get(index as usize)?
    } else {
    };
    if value.is_empty() { None } else { Some(value) }
}
#[inline(always)]
pub(super) fn fast_set_elem(vm: &mut Vm, target: Value, key: Value, value: Value) -> bool {
    let Some(index) = super::ic::element_value_to_index(vm, key) else {
        return false;
    };
pub(super) fn fast_set_elem_index(vm: &mut Vm, target: Value, index: u32, value: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let base = cell_base(id);
    let (word1, word3) = unsafe {
        (
        )
    };
    let kind = (word3 >> 16) & 0xFF;
    if kind == ObjectKind::TypedArray as u64 {
        return typed_set_fast(vm, payload, index, value) == Some(true);
    }
    let elements_raw = word1 as u32;
        return overwrite_array_element(vm, id, word3, elements_raw, index, value) == Some(true)
            || append_array_element(vm, id, index, value) == Some(true);
    if elements_raw == 0
        || kind == ObjectKind::Host as u64
        || word3 & u64::from(FLAG_EXTENSIBLE) == 0
        || vm.heap.header(id).shape != ShapeId::EMPTY
    {
        return false;
    }
    let Some(elements) = ElementsId::from_raw(elements_raw) else {
        return false;
    };
    set_lone_element(vm, id, elements, index, value) == Some(true)
}
#[inline(always)]
        return None;
    }
    if index >= view.length {
        return Some(Value::UNDEFINED);
    }
}
#[inline(always)]
    let view = *vm.heap.typed_arrays.get_raw(payload)?;
        return None;
    }
        return Some(false);
    }
    if index >= view.length {
        return Some(true);
    }
    }
}
#[inline(always)]
pub(super) fn fast_add(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        return Some(match x.checked_add(y) {
            Some(sum) => Value::from_i32(sum),
            None => Value::from_f64((i64::from(x) + i64::from(y)) as f64),
        });
    }
    }
    None
}
#[inline(always)]
pub(super) fn fast_sub(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        return Some(match x.checked_sub(y) {
            Some(diff) => Value::from_i32(diff),
            None => Value::from_f64((i64::from(x) - i64::from(y)) as f64),
        });
    }
    }
    None
}
#[inline(always)]
pub(super) fn fast_mul(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        return Some(mul_i32(left.as_i32_unchecked(), right.as_i32_unchecked()));
    }
    }
    None
}
fn mul_i32(left: i32, right: i32) -> Value {
    let product = i64::from(left) * i64::from(right);
    if product == 0 {
        return match (left < 0) != (right < 0) {
            true => Value::from_f64(-0.0),
            false => Value::from_i32(0),
        };
    }
    if i32::try_from(product).is_ok() {
        Value::from_i32(product as i32)
    } else {
        Value::from_f64(product as f64)
    }
}
#[inline(always)]
fn number_to_i32(value: Value) -> i32 {
    if value.is_i32() {
        return value.as_i32_unchecked();
    }
    to_int32(value.as_f64_unchecked())
}
#[inline(always)]
pub(super) fn fast_bit_op(op: Opcode, left: Value, right: Value) -> Option<Value> {
    let (x, y) = if Value::both_i32(left, right) {
        (left.as_i32_unchecked(), right.as_i32_unchecked())
    } else if left.is_number() && right.is_number() {
        (number_to_i32(left), number_to_i32(right))
    } else {
        return None;
    };
    let value = match op {
        Opcode::BitAnd => x & y,
        Opcode::BitOr => x | y,
        Opcode::BitXor => x ^ y,
        Opcode::Shl => x.wrapping_shl(y as u32 & 31),
        Opcode::Shr => x.wrapping_shr(y as u32 & 31),
        Opcode::Ushr => return Some(Value::from_u32((x as u32) >> (y as u32 & 31))),
        _ => return None,
    };
    Some(Value::from_i32(value))
}
#[inline(always)]
pub(super) fn fast_bit_imm(op: Opcode, left: Value, imm: i32) -> Option<Value> {
    let x = if left.is_i32() {
        left.as_i32_unchecked()
    } else {
        return None;
    };
    let shift = imm as u32 & 31;
    let value = match op {
        Opcode::BitAnd => x & imm,
        Opcode::BitOr => x | imm,
        Opcode::BitXor => x ^ imm,
        Opcode::Shl => x.wrapping_shl(shift),
        Opcode::Shr => x.wrapping_shr(shift),
        Opcode::Ushr => return Some(Value::from_u32((x as u32) >> shift)),
        _ => return None,
    };
    Some(Value::from_i32(value))
}
#[inline(always)]
pub(super) fn fast_mul_imm(left: Value, imm: i32) -> Option<Value> {
    if left.is_i32() {
        return Some(mul_i32(left.as_i32_unchecked(), imm));
    }
    }
    None
}
#[inline(always)]
pub(super) fn fast_binary_const(op: BinaryConstOp, left: Value, right: Value) -> Option<Value> {
    match op {
        BinaryConstOp::Add => fast_add(left, right),
        BinaryConstOp::Mul => fast_mul(left, right),
        BinaryConstOp::Mod => fast_mod_value(left, right),
        BinaryConstOp::BitAnd => fast_bit_op(Opcode::BitAnd, left, right),
        BinaryConstOp::BitOr => fast_bit_op(Opcode::BitOr, left, right),
        BinaryConstOp::BitXor => fast_bit_op(Opcode::BitXor, left, right),
        BinaryConstOp::Shl => fast_bit_op(Opcode::Shl, left, right),
        BinaryConstOp::Shr => fast_bit_op(Opcode::Shr, left, right),
        BinaryConstOp::Ushr => fast_bit_op(Opcode::Ushr, left, right),
        BinaryConstOp::StrictEq => strict_eq_fast(left, right).map(bool_value),
        BinaryConstOp::Lt => compare_fast(Opcode::Lt, left, right).map(bool_value),
        BinaryConstOp::Le => compare_fast(Opcode::Le, left, right).map(bool_value),
    }
}
#[inline(never)]
#[cold]
pub(super) fn binary_const_slow(
    vm: &mut Vm,
    host: Host<'_>,
    op: BinaryConstOp,
    left: Value,
    right: Value,
    pc: u32,
) -> Op {
    match op {
        BinaryConstOp::Add => ops::add_slow(vm, host, left, right, pc),
        BinaryConstOp::Sub => ops::sub_slow(vm, host, left, right, pc),
        BinaryConstOp::Mul => ops::mul_slow(vm, host, left, right, pc),
        BinaryConstOp::Div => ops::div_slow(vm, host, left, right, pc),
        BinaryConstOp::Mod => ops::mod_slow(vm, host, left, right, pc),
        BinaryConstOp::BitAnd => ops::bitwise_slow(vm, host, Opcode::BitAnd, left, right, pc),
        BinaryConstOp::BitOr => ops::bitwise_slow(vm, host, Opcode::BitOr, left, right, pc),
        BinaryConstOp::BitXor => ops::bitwise_slow(vm, host, Opcode::BitXor, left, right, pc),
        BinaryConstOp::Shl => ops::bitwise_slow(vm, host, Opcode::Shl, left, right, pc),
        BinaryConstOp::Shr => ops::bitwise_slow(vm, host, Opcode::Shr, left, right, pc),
        BinaryConstOp::Ushr => ops::bitwise_slow(vm, host, Opcode::Ushr, left, right, pc),
        BinaryConstOp::StrictEq => match ops::strict_eq_checked(vm, left, right) {
            Ok(equal) => OpResult::Value(bool_value(equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
        BinaryConstOp::Lt => ops::lt_slow(vm, host, left, right, pc),
        BinaryConstOp::Le => ops::le_slow(vm, host, left, right, pc),
        BinaryConstOp::StrictNotEq => match ops::strict_eq_checked(vm, left, right) {
            Ok(equal) => OpResult::Value(bool_value(!equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
    }
}
#[inline(always)]
pub(super) fn strict_eq_fast(left: Value, right: Value) -> Option<bool> {
    if Value::both_i32(left, right) {
        return Some(left.as_i32_unchecked() == right.as_i32_unchecked());
    }
    if left.to_bits() == right.to_bits() {
        if left.is_f64() && left.as_f64_unchecked().is_nan() {
            return Some(false);
        }
        return Some(true);
    }
        return Some(a == b);
    }
    None
}
#[inline(always)]
pub(super) fn ext_ordered_opcode(op_byte: u8) -> Opcode {
    match op_byte {
        x if x == ExtOp::Gt as u8 => Opcode::Lt,
        _ => Opcode::Le,
    }
}
#[inline(always)]
}
        return None;
    }
    }
}
        return false;
    }
}
#[inline(always)]
pub(super) fn compare_fast(op: Opcode, left: Value, right: Value) -> Option<bool> {
    if Value::both_i32(left, right) {
        let x = left.as_i32_unchecked();
        let y = right.as_i32_unchecked();
        return Some(if op == Opcode::Lt { x < y } else { x <= y });
    }
    }
    None
}
#[cold]
    vm: &mut Vm,
    host: Host<'_>,
    op: Opcode,
    left: Value,
    right: Value,
    pc: u32,
) -> Op {
    }
}
#[inline(always)]
pub(super) fn fast_mod_value(left: Value, right: Value) -> Option<Value> {
    if Value::both_i32(left, right) {
        let divisor = right.as_i32_unchecked();
        if divisor == 0 {
            return Some(Value::from_f64(f64::NAN));
        }
        let dividend = left.as_i32_unchecked();
        let rem = if divisor > 0 && divisor & (divisor - 1) == 0 {
            let mask = divisor - 1;
            if dividend < 0 {
                -((dividend.wrapping_neg() as u32 & mask as u32) as i32)
            } else {
                dividend & mask
            }
        } else {
            dividend.wrapping_rem(divisor)
        };
        if rem == 0 && dividend < 0 {
            return Some(Value::from_f64(-0.0));
        }
        return Some(Value::from_i32(rem));
    }
    }
    None
}
pub(super) enum BackwardOutcome {
    Continue,
    Caught,
    Yield,
    Return,
}
#[cold]
#[inline(never)]
pub(super) fn backward_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    instr_pc: u32,
    target: u32,
) -> BackwardOutcome {
        let _ = super::exception::unwind_terminated(vm);
        return BackwardOutcome::Return;
    }
    if vm.fuel != u64::MAX {
        vm.fuel = vm.fuel.saturating_sub(1);
        if vm.fuel == 0 {
            let _ = super::exception::fuel_exhausted(vm, instr_pc);
            return BackwardOutcome::Return;
        }
    }
        // Always re-enter through `Resume::top` after `collect_due`, because `before_gc` can
        // grow `vm.regs` in place and `drop_unused_registers` borrows `vm.regs` mutably.
    }
    BackwardOutcome::Continue
}
