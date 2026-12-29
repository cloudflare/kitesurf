// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Replaced content paint: images, SVG, canvas, iframes and form controls.
use wave_dom::element::{FormControlState, ReplacedData};
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece, Rounded};

use crate::backgrounds_text;
use crate::borders_shadows;
use crate::effects_replaced;
use crate::form_controls::{
    appearance, control_text_color, draws_native_box, form_control_spec, FormControlContext,
};
use crate::sink::{
    ClipShape, PaintPartKind, PaintResourceProvider, PaintSink, ReplacedResource, Rgba8,
    SvgPaintCommand, SvgResource,
};
use crate::style_extract;
use crate::{hash_str, local_to_abs};

#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(super) fn paint_replaced_content<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    abs_origin: PhysicalPoint,
    bounds: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    resources: Option<&dyn PaintResourceProvider>,
) {
    let Some(node) = view.node(piece) else {
        return;
    };
    let el = doc.element(node);
    let replaced = el.and_then(|el| el.replaced());
    let resource = resources.and_then(|provider| provider.replaced(node));
    let is_html_iframe = el.is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == "iframe");
    if replaced.is_none() && resource.is_none() && !is_html_iframe {
        let paints_control = doc.default_form_control_state(node).is_some_and(|state| {
            !matches!(
                state,
                FormControlState::TextInput { .. } | FormControlState::TextArea { .. }
            )
        });
        if !paints_control {
            let radii = style.map_or([borders_shadows::CornerRadius::ZERO; 4], |cv| {
                style_extract::border_radii(cv, bounds)
            });
            if effects_replaced::replaced_clip_shape(bounds, radii).is_none() {
                return;
            }
        }
    }
    let Some(Rounded(content_local)) = view.content_box(piece) else {
        return;
    };
    let Some(Rounded(border_rect)) = view.border_box(piece) else {
        return;
    };
    let content_box = local_to_abs(content_local, border_rect, abs_origin);
    let fit = style.map_or(effects_replaced::ObjectFit::Fill, |cv| {
        style_extract::object_fit(cv)
    });
    let object_position = style.map_or_else(
        effects_replaced::default_object_position,
        style_extract::extract_object_position,
    );
    let radii = style.map_or([borders_shadows::CornerRadius::ZERO; 4], |cv| {
        style_extract::border_radii(cv, bounds)
    });
    let clip = effects_replaced::replaced_clip_shape(bounds, radii);
    let clipped = clip.is_some();
    if let Some(clip) = clip {
        sink.push_clip(clip);
    }
    let overflow_clip =
        svg_overflow_clip(doc, node, content_box, style, replaced, resource.as_ref());
    let overflow_clipped = overflow_clip.is_some();
    if let Some(clip) = overflow_clip {
        sink.push_clip(clip);
    }
    let iframe = is_html_iframe
        || matches!(replaced, Some(ReplacedData::Iframe { .. }))
        || matches!(resource, Some(ReplacedResource::Iframe { .. }));
    if iframe {
        sink.begin_part(node, PaintPartKind::Iframe);
    }
    let handled = if iframe {
        sink.draw_iframe_node(node, content_box)
    } else {
        draw_replaced_hook(sink, node, content_box, replaced, resource.as_ref())
    };
    if !handled {
        paint_replaced_fallback(
            sink,
            doc,
            node,
            content_box,
            bounds,
            style,
            replaced,
            resource.as_ref(),
            fit,
            object_position,
        );
    }
    if iframe {
        sink.end_part();
    }
    if overflow_clipped {
        sink.pop_clip();
    }
    if clipped {
        sink.pop_clip();
    }
}

fn svg_overflow_clip(
    doc: &Document,
    node: NodeId,
    content_box: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    replaced: Option<&ReplacedData>,
    resource: Option<&ReplacedResource>,
) -> Option<ClipShape> {
    let is_svg = matches!(replaced, Some(ReplacedData::Svg(_)))
        || matches!(resource, Some(ReplacedResource::Svg(_)));
    if !is_svg {
        return None;
    }
    let is_html_img = doc.element(node).is_some_and(|el| {
        let local: &str = doc.tag_name(el);
        el.ns().is_html() && local.eq_ignore_ascii_case("img")
    });
    let (clip_x, clip_y) = if is_html_img {
        (true, true)
    } else {
        style.map_or((true, true), style_extract::overflow_clips_axes)
    };
    effects_replaced::replaced_overflow_clip_shape(content_box, clip_x, clip_y)
}

