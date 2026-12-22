// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Construction of the per-call `arguments` object.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ElementsKind, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ShapeId, SymbolId, Value};

use crate::vm::frame::{CallFrame, FRAME_IS_STRICT};
use crate::vm::{iter, property, Vm};

fn arguments_thrower(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> Result<Value, JsError> {
    Err(JsError::new(
        ErrorKind::TypeError,
        "restricted property access on strict arguments object",
    ))
}

fn strict_thrower(vm: &mut Vm, _host: &mut dyn HostHooks<Vm>) -> Result<Value, JsError> {
    let key = vm.atoms.intern("__ks_arguments_thrower");
    if let Some(binding) = vm.global_binding(key) {
        return Ok(binding.value);
    }
    let name = vm.atoms.intern("callee");
    let value = vm.register_native(name, arguments_thrower);
    vm.declare_global(key, value, true);
    Ok(value)
}

fn symbol_iterator_atom(vm: &mut Vm, host: &mut dyn HostHooks<Vm>) -> Atom {
    let sym_atom = vm.atoms.intern("Symbol");
    if let Some(binding) = vm.global_binding(sym_atom)
        && binding.value.is_object()
    {
        let key = vm.atoms.intern("iterator");
        if let Ok(value) = property::get_property(vm, host, binding.value, key)
            && let Some(symbol) = value.as_symbol()
        {
            return Atom::from_symbol(symbol);
        }
    }
    Atom::from_symbol(SymbolId(0))
}

pub(super) fn create_arguments_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    frame: CallFrame,
) -> Result<Value, JsError> {
    let argc = usize::from(frame.argc);
    let start = base.saturating_add(1);
    let end = start.saturating_add(argc).min(vm.regs.len());
    let values: Vec<Value> = vm.regs.get(start..end).unwrap_or(&[]).to_vec();
    let root = vm.enter_roots();
    for &value in &values {
        vm.root_temp(value);
    }
    let empty = iter::array_from_values(vm, &[]);
    vm.root_temp(empty);
    let iter_atom = symbol_iterator_atom(vm, host);
    let array_iter = property::get_property(vm, host, empty, iter_atom)?;
    vm.root_temp(array_iter);
    let mut dict = DictObject::new();
    let elements = if values.is_empty() {
        None
    } else {
        Some(
            vm.heap
                .alloc_elements(ElementsKind::PackedValues(values.clone())),
        )
    };
    let hidden = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
    dict.insert(
        vm.atoms.intern("length"),
        hidden,
        Value::from_i32(argc as i32),
        Value::UNDEFINED,
    );
    if frame.has_flag(FRAME_IS_STRICT) {
        let thrower = strict_thrower(vm, host)?;
        vm.root_temp(thrower);
        dict.insert(
            vm.atoms.intern("callee"),
            PropertyFlags::ACCESSOR,
            thrower,
            thrower,
        );
    } else {
        dict.insert(
            vm.atoms.intern("callee"),
            hidden,
            Value::from_object(frame.closure),
            Value::UNDEFINED,
        );
    }
    dict.insert(iter_atom, hidden, array_iter, Value::UNDEFINED);
    let raw = vm.heap.alloc_dict(dict);
    let mut header = ObjHeader::new(ObjectKind::Ordinary);
    header.shape = ShapeId::DICT;
    header.aux = raw.raw();
    header.elements = elements;
    header.proto = vm.intrinsics.object_proto;
    let id = vm.rooted_alloc_object(SlabClass::Class3, header);
    vm.exit_roots(root);
    Ok(Value::from_object(id))
}
