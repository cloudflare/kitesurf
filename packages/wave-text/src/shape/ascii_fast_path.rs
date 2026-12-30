//! Pure ASCII horizontal run fast path and pair kerning probe.

use crate::ascii_shape::{ASCII_MAX, ASCII_MIN, AsciiKey, AsciiTable, PAIR_NEW, PAIR_SLOW};
use harfrust::{Buffer, Font, ShapePlan};
use rustc_hash::FxHashMap;

use super::cache::{
    AsciiHot, AsciiSlot, FontKey, PlanKey, ascii_printable, features_are_default, has_font_data,
    reserve_glyphs,
};
use super::run::{ShapeFeatures, ShapeRunParams, ShapedBuffer, ShapedGlyph};
use super::{
    ASCII_TABLE_CACHE_MAX, CACHEABLE_WORD_MAX_BYTES, FLAG_UNSAFE_TO_BREAK, Shaper,
    contains_whitespace, shape_with_cached_plan,
};

impl Shaper {
    #[inline]
    fn ascii_face_eligible(params: &ShapeRunParams<'_>, features: &ShapeFeatures) -> bool {
        !params.is_rtl
            && !params.is_vertical
            && params.options.kerning
            && features_are_default(features)
            && has_font_data(params)
    }

    #[inline]
    fn ascii_slot_for(&mut self, key: AsciiKey) -> Option<usize> {
        if let Some(slot) = self.ascii_tables.get(self.ascii_last_slot) {
            if slot.key == key {
                return Some(self.ascii_last_slot);
            }
        }
        let index = self.ascii_tables.iter().position(|slot| slot.key == key)?;
        self.ascii_last_slot = index;
        Some(index)
    }

    fn ascii_table_slot(
        &mut self,
        params: &ShapeRunParams<'_>,
        font_key: FontKey,
    ) -> Option<usize> {
        let key = AsciiKey {
            font_id: params.font_id,
            font_generation: params.font_generation,
            face_index: params.face_index,
            variation: font_key.3,
        };
        if let Some(slot) = self.ascii_slot_for(key) {
            return Some(slot);
        }
        let data = if params.font_bytes.is_empty() {
            params.font_blob.map_or(&[][..], |blob| blob.data())
        } else {
            params.font_bytes
        };
        let table = self
            .font_cache
            .get(&font_key)
            .and_then(|font| AsciiTable::build(font, data, params.face_index));
        let slot = AsciiSlot { key, table };
        let index = if self.ascii_tables.len() >= ASCII_TABLE_CACHE_MAX {
            let victim = (self.ascii_last_slot + 1) % self.ascii_tables.len();
            self.ascii_tables[victim] = slot;
            victim
        } else {
            let index = self.ascii_tables.len();
            self.ascii_tables.push(slot);
            index
        };
        self.ascii_last_slot = index;
        Some(index)
    }

