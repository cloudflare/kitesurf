// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Errors that compiled code throws itself. The payload of `ExtOp::Throw` holds the kind in its
//! low byte and is 0 when the instruction throws the value of its register.

/// The register of the instruction holds the value that the message is about.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum KnownError {
    ConstAssign = 1,
    InvalidAssignTarget,
    MissingSuper,
    Uninitialized,
    NotIterable,
    NotAsyncIterable,
    /// Destructuring null or undefined. The payload also holds the index of the first key in
    /// its high half, with 1 added, or 0 when there is none.
    NullPattern,
    NotDisposable,
    NoDisposeMethod,
}

impl KnownError {
    /// Decodes the low byte of a `Throw` payload. Returns `None` when the value is thrown.
    pub(crate) const fn from_payload(payload: u32) -> Option<Self> {
        Some(match payload as u8 {
            1 => Self::ConstAssign,
            2 => Self::InvalidAssignTarget,
            3 => Self::MissingSuper,
            4 => Self::Uninitialized,
            5 => Self::NotIterable,
            6 => Self::NotAsyncIterable,
            7 => Self::NullPattern,
            8 => Self::NotDisposable,
            9 => Self::NoDisposeMethod,
            _ => return None,
        })
    }
}

/// What the object that `ExtOp::CheckObject` requires is, as its payload.
pub(crate) const CHECK_STEP_RESULT: u32 = 0;
pub(crate) const CHECK_ITERATOR: u32 = 1;
pub(crate) const CHECK_ASYNC_ITERATOR: u32 = 2;

/// The third operand of a `Call` that creates an iterator, whose failure has its own message.
/// It differs from `NO_RECEIVER`, as such a call has a receiver.
pub(crate) const CALL_ITERATOR_METHOD: u8 = 2;
/// The third operand of the `next()` call that a sync `for-of` emits, letting a `Return` of
/// `{ value, done }` deliver the pair directly without allocating a result object.
pub(crate) const CALL_ITER_NEXT: u8 = 3;
