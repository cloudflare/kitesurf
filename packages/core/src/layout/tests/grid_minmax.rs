#![cfg(test)]
// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use wave_layout::fragment::FragmentPayload;

use crate::DomHandle;

fn used_columns(html: &str) -> Vec<f32> {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.resolve_layout();
    let doc = dom.doc_for_test().borrow();
    let tree = doc.layout.fragments();
    let Some(root) = tree.root() else {
        return Vec::new();
    };
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        if let FragmentPayload::Grid(index) = fragment.payload() {
            if let Some(info) = tree.grid_info(index) {
                return info.col_sizes.clone();
            }
        }
        stack.extend(tree.children(id));
    }
    Vec::new()
}

#[test]
fn minmax_auto_zero_floors_to_min_content() {
    let sizes = used_columns(
        r##"<!DOCTYPE html><style>
          .grid { display: grid; grid-template-columns: minmax(auto, 0px); width: 300px; }
          .item { width: 30px; height: 10px; }
        </style><div class="grid"><div class="item"></div></div>"##,
    );
    assert!(!sizes.is_empty(), "no grid track info captured");
    assert!(
        (sizes[0] - 30.0).abs() < 1.0,
        "minmax(auto, 0px) should floor max to min-content (30px), got {:?}",
        sizes
    );
}

#[test]
fn minmax_min_content_small_fixed_max_floors() {
    let sizes = used_columns(
        r##"<!DOCTYPE html><style>
          .grid { display: grid; grid-template-columns: minmax(min-content, 2px); width: 300px; }
          .item { width: 30px; height: 10px; }
        </style><div class="grid"><div class="item"></div></div>"##,
    );
    assert!(!sizes.is_empty(), "no grid track info captured");
    assert!(
        (sizes[0] - 30.0).abs() < 1.0,
        "minmax(min-content, 2px) should floor max to min-content (30px), got {:?}",
        sizes
    );
}

#[test]
fn min_content_keeps_nowrap_together_after_a_leading_inline_box() {
    let sizes = used_columns(
        r##"<!DOCTYPE html><style>
          .grid { display: grid; grid-template-columns: minmax(min-content, 2px); width: 300px; font: 16px/20px sans-serif; }
          .item { white-space: nowrap; }
          .box { display: inline-block; width: 10px; height: 8px; }
        </style><div class="grid"><div class="item"><span class="box"></span>x</div></div>"##,
    );
    assert!(!sizes.is_empty(), "no grid track info captured");
    assert!(
        sizes[0] > 15.0,
        "min-content should include the no-wrap box and text, got {:?}",
        sizes
    );
}

#[test]
fn spanning_item_overflows_capped_tracks_into_other_spanned_tracks() {
    // The 50px min-content contribution grows both tracks to 25px. The rest of the 90px
    // max-content contribution belongs to the max-content minimum alone, past its 30px limit.
    let sizes = used_columns(
        r##"<!DOCTYPE html><style>
          .grid { display: grid; grid-template-columns: min-content minmax(max-content, 30px); width: 300px; }
          .item { grid-column: 1 / span 2; display: flex; flex-wrap: wrap; }
          .a { width: 40px; height: 10px; }
          .b { width: 50px; height: 10px; }
        </style><div class="grid"><div class="item"><div class="a"></div><div class="b"></div></div></div>"##,
    );
    assert_eq!(sizes, vec![25.0, 65.0]);
}

#[test]
fn empty_item_caps_its_track_for_later_spanning_items() {
    // The empty item sets the first column's growth limit to zero, so the second one takes the
    // 20px that are left. With both at their limits, neither has room before the other.
    let sizes = used_columns(
        r##"<!DOCTYPE html><style>
          .grid { display: grid; grid-template-columns: min-content minmax(20px, min-content); width: 300px; }
          .span { grid-column: 1 / span 2; width: 40px; height: 10px; }
          .empty { grid-column: 1; grid-row: 2; }
        </style><div class="grid"><div class="span"></div><div class="empty"></div></div>"##,
    );
    assert_eq!(sizes, vec![20.0, 20.0]);
}
