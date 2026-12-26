// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lazy per-face ASCII shaping table guarded by an OpenType safety proof.

use harfrust::{Font, GlyphId, ShaperFont, Tag};
use skrifa::raw::collections::IntSet;
use skrifa::raw::tables::gpos::PositionSubtables;
use skrifa::raw::tables::gsub::{
    AlternateSubst, LigatureSubst, SingleSubst, SubstitutionSubtables,
};
use skrifa::raw::tables::kern::{Kern, SubtableKind};
use skrifa::raw::tables::layout::{CoverageTable, Intersect, ScriptList};
use skrifa::raw::{FontRef, TableProvider};

pub(crate) const ASCII_MIN: u8 = 0x20;
pub(crate) const ASCII_MAX: u8 = 0x7E;
pub(crate) const PAIR_NEW: i16 = i16::MIN;
pub(crate) const PAIR_SLOW: i16 = i16::MAX;
const KERN_LEN: usize = 128 * 128;

/// Cache key for one face instance: id, generation, face index and variation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct AsciiKey {
    pub font_id: u32,
    pub font_generation: u32,
    pub face_index: u32,
    pub variation: u64,
}

/// Per-face ASCII glyph ids, advances and lazy pair kerning.
pub(crate) struct AsciiTable {
    glyphs: [u16; 128],
    advances: [i16; 128],
    slow: [u64; 2],
    kern: Option<Box<[i16]>>,
}

impl AsciiTable {
    /// Build a table for a face, or None when its layout rules can touch ASCII.
    pub(crate) fn build(font: &Font, bytes: &[u8], face_index: u32) -> Option<Self> {
        let shaper = ShaperFont::new(font);
        let mut glyphs = [0u16; 128];
        let mut advances = [0i16; 128];
        for byte in ASCII_MIN..=ASCII_MAX {
            let glyph = shaper.nominal_glyph(u32::from(byte))?;
            let index = usize::from(byte);
            advances[index] = i16::try_from(shaper.glyph_h_advance(glyph)).ok()?;
            glyphs[index] = u16::try_from(glyph.to_u32()).ok()?;
        }
        let slow = study_ascii(bytes, face_index, &glyphs)?;
        Some(Self {
            glyphs,
            advances,
            slow,
            kern: None,
        })
    }

    #[inline]
    pub(crate) fn is_slow(&self, byte: u8) -> bool {
        let index = usize::from(byte);
        (self.slow[index >> 6] >> (index & 63)) & 1 != 0
    }

    #[inline]
    pub(crate) fn glyph(&self, byte: u8) -> u16 {
        self.glyphs[usize::from(byte)]
    }

    #[inline]
    pub(crate) fn advance(&self, byte: u8) -> i32 {
        i32::from(self.advances[usize::from(byte)])
    }

    #[inline]
    pub(crate) fn pair(&self, first: u8, second: u8) -> i16 {
        match &self.kern {
            Some(kern) => kern[pair_index(first, second)],
            None => PAIR_NEW,
        }
    }

    pub(crate) fn set_pair(&mut self, first: u8, second: u8, value: i16) {
        let kern = self
            .kern
            .get_or_insert_with(|| vec![PAIR_NEW; KERN_LEN].into_boxed_slice());
        kern[pair_index(first, second)] = value;
    }

    #[cfg(test)]
    pub(crate) fn kern_allocated(&self) -> bool {
        self.kern.is_some()
    }
}

#[inline]
fn pair_index(first: u8, second: u8) -> usize {
    (usize::from(first) << 7) | usize::from(second)
}

