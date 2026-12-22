// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compact 24-byte call frames and the cold side table for rare frame state.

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

/// Fixed 24-byte register VM call frame.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct CallFrame {
    pub chunk: ChunkId,
    pub closure: ObjectId,
    pub pc: u32,
    pub reg_base: u32,
    pub ret_dst: u16,
    pub argc: u16,
    pub flags: u16,
    pub cold_idx: u16,
}

const _: () = assert!(core::mem::size_of::<CallFrame>() == 24);

impl CallFrame {
    /// Returns `true` when all bits of `flag` are set.
    #[inline]
    pub const fn has_flag(self, flag: u16) -> bool {
        self.flags & flag != 0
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
}
