// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Atomic inline boxes that the sweep lays out itself for the line breaker.

use wave_dom::NodeId;

use super::Sweep;
use crate::box_builder::{is_replaced_tag, shows_alt_text};
use crate::context::ConstraintSpace;
use crate::fc::block::{logical_inline_extent, reproject_space, resolve_edges};
use crate::fc::inline::{live_atomic, AtomicSpec};
use crate::geometry::{PhysicalEdges, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, DisplayMode, OverflowMode};
use crate::sweep::flow::resolve_in;
use crate::sweep::island::{Island, Reason};
use crate::sweep::record::{
    BlockCold, BlockRecord, NO_BASELINE, RECORD_ATOMIC, RECORD_FLOATED, RECORD_POSITIONED,
};
use crate::sweep::replaced;

fn margins_of(style: &BoxStyle, basis: f32) -> PhysicalEdges {
    let values = style.margin.map(|value| {
        value
            .resolve(Some(basis))
            .filter(|value| value.is_finite())
            .unwrap_or(0.0)
    });
    PhysicalEdges {
        top: values[0],
        right: values[1],
        bottom: values[2],
        left: values[3],
    }
}

fn clips(style: &BoxStyle) -> bool {
    let clips = |mode| !matches!(mode, OverflowMode::Visible | OverflowMode::Clip);
    clips(style.overflow_x) || clips(style.overflow_y)
}

fn baseline_of(
    height: f32,
    first: f32,
    last: f32,
    style: &BoxStyle,
    margin_bottom: f32,
    content_bottom: Option<f32>,
    inside: Option<f32>,
) -> f32 {
    if clips(style) {
        return height + margin_bottom;
    }
    if !last.is_nan() {
        last
    } else if !first.is_nan() {
        first
    } else if let Some(inside) = inside {
        inside
    } else {
        content_bottom.unwrap_or(height + margin_bottom)
    }
}

fn container_baseline(
    height: f32,
    first: f32,
    last: f32,
    display: DisplayMode,
    style: &BoxStyle,
    margin_bottom: f32,
    content_bottom: Option<f32>,
    inside: Option<f32>,
) -> f32 {
    let fallback = height + margin_bottom;
    if display == DisplayMode::InlineBlock {
        baseline_of(
            height,
            first,
            last,
            style,
            margin_bottom,
            content_bottom,
            inside,
        )
    } else if !first.is_nan() {
        first
    } else if !last.is_nan() {
        last
    } else {
        fallback
    }
}

