// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Record answers for `LayoutView`: boxes, geometry, effects and scroll read from the sweep's
//! records. A method that returns None leaves the question to the fragment answer.

use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;

use crate::box_tree::PseudoSource;
use crate::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect, PhysicalSize};
use crate::style_extract::BoxStyle;
use crate::query::ScrollState;
use crate::sweep::read::{NodeIndex, ReadStyles, RecordChildren, RecordPiece, RecordView, RoundedCache};
use crate::sweep::read_lines::LineCache;
use crate::sweep::read_scroll::ScrollView;
use crate::sweep::read_transform::RecordTransform;
use crate::sweep::walk::Records;
use crate::view::{Edges, RecordRead, Rounded};

impl<'a> RecordRead<'a> {
    /// The readers over these records, borrowing the tables of `self`.
    pub fn source<'s>(&'s self) -> RecordSource<'s> {
        RecordSource::new(
            self.doc,
            self.records,
            self.styles,
            self.index,
            self.rounded,
        )
    }
}

/// Forward a method whose first argument is a record piece to one of the record readers.
macro_rules! forward_piece {
    ($reader:ident: $($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        $(
            pub(crate) fn $name(&self, id: u32 $(, $arg: $ty)*) -> $ret {
                self.$reader.$name(RecordPiece(id) $(, $arg)*)
            }
        )*
    };
}

/// Forward a method whose first argument is a DOM node to one of the record readers.
macro_rules! forward_node {
    ($reader:ident: $($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {
        $(
            pub(crate) fn $name(&self, node: NodeId $(, $arg: $ty)*) -> $ret {
                self.$reader.$name(node $(, $arg)*)
            }
        )*
    };
}

/// The records and the inputs they were made for, borrowed for reading.
pub struct RecordSource<'a> {
    view: RecordView<'a>,
    transform: RecordTransform<'a>,
    scroll: ScrollView<'a, 'static>,
}

impl<'a> RecordSource<'a> {
    pub(crate) fn new(
        doc: &'a Document,
        records: &'a Records,
        styles: &'a ReadStyles,
        index: &'a NodeIndex,
        rounded: &'a RoundedCache,
    ) -> Self {
        let view = RecordView::with_rounded(doc, styles, records, index, None, Some(rounded));
        let transform = RecordTransform::new(doc, view, records, index);
        let scroll_view = ScrollView::without_text(doc, records, view);
        Self {
            view,
            transform,
            scroll: scroll_view,
        }
    }

    /// The cache that shapes the lines of these records' paragraphs on demand.
    pub fn line_cache(&self, fonts: &FontRegistry) -> LineCache<'_> {
        LineCache::new(self.view, fonts)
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

    pub(crate) fn parent(&self, id: u32) -> Option<u32> {
        self.view.parent(RecordPiece(id)).map(|piece| piece.0)
    }

    pub(crate) fn children(&self, id: u32) -> RecordChildren<'a> {
        self.view.all_children(RecordPiece(id))
    }

    pub(crate) fn next_paint_sibling(&self, id: u32) -> Option<u32> {
        self.view.next_paint_sibling(RecordPiece(id)).map(|p| p.0)
    }

    pub(crate) fn sticky_nodes(&self) -> Vec<(u32, Option<NodeId>)> {
        self.transform
            .sticky_nodes()
            .into_iter()
            .map(|(piece, node)| (piece.0, node))
            .collect()
    }

    forward_piece! { view:
        node() -> Option<NodeId>;
        is_live() -> bool;
        border_box() -> Option<Rounded>;
        content_box() -> Option<Rounded>;
        padding_box() -> Option<Rounded>;
        edges() -> Option<Edges>;
        margin() -> Option<PhysicalEdges>;
        absolute_layout_rect() -> Option<PhysicalRect>;
        doc_position() -> Option<PhysicalPoint>;
        is_positioned() -> Option<bool>;
        is_float() -> Option<bool>;
        is_stacking_context() -> Option<bool>;
        is_inline_level() -> Option<bool>;
        skips_contents() -> Option<bool>;
        visibility_hidden() -> Option<bool>;
        z_index() -> Option<i32>;
        pseudo_source() -> Option<PseudoSource>;
        style_node() -> Option<NodeId>;
        box_style() -> Option<&'a BoxStyle>;
        has_lines() -> Option<bool>;
        is_table_part() -> Option<bool>;
    }

    forward_piece! { scroll:
        ink_overflow() -> Option<PhysicalRect>;
        scroll_overflow() -> Option<PhysicalSize>;
        clips_overflow() -> Option<bool>;
        is_fixed_position() -> Option<bool>;
    }

    pub(crate) fn transform(&self, id: u32) -> Option<[f32; 6]> {
        self.transform.transform_of(RecordPiece(id))
    }

    forward_piece! { transform:
        transform_origin_pct() -> Option<[f32; 2]>;
        composed_transform() -> Option<[f32; 6]>;
        viewport_transform(scroll: &ScrollState) -> Option<[f32; 6]>;
        absolute_border_rect(scroll: &ScrollState) -> Option<PhysicalRect>;
        is_sticky() -> Option<bool>;
        sticky_offset(scroll: &ScrollState) -> Option<PhysicalPoint>;
        sticky_shift(scroll: &ScrollState) -> Option<PhysicalPoint>;
        sticky_shifts(scroll: &ScrollState) -> Option<Vec<PhysicalPoint>>;
        sticky_insets() -> Option<[Option<f32>; 4]>;
    }

    forward_node! { transform:
        bounding_client_rect(scroll: &ScrollState) -> Option<PhysicalRect>;
        sticky_resolved_insets() -> Option<[Option<f32>; 4]>;
        sticky_raw_insets(viewport: PhysicalSize) -> Option<[Option<f32>; 4]>;
        sticky_shift_for_node(scroll: &ScrollState) -> Option<PhysicalPoint>;
    }
}
