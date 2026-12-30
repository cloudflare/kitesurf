// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Lazy per-face ASCII shaping table guarded by an OpenType safety proof.

use harfrust::{Font, GlyphId, ShaperFont, Tag};
use skrifa::raw::collections::IntSet;
use skrifa::raw::tables::gpos::{
    MarkBasePos, MarkLigPos, MarkMarkPos, PairPos, PairPosFormat1, PairPosFormat2,
    PositionSubtables, ValueFormat, ValueRecord,
};
use skrifa::raw::tables::gsub::{
    AlternateSubst, Ligature, LigatureSubst, SingleSubst, SubstitutionSubtables,
};
use skrifa::raw::tables::kern::{Kern, SubtableKind};
use skrifa::raw::tables::layout::{CoverageTable, DeviceOrVariationIndex, Intersect, ScriptList};
use skrifa::raw::{FontRef, TableProvider};

pub(crate) const ASCII_MIN: u8 = 0x20;
pub(crate) const ASCII_MAX: u8 = 0x7E;
pub(crate) const PAIR_NEW: i16 = i16::MIN;
pub(crate) const PAIR_SLOW: i16 = i16::MAX;
pub(crate) const ASCII_COUNT: usize = (ASCII_MAX - ASCII_MIN + 1) as usize;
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
    kern_ready: bool,
    /// Whether any ASCII letter kerns against a space, learned when the table is studied.
    kerns_across_space: bool,
}

