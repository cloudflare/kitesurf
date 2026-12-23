// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Complete a formatting context without moving the outer walk's cursor.

#[path = "nested_flex.rs"]
mod flex;
#[path = "nested_live.rs"]
mod live;
#[path = "nested_stats.rs"]
mod stats;

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

pub(in crate::sweep) use self::flex::{config, Answers};
use self::live::probe;
pub(in crate::sweep) use self::live::{children, Child};
pub(in crate::sweep) use self::stats::Stats;
use super::{PositionedRecord, Records, Sweep, NO_BASELINE, NO_RECORD};
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, PhysicalRect, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode};
use crate::sweep::flex::{ItemSize, Scratch};
use crate::sweep::flow::{resolve, Used, FRAME_PLACED};
use crate::sweep::island::{Island, Reason, REASONS};
use crate::sweep::record::{BlockRecord, ParagraphRecord, RECORD_ANONYMOUS, RECORD_DEAD};
use crate::sweep::styles::is_special;
use crate::BoxId;

#[derive(Clone, Copy)]
struct Mark {
    block: u32,
    paragraph: u32,
    positioned: usize,
}

impl Records {
    fn mark(&self) -> Mark {
        Mark {
            block: self.blocks.len(),
            paragraph: self.paragraphs.len(),
            positioned: self.positioned.len(),
        }
    }

    fn rollback(&mut self, mark: Mark) {
        self.blocks.truncate(mark.block);
        self.paragraphs.truncate(mark.paragraph);
        self.positioned.truncate(mark.positioned);
    }
}

impl Sweep<'_, '_> {
    pub(in crate::sweep) fn inline_block(&mut self, node: NodeId, style: Option<u32>) {
        if self.depth != 0
            || !style
                .is_some_and(|id| self.styles.get(id).style.display == DisplayMode::InlineBlock)
        {
            return;
        }
        let Some(parent) = self.state.frames.last() else {
            return;
        };
        let parent = parent.record;
        let old = self.islands.block(node, Reason::Atomic);
        self.outer(parent, node, &old);
    }

    pub(in crate::sweep) fn outer(&mut self, parent: u32, node: NodeId, old: &Island) {
        let layout = self.islands.layout;
        let fragment = layout
            .fragment_of(node)
            .and_then(|id| layout.fragments.get(id));
        let style = self.doc.element(node).and_then(|el| self.styles.of(el));
        let (Some(fragment), Some(style)) = (fragment, style) else {
            self.push_island_at(parent, node, old);
            return;
        };
        let padding = fragment.padding(layout.fragments);
        let border = fragment.border(layout.fragments);
        let own = &self.styles.get(style).style;
        let mut used = resolve(own, old.rect.width, None);
        used.edge_left = border.left + padding.left;
        used.edge_top = border.top + padding.top;
        used.edges_x = padding.left + padding.right + border.left + border.right;
        used.edges_y = padding.top + padding.bottom + border.top + border.bottom;
        used.width = (old.rect.width - used.edges_x).max(0.0);
        let positioned = self.styles.get(style).role == crate::sweep::styles::Role::OutOfFlow;
        let stretched = positioned && !own.inset[0].is_auto() && !own.inset[2].is_auto();
        used.height = (!own.height.is_auto() || stretched)
            .then_some((old.rect.height - used.edges_y).max(0.0));
        match self.nested(node, style, parent, used) {
            Ok(record) => {
                if let Some(root) = self.records.blocks.get_mut(record) {
                    root.x = old.rect.x;
                    root.y = old.rect.y;
                    root.width = old.rect.width;
                }
            }
            Err(reason) => {
                *self.records.stats.leaves.entry(reason).or_default() += 1;
                self.push_island_at(parent, node, old);
            }
        }
    }

    fn nested(
        &mut self,
        node: NodeId,
        style: u32,
        parent: u32,
        used: Used,
    ) -> Result<u32, &'static str> {
        let own = &self.styles.get(style).style;
        if self.doc.element(node).is_none_or(is_special) {
            return Err("special");
        }
        if !matches!(
            own.display,
            DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::InlineBlock
        ) || own.is_multicol()
            || own.writing_mode.is_vertical()
            || own.direction == Direction::Rtl
            || own.has_size_containment()
            || own.skips_contents()
            || own.aspect_ratio.is_some()
            || own.line_clamp.is_some()
        {
            return Err("style");
        }
        let mark = self.records.mark();
        let saved = std::mem::replace(&mut self.state.frames, self.pool.pop().unwrap_or_default());
        self.depth += 1;
        let index = self.build_frame(node, style, used, parent, true);
        self.state.frames[index].flags |= FRAME_PLACED;
        self.start_generated(index);
        while self.refusal.is_none() {
            let Some(frame) = self.state.frames.last() else {
                break;
            };
            match frame.next {
                Some(next) => self.visit(next),
                None => self.close(),
            }
        }
        self.depth -= 1;
        self.state.frames.clear();
        self.pool
            .push(std::mem::replace(&mut self.state.frames, saved));
        if let Some(reason) = self.refusal.take() {
            self.records.rollback(mark);
            return Err(REASONS[reason as usize].1);
        }
        self.records.stats.handled += 1;
        Ok(mark.block)
    }
}

