// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Creates generators. Recursive ones create an object for every few values, so finding the
//! prototype by name or reading the code of the function each time would show.

use alloc::vec::Vec;

use super::gen_impl::*;
use super::*;
use crate::builtins::function::FLAG_BOUND;
use crate::builtins::object::own_entry;
use crate::compiler::bytecode::ChunkFlags;
use crate::heap::FLAG_CTOR;
use crate::heap::data::{GEN_FLAG_ASYNC, GEN_FLAG_INLINE_THIS};

#[inline(always)]
pub(super) fn plain_proto_for(
    vm: &mut Vm,
    closure: ObjectId,
    shared: ObjectId,
) -> Option<ObjectId> {
    let proto = crate::vm::instance_of::constructor_prototype(vm, closure)??;
    (vm.heap.proto_of(proto) == Some(shared)).then_some(proto)
}

pub(super) fn plain_proto(vm: &mut Vm, closure: ObjectId) -> Option<ObjectId> {
    plain_proto_for(vm, closure, vm.intrinsics.generator.proto?)
}

fn start_storage(this: Value, args: &[Value]) -> (u8, u32, Vec<Value>) {
    if args.is_empty() && (this.is_undefined() || this.is_object()) {
        let raw = this.as_object().map_or(0, ObjectId::raw);
        return (GEN_FLAG_INLINE_THIS, raw, Vec::new());
    }
    let mut saved = Vec::with_capacity(1 + args.len());
    saved.push(this);
    saved.extend_from_slice(args);
    (0, 0, saved)
}

/// Creates the generator of a function whose parameters need no code of their own. `None` is
/// for all others, and for functions whose `prototype` is not the one they started with.
pub(super) fn create_plain(
    vm: &mut Vm,
    closure: ObjectId,
    this: Value,
    args: &[Value],
    argc: u16,
) -> Option<Value> {
    let chunk = crate::vm::upvalue::closure_chunk_of_id(vm, closure)?;
    if iter_gen::prologue_of(vm, chunk)?.end != 0 {
        return None;
    }
    let is_async = chunk_is_async(vm, chunk);
    let shared = if is_async {
        vm.intrinsics.async_generator.proto?
    } else {
        vm.intrinsics.generator.proto?
    };
    let proto = plain_proto_for(vm, closure, shared)?;
    Some(alloc_start(
        vm,
        closure,
        Some(proto),
        this,
        args,
        argc,
        is_async,
    ))
}

/// Allocates an unstarted sync or async generator using `start_storage`, so first-call and
/// custom-prototype fallbacks avoid a `saved` buffer just like `try_call_generator`.
pub(super) fn alloc_start(
    vm: &mut Vm,
    closure: ObjectId,
    proto: Option<ObjectId>,
    this: Value,
    args: &[Value],
    argc: u16,
    is_async: bool,
) -> Value {
    let (mut flags, pc, saved) = start_storage(this, args);
    flags |= if is_async { GEN_FLAG_ASYNC } else { 0 };
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.proto = proto.or(vm.intrinsics.object_proto);
    let base = vm.enter_roots();
    vm.root_temp(Value::from_object(closure));
    vm.root_temp(this);
    for &value in args {
        vm.root_temp(value);
    }
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    let value = Value::from_object(id);
    vm.root_temp(value);
    let payload = vm.heap.generators.alloc_raw(GeneratorData {
        flags,
        argc,
        pc,
        closure: Some(closure),
        saved,
        ..GeneratorData::default()
    });
    vm.heap.set_payload(id, u64::from(payload));
    vm.exit_roots(base);
    value
}

