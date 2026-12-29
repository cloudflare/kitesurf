// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font tables parsed on first use, glyph geometry and pixel metrics.

use std::sync::OnceLock;

use linebender_resource_handle::Blob;
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::metrics::{GlyphMetrics, Metrics};
use skrifa::raw::TableProvider;
use skrifa::{FontRef, GlyphId, MetadataProvider};

use crate::ascii_shape::{ASCII_COUNT, ASCII_MAX, ASCII_MIN};

use super::{FontId, FontMetrics, FontRegistry};

const FALLBACK_UNITS_PER_EM: u16 = 1000;

/// Tables parsed on first use of a face, not when it is registered.
#[derive(Clone, Debug)]
pub(super) struct FaceTables {
    pub(super) ascii_mask: [u64; 2],
    em_ascender: i16,
    em_descender: i16,
    pub(super) unit_metrics: FontMetrics,
    ascii_advances: OnceLock<Box<[f32; ASCII_COUNT]>>,
}

impl FaceTables {
    pub(super) fn parse(blob: &Blob<u8>, face_index: u32) -> Self {
        let Ok(font) = FontRef::from_index(blob.data(), face_index) else {
            return Self {
                ascii_mask: [0; 2],
                em_ascender: 0,
                em_descender: 0,
                unit_metrics: FontRegistry::fallback_metrics(1.0),
                ascii_advances: OnceLock::new(),
            };
        };
        let (em_ascender, em_descender) = em_box_units(&font);
        Self {
            ascii_mask: ascii_coverage_mask(&font),
            em_ascender,
            em_descender,
            unit_metrics: unit_metrics_for(&font),
            ascii_advances: OnceLock::new(),
        }
    }

    pub(super) fn advance_per_em(&self, blob: &Blob<u8>, face_index: u32, ch: char) -> Option<f32> {
        let ascii = u8::try_from(ch)
            .ok()
            .filter(|byte| (ASCII_MIN..=ASCII_MAX).contains(byte));
        let Some(byte) = ascii else {
            return advance_per_em_from_blob(blob, face_index, ch);
        };
        let advances = self
            .ascii_advances
            .get_or_init(|| Box::new(ascii_advances_for(blob, face_index)));
        let advance = advances[usize::from(byte - ASCII_MIN)];
        (advance > 0.0).then_some(advance)
    }
}

fn ascii_advances_for(blob: &Blob<u8>, face_index: u32) -> [f32; ASCII_COUNT] {
    let mut advances = [0.0; ASCII_COUNT];
    let Ok(font) = FontRef::from_index(blob.data(), face_index) else {
        return advances;
    };
    let upem = Metrics::new(&font, Size::unscaled(), LocationRef::default()).units_per_em;
    if upem == 0 {
        return advances;
    }
    let metrics = GlyphMetrics::new(&font, Size::unscaled(), LocationRef::default());
    let charmap = font.charmap();
    for byte in ASCII_MIN..=ASCII_MAX {
        let Some(glyph_id) = charmap.map(char::from(byte)) else {
            continue;
        };
        let Some(advance) = metrics.advance_width(glyph_id) else {
            continue;
        };
        if advance > 0.0 {
            advances[usize::from(byte - ASCII_MIN)] = advance / f32::from(upem);
        }
    }
    advances
}

fn advance_per_em_from_blob(blob: &Blob<u8>, face_index: u32, ch: char) -> Option<f32> {
    let font = FontRef::from_index(blob.data(), face_index).ok()?;
    let glyph_id = font.charmap().map(ch)?;
    let metrics = GlyphMetrics::new(&font, Size::unscaled(), LocationRef::default());
    let advance = metrics.advance_width(glyph_id)?;
    let upem = Metrics::new(&font, Size::unscaled(), LocationRef::default()).units_per_em;
    if upem == 0 || advance <= 0.0 {
        return None;
    }
    Some(advance / f32::from(upem))
}