#[derive(Default)]
pub(super) struct Work<'a> {
    levels: Vec<Level<'a>>,
    fragments: FragmentTree,
    cache: LayoutCache,
    memo: FxHashMap<(BoxId, Given), Answer>,
    depth: usize,
    trial: bool,
    incomplete: bool,
    sorted: Sorted,
}

#[derive(Default)]
struct Sorted {
    blocks: Vec<BlockRecord>,
    paragraphs: Vec<ParagraphRecord>,
    positioned: Vec<PositionedRecord>,
}

impl Records {
    fn discard(&mut self, last: Nested) {
        if last.end.block == self.blocks.len() {
            self.rollback(last.start);
        } else if let Some(root) = self.blocks.get_mut(last.start.block) {
            root.flags |= RECORD_DEAD;
        }
    }

    // Only when trials left holes or order differs, gather the live ranges in tree order.
    fn order(
        &mut self,
        start: Mark,
        live: &mut [Option<Nested>],
        sorted: &mut Sorted,
    ) -> Option<()> {
        live.sort_unstable_by_key(|item| item.as_ref().map(|item| item.order));
        let mut next = start.block;
        let ordered = live.iter().flatten().all(|item| {
            let ok = item.start.block == next;
            next = item.end.block;
            ok
        });
        if ordered && next == self.blocks.len() {
            return Some(());
        }
        sorted.blocks.clear();
        sorted.paragraphs.clear();
        sorted.positioned.clear();
        for item in live.iter().flatten() {
            let base = start.block + sorted.blocks.len() as u32;
            let paragraph = start.paragraph + sorted.paragraphs.len() as u32;
            let shift = |id| base + (id - item.start.block);
            for index in item.start.block..item.end.block {
                let mut block = *self.blocks.get(index)?;
                if index != item.start.block {
                    block.parent = shift(block.parent);
                }
                block.end = shift(block.end);
                sorted.blocks.push(block);
            }
            for index in item.start.paragraph..item.end.paragraph {
                let mut text = *self.paragraphs.get(index)?;
                text.block = shift(text.block);
                sorted.paragraphs.push(text);
            }
            let range = item.start.positioned..item.end.positioned;
            for &pos in self.positioned.get(range)? {
                let mut pos = pos;
                pos.block = shift(pos.block);
                if pos.paragraph != NO_RECORD {
                    pos.paragraph = paragraph + (pos.paragraph - item.start.paragraph);
                }
                sorted.positioned.push(pos);
            }
        }
        self.rollback(start);
        for block in sorted.blocks.drain(..) {
            self.blocks.push(block);
        }
        for text in sorted.paragraphs.drain(..) {
            self.paragraphs.push(text);
        }
        self.positioned.append(&mut sorted.positioned);
        Some(())
    }
}

#[derive(Default)]
struct Level<'a> {
    children: Vec<Child<'a>>,
    flex: Scratch,
    live: Vec<Option<Nested>>,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
struct Given {
    inline: u32,
    block: Height,
    pct_inline: Option<u32>,
    pct_block: Option<u32>,
    grown: bool,
    definite: bool,
    content_sized: bool,
}

#[derive(Clone, Copy, Eq, Hash, PartialEq)]
enum Height {
    Auto,
    Assigned(u32),
    Any,
}

impl Given {
    fn any_height(self) -> Self {
        Self {
            block: Height::Any,
            pct_block: None,
            grown: false,
            definite: false,
            ..self
        }
    }

    fn new(id: BoxId, space: &ConstraintSpace, inline: f32, block: Option<f32>) -> Self {
        Self {
            inline: inline.to_bits(),
            block: block.map_or(Height::Auto, |h| Height::Assigned(h.to_bits())),
            pct_inline: space.pct_inline.map(f32::to_bits),
            pct_block: space.pct_block.map(f32::to_bits),
            grown: space.grown_box == Some(id),
            definite: space.definite_block,
            content_sized: space.content_sized == Some(id),
        }
    }
}

#[derive(Clone, Copy)]
struct Answer {
    inline: f32,
    size: ItemSize,
    reads_height: bool,
}

