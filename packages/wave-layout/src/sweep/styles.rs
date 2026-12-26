// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What the sweep needs to know about an element, looked up once per computed style.

#[cfg(target_pointer_width = "32")]
use std::mem::size_of;
use std::sync::Arc;

use markup5ever::local_name;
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
    LengthPct, LengthPctAuto, ListStyleType, OverflowMode, PositionKind, StyleInterner,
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
    /// The role that the style alone gives. `role` adds the element's own kind.
    base_role: Role,
    /// Whether a special element makes `base_role` an island.
    can_be_special: bool,
    pub(super) style: Arc<BoxStyle>,
    /// Keeps the computed style at `address` alive, so no other style takes its address.
    keep: ServoArc<ComputedValues>,
    /// The pass that last used this entry, to drop what a full pass did not use.
    seen: u32,
    /// The style of text in the block, once a paragraph asked for it.
    pub(super) text: Option<StyleId>,
    pub(super) role: Role,
    pub(super) flags: u8,
    /// Which eager pseudo styles the element has: `HAS_BEFORE`, `HAS_AFTER` and first styles.
    pub(super) pseudos: u8,
    /// Its children need the flat tree: a `details`, a slot or a shadow host.
    pub(super) flat: bool,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<SweepStyle>() <= 40);

#[derive(Clone, Copy, Debug)]
pub(super) struct PseudoInfo {
    pub(super) role: Role,
    pub(super) display: DisplayMode,
    pub(super) edges: bool,
    pub(super) image: bool,
}

/// High 3 bits of `id_bits`: the pseudo bits. Low 29 bits: the style id.
const SLOT_BITS_SHIFT: u32 = 29;
const SLOT_ID_MASK: u32 = (1 << SLOT_BITS_SHIFT) - 1;

/// One remembered lookup, by the address of a computed style and its pseudo bits.
#[derive(Clone, Copy, Debug, Default)]
struct Slot {
    address: usize,
    id_bits: u32,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<Slot>() == 8);

impl Slot {
    fn new(address: usize, bits: u8, id: u32) -> Self {
        Self {
            address,
            id_bits: (u32::from(bits) << SLOT_BITS_SHIFT) | (id & SLOT_ID_MASK),
        }
    }

    fn bits(self) -> u8 {
        (self.id_bits >> SLOT_BITS_SHIFT) as u8
    }

    fn id(self) -> u32 {
        self.id_bits & SLOT_ID_MASK
    }
}

const SLOTS: usize = 64;

/// A pseudo-element lookup, with the style that keeps its address from being reused.
#[derive(Debug)]
struct PseudoEntry {
    keep: ServoArc<ComputedValues>,
    info: Option<PseudoInfo>,
    seen: u32,
}

#[cfg(target_pointer_width = "32")]
const _: () = assert!(size_of::<PseudoEntry>() <= 16);

/// What a `Styles` table keeps between layout passes of one document. Each address it keys is
/// held by an `Arc`, so another style cannot take the address of a style it still knows.
#[derive(Debug)]
pub(super) struct StylesCache {
    epoch: u32,
    ids: FxHashMap<(usize, u8), u32>,
    /// A direct-mapped cache in front of `ids`, since neighbouring elements mostly share a style.
    slots: [Slot; SLOTS],
    list: Vec<SweepStyle>,
    pseudo_infos: FxHashMap<usize, PseudoEntry>,
    /// Styles of anonymous boxes, by the style they inherit from and their box tree style.
    anonymous: FxHashMap<(u32, StyleId), u32>,
    /// Shares the rare fields and fonts of the styles this table takes in.
    interner: StyleInterner,
    /// Counts the passes that looked entries up, so a full pass can drop the ones it missed.
    seen: u32,
}

