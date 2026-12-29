// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions that do the work of two to four. Numeric code computes an index before nearly
//! every element, and cuts nearly every sum to 32 bits.

use super::dispatch_cold::{Pin, fast_get_elem, fast_get_elem_index, fast_set_elem_index};
use super::{ExtOutcome, OpResult, Vm, ic, ops};
use crate::builtins::number_ops::to_int32;
use crate::compiler::bytecode::{ElemIndex, Opcode, Reg3, WrapOperand};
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

/// Converts a verified number (`i32` or `f64`) to IEEE-754 bits using an integer select.
/// Selecting `u64` bits emits `cmov` instead of a branch that mispredicts on hash inputs.
#[inline(always)]
fn number_to_f64_bits(value: Value) -> u64 {
    let from_int = f64::from(value.as_i32_unchecked()).to_bits();
    if value.is_f64() {
        value.to_bits()
    } else {
        from_int
    }
}

/// Runs an `AddWrap` of two numbers whose wrapped sum fits in `i64`, or returns `false`.
/// Non-numbers and out-of-range doubles (`|sum| >= 2^63` or `±Infinity`) go to `add_wrap_rest`.
#[inline(always)]
pub(super) fn fast_add_wrap(pin: Pin, word: u32, operand: u32) -> bool {
    let op = Reg3::decode(word);
    let left = pin.reg(usize::from(op.b()));
    let right = pin.reg(usize::from(op.c()));
    let operand = WrapOperand::from_word(operand);
    let raw = if Value::both_i32(left, right) {
        operand.raw_sum(left.as_i32_unchecked(), right.as_i32_unchecked())
    } else if let Some(int) = fast_add_wrap_f64(operand, left, right) {
        int
    } else {
        return false;
    };
    let cut = operand.cut(raw);
    pin.set_reg(usize::from(op.a()), Value::from_i32(cut));
    true
}

/// Completes `AddWrap` for number pairs containing an `f64` without leaving `run_u32`.
/// Saturating `as i64` maps `NaN` to 0 like `ToInt32` and sends `±Infinity`/`|sum| >= 2^63` slow.
#[inline(always)]
fn fast_add_wrap_f64(operand: WrapOperand, left: Value, right: Value) -> Option<i32> {
    if !Value::both_number(left, right) {
        return None;
    }
    let a = f64::from_bits(number_to_f64_bits(left));
    let b = match operand.ready_constant() {
        Some(ready) => f64::from(ready),
        None => f64::from_bits(number_to_f64_bits(right) ^ operand.sign_bit_mask()),
    };
    let int = (a + b) as i64;
    if int == i64::MIN || int == i64::MAX {
        return None;
    }
    Some(int as i32)
}

#[inline(never)]
pub(super) fn add_wrap_rest(vm: &mut Vm, word: u32, operand: u32, pc: u32, host: Host<'_>) -> Ran {
    let op = Reg3::decode(word);
    let operand = WrapOperand::from_word(operand);
    let left = *register(vm, op.b());
    let right = match operand.constant() {
        Some(constant) => Value::from_i32(constant),
        None => *register(vm, op.c()),
    };
    let result = add_and_cut(vm, host, operand, (left, right), pc);
    settle(vm, result, Some(op.a()))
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
    let op = Reg3::decode(word);
    let index = ElemIndex::from_word(index);
    let slot = usize::from(op.c());
    let Some(key) = small_int(pin.reg(slot)) else {
        return false;
    };
    let Some(at) = index.index_u32(key) else {
        return false;
    };
    let object = pin.reg(usize::from(op.b()));
    let Some(value) = fast_get_elem_index(vm, object, at) else {
        return false;
    };
    if value.to_bits() < index.least_bits() {
        return false;
    }
    pin.set_reg(slot, Value::from_i32(key + index.step_by()));
    pin.set_reg(usize::from(op.a()), value);
    true
}

