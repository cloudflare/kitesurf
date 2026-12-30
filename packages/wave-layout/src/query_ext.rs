// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Additional hit-test, caret, inline geometry, transform, scroll, and sticky queries.

mod caret_point;
pub(crate) mod hit_test;
mod inline_geometry;
mod observer;
mod scroll;
mod sticky;
mod transform;

pub(crate) use caret_point::{caret_from_point, caret_on_line, has_vertical_lines, text_runs};
pub(crate) use hit_test::hit_candidates;
pub use hit_test::fragments_with_lines_for;
pub use inline_geometry::{inline_line_rects, text_node_rect};
pub use observer::resize_observer_boxes;
pub use scroll::scroll_excess_from_metrics;
pub use sticky::{sticky_nodes, sticky_resolved_insets, sticky_shift_for_node};
pub use transform::{composed_transform, doc_position, node_y_ranges, viewport_transform};

#[cfg(test)]
mod tests;
