// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The steps that every call has in common: finding the code, making room for the registers
//! and pushing the frame. Each keeps the number of memory accesses per call low.

use core::num::NonZeroU32;

use crate::builtins::function::{BOUND_CELLS, FLAG_BOUND};
use crate::compiler::bytecode::{ChunkArena, ChunkBody, ChunkFlags, ChunkStorage, Entry};
use crate::heap::{FLAG_CTOR, Heap, ObjectKind};
use crate::value::{ChunkId, ObjectId, Value};

use super::super::Vm;
use super::super::dispatch_cold::Resume;
use super::super::frame::{CallFrame, FRAME_IS_CONSTRUCT, FRAME_IS_GENERATOR, FRAME_IS_STRICT};
use super::cache::CallCache;
use super::enter::resolve_bound_callee;
use super::leave::PackedResume;

/// Registers added at once when the stack of registers is full. All but one of many calls then
/// have to compare two numbers and nothing else.
const ROOM: usize = 1024;

pub(super) const CALL_WAYS: u64 = Entry::CALLS | Entry::ASYNC_SYNC;

/// A function that can run, in the way its frame remembers it.
#[derive(Clone, Copy)]
pub(crate) struct Target {
    pub(crate) chunk: ChunkId,
    pub(crate) closure: ObjectId,
    pub(crate) entry: Entry,
    pub(super) body: usize,
    pub(super) code: usize,
    pub(super) upvals: usize,
    pub(super) upvals_len: u32,
}

/// Where a frame starts and what its caller wants from it.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub(crate) base: usize,
    pub(crate) argc: usize,
    pub(crate) pc: u32,
    pub(crate) ret_dst: u16,
    pub(crate) flags: u16,
    pub(crate) cold_idx: u16,
}

impl Place {
    #[inline(always)]
    pub(crate) const fn new(base: usize, argc: usize) -> Self {
        Self {
            base,
            argc,
            pc: 0,
            ret_dst: 0,
            flags: 0,
            cold_idx: u16::MAX,
        }
    }
}

/// A closure names its code next to the index of its data. Calls of functions that capture
/// nothing can then leave the data alone, which is one more dependent read.
pub(crate) fn closure_payload(index: u32, chunk: Option<ChunkId>) -> u64 {
    let chunk = chunk.map_or(0, |chunk| chunk.0.get());
    u64::from(index) | (u64::from(chunk) << 32)
}

/// Returns the index of the data, the code and the header flags of a closure.
/// Reads the cell pair once and decodes the index, chunk id, and marks.
#[inline(always)]
pub(crate) fn closure_parts(vm: &Vm, callee: ObjectId) -> Option<(u32, ChunkId, u16)> {
    let &[payload, word] = vm.heap.cells.get(callee.raw() as usize + 1)?;
    if (word >> 16) & 0xFF != ObjectKind::Closure as u64 {
        return None;
    }
    let index = payload as u32;
    let chunk = NonZeroU32::new((payload >> 32) as u32).map(ChunkId::new)?;
    Some((index, chunk, word as u16))
}

