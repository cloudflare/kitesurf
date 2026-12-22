// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Function` builtins: `call`, `apply`, `bind`, `toString`, and
//! `Symbol.hasInstance`.

use crate::atom::Atom;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{
    ChunkBody, ChunkFlags, ExtOp, Opcode, PrimKind, UpvalueDesc, encode_abc, encode_abx,
};
use crate::error::ErrorKind;
use crate::heap::{
    ClosureData, FLAG_CALLABLE, FLAG_CTOR, ObjectKind, ObjHeader, SlabClass, UpvalueCell,
};
use crate::host::{HostHooks, PropDesc};
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, UpvalId, Value};
use crate::vm::{NativeFn, Vm, encode_ext, get_property};

use super::install::evaluate_script_source;
use super::object::{add_method, define_data, get_global, is_callable, set_function_meta};
use super::{R, arg, array_get, array_len, ctor, err, make_array, sval, to_bool, to_text, with_roots};

const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const META_FLAGS: PropertyFlags = PropertyFlags::CONFIGURABLE;
const SOURCE_SLOT: &str = "\0ksFunctionSource";
const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
const BOUND_CHUNK_FLAG: u16 = 1 << 15;

fn source_slot_atom(vm: &mut Vm) -> Atom {
    let raw = vm.atoms.intern(SOURCE_SLOT);
    Atom::from_symbol(crate::value::SymbolId(raw.0 | PRIVATE_SYMBOL_BIT))
}

/// Records the exact source text shown by `Function.prototype.toString`.
pub(crate) fn set_function_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    func: Value,
    source: &str,
) {
    let Some(id) = func.as_object() else {
        return;
    };
    let atom = source_slot_atom(vm);
    let _ = with_roots(vm, |vm| {
        vm.root_temp(func);
        let text = sval(vm, source);
        vm.root_temp(text);
        crate::vm::property_cold::define_data_property(
            vm,
            host,
            id,
            atom,
            text,
            PropertyFlags::NONE,
        )
    });
}
const WRAPPER_FACTORY_SOURCE: &str = r#"(function (__ks_w_fn, __ks_w_global, __ks_w_object) {
  return function anonymous() {
    var __ks_w_this = this;
    if (__ks_w_this == null) {
      __ks_w_this = __ks_w_global;
    } else if (typeof __ks_w_this !== "object" && typeof __ks_w_this !== "function") {
      __ks_w_this = __ks_w_object(__ks_w_this);
    }
    return __ks_w_fn.apply(__ks_w_this, arguments);
  };
})"#;

fn is_function_expression(
    program: &crate::parser::ast::Program,
    mut expr: crate::parser::ast::ExprId,
) -> bool {
    loop {
        match &program.arena.expr(expr).kind {
            crate::parser::ast::ExprKind::Paren { inner } => expr = *inner,
            crate::parser::ast::ExprKind::Function(_) => return true,
            _ => return false,
        }
    }
}

fn validate_function_source(vm: &mut Vm, source: &str) -> R<()> {
    let program =
        crate::parser::parse_script_with_proposals(source, &mut vm.atoms, false, vm.proposals)?;
    let invalid = || {
        err(
            ErrorKind::SyntaxError,
            "invalid function constructor source",
        )
    };
    let statements = program.statements();
    if statements.len() != 1 {
        return Err(invalid());
    }
    let crate::parser::ast::StmtKind::Expr { expr } = &program.arena.stmt(statements[0]).kind
    else {
        return Err(invalid());
    };
    if is_function_expression(&program, *expr) {
        Ok(())
    } else {
        Err(invalid())
    }
}

fn closure_chunk(vm: &Vm, value: Value) -> Option<ChunkId> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure {
        return None;
    }
    vm.heap
        .closures
        .get_raw(header.payload as u32)
        .and_then(|data| data.chunk)
}

fn closure_is_strict(vm: &Vm, value: Value) -> bool {
    let Some(chunk) = closure_chunk(vm, value) else {
        return false;
    };
    vm.chunks
        .get(chunk)
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| body.flags.has(ChunkFlags::STRICT))
}

