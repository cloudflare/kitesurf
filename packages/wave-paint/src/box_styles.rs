// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The computed style each painted box uses, for elements and for pseudo-elements.
//! Paint and stacking ask here, so no effect needs its own rule for boxes without a DOM node.

use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use wave_dom::{Document, NodeId};
use wave_layout::view::{LayoutView, Piece, StyleOwner};
use wave_layout::BoxId;

use crate::PaintResourceProvider;

/// The style of a pseudo-element's box and the element that the pseudo belongs to. Paint never
/// reports `origin` as the box's own node, or inspection would mistake the box for the element.
#[derive(Clone, Debug)]
pub struct PseudoBox {
    pub origin: NodeId,
    pub style: ServoArc<ComputedValues>,
}

/// Looks up box styles in `doc`, and through `provider` for boxes that have no DOM node.
/// Without a provider, only boxes of elements have a style.
#[derive(Clone, Copy)]
pub struct BoxStyles<'a> {
    pub doc: &'a Document,
    provider: Option<&'a dyn PaintResourceProvider>,
}

impl<'a> BoxStyles<'a> {
    pub fn new(doc: &'a Document, provider: Option<&'a dyn PaintResourceProvider>) -> Self {
        Self { doc, provider }
    }

    pub fn pseudo_box(&self, box_id: BoxId) -> Option<PseudoBox> {
        let source = self.provider?.pseudo_box(box_id)?;
        let style = source.style(self.doc)?;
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

    /// Read the style that `piece` paints with. `None` means an anonymous box, which has
    /// nothing of its own to paint.
    pub fn with_style<R>(
        &self,
        view: LayoutView,
        piece: Piece,
        read: impl FnOnce(&ComputedValues) -> R,
    ) -> Option<R> {
        match view.style_owner(piece)? {
            StyleOwner::Node(node) => self.doc.with_computed_style(node, read),
            StyleOwner::Pseudo(box_id) => Some(read(&self.pseudo_box(box_id)?.style)),
        }
    }
}
