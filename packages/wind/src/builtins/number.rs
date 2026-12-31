// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Number constructor, statics, and prototype methods wired to `number_ops`.

use super::bigint_ops;
use super::boxed_string::make_string_wrapper;
use super::meta::{self, MethodSpec};
use super::object::{b, define_data};
use super::{Host, arg, err, number_ops, sval, with_roots, R};
use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjHeader, ObjectKind};
use crate::host::HostHooks;
use crate::platform::math;
use crate::realm::Intrinsics;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, StringId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
/// Hidden tag for a boxed `String` object.
pub(crate) const BOX_TAG_STRING: u32 = 0x4b53_6201;
const BOX_TAG_NUMBER: u32 = 0x4b53_6202;
const BOX_TAG_BOOLEAN: u32 = 0x4b53_6203;
const BOX_TAG_SYMBOL: u32 = 0x4b53_6204;
pub(super) const BOX_TAG_BIGINT: u32 = 0x4b53_6205;
/// Whether the tag of an object can mark it as a boxed value. Other kinds of objects use the
/// same field for something else.
pub(super) fn may_be_boxed(header: ObjHeader) -> bool {
    matches!(header.kind, ObjectKind::Ordinary | ObjectKind::BoxedString)
        && header.shape == ShapeId::DICT
}
/// Returns the boxed-wrapper tag name for Object.prototype.toString.
pub(crate) fn boxed_tag_name(vm: &Vm, id: ObjectId) -> Option<&'static str> {
    let header = vm.heap.header(id);
    if !may_be_boxed(header) {
        return None;
    }
    match header.aux_u32 {
        BOX_TAG_STRING => Some("String"),
        BOX_TAG_NUMBER => Some("Number"),
        BOX_TAG_BOOLEAN => Some("Boolean"),
        _ => None,
    }
}
/// Boxes one primitive into a dictionary object with a hidden GC-visible slot.
pub(super) fn boxed_wrapper(
    vm: &mut Vm,
    proto: Option<ObjectId>,
    tag: u32,
    payload: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(payload);
        let id = super::fresh_object(
            vm,
            crate::heap::ObjectKind::Ordinary,
            crate::heap::SlabClass::Class1,
            ShapeId::DICT,
            proto,
        );
        let dict_raw = vm.heap.alloc_dict(DictObject::new()).raw();
        let mut header = vm.heap.header(id);
        header.aux = dict_raw;
        header.aux_u32 = tag;
        vm.heap.set_header(id, &header);
        let value = Value::from_object(id);
        vm.root_temp(value);
        vm.heap.set_inline(id, 0, payload);
        Ok(value)
    })
}
pub(super) fn boxed_payload(vm: &Vm, value: Value, tag: u32) -> Option<Value> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if !may_be_boxed(header) || header.aux_u32 != tag {
        return None;
    }
    vm.heap.get_inline(id, 0)
}
/// Defines `constructor.prototype` with the spec's read-only attributes.
#[optimize(size)]
pub(super) fn set_prototype_none(vm: &mut Vm, constructor: Value, proto: Value) {
    if let Some(id) = constructor.as_object() {
        let _ = define_data(vm, id, Atom::PROTOTYPE, proto, PropertyFlags::NONE);
    }
}
/// Tags a prototype as a boxed value. The payload takes a slot of the object itself, so none
/// of its properties may live there.
#[optimize(size)]
pub(crate) fn mark_boxed_prototype(vm: &mut Vm, proto: ObjectId, tag: u32, payload: Value) {
    let _ = crate::builtins::reflect::ensure_dict(vm, proto);
    let mut header = vm.heap.header(proto);
    header.aux_u32 = tag;
    vm.heap.set_header(proto, &header);
    let _ = vm.heap.set_inline(proto, 0, payload);
}
/// Returns the boxed string when `value` is a `String` wrapper object.
pub(crate) fn boxed_string_id(vm: &Vm, value: Value) -> Option<StringId> {
    boxed_payload(vm, value, BOX_TAG_STRING).and_then(Value::as_string)
}
/// Returns the boxed number when `value` is a `Number` wrapper object.
pub(crate) fn boxed_number_value(vm: &Vm, value: Value) -> Option<f64> {
    boxed_payload(vm, value, BOX_TAG_NUMBER).and_then(Value::as_f64)
}
/// Returns the boxed boolean when `value` is a `Boolean` wrapper object.
pub(crate) fn boxed_boolean_value(vm: &Vm, value: Value) -> Option<bool> {
    boxed_payload(vm, value, BOX_TAG_BOOLEAN).and_then(Value::as_bool)
}
/// Detects a native constructor invocation where `this` is the callee itself.
pub(crate) fn is_construct_call(vm: &Vm, this: Value, func: NativeFnPtr) -> bool {
    let Some(id) = this.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != crate::heap::ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| core::ptr::fn_addr_eq(native.func, func))
}
/// Resolves `newTarget.prototype`, falling back to the intrinsic prototype.
pub(crate) fn new_target_prototype(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    fallback: Option<ObjectId>,
) -> R<Option<ObjectId>> {
    if let Some(id) = this.as_object()
        && let Some(proto) = crate::vm::constructor_prototype(vm, id)
    {
        return Ok(proto.or(fallback));
    }
    let atom = Atom::PROTOTYPE;
    let value = get_property(vm, host, this, atom)?;
    Ok(value.as_object().or(fallback))
}
fn boolean_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let flag = super::to_bool(vm, arg(args, 0));
    if is_construct_call(vm, this, boolean_ctor) {
        let proto = new_target_prototype(vm, host, this, vm.intrinsics.boolean_proto)?;
        return boxed_wrapper(vm, proto, BOX_TAG_BOOLEAN, b(flag));
    }
    Ok(b(flag))
}
fn this_boolean(vm: &Vm, this: Value) -> R<bool> {
    this.as_bool()
        .or_else(|| boxed_boolean_value(vm, this))
        .ok_or_else(|| {
            err(
                ErrorKind::TypeError,
                "Boolean.prototype method called on non-Boolean",
            )
        })
}
fn boolean_value_of(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(b(this_boolean(vm, this)?))
}
fn boolean_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(sval(
        vm,
        if this_boolean(vm, this)? {
            "true"
        } else {
            "false"
        },
    ))
}
/// Installs the `Boolean` constructor, prototype methods, and boxed prototype.
#[optimize(size)]
#[inline(never)]
pub(crate) fn install_boolean_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
    let Some(proto) = vm.intrinsics.boolean_proto else {
        return Ok(());
    };
    let ctor_atom = Atom::CONSTRUCTOR;
    let value = super::ctor(vm, host, "Boolean", boolean_ctor, Some(proto));
    let proto_value = Value::from_object(proto);
    set_prototype_none(vm, value, proto_value);
    let method_flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    let _ = crate::builtins::object::define_data(vm, proto, ctor_atom, value, method_flags);
    crate::builtins::object::add_method(vm, proto_value, "toString", boolean_to_string, 0);
    crate::builtins::object::add_method(vm, proto_value, "valueOf", boolean_value_of, 0);
    mark_boxed_prototype(vm, proto, BOX_TAG_BOOLEAN, b(false));
    Ok(())
}
/// Converts one primitive value into its boxed wrapper object.
pub(crate) fn box_primitive(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>, source: Value) -> R<Value> {
    if let Some(id) = source.as_string() {
        return make_string_wrapper(vm, vm.intrinsics.string_proto, id);
    }
    if let Some(number) = source.as_f64() {
        let payload = Value::from_number(number);
        return boxed_wrapper(vm, vm.intrinsics.number_proto, BOX_TAG_NUMBER, payload);
    }
    if let Some(flag) = source.as_bool() {
        return boxed_wrapper(vm, vm.intrinsics.boolean_proto, BOX_TAG_BOOLEAN, b(flag));
    }
    if let Some(symbol) = source.as_symbol() {
        return boxed_wrapper(
            vm,
            vm.intrinsics.symbol_proto,
            BOX_TAG_SYMBOL,
            Value::from_symbol(symbol),
        );
    }
    if let Some(id) = source.as_bigint() {
        let payload = Value::from_bigint(id);
        return boxed_wrapper(vm, vm.intrinsics.bigint_proto, BOX_TAG_BIGINT, payload);
    }
    Ok(Value::UNDEFINED)
}

