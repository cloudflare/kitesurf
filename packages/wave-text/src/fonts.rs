// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Thin, wasm32-first font registry backed by `skrifa` and `wuff`.

use std::fmt;
use std::mem::size_of;
use std::num::NonZeroU32;

use linebender_resource_handle::Blob;
use skrifa::attribute::Style as SkrifaStyle;
use skrifa::instance::{LocationRef, Size};
use skrifa::metrics::Metrics;
use skrifa::raw::ReadError;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider};

const _: () = assert!(size_of::<FontId>() == 4);
const _: () = assert!(size_of::<Option<FontId>>() == 4);

const DEFAULT_OBLIQUE_DEG: f32 = 14.0;
const OBLIQUE_THRESHOLD_DEG: f32 = 14.0;
const MAX_OBLIQUE_DEG: f32 = 90.0;
const STYLE_TIER_SCALE: f32 = 1_000.0;
const WEIGHT_TIER_SCALE: f32 = 10_000.0;
const FALLBACK_UNITS_PER_EM: u16 = 1000;
const GENERIC_COUNT: usize = 7;

/// Identifier of a registered font face.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct FontId(NonZeroU32);

impl FontId {
    pub fn from_index(index: u32) -> Option<Self> {
        index.checked_add(1).and_then(NonZeroU32::new).map(Self)
    }
    pub fn index(self) -> u32 {
        self.0.get() - 1
    }
}

/// CSS font weight value.
#[derive(Clone, Copy, Debug, PartialEq, PartialOrd)]
pub struct FontWeight(pub f32);

impl Default for FontWeight {
    fn default() -> Self {
        Self(400.0)
    }
}

/// CSS font style with oblique angle in clockwise degrees from vertical.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum FontStyle {
    #[default]
    Normal,
    Italic,
    Oblique(f32),
}

/// Generic family slots used for fallback resolution.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum GenericFamily {
    Serif,
    SansSerif,
    Monospace,
    Cursive,
    Fantasy,
    SystemUi,
    Emoji,
}

/// Inclusive Unicode code point range from a `@font-face` descriptor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct UnicodeRange {
    pub start: u32,
    pub end: u32,
}

impl UnicodeRange {
    pub fn contains(self, ch: char) -> bool {
        let code = ch as u32;
        self.start <= code && code <= self.end
    }
}

/// Font metrics scaled to pixels for one requested font size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontMetrics {
    pub ascent: f32,
    pub descent: f32,
    pub line_gap: f32,
    pub units_per_em: u16,
    pub x_height: f32,
    pub cap_height: f32,
    pub underline_offset: f32,
    pub underline_thickness: f32,
    pub strikeout_offset: f32,
    pub strikeout_thickness: f32,
}

impl FontMetrics {
    pub fn line_height_normal(&self) -> f32 {
        self.ascent + self.descent + self.line_gap
    }

    #[inline]
    fn scaled(self, size_px: f32) -> Self {
        Self {
            ascent: self.ascent * size_px,
            descent: self.descent * size_px,
            line_gap: self.line_gap * size_px,
            units_per_em: self.units_per_em,
            x_height: self.x_height * size_px,
            cap_height: self.cap_height * size_px,
            underline_offset: self.underline_offset * size_px,
            underline_thickness: self.underline_thickness * size_px,
            strikeout_offset: self.strikeout_offset * size_px,
            strikeout_thickness: self.strikeout_thickness * size_px,
        }
    }
}

/// Failure while decompressing, parsing or registering font bytes.
#[derive(Clone, Debug, PartialEq)]
pub enum FontError {
    DecompressFailed,
    InvalidFont(ReadError),
    MalformedCollection,
    MissingFamilyName,
    TooManyFonts,
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DecompressFailed => write!(f, "font container could not be decompressed"),
            Self::InvalidFont(error) => write!(f, "invalid font data: {error}"),
            Self::MalformedCollection => write!(f, "malformed font collection header"),
            Self::MissingFamilyName => write!(f, "font has no family name"),
            Self::TooManyFonts => write!(f, "font registry capacity exceeded"),
        }
    }
}

