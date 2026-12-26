// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lazy per-face ASCII shaping table guarded by an OpenType safety proof.

use harfrust::{Font, GlyphId, ShaperFont, Tag};
use skrifa::raw::collections::IntSet;
use skrifa::raw::tables::gpos::{MarkBasePos, MarkLigPos, MarkMarkPos, PairPos, PositionSubtables};
use skrifa::raw::tables::gsub::{
    AlternateSubst, Ligature, LigatureSubst, SingleSubst, SubstitutionSubtables,
};
use skrifa::raw::tables::kern::{Kern, SubtableKind};
use skrifa::raw::tables::layout::{CoverageTable, Intersect, ScriptList};
use skrifa::raw::{FontRef, TableProvider};

pub(crate) const ASCII_MIN: u8 = 0x20;
pub(crate) const ASCII_MAX: u8 = 0x7E;
pub(crate) const PAIR_NEW: i16 = i16::MIN;
pub(crate) const PAIR_SLOW: i16 = i16::MAX;
const ASCII_COUNT: usize = (ASCII_MAX - ASCII_MIN + 1) as usize;
const KERN_LEN: usize = ASCII_COUNT * ASCII_COUNT;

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
    glyphs: [u16; ASCII_COUNT],
    advances: [i16; ASCII_COUNT],
    slow: [u64; 2],
    kern: Option<Box<[i16]>>,
}

impl AsciiTable {
    /// Build a table for a face, or None when its layout rules can touch ASCII.
    pub(crate) fn build(font: &Font, bytes: &[u8], face_index: u32) -> Option<Self> {
        let shaper = ShaperFont::new(font);
        let mut glyphs = [0u16; ASCII_COUNT];
        let mut advances = [0i16; ASCII_COUNT];
        for byte in ASCII_MIN..=ASCII_MAX {
            let glyph = shaper.nominal_glyph(u32::from(byte))?;
            let index = ascii_index(byte);
            advances[index] = i16::try_from(shaper.glyph_h_advance(glyph)).ok()?;
            glyphs[index] = u16::try_from(glyph.to_u32()).ok()?;
        }
        let mut table = Self {
            glyphs,
            advances,
            slow: [0u64; 2],
            kern: None,
        };
        study_ascii(bytes, face_index, &mut table)?;
        Some(table)
    }

    #[inline]
    pub(crate) fn is_slow(&self, byte: u8) -> bool {
        let index = usize::from(byte);
        (self.slow[index >> 6] >> (index & 63)) & 1 != 0
    }

    #[inline]
    pub(crate) fn glyph(&self, byte: u8) -> u16 {
        self.glyphs[ascii_index(byte)]
    }

    #[inline]
    pub(crate) fn advance(&self, byte: u8) -> i32 {
        i32::from(self.advances[ascii_index(byte)])
    }

    /// Sum the advances of the bytes, scaled once unless scaled_per_glyph, and trailing.
    pub(crate) fn measure_ascii(
        &self,
        bytes: &[u8],
        source_offset: u32,
        trim_local_offset: usize,
        unit_scale: f32,
        scale: f32,
        scaled_per_glyph: bool,
    ) -> (f32, f32) {
        let mut advance = 0.0;
        let mut trailing = 0.0;
        let trailing_active = trim_local_offset < bytes.len();
        let trim_abs =
            source_offset.saturating_add(u32::try_from(trim_local_offset).unwrap_or(u32::MAX));
        let kern = self.kern_slice().unwrap_or(&[]);
        for (index, &byte) in bytes.iter().enumerate() {
            let mut units = self.advance(byte);
            if let Some(&next) = bytes.get(index + 1) {
                units += i32::from(pair_at(kern, byte, next));
            }
            let unit_advance = units as f32 * unit_scale;
            let x_advance = if scaled_per_glyph {
                unit_advance * scale
            } else {
                unit_advance
            };
            advance += x_advance;
            if trailing_active {
                let cluster =
                    source_offset.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
                if cluster >= trim_abs {
                    trailing += x_advance;
                }
            }
        }
        if scaled_per_glyph {
            (advance, trailing)
        } else {
            (advance * scale, trailing * scale)
        }
    }

    #[inline]
    pub(crate) fn pair(&self, first: u8, second: u8) -> i16 {
        match &self.kern {
            Some(kern) => kern[pair_index(first, second)],
            None => PAIR_NEW,
        }
    }

