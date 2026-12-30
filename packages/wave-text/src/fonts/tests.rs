use super::decode::{decode_font_blob, validate_woff1_bounds, validate_woff2_bounds, MAX_FONT_BYTES};
use super::glyph_geometry::{metrics_from_skrifa, sanitize_size};
use super::match_score::{
    font_style_match_score, stretch_match_score_range, style_match_score, weight_match_score,
};
use super::{
    Blob, FontError, FontFaceDescriptors, FontFamilyRef, FontId, FontRegistry,
    FontStyle::{Italic, Normal, Oblique},
    GenericFamily, UnicodeRange,
};
use skrifa::instance::{LocationRef, Size};
use skrifa::metrics::Metrics;
use skrifa::{FontRef, MetadataProvider};

#[test]
fn unicode_range_and_fallback_metrics_checks() {
    let range = UnicodeRange {
        start: 0x30,
        end: 0x39,
    };
    assert!(range.contains('0') && range.contains('9'));
    assert!(!range.contains('/') && !range.contains(':'));
    let reversed = UnicodeRange {
        start: 0x50,
        end: 0x10,
    };
    assert!(!reversed.contains('A'));
    for size in [0.0_f32, 16.0, 32.0] {
        let metrics = FontRegistry::fallback_metrics(size);
        assert!(metrics.ascent.is_finite() && metrics.descent.is_finite());
        assert!(metrics.units_per_em > 0 && metrics.x_height <= metrics.cap_height);
        assert!((metrics.ascent + metrics.descent + metrics.line_gap - size).abs() < 1e-4);
    }
    let fallback = FontRegistry::fallback_metrics;
    assert_eq!(fallback(16.0), fallback(16.0));
    assert!(fallback(-4.0) == fallback(0.0) && fallback(f32::NAN) == fallback(0.0));
}

#[test]
fn css_weight_and_style_matching_prefers_spec_tiers() {
    let weight = weight_match_score;
    assert_eq!(weight(400.0, 400.0), 0.0);
    assert!(weight(400.0, 500.0) < weight(400.0, 300.0));
    assert!(weight(400.0, 500.0) < weight(400.0, 399.0));
    assert!(weight(300.0, 200.0) < weight(300.0, 400.0));
    assert!(weight(700.0, 800.0) < weight(700.0, 600.0));

    let style = style_match_score;
    assert_eq!(style(Normal, Normal), 0.0);
    assert!(style(Normal, Oblique(10.0)) < style(Normal, Italic));
    assert!(style(Normal, Italic) < style(Normal, Oblique(-10.0)));
    assert_eq!(style(Italic, Italic), 0.0);
    assert!(style(Italic, Oblique(20.0)) < style(Italic, Oblique(10.0)));
    assert!(style(Italic, Oblique(10.0)) < style(Italic, Normal));
    assert!(style(Oblique(30.0), Oblique(40.0)) < style(Oblique(30.0), Oblique(25.0)));
    assert!(style(Oblique(10.0), Oblique(5.0)) < style(Oblique(10.0), Oblique(15.0)));
    assert!(style(Oblique(-10.0), Oblique(-5.0)) < style(Oblique(-10.0), Italic));
    assert!(style(Oblique(-20.0), Oblique(-25.0)) < style(Oblique(-20.0), Oblique(-15.0)));
}

#[test]
fn invalid_font_bytes_return_errors_without_panicking() {
    let mut registry = FontRegistry::new();
    let cases: [&[u8]; 7] = [
        b"",
        b"not a font",
        b"wOFF",
        b"wOF2",
        b"\x00\x01\x00\x00",
        b"ttcf",
        b"ttcf\x00\x01\x00\x00\xff\xff\xff\xff",
    ];
    for bytes in cases {
        let result = registry.register_font_bytes(bytes.to_vec(), None, Vec::new());
        assert!(matches!(
            result,
            Err(FontError::InvalidFont(_)
                | FontError::DecompressFailed
                | FontError::MalformedCollection)
        ));
    }
    assert!(registry.is_empty() && registry.generation() == 0);
    assert_eq!(registry.len(), 0);
    let missing = FontId::from_index(99).expect("id builds");
    assert!(registry.font_data(missing).is_none() && registry.font_blob(missing).is_none());
    assert!(registry.metrics(missing, 16.0).is_none());
    assert!(registry
        .resolve(&["Arial"], GenericFamily::SansSerif, 400.0, Normal, None)
        .is_none());
    let before = registry.generation();
    registry.set_generic_family(GenericFamily::Serif, "Noto Serif");
    assert_eq!(registry.generation(), before.wrapping_add(1));
}

/// A face that covers no bold weight, even if its font has a weight axis.
fn regular_face(family: &str) -> FontFaceDescriptors {
    FontFaceDescriptors {
        family: Some(family.into()),
        weight_min: Some(400.0),
        weight_max: Some(400.0),
        ..FontFaceDescriptors::default()
    }
}

/// Cargo runs tests in the package and Bazel in the workspace root.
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

fn font_table_offset(bytes: &[u8], tag: &[u8; 4]) -> usize {
    let count = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
    for index in 0..count {
        let record = 12 + index * 16;
        if &bytes[record..record + 4] == tag {
            return u32::from_be_bytes([
                bytes[record + 8],
                bytes[record + 9],
                bytes[record + 10],
                bytes[record + 11],
            ]) as usize;
        }
    }
    panic!("missing font table {tag:?}");
}

#[test]
fn em_box_uses_typo_ascender_and_descender() {
    let mut bytes = real_font_bytes("Arimo.ttf");
    let os2 = font_table_offset(&bytes, b"OS/2");
    let cases = [(693i16, -216i16), (800, -200)];
    for (ascender, descender) in cases {
        bytes[os2 + 68..os2 + 70].copy_from_slice(&ascender.to_be_bytes());
        bytes[os2 + 70..os2 + 72].copy_from_slice(&descender.to_be_bytes());
        let mut registry = FontRegistry::new();
        let ids = registry
            .register_font_bytes(bytes.clone(), Some("Test"), Vec::new())
            .expect("font registers");
        let id = ids[0];
        if ascender == 693 {
            assert_eq!(registry.em_box(id, 16.0), (13.0, 4.0));
            assert_eq!(registry.em_box(id, 8.0), (7.0, 2.0));
        } else {
            assert_eq!(registry.em_box(id, 20.0), (16.0, 4.0));
            assert_eq!(registry.em_box(id, 10.0), (8.0, 2.0));
        }
    }
}

#[test]
fn registered_metrics_match_direct_skrifa_scaling() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let ids = registry
        .register_font_bytes(bytes, Some("Test"), Vec::new())
        .expect("font registers");
    let id = ids[0];
    let (data, face_index) = registry.font_data(id).expect("registered font data");
    let font_ref = FontRef::from_index(data, face_index).expect("font parses");
    let sizes = [
        0.0_f32,
        1.0,
        10.0,
        12.0,
        13.5,
        16.0,
        24.0,
        48.0,
        -4.0,
        f32::NAN,
        f32::INFINITY,
    ];
    for size in sizes {
        let got = registry.metrics(id, size).expect("metrics exist");
        let expected_size = sanitize_size(size);
        let metrics = Metrics::new(&font_ref, Size::new(expected_size), LocationRef::default());
        let expected = metrics_from_skrifa(&metrics, expected_size);
        assert_eq!(got.units_per_em, expected.units_per_em, "size={size}");
        let pairs = [
            ("ascent", got.ascent, expected.ascent),
            ("descent", got.descent, expected.descent),
            ("line_gap", got.line_gap, expected.line_gap),
            ("x_height", got.x_height, expected.x_height),
            ("cap_height", got.cap_height, expected.cap_height),
        ];
        for (name, got, expected) in pairs {
            assert!(
                (got - expected).abs() <= 1e-4,
                "{name} size={size}: got={got} expected={expected}"
            );
        }
    }
}

