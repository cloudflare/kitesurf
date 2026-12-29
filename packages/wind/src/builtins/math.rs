// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Math constants and functions wired to the ES2025 `math_ops` kernels.

use core::f64::consts::{E, FRAC_1_SQRT_2, LN_10, LN_2, LOG10_E, LOG2_E, PI, SQRT_2};
use alloc::vec::Vec;

use super::meta::{self, MethodSpec};
use super::number::{BuiltinHost, to_number_arg};
use super::object::define_data;
use super::object::is_callable;
use super::to_bool;
use super::{arg, err, math_ops, number_ops, sval, to_i32, with_roots, R};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;
use crate::vm::get_property;

const CONSTANTS: [(&str, f64); 8] = [
    ("E", E),
    ("LN10", LN_10),
    ("LN2", LN_2),
    ("LOG10E", LOG10_E),
    ("LOG2E", LOG2_E),
    ("PI", PI),
    ("SQRT1_2", FRAC_1_SQRT_2),
    ("SQRT2", SQRT_2),
];

#[inline(always)]
fn number_result(value: f64) -> Value {
    if value == 0.0 {
        Value::from_f64(value)
    } else {
        Value::from_number(value)
    }
}

fn collect_numbers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> R<Vec<f64>> {
    let mut values = Vec::with_capacity(args.len());
    for &value in args {
        values.push(to_number_arg(vm, host, value)?);
    }
    Ok(values)
}

#[cfg(feature = "local-math-cold")]
const UNARY_KERNELS: [fn(f64) -> f64; 20] = [
    math_ops::acos,
    math_ops::acosh,
    math_ops::asin,
    math_ops::asinh,
    math_ops::atan,
    math_ops::atanh,
    math_ops::cbrt,
    math_ops::cos,
    math_ops::cosh,
    math_ops::exp,
    math_ops::expm1,
    math_ops::fround,
    math_ops::log,
    math_ops::log1p,
    math_ops::log10,
    math_ops::log2,
    math_ops::sin,
    math_ops::sinh,
    math_ops::tan,
    math_ops::tanh,
];

#[cfg(not(feature = "local-math-cold"))]
#[rustfmt::skip]
const UNARY_NAMES: [&str; 20] = [
    "acos", "acosh", "asin", "asinh", "atan", "atanh", "cbrt", "cos",
    "cosh", "exp", "expm1", "fround", "log", "log1p", "log10", "log2",
    "sin", "sinh", "tan", "tanh",
];

/// Evaluates a `math_unary` kernel by zero-based index without duplicating the table.
/// Keeps shortcut dispatch on the exact same `math_ops` functions as `math_unary`.
#[cfg(feature = "local-math-cold")]
#[inline(always)]
pub(crate) fn eval_unary_local(index: usize, value: f64) -> f64 {
    let kernel = UNARY_KERNELS.get(index).copied().unwrap_or(math_ops::acos);
    kernel(value)
}

/// Returns the `Math` method name for a `math_unary` index under host delegation.
/// Keeps shortcut dispatch aligned with `UNARY_NAMES` in `math_unary`.
#[cfg(not(feature = "local-math-cold"))]
#[inline(always)]
pub(crate) fn unary_name(index: usize) -> Option<&'static str> {
    UNARY_NAMES.get(index).copied()
}

#[cfg(not(feature = "local-math-cold"))]
fn host_math(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, name: &str, args: &[Value]) -> R<Value> {
    host.host_call_builtin(vm, "Math", name, Value::UNDEFINED, args)
        .unwrap_or_else(|| Err(err(ErrorKind::TypeError, "Math method requires a host")))
}