/// Enters a bound plain closure with 1 or 2 bound arguments without leaving `run_u32`.
/// Called directly on `FLAG_BOUND_ARGS`, loading `ClosureData` and its upvalue slice once.
#[inline(never)]
pub(super) fn push_bound_args(
    vm: &mut Vm,
    index: u32,
    caller_base: usize,
    a: u8,
    argc: u8,
    resume_pc: u32,
) -> PackedResume {
    let Some(data) = vm.heap.closures.get_raw(index).copied() else {
        return PackedResume::NONE;
    };
    let Some(target_id) = data.env else {
        return PackedResume::NONE;
    };
    let Some(own) = data
        .upvalues
        .small_len()
        .and_then(|len| len.checked_sub(BOUND_CELLS))
    else {
        return PackedResume::NONE;
    };
    if own == 0 || own > 2 {
        return PackedResume::NONE;
    }
    let upvalues = vm.heap.upval_lists.slice_small(data.upvalues);
    let (this_raw, c0_raw, c1_raw) = match (own, upvalues) {
        (1, [_, this_cell, _, c0]) => (this_cell.raw(), c0.raw(), None),
        (2, [_, this_cell, _, c0, c1]) => (this_cell.raw(), c0.raw(), Some(c1.raw())),
        _ => return PackedResume::NONE,
    };
    let this = match data.home {
        Some(object) => Value::from_object(object),
        None => {
            let Some(upval) = vm.heap.upvalues.get_raw(this_raw) else {
                return PackedResume::NONE;
            };
            upval.value()
        }
    };
    let Some(b0) = vm.heap.upvalues.get_raw(c0_raw).map(|u| u.value()) else {
        return PackedResume::NONE;
    };
    let b1 = match c1_raw {
        Some(c1_raw) => {
            let Some(b1) = vm.heap.upvalues.get_raw(c1_raw).map(|u| u.value()) else {
                return PackedResume::NONE;
            };
            b1
        }
        None => Value::UNDEFINED,
    };
    let Some((target, this)) = resolve_bound_callee(vm, target_id, this) else {
        return PackedResume::NONE;
    };
    let base = caller_base + usize::from(a) + 1;
    let argc = usize::from(argc);
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(resume_pc);
    }
    let place = Place {
        ret_dst: u16::from(a),
        ..Place::new(base, own + argc)
    };
    let frame = push(vm, &target, place);
    if let Some(dst) = vm.regs.get_mut(base..base + 1 + own + argc) {
        dst[0] = this;
        match argc {
            0 => {}
            1 => dst[1 + own] = dst[1],
            2 => {
                let a0 = dst[1];
                let a1 = dst[2];
                dst[1 + own] = a0;
                dst[1 + own + 1] = a1;
            }
            _ => dst.copy_within(1..1 + argc, 1 + own),
        }
        dst[1] = b0;
        if own == 2 {
            dst[2] = b1;
        }
    }
    PackedResume::some(Resume::at_code(vm, &frame, target.code))
}

// Load a swapped or lazy chunk on a fast-path miss unless a construct query hits a
// lazy non-constructor, which will throw TypeError on the slow path without compiling.
#[cold]
#[inline(never)]
fn load_for_entry(vm: &mut Vm, chunk: ChunkId, flags: u64) {
    const CONSTRUCT_WAYS: u64 =
        Entry::CONSTRUCTS | Entry::CONSTRUCTS_CLASS | Entry::CONSTRUCTS_DERIVED;
    const NON_CTOR: u16 =
        ChunkFlags::ARROW | ChunkFlags::ASYNC | ChunkFlags::GENERATOR | ChunkFlags::METHOD;
    let Some(storage) = vm.chunks.get(chunk).map(|entry| &entry.storage) else {
        return;
    };
    match storage {
        ChunkStorage::Swapped(_) => {
            let _ = vm.load_chunk(chunk);
        }
        ChunkStorage::Lazy(_) => {
            if flags & CONSTRUCT_WAYS != 0
                && vm.chunk_flags(chunk).is_some_and(|f| f.0 & NON_CTOR != 0)
            {
                return;
            }
            let _ = vm.load_chunk(chunk);
        }
        ChunkStorage::Resident(_) | ChunkStorage::Freed(_) => {}
    }
}

#[inline(always)]
fn closure_upval_list(
    heap: &crate::heap::Heap,
    index: u32,
    marks: u16,
) -> Option<crate::heap::UpvalListId> {
    if marks & crate::heap::FLAG_INLINE_UPVALS != 0 {
        crate::heap::UpvalListId::from_raw(index)
    } else {
        Some(heap.closures.get_raw(index)?.upvalues)
    }
}