#[test]
fn normal_beats_negative_oblique_for_italic_and_positive_oblique() {
    let style = style_match_score;
    assert!(style(Italic, Normal) < style(Italic, Oblique(-10.0)));
    assert!(style(Oblique(5.0), Normal) < style(Oblique(5.0), Oblique(-10.0)));
}

#[test]
fn explicit_font_face_defaults_omitted_descriptors() {
    let italic_bytes = real_font_bytes("Arimo-Italic.ttf");
    let mut registry = FontRegistry::new();
    registry
        .register_font_bytes(italic_bytes.clone(), Some("Explicit"), Vec::new())
        .expect("explicit italic-named face registers");
    let face = &registry.fonts[0];
    assert_eq!(face.style, Normal);
    assert_eq!((face.stretch_min, face.stretch_max), (100.0, 100.0));
    assert_eq!((face.weight_min, face.weight_max), (400.0, 700.0));

    let variable_bytes = real_font_bytes("InterVariable.ttf");
    registry
        .register_font_bytes(variable_bytes, Some("Variable"), Vec::new())
        .expect("variable face registers");
    let variable = &registry.fonts[1];
    assert_eq!(variable.style, Normal);
    assert_eq!((variable.stretch_min, variable.stretch_max), (100.0, 100.0));
    assert_eq!((variable.weight_min, variable.weight_max), (100.0, 900.0));

    let mut system = FontRegistry::new();
    system
        .register_font_bytes(italic_bytes, None, Vec::new())
        .expect("system face registers");
    let system_face = &system.fonts[0];
    assert_eq!(system_face.style, Italic);
    assert_eq!(
        (system_face.stretch_min, system_face.stretch_max),
        (100.0, 100.0)
    );
    assert_eq!(
        (system_face.weight_min, system_face.weight_max),
        (400.0, 700.0)
    );
}

#[test]
fn best_in_family_last_registered_wins_on_equal_scores() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let first = registry
        .register_font_bytes(bytes.clone(), Some("Tie"), Vec::new())
        .expect("first registers")[0];
    let second = registry
        .register_font_bytes(bytes, Some("Tie"), Vec::new())
        .expect("second registers")[0];
    assert_eq!(
        registry.best_in_family("Tie", 400.0, Normal, 100.0, Some('a')),
        Some(second)
    );
    assert_ne!(first, second);
}

#[test]
fn best_in_family_result_cache_tracks_chars_and_generation() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let face = registry
        .register_font_bytes(bytes.clone(), Some("Cache"), Vec::new())
        .expect("first registers")[0];
    let hit = |registry: &FontRegistry, family: &str, ch: char| {
        registry.best_in_family(family, 400.0, Normal, 100.0, Some(ch))
    };
    for _ in 0..3 {
        let family = String::from("Cache");
        assert_eq!(hit(&registry, &family, 'a'), Some(face));
        assert_eq!(hit(&registry, &family, '\u{e9}'), Some(face));
        assert_eq!(hit(&registry, &family, '\u{10fffd}'), None);
    }
    let added = registry
        .register_font_bytes(bytes, Some("Cache"), Vec::new())
        .expect("second registers")[0];
    assert_eq!(hit(&registry, "Cache", 'a'), Some(added));
    registry.register_family_alias("CacheAlias", "Cache");
    assert_eq!(hit(&registry, "CacheAlias", 'a'), Some(added));
    let long = "Cache Family With A Very Long Name Beyond Inline";
    let long_face = registry
        .register_font_bytes(real_font_bytes("Arimo.ttf"), Some(long), Vec::new())
        .expect("long family registers")[0];
    assert_eq!(hit(&registry, long, 'a'), Some(long_face));
}

#[test]
fn family_names_match_ascii_case_insensitively() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let face = registry
        .register_font_bytes(bytes, Some("Éclair"), Vec::new())
        .expect("font registers")[0];
    assert_eq!(
        registry.best_in_family("Éclair", 400.0, Normal, 100.0, Some('a')),
        Some(face)
    );
    assert_eq!(
        registry.best_in_family("ÉCLAIR", 400.0, Normal, 100.0, Some('a')),
        Some(face)
    );
    assert_eq!(
        registry.best_in_family("éclair", 400.0, Normal, 100.0, Some('a')),
        None
    );
}

#[test]
fn descriptor_weight_and_style_overrides_win_over_font_attributes() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let regular = registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Face".into()),
                weight_min: Some(400.0),
                weight_max: Some(400.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("regular registers")[0];
    let bold = registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Face".into()),
                weight_min: Some(700.0),
                weight_max: Some(700.0),
                style: Some(Italic),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("bold registers")[0];
    assert_eq!(
        registry.resolve(&["Face"], GenericFamily::SansSerif, 400.0, Normal, None),
        Some(regular)
    );
    assert_eq!(
        registry.resolve(&["Face"], GenericFamily::SansSerif, 700.0, Italic, None),
        Some(bold)
    );
}

#[test]
fn best_in_family_ranks_descriptors_before_unicode_coverage() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let face_a = registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Subset".into()),
                weight_min: Some(400.0),
                weight_max: Some(400.0),
                unicode_ranges: vec![UnicodeRange {
                    start: 0x61,
                    end: 0x61,
                }],
                ..FontFaceDescriptors::default()
            },
        )
        .expect("face a registers")[0];
    let face_b = registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Subset".into()),
                weight_min: Some(700.0),
                weight_max: Some(700.0),
                unicode_ranges: vec![UnicodeRange {
                    start: 0x62,
                    end: 0x62,
                }],
                ..FontFaceDescriptors::default()
            },
        )
        .expect("face b registers")[0];
    assert_eq!(
        registry.best_in_family("Subset", 400.0, Normal, 100.0, Some('a')),
        Some(face_a)
    );
    assert_eq!(
        registry.best_in_family("Subset", 400.0, Normal, 100.0, Some('b')),
        None
    );
    assert_eq!(
        registry.best_in_family("Subset", 700.0, Normal, 100.0, Some('b')),
        Some(face_b)
    );
    let face_b_regular = registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Subset".into()),
                weight_min: Some(400.0),
                weight_max: Some(400.0),
                unicode_ranges: vec![UnicodeRange {
                    start: 0x62,
                    end: 0x62,
                }],
                ..FontFaceDescriptors::default()
            },
        )
        .expect("face b regular registers")[0];
    assert_eq!(
        registry.best_in_family("Subset", 400.0, Normal, 100.0, Some('b')),
        Some(face_b_regular)
    );
}

#[test]
fn font_stretch_matches_requested_width() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let condensed = registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Stretch".into()),
                stretch: Some(75.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("condensed registers")[0];
    let normal = registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Stretch".into()),
                stretch: Some(100.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("normal registers")[0];
    let resolve = |stretch| {
        registry
            .resolve_detailed(
                &["Stretch"],
                GenericFamily::SansSerif,
                400.0,
                Normal,
                stretch,
                None,
            )
            .map(|resolved| resolved.id)
    };
    assert_eq!(resolve(75.0), Some(condensed));
    assert_eq!(resolve(100.0), Some(normal));
    assert_eq!(resolve(125.0), Some(normal));
}

#[test]
fn fallback_skips_non_covering_font_zero_and_returns_none_when_uncovered() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut single = FontRegistry::new();
    let only = single
        .register_font_bytes(bytes.clone(), Some("Only"), Vec::new())
        .expect("font registers")[0];
    assert_eq!(
        single.resolve(&[], GenericFamily::SansSerif, 400.0, Normal, Some('a')),
        Some(only)
    );
    assert_eq!(
        single.resolve(
            &[],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('\u{4f60}')
        ),
        None
    );
    let cjk_bytes = real_font_bytes("NotoSansCJKjp-Regular.woff2");
    let mut registry = FontRegistry::new();
    registry
        .register_font_bytes(bytes, Some("Latin"), Vec::new())
        .expect("latin registers");
    let cjk = registry
        .register_font_bytes(cjk_bytes, Some("CJK"), Vec::new())
        .expect("cjk registers")[0];
    assert_eq!(
        registry.resolve(
            &[],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('\u{4f60}')
        ),
        Some(cjk)
    );
}

