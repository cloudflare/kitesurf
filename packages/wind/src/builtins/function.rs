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
use crate::vm::{NativeFn, Vm, bound_function, closure_payload, encode_ext, get_property, object_with};

mod instance_of;
pub(crate) use instance_of::instance_of_operator;
use instance_of::function_has_instance;
#[cfg(test)]
mod source_tests;

use super::object::{
    CLOSURE_META_FLAG, add_method, define_data, is_callable, own_entry, set_function_meta,
};
use super::{R, arg, array_get, array_len, ctor, err, sval, to_bool, to_text, with_roots};

const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const META_FLAGS: PropertyFlags = PropertyFlags::CONFIGURABLE;
const SOURCE_SLOT: &str = "\0ksFunctionSource";
const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
const BOUND_CHUNK_FLAG: u16 = 1 << 15;
/// The helper and the receiver cell. Bound arguments follow, each in a cell of its own;
/// `ClosureData.env` holds the target and `ClosureData.home` holds an object receiver.
pub(crate) const BOUND_CELLS: usize = 2;
// Header flag on `ObjectKind::Closure` marking bound functions so calls skip chunk entry
// checks. Bit 11 is free on closures and only used as a view flag on typed arrays.
pub(crate) const FLAG_BOUND: u16 = 1 << 11;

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

fn bound_target(vm: &Vm, value: Value) -> Option<Value> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure || header.flags & FLAG_BOUND == 0 {
        return None;
    }
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    data.env.map(Value::from_object)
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

/// Compiles a parsed `new Function` body directly, keeping the 4 KB lazy deferral threshold.
/// Skipping the wrapper script avoids an extra chunk, closure, and interpreter frame per call.
fn compile_dynamic_function(
    vm: &mut Vm,
    program: &crate::parser::ast::Program,
    fn_id: crate::parser::ast::FnId,
    source: &str,
) -> R<ChunkId> {
    let first = vm.chunks.mark();
    let lazy = vm.lazy_enabled
        && !vm.installing_builtins
        && source.len() >= crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE;
    if lazy {
        return crate::compiler::lazy_store::compile_function_program(vm, program, fn_id, source);
    }
    let chunk = crate::compiler::compile_function_chunk(
        program,
        fn_id,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
    )?;
    vm.attach_source(first, source);
    Ok(chunk)
}

fn alloc_dynamic_closure(vm: &mut Vm, chunk: ChunkId) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = vm.intrinsics.function_proto;
    header.flags |= FLAG_CALLABLE;
    let object = vm.rooted_alloc_object(SlabClass::Class2, header);
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env: None,
        upvalues: Vec::new(),
        home: None,
    });
    vm.heap
        .set_payload(object, closure_payload(index, Some(chunk)));
    Value::from_object(object)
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
        vm.collect_if_due(host, params.len().saturating_add(body.len()));
        // Omit the name from the wrapper so the body never sees an inner `anonymous` binding.
        // `anonymous_source` and `inferred_name` supply `toString` and `name` lazily instead.
        let source = format!("(function ({params}\n) {{\n{body}\n}})");
        let body_open = params
            .len()
            .checked_add(14)
            .and_then(|offset| u32::try_from(offset).ok())
            .ok_or_else(|| {
                err(
                    ErrorKind::SyntaxError,
                    "Source exceeds maximum parser input size",
                )
            })?;
        let (program, fn_id) =
            crate::parser::parse_dynamic_function(&source, &mut vm.atoms, vm.proposals, body_open)?;
        let chunk = compile_dynamic_function(vm, &program, fn_id, &source)?;
        let anonymous = vm.atoms.intern("anonymous");
        if let Some(entry) = vm.chunks.get_mut(chunk) {
            entry.anonymous_source = true;
            if let Some(body) = entry.as_resident_mut() {
                body.inferred_name = anonymous;
            }
        }
        Ok(alloc_dynamic_closure(vm, chunk))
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

/// Runs for `new` and for targets that cannot be called. Every other call goes to the target
/// at once. The running frame is that of the bound function.
fn bound_call_trampoline(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let closure = vm.frames.last().map(|frame| frame.closure);
    let Some((bound, closure)) = closure.and_then(|id| Some((bound_function(vm, id)?, id))) else {
        return Err(err(ErrorKind::InternalError, "bound function is missing"));
    };
    let new_target = arg(args, 0);
    let mut combined = bound.args;
    if let Some(id) = arg(args, 1).as_object() {
        combined.extend((0..array_len(vm, id)).map(|index| array_get(vm, id, index)));
    }
    let target = bound.target;
    if new_target.is_undefined() {
        let this_arg = coerce_this_argument(vm, host, target, bound.this)?;
        return vm.call_value(target, this_arg, &combined, host);
    }
    let effective = if new_target.as_object() == Some(closure) {
        target
    } else {
        new_target
    };
    vm.construct_value_with_target(host, target, &combined, effective)
}

