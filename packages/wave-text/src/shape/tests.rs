use super::{
    build_unit_glyph, contains_whitespace, features_key, shape_features, CapsMode, ShapedBuffer,
    ShapedGlyph, ShapeFeatures, ShapeRunOptions, ShapeRunParams, Shaper, WordShapeCache,
    GLYPH_INFLATION_FACTOR, GLYPH_INFLATION_SLACK,
};
use crate::fonts::{FontFaceDescriptors, FontRegistry, FontStyle, GenericFamily};
use harfrust::{
    shape, Buffer, Direction, Font, GlyphInfo, GlyphPosition, ShapeOptions, ShapePlan, ShaperFont,
};
use linebender_resource_handle::Blob;
use std::mem::size_of;

fn params<'a>(text: &'a str) -> ShapeRunParams<'a> {
    ShapeRunParams {
        font_id: 1,
        font_generation: 1,
        font_bytes: &[],
        font_blob: None,
        face_index: 0,
        font_size_px: 10.0,
        text,
        source_offset: 0,
        is_rtl: false,
        is_vertical: false,
        letter_spacing: 0.0,
        word_spacing: 0.0,
        options: ShapeRunOptions::default(),
    }
}
fn shape_one(shaper: &mut Shaper, params: ShapeRunParams<'_>) -> ShapedBuffer {
    let mut out = ShapedBuffer::default();
    shaper.shape_run(params, &mut out);
    out
}
#[test]
fn a_long_run_moves_its_glyphs_only_when_it_is_full() {
    let (mut glyphs, mut moves) = (Vec::<ShapedGlyph>::new(), 0);
    for _ in 0..20_000 {
        let room = glyphs.capacity();
        super::reserve_glyphs(&mut glyphs, 5);
        moves += usize::from(glyphs.capacity() != room);
        glyphs.extend([ShapedGlyph::default(); 5]);
    }
    assert!(moves < 40, "{moves} moves");
    assert!(glyphs.capacity() <= glyphs.len() + glyphs.len() / 4);
}
#[test]
fn fallback_shapes_ascii_utf8_and_clusters() {
    assert!(size_of::<ShapedGlyph>() <= 28);
    let mut shaper = Shaper::new();
    let mut p = params("ab");
    p.source_offset = 100;
    let out = shape_one(&mut shaper, p);
    assert_eq!(out.glyphs.len(), 2);
    assert_eq!(out.glyphs[0].glyph_id, u32::from('a'));
    assert_eq!((out.glyphs[0].cluster, out.glyphs[1].cluster), (100, 101));
    assert_eq!(out.glyphs[0].x_advance, 6.0);
    assert_eq!(out.runs[0].source_start, 100);
    assert_eq!(out.runs[0].source_end, 102);
    let utf8 = shape_one(&mut shaper, params("éx"));
    assert_eq!((utf8.glyphs[0].cluster, utf8.glyphs[1].cluster), (0, 2));
    assert_eq!(utf8.runs[0].source_end, 3);
}
#[test]
fn glyph_inflation_limit_rejects_only_past_the_limit() {
    let limit = 10 * GLYPH_INFLATION_FACTOR + GLYPH_INFLATION_SLACK;
    assert!(!Shaper::glyph_count_exceeds_limit(10, limit));
    assert!(Shaper::glyph_count_exceeds_limit(10, limit + 1));
    assert!(!Shaper::glyph_count_exceeds_limit(usize::MAX, 0));
}
#[test]
fn fallback_shapes_rtl_vertical_and_spacing() {
    let mut shaper = Shaper::new();
    let mut rtl = params("abc");
    rtl.is_rtl = true;
    let out = shape_one(&mut shaper, rtl);
    assert!(out.runs[0].is_rtl);
    assert_eq!(out.glyphs[0].glyph_id, u32::from('c'));
    assert_eq!((out.glyphs[0].cluster, out.glyphs[2].cluster), (2, 0));
    let mut vertical = params("ab");
    vertical.is_vertical = true;
    let out = shape_one(&mut shaper, vertical);
    assert!(out.runs[0].is_vertical);
    assert_eq!(out.glyphs[0].x_advance, 0.0);
    assert_eq!(out.glyphs[0].y_advance, 6.0);
    assert_eq!(out.total_advance(), 12.0);
    let mut spaced = params("a b");
    spaced.letter_spacing = 1.0;
    spaced.word_spacing = 3.0;
    let out = shape_one(&mut shaper, spaced);
    let advances: Vec<f32> = out.glyphs.iter().map(|glyph| glyph.x_advance).collect();
    assert_eq!(advances, vec![7.0, 10.0, 7.0]);
    assert_eq!(out.runs[0].advance, 24.0);
}
#[test]
fn hyphen_measure_and_shape_match_dash() {
    let mut shaper = Shaper::new();
    let mut scratch = ShapedBuffer::default();
    let mut p = params("aaa-bbb");
    p.source_offset = 4;
    let advance = shaper
        .measure_run_advance_with_features(
            ShapeRunParams { text: "-", ..p },
            &ShapeFeatures::default(),
            1,
            &mut scratch,
        )
        .0;
    let dash = shape_one(&mut shaper, params("-"));
    assert!(advance > 0.0);
    assert_eq!(advance, dash.runs[0].advance);
    let mut out = ShapedBuffer::default();
    let run = shaper.shape_hyphen_with_features(p, &ShapeFeatures::default(), &mut out);
    assert_eq!(run.source_start, 4);
    assert_eq!(run.source_end, 5);
    assert_eq!(run.advance, advance);
    assert_eq!(out.glyphs.len(), 1);
    assert_eq!(out.glyphs[0].glyph_id, u32::from('-'));
    assert_eq!(out.glyphs[0].cluster, 4);
}
#[test]
fn hyphen_measure_and_shape_with_real_font() {
    let font_bytes = real_font_bytes("Arimo.ttf");
    let mut shaper = Shaper::new();
    let mut scratch = ShapedBuffer::default();
    let mut p = params("aaa");
    p.font_id = 7;
    p.font_bytes = &font_bytes;
    p.font_size_px = 16.0;
    let advance = shaper
        .measure_run_advance_with_features(
            ShapeRunParams { text: "-", ..p },
            &ShapeFeatures::default(),
            1,
            &mut scratch,
        )
        .0;
    let mut out = ShapedBuffer::default();
    let run = shaper.shape_hyphen_with_features(p, &ShapeFeatures::default(), &mut out);
    assert!(advance > 0.0);
    assert!((advance - run.advance).abs() < 1e-4);
    assert_eq!(run.glyph_len, 1);
}
fn measure_and_shape(
    shaper: &mut Shaper,
    params: ShapeRunParams<'_>,
    trim_local: usize,
) -> ((f32, f32), (f32, f32)) {
    let mut scratch = ShapedBuffer::default();
    let measured = shaper.measure_run_advance_with_features(
        params,
        &ShapeFeatures::default(),
        trim_local,
        &mut scratch,
    );
    let shaped = shape_one(shaper, params);
    let total: f32 = shaped.runs.iter().map(|run| run.advance).sum();
    let trim_abs = params
        .source_offset
        .saturating_add(u32::try_from(trim_local).unwrap_or(u32::MAX));
    let trailing: f32 = shaped
        .glyphs
        .iter()
        .filter(|glyph| glyph.cluster >= trim_abs)
        .map(|glyph| {
            if params.is_vertical {
                glyph.y_advance
            } else {
                glyph.x_advance
            }
        })
        .sum();
    (measured, (total, trailing))
}
#[test]
fn measure_run_advance_split_matches_unsplit_and_negative_control() {
    let mut shaper = Shaper::new();
    let mut scratch = ShapedBuffer::default();
    let texts = ["a", "ab", "hello", "caf\u{e9}", "你好", "hello "];
    for &text in &texts {
        for trim in [text.len(), text.len().min(2)] {
            let mut p = params(text);
            p.source_offset = 4;
            let split =
                shaper.measure_plain(p, &ShapeFeatures::default(), trim, true, &mut scratch);
            let unsplit = shaper.measure_run_advance_with_features(
                p,
                &ShapeFeatures::default(),
                trim,
                &mut scratch,
            );
            assert_eq!(split, unsplit, "{text:?} trim={trim}");
        }
    }
    let mut words = params("two words");
    words.source_offset = 4;
    assert!(shaper.cache_key_for(&words).is_none());
    assert!(shaper.cache_key_for_inner(&words, false).is_none());
    assert!(shaper.cache_key_for_inner(&words, true).is_some());
    let mut empty = params("");
    empty.source_offset = 4;
    assert!(shaper.cache_key_for_inner(&empty, true).is_none());
    let mut spaced = params("hi");
    spaced.source_offset = 4;
    spaced.letter_spacing = 0.5;
    assert!(shaper.cache_key_for_inner(&spaced, true).is_none());
}

