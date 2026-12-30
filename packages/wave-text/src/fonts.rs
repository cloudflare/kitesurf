// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Thin, wasm32-first font registry backed by `skrifa` and `wuff`.

mod face_memo;

use std::cmp::Ordering;
use std::fmt;
use std::mem::size_of;
use std::num::NonZeroU32;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

use icu_properties::props::{EmojiPresentation, Script};
use icu_properties::{CodePointMapData, CodePointSetData, PropertyNamesLong, PropertyNamesShort};
use linebender_resource_handle::Blob;
use skrifa::attribute::Style as SkrifaStyle;
use skrifa::instance::{LocationRef, NormalizedCoord, Size};
use skrifa::metrics::{GlyphMetrics, Metrics};
use skrifa::raw::{ReadError, TableProvider};
use skrifa::string::StringId;
use skrifa::{FontRef, GlyphId, MetadataProvider, Tag};

use smallvec::SmallVec;

use self::face_memo::{FaceQuery, SharedMemo};
use crate::ascii_shape::{ASCII_COUNT, ASCII_MAX, ASCII_MIN};

const _: () = assert!(size_of::<FontId>() == 4);
const _: () = assert!(size_of::<Option<FontId>>() == 4);

const DEFAULT_OBLIQUE_DEG: f32 = 14.0;
const OBLIQUE_THRESHOLD_DEG: f32 = 14.0;
const MAX_OBLIQUE_DEG: f32 = 90.0;
const STRETCH_TIER_SCALE: f32 = 1_000.0;
const STYLE_TIER_SCALE: f32 = 1_000.0;
const WEIGHT_TIER_SCALE: f32 = 10_000.0;
const FALLBACK_UNITS_PER_EM: u16 = 1000;
const GENERIC_COUNT: usize = 7;
/// The limit of Chrome (`kMaxDecompressedSizeMb`), on sizes that a font header declares.
const MAX_FONT_BYTES: usize = 128 * 1024 * 1024;
const SYNTHETIC_BOLD_THRESHOLD: f32 = 600.0;
pub(crate) const LANGUAGE_TAG_BUF_BYTES: usize = 64;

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

/// `@font-face` descriptor overrides applied while registering font bytes.
#[derive(Clone, Debug, Default)]
pub struct FontFaceDescriptors {
    pub family: Option<String>,
    pub weight_min: Option<f32>,
    pub weight_max: Option<f32>,
    pub style: Option<FontStyle>,
    pub stretch: Option<f32>,
    pub unicode_ranges: Vec<UnicodeRange>,
}

/// Extra context for resolving a face for one character or cluster.
#[derive(Clone, Copy, Debug, Default)]
pub struct FontResolveOptions<'a> {
    pub language: Option<&'a str>,
    pub emoji_presentation: Option<bool>,
}

/// Resolved face id plus CSS font synthesis flags.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResolvedFont {
    pub id: FontId,
    /// Requested weight clamped to the face's declared weight range.
    pub weight: f32,
    pub synthetic_bold: bool,
    pub synthetic_oblique: bool,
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
}