/// A font face registered in a [`FontRegistry`].
#[derive(Debug)]
pub struct RegisteredFont {
    blob: Blob<u8>,
    face_index: u32,
    family_lower: String,
    weight: f32,
    style: FontStyle,
    unicode_ranges: Vec<UnicodeRange>,
    unit_metrics: FontMetrics,
    #[allow(dead_code)]
    generation: u32,
}

impl RegisteredFont {
    fn covers_char(&self, ch: Option<char>) -> bool {
        let Some(ch) = ch else { return true };
        if !self.unicode_ranges.is_empty()
            && !self.unicode_ranges.iter().any(|range| range.contains(ch))
        {
            return false;
        }
        FontRef::from_index(self.blob.data(), self.face_index)
            .is_ok_and(|font| font.charmap().map(ch).is_some())
    }
}

/// Registry of loaded font faces with family and generic fallback resolution.
#[derive(Debug, Default)]
pub struct FontRegistry {
    fonts: Vec<RegisteredFont>,
    generic_families: [Option<String>; GENERIC_COUNT],
    generation: u32,
}

impl FontRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register raw SFNT, WOFF or WOFF2 font bytes.
    pub fn register_font_bytes(
        &mut self,
        bytes: Vec<u8>,
        family_override: Option<&str>,
        unicode_ranges: Vec<UnicodeRange>,
    ) -> Result<Vec<FontId>, FontError> {
        const MAX_FONT_BYTES: usize = 16 * 1024 * 1024;
        const MAX_TTC_FACES: u32 = 256;
        const MAX_TOTAL_FONTS: usize = 512;
        if bytes.len() > MAX_FONT_BYTES {
            return Err(FontError::DecompressFailed);
        }
        let sfnt = if bytes.starts_with(b"wOFF") {
            validate_woff1_bounds(&bytes, MAX_FONT_BYTES)?;
            wuff::decompress_woff1(&bytes).map_err(|_| FontError::DecompressFailed)?
        } else if bytes.starts_with(b"wOF2") {
            wuff::decompress_woff2(&bytes).map_err(|_| FontError::DecompressFailed)?
        } else {
            bytes
        };
        if sfnt.len() > MAX_FONT_BYTES {
            return Err(FontError::DecompressFailed);
        }
        let face_count = if sfnt.starts_with(b"ttcf") {
            if sfnt.len() < 12 {
                return Err(FontError::MalformedCollection);
            }
            let count = u32::from_be_bytes([sfnt[8], sfnt[9], sfnt[10], sfnt[11]]);
            if count == 0 || count > MAX_TTC_FACES || count as usize > (sfnt.len() - 12) / 4 {
                return Err(FontError::MalformedCollection);
            }
            count
        } else {
            1
        };
        let start = self.fonts.len();
        let end = start
            .checked_add(face_count as usize)
            .ok_or(FontError::TooManyFonts)?;
        if end > MAX_TOTAL_FONTS {
            return Err(FontError::TooManyFonts);
        }
        u32::try_from(end).map_err(|_| FontError::TooManyFonts)?;

        let generation = self.generation.wrapping_add(1);
        let blob = Blob::from(sfnt);
        let mut ids = Vec::with_capacity(face_count as usize);
        let mut new_fonts = Vec::with_capacity(face_count as usize);
        for face_index in 0..face_count {
            let font =
                FontRef::from_index(blob.data(), face_index).map_err(FontError::InvalidFont)?;
            let family = match family_override {
                Some(name) => name.to_owned(),
                None => font
                    .localized_strings(StringId::FAMILY_NAME)
                    .english_or_first()
                    .map(|name| name.to_string())
                    .ok_or(FontError::MissingFamilyName)?,
            };
            let attributes = font.attributes();
            let style = match attributes.style {
                SkrifaStyle::Normal => FontStyle::Normal,
                SkrifaStyle::Italic => FontStyle::Italic,
                SkrifaStyle::Oblique(angle) => {
                    FontStyle::Oblique(angle.map_or(DEFAULT_OBLIQUE_DEG, |value| -value))
                }
            };
            let index = start + face_index as usize;
            ids.push(FontId::from_index(index as u32).ok_or(FontError::TooManyFonts)?);
            let unit_metrics = unit_metrics_for(&font);
            new_fonts.push(RegisteredFont {
                blob: blob.clone(),
                face_index,
                family_lower: family.to_lowercase(),
                weight: attributes.weight.value(),
                style,
                unicode_ranges: unicode_ranges.clone(),
                unit_metrics,
                generation,
            });
        }
        self.fonts.extend(new_fonts);
        self.generation = generation;
        Ok(ids)
    }

    pub fn set_generic_family(&mut self, generic: GenericFamily, family_name: &str) {
        self.generic_families[generic as usize] = Some(family_name.to_lowercase());
        self.generation = self.generation.wrapping_add(1);
    }

    /// Resolve a CSS family list, generic fallback and optional character.
    pub fn resolve(
        &self,
        families: &[&str],
        generic: GenericFamily,
        weight: f32,
        style: FontStyle,
        ch: Option<char>,
    ) -> Option<FontId> {
        if self.fonts.is_empty() {
            return None;
        }
        if self.fonts.len() == 1
            && families.is_empty()
            && self.generic_families[generic as usize].is_none()
        {
            return FontId::from_index(0);
        }
        families
            .iter()
            .find_map(|family| self.best_in_family(family, weight, style, ch))
            .or_else(|| {
                let name = self.generic_families[generic as usize].as_deref()?;
                self.best_in_family(name, weight, style, ch)
            })
            .or_else(|| FontId::from_index(0))
    }

    pub fn font_data(&self, id: FontId) -> Option<(&[u8], u32)> {
        let font = self.fonts.get(id.index() as usize)?;
        Some((font.blob.data(), font.face_index))
    }
    pub fn font_blob(&self, id: FontId) -> Option<(&Blob<u8>, u32)> {
        let font = self.fonts.get(id.index() as usize)?;
        Some((&font.blob, font.face_index))
    }

    /// Compute pixel-scaled metrics for a registered face.
    #[inline]
    pub fn metrics(&self, id: FontId, font_size_px: f32) -> Option<FontMetrics> {
        let font = self.fonts.get(id.index() as usize)?;
        let size_px = sanitize_size(font_size_px);
        if font.unit_metrics.units_per_em == 0 {
            // Skrifa ignores size when units_per_em is zero, so keep the slow path.
            let font_ref = FontRef::from_index(font.blob.data(), font.face_index).ok()?;
            let metrics = Metrics::new(&font_ref, Size::new(size_px), LocationRef::default());
            return Some(metrics_from_skrifa(&metrics, size_px));
        }
        Some(font.unit_metrics.scaled(size_px))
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
            underline_offset: -size * 0.1,
            underline_thickness: size * 0.05,
            strikeout_offset: size * 0.3,
            strikeout_thickness: size * 0.05,
        }
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }
    pub fn len(&self) -> usize {
        self.fonts.len()
    }
    pub fn is_empty(&self) -> bool {
        self.fonts.is_empty()
    }

    fn best_in_family(
        &self,
        family: &str,
        weight: f32,
        style: FontStyle,
        ch: Option<char>,
    ) -> Option<FontId> {
        self.fonts
            .iter()
            .enumerate()
            .filter(|(_, font)| {
                font.family_lower.eq_ignore_ascii_case(family) && font.covers_char(ch)
            })
            .map(|(index, font)| {
                (
                    index,
                    style_match_score(style, font.style),
                    weight_match_score(weight, font.weight),
                )
            })
            .min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.total_cmp(&b.2)))
            .and_then(|(index, _, _)| FontId::from_index(index as u32))
    }
}

