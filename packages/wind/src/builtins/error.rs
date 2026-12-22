// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Error` builtins, native error subclasses, and Aggregated Error.

pub(crate) mod stack;

use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{FLAG_EXOTIC, ObjectKind, SlabClass};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_own_property_desc, get_property};

use super::object::{
    add_accessor, add_method, define_data, get_global, is_callable, own_entry, set_function_meta,
};
use super::{
    FALSE, R, TRUE, alloc_proto, arg, ctor, err, fresh_object, make_array_owned, sval, to_str,
    to_text, with_roots,
};

#[rustfmt::skip]
mod imp {
use super::*;

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const NONE: PropertyFlags = PropertyFlags::NONE;

fn atom(vm: &mut Vm, name: &str) -> Atom {
    vm.atoms.intern(name)
}

fn hidden_data_own(vm: &mut Vm, id: ObjectId, name: &str) -> bool {
    let key = atom(vm, name);
    own_entry(vm, id, key).is_some_and(|entry| {
        !entry.flags.is_accessor() && !entry.flags.contains(PropertyFlags::ENUMERABLE)
    })
}

fn raw_error_mark(vm: &mut Vm, id: ObjectId) -> bool {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary {
        return false;
    }
    if header.flags & FLAG_EXOTIC != 0 {
        return true;
    }
    hidden_data_own(vm, id, "error") && hidden_data_own(vm, id, "suppressed")
}

fn has_error_data(vm: &mut Vm, id: ObjectId) -> bool {
    if raw_error_mark(vm, id) {
        return true;
    }
    // SuppressedError and default derived subclasses do not set the flag;
    // accept their custom prototypes and hidden markers, not plain fakes.
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Ordinary {
        return false;
    }
    let Some(parent) = header.proto else {
        return false;
    };
    if vm.intrinsics.error_proto == Some(parent) {
        return false;
    }
    !raw_error_mark(vm, parent) && inherits_error_proto(vm, id)
}

fn inherits_error_proto(vm: &Vm, id: ObjectId) -> bool {
    let Some(target) = vm.intrinsics.error_proto else {
        return false;
    };
    let mut cursor = vm.heap.header(id).proto;
    while let Some(current) = cursor {
        if current == target {
            return true;
        }
        let header = vm.heap.header(current);
        if header.kind == ObjectKind::Proxy || header.shape == ShapeId::PROXY {
            break;
        }
        cursor = header.proto;
    }
    false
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
    let existing = this.as_object().filter(|&id| {
        let header = vm.heap.header(id);
        let owns_payload = header.payload == 0 || header.flags & FLAG_EXOTIC != 0;
        header.kind == ObjectKind::Ordinary && owns_payload && inherits_error_proto(vm, id)
    });
    let (id, value) = match existing {
        Some(id) => {
            let value = Value::from_object(id);
            vm.root_temp(value);
            (id, value)
        }
        None => {
            let proto = proto_of(vm, host, this, label)?;
            let id = fresh_object(vm, ObjectKind::Ordinary, SlabClass::Class2, ShapeId::EMPTY, Some(proto));
            let value = Value::from_object(id);
            vm.root_temp(value);
            (id, value)
        }
    };
    stack::capture(vm, id);
    if !message.is_undefined() {
        let string_id = to_str(vm, message)?;
        let message_value = Value::from_string(string_id);
        vm.root_temp(message_value);
        let message_atom = atom(vm, "message");
        let _ = define_data(vm, id, message_atom, message_value, HIDDEN)?;
    }
    if options.is_object() {
        let cause_atom = atom(vm, "cause");
        if crate::builtins::reflect::object_has(vm, host, options, cause_atom)? {
            let cause = get_property(vm, host, options, cause_atom)?;
            vm.root_temp(cause);
            let _ = define_data(vm, id, cause_atom, cause, HIDDEN)?;
        }
    }
    Ok((id, value))
}

fn stack_getter(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "get stack requires an object"));
    };
    if !has_error_data(vm, id) {
        return Ok(Value::UNDEFINED);
    }
    stack::read(vm, host, id)
}

