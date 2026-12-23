// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Non-constructible native wrappers for Iterator helper and generator methods.

use crate::atom::Atom;
use crate::builtins::symbol::{
    SYMBOL_ASYNC_DISPOSE, SYMBOL_ASYNC_ITERATOR, SYMBOL_DISPOSE, SYMBOL_ITERATOR,
    SYMBOL_TO_STRING_TAG,
};
use crate::builtins::install::evaluate_late_builtin;
use crate::builtins::{array_get, array_len, with_roots};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_CALLABLE, FLAG_CTOR, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, SymbolId, Value};
use crate::vm::{
    GenOp, NativeFnPtr, Vm, async_generator_next, async_generator_return, async_generator_throw,
    generator_method,
};
use super::methods::ITERATOR_METHODS;
use super::prelude::ITERATOR_HELPERS;

/// The values that the prelude hands to `ITERATOR_METHODS`.
pub(super) const SHARED_VALUES: &str = "\0ks_iterator_shared";
const HELPERS_CAPTURED: &str = "\0ks_iterator_helpers_captured";
pub(super) const CURRENT_RECORD: &str = "\0ks_iterator_current_record";
const BUILD_DYNAMIC: &str = "\0ks_build_dynamic_generator_function";

/// The intrinsics the helper prelude reads, as paths from the global object.
const HELPER_INTRINSICS: [&[&str]; 15] = [
    &["Function", "prototype", "apply"],
    &["Object", "getPrototypeOf"],
    &["Object", "getOwnPropertyDescriptor"],
    &["Object", "defineProperty"],
    &["Object", "setPrototypeOf"],
    &["Promise"],
    &["Promise", "resolve"],
    &["Promise", "prototype", "then"],
    &["TypeError"],
    &["Proxy"],
    &["Reflect", "construct"],
    &["Reflect", "set"],
    &["Reflect", "deleteProperty"],
    &["String"],
    &["eval"],
];

const HELPER_NATIVES: [&str; 4] = [
    "__ks_promise_resolve",
    "__ks_promise_then",
    "__ks_promise_capability",
    "__ks_set_function_source",
];

const METHOD_FLAGS: PropertyFlags =
    PropertyFlags(PropertyFlags::WRITABLE.0 | PropertyFlags::CONFIGURABLE.0);

fn call_impl(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    hidden_name: &str,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &arg in args {
            vm.root_temp(arg);
        }
        let atom = vm.atoms.intern(hidden_name);
        if vm.global_binding(atom).is_none() {
            if is_helper_impl(hidden_name) {
                compile_helpers(vm, host)?;
            } else {
                compile_methods(vm, host)?;
            }
        }
        let func = vm
            .global_binding(atom)
            .ok_or_else(|| missing("iterator implementation"))?
            .value;
        vm.root_temp(func);
        vm.call_value(func, this, args, host)
    })
}

fn missing(what: &str) -> JsError {
    JsError::new(ErrorKind::InternalError, format!("{what} missing"))
}

fn is_helper_impl(name: &str) -> bool {
    name.starts_with("__ks_iter_impl_async_from_sync_")
        || name.starts_with("__ks_iter_impl_async_iter_")
        || name.starts_with("__ks_iter_impl_symbol_")
        || name == "__ks_generator_function_impl"
        || name == "__ks_async_generator_function_impl"
}

/// Collects the intrinsics the helper prelude reads while the realm is built.
pub(super) fn capture_helpers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    with_roots(vm, |vm| {
        let mut values = Vec::with_capacity(HELPER_INTRINSICS.len() + HELPER_NATIVES.len());
        for path in HELPER_INTRINSICS {
            let global = vm.atoms.intern(path[0]);
            let mut value = vm
                .global_binding(global)
                .map_or(Value::UNDEFINED, |binding| binding.value);
            for name in &path[1..] {
                let key = vm.atoms.intern(name);
                value = crate::vm::get_property(vm, host, value, key)?;
            }
            vm.root_temp(value);
            values.push(value);
        }
        for name in HELPER_NATIVES {
            let atom = vm.atoms.intern(name);
            let value = vm
                .global_binding(atom)
                .map_or(Value::UNDEFINED, |binding| binding.value);
            vm.root_temp(value);
            values.push(value);
        }
        let array = crate::builtins::make_array(vm, &values)?;
        let atom = vm.atoms.intern(HELPERS_CAPTURED);
        vm.declare_hidden(atom, array);
        Ok(())
    })
}

