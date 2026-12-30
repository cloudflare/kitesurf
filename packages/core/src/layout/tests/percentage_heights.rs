// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Percentage heights of grids and tables that a grid or flex container sizes.

#![cfg(test)]

use crate::test_support::query_selector_id;
use crate::DomHandle;

const GRID: &str = "display:grid;grid-template-rows:200px;width:100px";
const FLEX: &str = "display:flex;height:200px;width:100px";
const BLOCK: &str = "height:200px";

#[test]
fn percentage_heights_apply_once() {
    // Parent, box, height of the box's child, then the expected heights of the box and child.
    let cases = [
        (GRID, "display:grid;height:50%", "auto", 100.0, 100.0),
        (
            GRID,
            "display:grid;min-height:50%;align-self:start",
            "auto",
            100.0,
            100.0,
        ),
        (GRID, "display:grid;max-height:50%", "300px", 100.0, 300.0),
        (
            FLEX,
            "display:grid;height:50%;width:20px",
            "auto",
            100.0,
            100.0,
        ),
        (BLOCK, "display:grid;height:50%", "auto", 100.0, 100.0),
        (
            BLOCK,
            "display:table;min-height:50%;width:20px",
            "auto",
            100.0,
            0.0,
        ),
        (
            GRID,
            "display:table;min-height:50%;align-self:start",
            "auto",
            100.0,
            0.0,
        ),
        (
            GRID,
            "display:table;height:50%;align-self:start",
            "auto",
            100.0,
            0.0,
        ),
        (
            FLEX,
            "display:table;min-height:50%;align-self:start",
            "auto",
            100.0,
            0.0,
        ),
    ];
    let mut wrong = Vec::new();
    for (parent, style, child_height, height, child) in cases {
        let dom = DomHandle::new(
            &format!(
                "<!DOCTYPE html><style>body{{margin:0}}</style><div style=\"{parent}\">\
                 <div id=box style=\"{style}\"><div id=child style=\"height:{child_height}\"></div></div></div>"
            ),
            "https://test.example/",
        );
        dom.set_viewport(800, 600);
        dom.resolve_layout();
        let size = |id: &str| {
            dom.test_get_inline_aware_rect(query_selector_id(&dom, id))
                .3
        };
        let got = (size("#box"), size("#child"));
        if got != (height, child) {
            wrong.push(format!(
                "{parent} > {style}: {got:?}, not {:?}",
                (height, child)
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
