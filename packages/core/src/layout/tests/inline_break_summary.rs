// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Differential tests: lines broken from a `wave_text` break summary must match
//! the lines layout breaks from the shaped text at the same width and indent.

use crate::resources::fonts::make_font_context;
use crate::DomHandle;
use wave_text::bidi_segment::{
    collapse_whitespace, line_break_opportunities_configured, BreakOpportunity, LineBreakConfig,
    WhiteSpaceMode,
};
use wave_text::eviction::{BreakSegment, SummarizedInline};
use wave_text::fonts::{FontRegistry, FontStyle, GenericFamily};
use wave_text::shape::{ShapeRunOptions, ShapeRunParams, ShapedBuffer, Shaper};

const WIDTHS: [f32; 12] = [
    0.0, 1.0, 7.5, 19.25, 47.5, 80.3, 133.7, 222.2, 384.0, 517.0, 600.0, 4000.0,
];
const INDENTS: [f32; 3] = [0.0, 29.5, -18.0];
const FONT_SIZE: f32 = 16.0;

const FIDELITY_TEXT: &str = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do \
    eiusmod tempor incididunt ut labore et dolore magna aliqua ";
const WRAP_TEXT: &str = "alpha beta   \ngamma delta    \nepsilon zeta eta   ";
const CONTROL_TEXT: &str = "measured then laid out once more ";

fn trim_end_ws_len(s: &str) -> usize {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 {
        let byte = bytes[end - 1];
        if byte >= 0x80 {
            return s[..end].trim_end_matches(char::is_whitespace).len();
        }
        if !byte.is_ascii_whitespace() {
            return end;
        }
        end -= 1;
    }
    0
}

fn build_segments(
    fonts: &FontRegistry,
    text: &str,
    mode: WhiteSpaceMode,
) -> (String, Vec<BreakSegment>) {
    let collapsed = collapse_whitespace(text, mode, true).text;
    let cfg = LineBreakConfig {
        white_space: mode,
        ..Default::default()
    };
    let mut breaks = Vec::new();
    line_break_opportunities_configured(&collapsed, collapsed.is_ascii(), cfg, &mut breaks);
    let final_mandatory = collapsed.as_bytes().last().is_some_and(|&b| b == b'\n');
    breaks.push(BreakOpportunity::new(
        u32::try_from(collapsed.len()).unwrap_or(u32::MAX),
        final_mandatory,
    ));
    let resolved = fonts
        .resolve_detailed(
            &[],
            GenericFamily::Serif,
            400.0,
            FontStyle::Normal,
            100.0,
            None,
        )
        .expect("serif font resolves");
    let (bytes, face) = fonts.font_data(resolved.id).expect("font data");
    let blob = fonts.font_blob(resolved.id).map(|(blob, _)| blob);
    let mut shaper = Shaper::new();
    let mut scratch = ShapedBuffer::default();
    let mut segments = Vec::new();
    let mut start = 0usize;
    let break_count = breaks.len();
    for (idx, br) in breaks.iter().copied().enumerate() {
        let end = usize::try_from(br.byte_offset).unwrap_or(collapsed.len());
        if end < start || end > collapsed.len() {
            continue;
        }
        let mut visible_end = end;
        if br.mandatory {
            visible_end = collapsed[..end]
                .char_indices()
                .next_back()
                .map_or(end, |(offset, _)| offset);
        }
        if br.soft_hyphen && visible_end >= 2 {
            visible_end -= 2;
        }
        let is_sentinel = idx + 1 == break_count && !final_mandatory;
        let trim =
            if mode.collapses_spaces() || (mode.allows_wrap() && !br.mandatory && !is_sentinel) {
                trim_end_ws_len(&collapsed[..visible_end])
            } else {
                visible_end
            };
        let value = &collapsed[start..visible_end];
        let trim_local = trim.saturating_sub(start).min(value.len());
        let (width, trailing) = if value.is_empty() {
            (0.0, 0.0)
        } else {
            let params = ShapeRunParams {
                font_id: resolved.id.index(),
                font_generation: fonts.generation(),
                font_bytes: bytes,
                font_blob: blob,
                face_index: face,
                font_size_px: FONT_SIZE,
                text: value,
                source_offset: u32::try_from(start).unwrap_or(0),
                is_rtl: false,
                is_vertical: false,
                letter_spacing: 0.0,
                word_spacing: 0.0,
                options: ShapeRunOptions {
                    weight: resolved.weight,
                    ..Default::default()
                },
            };
            shaper.measure_run_advance_split(params, trim_local, false, &mut scratch)
        };
        if visible_end > start || br.mandatory {
            segments.push(BreakSegment {
                byte_start: u32::try_from(start).unwrap_or(0),
                byte_end: u32::try_from(visible_end).unwrap_or(0),
                width,
                trailing_ws_width: trailing,
                mandatory_after: br.mandatory,
                unsafe_edge: false,
            });
        }
        start = end;
    }
    (collapsed, segments)
}