struct Nested {
    start: Mark,
    end: Mark,
    given: Given,
    answer: Answer,
    complete: bool,
    order: usize,
}

trait Adapter {
    fn layout(&mut self, items: &mut Items<'_, '_, '_>) -> Option<ItemSize>;
    fn positioned(&self, _items: &mut Items<'_, '_, '_>) {}
}

struct Items<'s, 'a, 'r> {
    sweep: &'s mut Sweep<'a, 'r>,
    children: &'s [Child<'a>],
    style: &'a BoxStyle,
    used: Used,
    space: &'s ConstraintSpace,
    parent: u32,
    live: &'s mut [Option<Nested>],
}

impl Items<'_, '_, '_> {
    fn cached(&self, i: usize, key: Given, final_place: bool) -> Option<(Answer, bool, bool)> {
        if let Some(r) = self.live[i].as_ref().filter(|r| r.complete || !final_place) {
            if r.given == key || (!r.answer.reads_height && r.given.any_height() == key) {
                return Some((r.answer, r.complete, true));
            }
        }
        if final_place {
            return None;
        }
        let answer = self.sweep.work.memo.get(&(self.children[i].id, key))?;
        Some((*answer, false, false))
    }

    fn answer(
        &mut self,
        i: usize,
        inline: f32,
        block: Option<f32>,
        space: &ConstraintSpace,
        place: bool,
    ) -> Answer {
        let child = self.children[i];
        let given = Given::new(child.id, space, inline, block);
        let final_place = place && !self.sweep.work.trial;
        if let Some((answer, complete, live)) = self.cached(i, given, final_place) {
            self.sweep.records.stats.hits += usize::from(!place || !live);
            self.sweep.work.incomplete |= place && !complete;
            return answer;
        }
        let basis = space.pct_inline.unwrap_or(self.used.width);
        if let Some(height) = block {
            if let Some((mut answer, complete, _)) = self.cached(i, given.any_height(), final_place)
            {
                self.sweep.work.incomplete |= place && !complete;
                answer.size.block = height + resolve(child.style, basis, None).edges_y;
                self.sweep.records.stats.reused += 1;
                return answer;
            }
        }
        let sweep = &mut self.sweep;
        if let Some(last) = self.live[i].take() {
            sweep.records.discard(last);
        }
        let start = sweep.records.mark();
        sweep.records.stats.layout(child.id);
        let mut used = resolve(child.style, basis, space.pct_block);
        used.width = inline;
        used.height = block;
        if block.is_some() {
            used.min_height = 0.0;
            used.max_height = f32::INFINITY;
        }
        let trial = std::mem::replace(&mut sweep.work.trial, !final_place);
        let pending = std::mem::take(&mut sweep.work.incomplete);
        let answer = sweep.item(child, self.parent, used, space);
        let complete = !std::mem::replace(&mut sweep.work.incomplete, pending);
        sweep.work.trial = trial;
        sweep.work.incomplete |= place && !complete;
        self.live[i] = Some(Nested {
            start,
            end: sweep.records.mark(),
            given,
            answer,
            complete,
            order: child.order,
        });
        let memo = &mut sweep.work.memo;
        if !answer.reads_height {
            memo.insert((child.id, given.any_height()), answer);
        }
        if answer.reads_height || block.is_none() {
            memo.insert((child.id, given), answer);
        }
        answer
    }

    fn place(
        &mut self,
        i: usize,
        inline: f32,
        block: Option<f32>,
        space: &ConstraintSpace,
        rect: PhysicalRect,
    ) -> Option<bool> {
        self.answer(i, inline, block, space, true);
        if self.sweep.work.incomplete {
            return Some(false);
        }
        let range = self.live[i].as_ref()?;
        let root = self.sweep.records.blocks.get_mut(range.start.block)?;
        root.x = rect.x;
        root.y = rect.y;
        root.width = rect.width;
        root.height = rect.height;
        root.reach_bottom = root.reach_bottom.max(rect.height);
        Some(true)
    }
}