fn closure_is_bound(vm: &Vm, value: Value) -> bool {
    closure_chunk(vm, value)
        .and_then(|chunk| vm.chunks.get(chunk))
        .and_then(|entry| entry.as_resident())
        .is_some_and(|body| body.flags.0 & BOUND_CHUNK_FLAG != 0)
}

fn bound_target(vm: &Vm, value: Value) -> Option<Value> {
    if !closure_is_bound(vm, value) {
        return None;
    }
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    let upval = *data.upvalues.first()?;
    vm.heap.upvalues.get_raw(upval.raw()).map(|cell| cell.value)
}

fn function_ctor_parts(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
) -> R<(String, String)> {
    let mut params = String::new();
    let mut body = String::new();
    let count = args.len();
    for (index, &value) in args.iter().enumerate() {
        let text = to_text(vm, host, value)?;
        if index + 1 == count {
            body = text;
        } else {
            if index > 0 {
                params.push(',');
            }
            params.push_str(&text);
        }
    }
    Ok((params, body))
}

fn wrap_this_coercion(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    global_value: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(global_value);
        let object_ctor = get_global(vm, "Object").unwrap_or(Value::UNDEFINED);
        vm.root_temp(object_ctor);
        let factory = evaluate_script_source(vm, host, WRAPPER_FACTORY_SOURCE)?;
        vm.root_temp(factory);
        vm.call_value(
            factory,
            Value::UNDEFINED,
            &[target, global_value, object_ctor],
            host,
        )
    })
}

fn function_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    with_roots(vm, |vm| {
        for &value in args {
            vm.root_temp(value);
        }
        let (params, body) = function_ctor_parts(vm, host, args)?;
        let display_source = format!("function anonymous({params}\n) {{\n{body}\n}}");
        let source = format!("({display_source})");
        validate_function_source(vm, &source)?;
        let target = evaluate_script_source(vm, host, &source)?;
        vm.root_temp(target);
        let length = target_length(vm, host, target)? as u32;
        let result = if closure_is_strict(vm, target) {
            target
        } else {
            let global_value = vm
                .global_object
                .map_or(Value::UNDEFINED, Value::from_object);
            wrap_this_coercion(vm, host, target, global_value)?
        };
        vm.root_temp(result);
        set_function_source(vm, host, result, &display_source);
        set_function_meta(vm, result, "anonymous", length);
        Ok(result)
    })
}

fn coerce_this_argument(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    callee: Value,
    this_arg: Value,
) -> R<Value> {
    let Some(id) = callee.as_object() else {
        return Ok(this_arg);
    };
    if vm.heap.kind_of(id) != ObjectKind::Closure || closure_is_strict(vm, callee) {
        return Ok(this_arg);
    }
    if this_arg.is_nullish() {
        return Ok(vm
            .global_object
            .map_or(Value::UNDEFINED, Value::from_object));
    }
    if this_arg.is_object() {
        return Ok(this_arg);
    }
    let boxed = crate::builtins::number::box_primitive(vm, host, this_arg)?;
    Ok(if boxed.is_undefined() {
        this_arg
    } else {
        boxed
    })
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
    let this_arg = coerce_this_argument(vm, host, this, this_arg)?;
    vm.call_value(this, this_arg, rest, host)
}

fn array_like_list(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Vec<Value>> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    crate::builtins::proxy::create_list_from_array_like(vm, host, value, false)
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
    let this_arg = coerce_this_argument(vm, host, this, this_arg)?;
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
    let bound_fn = arg(args, 3);
    let new_target = arg(args, 4);
    let call_args = arg(args, 5);
    let mut combined = Vec::new();
    for value in [bound_args, call_args] {
        if let Some(id) = value.as_object() {
            let len = array_len(vm, id);
            for index in 0..len {
                combined.push(array_get(vm, id, index));
            }
        }
    }
    if new_target.is_undefined() {
        let this_arg = coerce_this_argument(vm, host, target, bound_this)?;
        return vm.call_value(target, this_arg, &combined, host);
    }
    let effective = if new_target.to_bits() == bound_fn.to_bits() {
        target
    } else {
        new_target
    };
    vm.construct_value_with_target(host, target, &combined, effective)
}

