//! Caps feature resolution and synthetic small-caps segment shaping.

use crate::bidi_segment::grapheme_boundaries;
use harfrust::Font;

use super::cache::has_font_data;
use super::run::{CapsMode, ShapeFeatures, ShapeRunParams, ShapedBuffer, ShapedGlyph};
use super::{SYNTHETIC_CAPS_SCALE, Shaper};

impl Shaper {
    /// Replace a caps mode the font has no feature for with the mode the reference falls back to.
    pub(super) fn resolve_caps_features(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<ShapeFeatures> {
        if features.caps == CapsMode::Normal || !has_font_data(params) {
            return None;
        }
        let entry = self.base_font_for(params);
        let font = entry.font.as_ref()?;
        let caps = match features.caps {
            CapsMode::PetiteCaps if !gsub_has_feature(font, *b"pcap") => CapsMode::SmallCaps,
            CapsMode::AllPetiteCaps if !gsub_has_feature(font, *b"pcap") => CapsMode::AllSmallCaps,
            CapsMode::Unicase
                if !gsub_has_feature(font, *b"unic") && gsub_has_feature(font, *b"smcp") =>
            {
                let mut resolved = features.clone();
                resolved.unicase_small_caps = true;
                return Some(resolved);
            }
            caps => caps,
        };
        if caps == features.caps {
            return None;
        }
        let mut resolved = features.clone();
        resolved.caps = caps;
        Some(resolved)
    }
    /// Which case categories the font cannot serve with its own caps features.
    pub(super) fn caps_synthesis_targets_for(
        &mut self,
        params: &ShapeRunParams<'_>,
        features: &ShapeFeatures,
    ) -> Option<(bool, bool)> {
        if features.caps == CapsMode::Normal || !has_font_data(params) {
            return None;
        }
        let entry = self.base_font_for(params);
        let font = entry.font.as_ref()?;
        let (lower, upper) = caps_synthesis_targets(features.caps);
        let lower_synth = lower.is_some_and(|tag| caps_tag_missing(font, features, tag));
        let upper_synth = upper.is_some_and(|tag| caps_tag_missing(font, features, tag));
        (lower_synth || upper_synth).then_some((lower_synth, upper_synth))
    }

    /// Shape the run in segments when the font lacks the caps feature; false leaves it alone.
    pub(super) fn shape_synthetic_caps(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        out: &mut ShapedBuffer,
    ) -> bool {
        let mut sink = ShapeCapsSink { out };
        run_caps_segments(self, params, features, 0, &mut sink).is_some()
    }

    /// Measure a synthesized caps run segment by segment; None leaves the normal path.
    pub(super) fn measure_synthetic_caps(
        &mut self,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim_local_offset: usize,
        known_single_word: bool,
        scratch: &mut ShapedBuffer,
    ) -> Option<(f32, f32)> {
        let mut sink = MeasureCapsSink {
            scratch,
            known_single_word,
            total: 0.0,
            trailing: 0.0,
        };
        run_caps_segments(self, params, features, trim_local_offset, &mut sink)
    }
}

/// The lowercase and uppercase caps tags a mode wants, when it has one for each case.
fn caps_synthesis_targets(caps: CapsMode) -> (Option<[u8; 4]>, Option<[u8; 4]>) {
    match caps {
        CapsMode::Normal | CapsMode::TitlingCaps => (None, None),
        CapsMode::SmallCaps => (Some(*b"smcp"), None),
        CapsMode::AllSmallCaps => (Some(*b"smcp"), Some(*b"c2sc")),
        CapsMode::PetiteCaps => (Some(*b"pcap"), None),
        CapsMode::AllPetiteCaps => (Some(*b"pcap"), Some(*b"c2pc")),
        CapsMode::Unicase => (None, Some(*b"unic")),
    }
}

/// A tag is missing when the font has no such GSUB feature and the style did not turn it off.
fn caps_tag_missing(font: &Font, features: &ShapeFeatures, tag: [u8; 4]) -> bool {
    let disabled = features
        .extra_features
        .iter()
        .rev()
        .find(|(existing, _)| *existing == tag)
        .is_some_and(|(_, value)| *value == 0);
    !disabled && !gsub_has_feature(font, tag)
}

fn gsub_has_feature(font: &Font, tag: [u8; 4]) -> bool {
    let Some(data) = font.tables().gsub_data() else {
        return false;
    };
    let be_u16 = |at: usize| {
        let pair = data.get(at..at + 2)?;
        Some(usize::from(u16::from_be_bytes([pair[0], pair[1]])))
    };
    let Some(offset) = be_u16(6) else {
        return false;
    };
    let Some(count) = be_u16(offset) else {
        return false;
    };
    let record_start = offset + 2;
    (0..count).any(|index| {
        let record = record_start + index * 6;
        data.get(record..record + 4) == Some(&tag[..])
    })
}

struct CapsSegment {
    start: usize,
    end: usize,
    synth: bool,
}

fn caps_segments(text: &str, lower_synth: bool, upper_synth: bool) -> Vec<CapsSegment> {
    let boundaries = grapheme_boundaries(text);
    let mut segments: Vec<CapsSegment> = Vec::new();
    for pair in boundaries.windows(2) {
        let (start, end) = (pair[0] as usize, pair[1] as usize);
        let synth = text[start..end].chars().any(|ch| {
            if ch.is_lowercase() {
                lower_synth
            } else if ch.is_uppercase() {
                upper_synth
            } else {
                false
            }
        });
        match segments.last_mut() {
            Some(last) if last.synth == synth => last.end = end,
            _ => segments.push(CapsSegment { start, end, synth }),
        }
    }
    segments
}

/// `text` mapped to one case, recording where each source byte starts in the result.
fn case_map<I: Iterator<Item = char>>(
    text: &str,
    mut map_char: impl FnMut(char) -> I,
) -> (String, Vec<(u32, u32)>) {
    let mut mapped = String::with_capacity(text.len());
    let mut map: Vec<(u32, u32)> = Vec::with_capacity(text.len() + 1);
    for (original, ch) in text.char_indices() {
        map.push((mapped.len() as u32, original as u32));
        for next in map_char(ch) {
            mapped.push(next);
        }
    }
    map.push((mapped.len() as u32, text.len() as u32));
    (mapped, map)
}

fn map_original_to_transformed(map: &[(u32, u32)], original: usize, fallback: usize) -> usize {
    let target = u32::try_from(original).unwrap_or(u32::MAX);
    map.iter()
        .find(|(_, source)| *source >= target)
        .map_or(fallback, |(mapped, _)| *mapped as usize)
}

/// Rebase glyph clusters shaped on a transformed segment back onto the source segment.
fn remap_synthetic_clusters(glyphs: &mut [ShapedGlyph], source_offset: u32, map: &[(u32, u32)]) {
    for glyph in glyphs {
        let local = glyph.cluster.saturating_sub(source_offset);
        let index = map.partition_point(|(mapped, _)| *mapped <= local);
        if index > 0 {
            glyph.cluster = source_offset.saturating_add(map[index - 1].1);
        }
    }
}

/// Sink for the shared caps synthesis segment walk.
trait CapsSegmentSink {
    type Output;

