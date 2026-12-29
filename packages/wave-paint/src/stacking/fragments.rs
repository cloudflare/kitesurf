// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Per-frame fragment state tables for origins, clips and style facts.
use rustc_hash::FxHashMap;
use wave_dom::NodeId;
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::Piece;

use super::plan::ClipInfo;
use super::scratch::{trim_map, trim_vec, PLAN_SCRATCH_CACHE_ENTRIES, PLAN_SCRATCH_PAGE_BYTES};
use super::style_cache::StyleKey;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum FrameSpec {
    Effect(Piece),
    DomEffect {
        fragment: Piece,
        node: NodeId,
        fallback: Piece,
    },
    Clip(Piece),
    LegacyClip(Piece),
}

const LEGACY_UNRESOLVED: u8 = 0;
pub(super) const LEGACY_ABSENT: u8 = 1;
pub(super) const LEGACY_PRESENT: u8 = 2;
const BASE_UNKNOWN: u32 = 0;
const BASE_NONE: u32 = 1;
const BASE_FIRST: u32 = 2;
const FLAG_RECORDED: u8 = 4;

const PSEUDO_UNKNOWN: u32 = 0;
const PSEUDO_NONE: u32 = 1;

#[derive(Clone, Copy)]
struct FrameNode {
    frame: FrameSpec,
    prev: Option<u32>,
}

const ORIGIN_SET: u8 = 8;

/// Slots in one page of the fragment table. A page is allocated when a fragment on it is
/// written, so painting a viewport pays only for the pages it reaches.
const SLOT_PAGE_LEN: usize = 64;

#[derive(Clone, Copy, Default)]
struct FragmentSlot {
    stamp: u32,
    flags: u8,
    legacy: u8,
    style_facts: u16,
    pseudo_origin: u32,
    base_head: u32,
    clip_info: u32,
    clip_parent: Option<Piece>,
    origin: PhysicalPoint,
}

#[derive(Default)]
pub(super) struct FragmentState {
    /// Pages of fragment records, allocated on first write. A record is valid only when its
    /// stamp is the current frame's epoch.
    pages: Vec<Option<Box<[FragmentSlot]>>>,
    epoch: u32,
    clip_infos: Vec<ClipInfo>,
    legacy_rects: FxHashMap<Piece, PhysicalRect>,
    frame_nodes: Vec<FrameNode>,
    /// Style facts shared by fragments with the same computed style within one plan.
    style_cache: FxHashMap<StyleKey, u16>,
    last_style: StyleKey,
    last_style_facts: u16,
}

/// The innermost frame around a fragment, as an index into `frame_nodes`.
pub(super) type FrameHead = Option<u32>;

/// 1-based index into `clip_infos`, or 0 for no clip.
pub(super) type ClipIndex = u32;

impl FragmentState {
    pub(super) fn begin(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        if self.epoch == 0 {
            self.pages.clear();
            self.epoch = 1;
        }
        self.clip_infos.clear();
        self.legacy_rects.clear();
        self.frame_nodes.clear();
        self.style_cache.clear();
        self.last_style = StyleKey::default();
        self.last_style_facts = 0;
    }

    pub(super) fn trim(&mut self) {
        for page in &mut self.pages {
            if !page
                .as_ref()
                .is_some_and(|slots| slots.iter().any(|slot| slot.stamp == self.epoch))
            {
                *page = None;
            }
        }
        while self.pages.last().is_some_and(Option::is_none) {
            self.pages.pop();
        }
        let page_bytes = self
            .pages
            .len()
            .saturating_mul(SLOT_PAGE_LEN)
            .saturating_mul(std::mem::size_of::<FragmentSlot>());
        if page_bytes > PLAN_SCRATCH_PAGE_BYTES {
            self.pages = Vec::new();
        }
        trim_vec(&mut self.clip_infos);
        trim_vec(&mut self.frame_nodes);
        trim_map(&mut self.legacy_rects);
        trim_map(&mut self.style_cache);
    }

    pub(super) fn local_style_facts(&self, key: StyleKey) -> Option<u16> {
        if key == StyleKey::default() {
            return None;
        }
        if self.last_style == key {
            return Some(self.last_style_facts);
        }
        self.style_cache.get(&key).copied()
    }

