// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compare the flex kernel with live placements. Trials use separate fragments and caches.

use std::collections::BTreeMap;
use wave_dom::Document;
use wave_text::TextContext;

use super::flex::{Container, Intrinsic, ItemInfo, ItemSize, ItemSizes, Refusal, Scratch};
use super::island::OldLayout;
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::context::{ConstraintSpace, OofStaticPosition};
use crate::fc::flex::helpers::{
    child_space, effective_align, is_oof, is_table, item_child_space, measure_space_cfg,
    notices_height, oof_static_position, set_item_block_basis,
};
use crate::fc::flex::Cfg;
use crate::fc::replaced_oof::fills_available;
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, FlexDirection, FlexWrap};
use crate::{BoxId, FragmentId, LayoutEngine};

#[derive(Clone, Copy)]
pub(super) struct Child<'a> {
    pub id: BoxId,
    pub node: &'a BoxNode,
    pub style: &'a BoxStyle,
    pub order: usize,
}

impl Child<'_> {
    pub(super) fn info(&self, boxes: &BoxTree) -> ItemInfo {
        let meta = boxes.meta_of(self.node);
        let replaced = self.node.kind == BoxKind::Replaced;
        ItemInfo {
            ratio: meta.aspect_ratio,
            fills_available: replaced && fills_available(self.style, meta),
            table: is_table(self.node.kind),
            replaced,
        }
    }
}

pub(super) struct Answers<'a, 'b> {
    pub ctx: &'a mut LayoutCtx<'b>,
    pub children: &'a [Child<'a>],
    pub cfg: Cfg<'a>,
    pub intrinsic: usize,
    pub at: usize,
}

impl ItemSizes for Answers<'_, '_> {
    fn style(&self, item: usize) -> &BoxStyle {
        self.children[item].style
    }

    fn info(&self, item: usize) -> ItemInfo {
        self.children[item].info(self.ctx.boxes)
    }

    fn intrinsic(&mut self, item: usize, stretch: Option<f32>, kind: Intrinsic) -> (f32, f32) {
        self.intrinsic += 1;
        let child = &self.children[item];
        let mut space = measure_space_cfg(&self.cfg);
        if is_oof(child.style) {
            let sizes = self.ctx.measure_intrinsic(child.id, &space);
            return (sizes.min_content, sizes.max_content);
        }
        if is_table(child.node.kind) && kind != Intrinsic::TableFloor {
            space.pct_inline = None;
            space.fixed_inline = None;
        }
        if let Some(height) = stretch {
            space.pct_block = stretch;
            space.fixed_block = stretch;
            space.available.block = height;
        }
        if self.cfg.is_row && kind != Intrinsic::TableFloor {
            set_item_block_basis(
                &mut space,
                child.node.kind,
                child.style,
                self.cfg.content_block,
                stretch,
            );
            space.ignore_preferred_inline = kind == Intrinsic::Content;
            if space.ignore_preferred_inline
                && child.node.kind == BoxKind::Replaced
                && child.style.width.has_percentage()
                && self.ctx.boxes.meta_of(child.node).is_form_control
            {
                space.pct_inline = None;
                space.fixed_inline = None;
            }
        }
        let sizes = if !self.cfg.is_row && kind == Intrinsic::Preferred {
            self.ctx
                .measure_for_width(child.id, &space, child.style.width)
        } else {
            self.ctx.measure_intrinsic(child.id, &space)
        };
        (sizes.min_content, sizes.max_content)
    }

    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> ItemSize {
        self.at += 1;
        let child = &self.children[item];
        let space = self.item_space(item, inline, block);
        let m = self.ctx.probe(child.id, &space);
        let mode = self.cfg.style.writing_mode;
        ItemSize {
            block: m.block_size(mode),
            first: m.block_baseline(mode, false),
            last: m.block_baseline(mode, true),
        }
    }

    fn notices_height(&mut self, item: usize, given: bool) -> bool {
        notices_height(self.ctx, &self.cfg, self.children[item].id, given)
    }
}