#[optimize(size)]
fn math_unary(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    #[cfg(feature = "local-math-cold")]
    {
        let value = to_number_arg(vm, host, arg(args, 0))?;
        let kernel = UNARY_KERNELS
            .get(usize::from(magic.saturating_sub(1)))
            .copied()
            .unwrap_or(math_ops::acos);
        Ok(number_result(kernel(value)))
    }
    #[cfg(not(feature = "local-math-cold"))]
    {
        if magic == 12 {
            let value = to_number_arg(vm, host, arg(args, 0))?;
            return Ok(number_result(math_ops::fround(value)));
        }
        let name = UNARY_NAMES
            .get(usize::from(magic.saturating_sub(1)))
            .copied()
            .unwrap_or("acos");
        host_math(vm, host, name, args)
    }
}

fn math_f16round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = to_number_arg(vm, host, arg(args, 0))?;
    #[cfg(feature = "local-math-cold")]
    {
        let rounded = math_ops::f16round(value);
        // `math_ops::f16round` returns 2^-1022 for inputs that round up to the
        // smallest normal binary16 value; rewrite that marker to 2^-14.
        let magnitude = rounded.to_bits() & !(1u64 << 63);
        let fixed = if magnitude == (1u64 << 52) {
            f64::from_bits((rounded.to_bits() & (1u64 << 63)) | (1009u64 << 52))
        } else {
            rounded
        };
        Ok(number_result(fixed))
    }
    #[cfg(not(feature = "local-math-cold"))]
    {
        let call_args = [Value::from_number(value)];
        host.host_call_builtin(vm, "Math", "f16round", Value::UNDEFINED, &call_args)
            .unwrap_or_else(|| Err(err(ErrorKind::TypeError, "Math.f16round requires a host")))
    }
}

const INTEGRAL_KERNELS: [fn(f64) -> f64; 4] = [
    math_ops::ceil,
    math_ops::floor,
    math_ops::round,
    math_ops::trunc,
];

fn math_integral_unary(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let value = arg(args, 0);
    if value.is_i32() {
        return Ok(value);
    }
    let number = to_number_arg(vm, host, value)?;
    let kernel = INTEGRAL_KERNELS
        .get(usize::from(magic.saturating_sub(1)))
        .copied()
        .unwrap_or(math_ops::ceil);
    Ok(number_result(kernel(number)))
}

fn math_abs(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let value = arg(args, 0);
    if let Some(int) = value.as_i32() {
        return Ok(match int.checked_abs() {
            Some(result) => Value::from_i32(result),
            None => Value::from_f64(2_147_483_648.0),
        });
    }
    let number = to_number_arg(vm, host, value)?;
    Ok(Value::from_number(math_ops::abs(number)))
}

fn math_sign(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let value = arg(args, 0);
    if let Some(int) = value.as_i32() {
        return Ok(Value::from_i32(int.signum()));
    }
    let number = to_number_arg(vm, host, value)?;
    Ok(Value::from_number(math_ops::sign(number)))
}

fn math_sqrt(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let value = arg(args, 0);
    if let Some(int) = value.as_i32() {
        return Ok(Value::from_number(math_ops::sqrt(f64::from(int))));
    }
    let number = to_number_arg(vm, host, value)?;
    Ok(Value::from_number(math_ops::sqrt(number)))
}

#[cfg(feature = "local-math-cold")]
fn math_atan2(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let y = to_number_arg(vm, host, arg(args, 0))?;
    let x = to_number_arg(vm, host, arg(args, 1))?;
    Ok(Value::from_number(math_ops::atan2(y, x)))
}

fn math_clz32(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let value = arg(args, 0);
    if let Some(int) = value.as_i32() {
        return Ok(Value::from_i32(math_ops::clz32(int as u32) as i32));
    }
    let number = to_number_arg(vm, host, value)?;
    let bits = number_ops::to_uint32(number);
    Ok(Value::from_i32(math_ops::clz32(bits) as i32))
}

