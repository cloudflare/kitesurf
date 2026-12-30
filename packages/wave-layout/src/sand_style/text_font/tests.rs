use super::*;
use crate::style_extract::{extract_box_style, text_white_space as stylo_ws};
use sand::cascade::{AuthorSheet, DocumentIndex, DocumentStyles};
use sand::SandConfig;
use wave_dom::sand_dom::{collect_author_sheets, styled_by_both, OwnedAuthorSheet, SandDom};
use wave_dom::ua_css::HTML_UA_CSS;
use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;

use super::super::font_metrics::{take_sand_font_metrics_used, WaveFontMetrics};

fn styled(decl: &str) -> (Document, DocumentStyles, NodeId) {
    let html = format!("<div id=x style='{decl}'>text</div>");
    let (doc, styles) = styled_by_both(&html);
    let found = doc.query_selector(doc.root(), "#x");
    (doc, styles, found.expect("sel").expect("node"))
}

#[test]
fn text_reads_match_stylo() {
    let spaces = [
        "",
        "white-space:nowrap",
        "white-space:pre",
        "white-space-collapse:preserve-spaces;text-wrap:nowrap",
    ];
    for decl in spaces {
        let (doc, styles, node) = styled(decl);
        let cv = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let expected = stylo_ws(&cv);
        let actual = text_white_space(&styles.pool, style);
        assert!(
            actual == expected,
            "{decl}: sand={actual:?} stylo={expected:?}"
        );
    }
    let families = [
        "",
        "font-family:serif",
        "font-family:sans-serif",
        "font-family:emoji",
    ];
    for decl in families {
        let (doc, styles, node) = styled(decl);
        let cv = doc.computed_style(node).expect("stylo");
        let style = styles.style_for(node.index() as usize);
        let expected = extract_box_style(&cv);
        let actual = super::super::box_style(&styles.pool, style, None);
        if decl == "font-family:emoji" {
            // Chrome keeps emoji; Stylo's original maps unknown generics to Serif.
            assert!(actual.generic_family == GenericFamily::Emoji, "{decl}");
            assert!(expected.generic_family == GenericFamily::Serif, "{decl}");
            continue;
        }
        assert!(actual.font_families == expected.font_families, "{decl}");
        assert!(actual.generic_family == expected.generic_family, "{decl}");
    }
}

