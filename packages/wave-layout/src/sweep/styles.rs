// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the sweep needs to know about an element, looked up once per computed style.

use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use style::selector_parser::PseudoElement;
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId};

use super::generated::{GeneratedText, PieceText};
use crate::box_tree::StyleId;
use crate::geometry::WritingMode;
use crate::style_extract::{
    extract_box_style, AlignValue, BoxStyle, ClearSide, DisplayMode, FloatSide, LengthPctAuto,
    ListStyleType, OverflowMode, PositionKind,
};

/// What an element is to the block around it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Role {
    None,
    /// No box of its own: its children belong to the block around it.
    Contents,
    OutOfFlow,
    Float,
    /// Part of a line.
    Inline,
    /// A block that the sweep lays out itself.
    Block,
    /// A block that the old engine lays out.
    Island,
}

/// Establishes a formatting context, whatever is around it.
pub(super) const STYLE_BFC: u8 = 1;
/// Only its overflow makes it establish one, which the body can hand on to the viewport.
pub(super) const STYLE_SCROLLS: u8 = 1 << 1;
pub(super) const STYLE_CLEARS: u8 = 1 << 2;
/// A list item whose marker is outside of its lines.
pub(super) const STYLE_MARKER: u8 = 1 << 3;
/// The children are not stretched to the width of the block.
pub(super) const STYLE_PLACES_ITEMS: u8 = 1 << 4;

#[derive(Debug)]
pub(super) struct SweepStyle {
    /// The element name that `role` is for. Elements of other kinds can share a computed style.
    tag: LocalName,
    /// The element's `content-visibility` is `auto`, which the old engine lays out.
    auto_visibility: bool,
    pub(super) role: Role,
    pub(super) flags: u8,
    pub(super) hash: u64,
    /// Where the computed style is.
    pub(super) address: usize,
    /// The style of text in the block, once a paragraph asked for it.
    pub(super) text: Option<StyleId>,
    pub(super) style: BoxStyle,
}

/// Styles by the address of their computed style. The document keeps those alive, and it cannot
/// change while the table borrows it, so an address never gets another style.
pub(super) struct Styles<'a> {
    doc: &'a Document,
    ids: FxHashMap<usize, u32>,
    list: Vec<SweepStyle>,
    /// Role of a `::before` or `::after` box, by the address of that pseudo's computed style.
    pseudo_roles: FxHashMap<usize, Option<Role>>,
    /// The generated text walker, made on the first pseudo that needs its text.
    generated: Option<GeneratedText<'a>>,
}

impl<'a> Styles<'a> {
    pub(super) fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            ids: FxHashMap::default(),
            list: Vec::new(),
            pseudo_roles: FxHashMap::default(),
            generated: None,
        }
    }

    /// The generated text piece of `node`'s `::before` or `::after`, and the style of its text.
    pub(super) fn piece(&mut self, node: NodeId, before: bool) -> Option<(PieceText, BoxStyle)> {
        let doc = self.doc;
        let generated = self
            .generated
            .get_or_insert_with(|| GeneratedText::new(doc));
        let piece = generated.piece(node, before)?;
        Some((piece, generated.style(piece.style).clone()))
    }

    /// The caller's buffer that the generated text pieces point into.
    pub(super) fn generated_buffer(&self) -> &str {
        self.generated.as_ref().map_or("", GeneratedText::buffer)
    }

    pub(super) fn get(&self, id: u32) -> &SweepStyle {
        &self.list[id as usize]
    }

    /// The style of an element. `None` is for one that was never styled.
    pub(super) fn of(&mut self, el: &ElementData) -> Option<u32> {
        let data = el.stylo_data.borrow();
        let computed = data.styles.get_primary()?;
        let key: *const style::properties::ComputedValues = &**computed;
        let next = self.list.len() as u32;
        let id = *self.ids.entry(key as usize).or_insert(next);
        if id == next {
            let style = extract_box_style(computed);
            let auto_visibility =
                *computed.get_content_visibility() == style::values::computed::ContentVisibility::Auto;
            let role = if auto_visibility { Role::Island } else { role_of(el, &style) };
            self.list.push(SweepStyle {
                tag: el.local_name.clone(),
                auto_visibility,
                role,
                flags: flags_of(&style),
                hash: style.hash64(),
                address: key as usize,
                text: None,
                style,
            });
        } else if self.list[id as usize].tag != el.local_name {
            let entry = &mut self.list[id as usize];
            entry.tag = el.local_name.clone();
            entry.role = if entry.auto_visibility { Role::Island } else { role_of(el, &entry.style) };
        }
        Some(id)
    }

    pub(super) fn get_mut(&mut self, id: u32) -> &mut SweepStyle {
        &mut self.list[id as usize]
    }

    /// Whether `::first-line` or `::first-letter` changes the first line in an element.
    pub(super) fn has_first_styles(&self, node: NodeId) -> bool {
        self.doc.element(node).is_some_and(|el| {
            let data = el.stylo_data.borrow();
            let pseudos = &data.styles.pseudos;
            pseudos.get(&PseudoElement::FirstLine).is_some()
                || pseudos.get(&PseudoElement::FirstLetter).is_some()
        })
    }

    /// The style of a box that `::before` or `::after` makes, or `None` if there is no such box.
    pub(super) fn pseudo(&mut self, node: NodeId, pseudo: PseudoElement) -> Option<Role> {
        let el = self.doc.element(node)?;
        let data = el.stylo_data.borrow();
        let computed = data.styles.pseudos.get(&pseudo)?;
        let key: *const style::properties::ComputedValues = &**computed;
        if let Some(&role) = self.pseudo_roles.get(&(key as usize)) {
            return role;
        }
        let style = extract_box_style(computed);
        let is_shown = style.display != DisplayMode::None && !style.content_none();
        let role = is_shown.then(|| box_role(&style));
        self.pseudo_roles.insert(key as usize, role);
        role
    }
}

