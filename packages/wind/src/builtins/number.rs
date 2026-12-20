// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Number constructor, statics, and prototype methods wired to `number_ops`.

use super::bigint_ops;
use super::{arg, err, number_ops, sval, with_roots, FALSE, R, TRUE};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::value::Value;
use crate::vm::{NativeFnPtr, Vm};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

struct BuiltinHost;
impl HostHooks<Vm> for BuiltinHost {}

fn bigint_f64(vm: &Vm, value: Value) -> f64 {
    value
        .as_bigint()
        .and_then(|id| vm.heap.bigint(id))
        .map_or(f64::NAN, bigint_ops::to_f64)
}

fn to_number_arg(vm: &mut Vm, value: Value) -> R<f64> {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(number_ops::string_to_number(&text));
    }
    super::to_num(vm, value)
}

fn to_integer_arg(vm: &mut Vm, value: Value) -> R<f64> {
    let number = to_number_arg(vm, value)?;
    Ok(number_ops::to_integer_or_infinity(number))
}

fn js_to_string(vm: &mut Vm, value: Value) -> R<String> {
    if let Some(number) = value.as_f64() {
        return Ok(number_ops::number_to_string(number, 10));
    }
    super::to_text(vm, value)
}

fn this_number(this: Value) -> R<f64> {
    this.as_f64().ok_or_else(|| {
        err(
            ErrorKind::TypeError,
            "Number.prototype method called on non-Number",
        )
    })
}

fn range_error(message: &'static str) -> crate::error::JsError {
    err(ErrorKind::RangeError, message)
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
) -> Value {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    super::set_prop(vm, host, target, name, native);
    set_function_metadata(vm, host, native, name, length);
    native
}

fn number_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    if args.is_empty() {
        return Ok(Value::from_i32(0));
    }
    let source = args[0];
    if let Some(number) = source.as_f64() {
        return Ok(Value::from_number(number));
    }
    if source.is_bigint() {
        return Ok(Value::from_number(bigint_f64(vm, source)));
    }
    if source.is_string() {
        let text = js_to_string(vm, source)?;
        return Ok(Value::from_number(number_ops::string_to_number(&text)));
    }
    Ok(Value::from_number(super::to_num(vm, source)?))
}

fn number_is_finite(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let finite = arg(args, 0).as_f64().is_some_and(f64::is_finite);
    Ok(if finite { TRUE } else { FALSE })
}

fn number_is_integer(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let integer = arg(args, 0)
        .as_f64()
        .is_some_and(|value| value.is_finite() && value.fract() == 0.0);
    Ok(if integer { TRUE } else { FALSE })
}

fn number_is_nan(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let nan = arg(args, 0).as_f64().is_some_and(f64::is_nan);
    Ok(if nan { TRUE } else { FALSE })
}

fn number_is_safe_integer(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let safe = arg(args, 0).as_f64().is_some_and(|value| {
        value.is_finite() && value.fract() == 0.0 && value.abs() <= MAX_SAFE_INTEGER
    });
    Ok(if safe { TRUE } else { FALSE })
}

fn number_parse_float(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text = js_to_string(vm, arg(args, 0))?;
    Ok(Value::from_number(number_ops::parse_float(&text)))
}

fn number_parse_int(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let text = js_to_string(vm, arg(args, 0))?;
    let radix = if args.len() > 1 {
        let number = to_number_arg(vm, args[1])?;
        number_ops::to_int32(number)
    } else {
        0
    };
    Ok(Value::from_number(number_ops::parse_int(&text, radix)))
}

fn number_to_string_method(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(this)?;
    let radix_arg = arg(args, 0);
    let radix = if radix_arg.is_undefined() {
        10u8
    } else {
        let radix = to_integer_arg(vm, radix_arg)?;
        if !(2.0..=36.0).contains(&radix) {
            return Err(range_error(
                "toString() radix argument must be between 2 and 36",
            ));
        }
        radix as u8
    };
    let text = number_ops::number_to_string(value, radix);
    Ok(sval(vm, &text))
}

fn number_to_fixed(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(this)?;
    let digits = to_integer_arg(vm, arg(args, 0))?;
    if !(0.0..=100.0).contains(&digits) {
        return Err(range_error(
            "toFixed() digits argument must be between 0 and 100",
        ));
    }
    let text = number_ops::to_fixed(value, digits as u32)?;
    Ok(sval(vm, &text))
}