impl FontRegistry {
    /// Resolve normalized variation coordinates for weight and optical size.
    pub fn normalized_coords(
        &self,
        font_id: FontId,
        weight: f32,
        optical_size: Option<f32>,
    ) -> Vec<i16> {
        let Some(face) = self.active_font(font_id) else {
            return Vec::new();
        };
        let Ok(font) = FontRef::from_index(face.blob.data(), face.face_index) else {
            return Vec::new();
        };
        let mut settings: Vec<(&str, f32)> = Vec::new();
        if weight.is_finite() {
            settings.push(("wght", weight));
        }
        if let Some(opsz) = optical_size.filter(|value| value.is_finite()) {
            settings.push(("opsz", opsz));
        }
        font.axes()
            .location(settings)
            .coords()
            .iter()
            .map(|coord| coord.to_bits())
            .collect()
    }

    /// Return glyph ink bounds as `[x_min, y_min, x_max, y_max]` in pixels.
    pub fn glyph_ink_bounds(
        &self,
        font_id: FontId,
        glyph_id: u32,
        font_size_px: f32,
        coords: &[i16],
    ) -> Option<[f32; 4]> {
        let face = self.active_font(font_id)?;
        let font = FontRef::from_index(face.blob.data(), face.face_index).ok()?;
        let normalized = normalized_location(coords);
        let size = Size::new(sanitize_size(font_size_px));
        let metrics = GlyphMetrics::new(&font, size, LocationRef::new(&normalized));
        let bounds = metrics.bounds(GlyphId::new(glyph_id))?;
        Some([bounds.x_min, bounds.y_min, bounds.x_max, bounds.y_max])
    }

    /// Like `glyph_ink_bounds`, but all zero for a blank glyph, and the box of the whole font where
    /// a trusted face has no outlines. `None` means that nothing tells how far the glyph reaches,
    /// because the font can draw it as a picture.
    pub fn glyph_extent(
        &self,
        font_id: FontId,
        glyph_id: u32,
        font_size_px: f32,
        coords: &[i16],
    ) -> Option<[f32; 4]> {
        let face = self.active_font(font_id)?;
        let font = FontRef::from_index(face.blob.data(), face.face_index).ok()?;
        let has_pictures =
            font.colr().is_ok() || font.cbdt().is_ok() || font.sbix().is_ok() || font.svg().is_ok();
        if has_pictures {
            return None;
        }
        if font.outline_glyphs().get(GlyphId::new(glyph_id)).is_none() {
            let is_default = coords.iter().all(|&coord| coord == 0);
            return (face.has_trusted_box && is_default)
                .then(|| font_box_without_outlines(&font, glyph_id, font_size_px))
                .flatten();
        }
        let bounds = self.glyph_ink_bounds(font_id, glyph_id, font_size_px, coords);
        Some(bounds.unwrap_or_default())
    }

    /// Return one glyph's pixel advance width with variation coordinates.
    pub fn glyph_advance(
        &self,
        font_id: FontId,
        glyph_id: u32,
        font_size_px: f32,
        coords: &[i16],
    ) -> Option<f32> {
        let face = self.active_font(font_id)?;
        let font = FontRef::from_index(face.blob.data(), face.face_index).ok()?;
        let normalized = normalized_location(coords);
        let size = Size::new(sanitize_size(font_size_px));
        let metrics = GlyphMetrics::new(&font, size, LocationRef::new(&normalized));
        metrics.advance_width(GlyphId::new(glyph_id))
    }

    /// Em box of a registered face at `font_size_px`: ascent and descent in pixels.
    pub fn em_box(&self, id: FontId, font_size: f32) -> (f32, f32) {
        let size = sanitize_size(font_size);
        let span = self
            .active_font(id)
            .map(|font| {
                let tables = font.tables();
                (
                    f32::from(tables.em_ascender),
                    f32::from(tables.em_descender),
                )
            })
            .map(|(ascender, descender)| (ascender, ascender - descender))
            .filter(|&(_, span)| span > 0.0);
        let Some((ascender, span)) = span else {
            return (whole_up(size * 0.8), whole_up(size * 0.2));
        };
        (
            whole_up(size * ascender / span),
            whole_up(size * (span - ascender) / span),
        )
    }

    /// Deterministic metrics used when no font has been loaded.
    pub fn fallback_metrics(font_size_px: f32) -> FontMetrics {
        let size = sanitize_size(font_size_px);
        FontMetrics {
            ascent: size * 0.8,
            descent: size * 0.2,
            line_gap: 0.0,
            units_per_em: FALLBACK_UNITS_PER_EM,
            x_height: size * 0.5,
            cap_height: size * 0.7,
        }
    }
}