pub(super) struct BuiltinHost;
impl HostHooks<Vm> for BuiltinHost {
    #[cfg(any(test, debug_assertions))]
    fn is_stand_in(&self) -> bool {
        true
    }
}

/// Converts an argument to a number, with the common number case inlined.
#[inline(always)]
pub(crate) fn to_number_arg(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    match value.as_f64() {
        Some(number) => Ok(number),
        None => to_number_arg_slow(vm, host, value),
    }
}

#[cold]
#[inline(never)]
fn to_number_arg_slow(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    super::to_num(vm, host, value)
}

pub(crate) fn to_integer_arg(vm: &mut Vm, host: Host<'_>, value: Value) -> R<f64> {
    let number = to_number_arg(vm, host, value)?;
    Ok(number_ops::to_integer_or_infinity(number))
}

/// Reads the `toString` radix argument, defaulting to ten and rejecting out-of-range values.
pub(crate) fn to_radix_arg(vm: &mut Vm, host: Host<'_>, value: Value) -> R<u8> {
    if value.is_undefined() {
        return Ok(10);
    }
    let radix = to_integer_arg(vm, host, value)?;
    if !(2.0..=36.0).contains(&radix) {
        return Err(err(
            ErrorKind::RangeError,
            "toString() radix argument must be between 2 and 36",
        ));
    }
    Ok(radix as u8)
}

