// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInt constructor, width functions, and prototype methods wired to `bigint_ops`.

use num_bigint::BigInt;

use super::{arg, bigint_ops, err, number_ops, sval, with_roots, R};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::ObjectKind;
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const BOX_TAG_BIGINT: u32 = 0x4b53_6205;
const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

struct BuiltinHost;
impl HostHooks<Vm> for BuiltinHost {}

fn range_error(message: &'static str) -> crate::error::JsError {
    err(ErrorKind::RangeError, message)
}

fn to_number_arg(vm: &mut Vm, value: Value) -> R<f64> {
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return Ok(number_ops::string_to_number(&text));
    }
    super::to_num(vm, value)
}

fn to_primitive_number(vm: &mut Vm, value: Value) -> R<Value> {
    if !value.is_object() {
        return Ok(value);
    }
    let base = vm.enter_roots();
    vm.root_temp(value);
    let result = to_primitive_number_object(vm, value);
    vm.exit_roots(base);
    result
}

fn to_primitive_number_object(vm: &mut Vm, value: Value) -> R<Value> {
    let mut host = BuiltinHost;
    let key = Atom::from_symbol(super::symbol::SYMBOL_TO_PRIMITIVE);
    let exotic = get_property(vm, &mut host, value, key)?;
    if !exotic.is_nullish() {
        if !super::object::is_callable(vm, exotic) {
            return Err(err(ErrorKind::TypeError, "toPrimitive is not a function"));
        }
        let hint = sval(vm, "number");
        let result = vm.call_value(exotic, value, &[hint], &mut host)?;
        if result.is_object() {
            return Err(err(
                ErrorKind::TypeError,
                "Cannot convert object to primitive value",
            ));
        }
        return Ok(result);
    }
    for name in ["valueOf", "toString"] {
        let atom = vm.atoms.intern(name);
        let method = get_property(vm, &mut host, value, atom)?;
        if !super::object::is_callable(vm, method) {
            continue;
        }
        let result = vm.call_value(method, value, &[], &mut host)?;
        if !result.is_object() {
            return Ok(result);
        }
    }
    Err(err(
        ErrorKind::TypeError,
        "Cannot convert object to primitive value",
    ))
}

fn alloc_bigint(vm: &mut Vm, value: BigInt) -> Value {
    Value::from_bigint(vm.heap.alloc_bigint(value))
}

fn bigint_from_f64(number: f64) -> R<BigInt> {
    if !number.is_finite() || number.fract() != 0.0 {
        return Err(range_error("cannot convert a non-integer to BigInt"));
    }
    if number == 0.0 {
        return Ok(BigInt::ZERO);
    }
    let bits = number.to_bits();
    let negative = bits >> 63 != 0;
    let exponent_field = ((bits >> 52) & 0x7ff) as i32;
    let fraction = bits & ((1u64 << 52) - 1);
    let significand = fraction | (1u64 << 52);
    let exponent = exponent_field - 1075;
    let magnitude = if exponent >= 0 {
        BigInt::from(significand) << exponent as u32
    } else {
        let shift = (-exponent) as u32;
        BigInt::from(significand >> shift)
    };
    Ok(if negative { -magnitude } else { magnitude })
}

fn to_bigint_primitive(vm: &Vm, value: Value) -> R<BigInt> {
    if let Some(id) = value.as_bigint() {
        return vm
            .heap
            .bigint(id)
            .cloned()
            .ok_or_else(|| err(ErrorKind::TypeError, "invalid BigInt value"));
    }
    if value.is_bool() {
        let integer = if super::to_bool(vm, value) { 1 } else { 0 };
        return Ok(BigInt::from(integer));
    }
    if let Some(id) = value.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        return bigint_ops::from_str_ecma(&text)
            .ok_or_else(|| err(ErrorKind::SyntaxError, "invalid BigInt string"));
    }
    Err(err(ErrorKind::TypeError, "cannot convert value to BigInt"))
}