impl AsciiTable {
    /// Build a table for a face, or None when its layout rules can touch ASCII.
    pub(crate) fn build(font: &Font, bytes: &[u8], face_index: u32) -> Option<Self> {
        let shaper = ShaperFont::new(font);
        let varied = shaper
            .normalized_coords()
            .iter()
            .any(|coord| coord.to_bits() != 0);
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
            kern_ready: false,
            kerns_across_space: false,
        };
        let mut ops = MAX_STUDY_OPS;
        study_ascii(bytes, face_index, varied, &mut table, &mut ops)?;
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
    #[expect(
        clippy::too_many_arguments,
        reason = "measure passes scale and spacing state"
    )]
    pub(crate) fn measure_ascii<F>(
        &mut self,
        bytes: &[u8],
        source_offset: u32,
        trim_local_offset: usize,
        unit_scale: f32,
        scale: f32,
        scaled_per_glyph: bool,
        letter_spacing: f32,
        word_spacing: f32,
        resolve: F,
    ) -> Option<(f32, f32)>
    where
        F: FnMut(&AsciiTable, usize) -> Option<i16>,
    {
        let mut advance = 0.0;
        let mut trailing = 0.0;
        let mut spacing_total = 0.0;
        let mut spacing_trailing = 0.0;
        let spacing_active = letter_spacing != 0.0 || word_spacing != 0.0;
        let trailing_active = trim_local_offset < bytes.len();
        let trim_abs =
            source_offset.saturating_add(u32::try_from(trim_local_offset).unwrap_or(u32::MAX));
        self.scan_ascii(bytes, resolve, |_table, byte, index, units, _prev_pair| {
            let unit_advance = units as f32 * unit_scale;
            let mut x_advance = if scaled_per_glyph {
                unit_advance * scale
            } else {
                unit_advance
            };
            let spacing = if spacing_active {
                letter_spacing + if byte == b' ' { word_spacing } else { 0.0 }
            } else {
                0.0
            };
            if scaled_per_glyph {
                x_advance += spacing;
            } else {
                spacing_total += spacing;
            }
            advance += x_advance;
            if trailing_active {
                let cluster =
                    source_offset.saturating_add(u32::try_from(index).unwrap_or(u32::MAX));
                if cluster >= trim_abs {
                    trailing += x_advance;
                    if !scaled_per_glyph {
                        spacing_trailing += spacing;
                    }
                }
            }
        })?;
        if scaled_per_glyph {
            Some((advance, trailing))
        } else {
            Some((
                advance * scale + spacing_total,
                trailing * scale + spacing_trailing,
            ))
        }
    }

    /// Visit each ASCII byte once, resolving lazy pair kerning through `resolve`.
    pub(crate) fn scan_ascii<F, S>(
        &mut self,
        bytes: &[u8],
        mut resolve: F,
        mut sink: S,
    ) -> Option<()>
    where
        F: FnMut(&AsciiTable, usize) -> Option<i16>,
        S: FnMut(&AsciiTable, u8, usize, i32, i16),
    {
        let mut prev_pair = 0i16;
        for (index, &byte) in bytes.iter().enumerate() {
            if !(ASCII_MIN..=ASCII_MAX).contains(&byte) || self.is_slow(byte) {
                return None;
            }
            let mut units = self.advance(byte);
            let next_pair = match bytes.get(index + 1) {
                Some(&next) => {
                    let mut value = self.pair(byte, next);
                    if value == PAIR_SLOW {
                        return None;
                    }
                    if value == PAIR_NEW {
                        value = resolve(&*self, index)?;
                        self.set_pair(byte, next, value);
                        if value == PAIR_SLOW {
                            return None;
                        }
                    }
                    value
                }
                None => 0,
            };
            units += i32::from(next_pair);
            sink(self, byte, index, units, prev_pair);
            prev_pair = next_pair;
        }
        Some(())
    }

    #[inline]
    pub(crate) fn pair(&self, first: u8, second: u8) -> i16 {
        match &self.kern {
            Some(kern) => kern[pair_index(first, second)],
            None if self.kern_ready => 0,
            None => PAIR_NEW,
        }
    }

    pub(crate) fn set_pair(&mut self, first: u8, second: u8, value: i16) {
        let fill = if self.kern_ready { 0 } else { PAIR_NEW };
        let kern = self
            .kern
            .get_or_insert_with(|| vec![fill; KERN_LEN].into_boxed_slice());
        kern[pair_index(first, second)] = value;
    }

    fn add_static_pair(&mut self, first: u8, second: u8, value: i16) {
        let Some(kern) = self.kern.as_mut() else {
            if value == 0 {
                return;
            }
            let mut kern = vec![0i16; KERN_LEN].into_boxed_slice();
            kern[pair_index(first, second)] = value;
            self.kern = Some(kern);
            return;
        };
        let slot = &mut kern[pair_index(first, second)];
        if *slot == PAIR_SLOW {
            return;
        }
        if value == 0 {
            if *slot == PAIR_NEW {
                *slot = 0;
            }
            return;
        }
        if *slot == 0 || *slot == PAIR_NEW {
            *slot = value;
        } else {
            *slot = PAIR_SLOW;
        }
    }

    fn add_kern_pair(&mut self, first: u8, second: u8, value: i16) {
        if value == PAIR_NEW || value == PAIR_SLOW {
            self.set_pair(first, second, PAIR_SLOW);
        } else {
            self.add_static_pair(first, second, value);
        }
    }

    fn finish_study(&mut self) {
        if let Some(kern) = &mut self.kern {
            for value in kern.iter_mut() {
                if *value == PAIR_NEW {
                    *value = 0;
                }
            }
        }
        self.kern_ready = true;
        self.kerns_across_space = self.kern.as_deref().is_some_and(|kern| {
            let delta = |value: i16| value != 0 && value != PAIR_SLOW;
            (b'A'..=b'Z').chain(b'a'..=b'z').any(|letter| {
                delta(kern[pair_index(letter, b' ')]) || delta(kern[pair_index(b' ', letter)])
            })
        });
    }

    #[inline]
    pub(crate) fn kerns_across_space(&self) -> bool {
        self.kerns_across_space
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

const MAX_STUDY_OPS: usize = 65_536;

#[inline]
fn take_study_op(ops: &mut usize) -> Option<()> {
    *ops = ops.checked_sub(1)?;
    Some(())
}

fn study_ascii(
    bytes: &[u8],
    face_index: u32,
    varied: bool,
    table: &mut AsciiTable,
    ops: &mut usize,
) -> Option<()> {
    let font = FontRef::from_index(bytes, face_index).ok()?;
    for tag in [b"morx", b"mort", b"kerx", b"trak"] {
        if font.data_for_tag(Tag::new(tag)).is_some() {
            return None;
        }
    }
    let glyphs = table.glyphs;
    let mut by_glyph = [(0u16, 0u8); ASCII_COUNT];
    for byte in ASCII_MIN..=ASCII_MAX {
        let index = ascii_index(byte);
        by_glyph[index] = (glyphs[index], byte);
    }
    by_glyph.sort_unstable();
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
            take_study_op(ops)?;
            let Ok(lookup) = offsets.get(usize::from(index)) else {
                continue;
            };
            if !lookup.intersects(&ascii).ok()? {
                continue;
            }
            match lookup.subtables().ok()? {
                SubstitutionSubtables::Single(tables) => {
                    for sub in tables.iter() {
                        take_study_op(ops)?;
                        let coverage = single_coverage(sub.ok()?)?;
                        mark_coverage(&coverage, &glyphs, &mut table.slow, ops)?;
                    }
                }
                SubstitutionSubtables::Multiple(tables) => {
                    for sub in tables.iter() {
                        take_study_op(ops)?;
                        let coverage = sub.ok()?.coverage().ok()?;
                        mark_coverage(&coverage, &glyphs, &mut table.slow, ops)?;
                    }
                }
                SubstitutionSubtables::Alternate(tables) => {
                    for sub in tables.iter() {
                        take_study_op(ops)?;
                        let coverage = alternate_coverage(sub.ok()?)?;
                        mark_coverage(&coverage, &glyphs, &mut table.slow, ops)?;
                    }
                }
                SubstitutionSubtables::Ligature(tables) => {
                    for sub in tables.iter() {
                        take_study_op(ops)?;
                        mark_ligature_pairs(sub.ok()?, &glyphs, &by_glyph, table, ops)?;
                    }
                }
                SubstitutionSubtables::Contextual(_)
                | SubstitutionSubtables::ChainContextual(_)
                | SubstitutionSubtables::Reverse(_) => return None,
                SubstitutionSubtables::EmptyExtension => {}
            }
        }
    }
    let mut has_gpos_kern = false;
    if let Ok(gpos) = font.gpos() {
        let mut features = gpos.collect_features(&scripts, &languages, &tags).ok()?;
        features.union(&required_features(&gpos.script_list().ok()?));
        let feature_list = gpos.feature_list().ok()?;
        for index in features.iter() {
            let Ok(feature) = feature_list.get(index) else {
                continue;
            };
            if feature.tag == Tag::new(b"kern") {
                has_gpos_kern = true;
                break;
            }
        }
        let lookups = gpos.collect_lookups(&features).ok()?;
        let list = gpos.lookup_list().ok()?;
        let offsets = list.lookups();
        for index in lookups.iter() {
            take_study_op(ops)?;
            let Ok(lookup) = offsets.get(usize::from(index)) else {
                continue;
            };
            if !lookup.intersects(&ascii).ok()? {
                continue;
            }
            collect_gpos_subtables(
                lookup.subtables().ok()?,
                &glyphs,
                &by_glyph,
                table,
                varied,
                ops,
            )?;
        }
    }
    if let Ok(kern) = font.kern() {
        if matches!(kern, Kern::Aat(_)) {
            return None;
        }
        for subtable in kern.subtables() {
            take_study_op(ops)?;
            let subtable = subtable.ok()?;
            if !subtable.is_horizontal()
                || subtable.is_cross_stream()
                || subtable.is_variable()
                || subtable.is_state_machine()
            {
                return None;
            }
            match subtable.kind().ok()? {
                SubtableKind::Format0(format0) if !has_gpos_kern => {
                    for pair in format0.pairs() {
                        take_study_op(ops)?;
                        let first = ascii_byte_for_glyph(
                            &glyphs,
                            &by_glyph,
                            GlyphId::new(pair.left().to_u32()),
                        );
                        let second = ascii_byte_for_glyph(
                            &glyphs,
                            &by_glyph,
                            GlyphId::new(pair.right().to_u32()),
                        );
                        let (Some(first), Some(second)) = (first, second) else {
                            continue;
                        };
                        table.add_kern_pair(first, second, pair.value());
                    }
                }
                SubtableKind::Format0(_) => {}
                _ => return None,
            }
        }
    }
    table.finish_study();
    Some(())
}