impl Sweep<'_, '_> {
    /// The baseline an inline-block takes from its last in-flow child, as `inline_block_baseline`.
    fn inline_block_child_baseline(&mut self, mut record: u32) -> Option<f32> {
        let mut top = 0.0f32;
        loop {
            let end = self.records.blocks.get(record)?.end;
            let mut found = None;
            for index in record + 1..end {
                let child = *self.records.blocks.get(index)?;
                let cold = *self.records.blocks.cold(index)?;
                if child.parent != record || child.flags & (RECORD_FLOATED | RECORD_POSITIONED) != 0
                {
                    continue;
                }
                let Some(style_id) = self
                    .doc
                    .element(child.node)
                    .and_then(|el| self.styles.of(el))
                else {
                    continue;
                };
                let style = &self.styles.get(style_id).style;
                if matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable)
                    || style.hides_baselines()
                {
                    continue;
                }
                if clips(style) {
                    found = Some((child.y + child.height + cold.margin_bottom, None));
                } else if !cold.last_baseline.is_nan() {
                    found = Some((child.y + cold.last_baseline, None));
                } else if !cold.first_baseline.is_nan() {
                    found = Some((child.y + cold.first_baseline, None));
                }
            }
            let (offset, next) = found?;
            top += offset;
            match next {
                Some(next) => record = next,
                None => return Some(top),
            }
        }
    }

    fn atomic_space(
        &self,
        style: &BoxStyle,
        inline: f32,
        height_basis: Option<f32>,
    ) -> ConstraintSpace {
        let mut space = ConstraintSpace::for_viewport(
            self.viewport_width(),
            self.doc.viewport().height,
            style.writing_mode,
            style.direction,
            self.doc.is_quirks_mode(),
        );
        space.pct_inline = Some(inline);
        space.fixed_inline = Some(inline);
        space.available.inline = inline;
        space.available.block = height_basis.unwrap_or(space.available.block);
        space.pct_block = height_basis;
        space.fixed_block = None;
        space.definite_block = false;
        space.is_new_bfc = false;
        space
    }

    fn replaced_atomic(
        &mut self,
        node: NodeId,
        style_id: u32,
        parent: u32,
        inline: f32,
        height_basis: Option<f32>,
    ) -> Result<(u32, AtomicSpec), String> {
        let style = &self.styles.get(style_id).style;
        let space = self.atomic_space(style, inline, height_basis);
        let meta = replaced::meta(self.doc, node, style, self.finder.text)
            .map_err(|_| "meta".to_string())?;
        let size = replaced::size(style, &meta, &space);
        let (first, last) = replaced::baselines(
            Some(self.doc),
            Some(node),
            style,
            &meta,
            &space,
            self.finder.text,
        );
        let margins = margins_of(style, inline);
        let is_control = self
            .doc
            .element(node)
            .is_some_and(|el| matches!(&*el.local_name, "input" | "select"));
        let baseline = if is_control {
            first.unwrap_or(size.height + margins.bottom)
        } else {
            size.height + margins.bottom
        };
        let end = self.records.blocks.len() + 1;
        let record = self.records.blocks.push(
            BlockRecord {
                node,
                parent,
                end,
                flags: RECORD_ATOMIC,
                x: 0.0,
                y: 0.0,
                width: size.width,
                height: size.height,
            },
            BlockCold {
                first_baseline: first.unwrap_or(NO_BASELINE),
                last_baseline: last.unwrap_or(NO_BASELINE),
                margin_top: margins.top,
                margin_bottom: margins.bottom,
                reach_top: 0.0,
                reach_bottom: size.height,
                key: [0; 2],
            },
        );
        Ok((
            record,
            AtomicSpec {
                node,
                size,
                margins,
                baseline,
            },
        ))
    }

    /// Lay out one atomic inline box at the width its paragraph gives it.
    fn inline_atomic(
        &mut self,
        node: NodeId,
        style_id: u32,
        parent: u32,
        inline: f32,
        height_basis: Option<f32>,
        line_style: u32,
    ) -> Result<(u32, AtomicSpec), String> {
        let el = self.doc.element(node).ok_or("missing")?;
        let control = el.ns.is_html() && &*el.local_name == "button";
        if is_replaced_tag(el) && !shows_alt_text(self.doc, node, el) {
            return self.replaced_atomic(node, style_id, parent, inline, height_basis);
        }
        let (direction, display, writing_mode, pb_inline, ms, me) = {
            let style = &self.styles.get(style_id).style;
            let edges = resolve_edges(style, inline, WritingMode::HorizontalTb, style.direction);
            let margin = edges.logical.margin;
            (
                style.direction,
                style.display,
                style.writing_mode,
                logical_inline_extent(&edges),
                margin.inline_start.unwrap_or(0.0),
                margin.inline_end.unwrap_or(0.0),
            )
        };
        let width = self.content_width(
            node,
            style_id,
            inline,
            height_basis,
            direction,
            (pb_inline, ms, me),
        );
        let mut used = resolve_in(
            &self.styles.get(style_id).style,
            inline,
            height_basis,
            direction,
            None,
        );
        used.width = width;
        let flex = display == DisplayMode::InlineFlex;
        if matches!(display, DisplayMode::InlineGrid | DisplayMode::InlineTable) {
            let reason = if display == DisplayMode::InlineGrid {
                "inline-grid"
            } else {
                "inline-table"
            };
            return Err(reason.to_string());
        }
        let mut space = {
            let line = &self.styles.get(line_style).style;
            let mut space = self.atomic_space(line, inline, height_basis);
            if direction != space.direction {
                space = reproject_space(&space, writing_mode, direction);
            }
            space
        };
        space.fixed_inline = Some(width);
        space.used_inline = Some(width);
        space.available.inline = width;
        let basis = if space.quirks_mode {
            space.pct_block.or(space.fixed_block)
        } else {
            space.pct_block
        };
        let height_style = &self.styles.get(style_id).style.height;
        let auto = height_style.fits_content() || height_style.has_percentage() && basis.is_none();
        let height = used.height.unwrap_or(0.0);
        space.fixed_block = None;
        space.used_block = (!auto).then_some(height);
        space.available.block = if auto { 0.0 } else { height };
        space.definite_block = !auto;
        space.replaced_block = None;
        space.annotation_space = 0.0;
        self.work.roots.push(space.clone());
        let laid = if flex {
            let id = self.islands.layout.box_id(node).ok_or("missing")?;
            self.container(id, parent, used, &space)
        } else {
            self.nested(node, style_id, parent, used)
        };
        self.work.roots.pop();
        let record = laid?;
        let root = self.records.blocks.get(record).copied().ok_or("missing")?;
        let cold = *self.records.blocks.cold(record).ok_or("missing")?;
        let want_inside = {
            let style = &self.styles.get(style_id).style;
            display == DisplayMode::InlineBlock && !clips(style) && !style.hides_baselines()
        };
        let inside = want_inside
            .then(|| self.inline_block_child_baseline(record))
            .flatten();
        let style = &self.styles.get(style_id).style;
        let margins = margins_of(style, inline);
        let content_bottom = control.then(|| {
            root.height
                - style.padding()[2].resolve_or_zero(Some(inline)).max(0.0)
                - style.border[2].max(0.0)
        });
        let (first, last) = if style.hides_baselines() {
            (f32::NAN, f32::NAN)
        } else {
            (cold.first_baseline, cold.last_baseline)
        };
        let baseline = container_baseline(
            root.height,
            first,
            last,
            display,
            style,
            margins.bottom,
            content_bottom,
            inside,
        );
        if let Some(root) = self.records.blocks.get_mut(record) {
            root.flags |= RECORD_ATOMIC;
        }
        Ok((
            record,
            AtomicSpec {
                node,
                size: PhysicalSize {
                    width: root.width,
                    height: root.height,
                },
                margins,
                baseline,
            },
        ))
    }

    /// The old engine lays the box out, at the place in the line where the sweep needs it.
    fn atomic_leaf(
        &mut self,
        node: NodeId,
        parent: u32,
        inline: f32,
        height_basis: Option<f32>,
        line_style: u32,
    ) -> Result<(u32, AtomicSpec), String> {
        let id = self.islands.layout.box_id(node).ok_or("missing")?;
        let line_style = &self.styles.get(line_style).style.clone();
        let space = self.atomic_space(line_style, inline, height_basis);
        self.tally_old("atomic", id, || "leaf".to_string());
        let mut ctx = self.context();
        let mark = ctx.mark();
        ctx.suppress_cache = true;
        let found = live_atomic(&mut ctx, id, &space, line_style).and_then(
            |(fragment, margins, baseline)| {
                let old = Island::from_fragment(ctx.fragments, fragment)?;
                Some((old, margins, baseline))
            },
        );
        ctx.take_back(mark);
        drop(ctx);
        let (old, margins, baseline) = found.ok_or("missing")?;
        let stats = &mut self.records.stats;
        stats.live += 1;
        stats.leaf(Reason::Atomic("leaf").key());
        let record = self.push_island_at(parent, node, &old);
        if let Some(root) = self.records.blocks.get_mut(record) {
            root.flags |= RECORD_ATOMIC;
        }
        self.records.note_leaf_space(record, id, &space);
        let size = PhysicalSize {
            width: old.rect.width,
            height: old.rect.height,
        };
        Ok((
            record,
            AtomicSpec {
                node,
                size,
                margins,
                baseline,
            },
        ))
    }

    pub(in crate::sweep) fn inline_atomics(
        &mut self,
        list: &[(NodeId, u32)],
        parent: u32,
        inline: f32,
        height_basis: Option<f32>,
        line_style: u32,
    ) -> Result<Vec<(u32, AtomicSpec)>, String> {
        let mut out = Vec::with_capacity(list.len());
        for &(node, style_id) in list {
            let mark = self.records.mark();
            match self.inline_atomic(node, style_id, parent, inline, height_basis, line_style) {
                Ok(found) => out.push(found),
                Err(reason) => {
                    self.records.rollback(mark);
                    self.records.stats.leaf(format!("atomic:{reason}"));
                    out.push(self.atomic_leaf(node, parent, inline, height_basis, line_style)?);
                }
            }
        }
        Ok(out)
    }
}