#[optimize(size)]
fn math_special(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    match magic {
        1 => math_abs(vm, host, _this, args),
        2 => math_sign(vm, host, _this, args),
        3 => math_sqrt(vm, host, _this, args),
        4 => math_f16round(vm, host, _this, args),
        #[cfg(feature = "local-math-cold")]
        5 => math_atan2(vm, host, _this, args),
        #[cfg(feature = "local-math-cold")]
        6 => math_pow(vm, host, _this, args),
        7 => math_imul(vm, host, _this, args),
        8 => math_clz32(vm, host, _this, args),
        #[cfg(not(feature = "local-math-cold"))]
        5 => host_math(vm, host, "atan2", args),
        #[cfg(not(feature = "local-math-cold"))]
        6 => host_math(vm, host, "pow", args),
        _ => Err(err(ErrorKind::InternalError, "invalid Math method tag")),
    }
}

#[cfg(feature = "local-math-cold")]
fn math_hypot(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let values = collect_numbers(vm, host, args)?;
    Ok(Value::from_number(math_ops::hypot(&values)))
}

#[cfg(not(feature = "local-math-cold"))]
fn math_hypot(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    host_math(vm, host, "hypot", args)
}

fn math_imul(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let left_value = arg(args, 0);
    let right_value = arg(args, 1);
    if Value::both_i32(left_value, right_value) {
        let left = left_value.as_i32_unchecked();
        let right = right_value.as_i32_unchecked();
        return Ok(Value::from_i32(left.wrapping_mul(right)));
    }
    let left = to_i32(vm, host, left_value)?;
    let right = to_i32(vm, host, right_value)?;
    Ok(Value::from_i32(math_ops::imul(left, right)))
}

#[inline(always)]
fn fold_numbers<const MIN: bool>(args: &[Value]) -> Value {
    match args {
        [] => Value::from_f64(if MIN {
            f64::INFINITY
        } else {
            f64::NEG_INFINITY
        }),
        [value] => Value::from_number(value.as_f64().unwrap_or(f64::NAN)),
        [first, second] => {
            let a = first.as_f64().unwrap_or(f64::NAN);
            let b = second.as_f64().unwrap_or(f64::NAN);
            Value::from_number(math_ops::extreme::<MIN>(a, b))
        }
        _ => {
            let mut accumulator = if MIN {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            };
            for &value in args {
                let number = value.as_f64().unwrap_or(f64::NAN);
                accumulator = math_ops::extreme::<MIN>(accumulator, number);
            }
            Value::from_number(accumulator)
        }
    }
}

fn min_max<const MIN: bool>(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    match args {
        [value] if value.is_i32() => return Ok(*value),
        [first, second] if Value::both_i32(*first, *second) => {
            let left = first.as_i32_unchecked();
            let right = second.as_i32_unchecked();
            let result = if MIN {
                left.min(right)
            } else {
                left.max(right)
            };
            return Ok(Value::from_i32(result));
        }
        _ => {}
    }
    if args.iter().all(|value| value.is_number()) {
        return Ok(fold_numbers::<MIN>(args));
    }
    let values = collect_numbers(vm, host, args)?;
    Ok(Value::from_number(if MIN {
        math_ops::min(&values)
    } else {
        math_ops::max(&values)
    }))
}

#[optimize(size)]
fn math_min_max(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    match magic {
        1 => min_max::<true>(vm, host, this, args),
        2 => min_max::<false>(vm, host, this, args),
        _ => Err(err(ErrorKind::InternalError, "invalid Math method tag")),
    }
}

#[cfg(feature = "local-math-cold")]
#[optimize(size)]
fn math_pow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let base = to_number_arg(vm, host, arg(args, 0))?;
    let exponent = to_number_arg(vm, host, arg(args, 1))?;
    Ok(Value::from_number(math_ops::pow(base, exponent)))
}

fn math_random(
    _vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    let value = host.random_f64();
    let output = if value.is_finite() && (0.0..1.0).contains(&value) && value != 0.0 {
        value
    } else {
        0.0
    };
    Ok(Value::from_f64(output))
}

#[optimize(size)]
fn close_sum_iterator(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, iterator: Value) {
    let return_atom = crate::atom::Atom::RETURN;
    let method = match get_property(vm, host, iterator, return_atom) {
        Ok(method) => method,
        Err(_) => {
            vm.clear_pending_thrown();
            return;
        }
    };
    if !is_callable(vm, method) {
        return;
    }
    if vm.call_value(method, iterator, &[], host).is_err() {
        vm.clear_pending_thrown();
    }
}

