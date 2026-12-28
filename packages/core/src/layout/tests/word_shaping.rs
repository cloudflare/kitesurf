// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::resources::fonts::make_font_context;
use crate::DomHandle;
use wave_text::fonts::{FontRegistry, FontStyle, GenericFamily};
use wave_text::shape::{
    ShapeContext, ShapeFeatures, ShapeRunOptions, ShapeRunParams, ShapedBuffer, ShapedGlyph, Shaper,
};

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

fn serif_params<'a>(
    fonts: &'a FontRegistry,
    text: &'a str,
    source_offset: u32,
) -> ShapeRunParams<'a> {
    let resolved = fonts
        .resolve_detailed(
            &[],
            GenericFamily::Serif,
            400.0,
            FontStyle::Normal,
            100.0,
            None,
        )
        .expect("serif resolves");
    let (bytes, face) = fonts.font_data(resolved.id).expect("font bytes");
    ShapeRunParams {
        font_id: resolved.id.index(),
        font_generation: fonts.generation(),
        font_bytes: bytes,
        font_blob: fonts.font_blob(resolved.id).map(|(blob, _)| blob),
        face_index: face,
        font_size_px: 16.0,
        text,
        source_offset,
        is_rtl: false,
        is_vertical: false,
        letter_spacing: 0.0,
        word_spacing: 0.0,
        options: ShapeRunOptions {
            weight: resolved.weight,
            ..Default::default()
        },
    }
}

fn keys(glyphs: &[ShapedGlyph]) -> Vec<(u32, u32, f32)> {
    glyphs
        .iter()
        .map(|glyph| (glyph.glyph_id, glyph.cluster, glyph.x_advance))
        .collect()
}

#[test]
fn context_shaping_kerns_across_nodes_and_keeps_clusters_local() {
    let fonts = make_font_context();
    let mut shaper = Shaper::new();
    let mut joined = ShapedBuffer::default();
    shaper.shape_run(serif_params(&fonts, "PASS", 0), &mut joined);
    let head = serif_params(&fonts, "P", 0);
    let mut alone = ShapedBuffer::default();
    shaper.shape_run(head, &mut alone);
    let after_a = ShapeContext {
        before: "",
        after: "A",
    };
    let mut kerned = ShapedBuffer::default();
    shaper.shape_run_in_context(head, after_a, &mut kerned);
    assert!(kerned.glyphs[0].x_advance < alone.glyphs[0].x_advance);
    assert_eq!(keys(&kerned.glyphs), keys(&joined.glyphs[..1]));
    let mut scratch = ShapedBuffer::default();
    let measured = shaper.measure_run_advance_in_context_with_features(
        head,
        after_a,
        1,
        false,
        &ShapeFeatures::default(),
        &mut scratch,
    );
    assert_eq!(measured, (kerned.runs[0].advance, 0.0));
    let around = ShapeContext {
        before: "P",
        after: "S",
    };
    let expected: Vec<_> = keys(&joined.glyphs[1..3])
        .into_iter()
        .map(|(id, cluster, advance)| (id, cluster + 6, advance))
        .collect();
    let hits = shaper.cache_hits();
    for _ in 0..2 {
        let mut middle = ShapedBuffer::default();
        shaper.shape_run_in_context(serif_params(&fonts, "AS", 7), around, &mut middle);
        assert_eq!(keys(&middle.glyphs), expected);
        let run = middle.runs[0];
        assert_eq!((run.source_start, run.source_end), (7, 9));
    }
    assert!(shaper.cache_hits() > hits);
}

#[test]
fn context_shaping_falls_back_when_a_ligature_spans_the_boundary() {
    let fonts = make_font_context();
    let mut shaper = Shaper::with_cache_cap(0);
    let mut ligated = ShapedBuffer::default();
    shaper.shape_run(serif_params(&fonts, "fi", 0), &mut ligated);
    assert_eq!(ligated.glyphs.len(), 1, "Noto Serif ligates fi");
    let after_i = ShapeContext {
        before: "",
        after: "i",
    };
    let before_f = ShapeContext {
        before: "f",
        after: "",
    };
    for (text, offset, context) in [("f", 0, after_i), ("i", 1, before_f)] {
        let mut alone = ShapedBuffer::default();
        shaper.shape_run(serif_params(&fonts, text, offset), &mut alone);
        let mut split = ShapedBuffer::default();
        shaper.shape_run_in_context(serif_params(&fonts, text, offset), context, &mut split);
        assert_eq!(split, alone, "{text}");
    }
}

fn node(dom: &DomHandle, selector: &str) -> u32 {
    let id = dom.query_selector(selector).expect("query parses");
    assert!(id > 0, "{selector} must exist");
    id as u32
}