/// Looks up what a frame needs. `flags` are those of `Entry`, one of which the code must have,
/// and `index` is where the closure has its data.
#[inline(always)]
pub(super) fn find(
    vm: &mut Vm,
    closure: ObjectId,
    index: u32,
    chunk: ChunkId,
    marks: u16,
    flags: u64,
) -> Option<Target> {
    let parts = |(entry, body): (Entry, &ChunkBody)| {
        let code = body.code.as_ptr().expose_provenance();
        (entry, code, core::ptr::from_ref(body).expose_provenance())
    };
    let found = vm.chunks.get_mut(chunk)?.enter(flags).map(parts);
    let (entry, code, body) = match found {
        Some(found) => found,
        None => {
            load_for_entry(vm, chunk, flags);
            parts(vm.chunks.get_mut(chunk)?.enter(flags)?)
        }
    };
    let (mut upvals, mut upvals_len) = (0, 0);
    if entry.has(Entry::CAPTURES) {
        let list = closure_upval_list(&vm.heap, index, marks)?;
        let captured = vm.heap.upval_lists.slice(list);
        upvals = captured
            .as_ptr()
            .cast::<crate::value::UpvalId>()
            .expose_provenance();
        upvals_len = captured.len() as u32;
    }
    Some(Target {
        chunk,
        closure,
        entry,
        body,
        code,
        upvals,
        upvals_len,
    })
}

#[inline(always)]
pub(super) fn target_cached_parts(
    chunks: &mut ChunkArena,
    cache: &mut CallCache,
    heap: &Heap,
    closure: ObjectId,
    index: u32,
    chunk: ChunkId,
    marks: u16,
) -> Option<Target> {
    let cached = super::cache::lookup(chunks, cache, chunk)?;
    let (mut upvals, mut upvals_len) = (0, 0);
    if cached.entry.has(Entry::CAPTURES) {
        let list = closure_upval_list(heap, index, marks)?;
        let captured = heap.upval_lists.slice(list);
        upvals = captured
            .as_ptr()
            .cast::<crate::value::UpvalId>()
            .expose_provenance();
        upvals_len = captured.len() as u32;
    }
    Some(Target {
        chunk,
        closure,
        entry: cached.entry,
        body: cached.body(),
        code: cached.code(),
        upvals,
        upvals_len,
    })
}

#[inline(always)]
pub(super) fn target_cached(
    vm: &mut Vm,
    closure: ObjectId,
    index: u32,
    chunk: ChunkId,
    marks: u16,
) -> Option<Target> {
    target_cached_parts(
        &mut vm.chunks,
        &mut vm.call_cache,
        &vm.heap,
        closure,
        index,
        chunk,
        marks,
    )
}

/// Finds a function whose call needs a frame and nothing else. Classes, generators, async
/// functions, bound functions and everything that is not a closure do more, or throw.
#[inline(always)]
pub(crate) fn find_plain(vm: &mut Vm, callee: ObjectId) -> Option<Target> {
    let (index, chunk, marks) = closure_parts(vm, callee)?;
    if marks & (FLAG_CTOR | FLAG_BOUND) != 0 {
        return None;
    }
    if let Some(target) = target_cached(vm, callee, index, chunk, marks) {
        return (!target.entry.has(Entry::ASYNC_SYNC)).then_some(target);
    }
    find(vm, callee, index, chunk, marks, Entry::CALLS)
}

/// Pushes an async closure frame on the caller window without a nested run loop.
/// Clears registers past the passed arguments so the first await saves no stale values.
pub(crate) fn push_async_inline(
    vm: &mut Vm,
    callee: ObjectId,
    index: u32,
    chunk: ChunkId,
    marks: u16,
    site: super::CallSite,
    this: Value,
) -> bool {
    let Some(target) = find(vm, callee, index, chunk, marks, Entry::RUNS) else {
        return false;
    };
    if let Some(caller) = vm.frames.last_mut() {
        caller.set_pc(site.resume_pc);
    }
    let base = site.window() + 1;
    let place = Place {
        ret_dst: u16::from(site.a),
        flags: crate::vm::frame::FRAME_IS_ASYNC,
        ..Place::new(base, usize::from(site.argc))
    };
    let frame = push(vm, &target, place);
    vm.regs[base] = this;
    let first_free = base + 1 + usize::from(site.argc);
    let reg_end = frame.reg_end() as usize;
    if first_free < reg_end {
        clear(vm, first_free, reg_end);
    }
    true
}