    #[inline]
    fn ascii_prepare(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<(usize, u16)> {
        if !ascii_printable(params.text.as_bytes()) {
            return None;
        }
        self.ascii_face_prepare(params, features)
    }

    #[inline]
    fn ascii_face_prepare(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<(usize, u16)> {
        #[cfg(test)]
        if self.ascii_disabled {
            return None;
        }
        if !Self::ascii_face_eligible(params, features) {
            return None;
        }
        if let Some(hot) = self.ascii_last {
            if hot.matches(params)
                && self
                    .ascii_tables
                    .get(hot.slot)
                    .is_some_and(|slot| slot.key == hot.key)
            {
                return Some((hot.slot, hot.units));
            }
        }
        #[cfg(test)]
        {
            self.ascii_slow_lookups = self.ascii_slow_lookups.saturating_add(1);
        }
        let (font_key, units_per_em) = self.font_instance(params)?;
        if units_per_em == 0 {
            return None;
        }
        let slot = self.ascii_table_slot(params, font_key)?;
        self.ascii_last = Some(AsciiHot {
            font_id: params.font_id,
            font_generation: params.font_generation,
            face_index: params.face_index,
            weight_bits: params.options.weight.to_bits(),
            size_bits: params.font_size_px.to_bits(),
            optical_size: params.options.optical_size,
            key: AsciiKey {
                font_id: params.font_id,
                font_generation: params.font_generation,
                face_index: params.face_index,
                variation: font_key.3,
            },
            units: units_per_em,
            slot,
        });
        Some((slot, units_per_em))
    }

    /// Shape a pure ASCII horizontal run, scaled and spaced unless unit_only.
    pub(super) fn shape_ascii_run(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
        unit_only: bool,
    ) -> Option<f32> {
        let (slot, units_per_em) = self.ascii_prepare(&params, features)?;
        let key = self.ascii_tables.get(slot)?.key;
        let font_key: FontKey = (
            key.font_id,
            key.font_generation,
            key.face_index,
            key.variation,
        );
        let bytes = params.text.as_bytes();
        let unit_scale = 1.0 / f32::from(units_per_em);
        let scale = if unit_only { 1.0 } else { params.font_size_px };
        let spacing_active =
            !unit_only && (params.letter_spacing != 0.0 || params.word_spacing != 0.0);
        let mark = out.glyphs.len();
        reserve_glyphs(&mut out.glyphs, bytes.len());
        let Self {
            ascii_tables,
            font_cache,
            buffer,
            plan_cache,
            ascii_hits,
            ..
        } = self;
        let table = ascii_tables.get_mut(slot)?.table.as_mut()?;
        let scanned = if spacing_active {
            scan_ascii_piece::<true>(
                table, bytes, &params, features, font_key, font_cache, buffer, plan_cache, out,
                unit_scale, scale,
            )
        } else {
            scan_ascii_piece::<false>(
                table, bytes, &params, features, font_key, font_cache, buffer, plan_cache, out,
                unit_scale, scale,
            )
        };
        let Some(advance) = scanned else {
            out.glyphs.truncate(mark);
            return None;
        };
        *ascii_hits = ascii_hits.saturating_add(1);
        Some(advance)
    }

    /// Measure a pure ASCII horizontal run without touching the word caches.
    pub(super) fn measure_ascii_direct(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        known_single_word: bool,
    ) -> Option<(f32, f32)> {
        let (slot, units_per_em) = self.ascii_prepare(params, features)?;
        let key = self.ascii_tables.get(slot)?.key;
        let font_key: FontKey = (
            key.font_id,
            key.font_generation,
            key.face_index,
            key.variation,
        );
        let unit_scale = 1.0 / f32::from(units_per_em);
        let cacheable = self.cache.max_entries != 0
            && params.text.len() <= CACHEABLE_WORD_MAX_BYTES
            && (known_single_word || {
                let body = params.text.strip_suffix(' ').unwrap_or(params.text);
                !contains_whitespace(body)
            });
        let spacing_active = params.letter_spacing != 0.0 || params.word_spacing != 0.0;
        let scaled_per_glyph = !cacheable || spacing_active;
        let Self {
            ascii_tables,
            font_cache,
            buffer,
            plan_cache,
            ascii_hits,
            ..
        } = self;
        let table = ascii_tables.get_mut(slot)?.table.as_mut()?;
        let measured = table.measure_ascii(
            params.text.as_bytes(),
            params.source_offset,
            trim_local_offset,
            unit_scale,
            params.font_size_px,
            scaled_per_glyph,
            params.letter_spacing,
            params.word_spacing,
            |table, index| {
                let font = font_cache.get(&font_key)?;
                ascii_pair_value(
                    font, buffer, plan_cache, params, features, font_key.3, table, index,
                )
            },
        )?;
        *ascii_hits = ascii_hits.saturating_add(1);
        Some(measured)
    }

    /// Whether the face's ASCII table kerns any letter against a space, one load per piece.
    #[inline]
    pub fn kerns_across_space(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> bool {
        let Some((slot, _)) = self.ascii_face_prepare(&params, features) else {
            return false;
        };
        self.ascii_tables.get(slot).is_some_and(|slot| {
            slot.table
                .as_ref()
                .is_some_and(AsciiTable::kerns_across_space)
        })
    }

    /// Kerning delta in px for one ASCII pair, read from the face's pair table.
    pub fn space_pair_advance(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        first: u8,
        second: u8,
    ) -> Option<f32> {
        if !(ASCII_MIN..=ASCII_MAX).contains(&first) || !(ASCII_MIN..=ASCII_MAX).contains(&second) {
            return None;
        }
        let (slot, units_per_em) = self.ascii_face_prepare(&params, features)?;
        let delta = {
            let table = self.ascii_tables.get(slot)?.table.as_ref()?;
            table.pair(first, second)
        };
        if delta == 0 || delta == PAIR_NEW || delta == PAIR_SLOW {
            return None;
        }
        #[cfg(test)]
        {
            self.space_pair_lookups = self.space_pair_lookups.saturating_add(1);
        }
        Some(f32::from(delta) * params.font_size_px / f32::from(units_per_em))
    }
}

/// Visit one pure ASCII run, choosing the spacing loop once for the whole piece.
#[expect(
    clippy::too_many_arguments,
    reason = "an ASCII run reads the shaper's tables, buffers and options"
)]
fn scan_ascii_piece<const SPACING: bool>(
    table: &mut AsciiTable,
    bytes: &[u8],
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    font_key: FontKey,
    font_cache: &FxHashMap<FontKey, Font>,
    buffer: &mut Buffer,
    plan_cache: &mut FxHashMap<PlanKey, ShapePlan>,
    out: &mut ShapedBuffer,
    unit_scale: f32,
    scale: f32,
) -> Option<f32> {
    let y_advance = 0.0_f32 * scale;
    let x_offset = 0.0_f32 * scale;
    let y_offset = -0.0_f32 * scale;
    let letter_spacing = params.letter_spacing;
    let word_spacing = params.word_spacing;
    let mut advance = 0.0;
    let mut cluster = params.source_offset;
    let mut last_cluster: Option<u32> = None;
    let mut resolve = |table: &AsciiTable, index: usize| {
        let font = font_cache.get(&font_key)?;
        ascii_pair_value(
            font, buffer, plan_cache, params, features, font_key.3, table, index,
        )
    };
    table.scan_ascii(
        bytes,
        &mut resolve,
        |table, byte, _index, units, prev_pair| {
            let this_cluster = cluster;
            cluster = cluster.saturating_add(1);
            let mut x_advance = (units as f32 * unit_scale) * scale;
            if SPACING && last_cluster != Some(this_cluster) {
                last_cluster = Some(this_cluster);
                let mut spacing = letter_spacing;
                if byte == b' ' {
                    spacing += word_spacing;
                }
                x_advance += spacing;
            }
            advance += x_advance;
            out.glyphs.push(ShapedGlyph {
                glyph_id: u32::from(table.glyph(byte)),
                cluster: this_cluster,
                x_advance,
                y_advance,
                x_offset,
                y_offset,
                flags: u8::from(prev_pair != 0) * FLAG_UNSAFE_TO_BREAK,
            });
        },
    )?;
    Some(advance)
}

/// Shape one ASCII pair to learn its kerning delta and reject non-pair positioning.
#[expect(
    clippy::too_many_arguments,
    reason = "pair shaping needs run, cache and table state"
)]
fn ascii_pair_value(
    font: &Font,
    buffer: &mut Buffer,
    plan_cache: &mut FxHashMap<PlanKey, ShapePlan>,
    params: &ShapeRunParams<'_>,
    features: &ShapeFeatures,
    variation: u64,
    table: &AsciiTable,
    index: usize,
) -> Option<i16> {
    let bytes = params.text.as_bytes();
    let first = *bytes.get(index)?;
    let second = *bytes.get(index + 1)?;
    let pair_text = params.text.get(index..index + 2)?;
    let pair_params = ShapeRunParams {
        text: pair_text,
        source_offset: 0,
        ..*params
    };
    if !shape_with_cached_plan(font, buffer, plan_cache, &pair_params, features, variation) {
        return None;
    }
    let infos = buffer.glyph_infos();
    let positions = buffer.glyph_positions();
    if infos.len() != 2 || positions.len() != 2 {
        return Some(PAIR_SLOW);
    }
    let (info0, info1) = (infos.first()?, infos.get(1)?);
    let (pos0, pos1) = (positions.first()?, positions.get(1)?);
    if info0.glyph_id != u32::from(table.glyph(first))
        || info1.glyph_id != u32::from(table.glyph(second))
        || info0.cluster != 0
        || info1.cluster != 1
    {
        return Some(PAIR_SLOW);
    }
    if pos0.x_offset != 0
        || pos0.y_offset != 0
        || pos1.x_offset != 0
        || pos1.y_offset != 0
        || pos0.y_advance != 0
        || pos1.y_advance != 0
    {
        return Some(PAIR_SLOW);
    }
    let delta = pos0.x_advance - table.advance(first);
    if pos1.x_advance != table.advance(second) {
        return Some(PAIR_SLOW);
    }
    let Ok(delta) = i16::try_from(delta) else {
        return Some(PAIR_SLOW);
    };
    if delta == PAIR_NEW || delta == PAIR_SLOW {
        return Some(PAIR_SLOW);
    }
    let kerned = delta != 0;
    if info0.flags().is_unsafe_to_break() || info1.flags().is_unsafe_to_break() != kerned {
        return Some(PAIR_SLOW);
    }
    Some(delta)
}