/// Creates a plain sync or async generator directly from the caller's register window, skipping
/// `call_other`, the second `CallCache` miss, `push_js_frame`, and `SmallVec` arg copies.
fn finish_call_generator(
    vm: &mut Vm,
    callee: ObjectId,
    slot: usize,
    argc: u8,
    flags: ChunkFlags,
) -> bool {
    let is_async = flags.has(ChunkFlags::ASYNC);
    let end = slot + 2 + usize::from(argc);
    if end > vm.regs.len() {
        return false;
    }
    let mut this = vm.regs[slot + 1];
    if !flags.has(ChunkFlags::STRICT | ChunkFlags::ARROW) && !this.is_object() {
        if !this.is_nullish() {
            return false;
        }
        let Some(global) = vm.global_object else {
            return false;
        };
        this = Value::from_object(global);
    }
    let shared = if is_async {
        vm.intrinsics.async_generator.proto
    } else {
        vm.intrinsics.generator.proto
    };
    let Some(shared) = shared else {
        return false;
    };
    let Some(proto) = plain_proto_for(vm, callee, shared) else {
        return false;
    };
    let mut header = ObjHeader::new(ObjectKind::Generator);
    header.proto = Some(proto);
    let id = vm.rooted_alloc_object(SlabClass::Class0, header);
    let (mut gen_flags, pc, saved) = start_storage(this, &vm.regs[slot + 2..end]);
    if is_async {
        gen_flags |= GEN_FLAG_ASYNC;
    }
    let gen_raw = vm.heap.generators.alloc_raw(GeneratorData {
        flags: gen_flags,
        argc: u16::from(argc),
        pc,
        closure: Some(callee),
        saved,
        ..GeneratorData::default()
    });
    vm.heap.set_payload(id, u64::from(gen_raw));
    vm.regs[slot] = Value::from_object(id);
    true
}

/// Pushes a plain sync generator directly when the next instruction is `YieldStar` on its
/// return slot, skipping generator allocation and outer `store` unless the callee suspends.
#[allow(clippy::too_many_arguments)]
fn try_push_yield_star(
    vm: &mut Vm,
    callee: ObjectId,
    index: u32,
    chunk: ChunkId,
    marks: u16,
    flags: ChunkFlags,
    site: crate::vm::call::CallSite,
) -> bool {
    let Some(caller) = vm.frames.last().copied() else {
        return false;
    };
    if !resume::runs_in_loop(caller) || caller.is_wide() {
        return false;
    }
    let limit = caller
        .call_depth(vm.heap.call_limit())
        .min(crate::vm::frame::MAX_CALL_DEPTH);
    if vm.frames.len() >= limit {
        return false;
    }
    let yield_reg = {
        let Some(caller_body) = vm
            .chunks
            .get(caller.chunk())
            .and_then(|entry| entry.as_resident())
        else {
            return false;
        };
        let next_pc = site.resume_pc as usize;
        let Some(&[header, ext_payload]) = caller_body.code.get(next_pc..next_pc + 2) else {
            return false;
        };
        if crate::compiler::bytecode::decode_op(header) != crate::compiler::bytecode::Opcode::Ext
            || crate::compiler::bytecode::decode_a(header)
                != crate::compiler::bytecode::ExtOp::YieldStar as u8
            || (ext_payload as u8) != site.a
        {
            return false;
        }
        crate::compiler::bytecode::decode_bx(header)
    };
    if yield_reg & !0x01FF != 0 {
        return false;
    }
    let base = site.window() + 1;
    if base + 1 + usize::from(site.argc) > vm.regs.len() {
        return false;
    }
    if !builtin::generator_is_intact(vm) || vm.intrinsics.generator.next.is_none() {
        return false;
    }
    let Some(gen_proto) = vm.intrinsics.generator.proto else {
        return false;
    };
    let Some(proto) = plain_proto_for(vm, callee, gen_proto) else {
        return false;
    };
    if proto != gen_proto {
        let ph = vm.heap.header(proto);
        if ph.kind != ObjectKind::Ordinary || ph.shape != ShapeId::EMPTY {
            return false;
        }
    }
    let mut this = vm.regs[base];
    if !flags.has(ChunkFlags::STRICT | ChunkFlags::ARROW) && !this.is_object() {
        if !this.is_nullish() {
            return false;
        }
        let Some(global) = vm.global_object else {
            return false;
        };
        this = Value::from_object(global);
    }
    if vm.parked_gen.is_some() {
        resume::spill_parked(vm);
    }
    let collects = caller.flags() & crate::vm::frame::FRAME_COLLECTS;
    let ret_dst = yield_reg | crate::vm::frame::DELEGATE_UNSTORED;
    crate::vm::call::push_yield_star_inline(
        vm,
        callee,
        index,
        chunk,
        marks,
        base,
        site.argc,
        site.resume_pc + 2,
        ret_dst,
        collects,
        this,
    )
}

