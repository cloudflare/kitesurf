// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand twins of the page-look, native-look and pseudo-rule flags.

use sand::cascade::rule_index::RuleIndex;
use sand::cascade::DocumentStyles;
use sand::computed::{self as sc, StyleId, StylePool};
use sand::selectors::PseudoElement;
use wave_dom::{Document, NodeId};

use super::box_inputs;

/// Whether the page itself gives `style` a border or a background.
pub fn style_has_page_look(pool: &StylePool, style: StyleId) -> bool {
    pool.get(style).flags & sc::FLAG_PAGE_LOOK != 0
}

/// Whether the page itself gives `node` a border or a background.
pub fn has_page_look(styles: &DocumentStyles, node: NodeId) -> bool {
    let style = styles.style_for(node.index() as usize);
    style_has_page_look(&styles.pool, style)
}

/// Whether a button input with `style` keeps its native look.
pub fn button_has_native_look(pool: &StylePool, style: StyleId) -> bool {
    box_inputs::has_native_appearance(pool, style) && !style_has_page_look(pool, style)
}

/// Whether `node` has its native look, which a button input loses when the page styles it.
pub fn has_native_look(doc: &Document, node: NodeId, styles: &DocumentStyles) -> bool {
    let style = styles.style_for(node.index() as usize);
    let native = box_inputs::has_native_appearance(&styles.pool, style);
    if native && is_button_input(doc, node) {
        !style_has_page_look(&styles.pool, style)
    } else {
        native
    }
}

fn is_button_input(doc: &Document, node: NodeId) -> bool {
    let Some(el) = doc.element(node) else {
        return false;
    };
    if !el.ns().is_html() || &**doc.tag_name(el) != "input" {
        return false;
    }
    let kind = doc
        .attr(node, &markup5ever::LocalName::from("type"))
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(kind.as_str(), "button" | "submit" | "reset")
}

/// Whether any rule in `index` targets `pseudo`.
pub fn may_have_pseudo_rules(index: &RuleIndex, pseudo: PseudoElement) -> bool {
    index.may_have_pseudo_rules(pseudo)
}

#[cfg(test)]
mod tests;
