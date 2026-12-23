// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Complete a formatting context without moving the outer walk's cursor.

use std::collections::BTreeMap;
use std::ops::Range;

use rustc_hash::FxHashMap;
use wave_dom::NodeId;

use super::{PositionedRecord, Records, Sweep, NO_BASELINE, NO_RECORD};
use crate::box_tree::BoxKind;
use crate::context::ConstraintSpace;
use crate::fc::flex::helpers::is_oof;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, FlexDirection, FlexWrap};
use crate::sweep::flex::{Container, Intrinsic, ItemInfo, ItemSize, ItemSizes, Scratch};
use crate::sweep::flex_probe::{children, config, Answers, Child};
use crate::sweep::flow::{resolve, Used, FRAME_PLACED};
use crate::sweep::island::{Island, Reason, REASONS};
use crate::sweep::record::{BlockRecord, ParagraphRecord, RECORD_ANONYMOUS, RECORD_DEAD};
use crate::sweep::styles::is_special;
use crate::BoxId;

#[derive(Debug, Default)]
pub(in crate::sweep) struct Stats {
    handled: usize,
    leaves: BTreeMap<&'static str, usize>,
    flex: usize,
    items: usize,
    at: usize,
    intrinsic: usize,
    live: usize,
    hits: usize,
    reused: usize,
    layouts: usize,
    max: usize,
    twice: usize,
    more: usize,
}

impl Stats {
    pub(in crate::sweep) fn json(&self) -> String {
        format!(
            ",\"nested\":{},\"leaves\":{:?},\"flex\":{},\"items\":{},\"at\":{},\"intrinsic\":{},\
             \"liveAt\":{},\"hits\":{},\"reused\":{},\"layouts\":{},\"max\":{},\"twice\":{},\"more\":{}",
            self.handled, self.leaves, self.flex, self.items, self.at, self.intrinsic, self.live,
            self.hits, self.reused, self.layouts, self.max, self.twice, self.more
        )
    }
}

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
        self.start_at(node, style, parent, used);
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

    fn start_at(&mut self, node: NodeId, style: u32, parent: u32, used: Used) {
        let index = self.build_frame(node, style, used, parent, true);
        self.state.frames[index].flags |= FRAME_PLACED;
        self.start_generated(index);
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
    counts: FxHashMap<BoxId, Count>,
    sorted: Sorted,
}

#[derive(Default)]
struct Count {
    layouts: usize,
    flex: bool,
}

#[derive(Default)]
struct Sorted {
    blocks: Vec<BlockRecord>,
    paragraphs: Vec<ParagraphRecord>,
    positioned: Vec<PositionedRecord>,
}

impl Records {
    fn discard(&mut self, last: Nested) {
        if last.records.end == self.blocks.len() {
            self.rollback(last.start);
        } else if let Some(root) = self.blocks.get_mut(last.records.start) {
            root.flags |= RECORD_DEAD;
        }
    }

    // Only when trials left holes or order differs, gather the live ranges in tree order.
    fn order(&mut self, start: Mark, live: &mut [Option<Nested>], sorted: &mut Sorted) {
        live.sort_unstable_by_key(|item| item.as_ref().map(|item| item.order));
        let mut next = start.block;
        let ordered = live.iter().flatten().all(|item| {
            let ok = item.records.start == next;
            next = item.records.end;
            ok
        });
        if ordered && next == self.blocks.len() {
            return;
        }
        for item in live.iter().flatten() {
            let base = start.block + sorted.blocks.len() as u32;
            let paragraph = start.paragraph + sorted.paragraphs.len() as u32;
            let shift = |id| base + (id - item.start.block);
            for index in item.records.clone() {
                let mut block = *self.blocks.get(index).expect("item block");
                if index != item.start.block {
                    block.parent = shift(block.parent);
                }
                block.end = shift(block.end);
                sorted.blocks.push(block);
            }
            for index in item.start.paragraph..item.end.paragraph {
                let mut text = *self.paragraphs.get(index).expect("item paragraph");
                text.block = shift(text.block);
                sorted.paragraphs.push(text);
            }
            for &pos in &self.positioned[item.start.positioned..item.end.positioned] {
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
    }
}

#[derive(Default)]
struct Level<'a> {
    children: Vec<Child<'a>>,
    kernel: Scratch,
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
    size: ItemSize,
    reads_height: bool,
}

struct Nested {
    records: Range<u32>,
    start: Mark,
    end: Mark,
    given: Given,
    answer: Answer,
    complete: bool,
    order: usize,
}

struct Items<'s, 'a, 'r> {
    sweep: &'s mut Sweep<'a, 'r>,
    children: &'s [Child<'a>],
    container: &'s Container<'a>,
    space: &'s ConstraintSpace,
    parent: u32,
    live: &'s mut [Option<Nested>],
}

