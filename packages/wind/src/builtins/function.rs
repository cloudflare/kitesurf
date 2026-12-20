// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Function` builtins: `call`, `apply`, `bind`, `toString`, and
//! `Symbol.hasInstance`.

use crate::atom::Atom;
use crate::compiler::bytecode::{
    ChunkBody, ChunkFlags, ExtOp, Opcode, PrimKind, encode_abc, encode_abx,
};
use crate::error::ErrorKind;
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass, UpvalueCell};
use crate::host::HostHooks;
use crate::realm::Realm;
use crate::shape::PropertyFlags;
use crate::value::{UpvalId, Value};
use crate::vm::{Vm, encode_ext, get_property};

use super::object::{add_method, define_data, get_global, is_callable, set_function_meta};
use super::{R, arg, array_get, array_len, ctor, err, make_array, sval, to_num, with_roots};

const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const META_FLAGS: PropertyFlags = PropertyFlags::CONFIGURABLE;

fn function_ctor(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Err(err(
        ErrorKind::TypeError,
        "Function constructor is not supported",
    ))
}

fn function_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !is_callable(vm, this) {
        return Err(err(
            ErrorKind::TypeError,
            "Function.prototype.call called on non-callable",
        ));
    }
    let this_arg = arg(args, 0);
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    vm.call_value(this, this_arg, rest, host)
}

fn array_like_list(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Vec<Value>> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    let Some(id) = value.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            "CreateListFromArrayLike called on non-object",
        ));
    };
    let len = if vm.heap.kind_of(id) == ObjectKind::Array {
        array_len(vm, id)
    } else {
        let atom = vm.atoms.intern("length");
        let len_value = get_property(vm, host, value, atom)?;
        let number = to_num(vm, len_value)?;
        if number.is_nan() || number <= 0.0 {
            0
        } else {
            number.trunc().min(f64::from(u32::MAX)) as u32
        }
    };
    let mut values = Vec::with_capacity(len as usize);
    for index in 0..len {
        let key = if let Ok(index) = i32::try_from(index) {
            Value::from_i32(index)
        } else {
            Value::from_f64(f64::from(index))
        };
        values.push(crate::vm::get_element(vm, host, value, key)?);
    }
    Ok(values)
}

fn function_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !is_callable(vm, this) {
        return Err(err(
            ErrorKind::TypeError,
            "Function.prototype.apply called on non-callable",
        ));
    }
    let this_arg = arg(args, 0);
    let list = array_like_list(vm, host, arg(args, 1))?;
    vm.call_value(this, this_arg, &list, host)
}

fn bound_call_trampoline(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let target = arg(args, 0);
    let bound_this = arg(args, 1);
    let bound_args = arg(args, 2);
    let call_args = arg(args, 3);
    let mut combined = Vec::new();
    for value in [bound_args, call_args] {
        if let Some(id) = value.as_object() {
            let len = array_len(vm, id);
            for index in 0..len {
                combined.push(array_get(vm, id, index));
            }
        }
    }
    vm.call_value(target, bound_this, &combined, host)
}

fn bound_chunk(vm: &mut Vm) -> crate::value::ChunkId {
    let mut body = ChunkBody {
        flags: ChunkFlags(0),
        max_regs: 7,
        ..ChunkBody::default()
    };
    body.code
        .extend_from_slice(&encode_ext(ExtOp::CreateArguments, 5, 0));
    body.code.push(encode_abx(Opcode::GetUpval, 0, 3));
    body.code.push(encode_abx(Opcode::GetUpval, 2, 0));
    body.code.push(encode_abx(Opcode::GetUpval, 3, 1));
    body.code.push(encode_abx(Opcode::GetUpval, 4, 2));
    body.code
        .push(encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16));
    body.code.push(encode_abc(Opcode::Call, 0, 4, 0));
    body.code.push(encode_abx(Opcode::Return, 0, 0));
    vm.register_chunk(body)
}

fn alloc_bound_closure(vm: &mut Vm, chunk: crate::value::ChunkId, values: [Value; 4]) -> R<Value> {
    with_roots(vm, |vm| {
        for value in values {
            vm.root_temp(value);
        }
        let mut header = ObjHeader::new(ObjectKind::Closure);
        header.proto = vm.intrinsics.function_proto;
        header.flags |= FLAG_CALLABLE;
        let object = vm.rooted_alloc_object(SlabClass::Class2, header);
        let object_value = Value::from_object(object);
        vm.root_temp(object_value);
        let upvalues: Vec<UpvalId> = values
            .iter()
            .map(|&value| vm.heap.alloc_upvalue(UpvalueCell { value }))
            .collect();
        let index = vm.heap.alloc_closure(ClosureData {
            chunk: Some(chunk),
            env: None,
            upvalues,
        });
        let mut patched = vm.heap.header(object);
        patched.payload = u64::from(index);
        vm.heap.set_header(object, &patched);
        Ok(object_value)
    })
}

fn target_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> i64 {
    let atom = vm.atoms.intern("length");
    let Ok(value) = get_property(vm, host, target, atom) else {
        return 0;
    };
    match value.as_f64() {
        Some(number) if number.is_finite() && number > 0.0 => number.trunc() as i64,
        _ => 0,
    }
}

fn target_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> String {
    let atom = vm.atoms.intern("name");
    let Ok(value) = get_property(vm, host, target, atom) else {
        return String::new();
    };
    match value.as_string() {
        Some(id) => vm.heap.strings.to_rust_string_lossy(id),
        None => String::new(),
    }
}

