// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cold bytecode tables kept behind one optional pointer on `ChunkBody`.
//! Most functions have none of these tables and avoid their header cost completely.

use crate::atom::Atom;
use crate::error::Span;
use crate::value::ChunkId;

use super::{Checkpoint, ChunkBody, ConstArray, ExceptionHandler, InlineCache, SpanTable};

#[path = "class_def.rs"]
mod class_def;
pub(crate) use class_def::*;

/// Rarely-present tables stored behind `ChunkBody::cold` so small functions stay compact.
/// Allocated only when at least one field is non-empty or `body_start` is non-zero.
#[derive(Clone, Debug, Default)]
pub(crate) struct ChunkCold {
    pub(crate) atoms: Vec<Atom>,
    pub(crate) handlers: Box<[ExceptionHandler]>,
    pub(crate) child_chunks: Vec<ChunkId>,
    pub(crate) const_arrays: Box<[ConstArray]>,
    pub(crate) class_defs: Box<[ClassDef]>,
    pub(crate) span_index: Box<[Checkpoint]>,
    pub(crate) body_start: u32,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(core::mem::size_of::<ChunkCold>() == 60);

impl ChunkCold {
    pub(crate) fn is_empty(&self) -> bool {
        self.atoms.is_empty()
            && self.handlers.is_empty()
            && self.child_chunks.is_empty()
            && self.const_arrays.is_empty()
            && self.class_defs.is_empty()
            && self.span_index.is_empty()
            && self.body_start == 0
    }

    pub(crate) fn bytes(&self) -> usize {
        core::mem::size_of::<Self>()
            + self.atoms.capacity() * core::mem::size_of::<Atom>()
            + core::mem::size_of_val(&*self.handlers)
            + self.child_chunks.capacity() * core::mem::size_of::<ChunkId>()
            + core::mem::size_of_val(&*self.const_arrays)
            + self
                .const_arrays
                .iter()
                .map(ConstArray::heap_bytes)
                .sum::<usize>()
            + core::mem::size_of_val(&*self.class_defs)
            + self
                .class_defs
                .iter()
                .map(ClassDef::heap_bytes)
                .sum::<usize>()
            + core::mem::size_of_val(&*self.span_index)
    }
}

impl ChunkBody {
    #[inline]
    pub fn ic_atoms(&self) -> &[Atom] {
        &self.ic_atoms
    }

    #[inline]
    pub(crate) fn ic_count(&self) -> usize {
        if self.ics.is_empty() {
            self.ic_atoms.len()
        } else {
            self.ics.len()
        }
    }

    /// Materializes inline cache slots from `ic_atoms` on the function's first entry.
    /// Frees `ic_atoms` once `ics` exists so running functions never keep both lists.
    pub(crate) fn warm_ics(&mut self) {
        if self.ic_atoms.is_empty() {
            return;
        }
        debug_assert!(self.ics.is_empty());
        let atoms = core::mem::take(&mut self.ic_atoms);
        self.ics = atoms.iter().copied().map(InlineCache::new).collect();
    }

    pub fn ic_atom(&self, index: usize) -> Option<Atom> {
        if self.ics.is_empty() {
            self.ic_atoms.get(index).copied()
        } else {
            self.ics.get(index).map(|ic| ic.atom)
        }
    }

    pub fn ic_len(&self) -> usize {
        if self.ics.is_empty() {
            self.ic_atoms.len()
        } else {
            self.ics.len()
        }
    }

