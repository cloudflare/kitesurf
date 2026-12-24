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
pub const NO_RESULT: u16 = u16::MAX;

/// Saved completion that a `finally` handler must resume after it finishes.
#[derive(Clone, Debug)]
pub enum PendingCompletion {
    Throw(Value),
    Error(JsError),
    Return(Value),
}

/// Cold per-frame state kept out of ordinary call paths.
#[derive(Clone, Debug)]
pub struct CallFrameCold {
    pub new_target: Value,
    pub arguments_obj: Option<ObjectId>,
    pub dynamic_env: Option<ObjectId>,
    pub pending_completion: Option<PendingCompletion>,
}

impl CallFrameCold {
    /// Creates an empty cold frame for an ordinary constructor call.
    pub fn new() -> Self {
        Self {
            new_target: Value::UNDEFINED,
            arguments_obj: None,
            dynamic_env: None,
            pending_completion: None,
        }
    }
}

impl Default for CallFrameCold {
    fn default() -> Self {
        Self::new()
    }
}

/// Pointer pair (`upvals`, `body`) packed into one `u64` on 32-bit targets so `Resume::at`
/// loads both with one `i64.load` and `push` writes both with one `i64.store`.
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

/// A running function. The last fields repeat what its chunk and its closure say, so that a
/// return to it needs neither of them. They hold addresses, as pointers would not be `Sync`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CallFrame {
    /// Packed `(reg_base: u32) | ((ret_dst: u16) << 32) | ((flags: u16) << 48)` so
    /// `fast_return` reads all three callee fields with one `i64.load` (one bounds check).
    base_ret_flags: u64,
    /// The captured variables, and the code: zero if it is not loaded or could run past its end.
    /// Nothing evicts the code of a frame, and replacing a stub renews the frame that runs it.
    ptrs: FramePtrs,
    pub chunk: ChunkId,
    pub closure: ObjectId,
    pub pc: u32,
    pub argc: u16,
    pub cold_idx: u16,
    /// The end of its registers. Calls from Rust and accessors start there, and the garbage
    /// collector looks no further, because old values stay above it.
    pub reg_end: u32,
    pub(crate) upvals_len: u32,
}

const _: () = assert!(core::mem::size_of::<CallFrame>() == 32 + 2 * size_of::<usize>());

/// The flags use all 16 bits, so a neighbour in the packed word that gets wider would cut off
/// `FRAME_HAS_PARKED`, and a return would overwrite the registers of a parked generator.
const _: () = {
    let one = NonZeroU32::MIN;
    let (chunk, closure) = (ChunkId::new(one), ObjectId::new(one));
    let frame = CallFrame::new(chunk, closure, 0, 0, 0, 0, u16::MAX, 0, 0, 0, 0, 0);
    assert!(frame.flags() == u16::MAX && frame.reg_base() == 0 && frame.ret_dst() == 0);
    let frame = CallFrame::new(chunk, closure, 0, u32::MAX, NO_RESULT, 0, 0, 0, 0, 0, 0, 0);
    assert!(frame.flags() == 0 && frame.reg_base() == u32::MAX && frame.ret_dst() == NO_RESULT);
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
            chunk,
            closure,
            pc,
            argc,
            cold_idx,
            reg_end,
            upvals_len,
        }
    }

    #[inline(always)]
    pub(crate) const fn base_ret_flags(self) -> u64 {
        self.base_ret_flags
    }

    #[inline(always)]
    pub(crate) const fn ptrs(self) -> FramePtrs {
        self.ptrs
    }

    #[inline(always)]
    pub const fn reg_base(self) -> u32 {
        self.base_ret_flags as u32
    }

    #[inline(always)]
    pub const fn ret_dst(self) -> u16 {
        (self.base_ret_flags >> 32) as u16
    }

    #[inline(always)]
    pub const fn flags(self) -> u16 {
        (self.base_ret_flags >> 48) as u16
    }

    #[inline(always)]
    pub fn add_flags(&mut self, mask: u16) {
        self.base_ret_flags |= (mask as u64) << 48;
    }

    #[inline(always)]
    pub(crate) fn clear_flags(&mut self, mask: u16) {
        self.base_ret_flags &= !((mask as u64) << 48);
    }

    #[inline(always)]
    pub(crate) fn set_ret_dst(&mut self, dst: u16) {
        self.base_ret_flags = (self.base_ret_flags & !(0xFFFF << 32)) | ((dst as u64) << 32);
    }

    /// Returns `true` when all bits of `flag` are set.
    #[inline]
    pub const fn has_flag(self, flag: u16) -> bool {
        self.flags() & flag != 0
    }

    /// Returns `true` when this frame owns a cold side-table entry.
    #[inline]
    pub const fn has_cold(self) -> bool {
        self.has_flag(FRAME_HAS_COLD)
    }

    /// Returns `true` for an entry frame.
    #[inline]
    pub const fn is_entry(self) -> bool {
        self.has_flag(FRAME_IS_ENTRY)
    }

    /// Returns `true` for an invoke frame returning directly to Rust.
    #[inline]
    pub const fn is_invoke(self) -> bool {
        self.has_flag(FRAME_IS_INVOKE)
    }

    /// Whether there are locals above the call window. A callee must not overwrite those, so
    /// it cannot start in that window.
    #[inline(always)]
    pub(super) const fn is_wide(&self) -> bool {
        self.reg_end - self.reg_base() > WIDE_SLOT_BASE as u32
    }

    /// How deep the stack may be for a call to stay in the fast path. `limit` is
    /// `Heap::call_limit`, or the maximum for callers that have looked at the heap already.
    #[inline(always)]
    pub(super) const fn call_depth(&self, limit: usize) -> usize {
        if self.is_wide() { 0 } else { limit }
    }
}
