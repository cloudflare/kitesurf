// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generator suspension records and iterator installation.

use crate::atom::Atom;
use crate::builtins::object::define_data;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_DYNAMIC_CTOR, GeneratorState, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ShapeId, Value};
use crate::vm::Vm;

use super::{GENERATOR_PROTO_GLOBAL, ITERATOR_CTOR_HIDDEN, ITERATOR_PROTO_HIDDEN, helpers, slots};
use super::super::{err, fresh_object, with_roots};

/// Records the intrinsic Iterator constructor and prototype for fallback lookups.
pub(crate) fn record_intrinsic_iterator(vm: &mut Vm, ctor: Value, proto: Value) {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    vm.declare_hidden(ctor_atom, ctor);
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.declare_hidden(proto_atom, proto);
}

/// Returns the intrinsic Iterator prototype when `callee` is the Iterator constructor.
pub(crate) fn iterator_proto(
    vm: &mut Vm,
    callee: crate::value::ObjectId,
) -> Option<crate::value::ObjectId> {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    let ctor = vm.global_binding(ctor_atom)?.value;
    if ctor.as_object() != Some(callee) {
        return None;
    }
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.global_binding(proto_atom)?.value.as_object()
}

/// Async generator suspension state.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum AsyncGeneratorState {
    #[default]
    SuspendedStart,
    SuspendedYield,
    Executing,
    Completed,
}

/// Outcome requested from the VM by a generator resume helper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratorAction {
    Run,
    Done(Value),
    Raise(Value),
}

macro_rules! suspension_record {
    ($name:ident, $state:ident, $label:literal) => {
        #[derive(Clone, Debug, Default)]
        pub struct $name {
            pub state: $state,
            pub saved: Vec<Value>,
            pub awaiting: Option<Value>,
        }
        impl $name {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn is_done(&self) -> bool {
                self.state == $state::Completed
            }
            pub fn next(&mut self, sent: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Completed => Ok(GeneratorAction::Done(Value::UNDEFINED)),
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(sent);
                        Ok(GeneratorAction::Run)
                    }
                }
            }
            pub fn r#return(&mut self, value: Value) -> Result<GeneratorAction, JsError> {
                if self.state == $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    ));
                }
                self.state = $state::Completed;
                Ok(GeneratorAction::Done(value))
            }
            pub fn throw(&mut self, error: Value) -> Result<GeneratorAction, JsError> {
                match self.state {
                    $state::Executing => Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is already running"),
                    )),
                    $state::SuspendedStart | $state::Completed => {
                        self.state = $state::Completed;
                        Ok(GeneratorAction::Raise(error))
                    }
                    $state::SuspendedYield => {
                        self.state = $state::Executing;
                        self.saved.push(error);
                        Ok(GeneratorAction::Raise(error))
                    }
                }
            }
            pub fn yield_value(&mut self, value: Value) -> Result<Value, JsError> {
                if self.state != $state::Executing {
                    return Err(err(
                        ErrorKind::TypeError,
                        concat!($label, " is not executing"),
                    ));
                }
                self.state = $state::SuspendedYield;
                self.saved.push(value);
                Ok(value)
            }
            pub fn complete(&mut self, value: Value) -> GeneratorAction {
                self.state = $state::Completed;
                GeneratorAction::Done(value)
            }
        }
    };
}

suspension_record!(GeneratorRecord, GeneratorState, "Generator");
suspension_record!(AsyncGeneratorRecord, AsyncGeneratorState, "AsyncGenerator");

fn native_set_function_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    let func = args.first().copied().unwrap_or(Value::UNDEFINED);
    let Some(source_id) = args.get(1).and_then(|value| value.as_string()) else {
        return Ok(Value::UNDEFINED);
    };
    let text = vm.heap.strings.to_rust_string_lossy(source_id);
    crate::builtins::function::set_function_source(vm, host, func, &text);
    Ok(Value::UNDEFINED)
}

fn native_try_get(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let obj = args.first().copied().unwrap_or(Value::UNDEFINED);
        let key = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        vm.root_temp(obj);
        vm.root_temp(key);
        let key_atom = match key.as_symbol() {
            Some(symbol) => Atom::from_symbol(symbol),
            None => match key.as_string() {
                Some(id) => crate::vm::ops::string_to_atom(vm, id),
                None => {
                    let text = crate::builtins::to_text(vm, host, key)?;
                    vm.atoms.intern(&text)
                }
            },
        };
        match crate::vm::get_property(vm, host, obj, key_atom) {
            Ok(value) => {
                vm.root_temp(value);
                crate::builtins::make_array(vm, &[Value::TRUE, value])
            }
            Err(error) => {
                let thrown = crate::vm::caught_value(vm, &error);
                vm.root_temp(thrown);
                crate::builtins::make_array(vm, &[Value::FALSE, thrown])
            }
        }
    })
}