#[test]
fn measure_run_advance_matches_fallback_shaping() {
    let texts = [
        "",
        "a",
        "ab",
        "hello world",
        "The quick brown fox",
        "é",
        "café x",
        "你好 世界",
    ];
    let spacing = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.25), (0.5, 0.25)];
    for &text in &texts {
        for &(letter_spacing, word_spacing) in &spacing {
            for trim_local in [0, 1, 3, text.len(), text.len() + 4] {
                let mut shaper = Shaper::with_cache_cap(0);
                let mut p = params(text);
                p.letter_spacing = letter_spacing;
                p.word_spacing = word_spacing;
                let (measured, shaped) = measure_and_shape(&mut shaper, p, trim_local);
                assert_eq!(
                    measured, shaped,
                    "text={text:?} spacing=({letter_spacing}, {word_spacing}) trim={trim_local}"
                );
            }
        }
    }
    let mut vertical = params("a b");
    vertical.is_vertical = true;
    vertical.letter_spacing = 0.5;
    vertical.word_spacing = 0.25;
    let mut shaper = Shaper::with_cache_cap(0);
    assert_eq!(
        measure_and_shape(&mut shaper, vertical, 2).0,
        measure_and_shape(&mut shaper, vertical, 2).1
    );
}
#[test]
fn fallback_width_follows_unicode_properties() {
    let widths = [
        ("a", 6.0),
        ("\u{e9}", 6.0),
        ("\u{5d0}", 6.0),
        ("\u{e01}", 6.0),
        ("\u{303f}", 6.0),
        ("\u{2764}", 6.0),
        ("\u{1f1f5}", 6.0),
        ("\u{4e00}", 10.0),
        ("\u{3042}", 10.0),
        ("\u{3000}", 10.0),
        ("\u{ff21}", 10.0),
        ("\u{ff60}", 10.0),
        ("\u{d55c}", 10.0),
        ("\u{20000}", 10.0),
        ("\u{1f600}", 10.0),
        ("\u{ff61}", 5.0),
        ("\u{ff71}", 5.0),
        ("\u{ff76}\u{ff9e}", 10.0),
        ("\u{ffa1}", 5.0),
        ("\u{ad}", 0.0),
        ("\u{200b}", 0.0),
        ("\u{feff}", 0.0),
        ("\u{301}", 0.0),
        ("e\u{301}", 6.0),
        ("a\u{20dd}", 6.0),
        ("\u{e01}\u{e34}\u{e48}", 6.0),
        ("\u{915}\u{941}", 6.0),
        ("\u{915}\u{93f}", 12.0),
        ("\u{4e00}\u{e0100}", 10.0),
        ("\u{304b}\u{3099}", 10.0),
        ("\u{1112}\u{1161}\u{11ab}", 10.0),
        ("\u{2764}\u{fe0f}", 10.0),
        ("1\u{fe0f}\u{20e3}", 10.0),
        ("\u{261d}\u{1f3fd}", 10.0),
        ("\u{1f44d}\u{1f3fd}", 10.0),
        ("\u{26f9}\u{200d}\u{2642}", 10.0),
        ("\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}", 10.0),
        ("\u{1f1f5}\u{1f1f9}\u{1f1ef}\u{1f1f5}", 20.0),
    ];
    let mut shaper = Shaper::new();
    for (text, width) in widths {
        for (is_rtl, is_vertical) in [(false, false), (true, false), (false, true)] {
            let mut p = params(text);
            p.is_rtl = is_rtl;
            p.is_vertical = is_vertical;
            let out = shape_one(&mut shaper, p);
            let x: f32 = out.glyphs.iter().map(|glyph| glyph.x_advance).sum();
            let y: f32 = out.glyphs.iter().map(|glyph| glyph.y_advance).sum();
            let expected = if is_vertical {
                (0.0, width)
            } else {
                (width, 0.0)
            };
            assert_eq!((x, y), expected, "{text:?} rtl={is_rtl}");
            assert_eq!(out.total_advance(), width, "{text:?} rtl={is_rtl}");
        }
    }
}
#[test]
fn fallback_measure_matches_shape_over_mixed_scripts() {
    let texts = [
        "ab \u{6f22}\u{5b57}\u{3000}\u{304b}\u{3099} \u{ff76}\u{ff9e} \u{d55c}z",
        "e\u{301} \u{e01}\u{e34}\u{e48}\u{200b}\u{1112}\u{1161}\u{11ab} \u{915}\u{93f}",
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467} \u{1f1f5}\u{1f1f9} \u{2764}\u{fe0f}!",
        "\u{5e9}\u{5b8}\u{5dc} \u{639}\u{64e}\u{631}\u{a0}\u{6f22}\u{200f} 12",
    ];
    let spacing = [(0.0, 0.0), (0.5, 0.0), (0.0, 0.25), (-1.0, 0.25)];
    let axes = [(false, false), (true, false), (false, true)];
    let mut shaper = Shaper::with_cache_cap(0);
    for text in texts {
        for (letter_spacing, word_spacing) in spacing {
            for (is_rtl, is_vertical) in axes {
                let p = ShapeRunParams {
                    is_rtl,
                    is_vertical,
                    letter_spacing,
                    word_spacing,
                    ..params(text)
                };
                for trim_local in 0..=text.len() {
                    let (measured, shaped) = measure_and_shape(&mut shaper, p, trim_local);
                    assert_eq!(measured, shaped, "trim={trim_local} {p:?}");
                }
            }
        }
    }
}
#[test]
fn contains_whitespace_matches_char_is_whitespace() {
    let samples = [
        "",
        "abc",
        "hello world",
        "a\tb",
        "a\nb",
        "a\u{b}b",
        "a\u{c}b",
        "a\rb",
        "a\u{a0}b",
        "a\u{2000}b",
        "caf\u{e9}",
        "caf\u{e9} x",
        "\u{200b}",
    ];
    for text in samples {
        assert_eq!(
            contains_whitespace(text),
            text.chars().any(char::is_whitespace),
            "{text:?}"
        );
    }
}

#[test]
fn measure_run_advance_matches_real_font_shaping_and_caches() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    let mut p = params("caf\u{e9} ");
    p.font_id = 7;
    p.font_bytes = &font_bytes;
    p.font_size_px = 16.0;
    let mut scratch = ShapedBuffer::default();
    let first =
        shaper.measure_run_advance_with_features(p, &ShapeFeatures::default(), 5, &mut scratch);
    assert_eq!(shaper.cache.entries.len(), 1);
    assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (0, 1));
    let second =
        shaper.measure_run_advance_with_features(p, &ShapeFeatures::default(), 5, &mut scratch);
    assert_eq!(first, second);
    assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (1, 1));
    assert_eq!(shaper.cache.entries.len(), 1);
    let shaped = shape_one(&mut shaper, p);
    let total: f32 = shaped.runs.iter().map(|run| run.advance).sum();
    let trailing: f32 = shaped
        .glyphs
        .iter()
        .filter(|glyph| glyph.cluster >= 5)
        .map(|glyph| glyph.x_advance)
        .sum();
    assert!((first.0 - total).abs() < 1e-4, "{first:?} vs {total}");
    assert!((first.1 - trailing).abs() < 1e-4, "{first:?} vs {trailing}");
    let other_trim =
        shaper.measure_run_advance_with_features(p, &ShapeFeatures::default(), 2, &mut scratch);
    let expected_trailing: f32 = shaped
        .glyphs
        .iter()
        .filter(|glyph| glyph.cluster >= 2)
        .map(|glyph| glyph.x_advance)
        .sum();
    assert!((other_trim.0 - total).abs() < 1e-4);
    assert!((other_trim.1 - expected_trailing).abs() < 1e-4);
    let no_trailing = shaper.measure_run_advance_with_features(
        p,
        &ShapeFeatures::default(),
        p.text.len(),
        &mut scratch,
    );
    assert_eq!(no_trailing.1, 0.0);
    assert_eq!(shaper.cache.entries.len(), 1);
    shaper.release_scratch();
    assert_eq!(shaper.cache.entries.len(), 0);
}