/// Pushes the frame of `target`. The arguments may already be in their registers, or follow
/// before anything can allocate.
#[inline(always)]
pub(super) fn push(vm: &mut Vm, target: &Target, place: Place) -> CallFrame {
    let frame = prepare::<true>(vm, target, place);
    vm.frames.push(frame);
    frame
}

/// Makes room for the registers of `target`. With `STARTS` every parameter gets a value, where
/// arguments that were passed may be in place already. A suspended function has all its values.
#[inline(always)]
fn prepare<const STARTS: bool>(vm: &mut Vm, target: &Target, place: Place) -> CallFrame {
    let entry = target.entry;
    let first_free = place.base + 1 + place.argc;
    let first_local = place.base + 1 + entry.parameters();
    let end = first_free.max(place.base + entry.registers());
    make_room(vm, end);
    if STARTS && first_free < first_local {
        clear(vm, first_free, first_local);
    }
    #[cfg(test)]
    leave_garbage(vm, first_free.max(first_local), end);
    let strict = if entry.has(Entry::STRICT) {
        FRAME_IS_STRICT
    } else {
        0
    };
    CallFrame::new(
        target.chunk,
        target.closure,
        place.pc,
        place.base as u32,
        place.ret_dst,
        place.argc.min(usize::from(u16::MAX)) as u16,
        place.flags | strict,
        place.cold_idx,
        end as u32,
        target.upvals_len,
        target.upvals,
        target.body,
    )
}

#[inline(always)]
fn make_room(vm: &mut Vm, end: usize) {
    // Stress builds collect in every allocation, where the heap does not know the registers.
    // What such a collection freed must be gone before anything gets registers again.
    #[cfg(feature = "gc_zeal")]
    vm.drop_unused_registers();
    if end > vm.regs_limit {
        grow(vm, end);
    }
}

#[cold]
#[inline(never)]
fn grow(vm: &mut Vm, end: usize) {
    super::super::iter::spill_parked(vm);
    if end > vm.regs.len() {
        vm.regs.resize(end + ROOM, Value::UNDEFINED);
    }
    vm.regs_limit = vm.regs.len();
    #[cfg(any(test, debug_assertions))]
    super::super::raw_check::note_regs_change(vm);
}

/// A stub has parameters but no registers for them, so they can lie outside of the stack. Its
/// function clears them again when it starts over, before anything reads them.
#[inline(never)]
fn clear(vm: &mut Vm, from: usize, to: usize) {
    if let Some(missing) = vm.regs.get_mut(from..to) {
        missing.fill(Value::UNDEFINED);
    }
}

/// Only missing arguments are cleared, as the compilers write every other register before they
/// read it. A test that depends on more than that fails here, and not by chance on some page.
#[cfg(test)]
fn leave_garbage(vm: &mut Vm, from: usize, to: usize) {
    super::rounds::poison_unwritten(&vm.heap, &mut vm.regs, from, to);
}

/// Lets the top frame start over with `argc` new arguments when its parameter count is known.
/// That avoids indexing the chunk table on every round of an array loop.
#[inline(always)]
pub(super) fn rewind_known(vm: &mut Vm, argc: usize, params: usize) {
    let Some(frame) = vm.frames.last_mut() else {
        return;
    };
    frame.set_pc(0);
    let base = frame.reg_base() as usize;
    #[cfg(test)]
    let end = frame.reg_end() as usize;
    if argc < params {
        clear(vm, base + 1 + argc, base + 1 + params);
    }
    #[cfg(test)]
    leave_garbage(vm, base + 1 + argc.max(params), end);
}

