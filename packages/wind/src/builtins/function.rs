// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! ECMAScript `Function` builtins: `call`, `apply`, `bind`, `toString`, and
//! `Symbol.hasInstance`.

use alloc::{format, vec};
use alloc::string::String;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::builtins::FLAG_NON_CONSTRUCTIBLE;
use crate::compiler::bytecode::{
    ChunkBody, ChunkFlags, ExtOp, Opcode, PrimKind, UpvalueDesc, VerifiedChunkBody, encode_abc,
    encode_abx,
};
use crate::error::ErrorKind;
use crate::heap::{ClosureData, FLAG_CALLABLE, ObjectKind, ObjHeader, SlabClass, UpvalueCell};
use crate::host::HostHooks;
use crate::realm::Intrinsics;
use crate::shape::PropertyFlags;
use crate::value::{ChunkId, ObjectId, ShapeId, StringId, UpvalId, Value};
use crate::vm::{
    NativeFn, Vm, bound_function, closure_payload, encode_ext, get_property, object_with,
    resolve_bound_new_target,
};
use smallvec::SmallVec;

mod instance_of;
pub(crate) use instance_of::instance_of_operator;
use instance_of::function_has_instance;
#[cfg(test)]
mod source_tests;

use super::object::{
    CLOSURE_META_FLAG, add_method, define_accessor, define_data, is_callable, own_entry,
    set_function_meta,
};
use super::{R, arg, array_get, array_len, ctor, err, sval, to_str, with_roots};

const METHOD_FLAGS: PropertyFlags = PropertyFlags::WRITABLE.union(PropertyFlags::CONFIGURABLE);
const META_FLAGS: PropertyFlags = PropertyFlags::CONFIGURABLE;
const SOURCE_SLOT: &str = "\0ksFunctionSource";
const MAX_DYNAMIC_FUNCTION_SOURCE: usize = 64 * 1024 * 1024;
/// Hard ceiling on total bound arguments stored on a single flattened bound function.
pub(crate) const MAX_BOUND_ARGS: usize = 65_536;
const PRIVATE_SYMBOL_BIT: u32 = 0x4000_0000;
const BOUND_CHUNK_FLAG: u16 = 1 << 15;
/// The helper, receiver and direct bound parent. Bound arguments follow, one cell each;
/// `ClosureData.env` holds the target and `ClosureData.home` holds an object receiver.
pub(crate) const BOUND_CELLS: usize = 3;
// Header flag on `ObjectKind::Closure` marking bound functions so calls skip chunk entry
// checks. Bit 11 is free on closures and only used as a view flag on typed arrays.
pub(crate) const FLAG_BOUND: u16 = 1 << 11;
/// Set beside `FLAG_BOUND` when the function carries arguments, so a call skips one relay.
/// Shares bit 15 with `FLAG_DYNAMIC_CTOR`: test `FLAG_BOUND` before reading either on closures.
pub(crate) const FLAG_BOUND_ARGS: u16 = 1 << 15;

fn source_slot_atom(vm: &mut Vm) -> Atom {
    let raw = vm.atoms.intern(SOURCE_SLOT);
    Atom::from_symbol(crate::value::SymbolId(raw.0 | PRIVATE_SYMBOL_BIT))
}
/// The code of `id` when it is a closure, also when its code is not resident.
pub(crate) fn closure_chunk_of(vm: &Vm, id: ObjectId) -> Option<ChunkId> {
    crate::vm::upvalue::closure_chunk_of_id(vm, id)
}
fn bound_target(vm: &Vm, value: Value) -> Option<Value> {
    let id = value.as_object()?;
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure || header.flags & FLAG_BOUND == 0 {
        return None;
    }
    if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
        return ObjectId::from_raw(header.payload as u32).map(Value::from_object);
    }
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    data.env.map(Value::from_object)
}

fn source_too_long() -> crate::error::JsError {
    err(
        ErrorKind::RangeError,
        "Function source exceeds maximum length",
    )
}

/// Assembles synthesized source text under a hard byte cap.
struct BoundedSourceBuilder {
    out: Vec<u8>,
    limit: usize,
}

impl BoundedSourceBuilder {
    fn with_hint(limit: usize, hint: usize) -> R<Self> {
        let mut out = Vec::new();
        let initial = hint.min(limit);
        if initial > 0 {
            out.try_reserve_exact(initial)
                .map_err(|_| source_too_long())?;
        }
        Ok(Self { out, limit })
    }

    fn len(&self) -> usize {
        self.out.len()
    }
    fn reserve(&mut self, added: usize) -> R<()> {
        let next = self
            .out
            .len()
            .checked_add(added)
            .ok_or_else(source_too_long)?;
        if next > self.limit {
            return Err(source_too_long());
        }
        Ok(())
    }
    fn push_bytes(&mut self, bytes: &[u8]) -> R<()> {
        self.reserve(bytes.len())?;
        self.out.extend_from_slice(bytes);
        Ok(())
    }

    fn push_byte(&mut self, byte: u8) -> R<()> {
        self.reserve(1)?;
        self.out.push(byte);
        Ok(())
    }

