// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Direct eval runtime execution and arguments object construction.

use crate::atom::Atom;
use crate::error::{ErrorKind, JsError};
use crate::heap::{ClosureData, ElementsKind, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass};
use crate::host::HostHooks;
use crate::shape::{DictObject, PropertyFlags};
use crate::value::{ChunkId, ShapeId, SymbolId, Value};

use crate::vm::frame::{CallFrame, FRAME_IS_STRICT};
use crate::vm::{call, iter, property, property_cold, upvalue, CallOutcome, ExtOutcome, Vm};

use super::{error_outcome, read_reg, set_dest, ExtArgs};

const EVAL_SCOPE_MARKER: &str = "\u{1}ks-eval-scope|";

pub(super) fn is_direct_eval_chunk(vm: &mut Vm) -> bool {
    let atom_eval = vm.atoms.intern("eval");
    let Some(chunk) = vm.frames.last().map(|frame| frame.chunk) else {
        return false;
    };
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| body.name == atom_eval)
}

pub(super) fn global_own_value(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
) -> Option<Value> {
    let global = vm.global_object?;
    let key = property::atom_key_value(vm, atom);
    let desc = property::get_own_property_desc(vm, host, Value::from_object(global), key)
        .ok()
        .flatten()?;
    Some(desc.value.unwrap_or(Value::UNDEFINED))
}

pub(super) fn write_global_object(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    atom: Atom,
    value: Value,
) -> bool {
    let Some(global) = vm.global_object else {
        return false;
    };
    let target = Value::from_object(global);
    let key = property::atom_key_value(vm, atom);
    let exists = property::get_own_property_desc(vm, host, target, key)
        .ok()
        .flatten()
        .is_some();
    if exists {
        property::set_property(vm, host, target, atom, value, false).unwrap_or(false)
    } else {
        property_cold::define_data_property(vm, host, global, atom, value, PropertyFlags::DEFAULT)
            .unwrap_or(false)
    }
}

fn is_intrinsic_eval(vm: &Vm, value: Value) -> bool {
    let Some(id) = value.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::NativeFn {
        return false;
    }
    vm.natives
        .get(header.aux_u32 as usize)
        .is_some_and(|native| vm.atoms.resolve(native.name) == Some("eval"))
}

fn eval_scope_bindings(vm: &mut Vm, chunk: ChunkId) -> (bool, bool, u32, Vec<(Atom, u8, u8)>) {
    let consts: Vec<Value> = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .map(|body| body.consts.clone())
        .unwrap_or_default();
    let text = consts.iter().find_map(|value| {
        let id = value.as_string()?;
        let text = vm.heap.strings.to_rust_string_lossy(id);
        text.starts_with(EVAL_SCOPE_MARKER).then_some(text)
    });
    let Some(text) = text else {
        return (false, false, 0, Vec::new());
    };
    let mut parts = text[EVAL_SCOPE_MARKER.len()..].split('|');
    let kind = parts.next().unwrap_or("");
    let arrow = kind == "arrow";
    let script = kind == "script";
    let param_end = parts.next().and_then(|text| text.parse().ok()).unwrap_or(0);
    let mut bindings = Vec::new();
    for entry in parts
        .next()
        .unwrap_or("")
        .split(';')
        .filter(|entry| !entry.is_empty())
    {
        let mut fields = entry.split('=');
        let (Some(name), Some(slot), Some(tag)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let Ok(slot) = slot.parse::<u8>() else {
            continue;
        };
        let kind = match tag {
            "v" => 0,
            "f" => 2,
            "p" => 3,
            "a" => 4,
            "c" => 5,
            _ => 1,
        };
        bindings.push((vm.atoms.intern(name), slot, kind));
    }
    (arrow, script, param_end, bindings)
}

fn make_eval_closure(vm: &mut Vm, chunk: ChunkId, frame: CallFrame) -> Result<Value, JsError> {
    let descriptors = vm
        .chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .map(|body| body.upvalues.clone())
        .unwrap_or_default();
    let mut upvalues = Vec::with_capacity(descriptors.len());
    for descriptor in descriptors {
        if !descriptor.is_local {
            return Err(JsError::new(
                ErrorKind::InternalError,
                "eval upvalue must be local",
            ));
        }
        let slot = frame.reg_base.saturating_add(u32::from(descriptor.index));
        upvalues.push(upvalue::capture_upvalue(vm, slot));
    }
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let object = vm.rooted_alloc_object(SlabClass::Class2, header);
    let value = Value::from_object(object);
    vm.root_temp(value);
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues,
    });
    let mut patched = vm.heap.header(object);
    patched.payload = u64::from(index);
    vm.heap.set_header(object, &patched);
    Ok(value)
}