fn normalized_location(coords: &[i16]) -> Vec<NormalizedCoord> {
    coords
        .iter()
        .map(|&bits| NormalizedCoord::from_bits(bits))
        .collect()
}

pub(super) fn ascii_coverage_mask(font: &FontRef<'_>) -> [u64; 2] {
    let charmap = font.charmap();
    let mut mask = [0u64; 2];
    for code in 0u32..128 {
        let Some(ch) = char::from_u32(code) else {
            continue;
        };
        if charmap.map(ch).is_some() {
            mask[(code >> 6) as usize] |= 1u64 << (code & 63);
        }
    }
    mask
}

/// Whether the mask and `unicode-range` cover every ASCII graphic byte.
pub(super) fn covers_all_ascii_graphic(mask: [u64; 2], unicode_ranges: &[(u32, u32)]) -> bool {
    (b'!'..=b'~').all(|byte| {
        let code = u32::from(byte);
        mask[(code >> 6) as usize] & (1u64 << (code & 63)) != 0
            && (unicode_ranges.is_empty()
                || unicode_ranges
                    .iter()
                    .any(|&(start, end)| start <= code && code <= end))
    })
}

pub(super) fn sanitize_size(font_size_px: f32) -> f32 {
    match font_size_px.is_finite() && font_size_px > 0.0 {
        true => font_size_px,
        false => 0.0,
    }
}
/// Round up to a whole pixel, but not for a rounding error above one.
fn whole_up(value: f32) -> f32 {
    (value - 1e-3).ceil()
}
/// Typographic ascender and descender of a face, falling back to `hhea`.
fn em_box_units(font: &FontRef<'_>) -> (i16, i16) {
    if let Ok(os2) = font.os2() {
        let ascender = os2.s_typo_ascender();
        let descender = os2.s_typo_descender();
        if i32::from(ascender) - i32::from(descender) > 0 {
            return (ascender, descender);
        }
    }
    if let Ok(hhea) = font.hhea() {
        let ascender = hhea.ascender().to_i16();
        let descender = hhea.descender().to_i16();
        if i32::from(ascender) - i32::from(descender) > 0 {
            return (ascender, descender);
        }
    }
    (0, 0)
}
fn unit_metrics_for(font: &FontRef<'_>) -> FontMetrics {
    let metrics = Metrics::new(font, Size::new(1.0), LocationRef::default());
    metrics_from_skrifa(&metrics, 1.0)
}
fn finite_or(value: f32, fallback: f32) -> f32 {
    match value.is_finite() {
        true => value,
        false => fallback,
    }
}
pub(super) fn metrics_from_skrifa(metrics: &Metrics, size_px: f32) -> FontMetrics {
    let x_height = metrics.x_height.unwrap_or(size_px * 0.5);
    let cap_height = metrics.cap_height.unwrap_or(size_px * 0.7);
    FontMetrics {
        ascent: finite_or(metrics.ascent, size_px * 0.8),
        descent: finite_or(metrics.descent.abs(), size_px * 0.2),
        line_gap: finite_or(metrics.leading, 0.0),
        units_per_em: metrics.units_per_em,
        x_height: finite_or(x_height, size_px * 0.5),
        cap_height: finite_or(cap_height, size_px * 0.7),
    }
}

/// The `head` box of a font without outline tables, in pixels. It is that of the default instance:
/// a heavier or wider one can go past it.
fn font_box_without_outlines(font: &FontRef<'_>, glyph_id: u32, size_px: f32) -> Option<[f32; 4]> {
    let has_outlines = font.glyf().is_ok() || font.cff().is_ok() || font.cff2().is_ok();
    if has_outlines || glyph_id >= u32::from(font.maxp().ok()?.num_glyphs()) {
        return None;
    }
    let head = font.head().ok()?;
    let units_per_em = head.units_per_em();
    if units_per_em == 0 {
        return None;
    }
    let scale = sanitize_size(size_px) / f32::from(units_per_em);
    let bounds = [head.x_min(), head.y_min(), head.x_max(), head.y_max()];
    Some(bounds.map(|value| f32::from(value) * scale))
}