fn number_to_exponential(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(this)?;
    let digits_arg = arg(args, 0);
    let digits = if digits_arg.is_undefined() {
        None
    } else {
        Some(to_integer_arg(vm, digits_arg)?)
    };
    let text = match digits {
        None => number_ops::to_exponential(value, None)?,
        Some(digits) => {
            if value.is_finite() && !(0.0..=100.0).contains(&digits) {
                return Err(range_error(
                    "toExponential() argument must be between 0 and 100",
                ));
            }
            let digits = if value.is_finite() { digits as u32 } else { 0 };
            number_ops::to_exponential(value, Some(digits))?
        }
    };
    Ok(sval(vm, &text))
}

fn number_to_precision(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(this)?;
    let precision_arg = arg(args, 0);
    if precision_arg.is_undefined() {
        let text = number_ops::number_to_string(value, 10);
        return Ok(sval(vm, &text));
    }
    let precision = to_integer_arg(vm, precision_arg)?;
    if !value.is_finite() {
        let text = number_ops::number_to_string(value, 10);
        return Ok(sval(vm, &text));
    }
    if !(1.0..=100.0).contains(&precision) {
        return Err(range_error(
            "toPrecision() argument must be an integer at least 1 and no greater than 100",
        ));
    }
    let text = number_ops::to_precision(value, precision as u32)?;
    Ok(sval(vm, &text))
}

fn number_value_of(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    this_number(this)?;
    Ok(this)
}

fn number_to_locale_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let value = this_number(this)?;
    let text = number_ops::number_to_string(value, 10);
    Ok(sval(vm, &text))
}

fn install_proto_methods(vm: &mut Vm, host: &mut BuiltinHost, proto: Value) {
    add_method(vm, host, proto, "toString", number_to_string_method, 1);
    add_method(vm, host, proto, "toFixed", number_to_fixed, 1);
    add_method(vm, host, proto, "toExponential", number_to_exponential, 1);
    add_method(vm, host, proto, "toPrecision", number_to_precision, 1);
    add_method(vm, host, proto, "valueOf", number_value_of, 0);
    add_method(
        vm,
        host,
        proto,
        "toLocaleString",
        number_to_locale_string,
        0,
    );
}

fn install_static_constants(vm: &mut Vm, host: &mut BuiltinHost, constructor: Value) {
    super::set_prop(
        vm,
        host,
        constructor,
        "EPSILON",
        Value::from_f64(f64::EPSILON),
    );
    super::set_prop(
        vm,
        host,
        constructor,
        "MAX_SAFE_INTEGER",
        Value::from_number(MAX_SAFE_INTEGER),
    );
    super::set_prop(
        vm,
        host,
        constructor,
        "MIN_SAFE_INTEGER",
        Value::from_number(-MAX_SAFE_INTEGER),
    );
    super::set_prop(
        vm,
        host,
        constructor,
        "MAX_VALUE",
        Value::from_f64(f64::MAX),
    );
    super::set_prop(
        vm,
        host,
        constructor,
        "MIN_VALUE",
        Value::from_f64(f64::from_bits(1)),
    );
    super::set_prop(vm, host, constructor, "NaN", Value::from_f64(f64::NAN));
    super::set_prop(
        vm,
        host,
        constructor,
        "POSITIVE_INFINITY",
        Value::from_f64(f64::INFINITY),
    );
    super::set_prop(
        vm,
        host,
        constructor,
        "NEGATIVE_INFINITY",
        Value::from_f64(f64::NEG_INFINITY),
    );
}

fn install_static_methods(vm: &mut Vm, host: &mut BuiltinHost, constructor: Value) {
    add_method(vm, host, constructor, "isFinite", number_is_finite, 1);
    add_method(vm, host, constructor, "isInteger", number_is_integer, 1);
    add_method(vm, host, constructor, "isNaN", number_is_nan, 1);
    add_method(
        vm,
        host,
        constructor,
        "isSafeInteger",
        number_is_safe_integer,
        1,
    );
    let parse_int = add_method(vm, host, constructor, "parseInt", number_parse_int, 2);
    let parse_float = add_method(vm, host, constructor, "parseFloat", number_parse_float, 1);
    let parse_int_atom = vm.atoms.intern("parseInt");
    vm.declare_global(parse_int_atom, parse_int, true);
    let parse_float_atom = vm.atoms.intern("parseFloat");
    vm.declare_global(parse_float_atom, parse_float, true);
}