fn function_bind(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !is_callable(vm, this) {
        return Err(err(
            ErrorKind::TypeError,
            "Function.prototype.bind called on non-callable",
        ));
    }
    let bound_this = arg(args, 0);
    let bound_args: Vec<Value> = args.iter().skip(1).copied().collect();
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(bound_this);
        for &value in &bound_args {
            vm.root_temp(value);
        }
        let length = target_length(vm, host, this) - bound_args.len() as i64;
        let length = length.clamp(0, i64::from(i32::MAX)) as i32;
        let name = target_name(vm, host, this);
        let args_array = make_array(vm, &bound_args)?;
        vm.root_temp(args_array);
        let call_atom = vm.atoms.intern("boundCall");
        let helper = vm.register_native(call_atom, bound_call_trampoline);
        vm.root_temp(helper);
        let chunk = bound_chunk(vm);
        let bound = alloc_bound_closure(vm, chunk, [this, bound_this, args_array, helper])?;
        vm.root_temp(bound);
        let Some(bound_id) = bound.as_object() else {
            return Ok(bound);
        };
        let length_atom = vm.atoms.intern("length");
        let _ = define_data(
            vm,
            bound_id,
            length_atom,
            Value::from_i32(length),
            META_FLAGS,
        );
        let name_atom = vm.atoms.intern("name");
        let bound_name = sval(vm, &format!("bound {name}"));
        let _ = define_data(vm, bound_id, name_atom, bound_name, META_FLAGS);
        Ok(bound)
    })
}

fn function_to_string(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    if !is_callable(vm, this) {
        return Err(err(
            ErrorKind::TypeError,
            "Function.prototype.toString called on non-function",
        ));
    }
    let Some(id) = this.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            "Function.prototype.toString called on non-function",
        ));
    };
    let header = vm.heap.header(id);
    let name = match header.kind {
        ObjectKind::Closure => vm
            .heap
            .closures
            .get_raw(header.payload as u32)
            .and_then(|data| data.chunk)
            .and_then(|chunk| vm.chunks.get(chunk))
            .and_then(|entry| entry.as_resident())
            .and_then(|body| vm.atoms.resolve(body.name))
            .unwrap_or("")
            .to_owned(),
        ObjectKind::NativeFn => vm
            .natives
            .get(header.aux_u32 as usize)
            .and_then(|native| vm.atoms.resolve(native.name))
            .unwrap_or("")
            .to_owned(),
        _ => String::new(),
    };
    let text = if name.is_empty() {
        "function () { [native code] }".to_owned()
    } else {
        format!("function {name}() {{ [native code] }}")
    };
    Ok(sval(vm, &text))
}

fn function_has_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    if !is_callable(vm, this) {
        return Ok(super::FALSE);
    }
    let Some(mut current) = arg(args, 0).as_object() else {
        return Ok(super::FALSE);
    };
    let proto_atom = vm.atoms.intern("prototype");
    let proto_value = get_property(vm, host, this, proto_atom)?;
    let Some(proto_id) = proto_value.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            "Function has non-object prototype in instanceof check",
        ));
    };
    loop {
        let Some(next) = vm.heap.header(current).proto else {
            return Ok(super::FALSE);
        };
        if next == proto_id {
            return Ok(super::TRUE);
        }
        current = next;
    }
}

/// Installs the `Function` constructor, prototype methods, and `hasInstance`.
pub fn install_function_builtins(vm: &mut Vm, realm: &mut Realm) {
    let intrinsics = if realm.intrinsics.function_proto.is_some() {
        realm.intrinsics
    } else {
        vm.intrinsics
    };
    let Some(function_proto) = intrinsics.function_proto.or(vm.intrinsics.function_proto) else {
        return;
    };
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let proto_value = Value::from_object(function_proto);
        let function_value = get_global(vm, "Function").unwrap_or_else(|| {
            ctor(
                vm,
                &mut host,
                "Function",
                function_ctor,
                Some(function_proto),
            )
        });
        let Some(function_id) = function_value.as_object() else {
            return Ok(());
        };
        let prototype_atom = vm.atoms.intern("prototype");
        let _ = define_data(
            vm,
            function_id,
            prototype_atom,
            proto_value,
            PropertyFlags::NONE,
        );
        set_function_meta(vm, function_value, "Function", 1);
        let length_atom = vm.atoms.intern("length");
        let _ = define_data(
            vm,
            function_proto,
            length_atom,
            Value::from_i32(0),
            META_FLAGS,
        );
        let name_atom = vm.atoms.intern("name");
        let empty = sval(vm, "");
        let _ = define_data(vm, function_proto, name_atom, empty, META_FLAGS);
        let ctor_atom = vm.atoms.intern("constructor");
        let _ = define_data(vm, function_proto, ctor_atom, function_value, METHOD_FLAGS);
        add_method(vm, proto_value, "call", function_call, 1);
        add_method(vm, proto_value, "apply", function_apply, 2);
        add_method(vm, proto_value, "bind", function_bind, 1);
        add_method(vm, proto_value, "toString", function_to_string, 0);
        let symbol_atom = Atom::from_symbol(super::symbol::SYMBOL_HAS_INSTANCE);
        let native = vm.register_native(symbol_atom, function_has_instance);
        set_function_meta(vm, native, "[Symbol.hasInstance]", 1);
        let _ = define_data(vm, function_proto, symbol_atom, native, PropertyFlags::NONE);
        Ok(())
    });
}
