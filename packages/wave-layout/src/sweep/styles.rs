// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the sweep needs to know about an element, looked up once per computed style.

use std::cell::{Cell, RefCell};
use std::sync::Arc;

use markup5ever::LocalName;
use rustc_hash::FxHashMap;
use style::properties::ComputedValues;
use style::selector_parser::PseudoElement;
use style::servo_arc::Arc as ServoArc;
use wave_dom::element::ElementData;
use wave_dom::{Document, NodeId};

use super::flat;
use super::generated::{GeneratedText, PieceText, HAS_AFTER, HAS_BEFORE};
use crate::box_tree::StyleId;
use crate::fc::keyword_limits::is_content_size;
use crate::style_extract::{
    extract_box_style, AlignValue, BoxStyle, ClearSide, ContentPiece, DisplayMode, FloatSide,
    LengthPctAuto, ListStyleType, OverflowMode, PositionKind,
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
/// A first-line or first-letter pseudo changes the lines of the block.
pub(super) const STYLE_FIRST: u8 = 1 << 5;
/// The unicode-bidi value is not plain normal or isolate.
pub(super) const STYLE_BIDI: u8 = 1 << 6;

#[derive(Debug)]
pub(super) struct SweepStyle {
    pub(super) hash: u64,
    /// Where the computed style is.
    pub(super) address: usize,
    /// The element name that `role` is for. Elements of other kinds can share a computed style.
    tag: LocalName,
    pub(super) style: Arc<BoxStyle>,
    /// The style of text in the block, once a paragraph asked for it.
    pub(super) text: Option<StyleId>,
    pub(super) role: Role,
    pub(super) flags: u8,
    /// Which eager pseudo styles the element has: `HAS_BEFORE` and `HAS_AFTER`.
    pub(super) pseudos: u8,
    /// The element's `content-visibility` is `auto`, which the old engine lays out.
    auto_visibility: bool,
    /// Its children need the flat tree: a `details`, a slot or a shadow host.
    pub(super) flat: bool,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct PseudoInfo {
    pub(super) role: Role,
    pub(super) display: DisplayMode,
    pub(super) edges: bool,
    pub(super) image: bool,
}

/// One remembered lookup, by the address of a computed style and its pseudo bits.
#[derive(Clone, Copy, Default)]
struct Slot {
    address: usize,
    bits: u8,
    id: u32,
}

const SLOTS: usize = 64;

/// One extracted style kept across passes. The computed style is held so its address stays in
/// use and cannot be handed to a restyled element while the entry lives.
struct CachedStyle {
    computed: ServoArc<ComputedValues>,
    style: Arc<BoxStyle>,
}

struct StyleCache {
    doc: usize,
    epoch: u32,
    entries: FxHashMap<(usize, u8), CachedStyle>,
}

/// The cache is dropped when the document or its style epoch changes, so no pointer outlives one.
const STYLE_CACHE_MAX: usize = 2048;

thread_local! {
    static STYLE_CACHE: RefCell<StyleCache> = RefCell::new(StyleCache {
        doc: 0,
        epoch: u32::MAX,
        entries: FxHashMap::default(),
    });
}

/// The largest table lengths seen for a document, so the next pass allocates once.
#[derive(Clone, Copy, Default)]
struct Sizes {
    doc: usize,
    list: usize,
    ids: usize,
    pseudos: usize,
    anonymous: usize,
}

thread_local! {
    static SIZES: Cell<Sizes> = Cell::new(Sizes::default());
}

/// Styles by the address of their computed style. The document keeps those alive, and it cannot
/// change while the table borrows it, so an address never gets another style.
pub(super) struct Styles<'a> {
    doc: &'a Document,
    ids: FxHashMap<(usize, u8), u32>,
    /// A direct-mapped cache in front of `ids`, since neighbouring elements mostly share a style.
    slots: [Slot; SLOTS],
    list: Vec<SweepStyle>,
    pseudo_infos: FxHashMap<usize, Option<PseudoInfo>>,
    /// The generated text walker, made on the first pseudo that needs its text.
    generated: Option<GeneratedText<'a>>,
    /// Styles of anonymous boxes, by the style they inherit from and their box tree style.
    anonymous: FxHashMap<(u32, StyleId), u32>,
}

impl<'a> Styles<'a> {
    pub(crate) fn doc(&self) -> &'a Document {
        self.doc
    }

    pub(super) fn new(doc: &'a Document) -> Self {
        let doc_key = doc as *const Document as usize;
        let sizes = SIZES.with(|cell| {
            let sizes = cell.get();
            if sizes.doc == doc_key {
                sizes
            } else {
                Sizes {
                    doc: doc_key,
                    ..Sizes::default()
                }
            }
        });
        let room = |len: usize| len + (len >> 3);
        Self {
            doc,
            ids: FxHashMap::with_capacity_and_hasher(room(sizes.ids), Default::default()),
            slots: [Slot::default(); SLOTS],
            list: Vec::with_capacity(room(sizes.list)),
            pseudo_infos: FxHashMap::with_capacity_and_hasher(
                room(sizes.pseudos),
                Default::default(),
            ),
            generated: None,
            anonymous: FxHashMap::with_capacity_and_hasher(
                room(sizes.anonymous),
                Default::default(),
            ),
        }
    }

    /// Remember the table lengths so the next pass of this document allocates once.
    fn note_sizes(&self) {
        let doc = self.doc as *const Document as usize;
        let (list, ids, pseudos, anonymous) = (
            self.list.len(),
            self.ids.len(),
            self.pseudo_infos.len(),
            self.anonymous.len(),
        );
        let _ = SIZES.try_with(|cell| {
            let prev = cell.get();
            let base = if prev.doc == doc {
                prev
            } else {
                Sizes {
                    doc,
                    ..Sizes::default()
                }
            };
            cell.set(Sizes {
                doc,
                list: base.list.max(list),
                ids: base.ids.max(ids),
                pseudos: base.pseudos.max(pseudos),
                anonymous: base.anonymous.max(anonymous),
            });
        });
    }

    /// The style of an anonymous box that inherits from `base` and has `style`.
    pub(super) fn anonymous(&mut self, base: u32, key: StyleId, style: &BoxStyle) -> u32 {
        if let Some(&id) = self.anonymous.get(&(base, key)) {
            return id;
        }
        let parent = &self.list[base as usize];
        let (tag, address, parent_flags) = (parent.tag.clone(), parent.address, parent.flags);
        let style = Arc::new(style.clone());
        let id = self.list.len() as u32;
        let entry = SweepStyle {
            hash: style.hash64(),
            address,
            tag,
            role: box_role(&style),
            flags: flags_of(&style) | (parent_flags & STYLE_FIRST),
            pseudos: 0,
            auto_visibility: false,
            flat: false,
            text: None,
            style,
        };
        self.list.push(entry);
        self.anonymous.insert((base, key), id);
        self.note_sizes();
        id
    }

    /// The generated text piece of `node`'s `::before` or `::after`.
    pub(super) fn piece(&mut self, style: u32, node: NodeId, before: bool) -> Option<PieceText> {
        let bit = if before { HAS_BEFORE } else { HAS_AFTER };
        if self.list[style as usize].pseudos & bit == 0 {
            return None;
        }
        if let Some(generated) = self.generated.as_ref() {
            if let Some(piece) = generated.cached(node, before) {
                return piece;
            }
        }
        let pseudo = if before {
            PseudoElement::Before
        } else {
            PseudoElement::After
        };
        let computed = self
            .doc
            .element(node)
            .and_then(|el| el.stylo_data.borrow().styles.pseudos.get(&pseudo).cloned())?;
        let doc = self.doc;
        let generated = self
            .generated
            .get_or_insert_with(|| GeneratedText::new(doc));
        if let Some(piece) = generated.simple_piece(node, before, &computed) {
            return piece;
        }
        generated.piece(node, before)
    }

    pub(super) fn marker_piece(&mut self, node: NodeId) -> Result<Option<PieceText>, ()> {
        let doc = self.doc;
        let generated = self
            .generated
            .get_or_insert_with(|| GeneratedText::new(doc));
        generated.marker_piece(node)
    }

    /// The style of a generated text piece.
    pub(super) fn generated_style(&self, id: u32) -> Option<&BoxStyle> {
        self.generated.as_ref().map(|generated| generated.style(id))
    }

    /// The caller's buffer that the generated text pieces point into.
    pub(super) fn generated_buffer(&self) -> &str {
        self.generated.as_ref().map_or("", GeneratedText::buffer)
    }

    pub(super) fn get(&self, id: u32) -> &SweepStyle {
        &self.list[id as usize]
    }

    pub(super) fn len(&self) -> usize {
        self.list.len()
    }

    /// The style of an element. `None` is for one that was never styled.
    pub(super) fn of(&mut self, el: &ElementData) -> Option<u32> {
        let data = el.stylo_data.borrow();
        let computed = data.styles.get_primary()?;
        let key: *const style::properties::ComputedValues = &**computed;
        let pseudos = &data.styles.pseudos;
        let mut bits = 0;
        let mut first = false;
        if !pseudos.is_empty() {
            if pseudos.get(&PseudoElement::Before).is_some() {
                bits |= HAS_BEFORE;
            }
            if pseudos.get(&PseudoElement::After).is_some() {
                bits |= HAS_AFTER;
            }
            first = pseudos.get(&PseudoElement::FirstLine).is_some()
                || pseudos.get(&PseudoElement::FirstLetter).is_some();
        }
        let bidi = !matches!(
            *computed.get_unicode_bidi(),
            style::values::computed::UnicodeBidi::Normal
                | style::values::computed::UnicodeBidi::Isolate
        );
        let next = self.list.len() as u32;
        let address = key as usize;
        let slot = (address.wrapping_mul(0x9E37_79B9) >> 2) & (SLOTS - 1);
        let known = self.slots[slot];
        let id = if known.address == address && known.bits == bits {
            known.id
        } else {
            let id = *self.ids.entry((address, bits)).or_insert(next);
            self.slots[slot] = Slot { address, bits, id };
            id
        };
        if id == next {
            let doc_key = self.doc as *const Document as usize;
            let epoch = self.doc.style_epoch();
            let style_key = (address, bits);
            let cached = STYLE_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                if cache.doc != doc_key || cache.epoch != epoch {
                    cache.entries.clear();
                    cache.doc = doc_key;
                    cache.epoch = epoch;
                }
                cache
                    .entries
                    .get(&style_key)
                    .filter(|entry| std::ptr::eq(&*entry.computed, &**computed))
                    .map(|entry| Arc::clone(&entry.style))
            });
            let mut style = match cached {
                Some(style) => style,
                None => {
                    let style = Arc::new(extract_box_style(computed));
                    // A button can clear this flag through the rare Arc; caching it would share
                    // that Arc and lose the deferred transform registered under it.
                    let cacheable = !style
                        .rare
                        .as_ref()
                        .is_some_and(|rare| rare.align_content_unsafe);
                    if cacheable {
                        STYLE_CACHE.with(|cell| {
                            let mut cache = cell.borrow_mut();
                            if cache.entries.len() >= STYLE_CACHE_MAX {
                                cache.entries.clear();
                            }
                            cache.entries.insert(
                                style_key,
                                CachedStyle {
                                    computed: ServoArc::clone(computed),
                                    style: Arc::clone(&style),
                                },
                            );
                        });
                    }
                    style
                }
            };
            let flows = !matches!(
                style.display,
                DisplayMode::Flex
                    | DisplayMode::InlineFlex
                    | DisplayMode::Grid
                    | DisplayMode::InlineGrid
            );
            if flows && el.ns.is_html() && &*el.local_name == "button" {
                let style = Arc::make_mut(&mut style);
                style.align_content = AlignValue::Center;
                if let Some(rare) = style.rare.as_mut().filter(|rare| rare.align_content_unsafe) {
                    Arc::make_mut(rare).align_content_unsafe = false;
                }
            }
            let auto_visibility = *computed.get_content_visibility()
                == style::values::computed::ContentVisibility::Auto;
            let role = if auto_visibility {
                Role::Island
            } else {
                role_of(el, &style)
            };
            let mut flags = flags_of(&style);
            if first {
                flags |= STYLE_FIRST;
            }
            if bidi {
                flags |= STYLE_BIDI;
            }
            self.list.push(SweepStyle {
                hash: style.hash64(),
                address,
                tag: el.local_name.clone(),
                style,
                text: None,
                role,
                flags,
                pseudos: bits,
                auto_visibility,
                flat: flat::needs_flat(el),
            });
            self.note_sizes();
        } else if self.list[id as usize].tag != el.local_name {
            let entry = &mut self.list[id as usize];
            entry.tag = el.local_name.clone();
            entry.role = if entry.auto_visibility {
                Role::Island
            } else {
                role_of(el, &entry.style)
            };
            entry.flat = flat::needs_flat(el);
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
    /// The caller has the style of `node`, so a style without pseudos costs one flag test.
    pub(super) fn pseudo_of(
        &mut self,
        style: u32,
        node: NodeId,
        pseudo: PseudoElement,
    ) -> Option<Role> {
        self.pseudo_box(style, node, pseudo).map(|info| info.role)
    }

    pub(super) fn pseudo_box(
        &mut self,
        style: u32,
        node: NodeId,
        pseudo: PseudoElement,
    ) -> Option<PseudoInfo> {
        let bit = match pseudo {
            PseudoElement::Before => HAS_BEFORE,
            PseudoElement::After => HAS_AFTER,
            _ => return None,
        };
        if self.list[style as usize].pseudos & bit == 0 {
            return None;
        }
        self.pseudo_info(node, pseudo)
    }

    /// The style of a box that `::before` or `::after` makes, or `None` if there is no such box.
    pub(super) fn pseudo(&mut self, node: NodeId, pseudo: PseudoElement) -> Option<Role> {
        self.pseudo_info(node, pseudo).map(|info| info.role)
    }

    fn pseudo_info(&mut self, node: NodeId, pseudo: PseudoElement) -> Option<PseudoInfo> {
        let el = self.doc.element(node)?;
        let data = el.stylo_data.borrow();
        let computed = data.styles.pseudos.get(&pseudo)?;
        let key: *const style::properties::ComputedValues = &**computed;
        if let Some(&info) = self.pseudo_infos.get(&(key as usize)) {
            return info;
        }
        let doc = self.doc;
        let generated = self
            .generated
            .get_or_insert_with(|| GeneratedText::new(doc));
        let style = generated.style_of(computed);
        let is_shown = style.display != DisplayMode::None && !style.content_none();
        let content_image = style.content_image()
            || style
                .content_pieces()
                .iter()
                .any(|piece| matches!(piece, ContentPiece::Image(_)));
        let info = is_shown.then(|| PseudoInfo {
            role: box_role(&style),
            display: style.display,
            edges: style.has_inline_edges(),
            image: content_image,
        });
        self.pseudo_infos.insert(key as usize, info);
        self.note_sizes();
        info
    }
}

