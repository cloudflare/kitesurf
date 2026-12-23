// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wiring for iterator helper objects, prototypes, and generator method tables.

use crate::builtins::object::{define_accessor, define_data, get_global, set_function_meta};
use crate::builtins::symbol::{
    SYMBOL_ASYNC_DISPOSE, SYMBOL_ASYNC_ITERATOR, SYMBOL_DISPOSE, SYMBOL_ITERATOR,
};
use crate::builtins::{alloc_proto, fresh_object, make_array_owned, sval};
use crate::heap::{FLAG_CALLABLE, ObjectKind, SlabClass};
use crate::value::{ObjectId, ShapeId, SymbolId};
use crate::vm::{async_generator_next, async_generator_return, async_generator_throw};

use super::super::methods::ITERATOR_METHODS;
use super::*;

fn rooted_proto(vm: &mut Vm, parent: Option<ObjectId>) -> (ObjectId, Value) {
    let id = alloc_proto(vm, parent);
    (id, Value::from_object(id))
}

fn rooted_native(vm: &mut Vm, name: &str, func: NativeFnPtr) -> Value {
    let atom = vm.atoms.intern(name);
    vm.register_native(atom, func)
}

fn define_iterator_accessors(vm: &mut Vm, target: ObjectId) -> Result<(), JsError> {
    let specs: [(Atom, &str, NativeFnPtr, NativeFnPtr); 2] = [
        (
            Atom::CONSTRUCTOR,
            "constructor",
            iterator_constructor_get,
            iterator_constructor_set,
        ),
        (
            Atom::from_symbol(SYMBOL_TO_STRING_TAG),
            "[Symbol.toStringTag]",
            iterator_tag_get,
            iterator_tag_set,
        ),
    ];
    for (key, name, getter, setter) in specs {
        let mut pair = [Value::UNDEFINED; 2];
        for (slot, (func, prefix, length)) in pair
            .iter_mut()
            .zip([(getter, "get ", 0), (setter, "set ", 1)])
        {
            let native = vm.register_native(key, func);
            vm.root_temp(native);
            mark_non_constructible_fn(vm, native);
            let name = format!("{prefix}{name}");
            set_function_meta(vm, native, &name, length);
            *slot = native;
        }
        let _ = define_accessor(vm, target, key, pair[0], pair[1], false, true)?;
    }
    Ok(())
}

/// Builds the iterator object graph, declares its hidden globals, and returns `Iterator.prototype`.
pub(crate) fn build_iterator_objects(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proposals: Value,
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let object_proto = vm.intrinsics.object_proto;
        let function_proto_id = vm
            .intrinsics
            .function_proto
            .ok_or_else(|| missing("function prototype"))?;
        let (proto_id, proto) = rooted_proto(vm, object_proto);
        let (generator_proto_id, generator_proto) = rooted_proto(vm, Some(proto_id));
        let (generator_func_proto_id, generator_func_proto) =
            rooted_proto(vm, Some(function_proto_id));
        let (async_iter_proto_id, _) = rooted_proto(vm, object_proto);
        let (async_gen_proto_id, async_gen_proto) = rooted_proto(vm, Some(async_iter_proto_id));
        let (async_gen_func_proto_id, async_gen_func_proto) =
            rooted_proto(vm, Some(function_proto_id));
        let (async_func_proto_id, async_func_proto) = rooted_proto(vm, Some(function_proto_id));
        let (_, async_from_sync_proto) = rooted_proto(vm, Some(async_iter_proto_id));

        let ctor_specs: [(&str, NativeFnPtr, Value); 3] = [
            (
                "GeneratorFunction",
                generator_function_ctor,
                generator_func_proto,
            ),
            (
                "AsyncGeneratorFunction",
                async_generator_function_ctor,
                async_gen_func_proto,
            ),
            ("AsyncFunction", async_function_ctor, async_func_proto),
        ];
        let mut ctors = [Value::UNDEFINED; 3];
        for (ctor, (name, wrapper, proto)) in ctors.iter_mut().zip(ctor_specs) {
            let value = create_ctor(vm, name, wrapper, proto)?;
            vm.root_temp(value);
            super::super::mark_dynamic_ctor(vm, value);
            *ctor = value;
        }
        let [generator_func_ctor, async_gen_func_ctor, async_func_ctor] = ctors;

        let constructor_atom = Atom::CONSTRUCTOR;
        let tag_atom = Atom::from_symbol(SYMBOL_TO_STRING_TAG);
        let proto_atom = Atom::PROTOTYPE;
        define_iterator_accessors(vm, proto_id)?;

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
            let _ = define_data(vm, target, atom, value, configurable)?;
        }
        let tags: [(ObjectId, &str); 5] = [
            (generator_proto_id, "Generator"),
            (generator_func_proto_id, "GeneratorFunction"),
            (async_gen_proto_id, "AsyncGenerator"),
            (async_gen_func_proto_id, "AsyncGeneratorFunction"),
            (async_func_proto_id, "AsyncFunction"),
        ];
        for (target, text) in tags {
            let value = sval(vm, text);
            vm.root_temp(value);
            let _ = define_data(vm, target, tag_atom, value, configurable)?;
        }

        let record_id = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            object_proto,
        );
        let current_record = Value::from_object(record_id);
        vm.root_temp(current_record);
        let fields = [
            ("generatorProto", generator_proto),
            ("generatorFuncProto", generator_func_proto),
            ("asyncGenProto", async_gen_proto),
            ("asyncGenFuncProto", async_gen_func_proto),
            ("asyncFuncProto", async_func_proto),
        ];
        for (name, value) in fields {
            let atom = vm.atoms.intern(name);
            let _ = define_data(vm, record_id, atom, value, PropertyFlags::DEFAULT)?;
        }
        super::super::slots::write_slot(vm, function_proto_id, 3, current_record)?;

        let is_object = rooted_native(vm, "isObject", shared_is_object);
        let callable = rooted_native(vm, "isCallable", shared_is_callable);
        let apply = rooted_native(vm, "reflectApply", shared_reflect_apply);
        let method = rooted_native(vm, "method", shared_method);
        let get = rooted_native(vm, "slotGet", super::super::slots::native_slot_get);
        let set = rooted_native(vm, "slotSet", super::super::slots::native_slot_set);
        let object_ctor = get_global(vm, "Object").ok_or_else(|| missing("Object constructor"))?;
        let create_atom = vm.atoms.intern("create");
        let create = crate::vm::get_property(vm, host, object_ctor, create_atom)?;
        vm.root_temp(create);
        let shared = make_array_owned(
            vm,
            vec![
                proto, is_object, callable, apply, method, get, set, create, proposals,
            ],
        )?;
        vm.root_temp(shared);

        let hidden = [
            (super::super::GENERATOR_PROTO_GLOBAL, generator_proto),
            ("__ks_async_gen_proto", async_gen_proto),
            ("__ks_generator_func_proto", generator_func_proto),
            ("__ks_async_gen_func_proto", async_gen_func_proto),
            ("__ks_async_func_proto", async_func_proto),
            ("__ks_async_from_sync_proto", async_from_sync_proto),
            (SHARED_VALUES, shared),
            (CURRENT_RECORD, current_record),
        ];
        for (name, value) in hidden {
            let atom = vm.atoms.intern(name);
            vm.declare_hidden(atom, value);
        }

        if let Some(array_iter_proto) = vm.intrinsics.array_iterator.proto {
            let mut header = vm.heap.header(array_iter_proto);
            if header.proto != Some(proto_id) {
                header.proto = Some(proto_id);
                vm.heap.set_header(array_iter_proto, &header);
                vm.heap.shapes.bump_proto_for_object(array_iter_proto);
            }
        }
        Ok(proto)
    })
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
    mark_non_constructible_fn(vm, native);
    set_function_meta(vm, native, meta_name, length as u32);
    let Some(target_id) = target.as_object() else {
        return Err(missing("method target"));
    };
    define_data(vm, target_id, key, native, METHOD_FLAGS)?;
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