/// Which formatting method a digit count belongs to, with its lowest allowed value.
enum DigitRange {
    Fixed,
    Exponential,
    Precision,
}

/// Fails with the method's RangeError when a digit count is outside its inclusive range.
fn check_digits(digits: f64, kind: DigitRange) -> R<()> {
    let (min, message) = match kind {
        DigitRange::Fixed => (0.0, "toFixed() digits argument must be between 0 and 100"),
        DigitRange::Exponential => (0.0, "toExponential() argument must be between 0 and 100"),
        DigitRange::Precision => (1.0, "toPrecision() argument must be between 1 and 100"),
    };
    if (min..=100.0).contains(&digits) {
        Ok(())
    } else {
        Err(err(ErrorKind::RangeError, message))
    }
}

fn this_number(vm: &Vm, this: Value) -> R<f64> {
    this.as_f64()
        .or_else(|| boxed_number_value(vm, this))
        .ok_or_else(|| {
            err(
                ErrorKind::TypeError,
                "Number.prototype method called on non-Number",
            )
        })
}

#[cfg(not(feature = "local-number-formatters"))]
fn host_number_builtin(
    vm: &mut Vm,
    host: Host<'_>,
    key: &str,
    value: f64,
    args: &[Value],
) -> R<Value> {
    host.host_call_builtin(vm, "Number", key, Value::from_number(value), args)
        .unwrap_or_else(|| {
            Err(err(
                ErrorKind::TypeError,
                "Number formatting requires a host",
            ))
        })
}

fn number_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let number = match args.first() {
        None => 0.0,
        Some(&source) => match source.as_f64() {
            Some(number) => number,
            None if source.is_bigint() => source
                .as_bigint()
                .and_then(|id| vm.heap.bigint(id))
                .map_or(f64::NAN, bigint_ops::to_f64),
            None => super::to_num(vm, host, source)?,
        },
    };
    if is_construct_call(vm, this, number_ctor) {
        let proto = new_target_prototype(vm, host, this, vm.intrinsics.number_proto)?;
        let payload = Value::from_number(number);
        return boxed_wrapper(vm, proto, BOX_TAG_NUMBER, payload);
    }
    Ok(Value::from_number(number))
}

fn number_is_predicate(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
    magic: u16,
) -> R<Value> {
    let value = arg(args, 0);
    let result = match magic {
        1 => value.as_f64().is_some_and(f64::is_finite),
        2 => value
            .as_f64()
            .is_some_and(|number| number.is_finite() && math::fract(number) == 0.0),
        3 => value.as_f64().is_some_and(f64::is_nan),
        4 => value.as_f64().is_some_and(|number| {
            number.is_finite() && math::fract(number) == 0.0 && number.abs() <= MAX_SAFE_INTEGER
        }),
        _ => false,
    };
    Ok(b(result))
}