#[test]
fn word_cache_hits_caps_and_invalidates() {
    let mut shaper = Shaper::with_cache_cap(2);
    shape_one(&mut shaper, params("hi"));
    assert_eq!((shaper.cache.entries.len(), shaper.cache_misses()), (1, 1));
    shape_one(&mut shaper, params("hi"));
    assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (1, 1));
    shape_one(&mut shaper, params("no"));
    shape_one(&mut shaper, params("up"));
    shape_one(&mut shaper, params("hi"));
    assert_eq!((shaper.cache.entries.len(), shaper.cache_misses()), (2, 4));
    let mut shifted = params("up");
    shifted.source_offset = 40;
    let out = shape_one(&mut shaper, shifted);
    assert_eq!(shaper.cache_hits(), 2);
    assert_eq!((out.glyphs[0].cluster, out.glyphs[1].cluster), (40, 41));
    let mut next_generation = params("up");
    next_generation.font_generation = 2;
    shape_one(&mut shaper, next_generation);
    assert_eq!((shaper.cache.entries.len(), shaper.cache_misses()), (2, 5));
}
#[test]
fn word_cache_keys_verify_font_and_direction_fields() {
    let mut shaper = Shaper::new();
    let base = params("hello");
    let variants = [
        ShapeRunParams { font_id: 2, ..base },
        ShapeRunParams {
            font_generation: 2,
            ..base
        },
        ShapeRunParams {
            is_rtl: true,
            ..base
        },
        ShapeRunParams {
            is_vertical: true,
            ..base
        },
    ];
    let base_key = shaper.cache_key_for(&base).expect("cacheable");
    for &variant in &variants {
        let variant_key = shaper.cache_key_for(&variant).expect("cacheable");
        assert_ne!(base_key, variant_key);
    }
    let mut out = ShapedBuffer::default();
    shaper.shape_run(base, &mut out);
    for &variant in &variants {
        shaper.shape_run(variant, &mut out);
    }
    assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (0, 5));
    assert_eq!(shaper.cache.entries.len(), 5);
    shaper.shape_run(base, &mut out);
    for &variant in &variants {
        shaper.shape_run(variant, &mut out);
    }
    assert_eq!((shaper.cache_hits(), shaper.cache_misses()), (5, 5));
    let key_of = |shaper: &mut Shaper, params: &ShapeRunParams<'_>| {
        shaper
            .cache_entry_params(params, &ShapeFeatures::default(), false)
            .expect("cacheable")
            .1
    };
    let base_variation = key_of(&mut shaper, &base);
    assert!(shaper
        .cache
        .lookup(base_key, &base, base_variation)
        .is_some());
    for variant in &variants {
        let variation = key_of(&mut shaper, variant);
        assert!(shaper.cache.lookup(base_key, variant, variation).is_none());
    }
}

#[test]
fn word_cache_skips_ineligible_text_and_releases() {
    let mut shaper = Shaper::with_cache_cap(4);
    shape_one(&mut shaper, params("two words"));
    let long = "a".repeat(65);
    shape_one(&mut shaper, params(&long));
    let mut spaced = params("hi");
    spaced.letter_spacing = 0.5;
    shape_one(&mut shaper, spaced);
    assert_eq!((shaper.cache.entries.len(), shaper.cache_misses()), (0, 0));
    shape_one(&mut shaper, params("hi"));
    assert_eq!(shaper.cache.entries.len(), 1);
    shaper.release_scratch();
    assert_eq!(shaper.cache.entries.len(), 0);
    shape_one(&mut shaper, params("hi"));
    assert_eq!((shaper.cache_misses(), shaper.cache_hits()), (2, 0));
    let mut zero = Shaper::with_cache_cap(0);
    shape_one(&mut zero, params("hi"));
    assert_eq!(zero.cache.entries.len(), 0);
}
fn real_font_bytes(name: &str) -> Vec<u8> {
    let candidates = [
        format!("packages/engine/public/fonts/{name}"),
        format!("../engine/public/fonts/{name}"),
    ];
    candidates
        .iter()
        .find_map(|path| std::fs::read(path).ok())
        .unwrap_or_else(|| panic!("test font {name} is missing"))
}
#[test]
fn real_font_shapes_when_available() {
    let font_bytes = real_font_bytes("Arimo.ttf");
    let mut shaper = Shaper::new();
    let mut p = params("abc");
    p.font_id = 7;
    p.font_bytes = &font_bytes;
    p.font_size_px = 16.0;
    let out = shape_one(&mut shaper, p);
    assert_eq!(out.glyphs.len(), 3);
    assert!(out.total_advance() > 0.0 && out.glyphs.iter().all(|g| g.x_advance > 0.0));
    assert_ne!(out.glyphs[0].glyph_id, u32::from('a'));
    shape_one(&mut shaper, p);
    assert!(shaper.cache_hits() > 0);
}
#[test]
fn real_font_word_cache_is_font_size_independent() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    let mut sized = Vec::new();
    for size in [12.0_f32, 16.0, 24.0] {
        let mut p = params("h\u{e9}llo");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = size;
        sized.push(shape_one(&mut shaper, p));
    }
    assert_eq!(
        (
            shaper.cache.entries.len(),
            shaper.cache_hits(),
            shaper.cache_misses()
        ),
        (1, 2, 1)
    );
    assert_eq!(shaper.plan_cache.len(), 1);
    let base = &sized[0];
    for (size, out) in [16.0_f32, 24.0].into_iter().zip(&sized[1..]) {
        let scale = size / 12.0;
        assert_eq!(out.glyphs.len(), base.glyphs.len());
        for (got, expected) in out.glyphs.iter().zip(&base.glyphs) {
            assert_eq!(got.glyph_id, expected.glyph_id);
            assert_eq!(got.cluster, expected.cluster);
            assert!((got.x_advance - expected.x_advance * scale).abs() < 1e-4);
            assert!((got.y_advance - expected.y_advance * scale).abs() < 1e-4);
        }
        assert!((out.total_advance() - base.total_advance() * scale).abs() < 1e-4);
    }
    shaper.release_scratch();
    assert!(shaper.plan_cache.is_empty());
}
#[test]
fn cached_shape_plan_matches_uncached_shaping() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let font = Font::new(font_bytes, 0).expect("font parses");
    let mut plain = Buffer::new();
    plain.push_str("hello");
    plain.set_direction(Direction::LeftToRight);
    plain.guess_segment_properties();
    shape(&ShaperFont::new(&font), &mut plain, ShapeOptions::new()).expect("uncached shape");
    let plan = ShapePlan::new(&font, plain.direction(), plain.script(), None, &[]);
    let mut planned = Buffer::new();
    planned.push_str("hello");
    planned.set_direction(Direction::LeftToRight);
    planned.guess_segment_properties();
    shape(
        &ShaperFont::new(&font),
        &mut planned,
        ShapeOptions::new().plan(Some(&plan)),
    )
    .expect("planned shape");
    assert_eq!(plain.glyph_infos().len(), planned.glyph_infos().len());
    let plain_pairs = plain
        .glyph_infos()
        .iter()
        .zip(plain.glyph_positions().iter());
    let planned_pairs = planned
        .glyph_infos()
        .iter()
        .zip(planned.glyph_positions().iter());
    for ((plain_info, plain_pos), (planned_info, planned_pos)) in plain_pairs.zip(planned_pairs) {
        assert_eq!(plain_info.glyph_id, planned_info.glyph_id);
        assert_eq!(plain_info.cluster, planned_info.cluster);
        assert_eq!(plain_pos.x_advance, planned_pos.x_advance);
        assert_eq!(plain_pos.y_advance, planned_pos.y_advance);
        assert_eq!(plain_pos.x_offset, planned_pos.x_offset);
        assert_eq!(plain_pos.y_offset, planned_pos.y_offset);
    }
}

#[test]
fn vertical_shaping_advances_are_positive() {
    let font_bytes = real_font_bytes("Arimo.ttf");
    let mut shaper = Shaper::new();
    let mut p = params("ab");
    p.font_id = 7;
    p.font_bytes = &font_bytes;
    p.font_size_px = 16.0;
    p.is_vertical = true;
    let out = shape_one(&mut shaper, p);
    assert!(out.runs[0].advance > 0.0, "advance={}", out.runs[0].advance);
    assert!(out.glyphs.iter().all(|glyph| glyph.y_advance > 0.0));
}