/// Compiles the helper bodies of the iterator prelude on first use.
fn compile_helpers(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    with_roots(vm, |vm| {
        let shared_atom = vm.atoms.intern(SHARED_VALUES);
        let shared = vm
            .global_binding(shared_atom)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        vm.root_temp(shared);
        let current_atom = vm.atoms.intern(CURRENT_RECORD);
        let current = vm
            .global_binding(current_atom)
            .map_or(Value::UNDEFINED, |binding| binding.value);
        vm.root_temp(current);
        let captured_atom = vm.atoms.intern(HELPERS_CAPTURED);
        let captured = vm
            .global_binding(captured_atom)
            .and_then(|binding| binding.value.as_object())
            .ok_or_else(|| missing("iterator helper intrinsics"))?;
        let mut args = Vec::with_capacity(2 + array_len(vm, captured) as usize);
        args.push(shared);
        args.push(current);
        for index in 0..array_len(vm, captured) {
            args.push(array_get(vm, captured, index));
        }
        let factory = evaluate_late_builtin(vm, host, ITERATOR_HELPERS)?;
        vm.root_temp(factory);
        let result = vm.call_value(factory, Value::UNDEFINED, &args, host)?;
        vm.root_temp(result);
        let result_id = result
            .as_object()
            .ok_or_else(|| missing("iterator helper result"))?;
        let names: [(&str, bool); 10] = [
            ("__ks_iter_impl_async_from_sync_next", false),
            ("__ks_iter_impl_async_from_sync_return", false),
            ("__ks_iter_impl_async_from_sync_throw", false),
            ("__ks_iter_impl_symbol_iterator", false),
            ("__ks_iter_impl_symbol_dispose", false),
            ("__ks_iter_impl_async_iter_iterator", false),
            ("__ks_iter_impl_async_iter_dispose", false),
            ("__ks_generator_function_impl", false),
            ("__ks_async_generator_function_impl", false),
            (BUILD_DYNAMIC, true),
        ];
        for (index, (name, hidden)) in names.into_iter().enumerate() {
            let value = array_get(vm, result_id, index as u32);
            vm.root_temp(value);
            let atom = vm.atoms.intern(name);
            if hidden {
                vm.declare_hidden(atom, value);
            } else {
                vm.declare_global(atom, value, true);
            }
        }
        Ok(())
    })
}

pub(super) fn native_build_dynamic_generator_function(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        for &arg in args {
            vm.root_temp(arg);
        }
        let atom = vm.atoms.intern(BUILD_DYNAMIC);
        if vm.global_binding(atom).is_none() {
            compile_helpers(vm, host)?;
        }
        let func = vm
            .global_binding(atom)
            .ok_or_else(|| missing("dynamic generator builder"))?
            .value;
        vm.root_temp(func);
        vm.call_value(func, Value::UNDEFINED, args, host)
    })
}

fn mark_non_constructible_fn(vm: &mut Vm, value: Value) {
    if let Some(id) = value.as_object() {
        let mut header = vm.heap.header(id);
        header.flags = (header.flags & !FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(id, &header);
        let prototype_atom = vm.atoms.intern("prototype");
        if crate::builtins::object::own_entry(vm, id, prototype_atom).is_some() {
            crate::vm::property_cold::forget_own_property(vm, id, prototype_atom);
        }
    }
}

fn iterator_constructor_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(super::ITERATOR_CTOR_HIDDEN);
    Ok(vm
        .global_binding(atom)
        .map_or(Value::UNDEFINED, |binding| binding.value))
}

fn iterator_tag_get(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Ok(crate::builtins::sval(vm, "Iterator"))
}

fn weird_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    key: Atom,
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let value = args.first().copied().unwrap_or(Value::UNDEFINED);
        vm.root_temp(value);
        let Some(this_id) = this.as_object() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "Iterator prototype setter requires an object",
            ));
        };
        let proto_atom = vm.atoms.intern(super::ITERATOR_PROTO_HIDDEN);
        let home = vm
            .global_binding(proto_atom)
            .and_then(|binding| binding.value.as_object());
        if home == Some(this_id) {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "cannot set property on Iterator.prototype",
            ));
        }
        if crate::builtins::object::own_entry(vm, this_id, key).is_none() {
            let _ = crate::builtins::object::define_data(
                vm,
                this_id,
                key,
                value,
                PropertyFlags::DEFAULT,
            )?;
            return Ok(Value::UNDEFINED);
        }
        let written = crate::vm::set_property(vm, host, this, key, value, true)?;
        if !written {
            return Err(JsError::new(ErrorKind::TypeError, "cannot set property"));
        }
        Ok(Value::UNDEFINED)
    })
}

fn iterator_constructor_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let key = vm.atoms.intern("constructor");
    weird_set(vm, host, this, args, key)
}

fn iterator_tag_set(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    weird_set(
        vm,
        host,
        this,
        args,
        Atom::from_symbol(SYMBOL_TO_STRING_TAG),
    )
}

fn shared_is_object(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    Ok(if value.as_object().is_some() {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

fn shared_is_callable(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let value = args.first().copied().unwrap_or(Value::UNDEFINED);
    Ok(if crate::builtins::object::is_callable(vm, value) {
        Value::TRUE
    } else {
        Value::FALSE
    })
}

fn shared_reflect_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let func = args.first().copied().unwrap_or(Value::UNDEFINED);
        let this_arg = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let list = args.get(2).copied().unwrap_or(Value::UNDEFINED);
        vm.root_temp(func);
        vm.root_temp(this_arg);
        vm.root_temp(list);
        let mut values = Vec::new();
        if let Some(id) = list.as_object() {
            let len = array_len(vm, id);
            values.reserve(len as usize);
            for index in 0..len {
                values.push(array_get(vm, id, index));
            }
        }
        vm.call_value(func, this_arg, &values, host)
    })
}