fn collect_gpos_subtables(
    subtables: PositionSubtables<'_>,
    glyphs: &[u16; ASCII_COUNT],
    by_glyph: &[(u16, u8); ASCII_COUNT],
    table: &mut AsciiTable,
    varied: bool,
    ops: &mut usize,
) -> Option<()> {
    match subtables {
        PositionSubtables::Pair(tables) => {
            for sub in tables.iter() {
                take_study_op(ops)?;
                match sub.ok()? {
                    PairPos::Format1(inner) => {
                        collect_pair_pos1(&inner, glyphs, by_glyph, table, varied, ops)?;
                    }
                    PairPos::Format2(inner) => {
                        collect_pair_pos2(&inner, glyphs, by_glyph, table, varied, ops)?;
                    }
                    _ => return None,
                }
            }
        }
        PositionSubtables::MarkToBase(tables) => {
            for sub in tables.iter() {
                take_study_op(ops)?;
                let coverage = match sub.ok()? {
                    MarkBasePos::Format1(inner) => inner.mark_coverage().ok()?,
                    MarkBasePos::Format2(inner) => inner.mark_coverage().ok()?,
                };
                if coverage_touches_ascii(&coverage, glyphs, ops) {
                    return None;
                }
            }
        }
        PositionSubtables::MarkToLig(tables) => {
            for sub in tables.iter() {
                take_study_op(ops)?;
                let coverage = match sub.ok()? {
                    MarkLigPos::Format1(inner) => inner.mark_coverage().ok()?,
                    MarkLigPos::Format2(inner) => inner.mark_coverage().ok()?,
                };
                if coverage_touches_ascii(&coverage, glyphs, ops) {
                    return None;
                }
            }
        }
        PositionSubtables::MarkToMark(tables) => {
            for sub in tables.iter() {
                take_study_op(ops)?;
                let coverage = match sub.ok()? {
                    MarkMarkPos::Format1(inner) => inner.mark1_coverage().ok()?,
                    MarkMarkPos::Format2(inner) => inner.mark1_coverage().ok()?,
                };
                if coverage_touches_ascii(&coverage, glyphs, ops) {
                    return None;
                }
            }
        }
        PositionSubtables::EmptyExtension => {}
        _ => return None,
    }
    Some(())
}

