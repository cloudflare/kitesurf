// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Error` builtins, native error subclasses, and Aggregated Error.

pub(crate) mod stack;

use crate::atom::Atom;
use crate::error::ErrorKind;
use crate::heap::{ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm, get_property};

use super::object::{add_method, define_data, get_global, is_callable, set_function_meta};
use super::{
    FALSE, R, TRUE, alloc_proto, arg, ctor, err, fresh_object, make_array_owned, sval, to_str,
    to_text, with_roots,
};

#[cfg(test)]
#[rustfmt::skip]
pub(crate) fn gc_native(
    vm: &mut Vm, host: &mut dyn HostHooks<Vm>, _: Value, _: &[Value],
) -> R<Value> {
    vm.collect_garbage(host);
    Ok(Value::UNDEFINED)
}

#[rustfmt::skip]
mod imp {
use super::*;
use alloc::borrow::ToOwned;
use alloc::string::String;
use alloc::vec::Vec;

const HIDDEN: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const NONE: PropertyFlags = PropertyFlags::NONE;

fn atom(vm: &mut Vm, name: &str) -> Atom {
    vm.atoms.intern(name)
}

/// Returns whether `id` is an ECMAScript error object for `Error.isError` and `toString`.
#[optimize(size)]
pub(crate) fn is_error_object(vm: &Vm, id: ObjectId) -> bool {
    stack::is_error_header(&vm.heap.header(id))
}

#[optimize(size)]
fn prototype_of(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Option<ObjectId>> {
    Ok(get_property(vm, host, value, Atom::PROTOTYPE)?.as_object())
}

#[optimize(size)]
fn proto_of(vm: &mut Vm, host: Host<'_>, this: Value, label: &str) -> R<ObjectId> {
    if let Some(id) = this.as_object()
        && matches!(vm.heap.kind_of(id), ObjectKind::NativeFn | ObjectKind::Closure)
    {
        let fast = crate::vm::constructor_prototype(vm, id);
        if let Some(Some(proto)) = fast {
            return Ok(proto);
        }
        if fast.is_none()
            && let Some(proto) = prototype_of(vm, host, this)?
        {
            return Ok(proto);
        }
    }
    let intrinsic = match label {
        "Error" => vm.intrinsics.error_proto,
        "TypeError" => vm.intrinsics.type_error_proto,
        "RangeError" => vm.intrinsics.range_error_proto,
        "ReferenceError" => vm.intrinsics.reference_error_proto,
        "SyntaxError" => vm.intrinsics.syntax_error_proto,
        "EvalError" => vm.intrinsics.eval_error_proto,
        "URIError" => vm.intrinsics.uri_error_proto,
        "AggregateError" => vm.intrinsics.promise.aggregate_error_proto,
        _ => None,
    };
    if let Some(proto) = intrinsic {
        return Ok(proto);
    }
    if let Some(ctor) = get_global(vm, label)
        && let Some(proto) = prototype_of(vm, host, ctor)?
    {
        return Ok(proto);
    }
    vm.intrinsics
        .error_proto
        .ok_or_else(|| err(ErrorKind::InternalError, "missing Error prototype"))
}

type Host<'a> = &'a mut dyn HostHooks<Vm>;

/// Called without `new`, an error constructor ignores `this`, which old class code passes along.
/// With `new` it is the constructor, or stands for the class that extends it.
fn make_error(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    (label, func): (&str, NativeFnPtr),
    message: Value,
    options: Value,
) -> R<(ObjectId, Value)> {
    let proto = if this.as_object() == vm.intrinsics.error_ctor
        && core::ptr::fn_addr_eq(func, error_ctor as NativeFnPtr)
        && let Some(proto) = vm.intrinsics.error_proto
    {
        proto
    } else {
        let constructing = crate::builtins::number::is_construct_call(vm, this, func);
        let class = if constructing { this } else { Value::UNDEFINED };
        proto_of(vm, host, class, label)?
    };
    let (id, value, needs_message) =
        if let Some(id) = stack::alloc_error(vm, proto, message.as_string()) {
            (id, Value::from_object(id), !message.is_undefined() && !message.is_string())
        } else {
            let id = fresh_object(
                vm,
                ObjectKind::Ordinary,
                SlabClass::Class2,
                ShapeId::EMPTY,
                Some(proto),
            );
            let value = Value::from_object(id);
            vm.root_temp(value);
            stack::capture(vm, id);
            (id, value, !message.is_undefined())
        };
    if needs_message {
        let string_id = to_str(vm, host, message)?;
        let message_value = Value::from_string(string_id);
        vm.root_temp(message_value);
        let _ = define_data(vm, id, Atom::MESSAGE, message_value, HIDDEN)?;
        stack::set_message(vm, id, string_id);
    }
    if options.is_object()
        && crate::builtins::reflect::object_has(vm, host, options, Atom::CAUSE)?
    {
        let cause = get_property(vm, host, options, Atom::CAUSE)?;
        vm.root_temp(cause);
        let _ = define_data(vm, id, Atom::CAUSE, cause, HIDDEN)?;
    }
    Ok((id, value))
}



fn build(
    vm: &mut Vm,
    host: Host<'_>,
    this: Value,
    args: &[Value],
    label: &str,
    func: NativeFnPtr,
) -> R<Value> {
    with_roots(vm, |vm| {
        let (_, value) = make_error(vm, host, this, (label, func), arg(args, 0), arg(args, 1))?;
        Ok(value)
    })
}

macro_rules! error_ctor {
    ($name:ident, $label:literal) => {
        fn $name(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
            build(vm, host, this, args, $label, $name)
        }
    };
}

error_ctor!(error_ctor, "Error");
error_ctor!(type_error_ctor, "TypeError");
error_ctor!(range_error_ctor, "RangeError");
error_ctor!(reference_error_ctor, "ReferenceError");
error_ctor!(syntax_error_ctor, "SyntaxError");
error_ctor!(eval_error_ctor, "EvalError");
error_ctor!(uri_error_ctor, "URIError");

/// Creates a native error object of `kind` with `message`, without reading the global.
pub fn error_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    kind: ErrorKind,
    message: &str,
) -> Result<Value, crate::error::JsError> {
    let (label, func) = match kind {
        ErrorKind::TypeError => ("TypeError", type_error_ctor as NativeFnPtr),
        ErrorKind::RangeError => ("RangeError", range_error_ctor as NativeFnPtr),
        ErrorKind::ReferenceError => ("ReferenceError", reference_error_ctor as NativeFnPtr),
        ErrorKind::SyntaxError => ("SyntaxError", syntax_error_ctor as NativeFnPtr),
        ErrorKind::EvalError => ("EvalError", eval_error_ctor as NativeFnPtr),
        ErrorKind::UriError => ("URIError", uri_error_ctor as NativeFnPtr),
        _ => ("Error", error_ctor as NativeFnPtr),
    };
    let message = sval(vm, message);
    build(vm, host, Value::UNDEFINED, &[message], label, func)
}

#[optimize(size)]
fn iterable_array(vm: &mut Vm, host: Host<'_>, value: Value) -> R<Value> {
    let not_iterable = || err(ErrorKind::TypeError, "AggregateError errors is not iterable");
    if value.is_nullish() {
        return Err(not_iterable());
    }
    let iterator_atom = Atom::from_symbol(crate::builtins::symbol::SYMBOL_ITERATOR);
    let method = get_property(vm, host, value, iterator_atom)?;
    vm.root_temp(method);
    if !is_callable(vm, method) {
        return Err(not_iterable());
    }
    let iterator = vm.call_value(method, value, &[], host)?;
    if !iterator.is_object() {
        return Err(err(ErrorKind::TypeError, "iterator is not an object"));
    }
    vm.root_temp(iterator);
    let next = get_property(vm, host, iterator, Atom::NEXT)?;
    vm.root_temp(next);
    if !is_callable(vm, next) {
        return Err(err(ErrorKind::TypeError, "iterator next is not callable"));
    }
    let mut values = Vec::new();
    loop {
        let base = vm.enter_roots();
        let step = (|| -> R<Option<Value>> {
            let result = vm.call_value(next, iterator, &[], host)?;
            if !result.is_object() {
                return Err(err(ErrorKind::TypeError, "iterator result is not an object"));
            }
            vm.root_temp(result);
            let done = get_property(vm, host, result, Atom::DONE)?;
            if crate::builtins::to_bool(vm, done) {
                return Ok(None);
            }
            let item = get_property(vm, host, result, Atom::VALUE)?;
            vm.root_temp(item);
            Ok(Some(item))
        })();
        vm.exit_roots(base);
        let Some(item) = step? else {
            break;
        };
        vm.root_temp(item);
        values.push(item);
    }
    make_array_owned(vm, values)
}

#[optimize(size)]
fn aggregate_error_ctor(vm: &mut Vm, host: Host<'_>, this: Value, args: &[Value]) -> R<Value> {
    with_roots(vm, |vm| {
        let errors_arg = arg(args, 0);
        vm.root_temp(errors_arg);
        let (id, value) = make_error(vm, host, this, ("AggregateError", aggregate_error_ctor), arg(args, 1), arg(args, 2))?;
        let errors = iterable_array(vm, host, errors_arg)?;
        vm.root_temp(errors);
        let errors_atom = atom(vm, "errors");
        let _ = define_data(vm, id, errors_atom, errors, HIDDEN)?;
        Ok(value)
    })
}

#[optimize(size)]
fn error_is_error(vm: &mut Vm, _host: Host<'_>, _this: Value, args: &[Value]) -> R<Value> {
    let marked = arg(args, 0).as_object().is_some_and(|id| is_error_object(vm, id));
    Ok(if marked { TRUE } else { FALSE })
}

#[optimize(size)]
pub(crate) fn property_text(
    vm: &mut Vm,
    host: Host<'_>,
    target: Value,
    key: &str,
    missing: &str,
) -> R<String> {
    let atom = atom(vm, key);
    let value = get_property(vm, host, target, atom)?;
    if value.is_undefined() {
        return Ok(missing.to_owned());
    }
    to_text(vm, host, value)
}

#[optimize(size)]
fn proto_to_string(vm: &mut Vm, host: Host<'_>, this: Value, _args: &[Value]) -> R<Value> {
    if !this.is_object() {
        return Err(err(ErrorKind::TypeError, "Error.prototype.toString requires an object"));
    }
    let name = property_text(vm, host, this, "name", "Error")?;
    let message = property_text(vm, host, this, "message", "")?;
    let text = if name.is_empty() {
        message
    } else if message.is_empty() {
        name
    } else {
        let mut text = name;
        text.push_str(": ");
        text.push_str(&message);
        text
    };
    Ok(sval(vm, &text))
}

#[optimize(size)]
#[inline(never)]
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
        let _ = define_data(vm, id, Atom::PROTOTYPE, Value::from_object(proto), NONE);
    }
    let _ = define_data(vm, proto, Atom::CONSTRUCTOR, value, HIDDEN);
    let name = sval(vm, label);
    let _ = define_data(vm, proto, Atom::NAME, name, HIDDEN);
    set_function_meta(vm, value, label, length);
    value
}

