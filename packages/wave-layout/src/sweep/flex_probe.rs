// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Compare the flex kernel with live placements. Trials use separate fragments and caches.

use std::collections::BTreeMap;
use wave_dom::Document;
use wave_text::TextContext;

use super::flex::{Container, Refusal, Scratch};
use super::walk::nested::{children, config, Answers, Child};
use super::probe::OldPage as OldLayout;
use crate::box_tree::{BoxKind, BoxNode};
use crate::context::{ConstraintSpace, OofStaticPosition};
use crate::fc::flex::helpers::{effective_align, is_oof, oof_static_position};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentTree, LayoutCache};
use crate::geometry::{Direction, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{AlignValue, BoxStyle, FlexDirection, FlexWrap};
use crate::{FragmentId, LayoutEngine};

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
        let in_flow =
            children(old.boxes, fragment.box_id, &mut self.children).ok_or(Refusal::Missing)?;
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
            pct_block: space.pct_block,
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
        let mut store = super::width_store::WidthStore::default();
        let mut answers = Answers {
            ctx,
            store: &mut store,
            children: &self.children,
            cfg: &cfg,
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
                answers.cfg,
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
