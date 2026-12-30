// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Form control appearance, colours and paint specs.
use wave_dom::element::FormControlState;
use wave_dom::{Document, NodeId};

use crate::backgrounds_text;
use crate::sink::Rgba8;
use crate::style_extract;

pub(super) fn appearance(
    style: Option<&style::properties::ComputedValues>,
) -> style::values::computed::Appearance {
    style.map_or(style::values::computed::Appearance::None, |cv| {
        cv.get_box().appearance
    })
}

/// Whether a control shows the box of its native look, which a page replaces with any background
/// or border of its own.
pub(crate) fn draws_native_box(style: Option<&style::properties::ComputedValues>) -> bool {
    use style::values::computed::Appearance;
    let has_author_box = style.is_some_and(|cv| {
        let borders = style_extract::computed_border_widths(cv);
        style_extract::has_background(cv)
            || borders.top > 0.0
            || borders.right > 0.0
            || borders.bottom > 0.0
            || borders.left > 0.0
    });
    !has_author_box && !matches!(appearance(style), Appearance::None | Appearance::BaseSelect)
}

pub(crate) fn control_text_color(style: Option<&style::properties::ComputedValues>) -> Rgba8 {
    style.map_or(Rgba8::BLACK, |cv| {
        style_extract::absolute_to_rgba8(&style_extract::current_color(cv))
    })
}

pub(super) fn placeholder_color(doc: &Document, node: NodeId) -> Rgba8 {
    doc.pseudo_style(node, style::selector_parser::PseudoElement::Placeholder)
        .map_or(backgrounds_text::PLACEHOLDER_COLOR, |cv| {
            style_extract::absolute_to_rgba8(&style_extract::current_color(&cv))
        })
}

pub(super) struct FormControlContext {
    pub(super) accent: Rgba8,
    pub(super) text_color: Rgba8,
    pub(super) font_size: f32,
    pub(super) draw_box: bool,
    pub(super) appearance_none: bool,
}

/// What to paint for a control, or `None` for a text field. Those need the lines of their text,
/// which are in their fragment.
pub(super) fn form_control_spec(
    state: &FormControlState,
    ctx: &FormControlContext,
) -> Option<backgrounds_text::FormControlPaintSpec> {
    use backgrounds_text::FormControlPaintSpec as Spec;
    let spec = match state {
        FormControlState::TextInput { .. } | FormControlState::TextArea { .. } => return None,
        FormControlState::Checkbox { checked, .. } => Spec::Checkbox {
            checked: *checked,
            accent: ctx.accent,
        },
        FormControlState::Radio { checked } => Spec::Radio {
            checked: *checked,
            accent: ctx.accent,
        },
        FormControlState::Range {
            value, min, max, ..
        } => {
            let range = max - min;
            let fraction = if range > 0.0 {
                ((value - min) / range).clamp(0.0, 1.0) as f32
            } else {
                0.0
            };
            Spec::Range {
                fraction,
                accent: ctx.accent,
            }
        }
        FormControlState::Select { label, .. } => Spec::Select {
            label: label.clone(),
            text_color: ctx.text_color,
            font_size: ctx.font_size,
            draw_box: ctx.draw_box,
            appearance_none: ctx.appearance_none,
        },
        FormControlState::Button { label } => Spec::Select {
            label: label.clone(),
            text_color: ctx.text_color,
            font_size: ctx.font_size,
            draw_box: ctx.draw_box,
            appearance_none: false,
        },
    };
    Some(spec)
}