impl ItemSizes for Items<'_, '_, '_> {
    fn style(&self, item: usize) -> &BoxStyle {
        self.children[item].style
    }

    fn info(&self, item: usize) -> ItemInfo {
        self.children[item].info(self.sweep.islands.layout.boxes)
    }

    fn intrinsic(&mut self, item: usize, stretch: Option<f32>, kind: Intrinsic) -> (f32, f32) {
        self.sweep.records.stats.intrinsic += 1;
        self.ask(|a| a.intrinsic(item, stretch, kind))
    }

    fn notices_height(&mut self, item: usize, given: bool) -> bool {
        self.ask(|a| a.notices_height(item, given))
    }

    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> ItemSize {
        self.sweep.records.stats.at += 1;
        if is_oof(self.style(item)) {
            self.sweep.records.stats.live += 1;
            return self.ask(|a| a.at(item, inline, block));
        }
        self.answer(item, inline, block, false)
    }
}

impl Items<'_, '_, '_> {
    fn ask<T>(&mut self, f: impl FnOnce(&mut Answers<'_, '_>) -> T) -> T {
        let sweep = &mut self.sweep;
        let mut ctx = LayoutCtx::new(
            Some(sweep.doc),
            sweep.islands.layout.boxes,
            sweep.finder.text,
            &mut sweep.work.fragments,
            &mut sweep.work.cache,
        );
        f(&mut Answers {
            ctx: &mut ctx,
            children: self.children,
            cfg: config(self.container, self.space),
            intrinsic: 0,
            at: 0,
        })
    }

    fn answer(&mut self, i: usize, inline: f32, block: Option<f32>, place: bool) -> ItemSize {
        let child = self.children[i];
        let space = self.ask(|a| a.item_space(i, inline, block));
        let given = Given::new(child.id, &space, inline, block);
        let key = (child.id, given);
        let sweep = &mut self.sweep;
        let final_place = place && !sweep.work.trial;
        if let Some(last) = self.live[i].as_ref().filter(|r| r.complete || !final_place) {
            if last.given == given {
                if !place {
                    sweep.records.stats.hits += 1;
                }
                if place && !last.complete {
                    sweep.work.incomplete = true;
                }
                return last.answer.size;
            }
            if let Some(height) = block.filter(|_| {
                !last.answer.reads_height && given.any_height() == last.given.any_height()
            }) {
                sweep.work.incomplete |= place && !last.complete;
                let mut size = last.answer.size;
                let used = resolve(child.style, self.container.inline, None);
                size.block = height + used.edges_y;
                sweep.records.stats.reused += 1;
                return size;
            }
        }
        // A trial needs the size, not another copy of a descendant that has already closed.
        // Only the final placement can rebuild a range missing from a memoized answer.
        if !final_place {
            if let Some(answer) = sweep.work.memo.get(&key) {
                sweep.records.stats.hits += 1;
                sweep.work.incomplete |= place;
                return answer.size;
            }
            if let Some(height) = block {
                if let Some(answer) = sweep.work.memo.get(&(child.id, given.any_height())) {
                    sweep.records.stats.reused += 1;
                    sweep.work.incomplete |= place;
                    let mut size = answer.size;
                    size.block = height + resolve(child.style, self.container.inline, None).edges_y;
                    return size;
                }
            }
        }
        if let Some(last) = self.live[i].take() {
            sweep.records.discard(last);
        }
        let start = sweep.records.mark();
        sweep.work.counts.entry(child.id).or_default().layouts += 1;
        let mut used = resolve(child.style, self.container.inline, space.pct_block);
        used.width = inline;
        used.height = block;
        if block.is_some() {
            used.min_height = 0.0;
            used.max_height = f32::INFINITY;
        }
        let trial = std::mem::replace(&mut sweep.work.trial, !final_place);
        let pending = std::mem::take(&mut sweep.work.incomplete);
        let result = sweep.item(child, self.parent, used, &space);
        let complete = !std::mem::replace(&mut sweep.work.incomplete, pending);
        sweep.work.trial = trial;
        sweep.work.incomplete |= place && !complete;
        let (size, reads_height) = match result {
            Ok(record) => {
                let root = sweep.records.blocks.get(record).expect("completed item");
                let baseline = |v: f32| (!v.is_nan()).then_some(v);
                let size = ItemSize {
                    block: root.height,
                    first: baseline(root.first_baseline),
                    last: baseline(root.last_baseline),
                };
                let reads = child.node.kind == BoxKind::Flex || self.notices_height(i, true);
                (size, reads)
            }
            Err(reason) => {
                *sweep.records.stats.leaves.entry(reason).or_default() += 1;
                sweep.records.stats.live += 1;
                let size = self.ask(|a| a.at(i, inline, block));
                self.leaf(child, size);
                (size, true)
            }
        };
        let end = self.sweep.records.mark();
        let answer = Answer { size, reads_height };
        self.live[i] = Some(Nested {
            records: start.block..end.block,
            start,
            end,
            given,
            answer,
            complete,
            order: child.order,
        });
        let memo = &mut self.sweep.work.memo;
        if !reads_height {
            memo.insert((child.id, given.any_height()), answer);
        }
        if reads_height || block.is_none() {
            memo.insert(key, answer);
        }
        size
    }

    fn leaf(&mut self, child: Child<'_>, size: ItemSize) {
        let parent = self
            .sweep
            .records
            .blocks
            .get(self.parent)
            .expect("flex root");
        let node = child.node.node_id.unwrap_or(parent.node);
        let island = Island {
            first_baseline: size.first.unwrap_or(NO_BASELINE),
            last_baseline: size.last.unwrap_or(NO_BASELINE),
            ..Island::default()
        };
        let id = self.sweep.push_island_at(self.parent, node, &island);
        if child.node.node_id.is_none() {
            self.sweep.records.blocks.get_mut(id).expect("leaf").flags |= RECORD_ANONYMOUS;
        }
    }

    fn place(&mut self, kernel: &Scratch) {
        for (i, rect) in kernel.rects.iter().enumerate() {
            let (inline, block) = kernel.constraint(self.container, i);
            self.answer(i, inline, block, true);
            if self.sweep.work.incomplete {
                return;
            }
            let range = self.live[i].as_ref().expect("placed item");
            let records = &mut self.sweep.records.blocks;
            let root = records.get_mut(range.records.start).expect("item root");
            root.x = rect.x;
            root.y = rect.y;
            root.width = rect.width;
            root.height = rect.height;
            root.reach_bottom = root.reach_bottom.max(rect.height);
        }
    }
}

