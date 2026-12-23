// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The product bridge: lay a page out with the sweep and write its fragments in record order.

use style::selector_parser::PseudoElement;
use wave_dom::Document;
use wave_text::TextContext;

use super::island::{Islands, OldLayout};
use super::kept::Kept;
use super::record::{
    BlockRecord, NO_RECORD, RECORD_AFTER, RECORD_ANONYMOUS, RECORD_ATOMIC, RECORD_BEFORE,
};
use super::styles::Styles;
use super::walk::{Records, State, Sweep};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::block::{finished_block_init, resolve_edges, solve_auto_margins, ResolvedEdges};
use crate::fc::inline::{LineFinder, WordWidths};
use crate::fc::LayoutCtx;
use crate::fragment::{Fragment, FragmentPayload, FragmentTree};
use crate::geometry::{Direction, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::restyle::LayoutInputs;
use crate::round_grid::{self, RoundBackup, LAYOUT_UNIT};
use crate::style_extract::{BoxStyle, OverflowMode, PositionKind};
use crate::{BoxId, FragmentId, LayoutEngine};

/// What the sweep keeps of the page it laid out. `None` in the engine means the old layout.
#[derive(Debug)]
pub(crate) struct RecordLayout {
    pub(super) records: Records,
    pub(super) widths: WordWidths,
    pub(super) lines: Kept,
    pub(super) leaf_spaces: Vec<(u32, BoxId, ConstraintSpace)>,
    pub(super) inputs: LayoutInputs,
}

impl LayoutEngine {
    /// Turn the sweep on or off for the pages after this call. It is on by default.
    pub fn set_record_layout(&mut self, enabled: bool) {
        self.record_layout_off = !enabled;
        if !enabled {
            self.records = None;
        }
    }

    /// Lay the page out with the sweep and write its fragments. `Err` runs the old layout.
    pub(crate) fn layout_with_records(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        inputs: LayoutInputs,
        viewport: PhysicalSize,
    ) -> Result<(), &'static str> {
        let old = OldLayout {
            boxes: &self.boxes,
            fragments: &FragmentTree::new(),
            backup: &RoundBackup::default(),
        };
        let mut islands = Islands::record(old);
        let mut records = Records::default();
        let mut state = State::default();
        let (done, widths) = {
            let (mut styles, mut finder) = (Styles::new(doc), LineFinder::new(text));
            let done = Sweep::new(
                doc,
                &mut styles,
                &mut finder,
                &mut islands,
                &mut records,
                &mut state,
            )
            .run(f32::INFINITY);
            (done, finder.into_widths())
        };
        let asked = islands.used > 0 || islands.missing > 0;
        drop(islands);
        if asked {
            return Err("island");
        }
        if !done {
            return Err("incomplete");
        }
        let root = self.write_fragments(doc, text, &records, viewport, &[])?;
        self.fragments.set_root(root);
        self.fragments.set_viewport(viewport);
        self.first_line_sources =
            crate::fc::inline::first_line::collect_first_line_sources(doc, &self.boxes);
        round_grid::round_tree(
            &mut self.fragments,
            &self.boxes,
            self.round_grid.unwrap_or(LAYOUT_UNIT),
            &mut self.round_backup,
        );
        self.records = Some(Box::new(RecordLayout {
            records,
            widths,
            lines: Kept::default(),
            leaf_spaces: Vec::new(),
            inputs,
        }));
        Ok(())
    }

    fn write_fragments(
        &mut self,
        doc: &Document,
        text: &mut TextContext,
        records: &Records,
        viewport: PhysicalSize,
        leaves: &[(u32, BoxId, ConstraintSpace)],
    ) -> Result<FragmentId, &'static str> {
        let boxes = &self.boxes;
        let mut box_of: Vec<Option<BoxId>> = vec![None; records.blocks.len() as usize];
        let mut walk = BoxWalk::new(boxes);
        for (id, block) in records.blocks.live() {
            box_of[id as usize] = Some(walk.find_for(block).ok_or("box")?);
        }
        let mut rank = vec![0u32; boxes.len()];
        for (index, id) in BoxWalk::new(boxes).enumerate() {
            rank[id.index() as usize] = index as u32;
        }
        let mut paragraphs: Vec<Vec<u32>> = vec![Vec::new(); records.blocks.len() as usize];
        for (index, paragraph) in records.paragraphs.iter().enumerate() {
            if let Some(list) = paragraphs.get_mut(paragraph.block as usize) {
                list.push(index as u32);
            }
        }
        let atomic_records: Vec<u32> = records
            .blocks
            .live()
            .filter(|(_, block)| block.flags & RECORD_ATOMIC != 0)
            .map(|(id, _)| id)
            .collect();
        if atomic_records.len() != records.atomics.len() {
            return Err("atomic");
        }
        let mut frag_of: Vec<Option<FragmentId>> = vec![None; records.blocks.len() as usize];
        let paragraph_count = records.paragraphs.len() as usize;
        let mut paragraph_frags: Vec<Option<FragmentId>> = vec![None; paragraph_count];
        let mut paragraph_origins: Vec<(f32, f32)> = vec![(0.0, 0.0); paragraph_count];
        let mut parents: Vec<FragmentId> = Vec::new();
        let mut root = None;
        {
            let mut ctx =
                LayoutCtx::new(Some(doc), boxes, text, &mut self.fragments, &mut self.cache);
            ctx.cache_enabled = false;
            ctx.suppress_cache = true;
            for (id, block) in records.blocks.live() {
                let box_id = box_of[id as usize].ok_or("box")?;
                let node = boxes.get(box_id).ok_or("box")?;
                let style = boxes.style_by_id(node.style_id);
                let parent = (block.parent != NO_RECORD)
                    .then(|| frag_of.get(block.parent as usize).copied().flatten())
                    .flatten();
                let cb_width = (block.parent != NO_RECORD)
                    .then(|| records.blocks.get(block.parent))
                    .flatten()
                    .map_or(viewport.width, |parent| parent.width.max(0.0));
                let edges = resolve_edges(style, cb_width, style.writing_mode, style.direction);
                let margin = record_margin(style, block, cb_width);
                let rect = block.rect();
                let is_inline = ctx.has_only_inline_children(box_id);
                let list = &paragraphs[id as usize];
                let para = list.first().and_then(|&p| records.paragraphs.get(p));
                let payload = match para {
                    Some(para) if is_inline && para.lines > 0 => FragmentPayload::EvictedInline {
                        line_count: para.lines,
                    },
                    _ => FragmentPayload::None,
                };
                let init = finished_block_init(
                    box_id,
                    node.node_id,
                    rect,
                    edges.padding,
                    edges.border,
                    margin,
                    style,
                    ctx.creates_stacking_context(box_id),
                    style.overflow_x != OverflowMode::Visible
                        || style.overflow_y != OverflowMode::Visible
                        || style.clips_paint_contain(),
                )
                .baselines(
                    baseline(block.first_baseline),
                    baseline(block.last_baseline),
                )
                .payload(payload);
                let frag = ctx.fragments.alloc_fragment(init);
                ctx.apply_style_flags(box_id, frag);
                frag_of[id as usize] = Some(frag);
                parents.push(frag);
                if style.position == PositionKind::Sticky {
                    let content = PhysicalSize {
                        width: content_width(&edges, block.width),
                        height: block.height,
                    };
                    crate::fc::block::record_sticky(&mut ctx, box_id, frag, style, content);
                }
                if block.flags & RECORD_ATOMIC != 0 {
                    // Attached to the paragraph fragment once it exists.
                } else if let Some(parent) = parent {
                    ctx.fragments.append_child(parent, frag);
                } else if block.parent == NO_RECORD {
                    root.get_or_insert(frag);
                } else {
                    return Err("parent");
                }
                if is_inline {
                    if let (Some(&p_index), Some(para)) = (list.first(), para) {
                        let width = content_width(&edges, block.width);
                        let space = paragraph_space(doc, style, width, block.height);
                        ctx.fragments
                            .keep_evicted_layout(frag, &space, para.y + para.height);
                        paragraph_frags[p_index as usize] = Some(frag);
                    }
                    continue;
                }
                if list.is_empty() {
                    continue;
                }
                let anon_boxes: Vec<BoxId> = boxes
                    .children(box_id)
                    .filter(|&child| {
                        boxes.get(child).is_some_and(|node| {
                            node.kind == BoxKind::AnonymousBlock
                                && node.node_id.is_none()
                                && boxes.pseudo_box(child).is_none()
                        })
                    })
                    .collect();
                if anon_boxes.len() < list.len() {
                    return Err("paragraph");
                }
                let x = edges.border[3] + edges.padding[3];
                let width = content_width(&edges, block.width);
                for (slot, &p_index) in list.iter().enumerate() {
                    let para = records.paragraphs.get(p_index).ok_or("paragraph")?;
                    let anon_box = anon_boxes[slot];
                    let anon_node = boxes.get(anon_box).ok_or("box")?;
                    let anon_style = boxes.style_by_id(anon_node.style_id);
                    let anon_edges = resolve_edges(
                        anon_style,
                        cb_width,
                        anon_style.writing_mode,
                        anon_style.direction,
                    );
                    let anon_rect = PhysicalRect {
                        x,
                        y: para.y,
                        width,
                        height: para.height,
                    };
                    let init = finished_block_init(
                        anon_box,
                        anon_node.node_id,
                        anon_rect,
                        anon_edges.padding,
                        anon_edges.border,
                        PhysicalEdges::default(),
                        anon_style,
                        false,
                        false,
                    )
                    .baselines(baseline(para.first_baseline), None)
                    .payload(FragmentPayload::EvictedInline {
                        line_count: para.lines,
                    });
                    let afrag = ctx.fragments.alloc_fragment(init);
                    ctx.apply_style_flags(anon_box, afrag);
                    let space = paragraph_space(doc, style, width, para.height);
                    ctx.fragments
                        .keep_evicted_layout(afrag, &space, para.height);
                    ctx.fragments.append_child(frag, afrag);
                    parents.push(afrag);
                    paragraph_frags[p_index as usize] = Some(afrag);
                    paragraph_origins[p_index as usize] = (x, para.y);
                }
            }
            write_leaves(&mut ctx, records, leaves, &frag_of)?;
            for p_index in 0..paragraph_count {
                let at = records
                    .atomic_ranges
                    .partition_point(|range| range.paragraph < p_index as u32);
                let Some(range) = records
                    .atomic_ranges
                    .get(at)
                    .filter(|range| range.paragraph == p_index as u32)
                else {
                    continue;
                };
                let paragraph_frag = paragraph_frags[p_index].ok_or("atomic")?;
                let (ox, oy) = paragraph_origins[p_index];
                let specs = range.start as usize..range.start as usize + range.len as usize;
                for spec in specs {
                    let record = *atomic_records.get(spec).ok_or("atomic")?;
                    let frag = frag_of
                        .get(record as usize)
                        .copied()
                        .flatten()
                        .ok_or("atomic")?;
                    if let Some(fragment) = ctx.fragments.get_mut(frag) {
                        fragment.border_rect.x -= ox;
                        fragment.border_rect.y -= oy;
                    }
                    ctx.fragments.append_child(paragraph_frag, frag);
                }
            }
            let root = root.ok_or("root")?;
            for parent in parents {
                let mut children: Vec<FragmentId> = ctx.fragments.children(parent).collect();
                children.sort_by_key(|&child| {
                    let fragment = ctx.fragments.get(child);
                    let positioned = fragment.is_some_and(Fragment::is_positioned);
                    let rank = fragment.map_or(u32::MAX, |fragment| {
                        rank.get(fragment.box_id.index() as usize)
                            .copied()
                            .unwrap_or(u32::MAX)
                    });
                    (positioned, rank)
                });
                ctx.fragments.set_children(parent, &children);
            }
            return Ok(root);
        }
    }
}

