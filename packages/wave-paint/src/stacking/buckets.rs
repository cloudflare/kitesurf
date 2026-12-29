// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Context items and the buckets that hold them per stacking phase.
use std::cmp::Ordering;

use crate::borders_shadows::CornerRadius;
use wave_layout::geometry::PhysicalPoint;
use wave_layout::view::Piece;

use super::plan::{ClipInfo, PaintEntry, PaintPhase};
use super::scratch::trim_vec;

#[derive(Clone, Copy)]
pub(super) struct ContextItem {
    pub(super) id: Piece,
    pub(super) origin: PhysicalPoint,
    pub(super) clip: Option<ClipInfo>,
    pub(super) z_index: i32,
    pub(super) phase: PaintPhase,
    pub(super) is_stacking_context: bool,
    pub(super) pseudo_group: u32,
    pub(super) visible: bool,
    pub(super) transformed: bool,
}

#[derive(Default)]
pub(super) struct ContextBuckets {
    pub(super) negative: Vec<ContextItem>,
    pub(super) blocks: Vec<ContextItem>,
    pub(super) floats: Vec<ContextItem>,
    pub(super) foreground: Vec<ContextItem>,
    pub(super) zero: Vec<ContextItem>,
    pub(super) positive: Vec<ContextItem>,
}

impl ContextBuckets {
    fn buckets(&mut self) -> [&mut Vec<ContextItem>; 6] {
        [
            &mut self.negative,
            &mut self.blocks,
            &mut self.floats,
            &mut self.foreground,
            &mut self.zero,
            &mut self.positive,
        ]
    }

    pub(super) fn clear(&mut self) {
        for bucket in self.buckets() {
            bucket.clear();
        }
    }

    pub(super) fn trim(&mut self) {
        for bucket in self.buckets() {
            trim_vec(bucket);
        }
    }
}

pub(super) fn entry_from_item(item: ContextItem) -> PaintEntry {
    PaintEntry {
        piece: item.id,
        abs_origin: item.origin,
        clip_rect: item.clip.map(|info| info.rect),
        clip_radii: item.clip.map_or([CornerRadius::ZERO; 4], |info| info.radii),
        phase: item.phase,
        z_index: item.z_index,
        transformed: item.transformed,
    }
}

pub(super) fn push_stacking_item(buckets: &mut ContextBuckets, z_index: i32, item: ContextItem) {
    match z_index.cmp(&0) {
        Ordering::Less => buckets.negative.push(item),
        Ordering::Equal => buckets.zero.push(item),
        Ordering::Greater => buckets.positive.push(item),
    }
}