impl<'a> Sweep<'a, '_> {
    fn item(
        &mut self,
        child: Child<'a>,
        parent: u32,
        used: Used,
        space: &ConstraintSpace,
    ) -> Result<u32, &'static str> {
        let node = child.node.node_id.ok_or("anonymous")?;
        let el = self.doc.element(node).ok_or("text")?;
        let style = self.styles.of(el).ok_or("style")?;
        match child.node.kind {
            BoxKind::Block => self.nested(node, style, parent, used),
            BoxKind::Replaced => Err("replaced"),
            BoxKind::Flex => self.flex(child.id, parent, used, space),
            BoxKind::Grid => Err("grid"),
            BoxKind::Table => Err("table"),
            _ => Err("other"),
        }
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
        let result = self.flex(id, parent.record, used, &space);
        if self.work.depth == 0 {
            self.finish_questions();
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

    fn finish_questions(&mut self) {
        let stats = &mut self.records.stats;
        for (_, entry) in self.work.counts.drain() {
            stats.flex += usize::from(entry.flex);
            let count = entry.layouts;
            if count == 0 {
                continue;
            }
            stats.items += 1;
            stats.layouts += count;
            stats.max = stats.max.max(count);
            stats.twice += usize::from(count == 2);
            stats.more += usize::from(count > 2);
        }
        self.work.memo.clear();
    }

    fn flex(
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
        let style = boxes.style_by_id(own.style_id);
        let width = used.width + used.edges_x;
        let origin = if style.direction == Direction::Ltr {
            used.edge_left
        } else {
            style.border[1] + style.padding[1].resolve(space.pct_inline.unwrap_or(0.0))
        };
        let container = Container {
            style,
            inline: used.width,
            block: used.height,
            resolved_limits: Some((used.min_height, used.max_height)),
            origin: (origin, used.edge_top),
            edges: used.edges_y,
            physical: PhysicalSize {
                width,
                height: used.height.unwrap_or(0.0) + used.edges_y,
            },
            main_reverse: matches!(
                style.flex_direction,
                FlexDirection::RowReverse | FlexDirection::ColumnReverse
            ),
            cross_reverse: style.flex_wrap == FlexWrap::WrapReverse,
        };
        let mut level = self.work.levels.pop().unwrap_or_default();
        let count = children(boxes, id, &mut level.children).map_err(|_| "missing")?;
        level.live.clear();
        level.live.resize_with(count, || None);
        let mark = self.records.mark();
        let record = self.push_island_at(parent, node, &Island::default());
        let start = self.records.mark();
        self.work.depth += 1;
        let mut items = Items {
            sweep: self,
            children: &level.children,
            container: &container,
            space,
            parent: record,
            live: &mut level.live,
        };
        let result = container.layout(level.children.len(), &mut items, &mut level.kernel);
        if result.is_ok() {
            items.place(&level.kernel);
            self.records
                .order(start, &mut level.live, &mut self.work.sorted);
            for (child, &position) in level.children[count..].iter().zip(&level.kernel.positioned) {
                if let Some(node) = child.node.node_id {
                    self.records.positioned.push(PositionedRecord {
                        node,
                        block: record,
                        paragraph: NO_RECORD,
                        line: 0,
                        offset: 0.0,
                        position: Some(position),
                    });
                }
            }
        }
        self.work.depth -= 1;
        self.work.levels.push(level);
        let Ok(size) = result else {
            self.records.rollback(mark);
            return Err("kernel");
        };
        self.work.counts.entry(id).or_default().flex = true;
        let end = self.records.blocks.len();
        let root = self.records.blocks.get_mut(record).expect("flex root");
        root.flags = 0;
        root.end = end;
        root.width = width;
        root.height = size.block;
        root.reach_bottom = size.block;
        root.margin_top = used.margin_top;
        root.margin_bottom = used.margin_bottom;
        root.first_baseline = size.first.unwrap_or(NO_BASELINE);
        root.last_baseline = size.last.unwrap_or(NO_BASELINE);
        Ok(record)
    }
}
