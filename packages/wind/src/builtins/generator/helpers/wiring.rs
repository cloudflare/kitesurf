// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wiring for iterator helper objects, prototypes, and generator method tables.

use crate::builtins::symbol::{
    SYMBOL_ASYNC_DISPOSE, SYMBOL_ASYNC_ITERATOR, SYMBOL_DISPOSE, SYMBOL_ITERATOR,
};
use crate::heap::{FLAG_CALLABLE, ObjectKind, SlabClass};
use crate::value::{ObjectId, ShapeId, SymbolId};
use crate::vm::{async_generator_next, async_generator_return, async_generator_throw};

use super::super::methods::ITERATOR_METHODS;
use super::*;

fn rooted_proto(vm: &mut Vm, parent: Option<ObjectId>) -> (ObjectId, Value) {
    let id = crate::builtins::alloc_proto(vm, parent);
    let value = Value::from_object(id);
    vm.root_temp(value);
    (id, value)
}

fn rooted_native(vm: &mut Vm, name: &str, func: NativeFnPtr) -> Value {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, func);
    vm.root_temp(native);
    native
}

fn dynamic_ctor(
    vm: &mut Vm,
    name: &str,
    wrapper: NativeFnPtr,
    proto: Value,
) -> Result<Value, JsError> {
    let ctor = create_ctor(vm, name, wrapper, proto)?;
    vm.root_temp(ctor);
    super::super::mark_dynamic_ctor(vm, ctor);
    Ok(ctor)
}

fn declare_global_value(vm: &mut Vm, atom: Atom, value: Value) -> Result<(), JsError> {
    vm.declare_global(atom, value, true);
    if let Some(global) = vm.global_object {
        crate::builtins::object::define_data(
            vm,
            global,
            atom,
            value,
            PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE),
        )?;
    }
    Ok(())
}

