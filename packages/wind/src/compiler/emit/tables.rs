// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The tables that only the compiler needs. One function after the other fills the same ones,
//! because otherwise each would allocate them and grow them step by step.

use rustc_hash::FxHashMap;
use smallvec::SmallVec;

use super::{Fixup, FuncCtx};
use crate::atom::Atom;
use crate::compiler::scope::{ScopeFrame, UpvalueCache};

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
}

impl Tables {
    pub(super) fn is_worth_keeping(&self) -> bool {
        self.const_map.capacity().max(self.atom_map.capacity()) <= MAX_KEPT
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
