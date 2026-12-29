// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact call frames and the cold side table for rare frame state.

use core::num::NonZeroU32;

use crate::compiler::bytecode::WIDE_SLOT_BASE;
use crate::error::JsError;
use crate::value::{ChunkId, ObjectId, Value};

/// Maximum live call frames before a `RangeError` is thrown.
pub const MAX_CALL_DEPTH: usize = 8192;

/// Frame flag: callee was invoked with `new`.
pub const FRAME_IS_CONSTRUCT: u16 = 1 << 0;
/// Frame flag: callee executes in strict mode.
pub const FRAME_IS_STRICT: u16 = 1 << 1;
/// Frame flag: a `CallFrameCold` entry exists for this frame.
pub const FRAME_HAS_COLD: u16 = 1 << 2;
/// Frame flag: callee is a generator.
pub const FRAME_IS_GENERATOR: u16 = 1 << 3;
/// Frame flag: frame is the top-level entry frame.
pub const FRAME_IS_ENTRY: u16 = 1 << 4;
/// Frame flag: frame was invoked from Rust and returns directly to the caller.
pub const FRAME_IS_INVOKE: u16 = 1 << 5;
/// Frame flag: frame was entered under a native stack guard.
pub const FRAME_IS_GUARDED: u16 = 1 << 6;
/// Constructs for `super(...)`, so the caller also gets the result as its `this`. The other
/// callers of a constructor only want it in a register.
pub const FRAME_IS_SUPER: u16 = 1 << 7;
/// The instance of this constructor still tells how much room later ones need. Without the flag
/// its return would look that up in the prototype every time, long after the answer is known.
pub const FRAME_IS_SAMPLED: u16 = 1 << 8;
/// A generator that runs for a loop, which has no use for a result object. The instruction
/// the loop waits in says where the value goes.
pub const FRAME_FEEDS_LOOP: u16 = 1 << 9;
/// A generator that runs for the `yield*` of the generator in the frame below. What it yields
/// goes past that one, and only what it returns stays there.
pub const FRAME_IS_DELEGATE: u16 = 1 << 10;
/// A generator that runs for a spread. Nothing happens there between two values, so it leaves
/// them on the handle stack and goes on at once.
pub const FRAME_COLLECTS: u16 = 1 << 11;
/// Runs the trap of a proxy. Its return has to check the answer against the target first. The
/// caller has that in its last registers, which `call::trap` adds to it for as long.
pub const FRAME_IS_TRAP: u16 = 1 << 13;

/// An async function. Its `await` ends the loop that runs it and leaves the frame in place, for
/// the code that started the loop to put away.
pub const FRAME_IS_ASYNC: u16 = 1 << 12;

/// The function of a built-in that calls it once per element. When it returns, `call::rounds` goes
/// on with the next one. Together with `FRAME_IS_INVOKE` the frame only stays for the next call.
pub const FRAME_IS_ROUND: u16 = 1 << 14;

/// Frame flag: a `for-of` generator is parked above this frame on `vm.regs`.
/// Keeps `fast_return` and `finish_invoked` out of the fast path so it spills first.
pub const FRAME_HAS_PARKED: u16 = 1 << 15;

/// Names no register, as a frame always has fewer. A setter returns to it, because assignments
/// ignore what the setter returns.
pub const NO_RESULT: u16 = 0x8000;

/// Marks a getter or proxy `get` frame started by `CallMethodIc`, with the destination
/// register in the low byte so return chains straight into the returned method.
pub const METHOD_GET_DST: u16 = 0x4000;

/// Marks a non-generator frame that survived a GC so returning drops its stale registers.
/// Lives in `ret_dst` so `fast_return` detects it inside the existing `SPECIAL_RET_FLAGS` check.
pub const CLEAR_ON_RETURN: u16 = 0x2000;
/// Marks a `new Promise(executor)` frame started inside `run_u32`: ignores return value
/// (the caller's register `a` already holds the promise) and catches throws to reject it.
pub const PROMISE_EXEC_DST: u16 = 0x1000;

/// Saved completion that a `finally` handler must resume after it finishes.
#[derive(Clone, Debug)]
pub enum PendingCompletion {
    Throw(Value),
    Error(JsError),
    Return(Value),
}