fn arimo() -> FontRegistry {
    let path = format!(
        "{}/../engine/public/fonts/Arimo.ttf",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(&path)
        .or_else(|_| std::fs::read("packages/engine/public/fonts/Arimo.ttf"))
        .expect("font file");
    let mut fonts = FontRegistry::new();
    fonts
        .register_font_bytes(bytes, Some("Arimo"), Vec::new())
        .expect("font registers");
    fonts
}

fn styled_with(html: &str, fonts: &FontRegistry) -> (Document, DocumentStyles, NodeId) {
    let mut doc = Document::from_html(html);
    doc.resolve_styles();
    let dom = SandDom::new(&doc);
    let config = SandConfig {
        ua_stylesheet: HTML_UA_CSS.to_owned(),
        ..SandConfig::default()
    };
    let owned = collect_author_sheets(&doc);
    let sheets: Vec<AuthorSheet<'_>> = owned.iter().map(OwnedAuthorSheet::as_sheet).collect();
    let index = DocumentIndex::build_with_owners(&dom, &dom, &config, &sheets);
    let metrics = WaveFontMetrics::new(fonts);
    let styles = index.resolve(&metrics);
    let found = doc
        .query_selector(doc.root(), "#x")
        .expect("sel")
        .expect("node");
    (doc, styles, found)
}

fn style_for(fonts: &FontRegistry, decl: &str) -> BoxStyle {
    let html = format!("<div id=x style='{decl}'>text</div>");
    let (_doc, styles, node) = styled_with(&html, fonts);
    super::super::box_style(
        &styles.pool,
        styles.style_for(node.index() as usize),
        Some(fonts),
    )
}

// Chrome headless, Arimo.ttf, 16px: 10ex is 84.53125 none, 79.984375 ex 0.5,
// 61.390625 cap 0.5, 75.96875 ch 0.5, 42.265625 ic 0.5, 159.96875 ex 1;
// line-height:1 stays 16px, normal is 18, 17, 13, 16, 9, 34px.
#[test]
fn font_size_adjust_matches_chrome() {
    let fonts = arimo();
    let cases = [
        ("", 16.0),
        ("font-size-adjust:0.5", 15.14),
        ("font-size-adjust:ex-height 0.5", 15.14),
        ("font-size-adjust:cap-height 0.5", 11.62),
        ("font-size-adjust:ch-width 0.5", 14.38),
        ("font-size-adjust:ic-width 0.5", 8.0),
        ("font-size-adjust:ic-height 0.5", 8.0),
        ("font-size-adjust:ex-height 1", 30.28),
        ("font-size-adjust:0", 0.0),
    ];
    for (decl, expected) in cases {
        let style = style_for(&fonts, decl);
        assert!(
            (style.font_size - expected).abs() < 0.02,
            "{decl}: {}",
            style.font_size
        );
    }
    let one = style_for(&fonts, "font-size-adjust:ex-height 0.5;line-height:1");
    assert_eq!(one.line_height, Some(16.0));
    let two = style_for(&fonts, "font-size-adjust:ex-height 0.5;line-height:2");
    assert_eq!(two.line_height, Some(32.0));
    let normal = style_for(&fonts, "font-size-adjust:ex-height 0.5;line-height:normal");
    assert_eq!(normal.line_height, None);
}

fn noto() -> FontRegistry {
    let path = format!(
        "{}/../engine/public/fonts/NotoSans.ttf",
        env!("CARGO_MANIFEST_DIR")
    );
    let bytes = std::fs::read(&path)
        .or_else(|_| std::fs::read("packages/engine/public/fonts/NotoSans.ttf"))
        .expect("font file");
    let mut fonts = FontRegistry::new();
    fonts
        .register_font_bytes(bytes, None, Vec::new())
        .expect("font registers");
    fonts
}

#[test]
fn font_size_adjust_uses_each_registry_on_one_thread() {
    let arimo = arimo();
    let noto = noto();
    let arimo_decl = "font-family:Arimo;font-size-adjust:ex-height 0.5";
    let noto_decl = "font-family:Noto Sans;font-size-adjust:ex-height 0.5";
    let a = style_for(&arimo, arimo_decl).font_size;
    let n = style_for(&noto, noto_decl).font_size;
    assert!((a - 15.14).abs() < 0.02, "{a}");
    assert!((n - 14.93).abs() < 0.02, "{n}");
    assert!((style_for(&arimo, arimo_decl).font_size - a).abs() < 0.02);
    assert!((style_for(&noto, noto_decl).font_size - n).abs() < 0.02);
}

#[test]
fn font_size_adjust_inherits_and_keeps_em_computed() {
    let fonts = arimo();
    let html = "<div style='font-size-adjust:ex-height 0.5'><div id=x style='font-size:2em;line-height:1'>text</div></div>";
    let (_doc, styles, node) = styled_with(html, &fonts);
    let style = super::super::box_style(
        &styles.pool,
        styles.style_for(node.index() as usize),
        Some(&fonts),
    );
    assert!(
        (style.font_size - 30.28).abs() < 0.02,
        "{}",
        style.font_size
    );
    assert_eq!(style.line_height, Some(32.0));
}

#[test]
fn font_size_adjust_marks_metrics_and_changes_style_hash() {
    let fonts = arimo();
    let plain = style_for(&fonts, "");
    let half = style_for(&fonts, "font-size-adjust:ex-height 0.5");
    let full = style_for(&fonts, "font-size-adjust:ex-height 1");
    assert_ne!(plain.hash64(), half.hash64());
    assert_ne!(half.hash64(), full.hash64());
    for (decl, expected_used) in [("", false), ("font-size-adjust:ex-height 0.5", true)] {
        let html = format!("<div id=x style='{decl}'>text</div>");
        let (_, styles, node) = styled_with(&html, &fonts);
        let style = styles.style_for(node.index() as usize);
        let _ = take_sand_font_metrics_used();
        let _ = super::super::box_style(&styles.pool, style, Some(&fonts));
        assert_eq!(take_sand_font_metrics_used(), expected_used, "{decl}");
    }
}