fn stack_setter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "set stack requires an object"));
    };
    let value = arg(args, 0);
    if !value.is_string() {
        return Err(err(ErrorKind::TypeError, "set stack requires a string"));
    }
    if vm.intrinsics.error_proto == Some(id) {
        return Err(err(ErrorKind::TypeError, "cannot set stack on Error.prototype"));
    }
    let stack_atom = atom(vm, "stack");
    let stack_value = sval(vm, "stack");
    vm.root_temp(stack_value);
    let desc = get_own_property_desc(vm, host, this, stack_value)?;
    if let Some(own) = desc {
        if (own.get.is_some() || own.set.is_some())
            && !own.set.is_some_and(|setter| is_callable(vm, setter))
        {
            return Err(err(ErrorKind::TypeError, "stack has no setter"));
        }
        if !crate::builtins::reflect::object_set(vm, host, this, stack_atom, value, this)? {
            return Err(err(ErrorKind::TypeError, "cannot set stack"));
        }
    } else {
        let prop = PropDesc::data(value, true, true, true);
        if !crate::builtins::reflect::object_define_own(vm, host, this, stack_atom, &prop)? {
            return Err(err(ErrorKind::TypeError, "cannot define stack"));
        }
    }
    Ok(Value::UNDEFINED)
}

fn error_tag_getter(vm: &mut Vm, _host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    let marked = this.as_object().is_some_and(|id| has_error_data(vm, id));
    Ok(if marked { sval(vm, "Error") } else { Value::UNDEFINED })
}

