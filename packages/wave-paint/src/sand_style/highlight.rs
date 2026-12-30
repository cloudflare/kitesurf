// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use sand::cascade::DocumentStyles;
use sand::selectors::PseudoElement;
use wave_dom::{flat_tree::flat_parent, Document, NodeId};

use super::{current_color, resolve_color};
use crate::selected_text::Highlight;
use crate::Rgba8;

pub(crate) fn of(styles: &DocumentStyles, doc: &Document, element: NodeId) -> Highlight {
    let pool = &styles.pool;
    let (mut background, mut color): (Option<Rgba8>, Option<Rgba8>) = (None, None);
    let mut current = Some(element);
    while let Some(id) = current {
        if background.is_some() && color.is_some() {
            break;
        }
        let pseudo = styles.pseudo_style_for(id.index() as usize, PseudoElement::Selection);
        if let Some(style) = pseudo {
            let fill = pool.paint(pool.get(style).paint).background_color;
            background = background.or_else(|| Some(resolve_color(pool, style, fill)));
            let text = current_color(pool, style);
            color = color.or_else(|| Some(resolve_color(pool, style, text)));
        }
        current = flat_parent(doc, id);
    }
    if background.is_none() && color.is_none() {
        return Highlight::DEFAULT;
    }
    Highlight {
        background: background.unwrap_or(Rgba8::TRANSPARENT),
        color,
    }
}

#[cfg(test)]
mod tests;