fn bound_chunk(vm: &mut Vm) -> crate::value::ChunkId {
    let mut body = ChunkBody {
        flags: ChunkFlags(BOUND_CHUNK_FLAG),
        max_regs: 10,
        upvalues: vec![
            UpvalueDesc {
                is_local: false,
                index: 0
            };
            5
        ],
        ..ChunkBody::default()
    };
    body.code
        .extend_from_slice(&encode_ext(ExtOp::CreateArguments, 7, 0));
    body.code.push(encode_abx(Opcode::GetUpval, 0, 3));
    body.code.push(encode_abx(Opcode::GetUpval, 2, 0));
    body.code.push(encode_abx(Opcode::GetUpval, 3, 1));
    body.code.push(encode_abx(Opcode::GetUpval, 4, 2));
    body.code.push(encode_abx(Opcode::GetUpval, 5, 4));
    body.code
        .extend_from_slice(&encode_ext(ExtOp::GetNewTarget, 6, 0));
    body.code
        .push(encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16));
    body.code.push(encode_abc(Opcode::Call, 0, 6, 0));
    body.code.push(encode_abx(Opcode::Return, 0, 0));
    vm.register_chunk(body)
}

/// Every bound function runs the same code with other captured values. One that nobody can
/// reach keeps that code and its helper alive, so that `bind` need not create them.
fn install_bound_template(vm: &mut Vm) -> R<Value> {
    let name = vm.atoms.intern("boundCall");
    let helper = vm.register_native(name, bound_call_trampoline);
    let chunk = bound_chunk(vm);
    let unset = Value::UNDEFINED;
    let template = alloc_bound_closure(vm, chunk, [unset, unset, unset, helper], None)?;
    vm.native_objects.push(template);
    Ok(template)
}

fn bound_parts(vm: &Vm) -> R<(crate::value::ChunkId, Value)> {
    let parts = vm.intrinsics.bound_template.and_then(|template| {
        let header = vm.heap.header(template);
        let data = vm.heap.closures.get_raw(header.payload as u32)?;
        let helper = vm.heap.upvalues.get_raw(data.upvalues.get(3)?.raw())?;
        Some((data.chunk?, helper.value))
    });
    parts.ok_or_else(|| {
        err(
            ErrorKind::InternalError,
            "Function.prototype.bind is not installed",
        )
    })
}

fn alloc_bound_closure(
    vm: &mut Vm,
    chunk: crate::value::ChunkId,
    values: [Value; 4],
    proto: Option<ObjectId>,
) -> R<Value> {
    with_roots(vm, |vm| {
        for value in values {
            vm.root_temp(value);
        }
        let mut header = ObjHeader::new(ObjectKind::Closure);
        header.proto = proto;
        header.flags |= FLAG_CALLABLE;
        let object = vm.rooted_alloc_object(SlabClass::Class2, header);
        let object_value = Value::from_object(object);
        vm.root_temp(object_value);
        let mut upvalues: Vec<UpvalId> = values
            .iter()
            .map(|&value| vm.heap.alloc_upvalue(UpvalueCell { value, open: false }))
            .collect();
        let self_upvalue = vm.heap.alloc_upvalue(UpvalueCell {
            value: Value::UNDEFINED,
            open: false,
        });
        upvalues.push(self_upvalue);
        let index = vm.heap.alloc_closure(ClosureData {
            chunk: Some(chunk),
            env: None,
            upvalues,
            home: None,
        });
        let mut patched = vm.heap.header(object);
        patched.payload = u64::from(index);
        vm.heap.set_header(object, &patched);
        if let Some(cell) = vm.heap.upvalues.get_raw_mut(self_upvalue.raw()) {
            cell.value = object_value;
        }
        Ok(object_value)
    })
}

fn to_integer_or_infinity(number: f64) -> f64 {
    if number.is_nan() {
        0.0
    } else if number.is_infinite() {
        number
    } else {
        number.trunc()
    }
}

