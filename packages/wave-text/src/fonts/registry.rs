// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font face registration, registry configuration and family lookup.

use std::cmp::Ordering;
use std::sync::{Arc, OnceLock};

use icu_properties::props::EmojiPresentation;
use icu_properties::CodePointSetData;
use linebender_resource_handle::Blob;
use skrifa::attribute::Style as SkrifaStyle;
use skrifa::instance::{LocationRef, Size};
use skrifa::metrics::Metrics;
use skrifa::string::StringId;
use skrifa::{FontRef, MetadataProvider, Tag};

use super::decode::decode_font_blob;
use super::face_memo::FaceQuery;
use super::glyph_geometry::{
    ascii_coverage_mask, covers_all_ascii_graphic, metrics_from_skrifa, sanitize_size,
};
use super::match_score::{
    face_match_scores, sanitize_stretch, sanitize_weight, score_order, DEFAULT_OBLIQUE_DEG,
    MAX_OBLIQUE_DEG,
};
use super::{
    FamilySummary, FontError, FontFaceDescriptors, FontId, FontMetrics, FontRegistry, FontStyle,
    GenericFamily, RegisteredFont, UnicodeRange, LANGUAGE_TAG_BUF_BYTES,
};

#[derive(Clone, Debug)]
pub(super) struct FamilyAlias {
    pub(super) alias_lower: String,
    alias: String,
    pub(super) target: String,
}

/// One generation step: a named face registration, or `None` for any other change.
#[derive(Clone, Debug)]
pub(super) struct GenerationChange {
    generation: u32,
    family: Option<String>,
}

