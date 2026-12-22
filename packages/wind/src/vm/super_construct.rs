// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `super(...)` in a constructor, and in the arrows and direct evals inside one.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::host::HostHooks;
use crate::value::{ObjectId, Value};

use super::call::enter_field_init;
use super::call_cold::{fail, rooted_construct};
use super::cold_ops::error_outcome;
use super::frame::{FRAME_HAS_COLD, FRAME_IS_CONSTRUCT};
use super::{ExtOutcome, Vm, property, upvalue};

pub(crate) fn super_construct(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame_closure: ObjectId,
    args: &[Value],
) -> Result<Value, JsError> {
    let mut frame_index = vm.frames.len().saturating_sub(1);
    let mut ctor_closure = frame_closure;
    if let Some(frame) = vm.frames.get(frame_index).copied()
        && !frame.has_flag(FRAME_IS_CONSTRUCT)
    {
        // An arrow or direct eval shares the home object of the constructor it belongs to.
        let home = upvalue::closure_home(vm, frame_closure);
        for index in (0..vm.frames.len()).rev() {
            let candidate = vm.frames[index];
            if candidate.has_flag(FRAME_IS_CONSTRUCT)
                && upvalue::closure_home(vm, candidate.closure) == home
            {
                frame_index = index;
                ctor_closure = candidate.closure;
                break;
            }
        }
    }
    if !vm
        .frames
        .get(frame_index)
        .is_some_and(|frame| frame.has_flag(FRAME_IS_CONSTRUCT))
    {
        return Err(JsError::new(
            ErrorKind::ReferenceError,
            "Super constructor may only be called once",
        ));
    }
    let Some(parent_id) = vm.heap.header(ctor_closure).proto else {
        return fail("no super constructor");
    };
    let ctor_frame = vm
        .frames
        .get(frame_index)
        .copied()
        .ok_or_else(|| JsError::new(ErrorKind::InternalError, "no constructor frame"))?;
    let current_this = vm
        .regs
        .get(ctor_frame.reg_base as usize)
        .copied()
        .unwrap_or(Value::UNDEFINED);
    let new_target = vm
        .cold_frames
        .get(ctor_frame.cold_idx as usize)
        .filter(|_| ctor_frame.has_flag(FRAME_HAS_COLD))
        .map(|cold| cold.new_target)
        .filter(|value| !value.is_undefined())
        .unwrap_or(Value::from_object(ctor_closure));
    let already_initialized = current_this.is_object();
    let parent = Value::from_object(parent_id);
    let implicit = vm.heap.header(ctor_closure).aux_u32 == 1;
    let forwarded: Vec<Value> = if implicit && args.is_empty() && ctor_frame.argc > 0 {
        let start = ctor_frame.reg_base as usize + 1;
        vm.regs
            .get(start..start + usize::from(ctor_frame.argc))
            .unwrap_or(&[])
            .to_vec()
    } else {
        Vec::new()
    };
    let args = if forwarded.is_empty() {
        args
    } else {
        &forwarded
    };
    let value = rooted_construct(vm, host, parent, args, new_target, None)?;
    if already_initialized {
        return Err(JsError::new(
            ErrorKind::ReferenceError,
            "Super constructor may only be called once",
        ));
    }
    if let Some(slot) = vm.regs.get_mut(ctor_frame.reg_base as usize) {
        *slot = value;
    }
    // The constructor sets the fields itself after its own `super()`, but not after this one.
    if frame_index + 1 != vm.frames.len()
        && let Some(init) = field_init(vm, ctor_closure)
    {
        let root = vm.enter_roots();
        vm.root_temp(value);
        let result = vm.call_value(init, value, &[], host);
        vm.exit_roots(root);
        result?;
    }
    Ok(value)
}

/// Sets the fields of the object that the running constructor works on.
pub(super) fn init_fields(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, instr_pc: u32) -> ExtOutcome {
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    let Some(init) = field_init(vm, frame.closure) else {
        return ExtOutcome::Unhandled;
    };
    let object = vm.regs[frame.reg_base as usize];
    if enter_field_init(vm, init, object, instr_pc) {
        return ExtOutcome::Pushed;
    }
    match vm.call_value(init, object, &[], host) {
        Ok(_) => ExtOutcome::Continue,
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

/// The function that sets the fields of instances of the class with this constructor. It belongs
/// to that class alone: a subclass from another script has its own under the same name.
fn field_init(vm: &Vm, constructor: ObjectId) -> Option<Value> {
    let home = upvalue::closure_home(vm, constructor)?;
    let name = crate::compiler::private_atom(Atom::FIELD_INIT);
    property::own_private(vm, home, name).map(|(_, value, _)| value)
}
