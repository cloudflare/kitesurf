// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::resources::fonts::make_font_context;
use wave_text::fonts::{FontRegistry, FontStyle, GenericFamily};
use wave_text::shape::{ShapeRunOptions, ShapeRunParams, ShapedBuffer, Shaper};

type Glyph = (u32, u32, f32, f32, f32, f32);
type Shaped = (Vec<Glyph>, Vec<f32>);

fn shape_words(
    shaper: &mut Shaper,
    fonts: &FontRegistry,
    family: GenericFamily,
    text: &str,
) -> Shaped {
    let resolved = fonts
        .resolve_detailed(&[], family, 400.0, FontStyle::Normal, 100.0, None)
        .expect("generic family resolves");
    let (bytes, face) = fonts.font_data(resolved.id).expect("font bytes");
    let blob = fonts.font_blob(resolved.id).map(|(blob, _)| blob);
    let mut glyphs = Vec::new();
    let mut advances = Vec::new();
    for word in text.split_inclusive(' ') {
        let mut buffer = ShapedBuffer::default();
        let params = ShapeRunParams {
            font_id: resolved.id.index(),
            font_generation: fonts.generation(),
            font_bytes: bytes,
            font_blob: blob,
            face_index: face,
            font_size_px: 16.0,
            text: word,
            source_offset: 0,
            is_rtl: false,
            is_vertical: false,
            letter_spacing: 0.0,
            word_spacing: 0.0,
            options: ShapeRunOptions {
                weight: resolved.weight,
                ..Default::default()
            },
        };
        shaper.shape_run(params, &mut buffer);
        for glyph in &buffer.glyphs {
            glyphs.push((
                glyph.glyph_id,
                glyph.cluster,
                glyph.x_advance,
                glyph.y_advance,
                glyph.x_offset,
                glyph.y_offset,
            ));
        }
        advances.extend(buffer.runs.iter().map(|run| run.advance));
    }
    (glyphs, advances)
}

#[test]
fn words_reused_from_earlier_runs_shape_like_the_whole_run() {
    // Kerning pairs, ligatures, digits, punctuation, marks on spaces and letters, then the same
    // words reordered so each is reused next to different neighbours.
    let seen = "AVATAR To Yo office fly 1/2 W.A.V. (Tę) naïve \u{0301}x Ωμέγα Жук  two  spaces";
    let reordered = "Ωμέγα naïve spaces \u{0301}x office (Tę) Yo  W.A.V. AVATAR two fly 1/2 Жук To";
    let fonts = make_font_context();
    for family in [
        GenericFamily::SansSerif,
        GenericFamily::Serif,
        GenericFamily::Monospace,
    ] {
        let mut uncached = Shaper::with_cache_cap(0);
        let fresh = shape_words(&mut uncached, &fonts, family, reordered);
        let mut warm = Shaper::new();
        shape_words(&mut warm, &fonts, family, seen);
        assert_eq!(
            shape_words(&mut warm, &fonts, family, reordered),
            fresh,
            "{family:?}"
        );
    }
}