fn metrics_for(fonts: &FontRegistry) -> (f32, f32) {
    let fallback = FontRegistry::fallback_metrics(FONT_SIZE);
    let resolved = fonts.resolve(&[], GenericFamily::Serif, 400.0, FontStyle::Normal, None);
    let metrics = resolved
        .and_then(|font| fonts.metrics(font, FONT_SIZE))
        .unwrap_or(fallback);
    (metrics.ascent, metrics.descent)
}

fn actual_lines(dom: &DomHandle, paragraph: u32) -> (usize, f32) {
    let internal = dom.resolve_node_id(paragraph).expect("paragraph node");
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let frag_id = tree
        .fragments_for_node(internal)
        .first()
        .copied()
        .expect("paragraph fragment");
    let fragment = tree.get(frag_id).expect("paragraph fragment");
    let lines = tree.lines_for(fragment);
    let height: f32 = lines.iter().map(|line| line.rect.height).sum();
    (lines.len(), height)
}

fn actual_for_widths(
    collapsed: &str,
    mode: WhiteSpaceMode,
    indent: f32,
) -> (f32, Vec<(usize, f32)>) {
    let ws = if mode.collapses_spaces() {
        "normal"
    } else {
        "pre-wrap"
    };
    let html = format!(
        "<!DOCTYPE html><html><head><style>body{{margin:0}}\
         p{{margin:0;font:16px/24px serif;white-space:{ws};text-indent:{indent}px}}\
         </style></head><body><p id=p>{collapsed}</p></body></html>"
    );
    let dom = DomHandle::new(&html, "https://example.test/");
    dom.set_viewport(800, 600);
    dom.doc_for_test()
        .borrow_mut()
        .layout
        .set_inline_eviction_enabled(false);
    dom.resolve_layout();
    let paragraph = dom.query_selector("#p").expect("selector parses") as u32;
    let (base_count, base_height) = actual_lines(&dom, paragraph);
    let line_height = if base_count > 0 {
        base_height / base_count as f32
    } else {
        24.0
    };
    let mut results = Vec::new();
    for width in WIDTHS {
        let style = format!(
            "margin:0;font:16px/24px serif;white-space:{ws};text-indent:{indent}px;width:{width}px"
        );
        assert!(dom.set_attribute(paragraph, "style", &style));
        dom.resolve_layout();
        results.push(actual_lines(&dom, paragraph));
    }
    (line_height, results)
}

fn check_paragraph(fonts: &FontRegistry, text: &str, mode: WhiteSpaceMode) {
    let (collapsed, segments) = build_segments(fonts, text, mode);
    let (ascent, descent) = metrics_for(fonts);
    let text_len = u32::try_from(collapsed.len()).unwrap_or(u32::MAX);
    for &indent in &INDENTS {
        let (line_height, actual) = actual_for_widths(&collapsed, mode, indent);
        let summary = SummarizedInline::build_summary(
            &segments,
            indent,
            line_height,
            ascent,
            descent,
            text_len,
            false,
        )
        .expect("plain text summarizes");
        for (width, (count, height)) in WIDTHS.iter().zip(actual) {
            let replayed = summary.replay_line_breaks(*width);
            assert_eq!(
                replayed.line_count as usize, count,
                "line count for {text:?} {mode:?} indent {indent} width {width}"
            );
            assert!(
                (replayed.total_height - height).abs() < 0.01,
                "height for {text:?} {mode:?} indent {indent} width {width}: \
                 {} vs {height}",
                replayed.total_height
            );
        }
    }
}

