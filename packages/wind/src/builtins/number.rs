// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Number constructor, statics, and prototype methods wired to `number_ops`.

use super::bigint_ops;
use super::object::{define_data, get_global};
use crate::atom::Atom;
use super::{arg, err, number_ops, sval, with_roots, FALSE, R, TRUE};
use crate::error::ErrorKind;
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{BigIntId, ObjectId, ShapeId, StringId, SymbolId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;
/// Hidden tag for a boxed `String` object.
pub(crate) const BOX_TAG_STRING: u32 = 0x4b53_6201;
const BOX_TAG_NUMBER: u32 = 0x4b53_6202;
const BOX_TAG_BOOLEAN: u32 = 0x4b53_6203;
const BOX_TAG_SYMBOL: u32 = 0x4b53_6204;
const BOX_TAG_BIGINT: u32 = 0x4b53_6205;
/// Returns the boxed-wrapper tag name for Object.prototype.toString.
pub(crate) fn boxed_tag_name(vm: &Vm, id: ObjectId) -> Option<&'static str> {
    let header = vm.heap.header(id);
    if header.kind != crate::heap::ObjectKind::Ordinary || header.shape != ShapeId::DICT {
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
fn boxed_wrapper(vm: &mut Vm, proto: Option<ObjectId>, tag: u32, payload: Value) -> R<Value> {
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
fn boxed_payload(vm: &Vm, value: Value, tag: u32) -> Option<Value> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != crate::heap::ObjectKind::Ordinary
        || header.shape != ShapeId::DICT
        || header.aux_u32 != tag
    {
        return None;
    }
    vm.heap.get_inline(id, 0)
}
/// Allocates a `String` exotic wrapper with own length and code-unit indices.
pub(crate) fn make_string_wrapper(vm: &mut Vm, proto: Option<ObjectId>, id: StringId) -> R<Value> {
    let value = make_lazy_string_wrapper(vm, proto, id)?;
    if let Some(object) = value.as_object() {
        define_characters(vm, object);
    }
    Ok(value)
}
/// Like `make_string_wrapper`, but its characters become properties when one is looked up. A
/// method of a page that is called on text rarely looks at them.
pub(crate) fn make_lazy_string_wrapper(
    vm: &mut Vm,
    proto: Option<ObjectId>,
    id: StringId,
) -> R<Value> {
    with_roots(vm, |vm| {
        let value = boxed_wrapper(vm, proto, BOX_TAG_STRING, Value::from_string(id))?;
        vm.root_temp(value);
        let Some(object) = value.as_object() else {
            return Ok(value);
        };
        let length = Value::from_number(f64::from(vm.heap.strings.len(id)));
        define_data(vm, object, Atom::LENGTH, length, PropertyFlags::NONE)?;
        let mut header = vm.heap.header(object);
        header.flags |= super::object::LAZY_TEXT_FLAG;
        vm.heap.set_header(object, &header);
        Ok(value)
    })
}
/// Creates the properties that `make_lazy_string_wrapper` left out.
pub(crate) fn define_characters(vm: &mut Vm, object: ObjectId) {
    let mut header = vm.heap.header(object);
    header.flags &= !super::object::LAZY_TEXT_FLAG;
    vm.heap.set_header(object, &header);
    let Some(id) = boxed_string_id(vm, Value::from_object(object)) else {
        return;
    };
    for index in 0..vm.heap.strings.len(id) {
        let atom = vm.atoms.intern(&index.to_string());
        let unit = crate::builtins::object::str_idx(vm, id, index);
        if let Some(mut dict) = vm.heap.dicts.get_raw_mut(header.aux) {
            dict.insert(atom, PropertyFlags::ENUMERABLE, unit, Value::UNDEFINED);
        }
    }
}
/// Allocates a `Number` wrapper with the given numeric value.
pub(crate) fn make_number_wrapper(vm: &mut Vm, proto: Option<ObjectId>, number: f64) -> R<Value> {
    boxed_wrapper(vm, proto, BOX_TAG_NUMBER, Value::from_number(number))
}
/// Allocates a `Boolean` wrapper with the given boolean value.
fn make_boolean_wrapper(vm: &mut Vm, proto: Option<ObjectId>, flag: bool) -> R<Value> {
    boxed_wrapper(vm, proto, BOX_TAG_BOOLEAN, if flag { TRUE } else { FALSE })
}
/// Tags a prototype as a boxed value. The payload takes a slot of the object itself, so none
/// of its properties may live there.
pub(crate) fn mark_boxed_prototype(vm: &mut Vm, proto: ObjectId, tag: u32, payload: Value) {
    let _ = crate::builtins::reflect::ensure_dict(vm, proto);
    let mut header = vm.heap.header(proto);
    header.aux_u32 = tag;
    vm.heap.set_header(proto, &header);
    let _ = vm.heap.set_inline(proto, 0, payload);
}
/// Allocates a `Symbol` wrapper with the given symbol value.
fn make_symbol_wrapper(vm: &mut Vm, proto: Option<ObjectId>, symbol: SymbolId) -> R<Value> {
    boxed_wrapper(vm, proto, BOX_TAG_SYMBOL, Value::from_symbol(symbol))
}
/// Allocates a `BigInt` wrapper with the given bigint value.
fn make_bigint_wrapper(vm: &mut Vm, proto: Option<ObjectId>, id: BigIntId) -> R<Value> {
    boxed_wrapper(vm, proto, BOX_TAG_BIGINT, Value::from_bigint(id))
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
    let atom = vm.atoms.intern("prototype");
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
        return make_boolean_wrapper(vm, proto, flag);
    }
    Ok(if flag { TRUE } else { FALSE })
}
fn this_boolean(vm: &Vm, this: Value) -> R<bool> {
    if let Some(flag) = this.as_bool() {
        return Ok(flag);
    }
    boxed_boolean_value(vm, this).ok_or_else(|| {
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
    let flag = this_boolean(vm, this)?;
    Ok(if flag { TRUE } else { FALSE })
}
fn boolean_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let text = if this_boolean(vm, this)? {
        "true"
    } else {
        "false"
    };
    Ok(sval(vm, text))
}
/// Installs the `Boolean` constructor, prototype methods, and boxed prototype.
pub(crate) fn install_boolean_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> R<()> {
    let Some(proto) = vm.intrinsics.boolean_proto else {
        return Ok(());
    };
    let ctor_atom = vm.atoms.intern("constructor");
    let value = super::ctor(vm, host, "Boolean", boolean_ctor, Some(proto));
    crate::builtins::object::set_function_meta(vm, value, "Boolean", 1);
    let proto_value = Value::from_object(proto);
    if let Some(id) = value.as_object() {
        let prototype_atom = vm.atoms.intern("prototype");
        let _ = crate::builtins::object::define_data(
            vm,
            id,
            prototype_atom,
            proto_value,
            PropertyFlags::NONE,
        );
    }
    let method_flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    let _ = crate::builtins::object::define_data(vm, proto, ctor_atom, value, method_flags);
    crate::builtins::object::add_method(vm, proto_value, "toString", boolean_to_string, 0);
    crate::builtins::object::add_method(vm, proto_value, "valueOf", boolean_value_of, 0);
    mark_boxed_prototype(vm, proto, BOX_TAG_BOOLEAN, FALSE);
    Ok(())
}
/// Converts the primitive `this` of a non-strict function into its wrapper object.
pub(crate) fn box_this(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value) -> R<Value> {
    match this.as_string() {
        Some(id) => make_lazy_string_wrapper(vm, vm.intrinsics.string_proto, id),
        None => box_primitive(vm, host, this),
    }
}
/// Converts one primitive value into its boxed wrapper object.
pub(crate) fn box_primitive(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, source: Value) -> R<Value> {
    if let Some(id) = source.as_string() {
        return make_string_wrapper(vm, vm.intrinsics.string_proto, id);
    }
    if let Some(number) = source.as_f64() {
        return make_number_wrapper(vm, vm.intrinsics.number_proto, number);
    }
    if let Some(flag) = source.as_bool() {
        return make_boolean_wrapper(vm, vm.intrinsics.boolean_proto, flag);
    }
    if let Some(symbol) = source.as_symbol() {
        let proto = if let Some(ctor) = get_global(vm, "Symbol") {
            let atom = vm.atoms.intern("prototype");
            get_property(vm, host, ctor, atom)
                .ok()
                .and_then(|proto| proto.as_object())
        } else {
            None
        };
        return make_symbol_wrapper(vm, proto, symbol);
    }
    if let Some(id) = source.as_bigint() {
        return make_bigint_wrapper(vm, vm.intrinsics.bigint_proto, id);
    }
    Ok(Value::UNDEFINED)
}

struct BuiltinHost;
impl HostHooks<Vm> for BuiltinHost {}

fn bigint_f64(vm: &Vm, value: Value) -> f64 {
    value
        .as_bigint()
        .and_then(|id| vm.heap.bigint(id))
        .map_or(f64::NAN, bigint_ops::to_f64)
}

fn to_number_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    if let Some(int) = value.as_i32() {
        return Ok(f64::from(int));
    }
    super::to_num(vm, host, value)
}

fn to_integer_arg(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<f64> {
    let number = to_number_arg(vm, host, value)?;
    Ok(number_ops::to_integer_or_infinity(number))
}

fn js_to_string(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<String> {
    if let Some(number) = value.as_f64() {
        return Ok(number_ops::number_to_string(number, 10));
    }
    super::to_text(vm, host, value)
}

fn this_number(vm: &Vm, this: Value) -> R<f64> {
    if let Some(number) = this.as_f64() {
        return Ok(number);
    }
    boxed_number_value(vm, this).ok_or_else(|| {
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

fn number_ctor(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, this: Value, args: &[Value]) -> R<Value> {
    let number = if args.is_empty() {
        0.0
    } else {
        let source = args[0];
        if let Some(number) = source.as_f64() {
            number
        } else if source.is_bigint() {
            bigint_f64(vm, source)
        } else {
            super::to_num(vm, host, source)?
        }
    };
    if is_construct_call(vm, this, number_ctor) {
        let proto = new_target_prototype(vm, host, this, vm.intrinsics.number_proto)?;
        return make_number_wrapper(vm, proto, number);
    }
    Ok(Value::from_number(number))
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
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let source = arg(args, 0);
    if let Some(id) = source.as_string() {
        let number = vm.heap.strings.with_text(id, number_ops::parse_float);
        return Ok(Value::from_number(number));
    }
    // The text of a number always reads back as that number. Only the sign of zero is not
    // printed, and adding zero drops it.
    if let Some(number) = source.as_f64() {
        return Ok(Value::from_number(number + 0.0));
    }
    let text = js_to_string(vm, host, source)?;
    Ok(Value::from_number(number_ops::parse_float(&text)))
}

/// The number that `parseInt` finds in the decimal text of another number. An exponent ends the
/// digits early, so numbers that are printed with one go through their text.
fn whole_part(value: Value) -> Option<f64> {
    let number = value.as_f64()?;
    let plain = value.is_i32() || (1e-6..1e15).contains(&number.abs());
    plain.then(|| number.trunc())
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
        let parse = |text: &str| number_ops::parse_int(text, radix);
        let number = vm.heap.strings.with_text(id, parse);
        return Ok(Value::from_number(number));
    }
    if let (Some(number), Some(0 | 10)) = (whole_part(source), radix) {
        return Ok(Value::from_number(number));
    }
    let text = js_to_string(vm, host, source)?;
    let radix = if args.len() > 1 {
        let number = to_number_arg(vm, host, args[1])?;
        number_ops::to_int32(number)
    } else {
        0
    };
    Ok(Value::from_number(number_ops::parse_int(&text, radix)))
}

fn number_to_string_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    let radix_arg = arg(args, 0);
    let radix = if radix_arg.is_undefined() {
        10u8
    } else {
        let radix = to_integer_arg(vm, host, radix_arg)?;
        if !(2.0..=36.0).contains(&radix) {
            return Err(range_error(
                "toString() radix argument must be between 2 and 36",
            ));
        }
        radix as u8
    };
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
    let text = number_ops::number_to_string(value, radix);
    Ok(sval(vm, &text))
}

fn number_to_fixed(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    let digits = to_integer_arg(vm, host, arg(args, 0))?;
    if !(0.0..=100.0).contains(&digits) {
        return Err(range_error(
            "toFixed() digits argument must be between 0 and 100",
        ));
    }
    let mut buffer = [0; number_ops::FIXED_DIGITS];
    if let Some(text) = number_ops::short_fixed(value, digits as u32, &mut buffer) {
        return Ok(Value::from_string(vm.heap.strings.intern_latin1(text)));
    }
    let text = number_ops::to_fixed(value, digits as u32)?;
    Ok(sval(vm, &text))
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
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
    let precision_arg = arg(args, 0);
    if precision_arg.is_undefined() {
        let text = number_ops::number_to_string(value, 10);
        return Ok(sval(vm, &text));
    }
    let precision = to_integer_arg(vm, host, precision_arg)?;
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
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let value = this_number(vm, this)?;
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
pub fn install_number_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let mut host = BuiltinHost;
    let proto = intrinsics.number_proto.or(vm.intrinsics.number_proto);
    let _ = with_roots(vm, |vm| -> R<()> {
        let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, vm.intrinsics.object_proto));
        intrinsics.number_proto = Some(proto);
        vm.intrinsics.number_proto = Some(proto);
        let constructor = super::ctor(vm, &mut host, "Number", number_ctor, Some(proto));
        set_function_metadata(vm, &mut host, constructor, "Number", 1);
        let proto_value = Value::from_object(proto);
        if let Some(constructor_id) = constructor.as_object() {
            let prototype_atom = vm.atoms.intern("prototype");
            let _ = define_data(
                vm,
                constructor_id,
                prototype_atom,
                proto_value,
                PropertyFlags::NONE,
            );
        }
        super::set_prop(vm, &mut host, proto_value, "constructor", constructor);
        install_static_constants(vm, &mut host, constructor);
        install_static_methods(vm, &mut host, constructor);
        install_proto_methods(vm, &mut host, proto_value);
        mark_boxed_prototype(vm, proto, BOX_TAG_NUMBER, Value::from_i32(0));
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
}