/// Fills in the receiver and the arguments of the frame at `base`. Their number has to be known
/// here, because a copy of any length leaves the compiled Wasm code and outlasts short functions.
#[inline(always)]
pub(super) fn pass(vm: &mut Vm, base: usize, this: Value, args: &[Value]) {
    let registers = vm.regs.get_mut(base..).unwrap_or_default();
    if let Some((receiver, rest)) = registers.split_first_mut()
        && let Some(slots) = rest.get_mut(..args.len())
    {
        *receiver = this;
        slots.copy_from_slice(args);
    }
}

/// Pushes a frame for code that need not be the closure's own, as with the parameters of a
/// generator. Code that is not loaded gets a frame too, and running that reports the error.
pub(crate) fn push_frame(vm: &mut Vm, chunk: ChunkId, closure: ObjectId, place: Place) {
    let target = find_any(vm, chunk, closure);
    push(vm, &target, place);
}

/// Starts the running function over after its stub was replaced. The frame of the stub stays
/// until the new one is complete, as nothing else keeps the arguments alive.
pub(crate) fn restart_frame(vm: &mut Vm) {
    let Some(stub) = vm.frames.last().copied() else {
        return;
    };
    let target = find_any(vm, stub.chunk(), stub.closure());
    let place = Place {
        ret_dst: stub.ret_dst(),
        flags: stub.flags(),
        cold_idx: stub.cold_idx(),
        ..Place::new(stub.reg_base() as usize, usize::from(stub.argc()))
    };
    let frame = prepare::<true>(vm, &target, place);
    if let Some(running) = vm.frames.last_mut() {
        *running = frame;
    }
}

fn find_any(vm: &mut Vm, chunk: ChunkId, closure: ObjectId) -> Target {
    let (_, index, marks) = vm.heap.callee_words(closure);
    find(vm, closure, index, chunk, marks, Entry::RUNS).unwrap_or(Target {
        chunk,
        closure,
        entry: Entry::default(),
        body: 0,
        code: 0,
        upvals: 0,
        upvals_len: 0,
    })
}

/// Pushes the frame of a suspended function, whose registers the caller then has to fill. `None`
/// leaves everything as it was, for code that is not loaded or that suspends in another way.
#[inline(never)]
pub(crate) fn push_suspended(vm: &mut Vm, closure: ObjectId, place: Place) -> Option<CallFrame> {
    push_generator(vm, closure, place)
}

/// The same for the usual step of a generator. That does so little that another call, which has
/// to pass the frame through memory, would show.
#[inline(always)]
pub(crate) fn push_generator(vm: &mut Vm, closure: ObjectId, place: Place) -> Option<CallFrame> {
    let (index, chunk, marks) = closure_parts(vm, closure)?;
    let target = find(vm, closure, index, chunk, marks, Entry::RESUMES)?;
    let frame = prepare::<false>(vm, &target, place);
    vm.frames.push(frame);
    Some(frame)
}

#[inline(always)]
pub(crate) fn push_generator_end(
    vm: &mut Vm,
    closure: ObjectId,
    base: usize,
    pc: u32,
    argc: u16,
    flags: u16,
) -> Option<u32> {
    let (index, chunk, marks) = closure_parts(vm, closure)?;
    let target = find(vm, closure, index, chunk, marks, Entry::RESUMES)?;
    let place = Place {
        pc,
        flags,
        ..Place::new(base, usize::from(argc))
    };
    let frame = prepare::<false>(vm, &target, place);
    let end = frame.reg_end();
    vm.frames.push(frame);
    Some(end)
}

/// Pushes an async generator frame without `CallFrameCold`, using `Entry::RUNS` since
/// async generators do not set `Entry::RESUMES`.
#[inline(never)]
pub(crate) fn push_async_generator_end(
    vm: &mut Vm,
    closure: ObjectId,
    base: usize,
    pc: u32,
    argc: u16,
    flags: u16,
) -> Option<u32> {
    let (index, chunk, marks) = closure_parts(vm, closure)?;
    let target = find(vm, closure, index, chunk, marks, Entry::RUNS)?;
    let place = Place {
        pc,
        flags,
        cold_idx: 0,
        ..Place::new(base, usize::from(argc))
    };
    let frame = prepare::<false>(vm, &target, place);
    let end = frame.reg_end();
    vm.frames.push(frame);
    Some(end)
}

