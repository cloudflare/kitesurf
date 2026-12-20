// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Error` builtins, native error subclasses, and Aggregated Error.

use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property, has_property};

use super::object::{add_method, define_data, get_global, set_function_meta};
use super::{
    FALSE, R, TRUE, alloc_proto, arg, array_get, array_len, ctor, err, fresh_object,
    make_array_owned, sval, to_num, to_str, to_text, with_roots,
};

#[rustfmt::skip]
mod imp {
use super::*;

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const NONE: PropertyFlags = PropertyFlags::NONE;
const META: PropertyFlags = PropertyFlags::CONFIGURABLE;

fn atom(vm: &mut Vm, name: &str) -> Atom {
    vm.atoms.intern(name)
}

fn proto_of(vm: &mut Vm, host: Host<'_>, this: Value, label: &str) -> R<ObjectId> {
    if let Some(id) = this.as_object() {
        let kind = vm.heap.kind_of(id);
        if matches!(kind, ObjectKind::NativeFn | ObjectKind::Closure) {
            let proto_atom = atom(vm, "prototype");
            let proto = get_property(vm, host, this, proto_atom)?;
            if let Some(proto_id) = proto.as_object() {
                return Ok(proto_id);
            }
        } else {
            return Ok(id);
        }
    }
    if let Some(ctor) = get_global(vm, label) {
        let proto_atom = atom(vm, "prototype");
        let proto = get_property(vm, host, ctor, proto_atom)?;
        if let Some(proto_id) = proto.as_object() {
            return Ok(proto_id);
        }
    }
    vm.intrinsics.error_proto.ok_or_else(|| err(ErrorKind::InternalError, "missing Error prototype"))
}

type Host<'a> = &'a mut dyn HostHooks<Vm>;

fn make_error(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    label: &str,
    message: Value,
    options: Value,
) -> R<(ObjectId, Value)> {
    let proto = proto_of(vm, host, this, label)?;
    let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class2, ShapeId::EMPTY, Some(proto));
    let value = Value::from_object(id);
    vm.root_temp(value);
    let mut message_text = String::new();
    if !message.is_undefined() {
        let string_id = to_str(vm, message)?;
        let message_value = Value::from_string(string_id);
        vm.root_temp(message_value);
        message_text = vm.heap.strings.to_rust_string_lossy(string_id);
        let message_atom = atom(vm, "message");
        let _ = define_data(vm, id, message_atom, message_value, HIDDEN)?;
    }
    if let Some(options_id) = options.as_object() {
        let _ = options_id;
        let cause_atom = atom(vm, "cause");
        if has_property(vm, host, options, cause_atom)? {
            let cause = get_property(vm, host, options, cause_atom)?;
            vm.root_temp(cause);
            let _ = define_data(vm, id, cause_atom, cause, HIDDEN)?;
        }
    }
    let stack_text = if message_text.is_empty() {
        label.to_owned()
    } else {
        format!("{label}: {message_text}")
    };
    let stack = sval(vm, &stack_text);
    vm.root_temp(stack);
    let stack_atom = atom(vm, "stack");
    let _ = define_data(vm, id, stack_atom, stack, HIDDEN)?;
    Ok((id, value))
}

fn build(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    label: &str,
    message_index: usize,
    options_index: usize,
) -> R<Value> {
    with_roots(vm, |vm| {
        let message = arg(args, message_index);
        let options = arg(args, options_index);
        let (_, value) = make_error(vm, host, this, label, message, options)?;
        Ok(value)
    })
}

fn error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    build(vm, host, this, args, "Error", 0, 1)
}
fn type_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    build(vm, host, this, args, "TypeError", 0, 1)
}
fn range_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    build(vm, host, this, args, "RangeError", 0, 1)
}
fn reference_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    build(vm, host, this, args, "ReferenceError", 0, 1)
}
fn syntax_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    build(vm, host, this, args, "SyntaxError", 0, 1)
}
fn eval_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    build(vm, host, this, args, "EvalError", 0, 1)
}
fn uri_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    build(vm, host, this, args, "URIError", 0, 1)
}