fn bound_chunk(vm: &mut Vm) -> ChunkId {
    let captured = UpvalueDesc {
        is_local: false,
        index: 0,
    };
    let mut body = ChunkBody {
        flags: ChunkFlags(BOUND_CHUNK_FLAG),
        max_regs: 4,
        upvalues: vec![captured; BOUND_CELLS],
        ..ChunkBody::default()
    };
    body.code
        .extend_from_slice(&encode_ext(ExtOp::CreateArguments, 3, 0));
    body.code
        .extend_from_slice(&encode_ext(ExtOp::GetNewTarget, 2, 0));
    body.code
        .push(encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16));
    body.code.push(encode_abx(Opcode::GetUpval, 0, 0));
    body.code.push(encode_abc(Opcode::Call, 0, 2, 0));
    body.code.push(encode_abx(Opcode::Return, 0, 0));
    vm.register_chunk(body)
}

/// Every bound function runs the same code with other captured values. One that nobody can
/// reach keeps that code and its helper alive, so that `bind` need not create them.
fn install_bound_template(vm: &mut Vm) -> R<Value> {
    let name = vm.atoms.intern("boundCall");
    let helper = vm.register_native(name, bound_call_trampoline);
    let chunk = bound_chunk(vm);
    let template = with_roots(vm, |vm| {
        vm.root_temp(helper);
        let mut header = ObjHeader::new(ObjectKind::Closure);
        header.flags |= CLOSURE_META_FLAG | FLAG_BOUND;
        let object = vm.rooted_alloc_object(SlabClass::Class1, header);
        let upvalues = [helper, Value::UNDEFINED, Value::NULL]
            .map(|value| closed_cell(vm, value))
            .to_vec();
        set_bound_data(vm, object, chunk, (None, None), upvalues);
        Ok(Value::from_object(object))
    })?;
    vm.native_objects.push(template);
    Ok(template)
}

fn closed_cell(vm: &mut Vm, value: Value) -> UpvalId {
    vm.heap.alloc_upvalue(UpvalueCell { value, open: false })
}

fn bound_template_parts(vm: &Vm) -> Option<(ChunkId, UpvalId, UpvalId, UpvalId)> {
    let template = vm.intrinsics.bound_template?;
    let header = vm.heap.header(template);
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    let &[helper, undef, null] = data.upvalues.as_slice() else {
        return None;
    };
    Some((data.chunk?, helper, undef, null))
}

#[inline(always)]
fn bound_this_cell(
    vm: &mut Vm,
    this: Value,
    undef: UpvalId,
    null: UpvalId,
) -> (Option<ObjectId>, UpvalId) {
    let home = this.as_object();
    let cell = if home.is_some() || this.is_undefined() {
        undef
    } else if this.is_null() {
        null
    } else {
        closed_cell(vm, this)
    };
    (home, cell)
}

fn set_bound_data(
    vm: &mut Vm,
    object: ObjectId,
    chunk: ChunkId,
    (env, home): (Option<ObjectId>, Option<ObjectId>),
    upvalues: Vec<UpvalId>,
) {
    let index = vm.heap.alloc_closure(ClosureData {
        chunk: Some(chunk),
        env,
        upvalues,
        home,
    });
    vm.heap
        .set_payload(object, closure_payload(index, Some(chunk)));
}

/// Creates a bound function. Without `meta`, its `length` and `name` follow from the target
/// when somebody asks for them. The caller has rooted all that is given here.
fn alloc_bound_closure(
    vm: &mut Vm,
    (target, this): (Value, Value),
    args: &[Value],
    meta: Option<[Value; 2]>,
    proto: Option<ObjectId>,
) -> R<Value> {
    let (chunk, helper, undef, null) = bound_template_parts(vm).ok_or_else(|| {
        let message = "Function.prototype.bind is not installed";
        err(ErrorKind::InternalError, message)
    })?;
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = proto;
    header.flags |= FLAG_CALLABLE | FLAG_BOUND;
    let object = match meta {
        None => {
            let target_len = closure_chunk(vm, target)
                .and_then(|chunk| vm.chunks.get(chunk))
                .map_or(0, |entry| usize::from(entry.length()));
            header.aux_u32 = target_len.saturating_sub(args.len()) as u32;
            vm.rooted_alloc_object(SlabClass::Class1, header)
        }
        Some([length, name]) => {
            header.flags |= CLOSURE_META_FLAG;
            let properties = [(Atom::LENGTH, length), (Atom::NAME, name)];
            object_with(vm, SlabClass::Class1, header, META_FLAGS, properties)
        }
    };
    // Nothing can collect from here on, as a collection would free cells without a closure.
    let mut upvalues = vm.heap.spare_lists.take(BOUND_CELLS + args.len());
    let (home, this_cell) = bound_this_cell(vm, this, undef, null);
    upvalues.push(helper);
    upvalues.push(this_cell);
    for &value in args {
        upvalues.push(closed_cell(vm, value));
    }
    set_bound_data(vm, object, chunk, (target.as_object(), home), upvalues);
    Ok(Value::from_object(object))
}

