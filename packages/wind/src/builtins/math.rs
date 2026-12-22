// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Math constants and functions wired to the ES2025 `math_ops` kernels.

use core::f64::consts::{E, FRAC_1_SQRT_2, LN_10, LN_2, LOG10_E, LOG2_E, PI, SQRT_2};

use super::object::{define_data, is_callable};
use super::{arg, err, math_ops, number_ops, sval, to_bool, to_i32, with_roots, R};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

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

struct BuiltinHost;
impl HostHooks<Vm> for BuiltinHost {}

#[inline(always)]
fn fast_number(value: Value) -> Option<f64> {
    if !value.is_number() {
        return None;
    }
    Some(if value.is_i32() {
        f64::from(value.as_i32_unchecked())
    } else {
        value.as_f64_unchecked()
    })
}

#[inline(always)]
fn number_result(value: f64) -> Value {
    if value == 0.0 {
        Value::from_f64(value)
    } else {
        Value::from_number(value)
    }
}

#[inline(always)]
fn to_number_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    if let Some(number) = fast_number(value) {
        return Ok(number);
    }
    to_number_arg_slow(vm, host, value)
}

#[cold]
#[inline(never)]
fn to_number_arg_slow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(number_ops::string_to_number(&text));
    }
    super::to_num(vm, host, value)
}

fn collect_numbers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, args: &[Value]) -> R<Vec<f64>> {
    let mut values = Vec::with_capacity(args.len());
    for &value in args {
        values.push(to_number_arg(vm, host, value)?);
    }
    Ok(values)
}

fn set_function_metadata(
    vm: &mut Vm,
    host: &mut BuiltinHost,
    func: Value,
    name: &str,
    length: u32,
) {
    super::set_prop(vm, host, func, "length", Value::from_i32(length as i32));
    let name_value = sval(vm, name);
    vm.root_temp(name_value);
    super::set_prop(vm, host, func, "name", name_value);
}

fn add_method(
    vm: &mut Vm,
    host: &mut BuiltinHost,
    target: Value,
    name: &str,
    func: NativeFnPtr,
    length: u32,
) {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    super::set_prop(vm, host, target, name, native);
    set_function_metadata(vm, host, native, name, length);
}

macro_rules! unary_math {
    ($($kernel:ident => $native:ident),* $(,)?) => {
        $(
            fn $native(
                vm: &mut Vm,
                host: &mut dyn HostHooks<Vm>,
                _this: Value,
                args: &[Value],
            ) -> R<Value> {
                let value = to_number_arg(vm, host, arg(args, 0))?;
                Ok(number_result(math_ops::$kernel(value)))
            }
        )*
    };
}

unary_math!(
    acos => math_acos,
    acosh => math_acosh,
    asin => math_asin,
    asinh => math_asinh,
    atan => math_atan,
    atanh => math_atanh,
    cbrt => math_cbrt,
    cos => math_cos,
    cosh => math_cosh,
    exp => math_exp,
    expm1 => math_expm1,
    fround => math_fround,
    log => math_log,
    log1p => math_log1p,
    log10 => math_log10,
    log2 => math_log2,
    sin => math_sin,
    sinh => math_sinh,
    tan => math_tan,
    tanh => math_tanh,
);