pub(super) fn direct_eval(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    base: usize,
    args: ExtArgs,
    instr_pc: u32,
) -> ExtOutcome {
    let callee = read_reg(vm, base, args.reg0());
    if !is_intrinsic_eval(vm, callee) {
        let outcome = call::call_ic(vm, host, args.reg0(), args.b1(), instr_pc, instr_pc + 2);
        return match outcome {
            CallOutcome::Pushed => ExtOutcome::Pushed,
            CallOutcome::Value(_) => ExtOutcome::Continue,
            CallOutcome::Caught => ExtOutcome::Caught,
            CallOutcome::Unhandled => ExtOutcome::Unhandled,
        };
    }
    let window = usize::from(args.reg0());
    let arg = if args.b1() == 0 {
        Value::UNDEFINED
    } else {
        vm.regs
            .get(base + window + 2)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    };
    let Some(source_id) = arg.as_string() else {
        set_dest(vm, base + window, arg);
        return ExtOutcome::Continue;
    };
    let source = vm.heap.strings.to_rust_string_lossy(source_id);
    let Some(frame) = vm.frames.last().copied() else {
        return ExtOutcome::Unhandled;
    };
    let strict = frame.has_flag(FRAME_IS_STRICT);
    if !strict {
        let slot = frame.reg_base as usize;
        if vm
            .regs
            .get(slot)
            .is_some_and(|value| value.is_undefined() || value.is_null())
            && let Some(global) = vm.global_object
            && let Some(entry) = vm.regs.get_mut(slot)
        {
            *entry = Value::from_object(global);
        }
    }
    let result = (|| -> Result<Value, JsError> {
        let mut program = crate::parser::parse_script(&source, &mut vm.atoms, strict)?;
        if !program.strict {
            for atom in program.eval_declared_names() {
                let Some(global) = vm.global_object else {
                    break;
                };
                let key = property::atom_key_value(vm, atom);
                if let Ok(Some(desc)) =
                    property::get_own_property_desc(vm, host, Value::from_object(global), key)
                    && desc.configurable == Some(false)
                    && desc.writable == Some(false)
                {
                    return Err(JsError::new(
                        ErrorKind::TypeError,
                        "cannot declare restricted global property",
                    ));
                }
            }
        }
        let (arrow, script, param_end, bindings) = eval_scope_bindings(vm, frame.chunk);
        let chunk = program
            .compile_direct_eval(
                &mut vm.heap,
                &mut vm.atoms,
                &mut vm.chunks,
                &bindings,
                instr_pc < param_end,
                arrow,
                script,
            )
            .map_err(crate::parser::PError::into_inner)?;
        let closure = make_eval_closure(vm, chunk, frame)?;
        let this = vm
            .regs
            .get(frame.reg_base as usize)
            .copied()
            .unwrap_or(Value::UNDEFINED);
        vm.call_value(closure, this, &[], host)
    })();
    match result {
        Ok(value) => {
            set_dest(vm, base + window, value);
            ExtOutcome::Continue
        }
        Err(error) => error_outcome(vm, instr_pc, error),
    }
}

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
