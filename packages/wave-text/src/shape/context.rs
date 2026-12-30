//! Shaping and measuring a run between its neighbouring context text.

use super::cache::{WordShapeKey, has_font_data};
use super::run::{
    CapsMode, ShapeContext, ShapeFeatures, ShapeRunParams, ShapedBuffer, ShapedGlyph, build_run,
    primary_advance, scale_glyphs,
};
use super::{CONTEXT_KEY_TAG, Shaper, WORD_KEY_MIX, trailing_unit_advance};

impl Shaper {
    /// Shape one run between `context` text and append only the run's own glyphs to `out`.
    /// A glyph cluster straddling either boundary falls back to shaping the run alone.
    #[inline]
    pub fn shape_run_in_context(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        out: &mut ShapedBuffer,
    ) {
        self.shape_run_in_context_with_features(params, context, &ShapeFeatures::default(), out);
    }

    /// Shape one run between `context` text with extra OpenType features.
    pub fn shape_run_in_context_with_features(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) {
        let resolved = self.resolve_caps_features(&params, features);
        let features = resolved.as_ref().unwrap_or(features);
        if features.caps != CapsMode::Normal && self.shape_synthetic_caps(params, features, out) {
            return;
        }
        if context.is_empty() || params.text.is_empty() || !has_font_data(&params) {
            self.shape_run_plain(params, features, out);
            return;
        }
        let joined = self.join_context(params.text, context);
        self.shape_joined(params, context, &joined, features, out);
        self.context_text = joined;
    }

    pub(super) fn join_context(&mut self, text: &str, context: ShapeContext<'_>) -> String {
        self.context_runs = self.context_runs.saturating_add(1);
        let mut joined = std::mem::take(&mut self.context_text);
        joined.clear();
        joined.push_str(context.before);
        joined.push_str(text);
        joined.push_str(context.after);
        joined
    }

    fn context_cache_entry(
        &mut self,
        joined: &ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        features: &ShapeFeatures,
    ) -> Option<(WordShapeKey, (u64, u64))> {
        let (key, variation) = self.cache_entry_params(joined, features, false)?;
        let tag = context_key(context);
        Some((
            (key ^ tag).wrapping_mul(WORD_KEY_MIX),
            (variation.0 ^ tag, variation.1),
        ))
    }

    fn shape_joined(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        joined: &str,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) {
        let Ok(glyph_start) = u32::try_from(out.glyphs.len()) else {
            return;
        };
        let joined_params = ShapeRunParams {
            text: joined,
            ..params
        };
        let cache_entry = self.context_cache_entry(&joined_params, context, features);
        let cached = cache_entry
            .and_then(|(key, variation)| self.cache.lookup(key, &joined_params, variation));
        let advance = if let Some(entry) = cached {
            self.cache.hits = self.cache.hits.saturating_add(1);
            self.cache.append_cached(entry, out, params)
        } else {
            let unit_advance = self.shape_unit_glyphs_in_context(
                &joined_params,
                context.before.len(),
                &params,
                features,
                out,
            );
            if let Some((key, variation)) = cache_entry {
                self.cache.misses = self.cache.misses.saturating_add(1);
                let added = out.glyphs.get(glyph_start as usize..).unwrap_or(&[]);
                self.cache
                    .insert(key, &joined_params, added, unit_advance, variation);
            }
            scale_glyphs(&mut out.glyphs[glyph_start as usize..], params)
        };
        out.runs.push(build_run(params, glyph_start, advance, out));
    }

    /// Measure through the word cache, filling it on a miss: the layout pass that follows
    /// a measurement needs the same glyphs, so the run is shaped only once.
    pub(super) fn measure_joined(
        &mut self,
        params: ShapeRunParams<'_>,
        context: ShapeContext<'_>,
        joined: &str,
        trim: usize,
        features: &ShapeFeatures,
        scratch: &mut ShapedBuffer,
    ) -> (f32, f32) {
        let scale = params.font_size_px;
        let joined_params = ShapeRunParams {
            text: joined,
            ..params
        };
        let cache_entry = self.context_cache_entry(&joined_params, context, features);
        if let Some((key, variation)) = cache_entry {
            if let Some(entry) = self.cache.lookup(key, &joined_params, variation) {
                self.cache.hits = self.cache.hits.saturating_add(1);
                let unit_trailing = if trim >= params.text.len() {
                    0.0
                } else {
                    self.cache.trailing_advance(entry, trim, params.is_vertical)
                };
                return (entry.advance * scale, unit_trailing * scale);
            }
        }
        let mark = scratch.glyphs.len();
        let run_mark = scratch.runs.len();
        self.shape_joined(params, context, joined, features, scratch);
        let advance = scratch.runs.get(run_mark).map_or(0.0, |run| run.advance);
        let trailing = trailing_unit_advance(
            &scratch.glyphs[mark..],
            params.source_offset,
            trim,
            params.text.len(),
            params.is_vertical,
        );
        scratch.glyphs.truncate(mark);
        scratch.runs.truncate(run_mark);
        (advance, trailing)
    }
    /// Shape `joined` and keep the unit glyphs of the `params.text` slice at `before_len`.
    /// Clusters are rebased onto `params.source_offset`; returns the kept unit advance.
    fn shape_unit_glyphs_in_context(
        &mut self,
        joined: &ShapeRunParams<'_>,
        before_len: usize,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) -> f32 {
        let mark = out.glyphs.len();
        let local = ShapeRunParams {
            source_offset: 0,
            ..*joined
        };
        self.shape_unit_glyphs(&local, features, out);
        let start = u32::try_from(before_len).unwrap_or(u32::MAX);
        let end = start.saturating_add(u32::try_from(params.text.len()).unwrap_or(u32::MAX));
        let joined_end = u32::try_from(joined.text.len()).unwrap_or(u32::MAX);
        let has_cluster = |offset: u32| out.glyphs[mark..].iter().any(|g| g.cluster == offset);
        let clean_start = start == 0 || has_cluster(start);
        let clean_end = end >= joined_end || has_cluster(end);
        if !clean_start || !clean_end {
            out.glyphs.truncate(mark);
            return self.shape_unit_glyphs(params, features, out);
        }
        let mut advance = 0.0;
        let mut write = mark;
        for read in mark..out.glyphs.len() {
            let glyph = out.glyphs[read];
            if glyph.cluster < start || glyph.cluster >= end {
                continue;
            }
            advance += primary_advance(&glyph, params.is_vertical);
            out.glyphs[write] = ShapedGlyph {
                cluster: params.source_offset.saturating_add(glyph.cluster - start),
                ..glyph
            };
            write += 1;
        }
        out.glyphs.truncate(write);
        advance
    }
}

/// Keeps a context-shaped word cache entry apart from the same text shaped alone or split
/// elsewhere: the joined text plus both context lengths determine the kept glyphs.
fn context_key(context: ShapeContext<'_>) -> u64 {
    let before = u64::from(u32::try_from(context.before.len()).unwrap_or(u32::MAX));
    let after = u64::from(u32::try_from(context.after.len()).unwrap_or(u32::MAX));
    (((before << 32) | after) ^ CONTEXT_KEY_TAG).wrapping_mul(WORD_KEY_MIX)
}
