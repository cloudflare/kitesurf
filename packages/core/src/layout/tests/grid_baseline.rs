// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Grid baseline-sharing groups, inline-axis baseline alignment, and
//! out-of-flow replaced sizing. Block-axis groups split by writing-mode
//! compatibility, `justify-items: baseline` aligns inline-start edges, and an
//! abspos replaced box keeps its intrinsic size in a narrower grid area.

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
    let layout = node.final_layout();
    layout.border.top + layout.padding.top + line_baseline
}

/// An 8x16 opaque raster image, used to give an `<img>` an intrinsic size without a CSS size.
const IMG_8X16: &str = "data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAgAAAAQCAIAAACk6KkqAAAAI0lEQVQY02NkYPjPgACMcBYTAw4wOCVY/jc0InxRzzBU/QEAksADovuGu4QAAAAASUVORK5CYII=";

#[test]
fn parallel_items_still_share_a_row_baseline() {
    // Positive control for the baseline-sharing split: two horizontal-tb items in one row must
    // still align their first baselines, including through different padding, fonts and margins.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 100px 100px; align-items: baseline;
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
        "parallel items must share their row baseline: {small_baseline} vs {big_baseline}",
    );
}

#[test]
fn orthogonal_item_does_not_join_the_parallel_baseline_group() {
    // The orthogonal (vertical-lr) item has no baseline parallel to the row's block axis, so it
    // forms its own group and is start-aligned. If it were pooled with the parallel items it
    // would be pushed down by their much larger text baseline.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 100px 100px 100px;
                  grid-template-rows: 100px; align-items: baseline; }
          #parallel { font: 40px/1 monospace; padding-top: 20px; }
          #orthogonal { writing-mode: vertical-lr; width: 20px; height: 20px; }
          #empty { width: 20px; height: 5px; }
        </style></head><body>
          <div id="grid"><div id="parallel">X</div><div id="orthogonal"></div><div id="empty"></div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (_, parallel_y, _, _) = border_box(&dom, "#parallel");
    let (_, orthogonal_y, _, _) = border_box(&dom, "#orthogonal");
    let (_, empty_y, _, _) = border_box(&dom, "#empty");

    assert!(
        parallel_y.abs() < 0.5,
        "the parallel item starts the row, got y={parallel_y}"
    );
    assert!(
        orthogonal_y.abs() < 0.5,
        "the orthogonal item must be start-aligned in its own baseline group, got y={orthogonal_y}",
    );
    assert!(
        empty_y > 10.0,
        "the parallel empty box must still be pushed down by the row's text baseline, got y={empty_y}",
    );
}

/// The row markup for the synthesized-baseline tests below: two `vertical-lr` items in one row,
/// both baseline-aligned along the row's (horizontal) block axis.
fn orthogonal_pair(short_margin_top: f32, tall_margin_top: f32) -> DomHandle {
    DomHandle::new(
        &format!(
            r##"<!DOCTYPE html><html><head><style>
              body {{ margin: 0; }}
              #grid {{ display: grid; grid-template-columns: 40px 40px;
                       grid-template-rows: 200px; align-items: baseline; }}
              .item {{ writing-mode: vertical-lr; width: 20px; }}
              #short {{ height: 30px; margin-top: {short_margin_top}px; }}
              #tall {{ height: 100px; margin-top: {tall_margin_top}px; }}
            </style></head><body>
              <div id="grid"><div id="short" class="item"></div><div id="tall" class="item"></div></div>
            </body></html>"##
        ),
        "https://test.example/",
    )
}

