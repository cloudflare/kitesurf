// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Thin, wasm32-first font registry backed by `skrifa` and `wuff`.

mod decode;
mod face_memo;
mod glyph_geometry;
mod match_score;
mod memo;
mod registry;
mod resolve;

pub use self::decode::decode_font_blob;

use std::fmt;
use std::mem::size_of;
use std::num::NonZeroU32;
use std::sync::{Arc, OnceLock};

use linebender_resource_handle::Blob;
use skrifa::raw::ReadError;

use self::face_memo::SharedMemo;
use self::glyph_geometry::FaceTables;
use self::memo::SharedLookup;
use self::registry::{FamilyAlias, GenerationChange};

const _: () = assert!(size_of::<FontId>() == 4);
const _: () = assert!(size_of::<Option<FontId>>() == 4);

const GENERIC_COUNT: usize = 7;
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

#[cfg(test)]
mod tests;
