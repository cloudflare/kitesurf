// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The slow helpers of the interpreter loop, with their results in a machine register. Through
//! memory, each place that calls one can take a slot in the frame that every nested run repeats.

use crate::compiler::bytecode::{BinaryConstOp, Opcode};
use crate::host::HostHooks;
use crate::value::{TAG_SPECIAL, Value};

use super::{CallOutcome, OpResult, Vm, arguments, cold_ops, dispatch_cold, ic, ops};

/// An `OpResult` in eight bytes. No value has either of the two numbers below, because the bits
/// under this tag only tell `undefined`, `null`, booleans and `EMPTY` apart.
#[derive(Clone, Copy)]
pub(super) struct Packed(u64);

const CAUGHT: u64 = TAG_SPECIAL | 0x7FFF_0000_0000;
const UNHANDLED: u64 = CAUGHT | 1;

impl From<OpResult> for Packed {
    #[inline(always)]
    fn from(result: OpResult) -> Self {
        Self(match result {
            OpResult::Value(value) => value.to_bits(),
            OpResult::Caught => CAUGHT,
            OpResult::Unhandled => UNHANDLED,
        })
    }
}

impl Packed {
    #[inline(always)]
    pub(super) fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    #[inline(always)]
    pub(super) fn to_bits(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub(super) fn from_call(outcome: CallOutcome) -> Self {
        Self(match outcome {
            CallOutcome::Value(value) => value.to_bits(),
            CallOutcome::Pushed | CallOutcome::Caught => CAUGHT,
            CallOutcome::Unhandled => UNHANDLED,
        })
    }

    #[inline(always)]
    pub(super) fn is_value(self) -> bool {
        (self.0 | 1) != UNHANDLED
    }

    #[inline(always)]
    pub(super) fn is_caught(self) -> bool {
        self.0 == CAUGHT
    }

    /// The value, which is only one if `is_value` says so. The loop has to ask first, as it must
    /// not build anything here that could end up in memory again.
    #[inline(always)]
    pub(super) fn value(self) -> Value {
        Value::from_bits(self.0)
    }
}

/// Wraps each helper in a function that is never inlined. So the slot for its result is in the
/// frame of that function, and is gone when the loop goes on.
macro_rules! packed {
    ($($helper:ident($($argument:ident: $kind:ty),*) in $module:ident;)*) => {$(
        #[inline(never)]
        pub(super) fn $helper(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            $($argument: $kind),*
        ) -> Packed {
            $module::$helper(vm, host, $($argument),*).into()
        }
    )*};
}

packed! {
    add_slow(left: Value, right: Value, pc: u32) in ops;
    sub_slow(left: Value, right: Value, pc: u32) in ops;
    mul_slow(left: Value, right: Value, pc: u32) in ops;
    div_slow(left: Value, right: Value, pc: u32) in ops;
    mod_slow(left: Value, right: Value, pc: u32) in ops;
    neg_slow(value: Value, pc: u32) in ops;
    add_imm_slow(op: Opcode, source: Value, imm: i32, pc: u32) in ops;
    bitwise_slow(op: Opcode, left: Value, right: Value, pc: u32) in ops;
    binary_const_slow(op: BinaryConstOp, left: Value, right: Value, pc: u32) in dispatch_cold;
    read_prop_ic(word: u32, object: Value, pc: u32) in ic;
    set_prop_ic(word: u32, target: Value, value: Value, pc: u32) in ic;
    get_elem_slow(object: Value, key: Value, key_slot: Option<usize>, pc: u32) in ic;
    set_elem_slow(target: Value, key: Value, value: Value, pc: u32) in ic;
    read_global(word: u32, pc: u32) in cold_ops;
    write_global(reg: u8, name: u16, pc: u32) in cold_ops;
    keep(kept: u8, pc: u32) in arguments;
}

/// Fast-paths short flat ASCII string `<` and `<=` without rooting or operand conversion.
/// Delegates longer strings and all non-string pairs to `dispatch_cold::cold_compare`.
#[inline(never)]
pub(super) fn cold_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: Opcode,
    left: Value,
    right: Value,
    pc: u32,
) -> Packed {
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string())
        && let Some(order) = vm.heap.strings.compare_inline(a, b)
    {
        let result = if op == Opcode::Lt {
            order.is_lt()
        } else {
            order.is_le()
        };
        return Packed::from_bits(if result {
            Value::TRUE.to_bits()
        } else {
            Value::FALSE.to_bits()
        });
    }
    dispatch_cold::cold_compare(vm, host, op, left, right, pc).into()
}

#[inline(never)]
pub(super) fn read_upval_slow(vm: &mut Vm, index: usize, pc: u32) -> Packed {
    dispatch_cold::read_upval_slow(vm, index, pc).into()
}

#[inline(never)]
pub(super) fn write_upval_slow(vm: &mut Vm, index: usize, value: Value, pc: u32) -> Packed {
    dispatch_cold::write_upval_slow(vm, index, value, pc).into()
}