    #[inline]
    pub(crate) fn kern_slice(&self) -> Option<&[i16]> {
        self.kern.as_deref()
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
fn ascii_index(byte: u8) -> usize {
    usize::from(byte - ASCII_MIN)
}

#[inline]
fn pair_index(first: u8, second: u8) -> usize {
    ascii_index(first) * ASCII_COUNT + ascii_index(second)
}

#[inline]
pub(crate) fn pair_at(kern: &[i16], first: u8, second: u8) -> i16 {
    kern[pair_index(first, second)]
}

fn study_ascii(bytes: &[u8], face_index: u32, table: &mut AsciiTable) -> Option<()> {
    let font = FontRef::from_index(bytes, face_index).ok()?;
    for tag in [b"morx", b"mort", b"kerx", b"trak"] {
        if font.data_for_tag(Tag::new(tag)).is_some() {
            return None;
        }
    }
    let glyphs = table.glyphs;
    let mut ascii = IntSet::<GlyphId>::empty();
    for byte in ASCII_MIN..=ASCII_MAX {
        ascii.insert(GlyphId::new(u32::from(glyphs[ascii_index(byte)])));
    }
    if let Some(Ok(class_def)) = font.gdef().ok().and_then(|gdef| gdef.glyph_class_def()) {
        for byte in ASCII_MIN..=ASCII_MAX {
            let gid = GlyphId::new(u32::from(glyphs[ascii_index(byte)]));
            if class_def.get(gid) > 1 {
                return None;
            }
        }
    }
    let tags = default_feature_tags();
    let scripts = ascii_scripts();
    let languages = IntSet::empty();
    if let Ok(gsub) = font.gsub() {
        let mut features = gsub.collect_features(&scripts, &languages, &tags).ok()?;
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
                    for sub in tables.iter() {
                        let coverage = single_coverage(sub.ok()?)?;
                        mark_coverage(&coverage, &glyphs, &mut table.slow);
                    }
                }
                SubstitutionSubtables::Multiple(tables) => {
                    for sub in tables.iter() {
                        let coverage = sub.ok()?.coverage().ok()?;
                        mark_coverage(&coverage, &glyphs, &mut table.slow);
                    }
                }
                SubstitutionSubtables::Alternate(tables) => {
                    for sub in tables.iter() {
                        let coverage = alternate_coverage(sub.ok()?)?;
                        mark_coverage(&coverage, &glyphs, &mut table.slow);
                    }
                }
                SubstitutionSubtables::Ligature(tables) => {
                    for sub in tables.iter() {
                        mark_ligature_pairs(sub.ok()?, &glyphs, table)?;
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
        let mut features = gpos.collect_features(&scripts, &languages, &tags).ok()?;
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
            check_gpos_subtables(lookup.subtables().ok()?, &glyphs)?;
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
    Some(())
}

fn check_gpos_subtables(
    subtables: PositionSubtables<'_>,
    glyphs: &[u16; ASCII_COUNT],
) -> Option<()> {
    match subtables {
        PositionSubtables::Pair(tables) => {
            for sub in tables.iter() {
                if !matches!(sub.ok()?, PairPos::Format1(_) | PairPos::Format2(_)) {
                    return None;
                }
            }
        }
        PositionSubtables::MarkToBase(tables) => {
            for sub in tables.iter() {
                let coverage = match sub.ok()? {
                    MarkBasePos::Format1(inner) => inner.mark_coverage().ok()?,
                    MarkBasePos::Format2(inner) => inner.mark_coverage().ok()?,
                };
                if coverage_touches_ascii(&coverage, glyphs) {
                    return None;
                }
            }
        }
        PositionSubtables::MarkToLig(tables) => {
            for sub in tables.iter() {
                let coverage = match sub.ok()? {
                    MarkLigPos::Format1(inner) => inner.mark_coverage().ok()?,
                    MarkLigPos::Format2(inner) => inner.mark_coverage().ok()?,
                };
                if coverage_touches_ascii(&coverage, glyphs) {
                    return None;
                }
            }
        }
        PositionSubtables::MarkToMark(tables) => {
            for sub in tables.iter() {
                let coverage = match sub.ok()? {
                    MarkMarkPos::Format1(inner) => inner.mark1_coverage().ok()?,
                    MarkMarkPos::Format2(inner) => inner.mark1_coverage().ok()?,
                };
                if coverage_touches_ascii(&coverage, glyphs) {
                    return None;
                }
            }
        }
        PositionSubtables::EmptyExtension => {}
        _ => return None,
    }
    Some(())
}

fn mark_slow_byte(table: &mut AsciiTable, byte: u8) {
    let index = usize::from(byte);
    table.slow[index >> 6] |= 1u64 << (index & 63);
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

fn mark_coverage(coverage: &CoverageTable<'_>, glyphs: &[u16; ASCII_COUNT], slow: &mut [u64; 2]) {
    for byte in ASCII_MIN..=ASCII_MAX {
        let gid = GlyphId::new(u32::from(glyphs[ascii_index(byte)]));
        if coverage.get(gid).is_some() {
            let index = usize::from(byte);
            slow[index >> 6] |= 1u64 << (index & 63);
        }
    }
}

fn coverage_touches_ascii(coverage: &CoverageTable<'_>, glyphs: &[u16; ASCII_COUNT]) -> bool {
    (ASCII_MIN..=ASCII_MAX).any(|byte| {
        let gid = GlyphId::new(u32::from(glyphs[ascii_index(byte)]));
        coverage.get(gid).is_some()
    })
}

fn ascii_byte_for_glyph(glyphs: &[u16; ASCII_COUNT], gid: GlyphId) -> Option<u8> {
    let target = u16::try_from(gid.to_u32()).ok()?;
    (ASCII_MIN..=ASCII_MAX).find(|&byte| glyphs[ascii_index(byte)] == target)
}

fn mark_ligature_pairs(
    table: LigatureSubst<'_>,
    glyphs: &[u16; ASCII_COUNT],
    ascii_table: &mut AsciiTable,
) -> Option<()> {
    let LigatureSubst::Format1(inner) = table else {
        return None;
    };
    let coverage = inner.coverage().ok()?;
    let sets = inner.ligature_sets();
    for (first_gid, set) in coverage.iter().zip(sets.iter()) {
        let Some(first_byte) = ascii_byte_for_glyph(glyphs, first_gid) else {
            continue;
        };
        let set = set.ok()?;
        for ligature in set.ligatures().iter() {
            let ligature = ligature.ok()?;
            mark_one_ligature(&ligature, first_byte, glyphs, ascii_table);
        }
    }
    Some(())
}

fn mark_one_ligature(
    ligature: &Ligature<'_>,
    first_byte: u8,
    glyphs: &[u16; ASCII_COUNT],
    ascii_table: &mut AsciiTable,
) {
    let Some(second) = ligature.component_glyph_ids().first() else {
        mark_slow_byte(ascii_table, first_byte);
        return;
    };
    let second_gid = GlyphId::from(second.get());
    if let Some(second_byte) = ascii_byte_for_glyph(glyphs, second_gid) {
        ascii_table.set_pair(first_byte, second_byte, PAIR_SLOW);
    }
}

fn default_feature_tags() -> IntSet<Tag> {
    let mut tags = IntSet::empty();
    // frac, numr and dnom are non-global: HarfRust sets their masks only for U+2044,
    // which is outside the ASCII range this table shapes.
    for tag in [
        b"abvm", b"blwm", b"ccmp", b"locl", b"mark", b"mkmk", b"rlig", b"calt", b"clig", b"curs",
        b"dist", b"kern", b"liga", b"rclt", b"rvrn", b"ltra", b"ltrm", b"rand", b"trak", b"Harf",
        b"HARF", b"Buzz", b"BUZZ",
    ] {
        tags.insert(Tag::new(tag));
    }
    tags
}

fn ascii_scripts() -> IntSet<Tag> {
    let mut scripts = IntSet::empty();
    for tag in [b"latn", b"zyyy", b"zzzz", b"DFLT"] {
        scripts.insert(Tag::new(tag));
    }
    scripts
}

fn required_features(list: &ScriptList<'_>) -> IntSet<u16> {
    let mut out = IntSet::empty();
    let data = list.offset_data();
    for record in list.script_records() {
        if !is_ascii_script(record.script_tag()) {
            continue;
        }
        let Ok(script) = record.script(data) else {
            continue;
        };
        if let Some(Ok(lang)) = script.default_lang_sys() {
            let index = lang.required_feature_index();
            if index != 0xFFFF {
                out.insert(index);
            }
        }
    }
    out
}

fn is_ascii_script(tag: Tag) -> bool {
    [b"latn", b"zyyy", b"zzzz", b"DFLT"]
        .iter()
        .any(|script| tag == Tag::new(script))
}