impl Answers<'_, '_> {
    pub(super) fn item_space(
        &self,
        item: usize,
        inline: f32,
        block: Option<f32>,
    ) -> ConstraintSpace {
        let child = &self.children[item];
        let mut space = item_child_space(
            self.ctx,
            &self.cfg,
            child.id,
            inline,
            block.unwrap_or(0.0),
            block.is_some(),
        );
        if is_oof(child.style) {
            space = child_space(&self.cfg, inline, 0.0, false);
        } else if self.cfg.is_row {
            if block.is_none()
                && (is_table(child.node.kind)
                    || matches!(child.node.kind, BoxKind::Grid | BoxKind::Flex))
                && [
                    child.style.height,
                    child.style.min_height,
                    child.style.max_height,
                ]
                .iter()
                .any(|v| v.has_percentage())
            {
                space.pct_block = self.cfg.content_block;
            }
            space.definite_block = block.is_some() && child.style.height.is_auto();
        } else if block.is_none() {
            if !child.style.height.is_auto()
                || child.style.aspect_ratio.is_some()
                || is_table(child.node.kind)
            {
                space.content_sized = Some(child.id);
            }
        } else {
            let has_basis = child
                .style
                .flex_basis
                .resolve(self.cfg.content_block)
                .is_some()
                || child.style.height.resolve(self.cfg.content_block).is_some();
            let grown = self.cfg.content_block.is_none()
                && (!has_basis || child.style.flex_basis.has_percentage());
            space.grown_box = grown.then_some(child.id);
            space.definite_block = !grown;
        }
        space
    }
}

#[derive(Default)]
struct Report {
    handled: usize,
    equal: usize,
    items: usize,
    positioned: usize,
    intrinsic: usize,
    at: usize,
    refused: BTreeMap<Refusal, usize>,
    differences: Vec<String>,
}

fn static_bits(pos: OofStaticPosition) -> ([u32; 2], [Option<u32>; 2], [bool; 2]) {
    (
        [pos.x.to_bits(), pos.y.to_bits()],
        [
            pos.x_center.map(f32::to_bits),
            pos.y_center.map(f32::to_bits),
        ],
        [pos.x_end, pos.y_end],
    )
}

fn values(rect: PhysicalRect) -> [f32; 4] {
    [rect.x, rect.y, rect.width, rect.height]
}

impl Report {
    fn difference(&mut self, id: FragmentId, message: impl FnOnce() -> String) {
        if self.differences.len() < 5 {
            self.differences
                .push(format!("fragment {}: {}", id.index(), message()));
        }
    }

    fn json(self) -> String {
        let containers = self.handled + self.refused.values().sum::<usize>();
        let reasons = self
            .refused
            .iter()
            .map(|(k, v)| format!("\"{k:?}\":{v}"))
            .collect::<Vec<_>>()
            .join(",");
        let per = |n: usize| n as f64 / self.items.max(1) as f64;
        let positioned = self.positioned;
        format!("{{\"positioned\":{positioned},\"containers\":{containers},\"handled\":{},\"equal\":{},\"items\":{},\"intrinsic\":{},\"at\":{},\"intrinsicPerItem\":{},\"atPerItem\":{},\"refusals\":{{{reasons}}},\"differences\":{:?}}}", self.handled, self.equal, self.items, self.intrinsic, self.at, per(self.intrinsic), per(self.at), self.differences)
    }
}

