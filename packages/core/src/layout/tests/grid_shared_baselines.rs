// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Baseline groups shared across subgrids, and inline-axis baselines of grid items.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

/// Border box of `selector` after layout, as `(x, y, width, height)`.
fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

fn resolve(html: &str) -> DomHandle {
    let dom = DomHandle::new(
        &format!("<!DOCTYPE html><html><head><style>html,body{{margin:0;padding:0}}</style></head><body>{html}</body></html>"),
        "https://test.example/",
    );
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

#[track_caller]
fn assert_close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 0.05,
        "expected {expected}, got {actual}"
    );
}

const B_GRID: &str = r#"<style>
.g{display:grid;grid-template-rows:auto auto;grid-template-columns:60px 60px;place-items:baseline start;width:200px}
.a{height:10px}
.s{display:grid;grid-template-rows:subgrid;grid-row:1/3;grid-column:2}
.b{height:40px}
</style>"#;

#[test]
fn subgrid_item_without_baseline_alignment_does_not_join_the_group() {
    let dom = resolve(&format!(
        r#"{B_GRID}<div class=g id=g><div id=a class=a></div><div id=s class=s><div id=b class=b></div></div></div>"#
    ));
    let (_, g_y, _, g_h) = rect(&dom, "#g");
    let (_, a_y, _, a_h) = rect(&dom, "#a");
    let (_, b_y, _, b_h) = rect(&dom, "#b");
    assert_close(g_y, 0.0);
    assert_close(g_h, 40.0);
    assert_close(a_y, 0.0);
    assert_close(a_h, 10.0);
    assert_close(b_y, 0.0);
    assert_close(b_h, 40.0);
}

#[test]
fn subgrid_item_with_baseline_alignment_shifts_the_parent_item() {
    let dom = resolve(&format!(
        r#"{B_GRID}<style>.s{{place-items:inherit}}</style><div class=g id=g><div id=a class=a></div><div id=s class=s><div id=b class=b></div></div></div>"#
    ));
    let (_, _, _, g_h) = rect(&dom, "#g");
    let (_, a_y, _, a_h) = rect(&dom, "#a");
    let (_, b_y, _, b_h) = rect(&dom, "#b");
    assert_close(g_h, 40.0);
    assert_close(a_y, 30.0);
    assert_close(a_h, 10.0);
    assert_close(b_y, 0.0);
    assert_close(b_h, 40.0);
}

#[test]
fn nested_subgrid_first_and_last_baseline_groups_are_separate() {
    let dom = resolve(
        r#"<style>
.g{display:grid;grid-template-rows:auto auto;grid-template-columns:60px 60px 60px;place-items:baseline start;width:300px}
.a{height:10px}
.s{display:grid;grid-template-rows:subgrid;grid-row:1/3;grid-column:2;place-items:inherit}
.b{height:40px;align-self:last baseline}
.n{display:grid;grid-template-rows:subgrid;grid-row:1/3;grid-column:3;place-items:inherit}
.c{display:grid;grid-template-rows:subgrid;grid-row:1/3;place-items:inherit}
.d{height:25px}
</style><div class=g id=g>
  <div id=a class=a></div>
  <div id=s class=s><div id=b class=b></div></div>
  <div id=n class=n><div id=c class=c><div id=d class=d></div></div></div>
</div>"#,
    );
    let (_, _, _, g_h) = rect(&dom, "#g");
    let (_, a_y, _, _) = rect(&dom, "#a");
    let (_, d_y, _, d_h) = rect(&dom, "#d");
    let (_, b_y, _, b_h) = rect(&dom, "#b");
    assert_close(g_h, 40.0);
    assert_close(a_y, 15.0);
    assert_close(d_y, 0.0);
    assert_close(d_h, 25.0);
    assert_close(b_y, 0.0);
    assert_close(b_h, 40.0);
}

const C_GRID: &str = r#"<style>
.g{display:inline-grid;justify-items:baseline;justify-content:start;width:200px;grid-template-columns:auto auto}
.v{writing-mode:vertical-lr}
</style>"#;

