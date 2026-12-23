// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Atomic inline boxes that the sweep lays out itself for the line breaker.

use wave_dom::NodeId;

use super::Sweep;
use crate::fc::block::{logical_inline_extent, resolve_edges};
use crate::fc::inline::AtomicSpec;
use crate::geometry::{PhysicalEdges, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, OverflowMode};
use crate::sweep::flow::resolve_in;
use crate::sweep::record::{BlockRecord, RECORD_ATOMIC};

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

fn baseline_of(root: &BlockRecord, style: &BoxStyle, margin_bottom: f32) -> f32 {
    let clips = |mode| !matches!(mode, OverflowMode::Visible | OverflowMode::Clip);
    let overflow_visible = !clips(style.overflow_x) && !clips(style.overflow_y);
    if overflow_visible && !root.last_baseline.is_nan() {
        root.last_baseline
    } else if overflow_visible && !root.first_baseline.is_nan() {
        root.first_baseline
    } else {
        root.height + margin_bottom
    }
}

impl Sweep<'_, '_> {
    /// Lay out one atomic inline box at the width its paragraph gives it.
    pub(in crate::sweep) fn inline_atomic(
        &mut self,
        node: NodeId,
        style_id: u32,
        parent: u32,
        inline: f32,
        height_basis: Option<f32>,
    ) -> Result<(u32, AtomicSpec), String> {
        let style = self.styles.get(style_id).style.clone();
        let edges = resolve_edges(&style, inline, WritingMode::HorizontalTb, style.direction);
        let pb_inline = logical_inline_extent(&edges);
        let margin = edges.logical.margin;
        let (ms, me) = (
            margin.inline_start.unwrap_or(0.0),
            margin.inline_end.unwrap_or(0.0),
        );
        let width =
            self.content_width(node, style_id, inline, height_basis, pb_inline, ms, me);
        let mut used = resolve_in(&style, inline, height_basis, style.direction, None);
        used.width = width;
        let record = self.nested(node, style_id, parent, used)?;
        let root = self
            .records
            .blocks
            .get(record)
            .copied()
            .ok_or("missing".to_string())?;
        let margins = margins_of(&style, inline);
        let baseline = baseline_of(&root, &style, margins.bottom);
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

    pub(in crate::sweep) fn inline_atomics(
        &mut self,
        list: &[(NodeId, u32)],
        parent: u32,
        inline: f32,
        height_basis: Option<f32>,
    ) -> Result<Vec<(u32, AtomicSpec)>, String> {
        let mark = self.records.mark();
        let mut out = Vec::with_capacity(list.len());
        for &(node, style_id) in list {
            match self.inline_atomic(node, style_id, parent, inline, height_basis) {
                Ok(found) => out.push(found),
                Err(reason) => {
                    self.records.rollback(mark);
                    return Err(reason);
                }
            }
        }
        Ok(out)
    }
}