fn target_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<f64> {
    let atom = vm.atoms.intern("length");
    let Some(desc) = crate::builtins::reflect::object_get_own_descriptor(vm, host, target, atom)?
    else {
        return Ok(0.0);
    };
    let is_proxy = target
        .as_object()
        .is_some_and(|id| vm.heap.kind_of(id) == ObjectKind::Proxy);
    let value = match desc.value {
        Some(v) if !is_proxy => v,
        _ => get_property(vm, host, target, atom)?,
    };
    Ok(match value.as_f64() {
        Some(number) => to_integer_or_infinity(number),
        None => 0.0,
    })
}

fn target_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<String> {
    let atom = vm.atoms.intern("name");
    let value = get_property(vm, host, target, atom)?;
    Ok(match value.as_string() {
        Some(id) => vm.heap.strings.to_rust_string_lossy(id),
        None => String::new(),
    })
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
    let proto = crate::builtins::reflect::object_get_proto(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        vm.root_temp(bound_this);
        for &value in &bound_args {
            vm.root_temp(value);
        }
        let target_len = target_length(vm, host, this)?;
        let length = if target_len == f64::INFINITY {
            f64::INFINITY
        } else {
            let remaining = target_len - bound_args.len() as f64;
            if remaining > 0.0 { remaining } else { 0.0 }
        };
        let name = target_name(vm, host, this)?;
        let args_array = make_array(vm, &bound_args)?;
        vm.root_temp(args_array);
        let (chunk, helper) = bound_parts(vm)?;
        let bound = alloc_bound_closure(vm, chunk, [this, bound_this, args_array, helper], proto)?;
        vm.root_temp(bound);
        let Some(bound_id) = bound.as_object() else {
            return Ok(bound);
        };
        let length_atom = vm.atoms.intern("length");
        let _ = define_data(
            vm,
            bound_id,
            length_atom,
            Value::from_number(length),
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
    host: &mut dyn HostHooks<Vm>,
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
    let source_atom = source_slot_atom(vm);
    let source = get_property(vm, host, this, source_atom)?;
    if source.is_string() {
        return Ok(source);
    }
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

pub(crate) fn instance_of_operator(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    value: Value,
    constructor: Value,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(value);
        vm.root_temp(constructor);
        let handler_atom = Atom::from_symbol(super::symbol::SYMBOL_HAS_INSTANCE);
        let handler = get_property(vm, host, constructor, handler_atom)?;
        vm.root_temp(handler);
        if !handler.is_nullish() {
            if !is_callable(vm, handler) {
                return Err(err(
                    ErrorKind::TypeError,
                    "Symbol.hasInstance is not callable",
                ));
            }
            let result = vm.call_value(handler, constructor, &[value], host)?;
            return Ok(if to_bool(vm, result) {
                super::TRUE
            } else {
                super::FALSE
            });
        }
        if !is_callable(vm, constructor) {
            return Err(err(
                ErrorKind::TypeError,
                "Right-hand side of instanceof is not callable",
            ));
        }
        ordinary_has_instance(vm, host, constructor, value)
    })
}

fn ordinary_has_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    constructor: Value,
    value: Value,
) -> R<Value> {
    if !is_callable(vm, constructor) {
        return Ok(super::FALSE);
    }
    if let Some(target) = bound_target(vm, constructor) {
        return instance_of_operator(vm, host, value, target);
    }
    let Some(mut current) = value.as_object() else {
        return Ok(super::FALSE);
    };
    let proto_atom = vm.atoms.intern("prototype");
    let proto_value = get_property(vm, host, constructor, proto_atom)?;
    let Some(proto_id) = proto_value.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            "Function has non-object prototype in instanceof check",
        ));
    };
    loop {
        let header = vm.heap.header(current);
        let next = if header.kind == ObjectKind::Proxy {
            crate::builtins::proxy::proxy_get_prototype_of(vm, host, current)?
        } else if header.kind == ObjectKind::Host {
            host.host_get_proto(vm, header.host_handle())?
        } else {
            header.proto
        };
        let Some(next) = next else {
            return Ok(super::FALSE);
        };
        if next == proto_id {
            return Ok(super::TRUE);
        }
        current = next;
    }
}