fn number_parse_float(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    if let Some(id) = source.as_string() {
        let number = vm.heap.strings.try_with_text(id, number_ops::parse_float)?;
        return Ok(Value::from_number(number));
    }
    // The text of a number always reads back as that number. Only the sign of zero is not
    // printed, and adding zero drops it.
    if let Some(number) = source.as_f64() {
        return Ok(Value::from_number(number + 0.0));
    }
    let text = super::to_str(vm, host, source)?;
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_string(text));
        let number = vm
            .heap
            .strings
            .try_with_text(text, number_ops::parse_float)?;
        Ok(Value::from_number(number))
    })
}

/// The number that `parseInt` finds in the decimal text of another number. An exponent ends the
/// digits early, so numbers that are printed with one go through their text.
fn whole_part(value: Value) -> Option<f64> {
    let number = value.as_f64()?;
    let plain = value.is_i32() || (1e-6..1e15).contains(&number.abs());
    plain.then(|| math::trunc(number))
}

fn number_parse_int(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    let radix = match arg(args, 1) {
        radix if radix.is_undefined() => Some(0),
        radix => radix.as_i32(),
    };
    if let (Some(id), Some(radix)) = (source.as_string(), radix) {
        let number = vm
            .heap
            .strings
            .try_with_text(id, |text| number_ops::parse_int(text, radix))?;
        return Ok(Value::from_number(number));
    }
    if let (Some(number), Some(0 | 10)) = (whole_part(source), radix) {
        return Ok(Value::from_number(number));
    }
    let text = super::to_str(vm, host, source)?;
    with_roots(vm, |vm| {
        vm.root_temp(Value::from_string(text));
        let radix = if args.len() > 1 {
            let number = to_number_arg(vm, host, args[1])?;
            number_ops::to_int32(number)
        } else {
            0
        };
        let number = vm
            .heap
            .strings
            .try_with_text(text, |text| number_ops::parse_int(text, radix))?;
        Ok(Value::from_number(number))
    })
}

fn number_to_string_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    let radix = to_radix_arg(vm, host, arg(args, 0))?;
    let number = Value::from_number(value);
    if radix == 10
        && let Some(id) = vm.heap.strings.primitive_text(number)
    {
        return Ok(Value::from_string(id));
    }
    if let Some(int) = number.as_i32() {
        let mut buffer = [0; number_ops::INT_DIGITS];
        let text = number_ops::int_digits(int, u32::from(radix), &mut buffer);
        return Ok(Value::from_string(vm.heap.strings.intern_latin1(text)));
    }
    #[cfg(feature = "local-number-formatters")]
    {
        let text = number_ops::number_to_string(value, radix);
        Ok(sval(vm, &text))
    }
    #[cfg(not(feature = "local-number-formatters"))]
    {
        let call_args = [Value::from_number(f64::from(radix))];
        host_number_builtin(vm, host, "toString", value, &call_args)
    }
}

fn number_to_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    let digits = to_integer_arg(vm, host, arg(args, 0))?;
    check_digits(digits, DigitRange::Fixed)?;
    let mut buffer = [0; number_ops::FIXED_DIGITS];
    if let Some(text) = number_ops::short_fixed(value, digits as u32, &mut buffer) {
        return Ok(Value::from_string(vm.heap.strings.intern_ascii(text)));
    }
    #[cfg(feature = "local-number-formatters")]
    {
        let text = number_ops::to_fixed(value, digits as u32)?;
        Ok(sval(vm, &text))
    }
    #[cfg(not(feature = "local-number-formatters"))]
    {
        let call_args = [Value::from_number(digits)];
        host_number_builtin(vm, host, "toFixed", value, &call_args)
    }
}

fn number_to_exponential(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    let digits_arg = arg(args, 0);
    let digits = if digits_arg.is_undefined() {
        None
    } else {
        Some(to_integer_arg(vm, host, digits_arg)?)
    };
    #[cfg(feature = "local-number-formatters")]
    {
        let text = match digits {
            Some(digits) if value.is_finite() => {
                check_digits(digits, DigitRange::Exponential)?;
                number_ops::to_exponential(value, Some(digits as u32))?
            }
            None => number_ops::to_exponential(value, None)?,
            Some(_) => number_ops::number_to_string(value, 10),
        };
        Ok(sval(vm, &text))
    }
    #[cfg(not(feature = "local-number-formatters"))]
    {
        if !value.is_finite() {
            return Ok(sval(vm, &number_ops::number_to_string(value, 10)));
        }
        let mut buffer = [Value::UNDEFINED; 1];
        let call_args: &[Value] = match digits {
            Some(digits) => {
                check_digits(digits, DigitRange::Exponential)?;
                buffer[0] = Value::from_number(digits);
                &buffer[..]
            }
            None => &[],
        };
        host_number_builtin(vm, host, "toExponential", value, call_args)
    }
}

