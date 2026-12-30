// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Form control painting: checkbox, radio, range, select and text box chrome.

use crate::rect;
use crate::{ClipShape, PaintPartKind, PaintSink, Rgba8};
use wave_dom::NodeId;
use wave_layout::geometry::PhysicalRect;

const BORDER_WIDTH: f32 = 1.0;
const CONTROL_INSET: f32 = 0.25;

/// Semantic form control appearance and text payload.
#[derive(Clone, Debug, PartialEq)]
#[rustfmt::skip]
pub enum FormControlPaintSpec {
    Checkbox { checked: bool, accent: Rgba8 },
    Radio { checked: bool, accent: Rgba8 },
    Range { fraction: f32, accent: Rgba8 },
    Select {
        label: String,
        text_color: Rgba8,
        font_size: f32,
        draw_box: bool,
        appearance_none: bool,
    },
}

pub(super) fn positive_or(value: f32, fallback: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        fallback
    }
}

/// Paint a semantic form control inside `control`.
pub fn paint_form_control<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    control: PhysicalRect,
    spec: &FormControlPaintSpec,
) {
    let part = match spec {
        FormControlPaintSpec::Checkbox { checked, .. } => {
            PaintPartKind::Checkbox { checked: *checked }
        }
        FormControlPaintSpec::Radio { checked, .. } => PaintPartKind::Radio { checked: *checked },
        _ => PaintPartKind::FormControl,
    };
    if let Some(node) = node {
        sink.begin_part(node, part);
    }
    match spec {
        FormControlPaintSpec::Checkbox { checked, accent } => {
            paint_control_box(sink, control, *accent);
            if *checked {
                sink.fill_rect(inset_rect(control), *accent);
            }
        }
        FormControlPaintSpec::Radio { checked, accent } => {
            let radius = control.width.min(control.height).max(0.0) * 0.5;
            sink.fill_rounded_rect(control, [radius; 4], Rgba8::WHITE);
            sink.stroke_rect(control, BORDER_WIDTH, *accent);
            if *checked {
                let inner = inset_rect(control);
                let inner_radius = inner.width.min(inner.height).max(0.0) * 0.5;
                sink.fill_rounded_rect(inner, [inner_radius; 4], *accent);
            }
        }
        FormControlPaintSpec::Range { fraction, accent } => {
            let fraction = positive_or(*fraction, 0.0).clamp(0.0, 1.0);
            let height = (control.height * 0.25)
                .max(1.0)
                .min(control.height.max(0.0));
            let y = control.y + (control.height - height) * 0.5;
            sink.fill_rect(rect(control.x, y, control.width, height), *accent);
            let thumb = control.height.min(control.width).max(0.0);
            let x = control.x + fraction * (control.width - thumb).max(0.0);
            sink.fill_rect(rect(x, control.y, thumb, thumb), *accent);
        }
        FormControlPaintSpec::Select {
            label,
            text_color,
            font_size,
            draw_box,
            appearance_none,
        } => {
            if *draw_box {
                paint_control_box(sink, control, SELECT_BORDER_COLOR);
            }
            let inset = if *appearance_none {
                0.0
            } else {
                SELECT_LABEL_INSET
            };
            let arrow_space = if *appearance_none {
                0.0
            } else {
                SELECT_ARROW_SPACE
            };
            if !*appearance_none {
                paint_select_arrow(sink, control, *text_color);
            }
            let size = positive_or(*font_size, 0.0).min(control.height.max(0.0));
            let width = control.width - inset - arrow_space;
            if !label.is_empty() && size > 0.0 && width > 0.0 {
                let middle = control.y + control.height * 0.5;
                let y = sink
                    .form_text_baseline_shift(label, size)
                    .map_or(middle - size * 0.62, |shift| {
                        (middle + shift).round() - size
                    });
                let text_rect = rect(control.x + inset, y, width, size);
                sink.push_clip(ClipShape::Rect(control));
                sink.draw_form_control_text(text_rect, label, *text_color);
                sink.pop_clip();
            }
        }
    }
    if node.is_some() {
        sink.end_part();
    }
}

const SELECT_BORDER_COLOR: Rgba8 = Rgba8::new(118, 118, 118, 255);
/// Space before the label of a dropdown, and space after it that its arrow takes.
const SELECT_LABEL_INSET: f32 = 5.0;
const SELECT_ARROW_SPACE: f32 = 17.0;

/// UA default placeholder colour used when no ::placeholder rule matches.
pub const PLACEHOLDER_COLOR: Rgba8 = Rgba8::new(117, 117, 117, 255);

/// The chevron that marks a dropdown.
fn paint_select_arrow<S: PaintSink>(sink: &mut S, control: PhysicalRect, color: Rgba8) {
    let center_x = f64::from(control.x + control.width - 9.5);
    let center_y = f64::from(control.y + control.height * 0.5);
    if control.width < SELECT_ARROW_SPACE || control.height < 6.0 {
        return;
    }
    let (half_width, half_height, thickness) = (4.0, 2.0, 1.8);
    let mut path = kurbo::BezPath::new();
    path.move_to((center_x - half_width, center_y - half_height));
    path.line_to((center_x, center_y + half_height));
    path.line_to((center_x + half_width, center_y - half_height));
    path.line_to((center_x + half_width, center_y - half_height + thickness));
    path.line_to((center_x, center_y + half_height + thickness));
    path.line_to((center_x - half_width, center_y - half_height + thickness));
    path.close_path();
    sink.fill_path(&path, color);
}

pub(crate) fn paint_control_box<S: PaintSink>(sink: &mut S, control: PhysicalRect, accent: Rgba8) {
    sink.fill_rect(control, Rgba8::WHITE);
    sink.stroke_rect(control, BORDER_WIDTH, accent);
}

fn inset_rect(control: PhysicalRect) -> PhysicalRect {
    let inset = control.width.min(control.height).max(0.0) * CONTROL_INSET;
    rect(
        control.x + inset,
        control.y + inset,
        (control.width - inset * 2.0).max(0.0),
        (control.height - inset * 2.0).max(0.0),
    )
}
