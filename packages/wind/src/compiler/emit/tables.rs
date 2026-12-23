// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The tables that only the compiler needs. One function after the other fills the same ones,
//! because otherwise each would allocate them and grow them step by step.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{Fixup, FuncCtx};
use crate::atom::Atom;
use crate::compiler::bytecode::UpvalueDesc;
use crate::compiler::scope::{ScopeFrame, UpvalueCache};
use crate::value::{ChunkId, Value};

/// Emptying a hash table takes as long as it is large. After a huge function, every small one
/// would pay for that, so tables with more entries than this are given up.
const MAX_KEPT: usize = 4096;

pub(super) struct Tables {
    pub const_map: FxHashMap<u64, u32>,
    pub atom_map: FxHashMap<Atom, u16>,
    pub upvalue_cache: UpvalueCache,
    pub labels: SmallVec<[Option<usize>; 8]>,
    pub fixups: SmallVec<[Fixup; 8]>,
    pub scopes: SmallVec<[ScopeFrame; 1]>,
    pub consts: Vec<Value>,
    pub chunk_atoms: Vec<Atom>,
    pub upvalues: Vec<UpvalueDesc>,
    pub child_chunks: Vec<ChunkId>,
}

impl Tables {
    pub(super) fn from_ctx(f: FuncCtx) -> Self {
        Self {
            const_map: f.const_map,
            atom_map: f.atom_map,
            upvalue_cache: f.upvalue_cache,
            labels: f.labels,
            fixups: f.fixups,
            scopes: f.scopes,
            consts: f.consts,
            chunk_atoms: f.chunk_atoms,
            upvalues: f.upvalues,
            child_chunks: f.child_chunks,
        }
    }

    pub(super) fn is_worth_keeping(&self) -> bool {
        let largest = self
            .const_map
            .capacity()
            .max(self.atom_map.capacity())
            .max(self.consts.capacity())
            .max(self.chunk_atoms.capacity())
            .max(self.upvalues.capacity())
            .max(self.child_chunks.capacity());
        largest <= MAX_KEPT
    }

    pub(super) fn lend(mut self, f: &mut FuncCtx) {
        self.const_map.clear();
        self.atom_map.clear();
        self.upvalue_cache.clear();
        self.labels.clear();
        self.fixups.clear();
        self.scopes.clear();
        self.consts.clear();
        self.chunk_atoms.clear();
        self.upvalues.clear();
        self.child_chunks.clear();
        f.const_map = self.const_map;
        f.atom_map = self.atom_map;
        f.upvalue_cache = self.upvalue_cache;
        f.labels = self.labels;
        f.fixups = self.fixups;
        f.scopes = self.scopes;
        f.consts = self.consts;
        f.chunk_atoms = self.chunk_atoms;
        f.upvalues = self.upvalues;
        f.child_chunks = self.child_chunks;
    }
}