    fn push_arg(&mut self, vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<()> {
        let id = to_str(vm, host, value)?;
        let units = vm.heap.strings.len(id) as usize;
        if let Some(ascii) = vm.heap.strings.ascii_text(id) {
            let len = ascii.len();
            self.reserve(len)?;
            if let Some(ascii) = vm.heap.strings.ascii_text(id) {
                self.out.extend_from_slice(ascii.as_bytes());
                return Ok(());
            }
        }
        if vm.heap.strings.is_ascii(id) {
            self.reserve(units)?;
            let start = self.out.len();
            if vm.heap.strings.push_latin1_into(id, &mut self.out) {
                return Ok(());
            }
            self.out.truncate(start);
        }
        // Reject oversized strings before UTF-8 / surrogate expansion.
        let min_next = self
            .out
            .len()
            .checked_add(units)
            .ok_or_else(source_too_long)?;
        if min_next > self.limit {
            return Err(source_too_long());
        }
        let (source, has_surrogates) = crate::parser::string_source(&vm.heap.strings, id);
        if !has_surrogates {
            self.reserve(source.len())?;
            self.out.extend_from_slice(source.as_bytes());
            return Ok(());
        }
        let mut added = 0usize;
        for ch in source.chars() {
            let width = if crate::parser::surrogate_placeholder_unit(ch).is_some() {
                6
            } else {
                ch.len_utf8()
            };
            added = added.checked_add(width).ok_or_else(source_too_long)?;
        }
        self.reserve(added)?;
        for ch in source.chars() {
            if let Some(unit) = crate::parser::surrogate_placeholder_unit(ch) {
                push_source_escape(&mut self.out, unit);
            } else {
                self.out
                    .extend_from_slice(ch.encode_utf8(&mut [0u8; 4]).as_bytes());
            }
        }
        Ok(())
    }

    fn into_string(self) -> R<String> {
        String::from_utf8(self.out)
            .map_err(|_| err(ErrorKind::InternalError, "invalid function source text"))
    }
}

fn push_source_escape(out: &mut Vec<u8>, unit: u16) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.extend_from_slice(b"\\u");
    for shift in (0..4u32).rev() {
        let nibble = ((u32::from(unit) >> (shift * 4)) & 0xF) as usize;
        out.push(HEX[nibble]);
    }
}

fn dynamic_prefix(kind: crate::parser::DynamicFunctionKind) -> &'static [u8] {
    match kind {
        crate::parser::DynamicFunctionKind::Normal => b"(function (",
        crate::parser::DynamicFunctionKind::Async => b"(async function (",
        crate::parser::DynamicFunctionKind::Generator => b"(function* (",
        crate::parser::DynamicFunctionKind::AsyncGenerator => b"(async function* (",
    }
}

fn build_function_source(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    args: &[Value],
    kind: crate::parser::DynamicFunctionKind,
) -> R<(String, u32)> {
    let prefix = dynamic_prefix(kind);
    let sum_lens: usize = args
        .iter()
        .filter_map(|v| v.as_string())
        .fold(0usize, |total, id| {
            total.saturating_add(vm.heap.strings.len(id) as usize)
        });
    if sum_lens > MAX_DYNAMIC_FUNCTION_SOURCE {
        return Err(source_too_long());
    }
    vm.charge_work(sum_lens as u64)?;
    let commas = args.len().saturating_sub(2);
    let hint = sum_lens
        .saturating_add(commas)
        .saturating_add(prefix.len() + 8);
    let mut builder = BoundedSourceBuilder::with_hint(MAX_DYNAMIC_FUNCTION_SOURCE, hint)?;
    builder.push_bytes(prefix)?;
    let count = args.len();
    for (index, &value) in args.iter().take(count.saturating_sub(1)).enumerate() {
        if index > 0 {
            builder.push_byte(b',')?;
        }
        builder.push_arg(vm, host, value)?;
    }
    let body_open = u32::try_from(builder.len() + 3).map_err(|_| {
        err(
            ErrorKind::SyntaxError,
            "Source exceeds maximum parser input size",
        )
    })?;
    builder.push_bytes(b"\n) {\n")?;
    if let Some(&body) = args.last() {
        builder.push_arg(vm, host, body)?;
    }
    builder.push_bytes(b"\n})")?;
    Ok((builder.into_string()?, body_open))
}

/// Compiles a parsed dynamic function body directly, keeping the 4 KB lazy deferral threshold.
/// Skipping the wrapper script avoids an extra chunk, closure, and interpreter frame per call.
fn compile_dynamic_function(
    vm: &mut Vm,
    program: crate::parser::ast::Program,
    fn_id: crate::parser::ast::FnId,
    source: &crate::compiler::bytecode::SourceText,
) -> R<ChunkId> {
    let first = vm.chunks.mark();
    let lazy = vm.lazy_enabled
        && !vm.installing_builtins
        && source.len() >= crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE;
    if lazy {
        return crate::compiler::lazy_store::compile_function_program(vm, program, fn_id, source);
    }
    let compiled = crate::compiler::compile_function_chunk(
        &program,
        fn_id,
        &mut vm.heap,
        &mut vm.atoms,
        &mut vm.chunks,
    );
    vm.chunks.return_ast_arena(program.arena);
    let chunk = compiled?;
    vm.chunks.add_source(first, source);
    let bytes = vm.chunks.page_bytes();
    vm.heap.external.set_code_bytes(bytes);
    Ok(chunk)
}

fn default_dynamic_proto(
    vm: &mut Vm,
    kind: crate::parser::DynamicFunctionKind,
) -> Option<ObjectId> {
    let atom = match kind {
        crate::parser::DynamicFunctionKind::Normal => return vm.intrinsics.function_proto,
        crate::parser::DynamicFunctionKind::Async => Atom::ASYNC_FUNCTION_PROTO,
        crate::parser::DynamicFunctionKind::Generator => {
            vm.atoms.intern("__ks_generator_func_proto")
        }
        crate::parser::DynamicFunctionKind::AsyncGenerator => {
            vm.atoms.intern("__ks_async_gen_func_proto")
        }
    };
    vm.hidden_global(atom)
        .and_then(Value::as_object)
        .or(vm.intrinsics.function_proto)
}