fn function_has_instance(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    ordinary_has_instance(vm, host, this, arg(args, 0))
}

fn function_proto_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(Value::UNDEFINED)
}

fn throw_restricted_property(
    vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let poison = match this.as_object() {
        Some(id) => {
            let header = vm.heap.header(id);
            header.kind != ObjectKind::Closure
                || closure_is_bound(vm, this)
                || closure_is_strict(vm, this)
        }
        None => true,
    };
    if poison {
        Err(err(
            ErrorKind::TypeError,
            "restricted function property access",
        ))
    } else {
        Ok(Value::UNDEFINED)
    }
}

/// Installs the `Function` constructor, prototype methods, and `hasInstance`.
pub fn install_function_builtins(vm: &mut Vm, intrinsics: &mut Intrinsics) {
    let Some(function_proto) = intrinsics.function_proto.or(vm.intrinsics.function_proto) else {
        return;
    };
    let _ = with_roots(vm, |vm| -> R<()> {
        let mut host = crate::DefaultHost;
        let empty_atom = vm.atoms.intern("");
        let noop_index = vm.natives.len() as u32;
        vm.natives.push(NativeFn {
            name: empty_atom,
            func: function_proto_noop,
            branded: None,
        });
        let mut proto_header = vm.heap.header(function_proto);
        proto_header.kind = ObjectKind::NativeFn;
        proto_header.aux_u32 = noop_index;
        proto_header.flags =
            (proto_header.flags & !FLAG_CTOR) | FLAG_CALLABLE | FLAG_NON_CONSTRUCTIBLE;
        vm.heap.set_header(function_proto, &proto_header);
        let proto_value = Value::from_object(function_proto);
        let function_value = ctor(
            vm,
            &mut host,
            "Function",
            function_ctor,
            Some(function_proto),
        );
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
        let length_atom = vm.atoms.intern("length");
        let name_atom = vm.atoms.intern("name");
        let _ = crate::builtins::reflect::object_delete(vm, &mut host, function_value, name_atom);
        let _ = crate::builtins::reflect::object_delete(vm, &mut host, function_value, length_atom);
        let _ = define_data(vm, function_id, length_atom, Value::from_i32(1), META_FLAGS);
        let function_name = sval(vm, "Function");
        vm.root_temp(function_name);
        let _ = define_data(vm, function_id, name_atom, function_name, META_FLAGS);
        let _ = define_data(
            vm,
            function_proto,
            length_atom,
            Value::from_i32(0),
            META_FLAGS,
        );
        let empty = sval(vm, "");
        let _ = define_data(vm, function_proto, name_atom, empty, META_FLAGS);
        let ctor_atom = vm.atoms.intern("constructor");
        let _ = define_data(vm, function_proto, ctor_atom, function_value, METHOD_FLAGS);
        add_method(vm, proto_value, "call", function_call, 1);
        add_method(vm, proto_value, "apply", function_apply, 2);
        add_method(vm, proto_value, "bind", function_bind, 1);
        for (name, method) in [
            ("call", &mut intrinsics.function_call),
            ("apply", &mut intrinsics.function_apply),
        ] {
            let atom = vm.atoms.intern(name);
            *method = super::object::own_entry(vm, function_proto, atom)
                .and_then(|entry| entry.value.as_object());
        }
        intrinsics.bound_template = install_bound_template(vm)?.as_object();
        vm.intrinsics.function_call = intrinsics.function_call;
        vm.intrinsics.function_apply = intrinsics.function_apply;
        vm.intrinsics.bound_template = intrinsics.bound_template;
        add_method(vm, proto_value, "toString", function_to_string, 0);
        let thrower_key = vm.atoms.intern("__ks_arguments_thrower");
        let thrower = if let Some(binding) = vm.global_binding(thrower_key) {
            binding.value
        } else {
            let callee_atom = vm.atoms.intern("callee");
            let value = vm.register_native(callee_atom, throw_restricted_property);
            if let Some(thrower_id) = value.as_object() {
                let mut header = vm.heap.header(thrower_id);
                header.flags = (header.flags & !FLAG_CTOR) | FLAG_NON_CONSTRUCTIBLE;
                vm.heap.set_header(thrower_id, &header);
                let name_atom = vm.atoms.intern("name");
                let length_atom = vm.atoms.intern("length");
                let empty_name = sval(vm, "");
                vm.root_temp(empty_name);
                let _ = define_data(
                    vm,
                    thrower_id,
                    length_atom,
                    Value::from_i32(0),
                    PropertyFlags::NONE,
                );
                let _ = define_data(vm, thrower_id, name_atom, empty_name, PropertyFlags::NONE);
                let mut header = vm.heap.header(thrower_id);
                header.flags &= !crate::heap::FLAG_EXTENSIBLE;
                header.flags |= crate::heap::FLAG_SEALED | crate::heap::FLAG_FROZEN;
                vm.heap.set_header(thrower_id, &header);
            }
            vm.declare_global(thrower_key, value, true);
            value
        };
        for restricted in ["caller", "arguments"] {
            let atom = vm.atoms.intern(restricted);
            let desc = PropDesc::accessor(thrower, thrower, false, true);
            let _ = crate::builtins::reflect::object_define_own(
                vm,
                &mut host,
                proto_value,
                atom,
                &desc,
            );
        }
        let symbol_atom = Atom::from_symbol(super::symbol::SYMBOL_HAS_INSTANCE);
        let native = vm.register_native(symbol_atom, function_has_instance);
        set_function_meta(vm, native, "[Symbol.hasInstance]", 1);
        let _ = define_data(vm, function_proto, symbol_atom, native, PropertyFlags::NONE);
        Ok(())
    });
}

