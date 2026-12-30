// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![forbid(unsafe_code)]

//! Text fonts, BiDi/segmentation, HarfRust shaping, and eviction.

mod ascii_shape;
pub mod bidi_segment;
#[cfg(not(target_arch = "wasm32"))]
pub mod eviction;
pub mod first_letter;
pub mod font_choice;
pub mod fonts;
pub mod line_dictionary;
mod set_assoc_cache;
pub mod shape;

use std::mem::size_of;
use std::num::NonZeroU32;

use fonts::FontRegistry;
use shape::Shaper;

const _: () = assert!(size_of::<TextRunId>() == 4);
const _: () = assert!(size_of::<Option<TextRunId>>() == 4);
const _: () = assert!(size_of::<BreakSummary>() <= 48);
const _: () = assert!(size_of::<bidi_segment::BreakOpportunity>() <= 8);

/// Identifier of a shaped text run.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TextRunId(NonZeroU32);

impl TextRunId {
    /// Build an id from a zero-based arena index.
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }

    /// Return the zero-based arena index.
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }

    /// Return the raw non-zero identifier value.
    pub fn raw(self) -> u32 {
        self.0.get()
    }
}

/// Compact metrics retained for an evicted inline text run.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BreakSummary {
    pub min_content: f32,
    pub max_content: f32,
    pub first_line_indent: f32,
    pub line_height: f32,
    pub baseline_offset: f32,
    pub ascent: f32,
    pub descent: f32,
    pub text_len: u32,
    pub line_count: u32,
    pub flags: u32,
    pub unsafe_edge_hash: u64,
}

/// Policy controlling when offscreen text runs drop shaped state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EvictionPolicy {
    pub viewport_multiplier: f32,
    pub pinned: bool,
}

impl Default for EvictionPolicy {
    fn default() -> Self {
        Self {
            viewport_multiplier: 2.0,
            pinned: false,
        }
    }
}

impl EvictionPolicy {
    /// Whether content at `distance_px` should be evicted.
    pub fn should_evict(&self, distance_px: f32, viewport_height_px: f32) -> bool {
        if self.pinned || viewport_height_px <= 0.0 {
            return false;
        }
        distance_px > self.viewport_multiplier * viewport_height_px
    }
}

/// Text layout context owning fonts, shaper cache, and eviction policy.
#[derive(Debug, Default)]
pub struct TextContext {
    pub fonts: FontRegistry,
    pub shaper: Shaper,
    pub font_choices: font_choice::FontChoices,
    policy: EvictionPolicy,
}

impl TextContext {
    /// Create a context with the default eviction policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Return the active eviction policy.
    pub fn policy(&self) -> EvictionPolicy {
        self.policy
    }

    /// Replace the active eviction policy.
    pub fn set_policy(&mut self, policy: EvictionPolicy) {
        self.policy = policy;
    }

    /// Release transient shaping scratch storage and word cache.
    pub fn release_scratch(&mut self) {
        self.shaper.release_scratch();
    }
}

#[cfg(test)]
mod tests;