#[test]
fn orthogonal_items_align_on_their_border_box_end_edge() {
    // Neither item has a baseline parallel to the row's block axis, so each synthesizes one from
    // the end edge of its border box. That is the rule this engine's inline layout applies to the
    // same boxes (see `orthogonal_items_match_their_inline_block_reference`), so the row aligns
    // the two bottoms and the 30px item is pushed 70px down.
    let dom = orthogonal_pair(0.0, 0.0);
    dom.resolve_layout();

    let (_, short_y, _, short_h) = border_box(&dom, "#short");
    let (_, tall_y, _, tall_h) = border_box(&dom, "#tall");
    assert!(
        (short_y + short_h - 100.0).abs() < 0.5 && (tall_y + tall_h - 100.0).abs() < 0.5,
        "both orthogonal items' bottoms must land on the shared baseline at 100px, \
         got {short_y}+{short_h} and {tall_y}+{tall_h}",
    );
    assert!(
        (short_y - 70.0).abs() < 0.5,
        "the 30px item is shimmed down to the shared baseline, got y={short_y}"
    );
}

#[test]
fn orthogonal_item_synthesized_baseline_counts_its_top_margin() {
    // The baseline's offset from the margin box is the top margin plus the border-box end edge,
    // so a 12px top margin on the tall item moves the whole group's baseline 12px down: both
    // bottoms meet at 112px rather than 100px.
    let dom = orthogonal_pair(0.0, 12.0);
    dom.resolve_layout();

    let (_, short_y, _, short_h) = border_box(&dom, "#short");
    let (_, tall_y, _, tall_h) = border_box(&dom, "#tall");
    assert!(
        (short_y - 82.0).abs() < 0.5,
        "the unmargined item is shimmed down by the 12px margin, got y={short_y}"
    );
    assert!(
        (tall_y - 12.0).abs() < 0.5,
        "the margined item keeps its 12px margin above the baseline, got y={tall_y}"
    );
    assert!(
        (short_y + short_h - 112.0).abs() < 0.5 && (tall_y + tall_h - 112.0).abs() < 0.5,
        "both bottoms land on the shared baseline at 112px, got {short_y}+{short_h} and {tall_y}+{tall_h}",
    );
}

#[test]
fn orthogonal_items_match_their_inline_block_reference() {
    // The `grid-self-baseline-horiz-003` shape: every item in the row is a `vertical-lr` text box
    // of a different size. That reftest's reference lays the same boxes out as inline-blocks in a
    // plain block, so the grid must end up with the same baseline. Regressing to start-edge
    // synthesis lifted every item to the row start, tens of pixels above the reference.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 60px 60px 60px;
                  grid-template-rows: 200px; align-items: baseline; }
          #line { width: 400px; height: 200px; }
          .item { writing-mode: vertical-lr; font-family: monospace; line-height: 1;
                  border-width: 2px 5px 3px 4px; border-style: solid;
                  padding: 6px 3px 7px 8px; margin: 10px 6px 4px 12px; }
          #line .item { display: inline-block; margin-bottom: 0; }
        </style></head><body>
          <div id="grid">
            <div id="g1" class="item" style="font-size: 16px">E</div>
            <div id="g2" class="item" style="font-size: 32px">E</div>
            <div id="g3" class="item" style="font-size: 48px">E</div>
          </div>
          <div id="line">
            <div id="l1" class="item" style="font-size: 16px">E</div>
            <div id="l2" class="item" style="font-size: 32px">E</div>
            <div id="l3" class="item" style="font-size: 48px">E</div>
          </div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let bottom = |id: &str| {
        let (_, y, _, h) = border_box(&dom, id);
        y + h
    };
    let grid_bottom = bottom("#g1");
    let line_bottom = bottom("#l1");
    for id in ["#g2", "#g3"] {
        assert!(
            (bottom(id) - grid_bottom).abs() < 0.5,
            "every grid item must share the row baseline, got {grid_bottom} and {}",
            bottom(id)
        );
    }
    for id in ["#l2", "#l3"] {
        assert!(
            (bottom(id) - line_bottom).abs() < 0.5,
            "every reference item must share the line baseline, got {line_bottom} and {}",
            bottom(id)
        );
    }
    // The two paths round the text advance differently by up to a pixel.
    assert!(
        (grid_bottom - line_bottom).abs() < 1.5,
        "the grid's row baseline must match the inline-block reference's ({grid_bottom} vs {line_bottom})",
    );
}