fn to_bigint_value(vm: &mut Vm, value: Value) -> R<BigInt> {
    let primitive = to_primitive_number(vm, value)?;
    to_bigint_primitive(vm, primitive)
}

fn to_index_arg(vm: &mut Vm, value: Value) -> R<f64> {
    let number = to_number_arg(vm, value)?;
    Ok(number_ops::to_integer_or_infinity(number))
}

fn is_bigint_construct(vm: &Vm, this: Value) -> bool {
    let Some(id) = this.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| core::ptr::fn_addr_eq(native.func, bigint_ctor as NativeFnPtr))
}

fn bigint_ctor(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if is_bigint_construct(vm, this) {
        return Err(err(ErrorKind::TypeError, "BigInt is not a constructor"));
    }
    let source = to_primitive_number(vm, arg(args, 0))?;
    if source.is_bigint() {
        return Ok(source);
    }
    let big = if source.is_bool() {
        BigInt::from(if super::to_bool(vm, source) { 1 } else { 0 })
    } else if let Some(id) = source.as_string() {
        let text = vm.heap.strings.to_rust_string_lossy(id);
        bigint_ops::from_str_ecma(&text)
            .ok_or_else(|| err(ErrorKind::SyntaxError, "invalid BigInt string"))?
    } else if let Some(number) = source.as_f64() {
        bigint_from_f64(number)?
    } else {
        return Err(err(ErrorKind::TypeError, "cannot convert value to BigInt"));
    };
    Ok(alloc_bigint(vm, big))
}

fn parse_as_n_args(vm: &mut Vm, args: &[Value]) -> R<(u32, BigInt)> {
    let bits = to_index_arg(vm, arg(args, 0))?;
    if !(0.0..=MAX_SAFE_INTEGER).contains(&bits) {
        return Err(range_error(
            "BigInt.asIntN bits must be between 0 and 2^53-1",
        ));
    }
    let width = bits.min(f64::from(u32::MAX)) as u32;
    let value = to_bigint_value(vm, arg(args, 1))?;
    Ok((width, value))
}

fn bigint_as_int_n(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let (width, value) = parse_as_n_args(vm, args)?;
    let result = bigint_ops::as_int_n(width, &value)?;
    Ok(alloc_bigint(vm, result))
}

fn bigint_as_uint_n(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let (width, value) = parse_as_n_args(vm, args)?;
    let result = bigint_ops::as_uint_n(width, &value)?;
    Ok(alloc_bigint(vm, result))
}

fn boxed_bigint(vm: &Vm, value: Value) -> Option<BigInt> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary
        || header.shape != ShapeId::DICT
        || header.aux_u32 != BOX_TAG_BIGINT
    {
        return None;
    }
    let payload = vm.heap.get_inline(id, 0)?;
    let bigint_id = payload.as_bigint()?;
    vm.heap.bigint(bigint_id).cloned()
}

fn this_bigint(vm: &Vm, this: Value) -> R<BigInt> {
    if let Some(id) = this.as_bigint() {
        return vm
            .heap
            .bigint(id)
            .cloned()
            .ok_or_else(|| err(ErrorKind::TypeError, "invalid BigInt value"));
    }
    if let Some(big) = boxed_bigint(vm, this) {
        return Ok(big);
    }
    Err(err(
        ErrorKind::TypeError,
        "BigInt.prototype method called on non-BigInt",
    ))
}

fn bigint_to_string_method(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_bigint(vm, this)?;
    let radix_arg = arg(args, 0);
    let radix = if radix_arg.is_undefined() {
        10u8
    } else {
        let number = to_number_arg(vm, radix_arg)?;
        let radix = number_ops::to_integer_or_infinity(number);
        if !(2.0..=36.0).contains(&radix) {
            return Err(range_error(
                "toString() radix argument must be between 2 and 36",
            ));
        }
        radix as u8
    };
    let text = bigint_ops::to_string_radix(&value, radix)?;
    Ok(sval(vm, &text))
}

fn bigint_value_of(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let value = this_bigint(vm, this)?;
    Ok(alloc_bigint(vm, value))
}

