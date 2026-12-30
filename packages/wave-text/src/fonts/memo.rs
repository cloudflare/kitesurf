// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Cached style and metrics answers kept for one registry generation.

use std::sync::{Mutex, MutexGuard, PoisonError};

use super::{FontId, FontMetrics, FontRegistry, ResolvedFont};

const STYLE_SLOTS: usize = 256;
const METRIC_SLOTS: usize = 256;

/// One cached style-only font answer.
#[derive(Clone, Copy, Debug, Default)]
struct StyleSlot {
    key: u64,
    valid: bool,
    found: Option<ResolvedFont>,
}

/// One cached metrics answer.
#[derive(Clone, Copy, Debug, Default)]
struct MetricSlot {
    id: u32,
    size: u32,
    valid: bool,
    metrics: Option<FontMetrics>,
}

/// Answers of style-only font lookups and metrics, valid for one registry generation.
#[derive(Debug, Default)]
pub(super) struct LookupMemo {
    generation: u32,
    fonts: usize,
    styles: Vec<StyleSlot>,
    metrics: Vec<MetricSlot>,
}

impl LookupMemo {
    pub(super) fn at_generation(&mut self, generation: u32, fonts: usize) -> &mut Self {
        if self.generation != generation || self.fonts != fonts {
            self.generation = generation;
            self.fonts = fonts;
            self.styles.clear();
            self.metrics.clear();
        }
        if self.styles.is_empty() {
            self.styles.resize(STYLE_SLOTS, StyleSlot::default());
        }
        if self.metrics.is_empty() {
            self.metrics.resize(METRIC_SLOTS, MetricSlot::default());
        }
        self
    }
}

/// The lookup memo of one registry. A clone gets its own, so two registries share no answer.
#[derive(Debug, Default)]
pub(super) struct SharedLookup(Mutex<LookupMemo>);

impl Clone for SharedLookup {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl SharedLookup {
    pub(super) fn lock(&self) -> MutexGuard<'_, LookupMemo> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl FontRegistry {
    /// Resolve a style's own font, with no text or language, keeping the answer for this
    /// generation. `resolve` runs on a miss.
    pub fn cached_style_font(
        &self,
        style_key: u64,
        resolve: impl FnOnce() -> Option<ResolvedFont>,
    ) -> Option<ResolvedFont> {
        let mut memo = self.lookup.lock();
        let memo = memo.at_generation(self.generation, self.len());
        let index = ((style_key as usize) ^ ((style_key >> 32) as usize)) & (STYLE_SLOTS - 1);
        let slot = &mut memo.styles[index];
        if slot.valid && slot.key == style_key {
            return slot.found;
        }
        let found = resolve();
        *slot = StyleSlot {
            key: style_key,
            valid: true,
            found,
        };
        found
    }

    /// Compute pixel-scaled metrics for a registered face, keeping the answer for this generation.
    #[inline]
    pub fn metrics(&self, id: FontId, font_size_px: f32) -> Option<FontMetrics> {
        let (face, size) = (FontId::index(id), font_size_px.to_bits());
        let index =
            ((face as usize).wrapping_mul(0x9e37_79b9) ^ (size as usize >> 3)) & (METRIC_SLOTS - 1);
        let mut memo = self.lookup.lock();
        let memo = memo.at_generation(self.generation, self.len());
        let slot = &mut memo.metrics[index];
        if slot.valid && slot.id == face && slot.size == size {
            return slot.metrics;
        }
        let metrics = self.compute_metrics(id, font_size_px);
        *slot = MetricSlot {
            id: face,
            size,
            valid: true,
            metrics,
        };
        metrics
    }
}