fn collect_pair_pos1(
    inner: &PairPosFormat1<'_>,
    glyphs: &[u16; ASCII_COUNT],
    by_glyph: &[(u16, u8); ASCII_COUNT],
    table: &mut AsciiTable,
    varied: bool,
    ops: &mut usize,
) -> Option<()> {
    let coverage = inner.coverage().ok()?;
    let sets = inner.pair_sets();
    for (first_gid, set) in coverage.iter().zip(sets.iter()) {
        take_study_op(ops)?;
        let Some(first_byte) = ascii_byte_for_glyph(glyphs, by_glyph, first_gid) else {
            continue;
        };
        let set = set.ok()?;
        for record in set.pair_value_records().iter() {
            take_study_op(ops)?;
            let record = record.ok()?;
            let second_gid = GlyphId::new(record.second_glyph().to_u32());
            let Some(second_byte) = ascii_byte_for_glyph(glyphs, by_glyph, second_gid) else {
                continue;
            };
            add_pair_records(
                table,
                first_byte,
                second_byte,
                record.value_record1(),
                record.value_record2(),
                varied,
            );
        }
    }
    Some(())
}

fn collect_pair_pos2(
    inner: &PairPosFormat2<'_>,
    glyphs: &[u16; ASCII_COUNT],
    by_glyph: &[(u16, u8); ASCII_COUNT],
    table: &mut AsciiTable,
    varied: bool,
    ops: &mut usize,
) -> Option<()> {
    #[cfg(test)]
    if tests::legacy_study() {
        return tests::legacy_collect_pair_pos2(inner, glyphs, table, varied, ops);
    }
    let coverage = inner.coverage().ok()?;
    let class1 = inner.class_def1().ok()?;
    let class2 = inner.class_def2().ok()?;
    let records = inner.class_value_records();
    let mut groups = [(0u16, 0u8); ASCII_COUNT];
    for byte in ASCII_MIN..=ASCII_MAX {
        let index = ascii_index(byte);
        let gid = GlyphId::new(u32::from(glyphs[index]));
        groups[index] = (u16::try_from(class2.get(gid)).ok()?, byte);
    }
    groups.sort_unstable();
    for first_gid in coverage.iter() {
        let Some(first_byte) = ascii_byte_for_glyph(glyphs, by_glyph, first_gid) else {
            continue;
        };
        let c1 = u16::try_from(class1.get(first_gid)).ok()?;
        let mut start = 0;
        while start < groups.len() {
            let c2 = groups[start].0;
            let mut end = start + 1;
            while end < groups.len() && groups[end].0 == c2 {
                end += 1;
            }
            take_study_op(ops)?;
            if let Some([r1, r2]) = records.get(c1, c2) {
                apply_class_pair(table, &groups[start..end], first_byte, &r1, &r2, varied);
            }
            start = end;
        }
    }
    Some(())
}