fn realm_dynamic_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    new_target: Value,
    kind: crate::parser::DynamicFunctionKind,
) -> R<Option<ObjectId>> {
    let field_name = match kind {
        crate::parser::DynamicFunctionKind::Normal => return Ok(vm.intrinsics.function_proto),
        crate::parser::DynamicFunctionKind::Async => "asyncFuncProto",
        crate::parser::DynamicFunctionKind::Generator => "generatorFuncProto",
        crate::parser::DynamicFunctionKind::AsyncGenerator => "asyncGenFuncProto",
    };
    let Some(slot_atom) = crate::builtins::generator::slots::slot_atom(vm, 3) else {
        return Ok(default_dynamic_proto(vm, kind));
    };
    let field_atom = vm.atoms.intern(field_name);
    let mut current = crate::builtins::reflect::object_get_proto(vm, host, new_target)?;
    let mut hops = 0usize;
    while let Some(proto_id) = current {
        hops += 1;
        if hops > 1024 {
            break;
        }
        if let Some(entry) = own_entry(vm, proto_id, slot_atom)
            && let Some(rec_id) = entry.value.as_object()
            && let Some(field) = own_entry(vm, rec_id, field_atom)
            && let Some(target_proto) = field.value.as_object()
        {
            return Ok(Some(target_proto));
        }
        current =
            crate::builtins::reflect::object_get_proto(vm, host, Value::from_object(proto_id))?;
    }
    Ok(default_dynamic_proto(vm, kind))
}

fn resolve_dynamic_proto(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    kind: crate::parser::DynamicFunctionKind,
    ctor_fn: crate::vm::NativeFnPtr,
) -> R<Option<ObjectId>> {
    if kind == crate::parser::DynamicFunctionKind::Normal {
        return Ok(vm.intrinsics.function_proto);
    }
    let new_target = if let Some(target) = crate::vm::context_new_target(vm, this) {
        crate::vm::mark_new_target_prototype_read(vm, host, this);
        Some(target)
    } else if crate::builtins::number::is_construct_call(vm, this, ctor_fn) {
        Some(this)
    } else {
        None
    };
    let Some(new_target) = new_target else {
        return Ok(default_dynamic_proto(vm, kind));
    };
    vm.root_temp(new_target);
    let candidate = get_property(vm, host, new_target, Atom::PROTOTYPE)?;
    if let Some(proto_id) = candidate.as_object() {
        return Ok(Some(proto_id));
    }
    realm_dynamic_proto(vm, host, new_target, kind)
}

fn alloc_dynamic_closure(vm: &mut Vm, chunk: ChunkId, proto: Option<ObjectId>) -> Value {
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = proto;
    header.flags |= FLAG_CALLABLE;
    header.payload = closure_payload(0, Some(chunk));
    Value::from_object(vm.rooted_alloc_object(SlabClass::Class0, header))
}

/// Single Rust `CreateDynamicFunction` choke point for `Function`, `AsyncFunction`,
/// `GeneratorFunction`, and `AsyncGeneratorFunction`.
pub(crate) fn dynamic_function_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: crate::parser::DynamicFunctionKind,
    ctor_fn: crate::vm::NativeFnPtr,
) -> R<Value> {
    with_roots(vm, |vm| {
        vm.root_temp(this);
        for &value in args {
            vm.root_temp(value);
        }
        let (raw_source, body_open) = build_function_source(vm, host, args, kind)?;
        vm.collect_if_due(host, raw_source.len());
        // Omit the name from the wrapper so the body never sees an inner `anonymous` binding.
        // `anonymous_source` and `inferred_name` supply `toString` and `name` lazily instead.
        let source = crate::compiler::bytecode::source_text_from_string(raw_source);
        let lazy = vm.lazy_enabled
            && !vm.installing_builtins
            && source.len() >= crate::compiler::lazy_store::MIN_LAZY_EVAL_SOURCE;
        vm.heap.ensure_parse_room(source.len());
        let (arena, mut lazy_refs) = if lazy {
            vm.chunks.take_parser_scratch(source.len())
        } else {
            (vm.chunks.take_ast_arena(source.len()), None)
        };
        let opts = crate::parser::DynamicFunctionParse {
            proposals: vm.proposals,
            expected_body_open: body_open,
            kind,
            skip_lazy_refs: !lazy,
        };
        let parsed = crate::parser::parse_dynamic_function_kind_with_scratch(
            &source,
            &mut vm.atoms,
            opts,
            arena,
            &mut lazy_refs,
        );
        if lazy {
            vm.chunks.return_lazy_refs(lazy_refs);
        }
        let (program, fn_id) = parsed?;
        let chunk = compile_dynamic_function(vm, program, fn_id, &source)?;
        let anonymous = vm.atoms.known_or_intern(Atom::ANONYMOUS, "anonymous");
        vm.chunks.set_anonymous_source(chunk);
        if let Some(entry) = vm.chunks.get_mut(chunk) {
            match &mut entry.storage {
                crate::compiler::bytecode::ChunkStorage::Resident(body) => {
                    body.set_inferred_name(anonymous);
                }
                crate::compiler::bytecode::ChunkStorage::Lazy(id) => {
                    if let Some(lazy) = vm.lazy_store.entry_mut(*id) {
                        lazy.set_inferred_name(anonymous);
                    }
                }
                crate::compiler::bytecode::ChunkStorage::Swapped(_)
                | crate::compiler::bytecode::ChunkStorage::Freed(_) => {}
            }
        }
        let proto = resolve_dynamic_proto(vm, host, this, kind, ctor_fn)?;
        Ok(alloc_dynamic_closure(vm, chunk, proto))
    })
}