fn encode_base128(mut value: u32) -> Vec<u8> {
    let mut bytes = vec![(value & 0x7f) as u8];
    value >>= 7;
    while value > 0 {
        bytes.push(((value & 0x7f) as u8) | 0x80);
        value >>= 7;
    }
    bytes.reverse();
    bytes
}

fn woff2_header(num_tables: u16, total_sfnt: u32, total_compressed: u32) -> Vec<u8> {
    let mut bytes = vec![0u8; 48];
    bytes[0..4].copy_from_slice(b"wOF2");
    bytes[12..14].copy_from_slice(&num_tables.to_be_bytes());
    bytes[16..20].copy_from_slice(&total_sfnt.to_be_bytes());
    bytes[20..24].copy_from_slice(&total_compressed.to_be_bytes());
    bytes
}

#[test]
fn woff2_precheck_rejects_oversized_header_and_table_sums() {
    let mut header_bomb = woff2_header(1, MAX_FONT_BYTES as u32 + 1, 0);
    header_bomb.push(0x01);
    header_bomb.extend(encode_base128(1024));
    assert_eq!(
        validate_woff2_bounds(&header_bomb),
        Err(FontError::DecompressFailed)
    );
    let mut registry = FontRegistry::new();
    assert!(matches!(
        registry.register_font_bytes(header_bomb, None, Vec::new()),
        Err(FontError::DecompressFailed)
    ));
    assert!(registry.is_empty());

    let mut table_bomb = woff2_header(1, 1024, 0);
    table_bomb.push(0x01);
    table_bomb.extend(encode_base128(MAX_FONT_BYTES as u32 + 1));
    assert_eq!(
        validate_woff2_bounds(&table_bomb),
        Err(FontError::DecompressFailed)
    );

    let mut transform_bomb = woff2_header(1, 1024, 0);
    transform_bomb.push(0x0a);
    transform_bomb.extend(encode_base128(16));
    transform_bomb.extend(encode_base128(MAX_FONT_BYTES as u32 + 1));
    assert_eq!(
        validate_woff2_bounds(&transform_bomb),
        Err(FontError::DecompressFailed)
    );
}

#[test]
fn woff_prechecks_reject_bad_directories_and_collections() {
    let mut bad = woff2_header(1, 1024, 0);
    bad[4..8].copy_from_slice(b"ttcf");
    bad.push(0x01);
    bad.extend(encode_base128(16));
    assert_eq!(
        validate_woff2_bounds(&bad),
        Err(FontError::DecompressFailed)
    );

    let woff1 = |comp: u32, orig: u32| {
        let mut bytes = vec![0u8; 44];
        bytes[0..4].copy_from_slice(b"wOFF");
        bytes[12..14].copy_from_slice(&1u16.to_be_bytes());
        bytes[16..20].copy_from_slice(&64u32.to_be_bytes());
        bytes.extend_from_slice(b"cmap");
        bytes.extend_from_slice(&64u32.to_be_bytes());
        bytes.extend_from_slice(&comp.to_be_bytes());
        bytes.extend_from_slice(&orig.to_be_bytes());
        bytes.extend_from_slice(&[0; 4]);
        bytes.resize(72, 0);
        bytes
    };
    assert_eq!(
        validate_woff1_bounds(&woff1(16, 8), MAX_FONT_BYTES),
        Err(FontError::DecompressFailed)
    );
    assert_eq!(validate_woff1_bounds(&woff1(8, 8), MAX_FONT_BYTES), Ok(()));
}

#[test]
fn real_woff2_font_still_registers() {
    let bytes = real_font_bytes("inter-latin-variable.woff2");
    let mut registry = FontRegistry::new();
    let ids = registry
        .register_font_bytes(bytes, Some("Inter"), Vec::new())
        .expect("real woff2 registers");
    assert_eq!(ids.len(), 1);
}

fn build_two_face_ttc(sfnt: &[u8]) -> Vec<u8> {
    let num_tables = usize::from(u16::from_be_bytes([sfnt[4], sfnt[5]]));
    let records_start = 12usize;
    let records_len = num_tables * 16;
    let dir_len = 12 + records_len;
    let header_len = 12 + 4 * 2;
    let mut table_offsets = Vec::with_capacity(num_tables);
    let mut data = Vec::new();
    for index in 0..num_tables {
        let off = records_start + index * 16;
        let offset =
            u32::from_be_bytes([sfnt[off + 8], sfnt[off + 9], sfnt[off + 10], sfnt[off + 11]])
                as usize;
        let length = u32::from_be_bytes([
            sfnt[off + 12],
            sfnt[off + 13],
            sfnt[off + 14],
            sfnt[off + 15],
        ]) as usize;
        let table = &sfnt[offset..offset + length];
        while data.len() % 4 != 0 {
            data.push(0);
        }
        table_offsets.push((header_len + 2 * dir_len + data.len()) as u32);
        data.extend_from_slice(table);
    }
    let mut out = Vec::with_capacity(header_len + 2 * dir_len + data.len());
    out.extend_from_slice(b"ttcf");
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&2u32.to_be_bytes());
    out.extend_from_slice(&(header_len as u32).to_be_bytes());
    out.extend_from_slice(&((header_len + dir_len) as u32).to_be_bytes());
    for _ in 0..2 {
        out.extend_from_slice(&sfnt[0..12]);
        for (index, &table_offset) in table_offsets.iter().enumerate() {
            let off = records_start + index * 16;
            out.extend_from_slice(&sfnt[off..off + 8]);
            out.extend_from_slice(&table_offset.to_be_bytes());
            out.extend_from_slice(&sfnt[off + 12..off + 16]);
        }
    }
    out.extend_from_slice(&data);
    out
}

#[test]
fn ttc_faces_share_blob_and_unicode_ranges() {
    let bytes = real_font_bytes("Arimo.ttf");
    let ttc = build_two_face_ttc(&bytes);
    let mut registry = FontRegistry::new();
    let ids = registry
        .register_font_with_descriptors(
            ttc.clone(),
            FontFaceDescriptors {
                family: Some("TTC".into()),
                unicode_ranges: vec![UnicodeRange {
                    start: 0x41,
                    end: 0x5a,
                }],
                ..FontFaceDescriptors::default()
            },
        )
        .expect("ttc registers");
    assert_eq!(ids.len(), 2);
    assert_eq!(registry.fonts[0].blob, registry.fonts[1].blob);
    assert!(std::sync::Arc::ptr_eq(
        &registry.fonts[0].unicode_ranges,
        &registry.fonts[1].unicode_ranges
    ));
    assert!(registry.covers(0, Some('A')));
    assert!(!registry.covers(0, Some('a')));
}