impl FontMetrics {
    #[inline]
    fn scaled(self, size_px: f32) -> Self {
        Self {
            ascent: self.ascent * size_px,
            descent: self.descent * size_px,
            line_gap: self.line_gap * size_px,
            units_per_em: self.units_per_em,
            x_height: self.x_height * size_px,
            cap_height: self.cap_height * size_px,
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

/// Tables parsed on first use of a face, not when it is registered.
#[derive(Clone, Debug)]
struct FaceTables {
    ascii_mask: [u64; 2],
    em_ascender: i16,
    em_descender: i16,
    unit_metrics: FontMetrics,
    ascii_advances: OnceLock<Box<[f32; ASCII_COUNT]>>,
}

impl FaceTables {
    fn parse(blob: &Blob<u8>, face_index: u32) -> Self {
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

    fn advance_per_em(&self, blob: &Blob<u8>, face_index: u32, ch: char) -> Option<f32> {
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

/// A font face registered in a [`FontRegistry`].
#[derive(Clone, Debug)]
pub struct RegisteredFont {
    blob: Blob<u8>,
    face_index: u32,
    family: String,
    family_lower: String,
    weight_min: f32,
    weight_max: f32,
    style: FontStyle,
    stretch_min: f32,
    stretch_max: f32,
    slant_range: Option<(f32, f32)>,
    unicode_ranges: Arc<[(u32, u32)]>,
    tables: OnceLock<FaceTables>,
    has_variable_wght: bool,
    has_trusted_box: bool,
    active: bool,
    /// `unicode-range` accepts and the face draws every ASCII graphic byte.
    covers_ascii_graphic: bool,
}

impl RegisteredFont {
    /// Whether the `unicode-range` of the face lets it show `ch`.
    fn accepts(&self, ch: char) -> bool {
        let code = ch as u32;
        self.unicode_ranges.is_empty()
            || self
                .unicode_ranges
                .iter()
                .any(|&(start, end)| start <= code && code <= end)
    }

    fn tables(&self) -> &FaceTables {
        self.tables
            .get_or_init(|| FaceTables::parse(&self.blob, self.face_index))
    }

    fn covers_ascii(&self, code: u32) -> bool {
        let mask = self.tables().ascii_mask;
        mask[(code >> 6) as usize] & (1u64 << (code & 63)) != 0
    }
}

/// One entry of a CSS font-family list in source order.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FontFamilyRef<'a> {
    Named(&'a str),
    Generic(GenericFamily),
}

impl<'a> From<&'a str> for FontFamilyRef<'a> {
    fn from(name: &'a str) -> Self {
        Self::Named(name)
    }
}

impl From<GenericFamily> for FontFamilyRef<'_> {
    fn from(generic: GenericFamily) -> Self {
        Self::Generic(generic)
    }
}

/// One registered family and its face attributes for inspection.
#[derive(Clone, Debug, PartialEq)]
pub struct FamilySummary {
    pub name: String,
    pub face_count: usize,
    pub weights: Vec<f32>,
    pub styles: Vec<FontStyle>,
    pub has_variable_wght: bool,
}

#[derive(Clone, Debug)]
struct FamilyAlias {
    alias_lower: String,
    alias: String,
    target: String,
}

/// One generation step: a named face registration, or `None` for any other change.
#[derive(Clone, Debug)]
struct GenerationChange {
    generation: u32,
    family: Option<String>,
}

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
struct LookupMemo {
    generation: u32,
    fonts: usize,
    styles: Vec<StyleSlot>,
    metrics: Vec<MetricSlot>,
}

impl LookupMemo {
    fn at_generation(&mut self, generation: u32, fonts: usize) -> &mut Self {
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
struct SharedLookup(Mutex<LookupMemo>);

impl Clone for SharedLookup {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl SharedLookup {
    fn lock(&self) -> MutexGuard<'_, LookupMemo> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Registry of loaded font faces with family and generic fallback resolution. A clone shares
/// the font bytes and keeps every id, but later registrations in either stay their own.
#[derive(Clone, Debug, Default)]
pub struct FontRegistry {
    fonts: Vec<RegisteredFont>,
    generic_families: [Option<String>; GENERIC_COUNT],
    family_aliases: Vec<FamilyAlias>,
    fallback_families: Vec<String>,
    script_fallbacks: Vec<(String, Vec<String>)>,
    language_fallbacks: Vec<(String, String, Vec<String>)>,
    /// Faces with `active` set, kept in step with `fonts`.
    active_count: usize,
    generation: u32,
    generation_changes: Vec<GenerationChange>,
    memo: SharedMemo,
    lookup: SharedLookup,
}

/// Normalize a BCP-47 tag into the stack buffer; None when it does not fit.
fn normalized_language<'a>(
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

    fn register_font_inner(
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

    /// Resolve a CSS family list, generic fallback and optional character.
    pub fn resolve(
        &self,
        families: &[&str],
        generic: GenericFamily,
        weight: f32,
        style: FontStyle,
        ch: Option<char>,
    ) -> Option<FontId> {
        self.resolve_detailed(families, generic, weight, style, 100.0, ch)
            .map(|resolved| resolved.id)
    }

    /// Resolve a face plus CSS synthesis flags for stretch, style, weight and character.
    pub fn resolve_detailed(
        &self,
        families: &[&str],
        generic: GenericFamily,
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<ResolvedFont> {
        let mut ordered: SmallVec<[FontFamilyRef<'_>; 8]> =
            SmallVec::with_capacity(families.len() + 1);
        ordered.extend(families.iter().map(|family| FontFamilyRef::Named(family)));
        ordered.push(FontFamilyRef::Generic(generic));
        self.resolve_core(
            &ordered,
            weight,
            style,
            stretch,
            ch,
            FontResolveOptions::default(),
        )
    }

    /// Resolve an ordered CSS family list mixing named families and generic families.
    pub fn resolve_ordered_detailed(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<ResolvedFont> {
        self.resolve_ordered_detailed_with_options(
            families,
            weight,
            style,
            stretch,
            ch,
            FontResolveOptions::default(),
        )
    }

    /// Resolve an ordered family list with language and emoji-presentation context.
    fn resolve_ordered_detailed_with_options(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
        options: FontResolveOptions<'_>,
    ) -> Option<ResolvedFont> {
        self.resolve_core(families, weight, style, stretch, ch, options)
    }

    /// Shared family resolution for every public entry point.
    fn resolve_core(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
        options: FontResolveOptions<'_>,
    ) -> Option<ResolvedFont> {
        let count = self.len();
        if count == 0 {
            return None;
        }
        if count == 1 {
            return self.single_font_resolved(weight, style, ch);
        }
        let mut selected = None;
        if options.emoji_presentation == Some(true) {
            if let Some(name) = self.generic_families[GenericFamily::Emoji as usize].as_deref() {
                selected = self.best_in_family(name, weight, style, stretch, ch);
            }
        }
        if selected.is_none() {
            for family in families {
                let name = match family {
                    FontFamilyRef::Named(name) => Some(*name),
                    FontFamilyRef::Generic(generic) => {
                        self.generic_families[*generic as usize].as_deref()
                    }
                };
                let Some(name) = name else { continue };
                if let Some(id) = self.best_in_family(name, weight, style, stretch, ch) {
                    selected = Some(id);
                    break;
                }
            }
        }
        selected = selected.or_else(|| self.implicit_fallback(ch, weight, style, stretch, options));
        let face = selected.or_else(|| self.best_across_registered(weight, style, stretch, ch));
        face.and_then(|id| self.resolved_from_id(id, weight, style))
    }

    /// Resolve an ordered family list for one grapheme cluster of `text`.
    pub fn resolve_ordered_detailed_cluster(
        &self,
        families: &[FontFamilyRef<'_>],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        text: &str,
        options: FontResolveOptions<'_>,
    ) -> Option<ResolvedFont> {
        let mut ch = text
            .chars()
            .find(|ch| !matches!(*ch, '\u{FE0E}' | '\u{FE0F}'));
        let mut options = options;
        if text.is_empty() {
            ch = None;
        } else {
            // A default emoji without a selector leaves it open: the listed families draw it first.
            let asks = crate::shape::emoji_presentation_for_text(text);
            let is_open = !asks && ch.is_some_and(is_default_emoji) && !text.contains('\u{FE0E}');
            options.emoji_presentation = (!is_open).then_some(asks);
        }
        self.resolve_ordered_detailed_with_options(families, weight, style, stretch, ch, options)
    }

    fn implicit_fallback(
        &self,
        ch: Option<char>,
        weight: f32,
        style: FontStyle,
        stretch: f32,
        options: FontResolveOptions<'_>,
    ) -> Option<FontId> {
        if options.emoji_presentation.is_none() && ch.is_some_and(is_default_emoji) {
            let emoji = self.generic_families[GenericFamily::Emoji as usize].as_deref();
            let face = emoji.and_then(|name| self.best_in_family(name, weight, style, stretch, ch));
            if face.is_some() {
                return face;
            }
        }
        let language_families = self.language_fallback_families(ch, options.language);
        if let Some(id) = self.fallback_in_list(language_families, weight, style, stretch, ch) {
            return Some(id);
        }
        let script_families = self.script_fallback_families(ch);
        let latin = ch.is_some_and(is_latin_script);
        if !latin {
            if let Some(id) = self.fallback_in_list(script_families, weight, style, stretch, ch) {
                return Some(id);
            }
        }
        // A face for symbols may have a percent sign or an asterisk, but text takes the one of a
        // face that has letters too.
        if ch.is_some_and(|ch| ch.is_ascii_graphic()) {
            let text_face = self.fallback_families.iter().find_map(|name| {
                self.best_in_family(name, weight, style, stretch, Some('a'))?;
                self.best_in_family(name, weight, style, stretch, ch)
            });
            if text_face.is_some() {
                return text_face;
            }
        }
        let skip_emoji = options.emoji_presentation == Some(false);
        if let Some(id) = self.fallback_in_list_filtered(
            &self.fallback_families,
            weight,
            style,
            stretch,
            ch,
            skip_emoji,
        ) {
            return Some(id);
        }
        if latin {
            return self.fallback_in_list(script_families, weight, style, stretch, ch);
        }
        None
    }

    fn single_font_resolved(
        &self,
        weight: f32,
        style: FontStyle,
        ch: Option<char>,
    ) -> Option<ResolvedFont> {
        let (index, face) = self
            .fonts
            .iter()
            .enumerate()
            .find(|(_, face)| face.active)?;
        if !self.covers(index, ch) {
            return None;
        }
        let id = FontId::from_index(index as u32)?;
        Some(ResolvedFont {
            id,
            weight: sanitize_weight(weight).clamp(face.weight_min, face.weight_max),
            synthetic_bold: weight >= SYNTHETIC_BOLD_THRESHOLD
                && face.weight_max < SYNTHETIC_BOLD_THRESHOLD,
            synthetic_oblique: synthetic_oblique_for(face, style),
        })
    }

    fn resolved_from_id(&self, id: FontId, weight: f32, style: FontStyle) -> Option<ResolvedFont> {
        let face = self.active_font(id)?;
        Some(ResolvedFont {
            id,
            weight: sanitize_weight(weight).clamp(face.weight_min, face.weight_max),
            synthetic_bold: weight >= SYNTHETIC_BOLD_THRESHOLD
                && face.weight_max < SYNTHETIC_BOLD_THRESHOLD,
            synthetic_oblique: synthetic_oblique_for(face, style),
        })
    }

    fn active_font(&self, id: FontId) -> Option<&RegisteredFont> {
        self.fonts
            .get(id.index() as usize)
            .filter(|font| font.active)
    }

    fn fallback_in_list(
        &self,
        families: &[String],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
    ) -> Option<FontId> {
        self.fallback_in_list_filtered(families, weight, style, stretch, ch, false)
    }

    fn fallback_in_list_filtered(
        &self,
        families: &[String],
        weight: f32,
        style: FontStyle,
        stretch: f32,
        ch: Option<char>,
        skip_emoji: bool,
    ) -> Option<FontId> {
        let emoji_family = skip_emoji
            .then(|| self.generic_families[GenericFamily::Emoji as usize].as_deref())
            .flatten()
            .filter(|emoji| {
                self.generic_families[GenericFamily::SansSerif as usize]
                    .as_deref()
                    .is_none_or(|sans| !emoji.eq_ignore_ascii_case(sans))
            });
        families
            .iter()
            .filter(|name| !emoji_family.is_some_and(|emoji| name.eq_ignore_ascii_case(emoji)))
            .find_map(|name| self.best_in_family(name, weight, style, stretch, ch))
    }

    fn script_fallback_families(&self, ch: Option<char>) -> &[String] {
        let Some(ch) = ch else {
            return &[];
        };
        let script = CodePointMapData::<Script>::new().get(ch);
        let short = PropertyNamesShort::new().get(script).unwrap_or("");
        let long = PropertyNamesLong::new().get(script).unwrap_or("");
        for (key, families) in &self.script_fallbacks {
            if key.eq_ignore_ascii_case(short) || key.eq_ignore_ascii_case(long) {
                return families;
            }
        }
        &[]
    }

    fn language_fallback_families(&self, ch: Option<char>, language: Option<&str>) -> &[String] {
        let (Some(ch), Some(language)) = (ch, language) else {
            return &[];
        };
        let trimmed = language.trim();
        let mut buf = [0u8; LANGUAGE_TAG_BUF_BYTES];
        let Some(language) = normalized_language(trimmed, &mut buf) else {
            return &[];
        };
        if language.is_empty() {
            return &[];
        }
        let script = CodePointMapData::<Script>::new().get(ch);
        let short = PropertyNamesShort::new().get(script).unwrap_or("");
        let long = PropertyNamesLong::new().get(script).unwrap_or("");
        for (script_key, lang_key, families) in &self.language_fallbacks {
            if !(script_key.eq_ignore_ascii_case(short) || script_key.eq_ignore_ascii_case(long)) {
                continue;
            }
            if language == lang_key.as_str()
                || language
                    .strip_prefix(lang_key.as_str())
                    .is_some_and(|rest| rest.starts_with('-'))
            {
                return families;
            }
        }
        &[]
    }

    fn resolve_family_alias<'a>(&'a self, family: &str) -> Option<&'a str> {
        let mut current = self
            .family_aliases
            .iter()
            .rev()
            .find(|entry| entry.alias_lower.eq_ignore_ascii_case(family))
            .map(|entry| entry.target.as_str())?;
        for _ in 0..16 {
            let next = self
                .family_aliases
                .iter()
                .rev()
                .find(|entry| entry.alias_lower.eq_ignore_ascii_case(current))
                .map(|entry| entry.target.as_str());
            let Some(next) = next else {
                break;
            };
            current = next;
        }
        Some(current)
    }

    pub fn font_data(&self, id: FontId) -> Option<(&[u8], u32)> {
        let font = self.active_font(id)?;
        Some((font.blob.data(), font.face_index))
    }
    pub fn font_blob(&self, id: FontId) -> Option<(&Blob<u8>, u32)> {
        let font = self.active_font(id)?;
        Some((&font.blob, font.face_index))
    }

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

    fn compute_metrics(&self, id: FontId, font_size_px: f32) -> Option<FontMetrics> {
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

    fn best_in_family(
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

    fn covers(&self, index: usize, ch: Option<char>) -> bool {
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

    fn best_across_registered(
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

fn face_match_scores(
    font: &RegisteredFont,
    weight: f32,
    style: FontStyle,
    stretch: f32,
) -> (f32, f32, f32) {
    (
        stretch_match_score_range(stretch, font.stretch_min, font.stretch_max),
        font_style_match_score(style, font),
        weight_match_score_range(weight, font.weight_min, font.weight_max),
    )
}

/// Decode SFNT, WOFF or WOFF2 bytes once, into a blob that any number of faces and registries
/// can hold without a copy.
pub fn decode_font_blob(bytes: Vec<u8>) -> Result<Blob<u8>, FontError> {
    decode_font_container(bytes).map(Blob::from)
}

fn decode_font_container(bytes: Vec<u8>) -> Result<Vec<u8>, FontError> {
    let sfnt = if bytes.starts_with(b"wOFF") {
        validate_woff1_bounds(&bytes, MAX_FONT_BYTES)?;
        wuff::decompress_woff1(&bytes).map_err(|_| FontError::DecompressFailed)?
    } else if bytes.starts_with(b"wOF2") {
        validate_woff2_bounds(&bytes)?;
        wuff::decompress_woff2(&bytes).map_err(|_| FontError::DecompressFailed)?
    } else {
        bytes
    };
    Ok(sfnt)
}

fn normalized_location(coords: &[i16]) -> Vec<NormalizedCoord> {
    coords
        .iter()
        .map(|&bits| NormalizedCoord::from_bits(bits))
        .collect()
}

fn is_default_emoji(ch: char) -> bool {
    !ch.is_ascii() && CodePointSetData::new::<EmojiPresentation>().contains(ch)
}

fn is_latin_script(ch: char) -> bool {
    let script = CodePointMapData::<Script>::new().get(ch);
    let short = PropertyNamesShort::new().get(script).unwrap_or("");
    let long = PropertyNamesLong::new().get(script).unwrap_or("");
    short.eq_ignore_ascii_case("Latn") || long.eq_ignore_ascii_case("Latin")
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

fn synthetic_oblique_for(font: &RegisteredFont, requested: FontStyle) -> bool {
    if requested == FontStyle::Normal {
        return false;
    }
    match font.slant_range {
        Some((min, max)) => match normalize_style(requested) {
            FontStyle::Oblique(angle) => angle < min || angle > max,
            FontStyle::Italic => max <= 0.0,
            FontStyle::Normal => false,
        },
        None => font.style == FontStyle::Normal,
    }
}

fn score_order(a: (f32, f32, f32), b: (f32, f32, f32)) -> Ordering {
    a.0.total_cmp(&b.0)
        .then_with(|| a.1.total_cmp(&b.1))
        .then_with(|| a.2.total_cmp(&b.2))
}

fn sanitize_weight(value: f32) -> f32 {
    if value.is_finite() {
        value.clamp(1.0, 1000.0)
    } else {
        400.0
    }
}

fn sanitize_stretch(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(50.0, 200.0)
    } else {
        100.0
    }
}

fn ascii_coverage_mask(font: &FontRef<'_>) -> [u64; 2] {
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
fn covers_all_ascii_graphic(mask: [u64; 2], unicode_ranges: &[(u32, u32)]) -> bool {
    (b'!'..=b'~').all(|byte| {
        let code = u32::from(byte);
        mask[(code >> 6) as usize] & (1u64 << (code & 63)) != 0
            && (unicode_ranges.is_empty()
                || unicode_ranges
                    .iter()
                    .any(|&(start, end)| start <= code && code <= end))
    })
}

fn read_base128_u32(bytes: &[u8], offset: &mut usize) -> Result<u32, FontError> {
    let mut result: u32 = 0;
    for i in 0..5 {
        let code = *bytes.get(*offset).ok_or(FontError::DecompressFailed)?;
        *offset += 1;
        if i == 0 && code == 0x80 {
            return Err(FontError::DecompressFailed);
        }
        if (result & 0xfe00_0000) != 0 {
            return Err(FontError::DecompressFailed);
        }
        result = (result << 7) | u32::from(code & 0x7f);
        if (code & 0x80) == 0 {
            return Ok(result);
        }
    }
    Err(FontError::DecompressFailed)
}

fn validate_woff2_bounds(bytes: &[u8]) -> Result<(), FontError> {
    const HEADER_LEN: usize = 48;
    if bytes.len() < HEADER_LEN || &bytes[0..4] != b"wOF2" {
        return Err(FontError::DecompressFailed);
    }
    if &bytes[4..8] == b"ttcf" {
        return Err(FontError::DecompressFailed);
    }
    let num_tables = usize::from(u16::from_be_bytes([bytes[12], bytes[13]]));
    if num_tables == 0 {
        return Err(FontError::DecompressFailed);
    }
    let total_sfnt_size = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) as usize;
    if total_sfnt_size == 0 || total_sfnt_size > MAX_FONT_BYTES {
        return Err(FontError::DecompressFailed);
    }
    let total_compressed_size =
        u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]) as usize;
    if total_compressed_size > bytes.len() {
        return Err(FontError::DecompressFailed);
    }
    let mut offset = HEADER_LEN;
    let mut sum_orig = 12usize
        .checked_add(
            num_tables
                .checked_mul(16)
                .ok_or(FontError::DecompressFailed)?,
        )
        .ok_or(FontError::DecompressFailed)?;
    if sum_orig > MAX_FONT_BYTES {
        return Err(FontError::DecompressFailed);
    }
    let mut sum_data = 0usize;
    for _ in 0..num_tables {
        let flags = *bytes.get(offset).ok_or(FontError::DecompressFailed)?;
        offset += 1;
        let tag_index = flags & 0x3f;
        let format = flags >> 6;
        let mut is_glyf_or_loca = tag_index == 10 || tag_index == 11;
        if tag_index == 63 {
            let raw = bytes
                .get(offset..offset + 4)
                .ok_or(FontError::DecompressFailed)?;
            offset += 4;
            is_glyf_or_loca = raw == b"glyf" || raw == b"loca";
        }
        let orig_length = read_base128_u32(bytes, &mut offset)? as usize;
        let transformed = if is_glyf_or_loca {
            format == 0
        } else {
            format != 0
        };
        let data_length = if transformed {
            read_base128_u32(bytes, &mut offset)? as usize
        } else {
            orig_length
        };
        let padded = orig_length
            .checked_add(3)
            .ok_or(FontError::DecompressFailed)?
            & !3;
        sum_orig = sum_orig
            .checked_add(padded)
            .ok_or(FontError::DecompressFailed)?;
        sum_data = sum_data
            .checked_add(data_length)
            .ok_or(FontError::DecompressFailed)?;
        if sum_orig > MAX_FONT_BYTES || sum_data > MAX_FONT_BYTES {
            return Err(FontError::DecompressFailed);
        }
    }
    Ok(())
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
    let mut sum: usize = 12usize
        .checked_add(
            num_tables
                .checked_mul(16)
                .ok_or(FontError::DecompressFailed)?,
        )
        .ok_or(FontError::DecompressFailed)?;
    if sum > max_sfnt {
        return Err(FontError::DecompressFailed);
    }
    let be32 = |at: usize| -> usize {
        u32::from_be_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]) as usize
    };
    for i in 0..num_tables {
        let off = 44 + i * 20;
        let offset = be32(off + 4);
        let comp_length = be32(off + 8);
        let orig_length = be32(off + 12);
        if comp_length > orig_length {
            return Err(FontError::DecompressFailed);
        }
        match offset.checked_add(comp_length) {
            Some(end) if end <= bytes.len() => {}
            _ => return Err(FontError::DecompressFailed),
        }
        let padded = orig_length
            .checked_add(3)
            .ok_or(FontError::DecompressFailed)?
            & !3;
        sum = sum.checked_add(padded).ok_or(FontError::DecompressFailed)?;
        if sum > max_sfnt {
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
fn metrics_from_skrifa(metrics: &Metrics, size_px: f32) -> FontMetrics {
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
fn weight_match_score_range(requested: f32, min: f32, max: f32) -> f32 {
    let requested = if requested.is_finite() {
        requested.clamp(1.0, 1000.0)
    } else {
        400.0
    };
    if min <= requested && requested <= max {
        return 0.0;
    }
    if requested < min {
        weight_match_score(requested, min)
    } else {
        weight_match_score(requested, max)
    }
}
fn normalize_stretch(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value.clamp(50.0, 200.0)
    } else {
        100.0
    }
}
fn stretch_match_score(requested: f32, candidate: f32) -> f32 {
    let requested = normalize_stretch(requested);
    let candidate = normalize_stretch(candidate);
    if candidate == requested {
        return 0.0;
    }
    let (tier, distance) = if requested <= 100.0 {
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
    tier as f32 * STRETCH_TIER_SCALE + distance
}
fn stretch_match_score_range(requested: f32, min: f32, max: f32) -> f32 {
    let requested = normalize_stretch(requested);
    if min <= requested && requested <= max {
        return 0.0;
    }
    if requested < min {
        stretch_match_score(requested, min)
    } else {
        stretch_match_score(requested, max)
    }
}
fn normalize_style(style: FontStyle) -> FontStyle {
    match style {
        FontStyle::Oblique(angle) if angle.is_finite() => {
            FontStyle::Oblique(angle.clamp(-MAX_OBLIQUE_DEG, MAX_OBLIQUE_DEG))
        }
        FontStyle::Oblique(_) => FontStyle::Oblique(0.0),
        other => other,
    }
}
fn font_style_match_score(requested: FontStyle, font: &RegisteredFont) -> f32 {
    match font.slant_range {
        Some((min, max)) => variable_style_match_score(requested, min, max),
        None => style_match_score(requested, font.style),
    }
}
fn variable_style_match_score(requested: FontStyle, min: f32, max: f32) -> f32 {
    let requested = normalize_style(requested);
    match requested {
        FontStyle::Normal if min <= 0.0 && 0.0 <= max => 0.0,
        FontStyle::Normal => {
            style_match_score(requested, FontStyle::Oblique(0.0_f32.clamp(min, max)))
        }
        FontStyle::Oblique(angle) => {
            style_match_score(requested, FontStyle::Oblique(angle.clamp(min, max)))
        }
        FontStyle::Italic => style_match_score(
            requested,
            FontStyle::Oblique(DEFAULT_OBLIQUE_DEG.clamp(min, max)),
        ),
    }
}
fn style_match_score(requested: FontStyle, candidate: FontStyle) -> f32 {
    let requested = normalize_style(requested);
    let candidate = normalize_style(candidate);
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
            FontStyle::Normal => (3, 0.0),
            FontStyle::Oblique(angle) => (4, -angle),
        },
        FontStyle::Oblique(angle) => match candidate {
            FontStyle::Oblique(other) => oblique_candidate_rank(angle, other, false),
            FontStyle::Italic => oblique_candidate_rank(angle, DEFAULT_OBLIQUE_DEG, true),
            FontStyle::Normal => oblique_candidate_rank(angle, 0.0, false),
        },
    };
    tier as f32 * STYLE_TIER_SCALE + distance
}
fn oblique_candidate_rank(requested: f32, candidate: f32, is_italic: bool) -> (u8, f32) {
    if candidate == requested {
        return (if is_italic { 1 } else { 0 }, 0.0);
    }
    let direction = if requested >= 0.0 { 1.0 } else { -1.0 };
    let same_side = candidate * direction >= 0.0;
    let beyond = (candidate - requested) * direction >= 0.0;
    let prefer_beyond = requested.abs() >= OBLIQUE_THRESHOLD_DEG;
    if same_side && beyond == prefer_beyond {
        (1, (candidate - requested).abs())
    } else if same_side {
        (2, (candidate - requested).abs())
    } else if requested >= 0.0 {
        (6, -candidate)
    } else {
        (5, candidate)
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

#[cfg(test)]
mod tests {
    use super::{
        decode_font_blob, font_style_match_score, metrics_from_skrifa, sanitize_size,
        stretch_match_score_range, style_match_score, validate_woff1_bounds, validate_woff2_bounds,
        weight_match_score, Blob, FontError, FontFaceDescriptors, FontFamilyRef, FontId,
        FontRegistry,
        FontStyle::{Italic, Normal, Oblique},
        GenericFamily, UnicodeRange, MAX_FONT_BYTES,
    };
    use skrifa::instance::{LocationRef, Size};
    use skrifa::metrics::Metrics;
    use skrifa::{FontRef, MetadataProvider};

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
        for size in [0.0_f32, 16.0, 32.0] {
            let metrics = FontRegistry::fallback_metrics(size);
            assert!(metrics.ascent.is_finite() && metrics.descent.is_finite());
            assert!(metrics.units_per_em > 0 && metrics.x_height <= metrics.cap_height);
            assert!((metrics.ascent + metrics.descent + metrics.line_gap - size).abs() < 1e-4);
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

    /// A face that covers no bold weight, even if its font has a weight axis.
    fn regular_face(family: &str) -> FontFaceDescriptors {
        FontFaceDescriptors {
            family: Some(family.into()),
            weight_min: Some(400.0),
            weight_max: Some(400.0),
            ..FontFaceDescriptors::default()
        }
    }

    /// Cargo runs tests in the package and Bazel in the workspace root.
    fn real_font_bytes(name: &str) -> Vec<u8> {
        let candidates = [
            format!("packages/engine/public/fonts/{name}"),
            format!("../engine/public/fonts/{name}"),
        ];
        candidates
            .iter()
            .find_map(|path| std::fs::read(path).ok())
            .unwrap_or_else(|| panic!("test font {name} is missing"))
    }

    fn font_table_offset(bytes: &[u8], tag: &[u8; 4]) -> usize {
        let count = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        for index in 0..count {
            let record = 12 + index * 16;
            if &bytes[record..record + 4] == tag {
                return u32::from_be_bytes([
                    bytes[record + 8],
                    bytes[record + 9],
                    bytes[record + 10],
                    bytes[record + 11],
                ]) as usize;
            }
        }
        panic!("missing font table {tag:?}");
    }

    #[test]
    fn em_box_uses_typo_ascender_and_descender() {
        let mut bytes = real_font_bytes("Arimo.ttf");
        let os2 = font_table_offset(&bytes, b"OS/2");
        let cases = [(693i16, -216i16), (800, -200)];
        for (ascender, descender) in cases {
            bytes[os2 + 68..os2 + 70].copy_from_slice(&ascender.to_be_bytes());
            bytes[os2 + 70..os2 + 72].copy_from_slice(&descender.to_be_bytes());
            let mut registry = FontRegistry::new();
            let ids = registry
                .register_font_bytes(bytes.clone(), Some("Test"), Vec::new())
                .expect("font registers");
            let id = ids[0];
            if ascender == 693 {
                assert_eq!(registry.em_box(id, 16.0), (13.0, 4.0));
                assert_eq!(registry.em_box(id, 8.0), (7.0, 2.0));
            } else {
                assert_eq!(registry.em_box(id, 20.0), (16.0, 4.0));
                assert_eq!(registry.em_box(id, 10.0), (8.0, 2.0));
            }
        }
    }

    #[test]
    fn registered_metrics_match_direct_skrifa_scaling() {
        let bytes = real_font_bytes("Arimo.ttf");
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
            ];
            for (name, got, expected) in pairs {
                assert!(
                    (got - expected).abs() <= 1e-4,
                    "{name} size={size}: got={got} expected={expected}"
                );
            }
        }
    }

    #[test]
    fn normal_beats_negative_oblique_for_italic_and_positive_oblique() {
        let style = style_match_score;
        assert!(style(Italic, Normal) < style(Italic, Oblique(-10.0)));
        assert!(style(Oblique(5.0), Normal) < style(Oblique(5.0), Oblique(-10.0)));
    }

    #[test]
    fn explicit_font_face_defaults_omitted_descriptors() {
        let italic_bytes = real_font_bytes("Arimo-Italic.ttf");
        let mut registry = FontRegistry::new();
        registry
            .register_font_bytes(italic_bytes.clone(), Some("Explicit"), Vec::new())
            .expect("explicit italic-named face registers");
        let face = &registry.fonts[0];
        assert_eq!(face.style, Normal);
        assert_eq!((face.stretch_min, face.stretch_max), (100.0, 100.0));
        assert_eq!((face.weight_min, face.weight_max), (400.0, 700.0));

        let variable_bytes = real_font_bytes("InterVariable.ttf");
        registry
            .register_font_bytes(variable_bytes, Some("Variable"), Vec::new())
            .expect("variable face registers");
        let variable = &registry.fonts[1];
        assert_eq!(variable.style, Normal);
        assert_eq!((variable.stretch_min, variable.stretch_max), (100.0, 100.0));
        assert_eq!((variable.weight_min, variable.weight_max), (100.0, 900.0));

        let mut system = FontRegistry::new();
        system
            .register_font_bytes(italic_bytes, None, Vec::new())
            .expect("system face registers");
        let system_face = &system.fonts[0];
        assert_eq!(system_face.style, Italic);
        assert_eq!(
            (system_face.stretch_min, system_face.stretch_max),
            (100.0, 100.0)
        );
        assert_eq!(
            (system_face.weight_min, system_face.weight_max),
            (400.0, 700.0)
        );
    }

    #[test]
    fn best_in_family_last_registered_wins_on_equal_scores() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let first = registry
            .register_font_bytes(bytes.clone(), Some("Tie"), Vec::new())
            .expect("first registers")[0];
        let second = registry
            .register_font_bytes(bytes, Some("Tie"), Vec::new())
            .expect("second registers")[0];
        assert_eq!(
            registry.best_in_family("Tie", 400.0, Normal, 100.0, Some('a')),
            Some(second)
        );
        assert_ne!(first, second);
    }

    #[test]
    fn best_in_family_result_cache_tracks_chars_and_generation() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let face = registry
            .register_font_bytes(bytes.clone(), Some("Cache"), Vec::new())
            .expect("first registers")[0];
        let hit = |registry: &FontRegistry, family: &str, ch: char| {
            registry.best_in_family(family, 400.0, Normal, 100.0, Some(ch))
        };
        for _ in 0..3 {
            let family = String::from("Cache");
            assert_eq!(hit(&registry, &family, 'a'), Some(face));
            assert_eq!(hit(&registry, &family, '\u{e9}'), Some(face));
            assert_eq!(hit(&registry, &family, '\u{10fffd}'), None);
        }
        let added = registry
            .register_font_bytes(bytes, Some("Cache"), Vec::new())
            .expect("second registers")[0];
        assert_eq!(hit(&registry, "Cache", 'a'), Some(added));
        registry.register_family_alias("CacheAlias", "Cache");
        assert_eq!(hit(&registry, "CacheAlias", 'a'), Some(added));
        let long = "Cache Family With A Very Long Name Beyond Inline";
        let long_face = registry
            .register_font_bytes(real_font_bytes("Arimo.ttf"), Some(long), Vec::new())
            .expect("long family registers")[0];
        assert_eq!(hit(&registry, long, 'a'), Some(long_face));
    }

    #[test]
    fn family_names_match_ascii_case_insensitively() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let face = registry
            .register_font_bytes(bytes, Some("Éclair"), Vec::new())
            .expect("font registers")[0];
        assert_eq!(
            registry.best_in_family("Éclair", 400.0, Normal, 100.0, Some('a')),
            Some(face)
        );
        assert_eq!(
            registry.best_in_family("ÉCLAIR", 400.0, Normal, 100.0, Some('a')),
            Some(face)
        );
        assert_eq!(
            registry.best_in_family("éclair", 400.0, Normal, 100.0, Some('a')),
            None
        );
    }

    #[test]
    fn descriptor_weight_and_style_overrides_win_over_font_attributes() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let regular = registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Face".into()),
                    weight_min: Some(400.0),
                    weight_max: Some(400.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("regular registers")[0];
        let bold = registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Face".into()),
                    weight_min: Some(700.0),
                    weight_max: Some(700.0),
                    style: Some(Italic),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("bold registers")[0];
        assert_eq!(
            registry.resolve(&["Face"], GenericFamily::SansSerif, 400.0, Normal, None),
            Some(regular)
        );
        assert_eq!(
            registry.resolve(&["Face"], GenericFamily::SansSerif, 700.0, Italic, None),
            Some(bold)
        );
    }

    #[test]
    fn best_in_family_ranks_descriptors_before_unicode_coverage() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let face_a = registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Subset".into()),
                    weight_min: Some(400.0),
                    weight_max: Some(400.0),
                    unicode_ranges: vec![UnicodeRange {
                        start: 0x61,
                        end: 0x61,
                    }],
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("face a registers")[0];
        let face_b = registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Subset".into()),
                    weight_min: Some(700.0),
                    weight_max: Some(700.0),
                    unicode_ranges: vec![UnicodeRange {
                        start: 0x62,
                        end: 0x62,
                    }],
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("face b registers")[0];
        assert_eq!(
            registry.best_in_family("Subset", 400.0, Normal, 100.0, Some('a')),
            Some(face_a)
        );
        assert_eq!(
            registry.best_in_family("Subset", 400.0, Normal, 100.0, Some('b')),
            None
        );
        assert_eq!(
            registry.best_in_family("Subset", 700.0, Normal, 100.0, Some('b')),
            Some(face_b)
        );
        let face_b_regular = registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Subset".into()),
                    weight_min: Some(400.0),
                    weight_max: Some(400.0),
                    unicode_ranges: vec![UnicodeRange {
                        start: 0x62,
                        end: 0x62,
                    }],
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("face b regular registers")[0];
        assert_eq!(
            registry.best_in_family("Subset", 400.0, Normal, 100.0, Some('b')),
            Some(face_b_regular)
        );
    }

    #[test]
    fn font_stretch_matches_requested_width() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let condensed = registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Stretch".into()),
                    stretch: Some(75.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("condensed registers")[0];
        let normal = registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Stretch".into()),
                    stretch: Some(100.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("normal registers")[0];
        let resolve = |stretch| {
            registry
                .resolve_detailed(
                    &["Stretch"],
                    GenericFamily::SansSerif,
                    400.0,
                    Normal,
                    stretch,
                    None,
                )
                .map(|resolved| resolved.id)
        };
        assert_eq!(resolve(75.0), Some(condensed));
        assert_eq!(resolve(100.0), Some(normal));
        assert_eq!(resolve(125.0), Some(normal));
    }

    #[test]
    fn fallback_skips_non_covering_font_zero_and_returns_none_when_uncovered() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut single = FontRegistry::new();
        let only = single
            .register_font_bytes(bytes.clone(), Some("Only"), Vec::new())
            .expect("font registers")[0];
        assert_eq!(
            single.resolve(&[], GenericFamily::SansSerif, 400.0, Normal, Some('a')),
            Some(only)
        );
        assert_eq!(
            single.resolve(
                &[],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('\u{4f60}')
            ),
            None
        );
        let cjk_bytes = real_font_bytes("NotoSansCJKjp-Regular.woff2");
        let mut registry = FontRegistry::new();
        registry
            .register_font_bytes(bytes, Some("Latin"), Vec::new())
            .expect("latin registers");
        let cjk = registry
            .register_font_bytes(cjk_bytes, Some("CJK"), Vec::new())
            .expect("cjk registers")[0];
        assert_eq!(
            registry.resolve(
                &[],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('\u{4f60}')
            ),
            Some(cjk)
        );
    }

    fn encode_base128(mut value: u32) -> Vec<u8> {
        let mut bytes = vec![(value & 0x7f) as u8];
        value >>= 7;
        while value > 0 {
            bytes.push(((value & 0x7f) as u8) | 0x80);
            value >>= 7;
        }
        bytes.reverse();
        bytes
    }

    fn woff2_header(num_tables: u16, total_sfnt: u32, total_compressed: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; 48];
        bytes[0..4].copy_from_slice(b"wOF2");
        bytes[12..14].copy_from_slice(&num_tables.to_be_bytes());
        bytes[16..20].copy_from_slice(&total_sfnt.to_be_bytes());
        bytes[20..24].copy_from_slice(&total_compressed.to_be_bytes());
        bytes
    }

    #[test]
    fn woff2_precheck_rejects_oversized_header_and_table_sums() {
        let mut header_bomb = woff2_header(1, MAX_FONT_BYTES as u32 + 1, 0);
        header_bomb.push(0x01);
        header_bomb.extend(encode_base128(1024));
        assert_eq!(
            validate_woff2_bounds(&header_bomb),
            Err(FontError::DecompressFailed)
        );
        let mut registry = FontRegistry::new();
        assert!(matches!(
            registry.register_font_bytes(header_bomb, None, Vec::new()),
            Err(FontError::DecompressFailed)
        ));
        assert!(registry.is_empty());

        let mut table_bomb = woff2_header(1, 1024, 0);
        table_bomb.push(0x01);
        table_bomb.extend(encode_base128(MAX_FONT_BYTES as u32 + 1));
        assert_eq!(
            validate_woff2_bounds(&table_bomb),
            Err(FontError::DecompressFailed)
        );

        let mut transform_bomb = woff2_header(1, 1024, 0);
        transform_bomb.push(0x0a);
        transform_bomb.extend(encode_base128(16));
        transform_bomb.extend(encode_base128(MAX_FONT_BYTES as u32 + 1));
        assert_eq!(
            validate_woff2_bounds(&transform_bomb),
            Err(FontError::DecompressFailed)
        );
    }

    #[test]
    fn woff_prechecks_reject_bad_directories_and_collections() {
        let mut bad = woff2_header(1, 1024, 0);
        bad[4..8].copy_from_slice(b"ttcf");
        bad.push(0x01);
        bad.extend(encode_base128(16));
        assert_eq!(
            validate_woff2_bounds(&bad),
            Err(FontError::DecompressFailed)
        );

        let woff1 = |comp: u32, orig: u32| {
            let mut bytes = vec![0u8; 44];
            bytes[0..4].copy_from_slice(b"wOFF");
            bytes[12..14].copy_from_slice(&1u16.to_be_bytes());
            bytes[16..20].copy_from_slice(&64u32.to_be_bytes());
            bytes.extend_from_slice(b"cmap");
            bytes.extend_from_slice(&64u32.to_be_bytes());
            bytes.extend_from_slice(&comp.to_be_bytes());
            bytes.extend_from_slice(&orig.to_be_bytes());
            bytes.extend_from_slice(&[0; 4]);
            bytes.resize(72, 0);
            bytes
        };
        assert_eq!(
            validate_woff1_bounds(&woff1(16, 8), MAX_FONT_BYTES),
            Err(FontError::DecompressFailed)
        );
        assert_eq!(validate_woff1_bounds(&woff1(8, 8), MAX_FONT_BYTES), Ok(()));
    }

    #[test]
    fn real_woff2_font_still_registers() {
        let bytes = real_font_bytes("inter-latin-variable.woff2");
        let mut registry = FontRegistry::new();
        let ids = registry
            .register_font_bytes(bytes, Some("Inter"), Vec::new())
            .expect("real woff2 registers");
        assert_eq!(ids.len(), 1);
    }

    fn build_two_face_ttc(sfnt: &[u8]) -> Vec<u8> {
        let num_tables = usize::from(u16::from_be_bytes([sfnt[4], sfnt[5]]));
        let records_start = 12usize;
        let records_len = num_tables * 16;
        let dir_len = 12 + records_len;
        let header_len = 12 + 4 * 2;
        let mut table_offsets = Vec::with_capacity(num_tables);
        let mut data = Vec::new();
        for index in 0..num_tables {
            let off = records_start + index * 16;
            let offset =
                u32::from_be_bytes([sfnt[off + 8], sfnt[off + 9], sfnt[off + 10], sfnt[off + 11]])
                    as usize;
            let length = u32::from_be_bytes([
                sfnt[off + 12],
                sfnt[off + 13],
                sfnt[off + 14],
                sfnt[off + 15],
            ]) as usize;
            let table = &sfnt[offset..offset + length];
            while data.len() % 4 != 0 {
                data.push(0);
            }
            table_offsets.push((header_len + 2 * dir_len + data.len()) as u32);
            data.extend_from_slice(table);
        }
        let mut out = Vec::with_capacity(header_len + 2 * dir_len + data.len());
        out.extend_from_slice(b"ttcf");
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&2u32.to_be_bytes());
        out.extend_from_slice(&(header_len as u32).to_be_bytes());
        out.extend_from_slice(&((header_len + dir_len) as u32).to_be_bytes());
        for _ in 0..2 {
            out.extend_from_slice(&sfnt[0..12]);
            for (index, &table_offset) in table_offsets.iter().enumerate() {
                let off = records_start + index * 16;
                out.extend_from_slice(&sfnt[off..off + 8]);
                out.extend_from_slice(&table_offset.to_be_bytes());
                out.extend_from_slice(&sfnt[off + 12..off + 16]);
            }
        }
        out.extend_from_slice(&data);
        out
    }

    #[test]
    fn ttc_faces_share_blob_and_unicode_ranges() {
        let bytes = real_font_bytes("Arimo.ttf");
        let ttc = build_two_face_ttc(&bytes);
        let mut registry = FontRegistry::new();
        let ids = registry
            .register_font_with_descriptors(
                ttc.clone(),
                FontFaceDescriptors {
                    family: Some("TTC".into()),
                    unicode_ranges: vec![UnicodeRange {
                        start: 0x41,
                        end: 0x5a,
                    }],
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("ttc registers");
        assert_eq!(ids.len(), 2);
        assert_eq!(registry.fonts[0].blob, registry.fonts[1].blob);
        assert!(std::sync::Arc::ptr_eq(
            &registry.fonts[0].unicode_ranges,
            &registry.fonts[1].unicode_ranges
        ));
        assert!(registry.covers(0, Some('A')));
        assert!(!registry.covers(0, Some('a')));
    }

    #[test]
    fn cloned_registries_share_font_bytes_and_register_apart() {
        let mut registry = FontRegistry::new();
        let base = registry
            .register_font_with_descriptors(
                real_font_bytes("Arimo.ttf"),
                FontFaceDescriptors {
                    family: Some("Base".into()),
                    unicode_ranges: vec![UnicodeRange {
                        start: 0x41,
                        end: 0x5a,
                    }],
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("base registers")[0];
        registry.set_generic_family(GenericFamily::Serif, "Base");
        registry.register_family_alias("Alias", "Base");
        registry.set_script_fallbacks("Latn", &["Base"]);
        let generation = registry.generation();

        let mut first = registry.clone();
        let mut second = registry.clone();
        for clone in [&first, &second] {
            assert_eq!(clone.font_blob(base), registry.font_blob(base));
            assert_eq!(clone.generation(), generation);
            assert_eq!(clone.families_summary(), registry.families_summary());
            assert_eq!(clone.metrics(base, 16.0), registry.metrics(base, 16.0));
        }

        let mono = decode_font_blob(real_font_bytes("NotoSansMono.ttf")).expect("sfnt decodes");
        let inter = decode_font_blob(real_font_bytes("InterVariable.ttf")).expect("sfnt decodes");
        let mono_id = first
            .register_font_blob(mono.clone(), regular_face("Mono"))
            .expect("mono registers")[0];
        let inter_id = second
            .register_font_blob(inter.clone(), regular_face("Inter"))
            .expect("inter registers")[0];
        assert_eq!(mono_id, inter_id, "both take the next free id");
        assert_eq!(first.font_blob(mono_id), Some((&mono, 0)));
        assert_eq!(second.font_blob(inter_id), Some((&inter, 0)));
        assert_eq!((registry.len(), registry.generation()), (1, generation));

        assert!(first.replace_font_blob(base, mono, 0));
        assert!(second.replace_font_blob(base, inter, 0));
        let resolve = |registry: &FontRegistry| {
            registry.resolve(&["Alias"], GenericFamily::Serif, 400.0, Normal, Some('A'))
        };
        assert_eq!(resolve(&registry), Some(base));
        assert_eq!(resolve(&second), Some(base));
        assert_ne!(first.font_blob(base), registry.font_blob(base));
        assert_eq!(second.font_blob(base), second.font_blob(inter_id));
    }

    #[test]
    fn synthetic_bold_threshold_matches_600_boundary() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Under".into()),
                    weight_min: Some(400.0),
                    weight_max: Some(599.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("under registers");
        registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("At".into()),
                    weight_min: Some(400.0),
                    weight_max: Some(600.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("at registers");
        let under = registry
            .resolve_detailed(
                &["Under"],
                GenericFamily::SansSerif,
                600.0,
                Normal,
                100.0,
                None,
            )
            .expect("under resolves");
        assert!(under.synthetic_bold);
        let at = registry
            .resolve_detailed(
                &["At"],
                GenericFamily::SansSerif,
                600.0,
                Normal,
                100.0,
                None,
            )
            .expect("at resolves");
        assert!(!at.synthetic_bold);
        let below = registry
            .resolve_detailed(
                &["At"],
                GenericFamily::SansSerif,
                599.0,
                Normal,
                100.0,
                None,
            )
            .expect("below resolves");
        assert!(!below.synthetic_bold);
    }

    #[test]
    fn resolved_weight_clamps_to_face_weight_range() {
        let bytes = real_font_bytes("InterVariable.ttf");
        let mut registry = FontRegistry::new();
        registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Inter".into()),
                    weight_min: Some(600.0),
                    weight_max: Some(900.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("variable font registers");
        let low = registry
            .resolve_detailed(
                &[],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                100.0,
                Some('a'),
            )
            .expect("single face resolves");
        assert_eq!(low.weight, 600.0);
        let high = registry
            .resolve_detailed(
                &[],
                GenericFamily::SansSerif,
                950.0,
                Normal,
                100.0,
                Some('a'),
            )
            .expect("single face resolves");
        assert_eq!(high.weight, 900.0);
        let mid = registry
            .resolve_detailed(
                &[],
                GenericFamily::SansSerif,
                750.0,
                Normal,
                100.0,
                Some('a'),
            )
            .expect("single face resolves");
        assert_eq!(mid.weight, 750.0);

        registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Fallback".into()),
                    weight_min: Some(100.0),
                    weight_max: Some(900.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("fallback registers");
        let selected = registry
            .resolve_detailed(
                &["Inter"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                100.0,
                Some('a'),
            )
            .expect("named face resolves");
        assert_eq!(selected.weight, 600.0);
    }

    #[test]
    fn oblique_requests_rank_italic_and_normal_faces() {
        let style = style_match_score;
        assert!(style(Oblique(14.0), Italic) < style(Oblique(14.0), Oblique(10.0)));
        assert!(style(Oblique(5.0), Normal) < style(Oblique(5.0), Oblique(10.0)));
        assert!(style(Oblique(20.0), Italic) < style(Oblique(20.0), Oblique(10.0)));
        assert!(style(Oblique(-20.0), Oblique(10.0)) < style(Oblique(-20.0), Italic));
        assert!(style(Oblique(14.0), Oblique(14.0)) < style(Oblique(14.0), Italic));
    }

    #[test]
    fn resolve_ordered_detailed_respects_interleaved_css_order() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let first = registry
            .register_font_bytes(bytes.clone(), Some("First"), Vec::new())
            .expect("first registers")[0];
        let generic = registry
            .register_font_bytes(bytes, Some("Generic"), Vec::new())
            .expect("generic registers")[0];
        registry.set_generic_family(GenericFamily::Serif, "Generic");
        let list = [
            FontFamilyRef::Named("Missing"),
            FontFamilyRef::Generic(GenericFamily::Serif),
            FontFamilyRef::Named("First"),
        ];
        let resolved = registry
            .resolve_ordered_detailed(&list, 400.0, Normal, 100.0, Some('a'))
            .expect("ordered resolves");
        assert_eq!(resolved.id, generic);
        let list = [
            FontFamilyRef::Named("First"),
            FontFamilyRef::Generic(GenericFamily::Serif),
        ];
        let resolved = registry
            .resolve_ordered_detailed(&list, 400.0, Normal, 100.0, Some('a'))
            .expect("ordered resolves");
        assert_eq!(resolved.id, first);
    }

    #[test]
    fn single_font_fast_path_checks_ascii_mask_and_synthesis() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let id = registry
            .register_font_with_descriptors(bytes, regular_face("Only"))
            .expect("font registers")[0];
        let resolved = registry
            .resolve_detailed(
                &[],
                GenericFamily::SansSerif,
                700.0,
                Italic,
                100.0,
                Some('A'),
            )
            .expect("single font resolves");
        assert_eq!(resolved.id, id);
        assert!(resolved.synthetic_bold && resolved.synthetic_oblique);
        assert!(registry
            .resolve_detailed(
                &[],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                100.0,
                Some('\u{4f60}')
            )
            .is_none());
    }

    #[test]
    fn resolve_detailed_reports_synthetic_bold_and_oblique() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        registry
            .register_font_with_descriptors(bytes.clone(), regular_face("Only"))
            .expect("font registers");
        let plain = registry
            .resolve_detailed(
                &["Only"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                100.0,
                Some('a'),
            )
            .expect("plain resolves");
        assert!(!plain.synthetic_bold && !plain.synthetic_oblique);
        let synthesized = registry
            .resolve_detailed(
                &["Only"],
                GenericFamily::SansSerif,
                700.0,
                Italic,
                100.0,
                Some('a'),
            )
            .expect("synthesized resolves");
        assert!(synthesized.synthetic_bold && synthesized.synthetic_oblique);
        registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("BoldItalic".into()),
                    weight_min: Some(700.0),
                    weight_max: Some(700.0),
                    style: Some(Italic),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("bold italic registers");
        let native = registry
            .resolve_detailed(
                &["BoldItalic"],
                GenericFamily::SansSerif,
                700.0,
                Italic,
                100.0,
                Some('a'),
            )
            .expect("native resolves");
        assert!(!native.synthetic_bold && !native.synthetic_oblique);
    }

    fn encode_fixed(value: f32) -> [u8; 4] {
        ((value * 65536.0).round() as i32).to_be_bytes()
    }

    fn build_variable_font(axes: &[(&[u8; 4], f32, f32, f32)]) -> Vec<u8> {
        let fvar_len = 16 + axes.len() * 20;
        let table_offset = 28usize;
        let mut out = Vec::with_capacity(table_offset + fvar_len);
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        out.extend_from_slice(b"fvar");
        out.extend_from_slice(&0u32.to_be_bytes());
        out.extend_from_slice(&(table_offset as u32).to_be_bytes());
        out.extend_from_slice(&(fvar_len as u32).to_be_bytes());
        out.extend_from_slice(&1u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&16u16.to_be_bytes());
        out.extend_from_slice(&2u16.to_be_bytes());
        out.extend_from_slice(&(axes.len() as u16).to_be_bytes());
        out.extend_from_slice(&20u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        for (tag, min, default, max) in axes {
            out.extend_from_slice(*tag);
            out.extend_from_slice(&encode_fixed(*min));
            out.extend_from_slice(&encode_fixed(*default));
            out.extend_from_slice(&encode_fixed(*max));
            out.extend_from_slice(&0u16.to_be_bytes());
            out.extend_from_slice(&0u16.to_be_bytes());
        }
        out
    }

    fn build_static_font() -> Vec<u8> {
        let mut out = Vec::with_capacity(12);
        out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&[0u8; 6]);
        out
    }

    #[test]
    fn explicit_font_face_reads_variable_slant_and_width_axes() {
        let bytes =
            build_variable_font(&[(b"slnt", -10.0, 0.0, 0.0), (b"wdth", 75.0, 100.0, 125.0)]);
        let mut registry = FontRegistry::new();
        let ids = registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Variable".into()),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("variable face registers");
        let face = &registry.fonts[0];
        assert_eq!(face.style, Oblique(10.0));
        assert_eq!(face.slant_range, Some((0.0, 10.0)));
        assert_eq!((face.stretch_min, face.stretch_max), (75.0, 125.0));
        assert_eq!((face.weight_min, face.weight_max), (400.0, 400.0));
        assert_eq!(font_style_match_score(Normal, face), 0.0);
        assert_eq!(font_style_match_score(Oblique(5.0), face), 0.0);
        assert_eq!(font_style_match_score(Oblique(10.0), face), 0.0);
        assert!(font_style_match_score(Oblique(20.0), face) > 0.0);
        assert!(font_style_match_score(Italic, face) < style_match_score(Italic, Normal));
        let resolve = |style, stretch| {
            registry
                .resolve_detailed(
                    &["Variable"],
                    GenericFamily::SansSerif,
                    400.0,
                    style,
                    stretch,
                    None,
                )
                .expect("variable face resolves")
        };
        assert_eq!(resolve(Normal, 100.0).id, ids[0]);
        assert!(!resolve(Normal, 100.0).synthetic_oblique);
        assert!(!resolve(Oblique(5.0), 80.0).synthetic_oblique);
        assert!(!resolve(Oblique(10.0), 125.0).synthetic_oblique);
        assert!(resolve(Oblique(20.0), 100.0).synthetic_oblique);
        assert!(!resolve(Italic, 100.0).synthetic_oblique);
    }

    #[test]
    fn variable_width_and_slant_ranges_drive_matching() {
        assert_eq!(stretch_match_score_range(100.0, 75.0, 125.0), 0.0);
        assert_eq!(stretch_match_score_range(75.0, 75.0, 125.0), 0.0);
        assert_eq!(stretch_match_score_range(125.0, 75.0, 125.0), 0.0);
        assert!(stretch_match_score_range(60.0, 75.0, 125.0) > 0.0);
        assert!(stretch_match_score_range(140.0, 75.0, 125.0) > 0.0);

        let variable =
            build_variable_font(&[(b"slnt", -10.0, 0.0, 0.0), (b"wdth", 75.0, 100.0, 125.0)]);
        let mut registry = FontRegistry::new();
        let variable_id = registry
            .register_font_with_descriptors(
                variable,
                FontFaceDescriptors {
                    family: Some("Match".into()),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("variable face registers")[0];
        let static_id = registry
            .register_font_with_descriptors(
                build_static_font(),
                FontFaceDescriptors {
                    family: Some("Match".into()),
                    style: Some(Oblique(20.0)),
                    stretch: Some(100.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("static face registers")[0];
        let select = |style, stretch| {
            registry
                .resolve_detailed(
                    &["Match"],
                    GenericFamily::SansSerif,
                    400.0,
                    style,
                    stretch,
                    None,
                )
                .expect("face resolves")
                .id
        };
        assert_eq!(select(Normal, 80.0), variable_id);
        assert_eq!(select(Oblique(5.0), 80.0), variable_id);
        assert_eq!(select(Oblique(5.0), 125.0), variable_id);
        assert_eq!(select(Oblique(20.0), 100.0), static_id);
    }

    #[test]
    fn explicit_descriptors_and_system_fonts_ignore_variation_axes() {
        let variable =
            build_variable_font(&[(b"slnt", -10.0, 0.0, 0.0), (b"wdth", 75.0, 100.0, 125.0)]);
        let mut overridden = FontRegistry::new();
        overridden
            .register_font_with_descriptors(
                variable.clone(),
                FontFaceDescriptors {
                    family: Some("Override".into()),
                    style: Some(Italic),
                    stretch: Some(75.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("overridden face registers");
        let face = &overridden.fonts[0];
        assert_eq!(face.style, Italic);
        assert_eq!(face.slant_range, None);
        assert_eq!((face.stretch_min, face.stretch_max), (75.0, 75.0));

        let mut system = FontRegistry::new();
        system
            .register_font_inner(
                variable.clone(),
                FontFaceDescriptors {
                    family: Some("System".into()),
                    ..FontFaceDescriptors::default()
                },
                false,
            )
            .expect("system face registers");
        let system_face = &system.fonts[0];
        assert_eq!(system_face.style, Normal);
        assert_eq!(system_face.slant_range, None);
        assert_eq!(
            (system_face.stretch_min, system_face.stretch_max),
            (100.0, 100.0)
        );

        let mut static_face = FontRegistry::new();
        static_face
            .register_font_with_descriptors(
                build_static_font(),
                FontFaceDescriptors {
                    family: Some("Static".into()),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("static face registers");
        let face = &static_face.fonts[0];
        assert_eq!(face.style, Normal);
        assert_eq!(face.slant_range, None);
        assert_eq!((face.stretch_min, face.stretch_max), (100.0, 100.0));
        assert_eq!((face.weight_min, face.weight_max), (400.0, 400.0));

        let degenerate = build_variable_font(&[
            (b"slnt", -10.0, -10.0, -10.0),
            (b"wdth", 100.0, 100.0, 100.0),
        ]);
        let mut degenerate_registry = FontRegistry::new();
        degenerate_registry
            .register_font_with_descriptors(
                degenerate,
                FontFaceDescriptors {
                    family: Some("Degenerate".into()),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("degenerate face registers");
        let face = &degenerate_registry.fonts[0];
        assert_eq!(face.style, Normal);
        assert_eq!(face.slant_range, None);
        assert_eq!((face.stretch_min, face.stretch_max), (100.0, 100.0));
    }

    #[test]
    fn normalized_coords_map_weight_and_optical_size() {
        let bytes =
            build_variable_font(&[(b"wght", 100.0, 400.0, 900.0), (b"opsz", 8.0, 14.0, 32.0)]);
        let mut registry = FontRegistry::new();
        let id = registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Coords".into()),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("variable face registers")[0];
        assert_eq!(registry.normalized_coords(id, 400.0, None), vec![0, 0]);
        let heavy = registry.normalized_coords(id, 900.0, Some(32.0));
        assert_eq!(heavy.len(), 2);
        assert!(heavy[0] > 16_000 && heavy[1] > 16_000);
        let light = registry.normalized_coords(id, 100.0, Some(8.0));
        assert!(light[0] < -16_000 && light[1] < -16_000);
        let unknown = FontId::from_index(99).expect("id builds");
        assert!(registry.normalized_coords(unknown, 400.0, None).is_empty());
        let static_id = registry
            .register_font_with_descriptors(
                build_static_font(),
                FontFaceDescriptors {
                    family: Some("Static".into()),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("static face registers")[0];
        assert!(registry
            .normalized_coords(static_id, 400.0, Some(16.0))
            .is_empty());
    }

    #[test]
    fn a_blank_glyph_has_an_extent_without_ink() {
        for file in ["Arimo.ttf", "InterVariable.ttf"] {
            let bytes = real_font_bytes(file);
            let mut registry = FontRegistry::new();
            let id = registry
                .register_font_bytes(bytes.clone(), Some("Extent"), Vec::new())
                .expect("font registers")[0];
            let font = FontRef::from_index(&bytes, 0).expect("font parses");
            let glyph = |ch: char| font.charmap().map(ch).expect("a glyph").to_u32();
            let extent = |glyph: u32| registry.glyph_extent(id, glyph, 16.0, &[]);
            assert_eq!(extent(glyph(' ')), Some([0.0; 4]), "{file}");
            let ink = registry.glyph_ink_bounds(id, glyph('A'), 16.0, &[]);
            assert_eq!(extent(glyph('A')), ink, "{file}");
            assert_eq!(extent(u32::MAX), None, "{file}");
        }
    }

    #[test]
    fn a_trusted_face_without_outlines_bounds_each_glyph_by_its_font_box() {
        let mut registry = FontRegistry::new();
        let mut register = |file: &str| {
            let bytes = real_font_bytes(file);
            let ids = registry.register_font_bytes(bytes, Some(file), Vec::new());
            ids.expect("font registers")[0]
        };
        let (full, bare) = (register("NotoSans.ttf"), register("NotoSans.shaping.otf"));
        assert_eq!(registry.glyph_extent(bare, 1, 16.0, &[]), None);
        registry.trust_font_box(bare);
        let bytes = real_font_bytes("NotoSans.ttf");
        let font = FontRef::from_index(&bytes, 0).expect("font parses");
        for (_, glyph) in font.charmap().mappings() {
            let glyph = glyph.to_u32();
            let [left, bottom, right, top] = registry
                .glyph_extent(full, glyph, 16.0, &[])
                .expect("an outline");
            let bounds = registry
                .glyph_extent(bare, glyph, 16.0, &[])
                .expect("a box");
            // The two are scaled with different rounding.
            let near = 0.05;
            assert!(
                bounds[0] - near <= left && bounds[1] - near <= bottom,
                "{glyph}"
            );
            assert!(
                bounds[2] + near >= right && bounds[3] + near >= top,
                "{glyph}"
            );
        }
        let heavy = registry.normalized_coords(bare, 900.0, None);
        assert_eq!(registry.glyph_extent(bare, 1, 16.0, &heavy), None);
        assert_eq!(registry.glyph_extent(bare, u32::MAX, 16.0, &[]), None);
    }

    #[test]
    fn glyph_metrics_report_ink_bounds_and_advances() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let id = registry
            .register_font_bytes(bytes.clone(), Some("Metrics"), Vec::new())
            .expect("font registers")[0];
        let font = FontRef::from_index(&bytes, 0).expect("font parses");
        let glyph_id = font.charmap().map('A').expect("glyph A").to_u32();
        let advance = registry
            .glyph_advance(id, glyph_id, 16.0, &[])
            .expect("advance");
        assert!(advance > 0.0);
        let advance_32 = registry
            .glyph_advance(id, glyph_id, 32.0, &[])
            .expect("advance");
        assert!((advance_32 - advance * 2.0).abs() < 1e-3);
        let bounds = registry
            .glyph_ink_bounds(id, glyph_id, 16.0, &[])
            .expect("bounds");
        assert!(bounds[0] < bounds[2] && bounds[1] < bounds[3]);
        assert!(bounds[2] - bounds[0] > 0.0 && bounds[3] - bounds[1] > 0.0);
        let bounds_32 = registry
            .glyph_ink_bounds(id, glyph_id, 32.0, &[])
            .expect("bounds");
        assert!((bounds_32[2] - bounds[2] * 2.0).abs() < 1e-3);
        assert!(registry.glyph_advance(id, u32::MAX, 16.0, &[]).is_none());
        assert!(registry.glyph_ink_bounds(id, u32::MAX, 16.0, &[]).is_none());
        let unknown = FontId::from_index(99).expect("id builds");
        assert!(registry
            .glyph_advance(unknown, glyph_id, 16.0, &[])
            .is_none());
        assert!(registry
            .glyph_ink_bounds(unknown, glyph_id, 16.0, &[])
            .is_none());
        let var_bytes = real_font_bytes("InterVariable.ttf");
        let var_id = registry
            .register_font_bytes(var_bytes.clone(), Some("VarMetrics"), Vec::new())
            .expect("variable font registers")[0];
        let var_font = FontRef::from_index(&var_bytes, 0).expect("font parses");
        let var_gid = var_font.charmap().map('a').expect("glyph a").to_u32();
        let light = registry.normalized_coords(var_id, 100.0, None);
        let heavy = registry.normalized_coords(var_id, 900.0, None);
        let light_advance = registry
            .glyph_advance(var_id, var_gid, 16.0, &light)
            .expect("light advance");
        let heavy_advance = registry
            .glyph_advance(var_id, var_gid, 16.0, &heavy)
            .expect("heavy advance");
        assert!(light_advance > 0.0 && heavy_advance > 0.0);
        assert_ne!(light_advance, heavy_advance);
    }

    #[test]
    fn family_aliases_resolve_case_insensitively() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let primary = registry
            .register_font_bytes(bytes.clone(), Some("Primary"), Vec::new())
            .expect("primary registers")[0];
        let target = registry
            .register_font_bytes(bytes, Some("Target"), Vec::new())
            .expect("target registers")[0];
        let before = registry.generation();
        registry.register_family_alias("Alias", "Target");
        assert_eq!(registry.generation(), before.wrapping_add(1));
        let resolve = |registry: &FontRegistry, name: &str| {
            registry.resolve(&[name], GenericFamily::SansSerif, 400.0, Normal, Some('a'))
        };
        assert_eq!(resolve(&registry, "Alias"), Some(target));
        assert_eq!(resolve(&registry, "ALIAS"), Some(target));
        let detailed = registry
            .resolve_detailed(
                &["alias"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                100.0,
                Some('a'),
            )
            .expect("alias resolves");
        assert_eq!(detailed.id, target);
        let ordered = registry
            .resolve_ordered_detailed(
                &[FontFamilyRef::Named("Alias")],
                400.0,
                Normal,
                100.0,
                Some('a'),
            )
            .expect("ordered alias resolves");
        assert_eq!(ordered.id, target);
        assert_eq!(resolve(&registry, "Primary"), Some(primary));
        registry.register_family_alias("alias", "Primary");
        assert_eq!(resolve(&registry, "Alias"), Some(primary));
    }

    #[test]
    fn appended_fallback_family_precedes_registered_scan() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let range = |ch: u8| {
            vec![UnicodeRange {
                start: u32::from(ch),
                end: u32::from(ch),
            }]
        };
        let primary = registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Primary".into()),
                    unicode_ranges: range(b'a'),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("primary registers")[0];
        let other = registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Other".into()),
                    unicode_ranges: range(b'b'),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("other registers")[0];
        let fallback = registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Fallback".into()),
                    unicode_ranges: range(b'b'),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("fallback registers")[0];
        assert_eq!(
            registry.resolve(
                &["Primary"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('b')
            ),
            Some(other)
        );
        registry.append_fallback_family("Fallback");
        assert_eq!(
            registry.resolve(
                &["Primary"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('b')
            ),
            Some(fallback)
        );
        assert_eq!(
            registry.resolve(
                &["Primary"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('a')
            ),
            Some(primary)
        );
        registry.set_generic_family(GenericFamily::SansSerif, "Other");
        assert_eq!(
            registry.resolve(
                &["Primary"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('b')
            ),
            Some(other)
        );
        let ordered = registry
            .resolve_ordered_detailed(
                &[FontFamilyRef::Named("Primary")],
                400.0,
                Normal,
                100.0,
                Some('b'),
            )
            .expect("ordered fallback resolves");
        assert_eq!(ordered.id, fallback);
    }

    #[test]
    fn script_fallbacks_cover_requested_character() {
        let latin = real_font_bytes("Arimo.ttf");
        let cjk = real_font_bytes("NotoSansCJKjp-Regular.woff2");
        let mut registry = FontRegistry::new();
        let primary = registry
            .register_font_with_descriptors(
                latin,
                FontFaceDescriptors {
                    family: Some("Primary".into()),
                    unicode_ranges: vec![UnicodeRange {
                        start: u32::from(b'a'),
                        end: u32::from(b'a'),
                    }],
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("primary registers")[0];
        let other = registry
            .register_font_bytes(cjk.clone(), Some("OtherCJK"), Vec::new())
            .expect("other registers")[0];
        let script = registry
            .register_font_bytes(cjk, Some("ScriptCJK"), Vec::new())
            .expect("script registers")[0];
        assert_eq!(
            registry.resolve(
                &["Primary"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('\u{4f60}')
            ),
            Some(other)
        );
        registry.set_script_fallbacks("Hani", &["ScriptCJK"]);
        assert_eq!(
            registry.resolve(
                &["Primary"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('\u{4f60}')
            ),
            Some(script)
        );
        assert_eq!(
            registry.resolve(
                &["Primary"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('a')
            ),
            Some(primary)
        );
        let ordered = registry
            .resolve_ordered_detailed(
                &[FontFamilyRef::Named("Primary")],
                400.0,
                Normal,
                100.0,
                Some('\u{4f60}'),
            )
            .expect("ordered script fallback resolves");
        assert_eq!(ordered.id, script);
    }

    #[test]
    fn replace_font_blob_keeps_id_and_descriptors() {
        let arimo = real_font_bytes("Arimo.ttf");
        let inter = real_font_bytes("InterVariable.ttf");
        let mut registry = FontRegistry::new();
        let id = registry
            .register_font_with_descriptors(
                arimo,
                FontFaceDescriptors {
                    family: Some("Upgrade".into()),
                    weight_min: Some(500.0),
                    weight_max: Some(700.0),
                    style: Some(Italic),
                    stretch: Some(80.0),
                    unicode_ranges: vec![UnicodeRange {
                        start: 0x41,
                        end: 0x5a,
                    }],
                },
            )
            .expect("font registers")[0];
        let before_generation = registry.generation();
        let inter_blob = Blob::from(inter.clone());
        assert!(registry.replace_font_blob(id, inter_blob.clone(), 0));
        assert_eq!(registry.len(), 1);
        assert_eq!(registry.generation(), before_generation.wrapping_add(1));
        let (data, face_index) = registry.font_data(id).expect("font data");
        assert_eq!(data, inter.as_slice());
        assert_eq!(face_index, 0);
        let inter_font = FontRef::from_index(&inter, 0).expect("font parses");
        let expected = metrics_from_skrifa(
            &Metrics::new(&inter_font, Size::new(16.0), LocationRef::default()),
            16.0,
        );
        assert_eq!(registry.metrics(id, 16.0).expect("metrics"), expected);
        let mut fresh = FontRegistry::new();
        let fresh_id = fresh
            .register_font_blob(inter_blob.clone(), regular_face("Fresh"))
            .expect("fresh face registers")[0];
        assert_eq!(registry.em_box(id, 1000.0), fresh.em_box(fresh_id, 1000.0));
        let face = &registry.fonts[id.index() as usize];
        assert_eq!(face.family, "Upgrade");
        assert_eq!((face.weight_min, face.weight_max), (500.0, 700.0));
        assert_eq!(face.style, Italic);
        assert_eq!((face.stretch_min, face.stretch_max), (80.0, 80.0));
        assert!(face.has_variable_wght);
        let resolved = registry
            .resolve_detailed(
                &["Upgrade"],
                GenericFamily::SansSerif,
                600.0,
                Italic,
                80.0,
                Some('A'),
            )
            .expect("font resolves");
        assert_eq!(resolved.id, id);
        let summary = registry.families_summary();
        assert_eq!(summary.len(), 1);
        assert_eq!(summary[0].name, "Upgrade");
        assert!(summary[0].has_variable_wght);
        assert!(!registry.replace_font_blob(id, Blob::from(b"bad".to_vec()), 0));
        assert_eq!(
            registry.font_data(id).expect("font data").0,
            inter.as_slice()
        );
        let unknown = FontId::from_index(99).expect("id builds");
        assert!(!registry.replace_font_blob(unknown, inter_blob, 0));
    }

    #[test]
    fn replace_font_blob_shares_blob_and_keeps_remaining_fonts() {
        let bytes = real_font_bytes("Arimo.ttf");
        let mut registry = FontRegistry::new();
        let first = registry
            .register_font_bytes(bytes.clone(), Some("First"), Vec::new())
            .expect("first registers")[0];
        let second = registry
            .register_font_bytes(bytes.clone(), Some("Second"), Vec::new())
            .expect("second registers")[0];
        assert_eq!(registry.len(), 2);
        let before = registry.generation();
        let second_blob = registry.font_blob(second).expect("second blob").0.clone();
        assert!(registry.replace_font_blob(first, second_blob.clone(), 0));
        assert_eq!(registry.generation(), before.wrapping_add(1));
        assert_eq!(registry.len(), 2);
        assert!(!registry.is_empty());
        assert_eq!(registry.font_blob(first), Some((&second_blob, 0)));
        assert_eq!(registry.font_blob(second), Some((&second_blob, 0)));
        let unknown = FontId::from_index(99).expect("id builds");
        assert!(!registry.replace_font_blob(unknown, second_blob, 0));
        assert_eq!(
            registry.resolve(
                &["First"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('a')
            ),
            Some(first)
        );
        assert_eq!(
            registry.resolve(
                &["Second"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                Some('a')
            ),
            Some(second)
        );
    }

    #[test]
    fn families_summary_lists_faces_and_weights() {
        let bytes = real_font_bytes("NotoSansHebrew.ttf");
        let var_bytes = real_font_bytes("InterVariable.ttf");
        let mut registry = FontRegistry::new();
        registry
            .register_font_with_descriptors(
                bytes.clone(),
                FontFaceDescriptors {
                    family: Some("Fam".into()),
                    weight_min: Some(400.0),
                    weight_max: Some(400.0),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("regular registers");
        registry
            .register_font_with_descriptors(
                bytes,
                FontFaceDescriptors {
                    family: Some("Fam".into()),
                    weight_min: Some(700.0),
                    weight_max: Some(700.0),
                    style: Some(Italic),
                    ..FontFaceDescriptors::default()
                },
            )
            .expect("italic registers");
        registry
            .register_font_bytes(var_bytes, Some("Var"), Vec::new())
            .expect("variable registers");
        let summary = registry.families_summary();
        assert_eq!(summary.len(), 2);
        assert_eq!(summary[0].name, "Fam");
        assert_eq!(summary[0].face_count, 2);
        assert_eq!(summary[0].weights, vec![400.0, 700.0]);
        assert!(!summary[0].has_variable_wght);
        assert_eq!(summary[1].name, "Var");
        assert_eq!(summary[1].face_count, 1);
        assert!(summary[1].has_variable_wght);
    }

    #[test]
    fn mono_advance_per_em_uses_generic_monospace() {
        let bytes = real_font_bytes("NotoSansMono.ttf");
        let mut registry = FontRegistry::new();
        registry
            .register_font_bytes(bytes.clone(), Some("Mono"), Vec::new())
            .expect("mono registers");
        assert_eq!(registry.mono_advance_per_em(), 0.0);
        registry.set_generic_family(GenericFamily::Monospace, "Mono");
        let advance = registry.mono_advance_per_em();
        assert!(advance > 0.0 && advance < 2.0, "advance={advance}");
        let font = FontRef::from_index(&bytes, 0).expect("font parses");
        let glyph_id = font.charmap().map('M').expect("glyph M");
        let unscaled = Size::unscaled();
        let glyph_advance = font
            .glyph_metrics(unscaled, LocationRef::default())
            .advance_width(glyph_id)
            .expect("glyph advance");
        let upem = f32::from(Metrics::new(&font, unscaled, LocationRef::default()).units_per_em);
        let expected = glyph_advance / upem;
        assert!((advance - expected).abs() < 1e-4);
    }

    #[test]
    fn coverage_pages_stop_at_the_cap() {
        let mut registry = FontRegistry::new();
        registry
            .register_font_bytes(real_font_bytes("Arimo.ttf"), Some("Cap"), Vec::new())
            .expect("font registers");
        for page in 1..=4351u32 {
            let Some(ch) = char::from_u32((page << 8) | 0x20) else {
                continue;
            };
            let _ = registry.covers(0, Some(ch));
        }
        assert_eq!(registry.memo.lock().coverage.len(), 4096);
        assert!(registry.covers(0, Some('A')));
    }

    #[test]
    fn over_long_language_tag_is_ignored() {
        let mut registry = FontRegistry::new();
        registry
            .register_font_bytes(real_font_bytes("Arimo.ttf"), Some("Lang"), Vec::new())
            .expect("font registers");
        assert!(registry
            .language_fallback_families(Some('ก'), Some(&"x".repeat(100_000)))
            .is_empty());
    }
}