    fn synth(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        map: &[(u32, u32)],
        trim: usize,
    );

    fn plain(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim: usize,
    );

    fn finish(&mut self) -> Self::Output;
}

struct ShapeCapsSink<'a> {
    out: &'a mut ShapedBuffer,
}

impl CapsSegmentSink for ShapeCapsSink<'_> {
    type Output = ();

    fn synth(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        map: &[(u32, u32)],
        _trim: usize,
    ) {
        let glyph_mark = self.out.glyphs.len();
        shaper.shape_run_plain(params, features, &mut *self.out);
        remap_synthetic_clusters(
            &mut self.out.glyphs[glyph_mark..],
            params.source_offset,
            map,
        );
    }

    fn plain(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        _trim: usize,
    ) {
        shaper.shape_run_plain(params, features, &mut *self.out);
    }

    fn finish(&mut self) {}
}

struct MeasureCapsSink<'a> {
    scratch: &'a mut ShapedBuffer,
    known_single_word: bool,
    total: f32,
    trailing: f32,
}

impl MeasureCapsSink<'_> {
    fn measure(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim: usize,
    ) -> (f32, f32) {
        shaper.measure_plain(
            params,
            features,
            trim,
            self.known_single_word,
            &mut *self.scratch,
        )
    }
}

impl CapsSegmentSink for MeasureCapsSink<'_> {
    type Output = (f32, f32);

    fn synth(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        map: &[(u32, u32)],
        trim: usize,
    ) {
        let mapped_trim = map_original_to_transformed(map, trim, params.text.len());
        let (total, trailing) = self.measure(shaper, params, features, mapped_trim);
        self.total += total;
        self.trailing += trailing;
    }

    fn plain(
        &mut self,
        shaper: &mut Shaper,
        params: ShapeRunParams<'_>,
        features: &ShapeFeatures,
        trim: usize,
    ) {
        let (total, trailing) = self.measure(shaper, params, features, trim);
        self.total += total;
        self.trailing += trailing;
    }

    fn finish(&mut self) -> (f32, f32) {
        (self.total, self.trailing)
    }
}

