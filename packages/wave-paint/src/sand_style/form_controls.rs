// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use sand::cascade::DocumentStyles;
use sand::computed::{StyleId, StylePool};
use sand::properties::{ext::ExtValue, PropertyId};
use sand::selectors::PseudoElement;
use wave_dom::NodeId;

use super::{current_color, resolve_color};
use crate::{backgrounds_text, Rgba8};

pub fn appearance(pool: &StylePool, style: Option<StyleId>) -> &'static str {
    style.map_or("none", |style| {
        match pool.ext_value(pool.get(style).ext, PropertyId::Appearance) {
            Some(ExtValue::Keyword(word)) => word,
            _ => "none",
        }
    })
}

pub fn placeholder_color(styles: &DocumentStyles, node: NodeId) -> Rgba8 {
    let pool = &styles.pool;
    let Some(style) = styles.pseudo_style_for(node.index() as usize, PseudoElement::Placeholder)
    else {
        return backgrounds_text::PLACEHOLDER_COLOR;
    };
    resolve_color(pool, style, current_color(pool, style))
}

#[cfg(test)]
mod tests;