#[test]
fn orthogonal_item_uses_its_own_block_axis_baseline() {
    let dom = resolve(&format!(
        r#"{C_GRID}
<div class=g id=g1><div id=a style="grid-column:1;width:30px;height:20px;font:10px/1 monospace">X</div><div id=b class=v style="grid-column:1;grid-row:2;width:30px;height:20px;font:10px/1 monospace">X</div></div>
<div class=g id=g2><div id=c class=v style="grid-column:1;width:30px;height:20px;font:10px/1 monospace">X</div><div id=d class=v style="grid-column:1;grid-row:2;width:30px;height:20px;font:20px/1 monospace">X</div></div>
<div class=g id=g3><div id=e style="grid-column:1;width:30px;height:20px"></div><div id=f class=v style="grid-column:1;grid-row:2;width:30px;height:20px;font:10px/1 monospace">X</div></div>"#
    ));
    let (g1_x, _, _, _) = rect(&dom, "#g1");
    let (g2_x, _, _, _) = rect(&dom, "#g2");
    let (g3_x, _, _, _) = rect(&dom, "#g3");
    assert_close(rect(&dom, "#a").0 - g1_x, 5.0);
    assert_close(rect(&dom, "#b").0 - g1_x, 0.0);
    assert_close(rect(&dom, "#c").0 - g2_x, 5.0);
    assert_close(rect(&dom, "#d").0 - g2_x, 0.0);
    assert_close(rect(&dom, "#e").0 - g3_x, 5.0);
    assert_close(rect(&dom, "#f").0 - g3_x, 0.0);
}

#[test]
fn orthogonal_item_padding_counts_on_the_block_start_side_only() {
    let dom = resolve(&format!(
        r#"{C_GRID}
<div class=g id=g1><div id=a style="grid-column:1;width:30px;height:20px;font:10px/1 monospace;padding-left:7px">X</div><div id=b class=v style="grid-column:1;grid-row:2;width:30px;height:20px;font:10px/1 monospace;padding-top:9px">X</div></div>
<div class=g id=g2><div id=c class=v style="grid-column:1;width:30px;height:20px;font:10px/1 monospace;padding-left:9px">X</div><div id=d class=v style="grid-column:1;grid-row:2;width:30px;height:20px;font:10px/1 monospace">X</div></div>"#
    ));
    let (g1_x, _, _, _) = rect(&dom, "#g1");
    let (g2_x, _, _, _) = rect(&dom, "#g2");
    assert_close(rect(&dom, "#a").0 - g1_x, 5.0);
    assert_close(rect(&dom, "#b").0 - g1_x, 0.0);
    assert_close(rect(&dom, "#c").0 - g2_x, 0.0);
    assert_close(rect(&dom, "#d").0 - g2_x, 9.0);
}

#[test]
fn inline_baseline_group_grows_the_auto_column() {
    let dom = resolve(
        r#"<style>
.g{display:inline-grid;justify-items:baseline;align-items:start;justify-content:start}
.g > div{writing-mode:vertical-lr;height:20px}
</style>
<div class=g id=g1><div id=a style="width:40px"></div><div id=b style="width:20px;font:20px/1 monospace">X</div></div>
<div class=g id=g2><div id=c style="width:40px;padding-left:10px"></div><div id=d style="width:20px;font:20px/1 monospace">X</div></div>"#,
    );
    let (g1_x, _, g1_w, _) = rect(&dom, "#g1");
    let (g2_x, _, g2_w, _) = rect(&dom, "#g2");
    assert_close(g1_w, 50.0);
    assert_close(rect(&dom, "#a").0 - g1_x, 10.0);
    assert_close(rect(&dom, "#b").0 - g1_x, 0.0);
    assert_close(g2_w, 60.0);
    assert_close(rect(&dom, "#c").0 - g2_x, 10.0);
    assert_close(rect(&dom, "#d").0 - g2_x, 0.0);
}

#[test]
fn vertical_grid_synthesizes_the_inline_baseline_at_the_border_box_center() {
    let dom = resolve(
        r#"<style>
.g{display:inline-grid;writing-mode:vertical-lr;justify-items:baseline;align-items:start;justify-content:start;font-size:0}
.i{width:20px}
.g > .i > span{display:inline-block;width:4px;height:20px}
</style>
<div class=g id=g>
  <div class=i id=a style="height:40px;padding-top:0px"><span></span></div>
  <div class=i id=b style="height:60px;padding-top:10px"><span></span></div>
</div>"#,
    );
    let (_, _, _, g_h) = rect(&dom, "#g");
    let (_, a_y, _, _) = rect(&dom, "#a");
    let (_, b_y, _, _) = rect(&dom, "#b");
    assert_close(g_h, 70.0);
    assert_close(a_y, 15.0);
    assert_close(b_y, 0.0);
}

