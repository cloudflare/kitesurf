// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The slow helpers of the interpreter loop, with their results in a machine register. Through
//! memory, each place that calls one can take a slot in the frame that every nested run repeats.

use crate::compiler::bytecode::{BinaryConstOp, Opcode};
use crate::host::HostHooks;
use crate::value::{StringId, TAG_SPECIAL, Value};

use super::{CallOutcome, OpResult, Vm, arguments, call, dispatch_cold, ext, ic, ops};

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
        #[cold]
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
    mul_slow(left: Value, right: Value, pc: u32) in ops;
    div_slow(left: Value, right: Value, pc: u32) in ops;
    mod_slow(left: Value, right: Value, pc: u32) in ops;
    neg_slow(value: Value, pc: u32) in ops;
    add_imm_slow(op: Opcode, source: Value, imm: i32, pc: u32) in ops;
    bitwise_slow(op: Opcode, left: Value, right: Value, pc: u32) in ops;
    get_elem_slow(object: Value, key: Value, key_slot: Option<usize>, pc: u32) in ic;
    set_elem_slow(target: Value, key: Value, value: Value, pc: u32) in ic;
    read_global(word: u32, pc: u32) in ext;
    write_global(reg: u8, name: u16, pc: u32) in ext;
    keep(kept: u8, pc: u32) in arguments;
}

/// Runs cached native getters out of line so `read_prop_ic` keeps its small frame on misses.
/// Returning `Packed` avoids allocating a shadow-stack return slot in `read_prop_ic`.
#[inline(never)]
fn native_getter_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u32,
    object: Value,
    pc: u32,
) -> Packed {
    call::call_native_getter_fast(vm, host, index, object, pc).into()
}

/// Runs cached native setters out of line so `set_prop_ic` keeps its small frame on misses.
/// Returning `Packed` avoids allocating a shadow-stack return slot in `set_prop_ic`.
#[inline(never)]
fn native_setter_fast(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    index: u32,
    target: Value,
    value: Value,
    pc: u32,
) -> Packed {
    call::call_native_setter_fast(vm, host, index, target, value, pc).into()
}

#[inline(never)]
pub(super) fn read_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    object: Value,
    pc: u32,
    native_bits: u32,
) -> Packed {
    if let Some(index) = native_bits.checked_sub(1) {
        return native_getter_fast(vm, host, index, object, pc);
    }
    ic::read_prop_ic(vm, host, word, object, pc).into()
}

#[inline(never)]
pub(super) fn set_prop_ic(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    word: u32,
    target: Value,
    value: Value,
    pc: u32,
    native_bits: u32,
) -> Packed {
    if let Some(index) = native_bits.checked_sub(1) {
        return native_setter_fast(vm, host, index, target, value, pc);
    }
    ic::set_prop_ic(vm, host, word, target, value, pc).into()
}

#[inline(never)]
pub(super) fn sub_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    left: Value,
    right: Value,
    pc: u32,
) -> Packed {
    if let Some((a, b)) = ops::number_or_date_pair(vm, left, right) {
        return Packed::from_bits(Value::from_number(a - b).to_bits());
    }
    ops::sub_slow(vm, host, left, right, pc).into()
}

#[inline(always)]
fn prim_to_f64(value: Value) -> Option<f64> {
    if value.is_i32() {
        return Some(f64::from(value.as_i32_unchecked()));
    }
    if value.is_f64() {
        return Some(value.as_f64_unchecked());
    }
    if value.is_undefined() {
        return Some(f64::NAN);
    }
    if value.is_null() {
        return Some(0.0);
    }
    if value.is_bool() {
        return Some(if value.to_bits() == Value::TRUE.to_bits() {
            1.0
        } else {
            0.0
        });
    }
    None
}

#[inline(always)]
fn add_non_string_prims(left: Value, right: Value) -> Option<Packed> {
    let a = prim_to_f64(left)?;
    let b = prim_to_f64(right)?;
    Some(Packed::from_bits(Value::from_number(a + b).to_bits()))
}

#[inline(never)]
fn concat_strings_packed(vm: &mut Vm, a: StringId, b: StringId, pc: u32) -> Packed {
    if let Some(id) = vm.heap.strings.concat_short_ascii(a, b) {
        return Packed::from_bits(Value::from_string(id).to_bits());
    }
    match vm.heap.strings.concat(a, b) {
        Ok(id) => Packed::from_bits(Value::from_string(id).to_bits()),
        Err(error) => super::exception::raise_error(vm, pc, error).into(),
    }
}

#[inline(never)]
pub(super) fn add_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    left: Value,
    right: Value,
    pc: u32,
) -> Packed {
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        return concat_strings_packed(vm, a, b, pc);
    }
    if let Some(packed) = add_non_string_prims(left, right) {
        return packed;
    }
    ops::add_slow(vm, host, left, right, pc).into()
}

/// Handles constant `+` for strings and non-string primitives before entering `dispatch_cold`.
/// Leaves mixed operands, objects, symbols, BigInts, and other ops to `binary_const_slow`.
#[inline(never)]
pub(super) fn binary_const_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: BinaryConstOp,
    left: Value,
    right: Value,
    pc: u32,
) -> Packed {
    if op == BinaryConstOp::Add {
        if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
            return concat_strings_packed(vm, a, b, pc);
        }
        if let Some(packed) = add_non_string_prims(left, right) {
            return packed;
        }
    }
    dispatch_cold::binary_const_slow(vm, host, op, left, right, pc).into()
}

