// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS 2.1 §8.3.1 and §17.4: a block-level `display: table` establishes a block formatting
//! context for its contents, so its children's margins never collapse through it. Its *own*
//! outer top and bottom margins are ordinary block-level margins and do collapse with the
//! margins of adjacent siblings in the parent's formatting context.

#![cfg(test)]

use crate::{test_support::query_selector_id, DomHandle};

fn laid_out(html: &str) -> DomHandle {
    let dom = DomHandle::new(html, "https://test.example/");
    dom.set_viewport(800, 600);
    dom.resolve_layout();
    dom
}

fn rect(dom: &DomHandle, selector: &str) -> (f32, f32, f32, f32) {
    dom.test_get_inline_aware_rect(query_selector_id(dom, selector))
}

#[test]
fn consecutive_tables_collapse_their_adjacent_vertical_margins() {
    let dom = laid_out(
        r#"<!DOCTYPE html><style>
          body { margin: 0; }
          table { border-spacing: 0; height: 20px; margin: 20px 0; width: 40px; }
          td { padding: 0; }
        </style>
        <table id="first"><tr><td></td></tr></table>
        <table id="second"><tr><td></td></tr></table>"#,
    );
    let (_, first_top, _, first_height) = rect(&dom, "#first");
    let (_, second_top, _, _) = rect(&dom, "#second");

    // The first table's top margin collapses with the body's, so it starts at 20. The tables'
    // adjacent 20px margins collapse to a single 20px gap rather than adding to 40px.
    assert_eq!(first_top, 20.0, "first table's top margin");
    assert_eq!(
        second_top - (first_top + first_height),
        20.0,
        "adjacent table margins must collapse to one 20px gap"
    );
}

#[test]
fn an_inline_table_keeps_its_vertical_margins() {
    let dom = laid_out(
        r#"<!DOCTYPE html><style>
          body { margin: 0; font: 20px/1 monospace; }
          #wrapper { width: 40px; }
          .inline-table {
            display: inline-table; border-spacing: 0; margin: 20px 0;
            height: 20px; width: 40px;
          }
          .cell { display: table-cell; padding: 0; }
        </style>
        <div id="wrapper"><span id="first" class="inline-table"><span class="cell"></span></span><span id="second" class="inline-table"><span class="cell"></span></span></div>"#,
    );
    let (_, first_top, _, first_height) = rect(&dom, "#first");
    let (_, second_top, _, _) = rect(&dom, "#second");

    // An inline-table is atomic inline-level: the 40px wrapper forces one per line, and the
    // vertical margins do not collapse with the adjacent inline-table's, so the second sits a
    // full two margins below the first.
    assert_eq!(
        second_top - (first_top + first_height),
        40.0,
        "inline-table margins must not collapse"
    );
}

#[test]
fn an_empty_table_does_not_collapse_margins_through_it() {
    let dom = laid_out(
        r#"<!DOCTYPE html><style>
          body { margin: 0; }
          #above, #below { height: 10px; width: 40px; }
          #empty { display: table; border-spacing: 0; margin: 20px 0; width: 40px; }
          #row { display: table-row; }
          #cell { display: table-cell; padding: 0; }
        </style>
        <div id="above"></div>
        <div id="empty"><div id="row"><div id="cell"></div></div></div>
        <div id="below"></div>"#,
    );
    let (_, above_top, _, above_height) = rect(&dom, "#above");
    let (_, empty_top, _, empty_height) = rect(&dom, "#empty");
    let (_, below_top, _, _) = rect(&dom, "#below");

    // A table establishes a formatting context, so its margins cannot collapse through it even
    // when it has no content height: the 20px top and bottom margins both take space around the
    // zero-height table instead of collapsing into the margins of the blocks on either side.
    assert_eq!(empty_height, 0.0, "empty table has no content height");
    assert_eq!(empty_top - (above_top + above_height), 20.0);
    assert_eq!(below_top - (empty_top + empty_height), 20.0);
}

#[test]
fn a_table_shrink_wraps_instead_of_stretching_to_its_container() {
    let dom = laid_out(
        r#"<!DOCTYPE html><style>
          body { margin: 0; }
          #table { display: table; border-spacing: 0; margin: 20px 0; }
          #cell { display: table-cell; width: 40px; height: 20px; padding: 0; }
        </style>
        <div style="width: 400px"><div id="table"><div id="cell"></div></div></div>"#,
    );
    let (_, _, table_width, _) = rect(&dom, "#table");

    assert_eq!(
        table_width, 40.0,
        "table resolves its own fit-content width"
    );
}