/// Elements whose boxes do not follow from their style alone.
pub(super) fn is_special(el: &ElementData) -> bool {
    !el.ns.is_html()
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
                | "fieldset"
                | "optgroup"
                | "option"
                | "rt"
                | "rp"
        )
}

/// The element kind that made a box an island, as a condition key for the counts.
pub(super) fn special_key(el: &ElementData) -> &'static str {
    if !el.ns.is_html() {
        return "special=foreign";
    }
    if el.shadow_root().is_some() {
        return "special=shadow";
    }
    match &*el.local_name {
        "img" => "special=img",
        "svg" => "special=svg",
        "canvas" => "special=canvas",
        "video" | "audio" => "special=media",
        "iframe" => "special=iframe",
        "input" => "special=input",
        "textarea" => "special=textarea",
        "select" => "special=select",
        "object" | "embed" => "special=embed",
        "button" => "special=button",
        "details" => "special=details",
        "fieldset" => "special=fieldset",
        "optgroup" | "option" => "special=option",
        "slot" => "special=slot",
        "rt" | "rp" => "special=ruby",
        _ => "special=other",
    }
}

/// A display mode as a condition key for the counts.
pub(super) fn display_key(display: DisplayMode) -> &'static str {
    match display {
        DisplayMode::None => "display=none",
        DisplayMode::Contents => "display=contents",
        DisplayMode::Block => "display=block",
        DisplayMode::Inline => "display=inline",
        DisplayMode::InlineBlock => "display=inline-block",
        DisplayMode::Flex => "display=flex",
        DisplayMode::InlineFlex => "display=inline-flex",
        DisplayMode::Grid => "display=grid",
        DisplayMode::InlineGrid => "display=inline-grid",
        DisplayMode::Table => "display=table",
        DisplayMode::InlineTable => "display=inline-table",
        DisplayMode::TableRowGroup => "display=table-row-group",
        DisplayMode::TableHeaderGroup => "display=table-header-group",
        DisplayMode::TableFooterGroup => "display=table-footer-group",
        DisplayMode::TableRow => "display=table-row",
        DisplayMode::TableCell => "display=table-cell",
        DisplayMode::TableColumn => "display=table-column",
        DisplayMode::TableColumnGroup => "display=table-column-group",
        DisplayMode::TableCaption => "display=table-caption",
        DisplayMode::ListItem => "display=list-item",
        DisplayMode::FlowRoot => "display=flow-root",
        DisplayMode::Ruby => "display=ruby",
        DisplayMode::BlockRuby => "display=block-ruby",
        DisplayMode::RubyBase => "display=ruby-base",
        DisplayMode::RubyBaseContainer => "display=ruby-base-container",
        DisplayMode::RubyText => "display=ruby-text",
        DisplayMode::RubyTextContainer => "display=ruby-text-container",
    }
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

