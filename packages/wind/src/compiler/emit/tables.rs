// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The tables that only the compiler needs. One function after the other fills the same ones,
//! because otherwise each would allocate them and grow them step by step.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{Fixup, FuncCtx};
use crate::atom::Atom;
use crate::compiler::buffers::BufferPool;
use crate::compiler::scope::{ScopeFrame, UpvalueCache};
use crate::parser::LazyRefs;
use crate::parser::ast::AstArena;

/// Emptying a hash table takes as long as it is large. After a huge function, every small one
/// would pay for that, so tables with more entries than this are given up.
const MAX_KEPT: usize = 4096;

pub(crate) struct Tables {
    pub const_map: FxHashMap<u64, u32>,
    pub atom_map: FxHashMap<Atom, u16>,
    pub upvalue_cache: UpvalueCache,
    pub labels: SmallVec<[Option<usize>; 8]>,
    pub fixups: SmallVec<[Fixup; 8]>,
    pub scopes: SmallVec<[ScopeFrame; 1]>,
}

impl Tables {
    pub(super) fn is_worth_keeping(&self) -> bool {
        self.const_map.capacity().max(self.atom_map.capacity()) <= MAX_KEPT
            && self.labels.capacity() <= 1024
            && self.fixups.capacity() <= 1024
            && self.scopes.capacity() <= 16
    }

    #[optimize(size)]
    pub(super) fn lend(mut self, f: &mut FuncCtx) {
        self.const_map.clear();
        self.atom_map.clear();
        self.upvalue_cache.clear();
        self.labels.clear();
        self.fixups.clear();
        self.scopes.clear();
        f.const_map = self.const_map;
        f.atom_map = self.atom_map;
        f.upvalue_cache = self.upvalue_cache;
        f.labels = self.labels;
        f.fixups = self.fixups;
        f.scopes = self.scopes;
    }
}

#[derive(Default)]
pub(crate) struct CompilerScratch {
    pub(crate) funcs: Vec<FuncCtx>,
    pub(crate) buffers: BufferPool,
    pub(crate) spare_tables: Vec<Tables>,
    pub(crate) scratch_jump: Vec<bool>,
    pub(crate) ast_arena: Option<AstArena>,
    pub(crate) lazy_refs: Option<Box<LazyRefs>>,
}

#[derive(Default)]
pub(crate) struct ScratchSlot(pub(crate) Option<Box<CompilerScratch>>);

impl Clone for ScratchSlot {
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl core::fmt::Debug for ScratchSlot {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ScratchSlot")
    }
}

impl Drop for super::Compiler<'_> {
    fn drop(&mut self) {
        for mut ctx in self.funcs.drain(..) {
            self.buffers.take_back(&mut ctx);
        }
        let funcs = core::mem::take(&mut self.funcs);
        let buffers = core::mem::take(&mut self.buffers);
        let spare_tables = core::mem::take(&mut self.spare_tables);
        let scratch_jump = core::mem::take(&mut self.scratch_jump);
        self.chunks
            .return_compiler_scratch(funcs, buffers, spare_tables, scratch_jump);
    }
}
