// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Comparisons that only decide where to continue. Most conditions test a value against a
//! constant, so loading it, comparing and jumping would be three instructions for one test.

use core::cmp::Ordering;

use super::dispatch_cold::{CompareVerdict, Pin, compare_fast, strict_eq_fast};
use super::ic::{RawView, is_own, view_own};
use super::{OpResult, Vm, exception, ops};
use crate::builtins::number_ops::to_int32;
use crate::compiler::bytecode::{
    CompareTest, Opcode, PRIM_NULLISH, PRIM_STRICT_NULLISH, PRIM_TYPE, PrimKind, decode_a,
    decode_b, decode_c, number,
};
use crate::compiler::case_table::find_case;
use crate::error::JsError;
use crate::host::HostHooks;
use crate::value::{StringId, Value};

/// Reads the second word of the instruction at `ipc`. Only instructions that have two may ask
/// for it, as the last instruction of a function has nothing after it.
#[inline(always)]
pub(super) fn second_word(ipc: *const u32) -> u32 {
    word_after(ipc, 1)
}

/// Reads a word that belongs to the running instruction: its second one, or one of the jumps
/// behind a `Switch`.
#[inline(always)]
pub(super) fn word_after(ipc: *const u32, offset: u32) -> u32 {
    // SAFETY: verify_chunk bounds both words of every instruction that has two and the jumps
    // of every `Switch`, and the active frame pins the code of its chunk.
    unsafe { *ipc.add(offset as usize) }
}

/// Runs one following own-property `GetPropIc` hit inline so pairs like `a.b.c` or `a.x; b.x`
/// skip a dispatch without adding an inner loop stack check or a new opcode.
#[inline(always)]
pub(super) fn follow_get_prop(vm: &Vm, pin: Pin, view: RawView, pc: *const u32) -> *const u32 {
    let next = word_after(pc, 0);
    if next as u8 != number::GetPropIc {
        return pc;
    }
    let cache = pin.ic_at(decode_c(next));
    let slot_aux = cache.slot_aux;
    if !is_own(slot_aux as u32) {
        return pc;
    }
    let obj = pin.reg(usize::from(decode_b(next)));
    let value = view_own(vm, view.cells, cache.shape, slot_aux, obj);
    if value.is_empty() {
        return pc;
    }
    pin.set_reg(usize::from(decode_a(next)), value);
    pc.wrapping_add(1)
}

/// Whether `value` is the constant of a `CmpPrimJmp`, which has only one bit pattern, or has the
/// type that the instruction names.
#[inline(always)]
pub(super) fn is_prim(vm: &Vm, value: Value, prim: u16) -> bool {
    match prim {
        PRIM_NULLISH => value.is_loosely_nullish(),
        PRIM_STRICT_NULLISH => value.is_nullish(),
        0 => value.is_undefined(),
        1 => value.is_null(),
        2 => value.to_bits() == Value::FALSE.to_bits(),
        3 => value.to_bits() == Value::TRUE.to_bits(),
        _ => ops::has_type(vm, value, prim.wrapping_sub(PRIM_TYPE)),
    }
}

/// Outcome of a pure comparison that only fails when string fuel runs out. Keeping it a
/// single byte avoids a `JsError` shadow-stack return in `run_u32`.
#[repr(u8)]
#[derive(Clone, Copy)]
pub(super) enum PureEq {
    False = 0,
    True = 1,
    OutOfFuel = 2,
}

/// Raises the loop-limit error for pure comparisons that exhausted string fuel. Kept cold and
/// out of line so `run_u32` carries no `JsError` construction or drop paths.
#[cold]
#[inline(never)]
pub(super) fn raise_fuel_error(vm: &mut Vm, pc: u32) -> bool {
    matches!(
        exception::raise_error(vm, pc, exception::fuel_error()),
        OpResult::Caught
    )
}

/// Strict equality fallback when `strict_eq_fast` returns `None`. Static strings skip arena
/// length lookups and unlimited fuel skips work accounting.
#[inline(never)]
pub(super) fn strict_eq_slow(vm: &mut Vm, left: Value, right: Value) -> PureEq {
    if Value::both_bigint(left, right) {
        return if super::bigint_fast::eq_bigints(&vm.heap, left, right) {
            PureEq::True
        } else {
            PureEq::False
        };
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string()) {
        if a == b {
            return PureEq::True;
        }
        if !a.is_gc_managed() && !b.is_gc_managed() {
            return PureEq::False;
        }
        if vm.fuel != u64::MAX && a.is_gc_managed() && b.is_gc_managed() {
            let work = ops::string_compare_work(vm.heap.strings.len(a), vm.heap.strings.len(b));
            if work > 0 && vm.charge_work(work).is_err() {
                return PureEq::OutOfFuel;
            }
        }
        return if vm.heap.strings.same_text(a, b) {
            PureEq::True
        } else {
            PureEq::False
        };
    }
    if ops::strict_eq_value(vm, left, right) {
        PureEq::True
    } else {
        PureEq::False
    }
}