fn iterable_array(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    if value.is_nullish() {
        return Err(err(ErrorKind::TypeError, "AggregateError errors is not iterable"));
    }
    let Some(id) = value.as_object() else {
        return Err(err(ErrorKind::TypeError, "AggregateError errors is not iterable"));
    };
    let mut values = Vec::new();
    if vm.heap.kind_of(id) == ObjectKind::Array {
        let len = array_len(vm, id);
        for index in 0..len {
            values.push(array_get(vm, id, index));
        }
    } else {
        let len_atom = atom(vm, "length");
        let len_value = get_property(vm, host, value, len_atom)?;
        if len_value.is_undefined() {
            return Err(err(ErrorKind::TypeError, "AggregateError errors is not iterable"));
        }
        let n = to_num(vm, len_value)?;
        let len = if n.is_nan() || n <= 0.0 { 0 } else { n.trunc().min(f64::from(u32::MAX)) as u32 };
        for index in 0..len {
            let item = crate::vm::get_element(vm, host, value, Value::from_i32(index as i32))?;
            vm.root_temp(item);
            values.push(item);
        }
    }
    make_array_owned(vm, values)
}

fn aggregate_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let errors_arg = arg(args, 0);
        vm.root_temp(errors_arg);
        let (id, value) = make_error(vm, host, this, "AggregateError", arg(args, 1), arg(args, 2))?;
        let errors = iterable_array(vm, host, errors_arg)?;
        vm.root_temp(errors);
        let errors_atom = atom(vm, "errors");
        let _ = define_data(vm, id, errors_atom, errors, HIDDEN)?;
        Ok(value)
    })
}

fn suppressed_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let error_arg = arg(args, 0);
        let suppressed_arg = arg(args, 1);
        vm.root_temp(error_arg);
        vm.root_temp(suppressed_arg);
        let (id, value) = make_error(vm, host, this, "SuppressedError", arg(args, 2), arg(args, 3))?;
        let error_atom = atom(vm, "error");
        let suppressed_atom = atom(vm, "suppressed");
        let _ = define_data(vm, id, error_atom, error_arg, HIDDEN)?;
        let _ = define_data(vm, id, suppressed_atom, suppressed_arg, HIDDEN)?;
        Ok(value)
    })
}

fn error_is_error(vm: &mut Vm, host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let Some(mut current) = arg(args, 0).as_object() else { return Ok(FALSE) };
    let Some(ctor_value) = get_global(vm, "Error") else { return Ok(FALSE) };
    let proto_atom = atom(vm, "prototype");
    let proto = get_property(vm, host, ctor_value, proto_atom)?;
    let Some(proto_id) = proto.as_object() else { return Ok(FALSE) };
    while let Some(next) = vm.heap.header(current).proto {
        if next == proto_id {
            return Ok(TRUE);
        }
        current = next;
    }
    Ok(FALSE)
}

fn proto_to_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    if !this.is_object() {
        return Err(err(ErrorKind::TypeError, "Error.prototype.toString requires an object"));
    }
    let name_atom = atom(vm, "name");
    let name_value = get_property(vm, host, this, name_atom)?;
    let name = if name_value.is_undefined() { "Error".to_owned() } else { to_text(vm, name_value)? };
    let message_atom = atom(vm, "message");
    let message_value = get_property(vm, host, this, message_atom)?;
    let message = if message_value.is_undefined() { String::new() } else { to_text(vm, message_value)? };
    let text = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        format!("{name}: {message}")
    };
    Ok(sval(vm, &text))
}

fn setup_proto(vm: &mut Vm, host: Host<'_>, proto: ObjectId, ctor_value: Value, label: &str) {
    let name_atom = atom(vm, "name");
    let name_value = sval(vm, label);
    let _ = define_data(vm, proto, name_atom, name_value, HIDDEN);
    let ctor_atom = atom(vm, "constructor");
    let _ = define_data(vm, proto, ctor_atom, ctor_value, HIDDEN);
    let _ = host;
}