fn receives_height(old: OldLayout<'_>, node: &BoxNode, style: &BoxStyle) -> bool {
    if style.height.resolve(None).is_some() {
        return true;
    }
    if is_oof(style) {
        return style.height.has_percentage()
            || (!style.inset[0].is_auto() && !style.inset[2].is_auto());
    }
    let Some(parent) = node.parent.and_then(|id| old.boxes.get(id)) else {
        return false;
    };
    let p = old.boxes.style_by_id(parent.style_id);
    if parent.kind == BoxKind::Grid {
        return style.height.is_auto()
            && effective_align(style.align_self, p.align_items) == AlignValue::Stretch
            && !style.margin[0].is_auto()
            && !style.margin[2].is_auto();
    }
    if parent.kind != BoxKind::Flex {
        return style.height.has_percentage() && p.height.resolve(None).is_some();
    }
    if matches!(
        p.flex_direction,
        FlexDirection::Column | FlexDirection::ColumnReverse
    ) {
        return p.height.resolve(None).is_some() || style.flex_basis.resolve(None).is_some();
    }
    effective_align(style.align_self, p.align_items) == AlignValue::Stretch
        && style.height.is_auto()
        && !style.margin[0].is_auto()
        && !style.margin[2].is_auto()
}

pub(super) fn children<'a>(
    boxes: &'a BoxTree,
    parent: BoxId,
    out: &mut Vec<Child<'a>>,
) -> Result<usize, Refusal> {
    out.clear();
    for (order, id) in boxes.children(parent).enumerate() {
        let node = boxes.get(id).ok_or(Refusal::Missing)?;
        out.push(Child {
            id,
            node,
            style: boxes.style_by_id(node.style_id),
            order,
        });
    }
    out.sort_by_key(|c| {
        if is_oof(c.style) {
            (true, 0)
        } else {
            (false, c.style.order)
        }
    });
    Ok(out.partition_point(|c| !is_oof(c.style)))
}

pub(super) fn config<'a>(container: &Container<'a>, space: &'a ConstraintSpace) -> Cfg<'a> {
    let style = container.style;
    let is_row = matches!(
        style.flex_direction,
        FlexDirection::Row | FlexDirection::RowReverse
    );
    Cfg {
        style,
        space,
        is_row,
        main_reverse: container.main_reverse,
        cross_reverse: container.cross_reverse,
        content_inline: container.inline,
        content_block: container.block,
        content_origin_block: container.origin.1,
        main_gap: if is_row {
            style.column_gap.resolve(container.inline)
        } else {
            style.row_gap.resolve(container.block.unwrap_or(0.0))
        },
        is_grown: false,
    }
}

#[derive(Default)]
struct Probe<'a> {
    children: Vec<Child<'a>>,
    scratch: Scratch,
    report: Report,
}