/// Installs the `Error` family, `AggregateError`, and `isError`.
#[optimize(size)]
#[inline(never)]
pub fn install_error_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let current = if intrinsics.error_proto.is_some() { *intrinsics } else { vm.intrinsics };
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let object_proto = current.object_proto.or(vm.intrinsics.object_proto);
        let error_proto = match current.error_proto.or(vm.intrinsics.error_proto) {
            Some(proto) => proto,
            None => super::alloc_proto(vm, object_proto),
        };
        let error_ctor = install_ctor(vm, &mut host, "Error", error_ctor, error_proto, 1);
        intrinsics.error_ctor = error_ctor.as_object();
        let message_atom = atom(vm, "message");
        let empty = sval(vm, "");
        vm.root_temp(empty);
        let error_proto_value = Value::from_object(error_proto);
        let _ = define_data(vm, error_proto, message_atom, empty, HIDDEN);
        add_method(vm, error_proto_value, "toString", proto_to_string, 0);
        stack::install_handlers(vm, error_ctor, error_proto, intrinsics);
        if let Some(ctor_id) = error_ctor.as_object() {
            add_method(vm, Value::from_object(ctor_id), "isError", error_is_error, 1);
            let limit_atom = atom(vm, "stackTraceLimit");
            let limit = Value::from_i32(stack::default_stack_trace_limit());
            let flags = PropertyFlags::WRITABLE
                .union(PropertyFlags::ENUMERABLE)
                .union(PropertyFlags::CONFIGURABLE);
            let _ = define_data(vm, ctor_id, limit_atom, limit, flags);
            let ctor_shape = vm.heap.shape_of(ctor_id);
            if let Some(slot) = vm.heap.shapes.lookup(ctor_shape, limit_atom)
                && !slot.flags.is_accessor()
            {
                intrinsics.error_ctor_shape = Some(ctor_shape);
                intrinsics.error_stack_limit_offset = slot.offset;
            }
        }
        let error_ctor_id = error_ctor.as_object();
        let subclasses: &[(&str, NativeFnPtr, u32, Option<ObjectId>)] = &[
            ("TypeError", type_error_ctor, 1, current.type_error_proto.or(vm.intrinsics.type_error_proto)),
            ("RangeError", range_error_ctor, 1, current.range_error_proto.or(vm.intrinsics.range_error_proto)),
            ("ReferenceError", reference_error_ctor, 1, current.reference_error_proto.or(vm.intrinsics.reference_error_proto)),
            ("SyntaxError", syntax_error_ctor, 1, current.syntax_error_proto.or(vm.intrinsics.syntax_error_proto)),
            ("EvalError", eval_error_ctor, 1, current.eval_error_proto.or(vm.intrinsics.eval_error_proto)),
            ("URIError", uri_error_ctor, 1, current.uri_error_proto.or(vm.intrinsics.uri_error_proto)),
            ("AggregateError", aggregate_error_ctor, 2, None),
        ];
        for &(label, func, length, proto) in subclasses {
            let proto = proto.unwrap_or_else(|| super::alloc_proto(vm, Some(error_proto)));
            let ctor_value = install_ctor(vm, &mut host, label, func, proto, length);
            if label == "TypeError" {
                intrinsics.type_error_ctor = ctor_value.as_object();
                vm.intrinsics.type_error_ctor = ctor_value.as_object();
            }
            let _ = define_data(vm, proto, message_atom, empty, HIDDEN);
            if let Some(parent) = error_ctor_id {
                let _ =
                    crate::builtins::reflect::object_set_proto(vm, &mut host, ctor_value, Some(parent));
            }
        }
        Ok(())
    });
}
}
pub use imp::{error_value, install_error_builtins};
pub(crate) use imp::is_error_object;