impl<'a> Sweep<'a, '_> {
    fn item(
        &mut self,
        child: Child<'a>,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Answer {
        let result = (|| {
            let node = child.node.node_id.ok_or("anonymous")?;
            let el = self.doc.element(node).ok_or("text")?;
            let style = self.styles.of(el).ok_or("style")?;
            match child.node.kind {
                BoxKind::Block => self.nested(node, style, parent, used),
                BoxKind::Replaced => Err("replaced"),
                BoxKind::Flex => self.container(child.id, parent, used, space),
                BoxKind::Grid => Err("grid"),
                BoxKind::Table => Err("table"),
                _ => Err("other"),
            }
        })();
        let reason = match result.and_then(|id| self.records.blocks.get(id).ok_or("missing")) {
            Ok(root) => {
                let baseline = |v: f32| (!v.is_nan()).then_some(v);
                return Answer {
                    inline: root.width,
                    size: ItemSize {
                        block: root.height,
                        first: baseline(root.first_baseline),
                        last: baseline(root.last_baseline),
                    },
                    reads_height: child.node.kind == BoxKind::Flex
                        || self.context().reads_own_height(child.id, space),
                };
            }
            Err(reason) => reason,
        };
        *self.records.stats.leaves.entry(reason).or_default() += 1;
        self.records.stats.live += 1;
        let answer = probe(&mut self.context(), child, space);
        let island = Island {
            first_baseline: answer.size.first.unwrap_or(NO_BASELINE),
            last_baseline: answer.size.last.unwrap_or(NO_BASELINE),
            ..Island::default()
        };
        if let Some(root) = self.records.blocks.get(parent) {
            let node = child.node.node_id.unwrap_or(root.node);
            let id = self.push_island_at(parent, node, &island);
            if let Some(leaf) = self.records.blocks.get_mut(id) {
                leaf.width = answer.inline;
                if child.node.node_id.is_none() {
                    leaf.flags |= RECORD_ANONYMOUS;
                }
            }
        }
        answer
    }

    pub(in crate::sweep) fn flow_flex(
        &mut self,
        index: usize,
        node: NodeId,
        style: u32,
    ) -> Option<(u32, Island)> {
        let own = &self.styles.get(style).style;
        if own.display != DisplayMode::Flex || self.has_floats() {
            return None;
        }
        let layout = self.islands.layout;
        let id = layout.fragments.get(layout.fragment_of(node)?)?.box_id;
        let parent = &self.state.frames[index];
        let used = resolve(own, parent.used.width, parent.used.height);
        let mut space = ConstraintSpace::for_viewport(
            self.doc.viewport().width,
            self.doc.viewport().height,
            WritingMode::HorizontalTb,
            own.direction,
            self.doc.is_quirks_mode(),
        );
        space.pct_inline = Some(parent.used.width);
        space.pct_block = parent.used.height;
        space.fixed_block = None;
        let x = parent.used.edge_left + used.margin_left + used.shift.0;
        let result = self.container(id, parent.record, used, &space);
        if self.work.depth == 0 {
            self.records.stats.finish();
            self.work.memo.clear();
        }
        let record = result.ok()?;
        let root = self.records.blocks.get_mut(record)?;
        root.x = x;
        let island = Island {
            rect: root.rect(),
            margin_top: used.margin_top,
            margin_bottom: used.margin_bottom,
            first_baseline: root.first_baseline,
            last_baseline: root.last_baseline,
            through: None,
        };
        Some((record, island))
    }

    fn container(
        &mut self,
        id: BoxId,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Result<u32, &'static str> {
        if self.work.depth >= 64 {
            return Err("depth");
        }
        let boxes = self.islands.layout.boxes;
        let own = boxes.get(id).ok_or("missing")?;
        let node = own.node_id.ok_or("anonymous")?;
        let mut level = self.work.levels.pop().unwrap_or_default();
        let count = children(boxes, id, &mut level.children).ok_or("missing")?;
        level.live.clear();
        level.live.resize_with(count, || None);
        let mark = self.records.mark();
        let record = self.push_island_at(parent, node, &Island::default());
        let start = self.records.mark();
        self.work.depth += 1;
        let mut items = Items {
            sweep: self,
            children: &level.children,
            style: boxes.style_by_id(own.style_id),
            used,
            space,
            parent: record,
            live: &mut level.live,
        };
        let adapter: &mut dyn Adapter = &mut level.flex;
        let result = adapter.layout(&mut items).and_then(|size| {
            let sweep = &mut items.sweep;
            sweep
                .records
                .order(start, items.live, &mut sweep.work.sorted)?;
            adapter.positioned(&mut items);
            Some(size)
        });
        self.work.depth -= 1;
        self.work.levels.push(level);
        let Some(size) = result else {
            self.records.rollback(mark);
            return Err("kernel");
        };
        self.records.stats.container(id);
        let end = self.records.blocks.len();
        let root = self.records.blocks.get_mut(record).ok_or("missing")?;
        root.flags = 0;
        root.end = end;
        root.width = used.width + used.edges_x;
        root.height = size.block;
        root.reach_bottom = size.block;
        root.margin_top = used.margin_top;
        root.margin_bottom = used.margin_bottom;
        root.first_baseline = size.first.unwrap_or(NO_BASELINE);
        root.last_baseline = size.last.unwrap_or(NO_BASELINE);
        Ok(record)
    }
}
