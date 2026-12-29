// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font metrics for Sand's font-relative units from the shared Wave font registry.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;

use sand::cascade::apply::parse::{family_name, generic_family};
use sand::computed::{FontStyle as SandFontStyle, GenericFamily as SandGenericFamily};
pub use sand::dom::{FontMetrics, FontRelativeMetrics, FontRequest};
use wave_text::fonts::{FontId, FontRegistry, FontStyle, GenericFamily};

#[derive(Default)]
struct MetricsCache {
    generation: Option<u32>,
    by_id: HashMap<FontId, FontRelativeMetrics>,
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
    }
}

impl FontMetrics for WaveFontMetrics<'_> {
    fn relative_metrics(&self, font: FontRequest<'_>) -> FontRelativeMetrics {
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
        let registry = self.registry;
        let Some(id) = registry.resolve(&refs, generic, weight, style, Some('0')) else {
            return FontRelativeMetrics::default();
        };
        cached_metrics(registry, id).unwrap_or_default()
    }
}

fn cached_metrics(registry: &FontRegistry, id: FontId) -> Option<FontRelativeMetrics> {
    let generation = registry.generation();
    let cached = CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.generation != Some(generation) {
            cache.generation = Some(generation);
            cache.by_id.clear();
        }
        cache.by_id.get(&id).copied()
    });
    if cached.is_some() {
        return cached;
    }
    let metrics = registry.metrics(id, 1.0)?;
    let fallback = FontRelativeMetrics::default();
    let entry = FontRelativeMetrics {
        ch: registry.char_advance_per_em(id, '0').unwrap_or(fallback.ch),
        ex: metrics.x_height,
        cap: metrics.cap_height,
        ic: registry
            .char_advance_per_em(id, '水')
            .unwrap_or(fallback.ic),
        line_height: metrics.ascent + metrics.descent + metrics.line_gap,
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
mod tests {
    use super::*;

    #[test]
    fn default_metrics_keep_todays_ratios() {
        use sand::computed::{FontStyle, WritingMode};
        let request = FontRequest {
            families: &[],
            size: 16.0,
            weight: 400.0,
            stretch: 100.0,
            style: FontStyle::Normal,
            writing_mode: WritingMode::HorizontalTb,
        };
        let metrics = sand::dom::DefaultFontMetrics.relative_metrics(request);
        assert_eq!(metrics, FontRelativeMetrics::default());
    }
}