    pub(super) fn set_local_style_facts(&mut self, key: StyleKey, facts: u16) {
        if key == StyleKey::default() {
            return;
        }
        self.last_style = key;
        self.last_style_facts = facts;
        if self.style_cache.len() < PLAN_SCRATCH_CACHE_ENTRIES {
            self.style_cache.insert(key, facts);
        }
    }

    fn get(&self, id: Piece) -> Option<&FragmentSlot> {
        let index = id.index() as usize;
        let page = self.pages.get(index / SLOT_PAGE_LEN)?.as_deref()?;
        let slot = page.get(index % SLOT_PAGE_LEN)?;
        (slot.stamp == self.epoch).then_some(slot)
    }

    fn slot(&mut self, id: Piece) -> Option<&mut FragmentSlot> {
        let index = id.index() as usize;
        let page_index = index / SLOT_PAGE_LEN;
        if self.pages.len() <= page_index {
            self.pages.resize_with(page_index + 1, || None);
        }
        let page = self
            .pages
            .get_mut(page_index)?
            .get_or_insert_with(|| vec![FragmentSlot::default(); SLOT_PAGE_LEN].into_boxed_slice());
        let slot = page.get_mut(index % SLOT_PAGE_LEN)?;
        if slot.stamp != self.epoch {
            *slot = FragmentSlot {
                stamp: self.epoch,
                ..Default::default()
            };
        }
        Some(slot)
    }

    pub(super) fn origin(&self, id: Piece) -> Option<PhysicalPoint> {
        let slot = self.get(id)?;
        (slot.flags & ORIGIN_SET != 0).then_some(slot.origin)
    }

    pub(super) fn set_origin(&mut self, id: Piece, origin: PhysicalPoint) {
        if let Some(slot) = self.slot(id) {
            slot.origin = origin;
            slot.flags |= ORIGIN_SET;
        }
    }

    pub(super) fn record_fragment(
        &mut self,
        id: Piece,
        origin: PhysicalPoint,
        clip_parent: Option<Piece>,
        flags: (bool, bool),
    ) {
        if let Some(slot) = self.slot(id) {
            if slot.flags & ORIGIN_SET == 0 {
                slot.origin = origin;
            }
            slot.flags = ORIGIN_SET | FLAG_RECORDED | u8::from(flags.0) | (u8::from(flags.1) << 1);
            slot.clip_parent = clip_parent;
        }
    }

    pub(super) fn clip_at(&self, index: ClipIndex) -> Option<ClipInfo> {
        if index == 0 {
            return None;
        }
        self.clip_infos.get((index - 1) as usize).copied()
    }

    pub(super) fn clip_rect(&self, index: ClipIndex) -> Option<PhysicalRect> {
        self.clip_at(index).map(|info| info.rect)
    }

    pub(super) fn clip_index(&self, id: Piece) -> ClipIndex {
        self.get(id).map_or(0, |slot| slot.clip_info)
    }

    pub(super) fn push_clip(&mut self, info: ClipInfo) -> ClipIndex {
        self.clip_infos.push(info);
        self.clip_infos.len() as u32
    }

    pub(super) fn intersect_clips(&mut self, outer: ClipIndex, inner: ClipIndex) -> ClipIndex {
        if outer == 0 {
            return inner;
        }
        if inner == 0 {
            return outer;
        }
        let (Some(a), Some(b)) = (self.clip_at(outer), self.clip_at(inner)) else {
            return outer;
        };
        self.push_clip(a.intersect(b))
    }

    pub(super) fn set_clip_info(&mut self, id: Piece, info: ClipInfo) -> ClipIndex {
        let index = self.clip_infos.len() as u32 + 1;
        self.clip_infos.push(info);
        let Some(slot) = self.slot(id) else {
            return index;
        };
        let existing = slot.clip_info;
        if existing != 0 {
            self.clip_infos.pop();
            return existing;
        }
        slot.clip_info = index;
        index
    }

    pub(super) fn legacy_clip_state(&self, id: Piece) -> u8 {
        self.get(id).map_or(LEGACY_UNRESOLVED, |slot| slot.legacy)
    }

    pub(super) fn legacy_clip_rect(&self, id: Piece) -> Option<PhysicalRect> {
        self.legacy_rects.get(&id).copied()
    }