fn shared_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let target = args.first().copied().unwrap_or(Value::UNDEFINED);
        let name_value = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        let func = args.get(2).copied().unwrap_or(Value::UNDEFINED);
        let length_value = args.get(3).copied().unwrap_or(Value::from_i32(0));
        vm.root_temp(target);
        vm.root_temp(name_value);
        vm.root_temp(func);
        vm.root_temp(length_value);
        let name_text = crate::builtins::to_text(vm, host, name_value)?;
        let name_atom = vm.atoms.intern(&name_text);
        let length = length_value
            .as_i32()
            .or_else(|| length_value.as_f64().map(|value| value as i32))
            .unwrap_or(0)
            .max(0) as u32;
        if let Some(func_id) = func.as_object() {
            let meta_name_atom = vm.atoms.intern("name");
            let name = crate::builtins::sval(vm, &name_text);
            vm.root_temp(name);
            let _ = crate::builtins::object::define_data(
                vm,
                func_id,
                meta_name_atom,
                name,
                PropertyFlags::CONFIGURABLE,
            )?;
            let meta_length_atom = vm.atoms.intern("length");
            let _ = crate::builtins::object::define_data(
                vm,
                func_id,
                meta_length_atom,
                Value::from_i32(length as i32),
                PropertyFlags::CONFIGURABLE,
            )?;
            mark_non_constructible_fn(vm, func);
        }
        if let Some(target_id) = target.as_object() {
            let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
            let _ = crate::builtins::object::define_data(vm, target_id, name_atom, func, flags)?;
        }
        Ok(func)
    })
}

fn async_function_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        for &arg in args {
            vm.root_temp(arg);
        }
        let new_target = if let Some(target) = crate::vm::context_new_target(vm, this) {
            crate::vm::mark_new_target_prototype_read(vm, host, this);
            target
        } else if crate::builtins::number::is_construct_call(vm, this, async_function_ctor) {
            this
        } else {
            Value::UNDEFINED
        };
        vm.root_temp(new_target);
        let atom = vm.atoms.intern(BUILD_DYNAMIC);
        if vm.global_binding(atom).is_none() {
            compile_helpers(vm, host)?;
        }
        let build = vm
            .global_binding(atom)
            .ok_or_else(|| missing("dynamic generator builder"))?
            .value;
        vm.root_temp(build);
        let args_array = crate::builtins::make_array(vm, args)?;
        vm.root_temp(args_array);
        let kind = Value::from_i32(3);
        vm.call_value(
            build,
            Value::UNDEFINED,
            &[kind, args_array, new_target],
            host,
        )
    })
}

/// The objects that the iterator prelude used to create in JavaScript.
pub(super) struct IteratorObjects {
    pub proto: Value,
    pub generator_proto: Value,
    pub generator_func_proto: Value,
    pub async_gen_proto: Value,
    pub async_gen_func_proto: Value,
    pub async_func_proto: Value,
    pub async_from_sync_proto: Value,
    pub current_record: Value,
    pub shared: Value,
}

fn define_string_data(
    vm: &mut Vm,
    id: crate::value::ObjectId,
    atom: Atom,
    text: &str,
    flags: PropertyFlags,
) -> Result<(), JsError> {
    let value = crate::builtins::sval(vm, text);
    vm.root_temp(value);
    let _ = crate::builtins::object::define_data(vm, id, atom, value, flags)?;
    Ok(())
}

fn define_accessor_functions(
    vm: &mut Vm,
    target: crate::value::ObjectId,
    key: Atom,
    get_name: &str,
    set_name: &str,
    getter: NativeFnPtr,
    setter: NativeFnPtr,
) -> Result<(), JsError> {
    let get = vm.register_native(key, getter);
    vm.root_temp(get);
    mark_non_constructible_fn(vm, get);
    crate::builtins::object::set_function_meta(vm, get, get_name, 0);
    let set = vm.register_native(key, setter);
    vm.root_temp(set);
    mark_non_constructible_fn(vm, set);
    crate::builtins::object::set_function_meta(vm, set, set_name, 1);
    let _ = crate::builtins::object::define_accessor(vm, target, key, get, set, false, true)?;
    Ok(())
}

