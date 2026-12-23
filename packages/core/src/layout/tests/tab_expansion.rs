// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

#![cfg(test)]

use crate::DomHandle;
use wave_layout::fragment::LineItem;

#[derive(Clone, Copy, Debug)]
struct GlyphPos {
    x: f32,
    advance: f32,
}

fn document(style: &str, text: &str) -> DomHandle {
    let html = format!(
        "<!DOCTYPE html><html><body style='margin:0'>\
         <div id=t style='white-space:pre-wrap;font:16px/20px monospace;{style}'>{text}</div>\
         </body></html>"
    );
    let dom = DomHandle::new(&html, "https://example.test/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn line_glyphs(dom: &DomHandle) -> Vec<Vec<GlyphPos>> {
    let doc = dom.doc_for_test().borrow();
    let node = doc
        .dom
        .query_selector(doc.dom.root(), "#t")
        .expect("selector parses")
        .expect("element exists");
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(node)
        .first()
        .copied()
        .expect("fragment exists");
    let fragment = tree.get(frag_id).expect("fragment exists");
    let mut lines = Vec::new();
    for line in tree.lines_for(fragment) {
        let mut glyphs = Vec::new();
        for item in tree.line_items(line) {
            let LineItem::TextRun {
                glyph_start,
                glyph_len,
                x,
                ..
            } = item
            else {
                continue;
            };
            let start = *glyph_start as usize;
            let end = start.saturating_add(*glyph_len as usize);
            let slice = tree.glyphs().get(start..end).unwrap_or(&[]);
            let mut cursor = *x;
            for glyph in slice {
                glyphs.push(GlyphPos {
                    x: cursor + glyph.x_offset,
                    advance: glyph.advance,
                });
                cursor += glyph.advance;
            }
        }
        lines.push(glyphs);
    }
    lines
}

fn max_content_width(style: &str, text: &str) -> f32 {
    let dom = document(
        &format!("display:inline-block;width:max-content;{style}"),
        text,
    );
    let id = dom.query_selector("#t").expect("selector parses") as u32;
    dom.test_get_inline_aware_rect(id).2
}

fn min_content_width(style: &str, text: &str) -> f32 {
    let dom = document(
        &format!("display:inline-block;width:min-content;{style}"),
        text,
    );
    let id = dom.query_selector("#t").expect("selector parses") as u32;
    dom.test_get_inline_aware_rect(id).2
}

fn layout_lines(style: &str, text: &str) -> Vec<Vec<GlyphPos>> {
    line_glyphs(&document(style, text))
}

/// Box sizes are rounded to 1/64 px, so a sum of two can be one unit off each way.
const SIZE_ROUNDING: f32 = 1.0 / 32.0;

#[test]
fn tab_advances_to_tab_stops() {
    let lines = layout_lines("", "\tA\n\t\tB");
    assert_eq!(lines.len(), 2, "two lines expected");

    let first_stop = lines[0][0].advance;
    assert!(first_stop > 0.0, "tab must carry a positive advance");

    for (line_idx, glyphs) in lines.iter().enumerate() {
        assert_eq!(glyphs.len(), 2 + line_idx, "tabs + one letter");
        assert!(
            (glyphs[0].advance - first_stop).abs() < 0.01,
            "line {line_idx} first tab advance {} != one stop {first_stop}",
            glyphs[0].advance
        );
        let expected = first_stop * (1 + line_idx) as f32;
        let letter_x = glyphs.last().expect("letter glyph").x;
        assert!(
            (letter_x - expected).abs() < 0.01,
            "line {line_idx} letter x {letter_x} != stop {expected}"
        );
    }
}

#[test]
fn tab_advances_honor_explicit_tab_size() {
    let stop8 = layout_lines("", "\tA")[0][0].advance;

    let stop_px = layout_lines("tab-size:24px;", "\tA")[0][0].advance;
    assert!(
        (stop_px - 24.0).abs() < 0.01,
        "tab-size 24px must advance 24px, got {stop_px}"
    );

    let stop4 = layout_lines("tab-size:4;", "\tA")[0][0].advance;
    assert!(
        (stop4 - stop8 / 2.0).abs() < 0.01,
        "Chars(4) tab must advance half of Chars(8): {stop4} vs {stop8}"
    );
}

#[test]
fn intrinsic_max_width_includes_the_tab_stop() {
    let stop = max_content_width("", "\t");
    let letter = max_content_width("", "X");
    let tabbed = max_content_width("", "\tX");
    assert!(
        (tabbed - (letter + stop)).abs() <= SIZE_ROUNDING,
        "max content width of \"\\tX\" ({tabbed}) != \"X\" ({letter}) + one stop ({stop})"
    );

    let spaced = max_content_width("", " X");
    assert!(
        spaced < tabbed - 1.0,
        "one space ({spaced}) must measure well under one tab stop ({tabbed})"
    );
}

#[test]
fn trailing_tab_advances_to_the_next_stop() {
    let letter = max_content_width("", "X");
    let stop = max_content_width("", "\t");
    let trailing = max_content_width("", "X\t");
    let expected = ((letter / stop).floor() + 1.0) * stop;
    assert!(
        (trailing - expected).abs() < 0.01,
        "trailing tab must end on the next stop: {trailing} vs {expected}"
    );
    let min_trailing = min_content_width("", "X\t");
    assert!(
        (min_trailing - trailing).abs() < 0.01,
        "tab is not dropped from min-content: {min_trailing} vs {trailing}"
    );
}

#[test]
fn tab_near_a_stop_advances_to_the_following_stop() {
    let stop = max_content_width("", "\t");
    let prefix = max_content_width("", "        ");
    assert!(
        (prefix - stop).abs() < 0.05,
        "eight spaces must fill one tab stop: prefix={prefix}, stop={stop}"
    );

    let near = layout_lines("", "        \tX");
    let near_x = near[0].last().expect("letter glyph").x;
    assert!(
        (near_x - 2.0 * stop).abs() <= 2.0 * SIZE_ROUNDING,
        "near-stop tab must move X to the following stop: x={near_x}, stop={stop}"
    );
    let letter = max_content_width("", "X");
    let near_width = max_content_width("", "        \tX");
    assert!(
        (near_width - (2.0 * stop + letter)).abs() <= 2.0 * SIZE_ROUNDING,
        "intrinsic width ({near_width}) must use the following stop ({})",
        2.0 * stop + letter
    );

    let far = layout_lines("", "ii\tX");
    let far_x = far[0].last().expect("letter glyph").x;
    assert!(
        (far_x - stop).abs() <= SIZE_ROUNDING,
        "ordinary tab must move X to the first stop: x={far_x}, stop={stop}"
    );
}

#[test]
fn constrained_break_accounts_for_the_expanded_tab() {
    let stop = max_content_width("", "\t");
    let word = max_content_width("", "AAAA");
    let space = max_content_width("", " ");
    let max_advance = stop + word + 1.0;

    let dom = document(&format!("width:{max_advance}px;"), "\tAAAA BBBB");
    let lines = line_glyphs(&dom);
    assert_eq!(
        lines.len(),
        2,
        "the expanded tab must push the second word onto its own line"
    );
    let used = lines[0]
        .iter()
        .map(|glyph| glyph.x + glyph.advance)
        .fold(0.0_f32, f32::max);
    assert!(
        used >= stop + word - SIZE_ROUNDING && used <= max_advance + space + 0.01,
        "first line width ({used}) must include the expanded tab"
    );
}

#[test]
fn rebreaking_matches_a_freshly_built_layout() {
    let stop = max_content_width("", "\t");
    let word = max_content_width("", "AAAA");
    let max_advance = stop + word + 1.0;
    let text = "\tAAAA BBBB";

    let dom = document("width:800px;", text);
    let wide = line_glyphs(&dom);
    assert_eq!(wide.len(), 1, "wide layout must fit on one line");
    let narrow_style =
        format!("white-space:pre-wrap;font:16px/20px monospace;width:{max_advance}px");
    let root = dom.query_selector("#t").expect("selector parses") as u32;
    assert!(dom.set_attribute(root, "style", &narrow_style));
    dom.resolve_layout();
    let reused = line_glyphs(&dom);
    let fresh = layout_lines(&format!("width:{max_advance}px;"), text);

    assert_eq!(reused.len(), fresh.len(), "line count changed on rebreak");
    for (line_idx, (reused_line, fresh_line)) in reused.iter().zip(fresh.iter()).enumerate() {
        assert_eq!(
            reused_line.len(),
            fresh_line.len(),
            "line {line_idx} glyph count changed on rebreak"
        );
        for (glyph_idx, (reused_glyph, fresh_glyph)) in
            reused_line.iter().zip(fresh_line.iter()).enumerate()
        {
            assert!(
                (reused_glyph.x - fresh_glyph.x).abs() < 0.01,
                "line {line_idx} glyph {glyph_idx} x {} != fresh {}",
                reused_glyph.x,
                fresh_glyph.x
            );
            assert!(
                (reused_glyph.advance - fresh_glyph.advance).abs() < 0.01,
                "line {line_idx} glyph {glyph_idx} advance {} != fresh {}",
                reused_glyph.advance,
                fresh_glyph.advance
            );
        }
    }
}