fn function_ctor(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    dynamic_function_ctor(
        vm,
        host,
        this,
        args,
        crate::parser::DynamicFunctionKind::Normal,
        function_ctor,
    )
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
    if vm.heap.kind_of(id) != ObjectKind::Closure
        || closure_chunk_of(vm, id)
            .and_then(|c| vm.chunk_flags(c))
            .is_some_and(|f| f.has(ChunkFlags::STRICT))
    {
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
    let text = super::describe::value_text(vm, value);
    let parts = [
        "Function.prototype.",
        method,
        " was called on ",
        text.as_str(),
        ", which is a ",
        crate::vm::ops::type_of(value),
        " and not a function",
    ];
    super::describe::joined(&parts)
}

#[derive(Clone, Copy)]
enum InvokeKind {
    Call,
    Apply,
}

fn invoke_method(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
    kind: InvokeKind,
) -> R<Value> {
    let method = match kind {
        InvokeKind::Call => "call",
        InvokeKind::Apply => "apply",
    };
    if !is_callable(vm, this) {
        return Err(err(
            ErrorKind::TypeError,
            &non_callable_message(vm, method, this),
        ));
    }
    let this_arg = arg(args, 0);
    let list = match kind {
        InvokeKind::Apply => Some(array_like_list(vm, host, arg(args, 1))?),
        InvokeKind::Call => None,
    };
    let rest = match &list {
        Some(list) => &list[..],
        None => args.get(1..).unwrap_or(&[]),
    };
    let this_arg = coerce_this_argument(vm, host, this, this_arg)?;
    vm.call_value(this, this_arg, rest, host)
}

fn array_like_list(vm: &mut Vm, host: &mut dyn HostHooks<Vm>, value: Value) -> R<Vec<Value>> {
    if value.is_nullish() {
        return Ok(Vec::new());
    }
    crate::builtins::proxy::create_list_from_array_like(vm, host, value, false)
}

fn function_call(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    invoke_method(vm, host, this, args, InvokeKind::Call)
}

fn function_apply(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    args: &[Value],
) -> R<Value> {
    invoke_method(vm, host, this, args, InvokeKind::Apply)
}

/// Runs for `new` and for targets that cannot be called. Every other call goes to the target
/// at once. The running frame is that of the bound function.
#[optimize(size)]
fn bound_call_trampoline(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    _this: Value,
    args: &[Value],
) -> R<Value> {
    let Some(closure) = vm.frames.last().map(|frame| frame.closure()) else {
        return Err(err(ErrorKind::InternalError, "bound function is missing"));
    };
    let Some(bound) = bound_function(vm, closure) else {
        return Err(err(ErrorKind::InternalError, "bound function is missing"));
    };
    let new_target = arg(args, 0);
    let call_args = arg(args, 1).as_object();
    let call_count = call_args.map_or(0, |id| array_len(vm, id));
    let effective = resolve_bound_new_target(vm, closure, &bound, new_target)?;
    let mut combined = bound.args;
    if let Some(id) = call_args {
        combined.extend((0..call_count).map(|index| array_get(vm, id, index)));
    }
    let target = bound.target;
    if new_target.is_undefined() {
        let this_arg = coerce_this_argument(vm, host, target, bound.this)?;
        return vm.call_value(target, this_arg, &combined, host);
    }
    vm.construct_value_with_target(host, target, &combined, effective)
}

#[optimize(size)]
fn bound_chunk(vm: &mut Vm) -> R<ChunkId> {
    let mut code = Vec::with_capacity(8);
    code.extend_from_slice(&encode_ext(ExtOp::CreateArguments, 3, 0));
    code.extend_from_slice(&encode_ext(ExtOp::GetNewTarget, 2, 0));
    code.push(encode_abx(Opcode::LoadPrim, 1, PrimKind::Undefined as u16));
    code.push(encode_abx(Opcode::GetUpval, 0, 0));
    code.push(encode_abc(Opcode::Call, 0, 2, 0));
    code.push(encode_abx(Opcode::Return, 0, 0));
    let body = ChunkBody {
        flags: ChunkFlags(BOUND_CHUNK_FLAG),
        max_regs: 4,
        code: code.into_boxed_slice(),
        upvalues: vec![
            UpvalueDesc {
                is_local: false,
                index: 0,
            };
            BOUND_CELLS
        ],
        ..ChunkBody::default()
    };
    let body = VerifiedChunkBody::verify(body)?;
    Ok(vm.register_chunk(body))
}

/// Every bound function runs the same code with other captured values. One that nobody can
/// reach keeps that code and its helper alive, so that `bind` need not create them.
#[optimize(size)]
#[inline(never)]
fn install_bound_template(vm: &mut Vm) -> R<Value> {
    let name = vm.atoms.intern("boundCall");
    let helper = vm.register_native(name, bound_call_trampoline);
    let chunk = bound_chunk(vm)?;
    let template = with_roots(vm, |vm| {
        vm.root_temp(helper);
        let mut header = ObjHeader::new(ObjectKind::Closure);
        header.flags |= CLOSURE_META_FLAG | FLAG_BOUND;
        let object = vm.rooted_alloc_object(SlabClass::Class1, header);
        let upvalues = [helper, Value::UNDEFINED, Value::NULL].map(|value| closed_cell(vm, value));
        set_bound_data(vm, object, chunk, (None, None), &upvalues);
        Ok(Value::from_object(object))
    })?;
    vm.native_objects.push(template);
    Ok(template)
}

fn closed_cell(vm: &mut Vm, value: Value) -> UpvalId {
    vm.heap.alloc_upvalue(UpvalueCell::closed(value))
}

fn bound_template_parts(vm: &Vm) -> Option<(ChunkId, UpvalId, UpvalId, UpvalId)> {
    let template = vm.intrinsics.bound_template?;
    let header = vm.heap.header(template);
    let data = vm.heap.closures.get_raw(header.payload as u32)?;
    let [helper, undef, null] = vm.heap.upval_lists.slice(data.upvalues) else {
        return None;
    };
    Some((
        crate::vm::upvalue::closure_chunk(header)?,
        helper.try_get()?,
        undef.try_get()?,
        null.try_get()?,
    ))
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

#[inline(always)]
fn set_bound_data(
    vm: &mut Vm,
    object: ObjectId,
    chunk: ChunkId,
    (env, home): (Option<ObjectId>, Option<ObjectId>),
    upvalues: &[UpvalId],
) {
    let upvalues = vm.heap.upval_lists.alloc_slice(upvalues);
    let data = ClosureData {
        env,
        upvalues,
        home,
    };
    #[cfg(not(feature = "gc_zeal"))]
    let index = match vm.heap.closures.alloc_free_zero_bytes(|| data) {
        Some(raw) => raw,
        None => vm.heap.alloc_closure(data),
    };
    #[cfg(feature = "gc_zeal")]
    let index = vm.heap.alloc_closure(data);
    vm.heap
        .set_payload(object, closure_payload(index, Some(chunk)));
}

fn bound_args_overflow() -> crate::error::JsError {
    err(ErrorKind::RangeError, "Maximum call stack size exceeded")
}

enum ExistingBoundArgs {
    Cells(SmallVec<[UpvalId; 5]>),
    InlineOne(Value),
}

impl ExistingBoundArgs {
    fn len(&self) -> usize {
        match self {
            Self::Cells(cells) => cells.len(),
            Self::InlineOne(_) => 1,
        }
    }
}

/// Flattens an already-bound target so no bound closure ever points at another bound closure.
fn flatten_bound_target(
    vm: &Vm,
    target: Value,
    this: Value,
    new_args_len: usize,
) -> R<(Value, Value, ExistingBoundArgs, bool)> {
    let Some(id) = target.as_object() else {
        return Ok((
            target,
            this,
            ExistingBoundArgs::Cells(SmallVec::new()),
            false,
        ));
    };
    let header = vm.heap.header(id);
    if header.kind != ObjectKind::Closure || header.flags & FLAG_BOUND == 0 {
        return Ok((
            target,
            this,
            ExistingBoundArgs::Cells(SmallVec::new()),
            false,
        ));
    }
    if header.flags & crate::heap::FLAG_INLINE_UPVALS != 0 {
        let Some(inner_target) = ObjectId::from_raw(header.payload as u32) else {
            return Ok((
                target,
                this,
                ExistingBoundArgs::Cells(SmallVec::new()),
                false,
            ));
        };
        let Some(&[this_bits, arg0_bits]) = vm.heap.cells.get(id.raw() as usize + 2) else {
            return Ok((
                target,
                this,
                ExistingBoundArgs::Cells(SmallVec::new()),
                false,
            ));
        };
        let existing = if header.flags & FLAG_BOUND_ARGS != 0 {
            ExistingBoundArgs::InlineOne(Value(arg0_bits))
        } else {
            ExistingBoundArgs::Cells(SmallVec::new())
        };
        let total = existing
            .len()
            .checked_add(new_args_len)
            .ok_or_else(bound_args_overflow)?;
        if total > MAX_BOUND_ARGS {
            return Err(bound_args_overflow());
        }
        let non_ctor = header.flags & FLAG_NON_CONSTRUCTIBLE != 0;
        return Ok((
            Value::from_object(inner_target),
            Value(this_bits),
            existing,
            non_ctor,
        ));
    }
    let Some(data) = vm.heap.closures.get_raw(header.payload as u32) else {
        return Ok((
            target,
            this,
            ExistingBoundArgs::Cells(SmallVec::new()),
            false,
        ));
    };
    let Some(inner_target) = data.env.map(Value::from_object) else {
        return Ok((
            target,
            this,
            ExistingBoundArgs::Cells(SmallVec::new()),
            false,
        ));
    };
    let upvals = vm.heap.upval_lists.slice(data.upvalues);
    let inner_this = match data.home {
        Some(obj) => Value::from_object(obj),
        None => upvals
            .get(1)
            .and_then(|cell| vm.heap.upvalues.get_raw(cell.raw()))
            .map_or(Value::UNDEFINED, |cell| cell.value()),
    };
    let existing_slice = upvals.get(BOUND_CELLS..).unwrap_or(&[]);
    let total = existing_slice
        .len()
        .checked_add(new_args_len)
        .ok_or_else(bound_args_overflow)?;
    if total > MAX_BOUND_ARGS {
        return Err(bound_args_overflow());
    }
    let mut existing = SmallVec::<[UpvalId; 5]>::new();
    for slot in existing_slice {
        existing.push(slot.try_get().ok_or_else(bound_args_overflow)?);
    }
    let non_ctor = header.flags & FLAG_NON_CONSTRUCTIBLE != 0;
    Ok((
        inner_target,
        inner_this,
        ExistingBoundArgs::Cells(existing),
        non_ctor,
    ))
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
    let (flat_target, flat_this, existing_args, inherit_non_ctor) =
        flatten_bound_target(vm, target, this, args.len())?;
    let parent = target.as_object().filter(|&id| {
        let header = vm.heap.header(id);
        header.kind == ObjectKind::Closure && header.flags & FLAG_BOUND != 0
    });
    let total_args = existing_args
        .len()
        .checked_add(args.len())
        .ok_or_else(bound_args_overflow)?;
    if total_args > MAX_BOUND_ARGS {
        return Err(bound_args_overflow());
    }
    let mut upvalues = SmallVec::<[UpvalId; 5]>::new();
    let (chunk, helper, undef, null) = bound_template_parts(vm).ok_or_else(|| {
        let message = "Function.prototype.bind is not installed";
        err(ErrorKind::InternalError, message)
    })?;
    vm.root_temp(flat_target);
    vm.root_temp(flat_this);
    vm.root_temp(parent.map_or(Value::UNDEFINED, Value::from_object));
    if let ExistingBoundArgs::InlineOne(v) = &existing_args {
        vm.root_temp(*v);
    }
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = proto;
    header.flags |= FLAG_CALLABLE | FLAG_BOUND;
    if total_args > 0 {
        header.flags |= FLAG_BOUND_ARGS;
    }
    if inherit_non_ctor {
        header.flags |= FLAG_NON_CONSTRUCTIBLE;
    }
    let object = match meta {
        None => {
            let target_len = flat_target
                .as_object()
                .and_then(|id| closure_chunk_of(vm, id))
                .map_or(0, |chunk| usize::from(vm.chunk_length(chunk)));
            header.aux_u32 = target_len.saturating_sub(total_args) as u32;
            vm.rooted_alloc_object(SlabClass::Class0, header)
        }
        Some([length, name]) => {
            header.flags |= CLOSURE_META_FLAG;
            let properties = [(Atom::LENGTH, length), (Atom::NAME, name)];
            object_with(vm, SlabClass::Class1, header, META_FLAGS, properties)
        }
    };
    // Nothing can collect from here on, as a collection would free cells without a closure.
    let (home, this_cell) = bound_this_cell(vm, flat_this, undef, null);
    upvalues.push(helper);
    upvalues.push(this_cell);
    upvalues.push(parent.map_or(undef, |id| closed_cell(vm, Value::from_object(id))));
    match existing_args {
        ExistingBoundArgs::Cells(cells) => upvalues.extend_from_slice(&cells),
        ExistingBoundArgs::InlineOne(value) => upvalues.push(closed_cell(vm, value)),
    }
    for &value in args {
        upvalues.push(closed_cell(vm, value));
    }
    set_bound_data(
        vm,
        object,
        chunk,
        (flat_target.as_object(), home),
        &upvalues,
    );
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
    let target_chunk = crate::vm::upvalue::closure_chunk(target_header);
    let Some(target_chunk) = target_chunk else {
        return Value::EMPTY;
    };
    let target_len = {
        let Some(entry) = vm.chunks.get(target_chunk) else {
            return Value::EMPTY;
        };
        match &entry.storage {
            crate::compiler::bytecode::ChunkStorage::Lazy(lazy_id) => {
                let lazy_id = *lazy_id;
                let Some(lazy_entry) = vm.lazy_store.entry(lazy_id) else {
                    return Value::EMPTY;
                };
                usize::from(vm.lazy_store.length_of(lazy_id, lazy_entry))
            }
            crate::compiler::bytecode::ChunkStorage::Freed(_) => return Value::EMPTY,
            _ => usize::from(entry.length()),
        }
    };
    let bound_count = usize::from(argc).saturating_sub(1);
    if bound_count <= 1 {
        let Some(template) = vm.intrinsics.bound_template else {
            return Value::EMPTY;
        };
        let Some(bound_chunk) = vm
            .heap
            .cells
            .get(template.raw() as usize + 1)
            .and_then(|cell| core::num::NonZeroU32::new((cell[0] >> 32) as u32))
            .map(ChunkId::new)
        else {
            return Value::EMPTY;
        };
        let payload = closure_payload(target_id.raw(), Some(bound_chunk));
        let mut flags = crate::heap::FLAG_EXTENSIBLE
            | FLAG_CALLABLE
            | FLAG_BOUND
            | crate::heap::FLAG_INLINE_UPVALS;
        if bound_count == 1 {
            flags |= FLAG_BOUND_ARGS;
        }
        let length = target_len.saturating_sub(bound_count) as u32;
        let arg0 = if bound_count == 1 {
            first_bound
        } else {
            Value::UNDEFINED
        };
        #[cfg(not(feature = "gc_zeal"))]
        let object = vm.heap.alloc_inline_bound_fast(
            target_header.proto,
            payload,
            flags,
            length,
            this_arg,
            arg0,
        );
        #[cfg(feature = "gc_zeal")]
        let object = {
            let base = vm.enter_roots();
            vm.root_temp(target);
            vm.root_temp(this_arg);
            vm.root_temp(arg0);
            if let Some(proto) = target_header.proto {
                vm.root_temp(Value::from_object(proto));
            }
            let mut header = ObjHeader::new(ObjectKind::Closure);
            header.proto = target_header.proto;
            header.payload = payload;
            header.flags = flags;
            header.aux_u32 = length;
            let id = vm.heap.alloc_object(SlabClass::Class1, header);
            if let Some([_, g1, g2]) = vm
                .heap
                .cells
                .get_mut(id.raw() as usize..id.raw() as usize + 3)
            {
                g1[1] &= !(0xFFu64 << 24);
                *g2 = [this_arg.to_bits(), arg0.to_bits()];
            }
            vm.exit_roots(base);
            id
        };
        return Value::from_object(object);
    }
    let Some((chunk, helper, undef, null)) = bound_template_parts(vm) else {
        return Value::EMPTY;
    };
    let mut header = ObjHeader::new(ObjectKind::Closure);
    header.proto = target_header.proto;
    header.flags |= FLAG_CALLABLE | FLAG_BOUND;
    if bound_count > 0 {
        header.flags |= FLAG_BOUND_ARGS;
    }
    header.aux_u32 = target_len.saturating_sub(bound_count) as u32;
    let object = vm.rooted_alloc_object(SlabClass::Class0, header);
    let (home, this_cell) = bound_this_cell(vm, this_arg, undef, null);
    match bound_count {
        0 => set_bound_data(
            vm,
            object,
            chunk,
            (Some(target_id), home),
            &[helper, this_cell, undef],
        ),
        1 => {
            let arg0 = closed_cell(vm, first_bound);
            set_bound_data(
                vm,
                object,
                chunk,
                (Some(target_id), home),
                &[helper, this_cell, undef, arg0],
            );
        }
        _ => bind_plain_many(
            vm,
            object,
            chunk,
            (target_id, home),
            (helper, this_cell, undef, first_bound),
            (window + 4, bound_count - 1),
        ),
    }
    Value::from_object(object)
}

#[cold]
#[inline(never)]
fn bind_plain_many(
    vm: &mut Vm,
    object: ObjectId,
    chunk: ChunkId,
    (target_id, home): (ObjectId, Option<ObjectId>),
    (helper, this_cell, parent_cell, first_bound): (UpvalId, UpvalId, UpvalId, Value),
    (start, count): (usize, usize),
) {
    let mut upvalues = SmallVec::<[UpvalId; 5]>::new();
    upvalues.push(helper);
    upvalues.push(this_cell);
    upvalues.push(parent_cell);
    upvalues.push(closed_cell(vm, first_bound));
    let end = start + count;
    for slot in start..end {
        let value = vm.regs.get(slot).copied().unwrap_or_default();
        upvalues.push(closed_cell(vm, value));
    }
    set_bound_data(vm, object, chunk, (Some(target_id), home), &upvalues);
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
    let convert = crate::builtins::number_ops::to_integer_or_infinity;
    if let Some(value) = own_function_value(vm, target, atom) {
        return Ok(value.as_f64().map_or(0.0, convert));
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
    Ok(value.as_f64().map_or(0.0, convert))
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
    untouched
        && closure_chunk_of(vm, id)
            .and_then(|c| vm.chunk_flags(c))
            .is_some_and(|f| f.0 & BOUND_CHUNK_FLAG == 0)
}

/// Joins `"bound "` and `name` as a rope, rejecting results past `MAX_STRING_UNITS`.
fn try_bound_name(vm: &mut Vm, name: StringId) -> R<Value> {
    vm.root_temp(Value::from_string(name));
    let prefix = vm.atoms.intern("bound ");
    let prefix = crate::vm::atom_key_value(vm, prefix).as_string();
    let joined = vm
        .heap
        .strings
        .try_rope(prefix.unwrap_or(StringId::EMPTY), name)?;
    Ok(Value::from_string(joined))
}

/// Returns `name` with the prefix of bound functions. Both parts are strings that already
/// exist, and joining them copies neither.
pub(crate) fn bound_name(vm: &mut Vm, name: StringId) -> Value {
    try_bound_name(vm, name).unwrap_or_else(|_| Value::from_string(name))
}

/// Binds a native function of ours to `bound_this`. The result has no name and is no constructor.
#[cfg(feature = "intl")]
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
        super::meta::set_flags(vm, bound, FLAG_NON_CONSTRUCTIBLE);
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
    let name = try_bound_name(vm, name)?;
    vm.root_temp(name);
    let length = Value::from_number(if remaining > 0.0 { remaining } else { 0.0 });
    Ok([length, name])
}

fn function_to_string(
    vm: &mut Vm,
    host: &mut dyn HostHooks<Vm>,
    this: Value,
    _args: &[Value],
) -> R<Value> {
    let Some(id) = this.as_object().filter(|_| is_callable(vm, this)) else {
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
    if header.kind == ObjectKind::Closure
        && let Some(chunk) = crate::vm::upvalue::closure_chunk(header)
        && let Some(text) = vm.chunks.source_text(&vm.lazy_store, chunk)
    {
        if vm.chunks.is_anonymous_source(chunk) {
            for prefix in [
                "async function* ",
                "async function ",
                "function* ",
                "function ",
            ] {
                if let Some(rest) = text.strip_prefix(prefix) {
                    let formatted = format!("{prefix}anonymous{rest}");
                    return Ok(sval(vm, &formatted));
                }
            }
        }
        let id = if text.is_ascii() {
            vm.heap.strings.intern_latin1(text.as_bytes())
        } else {
            vm.heap.strings.intern_str(text)
        };
        return Ok(Value::from_string(id));
    }
    let name = match header.kind {
        ObjectKind::Closure => crate::vm::upvalue::closure_chunk(header)
            .and_then(|chunk| vm.atoms.resolve(vm.chunk_name(chunk)))
            .unwrap_or(""),
        ObjectKind::NativeFn => vm
            .natives
            .get(header.aux_u32 as usize)
            .and_then(|native| vm.atoms.resolve(native.name))
            .unwrap_or(""),
        _ => "",
    };
    Ok(sval(vm, &format!("function {name}() {{ [native code] }}")))
}

#[optimize(size)]
fn define_meta(vm: &mut Vm, id: ObjectId, name: &str, length: u32, flags: PropertyFlags) {
    let name_value = sval(vm, name);
    vm.root_temp(name_value);
    let _ = define_data(vm, id, Atom::LENGTH, Value::from_i32(length as i32), flags);
    let _ = define_data(vm, id, Atom::NAME, name_value, flags);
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
#[inline(never)]
#[optimize(size)]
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
            magic: 0,
            magic_fn: None,
        });
        let mut proto_header = vm.heap.header(function_proto);
        proto_header.kind = ObjectKind::NativeFn;
        proto_header.aux_u32 = noop_index;
        vm.heap.set_header(function_proto, &proto_header);
        let proto_value = Value::from_object(function_proto);
        super::meta::set_flags(vm, proto_value, FLAG_CALLABLE | FLAG_NON_CONSTRUCTIBLE);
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
        let _ = define_data(
            vm,
            function_id,
            Atom::PROTOTYPE,
            proto_value,
            PropertyFlags::NONE,
        );
        let _ = crate::builtins::reflect::object_delete(vm, &mut host, function_value, Atom::NAME);
        define_meta(vm, function_id, "Function", 1, META_FLAGS);
        set_function_meta(vm, proto_value, "", 0);
        let _ = define_data(
            vm,
            function_proto,
            Atom::CONSTRUCTOR,
            function_value,
            METHOD_FLAGS,
        );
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
        let thrower = if let Some(value) = vm.hidden_global(thrower_key) {
            value
        } else {
            let value = vm.register_native(Atom::CALLEE, throw_restricted_property);
            super::meta::set_flags(vm, value, FLAG_NON_CONSTRUCTIBLE);
            if let Some(thrower_id) = value.as_object() {
                define_meta(vm, thrower_id, "", 0, PropertyFlags::NONE);
                let mut header = vm.heap.header(thrower_id);
                header.flags &= !crate::heap::FLAG_EXTENSIBLE;
                header.flags |= crate::heap::FLAG_SEALED | crate::heap::FLAG_FROZEN;
                vm.heap.set_header(thrower_id, &header);
            }
            vm.declare_hidden(thrower_key, value);
            value
        };
        intrinsics.throw_type_error = thrower.as_object();
        vm.intrinsics.throw_type_error = intrinsics.throw_type_error;
        for restricted in ["caller", "arguments"] {
            let atom = vm.atoms.intern(restricted);
            let _ = define_accessor(vm, function_proto, atom, thrower, thrower, false, true);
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

#[cfg(test)]
mod dynamic_source_budget_tests {
    use super::*;
    use crate::error::ErrorKind;

    #[test]
    fn bounded_source_builder_caps_coerced_objects_and_surrogates() {
        let mut realm = crate::Realm::new().expect("realm");
        let host = &mut crate::DefaultHost;
        let obj = realm
            .vm
            .eval_source("({ toString() { return 'abcdef'; } })", host)
            .expect("coercible object");
        let mut tiny = BoundedSourceBuilder::with_hint(4, 4).expect("builder");
        let err = tiny
            .push_arg(&mut realm.vm, host, obj)
            .expect_err("coerced string past cap must fail");
        assert_eq!(err.kind, ErrorKind::RangeError);

        // Lone surrogates expand to 6-byte `\uXXXX` escapes and must count toward the cap.
        let lone = realm
            .vm
            .eval_source(r#""\uD800\uD801""#, host)
            .expect("lone surrogates");
        let mut esc_tiny = BoundedSourceBuilder::with_hint(11, 4).expect("builder");
        let err = esc_tiny
            .push_arg(&mut realm.vm, host, lone)
            .expect_err("escaped surrogate expansion past cap must fail");
        assert_eq!(err.kind, ErrorKind::RangeError);

        // Negative control: exact-fit coerced object and escaped lone surrogates succeed.
        let mut exact = BoundedSourceBuilder::with_hint(12, 4).expect("builder");
        exact
            .push_arg(&mut realm.vm, host, lone)
            .expect("exact escaped length");
        assert_eq!(exact.into_string().expect("utf8"), r"\ud800\ud801");
    }

    #[test]
    fn bound_functions_flatten_chains_cap_args_and_enforce_string_limit() {
        let mut realm = crate::Realm::new().expect("realm");
        let host = &mut crate::DefaultHost;
        let result = realm
            .vm
            .eval_source(
                r#"(function () {
                  function f(a, b, c, d) { return [this.tag, a, b, c, d].join(':'); }
                  var b1 = f.bind({ tag: 't1' }, 1);
                  var b2 = b1.bind({ tag: 't2' }, 2);
                  var b3 = b2.bind({ tag: 't3' }, 3);
                  return [b3(4), b3.name, b3.length].join('|');
                })()"#,
                host,
            )
            .expect("chained bind");
        let id = result.as_string().expect("string");
        assert_eq!(
            realm.vm.heap.strings.to_rust_string_lossy(id),
            "t1:1:2:3:4|bound bound bound f|1"
        );

        // Flat invariant: chained bound closure points straight to original target.
        let pair = realm
            .vm
            .eval_source(
                "var orig = function () {}; var b = orig.bind(null, 1).bind(null, 2); [orig, b]",
                host,
            )
            .expect("flat pair");
        let arr_id = pair.as_object().expect("array");
        let orig = array_get(&realm.vm, arr_id, 0);
        let bound = array_get(&realm.vm, arr_id, 1);
        assert_eq!(bound_target(&realm.vm, bound), Some(orig));

        // Bound argument ceiling rejects unbounded chained argument accumulation.
        let overflow = realm
            .vm
            .eval_source(
                r#"(function () {
                  function g() {}
                  var chunk = new Array(1024).fill(0);
                  var f = g;
                  for (var i = 0; i < 65; i++) {
                    f = Function.prototype.bind.apply(f, [null].concat(chunk));
                  }
                  return "unexpected";
                })()"#,
                host,
            )
            .expect_err("bound args cap should reject");
        assert_eq!(overflow.kind, ErrorKind::RangeError);

        // `try_bound_name` rejects names past the arena string limit.
        realm.vm.heap.strings.set_max_string_units(64);
        let mut big = realm.vm.heap.strings.intern_str("x");
        for _ in 0..6 {
            big = realm.vm.heap.strings.try_rope(big, big).expect("rope");
        }
        let err = try_bound_name(&mut realm.vm, big).expect_err("oversized bound name");
        assert_eq!(err.kind, ErrorKind::RangeError);
    }
}
