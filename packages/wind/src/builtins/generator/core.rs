// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generator suspension records and iterator installation.

use crate::builtins::object::{define_data, get_global};
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_DYNAMIC_CTOR, GeneratorState, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::{NativeFnPtr, Vm};

use super::{ITERATOR_CTOR_HIDDEN, ITERATOR_PROTO_HIDDEN, helpers, slots};
use super::super::{err, fresh_object, with_roots};

/// Records the intrinsic Iterator constructor and prototype for fallback lookups.
#[optimize(size)]
pub(crate) fn record_intrinsic_iterator(vm: &mut Vm, ctor: Value, proto: Value) {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    vm.declare_hidden(ctor_atom, ctor);
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.declare_hidden(proto_atom, proto);
}

/// Returns the intrinsic Iterator prototype when `callee` is the Iterator constructor.
#[optimize(size)]
pub(crate) fn iterator_proto(vm: &mut Vm, callee: ObjectId) -> Option<ObjectId> {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    let ctor = vm.global_binding(ctor_atom)?.value;
    if ctor.as_object() != Some(callee) {
        return None;
    }
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.global_binding(proto_atom)?.value.as_object()
}

/// Async generator suspension state.
pub type AsyncGeneratorState = GeneratorState;

/// Outcome requested from the VM by a generator resume helper.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GeneratorAction {
    Run,
    Done(Value),
    Raise(Value),
}

#[derive(Clone, Debug, Default)]
pub struct GeneratorRecord {
    pub state: GeneratorState,
    pub saved: Vec<Value>,
    pub awaiting: Option<Value>,
}

pub type AsyncGeneratorRecord = GeneratorRecord;

impl GeneratorRecord {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn is_done(&self) -> bool {
        self.state == GeneratorState::Completed
    }
    pub fn next(&mut self, sent: Value) -> Result<GeneratorAction, JsError> {
        match self.state {
            GeneratorState::Completed => Ok(GeneratorAction::Done(Value::UNDEFINED)),
            GeneratorState::Executing => {
                Err(err(ErrorKind::TypeError, "Generator is already running"))
            }
            GeneratorState::SuspendedStart | GeneratorState::SuspendedYield => {
                self.state = GeneratorState::Executing;
                self.saved.push(sent);
                Ok(GeneratorAction::Run)
            }
        }
    }
    pub fn r#return(&mut self, value: Value) -> Result<GeneratorAction, JsError> {
        if self.state == GeneratorState::Executing {
            return Err(err(ErrorKind::TypeError, "Generator is already running"));
        }
        self.state = GeneratorState::Completed;
        Ok(GeneratorAction::Done(value))
    }
    pub fn throw(&mut self, error: Value) -> Result<GeneratorAction, JsError> {
        match self.state {
            GeneratorState::Executing => {
                Err(err(ErrorKind::TypeError, "Generator is already running"))
            }
            GeneratorState::SuspendedStart | GeneratorState::Completed => {
                self.state = GeneratorState::Completed;
                Ok(GeneratorAction::Raise(error))
            }
            GeneratorState::SuspendedYield => {
                self.state = GeneratorState::Executing;
                self.saved.push(error);
                Ok(GeneratorAction::Raise(error))
            }
        }
    }
    pub fn yield_value(&mut self, value: Value) -> Result<Value, JsError> {
        if self.state != GeneratorState::Executing {
            return Err(err(ErrorKind::TypeError, "Generator is not executing"));
        }
        self.state = GeneratorState::SuspendedYield;
        self.saved.push(value);
        Ok(value)
    }
    pub fn complete(&mut self, value: Value) -> GeneratorAction {
        self.state = GeneratorState::Completed;
        GeneratorAction::Done(value)
    }
}

#[optimize(size)]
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

#[optimize(size)]
pub(crate) fn mark_dynamic_ctor(vm: &mut Vm, value: Value) {
    if let Some(id) = value.as_object() {
        let mut header = vm.heap.header(id);
        header.flags |= FLAG_DYNAMIC_CTOR;
        vm.heap.set_header(id, &header);
    }
}

#[optimize(size)]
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
        let proto = get_global(vm, "__ks_async_from_sync_proto")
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

#[optimize(size)]
pub(crate) fn capture_iterator_helpers(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
) -> Result<(), JsError> {
    helpers::capture_helpers(vm, host)?;
    let atom = vm.atoms.intern("__ks_set_function_source");
    vm.remove_global(atom);
    Ok(())
}

/// Interns, registers, and declares one native on the global or hidden binding.
#[inline(never)]
#[optimize(size)]
fn declare_native(vm: &mut Vm, name: &str, func: NativeFnPtr, global: bool) {
    let atom = vm.atoms.intern(name);
    let value = vm.register_native(atom, func);
    if global {
        vm.declare_global(atom, value, true);
    } else {
        vm.declare_hidden(atom, value);
    }
}

/// Installs `Iterator`, `Iterator.from`, and ES2025 iterator helpers.
#[inline(never)]
#[optimize(size)]
pub fn install_iterator_builtins(vm: &mut Vm) {
    let mut host = crate::DefaultHost;
    let base = vm.enter_roots();
    declare_native(
        vm,
        "__ks_set_function_source",
        native_set_function_source,
        true,
    );
    let proposals = if vm.proposals {
        Value::TRUE
    } else {
        Value::FALSE
    };
    let proto =
        helpers::build_iterator_objects(vm, &mut host, proposals).expect("iterator objects");
    vm.root_temp(proto);
    declare_native(
        vm,
        "\0ks_async_from_sync_create",
        async_from_sync_create,
        false,
    );
    helpers::install_iterator_natives(vm, &mut host, proto).expect("iterator native helpers");
    vm.exit_roots(base);
}