fn math_f16round(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let value = to_number_arg(vm, host, arg(args, 0))?;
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

macro_rules! integral_unary_math {
    ($($kernel:ident => $native:ident),* $(,)?) => {
        $(
            fn $native(
                vm: &mut Vm,
                host: &mut dyn HostHooks<Vm>,
                _this: Value,
                args: &[Value],
            ) -> R<Value> {
                let value = arg(args, 0);
                if value.is_i32() {
                    return Ok(value);
                }
                let number = to_number_arg(vm, host, value)?;
                Ok(number_result(math_ops::$kernel(number)))
            }
        )*
    };
}

integral_unary_math!(
    ceil => math_ceil,
    floor => math_floor,
    round => math_round,
    trunc => math_trunc,
);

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

fn math_hypot(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let values = collect_numbers(vm, host, args)?;
    Ok(Value::from_number(math_ops::hypot(&values)))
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
        [value] => {
            let number = fast_number(*value).unwrap_or(f64::NAN);
            Value::from_number(number)
        }
        [first, second] => {
            let pair = [
                fast_number(*first).unwrap_or(f64::NAN),
                fast_number(*second).unwrap_or(f64::NAN),
            ];
            Value::from_number(if MIN {
                math_ops::min(&pair)
            } else {
                math_ops::max(&pair)
            })
        }
        _ => {
            let mut accumulator = if MIN {
                f64::INFINITY
            } else {
                f64::NEG_INFINITY
            };
            for &value in args {
                let number = fast_number(value).unwrap_or(f64::NAN);
                accumulator = if MIN {
                    math_ops::min(&[accumulator, number])
                } else {
                    math_ops::max(&[accumulator, number])
                };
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

fn math_pow(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let base_value = arg(args, 0);
    let exponent_value = arg(args, 1);
    if let (Some(base), Some(exponent)) = (fast_number(base_value), fast_number(exponent_value)) {
        return Ok(Value::from_number(math_ops::pow(base, exponent)));
    }
    let base = to_number_arg(vm, host, base_value)?;
    let exponent = to_number_arg(vm, host, exponent_value)?;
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

#[inline(never)]
fn sum_precise_items(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value) -> R<Vec<f64>> {
    if source.is_nullish() {
        return Err(err(
            ErrorKind::TypeError,
            "Math.sumPrecise argument must be iterable",
        ));
    }
    with_roots(vm, |vm| {
        vm.root_temp(source);
        let iterator_atom = Atom::from_symbol(super::symbol::SYMBOL_ITERATOR);
        let method = get_property(vm, host, source, iterator_atom)?;
        if !is_callable(vm, method) {
            return Err(err(
                ErrorKind::TypeError,
                "Math.sumPrecise argument must be iterable",
            ));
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

fn math_sum_precise(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let values = sum_precise_items(vm, host, arg(args, 0))?;
    Ok(Value::from_number(math_ops::sum_precise(&values)))
}

fn install_constants(vm: &mut Vm, host: &mut BuiltinHost, math: Value) {
    for (name, value) in CONSTANTS {
        super::set_prop(vm, host, math, name, Value::from_f64(value));
    }
}

fn install_methods(vm: &mut Vm, host: &mut BuiltinHost, math: Value) {
    add_method(vm, host, math, "abs", math_abs, 1);
    add_method(vm, host, math, "acos", math_acos, 1);
    add_method(vm, host, math, "acosh", math_acosh, 1);
    add_method(vm, host, math, "asin", math_asin, 1);
    add_method(vm, host, math, "asinh", math_asinh, 1);
    add_method(vm, host, math, "atan", math_atan, 1);
    add_method(vm, host, math, "atanh", math_atanh, 1);
    add_method(vm, host, math, "atan2", math_atan2, 2);
    add_method(vm, host, math, "cbrt", math_cbrt, 1);
    add_method(vm, host, math, "ceil", math_ceil, 1);
    add_method(vm, host, math, "clz32", math_clz32, 1);
    add_method(vm, host, math, "cos", math_cos, 1);
    add_method(vm, host, math, "cosh", math_cosh, 1);
    add_method(vm, host, math, "exp", math_exp, 1);
    add_method(vm, host, math, "expm1", math_expm1, 1);
    add_method(vm, host, math, "floor", math_floor, 1);
    add_method(vm, host, math, "fround", math_fround, 1);
    add_method(vm, host, math, "f16round", math_f16round, 1);
    add_method(vm, host, math, "hypot", math_hypot, 2);
    add_method(vm, host, math, "imul", math_imul, 2);
    add_method(vm, host, math, "log", math_log, 1);
    add_method(vm, host, math, "log1p", math_log1p, 1);
    add_method(vm, host, math, "log10", math_log10, 1);
    add_method(vm, host, math, "log2", math_log2, 1);
    add_method(vm, host, math, "max", min_max::<false>, 2);
    add_method(vm, host, math, "min", min_max::<true>, 2);
    add_method(vm, host, math, "pow", math_pow, 2);
    add_method(vm, host, math, "random", math_random, 0);
    add_method(vm, host, math, "round", math_round, 1);
    add_method(vm, host, math, "sign", math_sign, 1);
    add_method(vm, host, math, "sin", math_sin, 1);
    add_method(vm, host, math, "sinh", math_sinh, 1);
    add_method(vm, host, math, "sqrt", math_sqrt, 1);
    add_method(vm, host, math, "sumPrecise", math_sum_precise, 1);
    add_method(vm, host, math, "tan", math_tan, 1);
    add_method(vm, host, math, "tanh", math_tanh, 1);
    add_method(vm, host, math, "trunc", math_trunc, 1);
}

/// Installs the `Math` object constants and functions.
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
        install_methods(vm, &mut host, math_value);
        let tag_atom = Atom::from_symbol(super::symbol::SYMBOL_TO_STRING_TAG);
        let tag = sval(vm, "Math");
        let _ = define_data(vm, math, tag_atom, tag, PropertyFlags::CONFIGURABLE);
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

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