fn bigint_to_locale_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let value = this_bigint(vm, this)?;
    let text = bigint_ops::to_string_radix(&value, 10)?;
    Ok(sval(vm, &text))
}

/// Installs the `BigInt` constructor, `asIntN`/`asUintN`, and prototype methods.
pub fn install_bigint_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let mut host = BuiltinHost;
    let proto = intrinsics.bigint_proto.or(vm.intrinsics.bigint_proto);
    let _ = with_roots(vm, |vm| -> R<()> {
        let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, vm.intrinsics.object_proto));
        intrinsics.bigint_proto = Some(proto);
        vm.intrinsics.bigint_proto = Some(proto);
        let constructor = super::ctor(vm, &mut host, "BigInt", bigint_ctor, Some(proto));
        let proto_value = Value::from_object(proto);
        if let Some(id) = constructor.as_object() {
            let prototype_atom = vm.atoms.intern("prototype");
            let _ = super::object::define_data(
                vm,
                id,
                prototype_atom,
                proto_value,
                PropertyFlags::NONE,
            );
            // `normalize_native_metadata` treats every native named BigInt as
            // non-constructible, but the spec makes `new BigInt()` a
            // constructible call that throws inside the constructor.
            if let Some(pos) = vm
                .native_objects
                .iter()
                .position(|value| value.as_object() == Some(id))
            {
                vm.native_objects.swap_remove(pos);
            }
        }
        let ctor_atom = vm.atoms.intern("constructor");
        let _ = super::object::define_data(vm, proto, ctor_atom, constructor, METHOD_FLAGS);
        super::method(vm, &mut host, constructor, "asIntN", bigint_as_int_n);
        super::method(vm, &mut host, constructor, "asUintN", bigint_as_uint_n);
        super::method(
            vm,
            &mut host,
            proto_value,
            "toString",
            bigint_to_string_method,
        );
        super::method(vm, &mut host, proto_value, "valueOf", bigint_value_of);
        super::method(
            vm,
            &mut host,
            proto_value,
            "toLocaleString",
            bigint_to_locale_string,
        );
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn expect_error(source: &str, kind: ErrorKind) {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, kind, "{source}");
    }

    #[test]
    fn bigint_constructor_conversions_are_exact() {
        assert_eq!(eval("typeof BigInt(1)"), "bigint");
        assert_eq!(eval("BigInt(42)"), "42");
        assert_eq!(eval("BigInt('  0x2A  ')"), "42");
        assert_eq!(eval("BigInt('')"), "0");
        assert_eq!(eval("BigInt('   ')"), "0");
        assert_eq!(eval("BigInt(true)"), "1");
        assert_eq!(eval("BigInt(false)"), "0");
        assert_eq!(eval("BigInt(-0)"), "0");
        assert_eq!(eval("BigInt(9007199254740992)"), "9007199254740992");
        assert_eq!(eval("BigInt(1e30)"), "1000000000000000019884624838656");
        assert_eq!(eval("BigInt('10') + BigInt(5)"), "15");
        assert_eq!(eval("BigInt(BigInt(7))"), "7");
        assert_eq!(
            eval("BigInt({ valueOf() { return 44; }, toString() { throw new Error('x'); } })"),
            "44"
        );
        assert_eq!(eval("BigInt.length"), "1");
        assert_eq!(eval("BigInt.name"), "BigInt");
        assert_eq!(eval("BigInt.prototype.constructor === BigInt"), "true");
        for source in ["BigInt(0.5)", "BigInt(NaN)", "BigInt(Infinity)"] {
            expect_error(source, ErrorKind::RangeError);
        }
        for source in ["BigInt('nope')", "BigInt('1.5')"] {
            expect_error(source, ErrorKind::SyntaxError);
        }
        for source in ["BigInt(null)", "BigInt(undefined)", "new BigInt(1)"] {
            expect_error(source, ErrorKind::TypeError);
        }
    }

    #[test]
    fn bigint_width_functions_match_ecma() {
        assert_eq!(eval("BigInt.asIntN(8, BigInt(255))"), "-1");
        assert_eq!(eval("BigInt.asIntN(8, BigInt(127))"), "127");
        assert_eq!(eval("BigInt.asIntN(8, BigInt(128))"), "-128");
        assert_eq!(eval("BigInt.asIntN(0, BigInt(1))"), "0");
        assert_eq!(eval("BigInt.asIntN(NaN, BigInt(1))"), "0");
        assert_eq!(eval("BigInt.asIntN(8, true)"), "1");
        assert_eq!(eval("BigInt.asIntN(8, false)"), "0");
        assert_eq!(eval("BigInt.asIntN(8, '1')"), "1");
        assert_eq!(eval("BigInt.asIntN(8, [1])"), "1");
        assert_eq!(eval("BigInt.asIntN(9007199254740991, BigInt(5))"), "5");
        assert_eq!(eval("BigInt.asUintN(8, BigInt(-1))"), "255");
        assert_eq!(
            eval("BigInt.asUintN(64, BigInt(-1))"),
            "18446744073709551615"
        );
        assert_eq!(eval("BigInt.asUintN(0, BigInt(-1))"), "0");
        assert_eq!(eval("BigInt.asUintN(8, true)"), "1");
        assert_eq!(eval("BigInt.asIntN.length"), "2");
        assert_eq!(eval("BigInt.asUintN.length"), "2");
        for source in [
            "BigInt.asIntN(-1, BigInt(1))",
            "BigInt.asIntN(9007199254740992, BigInt(1))",
            "BigInt.asIntN(Infinity, BigInt(1))",
            "BigInt.asUintN(-1, BigInt(1))",
        ] {
            expect_error(source, ErrorKind::RangeError);
        }
        for source in ["BigInt.asIntN(8, 1)", "BigInt.asUintN(8, 1)"] {
            expect_error(source, ErrorKind::TypeError);
        }
    }

    #[test]
    fn bigint_prototype_methods_convert_and_reject() {
        assert_eq!(
            eval("BigInt.prototype.toString.call(BigInt(255), 16)"),
            "ff"
        );
        assert_eq!(
            eval("BigInt.prototype.toString.call(BigInt(-255), 36)"),
            "-73"
        );
        assert_eq!(eval("BigInt.prototype.toString.call(BigInt(10))"), "10");
        assert_eq!(
            eval("BigInt.prototype.toString.call(BigInt(10), 2)"),
            "1010"
        );
        assert_eq!(eval("BigInt.prototype.valueOf.call(BigInt(-42))"), "-42");
        assert_eq!(eval("BigInt.prototype.valueOf.call(Object(0n))"), "0");
        assert_eq!(
            eval("BigInt.prototype.toLocaleString.call(BigInt(123))"),
            "123"
        );
        assert_eq!(eval("BigInt.prototype.toString.length"), "0");
        assert_eq!(eval("BigInt.prototype.valueOf.length"), "0");
        for source in [
            "BigInt.prototype.toString.call(BigInt(2), 1)",
            "BigInt.prototype.toString.call(BigInt(2), 37)",
            "BigInt.prototype.toString.call(BigInt(2), NaN)",
        ] {
            expect_error(source, ErrorKind::RangeError);
        }
        for source in [
            "BigInt.prototype.toString.call('1')",
            "BigInt.prototype.toString.call(1)",
            "BigInt.prototype.valueOf.call(1)",
            "BigInt.prototype.toLocaleString.call(1)",
        ] {
            expect_error(source, ErrorKind::TypeError);
        }
    }

    #[test]
    fn bigint_updates_preserve_bigint_and_mixed_add_throws() {
        assert_eq!(eval("let i = 1n; i++; i"), "2");
        assert_eq!(eval("let j = 2n; --j"), "1");
        assert_eq!(
            eval(
                "(() => { let acc = 1n; for (let i = 2n; i <= 5n; i++) acc *= i; return acc; })()"
            ),
            "120"
        );
        expect_error("1n + 1", ErrorKind::TypeError);
    }
}
