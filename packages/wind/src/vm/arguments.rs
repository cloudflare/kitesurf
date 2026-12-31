// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Construction of the per-call `arguments` object and its parameter map.

use alloc::vec;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::symbol::SYMBOL_ITERATOR;
use crate::error::JsError;
use crate::heap::{ArgumentsData, ElementsKind, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ObjectId, ShapeId, UpvalId, Value};

use crate::vm::frame::{CallFrame, FRAME_IS_STRICT};
use crate::vm::iter::object_with;
use crate::vm::{exception, upvalue, OpResult, Vm};

/// Payload bit 0 of `CreateArguments` requests a mapped object.
pub(crate) const MAPPED_REQUEST: u32 = 1;
/// Set for a function with defaults, patterns or a rest parameter. Its `callee` throws.
pub(crate) const RESTRICTED_CALLEE: u32 = 1 << 31;
pub(crate) const ARG_INDEX_IMM: u32 = 1 << 16;
pub(crate) const ARG_REST: u32 = 1 << 31;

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

fn strict_thrower(vm: &mut Vm) -> Value {
    if let Some(id) = vm.intrinsics.throw_type_error {
        return Value::from_object(id);
    }
    let value = vm.register_native(Atom::CALLEE, arguments_thrower);
    vm.intrinsics.throw_type_error = value.as_object();
    value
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
    let (mut values, root) =
        rooted_values(vm, frame.reg_base() as usize, usize::from(frame.argc()));
    let param_count = vm
        .chunk_body(frame.chunk())
        .map_or(0, |body| usize::from(body.param_count));
    // Locals may have overwritten the arguments that have no parameter.
    for value in values.iter_mut().skip(param_count) {
        *value = Value::UNDEFINED;
    }
    let result = build(vm, host, frame, values, Vec::new(), false);
    vm.exit_roots(root);
    result
}

