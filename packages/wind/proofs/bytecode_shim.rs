// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// The engine's own bytecode modules for all proof crates. Only the containers of finished code
// are stand-ins, because the real ones need the collector and the arenas.

#[path = "../src/compiler/bytecode/body.rs"]
mod body;
#[path = "../src/compiler/bytecode/cache.rs"]
mod cache;
#[path = "../src/compiler/bytecode/cold.rs"]
mod cold;
#[path = "../src/compiler/bytecode/const_array.rs"]
mod const_array;
#[path = "../src/compiler/bytecode/decode.rs"]
pub(crate) mod decode;
#[path = "../src/compiler/bytecode/entry.rs"]
pub(crate) mod entry;
#[path = "../src/compiler/bytecode/isa.rs"]
mod isa;
#[path = "../src/compiler/bytecode/known_error.rs"]
mod known_error;
#[path = "../src/compiler/bytecode/layout.rs"]
pub(crate) mod layout;
#[path = "../src/compiler/bytecode/number.rs"]
pub(crate) mod number;
#[path = "../src/compiler/bytecode/operands.rs"]
mod operands;
#[path = "../src/compiler/bytecode/spans.rs"]
mod spans;

include!("../src/compiler/bytecode/exports.rs");

pub(crate) struct VerifiedChunkBody(ChunkBody);

impl core::ops::Deref for VerifiedChunkBody {
    type Target = ChunkBody;

    fn deref(&self) -> &ChunkBody {
        &self.0
    }
}

impl VerifiedChunkBody {
    pub(crate) fn warm_ics(&mut self) {
        self.0.warm_ics();
    }

    pub(crate) fn mark_has_run(&mut self) {
        self.0.flags.0 |= ChunkFlags::HAS_RUN;
    }
}

pub(crate) struct Chunk {
    pub(crate) entry: entry::Entry,
}

impl Chunk {
    pub(crate) fn as_resident(&self) -> Option<&ChunkBody> {
        None
    }

    pub(crate) fn as_verified_mut(&mut self) -> Option<&mut VerifiedChunkBody> {
        None
    }
}
