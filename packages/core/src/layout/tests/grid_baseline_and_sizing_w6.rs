// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Grid baseline propagation and track sizing edge cases:
//!   - a single baseline-aligned item supplying the grid container's first baseline,
//!   - `calc()` gutters against an indefinite container,
//!   - a spanning item over a flexible track under a min-content constraint.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

/// Border box of `selector` after layout, as `(x, y, width, height)`.
fn border_box(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    let id = query_selector_id(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let layout = doc
        .get_node(crate::blitz_node_id(id))
        .expect("node exists")
        .final_layout();
    (
        layout.location.x,
        layout.location.y,
        layout.size.width,
        layout.size.height,
    )
}

/// First-line baseline of `selector`'s inline content, measured from its border-box top edge.
fn first_line_baseline(dom: &DomHandle, selector: &str) -> f32 {
    let id = query_selector_id(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let node = doc.get_node(crate::blitz_node_id(id)).expect("node exists");
    let text = node
        .element_data()
        .and_then(|element| element.inline_layout_data())
        .expect("an inline formatting context");
    let line_baseline = text
        .layout(node.tree())
        .lines()
        .next()
        .expect("a line box")
        .metrics()
        .baseline;
    // Line metrics are relative to the line box, which starts after the border and padding.
    let layout = node.final_layout();
    layout.border.top + layout.padding.top + line_baseline
}

/// Used column tracks of `selector`, as `(start, end)` offsets from its border box.
fn column_tracks(dom: &DomHandle, selector: &str) -> Vec<(f32, f32)> {
    let id = query_selector_id(dom, selector);
    let doc = dom.doc_for_test().borrow();
    let info = doc
        .grid_track_info(crate::blitz_node_id(id))
        .expect("grid track info was captured");
    info.columns
        .positions
        .iter()
        .map(|line| (line.start, line.end))
        .collect()
}

fn column_widths(dom: &DomHandle, selector: &str) -> Vec<f32> {
    column_tracks(dom, selector)
        .iter()
        .map(|(start, end)| end - start)
        .collect()
}

#[test]
fn single_baseline_item_supplies_the_container_baseline() {
    // Both items' first baselines sit 40px below their own border-box top edge: one through
    // padding, one through a margin. Their containers must therefore export the same first
    // baseline and line up, and the margin must be counted exactly once.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; font: 16px/20px monospace; }
          .grid { display: inline-grid; align-items: baseline; }
          .padded { box-sizing: border-box; padding-top: 40px; height: 100px; }
          .margined { margin-top: 40px; }
        </style></head><body>
          <div><span id="padded" class="grid"><span class="padded">x</span></span><span id="margined" class="grid"><span class="margined">x</span></span></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (_, padded_y, _, padded_h) = border_box(&dom, "#padded");
    let (_, margined_y, _, margined_h) = border_box(&dom, "#margined");

    assert!(
        padded_h > margined_h + 20.0,
        "the two grids need different heights for the baseline comparison to mean anything \
         ({padded_h} vs {margined_h})",
    );
    assert!(
        (padded_y - margined_y).abs() < 0.5,
        "a lone baseline-aligned item must give the container its baseline: the padded grid \
         starts at y={padded_y} and the margined grid at y={margined_y}, so they are not \
         baseline aligned (a bottom-edge fallback would differ by the 40px margin)",
    );
}

#[test]
fn baseline_items_with_different_fonts_padding_and_margins_share_a_baseline() {
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 60px 60px; align-items: baseline;
                  font: 16px/20px monospace; }
          #small { padding-top: 20px; }
          #big { font: 32px/40px monospace; margin-top: 12px; }
        </style></head><body>
          <div id="grid"><div id="small">aaaa bbbb cccc</div><div id="big">dddd eeee</div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let small_baseline = border_box(&dom, "#small").1 + first_line_baseline(&dom, "#small");
    let big_baseline = border_box(&dom, "#big").1 + first_line_baseline(&dom, "#big");

    assert!(
        (small_baseline - big_baseline).abs() < 0.5,
        "baseline-aligned items with different font sizes, padding and margins must share their \
         first baseline: {small_baseline} vs {big_baseline}",
    );
}

#[test]
fn indefinite_calc_gap_keeps_its_absolute_term() {
    // `calc(20px + 5%)` against an indefinite content box keeps the 20px and drops the percentage
    // part, so the intrinsic width is 50 + 20 + 50 rather than collapsing the whole gutter to zero.
    // The used gutter then re-resolves against that definite width, as browsers do.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: inline-grid; grid-template-columns: 50px 50px; gap: calc(20px + 5%); }
        </style></head><body>
          <div id="grid"><div></div><div></div><div></div><div></div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (_, _, width, _) = border_box(&dom, "#grid");
    assert!(
        (width - 120.0).abs() < 0.5,
        "an indefinite `gap: calc(20px + 5%)` must keep its 20px term (width 120px), got {width}",
    );
}

#[test]
fn spanning_item_over_flexible_track_does_not_inflate_min_content_width() {
    // The item spans a flexible track, so its automatic minimum size is zero (CSS Grid §6.6) and
    // the used flex fraction is zero under a min-content constraint (§11.7). Only the 30px
    // inflexible track contributes to the grid's min-content width.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 1fr 30px; width: min-content; }
          #filler { width: 300px; height: 50px; }
        </style></head><body>
          <div id="grid"><div style="grid-column: 1 / span 2"><div id="filler"></div></div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let widths = column_widths(&dom, "#grid");
    assert_eq!(widths.len(), 2, "two column tracks, got {widths:?}");
    assert!(
        widths[0].abs() < 0.5,
        "the `1fr` track must stay at zero under a min-content constraint, got {widths:?}",
    );
    assert!(
        (widths[1] - 30.0).abs() < 0.5,
        "the inflexible 30px track keeps its size, got {widths:?}",
    );

    let (_, _, width, _) = border_box(&dom, "#grid");
    assert!(
        (width - 30.0).abs() < 0.5,
        "the grid's min-content width is 30px, got {width}"
    );
}

#[test]
fn definite_percentage_gap_resolves_against_the_content_box() {
    // Negative control for the indefinite-gutter fix: a plain percentage gutter against a definite
    // 200px content box is unchanged, at 10% = 20px.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; width: 200px; gap: 10%;
                  grid-template-columns: 90px 90px; grid-template-rows: 90px 90px; }
        </style></head><body>
          <div id="grid"><div></div><div></div><div></div><div></div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let tracks = column_tracks(&dom, "#grid");
    assert_eq!(tracks.len(), 2, "two column tracks, got {tracks:?}");
    assert!(
        (tracks[0].0 - 0.0).abs() < 0.5 && (tracks[0].1 - 90.0).abs() < 0.5,
        "first column is 0..90, got {tracks:?}",
    );
    assert!(
        (tracks[1].0 - 110.0).abs() < 0.5 && (tracks[1].1 - 200.0).abs() < 0.5,
        "second column is 110..200 (a 20px percentage gap), got {tracks:?}",
    );
}
