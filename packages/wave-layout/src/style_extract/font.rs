// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Font family list, caps mode and used font size.
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

use style::values::computed::font::FontFamilyList;
use wave_text::fonts::GenericFamily;

use super::hash::StyleHash;
use crate::context::KeyHasher;

/// One entry of a CSS `font-family` list in declaration order.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum FontFamilyEntry {
    Named(Arc<str>),
    Generic(GenericFamily),
}

#[derive(Clone, Debug)]
pub(super) struct FontStyleData {
    pub(super) families: Box<[FontFamilyEntry]>,
    pub(super) variant_caps: FontVariantCapsMode,
    pub(super) feature_settings: Box<[([u8; 4], u32)]>,
    /// Stylo's shared family list; one allocation means equal families with no scan.
    pub(super) stylo_families: Option<FontFamilyList>,
    /// FNV-1a of the family list, so a style's font key needs no scan of the names.
    pub(super) families_hash: u64,
}

/// Font family list plus the caps and feature settings that shape its text.
#[derive(Clone, Debug, Default)]
pub struct FontFamilies(pub(super) Option<Arc<FontStyleData>>);

impl FontFamilies {
    pub fn new(
        families: Vec<FontFamilyEntry>,
        variant_caps: FontVariantCapsMode,
        feature_settings: Vec<([u8; 4], u32)>,
    ) -> Self {
        Self::with_stylo(families, variant_caps, feature_settings, None)
    }

    pub(super) fn with_stylo(
        families: Vec<FontFamilyEntry>,
        variant_caps: FontVariantCapsMode,
        feature_settings: Vec<([u8; 4], u32)>,
        stylo_families: Option<FontFamilyList>,
    ) -> Self {
        if families.is_empty()
            && variant_caps == FontVariantCapsMode::Normal
            && feature_settings.is_empty()
        {
            return Self(None);
        }
        let families_hash = family_list_hash(&families);
        Self(Some(Arc::new(FontStyleData {
            families: families.into_boxed_slice(),
            variant_caps,
            feature_settings: feature_settings.into_boxed_slice(),
            stylo_families,
            families_hash,
        })))
    }

    pub fn variant_caps(&self) -> FontVariantCapsMode {
        self.0
            .as_ref()
            .map_or(FontVariantCapsMode::Normal, |data| data.variant_caps)
    }

    pub fn feature_settings(&self) -> &[([u8; 4], u32)] {
        self.0
            .as_ref()
            .map_or(&[], |data| data.feature_settings.as_ref())
    }

    /// FNV-1a of the family list, the same for every style that shares it.
    pub fn families_hash(&self) -> u64 {
        self.0
            .as_ref()
            .map_or(0xcbf2_9ce4_8422_2325, |data| data.families_hash)
    }
}

impl Deref for FontFamilies {
    type Target = [FontFamilyEntry];

    fn deref(&self) -> &[FontFamilyEntry] {
        self.0.as_ref().map_or(&[], |data| data.families.as_ref())
    }
}

impl PartialEq for FontFamilies {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) if Arc::ptr_eq(a, b) => true,
            (Some(a), Some(b)) => {
                if a.variant_caps != b.variant_caps || a.feature_settings != b.feature_settings {
                    return false;
                }
                match (&a.stylo_families, &b.stylo_families) {
                    (Some(left), Some(right)) if left.list.as_ptr() == right.list.as_ptr() => true,
                    _ => a.families == b.families,
                }
            }
            _ => false,
        }
    }
}

impl Eq for FontFamilies {}

impl FontStyleData {
    pub(super) fn matches(
        &self,
        families: &[FontFamilyEntry],
        variant_caps: FontVariantCapsMode,
        feature_settings: &[([u8; 4], u32)],
    ) -> bool {
        self.variant_caps == variant_caps
            && self.feature_settings.as_ref() == feature_settings
            && self.families.as_ref() == families
    }
}

fn hash_font_data<H: Hasher>(
    state: &mut H,
    variant_caps: FontVariantCapsMode,
    feature_settings: &[([u8; 4], u32)],
    families: &[FontFamilyEntry],
) {
    (variant_caps as u8).style_hash(state);
    feature_settings.hash(state);
    families.hash(state);
}

/// FNV-1a over the family entries, in declaration order.
fn family_list_hash(families: &[FontFamilyEntry]) -> u64 {
    use wave_text::font_choice::fnv1a;
    families
        .iter()
        .fold(0xcbf2_9ce4_8422_2325, |key, family| match family {
            // No UTF-8 name contains 0xff.
            FontFamilyEntry::Named(name) => fnv1a(key, name.bytes().chain([0xff])),
            FontFamilyEntry::Generic(generic) => fnv1a(key, [0xfe, *generic as u8].into_iter()),
        })
}

pub(super) fn font_data_hash(
    families: &[FontFamilyEntry],
    variant_caps: FontVariantCapsMode,
    feature_settings: &[([u8; 4], u32)],
) -> u64 {
    let mut hasher = KeyHasher::new();
    hash_font_data(&mut hasher, variant_caps, feature_settings, families);
    hasher.finish()
}

impl Hash for FontFamilies {
    fn hash<H: Hasher>(&self, state: &mut H) {
        match &self.0 {
            None => 0u8.style_hash(state),
            Some(data) => {
                1u8.style_hash(state);
                hash_font_data(
                    state,
                    data.variant_caps,
                    &data.feature_settings,
                    &data.families,
                );
            }
        }
    }
}
impl From<Vec<FontFamilyEntry>> for FontFamilies {
    fn from(families: Vec<FontFamilyEntry>) -> Self {
        Self::new(families, FontVariantCapsMode::Normal, Vec::new())
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum FontVariantCapsMode {
    #[default]
    Normal,
    SmallCaps,
    AllSmallCaps,
    PetiteCaps,
    AllPetiteCaps,
    Unicase,
    TitlingCaps,
}

/// The size text is shaped and painted at: whole hundredths of a pixel, rounded down. Lengths in
/// `em` and unitless line heights keep the computed size.
pub fn used_font_size(computed: f32) -> f32 {
    /// Keeps a size that is already a whole hundredth from rounding to the one below it.
    const SLACK: f32 = 1e-3;
    (computed * 100.0 + SLACK).floor() / 100.0
}
