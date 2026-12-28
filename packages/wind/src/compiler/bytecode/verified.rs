// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Verified bytecode wrapper that only the bytecode verifier can construct.
//! Keeps the inner `ChunkBody` private so unverified bytecode cannot enter the arena.

use core::ops::Deref;

use crate::compiler::bytecode::ChunkBody;
use crate::compiler::verify::{verify_chunk, verify_chunk_inner};
use crate::error::JsError;
use crate::parser::PError;

/// Bytecode payload accepted by the verifier; its inner body stays private to this module.
/// Transparent layout keeps resident chunk pointers and sizes identical to `ChunkBody`.
#[repr(transparent)]
#[derive(Clone, Debug)]
pub struct VerifiedChunkBody(ChunkBody);

impl Deref for VerifiedChunkBody {
    type Target = ChunkBody;

    #[inline(always)]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl VerifiedChunkBody {
    /// Verifies `body` and its span index before wrapping it as runnable bytecode.
    /// Rejects invalid bodies so unverified instructions cannot enter the chunk arena.
    pub fn verify(body: ChunkBody) -> Result<Self, JsError> {
        verify_chunk(&body)?;
        Ok(Self(body))
    }

    /// Verifies compiler-built `body`, skipping release span-index rechecks.
    /// Used on compiler paths whose span tables were just packed in-process.
    #[inline]
    pub(crate) fn verify_inner(body: ChunkBody) -> Result<Self, PError> {
        verify_chunk_inner(&body)?;
        Ok(Self(body))
    }

    /// Returns a shared reference to the verified `ChunkBody`.
    /// Explicit accessor avoids deref ambiguity when returning `Option<&ChunkBody>`.
    #[inline(always)]
    pub fn as_body(&self) -> &ChunkBody {
        &self.0
    }

    /// Crate-private mutable escape hatch while internal mutators move to named methods.
    /// Kept out of the public API so external callers cannot break verified invariants.
    #[inline(always)]
    pub(crate) fn as_body_mut(&mut self) -> &mut ChunkBody {
        &mut self.0
    }

    /// Verifies a hand-built test body and panics with the verifier error on failure.
    /// Keeps unit tests concise without ever bypassing bytecode verification.
    #[cfg(test)]
    pub(crate) fn verified_for_test(body: ChunkBody) -> Self {
        Self::verify(body).expect("test chunk body must verify")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::{Opcode, encode_abx};

    #[test]
    fn unverified_body_is_rejected_by_verified_chunk_body() {
        assert!(VerifiedChunkBody::verify(ChunkBody::default()).is_err());
        assert!(VerifiedChunkBody::verify_inner(ChunkBody::default()).is_err());
        let bad_reg = ChunkBody {
            max_regs: 1,
            code: Box::from([
                encode_abx(Opcode::Mov, 0, 1),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(VerifiedChunkBody::verify(bad_reg).is_err());
        let bad_reg = ChunkBody {
            max_regs: 1,
            code: Box::from([
                encode_abx(Opcode::Mov, 0, 1),
                encode_abx(Opcode::Return, 0, 0),
            ]),
            ..ChunkBody::default()
        };
        assert!(VerifiedChunkBody::verify_inner(bad_reg).is_err());
        let valid = ChunkBody {
            max_regs: 1,
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        };
        let verified = VerifiedChunkBody::verify(valid).expect("valid body");
        assert_eq!(verified.clone().code, verified.code);
        let valid = ChunkBody {
            max_regs: 1,
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        };
        assert!(VerifiedChunkBody::verify_inner(valid).is_ok());
    }

    #[test]
    fn verified_chunk_body_matches_chunk_body_layout() {
        assert_eq!(
            core::mem::size_of::<VerifiedChunkBody>(),
            core::mem::size_of::<ChunkBody>()
        );
        assert_eq!(
            core::mem::align_of::<VerifiedChunkBody>(),
            core::mem::align_of::<ChunkBody>()
        );
    }
}