/// Fast path for `bind` on an untouched plain closure whose operands stay rooted in the
/// caller's registers at `window`. Returns `Value::EMPTY` for every unusual target.
#[inline(never)]
pub(crate) fn bind_plain_closure(
    vm: &mut Vm,
    window: usize,
    argc: u8,
    target: Value,
    this_arg: Value,
    first_bound: Value,
) -> Value {
    let Some(target_id) = target.as_object() else {
        return Value::EMPTY;
    };
    let target_header = vm.heap.header(target_id);
    if target_header.kind != ObjectKind::Closure
        || target_header.proto != vm.intrinsics.function_proto
        || target_header.shape != ShapeId::EMPTY
        || target_header.flags & (CLOSURE_META_FLAG | FLAG_BOUND) != 0
    {
        return Value::EMPTY;
    }
    let target_chunk = core::num::NonZeroU32::new((target_header.payload >> 32) as u32)
        .map(ChunkId::new)
        .or_else(|| {
            vm.heap
                .closures
                .get_raw(target_header.payload as u32)
                .and_then(|data| data.chunk)
        });
    let Some(target_entry) = target_chunk.and_then(|chunk| vm.chunks.get(chunk)) else {
        return Value::EMPTY;
    };
    if target_entry.flags().is_none() {
        return Value::EMPTY;
    }
    let target_len = usize::from(target_entry.length());
    let Some((chunk, helper, undef, null)) = bound_template_parts(vm) else {
        return Value::EMPTY;
    };
    let bound_count = usize::from(argc).saturating_sub(1);
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = target_header.proto;
    header.flags |= FLAG_CALLABLE | FLAG_BOUND;
    header.aux_u32 = target_len.saturating_sub(bound_count) as u32;
    let object = vm.rooted_alloc_object(SlabClass::Class1, header);
    let mut upvalues = vm.heap.spare_lists.take(BOUND_CELLS + bound_count);
    let (home, this_cell) = bound_this_cell(vm, this_arg, undef, null);
    upvalues.push(helper);
    upvalues.push(this_cell);
    match bound_count {
        0 => {}
        1 => upvalues.push(closed_cell(vm, first_bound)),
        _ => {
            upvalues.push(closed_cell(vm, first_bound));
            let start = window + 4;
            let end = start + (bound_count - 1);
            for slot in start..end {
                let value = vm.regs.get(slot).copied().unwrap_or_default();
                upvalues.push(closed_cell(vm, value));
            }
        }
    }
    set_bound_data(vm, object, chunk, (Some(target_id), home), upvalues);
    Value::from_object(object)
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

/// Whether `length` and `name` of a function still follow from its code. A function is often
/// bound right after it was created, and then neither it nor the result needs any.
fn has_initial_meta(vm: &Vm, target: Value) -> bool {
    let Some(id) = target.as_object() else {
        return false;
    };
    let header = vm.heap.header(id);
    let untouched = header.kind == ObjectKind::Closure
        && header.flags & CLOSURE_META_FLAG == 0
        && header.shape == ShapeId::EMPTY;
    let chunk = closure_chunk(vm, target).filter(|_| untouched);
    chunk
        .and_then(|chunk| vm.chunks.get(chunk)?.as_resident())
        .is_some_and(|body| body.flags.0 & BOUND_CHUNK_FLAG == 0)
}

/// Returns `name` with the prefix of bound functions. Both parts are strings that already
/// exist, and joining them copies neither.
pub(crate) fn bound_name(vm: &mut Vm, name: StringId) -> Value {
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
        let meta = [
            Value::from_number(f64::from(length)),
            Value::from_string(StringId::EMPTY),
        ];
        let bound = alloc_bound_closure(vm, (target, bound_this), &[], Some(meta), proto)?;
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
        let bound_args = args.get(1..).unwrap_or(&[]);
        let meta = if has_initial_meta(vm, this) {
            None
        } else {
            Some(meta_for_bound(vm, host, this, bound_args.len())?)
        };
        alloc_bound_closure(vm, (this, arg(args, 0)), bound_args, meta, proto)
    })
}

/// Reads what a page may have changed, so this cannot wait. The caller opened a root frame.
#[inline(never)]
fn meta_for_bound(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    target: Value,
    count: usize,
) -> R<[Value; 2]> {
    let remaining = target_length(vm, host, target)? - count as f64;
    let name = target_name(vm, host, target)?;
    let name = bound_name(vm, name);
    vm.root_temp(name);
    let length = Value::from_number(if remaining > 0.0 { remaining } else { 0.0 });
    Ok([length, name])
}

fn format_closure_source(text: &str, anonymous: bool) -> String {
    if anonymous && let Some(rest) = text.strip_prefix("function ") {
        return format!("function anonymous{rest}");
    }
    text.to_owned()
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
            .and_then(|entry| {
                let text = entry.source_text()?;
                Some(format_closure_source(text, entry.anonymous_source))
            });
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
        intrinsics.throw_type_error = thrower.as_object();
        vm.intrinsics.throw_type_error = intrinsics.throw_type_error;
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