fn apply_class_pair(
    table: &mut AsciiTable,
    bytes: &[(u16, u8)],
    first: u8,
    r1: &ValueRecord<'_>,
    r2: &ValueRecord<'_>,
    varied: bool,
) {
    if r1.format().is_empty() && r2.format().is_empty() {
        return;
    }
    let delta = pair_delta(r1, r2, varied);
    if delta == Some(0) {
        return;
    }
    for &(_, second) in bytes {
        match delta {
            Some(value) => table.add_static_pair(first, second, value),
            None => table.set_pair(first, second, PAIR_SLOW),
        }
    }
}

fn add_pair_records(
    table: &mut AsciiTable,
    first: u8,
    second: u8,
    r1: &ValueRecord<'_>,
    r2: &ValueRecord<'_>,
    varied: bool,
) {
    #[cfg(test)]
    if tests::legacy_study() {
        match pair_delta(r1, r2, varied) {
            Some(delta) => table.add_static_pair(first, second, delta),
            None => table.set_pair(first, second, PAIR_SLOW),
        }
        return;
    }
    if r1.format().is_empty() && r2.format().is_empty() {
        return;
    }
    match pair_delta(r1, r2, varied) {
        Some(delta) => table.add_static_pair(first, second, delta),
        None => table.set_pair(first, second, PAIR_SLOW),
    }
}