#[test]
fn cloned_registries_share_font_bytes_and_register_apart() {
    let mut registry = FontRegistry::new();
    let base = registry
        .register_font_with_descriptors(
            real_font_bytes("Arimo.ttf"),
            FontFaceDescriptors {
                family: Some("Base".into()),
                unicode_ranges: vec![UnicodeRange {
                    start: 0x41,
                    end: 0x5a,
                }],
                ..FontFaceDescriptors::default()
            },
        )
        .expect("base registers")[0];
    registry.set_generic_family(GenericFamily::Serif, "Base");
    registry.register_family_alias("Alias", "Base");
    registry.set_script_fallbacks("Latn", &["Base"]);
    let generation = registry.generation();

    let mut first = registry.clone();
    let mut second = registry.clone();
    for clone in [&first, &second] {
        assert_eq!(clone.font_blob(base), registry.font_blob(base));
        assert_eq!(clone.generation(), generation);
        assert_eq!(clone.families_summary(), registry.families_summary());
        assert_eq!(clone.metrics(base, 16.0), registry.metrics(base, 16.0));
    }

    let mono = decode_font_blob(real_font_bytes("NotoSansMono.ttf")).expect("sfnt decodes");
    let inter = decode_font_blob(real_font_bytes("InterVariable.ttf")).expect("sfnt decodes");
    let mono_id = first
        .register_font_blob(mono.clone(), regular_face("Mono"))
        .expect("mono registers")[0];
    let inter_id = second
        .register_font_blob(inter.clone(), regular_face("Inter"))
        .expect("inter registers")[0];
    assert_eq!(mono_id, inter_id, "both take the next free id");
    assert_eq!(first.font_blob(mono_id), Some((&mono, 0)));
    assert_eq!(second.font_blob(inter_id), Some((&inter, 0)));
    assert_eq!((registry.len(), registry.generation()), (1, generation));

    assert!(first.replace_font_blob(base, mono, 0));
    assert!(second.replace_font_blob(base, inter, 0));
    let resolve = |registry: &FontRegistry| {
        registry.resolve(&["Alias"], GenericFamily::Serif, 400.0, Normal, Some('A'))
    };
    assert_eq!(resolve(&registry), Some(base));
    assert_eq!(resolve(&second), Some(base));
    assert_ne!(first.font_blob(base), registry.font_blob(base));
    assert_eq!(second.font_blob(base), second.font_blob(inter_id));
}