fn baseline(value: f32) -> Option<f32> {
    (!value.is_nan()).then_some(value)
}

fn content_width(edges: &ResolvedEdges, border_width: f32) -> f32 {
    (border_width - edges.border[1] - edges.border[3] - edges.padding[1] - edges.padding[3])
        .max(0.0)
}

fn record_margin(style: &BoxStyle, block: &BlockRecord, basis: f32) -> PhysicalEdges {
    let mut margin = style.margin.map(|value| value.resolve(Some(basis)));
    if !style.writing_mode.is_vertical() {
        let free = basis - block.width - margin[1].unwrap_or(0.0) - margin[3].unwrap_or(0.0);
        let (start, end) = solve_auto_margins(margin[3], margin[1], free, style.direction);
        let rtl = style.direction == Direction::Rtl;
        margin[3] = Some(if rtl { end } else { start });
        margin[1] = Some(if rtl { start } else { end });
    }
    PhysicalEdges {
        top: block.margin_top,
        right: margin[1].unwrap_or(0.0),
        bottom: block.margin_bottom,
        left: margin[3].unwrap_or(0.0),
    }
}

fn paragraph_space(doc: &Document, style: &BoxStyle, width: f32, height: f32) -> ConstraintSpace {
    let quirks = doc.quirks_mode() == style::context::QuirksMode::Quirks;
    ConstraintSpace::for_viewport(width, height, style.writing_mode, style.direction, quirks)
}