/// Installs `Number` constants, statics, and prototype methods.
pub fn install_number_builtins(vm: &mut Vm, realm: &mut Realm) {
    let mut host = BuiltinHost;
    let proto = realm.intrinsics.number_proto.or(vm.intrinsics.number_proto);
    let _ = with_roots(vm, |vm| -> R<()> {
        let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, vm.intrinsics.object_proto));
        realm.intrinsics.number_proto = Some(proto);
        vm.intrinsics.number_proto = Some(proto);
        let constructor = super::ctor(vm, &mut host, "Number", number_ctor, Some(proto));
        set_function_metadata(vm, &mut host, constructor, "Number", 1);
        let proto_value = Value::from_object(proto);
        super::set_prop(vm, &mut host, proto_value, "constructor", constructor);
        install_static_constants(vm, &mut host, constructor);
        install_static_methods(vm, &mut host, constructor);
        install_proto_methods(vm, &mut host, proto_value);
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
    fn number_constants_and_static_predicates() {
        assert_eq!(eval("Number.MAX_SAFE_INTEGER"), "9007199254740991");
        assert_eq!(eval("Number.MIN_SAFE_INTEGER"), "-9007199254740991");
        assert_eq!(eval("Number.EPSILON > 0 && Number.MIN_VALUE > 0"), "true");
        assert_eq!(eval("Number.NaN !== Number.NaN"), "true");
        assert_eq!(eval("Number.MAX_VALUE > 1e308"), "true");
        assert_eq!(eval("Number.isNaN(NaN)"), "true");
        assert_eq!(eval("Number.isNaN('NaN')"), "false");
        assert_eq!(eval("Number.isFinite(1)"), "true");
        assert_eq!(eval("Number.isFinite('1')"), "false");
        assert_eq!(eval("Number.isFinite(Infinity)"), "false");
        assert_eq!(eval("Number.isInteger(2)"), "true");
        assert_eq!(eval("Number.isInteger(2.5)"), "false");
        assert_eq!(eval("Number.isInteger(-0)"), "true");
        assert_eq!(eval("Number.isSafeInteger(9007199254740991)"), "true");
        assert_eq!(eval("Number.isSafeInteger(9007199254740992)"), "false");
    }

    #[test]
    fn number_constructor_and_static_parsers() {
        assert_eq!(eval("Number()"), "0");
        assert_eq!(eval("Number('0x10')"), "16");
        assert_eq!(eval("Number('  42  ')"), "42");
        assert_eq!(eval("Number('')"), "0");
        assert_eq!(eval("Number('abc')"), "NaN");
        assert_eq!(eval("Number(true) + Number(null)"), "1");
        assert_eq!(eval("Number(undefined)"), "NaN");
        assert_eq!(eval("Number(BigInt(10))"), "10");
        assert_eq!(eval("Number.parseInt('0x10')"), "16");
        assert_eq!(eval("Number.parseInt('101', 2)"), "5");
        assert_eq!(eval("Number.parseFloat('12.5px')"), "12.5");
        assert_eq!(eval("Number.parseInt === parseInt"), "true");
        assert_eq!(eval("Number.parseFloat === parseFloat"), "true");
        assert_eq!(eval("Number.length"), "1");
        assert_eq!(eval("Number.name"), "Number");
        assert_eq!(eval("Number.prototype.constructor === Number"), "true");
    }

    #[test]
    fn number_prototype_formatting_methods() {
        assert_eq!(eval("(255).toString(16)"), "ff");
        assert_eq!(eval("(5).toString()"), "5");
        assert_eq!(eval("(1.25).toFixed(1)"), "1.3");
        assert_eq!(eval("(1234).toExponential(2)"), "1.23e+3");
        assert_eq!(eval("(1234).toExponential()"), "1.234e+3");
        assert_eq!(eval("(123.456).toPrecision(4)"), "123.5");
        assert_eq!(eval("(123.456).toPrecision()"), "123.456");
        assert_eq!(eval("(5).valueOf()"), "5");
        assert_eq!(eval("1 / (0).valueOf()"), "Infinity");
        assert_eq!(eval("(5).toLocaleString()"), "5");
        assert_eq!(eval("(NaN).toFixed(2)"), "NaN");
    }

    #[test]
    fn number_prototype_rejects_bad_receivers_and_ranges() {
        for source in [
            "(1).toString(1)",
            "(1).toString(37)",
            "(1).toString(NaN)",
            "(1).toFixed(-1)",
            "(1).toFixed(101)",
            "(1).toExponential(-1)",
            "(1).toExponential(101)",
            "(1).toPrecision(0)",
            "(1).toPrecision(101)",
        ] {
            let error = crate::eval_fresh(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::RangeError, "{source}");
        }
        for source in [
            "Number.prototype.toString.call('1')",
            "Number.prototype.valueOf.call('1')",
            "Number.prototype.toFixed.call(undefined)",
        ] {
            let error = crate::eval_fresh(source).expect_err(source);
            assert_eq!(error.kind, ErrorKind::TypeError, "{source}");
        }
        assert_eq!(eval("(NaN).toExponential(101)"), "NaN");
        assert_eq!(eval("(Infinity).toPrecision(0)"), "Infinity");
    }
}