#[test]
fn vertical_runs_have_the_metrics_of_horizontal_runs() {
    let font_bytes = real_font_bytes("NotoSerif.ttf");
    let mut shaper = Shaper::new();
    let mut run = params("FAIL");
    run.font_id = 7;
    run.font_bytes = &font_bytes;
    run.font_size_px = 16.0;
    let across = shape_one(&mut shaper, run);
    run.is_vertical = true;
    let down = shape_one(&mut shaper, run);
    assert_eq!(across.runs[0].advance, down.runs[0].advance);
    for (a, d) in across.glyphs.iter().zip(&down.glyphs) {
        assert_eq!((a.x_offset, a.y_offset), (d.x_offset, d.y_offset));
    }
}

#[test]
fn kerning_and_ligatures_can_be_disabled() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    let mut kerning_changed = false;
    for text in ["AV", "To", "WA", "Ta"] {
        let mut kerned = params(text);
        kerned.font_id = 9;
        kerned.font_bytes = &font_bytes;
        kerned.font_size_px = 16.0;
        let mut unkerned = kerned;
        unkerned.options.kerning = false;
        let with_kern = shape_one(&mut shaper, kerned);
        let without_kern = shape_one(&mut shaper, unkerned);
        assert!(without_kern.total_advance() >= with_kern.total_advance());
        kerning_changed |= (without_kern.total_advance() - with_kern.total_advance()).abs() > 1e-4;
        assert_ne!(
            shaper.cache_key_for(&kerned),
            shaper.cache_key_for(&unkerned)
        );
    }
    assert!(kerning_changed, "expected at least one kerning pair");

    let mut ligated_params = params("fi");
    ligated_params.font_id = 9;
    ligated_params.font_bytes = &font_bytes;
    ligated_params.font_size_px = 16.0;
    let ligated = shape_one(&mut shaper, ligated_params);
    let mut unligated_params = ligated_params;
    unligated_params.options.ligatures = false;
    let unligated = shape_one(&mut shaper, unligated_params);
    assert_eq!(unligated.glyphs.len(), 2);
    assert!(
        ligated.glyphs.len() < unligated.glyphs.len(),
        "expected fi ligature: {} glyphs",
        ligated.glyphs.len()
    );
    let mut spaced_params = ligated_params;
    spaced_params.letter_spacing = 1.0;
    let spaced = shape_one(&mut shaper, spaced_params);
    assert_eq!(spaced.glyphs.len(), 2);
}

#[test]
fn letter_spacing_applies_once_per_grapheme_cluster() {
    let mut shaper = Shaper::with_cache_cap(0);
    let mut combining = params("q\u{0301}");
    combining.font_size_px = 10.0;
    combining.letter_spacing = 1.0;
    let out = shape_one(&mut shaper, combining);
    assert_eq!(out.runs[0].advance, 7.0);
    assert_eq!(out.glyphs[0].x_advance, 7.0);
    assert_eq!(out.glyphs[1].x_advance, 0.0);
    let (measured, shaped) = measure_and_shape(&mut shaper, combining, 0);
    assert_eq!(measured, shaped);

    for text in [
        "\u{6f22}\u{e0100}",
        "\u{1112}\u{1161}\u{11ab}",
        "\u{1f468}\u{200d}\u{1f469}\u{200d}\u{1f467}",
        "\u{1f1f5}\u{1f1f9}",
    ] {
        let mut wide = params(text);
        wide.letter_spacing = 1.0;
        let out = shape_one(&mut shaper, wide);
        assert_eq!(out.runs[0].advance, 11.0, "{text:?}");
    }

    let mut ignorable = params("a\u{200e}b");
    ignorable.font_size_px = 10.0;
    ignorable.letter_spacing = 1.0;
    let out = shape_one(&mut shaper, ignorable);
    assert_eq!(out.runs[0].advance, 14.0);
    let marker = out
        .glyphs
        .iter()
        .find(|glyph| glyph.cluster == 1)
        .expect("format control glyph");
    assert_eq!(marker.x_advance, 0.0);
    let (measured, shaped) = measure_and_shape(&mut shaper, ignorable, 0);
    assert_eq!(measured, shaped);
}

#[test]
fn word_spacing_applies_to_ascii_space_and_nbsp() {
    let mut shaper = Shaper::with_cache_cap(0);
    let mut nbsp = params("a\u{00a0}b");
    nbsp.font_size_px = 10.0;
    nbsp.word_spacing = 3.0;
    let out = shape_one(&mut shaper, nbsp);
    assert_eq!(out.runs[0].advance, 21.0);
    assert_eq!(out.glyphs[1].x_advance, 9.0);
    let (measured, shaped) = measure_and_shape(&mut shaper, nbsp, 0);
    assert_eq!(measured, shaped);
    let mut ascii = params("a b");
    ascii.font_size_px = 10.0;
    ascii.word_spacing = 3.0;
    let out = shape_one(&mut shaper, ascii);
    assert_eq!(out.runs[0].advance, 21.0);
}

#[test]
fn build_unit_glyph_negates_harfrust_y_offset_for_both_directions() {
    let info = GlyphInfo::default();
    let mut position = GlyphPosition::default();
    position.x_advance = 500;
    position.y_advance = -1000;
    position.x_offset = 100;
    position.y_offset = 250;
    for is_vertical in [false, true] {
        let mut p = params("a");
        p.is_vertical = is_vertical;
        let glyph = build_unit_glyph(&info, &position, 0.001, &p);
        assert!((glyph.x_offset - 0.1).abs() < 1e-5);
        assert!((glyph.y_offset + 0.25).abs() < 1e-5, "{is_vertical}");
        let expected = if is_vertical { [0.0, 0.5] } else { [0.5, -1.0] };
        assert!((glyph.x_advance - expected[0]).abs() < 1e-5);
        assert!((glyph.y_advance - expected[1]).abs() < 1e-5);
    }
}

#[test]
fn combining_acute_shapes_above_baseline_with_negative_y_offset() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    for is_vertical in [false, true] {
        let mut p = params("Q\u{0301}");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = 16.0;
        p.is_vertical = is_vertical;
        let out = shape_one(&mut shaper, p);
        let mark = out
            .glyphs
            .iter()
            .min_by(|a, b| a.y_offset.total_cmp(&b.y_offset))
            .expect("glyphs");
        assert!(
            mark.y_offset < 0.0,
            "vertical={is_vertical} y_offset={}",
            mark.y_offset
        );
    }
}

#[test]
fn variation_key_ignores_absent_opsz_axis() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let base = Font::new(font_bytes.clone(), 0).expect("font parses");
    let axes = base.axes();
    let has_wght = axes.get_by_tag(harfrust::Tag::new(b"wght")).is_some();
    let has_opsz = axes.get_by_tag(harfrust::Tag::new(b"opsz")).is_some();
    assert!(has_wght && !has_opsz, "expected wght-only variable font");
    let mut shaper = Shaper::new();
    let mut keys = Vec::new();
    for size in [12.0_f32, 16.0, 24.0] {
        let mut p = params("hello");
        p.font_id = 7;
        p.font_bytes = &font_bytes;
        p.font_size_px = size;
        keys.push(shaper.variation_key(&p));
    }
    assert_eq!(keys[0], keys[1]);
    assert_eq!(keys[1], keys[2]);
}

#[test]
fn release_scratch_clears_cached_fonts() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    let mut p = params("hello");
    p.font_id = 7;
    p.font_bytes = &font_bytes;
    p.font_size_px = 16.0;
    shape_one(&mut shaper, p);
    assert!(!shaper.font_cache.is_empty() && !shaper.base_font_cache.is_empty());
    shaper.release_scratch();
    assert!(shaper.font_cache.is_empty());
    assert!(shaper.base_font_cache.is_empty());
}