fn error_tag_setter(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    let Some(_id) = this.as_object() else {
        return Err(err(ErrorKind::TypeError, "set toStringTag requires an object"));
    };
    let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
    let prop = PropDesc::data(arg(args, 0), true, true, true);
    if !crate::builtins::reflect::object_define_own(vm, host, this, tag_atom, &prop)? {
        return Err(err(ErrorKind::TypeError, "cannot define toStringTag"));
    }
    Ok(Value::UNDEFINED)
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
    let iterator_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_ITERATOR);
    let method = get_property(vm, host, value, iterator_atom)?;
    vm.root_temp(method);
    if method.is_nullish() || !is_callable(vm, method) {
        return Err(err(ErrorKind::TypeError, "AggregateError errors is not iterable"));
    }
    let iterator = vm.call_value(method, value, &[], host)?;
    if !iterator.is_object() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    vm.root_temp(iterator);
    let next_atom = atom(vm, "next");
    let next = get_property(vm, host, iterator, next_atom)?;
    vm.root_temp(next);
    if !is_callable(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    let done_atom = atom(vm, "done");
    let value_atom = atom(vm, "value");
    let mut values = Vec::new();
    loop {
        let base = vm.enter_roots();
        let step = (|| -> R<Option<Value>> {
            let result = vm.call_value(next, iterator, &[], host)?;
            if !result.is_object() {
                return Err(err(ErrorKind::TypeError, "iterator result is not an object"));
            }
            vm.root_temp(result);
            let done = get_property(vm, host, result, done_atom)?;
            if crate::builtins::to_bool(vm, done) {
                return Ok(None);
            }
            let item = get_property(vm, host, result, value_atom)?;
            vm.root_temp(item);
            Ok(Some(item))
        })();
        vm.exit_roots(base);
        match step? {
            Some(item) => {
                vm.root_temp(item);
                values.push(item);
            }
            None => break,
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

fn error_is_error(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let marked = arg(args, 0).as_object().is_some_and(|id| has_error_data(vm, id));
    Ok(if marked { TRUE } else { FALSE })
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
pub fn install_error_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let intrinsics = if intrinsics.error_proto.is_some() { *intrinsics } else { vm.intrinsics };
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
        vm.root_temp(empty);
        let error_proto_value = Value::from_object(error_proto);
        let _ = define_data(vm, error_proto, message_atom, empty, HIDDEN);
        add_method(vm, error_proto_value, "toString", proto_to_string, 0);
        add_accessor(vm, error_proto_value, "stack", Some(stack_getter), Some(stack_setter));
        let tag_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_TO_STRING_TAG);
        let tag_getter = vm.register_native(tag_atom, error_tag_getter);
        set_function_meta(vm, tag_getter, "get [Symbol.toStringTag]", 0);
        let tag_setter = vm.register_native(tag_atom, error_tag_setter);
        set_function_meta(vm, tag_setter, "set [Symbol.toStringTag]", 1);
        let tag_desc = PropDesc::accessor(tag_getter, tag_setter, false, true);
        let _ = crate::builtins::reflect::object_define_own(vm, &mut host, error_proto_value, tag_atom, &tag_desc);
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
        let error_ctor_id = error_ctor.as_object();
        for &(label, func, proto) in sense {
            let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, Some(error_proto)));
            let _ = define_data(vm, proto, message_atom, empty, HIDDEN);
            let ctor_value = install_ctor(vm, &mut host, label, func, proto, 1);
            if let Some(error_id) = error_ctor_id {
                let _ = crate::builtins::reflect::object_set_proto(vm, &mut host, ctor_value, Some(error_id));
            }
        }
        let aggregate_proto = super::alloc_proto(vm, Some(error_proto));
        let _ = define_data(vm, aggregate_proto, message_atom, empty, HIDDEN);
        let aggregate = install_ctor(vm, &mut host, "AggregateError", aggregate_error_ctor, aggregate_proto, 2);
        if let Some(error_id) = error_ctor_id {
            let _ = crate::builtins::reflect::object_set_proto(vm, &mut host, aggregate, Some(error_id));
        }
        let suppressed_proto = super::alloc_proto(vm, Some(error_proto));
        let _ = define_data(vm, suppressed_proto, message_atom, empty, HIDDEN);
        let suppressed = install_ctor(vm, &mut host, "SuppressedError", suppressed_error_ctor, suppressed_proto, 3);
        if let Some(error_id) = error_ctor_id {
            let _ = crate::builtins::reflect::object_set_proto(vm, &mut host, suppressed, Some(error_id));
        }
        Ok(())
    });
}
}
pub use imp::install_error_builtins;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use crate::Engine;
    use crate::error::{ErrorKind, JsError};
    use crate::host::HostHooks;
    use crate::realm::Realm;
    use crate::value::{ObjectId, Value};
    use crate::vm::Vm;

    struct ReferrerHost {
        referrer: Option<String>,
    }

    impl HostHooks<Vm> for ReferrerHost {
        fn host_import_dynamic(
            &mut self,
            _vm: &mut Vm,
            _spec: Value,
            referrer: Option<&str>,
            _opts: Value,
        ) -> Result<ObjectId, JsError> {
            self.referrer = referrer.map(str::to_owned);
            Err(JsError::new(ErrorKind::TypeError, "dynamic import unsupported"))
        }
    }

    #[test]
    fn named_eval_source_threads_url_to_stack_and_dynamic_import() {
        let mut realm = Realm::new().expect("realm");
        let mut host = ReferrerHost { referrer: None };
        let url = "https://example.test/app.js";
        let script = "function inner() { return new Error('boom').stack; } inner();";
        let value = realm
            .vm
            .eval_source_named(&mut host, script, Some(url))
            .expect("stack");
        let id = value.as_string().expect("stack string");
        let text = realm.vm.heap.strings.to_rust_string_lossy(id);
        assert!(text.starts_with("Error: boom"), "{text}");
        assert!(text.contains(&format!("at inner ({url}:1:1)")), "{text}");
        assert!(text.contains(&format!("at <main> ({url}:1:1)")), "{text}");
        let error = realm
            .vm
            .eval_source_named(&mut host, "import('./dep.js');", Some(url))
            .expect_err("dynamic import fails");
        assert_eq!(error.kind, ErrorKind::TypeError);
        assert_eq!(host.referrer.as_deref(), Some(url));
        let _ = realm.vm.eval_source_named(&mut host, "import('./dep.js');", None);
        assert_eq!(host.referrer, None);
        let plain = realm
            .vm
            .eval_source_named(&mut host, "new Error('plain').stack", None)
            .expect("plain stack");
        let plain_id = plain.as_string().expect("plain string");
        let plain_text = realm.vm.heap.strings.to_rust_string_lossy(plain_id);
        assert!(plain_text.contains("\n    at <main>"), "{plain_text}");
        assert!(!plain_text.contains("at <main> ("), "{plain_text}");
    }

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
        let empty_stack = run("new Error().stack");
        assert!(empty_stack.starts_with("Error"), "{empty_stack}");
        assert!(empty_stack.contains("\n    at <main>"), "{empty_stack}");
        let probe_stack = run("new Error('probe').stack");
        assert!(probe_stack.starts_with("Error: probe"), "{probe_stack}");
        assert!(probe_stack.contains("\n    at <main>"), "{probe_stack}");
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
    fn methods_are_non_constructible_without_own_prototype() {
        assert_eq!(run("Object.getOwnPropertyDescriptor(({ m() {} }).m, 'prototype') === undefined"), "true");
        assert_eq!(run("Object.getOwnPropertyDescriptor(function(){}, 'prototype').writable"), "true");
        assert_eq!(run("Object.getOwnPropertyDescriptor(function* g(){}, 'prototype') !== undefined"), "true");
        assert_eq!(run("Object.getOwnPropertyDescriptor((class C { m() {} }).prototype.m, 'prototype') === undefined"), "true");
        assert_eq!(run("Object.getOwnPropertyDescriptor(({ get x() { return 1; } }), 'x').get.hasOwnProperty('prototype')"), "false");
        assert_eq!(run("(() => { try { new ({ m() {} }).m(); return false; } catch (e) { return e instanceof TypeError; } })()"), "true");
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
    #[test]
    fn aggregate_error_uses_iterable_to_list() {
        let rows = [
            (
                "(function(){var seq=[];var msg={toString:function(){seq.push(1);return 'm'}};var errors={[Symbol.iterator]:function(){seq.push(2);return {next:function(){seq.push(3);return {done:true}}}}};var e=new AggregateError(errors,msg);return seq.join(',')+'|'+e.message+'|'+e.errors.length})()",
                "1,2,3|m|0",
            ),
            (
                "(function(){var count=0,values=[];var it={[Symbol.iterator]:function(){return {next:function(){count++;return {done:count===3,get value(){values.push(count)}}}}}};var e=new AggregateError(it);return [count,values.join(','),e.errors.length,0 in e.errors].join('|')})()",
                "3|1,2|2|true",
            ),
            (
                "(function(){var out=[];for(var v of [undefined,null,5,'x',{}]){try{new AggregateError(v);out.push('none')}catch(e){out.push(e.name)}}return out.join('|')})()",
                "TypeError|TypeError|TypeError|none|TypeError",
            ),
            (
                "(function(){var out=[];var cases=[{[Symbol.iterator]:1},{[Symbol.iterator]:function(){return 5}},{[Symbol.iterator]:function(){return {next:5}}},{[Symbol.iterator]:function(){return {next:function(){return 5}}}}];for(var c of cases){try{new AggregateError(c);out.push('none')}catch(e){out.push(e.name)}}return out.join('|')})()",
                "TypeError|TypeError|TypeError|TypeError",
            ),
            (
                "(function(){var e=new AggregateError(new Set([1,2]),'x');return [e.errors.join(','),e.message,Object.keys(e.errors).join(',')].join('|')})()",
                "1,2|x|0,1",
            ),
            (
                "(function(){var d=Object.getOwnPropertyDescriptor(new AggregateError([1]),'errors');return [d.writable,d.enumerable,d.configurable,Array.isArray(d.value)].join('|')})()",
                "true|false|true|true",
            ),
            (
                "(function(){var closed=0;var it={[Symbol.iterator]:function(){return {next:function(){throw new RangeError('x')},return:function(){closed++;return {}}}}};try{new AggregateError(it)}catch(e){return e.name+'|'+closed}})()",
                "RangeError|0",
            ),
            (
                "(function(){var seq=[];var errors={get [Symbol.iterator](){seq.push('get');throw new RangeError('boom')}};try{new AggregateError(errors,{toString:function(){seq.push('msg');return 'm'}})}catch(e){return seq.join(',')+'|'+e.name}})()",
                "msg,get|RangeError",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(run(source), *expected, "{source}");
        }
    }
}
