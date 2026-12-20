// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Math constants and functions wired to the ES2025 `math_ops` kernels.

use core::f64::consts::{E, FRAC_1_SQRT_2, LN_10, LN_2, LOG10_E, LOG2_E, PI, SQRT_2};

use super::{arg, err, math_ops, number_ops, sval, with_roots, R};
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::{ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm};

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

fn to_number_arg(vm: &mut Vm, value: Value) -> R<f64> {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(number_ops::string_to_number(&text));
    }
    super::to_num(vm, value)
}

fn collect_numbers(vm: &mut Vm, args: &[Value]) -> R<Vec<f64>> {
    let mut values = Vec::with_capacity(args.len());
    for &value in args {
        values.push(to_number_arg(vm, value)?);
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
                _host: &mut dyn HostHooks<Vm>,
                _this: Value,
                args: &[Value],
            ) -> R<Value> {
                let value = to_number_arg(vm, arg(args, 0))?;
                Ok(Value::from_number(math_ops::$kernel(value)))
            }
        )*
    };
}

unary_math!(
    abs => math_abs,
    acos => math_acos,
    acosh => math_acosh,
    asin => math_asin,
    asinh => math_asinh,
    atan => math_atan,
    atanh => math_atanh,
    cbrt => math_cbrt,
    ceil => math_ceil,
    cos => math_cos,
    cosh => math_cosh,
    exp => math_exp,
    expm1 => math_expm1,
    floor => math_floor,
    fround => math_fround,
    f16round => math_f16round,
    log => math_log,
    log1p => math_log1p,
    log10 => math_log10,
    log2 => math_log2,
    round => math_round,
    sign => math_sign,
    sin => math_sin,
    sinh => math_sinh,
    sqrt => math_sqrt,
    tan => math_tan,
    tanh => math_tanh,
    trunc => math_trunc,
);

fn math_atan2(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let y = to_number_arg(vm, arg(args, 0))?;
    let x = to_number_arg(vm, arg(args, 1))?;
    Ok(Value::from_number(math_ops::atan2(y, x)))
}

fn math_clz32(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let number = to_number_arg(vm, arg(args, 0))?;
    let bits = number_ops::to_uint32(number);
    Ok(Value::from_i32(math_ops::clz32(bits) as i32))
}

fn math_hypot(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let values = collect_numbers(vm, args)?;
    Ok(Value::from_number(math_ops::hypot(&values)))
}

fn math_imul(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let left = number_ops::to_int32(to_number_arg(vm, arg(args, 0))?);
    let right = number_ops::to_int32(to_number_arg(vm, arg(args, 1))?);
    Ok(Value::from_i32(math_ops::imul(left, right)))
}

fn math_max(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let values = collect_numbers(vm, args)?;
    Ok(Value::from_number(math_ops::max(&values)))
}

fn math_min(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let values = collect_numbers(vm, args)?;
    Ok(Value::from_number(math_ops::min(&values)))
}

fn math_pow(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, _this: Value, args: &[Value]) -> R<Value> {
    let base = to_number_arg(vm, arg(args, 0))?;
    let exponent = to_number_arg(vm, arg(args, 1))?;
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

fn sum_precise_items(vm: &Vm, source: Value) -> R<Vec<f64>> {
    if let Some(id) = source.as_string() {
        if vm.heap.strings.is_empty(id) {
            return Ok(Vec::new());
        }
        return Err(err(
            ErrorKind::TypeError,
            "Math.sumPrecise elements must be numbers",
        ));
    }
    let Some(id) = source.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            "Math.sumPrecise argument must be iterable",
        ));
    };
    let iterable = vm.heap.kind_of(id) == ObjectKind::Array || vm.heap.elements_of(id).is_some();
    if !iterable {
        return Err(err(
            ErrorKind::TypeError,
            "Math.sumPrecise argument must be iterable",
        ));
    }
    let length = super::array_len(vm, id);
    let mut values = Vec::with_capacity(length as usize);
    let mut index = 0u32;
    while index < length {
        let value = super::array_get(vm, id, index);
        let Some(number) = value.as_f64() else {
            return Err(err(
                ErrorKind::TypeError,
                "Math.sumPrecise elements must be numbers",
            ));
        };
        values.push(number);
        index += 1;
    }
    Ok(values)
}

fn math_sum_precise(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let values = sum_precise_items(vm, arg(args, 0))?;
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
    add_method(vm, host, math, "max", math_max, 2);
    add_method(vm, host, math, "min", math_min, 2);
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
pub fn install_math_builtins(vm: &mut Vm, realm: &mut Realm) {
    let mut host = BuiltinHost;
    let math_atom = vm.atoms.intern("Math");
    let existing = vm.global_binding(math_atom).map(|binding| binding.value);
    let object_proto = realm.intrinsics.object_proto.or(vm.intrinsics.object_proto);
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
