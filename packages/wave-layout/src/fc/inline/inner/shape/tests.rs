use super::*;
use super::super::fonts::RESOLVE_CORE_CALLS;
use super::super::tests::{lines, real_font_bytes, root, run_with_text, text};
use crate::context::ExclusionSpace;
use crate::fragment::LineItem;
use crate::style_extract::FontFamilyEntry;
use std::sync::Arc;
use wave_text::TextContext;
use wave_text::fonts::{FontId, FontRegistry, UnicodeRange};

fn run_signature(
    tx: &mut TextContext,
    style: &BoxStyle,
    value: &str,
) -> Vec<(u32, Vec<(u32, u32, u32)>)> {
    let mut tree = BoxTree::new();
    let root_id = root(&mut tree, style.clone());
    text(&mut tree, root_id, value, style.clone());
    let (frags, id) = run_with_text(&tree, root_id, 1.0e7, &mut ExclusionSpace::new(), tx);
    let glyphs = frags.glyphs();
    lines(&frags, id)
        .iter()
        .flat_map(|line| frags.line_items(line))
        .filter_map(|item| {
            let LineItem::TextRun {
                font_id,
                glyph_start,
                glyph_len,
                ..
            } = item
            else {
                return None;
            };
            let span = &glyphs[*glyph_start as usize..(*glyph_start + *glyph_len) as usize];
            let glyphs = span
                .iter()
                .map(|g| (g.glyph_id, g.cluster, g.advance.to_bits()))
                .collect();
            Some((*font_id, glyphs))
        })
        .collect()
}

fn piece_style() -> BoxStyle {
    BoxStyle {
        font_families: vec![
            FontFamilyEntry::Named(Arc::from("Body")),
            FontFamilyEntry::Named(Arc::from("Emoji")),
        ]
        .into(),
        ..BoxStyle::default()
    }
}

fn piece_fonts(name: &str, range: bool) -> FontRegistry {
    let mut fonts = FontRegistry::new();
    fonts
        .register_font_bytes(real_font_bytes(name), Some("Body"), Vec::new())
        .expect("body");
    let ranges = if range {
        vec![UnicodeRange {
            start: 0,
            end: 0x10FFFF,
        }]
    } else {
        Vec::new()
    };
    fonts
        .register_font_bytes(real_font_bytes(name), Some("Body"), ranges)
        .expect("ranged body");
    fonts
        .register_font_bytes(
            real_font_bytes("noto-color-emoji.woff2"),
            Some("Emoji"),
            Vec::new(),
        )
        .expect("emoji");
    fonts
}

#[test]
fn covered_script_pieces_match_the_per_cluster_path() {
    let style = piece_style();
    for (name, value, covered) in [
        ("NotoSans.ttf", "Привет мир", true),
        ("NotoSansCJKsc-Regular.woff2", "你好世界", true),
        ("NotoSansCJKsc-Regular.woff2", "abc你好", true),
        ("NotoSans.ttf", "Привет\u{0E01}мир", false),
        ("NotoSans.ttf", "a\u{1F600}b", false),
    ] {
        let fast = piece_fonts(name, false);
        let face = FontId::from_index(1).expect("second face");
        assert_eq!(fast.covers_text(face, value), covered, "{value} coverage");
        let mut fast_tx = TextContext::new();
        fast_tx.fonts = fast;
        let fast_runs = run_signature(&mut fast_tx, &style, value);
        let mut cluster_tx = TextContext::new();
        cluster_tx.fonts = piece_fonts(name, true);
        let cluster_runs = run_signature(&mut cluster_tx, &style, value);
        assert_eq!(fast_runs, cluster_runs, "{value} differs from the loop");
    }
}

#[test]
fn covered_script_piece_resolves_no_clusters() {
    let style = piece_style();
    let mut tx = TextContext::new();
    tx.fonts = piece_fonts("NotoSans.ttf", false);
    let first = run_signature(&mut tx, &style, "Привет мир");
    RESOLVE_CORE_CALLS.with(|calls| calls.set(0));
    let again = run_signature(&mut tx, &style, "Привет мир");
    let resolved = RESOLVE_CORE_CALLS.with(|calls| calls.get());
    RESOLVE_CORE_CALLS.with(|calls| calls.set(0));
    let _ = run_signature(&mut tx, &style, "Привет\u{0E01}мир");
    let missing = RESOLVE_CORE_CALLS.with(|calls| calls.get());
    assert_eq!(first, again);
    assert_eq!(again.len(), 1);
    assert_eq!(resolved, 0, "covered piece resolved clusters");
    assert!(missing > 0, "missing glyph kept the cluster loop");
}
