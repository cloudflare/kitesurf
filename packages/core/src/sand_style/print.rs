// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Print page boxes read from Sand's `@page` rules.

use wave_dom::Document;

/// The box of the first page from Sand's `@page` rules, with the later pages if any select them.
pub(crate) fn compute_page_box(dom: &Document) -> String {
    let html = dom
        .children(dom.root())
        .into_iter()
        .find(|&node| dom.element(node).is_some());
    let is_ltr = html
        .and_then(|html| dom.style_id(html))
        .map_or(true, |style| {
            let styles = dom.styles();
            !wave_paint::sand_style::interaction::direction_is_rtl(&styles.pool, style)
        });
    let index = dom.rule_index();
    wave_layout::sand_style::print::compute_page_box(&index, is_ltr)
}