struct Lcg(u64);

impl Lcg {
    fn next(&mut self, bound: usize) -> usize {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % bound
    }
}

fn fuzz_text(seed: u64) -> String {
    const WORDS: [&str; 16] = [
        "lorem",
        "ipsum",
        "dolor",
        "sit",
        "amet",
        "consectetur",
        "a",
        "I",
        "supercalifragilisticexpialidocious",
        "example",
        "path",
        "1234567890",
        "end",
        "fi",
        "ffl",
        "word",
    ];
    let mut rng = Lcg(seed);
    let mut out = String::new();
    for _ in 0..(8 + rng.next(24)) {
        out.push_str(WORDS[rng.next(WORDS.len())]);
        match rng.next(6) {
            0 => out.push_str("  "),
            _ => out.push(' '),
        }
    }
    out.push(' ');
    out
}

#[test]
fn summary_breaks_match_layout_on_the_fidelity_page() {
    let fonts = make_font_context();
    check_paragraph(&fonts, FIDELITY_TEXT, WhiteSpaceMode::Normal);
    check_paragraph(&fonts, FIDELITY_TEXT, WhiteSpaceMode::PreWrap);
}

#[test]
fn summary_breaks_match_layout_on_fuzzed_paragraphs() {
    let fonts = make_font_context();
    for seed in 0..6u64 {
        let text = fuzz_text(0x5eed + seed);
        check_paragraph(&fonts, &text, WhiteSpaceMode::Normal);
    }
}

#[test]
fn summary_breaks_match_layout_with_hanging_spaces_and_forced_breaks() {
    let fonts = make_font_context();
    check_paragraph(&fonts, WRAP_TEXT, WhiteSpaceMode::PreWrap);
    check_paragraph(&fonts, WRAP_TEXT, WhiteSpaceMode::Normal);
    check_paragraph(&fonts, "a \n b   c \n d ", WhiteSpaceMode::PreWrap);
}

#[test]
fn a_summary_of_other_text_is_detected() {
    let fonts = make_font_context();
    let own_text = format!("{CONTROL_TEXT}{CONTROL_TEXT}");
    let other_text = "short words only ".repeat(4);
    let (own_collapsed, own_segments) = build_segments(&fonts, &own_text, WhiteSpaceMode::Normal);
    let (other_collapsed, _) = build_segments(&fonts, &other_text, WhiteSpaceMode::Normal);
    let (ascent, descent) = metrics_for(&fonts);
    let (line_height, own_actual) = actual_for_widths(&own_collapsed, WhiteSpaceMode::Normal, 0.0);
    let (_, other_actual) = actual_for_widths(&other_collapsed, WhiteSpaceMode::Normal, 0.0);
    let summary = SummarizedInline::build_summary(
        &own_segments,
        0.0,
        line_height,
        ascent,
        descent,
        u32::try_from(own_collapsed.len()).unwrap_or(u32::MAX),
        false,
    )
    .expect("plain text summarizes");

    for (width, (count, _)) in WIDTHS.iter().zip(own_actual) {
        let replayed = summary.replay_line_breaks(*width);
        assert_eq!(
            replayed.line_count as usize, count,
            "own summary differs at {width}"
        );
    }
    let mismatches = WIDTHS
        .iter()
        .zip(other_actual)
        .filter(|(width, (count, _))| {
            summary.replay_line_breaks(**width).line_count as usize != *count
        })
        .count();
    assert!(
        mismatches > 0,
        "comparing the own-text summary against the other paragraph found no difference"
    );
}

#[test]
fn quirks_and_unsafe_edges_refuse_summarization() {
    let fonts = make_font_context();
    let (_, segments) = build_segments(&fonts, FIDELITY_TEXT, WhiteSpaceMode::Normal);
    assert!(
        SummarizedInline::build_summary(&segments, 0.0, 24.0, 14.0, 4.0, 10, true).is_none(),
        "quirks mode must refuse summarization"
    );
    let mut unsafe_segments = segments.clone();
    unsafe_segments[0].unsafe_edge = true;
    assert!(
        SummarizedInline::build_summary(&unsafe_segments, 0.0, 24.0, 14.0, 4.0, 10, false)
            .is_none(),
        "unsafe break edges must refuse summarization"
    );
}