fn pair_delta(r1: &ValueRecord<'_>, r2: &ValueRecord<'_>, varied: bool) -> Option<i16> {
    let mut delta = 0i16;
    for (record, keep) in [(r1, true), (r2, false)] {
        let format = record.format();
        let devices = [
            (ValueFormat::X_PLACEMENT_DEVICE, record.x_placement_device()),
            (ValueFormat::Y_PLACEMENT_DEVICE, record.y_placement_device()),
            (ValueFormat::X_ADVANCE_DEVICE, record.x_advance_device()),
            (ValueFormat::Y_ADVANCE_DEVICE, record.y_advance_device()),
        ];
        for (bit, device) in devices {
            if !format.contains(bit) {
                continue;
            }
            match device {
                None | Some(Ok(DeviceOrVariationIndex::Device(_))) => {}
                Some(Ok(DeviceOrVariationIndex::VariationIndex(_))) if !varied => {}
                Some(Ok(DeviceOrVariationIndex::VariationIndex(_))) | Some(Err(_)) => {
                    return None;
                }
            }
        }
        if format.contains(ValueFormat::X_PLACEMENT) && record.x_placement()? != 0 {
            return None;
        }
        if format.contains(ValueFormat::Y_PLACEMENT) && record.y_placement()? != 0 {
            return None;
        }
        if format.contains(ValueFormat::Y_ADVANCE) && record.y_advance()? != 0 {
            return None;
        }
        if format.contains(ValueFormat::X_ADVANCE) {
            let x = record.x_advance()?;
            if keep {
                delta = x;
            } else if x != 0 {
                return None;
            }
        }
    }
    (delta != PAIR_NEW && delta != PAIR_SLOW).then_some(delta)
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

fn mark_coverage(
    coverage: &CoverageTable<'_>,
    glyphs: &[u16; ASCII_COUNT],
    slow: &mut [u64; 2],
    ops: &mut usize,
) -> Option<()> {
    for byte in ASCII_MIN..=ASCII_MAX {
        take_study_op(ops)?;
        let gid = GlyphId::new(u32::from(glyphs[ascii_index(byte)]));
        if coverage.get(gid).is_some() {
            let index = usize::from(byte);
            slow[index >> 6] |= 1u64 << (index & 63);
        }
    }
    Some(())
}

fn coverage_touches_ascii(
    coverage: &CoverageTable<'_>,
    glyphs: &[u16; ASCII_COUNT],
    ops: &mut usize,
) -> bool {
    (ASCII_MIN..=ASCII_MAX).any(|byte| {
        if take_study_op(ops).is_none() {
            return true;
        }
        let gid = GlyphId::new(u32::from(glyphs[ascii_index(byte)]));
        coverage.get(gid).is_some()
    })
}

fn ascii_byte_for_glyph(
    glyphs: &[u16; ASCII_COUNT],
    by_glyph: &[(u16, u8); ASCII_COUNT],
    gid: GlyphId,
) -> Option<u8> {
    #[cfg(test)]
    if tests::legacy_study() {
        return tests::legacy_ascii_byte_for_glyph(glyphs, gid);
    }
    #[cfg(not(test))]
    let _ = glyphs;
    let target = u16::try_from(gid.to_u32()).ok()?;
    if target < by_glyph[0].0 || target > by_glyph[ASCII_COUNT - 1].0 {
        return None;
    }
    let index = by_glyph.partition_point(|&(glyph, _)| glyph < target);
    by_glyph
        .get(index)
        .filter(|&&(glyph, _)| glyph == target)
        .map(|&(_, byte)| byte)
}

fn mark_ligature_pairs(
    table: LigatureSubst<'_>,
    glyphs: &[u16; ASCII_COUNT],
    by_glyph: &[(u16, u8); ASCII_COUNT],
    ascii_table: &mut AsciiTable,
    ops: &mut usize,
) -> Option<()> {
    let LigatureSubst::Format1(inner) = table else {
        return None;
    };
    let coverage = inner.coverage().ok()?;
    let sets = inner.ligature_sets();
    for (first_gid, set) in coverage.iter().zip(sets.iter()) {
        take_study_op(ops)?;
        let Some(first_byte) = ascii_byte_for_glyph(glyphs, by_glyph, first_gid) else {
            continue;
        };
        let set = set.ok()?;
        for ligature in set.ligatures().iter() {
            take_study_op(ops)?;
            let ligature = ligature.ok()?;
            mark_one_ligature(&ligature, first_byte, glyphs, by_glyph, ascii_table);
        }
    }
    Some(())
}

fn mark_one_ligature(
    ligature: &Ligature<'_>,
    first_byte: u8,
    glyphs: &[u16; ASCII_COUNT],
    by_glyph: &[(u16, u8); ASCII_COUNT],
    ascii_table: &mut AsciiTable,
) {
    let Some(second) = ligature.component_glyph_ids().first() else {
        mark_slow_byte(ascii_table, first_byte);
        return;
    };
    let second_gid = GlyphId::from(second.get());
    if let Some(second_byte) = ascii_byte_for_glyph(glyphs, by_glyph, second_gid) {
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

#[cfg(test)]
mod tests;
