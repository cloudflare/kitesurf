// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The computed style each painted box uses, for elements and for `::before` and `::after`.
//! Paint and stacking ask here, so no effect needs its own rule for boxes without a DOM node.

use style::properties::ComputedValues;
use style::servo_arc::Arc as ServoArc;
use wave_dom::{Document, NodeId};
use wave_layout::fragment::{Fragment, FragmentTree};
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
        let style = self.doc.probe_pseudo_style(source.origin, source.pseudo)?;
        Some(PseudoBox {
            origin: source.origin,
            style,
        })
    }

    pub fn pseudo(&self, tree: &FragmentTree, frag: &Fragment) -> Option<PseudoBox> {
        if frag.node_id.is_some() {
            return None;
        }
        let pseudo = self.pseudo_box(frag.box_id)?;
        // A sticky box keeps its lines in a child fragment of the same box. Only the outer
        // fragment is the box, or its background and effects would apply twice.
        let parent = frag.parent.and_then(|id| tree.get(id));
        let is_inner = parent.is_some_and(|parent| parent.box_id == frag.box_id);
        (!is_inner).then_some(pseudo)
    }

    /// Read the style that `frag` paints with. `None` means an anonymous box, which has
    /// nothing of its own to paint.
    pub fn with_style<R>(
        &self,
        tree: &FragmentTree,
        frag: &Fragment,
        read: impl FnOnce(&ComputedValues) -> R,
    ) -> Option<R> {
        match frag.node_id {
            Some(node) => self.doc.with_computed_style(node, read),
            None => Some(read(&self.pseudo(tree, frag)?.style)),
        }
    }
}