#[optimize(size)]
fn sum_precise_items(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value) -> R<Vec<f64>> {
    const NOT_ITERABLE: &str = "Math.sumPrecise argument must be iterable";
    if source.is_nullish() {
        return Err(err(ErrorKind::TypeError, NOT_ITERABLE));
    }
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let iterator_atom = Atom::from_symbol(super::symbol::SYMBOL_ITERATOR);
        let method = get_property(vm, host, source, iterator_atom)?;
        if !is_callable(vm, method) {
            return Err(err(ErrorKind::TypeError, NOT_ITERABLE));
        }
        let iterator = vm.call_value(method, source, &[], host)?;
        if !iterator.is_object() {
            return Err(err(ErrorKind::TypeError, "iterator is not an object"));
        }
        vm.root_temp(iterator);
        let next_atom = crate::atom::Atom::NEXT;
        let next = get_property(vm, host, iterator, next_atom)?;
        if !is_callable(vm, next) {
            return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
        }
        vm.root_temp(next);
        let done_atom = crate::atom::Atom::DONE;
        let value_atom = crate::atom::Atom::VALUE;
        let mut values = Vec::new();
        loop {
            let step_base = vm.enter_roots();
            let outcome = (|| -> R<Option<Value>> {
                let step = vm.call_value(next, iterator, &[], host)?;
                if !step.is_object() {
                    return Err(err(
                        ErrorKind::TypeError,
                        "iterator result is not an object",
                    ));
                }
                vm.root_temp(step);
                let done = get_property(vm, host, step, done_atom)?;
                if to_bool(vm, done) {
                    return Ok(None);
                }
                let value = get_property(vm, host, step, value_atom)?;
                Ok(Some(value))
            })();
            vm.exit_roots(step_base);
            let Some(value) = outcome? else {
                return Ok(values);
            };
            let Some(number) = value.as_f64() else {
                close_sum_iterator(vm, host, iterator);
                return Err(err(
                    ErrorKind::TypeError,
                    "Math.sumPrecise elements must be numbers",
                ));
            };
            values.push(number);
        }
    })
}

#[optimize(size)]
fn math_sum_precise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let values = sum_precise_items(vm, host, arg(args, 0))?;
    Ok(Value::from_number(math_ops::sum_precise(&values)))
}

#[optimize(size)]
#[inline(never)]
fn install_constants(vm: &mut Vm, host: &mut BuiltinHost, math: Value) {
    for (name, value) in CONSTANTS {
        super::set_prop(vm, host, math, name, Value::from_f64(value));
    }
}

const METHODS: &[MethodSpec] = &[
    MethodSpec::magic("abs", math_special, 1),
    MethodSpec::magic("acos", math_unary, 1),
    MethodSpec::magic("acosh", math_unary, 2),
    MethodSpec::magic("asin", math_unary, 3),
    MethodSpec::magic("asinh", math_unary, 4),
    MethodSpec::magic("atan", math_unary, 5),
    MethodSpec::magic("atanh", math_unary, 6),
    MethodSpec::magic("atan2", math_special, 5),
    MethodSpec::magic("cbrt", math_unary, 7),
    MethodSpec::magic("ceil", math_integral_unary, 1),
    MethodSpec::magic("clz32", math_special, 8),
    MethodSpec::magic("cos", math_unary, 8),
    MethodSpec::magic("cosh", math_unary, 9),
    MethodSpec::magic("exp", math_unary, 10),
    MethodSpec::magic("expm1", math_unary, 11),
    MethodSpec::magic("floor", math_integral_unary, 2),
    MethodSpec::magic("fround", math_unary, 12),
    MethodSpec::magic("f16round", math_special, 4),
    MethodSpec::direct("hypot", math_hypot),
    MethodSpec::magic("imul", math_special, 7),
    MethodSpec::magic("log", math_unary, 13),
    MethodSpec::magic("log1p", math_unary, 14),
    MethodSpec::magic("log10", math_unary, 15),
    MethodSpec::magic("log2", math_unary, 16),
    MethodSpec::magic("max", math_min_max, 2),
    MethodSpec::magic("min", math_min_max, 1),
    MethodSpec::magic("pow", math_special, 6),
    MethodSpec::direct("random", math_random),
    MethodSpec::magic("round", math_integral_unary, 3),
    MethodSpec::magic("sign", math_special, 2),
    MethodSpec::magic("sin", math_unary, 17),
    MethodSpec::magic("sinh", math_unary, 18),
    MethodSpec::magic("sqrt", math_special, 3),
    MethodSpec::named("sumPrecise", math_sum_precise, 1),
    MethodSpec::magic("tan", math_unary, 19),
    MethodSpec::magic("tanh", math_unary, 20),
    MethodSpec::magic("trunc", math_integral_unary, 4),
];

