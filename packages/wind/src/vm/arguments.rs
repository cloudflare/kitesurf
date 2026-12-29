// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Construction of the per-call `arguments` object and its parameter map.

use crate::atom::Atom;
use crate::error::JsError;
use crate::heap::{ArgumentsData, ElementsKind, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};

use crate::vm::frame::{CallFrame, FRAME_IS_STRICT};

/// Payload bit 0 of `CreateArguments` requests a mapped object.
pub(crate) const MAPPED_REQUEST: u32 = 1;
/// Set for a function with defaults, patterns or a rest parameter. Its `callee` throws.
pub(crate) const RESTRICTED_CALLEE: u32 = 1 << 31;

fn data(vm: &Vm, id: ObjectId) -> Option<&ArgumentsData> {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Arguments {
        return None;
    }
    vm.heap.arguments.get_raw(header.payload as u32)
}

/// The upvalue cell mapped to element `index`, if any.
pub(crate) fn cell_of(vm: &Vm, id: ObjectId, index: u32) -> Option<UpvalId> {
    data(vm, id)?.map.get(index as usize).copied().flatten()
}

pub(crate) fn is_mapped(vm: &Vm, id: ObjectId, index: u32) -> bool {
    cell_of(vm, id, index).is_some()
}

/// Reads a mapped element, `None` when the index is not mapped.
pub(crate) fn read_mapped(vm: &Vm, id: ObjectId, index: u32) -> Option<Value> {
    Some(upvalue::read_cell(vm, cell_of(vm, id, index)?))
}

/// Writes a mapped element, `false` when the index is not mapped.
pub(crate) fn write_mapped(vm: &mut Vm, id: ObjectId, index: u32, value: Value) -> bool {
    let Some(cell) = cell_of(vm, id, index) else {
        return false;
    };
    upvalue::write_cell(vm, cell, value)
}

/// Flags and live value of a mapped element. Attributes live in the dictionary when they
/// differ from the default, otherwise they are the default data attributes.
pub(crate) fn mapped_props(
    vm: &mut Vm,
    id: ObjectId,
    index: u32,
) -> Option<(PropertyFlags, Value)> {
    let cell = cell_of(vm, id, index)?;
    let value = upvalue::read_cell(vm, cell);
    let atom = vm.atoms.intern_u32(index);
    let flags = super::property::own_private(vm, id, atom)
        .map_or(PropertyFlags::DEFAULT, |(flags, _, _)| flags);
    Some((flags, value))
}

/// Removes the mapping at `index`; the property keeps existing as an ordinary property.
pub(crate) fn clear_mapping(vm: &mut Vm, id: ObjectId, index: u32) {
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Arguments {
        return;
    }
    if let Some(mut data) = vm.heap.arguments.get_raw_mut(header.payload as u32)
        && let Some(slot) = data.map.get_mut(index as usize)
    {
        *slot = None;
    }
}

/// Whether any element of `id` is mapped to a parameter, so its elements are not its values.
pub(crate) fn has_mapping(vm: &Vm, id: ObjectId) -> bool {
    data(vm, id).is_some_and(|data| data.map.iter().any(Option::is_some))
}

/// All currently mapped indices, ascending.
pub(crate) fn mapped_indices(vm: &Vm, id: ObjectId) -> Vec<u32> {
    let Some(data) = data(vm, id) else {
        return Vec::new();
    };
    data.map
        .iter()
        .enumerate()
        .filter_map(|(index, cell)| cell.map(|_| index as u32))
        .collect()
}

fn arguments_thrower(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    super::call_cold::fail("restricted property access on strict arguments object")
}

    }
}

/// Copies the frame's argument registers and roots them for the build.
fn rooted_values(vm: &mut Vm, base: usize, argc: usize) -> (Vec<Value>, usize) {
    let start = base.saturating_add(1);
    let end = start.saturating_add(argc).min(vm.regs.len());
    let values = vm.regs.get(start..end).unwrap_or(&[]).to_vec();
    let root = vm.enter_roots();
    for &value in &values {
        vm.root_temp(value);
    }
    (values, root)
}

/// Builds an unmapped arguments object from the frame's current registers.
pub(crate) fn for_legacy_frame(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
) -> Result<Value, JsError> {
    let param_count = vm
        .map_or(0, |body| usize::from(body.param_count));
    // Locals may have overwritten the arguments that have no parameter.
    for value in values.iter_mut().skip(param_count) {
        *value = Value::UNDEFINED;
    }
    let result = build(vm, host, frame, values, Vec::new(), false);
    vm.exit_roots(root);
    result
}

/// Builds the arguments object for the frame at `base`; `payload` is `CreateArguments`' word.
pub(crate) fn create(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    frame: CallFrame,
    payload: u32,
) -> Result<Value, JsError> {
    let (mut values, root) = rooted_values(vm, base, argc);
    let mut mapping: Vec<Option<UpvalId>> = Vec::new();
    if payload & MAPPED_REQUEST != 0 && !frame.has_flag(FRAME_IS_STRICT) && argc > 0 {
        let const_index = (payload >> 1) as usize;
        let map_text = vm
            .ok()
            .and_then(|body| body.consts.get(const_index))
            .and_then(|value| value.as_string());
        let units: Vec<u16> = map_text
            .map(|id| vm.heap.strings.code_units(id))
            .unwrap_or_default();
        let mut slots: Vec<Option<UpvalId>> = vec![None; argc];
        for (index, slot) in units.iter().enumerate().take(argc) {
            if *slot == 0 {
                continue;
            }
            let register = base.saturating_add(usize::from(*slot));
            slots[index] = Some(upvalue::capture_upvalue(vm, register as u32));
        }
        if slots.iter().any(Option::is_some) {
            for (value, cell) in values.iter_mut().zip(&slots) {
                if cell.is_some() {
                    *value = Value::EMPTY;
                }
            }
            mapping = slots;
        }
    }
    let restricted = frame.has_flag(FRAME_IS_STRICT) || payload & RESTRICTED_CALLEE != 0;
    let result = build(vm, host, frame, values, mapping, restricted);
    vm.exit_roots(root);
    result
}

/// Builds the arguments object from rooted register values and parameter mappings.
fn build(
    vm: &mut Vm,
    frame: CallFrame,
    values: Vec<Value>,
    mapping: Vec<Option<UpvalId>>,
    restricted: bool,
) -> Result<Value, JsError> {
    let elements =
        (!values.is_empty()).then(|| vm.heap.alloc_elements(ElementsKind::PackedValues(values)));
    let hidden = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    if !restricted && mapping.is_empty() {
    if restricted {
        vm.root_temp(thrower);
    } else {
    }
    dict.insert(iter_atom, hidden, array_iter, Value::UNDEFINED);
    header.shape = ShapeId::DICT;
    if !mapping.is_empty() {
        header.kind = ObjectKind::Arguments;
        header.payload = u64::from(vm.heap.alloc_arguments(ArgumentsData { map: mapping }));
    }
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    Ok(Value::from_object(id))
}
