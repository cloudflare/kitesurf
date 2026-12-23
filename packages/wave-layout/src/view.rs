// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use wave_dom::NodeId;

use crate::fragment::FragmentTree;
use crate::geometry::PhysicalRect;
use crate::{FragmentId, LayoutEngine};

#[derive(Clone, Copy)]
pub struct LayoutView<'a> {
    fragments: &'a FragmentTree,
}

#[derive(Clone, Copy)]
pub struct Piece(FragmentId);

pub struct Rounded(pub PhysicalRect);
pub struct Exact(pub PhysicalRect);

impl LayoutEngine {
    pub fn view(&self) -> LayoutView<'_> {
        LayoutView {
            fragments: self.fragments(),
        }
    }
}

impl<'a> LayoutView<'a> {
    pub fn own_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + 'a {
        self.fragments
            .fragments_for_node(node)
            .iter()
            .copied()
            .map(Piece)
    }

    pub fn inline_pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + 'a {
        self.fragments.inline_fragments_for_node(node).map(Piece)
    }

    pub fn pieces(self, node: NodeId) -> impl Iterator<Item = Piece> + 'a {
        self.own_pieces(node).chain(self.inline_pieces(node))
    }

    pub fn first_piece(self, node: NodeId) -> Option<Piece> {
        self.own_pieces(node)
            .next()
            .or_else(|| self.fragments.inline_fragment_for_node(node).map(Piece))
    }

    pub fn has_split_parts(self, node: NodeId) -> bool {
        !self.fragments.split_parts(node).is_empty()
    }

    pub fn is_stand_in(self, piece: Piece) -> bool {
        self.fragments.stand_in_owner(piece.0).is_some()
    }

    pub fn border_box(self, piece: Piece) -> Option<Rounded> {
        Some(Rounded(self.fragments.get(piece.0)?.border_rect))
    }
}