pub(super) fn build_iterator_objects(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proposals: Value,
) -> Result<IteratorObjects, JsError> {
    let base = vm.enter_roots();
    let outcome = (|| -> Result<IteratorObjects, JsError> {
        let object_proto = vm.intrinsics.object_proto;
        let function_proto_id = vm
            .intrinsics
            .function_proto
            .ok_or_else(|| missing("function prototype"))?;
        let proto_id = crate::builtins::alloc_proto(vm, object_proto);
        let proto = Value::from_object(proto_id);
        vm.root_temp(proto);
        let generator_proto_id = crate::builtins::alloc_proto(vm, Some(proto_id));
        let generator_proto = Value::from_object(generator_proto_id);
        vm.root_temp(generator_proto);
        let generator_func_proto_id = crate::builtins::alloc_proto(vm, Some(function_proto_id));
        let generator_func_proto = Value::from_object(generator_func_proto_id);
        vm.root_temp(generator_func_proto);
        let async_iter_proto_id = crate::builtins::alloc_proto(vm, object_proto);
        let async_iter_proto = Value::from_object(async_iter_proto_id);
        vm.root_temp(async_iter_proto);
        let async_gen_proto_id = crate::builtins::alloc_proto(vm, Some(async_iter_proto_id));
        let async_gen_proto = Value::from_object(async_gen_proto_id);
        vm.root_temp(async_gen_proto);
        let async_gen_func_proto_id = crate::builtins::alloc_proto(vm, Some(function_proto_id));
        let async_gen_func_proto = Value::from_object(async_gen_func_proto_id);
        vm.root_temp(async_gen_func_proto);
        let async_func_proto_id = crate::builtins::alloc_proto(vm, Some(function_proto_id));
        let async_func_proto = Value::from_object(async_func_proto_id);
        vm.root_temp(async_func_proto);
        let async_from_sync_proto_id = crate::builtins::alloc_proto(vm, Some(async_iter_proto_id));
        let async_from_sync_proto = Value::from_object(async_from_sync_proto_id);
        vm.root_temp(async_from_sync_proto);

        let generator_func_ctor = create_ctor(
            vm,
            host,
            "GeneratorFunction",
            generator_function_ctor,
            generator_func_proto,
            1,
            false,
        )?;
        vm.root_temp(generator_func_ctor);
        super::mark_dynamic_ctor(vm, generator_func_ctor);
        let async_gen_func_ctor = create_ctor(
            vm,
            host,
            "AsyncGeneratorFunction",
            async_generator_function_ctor,
            async_gen_func_proto,
            1,
            false,
        )?;
        vm.root_temp(async_gen_func_ctor);
        super::mark_dynamic_ctor(vm, async_gen_func_ctor);
        let async_func_ctor = create_ctor(
            vm,
            host,
            "AsyncFunction",
            async_function_ctor,
            async_func_proto,
            1,
            false,
        )?;
        vm.root_temp(async_func_ctor);
        super::mark_dynamic_ctor(vm, async_func_ctor);

        let constructor_atom = vm.atoms.intern("constructor");
        let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
        let proto_atom = vm.atoms.intern("prototype");
        define_accessor_functions(
            vm,
            proto_id,
            constructor_atom,
            "get constructor",
            "set constructor",
            iterator_constructor_get,
            iterator_constructor_set,
        )?;
        define_accessor_functions(
            vm,
            proto_id,
            tag_atom,
            "get [Symbol.toStringTag]",
            "set [Symbol.toStringTag]",
            iterator_tag_get,
            iterator_tag_set,
        )?;

        let configurable = PropertyFlags::CONFIGURABLE;
        define_string_data(vm, generator_proto_id, tag_atom, "Generator", configurable)?;
        let _ = crate::builtins::object::define_data(
            vm,
            generator_proto_id,
            constructor_atom,
            generator_func_proto,
            configurable,
        )?;
        let _ = crate::builtins::object::define_data(
            vm,
            generator_func_proto_id,
            constructor_atom,
            generator_func_ctor,
            configurable,
        )?;
        let _ = crate::builtins::object::define_data(
            vm,
            generator_func_proto_id,
            proto_atom,
            generator_proto,
            configurable,
        )?;
        define_string_data(
            vm,
            generator_func_proto_id,
            tag_atom,
            "GeneratorFunction",
            configurable,
        )?;
        define_string_data(
            vm,
            async_gen_proto_id,
            tag_atom,
            "AsyncGenerator",
            configurable,
        )?;
        let _ = crate::builtins::object::define_data(
            vm,
            async_gen_proto_id,
            constructor_atom,
            async_gen_func_proto,
            configurable,
        )?;
        let _ = crate::builtins::object::define_data(
            vm,
            async_gen_func_proto_id,
            constructor_atom,
            async_gen_func_ctor,
            configurable,
        )?;
        let _ = crate::builtins::object::define_data(
            vm,
            async_gen_func_proto_id,
            proto_atom,
            async_gen_proto,
            configurable,
        )?;
        define_string_data(
            vm,
            async_gen_func_proto_id,
            tag_atom,
            "AsyncGeneratorFunction",
            configurable,
        )?;
        let _ = crate::builtins::object::define_data(
            vm,
            async_func_proto_id,
            constructor_atom,
            async_func_ctor,
            configurable,
        )?;
        define_string_data(
            vm,
            async_func_proto_id,
            tag_atom,
            "AsyncFunction",
            configurable,
        )?;

        let record_id = crate::builtins::fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            object_proto,
        );
        let current_record = Value::from_object(record_id);
        vm.root_temp(current_record);
        let fields = [
            (
                "objectProto",
                object_proto.map_or(Value::UNDEFINED, Value::from_object),
            ),
            ("functionProto", Value::from_object(function_proto_id)),
            ("iteratorProto", proto),
            ("generatorProto", generator_proto),
            ("generatorFuncProto", generator_func_proto),
            ("asyncIterProto", async_iter_proto),
            ("asyncGenProto", async_gen_proto),
            ("asyncGenFuncProto", async_gen_func_proto),
            ("asyncFuncProto", async_func_proto),
        ];
        for (name, value) in fields {
            let atom = vm.atoms.intern(name);
            let _ = crate::builtins::object::define_data(
                vm,
                record_id,
                atom,
                value,
                PropertyFlags::DEFAULT,
            )?;
        }
        super::slots::write_slot(vm, function_proto_id, 3, current_record)?;

        let is_object_atom = vm.atoms.intern("isObject");
        let is_object = vm.register_native(is_object_atom, shared_is_object);
        vm.root_temp(is_object);
        let is_callable_atom = vm.atoms.intern("isCallable");
        let is_callable = vm.register_native(is_callable_atom, shared_is_callable);
        vm.root_temp(is_callable);
        let reflect_apply_atom = vm.atoms.intern("reflectApply");
        let reflect_apply = vm.register_native(reflect_apply_atom, shared_reflect_apply);
        vm.root_temp(reflect_apply);
        let method_atom = vm.atoms.intern("method");
        let method = vm.register_native(method_atom, shared_method);
        vm.root_temp(method);
        let slot_get_atom = vm.atoms.intern("slotGet");
        let slot_get = vm.register_native(slot_get_atom, super::slots::native_slot_get);
        vm.root_temp(slot_get);
        let slot_set_atom = vm.atoms.intern("slotSet");
        let slot_set = vm.register_native(slot_set_atom, super::slots::native_slot_set);
        vm.root_temp(slot_set);
        let object_ctor = crate::builtins::object::get_global(vm, "Object")
            .ok_or_else(|| missing("Object constructor"))?;
        let create_atom = vm.atoms.intern("create");
        let create = crate::vm::get_property(vm, host, object_ctor, create_atom)?;
        vm.root_temp(create);
        let shared = crate::builtins::make_array(
            vm,
            &[
                proto,
                is_object,
                is_callable,
                reflect_apply,
                method,
                slot_get,
                slot_set,
                create,
                proposals,
            ],
        )?;
        vm.root_temp(shared);

        if let Some(array_iter_proto) = vm.intrinsics.array_iterator.proto {
            let mut header = vm.heap.header(array_iter_proto);
            if header.proto != Some(proto_id) {
                header.proto = Some(proto_id);
                vm.heap.set_header(array_iter_proto, &header);
                vm.heap.shapes.bump_proto_for_object(array_iter_proto);
            }
        }

        Ok(IteratorObjects {
            proto,
            generator_proto,
            generator_func_proto,
            async_gen_proto,
            async_gen_func_proto,
            async_func_proto,
            async_from_sync_proto,
            current_record,
            shared,
        })
    })();
    vm.exit_roots(base);
    outcome
}

