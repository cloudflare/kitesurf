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
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, UpvalId, Value};
use crate::vm::{NativeFn, Vm, array_from_values, encode_ext, get_property, object_with};

mod instance_of;
pub(crate) use instance_of::instance_of_operator;
use instance_of::function_has_instance;
#[cfg(test)]
mod source_tests;

use super::install::evaluate_script_source;
use super::object::{
    CLOSURE_META_FLAG, add_method, define_data, is_callable, own_entry, set_function_meta,
};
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
        // Parameters can close the list or start a comment that ends in the body.
        if params.contains(['/', '\\', '`', '(', ')', '{', '}']) {
            validate_function_source(vm, &format!("(function ({params}\n) {{\n}})"))?;
        }
        // Without a name in the source, since the code must not see a binding for it.
        let source = format!("(function ({params}\n) {{\n{body}\n}})");
        validate_function_source(vm, &source)?;
        let result = evaluate_script_source(vm, host, &source)?;
        vm.root_temp(result);
        let length = target_length(vm, host, result)? as u32;
        let display_source = format!("function anonymous({params}\n) {{\n{body}\n}}");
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

/// Text for `Function.prototype.call`/`apply` or `Reflect.apply` on a non-callable value.
pub(crate) fn non_callable_message(vm: &Vm, method: &str, value: Value) -> String {
    format!(
        "Function.prototype.{method} was called on {}, which is a {} and not a function",
        super::describe::value_text(vm, value),
        crate::vm::ops::type_of(value)
    )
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
            &non_callable_message(vm, "call", this),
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
            &non_callable_message(vm, "apply", this),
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

fn bound_chunk(vm: &mut Vm) -> ChunkId {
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

/// A captured value of a bound function. Those that are the same for all of them stay in the
/// cells of the template.
#[derive(Clone, Copy)]
enum Captured {
    Own(Value),
    Shared(UpvalId),
}

/// Every bound function runs the same code with other captured values. One that nobody can
/// reach keeps that code and its helper alive, so that `bind` need not create them.
fn install_bound_template(vm: &mut Vm) -> R<Value> {
    let name = vm.atoms.intern("boundCall");
    let helper = vm.register_native(name, bound_call_trampoline);
    let chunk = bound_chunk(vm);
    let unset = Captured::Own(Value::UNDEFINED);
    let template = with_roots(vm, |vm| {
        let no_args = Captured::Own(make_array(vm, &[])?);
        let captured = [unset, unset, no_args, Captured::Own(helper)];
        let meta = [Value::from_i32(0), Value::from_string(StringId::EMPTY)];
        Ok(alloc_bound_closure(vm, chunk, captured, meta, None))
    })?;
    vm.native_objects.push(template);
    Ok(template)
}

struct BoundParts {
    chunk: ChunkId,
    no_args: UpvalId,
    helper: UpvalId,
}

fn bound_parts(vm: &Vm) -> R<BoundParts> {
    let parts = vm.intrinsics.bound_template.and_then(|template| {
        let header = vm.heap.header(template);
        let data = vm.heap.closures.get_raw(header.payload as u32)?;
        Some(BoundParts {
            chunk: data.chunk?,
            no_args: *data.upvalues.get(2)?,
            helper: *data.upvalues.get(3)?,
        })
    });
    parts.ok_or_else(|| {
        err(
            ErrorKind::InternalError,
            "Function.prototype.bind is not installed",
        )
    })
}

/// Creates a bound function with its `length` and `name`, which `meta` holds in this order. A
/// collection would free cells that no closure has yet, so they follow the object.
fn alloc_bound_closure(
    vm: &mut Vm,
    chunk: ChunkId,
    captured: [Captured; 4],
    meta: [Value; 2],
    proto: Option<ObjectId>,
) -> Value {
    let base = vm.enter_roots();
    for value in meta {
        vm.root_temp(value);
    }
    for value in &captured {
        if let Captured::Own(value) = value {
            vm.root_temp(*value);
        }
    }
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = proto;
    header.flags |= FLAG_CALLABLE | CLOSURE_META_FLAG;
    let [length, name] = meta;
    let properties = [(Atom::LENGTH, length), (Atom::NAME, name)];
    let object = object_with(vm, SlabClass::Class2, header, META_FLAGS, properties);
    let bound = Value::from_object(object);
    let mut upvalues = Vec::with_capacity(captured.len() + 1);
    for value in captured.into_iter().chain([Captured::Own(bound)]) {
        upvalues.push(match value {
            Captured::Own(value) => vm.heap.alloc_upvalue(UpvalueCell { value, open: false }),
            Captured::Shared(cell) => cell,
        });
    }
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues,
        home: None,
    });
    let mut patched = vm.heap.header(object);
    patched.payload = u64::from(index);
    vm.heap.set_header(object, &patched);
    vm.exit_roots(base);
    bound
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

/// Reads a plain property that a function has itself, which is where `length` and `name` are
/// unless a page has deleted them.
fn own_function_value(vm: &Vm, target: Value, atom: Atom) -> Option<Value> {
    let id = target.as_object()?;
    if !matches!(
        vm.heap.kind_of(id),
        ObjectKind::Closure | ObjectKind::NativeFn
    ) {
        return None;
    }
    let entry = own_entry(vm, id, atom)?;
    (!entry.flags.is_accessor()).then_some(entry.value)
}

fn target_length(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<f64> {
    let atom = Atom::LENGTH;
    if let Some(value) = own_function_value(vm, target, atom) {
        return Ok(value.as_f64().map_or(0.0, to_integer_or_infinity));
    }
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
    Ok(value.as_f64().map_or(0.0, to_integer_or_infinity))
}

fn target_name(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, target: Value) -> R<StringId> {
    let value = match own_function_value(vm, target, Atom::NAME) {
        Some(value) => value,
        None => get_property(vm, host, target, Atom::NAME)?,
    };
    Ok(value.as_string().unwrap_or(StringId::EMPTY))
}

/// The length and name of a closure that has no properties yet. Reading them the usual way
/// would create them all, and a function is often bound right after it was created.
fn untouched_meta(vm: &Vm, target: Value) -> Option<(f64, Atom)> {
    let header = vm.heap.header(target.as_object()?);
    let untouched = header.kind == ObjectKind::Closure
        && header.flags & CLOSURE_META_FLAG == 0
        && header.shape == ShapeId::EMPTY;
    let chunk = closure_chunk(vm, target).filter(|_| untouched)?;
    let body = vm.chunks.get(chunk)?.as_resident()?;
    Some((f64::from(body.length), body.property_name()))
}

/// Returns `name` with the prefix of bound functions. Both parts are strings that already
/// exist, and joining them copies neither.
fn bound_name(vm: &mut Vm, name: StringId) -> Value {
    vm.root_temp(Value::from_string(name));
    let prefix = vm.atoms.intern("bound ");
    let prefix = crate::vm::atom_key_value(vm, prefix).as_string();
    let joined = vm
        .heap
        .strings
        .rope(prefix.unwrap_or(StringId::EMPTY), name);
    Value::from_string(joined)
}

/// Binds a native function of ours to `bound_this`. The result has no name and is no constructor.
pub(crate) fn bind_native(vm: &mut Vm, target: Value, bound_this: Value, length: u32) -> R<Value> {
    let proto = vm.intrinsics.function_proto;
    with_roots(vm, |vm| {
        vm.root_temp(target);
        vm.root_temp(bound_this);
        let parts = bound_parts(vm)?;
        let captured = [
            Captured::Own(target),
            Captured::Own(bound_this),
            Captured::Shared(parts.no_args),
            Captured::Shared(parts.helper),
        ];
        let meta = [
            Value::from_number(f64::from(length)),
            Value::from_string(StringId::EMPTY),
        ];
        let bound = alloc_bound_closure(vm, parts.chunk, captured, meta, proto);
        if let Some(id) = bound.as_object() {
            let mut header = vm.heap.header(id);
            header.flags =
                (header.flags & !crate::heap::FLAG_CTOR) | crate::builtins::FLAG_NON_CONSTRUCTIBLE;
            vm.heap.set_header(id, &header);
        }
        Ok(bound)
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
    let proto = crate::builtins::reflect::object_get_proto(vm, host, this)?;
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        if let Some(proto) = proto {
            vm.root_temp(Value::from_object(proto));
        }
        let (length, name) = match untouched_meta(vm, this) {
            Some((length, name)) if name.is_string() => {
                let name = crate::vm::atom_key_value(vm, name).as_string();
                (length, name.unwrap_or(StringId::EMPTY))
            }
            Some((length, _)) => (length, StringId::EMPTY),
            None => {
                let length = target_length(vm, host, this)?;
                (length, target_name(vm, host, this)?)
            }
        };
        let name = bound_name(vm, name);
        vm.root_temp(name);
        let bound_args = args.get(1..).unwrap_or(&[]);
        let remaining = length - bound_args.len() as f64;
        let length = Value::from_number(if remaining > 0.0 { remaining } else { 0.0 });
        let parts = bound_parts(vm)?;
        let bound_args = if bound_args.is_empty() {
            Captured::Shared(parts.no_args)
        } else {
            Captured::Own(array_from_values(vm, bound_args))
        };
        let captured = [
            Captured::Own(this),
            Captured::Own(arg(args, 0)),
            bound_args,
            Captured::Shared(parts.helper),
        ];
        let meta = [length, name];
        Ok(alloc_bound_closure(vm, parts.chunk, captured, meta, proto))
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
            "Function.prototype.toString requires that 'this' be a Function",
        ));
    }
    let Some(id) = this.as_object() else {
        return Err(err(
            ErrorKind::TypeError,
            "Function.prototype.toString requires that 'this' be a Function",
        ));
    };
    let source_atom = source_slot_atom(vm);
    let source = get_property(vm, host, this, source_atom)?;
    if source.is_string() {
        return Ok(source);
    }
    let header = vm.heap.header(id);
    if header.kind == ObjectKind::Closure {
        let text = vm
            .heap
            .closures
            .get_raw(header.payload as u32)
            .and_then(|data| data.chunk)
            .and_then(|chunk| vm.chunks.get(chunk))
            .and_then(|entry| entry.source_text())
            .map(str::to_owned);
        if let Some(text) = text {
            return Ok(sval(vm, &text));
        }
    }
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

fn function_proto_noop(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Ok(Value::UNDEFINED)
}

fn throw_restricted_property(
    _vm: &mut Vm,
    _host: &mut dyn HostHooks<Vm>,
    _this: Value,
    _args: &[Value],
) -> R<Value> {
    Err(err(
        ErrorKind::TypeError,
        "restricted function property access",
    ))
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
            has_state: false,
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
        let prototype_atom = crate::atom::Atom::PROTOTYPE;
        let _ = define_data(
            vm,
            function_id,
            prototype_atom,
            proto_value,
            PropertyFlags::NONE,
        );
        let length_atom = crate::atom::Atom::LENGTH;
        let name_atom = crate::atom::Atom::NAME;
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
        let ctor_atom = crate::atom::Atom::CONSTRUCTOR;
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
            let callee_atom = crate::atom::Atom::CALLEE;
            let value = vm.register_native(callee_atom, throw_restricted_property);
            if let Some(thrower_id) = value.as_object() {
                let mut header = vm.heap.header(thrower_id);
                header.flags = (header.flags & !FLAG_CTOR) | FLAG_NON_CONSTRUCTIBLE;
                vm.heap.set_header(thrower_id, &header);
                let name_atom = crate::atom::Atom::NAME;
                let length_atom = crate::atom::Atom::LENGTH;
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
#[path = "function_tests.rs"]
mod tests;
