// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Twins of the font readers in `wave_doc/font_needs.rs` and `wave_doc/font_demand.rs`.

use html5ever::local_name;
use sand::cascade::DocumentStyles;
use sand::computed::{StyleId, StylePool};
use sand::selectors::PseudoElement;
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId};
use wave_layout::sand_style::font_demand::{for_pseudo_text, is_display_none};

/// The node or one of its ancestors has `display: none`.
pub(crate) const NO_BOX: u8 = 1;
/// The node or one of its ancestors is an element whose text is never shown.
pub(crate) const NO_TEXT: u8 = 1 << 1;

/// Twin of `font_demand::shows_text_element`, which the look over the page skips.
pub(crate) fn shows_text_element(dom: &Document, el: &ElementData) -> bool {
    if !el.ns().is_html() {
        return true;
    }
    let name = dom.tag_name(el);
    !(*name == local_name!("script")
        || *name == local_name!("style")
        || *name == local_name!("noscript")
        || *name == local_name!("template")
        || *name == local_name!("title")
        || *name == local_name!("head"))
}

/// Twin of `font_demand::hidden_by_itself`.
pub(crate) fn hidden_by_itself(dom: &Document, styles: &DocumentStyles, id: NodeId) -> u8 {
    let Some(el) = dom.element(id) else {
        return 0;
    };
    let no_box = is_display_none(&styles.pool, styles.style_for(id.index() as usize));
    let no_text = !shows_text_element(dom, el);
    (if no_box { NO_BOX } else { 0 }) | (if no_text { NO_TEXT } else { 0 })
}

/// Twin of `Reader::read_pseudo`: whether the pseudo shows text, feeding it to `on_text`.
pub(crate) fn read_pseudo(
    pool: &StylePool,
    pseudo: PseudoElement,
    style: StyleId,
    on_text: impl FnMut(&str),
) -> bool {
    for_pseudo_text(&pseudo, pool, style, on_text)
}

#[cfg(test)]
mod tests;