/// The size property whose keyword value keeps a block from being a plain block.
fn size_key(style: &BoxStyle) -> Option<&'static str> {
    let sizes = [
        (style.width, "size=width"),
        (style.height, "size=height"),
        (style.min_width, "size=min-width"),
        (style.min_height, "size=min-height"),
        (style.max_width, "size=max-width"),
        (style.max_height, "size=max-height"),
    ];
    sizes.into_iter().find_map(|(value, key)| {
        matches!(
            value,
            LengthPctAuto::MinContent
                | LengthPctAuto::MaxContent
                | LengthPctAuto::FitContent
                | LengthPctAuto::Stretch
                | LengthPctAuto::CalcSize { .. }
        )
        .then_some(key)
    })
}

/// A condition on the style that keeps the sweep from laying out a block itself.
fn style_key(style: &BoxStyle) -> Option<&'static str> {
    if style.is_multicol() {
        return Some("multicol");
    }
    if style.writing_mode.is_vertical() {
        return Some("vertical");
    }
    if style.skips_contents() {
        return Some("skips");
    }
    if style.aspect_ratio.is_some() {
        return Some("aspect");
    }
    if style.spans_columns() {
        return Some("spans");
    }
    if style.content_image() {
        return Some("image");
    }
    None
}

/// The condition that keeps a block in flow from being a plain block, for the counts.
fn block_condition(style: &BoxStyle) -> Option<&'static str> {
    if !matches!(
        style.display,
        DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem
    ) {
        return Some(display_key(style.display));
    }
    if let Some(key) = size_key(style).or_else(|| late_key(style)) {
        return Some(key);
    }
    if !matches!(style.justify_self, AlignValue::Auto | AlignValue::Normal) {
        return Some("justify-self");
    }
    if !matches!(
        style.align_content,
        AlignValue::Normal | AlignValue::LastBaseline
    ) {
        return Some("align-content");
    }
    style_key(style)
}