impl StylesCache {
    fn new(doc: &Document) -> Self {
        // Most elements share a computed style, so start small and grow on demand.
        let room = (doc.node_count() / 64).clamp(8, 256);
        Self {
            epoch: doc.style_epoch(),
            ids: FxHashMap::with_capacity_and_hasher(room, Default::default()),
            slots: [Slot::default(); SLOTS],
            list: Vec::with_capacity(room),
            pseudo_infos: FxHashMap::with_capacity_and_hasher(room / 4, Default::default()),
            anonymous: FxHashMap::with_capacity_and_hasher(room / 8, Default::default()),
            interner: StyleInterner::new(),
            seen: 0,
        }
    }

    /// Whether the document still has the style epoch that the table was built for.
    pub(super) fn matches(&self, doc: &Document) -> bool {
        self.epoch == doc.style_epoch()
    }
}

/// Styles by the address of their computed style. The table holds a counted reference to each
/// style it keys, so an address never gets another style while the entry is kept.
pub(super) struct Styles<'a> {
    doc: &'a Document,
    cache: StylesCache,
    /// The generated text walker, made on the first pseudo that needs its text.
    generated: Option<GeneratedText<'a>>,
}

impl<'a> Styles<'a> {
    pub(super) fn new(doc: &'a Document) -> Self {
        Self {
            doc,
            cache: StylesCache::new(doc),
            generated: None,
        }
    }

    /// A table that continues `cache`, with no text style from the pass that built it.
    pub(super) fn with_cache(doc: &'a Document, mut cache: StylesCache) -> Self {
        cache.seen = cache.seen.wrapping_add(1);
        for entry in &mut cache.list {
            entry.text = None;
        }
        Self {
            doc,
            cache,
            generated: None,
        }
    }

    /// The table, to keep for the next layout pass of the same document.
    pub(super) fn into_cache(mut self) -> StylesCache {
        self.cache.interner.clear();
        self.cache
    }

    /// Whether a full pass did not use some entry, which a restyle or a removed node leaves.
    pub(super) fn has_stale(&self) -> bool {
        let seen = self.cache.seen;
        self.cache.list.iter().any(|entry| entry.seen != seen)
            || self
                .cache
                .pseudo_infos
                .values()
                .any(|entry| entry.seen != seen)
    }

    /// The style of an anonymous box that inherits from `base` and has `style`.
    pub(super) fn anonymous(&mut self, base: u32, key: StyleId, style: &BoxStyle) -> u32 {
        let seen = self.cache.seen;
        if let Some(&id) = self.cache.anonymous.get(&(base, key)) {
            let entry = &mut self.cache.list[id as usize];
            if *entry.style == *style {
                entry.seen = seen;
                return id;
            }
        }
        let (address, parent_flags, keep) = {
            let parent = &self.cache.list[base as usize];
            (parent.address, parent.flags, parent.keep.clone())
        };
        let style = Arc::new(style.clone());
        let role = box_role(&style);
        let id = self.cache.list.len() as u32;
        let entry = SweepStyle {
            hash: style.hash64(),
            address,
            base_role: role,
            can_be_special: matches!(role, Role::Block | Role::Contents),
            role,
            flags: flags_of(&style) | (parent_flags & STYLE_FIRST),
            pseudos: 0,
            flat: false,
            text: None,
            style,
            keep,
            seen,
        };
        self.cache.list.push(entry);
        self.cache.anonymous.insert((base, key), id);
        id
    }

