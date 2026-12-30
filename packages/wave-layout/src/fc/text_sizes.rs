// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Sizes of the inline roots in a freed block, so laying them out again needs no shaping.
use wave_dom::NodeId;

use crate::fragment::{Fragment, FragmentPayload, FragmentTree};
use crate::geometry::PhysicalRect;
use crate::{BoxId, FragmentId};

/// A stand-in piece of a decorated inline element, kept so replay can place it again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InlinePiece {
    pub(crate) node_id: NodeId,
    pub(crate) rect: PhysicalRect,
}

/// What an inline root produced, in 40 bytes, so it can be laid out again from its sizes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InlineSize {
    pub(crate) box_id: BoxId,
    pub(crate) line_count: u32,
    /// How many of its texts were in the layout, or 0 if that is not known.
    pub(crate) text_count: u32,
    /// Its content inline size, which a marker is measured for before it is laid out.
    pub(crate) content_width: f32,
    pub(crate) height: f32,
    pub(crate) first_baseline: f32,
    pub(crate) last_baseline: f32,
    /// Width of the border box that the other sizes were measured at.
    pub(crate) border_width: f32,
    /// Range of its stand-in pieces in the block's flat piece list.
    pub(crate) piece_start: u32,
    pub(crate) piece_len: u32,
}
/// The record of `box_id` in a list sorted by box id.
pub(crate) fn lookup(sizes: &[InlineSize], box_id: BoxId) -> Option<InlineSize> {
    sizes
        .binary_search_by_key(&box_id, |size| size.box_id)
        .ok()
        .map(|index| sizes[index])
}
/// Record the inline roots of `freed` that can be laid out from their sizes, taking over records.
pub(crate) fn collect(
    tree: &mut FragmentTree,
    freed: &[FragmentId],
) -> (Box<[InlineSize]>, Box<[InlinePiece]>) {
    let mut sizes: Vec<InlineSize> = Vec::new();
    let mut pieces: Vec<InlinePiece> = Vec::new();
    for &id in freed {
        if tree.get(id).is_some_and(Fragment::is_freed_block) {
            let (inner_sizes, inner_pieces) = tree.take_freed_inline_record(id);
            let base = u32::try_from(pieces.len()).unwrap_or(u32::MAX);
            for size in inner_sizes.iter().copied() {
                let piece_start = if size.piece_len > 0 {
                    size.piece_start.saturating_add(base)
                } else {
                    0
                };
                sizes.push(InlineSize {
                    piece_start,
                    ..size
                });
            }
            pieces.extend(inner_pieces.iter().copied());
        }
    }
    let mut roots: Vec<(FragmentId, InlineSize, bool)> = freed
        .iter()
        .filter_map(|&id| tree.inline_size_of(id).map(|size| (id, size, false)))
        .collect();
    roots.sort_unstable_by_key(|root| root.0);
    let mut root_pieces: Vec<Vec<InlinePiece>> = vec![Vec::new(); roots.len()];
    for &id in freed {
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        let Some(node_id) = fragment.node_id else {
            continue;
        };
        let Some(parent) = fragment.parent else {
            continue;
        };
        if fragment.is_freed_block()
            || !matches!(fragment.payload(), FragmentPayload::None)
            || tree
                .get(parent)
                .is_none_or(|root| root.box_id != fragment.box_id)
        {
            continue;
        }
        if let Ok(index) = roots.binary_search_by_key(&parent, |root| root.0) {
            root_pieces[index].push(InlinePiece {
                node_id,
                rect: fragment.border_rect,
            });
        }
    }
    for &id in freed {
        if roots.binary_search_by_key(&id, |root| root.0).is_err() {
            continue;
        }
        let Some(fragment) = tree.get(id) else {
            continue;
        };
        let Some(parent_id) = fragment.parent else {
            continue;
        };
        let Some(parent) = tree.get(parent_id) else {
            continue;
        };
        // The marker record is kept next to the item that holds it: replay lays both out.
        if parent.has_marker_child() && parent.first_child == Some(id) {
            continue;
        }
        if let Ok(index) = roots.binary_search_by_key(&parent_id, |root| root.0) {
            roots[index].2 = true;
        }
    }
    for (index, (_, mut size, is_child)) in roots.into_iter().enumerate() {
        if is_child {
            continue;
        }
        let list = std::mem::take(&mut root_pieces[index]);
        if !list.is_empty() {
            size.piece_start = u32::try_from(pieces.len()).unwrap_or(u32::MAX);
            size.piece_len = u32::try_from(list.len()).unwrap_or(u32::MAX);
            pieces.extend(list);
        }
        sizes.push(size);
    }
    sizes.sort_unstable_by_key(|size| size.box_id);
    sizes.dedup_by_key(|size| size.box_id);
    (sizes.into_boxed_slice(), pieces.into_boxed_slice())
}