fn write_leaves(
    ctx: &mut LayoutCtx<'_>,
    records: &Records,
    leaves: &[(u32, BoxId, ConstraintSpace)],
    frag_of: &[Option<FragmentId>],
) -> Result<(), &'static str> {
    for &(record, box_id, ref space) in leaves {
        let block = records.blocks.get(record).ok_or("leaf")?;
        let mut exclusions = ExclusionSpace::new();
        let frag = ctx.layout_child(box_id, space, &mut exclusions);
        ctx.oof_candidates.clear();
        if let Some(fragment) = ctx.fragments.get_mut(frag) {
            fragment.border_rect.x = block.x;
            fragment.border_rect.y = block.y;
        }
        let parent = (block.parent != NO_RECORD)
            .then(|| frag_of.get(block.parent as usize).copied().flatten())
            .flatten();
        if let Some(parent) = parent {
            ctx.fragments.append_child(parent, frag);
        }
    }
    Ok(())
}

struct BoxWalk<'a> {
    boxes: &'a BoxTree,
    next: Option<BoxId>,
}

impl Iterator for BoxWalk<'_> {
    type Item = BoxId;

    fn next(&mut self) -> Option<BoxId> {
        let id = self.next?;
        let node = self.boxes.get(id)?;
        self.next = match node.first_child {
            Some(child) => Some(child),
            None => {
                let mut current = id;
                loop {
                    let node = self.boxes.get(current)?;
                    if let Some(sibling) = node.next_sibling {
                        break Some(sibling);
                    }
                    current = node.parent?;
                }
            }
        };
        Some(id)
    }
}

impl<'a> BoxWalk<'a> {
    fn new(boxes: &'a BoxTree) -> Self {
        Self {
            boxes,
            next: boxes.root(),
        }
    }

    fn find_for(&mut self, block: &BlockRecord) -> Option<BoxId> {
        while let Some(id) = self.next() {
            let node = self.boxes.get(id)?;
            let matches = if block.flags & (RECORD_BEFORE | RECORD_AFTER) != 0 {
                let pseudo = if block.flags & RECORD_BEFORE != 0 {
                    PseudoElement::Before
                } else {
                    PseudoElement::After
                };
                self.boxes
                    .pseudo_box(id)
                    .is_some_and(|source| source.origin == block.node && source.pseudo == pseudo)
            } else if block.flags & RECORD_ANONYMOUS != 0 {
                node.node_id.is_none()
                    && node.kind == BoxKind::AnonymousBlock
                    && self.boxes.pseudo_box(id).is_none()
            } else {
                node.node_id == Some(block.node)
            };
            if matches {
                return Some(id);
            }
        }
        None
    }
}