#[test]
fn synthetic_bold_threshold_matches_600_boundary() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Under".into()),
                weight_min: Some(400.0),
                weight_max: Some(599.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("under registers");
    registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("At".into()),
                weight_min: Some(400.0),
                weight_max: Some(600.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("at registers");
    let under = registry
        .resolve_detailed(
            &["Under"],
            GenericFamily::SansSerif,
            600.0,
            Normal,
            100.0,
            None,
        )
        .expect("under resolves");
    assert!(under.synthetic_bold);
    let at = registry
        .resolve_detailed(
            &["At"],
            GenericFamily::SansSerif,
            600.0,
            Normal,
            100.0,
            None,
        )
        .expect("at resolves");
    assert!(!at.synthetic_bold);
    let below = registry
        .resolve_detailed(
            &["At"],
            GenericFamily::SansSerif,
            599.0,
            Normal,
            100.0,
            None,
        )
        .expect("below resolves");
    assert!(!below.synthetic_bold);
}

#[test]
fn resolved_weight_clamps_to_face_weight_range() {
    let bytes = real_font_bytes("InterVariable.ttf");
    let mut registry = FontRegistry::new();
    registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Inter".into()),
                weight_min: Some(600.0),
                weight_max: Some(900.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("variable font registers");
    let low = registry
        .resolve_detailed(
            &[],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            100.0,
            Some('a'),
        )
        .expect("single face resolves");
    assert_eq!(low.weight, 600.0);
    let high = registry
        .resolve_detailed(
            &[],
            GenericFamily::SansSerif,
            950.0,
            Normal,
            100.0,
            Some('a'),
        )
        .expect("single face resolves");
    assert_eq!(high.weight, 900.0);
    let mid = registry
        .resolve_detailed(
            &[],
            GenericFamily::SansSerif,
            750.0,
            Normal,
            100.0,
            Some('a'),
        )
        .expect("single face resolves");
    assert_eq!(mid.weight, 750.0);

    registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Fallback".into()),
                weight_min: Some(100.0),
                weight_max: Some(900.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("fallback registers");
    let selected = registry
        .resolve_detailed(
            &["Inter"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            100.0,
            Some('a'),
        )
        .expect("named face resolves");
    assert_eq!(selected.weight, 600.0);
}

#[test]
fn oblique_requests_rank_italic_and_normal_faces() {
    let style = style_match_score;
    assert!(style(Oblique(14.0), Italic) < style(Oblique(14.0), Oblique(10.0)));
    assert!(style(Oblique(5.0), Normal) < style(Oblique(5.0), Oblique(10.0)));
    assert!(style(Oblique(20.0), Italic) < style(Oblique(20.0), Oblique(10.0)));
    assert!(style(Oblique(-20.0), Oblique(10.0)) < style(Oblique(-20.0), Italic));
    assert!(style(Oblique(14.0), Oblique(14.0)) < style(Oblique(14.0), Italic));
}

#[test]
fn resolve_ordered_detailed_respects_interleaved_css_order() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let first = registry
        .register_font_bytes(bytes.clone(), Some("First"), Vec::new())
        .expect("first registers")[0];
    let generic = registry
        .register_font_bytes(bytes, Some("Generic"), Vec::new())
        .expect("generic registers")[0];
    registry.set_generic_family(GenericFamily::Serif, "Generic");
    let list = [
        FontFamilyRef::Named("Missing"),
        FontFamilyRef::Generic(GenericFamily::Serif),
        FontFamilyRef::Named("First"),
    ];
    let resolved = registry
        .resolve_ordered_detailed(&list, 400.0, Normal, 100.0, Some('a'))
        .expect("ordered resolves");
    assert_eq!(resolved.id, generic);
    let list = [
        FontFamilyRef::Named("First"),
        FontFamilyRef::Generic(GenericFamily::Serif),
    ];
    let resolved = registry
        .resolve_ordered_detailed(&list, 400.0, Normal, 100.0, Some('a'))
        .expect("ordered resolves");
    assert_eq!(resolved.id, first);
}

#[test]
fn single_font_fast_path_checks_ascii_mask_and_synthesis() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let id = registry
        .register_font_with_descriptors(bytes, regular_face("Only"))
        .expect("font registers")[0];
    let resolved = registry
        .resolve_detailed(
            &[],
            GenericFamily::SansSerif,
            700.0,
            Italic,
            100.0,
            Some('A'),
        )
        .expect("single font resolves");
    assert_eq!(resolved.id, id);
    assert!(resolved.synthetic_bold && resolved.synthetic_oblique);
    assert!(registry
        .resolve_detailed(
            &[],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            100.0,
            Some('\u{4f60}')
        )
        .is_none());
}

#[test]
fn resolve_detailed_reports_synthetic_bold_and_oblique() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    registry
        .register_font_with_descriptors(bytes.clone(), regular_face("Only"))
        .expect("font registers");
    let plain = registry
        .resolve_detailed(
            &["Only"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            100.0,
            Some('a'),
        )
        .expect("plain resolves");
    assert!(!plain.synthetic_bold && !plain.synthetic_oblique);
    let synthesized = registry
        .resolve_detailed(
            &["Only"],
            GenericFamily::SansSerif,
            700.0,
            Italic,
            100.0,
            Some('a'),
        )
        .expect("synthesized resolves");
    assert!(synthesized.synthetic_bold && synthesized.synthetic_oblique);
    registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("BoldItalic".into()),
                weight_min: Some(700.0),
                weight_max: Some(700.0),
                style: Some(Italic),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("bold italic registers");
    let native = registry
        .resolve_detailed(
            &["BoldItalic"],
            GenericFamily::SansSerif,
            700.0,
            Italic,
            100.0,
            Some('a'),
        )
        .expect("native resolves");
    assert!(!native.synthetic_bold && !native.synthetic_oblique);
}

fn encode_fixed(value: f32) -> [u8; 4] {
    ((value * 65536.0).round() as i32).to_be_bytes()
}

fn build_variable_font(axes: &[(&[u8; 4], f32, f32, f32)]) -> Vec<u8> {
    let fvar_len = 16 + axes.len() * 20;
    let table_offset = 28usize;
    let mut out = Vec::with_capacity(table_offset + fvar_len);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    out.extend_from_slice(b"fvar");
    out.extend_from_slice(&0u32.to_be_bytes());
    out.extend_from_slice(&(table_offset as u32).to_be_bytes());
    out.extend_from_slice(&(fvar_len as u32).to_be_bytes());
    out.extend_from_slice(&1u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&16u16.to_be_bytes());
    out.extend_from_slice(&2u16.to_be_bytes());
    out.extend_from_slice(&(axes.len() as u16).to_be_bytes());
    out.extend_from_slice(&20u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    for (tag, min, default, max) in axes {
        out.extend_from_slice(*tag);
        out.extend_from_slice(&encode_fixed(*min));
        out.extend_from_slice(&encode_fixed(*default));
        out.extend_from_slice(&encode_fixed(*max));
        out.extend_from_slice(&0u16.to_be_bytes());
        out.extend_from_slice(&0u16.to_be_bytes());
    }
    out
}

fn build_static_font() -> Vec<u8> {
    let mut out = Vec::with_capacity(12);
    out.extend_from_slice(&0x0001_0000u32.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&[0u8; 6]);
    out
}

#[test]
fn explicit_font_face_reads_variable_slant_and_width_axes() {
    let bytes = build_variable_font(&[(b"slnt", -10.0, 0.0, 0.0), (b"wdth", 75.0, 100.0, 125.0)]);
    let mut registry = FontRegistry::new();
    let ids = registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Variable".into()),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("variable face registers");
    let face = &registry.fonts[0];
    assert_eq!(face.style, Oblique(10.0));
    assert_eq!(face.slant_range, Some((0.0, 10.0)));
    assert_eq!((face.stretch_min, face.stretch_max), (75.0, 125.0));
    assert_eq!((face.weight_min, face.weight_max), (400.0, 400.0));
    assert_eq!(font_style_match_score(Normal, face), 0.0);
    assert_eq!(font_style_match_score(Oblique(5.0), face), 0.0);
    assert_eq!(font_style_match_score(Oblique(10.0), face), 0.0);
    assert!(font_style_match_score(Oblique(20.0), face) > 0.0);
    assert!(font_style_match_score(Italic, face) < style_match_score(Italic, Normal));
    let resolve = |style, stretch| {
        registry
            .resolve_detailed(
                &["Variable"],
                GenericFamily::SansSerif,
                400.0,
                style,
                stretch,
                None,
            )
            .expect("variable face resolves")
    };
    assert_eq!(resolve(Normal, 100.0).id, ids[0]);
    assert!(!resolve(Normal, 100.0).synthetic_oblique);
    assert!(!resolve(Oblique(5.0), 80.0).synthetic_oblique);
    assert!(!resolve(Oblique(10.0), 125.0).synthetic_oblique);
    assert!(resolve(Oblique(20.0), 100.0).synthetic_oblique);
    assert!(!resolve(Italic, 100.0).synthetic_oblique);
}

#[test]
fn variable_width_and_slant_ranges_drive_matching() {
    assert_eq!(stretch_match_score_range(100.0, 75.0, 125.0), 0.0);
    assert_eq!(stretch_match_score_range(75.0, 75.0, 125.0), 0.0);
    assert_eq!(stretch_match_score_range(125.0, 75.0, 125.0), 0.0);
    assert!(stretch_match_score_range(60.0, 75.0, 125.0) > 0.0);
    assert!(stretch_match_score_range(140.0, 75.0, 125.0) > 0.0);

    let variable =
        build_variable_font(&[(b"slnt", -10.0, 0.0, 0.0), (b"wdth", 75.0, 100.0, 125.0)]);
    let mut registry = FontRegistry::new();
    let variable_id = registry
        .register_font_with_descriptors(
            variable,
            FontFaceDescriptors {
                family: Some("Match".into()),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("variable face registers")[0];
    let static_id = registry
        .register_font_with_descriptors(
            build_static_font(),
            FontFaceDescriptors {
                family: Some("Match".into()),
                style: Some(Oblique(20.0)),
                stretch: Some(100.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("static face registers")[0];
    let select = |style, stretch| {
        registry
            .resolve_detailed(
                &["Match"],
                GenericFamily::SansSerif,
                400.0,
                style,
                stretch,
                None,
            )
            .expect("face resolves")
            .id
    };
    assert_eq!(select(Normal, 80.0), variable_id);
    assert_eq!(select(Oblique(5.0), 80.0), variable_id);
    assert_eq!(select(Oblique(5.0), 125.0), variable_id);
    assert_eq!(select(Oblique(20.0), 100.0), static_id);
}

#[test]
fn explicit_descriptors_and_system_fonts_ignore_variation_axes() {
    let variable =
        build_variable_font(&[(b"slnt", -10.0, 0.0, 0.0), (b"wdth", 75.0, 100.0, 125.0)]);
    let mut overridden = FontRegistry::new();
    overridden
        .register_font_with_descriptors(
            variable.clone(),
            FontFaceDescriptors {
                family: Some("Override".into()),
                style: Some(Italic),
                stretch: Some(75.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("overridden face registers");
    let face = &overridden.fonts[0];
    assert_eq!(face.style, Italic);
    assert_eq!(face.slant_range, None);
    assert_eq!((face.stretch_min, face.stretch_max), (75.0, 75.0));

    let mut system = FontRegistry::new();
    system
        .register_font_inner(
            variable.clone(),
            FontFaceDescriptors {
                family: Some("System".into()),
                ..FontFaceDescriptors::default()
            },
            false,
        )
        .expect("system face registers");
    let system_face = &system.fonts[0];
    assert_eq!(system_face.style, Normal);
    assert_eq!(system_face.slant_range, None);
    assert_eq!(
        (system_face.stretch_min, system_face.stretch_max),
        (100.0, 100.0)
    );

    let mut static_face = FontRegistry::new();
    static_face
        .register_font_with_descriptors(
            build_static_font(),
            FontFaceDescriptors {
                family: Some("Static".into()),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("static face registers");
    let face = &static_face.fonts[0];
    assert_eq!(face.style, Normal);
    assert_eq!(face.slant_range, None);
    assert_eq!((face.stretch_min, face.stretch_max), (100.0, 100.0));
    assert_eq!((face.weight_min, face.weight_max), (400.0, 400.0));

    let degenerate = build_variable_font(&[
        (b"slnt", -10.0, -10.0, -10.0),
        (b"wdth", 100.0, 100.0, 100.0),
    ]);
    let mut degenerate_registry = FontRegistry::new();
    degenerate_registry
        .register_font_with_descriptors(
            degenerate,
            FontFaceDescriptors {
                family: Some("Degenerate".into()),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("degenerate face registers");
    let face = &degenerate_registry.fonts[0];
    assert_eq!(face.style, Normal);
    assert_eq!(face.slant_range, None);
    assert_eq!((face.stretch_min, face.stretch_max), (100.0, 100.0));
}

#[test]
fn normalized_coords_map_weight_and_optical_size() {
    let bytes = build_variable_font(&[(b"wght", 100.0, 400.0, 900.0), (b"opsz", 8.0, 14.0, 32.0)]);
    let mut registry = FontRegistry::new();
    let id = registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Coords".into()),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("variable face registers")[0];
    assert_eq!(registry.normalized_coords(id, 400.0, None), vec![0, 0]);
    let heavy = registry.normalized_coords(id, 900.0, Some(32.0));
    assert_eq!(heavy.len(), 2);
    assert!(heavy[0] > 16_000 && heavy[1] > 16_000);
    let light = registry.normalized_coords(id, 100.0, Some(8.0));
    assert!(light[0] < -16_000 && light[1] < -16_000);
    let unknown = FontId::from_index(99).expect("id builds");
    assert!(registry.normalized_coords(unknown, 400.0, None).is_empty());
    let static_id = registry
        .register_font_with_descriptors(
            build_static_font(),
            FontFaceDescriptors {
                family: Some("Static".into()),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("static face registers")[0];
    assert!(registry
        .normalized_coords(static_id, 400.0, Some(16.0))
        .is_empty());
}

#[test]
fn a_blank_glyph_has_an_extent_without_ink() {
    for file in ["Arimo.ttf", "InterVariable.ttf"] {
        let bytes = real_font_bytes(file);
        let mut registry = FontRegistry::new();
        let id = registry
            .register_font_bytes(bytes.clone(), Some("Extent"), Vec::new())
            .expect("font registers")[0];
        let font = FontRef::from_index(&bytes, 0).expect("font parses");
        let glyph = |ch: char| font.charmap().map(ch).expect("a glyph").to_u32();
        let extent = |glyph: u32| registry.glyph_extent(id, glyph, 16.0, &[]);
        assert_eq!(extent(glyph(' ')), Some([0.0; 4]), "{file}");
        let ink = registry.glyph_ink_bounds(id, glyph('A'), 16.0, &[]);
        assert_eq!(extent(glyph('A')), ink, "{file}");
        assert_eq!(extent(u32::MAX), None, "{file}");
    }
}

#[test]
fn a_trusted_face_without_outlines_bounds_each_glyph_by_its_font_box() {
    let mut registry = FontRegistry::new();
    let mut register = |file: &str| {
        let bytes = real_font_bytes(file);
        let ids = registry.register_font_bytes(bytes, Some(file), Vec::new());
        ids.expect("font registers")[0]
    };
    let (full, bare) = (register("NotoSans.ttf"), register("NotoSans.shaping.otf"));
    assert_eq!(registry.glyph_extent(bare, 1, 16.0, &[]), None);
    registry.trust_font_box(bare);
    let bytes = real_font_bytes("NotoSans.ttf");
    let font = FontRef::from_index(&bytes, 0).expect("font parses");
    for (_, glyph) in font.charmap().mappings() {
        let glyph = glyph.to_u32();
        let [left, bottom, right, top] = registry
            .glyph_extent(full, glyph, 16.0, &[])
            .expect("an outline");
        let bounds = registry
            .glyph_extent(bare, glyph, 16.0, &[])
            .expect("a box");
        // The two are scaled with different rounding.
        let near = 0.05;
        assert!(
            bounds[0] - near <= left && bounds[1] - near <= bottom,
            "{glyph}"
        );
        assert!(
            bounds[2] + near >= right && bounds[3] + near >= top,
            "{glyph}"
        );
    }
    let heavy = registry.normalized_coords(bare, 900.0, None);
    assert_eq!(registry.glyph_extent(bare, 1, 16.0, &heavy), None);
    assert_eq!(registry.glyph_extent(bare, u32::MAX, 16.0, &[]), None);
}

#[test]
fn glyph_metrics_report_ink_bounds_and_advances() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let id = registry
        .register_font_bytes(bytes.clone(), Some("Metrics"), Vec::new())
        .expect("font registers")[0];
    let font = FontRef::from_index(&bytes, 0).expect("font parses");
    let glyph_id = font.charmap().map('A').expect("glyph A").to_u32();
    let advance = registry
        .glyph_advance(id, glyph_id, 16.0, &[])
        .expect("advance");
    assert!(advance > 0.0);
    let advance_32 = registry
        .glyph_advance(id, glyph_id, 32.0, &[])
        .expect("advance");
    assert!((advance_32 - advance * 2.0).abs() < 1e-3);
    let bounds = registry
        .glyph_ink_bounds(id, glyph_id, 16.0, &[])
        .expect("bounds");
    assert!(bounds[0] < bounds[2] && bounds[1] < bounds[3]);
    assert!(bounds[2] - bounds[0] > 0.0 && bounds[3] - bounds[1] > 0.0);
    let bounds_32 = registry
        .glyph_ink_bounds(id, glyph_id, 32.0, &[])
        .expect("bounds");
    assert!((bounds_32[2] - bounds[2] * 2.0).abs() < 1e-3);
    assert!(registry.glyph_advance(id, u32::MAX, 16.0, &[]).is_none());
    assert!(registry.glyph_ink_bounds(id, u32::MAX, 16.0, &[]).is_none());
    let unknown = FontId::from_index(99).expect("id builds");
    assert!(registry
        .glyph_advance(unknown, glyph_id, 16.0, &[])
        .is_none());
    assert!(registry
        .glyph_ink_bounds(unknown, glyph_id, 16.0, &[])
        .is_none());
    let var_bytes = real_font_bytes("InterVariable.ttf");
    let var_id = registry
        .register_font_bytes(var_bytes.clone(), Some("VarMetrics"), Vec::new())
        .expect("variable font registers")[0];
    let var_font = FontRef::from_index(&var_bytes, 0).expect("font parses");
    let var_gid = var_font.charmap().map('a').expect("glyph a").to_u32();
    let light = registry.normalized_coords(var_id, 100.0, None);
    let heavy = registry.normalized_coords(var_id, 900.0, None);
    let light_advance = registry
        .glyph_advance(var_id, var_gid, 16.0, &light)
        .expect("light advance");
    let heavy_advance = registry
        .glyph_advance(var_id, var_gid, 16.0, &heavy)
        .expect("heavy advance");
    assert!(light_advance > 0.0 && heavy_advance > 0.0);
    assert_ne!(light_advance, heavy_advance);
}

#[test]
fn family_aliases_resolve_case_insensitively() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let primary = registry
        .register_font_bytes(bytes.clone(), Some("Primary"), Vec::new())
        .expect("primary registers")[0];
    let target = registry
        .register_font_bytes(bytes, Some("Target"), Vec::new())
        .expect("target registers")[0];
    let before = registry.generation();
    registry.register_family_alias("Alias", "Target");
    assert_eq!(registry.generation(), before.wrapping_add(1));
    let resolve = |registry: &FontRegistry, name: &str| {
        registry.resolve(&[name], GenericFamily::SansSerif, 400.0, Normal, Some('a'))
    };
    assert_eq!(resolve(&registry, "Alias"), Some(target));
    assert_eq!(resolve(&registry, "ALIAS"), Some(target));
    let detailed = registry
        .resolve_detailed(
            &["alias"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            100.0,
            Some('a'),
        )
        .expect("alias resolves");
    assert_eq!(detailed.id, target);
    let ordered = registry
        .resolve_ordered_detailed(
            &[FontFamilyRef::Named("Alias")],
            400.0,
            Normal,
            100.0,
            Some('a'),
        )
        .expect("ordered alias resolves");
    assert_eq!(ordered.id, target);
    assert_eq!(resolve(&registry, "Primary"), Some(primary));
    registry.register_family_alias("alias", "Primary");
    assert_eq!(resolve(&registry, "Alias"), Some(primary));
}

#[test]
fn appended_fallback_family_precedes_registered_scan() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let range = |ch: u8| {
        vec![UnicodeRange {
            start: u32::from(ch),
            end: u32::from(ch),
        }]
    };
    let primary = registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Primary".into()),
                unicode_ranges: range(b'a'),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("primary registers")[0];
    let other = registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Other".into()),
                unicode_ranges: range(b'b'),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("other registers")[0];
    let fallback = registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Fallback".into()),
                unicode_ranges: range(b'b'),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("fallback registers")[0];
    assert_eq!(
        registry.resolve(
            &["Primary"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('b')
        ),
        Some(other)
    );
    registry.append_fallback_family("Fallback");
    assert_eq!(
        registry.resolve(
            &["Primary"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('b')
        ),
        Some(fallback)
    );
    assert_eq!(
        registry.resolve(
            &["Primary"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('a')
        ),
        Some(primary)
    );
    registry.set_generic_family(GenericFamily::SansSerif, "Other");
    assert_eq!(
        registry.resolve(
            &["Primary"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('b')
        ),
        Some(other)
    );
    let ordered = registry
        .resolve_ordered_detailed(
            &[FontFamilyRef::Named("Primary")],
            400.0,
            Normal,
            100.0,
            Some('b'),
        )
        .expect("ordered fallback resolves");
    assert_eq!(ordered.id, fallback);
}

#[test]
fn script_fallbacks_cover_requested_character() {
    let latin = real_font_bytes("Arimo.ttf");
    let cjk = real_font_bytes("NotoSansCJKjp-Regular.woff2");
    let mut registry = FontRegistry::new();
    let primary = registry
        .register_font_with_descriptors(
            latin,
            FontFaceDescriptors {
                family: Some("Primary".into()),
                unicode_ranges: vec![UnicodeRange {
                    start: u32::from(b'a'),
                    end: u32::from(b'a'),
                }],
                ..FontFaceDescriptors::default()
            },
        )
        .expect("primary registers")[0];
    let other = registry
        .register_font_bytes(cjk.clone(), Some("OtherCJK"), Vec::new())
        .expect("other registers")[0];
    let script = registry
        .register_font_bytes(cjk, Some("ScriptCJK"), Vec::new())
        .expect("script registers")[0];
    assert_eq!(
        registry.resolve(
            &["Primary"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('\u{4f60}')
        ),
        Some(other)
    );
    registry.set_script_fallbacks("Hani", &["ScriptCJK"]);
    assert_eq!(
        registry.resolve(
            &["Primary"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('\u{4f60}')
        ),
        Some(script)
    );
    assert_eq!(
        registry.resolve(
            &["Primary"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('a')
        ),
        Some(primary)
    );
    let ordered = registry
        .resolve_ordered_detailed(
            &[FontFamilyRef::Named("Primary")],
            400.0,
            Normal,
            100.0,
            Some('\u{4f60}'),
        )
        .expect("ordered script fallback resolves");
    assert_eq!(ordered.id, script);
}

#[test]
fn replace_font_blob_keeps_id_and_descriptors() {
    let arimo = real_font_bytes("Arimo.ttf");
    let inter = real_font_bytes("InterVariable.ttf");
    let mut registry = FontRegistry::new();
    let id = registry
        .register_font_with_descriptors(
            arimo,
            FontFaceDescriptors {
                family: Some("Upgrade".into()),
                weight_min: Some(500.0),
                weight_max: Some(700.0),
                style: Some(Italic),
                stretch: Some(80.0),
                unicode_ranges: vec![UnicodeRange {
                    start: 0x41,
                    end: 0x5a,
                }],
            },
        )
        .expect("font registers")[0];
    let before_generation = registry.generation();
    let inter_blob = Blob::from(inter.clone());
    assert!(registry.replace_font_blob(id, inter_blob.clone(), 0));
    assert_eq!(registry.len(), 1);
    assert_eq!(registry.generation(), before_generation.wrapping_add(1));
    let (data, face_index) = registry.font_data(id).expect("font data");
    assert_eq!(data, inter.as_slice());
    assert_eq!(face_index, 0);
    let inter_font = FontRef::from_index(&inter, 0).expect("font parses");
    let expected = metrics_from_skrifa(
        &Metrics::new(&inter_font, Size::new(16.0), LocationRef::default()),
        16.0,
    );
    assert_eq!(registry.metrics(id, 16.0).expect("metrics"), expected);
    let mut fresh = FontRegistry::new();
    let fresh_id = fresh
        .register_font_blob(inter_blob.clone(), regular_face("Fresh"))
        .expect("fresh face registers")[0];
    assert_eq!(registry.em_box(id, 1000.0), fresh.em_box(fresh_id, 1000.0));
    let face = &registry.fonts[id.index() as usize];
    assert_eq!(face.family, "Upgrade");
    assert_eq!((face.weight_min, face.weight_max), (500.0, 700.0));
    assert_eq!(face.style, Italic);
    assert_eq!((face.stretch_min, face.stretch_max), (80.0, 80.0));
    assert!(face.has_variable_wght);
    let resolved = registry
        .resolve_detailed(
            &["Upgrade"],
            GenericFamily::SansSerif,
            600.0,
            Italic,
            80.0,
            Some('A'),
        )
        .expect("font resolves");
    assert_eq!(resolved.id, id);
    let summary = registry.families_summary();
    assert_eq!(summary.len(), 1);
    assert_eq!(summary[0].name, "Upgrade");
    assert!(summary[0].has_variable_wght);
    assert!(!registry.replace_font_blob(id, Blob::from(b"bad".to_vec()), 0));
    assert_eq!(
        registry.font_data(id).expect("font data").0,
        inter.as_slice()
    );
    let unknown = FontId::from_index(99).expect("id builds");
    assert!(!registry.replace_font_blob(unknown, inter_blob, 0));
}

#[test]
fn replace_font_blob_shares_blob_and_keeps_remaining_fonts() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let first = registry
        .register_font_bytes(bytes.clone(), Some("First"), Vec::new())
        .expect("first registers")[0];
    let second = registry
        .register_font_bytes(bytes.clone(), Some("Second"), Vec::new())
        .expect("second registers")[0];
    assert_eq!(registry.len(), 2);
    let before = registry.generation();
    let second_blob = registry.font_blob(second).expect("second blob").0.clone();
    assert!(registry.replace_font_blob(first, second_blob.clone(), 0));
    assert_eq!(registry.generation(), before.wrapping_add(1));
    assert_eq!(registry.len(), 2);
    assert!(!registry.is_empty());
    assert_eq!(registry.font_blob(first), Some((&second_blob, 0)));
    assert_eq!(registry.font_blob(second), Some((&second_blob, 0)));
    let unknown = FontId::from_index(99).expect("id builds");
    assert!(!registry.replace_font_blob(unknown, second_blob, 0));
    assert_eq!(
        registry.resolve(
            &["First"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('a')
        ),
        Some(first)
    );
    assert_eq!(
        registry.resolve(
            &["Second"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('a')
        ),
        Some(second)
    );
}

#[test]
fn families_summary_lists_faces_and_weights() {
    let bytes = real_font_bytes("NotoSansHebrew.ttf");
    let var_bytes = real_font_bytes("InterVariable.ttf");
    let mut registry = FontRegistry::new();
    registry
        .register_font_with_descriptors(
            bytes.clone(),
            FontFaceDescriptors {
                family: Some("Fam".into()),
                weight_min: Some(400.0),
                weight_max: Some(400.0),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("regular registers");
    registry
        .register_font_with_descriptors(
            bytes,
            FontFaceDescriptors {
                family: Some("Fam".into()),
                weight_min: Some(700.0),
                weight_max: Some(700.0),
                style: Some(Italic),
                ..FontFaceDescriptors::default()
            },
        )
        .expect("italic registers");
    registry
        .register_font_bytes(var_bytes, Some("Var"), Vec::new())
        .expect("variable registers");
    let summary = registry.families_summary();
    assert_eq!(summary.len(), 2);
    assert_eq!(summary[0].name, "Fam");
    assert_eq!(summary[0].face_count, 2);
    assert_eq!(summary[0].weights, vec![400.0, 700.0]);
    assert!(!summary[0].has_variable_wght);
    assert_eq!(summary[1].name, "Var");
    assert_eq!(summary[1].face_count, 1);
    assert!(summary[1].has_variable_wght);
}

#[test]
fn mono_advance_per_em_uses_generic_monospace() {
    let bytes = real_font_bytes("NotoSansMono.ttf");
    let mut registry = FontRegistry::new();
    registry
        .register_font_bytes(bytes.clone(), Some("Mono"), Vec::new())
        .expect("mono registers");
    assert_eq!(registry.mono_advance_per_em(), 0.0);
    registry.set_generic_family(GenericFamily::Monospace, "Mono");
    let advance = registry.mono_advance_per_em();
    assert!(advance > 0.0 && advance < 2.0, "advance={advance}");
    let font = FontRef::from_index(&bytes, 0).expect("font parses");
    let glyph_id = font.charmap().map('M').expect("glyph M");
    let unscaled = Size::unscaled();
    let glyph_advance = font
        .glyph_metrics(unscaled, LocationRef::default())
        .advance_width(glyph_id)
        .expect("glyph advance");
    let upem = f32::from(Metrics::new(&font, unscaled, LocationRef::default()).units_per_em);
    let expected = glyph_advance / upem;
    assert!((advance - expected).abs() < 1e-4);
}

#[test]
fn coverage_pages_stop_at_the_cap() {
    let mut registry = FontRegistry::new();
    registry
        .register_font_bytes(real_font_bytes("Arimo.ttf"), Some("Cap"), Vec::new())
        .expect("font registers");
    for page in 1..=4351u32 {
        let Some(ch) = char::from_u32((page << 8) | 0x20) else {
            continue;
        };
        let _ = registry.covers(0, Some(ch));
    }
    assert_eq!(registry.memo.lock().coverage.len(), 4096);
    assert!(registry.covers(0, Some('A')));
}

#[test]
fn over_long_language_tag_is_ignored() {
    let mut registry = FontRegistry::new();
    registry
        .register_font_bytes(real_font_bytes("Arimo.ttf"), Some("Lang"), Vec::new())
        .expect("font registers");
    assert!(registry
        .language_fallback_families(Some('ก'), Some(&"x".repeat(100_000)))
        .is_empty());
}

fn add(registry: &mut FontRegistry, font: &str, family: &str) -> FontId {
    registry
        .register_font_bytes(real_font_bytes(font), Some(family), Vec::new())
        .expect("font registers")[0]
}

fn cluster_face(registry: &FontRegistry, family: &str, cluster: &str) -> Option<FontId> {
    registry
        .resolve_ordered_detailed_cluster(
            &[FontFamilyRef::Named(family)],
            400.0,
            Normal,
            100.0,
            cluster,
            Default::default(),
        )
        .map(|resolved| resolved.id)
}

#[test]
fn covers_text_agrees_with_per_cluster_resolution() {
    let mut registry = FontRegistry::new();
    let cyrillic = add(&mut registry, "NotoSans.ttf", "Cyrillic");
    let cjk = add(&mut registry, "NotoSansCJKjp-Regular.woff2", "CJK");
    let mut buf = [0u8; 4];
    for (id, family, text) in [
        (cyrillic, "Cyrillic", "привет"),
        (cyrillic, "Cyrillic", "привет world"),
        (cjk, "CJK", "你好世界"),
        (cjk, "CJK", "你好 world"),
        (cyrillic, "Cyrillic", "привет 你好"),
    ] {
        let all = text
            .chars()
            .all(|ch| cluster_face(&registry, family, ch.encode_utf8(&mut buf)) == Some(id));
        assert_eq!(registry.covers_text(id, text), all, "text={text}");
    }
    assert!(registry.covers_text(cyrillic, "привет world"));
    assert!(registry.covers_text(cjk, "你好世界"));
    assert!(!registry.covers_text(cyrillic, "привет 你好"));
    let missing = FontId::from_index(99).expect("id builds");
    assert!(!registry.covers_text(missing, "abc"));
}

#[test]
fn covers_text_declines_combining_mark_the_face_lacks() {
    let mut registry = FontRegistry::new();
    let face = add(&mut registry, "Arimo.ttf", "Base");
    let mark = ['\u{0301}', '\u{1DC0}', '\u{0489}', '\u{20DD}']
        .into_iter()
        .find(|mark| !registry.covers(face.index() as usize, Some(*mark)))
        .expect("the face lacks a combining mark");
    assert!(registry.covers(face.index() as usize, Some('a')));
    let text = format!("a{mark}");
    assert!(!registry.covers_text(face, &text));
    assert_eq!(cluster_face(&registry, "Base", &text), Some(face));
}

#[test]
fn covers_text_declines_emoji_joiners_and_selectors() {
    let mut registry = FontRegistry::new();
    let text_face = add(&mut registry, "NotoSans.ttf", "Text");
    let emoji = add(&mut registry, "noto-color-emoji.woff2", "Emoji");
    assert!(!registry.covers_text(text_face, "привет😀"));
    assert!(registry.covers(emoji.index() as usize, Some('😀')));
    for (id, text) in [
        (emoji, "😀"),
        (emoji, "🇺🇸"),
        (emoji, "👨\u{200D}👩"),
        (emoji, "❤\u{FE0F}"),
        (text_face, "привет\u{200D}"),
    ] {
        assert!(!registry.covers_text(id, text), "text={text}");
    }
}

#[test]
fn covers_text_declines_unicode_range_faces_and_later_overrides() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let ranged = |family: &str, start, end| FontFaceDescriptors {
        family: Some(family.into()),
        unicode_ranges: vec![UnicodeRange { start, end }],
        ..regular_face(family)
    };
    let subset = registry
        .register_font_with_descriptors(bytes.clone(), ranged("Ranged", 0x61, 0x7a))
        .expect("ranged registers")[0];
    assert!(!registry.covers_text(subset, "abc"));
    let plain = add(&mut registry, "Arimo.ttf", "Over");
    let over = registry
        .register_font_with_descriptors(bytes, ranged("Over", 0x61, 0x61))
        .expect("override registers")[0];
    assert_eq!(
        registry.resolve(
            &["Over"],
            GenericFamily::SansSerif,
            400.0,
            Normal,
            Some('a')
        ),
        Some(over)
    );
    assert!(!registry.covers_text(plain, "abc"));
    assert!(registry.covers_text(plain, "bcd"));
}

#[test]
fn best_in_family_caches_many_chars_per_family() {
    let bytes = real_font_bytes("Arimo.ttf");
    let mut registry = FontRegistry::new();
    let face = registry
        .register_font_bytes(bytes.clone(), Some("Wide"), Vec::new())
        .expect("font registers")[0];
    let chars: Vec<char> = ('\u{00c0}'..='\u{00ff}').collect();
    assert!(chars.len() > 32);
    for _ in 0..2 {
        for &ch in &chars {
            let expected = registry.covers(0, Some(ch)).then_some(face);
            assert_eq!(
                registry.best_in_family("Wide", 400.0, Normal, 100.0, Some(ch)),
                expected,
                "char {ch:?}"
            );
        }
    }
    assert!(registry.memo.lock().cached_chars() >= chars.len());
    let added = registry
        .register_font_bytes(bytes, Some("Wide"), Vec::new())
        .expect("second registers")[0];
    assert_eq!(
        registry.best_in_family("Wide", 400.0, Normal, 100.0, Some('\u{00c0}')),
        Some(added)
    );
}