/// Elements whose boxes do not follow from their style alone.
pub(super) fn is_special(el: &ElementData) -> bool {
    !el.ns.is_html()
        || el.shadow_root().is_some()
        || matches!(
            &*el.local_name,
            "img"
                | "svg"
                | "canvas"
                | "video"
                | "audio"
                | "iframe"
                | "input"
                | "textarea"
                | "select"
                | "object"
                | "embed"
                | "button"
                | "details"
                | "fieldset"
                | "optgroup"
                | "option"
                | "slot"
                | "rt"
                | "rp"
        )
}

fn role_of(el: &ElementData, style: &BoxStyle) -> Role {
    match box_role(style) {
        Role::Block if is_special(el) => Role::Island,
        // The children of these come from somewhere else, so they cannot be looked through.
        Role::Contents if is_special(el) => Role::Island,
        role => role,
    }
}

fn box_role(style: &BoxStyle) -> Role {
    if style.display == DisplayMode::None {
        return Role::None;
    }
    if style.display == DisplayMode::Contents {
        return Role::Contents;
    }
    if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
        return Role::OutOfFlow;
    }
    if style.float != FloatSide::None {
        return Role::Float;
    }
    match style.display {
        DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem => {
            if is_plain_block(style) {
                Role::Block
            } else {
                Role::Island
            }
        }
        DisplayMode::Inline
        | DisplayMode::InlineBlock
        | DisplayMode::InlineFlex
        | DisplayMode::InlineGrid
        | DisplayMode::InlineTable
        | DisplayMode::Ruby
        | DisplayMode::RubyBase
        | DisplayMode::RubyBaseContainer
        | DisplayMode::RubyText
        | DisplayMode::RubyTextContainer => Role::Inline,
        _ => Role::Island,
    }
}

/// Whether width and height follow from the containing block and the content in the usual way.
fn is_plain_block(style: &BoxStyle) -> bool {
    let is_length = |value: LengthPctAuto| {
        !matches!(
            value,
            LengthPctAuto::MinContent
                | LengthPctAuto::MaxContent
                | LengthPctAuto::FitContent
                | LengthPctAuto::Stretch
                | LengthPctAuto::CalcSize { .. }
        )
    };
    let sizes = [
        style.width,
        style.height,
        style.min_width,
        style.min_height,
        style.max_width,
        style.max_height,
    ];
    let has_plain_alignment = matches!(style.justify_self, AlignValue::Auto | AlignValue::Normal)
        && matches!(
            style.align_content,
            AlignValue::Normal | AlignValue::LastBaseline
        );
    sizes.into_iter().all(is_length)
        && has_plain_alignment
        && style.writing_mode == WritingMode::HorizontalTb
        && style.aspect_ratio.is_none()
        && style.line_clamp.is_none()
        && !style.is_multicol()
        && !style.spans_columns()
        && !style.has_size_containment()
        && !style.has_inline_size_containment()
        && !style.skips_contents()
        && !style.content_image()
}

fn flags_of(style: &BoxStyle) -> u8 {
    let scrolls = |mode| {
        matches!(
            mode,
            OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto
        )
    };
    let mut flags = 0;
    if style.has_contain_cb()
        || style.is_size_container()
        || style.align_content != AlignValue::Normal
            && style.align_content != AlignValue::LastBaseline
        || matches!(
            style.display,
            DisplayMode::FlowRoot
                | DisplayMode::Flex
                | DisplayMode::Grid
                | DisplayMode::Table
                | DisplayMode::TableCell
        )
        || style.is_multicol()
    {
        flags |= STYLE_BFC;
    }
    if scrolls(style.overflow_x) || scrolls(style.overflow_y) {
        flags |= STYLE_SCROLLS;
    }
    if style.clear != ClearSide::None {
        flags |= STYLE_CLEARS;
    }
    if style.display == DisplayMode::ListItem
        && !style.list_style_inside
        && style.list_style_type != ListStyleType::None
    {
        flags |= STYLE_MARKER;
    }
    if !matches!(style.justify_items, AlignValue::Normal | AlignValue::Auto) {
        flags |= STYLE_PLACES_ITEMS;
    }
    flags
}

/// Whether two blocks give their lines the same strut, as `LayoutCtx::shares_strut` has it.
pub(super) fn share_strut(a: &BoxStyle, b: &BoxStyle) -> bool {
    a.font_size == b.font_size
        && a.line_height == b.line_height
        && a.font_weight == b.font_weight
        && a.font_style == b.font_style
        && a.font_stretch == b.font_stretch
        && a.generic_family == b.generic_family
        && a.font_families == b.font_families
}