    pub(super) fn set_legacy_clip(&mut self, id: Piece, rect: Option<PhysicalRect>) {
        match rect {
            Some(rect) => {
                if let Some(slot) = self.slot(id) {
                    slot.legacy = LEGACY_PRESENT;
                }
                self.legacy_rects.insert(id, rect);
            }
            None => {
                if let Some(slot) = self.slot(id) {
                    slot.legacy = LEGACY_ABSENT;
                }
            }
        }
    }

    pub(super) fn clip_parent(&self, id: Piece) -> Option<Piece> {
        self.get(id).and_then(|slot| slot.clip_parent)
    }

    pub(super) fn flags(&self, id: Piece) -> Option<(bool, bool)> {
        let raw = self.get(id)?.flags;
        if raw & FLAG_RECORDED == 0 {
            return None;
        }
        Some((raw & 1 != 0, raw & 2 != 0))
    }

    pub(super) fn style_facts(&self, id: Piece) -> Option<u16> {
        let raw = self.get(id)?.style_facts;
        (raw != 0).then_some(raw)
    }

    pub(super) fn set_style_facts(&mut self, id: Piece, facts: u16) {
        if let Some(slot) = self.slot(id) {
            slot.style_facts = facts;
        }
    }

    pub(super) fn pseudo_origin(&self, id: Piece) -> Option<Option<NodeId>> {
        match self.get(id)?.pseudo_origin {
            PSEUDO_UNKNOWN => None,
            PSEUDO_NONE => Some(None),
            raw => Some(NodeId::from_raw(raw)),
        }
    }

    pub(super) fn set_pseudo_origin(&mut self, id: Piece, origin: Option<NodeId>) {
        let raw = match origin {
            Some(node) => node.raw(),
            None => PSEUDO_NONE,
        };
        if let Some(slot) = self.slot(id) {
            slot.pseudo_origin = raw;
        }
    }

    pub(super) fn base_head(&self, id: Piece) -> Option<FrameHead> {
        match self.get(id)?.base_head {
            BASE_UNKNOWN => None,
            BASE_NONE => Some(None),
            index => Some(Some(index - BASE_FIRST)),
        }
    }

    pub(super) fn set_base_head(&mut self, id: Piece, head: Option<u32>) {
        let raw = match head {
            None => BASE_NONE,
            Some(index) => index.saturating_add(BASE_FIRST),
        };
        if let Some(slot) = self.slot(id) {
            slot.base_head = raw;
        }
    }

    pub(super) fn head_without_own_effect(&self, head: Option<u32>, id: Piece) -> Option<u32> {
        let index = head?;
        let node = self.frame_nodes.get(index as usize)?;
        if matches!(node.frame, FrameSpec::Effect(frame) if frame == id) {
            node.prev
        } else {
            head
        }
    }

    pub(super) fn push_frame(&mut self, frame: FrameSpec, prev: Option<u32>) -> u32 {
        let index = u32::try_from(self.frame_nodes.len()).unwrap_or(u32::MAX);
        self.frame_nodes.push(FrameNode { frame, prev });
        index
    }

    pub(super) fn chain_has_effect(&self, head: Option<u32>, ancestor: Piece) -> bool {
        let mut current = head;
        while let Some(index) = current {
            let Some(node) = self.frame_nodes.get(index as usize) else {
                break;
            };
            if matches!(node.frame, FrameSpec::Effect(id) if id == ancestor) {
                return true;
            }
            current = node.prev;
        }
        false
    }

    pub(super) fn chain_has_dom_effect(&self, head: Option<u32>, node_id: NodeId) -> bool {
        let mut current = head;
        while let Some(index) = current {
            let Some(node) = self.frame_nodes.get(index as usize) else {
                break;
            };
            if matches!(node.frame, FrameSpec::DomEffect { node, .. } if node == node_id) {
                return true;
            }
            current = node.prev;
        }
        false
    }

    pub(super) fn materialize(&self, head: Option<u32>, out: &mut Vec<FrameSpec>) {
        out.clear();
        let mut current = head;
        while let Some(index) = current {
            let Some(node) = self.frame_nodes.get(index as usize) else {
                break;
            };
            out.push(node.frame);
            current = node.prev;
        }
        out.reverse();
    }
}