/// Starts a plain generator or async function directly from the caller's register window.
/// Everything unusual returns `None` so the general call path handles it unchanged.
#[inline(never)]
pub(crate) fn try_call_special(
    vm: &mut Vm,
    callee: ObjectId,
    site: crate::vm::call::CallSite,
) -> Option<crate::vm::indexed_ops::Ran> {
    let &[payload, word] = vm.heap.cells.get(callee.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::Closure as u64
        || (word as u16) & (FLAG_CTOR | FLAG_BOUND) != 0
    {
        return None;
    }
    let chunk = core::num::NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new)?;
    let body = vm.chunks.get(chunk).and_then(|entry| entry.as_resident())?;
    let flags = body.flags;
    if !flags.has(ChunkFlags::GENERATOR | ChunkFlags::ASYNC) {
        return None;
    }
    if body.lazy_id().is_some() {
        return None;
    }
    if flags.has(ChunkFlags::GENERATOR) {
        if body.body_start() != 0 {
            return None;
        }
        if !flags.has(
            ChunkFlags::ASYNC
                | ChunkFlags::BOUND
                | ChunkFlags::NEEDS_ARGUMENTS
                | ChunkFlags::HAS_DYNAMIC_ENV,
        ) && body.handlers().is_empty()
            && try_push_yield_star(vm, callee, payload as u32, chunk, word as u16, flags, site)
        {
            return Some(crate::vm::indexed_ops::Ran::Caught);
        }
        let done = finish_call_generator(vm, callee, site.window(), site.argc, flags);
        return done.then_some(crate::vm::indexed_ops::Ran::Done);
    }
    if !flags.has(ChunkFlags::ASYNC) || flags.has(ChunkFlags::BOUND) || vm.parked_gen.is_some() {
        return None;
    }
    let caller = vm.frames.last().copied()?;
    if caller.is_wide() || vm.frames.len() >= caller.call_depth(crate::vm::frame::MAX_CALL_DEPTH) {
        return None;
    }
    let base = site.window() + 1;
    if base + 1 + usize::from(site.argc) > vm.regs.len() {
        return None;
    }
    let mut this = vm.regs[base];
    if !flags.has(ChunkFlags::STRICT | ChunkFlags::ARROW) && !this.is_object() {
        if !this.is_nullish() {
            return None;
        }
        this = Value::from_object(vm.global_object?);
    }
    let started = crate::vm::call::push_async_inline(
        vm,
        callee,
        payload as u32,
        chunk,
        word as u16,
        site,
        this,
    );
    started.then_some(crate::vm::indexed_ops::Ran::Caught)
}

/// Copies the registers of a generator to its frame. In a `yield*` it does not touch them, so the
/// saved ones stay valid. One left out here would keep an old value alive until the next `store`.
pub(super) fn restore(registers: &mut [Value], saved: &[Value]) {
    let count = saved.len().min(registers.len());
    registers[..count].copy_from_slice(&saved[..count]);
    registers[count..].fill(Value::UNDEFINED);
}

/// Restores a generator's saved or inline-receiver registers into its frame, clearing
/// `GEN_FLAG_INLINE_THIS` and any undersized startup `saved` buffer so yields size it once.
#[inline(always)]
pub(super) fn take_start_or_saved(
    data: &mut GeneratorData,
    registers: &mut [Value],
    started: bool,
) {
    if let Some(this) = data.inline_this() {
        if let Some((first, rest)) = registers.split_first_mut() {
            *first = this;
            rest.fill(Value::UNDEFINED);
        }
        data.flags &= !GEN_FLAG_INLINE_THIS;
        data.pc = 0;
    } else {
        super::resume::move_back(&mut data.saved, registers);
        if !started && data.saved.len() < registers.len() {
            data.saved.clear();
        }
    }
    data.state = GeneratorState::Executing;
}

/// Remembers the original methods that generators have or inherit, for the steps and loops
/// that would call them.
pub(crate) fn remember_generators(
    vm: &mut Vm,
    proto: Value,
    async_proto: Value,
    iterator_proto: Value,
) {
    if let Some(proto) = proto.as_object() {
        vm.intrinsics.generator = iterator_ids(vm, proto);
        vm.intrinsics.generator_return =
            own_entry(vm, proto, Atom::RETURN).and_then(|entry| entry.value.as_object());
    }
    if let Some(async_proto) = async_proto.as_object() {
        vm.intrinsics.async_generator = iterator_ids(vm, async_proto);
        vm.intrinsics.async_iterator_self = vm.heap.proto_of(async_proto).and_then(|id| {
            own_entry(vm, id, Atom::from_symbol(SYMBOL_ASYNC_ITERATOR))
                .and_then(|entry| entry.value.as_object())
        });
    }
    let method = iterator_proto
        .as_object()
        .and_then(|id| own_entry(vm, id, iterator_atom()));
    vm.intrinsics.iterator_self = method.and_then(|entry| entry.value.as_object());
}
