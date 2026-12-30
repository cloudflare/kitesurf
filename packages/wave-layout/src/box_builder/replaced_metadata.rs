//! Replaced element metadata and form control intrinsic sizes.

use markup5ever::{local_name, LocalName};
use wave_dom::element::{ElementData, FormControlState, ReplacedData};
use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;

use super::{
    image_without_picture, is_html_img, may_be_image_without_picture, object_natural_size,
    BUTTON_SIZE, CHECKBOX_SIZE, COLOR_SIZE, RANGE_HEIGHT, RANGE_WIDTH, SELECT_SIZE,
};
use crate::box_tree::BoxMetadata;
use crate::style_extract::BoxStyle;

fn populate_image_without_picture(doc: &Document, node: NodeId, meta: &mut BoxMetadata) {
    let alt_empty = doc
        .attr(node, &LocalName::from("alt"))
        .is_some_and(str::is_empty);
    let src = doc.attr(node, &LocalName::from("src")).unwrap_or("");
    let (width, height) = if alt_empty || src.is_empty() {
        (0.0, 0.0)
    } else {
        (16.0, 16.0)
    };
    meta.natural_width = Some(width);
    meta.natural_height = Some(height);
    meta.aspect_ratio = None;
}

const CANVAS_SIZE: (u32, u32) = (300, 150);

pub(super) fn parse_html_integer(value: Option<&str>, default: u32) -> u32 {
    let Some(value) = value else {
        return default;
    };
    let trimmed = value.trim_start_matches(|c: char| c.is_ascii_whitespace());
    let trimmed = trimmed.strip_prefix('+').unwrap_or(trimmed);
    let digits = trimmed
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(trimmed.len());
    let parsed = trimmed[..digits].parse::<u32>().ok();
    match parsed {
        Some(value) if (1..=i32::MAX as u32).contains(&value) => value,
        _ => default,
    }
}

fn text_field_width(average: f32, ascent: f32, chars: u32) -> f32 {
    let chars = chars.max(1) as f32;
    let width = (average * (chars - 1.0)).ceil() + ascent;
    width.is_finite().then_some(width).unwrap_or(0.0)
}

/// One option row: at least 1.2em, the option's normal line height, plus 1px padding.
pub(super) fn listbox_row_height(base: &BoxStyle, fonts: Option<&FontRegistry>) -> f32 {
    // The option's computed line-height is `normal`, not the select's inherited value.
    let (_, _, line) = crate::fc::inline::text_field_metrics(fonts, base);
    line.max(base.font_size * 1.2) + 1.0
}

/// About how wide date and time inputs are. Layout measures their text for the exact width.
/// Their inner field wrapper adds 2px of height. The picker icon is a little taller than 1em.
fn date_time_intrinsic(kind: &str, style: &BoxStyle, fonts: Option<&FontRegistry>) -> (f32, f32) {
    let (slope, offset) = match kind {
        "date" => (8.2, 10.0),
        "time" => (4.05, 18.0),
        "week" => (10.0, 8.0),
        "month" => (10.6, 8.0),
        _ => (12.4, 14.0),
    };
    let (_, _, height) = crate::fc::inline::text_field_metrics(fonts, style);
    let line = style.line_height.unwrap_or(height);
    let height = line.max(style.font_size + 2.0) + 2.0;
    (slope * style.font_size + offset, height)
}

fn text_input_intrinsic(
    doc: &Document,
    node: NodeId,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) -> (f32, f32) {
    let size = parse_html_integer(doc.attr(node, &LocalName::from("size")), 20);
    let (average, ascent, height) = crate::fc::inline::text_field_metrics(fonts, style);
    // A line height below the font size counts as `normal`.
    let own = style.line_height.filter(|&line| line > style.font_size);
    (
        text_field_width(average, ascent, size),
        own.unwrap_or(height),
    )
}