fn validate_woff1_bounds(bytes: &[u8], max_sfnt: usize) -> Result<(), FontError> {
    if bytes.len() < 44 {
        return Err(FontError::DecompressFailed);
    }
    let num_tables = usize::from(u16::from_be_bytes([bytes[12], bytes[13]]));
    let total_sfnt = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    if total_sfnt == 0 || total_sfnt > max_sfnt {
        return Err(FontError::DecompressFailed);
    }
    let dir_end = 44usize
        .checked_add(num_tables.saturating_mul(20))
        .ok_or(FontError::DecompressFailed)?;
    if dir_end > bytes.len() {
        return Err(FontError::DecompressFailed);
    }
    let mut sum: usize = 0;
    for i in 0..num_tables {
        let off = 44 + i * 20;
        let orig = u32::from_be_bytes([
            bytes[off + 12],
            bytes[off + 13],
            bytes[off + 14],
            bytes[off + 15],
        ]) as usize;
        sum = sum.checked_add(orig).ok_or(FontError::DecompressFailed)?;
        if orig > max_sfnt || sum > max_sfnt {
            return Err(FontError::DecompressFailed);
        }
    }
    Ok(())
}

fn sanitize_size(font_size_px: f32) -> f32 {
    match font_size_px.is_finite() && font_size_px > 0.0 {
        true => font_size_px,
        false => 0.0,
    }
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
fn metrics_from_skrifa(metrics: &Metrics, size_px: f32) -> FontMetrics {
    let underline = metrics.underline;
    let strikeout = metrics.strikeout;
    let x_height = metrics.x_height.unwrap_or(size_px * 0.5);
    let cap_height = metrics.cap_height.unwrap_or(size_px * 0.7);
    let underline_offset = underline.map_or(-size_px * 0.1, |decoration| decoration.offset);
    let underline_thickness = underline.map_or(size_px * 0.05, |decoration| decoration.thickness);
    let strikeout_offset = strikeout.map_or(size_px * 0.3, |decoration| decoration.offset);
    let strikeout_thickness = strikeout.map_or(size_px * 0.05, |decoration| decoration.thickness);
    FontMetrics {
        ascent: finite_or(metrics.ascent, size_px * 0.8),
        descent: finite_or(metrics.descent.abs(), size_px * 0.2),
        line_gap: finite_or(metrics.leading, 0.0),
        units_per_em: metrics.units_per_em,
        x_height: finite_or(x_height, size_px * 0.5),
        cap_height: finite_or(cap_height, size_px * 0.7),
        underline_offset: finite_or(underline_offset, -size_px * 0.1),
        underline_thickness: finite_or(underline_thickness, size_px * 0.05),
        strikeout_offset: finite_or(strikeout_offset, size_px * 0.3),
        strikeout_thickness: finite_or(strikeout_thickness, size_px * 0.05),
    }
}
fn weight_match_score(requested: f32, candidate: f32) -> f32 {
    let normalize = |w: f32| {
        if w.is_finite() {
            w.clamp(1.0, 1000.0)
        } else {
            400.0
        }
    };
    let requested = normalize(requested);
    let candidate = normalize(candidate);
    if candidate == requested {
        return 0.0;
    }
    let (tier, distance) = if (400.0..=500.0).contains(&requested) {
        if candidate > requested && candidate <= 500.0 {
            (1, candidate - requested)
        } else if candidate < requested {
            (2, requested - candidate)
        } else {
            (3, candidate - requested)
        }
    } else if requested < 400.0 {
        if candidate < requested {
            (1, requested - candidate)
        } else {
            (2, candidate - requested)
        }
    } else if candidate > requested {
        (1, candidate - requested)
    } else {
        (2, requested - candidate)
    };
    tier as f32 * WEIGHT_TIER_SCALE + distance
}
fn style_match_score(requested: FontStyle, candidate: FontStyle) -> f32 {
    let normalize = |style| match style {
        FontStyle::Oblique(angle) if angle.is_finite() => {
            FontStyle::Oblique(angle.clamp(-MAX_OBLIQUE_DEG, MAX_OBLIQUE_DEG))
        }
        FontStyle::Oblique(_) => FontStyle::Oblique(0.0),
        other => other,
    };
    let requested = normalize(requested);
    let candidate = normalize(candidate);
    if requested == candidate {
        return 0.0;
    }
    let (tier, distance) = match requested {
        FontStyle::Normal => match candidate {
            FontStyle::Normal => (0, 0.0),
            FontStyle::Oblique(angle) if angle >= 0.0 => (1, angle),
            FontStyle::Italic => (2, 0.0),
            FontStyle::Oblique(angle) => (3, -angle),
        },
        FontStyle::Italic => match candidate {
            FontStyle::Italic => (0, 0.0),
            FontStyle::Oblique(angle) if angle >= OBLIQUE_THRESHOLD_DEG => {
                (1, angle - OBLIQUE_THRESHOLD_DEG)
            }
            FontStyle::Oblique(angle) if angle > 0.0 => (2, OBLIQUE_THRESHOLD_DEG - angle),
            FontStyle::Oblique(angle) => (3, -angle),
            FontStyle::Normal => (4, 0.0),
        },
        FontStyle::Oblique(angle) => match candidate {
            FontStyle::Oblique(other) => oblique_candidate_rank(angle, other),
            FontStyle::Italic => (4, 0.0),
            FontStyle::Normal => (6, 0.0),
        },
    };
    tier as f32 * STYLE_TIER_SCALE + distance
}
fn oblique_candidate_rank(requested: f32, candidate: f32) -> (u8, f32) {
    if candidate == requested {
        return (0, 0.0);
    }
    let direction = if requested >= 0.0 { 1.0 } else { -1.0 };
    let same_side = candidate * direction > 0.0;
    let beyond = (candidate - requested) * direction >= 0.0;
    let prefer_beyond = requested.abs() >= OBLIQUE_THRESHOLD_DEG;
    if same_side && beyond == prefer_beyond {
        (1, (candidate - requested).abs())
    } else if same_side {
        (2, (candidate - requested).abs())
    } else if requested >= 0.0 {
        (5, -candidate)
    } else {
        (5, candidate)
    }
}
#[cfg(test)]
mod tests {
    use super::{
        metrics_from_skrifa, sanitize_size, style_match_score, weight_match_score, FontError,
        FontId, FontRegistry,
        FontStyle::{Italic, Normal, Oblique},
        FontWeight, GenericFamily, UnicodeRange,
    };
    use skrifa::instance::{LocationRef, Size};
    use skrifa::metrics::Metrics;
    use skrifa::FontRef;

    #[test]
    fn unicode_range_and_fallback_metrics_checks() {
        let range = UnicodeRange {
            start: 0x30,
            end: 0x39,
        };
        assert!(range.contains('0') && range.contains('9'));
        assert!(!range.contains('/') && !range.contains(':'));
        let reversed = UnicodeRange {
            start: 0x50,
            end: 0x10,
        };
        assert!(!reversed.contains('A'));
        assert_eq!(FontWeight::default().0, 400.0);
        for size in [0.0_f32, 16.0, 32.0] {
            let metrics = FontRegistry::fallback_metrics(size);
            assert!(metrics.ascent.is_finite() && metrics.descent.is_finite());
            assert!(metrics.units_per_em > 0 && metrics.x_height <= metrics.cap_height);
            assert!((metrics.line_height_normal() - size).abs() < 1e-4);
            assert!(metrics.underline_thickness >= 0.0);
        }
        let fallback = FontRegistry::fallback_metrics;
        assert_eq!(fallback(16.0), fallback(16.0));
        assert!(fallback(-4.0) == fallback(0.0) && fallback(f32::NAN) == fallback(0.0));
    }

    #[test]
    fn css_weight_and_style_matching_prefers_spec_tiers() {
        let weight = weight_match_score;
        assert_eq!(weight(400.0, 400.0), 0.0);
        assert!(weight(400.0, 500.0) < weight(400.0, 300.0));
        assert!(weight(400.0, 500.0) < weight(400.0, 399.0));
        assert!(weight(300.0, 200.0) < weight(300.0, 400.0));
        assert!(weight(700.0, 800.0) < weight(700.0, 600.0));

        let style = style_match_score;
        assert_eq!(style(Normal, Normal), 0.0);
        assert!(style(Normal, Oblique(10.0)) < style(Normal, Italic));
        assert!(style(Normal, Italic) < style(Normal, Oblique(-10.0)));
        assert_eq!(style(Italic, Italic), 0.0);
        assert!(style(Italic, Oblique(20.0)) < style(Italic, Oblique(10.0)));
        assert!(style(Italic, Oblique(10.0)) < style(Italic, Normal));
        assert!(style(Oblique(30.0), Oblique(40.0)) < style(Oblique(30.0), Oblique(25.0)));
        assert!(style(Oblique(10.0), Oblique(5.0)) < style(Oblique(10.0), Oblique(15.0)));
        assert!(style(Oblique(-10.0), Oblique(-5.0)) < style(Oblique(-10.0), Italic));
        assert!(style(Oblique(-20.0), Oblique(-25.0)) < style(Oblique(-20.0), Oblique(-15.0)));
    }

    #[test]
    fn invalid_font_bytes_return_errors_without_panicking() {
        let mut registry = FontRegistry::new();
        let cases: [&[u8]; 7] = [
            b"",
            b"not a font",
            b"wOFF",
            b"wOF2",
            b"\x00\x01\x00\x00",
            b"ttcf",
            b"ttcf\x00\x01\x00\x00\xff\xff\xff\xff",
        ];
        for bytes in cases {
            let result = registry.register_font_bytes(bytes.to_vec(), None, Vec::new());
            assert!(matches!(
                result,
                Err(FontError::InvalidFont(_)
                    | FontError::DecompressFailed
                    | FontError::MalformedCollection)
            ));
        }
        assert!(registry.is_empty() && registry.generation() == 0);
        assert_eq!(registry.len(), 0);
        let missing = FontId::from_index(99).expect("id builds");
        assert!(registry.font_data(missing).is_none() && registry.font_blob(missing).is_none());
        assert!(registry.metrics(missing, 16.0).is_none());
        assert!(registry
            .resolve(&["Arial"], GenericFamily::SansSerif, 400.0, Normal, None)
            .is_none());
        let before = registry.generation();
        registry.set_generic_family(GenericFamily::Serif, "Noto Serif");
        assert_eq!(registry.generation(), before.wrapping_add(1));
    }

    fn real_font_bytes(name: &str) -> Option<Vec<u8>> {
        let candidates = [
            format!("packages/engine/public/fonts/{name}"),
            format!("../../engine/public/fonts/{name}"),
        ];
        candidates.iter().find_map(|path| std::fs::read(path).ok())
    }

    #[test]
    fn registered_metrics_match_direct_skrifa_scaling() {
        let Some(bytes) = real_font_bytes("Arimo.ttf").or_else(|| real_font_bytes("NotoSans.ttf"))
        else {
            return;
        };
        let mut registry = FontRegistry::new();
        let ids = registry
            .register_font_bytes(bytes, Some("Test"), Vec::new())
            .expect("font registers");
        let id = ids[0];
        let (data, face_index) = registry.font_data(id).expect("registered font data");
        let font_ref = FontRef::from_index(data, face_index).expect("font parses");
        let sizes = [
            0.0_f32,
            1.0,
            10.0,
            12.0,
            13.5,
            16.0,
            24.0,
            48.0,
            -4.0,
            f32::NAN,
            f32::INFINITY,
        ];
        for size in sizes {
            let got = registry.metrics(id, size).expect("metrics exist");
            let expected_size = sanitize_size(size);
            let metrics = Metrics::new(&font_ref, Size::new(expected_size), LocationRef::default());
            let expected = metrics_from_skrifa(&metrics, expected_size);
            assert_eq!(got.units_per_em, expected.units_per_em, "size={size}");
            let pairs = [
                ("ascent", got.ascent, expected.ascent),
                ("descent", got.descent, expected.descent),
                ("line_gap", got.line_gap, expected.line_gap),
                ("x_height", got.x_height, expected.x_height),
                ("cap_height", got.cap_height, expected.cap_height),
                (
                    "underline_offset",
                    got.underline_offset,
                    expected.underline_offset,
                ),
                (
                    "underline_thickness",
                    got.underline_thickness,
                    expected.underline_thickness,
                ),
                (
                    "strikeout_offset",
                    got.strikeout_offset,
                    expected.strikeout_offset,
                ),
                (
                    "strikeout_thickness",
                    got.strikeout_thickness,
                    expected.strikeout_thickness,
                ),
            ];
            for (name, got, expected) in pairs {
                assert!(
                    (got - expected).abs() <= 1e-4,
                    "{name} size={size}: got={got} expected={expected}"
                );
            }
        }
    }
}