/// Compiles the bodies of all `Iterator` methods and stores them where `call_impl` looks.
fn compile_methods(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let shared_atom = vm.atoms.intern(SHARED_VALUES);
    let shared = vm
        .global_binding(shared_atom)
        .and_then(|binding| binding.value.as_object())
        .ok_or_else(|| missing("iterator prelude"))?;
    let values: Vec<Value> = (0..array_len(vm, shared))
        .map(|index| array_get(vm, shared, index))
        .collect();
    let factory = evaluate_late_builtin(vm, host, ITERATOR_METHODS)?;
    vm.root_temp(factory);
    let methods = vm.call_value(factory, Value::UNDEFINED, &values, host)?;
    vm.root_temp(methods);
    let proposals: &[MethodSpec] = if vm.proposals { &PROPOSAL_METHODS } else { &[] };
    for &(name, _, _) in PROTO_METHODS.iter().chain(proposals).chain(&STATIC_METHODS) {
        let key = vm.atoms.intern(name);
        let body = crate::vm::get_property(vm, host, methods, key)?;
        let atom = vm.atoms.intern(&format!("__ks_iter_impl_{name}"));
        vm.declare_global(atom, body, true);
    }
    Ok(())
}

macro_rules! impl_wrapper {
    ($fn_name:ident, $impl_name:literal) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            call_impl(vm, host, $impl_name, this, args)
        }
    };
}

macro_rules! generator_wrapper {
    ($fn_name:ident, $op:expr) => {
        fn $fn_name(
            vm: &mut Vm,
            host: &mut dyn HostHooks<Vm>,
            this: Value,
            args: &[Value],
        ) -> Result<Value, JsError> {
            generator_method(vm, host, this, args, $op)
        }
    };
}