/// Typed index into `Vm::cold_frames`, guaranteed strictly below the `u16::MAX` sentinel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct ColdFrameId(u16);

impl ColdFrameId {
    #[inline(always)]
    pub(crate) const fn new(index: u16) -> Option<Self> {
        if index == u16::MAX {
            None
        } else {
            Some(Self(index))
        }
    }

    #[inline(always)]
    pub(crate) const fn raw(self) -> u16 {
        self.0
    }
}

/// Cold per-frame state kept out of ordinary call paths.
#[derive(Clone, Debug)]
pub struct CallFrameCold {
    pub new_target: Value,
    pub arguments_obj: Option<ObjectId>,
    pub dynamic_env: Option<ObjectId>,
    pub pending_completion: Option<PendingCompletion>,
    pub(crate) occupied: bool,
}

impl CallFrameCold {
    /// Creates an empty cold frame for an ordinary constructor call.
    pub fn new() -> Self {
        Self {
            new_target: Value::UNDEFINED,
            arguments_obj: None,
            dynamic_env: None,
            pending_completion: None,
            occupied: false,
        }
    }
}

impl Default for CallFrameCold {
    fn default() -> Self {
        Self::new()
    }
}

/// Pointer pair (`upvals`, `body`) packed into one `u64` on 32-bit targets so `Resume::at_regs`
/// loads both with one `i64.load` and frame pushes write both with one `i64.store`.
#[cfg(target_pointer_width = "32")]
#[repr(transparent)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct FramePtrs(u64);

#[cfg(target_pointer_width = "32")]
impl FramePtrs {
    #[inline(always)]
    pub(crate) const fn new(upvals: usize, body: usize) -> Self {
        Self((upvals as u64) | ((body as u64) << 32))
    }

    #[inline(always)]
    pub(crate) const fn upvals(self) -> usize {
        self.0 as u32 as usize
    }

    #[inline(always)]
    pub(crate) const fn body(self) -> usize {
        (self.0 >> 32) as u32 as usize
    }
}

#[cfg(not(target_pointer_width = "32"))]
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct FramePtrs {
    upvals: usize,
    body: usize,
}

#[cfg(not(target_pointer_width = "32"))]
impl FramePtrs {
    #[inline(always)]
    pub(crate) const fn new(upvals: usize, body: usize) -> Self {
        Self { upvals, body }
    }

    #[inline(always)]
    pub(crate) const fn upvals(self) -> usize {
        self.upvals
    }

    #[inline(always)]
    pub(crate) const fn body(self) -> usize {
        self.body
    }
}

/// Running JS frame packed into five `u64` words on wasm32 so pushes emit five `i64.store`s
/// and in-loop returns read callee and caller metadata with minimal explicit bounds checks.
#[repr(C, align(8))]
#[derive(Clone, Copy, Debug)]
pub struct CallFrame {
    base_ret_flags: u64,
    ptrs: FramePtrs,
    pc_upvals: u64,
    chunk_closure: u64,
    end_argc_cold: u64,
}

const _: () = assert!(core::mem::size_of::<CallFrame>() == 32 + 2 * size_of::<usize>());
const _: () = assert!(core::mem::align_of::<CallFrame>() == 8);

const _: () = {
    let min = NonZeroU32::MIN;
    let max = NonZeroU32::MAX;
    let a = CallFrame::new(
        ChunkId::new(max),
        ObjectId::new(min),
        u32::MAX,
        0,
        0,
        u16::MAX,
        u16::MAX,
        0,
        u32::MAX,
        0,
        0,
        0,
    );
    assert!(a.chunk().0.get() == max.get() && a.closure().raw() == min.get());
    assert!(a.pc() == u32::MAX && a.upvals_len() == 0);
    assert!(a.reg_base() == 0 && a.ret_dst() == 0 && a.flags() == u16::MAX);
    assert!(a.reg_end() == u32::MAX && a.argc() == u16::MAX && a.cold_idx() == 0);
    let b = CallFrame::new(
        ChunkId::new(min),
        ObjectId::new(max),
        0,
        u32::MAX,
        NO_RESULT,
        0,
        0,
        u16::MAX,
        0,
        u32::MAX,
        0,
        0,
    );
    assert!(b.chunk().0.get() == min.get() && b.closure().raw() == max.get());
    assert!(b.pc() == 0 && b.upvals_len() == u32::MAX);
    assert!(b.reg_base() == u32::MAX && b.ret_dst() == NO_RESULT && b.flags() == 0);
    assert!(b.reg_end() == 0 && b.argc() == 0 && b.cold_idx() == u16::MAX);
};