#[inline(always)]
pub(crate) fn pop_top_frame_fast(vm: &mut Vm) {
    let unusual = super::super::frame::FRAME_HAS_COLD | super::super::frame::FRAME_HAS_PARKED;
    let slow = vm.parked_gen.is_some()
        || vm
            .frames
            .last()
            .is_some_and(|frame| frame.flags() & unusual != 0 || frame.clears_on_return());
    if slow {
        if let Some(frame) = vm.frames.last().copied() {
            super::pop_frame_cleanup(vm, frame);
        }
        return;
    }
    vm.frames.pop();
}

impl Vm {
    /// The first register above the running function. Whatever is there is left over, and a
    /// call that cannot use the call window of its caller starts there.
    #[inline]
    pub(crate) fn register_top(&self) -> usize {
        self.frames
            .last()
            .map_or(0, |frame| frame.reg_end() as usize)
    }

    /// The registers of all running functions. Functions that have returned leave their values
    /// above them, and those need not be alive any more.
    #[cfg(test)]
    pub(crate) fn live_registers(&self) -> &[Value] {
        let ends = self.frames.iter().map(|frame| frame.reg_end() as usize);
        let end = ends.max().unwrap_or(0);
        self.regs.get(..end).unwrap_or(&self.regs)
    }

    /// Clears register gaps between frames and truncates unused slots above the top frame.
    /// Every collection must do this before freeing anything so later calls see no dead slots.
    pub fn drop_unused_registers(&mut self) {
        super::super::iter::spill_parked(self);
        let mut covered = 0;
        let regs_len = self.regs.len();
        for frame in &self.frames {
            let generator = usize::from(frame.has_flag(FRAME_IS_GENERATOR));
            let start = (frame.reg_base() as usize).saturating_sub(generator);
            let gap_end = start.min(regs_len);
            if covered < gap_end
                && let Some(gap) = self.regs.get_mut(covered..gap_end)
            {
                gap.fill(Value::UNDEFINED);
            }
            covered = covered.max(frame.reg_end() as usize);
        }
        self.regs.truncate(covered);
        self.regs_limit = self.regs.len();
        #[cfg(any(test, debug_assertions))]
        {
            self.assert_register_layout();
            super::super::raw_check::note_regs_change(self);
        }
    }

    /// Verifies monotonic frame ownership, cleared inter-frame gaps, and live handles in
    /// `self.regs` right after `drop_unused_registers` finishes in debug and test builds.
    #[cfg(any(test, debug_assertions))]
    #[inline(never)]
    fn assert_register_layout(&self) {
        assert!(
            self.parked_gen.is_none(),
            "parked generator survived drop_unused_registers",
        );
        let regs_len = self.regs.len();
        let mut prev_base = 0usize;
        let mut prev_start = 0usize;
        let mut covered = 0usize;
        for (idx, frame) in self.frames.iter().enumerate() {
            let base = frame.reg_base() as usize;
            let end = frame.reg_end() as usize;
            let generator = usize::from(frame.has_flag(FRAME_IS_GENERATOR));
            let start = base.saturating_sub(generator);
            assert!(
                base <= end,
                "frame {idx} reg_base {base} exceeds reg_end {end}",
            );
            assert!(
                prev_base <= base && prev_start <= start,
                "frame {idx} reg window ({start}..{end}) precedes ({prev_start}, {prev_base})",
            );
            let gap_end = start.min(regs_len);
            for slot in covered..gap_end {
                assert!(
                    self.regs[slot].is_undefined(),
                    "unowned register slot {slot} holds {:?}",
                    self.regs[slot],
                );
            }
            prev_base = base;
            prev_start = start;
            covered = covered.max(end);
        }
        assert!(
            regs_len <= covered,
            "vm.regs len {regs_len} exceeds top covered register {covered}",
        );
        if self.heap.unswept.is_none()
            && (!cfg!(feature = "gc_zeal")
                || self.frames.len() <= 64
                || self.heap.gc_count().is_multiple_of(16))
        {
            for (slot, &value) in self.regs.iter().enumerate() {
                assert!(
                    !value.is_gc_managed() || self.heap.exists(value),
                    "register slot {slot} holds dead handle {value:?}",
                );
            }
        }
    }