fn install_global_methods(
    vm: &mut Vm,
    global: &str,
    specs: &[MethodSpec],
) -> Result<Value, JsError> {
    let target = get_global(vm, global).ok_or_else(|| missing(global))?;
    vm.root_temp(target);
    install_group(vm, target, specs)?;
    Ok(target)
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
    if let Some(function) = get_global(vm, "Function") {
        header.proto = function.as_object();
    }
    vm.heap.set_header(native_id, &header);
    set_function_meta(vm, native, name, 1);
    define_data(vm, native_id, Atom::PROTOTYPE, proto, PropertyFlags::NONE)?;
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
    with_roots(vm, |vm| {
        vm.root_temp(proto);
        let carrier = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let carrier_value = Value::from_object(carrier);
        vm.root_temp(carrier_value);
        let _ = define_data(vm, carrier, Atom::PROTOTYPE, proto, PropertyFlags::DEFAULT)?;
        let factory = vm.eval_source(ITERATOR_CTOR_SOURCE, host)?;
        vm.root_temp(factory);
        let ctor = vm.call_value(factory, Value::UNDEFINED, &[carrier_value], host)?;
        vm.root_temp(ctor);
        let atom = vm.atoms.intern("Iterator");
        vm.declare_global(atom, ctor, true);
        if let Some(global) = vm.global_object {
            let flags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
            define_data(vm, global, atom, ctor, flags)?;
        }
        Ok(ctor)
    })
}

const GENERATOR_METHODS: [MethodSpec; 3] = [
    ("next", gen_next, 1),
    ("return", gen_return, 1),
    ("throw", gen_throw, 1),
];

const ASYNC_GENERATOR_METHODS: [MethodSpec; 3] = [
    ("next", async_generator_next, 1),
    ("return", async_generator_return, 1),
    ("throw", async_generator_throw, 1),
];

const ASYNC_FROM_SYNC_METHODS: [MethodSpec; 3] = [
    ("next", async_from_sync_next, 1),
    ("return", async_from_sync_return, 1),
    ("throw", async_from_sync_throw, 1),
];

pub(crate) fn install_iterator_natives(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Value,
) -> Result<(), JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(proto);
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
        let generator_proto = install_global_methods(vm, "__ksGeneratorProto", &GENERATOR_METHODS)?;
        crate::vm::remember_generators(vm, generator_proto, proto);
        let async_gen_proto =
            install_global_methods(vm, "__ks_async_gen_proto", &ASYNC_GENERATOR_METHODS)?;
        install_global_methods(vm, "__ks_async_from_sync_proto", &ASYNC_FROM_SYNC_METHODS)?;
        let async_iter_proto = async_gen_proto
            .as_object()
            .and_then(|id| vm.heap.header(id).proto)
            .map(Value::from_object)
            .ok_or_else(|| missing("async iterator proto"))?;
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
    })
}