impl CallFrame {
    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(crate) const fn new(
        chunk: ChunkId,
        closure: ObjectId,
        pc: u32,
        reg_base: u32,
        ret_dst: u16,
        argc: u16,
        flags: u16,
        cold_idx: u16,
        reg_end: u32,
        upvals_len: u32,
        upvals: usize,
        body: usize,
    ) -> Self {
        Self {
            base_ret_flags: (reg_base as u64) | ((ret_dst as u64) << 32) | ((flags as u64) << 48),
            ptrs: FramePtrs::new(upvals, body),
            pc_upvals: (pc as u64) | ((upvals_len as u64) << 32),
            chunk_closure: (chunk.0.get() as u64) | ((closure.raw() as u64) << 32),
            end_argc_cold: (reg_end as u64) | ((argc as u64) << 32) | ((cold_idx as u64) << 48),
        }
    }

    #[inline(always)]
    pub(crate) const fn base_ret_flags(&self) -> u64 {
        self.base_ret_flags
    }

    #[inline(always)]
    pub(crate) const fn ptrs(&self) -> FramePtrs {
        self.ptrs
    }

    #[inline(always)]
    pub(crate) const fn pc_upvals(&self) -> u64 {
        self.pc_upvals
    }

    #[inline(always)]
    pub const fn reg_base(&self) -> u32 {
        self.base_ret_flags as u32
    }

    #[inline(always)]
    pub const fn ret_dst(&self) -> u16 {
        (self.base_ret_flags >> 32) as u16
    }

    #[inline(always)]
    pub const fn flags(&self) -> u16 {
        (self.base_ret_flags >> 48) as u16
    }

    #[inline(always)]
    pub const fn pc(&self) -> u32 {
        self.pc_upvals as u32
    }

    #[inline(always)]
    pub(crate) const fn upvals_len(&self) -> u32 {
        (self.pc_upvals >> 32) as u32
    }

    #[inline(always)]
    pub(crate) const fn upvals(&self) -> usize {
        self.ptrs.upvals()
    }

    #[inline(always)]
    pub(crate) const fn body(&self) -> usize {
        self.ptrs.body()
    }

    #[inline(always)]
    pub const fn chunk(&self) -> ChunkId {
        match NonZeroU32::new(self.chunk_closure as u32) {
            Some(raw) => ChunkId::new(raw),
            None => ChunkId::new(NonZeroU32::MIN),
        }
    }

    #[inline(always)]
    pub const fn closure(&self) -> ObjectId {
        match NonZeroU32::new((self.chunk_closure >> 32) as u32) {
            Some(raw) => ObjectId::new(raw),
            None => ObjectId::new(NonZeroU32::MIN),
        }
    }

    #[inline(always)]
    pub const fn reg_end(&self) -> u32 {
        self.end_argc_cold as u32
    }

    #[inline(always)]
    pub const fn argc(&self) -> u16 {
        (self.end_argc_cold >> 32) as u16
    }

    #[inline(always)]
    pub const fn cold_idx(&self) -> u16 {
        (self.end_argc_cold >> 48) as u16
    }

    #[inline(always)]
    pub fn set_pc(&mut self, pc: u32) {
        self.pc_upvals = (self.pc_upvals & !0xFFFF_FFFF) | u64::from(pc);
    }

    /// Replaces `pc` using the active frame's static `upvals_len` to avoid a read-modify-write
    /// load on the caller frame during in-loop calls.
    #[inline(always)]
    pub(crate) fn set_pc_with_upvals_len(&mut self, pc: u32, upvals_len: u32) {
        debug_assert_eq!(self.upvals_len(), upvals_len);
        self.pc_upvals = u64::from(pc) | (u64::from(upvals_len) << 32);
    }

