// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Immutable scope snapshots, shared restored views, and snapshot build accounting.

use alloc::sync::Arc;
use alloc::boxed::Box;
#[cfg(test)]
use std::thread_local;

use crate::collections::FxHashMap;

use crate::atom::Atom;
use super::{Binding, SCOPE_INDEX_THRESHOLD, ScopeFrame, retains_binding};

#[cfg(test)]
use std::cell::Cell;

#[derive(Clone, Debug)]
pub(crate) struct ScopeSnapshot {
    pub bindings: Box<[Binding]>,
    pub atom_mask: u64,
    pub index: Option<Box<FxHashMap<Atom, u32>>>,
    pub start_reg: u8,
    pub wide_start: u16,
    pub simple_catch: bool,
    pub own_vars: bool,
}

impl ScopeSnapshot {
    #[inline]
    pub(crate) fn find(&self, atom: Atom) -> Option<Binding> {
        if let Some(index) = &self.index {
            return index
                .get(&atom)
                .and_then(|&slot| self.bindings.get(slot as usize))
                .copied();
        }
        self.bindings.iter().find(|b| b.atom == atom).copied()
    }
}

#[derive(Clone, Debug)]
pub(super) struct SharedScope {
    snap: Arc<ScopeSnapshot>,
    owner: usize,
    shift: i64,
    origin: i64,
}

impl SharedScope {
    #[inline]
    fn adjust(&self, mut binding: Binding) -> Binding {
        binding.owner = self.owner;
        let shifted = if binding.init_pos > 0 {
            (i64::from(binding.init_pos) + self.shift).clamp(0, i64::from(u32::MAX))
        } else {
            0
        };
        let relative = shifted - self.origin;
        binding.init_pos = if relative <= 0 {
            0
        } else {
            relative.min(i64::from(u32::MAX)) as u32
        };
        binding
    }

    #[inline]
    fn find(&self, atom: Atom) -> Option<Binding> {
        self.snap.find(atom).map(|b| self.adjust(b))
    }
}

#[derive(Clone, Debug)]
pub(super) enum ScopeCache {
    Cached(Arc<ScopeSnapshot>),
    Shared(SharedScope),
}

#[cfg(test)]
thread_local! {
    static SCOPE_BUILDS: Cell<u64> = const { Cell::new(0) };
    static COPIED_BINDINGS: Cell<u64> = const { Cell::new(0) };
}

#[cfg(test)]
pub(crate) fn reset_snapshot_counts() {
    SCOPE_BUILDS.with(|cell| cell.set(0));
    COPIED_BINDINGS.with(|cell| cell.set(0));
}

#[cfg(test)]
pub(crate) fn snapshot_counts() -> (u64, u64) {
    (
        SCOPE_BUILDS.with(Cell::get),
        COPIED_BINDINGS.with(Cell::get),
    )
}

impl ScopeFrame {
    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn from_shared(
        snap: Arc<ScopeSnapshot>,
        owner: usize,
        shift: i64,
        origin: i64,
    ) -> Self {
        let mut frame = ScopeFrame::new(snap.start_reg, snap.wide_start);
        frame.atom_mask = snap.atom_mask;
        frame.simple_catch = snap.simple_catch;
        frame.own_vars = snap.own_vars;
        frame.cache = Some(Box::new(ScopeCache::Shared(SharedScope {
            snap,
            owner,
            shift,
            origin,
        })));
        frame
    }

    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn shared_snapshot(&mut self) -> Arc<ScopeSnapshot> {
        if let Some(shared) = self.shared_arc() {
            return Arc::clone(shared);
        }
        if let Some(cache) = self.cache.as_deref() {
            match cache {
                ScopeCache::Shared(_) => unreachable!(),
                ScopeCache::Cached(cached) => {
                    #[cfg(test)]
                    {
                        let fresh = self.build_snapshot_unchecked();
                        assert_eq!(fresh.bindings, cached.bindings);
                        assert_eq!(fresh.start_reg, cached.start_reg);
                        assert_eq!(fresh.wide_start, cached.wide_start);
                        assert_eq!(fresh.simple_catch, cached.simple_catch);
                        assert_eq!(fresh.own_vars, cached.own_vars);
                    }
                    return Arc::clone(cached);
                }
            }
        }
        let snap = Arc::new(self.build_snapshot());
        self.cache = Some(Box::new(ScopeCache::Cached(Arc::clone(&snap))));
        snap
    }

