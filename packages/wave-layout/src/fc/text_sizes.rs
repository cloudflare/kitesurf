// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0
//! Sizes of the inline roots in a freed block, so laying them out again needs no shaping.
use crate::fragment::{Fragment, FragmentTree};
use crate::{BoxId, FragmentId};
/// What an inline root produced, in 28 bytes, so it can be laid out again from its sizes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct InlineSize {
    pub(crate) box_id: BoxId,
    pub(crate) line_count: u32,
    /// How many of its texts were in the layout, or 0 if that is not known.
    pub(crate) text_count: u32,
    pub(crate) height: f32,
    pub(crate) first_baseline: f32,
    pub(crate) last_baseline: f32,
    /// Width of the border box that the other sizes were measured at.
    pub(crate) width: f32,
}
/// The record of `box_id` in a list sorted by box id.
pub(crate) fn lookup(sizes: &[InlineSize], box_id: BoxId) -> Option<InlineSize> {
    sizes
        .binary_search_by_key(&box_id, |size| size.box_id)
        .ok()
        .map(|index| sizes[index])
}
/// Record the inline roots of `freed` that can be laid out from their sizes, taking over records.
pub(crate) fn collect(tree: &mut FragmentTree, freed: &[FragmentId]) -> Box<[InlineSize]> {
    let mut sizes = Vec::new();
    for &id in freed {
        if tree.get(id).is_some_and(Fragment::is_freed_block) {
            sizes.extend(tree.take_freed_inline_sizes(id).iter().copied());
        }
    }
    let mut roots: Vec<(FragmentId, InlineSize, bool)> = freed
        .iter()
        .filter_map(|&id| tree.inline_size_of(id).map(|size| (id, size, false)))
        .collect();
    roots.sort_unstable_by_key(|root| root.0);
    for &id in freed {
        let Some(parent) = tree.get(id).and_then(|fragment| fragment.parent) else {
            continue;
        };
        if let Ok(index) = roots.binary_search_by_key(&parent, |root| root.0) {
            roots[index].2 = true;
        }
    }
    sizes.extend(roots.into_iter().filter(|root| !root.2).map(|root| root.1));
    sizes.sort_unstable_by_key(|size| size.box_id);
    sizes.dedup_by_key(|size| size.box_id);
    sizes.into_boxed_slice()
}