#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use alloc::format;
    use alloc::borrow::ToOwned;
    use alloc::string::String;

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
        assert!(text.contains(&format!("at inner ({url}:1:27)")), "{text}");
        assert!(text.contains(&format!("at {url}:1:54")), "{text}");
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
        assert!(plain_text.contains("\n    at <anonymous>:1:1"), "{plain_text}");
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
        assert!(empty_stack.contains("\n    at <anonymous>:1:1"), "{empty_stack}");
        let probe_stack = run("new Error('probe').stack");
        assert!(probe_stack.starts_with("Error: probe"), "{probe_stack}");
        assert!(probe_stack.contains("\n    at <anonymous>:1:1"), "{probe_stack}");
        assert_eq!(run("new Error().message"), "");
        assert_eq!(run("typeof new Error('m').stack"), "string");
    }
    /// Classes from before `class` call the constructor on their own object. It makes another one.
    #[test]
    fn an_error_constructor_called_as_a_function_ignores_its_receiver() {
        for (source, expected) in [
            (
                "function Old(m) { this.made = Error.call(this, m) } Old.prototype = Object.create(Error.prototype); const o = new Old('m'); [o.made === o, Object.hasOwn(o, 'message'), Object.hasOwn(o, 'stack'), o.made.message, Object.getPrototypeOf(o.made) === Error.prototype].join()",
                "false,false,false,m,true",
            ),
            (
                "const e = new RangeError('a'); e.make = TypeError; const f = e.make('b'); [f === e, e.message, f.message, f instanceof TypeError, f instanceof RangeError].join()",
                "false,a,b,true,false",
            ),
            (
                "class Errors { static Fail = TypeError } const e = Errors.Fail('x'); [e instanceof Errors, Object.getPrototypeOf(e) === TypeError.prototype].join()",
                "false,true",
            ),
            (
                "const e = new Error('a'), all = AggregateError.call(e, [1], 'b'); [all === e, 'errors' in e, all.errors.length, all.message, e.message].join()",
                "false,false,1,b,a",
            ),
            (
                "class Sub extends RangeError {} class Own extends Sub { constructor() { super('m', { cause: 1 }) } } const e = new Own; [e instanceof Own, Object.getPrototypeOf(e) === Own.prototype, e.message, e.cause].join()",
                "true,true,m,1",
            ),
            (
                "const e = Reflect.construct(TypeError, ['m'], Array); [Array.isArray(e), Object.getPrototypeOf(e) === Array.prototype, Error.isError(e)].join()",
                "false,true,true",
            ),
        ] {
            assert_eq!(run(source), expected, "{source}");
        }
    }
    #[test]
    fn error_prototype_constructor_and_own_keys() {
        let types = [
            ("Error", "constructor,name,message,toString"),
            ("EvalError", "constructor,name,message"),
            ("RangeError", "constructor,name,message"),
            ("ReferenceError", "constructor,name,message"),
            ("SyntaxError", "constructor,name,message"),
            ("TypeError", "constructor,name,message"),
            ("URIError", "constructor,name,message"),
            ("AggregateError", "constructor,name,message"),
            ("SuppressedError", "constructor,name,message"),
        ];
        for (name, keys) in types {
            let source = format!(
                "[{name}.prototype.constructor === {name}, Object.hasOwn({name}, 'constructor'), Reflect.ownKeys({name}.prototype).join()].join('|')"
            );
            assert_eq!(run(&source), format!("true|false|{keys}"), "{source}");
        }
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
    #[test]
    fn is_error_rejects_forged_brand_shapes_and_accepts_genuine_subclasses() {
        let source = r#"
            const fakeSup = Object.defineProperties({}, {
                error: { value: 1, enumerable: false },
                suppressed: { value: 2, enumerable: false },
            });
            const fakeProto1 = Object.create(Error.prototype);
            const fakeProto2 = Object.create(Object.create(Error.prototype));
            class Sub extends Error {}
            class SubSup extends SuppressedError {}
            [
                Error.isError(fakeSup),
                Object.prototype.toString.call(fakeSup),
                Error.isError(fakeProto1),
                Error.isError(fakeProto2),
                Object.prototype.toString.call(fakeProto2),
                Error.isError(new SuppressedError(1, 2, "m")),
                Error.isError(new AggregateError([], "a")),
                Error.isError(new Sub("s")),
                Error.isError(new SubSup(1, 2, "ss")),
                Object.prototype.toString.call(new Sub("s")),
            ].join("|")
        "#;
        assert_eq!(
            run(source),
            "false|[object Object]|false|false|[object Object]|true|true|true|true|[object Error]"
        );
    }
    #[test]
    fn shaped_errors_match_chrome_descriptors_and_order() {
        let source = r#"(() => {
const show=o=>Reflect.ownKeys(o).map(k=>{
const d=Object.getOwnPropertyDescriptor(o,k);
return String(k)+":"+(d.get?"G":"")+(d.set?"S":"")+
(d.writable?"w":"")+(d.configurable?"c":"");
}).join(",");
class X extends Error {}
const cases=[new Error(),new Error(undefined),new Error('x'),new Error(''),
new Error(null),new Error('x',{cause:undefined}),new Error('x',{cause:1}),
new Error(undefined,{cause:1}),new TypeError('x'),new TypeError(),
new AggregateError([1],'x'),new AggregateError([]),new X(),new X('m',{cause:1})];
const out=cases.map(show);
out.push(JSON.stringify(new Error('x')));
out.push(Object.keys(new Error('x')).length);
let m='';for(let i=0;i<4;i++)m+=new Error('m').message;
out.push(m);
return out.join('|');
})()"#;
        let expected = concat!(
            "stack:GSc|stack:GSc|stack:GSc,message:wc|stack:GSc,message:wc|",
            "stack:GSc,message:wc|stack:GSc,message:wc,cause:wc|",
            "stack:GSc,message:wc,cause:wc|stack:GSc,cause:wc|",
            "stack:GSc,message:wc|stack:GSc|",
            "stack:GSc,message:wc,errors:wc|stack:GSc,errors:wc|",
            "stack:GSc|stack:GSc,message:wc,cause:wc|{}|0|mmmm"
        );
        assert_eq!(run(source), expected, "{source}");
    }
    #[test]
    fn shaped_error_mutations_keep_shared_accessor_isolated() {
        let source = r#"(() => {
const out=[];
const e1=new Error('a'),e2=new Error('b');
Object.defineProperty(e1,'stack',{get(){return 'custom'}});
out.push(e1.stack);
out.push(typeof Object.getOwnPropertyDescriptor(e1,'stack').get);
out.push(e2.stack.startsWith('Error: b'));
out.push([e2,e1,e2,e1].map(e=>e.stack.slice(0,6)).join(','));
delete e2.stack;
out.push(Object.getOwnPropertyNames(e2).join(','));
out.push(e2.message);
out.push('stack' in e2);
const e3=new Error('c');e3.stack=1;
out.push(e3.stack);
out.push(typeof Object.getOwnPropertyDescriptor(e3,'stack').get);
const e4=Object.freeze(new Error('d'));
const d4s=Object.getOwnPropertyDescriptor(e4,'stack');
const d4m=Object.getOwnPropertyDescriptor(e4,'message');
out.push(Object.isFrozen(e4));
out.push(d4s.configurable);
out.push(d4m.writable);
out.push(e4.message);
out.push(e4.stack.startsWith('Error: d'));
const e5=new Error('e');
Object.defineProperty(e5,'message',{value:'f',writable:false,configurable:false});
out.push(e5.message);
out.push(e5.stack.startsWith('Error: e'));
const e6=new Error('g');
Object.defineProperty(e6,'stack',{value:5});
out.push(e6.stack);
out.push(Object.getOwnPropertyDescriptor(e6,'stack').value);
try{null.x}catch(e){
out.push([e instanceof TypeError,Object.getOwnPropertyNames(e).join(','),
e.stack.startsWith('TypeError:')].join(':'));
}
return out.join('|');
})()"#;
        let expected = concat!(
            "custom|function|true|Error:,custom,Error:,custom|message|b|false|",
            "1|function|true|false|false|d|true|f|true|5|5|true:stack,message:true"
        );
        assert_eq!(run(source), expected, "{source}");
    }
    #[test]
    fn error_stack_trace_limit_fast_path_respects_mutations() {
        let source = r#"(() => {
function a(){return b()}
function b(){return c()}
function c(){return new Error('z')}
const frames=e=>e.stack===undefined?'undef':e.stack.split('\n').length-1;
const out=[];
out.push(frames(a())>=3);
Error.stackTraceLimit=0;out.push(frames(a()));
Error.stackTraceLimit=2;out.push(frames(a()));
Error.stackTraceLimit=undefined;out.push(frames(a()));
Error.extra=1;Error.stackTraceLimit=1;out.push(frames(a()));
Object.defineProperty(Error,'stackTraceLimit',{get(){return 5},configurable:true});
out.push(frames(a()));
delete Error.stackTraceLimit;out.push(frames(a()));
return out.join('|');
})()"#;
        assert_eq!(run(source), "true|0|2|undef|1|undef|undef", "{source}");
    }
}