#[test]
fn orthogonal_items_are_unchanged_by_start_alignment() {
    // Negative control: without baseline alignment the two orthogonal items are plain
    // start-aligned, so the synthesized baseline must not move them.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 40px 40px;
                  grid-template-rows: 200px; align-items: start; }
          .item { writing-mode: vertical-lr; width: 20px; }
          #short { height: 30px; }
          #tall { height: 100px; }
        </style></head><body>
          <div id="grid"><div id="short" class="item"></div><div id="tall" class="item"></div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (_, short_y, _, _) = border_box(&dom, "#short");
    let (_, tall_y, _, _) = border_box(&dom, "#tall");
    assert!(
        short_y.abs() < 0.5,
        "start alignment leaves the short item at the row start, got y={short_y}"
    );
    assert!(
        tall_y.abs() < 0.5,
        "start alignment leaves the tall item at the row start, got y={tall_y}"
    );
}

#[test]
fn inline_axis_baseline_aligns_content_edges() {
    // Both items are in the same column. `justify-items: baseline` aligns their inline-start
    // content edges, so the unpadded item is shifted right by the padded item's 20px padding.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 200px; justify-items: baseline;
                  font: 16px/20px monospace; }
          #padded { padding-left: 20px; }
        </style></head><body>
          <div id="grid"><div id="padded">aa</div><div id="plain">bb</div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (padded_x, _, _, _) = border_box(&dom, "#padded");
    let (plain_x, _, _, _) = border_box(&dom, "#plain");

    assert!(
        padded_x.abs() < 0.5,
        "the padded item stays at the column start, got x={padded_x}"
    );
    assert!(
        (plain_x - 20.0).abs() < 0.5,
        "the unpadded item must be shifted by the padded item's 20px baseline, got x={plain_x}",
    );
}

#[test]
fn non_baseline_justify_items_is_unchanged() {
    // Negative control: `justify-items: start` must not apply the inline baseline shim.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { display: grid; grid-template-columns: 200px; justify-items: start;
                  font: 16px/20px monospace; }
          #padded { padding-left: 20px; }
        </style></head><body>
          <div id="grid"><div id="padded">aa</div><div id="plain">bb</div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (padded_x, _, _, _) = border_box(&dom, "#padded");
    let (plain_x, _, _, _) = border_box(&dom, "#plain");

    assert!(
        padded_x.abs() < 0.5,
        "the padded item stays at the column start, got x={padded_x}"
    );
    assert!(
        plain_x.abs() < 0.5,
        "without baseline alignment the unpadded item stays at the column start, got x={plain_x}",
    );
}

#[test]
fn abspos_replaced_in_a_small_grid_area_keeps_its_intrinsic_size() {
    // The 2x2 grid area is the img's containing block. Its auto width must stay at the 8px
    // intrinsic width rather than shrinking into the narrower area (CSS Position 3 §3.5.3).
    let dom = DomHandle::new(
        &format!(
            r##"<!DOCTYPE html><html><head><style>
              body {{ margin: 0; }}
              #grid {{ position: relative; display: grid; width: 20px; height: 20px;
                       grid-template-columns: 10px 2px; grid-template-rows: 10px 2px; }}
              #t {{ position: absolute; grid-area: 2 / 2 / 3 / 3; }}
            </style></head><body>
              <div id="grid"><img id="t" src="{IMG_8X16}"></div>
            </body></html>"##
        ),
        "https://test.example/",
    );
    // The first resolve drains the data: URL, the second lays the loaded image out.
    dom.resolve_layout();
    dom.resolve_layout();

    let (x, y, w, h) = border_box(&dom, "#t");
    assert!(
        (w - 8.0).abs() < 0.5 && (h - 16.0).abs() < 0.5,
        "the abspos img keeps its 8x16 intrinsic size in a 2x2 area, got {w}x{h}",
    );
    assert!(
        (x - 10.0).abs() < 0.5 && (y - 10.0).abs() < 0.5,
        "the abspos img starts at its grid area origin (10,10), got ({x},{y})",
    );
}