    /// Clears the registers of the running function that got no argument. A function that suspends
    /// takes them all along, and what earlier calls left there would stay alive with it.
    pub(crate) fn clear_leftovers(&mut self, argc: usize) {
        let first_free = self.top_reg_base() + 1 + argc;
        let end = self.register_top();
        clear(self, first_free, end);
    }

    /// Gives the running function the registers up to `end`. Whoever gets arguments there may
    /// call back or collect garbage before using them, and both spare what belongs to a frame.
    pub(crate) fn claim_registers(&mut self, end: usize) {
        make_room(self, end);
        if let Some(frame) = self.frames.last_mut() {
            frame.set_reg_end(frame.reg_end().max(end as u32));
        }
        #[cfg(any(test, debug_assertions))]
        super::super::raw_check::note_frame_reg_end(self);
    }

    /// `new.target` in `frame`. It is the function itself unless `super()` or a built-in called
    /// the constructor, and only then is there a record of it.
    pub(crate) fn new_target_of(&self, frame: &CallFrame) -> Value {
        if !frame.has_flag(FRAME_IS_CONSTRUCT) {
            return Value::UNDEFINED;
        }
        let recorded = self
            .cold_frames
            .get(frame.cold_idx() as usize)
            .filter(|cold| frame.has_cold() && !cold.new_target.is_undefined());
        recorded.map_or(Value::from_object(frame.closure()), |cold| cold.new_target)
    }
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;

    use crate::{DefaultHost, Engine, eval_fresh};

    fn check(cases: &[(&str, &str)]) {
        for (source, expected) in cases {
            let actual = eval_fresh(source).unwrap_or_else(|error| error.to_string());
            assert_eq!(actual, *expected, "{source}");
        }
    }

    #[test]
    fn missing_arguments_are_undefined_after_other_calls() {
        check(&[
            (
                "function fill(a, b, c, d) { return [a, b, c, d].join() }
                 function read(a, b, c) { return [a, b, c].map(String).join() }
                 const seen = [];
                 for (let i = 0; i < 3; i++) { fill(1, 2, 3, 4); seen.push(read(), read(i), read(i, i)) }
                 seen.slice(6).join('|')",
                "undefined,undefined,undefined|2,undefined,undefined|2,2,undefined",
            ),
            (
                "class P { constructor(x, y) { this.x = x; this.y = y } }
                 class Q extends P { constructor(x, y) { super(x); this.z = y } }
                 const all = []; for (let i = 0; i < 3; i++) { new P(7, 8); all.push(new P(i), new Q(i)) }
                 all.slice(4).map((o) => [o.x, o.y, o.z].map(String).join()).join('|')",
                "2,undefined,undefined|2,undefined,undefined",
            ),
            (
                "const o = { set x(v) { let w; this.v = [v, w].map(String).join() }, get x() { let u; return this.v + u } };
                 for (let i = 0; i < 4; i++) o.x = i; o.x",
                "3,undefinedundefined",
            ),
        ]);
    }

    #[test]
    fn extra_arguments_survive_until_they_are_collected() {
        check(&[
            (
                "const o = { get g() { const a = 1, b = 2, c = 3; return a + b + c } };
                 function f(a = o.g + o.g, ...rest) { return [a, ...rest].join() }
                 for (let i = 0; i < 3; i++) f(undefined, 1);
                 f(undefined, 1, 2, 3, 4, 5, 6, 7, 8, 9)",
                "12,1,2,3,4,5,6,7,8,9",
            ),
            (
                "class A { constructor(...a) { this.a = a.join('') } }
                 class B extends A { f = 7 }
                 const b = new B(1, 2, 3, 4, 5, 6, 7, 8, 9); b.a + b.f",
                "1234567897",
            ),
        ]);
    }