fn define_string_data(
    vm: &mut Vm,
    id: ObjectId,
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
    target: ObjectId,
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

pub(crate) fn build_iterator_objects(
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
        let (proto_id, proto) = rooted_proto(vm, object_proto);
        let (generator_proto_id, generator_proto) = rooted_proto(vm, Some(proto_id));
        let (generator_func_proto_id, generator_func_proto) =
            rooted_proto(vm, Some(function_proto_id));
        let (async_iter_proto_id, async_iter_proto) = rooted_proto(vm, object_proto);
        let (async_gen_proto_id, async_gen_proto) = rooted_proto(vm, Some(async_iter_proto_id));
        let (async_gen_func_proto_id, async_gen_func_proto) =
            rooted_proto(vm, Some(function_proto_id));
        let (async_func_proto_id, async_func_proto) = rooted_proto(vm, Some(function_proto_id));
        let (_, async_from_sync_proto) = rooted_proto(vm, Some(async_iter_proto_id));

        let generator_func_ctor = dynamic_ctor(
            vm,
            "GeneratorFunction",
            generator_function_ctor,
            generator_func_proto,
        )?;
        let async_gen_func_ctor = dynamic_ctor(
            vm,
            "AsyncGeneratorFunction",
            async_generator_function_ctor,
            async_gen_func_proto,
        )?;
        let async_func_ctor =
            dynamic_ctor(vm, "AsyncFunction", async_function_ctor, async_func_proto)?;

        let constructor_atom = Atom::CONSTRUCTOR;
        let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
        let proto_atom = Atom::PROTOTYPE;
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
        let links: [(ObjectId, Atom, Value); 7] = [
            (generator_proto_id, constructor_atom, generator_func_proto),
            (
                generator_func_proto_id,
                constructor_atom,
                generator_func_ctor,
            ),
            (generator_func_proto_id, proto_atom, generator_proto),
            (async_gen_proto_id, constructor_atom, async_gen_func_proto),
            (
                async_gen_func_proto_id,
                constructor_atom,
                async_gen_func_ctor,
            ),
            (async_gen_func_proto_id, proto_atom, async_gen_proto),
            (async_func_proto_id, constructor_atom, async_func_ctor),
        ];
        for (target, atom, value) in links {
            let _ = crate::builtins::object::define_data(vm, target, atom, value, configurable)?;
        }
        let tags: [(ObjectId, &str); 5] = [
            (generator_proto_id, "Generator"),
            (generator_func_proto_id, "GeneratorFunction"),
            (async_gen_proto_id, "AsyncGenerator"),
            (async_gen_func_proto_id, "AsyncGeneratorFunction"),
            (async_func_proto_id, "AsyncFunction"),
        ];
        for (target, text) in tags {
            define_string_data(vm, target, tag_atom, text, configurable)?;
        }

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
        super::super::slots::write_slot(vm, function_proto_id, 3, current_record)?;

        let is_object = rooted_native(vm, "isObject", shared_is_object);
        let is_callable = rooted_native(vm, "isCallable", shared_is_callable);
        let reflect_apply = rooted_native(vm, "reflectApply", shared_reflect_apply);
        let method = rooted_native(vm, "method", shared_method);
        let slot_get = rooted_native(vm, "slotGet", super::super::slots::native_slot_get);
        let slot_set = rooted_native(vm, "slotSet", super::super::slots::native_slot_set);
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
pub(super) fn compile_methods(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    let shared_atom = vm.atoms.intern(SHARED_VALUES);
    let shared = binding_value(vm, shared_atom)
        .and_then(|value| value.as_object())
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
        return Err(missing("native method"));
    };
    let mut header = vm.heap.header(native_id);
    header.flags =
        (header.flags & !FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE | FLAG_CALLABLE;
    vm.heap.set_header(native_id, &header);
    crate::builtins::object::set_function_meta(vm, native, meta_name, length as u32);
    let Some(target_id) = target.as_object() else {
        return Err(missing("method target"));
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
    name: &str,
    wrapper: NativeFnPtr,
    proto: Value,
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(name);
    let native = vm.register_native(atom, wrapper);
    let Some(native_id) = native.as_object() else {
        return Err(missing("native constructor"));
    };
    let mut header = vm.heap.header(native_id);
    header.flags =
        (header.flags & !crate::builtins::FLAG_NON_CONSTRUCTIBLE) | FLAG_CTOR | FLAG_CALLABLE;
    if let Some(function) = crate::builtins::object::get_global(vm, "Function") {
        header.proto = function.as_object();
    }
    vm.heap.set_header(native_id, &header);
    crate::builtins::object::set_function_meta(vm, native, name, 1);
    let proto_atom = Atom::PROTOTYPE;
    crate::builtins::object::define_data(vm, native_id, proto_atom, proto, PropertyFlags::NONE)?;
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
        let proto_atom = Atom::PROTOTYPE;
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
        declare_global_value(vm, atom, ctor)?;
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

pub(crate) fn install_iterator_natives(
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
        install_group(vm, proto, &PROTO_METHODS)?;
        if vm.proposals {
            install_group(vm, proto, &PROPOSAL_METHODS)?;
        }
        let generator_proto = crate::builtins::object::get_global(vm, "__ksGeneratorProto")
            .ok_or_else(|| missing("generator proto"))?;
        vm.root_temp(generator_proto);
        install_group(
            vm,
            generator_proto,
            &[
                ("next", gen_next, 1),
                ("return", gen_return, 1),
                ("throw", gen_throw, 1),
            ],
        )?;
        crate::vm::remember_generators(vm, generator_proto, proto);
        let async_gen_proto = crate::builtins::object::get_global(vm, "__ks_async_gen_proto")
            .ok_or_else(|| missing("async generator proto"))?;
        vm.root_temp(async_gen_proto);
        install_group(
            vm,
            async_gen_proto,
            &[
                ("next", async_generator_next, 1),
                ("return", async_generator_return, 1),
                ("throw", async_generator_throw, 1),
            ],
        )?;
        let async_from_sync_proto =
            crate::builtins::object::get_global(vm, "__ks_async_from_sync_proto")
                .ok_or_else(|| missing("async from sync proto"))?;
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
        let async_iter_proto =
            proto_of(vm, async_gen_proto).ok_or_else(|| missing("async iterator proto"))?;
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
        install_group(vm, iter_native, &STATIC_METHODS)?;
        Ok(())
    })();
    vm.exit_roots(base);
    outcome
}
