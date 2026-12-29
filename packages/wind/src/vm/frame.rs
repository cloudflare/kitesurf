// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0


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

#[derive(Clone, Copy, Debug)]
pub struct CallFrame {
}


impl CallFrame {
    /// Returns `true` when all bits of `flag` are set.
    #[inline]
    }

    /// Returns `true` when this frame owns a cold side-table entry.
    #[inline]
        self.has_flag(FRAME_HAS_COLD)
    }

    /// Returns `true` for an entry frame.
    #[inline]
        self.has_flag(FRAME_IS_ENTRY)
    }

    /// Returns `true` for an invoke frame returning directly to Rust.
    #[inline]
        self.has_flag(FRAME_IS_INVOKE)
    }
}