/// See `fast_get_at`. Appending to an array is part of this, and storing cannot run any code, so
/// the key may take its step afterwards.
#[inline(always)]
pub(super) fn fast_set_at(vm: &mut Vm, pin: Pin, word: u32, index: u32) -> bool {
    let op = Reg3::decode(word);
    let index = ElemIndex::from_word(index);
    let slot = usize::from(op.b());
    let Some(key) = small_int(pin.reg(slot)) else {
        return false;
    };
    let Some(at) = index.index_u32(key) else {
        return false;
    };
    let target = pin.reg(usize::from(op.a()));
    let value = pin.reg(usize::from(op.c()));
    if !fast_set_elem_index(vm, target, at, value) {
        return false;
    }
    pin.set_reg(slot, Value::from_i32(key + index.step_by()));
    true
}

/// Runs a `GetElemAt` that needs a conversion, a getter or the prototypes.
/// Nothing of it has happened yet.
#[inline(never)]
pub(super) fn get_at_rest(vm: &mut Vm, word: u32, index: u32, pc: u32, host: Host<'_>) -> Ran {
    let op = Reg3::decode(word);
    let index = ElemIndex::from_word(index);
    let object = *register(vm, op.b());
    let place = (vm.top_reg_base() + usize::from(op.c()), index);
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
    settle(vm, result, Some(op.a()))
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
    let op = Reg3::decode(word);
    let index = ElemIndex::from_word(index);
    let target = *register(vm, op.a());
    let value = *register(vm, op.c());
    let place = (vm.top_reg_base() + usize::from(op.b()), index);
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

#[cfg(test)]
mod tests {
    use alloc::format;
    use alloc::string::{String, ToString};

    #[test]
    fn add_wrap_f64_and_mask_cases_match_v8() {
        let cases = [
            ("((a, b) => (a + b) | 0)(0x80000000, 0x80000001)", "1"),
            ("((a, b) => (a - b) | 0)(0x80000000, 1)", "2147483647"),
            ("((a) => (a + 7) | 0)(2147483648.0)", "-2147483641"),
            ("((a) => (a - 7) | 0)(2147483648.0)", "2147483641"),
            ("((a) => (a - -3) | 0)(2147483648.0)", "-2147483645"),
            ("((a, b) => (a + b) & 255)(4294967295.0, 2.9)", "1"),
            (
                "((a, b) => (a + b) & 0xffffffff)(0x7fffffff, 2)",
                "-2147483647",
            ),
            ("((a, b) => (a - b) & -1)(-2147483648, 1)", "2147483647"),
            (
                "((a, b, c) => (a - b + c) | 0)(-2147483648, 1, 0.5)",
                "-2147483648",
            ),
            ("((a, b) => (a + b) | 0)(1.7, 2.6)", "4"),
            ("((a, b) => (a + b) | 0)(-1.7, -2.6)", "-4"),
            (
                "((a, b, c, d) => (a + b + c + d) | 0)(9007199254740992, 1, 1, 0)",
                "0",
            ),
            (
                "((a, b, c, d) => (a + b + c + d) | 0)(0x7fffffff, 1, 9007199254740992, 1)",
                "-2147483648",
            ),
            ("((a, b) => (a + b) | 0)(9223372036854775808, 1)", "0"),
            ("((a, b) => (a + b) | 0)(-9223372036854775808, 0)", "0"),
            ("((a, b) => (a + b) | 0)(1e20, 7)", "1661992960"),
            ("Object.is(((a, b) => (a + b) | 0)(-0, -0), 0)", "true"),
            ("Object.is(((a, b) => (a - b) | 0)(-0, 0), 0)", "true"),
            ("((a, b) => (a + b) | 0)(NaN, 1)", "0"),
            ("((a, b) => (a + b) | 0)(Infinity, 1)", "0"),
            ("((a, b) => (a - b) | 0)(-Infinity, 1)", "0"),
            ("((a, b) => (a - b) | 0)(Infinity, Infinity)", "0"),
            (
                "((a, b, c, d) => (a + b + c + d) | 0)('1', 2, 3, 0)",
                "1230",
            ),
            (
                "((a, b, c, d) => (a + b + c + d) | 0)(0x7fffffff, 1, '1', 0)",
                "10",
            ),
            (
                "try { ((a, b) => (a + b) | 0)(1n, 2) } catch (e) { e.name }",
                "TypeError",
            ),
            (
                "try { ((a, b) => (a + b) | 0)(1n, 2n) } catch (e) { e.name }",
                "TypeError",
            ),
            (
                "try { ((a, b) => (a + b) & 0xffffffff)(1n, 2n) } catch (e) { e.name }",
                "TypeError",
            ),
            (
                "((a, b, c) => (a * b + c) | 0)(1000000, 1000000, 3)",
                "-727379965",
            ),
            (
                "((a, b, c) => (a + b + c) >>> 0)(0x7fffffff, 1, 1)",
                "2147483649",
            ),
            (
                "(() => { const log = []; \
                 const left = { valueOf() { log.push('L'); return 2147483648; } }; \
                 const right = { valueOf() { log.push('R'); return 0.5; } }; \
                 return ((left + right) | 0) + ':' + log.join(''); })()",
                "-2147483648:LR",
            ),
            (
                "(() => { const log = []; \
                 const left = { valueOf() { log.push('L'); throw new RangeError('x'); } }; \
                 const right = { valueOf() { log.push('R'); return 0.5; } }; \
                 try { return (left + right) | 0 } \
                 catch (e) { return e.name + ':' + log.join('') } })()",
                "RangeError:L",
            ),
        ];
        for (source, expected) in cases {
            let got = crate::eval_fresh(source).unwrap_or_else(|error| error.to_string());
            assert_eq!(got, expected, "{source}");
        }
    }

    #[test]
    fn random_wrapped_sum_chains_agree_with_unfused() {
        const POOL: [&str; 25] = [
            "0",
            "1",
            "-1",
            "0x7fffffff",
            "-2147483648",
            "0x80000000",
            "0xffffffff",
            "0xdeadbeef",
            "0.5",
            "-1.7",
            "2.6",
            "9007199254740992",
            "9223372036854775808",
            "-9223372036854775808",
            "1e20",
            "-0",
            "NaN",
            "Infinity",
            "-Infinity",
            "'1'",
            "'0'",
            "null",
            "undefined",
            "{ valueOf() { return 0.5; } }",
            "2n",
        ];
        let mut seed = 0x12345678u32;
        let mut next = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let count = if cfg!(feature = "gc_zeal") { 40 } else { 200 };
        let mut cases = String::new();
        for i in 0..count {
            if i > 0 {
                cases.push(',');
            }
            cases.push('[');
            for j in 0..4 {
                if j > 0 {
                    cases.push(',');
                }
                let index = (next() as usize) % POOL.len();
                cases.push_str(POOL[index]);
            }
            cases.push(']');
        }
        let source = format!(
            "[...[]]; const id = (x) => x, bad = []; const cases = [{cases}];
             const fused = [
                 (a, b, c, d) => (a + b + c + d) | 0,
                 (a, b, c, d) => (a - b + c - d) & 0xffffffff,
                 (a, b, c) => (a + b) & 255,
                 (a) => (a + 7) | 0,
                 (a) => (a - 7) | 0,
             ];
             const single = [
                 (a, b, c, d) => id(a + b + c + d) | 0,
                 (a, b, c, d) => id(a - b + c - d) & 0xffffffff,
                 (a, b, c) => id(a + b) & 255,
                 (a) => id(a + 7) | 0,
                 (a) => id(a - 7) | 0,
             ];
             const run = (f, args) => {{
                 try {{ return f(...args); }} catch (e) {{ return e.name; }}
             }};
             for (const args of cases) for (let i = 0; i < fused.length; i++) {{
                 const x = run(fused[i], args), y = run(single[i], args);
                 if (!Object.is(x, y)) bad.push(args.map(String).join('/') + '=' + x + '/' + y);
             }}
             bad.length"
        );
        let result = crate::eval_fresh(&source).expect("eval");
        assert_eq!(result, "0");
    }
}