fn number_to_precision(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    let precision_arg = arg(args, 0);
    let precision = if precision_arg.is_undefined() {
        None
    } else {
        Some(to_integer_arg(vm, host, precision_arg)?)
    };
    #[cfg(feature = "local-number-formatters")]
    {
        let text = match precision {
            Some(precision) if value.is_finite() => {
                check_digits(precision, DigitRange::Precision)?;
                number_ops::to_precision(value, precision as u32)?
            }
            _ => number_ops::number_to_string(value, 10),
        };
        Ok(sval(vm, &text))
    }
    #[cfg(not(feature = "local-number-formatters"))]
    {
        let Some(precision) = precision.filter(|_| value.is_finite()) else {
            return Ok(sval(vm, &number_ops::number_to_string(value, 10)));
        };
        check_digits(precision, DigitRange::Precision)?;
        let call_args = [Value::from_number(precision)];
        host_number_builtin(vm, host, "toPrecision", value, &call_args)
    }
}

fn number_value_of(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    Ok(Value::from_number(value))
}

fn number_to_locale_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this
        .as_f64()
        .or_else(|| boxed_number_value(vm, this))
        .ok_or_else(|| {
            err(
                ErrorKind::TypeError,
                "Number.prototype.toLocaleString called on non-Number",
            )
        })?;
    let value = Value::from_number(value);
    crate::builtins::locale_number::format_with_intl_number_format(vm, host, value, args)
}

const PROTO_METHODS: &[MethodSpec] = &[
    MethodSpec::named("toString", number_to_string_method, 1),
    MethodSpec::named("toFixed", number_to_fixed, 1),
    MethodSpec::named("toExponential", number_to_exponential, 1),
    MethodSpec::named("toPrecision", number_to_precision, 1),
    MethodSpec::named("valueOf", number_value_of, 0),
    MethodSpec::named("toLocaleString", number_to_locale_string, 0),
];

const STATIC_METHODS: &[MethodSpec] = &[
    MethodSpec::magic_named("isFinite", number_is_predicate, 1, 1),
    MethodSpec::magic_named("isInteger", number_is_predicate, 2, 1),
    MethodSpec::magic_named("isNaN", number_is_predicate, 3, 1),
    MethodSpec::magic_named("isSafeInteger", number_is_predicate, 4, 1),
];

const CONSTANTS: [(&str, f64); 8] = [
    ("EPSILON", f64::EPSILON),
    ("MAX_SAFE_INTEGER", MAX_SAFE_INTEGER),
    ("MIN_SAFE_INTEGER", -MAX_SAFE_INTEGER),
    ("MAX_VALUE", f64::MAX),
    ("MIN_VALUE", f64::from_bits(1)),
    ("NaN", f64::NAN),
    ("POSITIVE_INFINITY", f64::INFINITY),
    ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
];

#[optimize(size)]
#[inline(never)]
fn install_proto_methods(vm: &mut Vm, host: &mut BuiltinHost, proto: Value) {
    meta::install_methods(vm, host, proto, PROTO_METHODS);
}

#[optimize(size)]
#[inline(never)]
fn install_static_constants(vm: &mut Vm, host: &mut BuiltinHost, constructor: Value) {
    for (name, value) in CONSTANTS {
        super::set_prop(vm, host, constructor, name, Value::from_f64(value));
    }
}

