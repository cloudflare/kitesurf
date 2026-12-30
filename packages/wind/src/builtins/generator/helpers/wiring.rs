// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Wiring for iterator helper objects, prototypes, and generator method tables.

use alloc::{format, vec};

use crate::builtins::meta::{MethodImpl, MethodSpec, define_method_native, install_methods};
use crate::builtins::object::{define_accessor, define_data, get_global, set_function_meta};
use crate::builtins::prelude::{CaptureMode, PreludeOutput, PreludeSpec};
use crate::builtins::symbol::{
    SYMBOL_ASYNC_DISPOSE, SYMBOL_ASYNC_ITERATOR, SYMBOL_DISPOSE, SYMBOL_ITERATOR,
};
use crate::builtins::{alloc_proto, fresh_object, make_array_owned, sval};
use crate::heap::{FLAG_CALLABLE, ObjectKind, SlabClass};
use crate::value::{ObjectId, ShapeId};
use crate::vm::{async_generator_next, async_generator_return, async_generator_throw, NativeFnPtr};

use super::super::methods::ITERATOR_METHODS;
use super::*;

const METHODS_CAPTURED: &str = "\0ks_iterator_methods_captured";

#[optimize(size)]
fn rooted_proto(vm: &mut Vm, parent: Option<ObjectId>) -> (ObjectId, Value) {
    let id = alloc_proto(vm, parent);
    (id, Value::from_object(id))
}

#[rustfmt::skip]
#[optimize(size)]
fn rooted_native(vm: &mut Vm, name: &str, func: NativeFnPtr) -> Value {
    let atom = vm.atoms.intern(name);
    define_method_native(vm, atom, name, MethodImpl::Direct(func), 0)
        .map_or(Value::UNDEFINED, Value::from_object)
}

#[rustfmt::skip]
#[optimize(size)]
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
            let display = format!("{prefix}{name}");
            let Some(id) = define_method_native(vm, key, &display, MethodImpl::Direct(func), length)
            else {
                continue;
            };
            let native = Value::from_object(id);
            vm.root_temp(native);
            *slot = native;
        }
        let _ = define_accessor(vm, target, key, pair[0], pair[1], false, true)?;
    }
    Ok(())
}

/// Builds the iterator object graph, declares its hidden globals, and returns `Iterator.prototype`.
#[rustfmt::skip]
#[optimize(size)]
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
        ITERATOR_METHODS_SPEC.capture(vm, host)?;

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

#[rustfmt::skip]
const METHODS_PATHS: [&[&str]; 9] = [
    &[SHARED_VALUES, "0"],
    &[SHARED_VALUES, "1"],
    &[SHARED_VALUES, "2"],
    &[SHARED_VALUES, "3"],
    &[SHARED_VALUES, "4"],
    &[SHARED_VALUES, "5"],
    &[SHARED_VALUES, "6"],
    &[SHARED_VALUES, "7"],
    &[SHARED_VALUES, "8"],
];

#[rustfmt::skip]
const METHODS_OUTPUTS: [PreludeOutput; 19] = [
    PreludeOutput::Property {
        key: "map",
        name: "__ks_iter_impl_map",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "filter",
        name: "__ks_iter_impl_filter",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "take",
        name: "__ks_iter_impl_take",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "drop",
        name: "__ks_iter_impl_drop",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "flatMap",
        name: "__ks_iter_impl_flatMap",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "reduce",
        name: "__ks_iter_impl_reduce",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "toArray",
        name: "__ks_iter_impl_toArray",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "forEach",
        name: "__ks_iter_impl_forEach",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "some",
        name: "__ks_iter_impl_some",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "every",
        name: "__ks_iter_impl_every",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "find",
        name: "__ks_iter_impl_find",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "includes",
        name: "__ks_iter_impl_includes",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "join",
        name: "__ks_iter_impl_join",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "chunks",
        name: "__ks_iter_impl_chunks",
        hidden: false,
        proposals_only: true,
    },
    PreludeOutput::Property {
        key: "windows",
        name: "__ks_iter_impl_windows",
        hidden: false,
        proposals_only: true,
    },
    PreludeOutput::Property {
        key: "from",
        name: "__ks_iter_impl_from",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "concat",
        name: "__ks_iter_impl_concat",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "zip",
        name: "__ks_iter_impl_zip",
        hidden: false,
        proposals_only: false,
    },
    PreludeOutput::Property {
        key: "zipKeyed",
        name: "__ks_iter_impl_zipKeyed",
        hidden: false,
        proposals_only: false,
    },
];