impl_wrapper!(map, "__ks_iter_impl_map");
impl_wrapper!(filter, "__ks_iter_impl_filter");
impl_wrapper!(take, "__ks_iter_impl_take");
impl_wrapper!(drop, "__ks_iter_impl_drop");
impl_wrapper!(flat_map, "__ks_iter_impl_flatMap");
impl_wrapper!(reduce, "__ks_iter_impl_reduce");
impl_wrapper!(to_array, "__ks_iter_impl_toArray");
impl_wrapper!(for_each, "__ks_iter_impl_forEach");
impl_wrapper!(some, "__ks_iter_impl_some");
impl_wrapper!(every, "__ks_iter_impl_every");
impl_wrapper!(find, "__ks_iter_impl_find");
impl_wrapper!(includes, "__ks_iter_impl_includes");
impl_wrapper!(join, "__ks_iter_impl_join");
impl_wrapper!(chunks, "__ks_iter_impl_chunks");
impl_wrapper!(windows, "__ks_iter_impl_windows");
impl_wrapper!(from, "__ks_iter_impl_from");
impl_wrapper!(concat, "__ks_iter_impl_concat");
impl_wrapper!(zip, "__ks_iter_impl_zip");
impl_wrapper!(zip_keyed, "__ks_iter_impl_zipKeyed");
impl_wrapper!(symbol_iterator, "__ks_iter_impl_symbol_iterator");
impl_wrapper!(symbol_dispose, "__ks_iter_impl_symbol_dispose");
generator_wrapper!(gen_next, GenOp::Next);
generator_wrapper!(gen_return, GenOp::Return);
generator_wrapper!(gen_throw, GenOp::Throw);
impl_wrapper!(async_from_sync_next, "__ks_iter_impl_async_from_sync_next");
impl_wrapper!(
    async_from_sync_return,
    "__ks_iter_impl_async_from_sync_return"
);
impl_wrapper!(
    async_from_sync_throw,
    "__ks_iter_impl_async_from_sync_throw"
);
impl_wrapper!(async_iter_iterator, "__ks_iter_impl_async_iter_iterator");
impl_wrapper!(async_iter_dispose, "__ks_iter_impl_async_iter_dispose");
impl_wrapper!(generator_function_ctor, "__ks_generator_function_impl");
impl_wrapper!(
    async_generator_function_ctor,
    "__ks_async_generator_function_impl"
);

/// Name, native entry point and `length` of a method.
type MethodSpec = (&'static str, NativeFnPtr, i32);

const PROTO_METHODS: [MethodSpec; 13] = [
    ("map", map, 1),
    ("filter", filter, 1),
    ("take", take, 1),
    ("drop", drop, 1),
    ("flatMap", flat_map, 1),
    ("reduce", reduce, 1),
    ("toArray", to_array, 0),
    ("forEach", for_each, 1),
    ("some", some, 1),
    ("every", every, 1),
    ("find", find, 1),
    ("includes", includes, 1),
    ("join", join, 1),
];

const PROPOSAL_METHODS: [MethodSpec; 2] = [("chunks", chunks, 1), ("windows", windows, 1)];

const STATIC_METHODS: [MethodSpec; 4] = [
    ("from", from, 1),
    ("concat", concat, 0),
    ("zip", zip, 1),
    ("zipKeyed", zip_keyed, 1),
];

fn define_method(
    vm: &mut Vm,
    target: Value,
    key: Atom,
    meta_name: &str,
    wrapper: NativeFnPtr,
    length: i32,
) -> Result<(), JsError> {
    let native = vm.register_native(key, wrapper);
    let Some(native_id) = native.as_object() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "native method missing",
        ));
    };
    let mut header = vm.heap.header(native_id);
    header.flags =
        (header.flags & !FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE | FLAG_CALLABLE;
    vm.heap.set_header(native_id, &header);
    crate::builtins::object::set_function_meta(vm, native, meta_name, length as u32);
    let Some(target_id) = target.as_object() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "method target missing",
        ));
    };
    crate::builtins::object::define_data(vm, target_id, key, native, METHOD_FLAGS)?;
    Ok(())
}

fn install_group(
    vm: &mut Vm,
    target: Value,
    specs: &[(&'static str, NativeFnPtr, i32)],
) -> Result<(), JsError> {
    for &(name, wrapper, length) in specs {
        let key = vm.atoms.intern(name);
        define_method(vm, target, key, name, wrapper, length)?;
    }
    Ok(())
}

fn install_symbol_group(
    vm: &mut Vm,
    target: Value,
    specs: &[(SymbolId, &'static str, NativeFnPtr)],
) -> Result<(), JsError> {
    for &(sym, meta_name, wrapper) in specs {
        let key = Atom::from_symbol(sym);
        define_method(vm, target, key, meta_name, wrapper, 0)?;
    }
    Ok(())
}

fn create_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    name: &str,
    wrapper: NativeFnPtr,
    proto: Value,
    length: i32,
    declare_global: bool,
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, wrapper);
    let Some(native_id) = native.as_object() else {
        return Err(JsError::new(
            ErrorKind::InternalError,
            "native constructor missing",
        ));
    };
    let mut header = vm.heap.header(native_id);
    header.flags =
        (header.flags & !crate::builtins::FLAG_NON_CONSTRUCTIBLE) | FLAG_CTOR | FLAG_CALLABLE;
    if !declare_global && let Some(function) = crate::builtins::object::get_global(vm, "Function") {
        header.proto = function.as_object();
    }
    vm.heap.set_header(native_id, &header);
    crate::builtins::object::set_function_meta(vm, native, name, length as u32);
    let proto_atom = vm.atoms.intern("prototype");
    crate::builtins::object::define_data(vm, native_id, proto_atom, proto, PropertyFlags::NONE)?;
    if declare_global {
        vm.declare_global(atom, native, true);
        if let Some(global) = vm.global_object {
            crate::builtins::object::define_data(
                vm,
                global,
                atom,
                native,
                PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE),
            )?;
        }
    }
    let _ = host;
    Ok(native)
}

const ITERATOR_CTOR_SOURCE: &str = r#"(function(oldIterator) {
  "use strict";
  var proto = oldIterator.prototype;
  function Iterator() {
    if (new.target === undefined || new.target === Iterator) {
      throw new TypeError("Iterator is not callable or constructible");
    }
  }
  var define = Object.defineProperty;
  define(Iterator, "prototype", { value: proto, writable: false, enumerable: false, configurable: false });
  define(Iterator, "name", { value: "Iterator", writable: false, enumerable: false, configurable: true });
  define(Iterator, "length", { value: 0, writable: false, enumerable: false, configurable: true });
  return Iterator;
})"#;