/// Compares two values without running page code or charging string fuel; returns `None` so
/// the caller delegates to `compare_slow` when either is needed.
#[inline(always)]
pub(super) fn compare_values(
    vm: &Vm,
    test: CompareTest,
    left: Value,
    right: Value,
) -> Option<bool> {
    match test {
        CompareTest::StrictEq => strict_eq_fast(left, right),
        CompareTest::LooseEq => super::fast_ops::loose_eq_fast(vm, left, right),
        CompareTest::Lt => compare_fast(Opcode::Lt, left, right),
        CompareTest::Le => compare_fast(Opcode::Le, left, right),
        CompareTest::Gt => compare_fast(Opcode::Lt, right, left),
        CompareTest::Ge => compare_fast(Opcode::Le, right, left),
        CompareTest::Below
        | CompareTest::BelowOrEqual
        | CompareTest::Above
        | CompareTest::AboveOrEqual => compare_unsigned(test, left, right),
        CompareTest::SameType => Value::both_number(left, right).then_some(true),
    }
}

/// As four more cases in `compare_values`, these doubled the size of the `CmpJmp` arm. All
/// arguments and the result of this call fit in machine registers.
#[inline(never)]
fn compare_unsigned(test: CompareTest, left: Value, right: Value) -> Option<bool> {
    let (left, right) = if Value::both_i32(left, right) {
        (left.as_i32_unchecked(), right.as_i32_unchecked())
    } else {
        (to_int32(left.as_f64()?), to_int32(right.as_f64()?))
    };
    let (left, right) = (left as u32, right as u32);
    Some(match test {
        CompareTest::Below => left < right,
        CompareTest::BelowOrEqual => left <= right,
        CompareTest::Above => left > right,
        CompareTest::AboveOrEqual => left >= right,
        _ => return None,
    })
}

/// Converts both operands with `>>> 0`, the left one first, and compares the results.
/// Only operands that are not numbers get here.
fn unsigned_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    test: CompareTest,
    operands: [Value; 2],
    pc: u32,
) -> OpResult {
    let mut numbers = operands;
    for number in &mut numbers {
        match ops::bitwise_slow(vm, host, Opcode::Ushr, *number, Value::from_i32(0), pc) {
            OpResult::Value(value) => *number = value,
            other => return other,
        }
    }
    let result = compare_unsigned(test, numbers[0], numbers[1]) == Some(true);
    OpResult::Value(super::dispatch::bool_value(result))
}

/// Compares a string or a double with a constant that has other bits. Both can still be equal:
/// texts that a script puts together are new strings, and a double can hold an integer.
#[inline(never)]
pub(super) fn equals_constant(vm: &mut Vm, value: Value, constant: Value) -> PureEq {
    if let (Some(left), Some(right)) = (value.as_string(), constant.as_string()) {
        if left == right {
            return PureEq::True;
        }
        if !left.is_gc_managed() && !right.is_gc_managed() {
            return PureEq::False;
        }
        if vm.fuel != u64::MAX && left.is_gc_managed() && right.is_gc_managed() {
            let work =
                ops::string_compare_work(vm.heap.strings.len(left), vm.heap.strings.len(right));
            if work > 0 && vm.charge_work(work).is_err() {
                return PureEq::OutOfFuel;
            }
        }
        return if vm.heap.strings.same_text(left, right) {
            PureEq::True
        } else {
            PureEq::False
        };
    }
    if constant.is_number() && value.as_f64() == constant.as_f64() {
        PureEq::True
    } else {
        PureEq::False
    }
}

struct FuelCharge {
    fuel: u64,
    remainder: u64,
}

impl FuelCharge {
    fn charge(&mut self, units: u64) -> Result<(), JsError> {
        if self.fuel == u64::MAX {
            return Ok(());
        }
        let total = self.remainder.saturating_add(units);
        self.remainder = total % super::NATIVE_WORK_PER_STEP;
        self.fuel = self
            .fuel
            .saturating_sub(total / super::NATIVE_WORK_PER_STEP);
        if self.fuel == 0 {
            return Err(exception::fuel_error());
        }
        Ok(())
    }
}