#[cfg(test)]
mod tests {
    use crate::error::ErrorKind;
    use crate::eval_fresh;

    fn eval(source: &str) -> String {
        eval_fresh(source).unwrap_or_else(|error| panic!("{source}: {error}"))
    }

    fn expect_syntax_error(source: &str) {
        match eval_fresh(source) {
            Err(error) => assert_eq!(error.kind, ErrorKind::SyntaxError, "{source}"),
            Ok(value) => panic!("expected SyntaxError for {source}, got {value}"),
        }
    }

    #[test]
    fn function_constructor_creates_callable_closures() {
        assert_eq!(eval("new Function('a', 'b', 'return a + b')(3, 4)"), "7");
        assert_eq!(eval("Function('a,b', 'return a+b')(3, 4)"), "7");
        assert_eq!(eval("Function('return 42')()"), "42");
        assert_eq!(eval("Function('a', 'return a')(5)"), "5");
        assert_eq!(eval("Function('return arguments.length')(1, 2, 3)"), "3");
        assert_eq!(eval("new Function()() === undefined"), "true");
        assert_eq!(eval("Function('return this')() === globalThis"), "true");
        assert_eq!(
            eval(r#"Function('"use strict"; return this')() === undefined"#),
            "true"
        );
    }

    #[test]
    fn function_constructor_rejects_invalid_sources() {
        expect_syntax_error("Function('a)', '')");
        expect_syntax_error("Function('return 1 } {')");
        expect_syntax_error("Function('a', 'return 1 } {')");
        expect_syntax_error("Function(') {}; 1; (function (')");
        assert_eq!(
            eval(
                "var caught = false; try { new Function('a)', ''); } catch (e) { caught = e instanceof SyntaxError; } caught"
            ),
            "true"
        );
        assert_eq!(eval("Function('a', 'return a')(5)"), "5");
    }

    #[test]
    fn function_length_counts_parameters_before_the_first_default_or_rest() {
        assert_eq!(eval("function f(a,b,c) {} f.length"), "3");
        assert_eq!(
            eval(
                "function f({x = 1}, y, z = 3, t) { return t; }
                 const desc = Object.getOwnPropertyDescriptor(f, 'length');
                 [f.length, desc.value, desc.writable, desc.enumerable, desc.configurable,
                  f({}, 1, 2, 4), f.bind(null, {}).length, ((x, ...xs) => xs).length,
                  Function('a,b = 1,c', '').length, ({ m(a = 1) {} }).m.length].join(',')"
            ),
            "2,2,false,false,true,4,1,1,1,0"
        );
    }

    #[test]
    #[rustfmt::skip]
    fn lazy_function_metadata_is_never_observably_missing() {
        let mut failures = Vec::new();
        for (source, expected) in [
            ("Reflect.ownKeys(function f(a) {}).join()", "length,name,prototype"),
            ("var f = a => a; Reflect.ownKeys(f).join()", "length,name"),
            ("var f = a => a; f.x = 1; Object.getOwnPropertyNames(f).join()", "length,name,x"),
            ("var f; f = (a, b = 1) => a; [f.name, f.length, (() => 0).name === ''].join()", "f,1,true"),
            ("function f(a) {} Object.setPrototypeOf(f, null); ['length' in f, 'name' in f].join()", "true,true"),
            ("function f(a) {} f.length = 9; f.name = 'g'; [f.length, f.name].join()", "1,f"),
            ("'use strict'; function f(a) {} var r = 'none'; try { f.length = 9; } catch (e) { r = e.name; } r", "TypeError"),
            ("function f(a) {} delete f.length; delete f.name; [Object.hasOwn(f, 'length'), Object.hasOwn(f, 'name'), f.name].join('|')", "false|false|"),
            ("function f(a) {} Object.freeze(f); [f.length, f.name, Object.isFrozen(f)].join()", "1,f,true"),
            ("class C { constructor(a, b = 1) {} static m(a, b) {} #p(a) {} static q() { return new C().#p.length; } } [C.length, C.m.length, C.q()].join()", "1,2,1"),
            ("class C { static name() {} } typeof C.name", "function"),
            ("function g(f) { return f.length; } var a = (x) => x, b = (x, y) => x; delete a.name; delete a.length; [g(a), g(a), g(b), g(a)].join()", "0,0,2,0"),
            ("function* g(a, b, ...c) {} async function h(a, b = 1) {} [g.length, h.length, g.name, h.name].join()", "2,1,g,h"),
        ] {
            let actual = eval_fresh(source).map_err(|error| error.to_string());
            if actual.as_deref() != Ok(expected) {
                failures.push(format!("{source}: {actual:?}, expected {expected}"));
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn function_length_respects_deletion_and_redefinition() {
        let source = "
            function f(a, b, ...args) {}
            const before = Reflect.get(f, 'length');
            delete f.length;
            const missing = Reflect.getOwnPropertyDescriptor(f, 'length') === undefined;
            const inherited = f.length;
            const own = Object.hasOwn(f, 'length');
            const bound = f.bind(null).length;
            Object.defineProperty(f, 'length', {value: 7});
            [before, missing, inherited, own, bound, f.length].join(',')";
        assert_eq!(eval(source), "2,true,0,false,0,7");
    }

    #[test]
    fn function_constructor_sets_length_and_name() {
        assert_eq!(
            eval("var f = new Function('a', 'b', 'return a'); [f.length, f.name].join(',')"),
            "2,anonymous"
        );
        assert_eq!(
            eval("var f = Function(); Object.getOwnPropertyDescriptor(f, 'length').configurable"),
            "true"
        );
    }

    #[test]
    fn function_prototype_is_callable_with_restricted_accessors() {
        assert_eq!(eval("Function.prototype()"), "undefined");
        assert_eq!(
            eval("Object.prototype.toString.call(Function.prototype)"),
            "[object Function]"
        );
        assert_eq!(eval("var f = function () {}; f.caller"), "undefined");
        assert_eq!(
            eval(
                "var r = 'none'; try { (function () { 'use strict'; return Function.prototype.caller; })(); } catch (e) { r = e.name; } r"
            ),
            "TypeError"
        );
        assert_eq!(
            eval(
                "var d = Object.getOwnPropertyDescriptor(Function.prototype, 'caller'); d.get === d.set && !d.enumerable && d.configurable"
            ),
            "true"
        );
    }

    #[test]
    fn bind_sets_length_name_and_prototype() {
        assert_eq!(
            eval(
                "var f = Object.defineProperty(function (a, b) {}, 'name', { value: 'f' }); var b = f.bind(null, 1); [b.length, b.name].join(',')"
            ),
            "1,bound f"
        );
        assert_eq!(
            eval(
                "function f() {}; Object.getPrototypeOf(f.bind(null)) === Object.getPrototypeOf(f)"
            ),
            "true"
        );
    }

    #[test]
    fn call_and_apply_coerce_sloppy_this() {
        assert_eq!(
            eval(
                "var s = 'soap'; var r = (function () { this.touched = true; return this; }).call(s); typeof s.touched + ',' + r.touched"
            ),
            "undefined,true"
        );
        assert_eq!(
            eval(
                "var r = (function () { this.__ks_apply_feat = 1; }).apply(null); this.__ks_apply_feat"
            ),
            "1"
        );
        assert_eq!(
            eval(
                "var global = this; function f() { return this === global; } (function () { 'use strict'; return f.bind()(); })()"
            ),
            "true"
        );
    }

    #[test]
    fn bound_function_delegates_has_instance() {
        assert_eq!(
            eval("function C() {}; var c = new C(); C.bind(null)[Symbol.hasInstance](c)"),
            "true"
        );
        assert_eq!(
            eval(
                "function C() {}; Object.defineProperty(C, Symbol.hasInstance, { value: function() { return 7 } }); C.bind(null)[Symbol.hasInstance]({})"
            ),
            "true"
        );
        assert_eq!(
            eval(
                "function C() {}; Object.defineProperty(C, Symbol.hasInstance, { value: function() { return 0 } }); C.bind(null)[Symbol.hasInstance]({})"
            ),
            "false"
        );
    }

    #[test]
    fn bound_function_constructs_target_and_forwards_new_target() {
        assert_eq!(
            eval(
                "function C(x) { this.x = x; } var B = C.bind(null, 4); var c = new B(); (c.x + ',' + (c instanceof C))"
            ),
            "4,true"
        );
        assert_eq!(
            eval("Object.prototype.toString.call(new (Date.bind(null))(1957, 4, 27))"),
            "[object Date]"
        );
        assert_eq!(
            eval(
                "var seen; function A() { seen = new.target; } var B = A.bind(); var C = B.bind(); new C(); seen === A"
            ),
            "true"
        );
    }

    #[test]
    fn throw_type_error_is_frozen_builtin() {
        let rows: &[(&str, &str)] = &[
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;return Object.isFrozen(T)})()",
                "true",
            ),
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;return Object.isExtensible(T)})()",
                "false",
            ),
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var l=Object.getOwnPropertyDescriptor(T,'length');return [l.value,l.writable,l.enumerable,l.configurable].join('|')})()",
                "0|false|false|false",
            ),
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var n=Object.getOwnPropertyDescriptor(T,'name');return [String(n.value),n.writable,n.enumerable,n.configurable].join('|')})()",
                "|false|false|false",
            ),
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var p=Object.getOwnPropertyNames(T);return p.indexOf('length')+','+p.indexOf('name')})()",
                "0,1",
            ),
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var d1=Object.getOwnPropertyDescriptor(Function.prototype,'caller'),d2=Object.getOwnPropertyDescriptor(Function.prototype,'arguments');return [T===d1.get,T===d1.set,T===d2.get,T===d2.set].join('|')})()",
                "true|true|true|true",
            ),
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;var r=[];try{T()}catch(e){r.push(e instanceof TypeError)}return r.join('|')})()",
                "true",
            ),
            (
                "(function(){var T=Object.getOwnPropertyDescriptor((function(){'use strict';return arguments})(),'callee').get;return [String(T.name),T.length,String(T.prototype),typeof T,Object.getPrototypeOf(T)===Function.prototype].join('|')})()",
                "|0|undefined|function|true",
            ),
        ];
        for (source, expected) in rows {
            assert_eq!(eval(source), *expected, "{source}");
        }
    }
}