#[optimize(size)]
#[inline(never)]
fn install_static_methods(vm: &mut Vm, host: &mut BuiltinHost, constructor: Value) -> R<()> {
    meta::install_methods(vm, host, constructor, STATIC_METHODS);
    let parse_int_spec = MethodSpec::named("parseInt", number_parse_int, 2);
    let parse_float_spec = MethodSpec::named("parseFloat", number_parse_float, 1);
    meta::install_method_one(vm, host, constructor, parse_int_spec)?;
    meta::install_method_one(vm, host, constructor, parse_float_spec)?;
    let parse_int_atom = vm.atoms.intern("parseInt");
    let parse_float_atom = vm.atoms.intern("parseFloat");
    let parse_int = get_property(vm, host, constructor, parse_int_atom)?;
    vm.root_temp(parse_int);
    let parse_float = get_property(vm, host, constructor, parse_float_atom)?;
    vm.root_temp(parse_float);
    vm.declare_global(parse_int_atom, parse_int, true);
    vm.declare_global(parse_float_atom, parse_float, true);
    Ok(())
}

/// Installs `Number` constants, statics, and prototype methods.
#[optimize(size)]
#[inline(never)]
pub fn install_number_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let mut host = BuiltinHost;
    let proto = intrinsics.number_proto.or(vm.intrinsics.number_proto);
    let _ = with_roots(vm, |vm| -> R<()> {
        let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, vm.intrinsics.object_proto));
        intrinsics.number_proto = Some(proto);
        vm.intrinsics.number_proto = Some(proto);
        let constructor = super::ctor(vm, &mut host, "Number", number_ctor, Some(proto));
        let proto_value = Value::from_object(proto);
        set_prototype_none(vm, constructor, proto_value);
        super::set_prop(vm, &mut host, proto_value, "constructor", constructor);
        install_static_constants(vm, &mut host, constructor);
        install_static_methods(vm, &mut host, constructor)?;
        install_proto_methods(vm, &mut host, proto_value);
        mark_boxed_prototype(vm, proto, BOX_TAG_NUMBER, Value::from_i32(0));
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
    fn parsers_read_numbers_like_their_text() {
        let source = "const values = [0, -0, 7, -7, 2147483647, 1.9, -1.9, 0.5, -0.5, 1e-6, 1e-7, \
                -2.5e-9, 999999999999999.5, 1e15, 1e20, 1e21, 1.5e300, NaN, Infinity, -Infinity, \
                4294967296.75, 0.000123]; \
            const same = (a, b) => Object.is(a, b); \
            values.every((v) => same(parseInt(v), parseInt(String(v))) \
                && same(parseInt(v, 10), parseInt(String(v), 10)) \
                && same(parseInt(v, 16), parseInt(String(v), 16)) \
                && same(parseFloat(v), parseFloat(String(v))))";
        assert_eq!(eval(source), "true");
        let text = "[parseInt('42', 10), parseInt(' -0x1F'), parseInt('0x1F', 10), \
            parseInt('z', 36), parseInt('12', undefined), parseInt('12', 1), parseInt('12', '3'), \
            parseInt('9' + '9', 10), parseInt('x42y'.slice(1, 3)), parseInt('\\u20034é'), \
            parseFloat('é'), parseFloat('1.5é'), +'\\u20037', +' 12 ', +'1é', '3' * '4'].join()";
        assert_eq!(
            eval(text),
            "42,-31,0,35,12,NaN,5,99,42,4,NaN,1.5,7,12,NaN,12"
        );
    }

    #[test]
    fn parse_int_converts_the_text_before_the_radix() {
        let source = "const log = []; const n = parseInt(\
                { toString() { log.push('text'); return '1' + '1' } }, \
                { valueOf() { log.push('radix'); for (let i = 0; i < 9; i++) log.concat([i]); \
                    return 2 } }); \
            let thrown = 0; try { parseInt(Symbol()) } catch (e) { thrown = e instanceof TypeError } \
            [n, thrown, ...log].join()";
        assert_eq!(eval(source), "3,true,text,radix");
    }

    #[cfg(feature = "local-number-formatters")]
    #[test]
    fn number_text_has_one_form_everywhere() {
        let source = "const values = [0, -0, 5, -5, 10, 2147483647, -2147483648, 4294967296, 0.1, \
                -1.25, 1e21, 1e-7, NaN, Infinity, -Infinity, true, false, null, undefined]; \
            const name = (v) => Object.keys({ [v]: 1 })[0]; \
            values.map((v) => [String(v), '' + v, v + '', `${v}`, name(v), `<${v}>`.slice(1, -1)]) \
                .map((texts) => texts.every((t) => t === texts[0]) ? texts[0] : texts.join('!')) \
                .join()";
        assert_eq!(
            eval(source),
            "0,0,5,-5,10,2147483647,-2147483648,4294967296,0.1,-1.25,1e+21,1e-7,NaN,Infinity,\
             -Infinity,true,false,null,undefined"
        );
        let radix = "[(255).toString(16), (-255).toString(2), (35).toString(36), (0).toString(2), \
            (-0).toString(8), (4294967295).toString(16), (0.5).toString(2), (NaN).toString(2), \
            new Number(10).toString(3)].join()";
        assert_eq!(eval(radix), "ff,-11111111,z,0,0,ffffffff,0.1,NaN,101");
        let fixed = "[(1.005).toFixed(2), (1.45).toFixed(1), (-0.0001).toFixed(2), (0).toFixed(2), \
            (-1.5).toFixed(0), (2.5).toFixed(0), (1e21).toFixed(2), (3).toFixed(), \
            (123.456).toFixed(20), (0.000001).toFixed(7), new Number(1 / 3).toFixed('3')].join()";
        assert_eq!(
            eval(fixed),
            "1.00,1.4,-0.00,0.00,-2,3,1e+21,3,123.45600000000000306954,0.0000010,0.333"
        );
    }

    #[cfg(feature = "local-number-formatters")]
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

    #[test]
    fn wrapper_constructors_resolve_prototype_once() {
        let rows: &[(&str, &str)] = &[
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Number.prototype;}}); Reflect.construct(Number,[{valueOf:function(){log.push('arg'); return 1;}}],nt); log.join()",
                "arg,proto",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return String.prototype;}}); Reflect.construct(String,[{toString:function(){log.push('arg'); return 'x';}}],nt); log.join()",
                "arg,proto",
            ),
            (
                "var log=[]; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){log.push('proto'); return Boolean.prototype;}}); Reflect.construct(Boolean,[1],nt); log.join()",
                "proto",
            ),
            (
                "var calls=0; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){calls++; throw new Error('boom');}}); try{Reflect.construct(Number,[1],nt); 'no'}catch(e){e.message+'|'+calls}",
                "boom|1",
            ),
            (
                "var calls=0; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){calls++; throw new Error('boom');}}); try{Reflect.construct(String,['x'],nt); 'no'}catch(e){e.message+'|'+calls}",
                "boom|1",
            ),
            (
                "var calls=0; var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){calls++; throw new Error('boom');}}); try{Reflect.construct(Boolean,[1],nt); 'no'}catch(e){e.message+'|'+calls}",
                "boom|1",
            ),
            (
                "var nt=(function(){}).bind(null); Object.defineProperty(nt,'prototype',{get:function(){return 5;}}); Object.getPrototypeOf(Reflect.construct(Number,[1],nt))===Number.prototype",
                "true",
            ),
            (
                "class N extends Number{}; var n=new N(5); [n instanceof N, Object.getPrototypeOf(n)===N.prototype, Number.prototype.valueOf.call(n)].join()",
                "true,true,5",
            ),
            ("Number('12')", "12"),
            ("typeof new String('x')", "object"),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }

    #[test]
    fn slow_parse_paths_materialize_ropes() {
        let mut limited = crate::Engine::new().expect("engine");
        limited
            .eval_script("var s = '1\\u0100'; for (var i = 0; i < 10; i++) s = s + s;")
            .expect("rope");
        limited.realm_mut().vm.heap.strings.set_max_total_bytes(1);
        for source in [
            "parseInt(s, '10')",
            "parseFloat({ toString: function () { return s; } })",
        ] {
            let err = limited.eval_script(source).expect_err(source);
            assert_eq!(err.kind, ErrorKind::RangeError, "{source}");
        }
    }

    #[test]
    fn long_string_parsers_report_range_errors() {
        let mut limited = crate::Engine::new().expect("engine");
        limited
            .eval_script("var s = '1\\u0100'; for (var i = 0; i < 10; i++) s = s + s;")
            .expect("rope");
        limited.realm_mut().vm.heap.strings.set_max_total_bytes(1);
        for source in ["parseInt(s, 10)", "parseFloat(s)", "Number(s)", "+s"] {
            let err = limited.eval_script(source).expect_err(source);
            assert_eq!(err.kind, ErrorKind::RangeError, "{source}");
        }
    }
}