fn create_iterator_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Value,
) -> Result<Value, JsError> {
    let base = vm.enter_roots();
    vm.root_temp(proto);
    let outcome = (|| -> Result<Value, JsError> {
        let carrier = crate::builtins::fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let carrier_value = Value::from_object(carrier);
        vm.root_temp(carrier_value);
        let proto_atom = vm.atoms.intern("prototype");
        let _ = crate::builtins::object::define_data(
            vm,
            carrier,
            proto_atom,
            proto,
            PropertyFlags::DEFAULT,
        )?;
        let factory = vm.eval_source(ITERATOR_CTOR_SOURCE, host)?;
        vm.root_temp(factory);
        let ctor = vm.call_value(factory, Value::UNDEFINED, &[carrier_value], host)?;
        vm.root_temp(ctor);
        let atom = vm.atoms.intern("Iterator");
        vm.declare_global(atom, ctor, true);
        if let Some(global) = vm.global_object {
            crate::builtins::object::define_data(
                vm,
                global,
                atom,
                ctor,
                PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE),
            )?;
        }
        Ok(ctor)
    })();
    vm.exit_roots(base);
    outcome
}

fn proto_of(vm: &Vm, value: Value) -> Option<Value> {
    let id = value.as_object()?;
    let proto = vm.heap.header(id).proto?;
    Some(Value::from_object(proto))
}

pub(super) fn install_iterator_natives(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Value,
) -> Result<(), JsError> {
    let base = vm.enter_roots();
    vm.root_temp(proto);
    let outcome = (|| -> Result<(), JsError> {
        install_symbol_group(
            vm,
            proto,
            &[
                (SYMBOL_ITERATOR, "[Symbol.iterator]", symbol_iterator),
                (SYMBOL_DISPOSE, "[Symbol.dispose]", symbol_dispose),
            ],
        )?;
        let proposals: &[MethodSpec] = if vm.proposals { &PROPOSAL_METHODS } else { &[] };
        for &(name, wrapper, length) in PROTO_METHODS.iter().chain(proposals) {
            let key = vm.atoms.intern(name);
            define_method(vm, proto, key, name, wrapper, length)?;
        }
        let generator_proto = crate::builtins::object::get_global(vm, "__ksGeneratorProto")
            .ok_or_else(|| JsError::new(ErrorKind::InternalError, "generator proto missing"))?;
        vm.root_temp(generator_proto);
        let methods: [(&str, NativeFnPtr); 3] = [
            ("next", gen_next),
            ("return", gen_return),
            ("throw", gen_throw),
        ];
        for (name, method) in methods {
            let key = vm.atoms.intern(name);
            define_method(vm, generator_proto, key, name, method, 1)?;
        }
        let async_gen_proto = crate::builtins::object::get_global(vm, "__ks_async_gen_proto")
            .ok_or_else(|| {
                JsError::new(ErrorKind::InternalError, "async generator proto missing")
            })?;
        vm.root_temp(async_gen_proto);
        let async_methods: [(&str, NativeFnPtr); 3] = [
            ("next", async_generator_next),
            ("return", async_generator_return),
            ("throw", async_generator_throw),
        ];
        for (name, method) in async_methods {
            let key = vm.atoms.intern(name);
            define_method(vm, async_gen_proto, key, name, method, 1)?;
        }
        let async_from_sync_proto =
            crate::builtins::object::get_global(vm, "__ks_async_from_sync_proto").ok_or_else(
                || JsError::new(ErrorKind::InternalError, "async from sync proto missing"),
            )?;
        vm.root_temp(async_from_sync_proto);
        install_group(
            vm,
            async_from_sync_proto,
            &[
                ("next", async_from_sync_next, 1),
                ("return", async_from_sync_return, 1),
                ("throw", async_from_sync_throw, 1),
            ],
        )?;
        let async_iter_proto = proto_of(vm, async_gen_proto).ok_or_else(|| {
            JsError::new(ErrorKind::InternalError, "async iterator proto missing")
        })?;
        vm.root_temp(async_iter_proto);
        install_symbol_group(
            vm,
            async_iter_proto,
            &[
                (
                    SYMBOL_ASYNC_ITERATOR,
                    "[Symbol.asyncIterator]",
                    async_iter_iterator,
                ),
                (
                    SYMBOL_ASYNC_DISPOSE,
                    "[Symbol.asyncDispose]",
                    async_iter_dispose,
                ),
            ],
        )?;
        let iter_native = create_iterator_ctor(vm, host, proto)?;
        vm.root_temp(iter_native);
        crate::builtins::generator::record_intrinsic_iterator(vm, iter_native, proto);
        for &(name, wrapper, length) in &STATIC_METHODS {
            let key = vm.atoms.intern(name);
            define_method(vm, iter_native, key, name, wrapper, length)?;
        }
        Ok(())
    })();
    vm.exit_roots(base);
    outcome
}

