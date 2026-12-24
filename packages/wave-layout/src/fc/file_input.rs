// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Size of a file input, which holds a button and a label on one line. The page can style the
//! button through `::file-selector-button`.

use style::selector_parser::PseudoElement;
use style::values::computed::Appearance;
use wave_dom::{Document, NodeId};
use wave_text::fonts::FontRegistry;

use super::inline::{resolve_style_font, text_field_box};
use crate::style_extract::{
    extract_box_style, BoxSizing, BoxStyle, DisplayMode, FloatSide, FontFamilyEntry, LengthPctAuto,
    PositionKind, VerticalAlign,
};

const BUTTON_TEXT: &str = "Choose File";
const LABEL_TEXT: &str = "No file chosen";
const LABEL_GAP: f32 = 4.0;
/// The control is at least as wide as this many zeros.
const MIN_ZEROS: f32 = 34.0;
const ZERO_ADVANCE: f32 = 0.572;
const LETTER_ADVANCE: f32 = 0.5;

/// The line of a file input: its extent above and below the baseline, and the natural width.
pub(crate) struct FileLine {
    pub above: f32,
    pub below: f32,
    pub width: f32,
}

struct Button {
    above: f32,
    below: f32,
    width: f32,
    align: VerticalAlign,
}

struct FaceMetrics {
    ascent: f32,
    descent: f32,
    gap: f32,
    text_width: f32,
}

pub(crate) fn file_line(
    doc: &Document,
    node: NodeId,
    fonts: Option<&FontRegistry>,
    style: &BoxStyle,
) -> FileLine {
    let (_, ascent, _, height) = text_field_box(fonts, style);
    let extra = style.line_height.map_or(0.0, |line| line - height);
    let lead = (extra * 0.5).floor();
    let mut above = ascent + lead;
    let mut below = height - ascent + extra - lead;
    let zero = advance_per_em(fonts, style, '0').unwrap_or(ZERO_ADVANCE) * style.font_size;
    let mut width = text_width(fonts, style, LABEL_TEXT);
    if let Some(button) = button(doc, node, fonts) {
        let height = button.above + button.below;
        match button.align {
            VerticalAlign::Top => below = below.max(height - above),
            VerticalAlign::Bottom => above = above.max(height - below),
            _ => {
                above = above.max(button.above);
                below = below.max(button.below);
            }
        }
        width += button.width + LABEL_GAP;
    }
    // A sum of advances can end a hair above a whole pixel, which must not add another one.
    let width = (width.max(zero * MIN_ZEROS) - 0.01).ceil().max(0.0);
    FileLine {
        above,
        below,
        width,
    }
}

fn button(doc: &Document, node: NodeId, fonts: Option<&FontRegistry>) -> Option<Button> {
    let computed = doc.probe_pseudo_style(node, PseudoElement::FileSelectorButton)?;
    let style = extract_box_style(&computed);
    if style.display == DisplayMode::None
        || style.float != FloatSide::None
        || matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
    {
        return None;
    }
    let face = face_metrics(fonts, &style);
    let is_native =
        computed.get_box().appearance != Appearance::None && !doc.style_has_page_look(&computed);
    let normal = face.ascent + face.descent + face.gap;
    // The native look ignores the line height.
    let line = style.line_height.filter(|_| !is_native).unwrap_or(normal);
    let gap_above = (face.gap * 0.5).floor();
    let mut above = face.ascent + gap_above + ((line - normal) * 0.5).floor();

    let [pad_top, pad_right, pad_bottom, pad_left] =
        style.padding().map(|side| side.resolve_or_zero(None));
    let [border_top, border_right, border_bottom, border_left] = style.border;
    let frame = pad_top + pad_bottom + border_top + border_bottom;
    let given = |size: LengthPctAuto| {
        let size = size.resolve(None)?;
        let is_border_box = style.box_sizing == BoxSizing::BorderBox;
        Some(if is_border_box {
            (size - frame).max(0.0)
        } else {
            size
        })
    };
    let content = given(style.height).unwrap_or(line);
    let content = given(style.min_height()).map_or(content, |min| content.max(min));
    // A button centers its text, and text that is too tall starts at the top.
    above += ((content - line) * 0.5).max(0.0);

    let margin = |side: LengthPctAuto| side.resolve(None).unwrap_or(0.0);
    Some(Button {
        above: margin(style.margin[0]) + border_top + pad_top + above,
        below: content - above + pad_bottom + border_bottom + margin(style.margin[2]),
        width: face.text_width + pad_left + pad_right + border_left + border_right,
        align: style.vertical_align,
    })
}

/// The system font of the button is not among the fonts of a page, so its numbers are fixed.
fn face_metrics(fonts: Option<&FontRegistry>, style: &BoxStyle) -> FaceMetrics {
    let first = style.font_families.first();
    let is_system =
        matches!(first, Some(FontFamilyEntry::Named(name)) if name.eq_ignore_ascii_case("arial"));
    if is_system {
        let size = style.font_size.max(0.0);
        return FaceMetrics {
            ascent: (0.905 * size).round(),
            descent: (0.212 * size).round(),
            gap: (0.033 * size).round(),
            text_width: 5.335 * size,
        };
    }
    let (_, ascent, descent, height) = text_field_box(fonts, style);
    FaceMetrics {
        ascent,
        descent,
        gap: height - ascent - descent,
        text_width: text_width(fonts, style, BUTTON_TEXT),
    }
}

fn text_width(fonts: Option<&FontRegistry>, style: &BoxStyle, text: &str) -> f32 {
    let advance = |ch| advance_per_em(fonts, style, ch).unwrap_or(LETTER_ADVANCE);
    text.chars().map(advance).sum::<f32>() * style.font_size
}

fn advance_per_em(fonts: Option<&FontRegistry>, style: &BoxStyle, ch: char) -> Option<f32> {
    let fonts = fonts?;
    let font = resolve_style_font(fonts, style, Some(ch))?;
    fonts.char_advance_per_em(font.id, ch)
}
