// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! BigInt constructor, width functions, and prototype methods wired to `bigint_ops`.

use alloc::format;

use crate::bigint::BigInt;

use super::convert::to_primitive;
use super::number::{
    BOX_TAG_BIGINT, BuiltinHost, boxed_payload, is_construct_call, set_prototype_none,
    to_integer_arg, to_radix_arg,
};
use super::{arg, bigint_ops, err, number_ops, sval, with_roots, Host, R};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::Value;
use crate::vm::Vm;

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);

fn alloc_bigint(vm: &mut Vm, value: BigInt) -> Value {
    Value::from_bigint(vm.heap.alloc_bigint(value))
}

fn bigint_from_f64(number: f64) -> R<BigInt> {
    bigint_ops::from_f64_exact(number).ok_or_else(|| {
        err(
            ErrorKind::RangeError,
            &format!(
                "The number {} cannot be converted to a BigInt because it is not an integer",
                number_ops::number_to_string(number, 10)
            ),
        )
    })
}

/// Converts a primitive to a BigInt, accepting BigInts, booleans and strings.
fn to_bigint_primitive(vm: &mut Vm, value: Value) -> R<BigInt> {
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
        let text = vm.heap.strings.try_to_rust_string_lossy(id)?;
        return bigint_ops::from_str_ecma_checked(vm, &text)?.ok_or_else(|| {
            err(
                ErrorKind::SyntaxError,
                &format!("Cannot convert {text} to a BigInt"),
            )
        });
    }
    Err(err(ErrorKind::TypeError, "cannot convert value to BigInt"))
}

fn to_bigint_value(vm: &mut Vm, host: Host<'_>, value: Value) -> R<BigInt> {
    let primitive = to_primitive(vm, host, value, false)?;
    to_bigint_primitive(vm, primitive)
}

fn bigint_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    if is_construct_call(vm, this, bigint_ctor) {
        return Err(err(ErrorKind::TypeError, "BigInt is not a constructor"));
    }
    let source = to_primitive(vm, host, arg(args, 0), false)?;
    if source.is_bigint() {
        return Ok(source);
    }
    let big = if let Some(number) = source.as_f64() {
        bigint_from_f64(number)?
    } else {
        to_bigint_primitive(vm, source)?
    };
    Ok(alloc_bigint(vm, big))
}

fn parse_as_n_args(vm: &mut Vm, host: Host<'_>, args: &[Value]) -> R<(u32, BigInt)> {
    let bits = to_integer_arg(vm, host, arg(args, 0))?;
    if !(0.0..=MAX_SAFE_INTEGER).contains(&bits) {
        return Err(err(
            ErrorKind::RangeError,
            "BigInt.asIntN bits must be between 0 and 2^53-1",
        ));
    }
    let width = bits.min(f64::from(u32::MAX)) as u32;
    let value = to_bigint_value(vm, host, arg(args, 1))?;
    Ok((width, value))
}

fn bigint_as_int_n(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    wrap_as_n(vm, host, args, true)
}

fn bigint_as_uint_n(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    wrap_as_n(vm, host, args, false)
}

fn wrap_as_n(vm: &mut Vm, host: Host<'_>, args: &[Value], signed: bool) -> R<Value> {
    let (width, value) = parse_as_n_args(vm, host, args)?;
    let result = if signed {
        bigint_ops::as_int_n(width, &value)?
    } else {
        bigint_ops::as_uint_n(width, &value)?
    };
    Ok(alloc_bigint(vm, result))
}

fn boxed_bigint(vm: &Vm, value: Value) -> Option<BigInt> {
    let payload = boxed_payload(vm, value, BOX_TAG_BIGINT)?;
    vm.heap.bigint(payload.as_bigint()?).cloned()
}