impl<'a> Probe<'a> {
    fn compare(
        &mut self,
        old: OldLayout<'a>,
        ctx: &mut LayoutCtx<'_>,
        id: FragmentId,
        space: &ConstraintSpace,
    ) -> Result<(), Refusal> {
        let fragment = old.fragments.get(id).ok_or(Refusal::Missing)?;
        let node = old.boxes.get(fragment.box_id).ok_or(Refusal::Missing)?;
        let style = old.boxes.style_by_id(node.style_id);
        let in_flow = children(old.boxes, fragment.box_id, &mut self.children)?;
        let rect = old.exact_rect(id).ok_or(Refusal::Missing)?;
        let p = fragment.padding(old.fragments);
        let b = fragment.border(old.fragments);
        let edges = p.top + p.bottom + b.top + b.bottom;
        let inline = (rect.width - (p.right + p.left + b.right + b.left)).max(0.0);
        let block = receives_height(old, node, style).then_some((rect.height - edges).max(0.0));
        let (inline_origin, block_origin) = if style.direction == Direction::Ltr {
            (b.left + p.left, b.top + p.top)
        } else {
            (b.right + p.right, b.top + p.top)
        };
        let main_reverse = matches!(
            style.flex_direction,
            FlexDirection::RowReverse | FlexDirection::ColumnReverse
        );
        let cross_reverse = style.flex_wrap == FlexWrap::WrapReverse;
        let container = Container {
            style,
            inline,
            block,
            resolved_limits: None,
            origin: (inline_origin, block_origin),
            edges,
            physical: PhysicalSize {
                width: rect.width,
                height: rect.height,
            },
            main_reverse,
            cross_reverse,
        };
        let cfg = config(&container, space);
        let mut answers = Answers {
            ctx,
            children: &self.children,
            cfg,
            intrinsic: 0,
            at: 0,
        };
        let result = container.layout(self.children.len(), &mut answers, &mut self.scratch)?;
        let report = &mut self.report;
        report.handled += 1;
        report.items += self.children.len();
        report.positioned += self.children.len() - in_flow;
        report.intrinsic += answers.intrinsic;
        report.at += answers.at;
        let expected = [
            Some(rect.height),
            fragment.first_baseline(),
            fragment.last_baseline(),
        ];
        let got = [Some(result.block), result.first, result.last];
        let bits = |v: Option<f32>| v.map(f32::to_bits);
        let mut equal = expected.map(bits) == got.map(bits);
        if !equal {
            report.difference(id, || {
                format!("height/first/last {got:?} expected {expected:?}")
            });
        }
        // Final fragments store inset-adjusted rects, not static positions. Ask the old
        // solver again with the finished container dimensions before comparing those rects.
        let physical = PhysicalSize {
            width: rect.width,
            height: rect.height,
        };
        let origin = [container.origin.0, container.origin.1];
        for (child, actual) in self.children[in_flow..]
            .iter()
            .zip(&self.scratch.positioned)
        {
            let expected = oof_static_position(
                answers.ctx,
                child.id,
                &answers.cfg,
                (rect.height - edges).max(0.0),
                origin,
                physical,
            );
            if static_bits(*actual) != static_bits(expected) {
                equal = false;
                report.difference(id, || {
                    format!(
                        "static {} {actual:?} expected {expected:?}",
                        child.id.index()
                    )
                });
            }
        }
        let mut placed = old.fragments.children(id).filter_map(|fid| {
            let child = old.fragments.get(fid)?;
            if old.boxes.style(child.box_id).is_some_and(is_oof) {
                return None;
            }
            Some((child.box_id, old.exact_rect(fid)))
        });
        for (child, actual) in self.children.iter().zip(&self.scratch.rects) {
            let expected = placed
                .next()
                .filter(|(box_id, _)| *box_id == child.id)
                .and_then(|(_, rect)| rect)
                .map(values);
            let got = values(*actual);
            if expected.map(|r| r.map(f32::to_bits)) != Some(got.map(f32::to_bits)) {
                equal = false;
                report.difference(id, || {
                    format!("item {} {got:?} expected {expected:?}", child.id.index())
                });
            }
        }
        if placed.next().is_some()
            || in_flow != self.scratch.rects.len()
            || self.children.len() - in_flow != self.scratch.positioned.len()
        {
            equal = false;
            report.difference(id, || "item count differs".into());
        }
        report.equal += usize::from(equal);
        Ok(())
    }
}

/// Check every flex placement reachable from the finished layout root.
pub fn flex_probe(engine: &LayoutEngine, doc: &Document, text: &mut TextContext) -> String {
    let old = OldLayout {
        boxes: &engine.boxes,
        fragments: &engine.fragments,
        backup: &engine.round_backup,
    };
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(Some(doc), old.boxes, text, &mut fragments, &mut cache);
    let mut space = ConstraintSpace::for_viewport(
        doc.viewport().width,
        doc.viewport().height,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        doc.is_quirks_mode(),
    );
    space.pct_block = None;
    space.fixed_block = None;
    let mut probe = Probe::default();
    let mut stack: Vec<_> = old.fragments.root().into_iter().collect();
    while let Some(id) = stack.pop() {
        stack.extend(old.fragments.children(id));
        let Some(node) = old.fragments.get(id).and_then(|f| old.boxes.get(f.box_id)) else {
            continue;
        };
        if node.kind != BoxKind::Flex {
            continue;
        }
        if let Err(reason) = probe.compare(old, &mut ctx, id, &space) {
            *probe.report.refused.entry(reason).or_default() += 1;
        }
    }
    probe.report.json()
}