fn install_ctor(
    vm: &mut Vm,
    host: Host<'_>,
    label: &str,
    func: NativeFnPtr,
    proto: ObjectId,
    length: u32,
) -> Value {
    let value = ctor(vm, host, label, func, Some(proto));
    if let Some(id) = value.as_object() {
        let proto_atom = atom(vm, "prototype");
        let _ = define_data(vm, id, proto_atom, Value::from_object(proto), NONE);
    }
    set_function_meta(vm, value, label, length);
    setup_proto(vm, host, proto, value, label);
    value
}

/// Installs the `Error` family, `AggregateError`, `SuppressedError`, and `isError`.
pub fn install_error_builtins(vm: &mut Vm, realm: &mut Realm) {
    let intrinsics = if realm.intrinsics.error_proto.is_some() { realm.intrinsics } else { vm.intrinsics };
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let object_proto = intrinsics.object_proto.or(vm.intrinsics.object_proto);
        let error_proto = match intrinsics.error_proto.or(vm.intrinsics.error_proto) {
            Some(proto) => proto,
            None => super::alloc_proto(vm, object_proto),
        };
        let error_ctor = install_ctor(vm, &mut host, "Error", error_ctor, error_proto, 1);
        let message_atom = atom(vm, "message");
        let empty = sval(vm, "");
        let _ = define_data(vm, error_proto, message_atom, empty, HIDDEN);
        add_method(vm, Value::from_object(error_proto), "toString", proto_to_string, 0);
        let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
        let tag = sval(vm, "Error");
        let _ = define_data(vm, error_proto, tag_atom, tag, META);
        if let Some(ctor_id) = error_ctor.as_object() {
            let is_error_atom = atom(vm, "isError");
            let native = vm.register_native(is_error_atom, error_is_error);
            set_function_meta(vm, native, "isError", 1);
            let _ = define_data(vm, ctor_id, is_error_atom, native, PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE));
        }
        let sense: &[(&str, NativeFnPtr, Option<ObjectId>)] = &[
            ("TypeError", type_error_ctor, intrinsics.type_error_proto.or(vm.intrinsics.type_error_proto)),
            ("RangeError", range_error_ctor, intrinsics.range_error_proto.or(vm.intrinsics.range_error_proto)),
            ("ReferenceError", reference_error_ctor, intrinsics.reference_error_proto.or(vm.intrinsics.reference_error_proto)),
            ("SyntaxError", syntax_error_ctor, intrinsics.syntax_error_proto.or(vm.intrinsics.syntax_error_proto)),
            ("EvalError", eval_error_ctor, intrinsics.eval_error_proto.or(vm.intrinsics.eval_error_proto)),
            ("URIError", uri_error_ctor, intrinsics.uri_error_proto.or(vm.intrinsics.uri_error_proto)),
        ];
        for &(label, func, proto) in sense {
            let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, Some(error_proto)));
            install_ctor(vm, &mut host, label, func, proto, 1);
        }
        let aggregate_proto = super::alloc_proto(vm, Some(error_proto));
        install_ctor(vm, &mut host, "AggregateError", aggregate_error_ctor, aggregate_proto, 2);
        let suppressed_proto = super::alloc_proto(vm, Some(error_proto));
        install_ctor(vm, &mut host, "SuppressedError", suppressed_error_ctor, suppressed_proto, 3);
        Ok(())
    });
}
}
pub use imp::install_error_builtins;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::Engine;
    fn run(source: &str) -> String {
        let mut engine = Engine::new().expect("engine");
        engine.eval_script(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }
    #[test]
    fn error_family_constructors_and_is_error() {
        assert_eq!(run("new TypeError('bad').message"), "bad");
        assert_eq!(run("new RangeError().name"), "RangeError");
        assert_eq!(run("new ReferenceError().name"), "ReferenceError");
        assert_eq!(run("new SyntaxError().name"), "SyntaxError");
        assert_eq!(run("new URIError().name"), "URIError");
        assert_eq!(run("new EvalError().name"), "EvalError");
        assert_eq!(run("new Error('x').name"), "Error");
        assert_eq!(run("new TypeError('x') instanceof Error"), "true");
        assert_eq!(run("new TypeError('x') instanceof TypeError"), "true");
        assert_eq!(run("new Error('x') instanceof TypeError"), "false");
        assert_eq!(run("Error.isError(new Error('x'))"), "true");
        assert_eq!(run("Error.isError(new TypeError('x'))"), "true");
        assert_eq!(run("Error.isError({})"), "false");
        assert_eq!(run("Error.isError(Error.prototype)"), "false");
        assert_eq!(run("Error.isError(42)"), "false");
    }
    #[test]
    fn error_cause_message_and_stack_properties() {
        assert_eq!(run("new Error('boom', { cause: 42 }).cause"), "42");
        assert_eq!(run("Object.prototype.hasOwnProperty.call(new Error('m'), 'cause')"), "false");
        assert_eq!(run("new Error('m', { cause: undefined }).cause === undefined"), "true");
        assert_eq!(run("Object.prototype.hasOwnProperty.call(new Error('m', { cause: undefined }), 'cause')"), "true");
        assert_eq!(run("Object.keys(new TypeError('m')).length"), "0");
        assert_eq!(run("new TypeError('m').stack.indexOf('TypeError: m') === 0"), "true");
        assert_eq!(run("new Error().stack"), "Error");
        assert_eq!(run("new Error().message"), "");
        assert_eq!(run("typeof new Error('m').stack"), "string");
    }
    #[test]
    fn error_to_string_and_aggregate_suppressed() {
        assert_eq!(run("Error.prototype.toString.call({ name: 'X', message: 'Y' })"), "X: Y");
        assert_eq!(run("Error.prototype.toString.call({ name: 'X' })"), "X");
        assert_eq!(run("Error.prototype.toString.call({ message: 'Y' })"), "Error: Y");
        assert_eq!(run("new TypeError('oops').toString()"), "TypeError: oops");
        assert_eq!(run("new AggregateError([1, 2, 3], 'many').name"), "AggregateError");
        assert_eq!(run("new AggregateError([1, 2, 3], 'many').errors.length"), "3");
        assert_eq!(run("new AggregateError([1, 2], 'many').toString()"), "AggregateError: many");
        assert_eq!(run("new AggregateError([1, 2]) instanceof Error"), "true");
        assert_eq!(run("new SuppressedError(new Error('a'), new Error('b'), 'both').suppressed.message"), "b");
        assert_eq!(run("new SuppressedError(new Error('a'), new Error('b'), 'both').error.message"), "a");
        assert_eq!(run("new SuppressedError(new Error('a'), new Error('b'), 'both').toString()"), "SuppressedError: both");
        assert_eq!(run("new SuppressedError(1, 2) instanceof Error"), "true");
    }
    #[test]
    fn object_statics_and_prototype_methods() {
        assert_eq!(run("Object.keys({a: 1, b: 2}).join(',')"), "a,b");
        assert_eq!(run("Object.values({a: 1, b: 2}).join(',')"), "1,2");
        assert_eq!(run("Object.entries({a: 1})[0].join(':')"), "a:1");
        assert_eq!(run("var t = {}; Object.assign(t, {a: 1}, {b: 2}); t.a + t.b"), "3");
        assert_eq!(run("Object.getPrototypeOf(Object.create(null)) === null"), "true");
        assert_eq!(run("Object.fromEntries([['a', 1], ['b', 2]]).b"), "2");
        assert_eq!(run("Object.getOwnPropertyNames({a: 1, b: 2}).join(',')"), "a,b");
        assert_eq!(run("Object.getOwnPropertyDescriptor({a: 1}, 'a').writable"), "true");
        assert_eq!(run("Object.getOwnPropertyDescriptors({a: 1}).a.value"), "1");
        assert_eq!(run("var o = {a: 1}; Object.defineProperty(o, 'b', {value: 2}); Object.keys(o).join(',')"), "a");
        assert_eq!(run("var o = {a: 1}; Object.defineProperty(o, 'b', {value: 2}); o.b"), "2");
        assert_eq!(run("Object.is(NaN, NaN)"), "true");
        assert_eq!(run("Object.is(0, -0)"), "false");
        assert_eq!(run("Object.hasOwn({a: 1}, 'a')"), "true");
        assert_eq!(run("var g = Object.groupBy([1, 2, 3], function(n) { return n % 2 ? 'odd' : 'even'; }); g.odd.length + ':' + g.even.length"), "2:1");
        assert_eq!(run("var s = Symbol('k'); var o = {}; o[s] = 5; Object.getOwnPropertySymbols(o)[0] === s"), "true");
        assert_eq!(run("({a: 1}).hasOwnProperty('a')"), "true");
        assert_eq!(run("({a: 1}).propertyIsEnumerable('a')"), "true");
        assert_eq!(run("Object.prototype.toString.call([])"), "[object Array]");
        assert_eq!(run("Object.prototype.toString.call(new Error('x'))"), "[object Error]");
        assert_eq!(run("var o = {}; o.__proto__ = {z: 7}; o.z"), "7");
        assert_eq!(run("var o = Object.setPrototypeOf({}, {z: 7}); Object.getPrototypeOf(o).z"), "7");
        assert_eq!(run("var f = Object.freeze({a: 1}); Object.isFrozen(f) + ':' + Object.isSealed(f) + ':' + Object.isExtensible(f)"), "true:true:false");
        assert_eq!(run("var s = Object.seal({a: 1}); Object.isSealed(s) + ':' + Object.isFrozen(s)"), "true:false");
        assert_eq!(run("var o = {a: 1}; Object.preventExtensions(o); Object.isExtensible(o)"), "false");
        assert_eq!(run("var o = {}; Object.defineProperty(o, 'x', {get: function() { return 9; }}); o.x"), "9");
    }
    #[test]
    fn symbol_and_function_builtins() {
        assert_eq!(run("var s = Symbol('hi'); Symbol.prototype.toString.call(s) + ':' + Object.getOwnPropertyDescriptor(Symbol.prototype, 'description').get.call(s)"), "Symbol(hi):hi");
        assert_eq!(run("Symbol.prototype.toString.call(Symbol())"), "Symbol()");
        assert_eq!(run("Symbol.iterator === Symbol.iterator"), "true");
        assert_eq!(run("Symbol.prototype.toString.call(Symbol.iterator)"), "Symbol(Symbol.iterator)");
        assert_eq!(run("typeof Symbol.asyncDispose"), "symbol");
        assert_eq!(run("Symbol.for('x') === Symbol.for('x')"), "true");
        assert_eq!(run("Symbol.keyFor(Symbol.for('y'))"), "y");
        assert_eq!(run("Symbol.keyFor(Symbol('z')) === undefined"), "true");
        assert_eq!(run("typeof Symbol.hasInstance"), "symbol");
        assert_eq!(run("(function(a, b) { return this.x + a + b; }).call({x: 1}, 2, 3)"), "6");
        assert_eq!(run("(function(a, b) { return this.x + a + b; }).apply({x: 1}, [2, 3])"), "6");
        assert_eq!(run("var f = (function(a, b) { return this.x + a + b; }).bind({x: 1}, 2); f(3)"), "6");
        assert_eq!(run("var f = (function(a, b) { return 1; }).bind(null); f.name"), "bound ");
        assert_eq!(run("Object.keys.length"), "1");
        assert_eq!(run("Function.prototype.call.length"), "1");
        assert_eq!(run("Function.prototype.apply.length"), "2");
        assert_eq!(run("(function(){}) instanceof Function"), "true");
        assert_eq!(run("var f = function(){}; var x = {}; Function.prototype[Symbol.hasInstance].call(f, x)"), "false");
        assert_eq!(run("typeof (function() { return 1; }).toString()"), "string");
    }
}