    pub(crate) fn build_snapshot_unchecked(&self) -> ScopeSnapshot {
        let bindings: Box<[Binding]> = self
            .bindings
            .iter()
            .copied()
            .filter(retains_binding)
            .map(|b| Binding {
                captured: false,
                ..b
            })
            .collect();
        let mut atom_mask = 0u64;
        for binding in bindings.iter() {
            atom_mask |= 1u64 << (binding.atom.0 & 63);
        }
        let index = if bindings.len() > SCOPE_INDEX_THRESHOLD {
            let mut map: FxHashMap<Atom, u32> = FxHashMap::default();
            map.reserve(bindings.len() * 2);
            for (i, binding) in bindings.iter().enumerate() {
                map.entry(binding.atom).or_insert(i as u32);
            }
            Some(Box::new(map))
        } else {
            None
        };
        ScopeSnapshot {
            bindings,
            atom_mask,
            index,
            start_reg: self.start_reg,
            wide_start: self.wide_start,
            simple_catch: self.simple_catch,
            own_vars: self.own_vars,
        }
    }

    fn build_snapshot(&self) -> ScopeSnapshot {
        let snap = self.build_snapshot_unchecked();
        #[cfg(test)]
        {
            SCOPE_BUILDS.with(|cell| cell.set(cell.get() + 1));
            COPIED_BINDINGS.with(|cell| cell.set(cell.get() + snap.bindings.len() as u64));
        }
        snap
    }

    #[inline]
    pub(crate) fn is_shared(&self) -> bool {
        matches!(self.cache.as_deref(), Some(ScopeCache::Shared(_)))
    }

    pub(crate) fn shared_arc(&self) -> Option<&Arc<ScopeSnapshot>> {
        match self.cache.as_deref() {
            Some(ScopeCache::Shared(shared)) => Some(&shared.snap),
            _ => None,
        }
    }

    pub(crate) fn owned_bindings(&self) -> &[Binding] {
        &self.bindings
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(crate) fn len(&self) -> usize {
        match self.cache.as_deref() {
            Some(ScopeCache::Shared(shared)) => shared.snap.bindings.len(),
            _ => self.bindings.len(),
        }
    }

    pub(crate) fn for_each_binding(&self, mut f: impl FnMut(Binding)) {
        if let Some(ScopeCache::Shared(shared)) = self.cache.as_deref() {
            for &binding in shared.snap.bindings.iter() {
                f(shared.adjust(binding));
            }
        } else {
            for &binding in &self.bindings {
                f(binding);
            }
        }
    }

    #[inline(always)]
    pub(crate) fn find_owned_ref(&self, atom: Atom) -> Option<&Binding> {
        if self.atom_mask & (1u64 << (atom.0 & 63)) == 0 {
            return None;
        }
        self.find_owned_hit(atom)
    }

    #[inline(never)]
    fn find_owned_hit(&self, atom: Atom) -> Option<&Binding> {
        if let Some(index) = &self.index {
            return index
                .get(&atom)
                .and_then(|&slot| self.bindings.get(slot as usize));
        }
        let pos = self.atoms.iter().position(|&entry| entry == atom)?;
        self.bindings.get(pos)
    }

    #[inline(always)]
    pub(crate) fn find(&self, atom: Atom) -> Option<Binding> {
        if self.atom_mask & (1u64 << (atom.0 & 63)) == 0 {
            return None;
        }
        self.find_hit(atom)
    }

    #[inline(never)]
    fn find_hit(&self, atom: Atom) -> Option<Binding> {
        if let Some(ScopeCache::Shared(shared)) = self.cache.as_deref() {
            return shared.find(atom);
        }
        self.find_owned_hit(atom).copied()
    }

    pub(crate) fn mark_captured(&mut self, id: u32) -> bool {
        if let Some(ScopeCache::Shared(shared)) = self.cache.as_deref() {
            return shared.snap.bindings.iter().any(|b| b.id == id);
        }
        let slot = if let Some(ids) = &self.ids {
            ids.get(&id).copied()
        } else {
            self.find_id_slow(id)
        };
        let Some(slot) = slot else { return false };
        let Some(binding) = self.bindings.get_mut(slot as usize) else {
            return false;
        };
        binding.captured = true;
        true
    }
}
