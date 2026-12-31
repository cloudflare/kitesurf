// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Generator suspension records and iterator installation.

use alloc::vec::Vec;

use crate::builtins::object::define_data;
use crate::error::{ErrorKind, JsError};
use crate::heap::{FLAG_DYNAMIC_CTOR, GeneratorState, ObjectKind, SlabClass};
use crate::host::HostHooks;
use crate::shape::PropertyFlags;
use crate::value::{ObjectId, ShapeId, Value};
use crate::vm::Vm;

use super::{ITERATOR_CTOR_HIDDEN, ITERATOR_PROTO_HIDDEN, helpers, slots};
use super::super::{err, fresh_object, with_roots};

/// Records the intrinsic Iterator constructor and prototype for fallback lookups.
pub(crate) fn record_intrinsic_iterator(vm: &mut Vm, ctor: Value, proto: Value) {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    vm.declare_hidden(ctor_atom, ctor);
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.declare_hidden(proto_atom, proto);
}

/// Returns the intrinsic Iterator prototype when `callee` is the Iterator constructor.
pub(crate) fn iterator_proto(vm: &mut Vm, callee: ObjectId) -> Option<ObjectId> {
    let ctor_atom = vm.atoms.intern(ITERATOR_CTOR_HIDDEN);
    let ctor = vm.hidden_global(ctor_atom)?;
    if ctor.as_object() != Some(callee) {
        return None;
    }
    let proto_atom = vm.atoms.intern(ITERATOR_PROTO_HIDDEN);
    vm.hidden_global(proto_atom)?.as_object()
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
        let proto_atom = vm.atoms.intern("__ks_async_from_sync_proto");
        let proto = vm
            .hidden_global(proto_atom)
            .and_then(Value::as_object)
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
    helpers::capture_helpers(vm, host)
}

/// Installs `Iterator`, `Iterator.from`, and ES2025 iterator helpers using `host`.
/// Callers building a realm on a live VM pass their active embedder host here.
#[inline(never)]
pub fn install_iterator_builtins(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) {
    let base = vm.enter_roots();
    let proposals = if vm.proposals {
        Value::TRUE
    } else {
        Value::FALSE
    };
    let proto = helpers::build_iterator_objects(vm, host, proposals).expect("iterator objects");
    vm.root_temp(proto);
    let create_atom = vm.atoms.intern("\0ks_async_from_sync_create");
    let create_fn = vm.register_native(create_atom, async_from_sync_create);
    vm.declare_hidden(create_atom, create_fn);
    helpers::install_iterator_natives(vm, host, proto).expect("iterator native helpers");
    vm.exit_roots(base);
}