#[test]
fn abspos_replaced_in_a_large_grid_area_keeps_its_intrinsic_size() {
    // Positive control: an area wider than the image already produced the intrinsic size.
    let dom = DomHandle::new(
        &format!(
            r##"<!DOCTYPE html><html><head><style>
              body {{ margin: 0; }}
              #grid {{ position: relative; display: grid; width: 40px; height: 40px;
                       grid-template-columns: 10px 30px; grid-template-rows: 10px 30px; }}
              #t {{ position: absolute; grid-area: 2 / 2 / 3 / 3; }}
            </style></head><body>
              <div id="grid"><img id="t" src="{IMG_8X16}"></div>
            </body></html>"##
        ),
        "https://test.example/",
    );
    dom.resolve_layout();
    dom.resolve_layout();

    let (x, y, w, h) = border_box(&dom, "#t");
    assert!(
        (w - 8.0).abs() < 0.5 && (h - 16.0).abs() < 0.5,
        "the abspos img keeps its 8x16 intrinsic size in a 30x30 area, got {w}x{h}",
    );
    assert!(
        (x - 10.0).abs() < 0.5 && (y - 10.0).abs() < 0.5,
        "the abspos img starts at its grid area origin (10,10), got ({x},{y})",
    );
}

#[test]
fn abspos_non_replaced_in_a_small_grid_area_resolves_percentages() {
    // Negative control: a non-replaced abspos box still resolves percentages against the grid
    // area and is not affected by the replaced-element intrinsic-size rule.
    let dom = DomHandle::new(
        r##"<!DOCTYPE html><html><head><style>
          body { margin: 0; }
          #grid { position: relative; display: grid; width: 20px; height: 20px;
                  grid-template-columns: 10px 2px; grid-template-rows: 10px 2px; }
          #t { position: absolute; grid-area: 2 / 2 / 3 / 3; width: 50%; height: 50%; }
        </style></head><body>
          <div id="grid"><div id="t"></div></div>
        </body></html>"##,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (x, y, w, h) = border_box(&dom, "#t");
    assert!(
        (w - 1.0).abs() < 0.5 && (h - 1.0).abs() < 0.5,
        "50% of the 2x2 grid area is 1x1, got {w}x{h}",
    );
    assert!(
        (x - 10.0).abs() < 0.5 && (y - 10.0).abs() < 0.5,
        "the abspos div starts at its grid area origin (10,10), got ({x},{y})",
    );
}

#[test]
fn abspos_grid_children_keep_the_static_area_on_an_auto_axis() {
    let dom = DomHandle::new(
        r#"<!DOCTYPE html><style>
          body { margin: 0 }
          #grid { position: relative; display: grid; width: 80px; height: 80px;
                  grid: 40px 40px / 40px 40px; padding: 6px 10px 14px 2px;
                  border: solid; border-width: 5px 2px 3px 4px }
          #grid > div { position: absolute; width: 10px; height: 10px }
          #column { grid-column: 2 / 3 }
          #row { grid-row: 2 / 3 }
        </style><div id="grid"><div id="column"></div><div id="row"></div></div>"#,
        "https://test.example/",
    );
    dom.resolve_layout();

    let (column_x, column_y, _, _) = border_box(&dom, "#column");
    let (row_x, row_y, _, _) = border_box(&dom, "#row");
    assert_eq!((column_x, column_y), (46.0, 11.0));
    assert_eq!((row_x, row_y), (6.0, 51.0));
}