#[rustfmt::skip]
const ITERATOR_METHODS_SPEC: PreludeSpec = PreludeSpec {
    source: ITERATOR_METHODS,
    capture: CaptureMode::Paths {
        intrinsics: &METHODS_PATHS,
        extras: &[],
    },
    captured: METHODS_CAPTURED,
    prefix: &[],
    outputs: &METHODS_OUTPUTS,
    result_name: "",
    result_hidden: false,
};

/// Compiles the bodies of all `Iterator` methods and stores them where `call_impl` looks.
#[rustfmt::skip]
pub(super) fn compile_methods(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Result<(), JsError> {
    ITERATOR_METHODS_SPEC.ensure(vm, host)?;
    Ok(())
}

#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
fn install_global_methods(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    global: &str,
    specs: &[MethodSpec],
) -> Result<Value, JsError> {
    let atom = vm.atoms.intern(global);
    let target = vm.hidden_global(atom).ok_or_else(|| missing(global))?;
    vm.root_temp(target);
    install_methods(vm, host, target, specs);
    Ok(target)
}

#[optimize(size)]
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

const ITERATOR_CTOR_SOURCE: &str = concat!(
    r#"(function(oldIterator){"use strict";var proto=oldIterator.prototype;function Iterator(){"#,
    r#"if(new.target===undefined||new.target===Iterator){throw new TypeError("Iterator is not c"#,
    r#"allable or constructible");}}var define=Object.defineProperty;define(Iterator,"prototype"#,
    r#"",{value:proto,writable:false,enumerable:false,configurable:false});define(Iterator,"nam"#,
    r#"e",{value:"Iterator",writable:false,enumerable:false,configurable:true});define(Iterator"#,
    r#","length",{value:0,writable:false,enumerable:false,configurable:true});return Iterator;}"#,
    r#")"#
);

#[optimize(size)]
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

#[rustfmt::skip]
const GENERATOR_METHODS: [MethodSpec; 3] = [
    MethodSpec::named("next", gen_next, 1),
    MethodSpec::named("return", gen_return, 1),
    MethodSpec::named("throw", gen_throw, 1),
];

#[rustfmt::skip]
const ASYNC_GENERATOR_METHODS: [MethodSpec; 3] = [
    MethodSpec::named("next", async_generator_next, 1),
    MethodSpec::named("return", async_generator_return, 1),
    MethodSpec::named("throw", async_generator_throw, 1),
];

#[rustfmt::skip]
const ASYNC_FROM_SYNC_METHODS: [MethodSpec; 3] = [
    MethodSpec::named("next", async_from_sync_next, 1),
    MethodSpec::named("return", async_from_sync_return, 1),
    MethodSpec::named("throw", async_from_sync_throw, 1),
];

#[rustfmt::skip]
#[optimize(size)]
#[inline(never)]
pub(crate) fn install_iterator_natives(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    proto: Value,
) -> Result<(), JsError> {
    with_roots(vm, |vm| {
        vm.root_temp(proto);
        install_methods(
            vm,
            host,
            proto,
            &[
                MethodSpec::symbol(SYMBOL_ITERATOR, symbol_iterator),
                MethodSpec::symbol(SYMBOL_DISPOSE, symbol_dispose),
            ],
        );
        install_methods(vm, host, proto, &PROTO_METHODS);
        if vm.proposals {
            install_methods(vm, host, proto, &PROPOSAL_METHODS);
        }
        let generator_proto =
            install_global_methods(vm, host, "__ksGeneratorProto", &GENERATOR_METHODS)?;
        let async_gen_proto =
            install_global_methods(vm, host, "__ks_async_gen_proto", &ASYNC_GENERATOR_METHODS)?;
        install_global_methods(vm, host, "__ks_async_from_sync_proto", &ASYNC_FROM_SYNC_METHODS)?;
        let async_iter_proto = async_gen_proto
            .as_object()
            .and_then(|id| vm.heap.header(id).proto)
            .map(Value::from_object)
            .ok_or_else(|| missing("async iterator proto"))?;
        vm.root_temp(async_iter_proto);
        install_methods(
            vm,
            host,
            async_iter_proto,
            &[
                MethodSpec::symbol(SYMBOL_ASYNC_ITERATOR, async_iter_iterator),
                MethodSpec::symbol(SYMBOL_ASYNC_DISPOSE, async_iter_dispose),
            ],
        );
        crate::vm::remember_generators(vm, generator_proto, async_gen_proto, proto);
        let iter_native = create_iterator_ctor(vm, host, proto)?;
        vm.root_temp(iter_native);
        crate::builtins::generator::record_intrinsic_iterator(vm, iter_native, proto);
        install_methods(vm, host, iter_native, &STATIC_METHODS);
        Ok(())
    })
}