#[inline(never)]
pub(super) fn cold_compare(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    op: Opcode,
    left: Value,
    right: Value,
    pc: u32,
) -> Packed {
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        let ord = if a == b {
            core::cmp::Ordering::Equal
        } else {
            if vm.fuel != u64::MAX && a.is_gc_managed() && b.is_gc_managed() {
                let work = ops::string_compare_work(vm.heap.strings.len(a), vm.heap.strings.len(b));
                if work > 0
                    && let Err(error) = vm.charge_work(work)
                {
                    return super::exception::raise_error(vm, pc, error).into();
                }
            }
            vm.heap.strings.compare(a, b)
        };
        let result = if op == Opcode::Lt {
            ord.is_lt()
        } else {
            ord.is_le()
        };
        return Packed::from_bits(super::dispatch::bool_value(result).to_bits());
    }
    if let Some((a, b)) = ops::number_or_date_pair(vm, left, right) {
        let result = if op == Opcode::Lt { a < b } else { a <= b };
        return Packed::from_bits(super::dispatch::bool_value(result).to_bits());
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

#[cfg(test)]
mod tests {
    use alloc::{format, vec};

    use crate::eval_fresh;
    use crate::string::StringArena;
    use crate::value::StringId;

    #[test]
    fn non_string_primitive_addition_matches_v8() {
        let source = r#"
            function three(a, b, c) { return a + b + c; }
            function addConst(x) {
                return [x + undefined, undefined + x, x + null, x + true].join(",");
            }
            let bigErr = "", symErr = "", calls = 0;
            try { 1n + undefined; } catch (e) { bigErr = e.name; }
            try { Symbol("s") + 1; } catch (e) { symErr = e.name; }
            const objRes = { valueOf() { calls++; return 7; } } + undefined;
            const out = [
                three(10, 2), three(10, 2, 3),
                undefined + 1, undefined + undefined, undefined + null, undefined + true,
                5 + null, null + 5, Object.is(-0 + null, 0),
                5 + true, 5 + false, 2147483647 + true,
                null + null, true + true, 1.5 + true, 1.5 + null,
                addConst(4),
                undefined + "a", null + "a", true + "a",
                bigErr, symErr, String(objRes) + ":" + calls,
            ];
            out.join("|")
        "#;
        assert_eq!(
            eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")),
            "NaN|15|NaN|NaN|NaN|NaN|5|5|true|6|5|2147483648|0|2|2.5|1.5|NaN,NaN,4,5|\
             undefineda|nulla|truea|TypeError|TypeError|NaN:1"
        );
    }

    #[test]
    fn short_ascii_concat_matches_v8_across_lengths_and_kinds() {
        let source = r#"
            function addDyn(a, b) { return a + b; }
            function addConst(a) { return a + "-suffix"; }
            const out = [
                addDyn("", "abc"), addDyn("abc", ""), addDyn("", ""),
                addDyn("a", "b"), addDyn("a", "bc"), addDyn("ab", "c"),
                addDyn("ab", "cd"), addDyn("abc", "defg"),
                addDyn("abcd", "efgh"), addDyn("abcdefgh", "ijkl"),
                addDyn("abcdefghij", "kl"), addDyn("ab", "0123456789"),
                addDyn("alpha", "-suffix"), addDyn("epsilon", "-suffix"),
                addDyn("abcdefghijkl", "mnopqrstuvwx"),
                addConst("eta"), addConst("alpha"), addConst("epsilon"),
                addDyn("a\0", "b\0").length, addDyn("a\0", "b\0").charCodeAt(1),
                addDyn("a\0", "b\0").charCodeAt(2),
                addDyn("café", "!"), addDyn("αβ", "γδ"), addDyn("😀", "😁"),
            ];
            out.join("|")
        "#;
        assert_eq!(
            eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}")),
            "abc|abc||ab|abc|abc|abcd|abcdefg|abcdefgh|abcdefghijkl|abcdefghijkl|\
             ab0123456789|alpha-suffix|epsilon-suffix|abcdefghijklmnopqrstuvwx|\
             eta-suffix|alpha-suffix|epsilon-suffix|4|0|98|café!|αβγδ|😀😁"
        );
    }

    #[test]
    fn concat_short_ascii_direct_boundaries() {
        let mut arena = StringArena::new();
        let src_a = "abcdefghijkl";
        let src_b = "0123456789xy";
        for la in 2..=12 {
            let a = arena.intern_latin1(&src_a.as_bytes()[..la]);
            for lb in 2..=12 {
                let b = arena.intern_latin1(&src_b.as_bytes()[..lb]);
                let id = arena.concat_short_ascii(a, b).expect("short concat");
                let expected = format!("{}{}", &src_a[..la], &src_b[..lb]);
                assert_eq!(arena.to_rust_string_lossy(id), expected, "{la}+{lb}");
            }
        }
        let ab = arena.intern_latin1(b"ab");
        assert_eq!(arena.concat_short_ascii(StringId::EMPTY, ab), Some(ab));
        assert_eq!(arena.concat_short_ascii(ab, StringId::EMPTY), Some(ab));
        let nul_a = arena.intern_latin1(b"a\0");
        let nul_b = arena.intern_latin1(b"b\0");
        let nul_id = arena.concat_short_ascii(nul_a, nul_b).expect("nul concat");
        assert_eq!(arena.code_units(nul_id), vec![97, 0, 98, 0]);
        let one = arena.intern_latin1(b"x");
        let long = arena.intern_latin1(b"0123456789abc");
        let wide = arena.intern_utf16(&[0x03B1, 0x03B2]);
        assert_eq!(arena.concat_short_ascii(one, ab), None);
        assert_eq!(arena.concat_short_ascii(long, ab), None);
        assert_eq!(arena.concat_short_ascii(wide, ab), None);
    }
}