#[test]
fn relayout_after_growing_a_parent_item_matches_a_fresh_page() {
    let page = |tall: &str| {
        format!(
            r#"<style>
.g{{display:grid;grid-template-rows:auto auto;grid-template-columns:60px 60px;place-items:baseline start;width:200px}}
.a{{height:10px}}
.s{{display:grid;grid-template-rows:subgrid;grid-row:1/3;grid-column:2;place-items:inherit}}
.b{{height:{tall}}}
</style><div class=g id=g><div id=a class=a></div><div id=s class=s><div id=b class=b></div></div></div>"#
        )
    };
    let dom = resolve(&page("40px"));
    let (_, before, _, _) = rect(&dom, "#a");
    let b_id = query_selector_id(&dom, "#b");
    assert!(
        dom.set_attribute(b_id, "style", "height:80px"),
        "the tall item's style must change"
    );
    dom.resolve_layout();
    let selectors = ["#g", "#a", "#s", "#b"];
    let incremental: Vec<(f32, f32, f32, f32)> = selectors.iter().map(|s| rect(&dom, s)).collect();
    let fresh = resolve(&page("80px"));
    let expected: Vec<(f32, f32, f32, f32)> = selectors.iter().map(|s| rect(&fresh, s)).collect();
    let (_, after, _, _) = rect(&dom, "#a");
    assert!(
        after > before,
        "control: growing the tall item must push the parent item down ({before} -> {after})"
    );
    assert_eq!(
        incremental, expected,
        "incremental layout must match a fresh page of the final markup"
    );
}

/// Items share a baseline when they start from the same side of the column, whatever their
/// writing mode. The others measure theirs from the opposite edge of the column.
#[test]
fn inline_baselines_group_by_the_side_an_item_starts_from() {
    const CASES: [(&str, &str, &str, &str, &str, f32, f32); 12] = [
        ("ltr", "horizontal-tb", "", "vertical-lr", "X", 14.0, 4.0),
        ("ltr", "horizontal-tb", "X", "vertical-rl", "X", 0.0, 77.0),
        ("ltr", "vertical-lr", "X", "vertical-lr", "X", 9.0, 4.0),
        ("ltr", "vertical-lr", "X", "vertical-rl", "X", 0.0, 77.0),
        ("ltr", "vertical-rl", "X", "vertical-rl", "X", 62.0, 77.0),
        ("ltr", "vertical-rl", "", "vertical-rl", "X", 70.0, 60.0),
        ("ltr", "vertical-rl", "", "vertical-rl", "", 70.0, 70.0),
        ("rtl", "horizontal-tb", "", "vertical-rl", "X", 70.0, 60.0),
        ("rtl", "horizontal-tb", "", "vertical-lr", "X", 70.0, 4.0),
        ("rtl", "vertical-rl", "X", "horizontal-tb", "", 52.0, 77.0),
        ("rtl", "vertical-lr", "", "vertical-lr", "X", 14.0, 4.0),
        ("rtl", "vertical-lr", "X", "vertical-rl", "X", 0.0, 77.0),
    ];
    for (dir, a_mode, a_text, b_mode, b_text, a_x, b_x) in CASES {
        let dom = resolve(&format!(
            r#"<div id=g style="display:grid;direction:{dir};width:100px;grid-template-columns:100px;justify-items:baseline;font:10px/1 monospace">
<div id=a style="writing-mode:{a_mode};width:30px;height:20px">{a_text}</div><div id=b style="writing-mode:{b_mode};grid-row:2;width:20px;height:20px;font-size:20px;margin:0 3px 0 4px">{b_text}</div></div>"#
        ));
        let got = (rect(&dom, "#a").0, rect(&dom, "#b").0);
        assert!(
            (got.0 - a_x).abs() < 0.05 && (got.1 - b_x).abs() < 0.05,
            "{dir} {a_mode} {a_text:?} + {b_mode} {b_text:?}: expected {:?}, got {got:?}",
            (a_x, b_x)
        );
    }
}

#[test]
fn a_baseline_group_widens_the_column_and_not_its_items() {
    let dom = resolve(
        r#"<style>body{margin:0}.g{display:grid;width:100px;grid-auto-rows:20px;justify-content:start;justify-items:baseline}</style>
<div class=g><div style="width:40px"></div><div id=b style="grid-row:2;height:10px"></div><div id=c style="grid-row:3;width:10px;height:10px;grid-column:2"></div></div>"#,
    );
    let (b_x, _, b_w, b_h) = rect(&dom, "#b");
    assert_close(b_x, 0.0);
    assert_close(b_w, 0.0);
    assert_close(b_h, 10.0);
    assert_close(rect(&dom, "#c").0, 40.0);
}