pub(crate) fn mark_dynamic_ctor(vm: &mut Vm, value: Value) {
    if let Some(id) = value.as_object() {
        let mut header = vm.heap.header(id);
        header.flags |= FLAG_DYNAMIC_CTOR;
        vm.heap.set_header(id, &header);
    }
}

fn async_from_sync_create(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> Result<Value, JsError> {
    with_roots(vm, |vm| {
        let iterator = args.first().copied().unwrap_or(Value::UNDEFINED);
        let next = args.get(1).copied().unwrap_or(Value::UNDEFINED);
        vm.root_temp(iterator);
        vm.root_temp(next);
        let proto = crate::builtins::object::get_global(vm, "__ks_async_from_sync_proto")
            .and_then(|value| value.as_object())
            .ok_or_else(|| err(ErrorKind::InternalError, "async from sync proto missing"))?;
        let wrapper = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            Some(proto),
        );
        let value = Value::from_object(wrapper);
        vm.root_temp(value);
        let record = fresh_object(
            vm,
            ObjectKind::Ordinary,
            SlabClass::Class3,
            ShapeId::EMPTY,
            vm.intrinsics.object_proto,
        );
        let record_value = Value::from_object(record);
        vm.root_temp(record_value);
        for (name, field) in [
            ("iterator", iterator),
            ("next", next),
            ("done", Value::FALSE),
        ] {
            let atom = vm.atoms.intern(name);
            let _ = define_data(vm, record, atom, field, PropertyFlags::DEFAULT)?;
        }
        slots::write_slot(vm, wrapper, 2, record_value)?;
        Ok(value)
    })
}

pub(crate) fn capture_iterator_helpers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<(), JsError> {
    helpers::capture_helpers(vm, host)?;
    let atom = vm.atoms.intern("__ks_set_function_source");
    vm.remove_global(atom);
    Ok(())
}

/// Installs `Iterator`, `Iterator.from`, and ES2025 iterator helpers.
pub fn install_iterator_builtins(vm: &mut Vm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    let source_atom = vm.atoms.intern("__ks_set_function_source");
    let source_fn = vm.register_native(source_atom, native_set_function_source);
    vm.declare_global(source_atom, source_fn, true);
    let try_atom = vm.atoms.intern("__ks_try_get");
    let try_fn = vm.register_native(try_atom, native_try_get);
    vm.declare_global(try_atom, try_fn, true);
    let build_atom = vm.atoms.intern("__ks_build_dynamic_generator_function");
    let build_fn = vm.register_native(build_atom, helpers::native_build_dynamic_generator_function);
    vm.declare_global(build_atom, build_fn, true);
    let proposals = if vm.proposals {
        Value::TRUE
    } else {
        Value::FALSE
    };
    let objects =
        helpers::build_iterator_objects(vm, &mut host, proposals).expect("iterator objects");
    vm.root_temp(objects.proto);
    vm.root_temp(objects.generator_proto);
    vm.root_temp(objects.generator_func_proto);
    vm.root_temp(objects.async_gen_proto);
    vm.root_temp(objects.async_gen_func_proto);
    vm.root_temp(objects.async_func_proto);
    vm.root_temp(objects.async_from_sync_proto);
    vm.root_temp(objects.current_record);
    vm.root_temp(objects.shared);
    let create_atom = vm.atoms.intern("\0ks_async_from_sync_create");
    let create_fn = vm.register_native(create_atom, async_from_sync_create);
    vm.root_temp(create_fn);
    let hidden = [
        (GENERATOR_PROTO_GLOBAL, objects.generator_proto),
        ("__ks_async_gen_proto", objects.async_gen_proto),
        ("__ks_generator_func_proto", objects.generator_func_proto),
        ("__ks_async_gen_func_proto", objects.async_gen_func_proto),
        ("__ks_async_func_proto", objects.async_func_proto),
        ("__ks_async_from_sync_proto", objects.async_from_sync_proto),
        ("\0ks_async_from_sync_create", create_fn),
        (helpers::SHARED_VALUES, objects.shared),
        (helpers::CURRENT_RECORD, objects.current_record),
    ];
    for (name, value) in hidden {
        let atom = vm.atoms.intern(name);
        if name.starts_with('\0') {
            vm.declare_hidden(atom, value);
        } else {
            vm.declare_global(atom, value, true);
        }
    }
    helpers::install_iterator_natives(vm, &mut host, objects.proto)
        .expect("iterator native helpers");
    vm.exit_roots(base);
}