fn study_ascii(bytes: &[u8], face_index: u32, glyphs: &[u16; 128]) -> Option<[u64; 2]> {
    let font = FontRef::from_index(bytes, face_index).ok()?;
    for tag in [b"morx", b"mort", b"kerx", b"trak"] {
        if font.data_for_tag(Tag::new(tag)).is_some() {
            return None;
        }
    }
    let mut ascii = IntSet::<GlyphId>::empty();
    for byte in ASCII_MIN..=ASCII_MAX {
        ascii.insert(GlyphId::new(u32::from(glyphs[usize::from(byte)])));
    }
    if let Some(Ok(class_def)) = font.gdef().ok().and_then(|gdef| gdef.glyph_class_def()) {
        for byte in ASCII_MIN..=ASCII_MAX {
            let gid = GlyphId::new(u32::from(glyphs[usize::from(byte)]));
            if class_def.get(gid) > 1 {
                return None;
            }
        }
    }
    let tags = default_feature_tags();
    let mut slow = [0u64; 2];
    if let Ok(gsub) = font.gsub() {
        let mut features = gsub
            .collect_features(&IntSet::all(), &IntSet::all(), &tags)
            .ok()?;
        features.union(&required_features(&gsub.script_list().ok()?));
        let lookups = gsub.collect_lookups(&features).ok()?;
        let list = gsub.lookup_list().ok()?;
        let offsets = list.lookups();
        for index in lookups.iter() {
            let Ok(lookup) = offsets.get(usize::from(index)) else {
                continue;
            };
            if !lookup.intersects(&ascii).ok()? {
                continue;
            }
            match lookup.subtables().ok()? {
                SubstitutionSubtables::Single(tables) => {
                    for table in tables.iter() {
                        let coverage = single_coverage(table.ok()?)?;
                        mark_coverage(&coverage, glyphs, &mut slow);
                    }
                }
                SubstitutionSubtables::Multiple(tables) => {
                    for table in tables.iter() {
                        let coverage = table.ok()?.coverage().ok()?;
                        mark_coverage(&coverage, glyphs, &mut slow);
                    }
                }
                SubstitutionSubtables::Alternate(tables) => {
                    for table in tables.iter() {
                        let coverage = alternate_coverage(table.ok()?)?;
                        mark_coverage(&coverage, glyphs, &mut slow);
                    }
                }
                SubstitutionSubtables::Ligature(tables) => {
                    for table in tables.iter() {
                        let coverage = ligature_coverage(table.ok()?)?;
                        mark_coverage(&coverage, glyphs, &mut slow);
                    }
                }
                SubstitutionSubtables::Contextual(_)
                | SubstitutionSubtables::ChainContextual(_)
                | SubstitutionSubtables::Reverse(_) => return None,
                SubstitutionSubtables::EmptyExtension => {}
            }
        }
    }
    if let Ok(gpos) = font.gpos() {
        let mut features = gpos
            .collect_features(&IntSet::all(), &IntSet::all(), &tags)
            .ok()?;
        features.union(&required_features(&gpos.script_list().ok()?));
        let lookups = gpos.collect_lookups(&features).ok()?;
        let list = gpos.lookup_list().ok()?;
        let offsets = list.lookups();
        for index in lookups.iter() {
            let Ok(lookup) = offsets.get(usize::from(index)) else {
                continue;
            };
            if !lookup.intersects(&ascii).ok()? {
                continue;
            }
            match lookup.subtables().ok()? {
                PositionSubtables::Pair(_) | PositionSubtables::EmptyExtension => {}
                _ => return None,
            }
        }
    }
    if let Ok(kern) = font.kern() {
        if matches!(kern, Kern::Aat(_)) {
            return None;
        }
        for subtable in kern.subtables() {
            let subtable = subtable.ok()?;
            if !subtable.is_horizontal()
                || subtable.is_cross_stream()
                || subtable.is_variable()
                || subtable.is_state_machine()
            {
                return None;
            }
            if !matches!(subtable.kind().ok()?, SubtableKind::Format0(_)) {
                return None;
            }
        }
    }
    Some(slow)
}

fn single_coverage(table: SingleSubst<'_>) -> Option<CoverageTable<'_>> {
    match table {
        SingleSubst::Format1(inner) => inner.coverage().ok(),
        SingleSubst::Format2(inner) => inner.coverage().ok(),
        _ => None,
    }
}

fn alternate_coverage(table: AlternateSubst<'_>) -> Option<CoverageTable<'_>> {
    match table {
        AlternateSubst::Format1(inner) => inner.coverage().ok(),
        _ => None,
    }
}

fn ligature_coverage(table: LigatureSubst<'_>) -> Option<CoverageTable<'_>> {
    match table {
        LigatureSubst::Format1(inner) => inner.coverage().ok(),
        _ => None,
    }
}

fn mark_coverage(coverage: &CoverageTable<'_>, glyphs: &[u16; 128], slow: &mut [u64; 2]) {
    for byte in ASCII_MIN..=ASCII_MAX {
        let gid = GlyphId::new(u32::from(glyphs[usize::from(byte)]));
        if coverage.get(gid).is_some() {
            let index = usize::from(byte);
            slow[index >> 6] |= 1u64 << (index & 63);
        }
    }
}

fn default_feature_tags() -> IntSet<Tag> {
    let mut tags = IntSet::empty();
    for tag in [
        b"abvm", b"blwm", b"ccmp", b"locl", b"mark", b"mkmk", b"rlig", b"calt", b"clig", b"curs",
        b"dist", b"kern", b"liga", b"rclt", b"rvrn", b"ltra", b"ltrm", b"frac", b"numr", b"dnom",
        b"rand", b"trak", b"Harf", b"HARF", b"Buzz", b"BUZZ",
    ] {
        tags.insert(Tag::new(tag));
    }
    tags
}

fn required_features(list: &ScriptList<'_>) -> IntSet<u16> {
    let mut out = IntSet::empty();
    let data = list.offset_data();
    for record in list.script_records() {
        let Ok(script) = record.script(data) else {
            continue;
        };
        if let Some(Ok(lang)) = script.default_lang_sys() {
            let index = lang.required_feature_index();
            if index != 0xFFFF {
                out.insert(index);
            }
        }
        let script_data = script.offset_data();
        for record in script.lang_sys_records() {
            let Ok(lang) = record.lang_sys(script_data) else {
                continue;
            };
            let index = lang.required_feature_index();
            if index != 0xFFFF {
                out.insert(index);
            }
        }
    }
    out
}