/// Normalize a BCP-47 tag into the stack buffer; None when it does not fit.
pub(super) fn normalized_language<'a>(
    language: &str,
    buf: &'a mut [u8; LANGUAGE_TAG_BUF_BYTES],
) -> Option<&'a str> {
    if language.len() > buf.len() {
        return None;
    }
    for (slot, byte) in buf.iter_mut().zip(language.bytes()) {
        *slot = if byte == b'_' {
            b'-'
        } else {
            byte.to_ascii_lowercase()
        };
    }
    std::str::from_utf8(&buf[..language.len()]).ok()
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
        let explicit_face = family_override.is_some();
        let desc = FontFaceDescriptors {
            family: family_override.map(str::to_owned),
            unicode_ranges,
            ..FontFaceDescriptors::default()
        };
        self.register_font_inner(bytes, desc, explicit_face)
    }

    /// Register raw SFNT, WOFF or WOFF2 font bytes with `@font-face` descriptors.
    pub fn register_font_with_descriptors(
        &mut self,
        bytes: Vec<u8>,
        desc: FontFaceDescriptors,
    ) -> Result<Vec<FontId>, FontError> {
        self.register_font_inner(bytes, desc, true)
    }

    /// Register a blob from [`decode_font_blob`] with `@font-face` descriptors. Registries given
    /// the same blob hold its bytes once.
    pub fn register_font_blob(
        &mut self,
        sfnt: Blob<u8>,
        desc: FontFaceDescriptors,
    ) -> Result<Vec<FontId>, FontError> {
        self.register_sfnt(sfnt, desc, true)
    }

    pub(super) fn register_font_inner(
        &mut self,
        bytes: Vec<u8>,
        desc: FontFaceDescriptors,
        explicit_face: bool,
    ) -> Result<Vec<FontId>, FontError> {
        self.register_sfnt(decode_font_blob(bytes)?, desc, explicit_face)
    }

    fn register_sfnt(
        &mut self,
        blob: Blob<u8>,
        desc: FontFaceDescriptors,
        explicit_face: bool,
    ) -> Result<Vec<FontId>, FontError> {
        let sfnt = blob.data();
        let face_count = if sfnt.starts_with(b"ttcf") {
            if sfnt.len() < 12 {
                return Err(FontError::MalformedCollection);
            }
            let count = u32::from_be_bytes([sfnt[8], sfnt[9], sfnt[10], sfnt[11]]);
            if count == 0 || count as usize > (sfnt.len() - 12) / 4 {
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
        u32::try_from(end).map_err(|_| FontError::TooManyFonts)?;

        let generation = self.generation.wrapping_add(1);
        let named_family = desc.family.as_deref().and_then(|name| {
            let lower = name.to_ascii_lowercase();
            (!self.family_is_implicit(&lower)).then_some(lower)
        });
        let unicode_ranges: Arc<[(u32, u32)]> = desc
            .unicode_ranges
            .iter()
            .map(|range| (range.start, range.end))
            .collect::<Vec<_>>()
            .into();
        let mut ids = Vec::with_capacity(face_count as usize);
        let mut new_fonts = Vec::with_capacity(face_count as usize);
        for face_index in 0..face_count {
            let font = FontRef::from_index(sfnt, face_index).map_err(FontError::InvalidFont)?;
            let family = match desc.family.as_deref() {
                Some(name) => name.to_owned(),
                None => font
                    .localized_strings(StringId::FAMILY_NAME)
                    .english_or_first()
                    .map(|name| name.to_string())
                    .ok_or(FontError::MissingFamilyName)?,
            };
            let attributes = font.attributes();
            let wght_axis = variation_axis(&font, Tag::new(b"wght"));
            let has_variable_wght = wght_axis.is_some();
            let slnt_axis = if explicit_face && desc.style.is_none() {
                variation_axis(&font, Tag::new(b"slnt"))
            } else {
                None
            };
            let slant_range = slnt_axis.and_then(|(min, max)| slant_range_from_slnt(min, max));
            let style = desc.style.unwrap_or_else(|| {
                if let Some((_, max)) = slant_range {
                    return FontStyle::Oblique(max);
                }
                if explicit_face {
                    return FontStyle::Normal;
                }
                match attributes.style {
                    SkrifaStyle::Normal => FontStyle::Normal,
                    SkrifaStyle::Italic => FontStyle::Italic,
                    SkrifaStyle::Oblique(angle) => {
                        FontStyle::Oblique(angle.map_or(DEFAULT_OBLIQUE_DEG, |value| -value))
                    }
                }
            });
            let default_weight = if explicit_face {
                wght_axis.unwrap_or((400.0, 400.0))
            } else {
                let weight = attributes.weight.value();
                wght_axis.unwrap_or((weight, weight))
            };
            let (weight_min, weight_max) = match (desc.weight_min, desc.weight_max) {
                (Some(min), Some(max)) => (min, max),
                (Some(weight), None) | (None, Some(weight)) => (weight, weight),
                (None, None) => default_weight,
            };
            let weight_min = sanitize_weight(weight_min);
            let weight_max = sanitize_weight(weight_max);
            let (weight_min, weight_max) = if weight_min <= weight_max {
                (weight_min, weight_max)
            } else {
                (weight_max, weight_min)
            };
            let wdth_axis = if explicit_face && desc.stretch.is_none() {
                variation_axis(&font, Tag::new(b"wdth")).filter(|&(min, max)| min < max)
            } else {
                None
            };
            let (stretch_min, stretch_max) = match wdth_axis {
                Some((min, max)) => (sanitize_stretch(min), sanitize_stretch(max)),
                None => {
                    let stretch = sanitize_stretch(desc.stretch.unwrap_or_else(|| {
                        if explicit_face {
                            100.0
                        } else {
                            attributes.stretch.percentage()
                        }
                    }));
                    (stretch, stretch)
                }
            };
            let covers_ascii_graphic =
                covers_all_ascii_graphic(ascii_coverage_mask(&font), &unicode_ranges);
            let index = start + face_index as usize;
            ids.push(FontId::from_index(index as u32).ok_or(FontError::TooManyFonts)?);
            new_fonts.push(RegisteredFont {
                blob: blob.clone(),
                face_index,
                family: family.clone(),
                family_lower: family.to_ascii_lowercase(),
                weight_min,
                weight_max,
                style,
                stretch_min,
                stretch_max,
                slant_range,
                unicode_ranges: Arc::clone(&unicode_ranges),
                tables: OnceLock::new(),
                has_variable_wght,
                has_trusted_box: false,
                active: true,
                covers_ascii_graphic,
            });
        }
        self.active_count += new_fonts.len();
        self.fonts.extend(new_fonts);
        self.generation = generation;
        self.note_generation_change(named_family);
        Ok(ids)
    }

    fn family_is_implicit(&self, family_lower: &str) -> bool {
        let matches = |name: &String| name.eq_ignore_ascii_case(family_lower);
        self.generic_families.iter().flatten().any(matches)
            || self.fallback_families.iter().any(matches)
            || self.family_aliases.iter().any(|alias| {
                alias.alias_lower == family_lower || alias.target.eq_ignore_ascii_case(family_lower)
            })
            || self
                .script_fallbacks
                .iter()
                .any(|(_, families)| families.iter().any(matches))
            || self
                .language_fallbacks
                .iter()
                .any(|(_, _, families)| families.iter().any(matches))
    }

    fn note_generation_change(&mut self, family: Option<String>) {
        self.generation_changes.push(GenerationChange {
            generation: self.generation,
            family,
        });
    }

    fn bump_generation_other(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.note_generation_change(None);
    }

    pub fn set_generic_family(&mut self, generic: GenericFamily, family_name: &str) {
        self.generic_families[generic as usize] = Some(family_name.to_ascii_lowercase());
        self.bump_generation_other();
    }

    /// Map an alias family name to a registered family name.
    pub fn register_family_alias(&mut self, alias: &str, target: &str) {
        let alias_lower = alias.to_ascii_lowercase();
        if let Some(existing) = self
            .family_aliases
            .iter_mut()
            .find(|entry| entry.alias_lower == alias_lower)
        {
            existing.alias = alias.to_owned();
            existing.target = target.to_owned();
        } else {
            self.family_aliases.push(FamilyAlias {
                alias_lower,
                alias: alias.to_owned(),
                target: target.to_owned(),
            });
        }
        self.bump_generation_other();
    }

    /// Append a family consulted after explicit and generic families.
    pub fn append_fallback_family(&mut self, family: &str) {
        if self
            .fallback_families
            .iter()
            .any(|name| name.eq_ignore_ascii_case(family))
        {
            return;
        }
        self.fallback_families.push(family.to_owned());
        self.bump_generation_other();
    }

    /// Replace the ordered fallback chain consulted after explicit and generic families.
    pub fn set_fallback_families(&mut self, families: &[&str]) {
        self.fallback_families.clear();
        for family in families {
            if !family.is_empty()
                && !self
                    .fallback_families
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(family))
            {
                self.fallback_families.push((*family).to_owned());
            }
        }
        self.bump_generation_other();
    }

    /// Set fallback families for one Unicode script.
    pub fn set_script_fallbacks(&mut self, script: &str, families: &[&str]) {
        let script_lower = script.to_lowercase();
        let values: Vec<String> = families.iter().map(|name| (*name).to_owned()).collect();
        if let Some((_, existing)) = self
            .script_fallbacks
            .iter_mut()
            .find(|(name, _)| *name == script_lower)
        {
            *existing = values;
        } else {
            self.script_fallbacks.push((script_lower, values));
        }
        self.bump_generation_other();
    }

    /// Set language-specific fallback families for one Unicode script.
    pub fn set_script_fallbacks_for_language(
        &mut self,
        script: &str,
        language: &str,
        families: &[&str],
    ) {
        let script_lower = script.to_lowercase();
        let language_lower = language.to_ascii_lowercase().replace('_', "-");
        let values: Vec<String> = families.iter().map(|name| (*name).to_owned()).collect();
        if let Some((_, _, existing)) =
            self.language_fallbacks
                .iter_mut()
                .find(|(script_key, lang_key, _)| {
                    *script_key == script_lower && *lang_key == language_lower
                })
        {
            *existing = values;
        } else {
            self.language_fallbacks
                .push((script_lower, language_lower, values));
        }
        self.bump_generation_other();
    }

    /// Replace a registered face's font bytes while keeping its id and family. Faces given the
    /// same blob, from [`decode_font_blob`], hold and count its bytes once.
    pub fn replace_font_blob(&mut self, font_id: FontId, sfnt: Blob<u8>, face_index: u32) -> bool {
        let index = font_id.index() as usize;
        if self.active_font(font_id).is_none() {
            return false;
        }
        let Ok(font) = FontRef::from_index(sfnt.data(), face_index) else {
            return false;
        };
        let has_variable_wght = variation_axis(&font, Tag::new(b"wght")).is_some();
        let generation = self.generation.wrapping_add(1);
        let Some(face) = self.fonts.get_mut(index) else {
            return false;
        };
        face.covers_ascii_graphic =
            covers_all_ascii_graphic(ascii_coverage_mask(&font), &face.unicode_ranges);
        face.blob = sfnt;
        face.face_index = face_index;
        face.tables = OnceLock::new();
        face.has_variable_wght = has_variable_wght;
        face.has_trusted_box = false;
        self.generation = generation;
        self.note_generation_change(None);
        true
    }

    /// Say that the `head` box of a face holds all its glyphs and that none is a picture. A face
    /// that lost its outlines and color tables cannot tell this itself.
    pub fn trust_font_box(&mut self, font_id: FontId) {
        if let Some(face) = self.fonts.get_mut(font_id.index() as usize) {
            face.has_trusted_box = true;
        }
    }

    /// Summarize active families in registration order, including platform aliases.
    pub fn families_summary(&self) -> Vec<FamilySummary> {
        let mut grouped: Vec<(String, FamilySummary)> = Vec::new();
        for face in self.fonts.iter().filter(|face| face.active) {
            let existing = grouped
                .iter_mut()
                .find(|(key, _)| *key == face.family_lower);
            if let Some((_, summary)) = existing {
                summary.face_count += 1;
                summary.weights.push(face.weight_min);
                summary.styles.push(face.style);
                summary.has_variable_wght |= face.has_variable_wght;
                continue;
            }
            grouped.push((
                face.family_lower.clone(),
                FamilySummary {
                    name: face.family.clone(),
                    face_count: 1,
                    weights: vec![face.weight_min],
                    styles: vec![face.style],
                    has_variable_wght: face.has_variable_wght,
                },
            ));
        }
        let aliases: Vec<(String, String)> = self
            .family_aliases
            .iter()
            .map(|entry| (entry.alias.clone(), entry.alias_lower.clone()))
            .collect();
        for (alias, alias_lower) in aliases {
            if grouped.iter().any(|(key, _)| *key == alias_lower) {
                continue;
            }
            let Some(target) = self.resolve_family_alias(&alias_lower).map(str::to_owned) else {
                continue;
            };
            let Some((_, target_summary)) = grouped
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case(&target))
            else {
                continue;
            };
            let mut summary = target_summary.clone();
            summary.name = alias;
            grouped.push((alias_lower, summary));
        }
        grouped.into_iter().map(|(_, summary)| summary).collect()
    }

    /// Return the advance of `M` per em for the generic monospace family.
    pub fn mono_advance_per_em(&self) -> f32 {
        let Some(name) = self.generic_families[GenericFamily::Monospace as usize].as_deref() else {
            return 0.0;
        };
        let Some(id) = self.best_in_family(name, 400.0, FontStyle::Normal, 100.0, None) else {
            return 0.0;
        };
        let Some(face) = self.active_font(id) else {
            return 0.0;
        };
        face.tables()
            .advance_per_em(&face.blob, face.face_index, 'M')
            .unwrap_or(0.0)
    }

    /// Return the advance of `ch` per em for a registered face.
    pub fn char_advance_per_em(&self, id: FontId, ch: char) -> Option<f32> {
        let face = self.active_font(id)?;
        face.tables()
            .advance_per_em(&face.blob, face.face_index, ch)
    }

    pub fn font_data(&self, id: FontId) -> Option<(&[u8], u32)> {
        let font = self.active_font(id)?;
        Some((font.blob.data(), font.face_index))
    }
    pub fn font_blob(&self, id: FontId) -> Option<(&Blob<u8>, u32)> {
        let font = self.active_font(id)?;
        Some((&font.blob, font.face_index))
    }

    pub(super) fn compute_metrics(&self, id: FontId, font_size_px: f32) -> Option<FontMetrics> {
        let font = self.active_font(id)?;
        let size_px = sanitize_size(font_size_px);
        let tables = font.tables();
        if tables.unit_metrics.units_per_em == 0 {
            // Skrifa ignores size when units_per_em is zero, so keep the slow path.
            let font_ref = FontRef::from_index(font.blob.data(), font.face_index).ok()?;
            let metrics = Metrics::new(&font_ref, Size::new(size_px), LocationRef::default());
            return Some(metrics_from_skrifa(&metrics, size_px));
        }
        Some(tables.unit_metrics.scaled(size_px))
    }

    pub fn generation(&self) -> u32 {
        self.generation
    }

    /// Mark the registry as changed without altering any family, so documents restyle.
    pub fn bump_generation(&mut self) {
        self.bump_generation_other();
    }

    /// The lowercased families that gained faces since `from`, or `None` when any other change
    /// happened. An empty list means no generation change.
    pub fn named_families_since(&self, from: u32) -> Option<Vec<String>> {
        let total = self.generation.wrapping_sub(from);
        if total > u32::MAX / 2 {
            return None;
        }
        if total == 0 {
            return Some(Vec::new());
        }
        let mut families: Vec<String> = Vec::new();
        for change in &self.generation_changes {
            let delta = change.generation.wrapping_sub(from);
            if delta == 0 || delta > total {
                continue;
            }
            let Some(family) = &change.family else {
                return None;
            };
            if !families.iter().any(|known| known == family) {
                families.push(family.clone());
            }
        }
        Some(families)
    }

    /// The lowercased family of a registered face.
    pub fn font_family(&self, id: FontId) -> Option<&str> {
        self.active_font(id).map(|font| font.family_lower.as_str())
    }

    pub fn len(&self) -> usize {
        self.active_count
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub(super) fn best_in_family(
        &self,
        family: &str,
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<FontId> {
        let query = FaceQuery {
            weight,
            style,
            stretch,
        };
        let mut memo = self.memo.lock();
        let memo = memo.at_generation(self.generation);
        let find = || self.best_faces(family, query);
        let face = memo.best_face(&self.fonts, family, query, ch, find)?;
        FontId::from_index(face)
    }

    /// The faces of a family that match a style equally well, the last registered one first.
    fn best_faces(&self, family: &str, query: FaceQuery) -> Box<[u32]> {
        let family = self.resolve_family_alias(family).unwrap_or(family);
        let mut winning: Option<(f32, f32, f32)> = None;
        let mut faces = Vec::new();
        for (index, font) in self.fonts.iter().enumerate().rev() {
            if !font.active || !font.family_lower.eq_ignore_ascii_case(family) {
                continue;
            }
            let score = face_match_scores(font, query.weight, query.style, query.stretch);
            let order = winning.map_or(Ordering::Less, |best| score_order(score, best));
            if order.is_lt() {
                faces.clear();
                winning = Some(score);
            }
            if order.is_le() {
                faces.push(index as u32);
            }
        }
        faces.into_boxed_slice()
    }

    pub(super) fn covers(&self, index: usize, ch: Option<char>) -> bool {
        let mut memo = self.memo.lock();
        let memo = memo.at_generation(self.generation);
        memo.covers(&self.fonts, index as u32, ch)
    }

    /// Whether the face covers every ASCII graphic byte of `text`.
    pub fn covers_ascii_text(&self, id: FontId, text: &str) -> bool {
        let Some(face) = self.active_font(id) else {
            return false;
        };
        face.covers_ascii_graphic
            || text
                .bytes()
                .filter(u8::is_ascii_graphic)
                .all(|byte| face.accepts(char::from(byte)) && face.covers_ascii(u32::from(byte)))
    }

    /// Whether `id` draws every character of `text`, so one cluster's face can shape the run.
    /// Characters whose cluster resolution is not plain coverage keep the per-cluster path.
    /// Reuses the memoized per-face 256-code-point coverage pages, capped at 4096 per registry.
    pub fn covers_text(&self, id: FontId, text: &str) -> bool {
        let Some(face) = self.active_font(id) else {
            return false;
        };
        if !face.unicode_ranges.is_empty() || self.later_face_overrides(id, face, text) {
            return false;
        }
        if text.is_ascii() {
            if face.covers_ascii_graphic && text.bytes().all(|byte| byte.is_ascii_graphic()) {
                return true;
            }
        } else if text.chars().any(needs_cluster_path) {
            return false;
        }
        let mut memo = self.memo.lock();
        let memo = memo.at_generation(self.generation);
        let face = id.index();
        text.chars()
            .all(|ch| memo.covers(&self.fonts, face, Some(ch)))
    }

    /// A later face of the same family with `unicode-range` would win for characters it accepts.
    fn later_face_overrides(&self, id: FontId, face: &RegisteredFont, text: &str) -> bool {
        let start = id.index() as usize + 1;
        self.fonts[start..].iter().any(|later| {
            later.active
                && later.family_lower == face.family_lower
                && !later.unicode_ranges.is_empty()
                && text.chars().any(|ch| later.accepts(ch))
        })
    }

    pub(super) fn best_across_registered(
        &self,
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<FontId> {
        let mut best: Option<(usize, (f32, f32, f32))> = None;
        for (index, font) in self.fonts.iter().enumerate() {
            if !font.active || !self.covers(index, ch) {
                continue;
            }
            let score = face_match_scores(font, weight, style, stretch);
            if best.is_none_or(|(_, current)| score_order(score, current).is_lt()) {
                best = Some((index, score));
            }
        }
        best.and_then(|(index, _)| FontId::from_index(index as u32))
    }
}

/// Characters whose cluster resolution can differ from plain coverage, so they keep today's path.
fn needs_cluster_path(ch: char) -> bool {
    if ch.is_ascii() {
        return false;
    }
    matches!(
        ch,
        '\u{FE00}'..='\u{FE0F}'
            | '\u{200C}'
            | '\u{200D}'
            | '\u{20E3}'
            | '\u{1F3FB}'..='\u{1F3FF}'
            | '\u{1F1E6}'..='\u{1F1FF}'
            | '\u{E0100}'..='\u{E01EF}'
    ) || CodePointSetData::new::<EmojiPresentation>().contains(ch)
}

fn variation_axis(font: &FontRef<'_>, tag: Tag) -> Option<(f32, f32)> {
    font.axes()
        .iter()
        .find(|axis| axis.tag() == tag)
        .map(|axis| (axis.min_value(), axis.max_value()))
}

fn slant_range_from_slnt(min: f32, max: f32) -> Option<(f32, f32)> {
    if !min.is_finite() || !max.is_finite() || min >= max {
        return None;
    }
    let css_min = (-max).clamp(-MAX_OBLIQUE_DEG, MAX_OBLIQUE_DEG);
    let css_max = (-min).clamp(-MAX_OBLIQUE_DEG, MAX_OBLIQUE_DEG);
    (css_min < css_max).then_some((css_min, css_max))
}