    /// `apply` can bring more arguments than the caller has registers. A native function that
    /// calls back then runs above them, and they have to stay alive.
    #[test]
    fn applied_arguments_stay_alive_while_a_native_function_runs() {
        check(&[(
            "const parts = () => Array.from({ length: 60 }, (_, i) => ({ toString: () => 'p' + i }));
             const joined = (list) => String.prototype.concat.apply('', list);
             let text; for (let i = 0; i < 3; i++) text = joined(parts());
             [text.length, text.slice(0, 6), text.slice(-6)].join()",
            "170,p0p1p2,p58p59",
        )]);
    }

    #[test]
    fn a_collection_drops_the_registers_that_nothing_uses() {
        let mut engine = Engine::new().expect("engine");
        let source =
            "function deep(n) { const own = { n }; return n ? deep(n - 1) + own.n : 0 } deep(500)";
        assert_eq!(engine.eval_script(source).expect("recursion"), "125250");
        let vm = &mut engine.realm_mut().vm;
        assert!(vm.live_registers().is_empty() && !vm.regs.is_empty());
        vm.collect_garbage(&mut DefaultHost);
        assert!(vm.regs.is_empty());
        assert_eq!(engine.eval_script(source).expect("again"), "125250");
    }

    #[test]
    fn new_target_needs_no_record_for_a_plain_constructor() {
        check(&[(
            "function F() { this.t = new.target; const later = () => new.target; this.u = later() }
             class A { constructor() { this.t = new.target } } class B extends A { constructor() { super(); this.u = new.target } }
             function G() {} function plain() { return new.target }
             function H() { try { throw 1 } catch { } finally { this.t = new.target } }
             const f = new F, a = new A, b = new B, r = Reflect.construct(F, [], G);
             [f.t === F, f.u === F, a.t === A, b.t === B, b.u === B, r.t === G, r.u === G,
              Object.getPrototypeOf(r) === G.prototype, plain(), plain.call(f), new H().t === H].join()",
            "true,true,true,true,true,true,true,true,,,true",
        )]);
    }

    #[test]
    #[should_panic(expected = "dead handle")]
    fn poison_unwritten_panics_on_dead_handle_in_unwritten_slot() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let dead = vm.heap.alloc_object(
            crate::heap::SlabClass::Class0,
            crate::heap::ObjHeader::new(crate::heap::ObjectKind::Ordinary),
        );
        vm.collect_garbage(&mut DefaultHost);
        vm.heap.complete_sweep();
        assert!(!vm.heap.is_live(dead));
        vm.regs.push(crate::value::Value::from_object(dead));
        super::leave_garbage(vm, 0, 1);
    }

    #[test]
    #[should_panic(expected = "precedes")]
    fn drop_unused_registers_panics_on_non_monotonic_frames() {
        let mut engine = Engine::new().expect("engine");
        let vm = &mut engine.realm_mut().vm;
        let value = vm
            .eval_source(
                "var __fn = function f() { return 1; }; __fn(); __fn",
                &mut DefaultHost,
            )
            .expect("eval");
        let closure = value.as_object().expect("closure");
        let (_, chunk, _) = super::closure_parts(vm, closure).expect("parts");
        vm.regs.resize(16, crate::value::Value::UNDEFINED);
        vm.frames.push(super::CallFrame::new(
            chunk,
            closure,
            0,
            8,
            0,
            0,
            0,
            u16::MAX,
            12,
            0,
            0,
            0,
        ));
        vm.frames.push(super::CallFrame::new(
            chunk,
            closure,
            0,
            2,
            0,
            0,
            0,
            u16::MAX,
            6,
            0,
            0,
            0,
        ));
        vm.drop_unused_registers();
    }
}