/// Finds the jump of a `Switch` for a value that is not at the first place to look. The jump
/// after those of all slots is for a value without a case.
#[inline(never)]
pub(super) fn find_clause(vm: &mut Vm, first: u32, mask: u32, value: Value) -> u32 {
    // The interpreter keeps the running code resident, so this read does not fail in practice.
    if let Some(frame) = vm.top_frame().copied()
        && vm.load_chunk(frame.chunk()).is_err()
    {
        return u32::MAX;
    }
    let consts = vm
        .top_frame()
        .and_then(|frame| vm.chunks.get(frame.chunk())?.as_resident())
        .map_or(&[] as &[Value], |body| &body.consts);
    let slots = consts
        .get(first as usize..=(first + mask) as usize)
        .unwrap_or(&[]);
    let mut charge = FuelCharge {
        fuel: vm.fuel,
        remainder: vm.work_remainder,
    };
    let outcome = find_case(&mut vm.heap.strings, slots, value, &mut |units: u64| {
        charge.charge(units)
    });
    vm.fuel = charge.fuel;
    vm.work_remainder = charge.remainder;
    match outcome {
        Ok(found) => found.map_or(mask + 1, |slot| slot as u32),
        Err(_) => u32::MAX,
    }
}

/// Must stay inlined into `run_u32` even with `run_u32_slow` present as a second caller.
/// An uninlined call on this unconditional switch arm makes TurboFan spill `pc` and memory.
#[inline(always)]
pub(super) fn load_prims(vm: &mut Vm, word: u32) {
    let first = vm.top_reg_base() + usize::from(decode_a(word));
    let value = match decode_c(word) {
        prim if prim == PrimKind::Empty as u8 => Value::EMPTY,
        _ => Value::UNDEFINED,
    };
    let end = first + usize::from(decode_b(word));
    if let Some(regs) = vm.regs.get_mut(first..end) {
        regs.fill(value);
    }
}

/// Orders two strings, fast-pathing equal, static, and short flat ASCII pairs without fuel.
/// Longer or non-ASCII strings charge comparison work before full UTF-16 ordering.
#[inline(always)]
pub(crate) fn compare_strings_checked(
    vm: &mut Vm,
    left: StringId,
    right: StringId,
) -> Result<Ordering, JsError> {
    if let Some(order) = vm.heap.strings.compare_inline(left, right) {
        return Ok(order);
    }
    compare_strings_slow(vm, left, right)
}

#[cold]
#[inline(never)]
fn compare_strings_slow(vm: &mut Vm, left: StringId, right: StringId) -> Result<Ordering, JsError> {
    if vm.fuel != u64::MAX && left.is_gc_managed() && right.is_gc_managed() {
        let work = ops::string_compare_work(vm.heap.strings.len(left), vm.heap.strings.len(right));
        if work > 0 {
            vm.charge_work(work)?;
        }
    }
    Ok(vm.heap.strings.compare(left, right))
}

