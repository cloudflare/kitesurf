// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct mapped collection of an ordinary JS iterator when its `next` and mapper are plain
//! closures, avoiding a fresh `call_value` entry and generic property definition per element.

use alloc::vec::Vec;

use crate::error::{ErrorKind, JsError};
use crate::heap::ElementsKind;
use crate::host::HostHooks;
use crate::value::{ElementsId, Value};
use crate::vm::{NATIVE_WORK_PER_STEP, Vm};

use super::super::ERR_MAX_STACK;
use super::super::super::slot;
use super::{Direct, driver, range_error, read_step, run};

pub(crate) fn map_js_iterator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    iterator: Value,
    next: Value,
    mapfn: Value,
    this_arg: Value,
    close_on_err: &mut bool,
) -> Result<Option<Value>, JsError> {
    let Some(next_direct) = Direct::new(vm, next, iterator) else {
        return Ok(None);
    };
    if !next_direct.bound.is_empty() || next_direct.params != 0 {
        return Ok(None);
    }
    let Some(map_direct) = Direct::new(vm, mapfn, this_arg) else {
        return Ok(None);
    };
    let target = crate::vm::new_array(vm, ElementsKind::PackedValues(Vec::new()));
    vm.root_temp(target);
    let target_id = target.as_object().expect("packed array");
    let elements_id = vm.heap.elements_of(target_id).expect("packed elements");
    slot::with_slot(vm, |vm| {
        if !vm.enter_stack_guard(1) {
            return Err(JsError::new(ErrorKind::RangeError, ERR_MAX_STACK));
        }
        vm.clear_pending_thrown();
        driver::guarded_loop(vm, host, true, None, |vm, host, _| {
            slot::with_active_frame_guard(|| {
                map_js_loop(
                    vm,
                    host,
                    &next_direct,
                    &map_direct,
                    target,
                    elements_id,
                    close_on_err,
                )
            })
        })
    })?;
    Ok(Some(target))
}

#[allow(clippy::too_many_arguments)]
fn map_js_loop(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    next_direct: &Direct,
    map_direct: &Direct,
    target: Value,
    elements_id: ElementsId,
    close_on_err: &mut bool,
) -> Result<(), JsError> {
    let mut index = 0u64;
    loop {
        let iter_roots = vm.heap.roots.len();
        *close_on_err = false;
        vm.safe_point(host);
        vm.charge_work(NATIVE_WORK_PER_STEP)?;
        if vm.parked_gen.is_some() {
            super::super::super::iter::spill_parked(vm);
        }
        vm.clear_pending_thrown();
        next_direct.push(vm, &[], 0)?;
        let step = run(vm, host)?;
        let Some(step_id) = step.as_object() else {
            return Err(JsError::new(
                ErrorKind::TypeError,
                "iterator result is not an object",
            ));
        };
        let Some(value) = read_step(vm, host, step, step_id)? else {
            return Ok(());
        };
        if value.is_gc_managed() {
            vm.root_temp(value);
        }
        *close_on_err = true;
        if vm.parked_gen.is_some() {
            super::super::super::iter::spill_parked(vm);
        }
        vm.clear_pending_thrown();
        let idx_val = if index <= i32::MAX as u64 {
            Value::from_i32(index as i32)
        } else {
            Value::from_f64(index as f64)
        };
        if map_direct.bound.is_empty() {
            map_direct.push(vm, &[value, idx_val], 0)?;
        } else {
            map_direct.push_list(vm, &[value, idx_val])?;
        }
        let mapped = run(vm, host)?;
        let stored = index < u64::from(crate::builtins::MAX_DENSE_ARRAY_LEN)
            && vm
                .heap
                .fill_or_append_element(elements_id, index as u32, mapped)
                == Some(true);
        if !stored {
            if mapped.is_gc_managed() {
                vm.root_temp(mapped);
            }
            crate::builtins::array::create_data_property_or_throw(vm, host, target, index, mapped)?;
        }
        vm.heap.roots.truncate(iter_roots);
        index = index.checked_add(1).ok_or_else(range_error)?;
    }
}