fn this_bigint(vm: &Vm, this: Value) -> R<BigInt> {
    if let Some(id) = this.as_bigint() {
        return vm
            .heap
            .bigint(id)
            .cloned()
            .ok_or_else(|| err(ErrorKind::TypeError, "invalid BigInt value"));
    }
    boxed_bigint(vm, this).ok_or_else(|| {
        err(
            ErrorKind::TypeError,
            "BigInt.prototype method called on non-BigInt",
        )
    })
}

fn bigint_to_string_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_bigint(vm, this)?;
    let radix = to_radix_arg(vm, host, arg(args, 0))?;
    vm.charge_work(bigint_ops::format_work(&value, radix))?;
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
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_bigint(vm, this)?;
    let bigint = if this.as_bigint().is_some() {
        this
    } else {
        let id = vm.heap.alloc_bigint(value);
        Value::from_bigint(id)
    };
    crate::builtins::locale_number::format_with_intl_number_format(vm, host, bigint, args)
}

/// Installs the `BigInt` constructor, `asIntN`/`asUintN`, and prototype methods.
#[optimize(size)]
#[inline(never)]
pub fn install_bigint_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let mut host = BuiltinHost;
    let proto = intrinsics.bigint_proto.or(vm.intrinsics.bigint_proto);
    let _ = with_roots(vm, |vm| -> R<()> {
        let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, vm.intrinsics.object_proto));
        intrinsics.bigint_proto = Some(proto);
        vm.intrinsics.bigint_proto = Some(proto);
        let constructor = super::ctor(vm, &mut host, "BigInt", bigint_ctor, Some(proto));
        let proto_value = Value::from_object(proto);
        set_prototype_none(vm, constructor, proto_value);
        // `normalize_native_metadata` treats every native named BigInt as
        // non-constructible, but the spec makes `new BigInt()` a constructible
        // call that throws inside the constructor.
        if let Some(id) = constructor.as_object()
            && let Some(pos) = vm
                .native_objects
                .iter()
                .position(|value| value.as_object() == Some(id))
        {
            vm.native_objects.swap_remove(pos);
        }
        let ctor_atom = crate::atom::Atom::CONSTRUCTOR;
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
    use alloc::string::String;

    fn eval(source: &str) -> String {
        crate::eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn expect_error(source: &str, kind: ErrorKind) {
        let error = crate::eval_fresh(source).expect_err(source);
        assert_eq!(error.kind, kind, "{source}");
    }

    #[test]
    fn bitwise_not_uses_to_numeric() {
        let rows: &[(&str, &str)] = &[
            ("String(~Object(1n))", "-2"),
            ("(~Object(1n) === -2n)", "true"),
            ("(~{valueOf: function(){ return 5n }}) === -6n", "true"),
            ("(~{toString: function(){ return 1n }}) === -2n", "true"),
            (
                "(~{ [Symbol.toPrimitive]: function(){ return 1n }, valueOf: function(){ throw new Error(\"x\") }, toString: function(){ throw new Error(\"x\") } }) === -2n",
                "true",
            ),
            ("~Object(5)", "-6"),
            ("~5", "-6"),
            ("~\"5\"", "-6"),
            (
                "try { var s = Symbol(); ~s } catch (e) { e.constructor.name }",
                "TypeError",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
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

    #[test]
    fn bigint_to_string_charges_quadratic_work_before_converting() {
        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("var big = (1n << 65536n) - 1n; 0")
            .expect("setup");
        engine.realm_mut().vm.reset_fuel(1_000);
        let error = engine.eval_script("big.toString(3)").expect_err("fuel");
        assert_eq!(error.kind, ErrorKind::InternalError);
        assert_eq!(error.message, crate::vm::FUEL_EXHAUSTED_MESSAGE);
        assert_eq!(engine.realm().vm.fuel, 0);
        engine.realm_mut().vm.reset_fuel(u64::MAX);
        assert_eq!(eval("(1n << 64n).toString(3).length > 0"), "true");
        assert_eq!(eval("(255n).toString(16)"), "ff");
        assert_eq!(
            eval("(12345678901234567890n).toString(10)"),
            "12345678901234567890"
        );
    }
}
