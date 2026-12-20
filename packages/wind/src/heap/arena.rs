// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! One-based slot arena with free-list reuse shared by all data arenas.

use core::num::NonZeroU32;

/// One-based slot arena for GC-managed data with free-list reuse.
#[derive(Clone, Debug)]
pub struct Arena<T> {
    slots: Vec<Option<T>>,
    free: Vec<u32>,
    live: usize,
}

impl<T> Default for Arena<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> Arena<T> {
    /// Creates an arena with reserved slot zero.
    pub fn new() -> Self {
        Self {
            slots: vec![None],
            free: Vec::new(),
            live: 0,
        }
    }

    /// Allocates a slot and returns its one-based raw index.
    pub fn alloc_raw(&mut self, value: T) -> u32 {
        if let Some(raw) = self.free.pop()
            && let Some(slot) = self.slots.get_mut(raw as usize)
        {
            *slot = Some(value);
            self.live += 1;
            return raw;
        }
        self.slots.push(Some(value));
        self.live += 1;
        (self.slots.len() - 1) as u32
    }

    /// Allocates a slot and returns its nonzero one-based index.
    pub fn alloc_id(&mut self, value: T) -> NonZeroU32 {
        let raw = self.alloc_raw(value);
        NonZeroU32::new(raw).expect("arena slots are one-based")
    }

    /// Borrows the live slot at `raw`.
    #[inline]
    pub fn get_raw(&self, raw: u32) -> Option<&T> {
        self.slots.get(raw as usize)?.as_ref()
    }

    /// Mutably borrows the live slot at `raw`.
    #[inline]
    pub fn get_raw_mut(&mut self, raw: u32) -> Option<&mut T> {
        self.slots.get_mut(raw as usize)?.as_mut()
    }

    /// Frees the live slot at `raw` and returns its value.
    pub fn free_raw(&mut self, raw: u32) -> Option<T> {
        let slot = self.slots.get_mut(raw as usize)?;
        let value = slot.take()?;
        self.live = self.live.saturating_sub(1);
        self.free.push(raw);
        Some(value)
    }

    /// Returns the number of allocated slot entries including slot zero.
    #[inline]
    pub fn slots_len(&self) -> u32 {
        self.slots.len() as u32
    }

    /// Returns the number of live slots.
    #[inline]
    pub fn live_len(&self) -> usize {
        self.live
    }

    /// Returns `true` when no slots are live.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.live == 0
    }

    /// Iterates live slots with their raw indices.
    pub fn iter_live(&self) -> impl Iterator<Item = (u32, &T)> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(raw, slot)| slot.as_ref().map(|value| (raw as u32, value)))
    }

    /// Mutably iterates live slots with their raw indices.
    pub fn iter_live_mut(&mut self) -> impl Iterator<Item = (u32, &mut T)> {
        self.slots
            .iter_mut()
            .enumerate()
            .filter_map(|(raw, slot)| slot.as_mut().map(|value| (raw as u32, value)))
    }
}
