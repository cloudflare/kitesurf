// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Text decoration types and decoration line drawing.

use crate::rect;
use crate::{PaintSink, Rgba8};
use wave_dom::{Document, NodeId};
use wave_layout::geometry::PhysicalRect;

pub(super) const DEFAULT_THICKNESS: f32 = 1.0;

/// Bit flags for CSS text decoration lines.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TextDecorationFlags;

impl TextDecorationFlags {
    pub const UNDERLINE: u8 = 0x01;
    pub const OVERLINE: u8 = 0x02;
    pub const LINE_THROUGH: u8 = 0x04;
}

/// Resolved text decoration style applied to a text run.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextDecorationSpec {
    pub flags: u8,
    pub color: Rgba8,
    pub thickness: f32,
}

/// Resolved text-shadow draw parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextShadowSpec {
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub color: Rgba8,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DecorationStyle {
    #[default]
    Solid,
    Double,
    Dotted,
    Dashed,
    Wavy,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DecorationRun {
    pub(crate) spec: TextDecorationSpec,
    pub(crate) style: DecorationStyle,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct DecorationList {
    inline: [Option<DecorationRun>; 2],
    spill: Vec<DecorationRun>,
}

impl DecorationList {
    pub(super) fn new() -> Self {
        Self {
            inline: [None, None],
            spill: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, run: DecorationRun) {
        if let Some(slot) = self.inline.iter_mut().find(|slot| slot.is_none()) {
            *slot = Some(run);
        } else {
            self.spill.push(run);
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.inline.iter().all(Option::is_none) && self.spill.is_empty()
    }

    pub(super) fn iter(&self) -> impl DoubleEndedIterator<Item = &DecorationRun> {
        self.inline.iter().flatten().chain(self.spill.iter())
    }

    pub(super) fn any_flags(&self) -> bool {
        self.iter().any(|run| run.spec.flags != 0)
    }
}

pub(crate) fn is_html_table_element(doc: &Document, node: NodeId) -> bool {
    doc.element(node).is_some_and(|el| {
        el.ns() == wave_dom::NamespaceId::Html
            && matches!(
                &**doc.tag_name(el),
                "table"
                    | "thead"
                    | "tbody"
                    | "tfoot"
                    | "tr"
                    | "td"
                    | "th"
                    | "col"
                    | "colgroup"
                    | "caption"
            )
    })
}

pub(super) fn fallback_decorations(decoration: Option<TextDecorationSpec>) -> DecorationList {
    let mut decorations = DecorationList::new();
    if let Some(spec) = decoration {
        decorations.push(DecorationRun {
            spec,
            style: DecorationStyle::Solid,
        });
    }
    decorations
}

pub(super) fn paint_decoration_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    thickness: f32,
    style: DecorationStyle,
    color: Rgba8,
    vertical: bool,
) {
    match style {
        DecorationStyle::Solid => sink.fill_rect(line_rect, color),
        DecorationStyle::Double => paint_double_line(sink, line_rect, thickness, color, vertical),
        DecorationStyle::Dotted => {
            paint_dashed_line(
                sink, line_rect, thickness, thickness, thickness, color, vertical,
            );
        }
        DecorationStyle::Dashed => {
            let dash = (thickness * 3.0).max(thickness);
            paint_dashed_line(sink, line_rect, thickness, dash, thickness, color, vertical);
        }
        DecorationStyle::Wavy => paint_wavy_line(sink, line_rect, thickness, color, vertical),
    }
}

fn paint_double_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    thickness: f32,
    color: Rgba8,
    vertical: bool,
) {
    let part = (thickness / 3.0).max(0.25);
    let gap = (thickness - part * 2.0).max(0.0);
    let second_offset = part + gap;
    let first = if vertical {
        rect(line_rect.x, line_rect.y, part, line_rect.height)
    } else {
        rect(line_rect.x, line_rect.y, line_rect.width, part)
    };
    let second = if vertical {
        rect(
            line_rect.x + second_offset,
            line_rect.y,
            part,
            line_rect.height,
        )
    } else {
        rect(
            line_rect.x,
            line_rect.y + second_offset,
            line_rect.width,
            part,
        )
    };
    sink.fill_rect(first, color);
    sink.fill_rect(second, color);
}

fn paint_dashed_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    _thickness: f32,
    dash: f32,
    gap: f32,
    color: Rgba8,
    vertical: bool,
) {
    let length = if vertical {
        line_rect.height
    } else {
        line_rect.width
    };
    if !length.is_finite() || length <= 0.0 || !dash.is_finite() || dash <= 0.0 {
        return;
    }
    let period = (dash + gap).max(dash);
    if !period.is_finite() || period <= 0.0 {
        return;
    }
    let mut offset = 0.0;
    while offset < length {
        let segment = dash.min(length - offset);
        let segment_rect = if vertical {
            rect(line_rect.x, line_rect.y + offset, line_rect.width, segment)
        } else {
            rect(line_rect.x + offset, line_rect.y, segment, line_rect.height)
        };
        sink.fill_rect(segment_rect, color);
        let next = offset + period;
        if next <= offset {
            break;
        }
        offset = next;
    }
}

fn paint_wavy_line<S: PaintSink>(
    sink: &mut S,
    line_rect: PhysicalRect,
    thickness: f32,
    color: Rgba8,
    vertical: bool,
) {
    let length = if vertical {
        line_rect.height
    } else {
        line_rect.width
    };
    if !length.is_finite() || length <= 0.0 {
        return;
    }
    let step = (thickness * 2.0).max(1.0);
    if !step.is_finite() || step <= 0.0 {
        return;
    }
    let amplitude = (thickness * 0.5).max(0.0);
    let mut offset = 0.0;
    let mut index = 0usize;
    while offset < length {
        let segment = step.min(length - offset);
        let shift = if index.is_multiple_of(2) {
            -amplitude
        } else {
            amplitude
        };
        let segment_rect = if vertical {
            rect(
                line_rect.x + shift,
                line_rect.y + offset,
                line_rect.width,
                segment,
            )
        } else {
            rect(
                line_rect.x + offset,
                line_rect.y + shift,
                segment,
                line_rect.height,
            )
        };
        sink.fill_rect(segment_rect, color);
        let next = offset + step;
        if next <= offset {
            break;
        }
        offset = next;
        index += 1;
    }
}