    #[inline]
    pub fn atoms(&self) -> &[Atom] {
        self.cold.as_deref().map_or(&[], |cold| &cold.atoms)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn atoms_mut(&mut self) -> &mut Vec<Atom> {
        &mut self.cold.get_or_insert_with(Default::default).atoms
    }

    #[inline]
    pub fn handlers(&self) -> &[ExceptionHandler] {
        self.cold.as_deref().map_or(&[], |cold| &cold.handlers)
    }

    #[inline]
    pub(crate) fn handlers_mut(&mut self) -> &mut [ExceptionHandler] {
        self.cold
            .as_deref_mut()
            .map_or(&mut [], |cold| &mut cold.handlers)
    }

    #[inline]
    pub fn child_chunks(&self) -> &[ChunkId] {
        self.cold.as_deref().map_or(&[], |cold| &cold.child_chunks)
    }

    #[inline]
    pub fn const_arrays(&self) -> &[ConstArray] {
        self.cold.as_deref().map_or(&[], |cold| &cold.const_arrays)
    }

    #[inline]
    pub(crate) fn const_arrays_mut(&mut self) -> &mut [ConstArray] {
        self.cold
            .as_deref_mut()
            .map_or(&mut [], |cold| &mut cold.const_arrays)
    }

    #[inline]
    pub(crate) fn class_defs(&self) -> &[ClassDef] {
        self.cold.as_deref().map_or(&[], |cold| &cold.class_defs)
    }

    #[inline]
    pub(crate) fn class_defs_mut(&mut self) -> &mut [ClassDef] {
        self.cold
            .as_deref_mut()
            .map_or(&mut [], |cold| &mut cold.class_defs)
    }

    pub(crate) fn set_class_defs(&mut self, class_defs: Box<[ClassDef]>) {
        if !class_defs.is_empty() {
            self.cold.get_or_insert_with(Default::default).class_defs = class_defs;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.class_defs = Box::default();
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }

    pub(crate) fn referenced_atoms(&self) -> impl Iterator<Item = Atom> + '_ {
        [self.name, self.inferred_name]
            .into_iter()
            .chain(self.atoms().iter().copied())
            .chain(self.ic_atoms.iter().copied())
            .chain(self.ics.iter().map(|ic| ic.atom))
            .chain(self.class_defs().iter().flat_map(ClassDef::atoms))
    }

    #[inline]
    pub(crate) fn span_index(&self) -> &[Checkpoint] {
        self.cold.as_deref().map_or(&[], |cold| &cold.span_index)
    }

    #[inline]
    pub(crate) fn body_start(&self) -> u32 {
        self.cold.as_deref().map_or(0, |cold| cold.body_start)
    }

    #[inline]
    pub fn span_at(&self, word: usize) -> Option<Span> {
        self.spans.get_indexed(self.span_index(), word)
    }

    #[inline]
    pub fn span_bytes(&self) -> usize {
        self.spans.bytes() + core::mem::size_of_val(self.span_index())
    }

    pub(crate) fn set_spans(&mut self, spans: &[Span]) {
        let (table, index) = SpanTable::pack_indexed(spans);
        self.spans = table;
        if !index.is_empty() {
            self.cold.get_or_insert_with(Default::default).span_index = index;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.span_index = Box::default();
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }

    pub(crate) fn pack_cold(
        atoms: Vec<Atom>,
        handlers: Box<[ExceptionHandler]>,
        child_chunks: Vec<ChunkId>,
        const_arrays: Box<[ConstArray]>,
        span_index: Box<[Checkpoint]>,
        body_start: u32,
    ) -> Option<Box<ChunkCold>> {
        let cold = ChunkCold {
            atoms,
            handlers,
            child_chunks,
            const_arrays,
            class_defs: Box::default(),
            span_index,
            body_start,
        };
        (!cold.is_empty()).then(|| Box::new(cold))
    }

    #[cfg(test)]
    pub(crate) fn set_handlers(&mut self, handlers: Box<[ExceptionHandler]>) {
        if !handlers.is_empty() {
            self.cold.get_or_insert_with(Default::default).handlers = handlers;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_child_chunks(&mut self, child_chunks: Vec<ChunkId>) {
        if !child_chunks.is_empty() {
            self.cold.get_or_insert_with(Default::default).child_chunks = child_chunks;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_const_arrays(&mut self, const_arrays: Box<[ConstArray]>) {
        if !const_arrays.is_empty() {
            self.cold.get_or_insert_with(Default::default).const_arrays = const_arrays;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.const_arrays = Box::default();
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn set_body_start(&mut self, body_start: u32) {
        if body_start != 0 {
            self.cold.get_or_insert_with(Default::default).body_start = body_start;
        } else if let Some(cold) = self.cold.as_deref_mut() {
            cold.body_start = 0;
            if cold.is_empty() {
                self.cold = None;
            }
        }
    }
}

#[cfg(test)]
#[path = "cold_tests.rs"]
mod tests;
