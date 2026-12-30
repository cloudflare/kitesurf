// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Containers that measure a child before laying it out must not double their cost per level.

use crate::DomHandle;
use std::time::{Duration, Instant};

const DEPTH: usize = 24;
/// Doubling per level needs minutes at this depth; the real cost is well under a second.
const LIMIT: Duration = Duration::from_secs(5);

fn assert_nesting_is_cheap(name: &str, css: &str) {
    let open: String = (0..DEPTH)
        .map(|level| format!("<div class={}>", if level % 2 == 0 { "v" } else { "h" }))
        .collect();
    let html = format!(
        "<!DOCTYPE html><style>{css}</style>{open}x{}",
        "</div>".repeat(DEPTH)
    );
    let dom = DomHandle::new(&html, "https://test.example/");
    dom.set_viewport(800, 600);
    let start = Instant::now();
    dom.resolve_layout();
    let elapsed = start.elapsed();
    assert!(elapsed < LIMIT, "{name}: {DEPTH} levels took {elapsed:?}");
}

#[test]
fn nested_grids_of_alternating_writing_modes_stay_cheap() {
    assert_nesting_is_cheap(
        "grid",
        "div{display:grid}.v{writing-mode:vertical-rl}.h{writing-mode:horizontal-tb}",
    );
}

#[test]
fn nested_flex_containers_of_alternating_writing_modes_stay_cheap() {
    assert_nesting_is_cheap(
        "flex",
        "div{display:flex}.v{writing-mode:vertical-rl}.h{writing-mode:horizontal-tb}",
    );
}

#[test]
fn nested_out_of_flow_grids_stay_cheap() {
    assert_nesting_is_cheap(
        "absolute",
        "div{position:absolute;display:grid;align-self:center}",
    );
}

#[test]
fn nested_table_cells_stay_cheap() {
    assert_nesting_is_cheap("table", "div{display:table-cell}");
}
