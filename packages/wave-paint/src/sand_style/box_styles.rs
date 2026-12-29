// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The computed style each painted box uses, read from a Sand style.

use sand::cascade::DocumentStyles;
use sand::computed::{StyleId, StylePool};
use sand::selectors::PseudoElement;
use wave_dom::NodeId;
use wave_layout::box_tree::PseudoSource;
use wave_layout::view::{LayoutView, Piece, StyleOwner};
use wave_layout::BoxId;

use crate::PaintResourceProvider;

/// The style of a pseudo-element's box and the element that the pseudo belongs to.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PseudoBox {
    pub origin: NodeId,
    pub style: StyleId,
}

/// Looks up box styles in `styles`, and through `provider` for boxes that have no DOM node.
/// Without a provider, only boxes of elements have a style.
#[derive(Clone, Copy)]
pub struct BoxStyles<'a> {
    pub styles: &'a DocumentStyles,
    provider: Option<&'a dyn PaintResourceProvider>,
}

impl<'a> BoxStyles<'a> {
    pub fn new(
        styles: &'a DocumentStyles,
        provider: Option<&'a dyn PaintResourceProvider>,
    ) -> Self {
        Self { styles, provider }
    }

    pub fn pseudo_box(&self, box_id: BoxId) -> Option<PseudoBox> {
        let source = self.provider?.pseudo_box(box_id)?;
        let style = pseudo_source_style(self.styles, source)?;
        Some(PseudoBox {
            origin: source.origin,
            style,
        })
    }

    pub fn pseudo(&self, view: LayoutView, piece: Piece) -> Option<PseudoBox> {
        match view.style_owner(piece)? {
            StyleOwner::Pseudo(box_id) => self.pseudo_box(box_id),
            StyleOwner::Node(_) => None,
        }
    }

    /// The style that `piece` paints with. `None` means an anonymous box, which has nothing
    /// of its own to paint.
    pub fn style(&self, view: LayoutView, piece: Piece) -> Option<StyleId> {
        match view.style_owner(piece)? {
            StyleOwner::Node(node) => Some(self.styles.style_for(node.index() as usize)),
            StyleOwner::Pseudo(box_id) => Some(self.pseudo_box(box_id)?.style),
        }
    }

    pub fn with_style<R>(
        &self,
        view: LayoutView,
        piece: Piece,
        read: impl FnOnce(&StylePool, StyleId) -> R,
    ) -> Option<R> {
        let style = self.style(view, piece)?;
        Some(read(&self.styles.pool, style))
    }
}

/// The style of the pseudo-element `pseudo` of `origin`, when a rule matched it.
pub fn pseudo_style(
    styles: &DocumentStyles,
    origin: NodeId,
    pseudo: PseudoElement,
) -> Option<StyleId> {
    styles.pseudo_style_for(origin.index() as usize, pseudo)
}

/// The style of a pseudo-element box's source: ::before, ::after, ::marker, and the
/// ::first-line and ::first-letter entries a document stores.
pub fn pseudo_source_style(styles: &DocumentStyles, source: PseudoSource) -> Option<StyleId> {
    pseudo_style(styles, source.origin, source.sand_pseudo()?)
}

#[cfg(test)]
mod tests;