fn textarea_intrinsic(
    doc: &Document,
    node: NodeId,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) -> (f32, f32) {
    let cols = parse_html_integer(doc.attr(node, &LocalName::from("cols")), 20);
    let rows = parse_html_integer(doc.attr(node, &LocalName::from("rows")), 2);
    let (average, _ascent, height) = crate::fc::inline::text_field_metrics(fonts, style);
    let height = style.line_height.unwrap_or(height);
    let gutter = match style.overflow_y {
        crate::style_extract::OverflowMode::Auto | crate::style_extract::OverflowMode::Scroll => {
            16.0
        }
        _ => 0.0,
    };
    let width = (average * cols as f32).ceil() + gutter;
    let width = width.is_finite().then_some(width).unwrap_or(0.0);
    (width, height * rows as f32)
}

pub(crate) fn populate_replaced_metadata(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    meta: &mut BoxMetadata,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) {
    let image_no_picture =
        may_be_image_without_picture(doc, el) && image_without_picture(doc, node, el);
    let has_natural_size = match el.replaced() {
        Some(ReplacedData::Image(image)) if image_no_picture || image.failed => {
            populate_image_without_picture(doc, node, meta);
            true
        }
        Some(ReplacedData::Image(image)) if !image.loaded && is_html_img(doc, el) => {
            let known = image.natural_width > 0.0 && image.natural_height > 0.0;
            meta.natural_width = Some(if known { image.natural_width } else { 0.0 });
            meta.natural_height = Some(if known { image.natural_height } else { 0.0 });
            meta.aspect_ratio = None;
            true
        }
        Some(ReplacedData::Image(image)) => {
            let zoom = effective_zoom(doc, node).unwrap_or(1.0);
            set_natural_dimensions(
                meta,
                image.natural_width * zoom,
                image.natural_height * zoom,
            );
            image.natural_width > 0.0 && image.natural_height > 0.0
        }
        Some(ReplacedData::Svg(snapshot)) => {
            meta.natural_width = snapshot.natural_width.or(meta.natural_width);
            meta.natural_height = snapshot.natural_height.or(meta.natural_height);
            meta.aspect_ratio = snapshot.aspect_ratio.or(meta.aspect_ratio);
            false
        }
        Some(ReplacedData::Canvas { width, height, .. }) => {
            set_canvas_size(meta, *width as f32, *height as f32);
            true
        }
        Some(ReplacedData::Iframe { width, height }) => {
            set_u32_dimensions(meta, *width, *height);
            false
        }
        Some(ReplacedData::FormControl(state)) => {
            meta.is_form_control = true;
            let (width, height) = form_control_intrinsic(doc, node, state, style, fonts);
            set_natural_dimensions(meta, width, height);
            width > 0.0 && height > 0.0
        }
        // A canvas without a context still has a natural size, which its attributes override.
        None if &**doc.tag_name(el) == "canvas" => {
            let mut size = (Some(CANVAS_SIZE.0 as f32), Some(CANVAS_SIZE.1 as f32));
            apply_dimension_attr(doc, node, "width", &mut size.0);
            apply_dimension_attr(doc, node, "height", &mut size.1);
            set_canvas_size(meta, size.0.unwrap_or(0.0), size.1.unwrap_or(0.0));
            true
        }
        None if &**doc.tag_name(el) == "object" => {
            if let Some((width, height)) = object_natural_size(doc, node) {
                meta.natural_width = Some(width);
                meta.natural_height = Some(height);
                true
            } else {
                false
            }
        }
        None if image_no_picture => {
            populate_image_without_picture(doc, node, meta);
            true
        }
        None if is_html_img(doc, el) => {
            meta.natural_width = Some(0.0);
            meta.natural_height = Some(0.0);
            meta.aspect_ratio = None;
            true
        }
        None => {
            apply_default_form_control(doc, node, el, meta, style, fonts);
            meta.is_form_control && meta.natural_width.is_some() && meta.natural_height.is_some()
        }
    };
    meta.has_natural_size = has_natural_size;
    // On other elements these attributes are presentational hints, which auto and revert undo.
    if matches!(&**doc.tag_name(el), "canvas" | "svg") {
        apply_dimension_attr(doc, node, "width", &mut meta.natural_width);
        apply_dimension_attr(doc, node, "height", &mut meta.natural_height);
    }
    if el.ns().is_svg() {
        if let Some(zoom) = effective_zoom(doc, node) {
            if zoom != 1.0 {
                meta.natural_width = meta.natural_width.map(|value| value * zoom);
                meta.natural_height = meta.natural_height.map(|value| value * zoom);
            }
        }
    }
    apply_svg_view_box(doc, node, el, meta);
    meta.is_compressible = meta.is_form_control && is_compressible(doc, node, el);
    meta.is_color_input = meta.is_form_control && is_color_input(doc, node, el);
    let ratio = if meta.is_form_control {
        None
    } else if (&**doc.tag_name(el) == "object" && meta.aspect_ratio.is_none()) || image_no_picture {
        meta.aspect_ratio
    } else {
        meta.aspect_ratio.or_else(|| {
            let (width, height) = (meta.natural_width?, meta.natural_height?);
            (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
                .then_some(width / height)
        })
    };
    meta.aspect_ratio = ratio;
}

fn effective_zoom(doc: &Document, node: NodeId) -> Option<f32> {
    let style = doc.style_id(node)?;
    let styles = doc.styles();
    Some(styles.pool.effective_zoom(style))
}

fn apply_default_form_control(
    doc: &Document,
    node: NodeId,
    el: &ElementData,
    meta: &mut BoxMetadata,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) {
    let input_type = doc.attr(node, &LocalName::from("type")).unwrap_or("");
    let input_type = input_type.to_ascii_lowercase();
    if input_type == "hidden" {
        return;
    }
    let size = match (&**doc.tag_name(el), input_type.as_str()) {
        ("input", "checkbox" | "radio") => checkable_size(doc, node),
        ("input", "range") => range_size(),
        ("input", "button" | "submit" | "reset" | "image") => BUTTON_SIZE,
        ("input", "date" | "time" | "week" | "month" | "datetime-local") => {
            date_time_intrinsic(input_type.as_str(), style, fonts)
        }
        ("input", "file") => {
            let line = crate::fc::file_input::file_line(doc, node, fonts, style);
            (line.width, line.above + line.below)
        }
        ("input", "color") => COLOR_SIZE,
        ("input", _) => text_input_intrinsic(doc, node, style, fonts),
        ("textarea", _) => textarea_intrinsic(doc, node, style, fonts),
        ("select", _) => SELECT_SIZE,
        ("button", _) => BUTTON_SIZE,
        _ => return,
    };
    meta.is_form_control = true;
    set_natural_dimensions(meta, size.0, size.1);
}

fn form_control_intrinsic(
    doc: &Document,
    node: NodeId,
    state: &FormControlState,
    style: &BoxStyle,
    fonts: Option<&FontRegistry>,
) -> (f32, f32) {
    match state {
        FormControlState::TextInput { .. } => text_input_intrinsic(doc, node, style, fonts),
        FormControlState::TextArea { .. } => textarea_intrinsic(doc, node, style, fonts),
        FormControlState::Checkbox { .. } | FormControlState::Radio { .. } => {
            checkable_size(doc, node)
        }
        FormControlState::Range { .. } => range_size(),
        FormControlState::Select { .. } => SELECT_SIZE,
        FormControlState::Button { .. } => BUTTON_SIZE,
    }
}

/// Whether a percentage width can make a control narrower than its content. Buttons, check boxes
/// and date fields keep the width of theirs.
fn is_compressible(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    if &**doc.tag_name(el) != "input" {
        return matches!(&**doc.tag_name(el), "select" | "textarea");
    }
    let kind = doc.attr(node, &local_name!("type")).unwrap_or("");
    !matches!(
        kind.to_ascii_lowercase().as_str(),
        "checkbox"
            | "radio"
            | "button"
            | "submit"
            | "reset"
            | "image"
            | "date"
            | "time"
            | "week"
            | "month"
            | "datetime-local"
    )
}

fn is_color_input(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    el.ns().is_html()
        && *doc.tag_name(el) == local_name!("input")
        && doc
            .attr(node, &local_name!("type"))
            .is_some_and(|kind| kind.eq_ignore_ascii_case("color"))
}

pub(crate) fn is_checkable(doc: &Document, node: NodeId, el: &ElementData) -> bool {
    el.ns().is_html()
        && *doc.tag_name(el) == local_name!("input")
        && doc.attr(node, &local_name!("type")).is_some_and(|kind| {
            kind.eq_ignore_ascii_case("checkbox") || kind.eq_ignore_ascii_case("radio")
        })
}

/// Without its native look a checkbox or radio button is an empty box.
fn checkable_size(doc: &Document, node: NodeId) -> (f32, f32) {
    if crate::fc::inline::has_native_look(doc, node) {
        CHECKBOX_SIZE
    } else {
        (0.0, 0.0)
    }
}

fn range_size() -> (f32, f32) {
    (RANGE_WIDTH, RANGE_HEIGHT)
}

pub(super) fn natural_meta(
    width: Option<f32>,
    height: Option<f32>,
    aspect_ratio: Option<f32>,
    has_natural_size: bool,
) -> BoxMetadata {
    BoxMetadata {
        natural_width: width,
        natural_height: height,
        aspect_ratio,
        has_natural_size,
        col_span: 1,
        row_span: 1,
        ..BoxMetadata::default()
    }
}

fn set_natural_dimensions(meta: &mut BoxMetadata, width: f32, height: f32) {
    // A control can be empty. For other elements zero means that the size is not known.
    let is_control = meta.is_form_control;
    let valid = |value: f32| value.is_finite() && (value > 0.0 || (is_control && value == 0.0));
    meta.natural_width = valid(width).then_some(width);
    meta.natural_height = valid(height).then_some(height);
    if valid(width) && valid(height) && !is_control {
        meta.aspect_ratio = Some(width / height);
    }
}

fn set_u32_dimensions(meta: &mut BoxMetadata, width: u32, height: u32) {
    set_natural_dimensions(meta, width as f32, height as f32);
}

/// A canvas can be empty, and then has no ratio.
fn set_canvas_size(meta: &mut BoxMetadata, width: f32, height: f32) {
    meta.natural_width = Some(width);
    meta.natural_height = Some(height);
    meta.aspect_ratio = (width > 0.0 && height > 0.0).then(|| width / height);
}

fn apply_dimension_attr(doc: &Document, node: NodeId, name: &str, target: &mut Option<f32>) {
    let attr = LocalName::from(name);
    let raw = doc.attr(node, &attr).unwrap_or("");
    let raw = raw.trim().trim_end_matches("px").trim_end_matches("PX");
    let parsed = raw.parse::<f32>().ok();
    let size = parsed.filter(|size| size.is_finite() && *size >= 0.0);
    *target = size.or(*target);
}

#[cold]
#[inline(never)]
fn apply_svg_view_box(doc: &Document, node: NodeId, el: &ElementData, meta: &mut BoxMetadata) {
    if meta.aspect_ratio.is_some() || &**doc.tag_name(el) != "svg" {
        return;
    }
    let raw = doc.attr(node, &LocalName::from("viewBox"));
    let raw = raw.or_else(|| doc.attr(node, &LocalName::from("viewbox")));
    let Some(raw) = raw else {
        return;
    };
    let parts = raw.split(|c: char| c.is_ascii_whitespace() || c == ',');
    let mut parts = parts.filter_map(|part| part.parse::<f32>().ok());
    let (Some(width), Some(height)) = (parts.nth(2), parts.next()) else {
        return;
    };
    if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
        meta.aspect_ratio = Some(width / height);
    }
}