    #[inline(always)]
    pub fn add_flags(&mut self, mask: u16) {
        self.base_ret_flags |= u64::from(mask) << 48;
    }

    #[inline(always)]
    pub(crate) fn clear_flags(&mut self, mask: u16) {
        self.base_ret_flags &= !(u64::from(mask) << 48);
    }

    #[inline(always)]
    pub(crate) fn set_ret_dst(&mut self, dst: u16) {
        self.base_ret_flags = (self.base_ret_flags & !(0xFFFF_u64 << 32)) | (u64::from(dst) << 32);
    }

    #[inline(always)]
    pub(crate) fn set_reg_end(&mut self, reg_end: u32) {
        self.end_argc_cold = (self.end_argc_cold & !0xFFFF_FFFF) | u64::from(reg_end);
    }

    #[inline(always)]
    pub(crate) fn set_cold_idx(&mut self, cold_idx: u16) {
        self.end_argc_cold =
            (self.end_argc_cold & !(0xFFFF_u64 << 48)) | (u64::from(cold_idx) << 48);
    }

    /// Returns `true` when all bits of `flag` are set.
    #[inline]
    pub const fn has_flag(&self, flag: u16) -> bool {
        self.flags() & flag != 0
    }

    /// Returns `true` when this frame owns a cold side-table entry.
    #[inline]
    pub const fn has_cold(&self) -> bool {
        self.has_flag(FRAME_HAS_COLD)
    }

    /// Returns `true` for an entry frame.
    #[inline]
    pub const fn is_entry(&self) -> bool {
        self.has_flag(FRAME_IS_ENTRY)
    }

    /// Returns `true` for an invoke frame returning directly to Rust.
    #[inline]
    pub const fn is_invoke(&self) -> bool {
        self.has_flag(FRAME_IS_INVOKE)
    }

    /// Returns `true` when popping this frame should drop and clear its register range.
    /// Excludes generator frames because `FRAME_FEEDS_LOOP` stores a jump delta in high bits.
    #[inline(always)]
    pub(crate) const fn clears_on_return(&self) -> bool {
        self.flags() & FRAME_IS_GENERATOR == 0 && self.ret_dst() & CLEAR_ON_RETURN != 0
    }

    /// Whether there are locals above the call window. A callee must not overwrite those, so
    /// it cannot start in that window.
    #[inline(always)]
    pub(super) const fn is_wide(&self) -> bool {
        self.reg_end() - self.reg_base() > WIDE_SLOT_BASE as u32
    }

