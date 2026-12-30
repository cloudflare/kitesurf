// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font metrics for Sand's font-relative units from the shared Wave font registry.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use sand::cascade::apply::parse::{family_name, generic_family};
use sand::computed::{
    ComputedBox, FontStyle as SandFontStyle, GenericFamily as SandGenericFamily, StylePool,
};
pub use sand::dom::{FontMetrics, FontRelativeMetrics, FontRequest};
pub use sand::properties::ext::fonts::{font_size_adjust_value, SizeAdjustMetric};
use wave_text::fonts::{FontId, FontRegistry, FontStyle, GenericFamily};

#[derive(Clone, Copy)]
struct CachedMetrics {
    metrics: FontRelativeMetrics,
    ascent: f32,
    descent: f32,
    line_gap: f32,
}

#[derive(Default)]
struct MetricsCache {
    identity: Option<(usize, u32)>,
    by_id: HashMap<FontId, CachedMetrics>,
}

thread_local! {
    static CACHE: RefCell<MetricsCache> = RefCell::new(MetricsCache::default());
    static USED: Cell<bool> = const { Cell::new(false) };
}

/// Whether Sand font-relative units read the real font since the last call, clearing the flag.
pub fn take_sand_font_metrics_used() -> bool {
    USED.with(|used| used.replace(false))
}

/// Font metrics backed by a borrowed shared Wave font registry.
#[derive(Clone, Copy, Debug)]
pub struct WaveFontMetrics<'a> {
    registry: &'a FontRegistry,
}

impl<'a> WaveFontMetrics<'a> {
    /// Reads font metrics from `registry`.
    pub fn new(registry: &'a FontRegistry) -> Self {
        Self { registry }
    }
}

fn map_font_style(style: SandFontStyle) -> FontStyle {
    match style.as_str() {
        "normal" => FontStyle::Normal,
        "italic" => FontStyle::Italic,
        _ => FontStyle::Oblique(style.degrees()),
    }
}

fn map_generic_family(generic: SandGenericFamily) -> GenericFamily {
    use SandGenericFamily as G;
    match generic {
        G::Serif => GenericFamily::Serif,
        G::SansSerif => GenericFamily::SansSerif,
        G::Monospace => GenericFamily::Monospace,
        G::Cursive => GenericFamily::Cursive,
        G::Fantasy => GenericFamily::Fantasy,
        G::SystemUi => GenericFamily::SystemUi,
        G::Emoji => GenericFamily::Emoji,
    }
}

impl FontMetrics for WaveFontMetrics<'_> {
    fn relative_metrics(&self, font: FontRequest<'_>) -> FontRelativeMetrics {
        relative_metrics(self.registry, font)
    }
}

fn relative_metrics(registry: &FontRegistry, font: FontRequest<'_>) -> FontRelativeMetrics {
    USED.with(|used| used.set(true));
    let mut generic = GenericFamily::Serif;
    let mut has_generic = false;
    let mut families = Vec::with_capacity(font.families.len());
    for entry in font.families {
        let Some(found) = generic_family(entry) else {
            families.push(family_name(entry));
            continue;
        };
        if !has_generic {
            generic = map_generic_family(found);
            has_generic = true;
        }
    }
    let refs: Vec<&str> = families.iter().map(|name| &**name).collect();
    let style = map_font_style(font.style);
    let weight = font.weight;
    let Some(id) = registry.resolve(&refs, generic, weight, style, Some('0')) else {
        return FontRelativeMetrics::default();
    };
    let Some(cached) = cached_metrics(registry, id) else {
        return FontRelativeMetrics::default();
    };
    let mut metrics = cached.metrics;
    let size = font.size;
    if size.is_finite() && size > 0.0 {
        // Chrome rounds ascent, descent and line gap to whole pixels at the used size.
        let round = |ratio: f32| (ratio * size).round();
        metrics.line_height =
            (round(cached.ascent) + round(cached.descent) + round(cached.line_gap)) / size;
    }
    metrics
}

/// Ratio of the first available font's metric to the em, for `metric`.
pub fn metric_ratio(
    pool: &StylePool,
    boxed: &ComputedBox,
    metric: SizeAdjustMetric,
    registry: Option<&FontRegistry>,
) -> f32 {
    let stored = pool.font_families(boxed.font_family);
    let mut families: Vec<&str> = stored.iter().map(String::as_str).collect();
    if families.is_empty() {
        families.push(boxed.generic_family.as_str());
    }
    let request = FontRequest {
        families: &families,
        size: boxed.font_size,
        weight: boxed.font_weight,
        stretch: 100.0,
        style: boxed.font_style,
        writing_mode: boxed.writing_mode,
    };
    let metrics = match registry {
        Some(registry) => relative_metrics(registry, request),
        None => FontRelativeMetrics::default(),
    };
    match metric {
        SizeAdjustMetric::ExHeight => metrics.ex,
        SizeAdjustMetric::CapHeight => metrics.cap,
        SizeAdjustMetric::ChWidth => metrics.ch,
        SizeAdjustMetric::IcWidth | SizeAdjustMetric::IcHeight => metrics.ic,
    }
}

fn cached_metrics(registry: &FontRegistry, id: FontId) -> Option<CachedMetrics> {
    let identity = (
        registry as *const FontRegistry as usize,
        registry.generation(),
    );
    let cached = CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.identity != Some(identity) {
            cache.identity = Some(identity);
            cache.by_id.clear();
        }
        cache.by_id.get(&id).copied()
    });
    if cached.is_some() {
        return cached;
    }
    let metrics = registry.metrics(id, 1.0)?;
    let fallback = FontRelativeMetrics::default();
    let entry = CachedMetrics {
        metrics: FontRelativeMetrics {
            ch: registry.char_advance_per_em(id, '0').unwrap_or(fallback.ch),
            ex: metrics.x_height,
            cap: metrics.cap_height,
            ic: registry
                .char_advance_per_em(id, '水')
                .unwrap_or(fallback.ic),
            line_height: metrics.ascent + metrics.descent + metrics.line_gap,
        },
        ascent: metrics.ascent,
        descent: metrics.descent,
        line_gap: metrics.line_gap,
    };
    CACHE.with(|cache| {
        cache.borrow_mut().by_id.insert(id, entry);
    });
    Some(entry)
}

/// Whether either font metrics hook read the real font since the last call.
pub fn take_any_font_metrics_used(take_stylo: impl FnOnce() -> bool) -> bool {
    take_stylo() | take_sand_font_metrics_used()
}

#[cfg(test)]
mod tests;