/// Leaves the arguments in their registers, where `apply_arguments` finds them. When there are
/// more than `kept`, the variables are about to overwrite the rest, so the object cannot wait.
#[inline(never)]
pub(crate) fn keep(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, kept: u8, instr_pc: u32) -> OpResult {
    let Some(frame) = vm.frames.last().copied() else {
        return OpResult::Unhandled;
    };
    if frame.argc() <= u16::from(kept) {
        return OpResult::Value(Value::UNDEFINED);
    }
    match create(vm, host, frame.reg_base() as usize, frame, 0) {
        Ok(object) => OpResult::Value(object),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// Reads `arguments.length` or a kept rest parameter's `length`. When `list_reg` is
/// non-zero and holds a materialized array, reads the live `length` property instead.
pub(crate) fn get_length(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    arg0: u16,
    payload: u32,
    instr_pc: u32,
) -> OpResult {
    let Some(frame) = vm.frames.last().copied() else {
        return OpResult::Unhandled;
    };
    let list_reg = (arg0 >> 8) as u8;
    if list_reg != 0 {
        let list = vm
            .regs
            .get(base + usize::from(list_reg))
            .copied()
            .unwrap_or_default();
        if !list.is_undefined() {
            return match super::property::get_property(vm, host, list, Atom::LENGTH) {
                Ok(value) => OpResult::Value(value),
                Err(error) => exception::raise_error(vm, instr_pc, error),
            };
        }
    }
    let len = usize::from(frame.argc()).saturating_sub(payload as usize) as i32;
    OpResult::Value(Value::from_i32(len))
}

fn materialize_element_list(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    frame: CallFrame,
    list_reg: u8,
    list: Value,
    rest_leading: Option<usize>,
) -> Result<Value, JsError> {
    if !list.is_undefined() {
        return Ok(list);
    }
    let obj = if let Some(leading) = rest_leading {
        let end = base + 1 + usize::from(frame.argc());
        let start = (base + 1 + leading).min(end);
        super::iter::array_from_registers(vm, start..end)
    } else {
        create(vm, host, base, frame, 0)?
    };
    if let Some(slot) = vm.regs.get_mut(base + usize::from(list_reg)) {
        *slot = obj;
    }
    Ok(obj)
}

/// Reads `arguments[key]` from kept registers when `key` is an in-bounds integer and no
/// object was needed yet; otherwise falls back to the materialized `arguments` object.
pub(crate) fn get_element(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    list_reg: u8,
    payload: u32,
    instr_pc: u32,
) -> OpResult {
    let Some(frame) = vm.frames.last().copied() else {
        return OpResult::Unhandled;
    };
    let list = vm
        .regs
        .get(base + usize::from(list_reg))
        .copied()
        .unwrap_or_default();
    let key = if payload & ARG_INDEX_IMM != 0 {
        Value::from_i32((payload & 0xFFFF) as i32)
    } else {
        vm.regs
            .get(base + usize::from(payload as u8))
            .copied()
            .unwrap_or_default()
    };
    let rest_leading = (payload & ARG_REST != 0).then_some(((payload >> 23) & 0xFF) as usize);
    let leading = rest_leading.unwrap_or(0);
    if list.is_undefined()
        && let Some(index) = key.as_i32()
        && index >= 0
        && (index as usize) < usize::from(frame.argc()).saturating_sub(leading)
    {
        let value = vm
            .regs
            .get(base + 1 + leading + index as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        return OpResult::Value(value);
    }
    let roots = vm.enter_roots();
    vm.root_temp(key);
    let outcome = materialize_element_list(vm, host, base, frame, list_reg, list, rest_leading)
        .and_then(|obj| super::property::get_element(vm, host, obj, key));
    vm.exit_roots(roots);
    match outcome {
        Ok(value) => OpResult::Value(value),
        Err(error) => exception::raise_error(vm, instr_pc, error),
    }
}

/// Builds the arguments object for the frame at `base`; `payload` is `CreateArguments`' word.
pub(crate) fn create(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    frame: CallFrame,
    payload: u32,
) -> Result<Value, JsError> {
    #[cfg(test)]
    crate::counters::count(crate::counters::Event::ArgumentsObject);
    let argc = usize::from(frame.argc());
    let mapped_needed =
        payload & MAPPED_REQUEST != 0 && !frame.has_flag(FRAME_IS_STRICT) && argc > 0;
    let restricted = frame.has_flag(FRAME_IS_STRICT) || payload & RESTRICTED_CALLEE != 0;
    if !mapped_needed && !restricted && argc <= 8 {
        let start = base.saturating_add(1);
        let end = start.saturating_add(argc).min(vm.regs.len());
        #[cfg(not(feature = "gc_zeal"))]
        if let Some(shape) = vm.intrinsics.unmapped_arguments_shape {
            let src = vm.regs.get(start..end).unwrap_or(&[]);
            let elem_raw = if src.is_empty() {
                0
            } else if src.len() <= 3 && src.iter().all(|v| v.is_i32()) {
                let d0 = src[0].as_i32_unchecked();
                let d1 = src.get(1).map_or(0, |v| v.as_i32_unchecked());
                let d2 = src.get(2).map_or(0, |v| v.as_i32_unchecked());
                vm.heap.alloc_inline_i32_slot(src.len() as u8, d0, d1, d2)
            } else {
                let mut stack = [Value::UNDEFINED; 8];
                let count = src.len();
                stack[..count].copy_from_slice(src);
                pack_arguments_elements(vm, &stack[..count])
                    .map_or(0, crate::value::ElementsId::raw)
            };
            let array_iter = vm
                .intrinsics
                .array_values
                .map_or(Value::UNDEFINED, Value::from_object);
            return Ok(vm.heap.alloc_unmapped_arguments_cell(
                shape,
                vm.intrinsics.object_proto,
                elem_raw,
                Value::from_i32(argc as i32),
                Value::from_object(frame.closure()),
                array_iter,
            ));
        }
        let mut stack = [Value::UNDEFINED; 8];
        let src = vm.regs.get(start..end).unwrap_or(&[]);
        let count = src.len();
        stack[..count].copy_from_slice(src);
        let slice = &stack[..count];
        let root = vm.enter_roots();
        for &value in slice {
            if value.is_gc_managed() {
                vm.root_temp(value);
            }
        }
        let result = build_unmapped(vm, frame, slice);
        vm.exit_roots(root);
        return result;
    }
    let (mut values, root) = rooted_values(vm, base, argc);
    let mut mapping: Vec<Option<UpvalId>> = Vec::new();
    if mapped_needed {
        let const_index = (payload >> 1) as usize;
        let map_text = vm
            .chunk_body(frame.chunk())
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
    let result = build(vm, host, frame, values, mapping, restricted);
    vm.exit_roots(root);
    result
}

/// Packs unmapped argument values into compact element storage when possible.
/// Avoids heap Vec allocations for small integer and single-value argument lists.
fn pack_arguments_elements(vm: &mut Vm, values: &[Value]) -> Option<crate::value::ElementsId> {
    if values.is_empty() {
        return None;
    }
    let kind = if values.len() <= 3 && values.iter().all(|v| v.is_i32()) {
        let mut data = [0i32; 3];
        for (slot, v) in data.iter_mut().zip(values) {
            *slot = v.as_i32_unchecked();
        }
        ElementsKind::InlineI32 {
            len: values.len() as u8,
            data,
        }
    } else if values.len() == 1 && !values[0].is_empty() {
        ElementsKind::InlineValue(values[0])
    } else if values.iter().all(|v| v.is_i32()) {
        let ints = values.iter().map(|v| v.as_i32_unchecked()).collect();
        ElementsKind::PackedI32(ints)
    } else {
        ElementsKind::PackedValues(values.to_vec())
    };
    Some(vm.heap.alloc_elements(kind))
}

/// Builds an unmapped arguments object using the cached realm shape when available.
/// Attaches elements after object allocation so gc_zeal never sweeps unattached storage.
fn build_unmapped(vm: &mut Vm, frame: CallFrame, values: &[Value]) -> Result<Value, JsError> {
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    let array_iter = vm
        .intrinsics
        .array_values
        .map_or(Value::UNDEFINED, Value::from_object);
    let length = Value::from_i32(frame.argc() as i32);
    let callee = Value::from_object(frame.closure());
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.proto = vm.intrinsics.object_proto;
    let id = if let Some(shape) = vm.intrinsics.unmapped_arguments_shape {
        header.shape = shape;
        let id = vm.rooted_alloc_object(SlabClass::Class2, header);
        vm.heap.set_inline_value(id, 0, length);
        vm.heap.set_inline_value(id, 1, callee);
        vm.heap.set_inline_value(id, 2, array_iter);
        id
    } else {
        let hidden = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
        let properties = [
            (Atom::LENGTH, length),
            (Atom::CALLEE, callee),
            (iter_atom, array_iter),
        ];
        let id = object_with(vm, SlabClass::Class2, header, hidden, properties);
        let shape = vm.heap.header(id).shape;
        if shape != ShapeId::DICT
            && vm
                .heap
                .shapes
                .shape(shape)
                .is_some_and(|s| s.prop_count() == 3)
        {
            vm.intrinsics.unmapped_arguments_shape = Some(shape);
        }
        id
    };
    if !values.is_empty() {
        let elements = pack_arguments_elements(vm, values);
        let mut h = vm.heap.header(id);
        h.elements = elements;
        vm.heap.set_header(id, &h);
    }
    Ok(Value::from_object(id))
}

/// Builds the arguments object from rooted register values and parameter mappings.
fn build(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    frame: CallFrame,
    values: Vec<Value>,
    mapping: Vec<Option<UpvalId>>,
    restricted: bool,
) -> Result<Value, JsError> {
    // Only the other two kinds need a dictionary: the strict one has an accessor, and the
    // mapped one keeps attributes per index.
    if !restricted && mapping.is_empty() {
        return build_unmapped(vm, frame, &values);
    }
    let argc = usize::from(frame.argc());
    let iter_atom = Atom::from_symbol(SYMBOL_ITERATOR);
    let array_iter = vm
        .intrinsics
        .array_values
        .map_or(Value::UNDEFINED, Value::from_object);
    let elements =
        (!values.is_empty()).then(|| vm.heap.alloc_elements(ElementsKind::PackedValues(values)));
    let hidden = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    let length = Value::from_i32(argc as i32);
    let callee = Value::from_object(frame.closure());
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.elements = elements;
    header.proto = vm.intrinsics.object_proto;
    let mut dict = DictObject::new();
    dict.insert(Atom::LENGTH, hidden, length, Value::UNDEFINED);
    if restricted {
        let thrower = strict_thrower(vm);
        vm.root_temp(thrower);
        dict.insert(Atom::CALLEE, PropertyFlags::ACCESSOR, thrower, thrower);
    } else {
        dict.insert(Atom::CALLEE, hidden, callee, Value::UNDEFINED);
    }
    dict.insert(iter_atom, hidden, array_iter, Value::UNDEFINED);
    header.shape = ShapeId::DICT;
    header.aux = vm.heap.alloc_dict(dict).raw();
    if !mapping.is_empty() {
        header.kind = ObjectKind::Arguments;
        header.payload = u64::from(vm.heap.alloc_arguments(ArgumentsData { map: mapping }));
    }
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    Ok(Value::from_object(id))
}

#[cfg(test)]
mod tests {
    use alloc::format;

    use crate::eval_fresh;

    const DESCRIBE: &str = "
        const describe = (list) => Reflect.ownKeys(list).map((key) => {
            const { value, get, set, ...flags } = Object.getOwnPropertyDescriptor(list, key);
            const held = get ? get === set : typeof value;
            return [String(key), held, ...Object.values(flags).map(Number)].join(' ');
        }).join();
        const describeEach = (...lists) => lists.map(describe).join(' | ');
    ";

    fn check(source: &str, expected: &str) {
        let source = format!("{DESCRIBE}{source}");
        let actual = eval_fresh(&source).unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(actual, expected, "{source}");
    }

    #[test]
    fn every_kind_of_arguments_object_has_the_specified_properties() {
        let rest = "Symbol(Symbol.iterator) function 1 0 1";
        let sloppy = format!("0 number 1 1 1,length number 1 0 1,callee function 1 0 1,{rest}");
        let strict = format!("0 number 1 1 1,length number 1 0 1,callee true 0 0,{rest}");
        check(
            "describeEach(
                (function () { return arguments })(1),
                (function (a) { a = 2; return arguments })(1),
                (function () { 'use strict'; return arguments })(1))",
            &format!("{sloppy} | {sloppy} | {strict}"),
        );
    }

    #[test]
    fn arguments_objects_do_not_share_later_changes() {
        check(
            "function make() { return arguments }
             const [a, b, c] = [make(1, 2), make(3), make()];
             a.length = 9;
             b.extra = 'e'; b.other = 'o';
             delete c.callee;
             Object.defineProperty(b, 'length', { get: () => 'got' });
             const d = make(4, 5);
             [a.length, b.length, b.extra, b.other, 'callee' in c, d.length, d.callee === make,
              Object.keys(d).join('')].join()",
            "9,got,e,o,false,2,true,01",
        );
    }

    #[test]
    fn strict_arguments_shares_realm_throw_type_error() {
        check(
            "const a = (function () { 'use strict'; return arguments })(1);
             const b = (function () { 'use strict'; return arguments })(2);
             const ca = Object.getOwnPropertyDescriptor(a, 'callee');
             const cb = Object.getOwnPropertyDescriptor(b, 'callee');
             const caller = Object.getOwnPropertyDescriptor(Function.prototype, 'caller');
             [ca.get === cb.get, ca.set === cb.set, ca.get === caller.get,
              ca.get === caller.set, ca.get.name, Object.isFrozen(ca.get),
              (() => { try { new ca.get() } catch (error) { return error.name } })()].join()",
            "true,true,true,true,,true,TypeError",
        );
    }

    #[test]
    fn tier1_virtual_arguments_and_keep_paths() {
        check(
            "(() => {
                function sumLoop() {
                    let t = 0;
                    for (let i = 0; i < arguments.length; i++) t += arguments[i];
                    return t;
                }
                function readImm() {
                    return arguments[0] + arguments[2];
                }
                function readEdge() {
                    const k = arguments[0];
                    return [String(arguments[k]), arguments.length].join(':');
                }
                function matFallback() {
                    const a = arguments[0];
                    const b = arguments[-1];
                    const c = arguments[1];
                    return [a, String(b), c, arguments.length].join(':');
                }
                function onlyLen() {
                    return arguments.length;
                }
                function forward() {
                    return sumLoop.apply(null, arguments);
                }
                const many = [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16];
                return [
                    sumLoop(),
                    sumLoop(1, 2, 3),
                    sumLoop(...many),
                    readImm(10, 20, 30),
                    readEdge(-1, 7),
                    readEdge(5, 7),
                    readEdge(1.5, 7),
                    readEdge('1', 7),
                    readEdge('length', 7),
                    matFallback(10, 20),
                    onlyLen(),
                    onlyLen(1, 2, 3, 4),
                    forward(4, 5, 6),
                    forward(...many),
                ].join('|');
            })()",
            "0|6|136|40|undefined:2|undefined:2|undefined:2|7:2|2:2|10:undefined:20:2|0|4|15|136",
        );
    }

    #[test]
    fn tier1_rest_params_fast_and_fallback_paths() {
        check(
            "(() => {
                const lenOnly = (...a) => a.length;
                const lenLead = (x, y, ...a) => a.length;
                const restRead = (x, ...a) => [x, String(a[0]), String(a[1]), a.length].join(':');
                const restDyn = (x, ...a) => {
                    let s = 0;
                    for (let i = 0; i < a.length; i++) s += a[i];
                    return x + s;
                };
                const restEdge = (k, ...a) => [String(a[k]), a.length].join(':');
                const restMat = (flag, ...a) => {
                    const first = a[0];
                    if (flag) {
                        a.push(99);
                        a[0] = 42;
                    }
                    return [String(first), String(a[0]), a.length].join(':');
                };
                const restForward = (...a) => lenOnly(...a);
                const many = [1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16];
                return [
                    lenOnly(),
                    lenOnly(1, 2, 3),
                    lenOnly(...many),
                    lenLead(),
                    lenLead(1),
                    lenLead(1, 2),
                    lenLead(1, 2, 3, 4),
                    restRead(5),
                    restRead(5, 6, 7),
                    restDyn(100, 1, 2, 3),
                    restDyn(100, ...many),
                    restEdge(-1, 8),
                    restEdge(5, 8),
                    restEdge('0', 8),
                    restMat(false, 10, 20),
                    restMat(true, 10, 20),
                    restForward(),
                    restForward(1, 2),
                    restForward(...many),
                ].join('|');
            })()",
            "0|3|16|0|0|0|2|5:undefined:undefined:0|5:6:7:2|106|236|undefined:1|undefined:1|8:1|10:10:2|10:42:3|0|2|16",
        );
    }

    #[test]
    fn a_page_cannot_change_how_arguments_iterate() {
        check(
            "const original = Array.prototype.values;
             Array.prototype[Symbol.iterator] = function* () { yield 'patched' };
             delete Array.prototype.values;
             Symbol = null;
             (function () {
                 return [arguments[Object.getOwnPropertySymbols(arguments)[0]] === original,
                     Array.from(arguments).join('')].join()
             })(1, 2)",
            "true,12",
        );
    }

    #[test]
    fn unmapped_arguments_cached_shape_and_slice_fast_path() {
        check(
            "(() => {
                function take() { return Array.prototype.slice.call(arguments, 1); }
                function mutLen() {
                    arguments.length = 1;
                    return Array.prototype.slice.call(arguments, 0).join();
                }
                function accLen() {
                    Object.defineProperty(arguments, 'length', { get: () => 2 });
                    return Array.prototype.slice.call(arguments, 0).join();
                }
                function delLen() {
                    delete arguments.length;
                    return Array.prototype.slice.call(arguments, 0).length;
                }
                function mapped(a) {
                    a = 9;
                    return Array.prototype.slice.call(arguments, 0).join();
                }
                function strictTake() {
                    'use strict';
                    return Array.prototype.slice.call(arguments, 1).join();
                }
                return [
                    take().length,
                    take(1).length,
                    take(1, 2).join(),
                    take(1, 2, 3).join(),
                    take(1, 2, 3, 4).join(),
                    take(1, 2, 3, 4, 5, 6, 7, 8).join(),
                    take(1, 2, 3, 4, 5, 6, 7, 8, 9).join(),
                    take(1.5, 'a', { k: 2 }).map((v) => typeof v === 'object' ? v.k : v).join(),
                    mutLen(10, 20, 30),
                    accLen(10, 20, 30),
                    delLen(10, 20),
                    mapped(1, 2),
                    strictTake(1, 2, 3),
                ].join('|');
            })()",
            "0|0|2|2,3|2,3,4|2,3,4,5,6,7,8|2,3,4,5,6,7,8,9|a,2|10|10,20|0|9,2|2,3",
        );

        let mut engine = crate::Engine::new().expect("engine");
        engine
            .eval_script("function take() { return Array.prototype.slice.call(arguments, 1); }")
            .expect("setup");
        let sliced = engine
            .eval_value("take(1, 2, 3)")
            .expect("sliced")
            .as_object()
            .expect("obj");
        let header = engine.realm().vm.heap.header(sliced);
        assert_eq!(header.elements, None);
        assert_ne!(header.flags & crate::heap::FLAG_INLINE_ELEMENTS, 0);
        assert_eq!(header.aux_u32, 2);

        engine
            .eval_script(
                "var held = take('drop', { tag: 'a' }, 'str', { tag: 'b' }); \
                 var heldMany = take(0, { t: 1 }, { t: 2 }, { t: 3 }, { t: 4 }, { t: 5 });",
            )
            .expect("gc setup");
        engine.realm_mut().vm.collect_young(&mut crate::DefaultHost);
        engine
            .realm_mut()
            .vm
            .collect_garbage(&mut crate::DefaultHost);
        assert_eq!(
            engine
                .eval_script(
                    "held.map(v => typeof v === 'object' ? v.tag : v).join() + '|' + \
                     heldMany.map(v => v.t).join()"
                )
                .expect("gc check"),
            "a,str,b|1,2,3,4,5"
        );
        assert_eq!(engine.realm().vm.heap.miscounted(), []);
    }
}