    /// How deep the stack may be for a call to stay in the fast path. `limit` is
    /// `Heap::call_limit`, or the maximum for callers that have looked at the heap already.
    #[inline(always)]
    pub(super) const fn call_depth(&self, limit: usize) -> usize {
        if self.is_wide() { 0 } else { limit }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eval_fresh;

    #[test]
    fn packed_mutators_preserve_sibling_fields() {
        let mut frame = CallFrame::new(
            ChunkId::new(NonZeroU32::new(7).unwrap()),
            ObjectId::new(NonZeroU32::new(11).unwrap()),
            0x1234_5678,
            0x89ab_cdef,
            0x4321,
            0x2468,
            FRAME_IS_STRICT | FRAME_IS_CONSTRUCT,
            0x1357,
            0xdead_beef,
            0x55aa_33cc,
            0x1020,
            0x3040,
        );
        let fixed = |frame: &CallFrame| {
            assert_eq!(frame.chunk().0.get(), 7);
            assert_eq!(frame.closure().raw(), 11);
            assert_eq!(frame.upvals(), 0x1020);
            assert_eq!(frame.body(), 0x3040);
        };
        frame.set_pc(0xfeed_face);
        assert_eq!(frame.pc(), 0xfeed_face);
        assert_eq!(frame.upvals_len(), 0x55aa_33cc);
        assert_eq!(frame.reg_base(), 0x89ab_cdef);
        fixed(&frame);
        frame.set_pc_with_upvals_len(42, 0x55aa_33cc);
        assert_eq!(frame.pc(), 42);
        assert_eq!(frame.upvals_len(), 0x55aa_33cc);
        assert_eq!(frame.reg_base(), 0x89ab_cdef);
        fixed(&frame);
        frame.add_flags(FRAME_HAS_PARKED);
        assert_eq!(
            frame.flags(),
            FRAME_IS_STRICT | FRAME_IS_CONSTRUCT | FRAME_HAS_PARKED
        );
        assert_eq!(frame.reg_base(), 0x89ab_cdef);
        assert_eq!(frame.ret_dst(), 0x4321);
        fixed(&frame);
        frame.clear_flags(FRAME_IS_CONSTRUCT);
        assert_eq!(frame.flags(), FRAME_IS_STRICT | FRAME_HAS_PARKED);
        assert_eq!(frame.reg_base(), 0x89ab_cdef);
        assert_eq!(frame.ret_dst(), 0x4321);
        fixed(&frame);
        frame.set_ret_dst(NO_RESULT);
        assert_eq!(frame.ret_dst(), NO_RESULT);
        assert_eq!(frame.reg_base(), 0x89ab_cdef);
        assert_eq!(frame.flags(), FRAME_IS_STRICT | FRAME_HAS_PARKED);
        fixed(&frame);
        frame.set_reg_end(999);
        assert_eq!(frame.reg_end(), 999);
        assert_eq!(frame.argc(), 0x2468);
        assert_eq!(frame.cold_idx(), 0x1357);
        fixed(&frame);
        frame.set_cold_idx(u16::MAX);
        assert_eq!(frame.cold_idx(), u16::MAX);
        assert_eq!(frame.reg_end(), 999);
        assert_eq!(frame.argc(), 0x2468);
        assert_eq!(frame.pc(), 42);
        assert_eq!(frame.upvals_len(), 0x55aa_33cc);
        fixed(&frame);
    }

    #[test]
    fn packed_frames_and_active_code_across_calls_rewinds_generators_and_throws() {
        let first = eval_fresh(
            r#"(() => {
              function leaf(x) { return x * 2 + 1; }
              function mid(x) { return leaf(x) + leaf(x + 1); }
              const obj = {
                v: 10,
                get g() { return this.v + 3; },
                set g(n) { this.v = n * 2; },
                m(a) { return this.g + a; },
              };
              obj.g = 7;
              const mapped = [1, 2, 3].map((x, i) => mid(x) + obj.m(i));
              function* seq(n) { for (let i = 0; i < n; i++) yield i * 10; }
              let gsum = 0;
              for (const x of seq(5)) gsum += x + leaf(1);
              let caught = '';
              try {
                (function boom(k) {
                  if (k === 0) throw new TypeError('hit');
                  return boom(k - 1);
                })(4);
              } catch (e) {
                caught = e.name + ':' + e.message;
              }
              return [mapped.join(','), gsum, caught].join('|');
            })()"#,
        )
        .expect("first");
        assert_eq!(first, "25,30,35|115|TypeError:hit");
        let second = eval_fresh(
            r#"(() => {
              let decls = '';
              let sum = '0';
              for (let i = 0; i < 250; i++) {
                decls += 'let v' + i + ' = ' + i + ';';
                sum += ' + v' + i;
              }
              const wide = new Function('f', decls + 'return f(' + sum + ');');
              const outer = 100;
              function addOuter(x) { return x + outer; }
              return wide(addOuter);
            })()"#,
        )
        .expect("second");
        assert_eq!(second, "31225");
    }

    #[test]
    fn clear_on_return_ignores_generator_frames() {
        let make = |ret_dst, flags| {
            CallFrame::new(
                ChunkId::new(NonZeroU32::new(1).unwrap()),
                ObjectId::new(NonZeroU32::new(1).unwrap()),
                0,
                0,
                ret_dst,
                0,
                flags,
                u16::MAX,
                8,
                0,
                0,
                0,
            )
        };
        assert!(!make(3, 0).clears_on_return());
        assert!(make(CLEAR_ON_RETURN | 3, 0).clears_on_return());
        assert!(make(NO_RESULT | CLEAR_ON_RETURN, 0).clears_on_return());
        assert!(make(METHOD_GET_DST | CLEAR_ON_RETURN | 2, 0).clears_on_return());
        let generator = make(CLEAR_ON_RETURN | 3, FRAME_IS_GENERATOR | FRAME_FEEDS_LOOP);
        assert!(!generator.clears_on_return());
    }
}