/// Features for one caps segment: the caps mode it shapes under and whether it is synthesized.
fn caps_segment_features(
    features: &ShapeFeatures,
    caps: CapsMode,
    synthetic: bool,
) -> ShapeFeatures {
    let mut out = features.clone();
    out.caps = caps;
    out.unicase_small_caps = false;
    out.synthetic_caps = synthetic;
    out
}

fn run_caps_segments<S: CapsSegmentSink>(
    shaper: &mut Shaper,
    params: ShapeRunParams<'_>,
    features: &ShapeFeatures,
    trim_local_offset: usize,
    sink: &mut S,
) -> Option<S::Output> {
    let (lower_synth, upper_synth) = shaper.caps_synthesis_targets_for(&params, features)?;
    let segments = caps_segments(params.text, lower_synth, upper_synth);
    if !segments.iter().any(|segment| segment.synth) {
        return None;
    }
    let text = params.text;
    for segment in segments {
        let segment_text = &text[segment.start..segment.end];
        let segment_len = segment.end - segment.start;
        let trim = trim_local_offset
            .saturating_sub(segment.start)
            .min(segment_len);
        let segment_offset = params
            .source_offset
            .saturating_add(u32::try_from(segment.start).unwrap_or(u32::MAX));
        if segment.synth {
            let (mapped, map, scale, caps) = if features.unicase_small_caps {
                let (lower, map) = case_map(segment_text, char::to_lowercase);
                (lower, map, 1.0, CapsMode::SmallCaps)
            } else {
                let (upper, map) = case_map(segment_text, char::to_uppercase);
                (upper, map, SYNTHETIC_CAPS_SCALE, CapsMode::Normal)
            };
            let segment_params = ShapeRunParams {
                text: &mapped,
                source_offset: segment_offset,
                font_size_px: params.font_size_px * scale,
                ..params
            };
            let segment_features = caps_segment_features(features, caps, true);
            sink.synth(shaper, segment_params, &segment_features, &map, trim);
            continue;
        }
        let segment_params = ShapeRunParams {
            text: segment_text,
            source_offset: segment_offset,
            ..params
        };
        if features.unicase_small_caps {
            let segment_features = caps_segment_features(features, CapsMode::Normal, false);
            sink.plain(shaper, segment_params, &segment_features, trim);
        } else {
            sink.plain(shaper, segment_params, features, trim);
        }
    }
    Some(sink.finish())
}