#[cfg(test)]
mod tests {
    #[test]
    fn iterator_constructor_rejects_direct_calls_and_construction() {
        let source = r#"(() => {
          var thrown = [];
          try { new Iterator(); } catch (e) { thrown.push(e instanceof TypeError); }
          try { new Iterator(1); } catch (e) { thrown.push(e instanceof TypeError); }
          try { Iterator(); } catch (e) { thrown.push(e instanceof TypeError); }
          class Sub extends Iterator {}
          var sub = new Sub();
          return [thrown.join(","), sub instanceof Sub, sub instanceof Iterator].join("|");
        })()"#;
        assert_eq!(
            crate::eval_fresh(source).expect("iterator ctor"),
            "true,true,true|true|true"
        );
    }

    /// Runs `setup` before the first call of a method, which is when the bodies are compiled.
    #[test]
    fn methods_compiled_late_use_the_values_of_the_fresh_realm() {
        for setup in [
            "",
            "Object.create = Object.defineProperty = function () { throw 1 };",
            "globalThis.Iterator = null;",
            "Object.defineProperty(Object.prototype, 'map', { set() { throw 1 }, configurable: true });",
        ] {
            let source = format!(
                "{setup} function* g() {{ yield 1; yield 2; yield 3 }} \
                 var helper = g().map(function (x) {{ return x * 2 }}); \
                 var names = Object.getOwnPropertyNames(Object.getPrototypeOf(helper)); \
                 [helper.toArray(), g().drop(1).take(1).toArray(), names].join('|')"
            );
            assert_eq!(
                crate::eval_fresh(&source).expect(setup),
                "2,4,6|2|next,return",
                "{setup}"
            );
        }
    }

    #[test]
    fn method_bodies_are_not_visible_to_the_page() {
        let source = r#"
            var stack;
            function* g() { yield 1 }
            g().forEach(function callback() { stack = new Error("x").stack });
            [stack.includes("callback"), /applyOrClose|callMethod|reflectApply/.test(stack),
             Iterator.prototype.map.name, Iterator.prototype.map.length,
             "prototype" in g().map(String).next, typeof __ks_iter_impl_map].join()
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("page view"),
            "true,false,map,1,false,undefined"
        );
    }

    #[test]
    fn helper_bodies_use_the_intrinsics_of_the_fresh_realm() {
        let source = r#"
            var GF = Object.getPrototypeOf(function* () {}).constructor;
            var AF = Object.getPrototypeOf(async function () {}).constructor;
            Object.defineProperty = Object.getOwnPropertyDescriptor = function () { throw new Error('page'); };
            Object.setPrototypeOf = Object.getPrototypeOf = function () { throw new Error('page'); };
            globalThis.String = function () { throw new Error('page'); };
            globalThis.eval = function () { throw new Error('page'); };
            globalThis.Proxy = function () { throw new Error('page'); };
            globalThis.TypeError = function () { throw new Error('page'); };
            globalThis.Reflect = {
              set: function () { throw new Error('page'); },
              deleteProperty: function () { throw new Error('page'); }
            };
            var gen = new GF('a', 'yield a');
            var asyncFn = new AF('a', 'return a');
            var out = [typeof gen, gen.name, gen.length, gen(4).next().value,
                       typeof asyncFn, asyncFn.name, asyncFn.length].join('|');
            out;
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("generator helpers"),
            "function|anonymous|1|4|function|anonymous|1"
        );
    }

    #[test]
    fn async_from_sync_uses_the_promise_of_the_fresh_realm() {
        let mut engine = crate::Engine::new().expect("engine");
        let setup = r#"
            var log = [];
            Promise.resolve = function () { throw new Error('page resolve'); };
            Promise.prototype.then = function () { throw new Error('page then'); };
            globalThis.Promise = null;
            globalThis.TypeError = function () { throw new Error('page'); };
            (async function () {
              for await (var value of [1, 2]) { log.push(value); }
              log.push('done');
            })();
        "#;
        engine.eval_script(setup).expect("setup");
        assert_eq!(
            engine.eval_script("log.join(',')").expect("log"),
            "1,2,done"
        );
    }

    #[test]
    fn symbol_dispose_uses_the_intrinsics_of_the_fresh_realm() {
        let source = r#"
            var log = [];
            var dispose = Iterator.prototype[Symbol.dispose];
            var identity = Iterator.prototype[Symbol.iterator];
            Object.defineProperty = function () { throw new Error('page'); };
            globalThis.TypeError = function () { throw new Error('page'); };
            var object = { return: function () { log.push('closed'); return {}; } };
            dispose.call(object);
            [identity.call(object) === object, log.join(',')].join('|');
        "#;
        assert_eq!(
            crate::eval_fresh(source).expect("symbol helpers"),
            "true|closed"
        );
    }
}