fn draw_replaced_hook<S: PaintSink>(
    sink: &mut S,
    node: NodeId,
    rect: PhysicalRect,
    replaced: Option<&ReplacedData>,
    resource: Option<&ReplacedResource>,
) -> bool {
    match replaced {
        Some(ReplacedData::Image(state)) => sink.draw_image_node(node, rect, &state.src),
        Some(ReplacedData::Svg(_)) => sink.draw_svg_node(node, rect),
        Some(ReplacedData::Canvas { .. }) => sink.draw_canvas_node(node, rect),
        Some(ReplacedData::Iframe { .. }) => sink.draw_iframe_node(node, rect),
        Some(ReplacedData::FormControl(_)) | None => match resource {
            Some(ReplacedResource::Svg(_)) => sink.draw_svg_node(node, rect),
            Some(ReplacedResource::Canvas(_)) => sink.draw_canvas_node(node, rect),
            Some(ReplacedResource::Iframe { .. }) => sink.draw_iframe_node(node, rect),
            Some(ReplacedResource::Image(_)) | None => false,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_replaced_fallback<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    node: NodeId,
    content_box: PhysicalRect,
    bounds: PhysicalRect,
    style: Option<&style::properties::ComputedValues>,
    replaced: Option<&ReplacedData>,
    resource: Option<&ReplacedResource>,
    fit: effects_replaced::ObjectFit,
    object_position: [style::values::computed::LengthPercentage; 2],
) {
    if let Some(resource) = resource {
        match resource {
            ReplacedResource::Image(image) => {
                let fit = image.object_fit.unwrap_or(fit);
                effects_replaced::paint_replaced_image_with_position(
                    sink,
                    Some(node),
                    content_box,
                    image.natural_width,
                    image.natural_height,
                    fit,
                    object_position,
                    image.image_hash,
                );
            }
            ReplacedResource::Svg(svg) => {
                paint_svg_resource(sink, node, content_box, svg);
            }
            ReplacedResource::Canvas(canvas) => {
                sink.begin_part(node, PaintPartKind::Canvas);
                sink.draw_image_ref(content_box, canvas.image_hash);
                sink.end_part();
            }
            ReplacedResource::Iframe { image_hash } => {
                sink.draw_image_ref(content_box, *image_hash);
            }
        }
        return;
    }
    if let Some(ReplacedData::Image(state)) = replaced {
        let (w, h) = if state.natural_width > 0.0 && state.natural_height > 0.0 {
            (state.natural_width, state.natural_height)
        } else {
            (content_box.width, content_box.height)
        };
        effects_replaced::paint_replaced_image_with_position(
            sink,
            Some(node),
            content_box,
            w,
            h,
            fit,
            object_position,
            hash_str(&state.src),
        );
        return;
    }
    let default_state;
    let form_state = match replaced {
        Some(ReplacedData::FormControl(state)) => Some(state),
        None => {
            default_state = doc.default_form_control_state(node).filter(|state| {
                matches!(
                    state,
                    FormControlState::Range { .. }
                        | FormControlState::Select { .. }
                        | FormControlState::Checkbox { .. }
                        | FormControlState::Radio { .. }
                )
            });
            default_state.as_ref()
        }
        _ => None,
    };
    if let Some(state) = form_state {
        let accent = style.map_or(Rgba8::new(0, 95, 204, 255), style_extract::accent_color);
        let (font_size, _) = style.map_or((16.0, 19.2), style_extract::form_control_metrics);
        let appearance_none = appearance(style) == style::values::computed::Appearance::None;
        // Without its native look a checkbox or radio button is an ordinary box with no mark.
        if appearance_none
            && matches!(
                state,
                FormControlState::Checkbox { .. } | FormControlState::Radio { .. }
            )
        {
            return;
        }
        let ctx = FormControlContext {
            accent,
            text_color: control_text_color(style),
            font_size,
            draw_box: draws_native_box(style),
            appearance_none,
        };
        if let Some(spec) = form_control_spec(state, &ctx) {
            backgrounds_text::paint_form_control(sink, Some(node), bounds, &spec);
        }
    }
}

fn paint_svg_resource<S: PaintSink>(
    sink: &mut S,
    node: NodeId,
    content_box: PhysicalRect,
    svg: &SvgResource,
) {
    sink.begin_part(node, PaintPartKind::Svg);
    let scale_x = if svg.natural_width > 0.0 {
        content_box.width / svg.natural_width
    } else {
        1.0
    };
    let scale_y = if svg.natural_height > 0.0 {
        content_box.height / svg.natural_height
    } else {
        1.0
    };
    sink.push_transform([
        f64::from(scale_x),
        0.0,
        0.0,
        f64::from(scale_y),
        f64::from(content_box.x),
        f64::from(content_box.y),
    ]);
    for command in &svg.commands {
        match command {
            SvgPaintCommand::FillPath { path, color } => sink.fill_path(path, *color),
            SvgPaintCommand::StrokePath { path, width, color } => {
                sink.stroke_path(path, *width, *color);
            }
        }
    }
    sink.pop_transform();
    sink.end_part();
}