#[test]
fn shared_font_blob_is_not_copied_per_face() {
    let mut font_bytes = real_font_bytes("Arimo.ttf");
    font_bytes.resize(8 * 1024 * 1024, 0);
    let blob = Blob::from(font_bytes);
    let mut shaper = Shaper::new();
    let base_strong = blob.strong_count();
    for face in 0..16u32 {
        let mut p = params("abc");
        p.font_id = 100 + face;
        p.font_size_px = 16.0;
        p.font_bytes = blob.data();
        p.font_blob = Some(&blob);
        let out = shape_one(&mut shaper, p);
        assert_eq!(out.glyphs.len(), 3);
        assert!(out.total_advance() > 0.0);
    }
    assert_eq!(shaper.base_font_cache.len(), 16);
    assert!(shaper
        .base_font_cache
        .values()
        .all(|entry| entry.font.is_some()));
    assert!(blob.strong_count() >= base_strong + 16);
}

#[test]
fn resolved_weight_clamps_variable_axis_and_shaping() {
    let bytes = real_font_bytes("InterVariable.ttf");
    let mut registry = FontRegistry::new();
    registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Inter".into()),
                weight_min: Some(600.0),
                weight_max: Some(900.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("variable font registers");
    let resolved = registry
        .resolve_detailed(
            &["Inter"],
            GenericFamily::SansSerif,
            400.0,
            FontStyle::Normal,
            100.0,
            Some('a'),
        )
        .expect("font resolves");
    assert_eq!(resolved.weight, 600.0);
    let (blob, face_index) = registry.font_blob(resolved.id).expect("font blob");
    let mut clamped = params("Hamburgefonstiv");
    clamped.font_id = resolved.id.index() + 1;
    clamped.font_bytes = blob.data();
    clamped.face_index = face_index;
    clamped.font_size_px = 16.0;
    clamped.options.weight = resolved.weight;
    let mut shaper = Shaper::new();
    let clamped_out = shape_one(&mut shaper, clamped);
    let mut explicit = clamped;
    explicit.options.weight = 600.0;
    let explicit_out = shape_one(&mut shaper, explicit);
    let mut unclamped = clamped;
    unclamped.options.weight = 400.0;
    let unclamped_out = shape_one(&mut shaper, unclamped);
    assert_eq!(clamped_out, explicit_out);
    assert_ne!(clamped_out.total_advance(), unclamped_out.total_advance());
}

#[test]
fn variable_font_weight_changes_shaping_and_cache_key() {
    let font_bytes = real_font_bytes("InterVariable.ttf");
    let mut shaper = Shaper::new();
    let mut regular_params = params("Hamburgefonstiv");
    regular_params.font_id = 11;
    regular_params.font_bytes = &font_bytes;
    regular_params.font_size_px = 16.0;
    let regular = shape_one(&mut shaper, regular_params);
    let mut bold_params = regular_params;
    bold_params.options.weight = 800.0;
    let bold = shape_one(&mut shaper, bold_params);
    assert_ne!(regular.total_advance(), bold.total_advance());
    assert_ne!(
        shaper.cache_key_for(&regular_params),
        shaper.cache_key_for(&bold_params)
    );
}

#[test]
fn small_caps_and_extra_features_shape_and_cache_apart() {
    let font_bytes = real_font_bytes("NotoSans.ttf");
    let mut p = params("abc");
    p.font_id = 7;
    p.font_bytes = &font_bytes;
    p.font_size_px = 16.0;
    let smcp = ShapeFeatures {
        small_caps: true,
        ..ShapeFeatures::default()
    };
    let base_features = shape_features(&p, &ShapeFeatures::default());
    let small_caps_features = shape_features(&p, &smcp);
    assert!(base_features
        .iter()
        .all(|feature| feature.tag != harfrust::Tag::new(b"smcp")));
    assert!(small_caps_features
        .iter()
        .any(|feature| feature.tag == harfrust::Tag::new(b"smcp") && feature.value == 1));
    let mut shaper = Shaper::new();
    let base = shape_one(&mut shaper, p);
    let mut out = ShapedBuffer::default();
    shaper.shape_run_with_features(p, &smcp, &mut out);
    assert_ne!(base, out);
    assert_ne!(
        shaper.cache_key_for(&p),
        shaper.cache_key_for_features(&p, &smcp)
    );

    let mut liga_params = params("fi");
    liga_params.font_id = 7;
    liga_params.font_bytes = &font_bytes;
    liga_params.font_size_px = 16.0;
    let ligated = shape_one(&mut shaper, liga_params);
    let disable_liga = ShapeFeatures {
        extra_features: vec![(*b"liga", 0)].into_boxed_slice(),
        ..ShapeFeatures::default()
    };
    let mut unligated = ShapedBuffer::default();
    shaper.shape_run_with_features(liga_params, &disable_liga, &mut unligated);
    assert_eq!(unligated.glyphs.len(), 2);
    assert!(ligated.glyphs.len() < unligated.glyphs.len());
    assert!(shape_features(&liga_params, &disable_liga)
        .iter()
        .any(|feature| feature.tag == harfrust::Tag::new(b"liga") && feature.value == 0));
    assert_ne!(
        shaper.cache_key_for(&liga_params),
        shaper.cache_key_for_features(&liga_params, &disable_liga)
    );
}

#[test]
fn language_is_applied_to_buffer_and_plan_cache() {
    let font_bytes = real_font_bytes("Arimo.ttf");
    let mut p = params("i");
    p.font_id = 7;
    p.font_bytes = &font_bytes;
    p.font_size_px = 16.0;
    let turkish = ShapeFeatures {
        language: Some("tr".into()),
        ..ShapeFeatures::default()
    };
    let mut shaper = Shaper::new();
    let mut out = ShapedBuffer::default();
    shaper.shape_run_with_features(p, &turkish, &mut out);
    assert!(shaper
        .plan_cache
        .values()
        .any(|plan| { plan.language().map(|language| language.as_str()) == Some("tr") }));
    assert_ne!(features_key(&turkish), 0);
    assert_ne!(
        shaper.cache_key_for(&p),
        shaper.cache_key_for_features(&p, &turkish)
    );
}

#[test]
fn emoji_presentation_follows_vs16_and_emoji_sequences() {
    use super::emoji_presentation_for_text;
    for text in [
        "🔍\u{FE0F}",
        "1\u{FE0F}\u{20E3}",
        "1\u{20E3}",
        "\u{1F1FA}\u{1F1F8}",
        "👨\u{200D}👩\u{200D}👧",
        "👍\u{1F3FD}",
    ] {
        assert!(emoji_presentation_for_text(text), "{text:?}");
    }
    for text in [
        "🔍",
        "©",
        "☺",
        "❤",
        "👍",
        "🔍\u{FE0E}",
        "👍\u{1F3FD}\u{FE0E}",
        "क\u{200D}ष",
    ] {
        assert!(!emoji_presentation_for_text(text), "{text:?}");
    }
}

fn compare_shaped(got: &ShapedBuffer, want: &ShapedBuffer) {
    assert_eq!(got.glyphs.len(), want.glyphs.len());
    for (got, want) in got.glyphs.iter().zip(&want.glyphs) {
        assert_eq!(got.glyph_id, want.glyph_id);
        assert_eq!(got.cluster, want.cluster);
        assert_eq!(got.flags, want.flags);
        assert_eq!(got.x_advance.to_bits(), want.x_advance.to_bits());
        assert_eq!(got.y_advance.to_bits(), want.y_advance.to_bits());
        assert_eq!(got.x_offset.to_bits(), want.x_offset.to_bits());
        assert_eq!(got.y_offset.to_bits(), want.y_offset.to_bits());
    }
    assert_eq!(got.runs.len(), want.runs.len());
    for (got, want) in got.runs.iter().zip(&want.runs) {
        assert_eq!(got.advance.to_bits(), want.advance.to_bits());
        assert_eq!(got.glyph_len, want.glyph_len);
        assert_eq!(got.source_start, want.source_start);
    }
}

#[test]
fn cached_glyphs_match_fresh_shaping_bit_for_bit() {
    let cases = [
        ("NotoSans.ttf", "AV", false, 0.0, 0u32),
        ("NotoSans.ttf", "office", false, 0.0, 0),
        ("NotoSans.ttf", "e\u{0301}", false, 0.0, 0),
        ("NotoSans.ttf", "n\u{0303}", false, 0.0, 3),
        ("NotoSansArabic.ttf", "العربية", false, 0.0, 0),
        (
            "NotoSansCJKjp-Regular.shaping.otf",
            "漢字テスト",
            false,
            0.0,
            0,
        ),
        ("noto-color-emoji.shaping.otf", "😀", false, 0.0, 0),
        ("NotoSansCJKjp-Regular.shaping.otf", "漢字", true, 0.0, 0),
        ("NotoSans.ttf", "abc", false, 1.5, 0),
    ];
    for (index, (font, text, is_vertical, letter_spacing, source_offset)) in
        cases.into_iter().enumerate()
    {
        let bytes = real_font_bytes(font);
        let mut fresh = Shaper::with_cache_cap(0);
        let mut warm = Shaper::new();
        let make = |shaper: &mut Shaper| {
            let mut p = params(text);
            p.font_id = u32::try_from(index).unwrap_or(0) + 1;
            p.font_bytes = &bytes;
            p.font_size_px = 16.0;
            p.is_vertical = is_vertical;
            p.letter_spacing = letter_spacing;
            p.source_offset = source_offset;
            shape_one(shaper, p)
        };
        let want = make(&mut fresh);
        compare_shaped(&make(&mut warm), &want);
        compare_shaped(&make(&mut warm), &want);
        if letter_spacing == 0.0 {
            assert!(warm.cache_hits() > 0, "{font} {text}");
        }
    }
}

#[test]
fn latin_words_are_stored_compact_and_vertical_ones_at_full_size() {
    let latin = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    shaper.ascii_disabled = true;
    let mut p = params("AV");
    p.font_id = 7;
    p.font_bytes = &latin;
    p.font_size_px = 16.0;
    shape_one(&mut shaper, p);
    assert!(shaper.cache.full_glyphs.is_empty());
    assert!(!shaper.cache.glyph_buf.is_empty());
    let cjk = real_font_bytes("NotoSansCJKjp-Regular.shaping.otf");
    let mut p = params("漢字");
    p.font_id = 8;
    p.font_bytes = &cjk;
    p.font_size_px = 16.0;
    p.is_vertical = true;
    shape_one(&mut shaper, p);
    assert!(!shaper.cache.full_glyphs.is_empty());
}

#[test]
fn compact_and_full_size_glyphs_round_trip_bits() {
    let neg_zero = f32::from_bits(0x8000_0000);
    let mut cache = WordShapeCache::new(4);
    let p = params("ab");
    let compact = [
        ShapedGlyph {
            glyph_id: 36,
            cluster: 0,
            x_advance: 0.29296875,
            y_advance: 0.0,
            x_offset: 0.0,
            y_offset: neg_zero,
            flags: 1,
        },
        ShapedGlyph {
            glyph_id: 37,
            cluster: 1,
            x_advance: 0.5,
            y_advance: 0.0,
            x_offset: 0.0,
            y_offset: neg_zero,
            flags: 0,
        },
    ];
    cache.insert(1, &p, &compact, 0.8, (0, 0));
    let entry = cache.lookup(1, &p, (0, 0)).expect("compact entry");
    assert!(!entry.is_full());
    let mut out = ShapedBuffer::default();
    let advance = cache.append_cached(entry, &mut out, p);
    assert_eq!(out.glyphs.len(), 2);
    for (got, want) in out.glyphs.iter().zip(&compact) {
        assert_eq!(got.glyph_id, want.glyph_id);
        assert_eq!(got.cluster, want.cluster);
        assert_eq!(got.flags, want.flags);
        assert_eq!(got.x_advance.to_bits(), (want.x_advance * 10.0).to_bits());
        assert_eq!(got.y_advance.to_bits(), (want.y_advance * 10.0).to_bits());
        assert_eq!(got.x_offset.to_bits(), (want.x_offset * 10.0).to_bits());
        assert_eq!(got.y_offset.to_bits(), (want.y_offset * 10.0).to_bits());
    }
    let expected = out.glyphs[0].x_advance + out.glyphs[1].x_advance;
    assert_eq!(advance.to_bits(), expected.to_bits());
    let trailing = cache.trailing_advance(entry, 1, false);
    assert_eq!(trailing.to_bits(), compact[1].x_advance.to_bits());

    let wide = [
        ShapedGlyph {
            glyph_id: 70_000,
            cluster: 0,
            x_advance: 600.0,
            y_advance: 0.0,
            x_offset: 0.0,
            y_offset: neg_zero,
            flags: 0,
        },
        ShapedGlyph {
            glyph_id: 5,
            cluster: 256,
            x_advance: 300.0,
            ..ShapedGlyph::default()
        },
    ];
    let p = params("wide");
    cache.insert(2, &p, &wide, 900.0, (0, 0));
    let entry = cache.lookup(2, &p, (0, 0)).expect("full entry");
    assert!(entry.is_full());
    let mut out = ShapedBuffer::default();
    cache.append_cached(entry, &mut out, p);
    assert_eq!(out.glyphs.len(), 2);
    for (got, want) in out.glyphs.iter().zip(&wide) {
        assert_eq!(got.glyph_id, want.glyph_id);
        assert_eq!(got.cluster, want.cluster);
        assert_eq!(got.x_advance.to_bits(), (want.x_advance * 10.0).to_bits());
        assert_eq!(got.y_advance.to_bits(), (want.y_advance * 10.0).to_bits());
        assert_eq!(got.x_offset.to_bits(), (want.x_offset * 10.0).to_bits());
        assert_eq!(got.y_offset.to_bits(), (want.y_offset * 10.0).to_bits());
    }
}

#[test]
fn word_cache_glyph_pool_stays_bounded() {
    let neg_zero = f32::from_bits(0x8000_0000);
    let mut cache = WordShapeCache::new(1);
    let glyphs: Vec<ShapedGlyph> = (0..16)
        .map(|cluster| ShapedGlyph {
            glyph_id: 36,
            cluster,
            x_advance: 0.5,
            y_advance: 0.0,
            x_offset: 0.0,
            y_offset: neg_zero,
            flags: 0,
        })
        .collect();
    let p = params("ab");
    for key in 0..100u64 {
        cache.insert(key, &p, &glyphs, 4.0, (0, 0));
    }
    assert!(cache.entries.len() <= 1);
    assert!(cache.glyph_buf.len() <= 1024);
    assert!(cache.full_glyphs.is_empty());
    assert!(cache.word_buf.len() <= 1024);
    assert!(cache.lookup(99, &p, (0, 0)).is_some());
}

#[test]
fn word_cache_compaction_keeps_live_entries_and_frees_dead_bytes() {
    let neg_zero = f32::from_bits(0x8000_0000);
    let mut cache = WordShapeCache::new(2);
    let glyphs: Vec<ShapedGlyph> = (0..16)
        .map(|cluster| ShapedGlyph {
            glyph_id: 36,
            cluster,
            x_advance: 0.5,
            y_advance: 0.0,
            x_offset: 0.0,
            y_offset: neg_zero,
            flags: 0,
        })
        .collect();
    let p = params("ab");
    for key in 0..64u64 {
        cache.insert(key, &p, &glyphs, 4.0, (0, 0));
    }
    let live: Vec<u64> = (0..64u64)
        .filter(|&key| cache.lookup(key, &p, (0, 0)).is_some())
        .collect();
    assert_eq!(live.len(), 2);
    assert_eq!(cache.glyph_buf.len(), 1024);
    cache.insert(64, &p, &glyphs, 4.0, (0, 0));
    assert_eq!(cache.entries.len(), 2);
    assert!(cache.glyph_buf.len() < 1024);
    let kept = live
        .into_iter()
        .find(|&key| cache.lookup(key, &p, (0, 0)).is_some())
        .expect("live entry kept");
    let entry = cache.lookup(kept, &p, (0, 0)).expect("kept entry");
    let mut out = ShapedBuffer::default();
    let advance = cache.append_cached(entry, &mut out, p);
    assert_eq!(out.glyphs.len(), 16);
    assert_eq!(advance, 16.0 * 0.5 * p.font_size_px);
    assert!(cache.lookup(64, &p, (0, 0)).is_some());
}

#[test]
fn word_cache_compaction_keeps_full_glyphs() {
    let mut cache = WordShapeCache::new(2);
    let glyphs: Vec<ShapedGlyph> = (0..16)
        .map(|cluster| ShapedGlyph {
            glyph_id: 70_000,
            cluster,
            x_advance: 0.5,
            ..ShapedGlyph::default()
        })
        .collect();
    let p = params("ab");
    for key in 0..64u64 {
        cache.insert(key, &p, &glyphs, 4.0, (0, 0));
    }
    let live: Vec<u64> = (0..64u64)
        .filter(|&key| cache.lookup(key, &p, (0, 0)).is_some())
        .collect();
    assert_eq!(live.len(), 2);
    assert_eq!(cache.full_glyphs.len(), 1024);
    cache.insert(64, &p, &glyphs, 4.0, (0, 0));
    assert_eq!(cache.entries.len(), 2);
    assert!(cache.full_glyphs.len() < 1024);
    let kept = live
        .into_iter()
        .find(|&key| cache.lookup(key, &p, (0, 0)).is_some())
        .expect("live entry kept");
    let entry = cache.lookup(kept, &p, (0, 0)).expect("kept entry");
    assert!(entry.is_full());
    let mut out = ShapedBuffer::default();
    let advance = cache.append_cached(entry, &mut out, p);
    assert_eq!(out.glyphs.len(), 16);
    assert_eq!(out.glyphs[0].glyph_id, 70_000);
    assert_eq!(advance, 16.0 * 0.5 * p.font_size_px);
}

#[test]
fn word_cache_compacts_at_most_once_per_quarter_of_fit() {
    let mut cache = WordShapeCache::new(64);
    let glyphs = [ShapedGlyph {
        glyph_id: 36,
        cluster: 0,
        x_advance: 0.5,
        y_offset: f32::from_bits(0x8000_0000),
        ..ShapedGlyph::default()
    }];
    let inserted = 400u64;
    for key in 0..inserted {
        let word = format!("w{key:029}");
        assert_eq!(word.len(), 30);
        let p = params(&word);
        cache.insert(key, &p, &glyphs, 0.5, (0, 0));
    }
    assert!(cache.compactions > 0);
    let fit = 1024 / 30;
    assert!(
        cache.compactions <= (inserted as usize) / (fit / 4),
        "{} compactions over {inserted} inserts with {fit} entries that fit",
        cache.compactions
    );
}

fn assert_buffer_bit_equal(got: &ShapedBuffer, expected: &ShapedBuffer, context: &str) {
    assert_eq!(got.glyphs.len(), expected.glyphs.len(), "{context}");
    assert_eq!(got.runs.len(), expected.runs.len(), "{context}");
    for (g, e) in got.glyphs.iter().zip(&expected.glyphs) {
        assert_eq!(g.glyph_id, e.glyph_id, "{context}");
        assert_eq!(g.cluster, e.cluster, "{context}");
        assert_eq!(g.flags, e.flags, "{context}");
        assert_eq!(g.x_advance.to_bits(), e.x_advance.to_bits(), "{context}");
        assert_eq!(g.y_advance.to_bits(), e.y_advance.to_bits(), "{context}");
        assert_eq!(g.x_offset.to_bits(), e.x_offset.to_bits(), "{context}");
        assert_eq!(g.y_offset.to_bits(), e.y_offset.to_bits(), "{context}");
    }
    for (r, e) in got.runs.iter().zip(&expected.runs) {
        assert_eq!(r.glyph_start, e.glyph_start, "{context}");
        assert_eq!(r.glyph_len, e.glyph_len, "{context}");
        assert_eq!(r.source_start, e.source_start, "{context}");
        assert_eq!(r.source_end, e.source_end, "{context}");
        assert_eq!(r.advance.to_bits(), e.advance.to_bits(), "{context}");
        assert_eq!(
            (r.font_id, r.is_rtl, r.is_vertical),
            (e.font_id, e.is_rtl, e.is_vertical),
            "{context}"
        );
    }
}

#[test]
fn ascii_fast_path_matches_harfrust_across_bundled_fonts() {
    let fonts = [
        "Arimo.ttf",
        "NotoSans.ttf",
        "NotoSerif.ttf",
        "Gelasio.ttf",
        "InterVariable.ttf",
    ];
    let texts = [
        "AV",
        "To",
        "Wa",
        "hello",
        "fi",
        "fl",
        "office",
        "The quick brown fox",
        "0.5/2",
        "a b",
    ];
    for name in fonts {
        let bytes = real_font_bytes(name);
        for (size, letter, word) in [(16.0_f32, 0.0_f32, 0.0_f32), (23.5, 0.5, 1.25)] {
            for text in texts {
                let mut p = params(text);
                p.font_id = 7;
                p.font_bytes = &bytes;
                p.font_size_px = size;
                p.letter_spacing = letter;
                p.word_spacing = word;
                let mut reference = Shaper::new();
                reference.ascii_disabled = true;
                let expected = shape_one(&mut reference, p);
                let mut fast = Shaper::new();
                let got = shape_one(&mut fast, p);
                assert_buffer_bit_equal(
                    &got,
                    &expected,
                    &format!("{name} {text:?} size={size} spacing=({letter},{word})"),
                );
            }
        }
    }
}

#[test]
fn ascii_fast_path_kerning_ligatures_and_laziness() {
    let bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    let mut p = params("A");
    p.font_id = 7;
    p.font_bytes = &bytes;
    p.font_size_px = 16.0;
    let single = shape_one(&mut shaper, p);
    assert_eq!(single.glyphs.len(), 1);
    assert_eq!(shaper.ascii_hits, 1);
    let table = shaper
        .ascii_tables
        .iter()
        .find_map(|slot| slot.table.as_ref())
        .expect("ASCII table");
    assert!(table.kern_allocated());
    assert_eq!(table.pair(b'f', b'i'), crate::ascii_shape::PAIR_SLOW);
    let av = table.pair(b'A', b'V');
    assert_ne!(av, crate::ascii_shape::PAIR_NEW);
    assert_ne!(av, crate::ascii_shape::PAIR_SLOW);
    assert_ne!(av, 0);
    let mut pair = p;
    pair.text = "AV";
    let kerned = shape_one(&mut shaper, pair);
    assert_eq!(shaper.ascii_hits, 2);
    assert!(shaper
        .ascii_tables
        .iter()
        .any(|slot| slot.table.as_ref().is_some_and(|t| t.kern_allocated())));
    let mut reference = Shaper::new();
    reference.ascii_disabled = true;
    let expected = shape_one(&mut reference, pair);
    assert_buffer_bit_equal(&kerned, &expected, "AV");
    let mut unkerned = pair;
    unkerned.options.kerning = false;
    let without = shape_one(&mut reference, unkerned);
    assert!(kerned.total_advance() < without.total_advance());

    for (text, limit) in [("fi", 2), ("fl", 2), ("office", 6)] {
        let mut lig = p;
        lig.text = text;
        let hits = shaper.ascii_hits;
        let got = shape_one(&mut shaper, lig);
        assert_eq!(shaper.ascii_hits, hits, "{text} must fall back");
        assert!(got.glyphs.len() < limit, "{text} should ligate");
        let want = shape_one(&mut reference, lig);
        assert_buffer_bit_equal(&got, &want, text);
    }

    for (rtl, vertical) in [(true, false), (false, true)] {
        let mut axes = pair;
        axes.is_rtl = rtl;
        axes.is_vertical = vertical;
        let hits = shaper.ascii_hits;
        let got = shape_one(&mut shaper, axes);
        assert_eq!(shaper.ascii_hits, hits);
        let want = shape_one(&mut reference, axes);
        assert_buffer_bit_equal(&got, &want, "axes");
    }
}

#[test]
fn ascii_parity_for_noto_faces() {
    use crate::ascii_shape::AsciiTable;
    let fonts = [
        "NotoSans.ttf",
        "NotoSans-Italic.ttf",
        "NotoSerif.ttf",
        "NotoSansMono.ttf",
    ];
    let fast_text = "of for from function reference default AV To Wa";
    let ligature_text = "fi fl office";
    let texts = [
        fast_text,
        ligature_text,
        "AV To Wa",
        "hello world",
        "0.5/2",
        "The quick brown fox jumps over the lazy dog",
    ];
    for name in fonts {
        let bytes = real_font_bytes(name);
        let font = Font::new(bytes.clone(), 0).expect("font parses");
        assert!(
            AsciiTable::build(&font, &bytes, 0).is_some(),
            "{name} has an ASCII table"
        );
        let mut fast = Shaper::new();
        let mut reference = Shaper::new();
        reference.ascii_disabled = true;
        for text in texts {
            let mut p = params(text);
            p.font_id = 7;
            p.font_bytes = &bytes;
            p.font_size_px = 16.0;
            let before = fast.ascii_hits;
            let got = shape_one(&mut fast, p);
            let expected = shape_one(&mut reference, p);
            assert_buffer_bit_equal(&got, &expected, &format!("{name} {text:?}"));
            if text == fast_text {
                assert!(fast.ascii_hits > before, "{name} uses the fast path");
            }
            if text == ligature_text {
                if expected.glyphs.len() < text.len() {
                    assert_eq!(fast.ascii_hits, before, "{name} falls back on ligatures");
                } else {
                    assert!(fast.ascii_hits > before, "{name} fast paths plain text");
                }
            }
        }
    }
}

#[test]
fn ascii_measure_matches_reference_bit_for_bit() {
    let bytes = real_font_bytes("NotoSans.ttf");
    let cases = [
        ("hello", 0.0, 0.0, 0, 5, false),
        ("hello world", 0.0, 0.0, 0, 5, false),
        ("hello world", 0.0, 0.0, 7, 11, true),
        ("a b", 0.5, 1.25, 3, 2, false),
        ("abc", 1.5, 0.0, 0, 3, true),
        ("The quick brown fox", 1.5, 2.0, 40, 10, false),
        ("AV", 0.0, 0.0, 0, 0, false),
    ];
    for (text, letter, word, offset, trim, single) in cases {
        let mut p = params(text);
        p.font_id = 7;
        p.font_bytes = &bytes;
        p.font_size_px = 23.5;
        p.source_offset = offset;
        p.letter_spacing = letter;
        p.word_spacing = word;
        let mut fast = Shaper::new();
        let mut reference = Shaper::new();
        reference.ascii_disabled = true;
        let mut scratch = ShapedBuffer::default();
        let got = fast.measure_plain(p, &ShapeFeatures::default(), trim, single, &mut scratch);
        let want =
            reference.measure_plain(p, &ShapeFeatures::default(), trim, single, &mut scratch);
        assert_eq!(got.0.to_bits(), want.0.to_bits(), "{text} total");
        assert_eq!(got.1.to_bits(), want.1.to_bits(), "{text} trailing");
    }
}

#[test]
fn ascii_hot_lookup_matches_reference_across_text_and_styles() {
    let bytes = real_font_bytes("NotoSans.ttf");
    let cases = [
        ("plain ASCII", 0.0, 0.0, false),
        ("caf\u{e9}", 0.0, 0.0, false),
        ("a\tb", 0.0, 0.0, false),
        ("spaced", 0.5, 1.25, false),
        ("soft\u{00AD}hyphen", 0.0, 0.0, false),
        ("\u{05E9}\u{05DC}\u{05D5}\u{05DD}", 0.0, 0.0, false),
        ("rtl", 0.0, 0.0, true),
    ];
    let mut fast = Shaper::new();
    let mut reference = Shaper::new();
    reference.ascii_disabled = true;
    for (text, letter, word, rtl) in cases {
        let mut p = params(text);
        p.font_id = 7;
        p.font_bytes = &bytes;
        p.font_size_px = 16.0;
        p.letter_spacing = letter;
        p.word_spacing = word;
        p.is_rtl = rtl;
        let got = shape_one(&mut fast, p);
        let want = shape_one(&mut reference, p);
        assert_buffer_bit_equal(&got, &want, text);
    }
    // Two styles in one word, then back to the first: each style looks its face up once.
    let mut a = params("word");
    a.font_id = 7;
    a.font_bytes = &bytes;
    a.font_size_px = 16.0;
    let mut b = a;
    b.font_size_px = 23.5;
    b.options.weight = 700.0;
    for style in [a, b, a, b] {
        let got = shape_one(&mut fast, style);
        let want = shape_one(&mut reference, style);
        assert_buffer_bit_equal(&got, &want, "word");
    }
}

#[test]
fn ascii_repeats_skip_the_font_lookup() {
    let bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    let mut p = params("hello");
    p.font_id = 7;
    p.font_bytes = &bytes;
    p.font_size_px = 16.0;
    let _ = shape_one(&mut shaper, p);
    let (slow, hits) = (shaper.ascii_slow_lookups, shaper.ascii_hits);
    for _ in 0..10 {
        let _ = shape_one(&mut shaper, p);
    }
    assert_eq!(shaper.ascii_slow_lookups, slow, "repeats reuse the table");
    assert_eq!(shaper.ascii_hits, hits + 10);
    let mut other = p;
    other.font_size_px = 23.5;
    let _ = shape_one(&mut shaper, other);
    assert_eq!(
        shaper.ascii_slow_lookups,
        slow + 1,
        "a new style looks up once"
    );
    let _ = shape_one(&mut shaper, other);
    assert_eq!(shaper.ascii_slow_lookups, slow + 1);
}

#[test]
fn ascii_table_is_lazy_for_non_ascii_runs() {
    let bytes = real_font_bytes("NotoSans.ttf");
    let mut shaper = Shaper::new();
    let mut p = params("caf\u{e9}");
    p.font_id = 7;
    p.font_bytes = &bytes;
    p.font_size_px = 16.0;
    let out = shape_one(&mut shaper, p);
    assert_eq!(out.glyphs.len(), 4);
    assert!(shaper.ascii_tables.is_empty());
    p.text = "AV";
    let _ = shape_one(&mut shaper, p);
    assert!(!shaper.ascii_tables.is_empty());
    shaper.release_scratch();
    assert!(shaper.ascii_tables.is_empty());
}

#[test]
fn caps_feature_keys_keep_synthetic_and_small_caps_apart() {
    let small = ShapeFeatures {
        caps: CapsMode::AllSmallCaps,
        ..ShapeFeatures::default()
    };
    let synthetic = ShapeFeatures {
        caps: CapsMode::Normal,
        synthetic_caps: true,
        ..ShapeFeatures::default()
    };
    assert_ne!(features_key(&small), features_key(&synthetic));
}

#[test]
fn over_long_language_tag_is_ignored_by_the_features_key() {
    let long = ShapeFeatures {
        language: Some("x".repeat(100_000).into()),
        ..ShapeFeatures::default()
    };
    assert_eq!(features_key(&long), features_key(&ShapeFeatures::default()));
}

#[test]
fn space_pair_gate_reads_the_face_flag_and_counts_lookups() {
    let noto = real_font_bytes("NotoSans.ttf");
    let arimo = real_font_bytes("Arimo.ttf");
    let features = ShapeFeatures::default();
    let mut shaper = Shaper::new();
    let mut p = params("A V");
    p.font_id = 7;
    p.font_bytes = &noto;
    p.font_size_px = 16.0;
    assert!(!shaper.kerns_across_space(p, &features));
    assert!(shaper
        .space_pair_advance(p, &features, b'A', b' ')
        .is_none());
    assert_eq!(shaper.space_pair_lookups, 0);
    let mut a = p;
    a.font_id = 8;
    a.font_bytes = &arimo;
    assert!(shaper.kerns_across_space(a, &features));
    let delta = shaper
        .space_pair_advance(a, &features, b'A', b' ')
        .expect("Arimo kerns A against a space");
    assert_ne!(delta, 0.0);
    assert_eq!(shaper.space_pair_lookups, 1);
    let mut no_kern = a;
    no_kern.options.kerning = false;
    assert!(!shaper.kerns_across_space(no_kern, &features));
    assert!(shaper
        .space_pair_advance(no_kern, &features, b'A', b' ')
        .is_none());
    assert_eq!(shaper.space_pair_lookups, 1);
}

#[test]
fn ascii_spacing_saturating_cluster_matches_reference() {
    let bytes = real_font_bytes("NotoSans.ttf");
    let cases = [
        ("a b c", 1.5, 2.0, u32::MAX - 2),
        ("a b c", 1.5, 2.0, u32::MAX - 1),
        ("hello world", 0.5, 1.25, u32::MAX),
    ];
    for (text, letter, word, offset) in cases {
        let mut p = params(text);
        p.font_id = 7;
        p.font_bytes = &bytes;
        p.font_size_px = 16.0;
        p.letter_spacing = letter;
        p.word_spacing = word;
        p.source_offset = offset;
        let mut fast = Shaper::new();
        let mut reference = Shaper::new();
        reference.ascii_disabled = true;
        let got = shape_one(&mut fast, p);
        let want = shape_one(&mut reference, p);
        assert_buffer_bit_equal(&got, &want, text);
    }
}