#[test]
fn measuring_in_context_leaves_the_glyphs_for_layout() {
    let fonts = make_font_context();
    let mut shaper = Shaper::new();
    let params = serif_params(&fonts, "ASS ", 7);
    let context = ShapeContext {
        before: "P",
        after: "",
    };
    let mut out = ShapedBuffer::default();
    let first = shaper.measure_run_advance_in_context_with_features(
        params,
        context,
        3,
        false,
        &ShapeFeatures::default(),
        &mut out,
    );
    shaper.shape_run_in_context(params, context, &mut out);
    assert!((out.runs[0].advance - first.0).abs() < 1e-3);
    assert!((out.glyphs[3].x_advance - first.1).abs() < 1e-3);
    let again = shaper.measure_run_advance_in_context_with_features(
        params,
        context,
        3,
        false,
        &ShapeFeatures::default(),
        &mut out,
    );
    assert_eq!(first, again);
    // The one miss shapes through the ASCII table, which `cache_hits` counts too.
    assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (3, 1));
}

fn joined_paragraph(content: &str) -> DomHandle {
    let html = format!(
        r#"<!DOCTYPE html><html><head><style>
body {{ margin: 0; font: 16px/20px serif }} #box {{ width: 400px }}
</style></head><body><p id=box>{content}</p></body></html>"#
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.resolve_layout();
    dom
}

fn hits_misses_and_context_runs(dom: &DomHandle) -> (u64, u64, u64) {
    let doc = dom.doc_for_test().borrow();
    let shaper = &doc.text.shaper;
    (
        shaper.cache_hits(),
        shaper.cache_misses(),
        shaper.context_runs(),
    )
}

#[test]
fn a_boundary_that_does_not_kern_skips_the_context_path() {
    let fonts = make_font_context();
    let mut shaper = Shaper::new();
    let params = serif_params(&fonts, "", 0);
    let pairs = [
        ("(", "L", false),
        ("k", ")", false),
        ("P", "A", true),
        ("f", "i", true),
        ("e\u{0301}", "L", true),
    ];
    for (first, second, expected) in pairs {
        for _ in 0..2 {
            let interacts = shaper.graphemes_interact(params, first, second);
            assert_eq!(interacts, expected, "{first}{second}");
        }
    }
    let link = joined_paragraph("see(<a>Link</a>), ok");
    assert_eq!(hits_misses_and_context_runs(&link).2, 0);
    let kerned = joined_paragraph("see(<a>P</a>ASS), ok");
    assert!(hits_misses_and_context_runs(&kerned).2 > 0);
}

#[test]
fn relayout_of_a_joined_paragraph_hits_the_shape_caches() {
    let dom = joined_paragraph(&"see(<a>P</a>ASS), ok ".repeat(8));
    let (hits, misses, context_runs) = hits_misses_and_context_runs(&dom);
    let paragraph = node(&dom, "#box");
    assert!(dom.set_attribute(paragraph, "style", "width: 120px"));
    dom.resolve_layout();
    let after = hits_misses_and_context_runs(&dom);
    assert!(after.2 > context_runs, "joined runs are laid out again");
    assert!(after.0 > hits);
    assert_eq!(after.1, misses, "relayout shapes nothing anew");
}

#[test]
fn a_span_shown_inside_a_word_keeps_the_words_kerning() {
    // Noto Serif kerns P before A, so shaping each text node alone would push the rest of the
    // split word right of the unsplit one, as in css-display/display-inline-dynamic-001.
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><html><head><style>
body { margin: 0; font: 16px/20px serif } .ib { display: inline-block }
</style></head><body>
<div><span class=ib id=split>P<span id=showme style="display: none">AS</span>S</span></div>
<div><span class=ib id=whole>PASS</span></div>
</body></html>"#,
        "https://test.example/",
    );
    dom.resolve_layout();
    let showme = node(&dom, "#showme");
    assert!(dom.set_attribute(showme, "style", "display: inline"));
    dom.resolve_layout();
    let right = |id: u32| {
        let (x, _, width, _) = dom.test_bounding_rect(id);
        x + width
    };
    let (split, whole) = (node(&dom, "#split"), node(&dom, "#whole"));
    let texts = dom.child_ids(split);
    let (shown_x, _, _, _) = dom.test_bounding_rect(showme);
    assert!((shown_x - right(texts[0])).abs() < 1e-3);
    assert!((right(split) - right(whole)).abs() < 1e-3);
    let ends = (right(texts[2]), right(dom.child_ids(whole)[0]));
    assert!((ends.0 - ends.1).abs() < 1e-3, "{ends:?}");
}