/// Installs the `Math` object constants and functions.
#[optimize(size)]
#[inline(never)]
pub fn install_math_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let mut host = BuiltinHost;
    let math_atom = vm.atoms.intern("Math");
    let existing = vm.global_binding(math_atom).map(|binding| binding.value);
    let object_proto = intrinsics.object_proto.or(vm.intrinsics.object_proto);
    let _ = with_roots(vm, |vm| -> R<()> {
        let math = existing.and_then(Value::as_object).unwrap_or_else(|| {
            super::fresh_object(
                vm,
                ObjectKind::Ordinary,
                SlabClass::Class3,
                ShapeId::EMPTY,
                object_proto,
            )
        });
        let math_value = Value::from_object(math);
        vm.root_temp(math_value);
        vm.declare_global(math_atom, math_value, true);
        install_constants(vm, &mut host, math_value);
        meta::install_methods(vm, &mut host, math_value, METHODS);
        let tag_atom = Atom::from_symbol(super::symbol::SYMBOL_TO_STRING_TAG);
        let tag = sval(vm, "Math");
        let _ = define_data(vm, math, tag_atom, tag, PropertyFlags::CONFIGURABLE);
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    #[cfg(feature = "local-math-cold")]
    #[test]
    fn math_constants_and_unary_functions() {
        assert_eq!(eval("Math.PI > 3.14 && Math.PI < 3.15"), "true");
        assert_eq!(eval("Math.E > 2.71 && Math.E < 2.72"), "true");
        assert_eq!(eval("Math.LN10 > 2.3 && Math.LN2 < 0.7"), "true");
        assert_eq!(eval("Math.LOG10E > 0.43 && Math.LOG2E > 1.44"), "true");
        assert_eq!(eval("Math.SQRT1_2 > 0.70 && Math.SQRT1_2 < 0.71"), "true");
        assert_eq!(eval("Math.SQRT2 > 1.41 && Math.SQRT2 < 1.42"), "true");
        assert_eq!(eval("Math.abs(-5)"), "5");
        assert_eq!(eval("Math.sqrt(81)"), "9");
        assert_eq!(eval("Math.sqrt(-1)"), "NaN");
        assert_eq!(eval("Math.cbrt(27)"), "3");
        assert_eq!(eval("Math.floor(1.9) + Math.ceil(1.1)"), "3");
        assert_eq!(eval("Math.trunc(-1.9)"), "-1");
        assert_eq!(eval("Math.round(2.5)"), "3");
        assert_eq!(eval("Math.sign(-3)"), "-1");
        assert_eq!(eval("Math.exp(0) + Math.log(1)"), "1");
        assert_eq!(eval("Math.pow(2, 10)"), "1024");
        assert_eq!(eval("Math.fround(1.1) !== 1.1"), "true");
        assert_eq!(eval("Math.f16round(1.1) < 1.1"), "true");
        assert_eq!(eval("Math.sin(0) + Math.tan(0) + Math.asin(0)"), "0");
        assert_eq!(eval("Math.atan2(1, 1) > 0.78"), "true");
        assert_eq!(eval("Math.acos(1) + Math.asinh(0) + Math.atanh(0)"), "0");
        assert_eq!(eval("Math.log10(1000) + Math.log2(8)"), "6");
    }

    #[cfg(feature = "local-math-cold")]
    #[test]
    fn math_variadic_integer_and_random_functions() {
        assert_eq!(eval("Math.max(1, 5, -2)"), "5");
        assert_eq!(eval("Math.min(1, 5, -2)"), "-2");
        assert_eq!(eval("Math.max()"), "-Infinity");
        assert_eq!(eval("Math.min()"), "Infinity");
        assert_eq!(eval("Math.hypot(3, 4)"), "5");
        assert_eq!(eval("Math.hypot()"), "0");
        assert_eq!(eval("Math.hypot(1, NaN)"), "NaN");
        assert_eq!(eval("Math.clz32(0)"), "32");
        assert_eq!(eval("Math.clz32(-1)"), "0");
        assert_eq!(eval("Math.imul(2, 3)"), "6");
        assert_eq!(eval("Math.abs(-1)"), "1");
        assert_eq!(eval("Math.abs('0x10')"), "16");
        assert_eq!(eval("Math.random() >= 0 && Math.random() < 1"), "true");
        assert_eq!(eval("Math.atan2.length"), "2");
        assert_eq!(eval("Math.random.length"), "0");
    }

    #[cfg(feature = "local-math-cold")]
    #[test]
    fn math_number_fast_paths_preserve_signed_zero_and_nan() {
        assert_eq!(eval("1 / Math.max(-0.0, -0.0)"), "-Infinity");
        assert_eq!(eval("1 / Math.max(-0.0, 0)"), "Infinity");
        assert_eq!(eval("1 / Math.max(-0, 0.0)"), "Infinity");
        assert_eq!(eval("1 / Math.min(0, -0.0)"), "-Infinity");
        assert_eq!(eval("1 / Math.min(0, 0)"), "Infinity");
        assert_eq!(eval("1 / Math.max(-0.0)"), "-Infinity");
        assert_eq!(eval("1 / Math.min(-0.0)"), "-Infinity");
        assert_eq!(eval("1 / Math.max(-0)"), "-Infinity");
        assert_eq!(eval("1 / Math.min(0)"), "Infinity");
        assert_eq!(eval("Math.max(NaN, 1)"), "NaN");
        assert_eq!(eval("Math.min(1, NaN)"), "NaN");
        assert_eq!(eval("Math.max(NaN, -0.0, 0)"), "NaN");
        assert_eq!(eval("Math.max(3)"), "3");
        assert_eq!(eval("Math.min(-3)"), "-3");
        assert_eq!(eval("Math.max(-2147483648, 2147483647)"), "2147483647");
        assert_eq!(eval("Math.min(7, -7)"), "-7");
        assert_eq!(eval("1 / Math.abs(-0.0)"), "Infinity");
        assert_eq!(eval("Math.abs(-2147483648)"), "2147483648");
        assert_eq!(eval("1 / Math.sign(-0.0)"), "-Infinity");
        assert_eq!(eval("Math.sign(-2147483648)"), "-1");
        assert_eq!(eval("1 / Math.sign(0)"), "Infinity");
        assert_eq!(eval("1 / Math.sqrt(-0.0)"), "-Infinity");
        assert_eq!(eval("Math.abs('-4')"), "4");
        assert_eq!(eval("Math.sign('0')"), "0");
        assert_eq!(eval("Math.sqrt(81)"), "9");
        assert_eq!(eval("Math.floor(3) + Math.ceil(-2)"), "1");
        assert_eq!(eval("Math.round(2.5) + Math.trunc(-1.9)"), "2");
        assert_eq!(eval("Math.clz32(-2147483648)"), "0");
        assert_eq!(eval("Math.clz32(1)"), "31");
        assert_eq!(eval("Math.clz32('0')"), "32");
        assert_eq!(eval("Math.pow(2, 10)"), "1024");
        assert_eq!(eval("Math.pow(2, -1)"), "0.5");
        assert_eq!(eval("Math.pow(NaN, 0)"), "1");
        assert_eq!(eval("1 / Math.pow(-0.0, 3)"), "-Infinity");
        assert_eq!(eval("Math.imul(2.9, 3.9)"), "6");
        assert_eq!(eval("Math.imul('4', '5')"), "20");
        assert_eq!(eval("Math.imul(2147483647, 2)"), "-2");
        assert_eq!(eval("Math.imul(-1, 5)"), "-5");
        assert_eq!(eval("Math.imul(-2147483648, -1)"), "-2147483648");
        assert_eq!(eval("Math.imul(-0.0, 2)"), "0");
    }

    #[cfg(feature = "local-math-cold")]
    #[test]
    fn math_coerces_all_arguments_left_to_right() {
        assert_eq!(
            eval(
                r#"var sideEffect = 0; Math.max(NaN, { valueOf: function() { sideEffect = 1; return 2; } }); sideEffect"#
            ),
            "1"
        );
        assert_eq!(
            eval(
                r#"var log = ''; var result = Math.max(NaN, { valueOf: function() { log = log + 'a'; return 1; } }, { valueOf: function() { log = log + 'b'; return 9; } }); result + ':' + log"#
            ),
            "NaN:ab"
        );
        assert_eq!(
            eval(
                r#"var log = ''; try { Math.min(NaN, { valueOf: function() { log = log + 'a'; return 1; } }, { valueOf: function() { log = log + 'b'; throw 1; } }); } catch (error) { log = log + 'c'; } log"#
            ),
            "abc"
        );
        assert_eq!(
            eval(
                r#"var log = ''; Math.max(1, { valueOf: function() { log = log + 'v'; return 7; } }) + ':' + log"#
            ),
            "7:v"
        );
        assert_eq!(eval("Math.min('2', 1)"), "1");
        assert_eq!(eval("Math.max('2', 1)"), "2");
        assert_eq!(
            eval(
                r#"var order = ''; Math.pow({ valueOf: function() { order = order + 'b'; return 2; } }, { valueOf: function() { order = order + 'e'; return 3; } }) + ':' + order"#
            ),
            "8:be"
        );
        assert_eq!(
            eval(
                r#"var sideEffect = 0; var result = Math.pow(NaN, { valueOf: function() { sideEffect = 7; return 0; } }); result + ':' + sideEffect"#
            ),
            "1:7"
        );
        assert_eq!(
            eval(
                r#"var order = ''; Math.imul({ valueOf: function() { order = order + 'a'; return 7; } }, { valueOf: function() { order = order + 'b'; return 6; } }) + ':' + order"#
            ),
            "42:ab"
        );
        assert_eq!(
            eval(
                r#"var sideEffect = 0; var result = Math.floor({ valueOf: function() { sideEffect = 2; return 1.7; } }); result + ':' + sideEffect"#
            ),
            "1:2"
        );
    }

    #[test]
    fn math_sum_precise_accepts_number_iterables() {
        assert_eq!(eval("Math.sumPrecise([1, 2, 3])"), "6");
        assert_eq!(eval("Math.sumPrecise([1e100, 1, -1e100])"), "1");
        assert_eq!(eval("Math.sumPrecise([NaN, 1])"), "NaN");
        assert_eq!(eval("Math.sumPrecise([Infinity, -Infinity])"), "NaN");
        assert_eq!(eval("1 / Math.sumPrecise([])"), "-Infinity");
        assert_eq!(eval("Math.sumPrecise('')"), "0");
        for source in [
            "Math.sumPrecise([1, '2'])",
            "Math.sumPrecise(['1'])",
            "Math.sumPrecise(1)",
            "Math.sumPrecise('abc')",
            "Math.sumPrecise({})",
        ] {
            let error = crate::eval_fresh(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
        }
    }
}