#[cold]
#[inline(never)]
pub(super) fn compare_slow(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    test: CompareTest,
    left: Value,
    right: Value,
    pc: u32,
) -> CompareVerdict {
    if let Some(equal) = super::bigint_fast::compare_jump(&vm.heap, test, left, right) {
        return CompareVerdict::Bool(equal);
    }
    if let (Some(a), Some(b)) = (left.as_string(), right.as_string())
        && matches!(
            test,
            CompareTest::Lt | CompareTest::Le | CompareTest::Gt | CompareTest::Ge
        )
        && let Some(order) = vm.heap.strings.compare_inline(a, b)
    {
        return CompareVerdict::Bool(match test {
            CompareTest::Lt => order.is_lt(),
            CompareTest::Le => order.is_le(),
            CompareTest::Gt => order.is_gt(),
            _ => order.is_ge(),
        });
    }
    let result = match test {
        CompareTest::StrictEq => match ops::strict_eq_checked(vm, left, right) {
            Ok(equal) => OpResult::Value(super::dispatch::bool_value(equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
        CompareTest::LooseEq => match ops::loose_eq(vm, host, left, right) {
            Ok(equal) => OpResult::Value(super::dispatch::bool_value(equal)),
            Err(error) => exception::raise_error(vm, pc, error),
        },
        CompareTest::Lt => ops::lt_slow(vm, host, left, right, pc),
        CompareTest::Le => ops::le_slow(vm, host, left, right, pc),
        CompareTest::Gt => ops::gt_slow(vm, host, left, right, pc),
        CompareTest::Ge => ops::ge_slow(vm, host, left, right, pc),
        CompareTest::Below
        | CompareTest::BelowOrEqual
        | CompareTest::Above
        | CompareTest::AboveOrEqual => {
            let roots = vm.enter_roots();
            vm.root_temp(right);
            let result = unsigned_slow(vm, host, test, [left, right], pc);
            vm.exit_roots(roots);
            result
        }
        CompareTest::SameType => {
            return CompareVerdict::Bool(
                ops::type_of_value(vm, left) == ops::type_of_value(vm, right),
            );
        }
    };
    match result {
        OpResult::Value(value) => CompareVerdict::Bool(ops::to_boolean(vm, value)),
        OpResult::Caught => CompareVerdict::Caught,
        OpResult::Unhandled => CompareVerdict::Unhandled,
    }
}

/// Compares what `compare_values` leaves alone. An operand can have a `valueOf`, so the registers
/// may move and the loop may have to continue at a handler.
macro_rules! compared_slowly {
    ($vm:expr, $host:expr, $pin:expr, $test:expr, $left:expr, $right:expr, $ipc:expr) => {{
        let ipc = $pin.index($ipc);
        match with_registers!(
            $vm,
            $pin,
            compare_slow($vm, $host, $test, $left, $right, ipc)
        ) {
            CompareVerdict::Bool(result) => result,
            CompareVerdict::Caught => return None,
            CompareVerdict::Unhandled => return ENDED,
        }
    }};
}

macro_rules! fused_cmp_arm {
    ($vm:expr, $host:expr, $pin:expr, $test:expr, $word:expr, $ipc:expr, $pc:expr, $rounds:expr,
     $back_edges:expr) => {{
        let left = $pin.reg(usize::from(decode_a($word)));
        let right = $pin.reg(usize::from(decode_b($word)));
        let result = match compare_values($vm, $test, left, right) {
            Some(result) => result,
            None => compared_slowly!($vm, $host, $pin, $test, left, right, $ipc),
        };
        if !result {
            let delta = i32::from(decode_imm8($word));
            jump_delta!($vm, $host, $pin, $ipc, delta, $pc, $rounds, $back_edges);
        }
    }};
}

macro_rules! imm_cmp_arm {
    ($vm:expr, $host:expr, $pin:expr, $test:expr, $word:expr, $ipc:expr, $pc:expr, $rounds:expr,
     $back_edges:expr) => {{
        let left = $pin.reg(usize::from(decode_a($word)));
        let right = Value::from_i32(i32::from(decode_bx($word)));
        let delta = super::sign_extend_24(second_word($ipc)) as i32;
        $pc = $ipc.wrapping_add(2);
        let result = match compare_values($vm, $test, left, right) {
            Some(result) => result,
            None => compared_slowly!($vm, $host, $pin, $test, left, right, $ipc),
        };
        if !result {
            jump_delta!($vm, $host, $pin, $ipc, delta, $pc, $rounds, $back_edges);
        }
    }};
}

macro_rules! test_jump_arm {
    ($vm:expr, $host:expr, $pin:expr, $right:expr, $word:expr, $ipc:expr, $pc:expr, $rounds:expr,
     $back_edges:expr) => {{
        let left = $pin.reg(usize::from(decode_a($word)));
        let payload = second_word($ipc);
        let test = CompareTest::from_payload(payload).unwrap_or(CompareTest::StrictEq);
        $pc = $ipc.wrapping_add(2);
        let result = match compare_values($vm, test, left, $right) {
            Some(result) => result,
            None => compared_slowly!($vm, $host, $pin, test, left, $right, $ipc),
        };
        if result == (payload & JUMP_WHEN_TRUE != 0) {
            let delta = super::sign_extend_24(payload) as i32;
            jump_delta!($vm, $host, $pin, $ipc, delta, $pc, $rounds, $back_edges);
        }
    }};
}

#[cfg(test)]
mod tests {
    use core::cmp::Ordering;

    use crate::error::ErrorKind;
    use crate::string::StringArena;
    use crate::{Engine, eval_fresh};

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[test]
    fn string_relational_value_branch_and_constant_ops_match_v8() {
        let source = r#"
            const pairs = [
                ["", ""], ["", "a"], ["a", ""], ["a", "a"], ["a", "b"], ["b", "a"],
                ["alpha", "beta"], ["beta", "alpha"], ["alpha", "alpha"],
                ["abcdefgh", "abcdefgi"], ["abcdefghijkl", "abcdefghijkm"],
                ["abcdefgh", "abcdefghi"], ["abcdefghi", "abcdefgh"],
                ["a", "a\0"], ["a\0", "a"], ["a\0", "ab"], ["a\0b", "a"], ["", "\0"], ["\0", ""],
                ["a\0\0\0\0\0\0\0\0", "a\0\0\0\0\0\0\0\0\0"],
                ["longstring12345", "longstring12346"], ["short", "longstring12345"],
                ["café", "cafe"], ["α", "β"], ["😀", "😁"],
                ["xxabcyy".slice(2, 5), "abc"], ["xxabcyy".slice(2, 5), "abd"],
                ["hello" + "world12345", "helloworld12346"],
                ["a".repeat(300) + "b", "a".repeat(300) + "c"],
            ];
            let ok = true;
            const codes = [];
            for (const [a, b] of pairs) {
                const vLt = a < b, vLe = a <= b, vGt = a > b, vGe = a >= b;
                const bLt = a < b ? true : false;
                const bLe = a <= b ? true : false;
                const bGt = a > b ? true : false;
                const bGe = a >= b ? true : false;
                if (vLt !== bLt || vLe !== bLe || vGt !== bGt || vGe !== bGe) ok = false;
                codes.push(
                    (vLt ? "1" : "0")
                        + (vLe ? "1" : "0")
                        + (vGt ? "1" : "0")
                        + (vGe ? "1" : "0")
                );
            }
            function cmpConst(s) {
                return [s < "beta", s <= "alpha", s > "a\0", s >= "a"].map(Number).join("");
            }
            ok + ":" + cmpConst("alpha") + "|" + cmpConst("a\0") + ":" + codes.join(",")
        "#;
        assert_eq!(
            eval(source),
            "true:1111|1101:0101,1100,0011,0101,1100,0011,1100,0011,0101,1100,1100,1100,0011,\
             1100,0011,1100,0011,1100,0011,1100,1100,0011,0011,1100,1100,0101,1100,1100,1100"
        );
    }

    #[test]
    fn string_relational_non_string_order_and_coercion_match_v8() {
        let source = r#"
            const log = [];
            const o1 = { valueOf() { log.push("L"); return "b"; } };
            const o2 = { valueOf() { log.push("R"); return "a"; } };
            [o1 < o2, o1 > o2, "10" < 2, "2" < "10", log.join(",")].join("|")
        "#;
        assert_eq!(eval(source), "false|true|false|false|L,R,L,R");
    }

    #[test]
    fn long_string_comparison_charges_fuel() {
        let mut engine = Engine::new().expect("engine");
        engine
            .eval_script("var a = 'a'.repeat(5000) + 'b', b = 'a'.repeat(5000) + 'c';")
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(10);
        assert_eq!(
            engine.eval_script("'alpha' < 'beta'").expect("short"),
            "true"
        );
        engine.realm_mut().vm.reset_fuel(10);
        let error = engine.eval_script("a < b").expect_err("must exhaust fuel");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(engine.realm().vm.fuel, 0);
    }

    #[test]
    fn compare_inline_covers_short_long_nuls_and_bailouts() {
        let mut arena = StringArena::new();
        let a_nul = arena.intern_latin1(b"a\0");
        let a_nul_b = arena.intern_latin1(b"a\0b");
        let ab = arena.intern_latin1(b"ab");
        let n9 = arena.intern_latin1(b"a\0\0\0\0\0\0\0\0");
        let n10 = arena.intern_latin1(b"a\0\0\0\0\0\0\0\0\0");
        let long_a = arena.intern_latin1(b"longstring12345");
        let long_b = arena.intern_latin1(b"longstring12346");
        let huge_a = arena.intern_latin1(&vec![b'x'; 260]);
        let huge_b = arena.intern_latin1(&vec![b'x'; 261]);
        let utf16 = arena.intern_utf16(&[0x03B1, 0x03B2]);
        let slice = arena.slice(long_a, 2, 5);
        assert_eq!(arena.compare_inline(a_nul, ab), Some(Ordering::Less));
        assert_eq!(arena.compare_inline(a_nul_b, ab), Some(Ordering::Less));
        assert_eq!(arena.compare_inline(n9, n10), Some(Ordering::Less));
        assert_eq!(arena.compare_inline(long_a, long_b), Some(Ordering::Less));
        assert_eq!(arena.compare_inline(ab, long_a), Some(Ordering::Less));
        assert_eq!(arena.compare_inline(huge_a, huge_b), None);
        assert_eq!(arena.compare_inline(utf16, ab), None);
        assert_eq!(arena.compare_inline(slice, ab), None);
    }
}
