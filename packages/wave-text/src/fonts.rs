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
mod tests;