/// What the old engine settles after the content is laid out: limits that name the size of the
/// content, and lines trimmed to their text.
pub(super) fn late_key(style: &BoxStyle) -> Option<&'static str> {
    let limits = [
        style.min_width,
        style.max_width,
        style.min_height,
        style.max_height,
    ];
    if limits
        .into_iter()
        .any(|limit| is_content_size(limit) || limit == LengthPctAuto::Stretch)
    {
        return Some("keyword-limit");
    }
    (style.text_box.trim_start() || style.text_box.trim_end()).then_some("text-box-trim")
}

/// Whether width and height follow from the containing block and the content in the usual way.
fn is_plain_block(style: &BoxStyle) -> bool {
    block_condition(style).is_none()
}

/// The condition that made a block in flow an island, for the counts.
pub(super) fn block_key(el: &ElementData, style: &BoxStyle) -> &'static str {
    block_condition(style).unwrap_or_else(|| special_key(el))
}

/// The condition on a nested block's style that makes the sweep refuse it.
pub(super) fn nested_key(style: &BoxStyle) -> Option<&'static str> {
    if !matches!(
        style.display,
        DisplayMode::Block
            | DisplayMode::FlowRoot
            | DisplayMode::ListItem
            | DisplayMode::InlineBlock
            | DisplayMode::TableCell
    ) {
        return Some(display_key(style.display));
    }
    if let Some(key) = late_key(style) {
        return Some(key);
    }
    if style.is_multicol() {
        return Some("multicol");
    }
    if style.writing_mode.is_vertical() {
        return Some("vertical");
    }
    if style.skips_contents() {
        return Some("skips");
    }
    if style.aspect_ratio.is_some() {
        return Some("aspect");
    }
    None
}

/// The condition in an inline element that makes the sweep leave the lines to the old engine.
pub(super) fn inline_key(el: Option<&ElementData>, display: Option<DisplayMode>) -> &'static str {
    match display {
        Some(DisplayMode::InlineBlock) => "inline-block",
        Some(DisplayMode::InlineFlex) => "inline-flex",
        Some(DisplayMode::InlineGrid) => "inline-grid",
        Some(DisplayMode::InlineTable) => "inline-table",
        Some(DisplayMode::Ruby)
        | Some(DisplayMode::BlockRuby)
        | Some(DisplayMode::RubyBase)
        | Some(DisplayMode::RubyBaseContainer)
        | Some(DisplayMode::RubyText)
        | Some(DisplayMode::RubyTextContainer) => "ruby",
        Some(DisplayMode::Inline) => el.map_or("inline", special_key),
        Some(other) => display_key(other),
        None => "unstyled",
    }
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
