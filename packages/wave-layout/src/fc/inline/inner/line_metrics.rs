// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Line baseline and height metrics.

use crate::style_extract::BoxStyle;
use super::{Atomic, Edge, FIT_SLACK, Item, Part, Plan};
use super::fonts::style_metrics;
use super::geometry::central_split;
use super::super::baseline::{Alignment, BaselineShift};

#[derive(Clone, Copy)]
pub(super) struct LineBase {
    pub(super) ascent: f32,
    pub(super) descent: f32,
    pub(super) line_height: f32,
    pub(super) central: bool,
    pub(super) has_line_height: bool,
}
pub(super) fn line_base(
    fonts: &wave_text::fonts::FontRegistry,
    strut_style: &BoxStyle,
    quirks: bool,
) -> LineBase {
    let (mut ascent, mut descent, line_height) = if quirks {
        (0.0, 0.0, 0.0)
    } else {
        style_metrics(fonts, strut_style)
    };
    let central = strut_style.uses_central_baseline();
    if central {
        (ascent, descent) = central_split(ascent, descent);
    }
    LineBase {
        ascent,
        descent,
        line_height,
        central,
        has_line_height: strut_style.line_height.is_some(),
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) fn line_metrics(
    items: &[Item],
    pool: &[Part],
    atomics: &[Atomic],
    edges: &[Edge],
    alignment: &mut Alignment,
    plan: Plan,
    style: &BoxStyle,
    base: LineBase,
    height: f32,
    quirks: bool,
) -> (f32, f32) {
    if quirks && plan.start == plan.end {
        return (0.0, 0.0);
    }
    let central = base.central;
    let (base_ascent, base_descent, base_line_height) =
        (base.ascent, base.descent, base.line_height);
    let has_line_height = base.has_line_height;
    alignment.start_line((!quirks).then_some((base_ascent, base_descent)));
    let (mut has_visible, mut break_ascent, mut break_descent) = (false, 0.0f32, 0.0f32);
    let slice = items.get(plan.start..plan.end).unwrap_or(&[]);
    let last_visible = if quirks {
        slice.iter().rposition(|item| item.visible(edges))
    } else {
        None
    };
    for (offset, item) in slice.iter().enumerate() {
        if quirks && item.visible(edges) {
            has_visible = true;
        }
        match item {
            Item::Text(text) => {
                if quirks {
                    if text.mandatory {
                        break_ascent = break_ascent.max(text.break_metrics.0);
                        break_descent = break_descent.max(text.break_metrics.1);
                    }
                    let interior_ws = !text.visible
                        && last_visible.is_some_and(|last| offset < last)
                        && text
                            .parts(pool)
                            .iter()
                            .any(|part| !part.bidi_only && part.run.advance > 0.0);
                    if !text.visible && !interior_ws {
                        continue;
                    }
                }
                for part in text.parts(pool) {
                    if part.bidi_only {
                        continue;
                    }
                    let (over, under) = if central {
                        central_split(part.ascent, part.descent)
                    } else {
                        (part.ascent, part.descent)
                    };
                    // A set line height covers every font. A normal one grows for each edge.
                    let fits = part.line_height <= base_line_height + FIT_SLACK
                        && (has_line_height
                            || (over <= base_ascent + FIT_SLACK
                                && under <= base_descent + FIT_SLACK));
                    if !quirks && part.base == BaselineShift::default() && fits {
                        continue;
                    }
                    alignment.add(part.base, over, under);
                }
            }
            Item::Atomic(index) => {
                let Some(atom) = atomics.get(*index as usize) else {
                    continue;
                };
                let (over, under) = atom
                    .ruby
                    .map_or_else(|| atom.over_under(style.writing_mode), |ruby| ruby.line);
                alignment.add(atom.shift(style.writing_mode), over, under);
            }
            Item::Edge(index)
                if edges
                    .get(*index as usize)
                    .is_some_and(|edge| edge.has_strut(quirks)) =>
            {
                if let Some(edge) = edges.get(*index as usize) {
                    alignment.add(edge.base, edge.extents.over, edge.extents.under);
                }
            }
            _ => {}
        }
    }
    if quirks && !has_visible && (break_ascent > 0.0 || break_descent > 0.0) {
        return (break_ascent, break_descent);
    }
    let (ascent, descent) = alignment.finish_line();
    let extra = (height - (ascent + descent)).max(0.0) * 0.5;
    (ascent + extra, descent + extra)
}
pub(super) fn strut_line_height(style: &BoxStyle, fonts: &wave_text::fonts::FontRegistry) -> f32 {
    style_metrics(fonts, style).2.max(0.0)
}
pub(super) fn item_line_height(
    item: &Item,
    pool: &[Part],
    atomics: &[Atomic],
    strut: f32,
    quirks: bool,
) -> f32 {
    let mut height = strut.max(0.0);
    match item {
        Item::Text(text) if !text.conditional_hyphen && !(quirks && !text.visible) => {
            for part in text.parts(pool) {
                if !part.bidi_only {
                    height = height.max(part.line_height);
                }
            }
        }
        // A ruby column asks for the line of its base, and its box is that of its font.
        Item::Atomic(index) => {
            if let Some(atom) = atomics.get(*index as usize) {
                height = match &atom.ruby {
                    Some(ruby) => height.max(ruby.line.0 + ruby.line.1),
                    None => height.max(atom.margin_before + atom.block + atom.margin_after),
                };
            }
        }
        _ => {}
    }
    height
}