    /// The generated text piece of `node`'s `::before` or `::after`.
    pub(super) fn piece(&mut self, style: u32, node: NodeId, before: bool) -> Option<PieceText> {
        let bit = if before { HAS_BEFORE } else { HAS_AFTER };
        if self.cache.list[style as usize].pseudos & bit == 0 {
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
            .stylo_data(node)
            .and_then(|data| data.borrow().styles.pseudos.get(&pseudo).cloned())?;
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
        &self.cache.list[id as usize]
    }

    pub(super) fn len(&self) -> usize {
        self.cache.list.len()
    }

    /// The style of an element. `None` is for one that was never styled.
    pub(super) fn of(&mut self, node: NodeId) -> Option<u32> {
        let doc = self.doc;
        let el = doc.element(node)?;
        let data = doc.stylo_data(node)?.borrow();
        let computed = data.styles.get_primary()?;
        let address = &**computed as *const ComputedValues as usize;
        let slot = (address.wrapping_mul(0x9E37_79B9) >> (usize::BITS - 6)) & (SLOTS - 1);
        let known = *self.cache.slots.get(slot)?;
        let bits = pseudo_bits(&data.styles.pseudos);
        let id = if known.address == address && known.bits() == bits {
            known.id()
        } else {
            self.lookup_new(el, computed, address, bits, slot)
        };
        let seen = self.cache.seen;
        let entry = self.cache.list.get_mut(id as usize)?;
        entry.seen = seen;
        let role = if entry.can_be_special && is_special(el) {
            Role::Island
        } else {
            entry.base_role
        };
        entry.role = role;
        entry.flat = maybe_flat(el) && flat::needs_flat(el);
        Some(id)
    }

    #[inline(never)]
    fn lookup_new(
        &mut self,
        el: &ElementData,
        computed: &ServoArc<ComputedValues>,
        address: usize,
        bits: u8,
        slot: usize,
    ) -> u32 {
        let next = self.cache.list.len() as u32;
        let id = *self.cache.ids.entry((address, bits)).or_insert(next);
        if let Some(known) = self.cache.slots.get_mut(slot) {
            *known = Slot::new(address, bits, id);
        }
        if id == next {
            self.push_new(el, computed, address, bits);
        }
        id
    }

    #[inline(never)]
    fn push_new(
        &mut self,
        el: &ElementData,
        computed: &ServoArc<ComputedValues>,
        address: usize,
        bits: u8,
    ) {
        let mut style = extract_box_style(computed);
        let flows = !matches!(
            style.display,
            DisplayMode::Flex
                | DisplayMode::InlineFlex
                | DisplayMode::Grid
                | DisplayMode::InlineGrid
        );
        if flows && el.ns.is_html() && &*el.local_name == "button" {
            style.rare_mut().align_content = AlignValue::Center;
            if let Some(rare) = style.rare.as_mut().filter(|rare| rare.align_content_unsafe) {
                Arc::make_mut(rare).align_content_unsafe = false;
            }
        }
        self.cache.interner.adopt(&mut style);
        let style = Arc::new(style);
        let auto_visibility =
            *computed.get_content_visibility() == style::values::computed::ContentVisibility::Auto;
        let base_role = if auto_visibility {
            Role::Island
        } else {
            box_role(&style)
        };
        let can_be_special = matches!(base_role, Role::Block | Role::Contents);
        let role = if can_be_special && is_special(el) {
            Role::Island
        } else {
            base_role
        };
        let mut flags = flags_of(&style);
        if bits & PSEUDO_FIRST != 0 {
            flags |= STYLE_FIRST;
        }
        if !matches!(
            *computed.get_unicode_bidi(),
            style::values::computed::UnicodeBidi::Normal
                | style::values::computed::UnicodeBidi::Isolate
        ) {
            flags |= STYLE_BIDI;
        }
        let seen = self.cache.seen;
        self.cache.list.push(SweepStyle {
            hash: style.hash64(),
            address,
            base_role,
            can_be_special,
            role,
            style,
            text: None,
            flags,
            pseudos: bits,
            flat: maybe_flat(el) && flat::needs_flat(el),
            keep: computed.clone(),
            seen,
        });
    }

    pub(super) fn get_mut(&mut self, id: u32) -> &mut SweepStyle {
        let seen = self.cache.seen;
        let entry = &mut self.cache.list[id as usize];
        entry.seen = seen;
        entry
    }

    /// Whether `::first-line` or `::first-letter` changes the first line in an element.
    pub(super) fn has_first_styles(&self, node: NodeId) -> bool {
        self.doc.stylo_data(node).is_some_and(|wrapper| {
            let data = wrapper.borrow();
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
        if self.cache.list[style as usize].pseudos & bit == 0 {
            return None;
        }
        self.pseudo_info(node, pseudo)
    }

    /// The style of a box that `::before` or `::after` makes, or `None` if there is no such box.
    pub(super) fn pseudo(&mut self, node: NodeId, pseudo: PseudoElement) -> Option<Role> {
        self.pseudo_info(node, pseudo).map(|info| info.role)
    }

    fn pseudo_info(&mut self, node: NodeId, pseudo: PseudoElement) -> Option<PseudoInfo> {
        let data = self.doc.stylo_data(node)?.borrow();
        let computed = data.styles.pseudos.get(&pseudo)?;
        let key: *const ComputedValues = &**computed;
        let seen = self.cache.seen;
        if let Some(entry) = self.cache.pseudo_infos.get_mut(&(key as usize)) {
            entry.seen = seen;
            return entry.info;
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
            edges: width_edges(&style),
            image: content_image,
        });
        self.cache.pseudo_infos.insert(
            key as usize,
            PseudoEntry {
                keep: computed.clone(),
                info,
                seen,
            },
        );
        info
    }
}

/// An eager `::first-line` or `::first-letter` style is present.
const PSEUDO_FIRST: u8 = 1 << 2;

/// Whether a pseudo box adds inline width beyond its text: padding, border or margin.
fn width_edges(style: &BoxStyle) -> bool {
    style
        .padding()
        .iter()
        .any(|v| !matches!(v, LengthPct::Px(0.0)))
        || style.border.iter().any(|&w| w != 0.0)
        || style
            .margin
            .iter()
            .any(|v| !matches!(v, LengthPctAuto::Px(0.0) | LengthPctAuto::Auto))
}

/// Which eager pseudo styles an element has that the sweep keys on.
#[inline]
pub(super) fn pseudo_bits(pseudos: &style::data::EagerPseudoStyles) -> u8 {
    if pseudos.is_empty() {
        return 0;
    }
    let mut bits = 0;
    if pseudos.get(&PseudoElement::Before).is_some() {
        bits |= HAS_BEFORE;
    }
    if pseudos.get(&PseudoElement::After).is_some() {
        bits |= HAS_AFTER;
    }
    if pseudos.get(&PseudoElement::FirstLine).is_some()
        || pseudos.get(&PseudoElement::FirstLetter).is_some()
    {
        bits |= PSEUDO_FIRST;
    }
    bits
}

/// First letters and lengths of the special names, to reject most names without a search.
const SPECIAL_FIRST: u32 = 0x2e41_37;
const SPECIAL_LENGTHS: u32 = 0x16c;

/// Whether an element could need the flat tree: only `details`, `slot` or a shadow host can.
/// The atom compare rejects the common elements without reading the name as a string, and
/// `flat::needs_flat` stays the authority for the few that match.
#[inline]
fn maybe_flat(el: &ElementData) -> bool {
    el.local_name == local_name!("details")
        || el.local_name == local_name!("slot")
        || el.shadow_root().is_some()
}

/// Elements whose boxes do not follow from their style alone.
#[inline]
pub(super) fn is_special(el: &ElementData) -> bool {
    if !el.ns.is_html() {
        return true;
    }
    let name: &str = &el.local_name;
    let bytes = name.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if !first.is_ascii_lowercase()
        || SPECIAL_FIRST & (1 << (first - b'a')) == 0
        || bytes.len() > 8
        || SPECIAL_LENGTHS & (1 << bytes.len()) == 0
    {
        return false;
    }
    is_special_name(name)
}

/// The HTML names whose boxes do not follow from their style alone.
#[cold]
#[inline(never)]
fn is_special_name(name: &str) -> bool {
    matches!(
        name,
        "audio"
            | "button"
            | "canvas"
            | "embed"
            | "fieldset"
            | "iframe"
            | "img"
            | "input"
            | "object"
            | "optgroup"
            | "option"
            | "rp"
            | "rt"
            | "select"
            | "svg"
            | "textarea"
            | "video"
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
    DISPLAY_KEYS[display as usize]
}

const DISPLAY_KEYS: [&str; 27] = [
    "display=none",
    "display=contents",
    "display=block",
    "display=inline",
    "display=inline-block",
    "display=flex",
    "display=inline-flex",
    "display=grid",
    "display=inline-grid",
    "display=table",
    "display=inline-table",
    "display=table-row-group",
    "display=table-header-group",
    "display=table-footer-group",
    "display=table-row",
    "display=table-cell",
    "display=table-column",
    "display=table-column-group",
    "display=table-caption",
    "display=list-item",
    "display=flow-root",
    "display=ruby",
    "display=block-ruby",
    "display=ruby-base",
    "display=ruby-base-container",
    "display=ruby-text",
    "display=ruby-text-container",
];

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

/// A size value that only the content or the room around it can settle.
fn content_size_value(value: LengthPctAuto) -> bool {
    matches!(
        value,
        LengthPctAuto::MinContent
            | LengthPctAuto::MaxContent
            | LengthPctAuto::FitContent
            | LengthPctAuto::Stretch
            | LengthPctAuto::CalcSize { .. }
    )
}

/// The size property whose keyword value keeps a block from being a plain block.
fn size_key(style: &BoxStyle) -> Option<&'static str> {
    // `width: stretch` fills the containing block as `flow::resolve` gives it.
    if content_size_value(style.width) && style.width != LengthPctAuto::Stretch {
        return Some("size=width");
    }
    let sizes = [
        (style.height, "size=height"),
        (style.min_width(), "size=min-width"),
        (style.min_height(), "size=min-height"),
        (style.max_width(), "size=max-width"),
        (style.max_height(), "size=max-height"),
    ];
    sizes
        .into_iter()
        .find_map(|(value, key)| content_size_value(value).then_some(key))
}

/// Conditions that keep both a block and a nested block from being laid out here.
fn shared_style_key(style: &BoxStyle) -> Option<&'static str> {
    if style.is_multicol() {
        return Some("multicol");
    }
    if style.writing_mode.is_vertical() {
        return Some("vertical");
    }
    if style.skips_contents() {
        return Some("skips");
    }
    if style.aspect_ratio().is_some() {
        return Some("aspect");
    }
    None
}

/// A condition on the style that keeps the sweep from laying out a block itself.
fn style_key(style: &BoxStyle) -> Option<&'static str> {
    shared_style_key(style)
        .or_else(|| style.spans_columns().then_some("spans"))
        .or_else(|| style.content_image().then_some("image"))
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
    if !matches!(style.justify_self(), AlignValue::Auto | AlignValue::Normal) {
        return Some("justify-self");
    }
    if !matches!(
        style.align_content(),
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
        style.min_width(),
        style.max_width(),
        style.min_height(),
        style.max_height(),
    ];
    if limits
        .into_iter()
        .any(|limit| is_content_size(limit) || limit == LengthPctAuto::Stretch)
    {
        return Some("keyword-limit");
    }
    (style.text_box().trim_start() || style.text_box().trim_end()).then_some("text-box-trim")
}

/// A block whose only island condition is a width that sizes from its content.
pub(super) fn fits_content_width(style: &BoxStyle) -> bool {
    matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot)
        && matches!(
            style.width,
            LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent
        )
        && !content_size_value(style.height)
        && ![
            style.min_width(),
            style.max_width(),
            style.min_height(),
            style.max_height(),
        ]
        .into_iter()
        .any(content_size_value)
        && matches!(style.justify_self(), AlignValue::Auto | AlignValue::Normal)
        && matches!(
            style.align_content(),
            AlignValue::Normal | AlignValue::LastBaseline
        )
        && style_key(style).is_none()
        && late_key(style).is_none()
        && style.line_clamp().is_none()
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
    shared_style_key(style)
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
        || style.align_content() != AlignValue::Normal
            && style.align_content() != AlignValue::LastBaseline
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
        && !style.list_style_inside()
        && style.list_style_type() != ListStyleType::None
    {
        flags |= STYLE_MARKER;
    }
    if !matches!(style.justify_items(), AlignValue::Normal | AlignValue::Auto) {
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
        && a.font_stretch() == b.font_stretch()
        && a.generic_family == b.generic_family
        && a.font_families == b.font_families
}
