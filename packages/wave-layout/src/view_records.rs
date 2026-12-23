// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Record answers for `LayoutView`: boxes, geometry, effects and scroll read from the sweep's
//! records. A method that returns None leaves the question to the fragment answer.

use wave_dom::NodeId;

use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::query::ScrollState;
use crate::sweep::read::{NodeIndex, ReadStyles, RecordChildren, RecordPiece, RecordView};
use crate::sweep::read_scroll::ScrollView;
use crate::sweep::read_transform::RecordTransform;
use crate::sweep::walk::Records;
use crate::view::{Edges, Rounded};

/// The records and the inputs they were made for, borrowed for reading.
pub struct RecordLayout<'a> {
    view: RecordView<'a>,
    transform: RecordTransform<'a>,
    scroll: ScrollView<'a, 'static>,
    state: &'a ScrollState,
}

impl<'a> RecordLayout<'a> {
    pub fn new(
        records: &'a Records,
        styles: &'a ReadStyles<'a>,
        index: &'a NodeIndex,
        scroll: &'a ScrollState,
    ) -> Self {
        let doc = styles.doc();
        let view = RecordView::new(doc, styles, records, index, None);
        let transform = RecordTransform::new(doc, view, records, index);
        let scroll_view = ScrollView::without_text(doc, records, view);
        Self {
            view,
            transform,
            scroll: scroll_view,
            state: scroll,
        }
    }

    pub(crate) fn scroll_state(&self) -> &'a ScrollState {
        self.state
    }

    pub(crate) fn len(&self) -> u32 {
        self.view.len()
    }

    pub(crate) fn root(&self) -> Option<u32> {
        self.view.root().map(|piece| piece.0)
    }

    pub(crate) fn first_piece(&self, node: NodeId) -> Option<u32> {
        self.view.first_piece(node).map(|piece| piece.0)
    }

    pub(crate) fn node(&self, id: u32) -> Option<NodeId> {
        self.view.node(RecordPiece(id))
    }

    pub(crate) fn parent(&self, id: u32) -> Option<u32> {
        self.view.parent(RecordPiece(id)).map(|piece| piece.0)
    }

    pub(crate) fn children(&self, id: u32) -> RecordChildren<'a> {
        self.view.children(RecordPiece(id))
    }

    pub(crate) fn next_sibling(&self, id: u32) -> Option<u32> {
        self.view.next_sibling(RecordPiece(id)).map(|piece| piece.0)
    }

    pub(crate) fn is_live(&self, id: u32) -> bool {
        self.view.is_live(RecordPiece(id))
    }

    pub(crate) fn border_box(&self, id: u32) -> Option<Rounded> {
        self.view.border_box(RecordPiece(id))
    }

    pub(crate) fn content_box(&self, id: u32) -> Option<Rounded> {
        self.view.content_box(RecordPiece(id))
    }

    pub(crate) fn padding_box(&self, id: u32) -> Option<Rounded> {
        self.view.padding_box(RecordPiece(id))
    }

    pub(crate) fn edges(&self, id: u32) -> Option<Edges> {
        self.view.edges(RecordPiece(id))
    }

    pub(crate) fn margin(&self, id: u32) -> Option<PhysicalEdges> {
        self.view.margin(RecordPiece(id))
    }

    pub(crate) fn absolute_layout_rect(&self, id: u32) -> Option<PhysicalRect> {
        self.view.absolute_layout_rect(RecordPiece(id))
    }

    pub(crate) fn doc_position(&self, id: u32) -> Option<PhysicalPoint> {
        self.view.doc_position(RecordPiece(id))
    }

    pub(crate) fn ink_overflow(&self, id: u32) -> Option<PhysicalRect> {
        self.scroll.ink_overflow(RecordPiece(id))
    }

    pub(crate) fn scroll_overflow(&self, id: u32) -> Option<PhysicalSize> {
        self.scroll.scroll_overflow(RecordPiece(id))
    }

    pub(crate) fn clips_overflow(&self, id: u32) -> Option<bool> {
        self.scroll.clips_overflow(RecordPiece(id))
    }

    pub(crate) fn is_fixed_position(&self, id: u32) -> Option<bool> {
        self.scroll.is_fixed_position(RecordPiece(id))
    }

    pub(crate) fn transform(&self, id: u32) -> Option<[f32; 6]> {
        self.transform.transform_of(RecordPiece(id))
    }

    pub(crate) fn transform_origin_pct(&self, id: u32) -> Option<[f32; 2]> {
        self.transform.transform_origin_pct(RecordPiece(id))
    }

    pub(crate) fn composed_transform(&self, id: u32) -> Option<[f32; 6]> {
        self.transform.composed_transform(RecordPiece(id))
    }

    pub(crate) fn viewport_transform(&self, id: u32, scroll: &ScrollState) -> Option<[f32; 6]> {
        self.transform.viewport_transform(RecordPiece(id), scroll)
    }

    pub(crate) fn absolute_border_rect(
        &self,
        id: u32,
        scroll: &ScrollState,
    ) -> Option<PhysicalRect> {
        self.transform.absolute_border_rect(RecordPiece(id), scroll)
    }

    pub(crate) fn bounding_client_rect(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<PhysicalRect> {
        self.transform.bounding_client_rect(node, scroll)
    }

    pub(crate) fn is_sticky(&self, id: u32) -> Option<bool> {
        self.transform.is_sticky(RecordPiece(id))
    }

    pub(crate) fn sticky_offset(&self, id: u32, scroll: &ScrollState) -> Option<PhysicalPoint> {
        self.transform.sticky_offset(RecordPiece(id), scroll)
    }

    pub(crate) fn sticky_shift(&self, id: u32, scroll: &ScrollState) -> Option<PhysicalPoint> {
        self.transform.sticky_shift(RecordPiece(id), scroll)
    }

    pub(crate) fn sticky_shifts(
        &self,
        id: u32,
        scroll: &ScrollState,
    ) -> Option<Vec<PhysicalPoint>> {
        self.transform.sticky_shifts(RecordPiece(id), scroll)
    }

    pub(crate) fn sticky_nodes(&self) -> Vec<(u32, Option<NodeId>)> {
        self.transform
            .sticky_nodes()
            .into_iter()
            .map(|(piece, node)| (piece.0, node))
            .collect()
    }

    pub(crate) fn sticky_insets(&self, id: u32) -> Option<[Option<f32>; 4]> {
        self.transform.sticky_insets(RecordPiece(id))
    }

    pub(crate) fn sticky_resolved_insets(&self, node: NodeId) -> Option<[Option<f32>; 4]> {
        self.transform.sticky_resolved_insets(node)
    }

    pub(crate) fn sticky_raw_insets(
        &self,
        node: NodeId,
        viewport: PhysicalSize,
    ) -> Option<[Option<f32>; 4]> {
        self.transform.sticky_raw_insets(node, viewport)
    }

    pub(crate) fn sticky_shift_for_node(
        &self,
        node: NodeId,
        scroll: &ScrollState,
    ) -> Option<PhysicalPoint> {
        self.transform.sticky_shift_for_node(node, scroll)
    }
}
